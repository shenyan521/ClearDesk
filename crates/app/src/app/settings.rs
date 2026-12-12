//! Settings host window + page protocol: state JSON, toasts, message handling, config adoption,
//! import / export / restore, settings diff application.

use super::*;

/// Drafts never enter Config, so background saves and shutdown cannot persist a preview.
#[derive(Default)]
pub(super) struct TransparencyPreview {
    pub global: Option<u8>,
    pub fences: HashMap<FenceId, Option<u8>>,
}

impl TransparencyPreview {
    pub fn effective(&self, id: FenceId, saved: Option<u8>, global: u8) -> u8 {
        self.fences
            .get(&id)
            .copied()
            .unwrap_or(saved)
            .unwrap_or(self.global.unwrap_or(global))
    }

    fn affected(&self, hosts: impl Iterator<Item = FenceId>) -> Vec<FenceId> {
        if self.global.is_some() {
            hosts.collect()
        } else {
            self.fences.keys().copied().collect()
        }
    }

    fn commit(self, state: &mut AppState) {
        if let Some(value) = self.global {
            state.config.settings.background_transparency = value;
            state.mark_dirty();
        }
        for (id, value) in self.fences {
            state.set_background_transparency(id, value);
        }
    }
}

/// Largest snapping gap honoured, in DIPs; `snapping.gapPx` is clamped to `0..=` this.
pub(super) const MAX_SNAP_GAP_DIP: i32 = 64;

/// `snapping.gapPx` as the gap (DIPs) fence windows keep to each other and the work-area edges
/// while snapping.
pub(super) fn snap_gap_dip(snapping: &pecofence_core::SnappingSettings) -> i32 {
    snapping.gap_px.clamp(0, MAX_SNAP_GAP_DIP)
}

/// Where a wholesale configuration came from: names its toast and the undo snapshot.
#[derive(Clone, Copy)]
pub(super) enum ConfigSource {
    Import,
    Backup,
}

impl ConfigSource {
    fn done(self) -> &'static str {
        match self {
            Self::Import => pecofence_core::i18n::text("已导入配置"),
            Self::Backup => pecofence_core::i18n::text("已恢复备份"),
        }
    }

    fn before(self) -> &'static str {
        match self {
            Self::Import => pecofence_core::i18n::text("导入配置前"),
            Self::Backup => pecofence_core::i18n::text("恢复备份前"),
        }
    }
}

/// Room for one of the page's automatic "…前" snapshots. Like the CLI's `auto_snapshot_slot`,
/// it never evicts a snapshot the user saved: a full list loses its oldest automatic one (the
/// page's or the CLI's) instead, and `false` means none is left to drop, so none is taken.
/// `protect` and all unmarked legacy snapshots always stay.
pub(super) fn auto_snapshot_room(
    snapshots: &mut Vec<pecofence_core::Snapshot>,
    protect: Option<uuid::Uuid>,
) -> bool {
    if snapshots.len() >= pecofence_core::MAX_SNAPSHOTS
        && let Some(i) = snapshots.iter().position(|s| Some(s.id) != protect && s.automatic)
    {
        snapshots.remove(i);
    }
    snapshots.len() < pecofence_core::MAX_SNAPSHOTS
}

fn snapshot_limit_text() -> String {
    pecofence_core::i18n::format(
        "快照已达上限（{0} 个），未保存新快照。请删除不需要的快照。",
        &[pecofence_core::MAX_SNAPSHOTS.to_string()],
    )
}

impl App {
    fn refresh_transparency(&self) {
        for id in self.fences.keys().copied() {
            self.apply_fence_background(id);
        }
    }

    pub(super) fn cancel_transparency_preview(&mut self) {
        let draft = std::mem::take(&mut self.transparency_preview);
        for id in draft.affected(self.fences.keys().copied()) {
            self.apply_fence_background(id);
        }
    }

    fn preview_transparency(&mut self, message: &serde_json::Value) {
        let value = message.get("value").unwrap_or(&serde_json::Value::Null);
        if let Some(id) = message.get("id").and_then(|id| id.as_str()) {
            let Ok(id) = uuid::Uuid::parse_str(id) else {
                return;
            };
            if self.state.fence(id).is_none() {
                return;
            }
            match super::fence_options::parse_fence_prop("backgroundTransparency", value) {
                Ok(super::fence_options::FenceProp::BackgroundTransparency(value)) => {
                    let host = self.state.host_of(id);
                    self.transparency_preview.fences.insert(host, value);
                    self.apply_fence_background(host);
                }
                _ => {
                    self.settings_error("背景透明度须为 0–100 或跟随全局");
                    return;
                }
            }
        } else if let Some(value @ 0..=100) = value.as_u64() {
            self.transparency_preview.global = Some(value as u8);
            self.refresh_transparency();
        } else {
            self.settings_error("背景透明度须为 0–100");
            return;
        }
    }

    fn save_transparency_preview(&mut self, message: &serde_json::Value) {
        if message.get("value").is_some() {
            self.preview_transparency(message);
        }
        let draft = std::mem::take(&mut self.transparency_preview);
        let affected = draft.affected(self.fences.keys().copied());
        draft.commit(&mut self.state);
        for id in affected {
            self.apply_fence_background(id);
        }
        self.schedule_save();
        self.push_settings_state();
    }

    /// Replaces the configuration wholesale (import / backup) and rebuilds everything.
    pub(super) fn adopt_config(&mut self, cfg: pecofence_core::Config, source: ConfigSource) -> std::result::Result<(), String> {
        let previous = self.state.config.clone();
        if let Err(error) = self.apply_config(cfg) {
            return match self.apply_config(previous) {
                Ok(()) => Err(format!("{error}。已恢复原配置。")),
                Err(rollback) => Err(format!("{error}。回退失败：{rollback}，请从备份恢复。")),
            };
        }
        self.settings_toast(source.done());
        Ok(())
    }

    fn apply_config(&mut self, mut cfg: pecofence_core::Config) -> std::result::Result<(), String> {
        self.end_peek_now();
        let old_settings = self.state.config.settings.clone();
        cleardesk_clipboard::retain_preferences_on_legacy_import(
            &old_settings.clipboard,
            &mut cfg.settings.clipboard,
        );
        self.state.replace_config(cfg);
        if let Some(desk) = shell::user_desktop() {
            self.state.migrate_desktop_path(&desk);
        }
        // What the file (plus the desktop-path migration) wants the settings to be. The Store
        // edition's startup switch is Windows': a file does not change it (nor open its page).
        let mut new_settings = self.state.config.settings.clone();
        new_settings.dock.normalize();
        new_settings.widgets.normalize();
        if pecofence_platform::process::is_packaged() {
            new_settings.autostart = old_settings.autostart;
        }
        self.sync_desktop_if_available("config adopted");
        self.relayout_from_state();
        // The file's portals need enumerating; runtime state of the replaced ones is pruned.
        self.refresh_portals();
        // Re-apply the settings through the diff path so the anchor / Run-key side effects
        // (hide_real_icons, quick_hide.enabled, show_desktop, autostart) and the ctx.behavior
        // cells update exactly as if the user had changed them on the page.
        self.state.config.settings = old_settings;
        self.apply_settings(new_settings.clone());
        // apply_settings only refreshes on a visual / icon diff; a wholesale swap (per-fence
        // tint, layouts) needs these regardless.
        self.sync_peek_hotkey();
        self.apply_icon_variant();
        self.refresh_visuals(true);
        self.push_settings_state();
        if self.state.config.settings != new_settings {
            return Err("部分设置未能生效".into());
        }
        self.state.save_if_dirty();
        if self.state.is_dirty() { return Err("无法写入配置文件".into()); }
        Ok(())
    }

    pub(super) fn export_config(&mut self) {
        let owner = self.settings.as_ref().map(|h| h.hwnd());
        let name = format!(
            "pecofence-{}.json",
            pecofence_core::config_store::today_yyyy_mm_dd()
        );
        match pecofence_platform::filedialog::save_json(
            owner,
            pecofence_core::i18n::text("导出 ClearDesk 配置"),
            &name,
        ) {
            Ok(Some(path)) => {
                self.state.save_if_dirty();
                match pecofence_core::ConfigStore::export_to(&self.state.config, &path) {
                    Ok(()) => self.settings_toast(&pecofence_core::i18n::format(
                        "已导出到 {0}",
                        &[format!("{}", path.display())],
                    )),
                    Err(e) => self.settings_error(&pecofence_core::i18n::format(
                        "导出失败：{0}",
                        &[e.to_string()],
                    )),
                }
            }
            Ok(None) => {}
            Err(e) => self.settings_error(&pecofence_core::i18n::format(
                "无法打开保存对话框：{0}",
                &[e.to_string()],
            )),
        }
    }

    pub(super) fn import_config(&mut self) {
        let owner = self.settings.as_ref().map(|h| h.hwnd());
        match pecofence_platform::filedialog::open_json(
            owner,
            pecofence_core::i18n::text("导入 ClearDesk 配置"),
        ) {
            Ok(Some(path)) => self.restore_from_file(&path, ConfigSource::Import),
            Ok(None) => {}
            Err(e) => self.settings_error(&pecofence_core::i18n::format(
                "无法打开文件对话框：{0}",
                &[e.to_string()],
            )),
        }
    }

    pub(super) fn restore_from_file(&mut self, path: &std::path::Path, source: ConfigSource) {
        match pecofence_core::ConfigStore::parse_file(path) {
            Ok(cfg) => {
                if let Err(error) = self.state.save_recovery() {
                    self.settings_error(&format!("无法保存恢复点：{error}"));
                    return;
                }
                if auto_snapshot_room(&mut self.state.config.snapshots, None) {
                    self.state.save_automatic_snapshot(source.before());
                }
                if let Err(error) = self.adopt_config(cfg, source) {
                    self.settings_error(&error);
                }
            }
            Err(e) => self.settings_error(&pecofence_core::i18n::format(
                "无法使用此文件：{0}",
                std::slice::from_ref(&e),
            )),
        }
    }

    pub(super) fn open_settings(&mut self) {
        self.query_store_startup();
        if let Some(h) = &self.settings {
            window::show_normal(h.hwnd());
            window::bring_to_front(h.hwnd());
            return;
        }
        // First hand back the pages startup and earlier use left resident; the native settings
        // controls are created only when the host asks for them.
        pecofence_platform::memstats::compact_heap();
        match SettingsHost::open_with_stack(
            &self.settings_class,
            self.theme_mode,
            self.queue.clone(),
            self.ctx.stack.clone(),
        ) {
            Ok(mut host) => {
                // Caption icon: the same drawn fence glyph as the tray, at 16/32 DIP.
                let scale = pecofence_render::offscreen::dpi_scale(monitors::dpi_for_window(host.hwnd()));
                let accent = self.ctx.theme.borrow().accent_rgb8();
                let dark = self.theme_mode == ThemeMode::Dark;
                let small = (16.0 * scale).round() as i32;
                let big = (32.0 * scale).round() as i32;
                host.set_icons(
                    (small, tray_icon_image(small, accent, dark)),
                    (big, tray_icon_image(big, accent, dark)),
                );
                self.settings = Some(host);
            }
            Err(_) if window::quit_posted() => window::post_quit(0),
            Err(e) => {
                tracing::error!(error = %e, "settings window failed");
                if let Some(t) = &self.tray {
                    t.show_info(
                        "ClearDesk",
                        pecofence_core::i18n::text("无法打开设置窗口，请稍后重试。"),
                        true,
                    );
                }
            }
        }
    }

    pub(super) fn settings_state(&self) -> crate::settings_host::SettingsState {
        let fences = self
            .state
            .fences()
            .iter()
            .map(|f| self.fence_options(f))
            .collect();
        let mem_mb = pecofence_platform::memstats::MemoryStats::current()
            .map(|m| (m.private_working_set as f64 / (1024.0 * 1024.0)).round() as u64)
            .unwrap_or(0);
        let snapshots = self
            .state
            .config
            .snapshots
            .iter()
            .map(|s| crate::settings_host::SnapshotViewItem {
                id: s.id.to_string(),
                name: s.name.clone(),
                date: pecofence_platform::fileinfo::format_local_datetime(s.ts),
                fence_count: super::ipc::snapshot_dto(s, &self.state.work_areas).fence_count,
            })
            .collect();
        let backups = self
            .state
            .backup_files()
            .iter()
            .map(|p| crate::settings_host::BackupViewItem {
                path: p.to_string_lossy().into_owned(),
                name: p
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            })
            .collect();
        let monitors = self
            .monitor_labels()
            .into_iter()
            .map(|(id, label)| crate::settings_host::MonitorViewItem { id, label })
            .collect();
        let accent = {
            let [r, g, b] = self.ctx.theme.borrow().accent_rgb8();
            format!("#{r:02X}{g:02X}{b:02X}")
        };
        crate::settings_host::SettingsState {
            settings: self.state.config.settings.clone(),
            desktop_icons_hidden: pecofence_platform::shell_icons::desktop_icons_hidden(),
            rules: self.state.config.rules.clone(),
            fences,
            widgets: self.widgets_view_state(),
            snapshots,
            backups,
            monitors,
            tint_palette: fence_options::tint_palette_hexes(),
            version: env!("CLEARDESK_VERSION"),
            config_path: self.state.config_path_on_disk().to_string_lossy().into_owned(),
            memory_mb: mem_mb,
            item_count: self.state.workspace_item_count(),
            theme_mode: self.theme_mode,
            accent,
            peek_hotkey: self.peek_hotkey_view(),
        }
    }

    pub(super) fn push_settings_state(&self) {
        if let Some(h) = &self.settings {
            h.post(crate::settings_host::HostMessage::State(self.settings_state()));
        }
    }

    /// File watcher/navigation updates must not rebuild controls while the user is
    /// editing a name or has a select popup open.
    pub(super) fn push_workspace_summary(&self) {
        if let Some(h) = &self.settings {
            h.post(crate::settings_host::HostMessage::WorkspaceSummary {
                fence_count: self.state.fences().len(),
                item_count: self.state.workspace_item_count(),
            });
        }
    }

    /// Call after mutating `self.state.config.settings` anywhere other than apply_settings:
    /// persists the change and keeps an open settings page in sync so its next
    /// whole-object patchSettings does not revert it.
    pub(super) fn settings_mutated(&mut self) {
        self.state.mark_dirty();
        self.schedule_save();
        self.push_settings_state();
    }

    /// Store edition: reads Windows' startup switch for the package on a worker; the result comes
    /// back through `WM_APP_STARTUP_TASK` to [`Self::finish_store_startup`].
    pub(super) fn query_store_startup(&self) {
        if !pecofence_platform::process::is_packaged() {
            return;
        }
        let result = self.store_startup.clone();
        let control = self.control.hwnd().0 as isize;
        let _ = std::thread::Builder::new()
            .name("pecofence-startup-task".into())
            .spawn(
                move || match pecofence_platform::store::startup_task_enabled() {
                    Ok(on) => {
                        result.store(1 + on as u8, std::sync::atomic::Ordering::Relaxed);
                        window::post_message(
                            HWND(control as *mut core::ffi::c_void),
                            WM_APP_STARTUP_TASK,
                            0,
                            0,
                        );
                    }
                    Err(e) => tracing::warn!(error = %e, "reading the startup task failed"),
                },
            );
    }

    /// 「随 Windows 启动」 follows the switch Windows keeps for the Store package.
    pub(super) fn finish_store_startup(&mut self) {
        let on = match self
            .store_startup
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            1 => false,
            2 => true,
            _ => return,
        };
        if self.state.config.settings.autostart != on {
            tracing::info!(on, "startup switch follows Windows");
            self.state.config.settings.autostart = on;
            self.settings_mutated();
        }
    }

    pub(super) fn settings_toast(&self, text: &str) {
        if let Some(h) = &self.settings {
            h.post(crate::settings_host::HostMessage::Toast {
                text: text.to_string(),
                error: false,
            });
        }
    }

    pub(super) fn settings_error(&self, text: &str) {
        if let Some(h) = &self.settings {
            h.post(crate::settings_host::HostMessage::Toast {
                text: text.to_string(),
                error: true,
            });
        }
    }

    pub(super) fn on_settings_message(&mut self, json: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
            return;
        };
        let request = v.get("request").and_then(|r| r.as_u64());
        if let Some(request) = request {
            self.settings_request = request;
        }
        match v.get("type").and_then(|t| t.as_str()) {
            Some("ready") => {
                hotkey::record_to(None);
                tracing::info!("settings: page ready");
                self.cancel_transparency_preview();
                if let Some(h) = self.settings.as_mut() {
                    h.ready = true;
                }
                // A reload in the middle of recording a shortcut never says it ended.
                self.resume_peek_hotkey();
                self.record_media_shortcuts(false);
                self.push_settings_state();
                if let Some(host) = &self.settings {
                    host.page_ready();
                }
                // The first `ready` shows the window; a reload's leaves it as the user left it.
                if let Some(h) = self
                    .settings
                    .as_ref()
                    .filter(|h| !desktop::is_visible(h.hwnd()))
                {
                    window::show_normal(h.hwnd());
                    window::bring_to_front(h.hwnd());
                }
                if let Some(fence) = self.settings_focus_fence.take() {
                    self.post_show_fence(fence);
                }
                window::set_timer(self.control.hwnd(), TIMER_SETTINGS_TRIM, SETTINGS_TRIM_MS);
            }
            Some("previewTransparency") => self.preview_transparency(&v),
            Some("saveTransparency") => self.save_transparency_preview(&v),
            Some("cancelTransparency") => {
                self.cancel_transparency_preview();
                self.push_settings_state();
            }
            Some("setSetting") => {
                let path = v.get("path").and_then(|p| p.as_str()).unwrap_or("");
                match super::ipc::patch_settings_path(
                    &self.state.config.settings,
                    path,
                    v["value"].clone(),
                ) {
                    Ok(settings) => self.apply_settings(settings),
                    Err(error) => {
                        self.settings_error(&format!("设置未更改：{error}"));
                        self.push_settings_state();
                    }
                }
            }
            Some("setFence") => self.on_set_fence(&v),
            Some("setFenceBounds") => {
                if let Some(id) = v
                    .get("id")
                    .and_then(|i| i.as_str())
                    .and_then(|i| uuid::Uuid::parse_str(i).ok())
                {
                    let host = self.state.host_of(id);
                    if self.state.fence(host).is_some_and(|f| f.locked) {
                        self.settings_error("请先解锁分区，再调整位置和大小");
                    } else {
                        match serde_json::from_value(v["rect"].clone()) {
                            Ok(rect) => {
                                if let Err(error) = self.ipc_set_bounds(&host.to_string(), rect) {
                                    self.settings_error(&format!("位置未更改：{error}"));
                                }
                            }
                            Err(_) => self.settings_error("请填写有效的屏幕像素坐标和大小"),
                        }
                    }
                }
            }
            Some("ringFence") => {
                let host = v
                    .get("id")
                    .and_then(|i| i.as_str())
                    .and_then(|i| uuid::Uuid::parse_str(i).ok())
                    .map(|id| self.state.host_of(id));
                self.set_settings_ring(host);
            }
            Some("patchSettings") => {
                let Some(new_settings) = v.get("settings").cloned() else {
                    return;
                };
                match serde_json::from_value::<pecofence_core::Settings>(new_settings) {
                    Ok(new_settings) => self.apply_settings(new_settings),
                    Err(e) => tracing::warn!(error = %e, "bad settings from page"),
                }
            }
            Some("setRules") => {
                if let Some(rules) = v.get("rules").cloned()
                    && let Ok(rules) = serde_json::from_value::<pecofence_core::RuleSet>(rules)
                {
                    self.set_rules(rules);
                }
            }
            Some("action") => match v.get("name").and_then(|n| n.as_str()) {
                Some("captureNow") => self.request_capture(),
                Some("captureSettings") => self.open_capture_settings(),
                Some("captureEmbed") => self.embed_capture_settings(),
                Some("toolsHotkeyRecording") => {
                    self.record_settings_hotkey(v["on"].as_bool().unwrap_or(false));
                }
                Some(action @ ("setToolsHotkey" | "clearToolsHotkey" | "resetToolsHotkey")) => {
                    self.record_settings_hotkey(false);
                    let mut new = self.state.config.settings.clone();
                    let requested = match action {
                        "clearToolsHotkey" => String::new(),
                        "resetToolsHotkey" => pecofence_core::tools::CaptureSettings::default().capture_hotkey,
                        _ => {
                            let key = Hotkey::new(v["mods"].as_u64().unwrap_or(0) as u32, v["vk"].as_u64().unwrap_or(0) as u32);
                            if let Err(problem) = key.check() {
                                self.settings_error(&super::peek::hotkey_problem_text(problem, key));
                                return;
                            }
                            key.to_string()
                        }
                    };
                    new.tools.capture_hotkey.clone_from(&requested);
                    self.apply_settings(new);
                    if self.state.config.settings.tools.capture_hotkey == requested {
                        self.settings_toast("截图快捷键已更新");
                    }
                }
                Some("clipboardOpen") => self.toggle_clipboard(None),
                Some("clipboardExport") => self.clipboard_archive(false),
                Some("clipboardImport") => self.clipboard_archive(true),
                Some("clipboardAddExclusion") => {
                    let owner = self.settings.as_ref().map(|h| h.hwnd());
                    match pecofence_platform::filedialog::open_files(owner, "选择不记录剪贴板的程序 (.exe)") {
                        Ok(Some(paths)) => {
                            if paths.iter().any(|p| !p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))) {
                                self.settings_error("请选择 .exe 程序文件");
                                return;
                            }
                            let mut next = self.state.config.settings.clone();
                            for path in paths {
                                let path = path.to_string_lossy();
                                if !next.clipboard.excluded_apps.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
                                    next.clipboard.excluded_apps.push(path.into_owned());
                                }
                            }
                            self.apply_settings(next);
                        }
                        Ok(None) => {},
                        Err(error) => self.settings_error(&format!("无法选择程序：{error}")),
                    }
                }
                Some("clipboardRemoveExclusion") => {
                    if let Some(path) = v["path"].as_str() {
                        let mut next = self.state.config.settings.clone();
                        next.clipboard.excluded_apps.retain(|p| !p.eq_ignore_ascii_case(path));
                        self.apply_settings(next);
                    }
                }
                Some("packFences") => {
                    let count = self.pack_adjacent_fences();
                    self.push_settings_state();
                    self.settings_toast(&if count > 0 {
                        format!("已紧贴对齐 {count} 个分区")
                    } else {
                        "当前所有相邻分区已对齐无间隔".into()
                    });
                }
                Some("applyRules") => {
                    let entries = shell::enumerate_desktop();
                    let moved = self.state.apply_rules_all(&entries);
                    self.refresh_all();
                    self.schedule_save();
                    self.settings_toast(&pecofence_core::i18n::format(
                        "已按规则整理 {0} 个项目",
                        &[moved.to_string()],
                    ));
                }
                Some("addTemplate") => {
                    if let Some(template) = v
                        .get("template")
                        .and_then(|t| t.as_str())
                        .and_then(pecofence_core::rules::Template::parse)
                    {
                        self.add_template(template);
                    }
                }
                Some("openConfigFolder") => {
                    // Explorer opens Documents for a path it cannot see: hand it the real one.
                    use std::os::windows::process::CommandExt;
                    let path = self.state.config_path_on_disk();
                    let mut explorer = std::process::Command::new("explorer.exe");
                    if path.is_file() {
                        // Quoted as a whole (what `arg` does once a space appears), the
                        // `/select` argument opens Documents too.
                        explorer.raw_arg(format!("/select,\"{}\"", path.display()));
                    } else {
                        explorer.arg(path.parent().unwrap_or(&path));
                    }
                    let _ = explorer.spawn();
                }
                Some("saveSnapshot") => {
                    // A full list refuses a new snapshot (as the CLI does) instead of
                    // dropping the oldest one.
                    if self.state.config.snapshots.len() >= pecofence_core::MAX_SNAPSHOTS {
                        self.settings_error(&snapshot_limit_text());
                    } else {
                        let name = v.get("snapshotName").and_then(|n| n.as_str()).unwrap_or("");
                        self.state.save_snapshot(name);
                        self.schedule_save();
                        self.push_settings_state();
                        self.settings_toast(pecofence_core::i18n::text("已保存快照"));
                    }
                }
                Some("restoreSnapshot") => {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .and_then(|i| uuid::Uuid::parse_str(i).ok())
                        && self.state.config.snapshots.iter().any(|s| s.id == id)
                    {
                        // Snapshot of the current state first, so "restore" is reversible;
                        // a list full of the user's own snapshots has no room for it, so
                        // nothing is restored.
                        if !auto_snapshot_room(&mut self.state.config.snapshots, Some(id)) {
                            self.settings_error(&snapshot_limit_text());
                            return;
                        }
                        self.state.restore_snapshot_with_backup(
                            id,
                            pecofence_core::i18n::text("恢复快照前"),
                        );
                        self.end_peek_now();
                        self.relayout_from_state();
                        // Portals restored with the snapshot need enumerating; stale
                        // runtime state of the replaced ones is pruned on the way.
                        self.refresh_portals();
                        self.schedule_save();
                        self.push_settings_state();
                        self.settings_toast(pecofence_core::i18n::text("已恢复快照"));
                    }
                }
                Some("deleteSnapshot") => {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .and_then(|i| uuid::Uuid::parse_str(i).ok())
                        && self.state.delete_snapshot(id)
                    {
                        self.schedule_save();
                        self.push_settings_state();
                    }
                }
                Some("swapMonitors") => {
                    let a = v
                        .get("a")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let b = v
                        .get("b")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !a.is_empty() && !b.is_empty() {
                        self.swap_monitors(&a, &b);
                    }
                }
                Some("exportConfig") => self.export_config(),
                Some("importConfig") => self.import_config(),
                Some("restoreBackup") => {
                    if let Some(p) = v.get("path").and_then(|p| p.as_str()) {
                        let path = PathBuf::from(p);
                        // Only files from our own backups folder.
                        if self.state.backup_files().contains(&path) {
                            self.restore_from_file(&path, ConfigSource::Backup);
                        }
                    }
                }
                Some("launcherFolder") => {
                    let owner = self.settings.as_ref().map(|h| h.hwnd());
                    match pecofence_platform::filedialog::pick_folder(owner, "选择要搜索的文件夹") {
                        Ok(Some(path)) => {
                            let mut new = self.state.config.settings.clone();
                            new.launcher.folder = path.to_string_lossy().into_owned();
                            self.apply_settings(new);
                        }
                        Ok(None) => {}
                        Err(_) => self.settings_error("无法打开文件夹选择窗口"),
                    }
                }
                Some("setLauncherHotkey") => {
                    self.record_settings_hotkey(false);
                    let mut new = self.state.config.settings.clone();
                    let key = Hotkey::new(v["mods"].as_u64().unwrap_or(0) as u32, v["vk"].as_u64().unwrap_or(0) as u32);
                    new.launcher.hotkey = key.to_string();
                    let mut check = new.launcher.clone();
                    check.enabled = true;
                    if let Err(error) = check.shortcut() { self.settings_error(error); }
                    else { self.apply_settings(new); }
                }
                Some("setPeekHotkey") => {
                    let number = |key: &str| v.get(key).and_then(|n| n.as_u64()).unwrap_or(0);
                    self.set_peek_hotkey_from_page(number("mods") as u32, number("vk") as u32);
                }
                Some("clearPeekHotkey") => self.clear_peek_hotkey_from_page(),
                Some("clearClipboardHotkey") => self.set_clipboard_hotkey_from_page(None),
                Some("setClipboardHotkey") => {
                    let number = |key: &str| v.get(key).and_then(|n| n.as_u64()).unwrap_or(0);
                    self.set_clipboard_hotkey_from_page(Some(Hotkey::new(
                        number("mods") as u32,
                        number("vk") as u32,
                    )));
                }
                Some("clipboardHotkeyRecording") => {
                    self.record_settings_hotkey(
                        v.get("on").and_then(|o| o.as_bool()).unwrap_or(false),
                    );
                    self.record_media_shortcuts(
                        v.get("on").and_then(|o| o.as_bool()).unwrap_or(false),
                    );
                }
                Some("peekHotkeyRecording") => {
                    self.record_settings_hotkey(
                        v.get("on").and_then(|o| o.as_bool()).unwrap_or(false),
                    );
                    if v.get("on").and_then(|o| o.as_bool()).unwrap_or(false) {
                        self.pause_peek_hotkey();
                    } else {
                        self.resume_peek_hotkey();
                    }
                }
                Some("repairIcons") => self.repair_desktop_icons(),
                Some("deleteFence") => {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .and_then(|i| uuid::Uuid::parse_str(i).ok())
                    {
                        self.delete_fence_from_menu(id);
                    }
                }
                Some("locateFence") => {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .and_then(|i| uuid::Uuid::parse_str(i).ok())
                    {
                        let host = self.state.host_of(id);
                        if self
                            .state
                            .fence(id)
                            .is_some_and(|f| f.kind != FenceKind::Virtual || f.native_enabled)
                        {
                            self.switch_tab(host, id);
                            self.set_settings_ring(Some(host));
                            self.push_settings_state();
                        }
                    }
                }
                Some("newFolderPortal") => {
                    let owner = self.settings.as_ref().map(|h| h.hwnd());
                    match pecofence_platform::filedialog::pick_folder(owner, "选择要显示的文件夹")
                    {
                        Ok(Some(folder)) => {
                            let point = window::cursor_pos();
                            if let Some(id) = self.create_portal(folder, point.x, point.y, None) {
                                self.refresh_portals();
                                self.push_settings_state();
                                self.post_show_fence(id);
                            }
                        }
                        Ok(None) => {}
                        Err(error) => self.settings_error(&format!("无法选择文件夹：{error}")),
                    }
                }
                Some("newFence" | "newAndroidFolder") => {
                    let point = window::cursor_pos();
                    let android =
                        v.get("name").and_then(|name| name.as_str()) == Some("newAndroidFolder");
                    let rect = if android {
                        self.place_new_fence_dip(300.0, 336.0, point.x, point.y, None)
                    } else {
                        self.place_new_fence(3, 200.0, point.x, point.y, None)
                    };
                    // Settings edits the name itself. Opening the native title editor here
                    // could later commit its old draft over the name saved by this page.
                    if let Some(id) = self.create_typed_fence_at(
                        rect,
                        Some(if android {
                            "安卓大文件夹"
                        } else {
                            "新分区"
                        }),
                        android,
                    ) {
                        self.push_settings_state();
                        self.post_show_fence(id);
                    }
                }
                Some("toggleWidget") => {
                    if let Some(kind) = v
                        .get("kind")
                        .and_then(|k| k.as_str())
                        .and_then(pecofence_core::widgets::WidgetKind::parse)
                    {
                        let shown = self.toggle_widget_kind(kind);
                        if kind != pecofence_core::widgets::WidgetKind::Performance {
                            let action = if shown { "已显示" } else { "已关闭" };
                            self.settings_toast(&format!("{action}「{}」", kind.title()));
                        }
                    }
                }
                Some("addWidget") => {
                    if let Some(kind) = v
                        .get("kind")
                        .and_then(|k| k.as_str())
                        .and_then(pecofence_core::widgets::WidgetKind::parse)
                    {
                        self.create_widget_auto(kind);
                        if kind != pecofence_core::widgets::WidgetKind::Performance {
                            self.settings_toast(&format!("已添加 {}", kind.title()));
                        }
                    }
                }
                Some("deleteWidget") => {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .and_then(|i| uuid::Uuid::parse_str(i).ok())
                    {
                        self.delete_widget(id);
                        self.settings_toast("已删除小组件");
                    }
                }
                Some("setDefaultWeatherCity") => {
                    if let Some(weather) = v.get("weather").and_then(|value| serde_json::from_value::<pecofence_core::widgets::WeatherConfig>(value.clone()).ok()) {
                        self.state.config.settings.widgets.weather_city = weather.city.trim().to_owned();
                        self.state.config.settings.widgets.weather_location = weather.location;
                        self.sync_widgets();
                        self.settings_mutated();
                    }
                }
                Some("saveWidgetOptions") => {
                    #[derive(serde::Deserialize)]
                    struct Options {
                        id: uuid::Uuid,
                        opacity: Option<u8>,
                        weather: Option<pecofence_core::widgets::WeatherConfig>,
                        content: pecofence_core::widgets::WidgetContent,
                    }
                    if let Ok(options) = serde_json::from_value::<Options>(v.clone())
                        && let Some(widget) = self.state.config.widgets.iter_mut().find(|w| w.id == options.id)
                    {
                        widget.opacity = options.opacity.map(|n| n.clamp(20, 100));
                        widget.content = options.content;
                        if widget.kind == pecofence_core::widgets::WidgetKind::Weather {
                            widget.weather = options.weather.map(|mut w| { w.city = w.city.trim().to_owned(); w });
                        }
                        self.state.mark_dirty();
                        self.sync_widgets();
                        self.schedule_save();
                        self.push_settings_state();
                    }
                }
                Some("toggleWidgetLock") => {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .and_then(|i| uuid::Uuid::parse_str(i).ok())
                    {
                        self.toggle_widget_lock(id);
                    }
                }
                Some("moveWidgetFree") => {
                    if let Some(id) = v
                        .get("id")
                        .and_then(|i| i.as_str())
                        .and_then(|i| uuid::Uuid::parse_str(i).ok())
                    {
                        self.move_widget_to_free_spot(id);
                        self.settings_toast("已将小组件移至桌面空白位置");
                    }
                }
                Some("refreshWidgets") => {
                    self.widget_refresh_now();
                    self.settings_toast("正在刷新小组件数据");
                }
                _ => {}
            },
            _ => {}
        }
        if request.is_some() {
            self.state.save_if_dirty();
            self.notice_save_failure();
            self.push_settings_state();
        }
    }

    /// Replaces the rule set (settings page / CLI). A folder portal never shows `fence.items`:
    /// a rule routing into one would make matched items vanish from every fence, so such
    /// targets fall back to the inbox.
    pub(super) fn set_rules(&mut self, mut rules: pecofence_core::RuleSet) {
        let targets = std::iter::once(&mut rules.default_target)
            .chain(rules.list.iter_mut().map(|r| &mut r.target));
        for t in targets {
            if let Target::Fence(id) = *t
                && self
                    .state
                    .fence(id)
                    .is_none_or(|f| f.kind == FenceKind::FolderPortal)
            {
                *t = Target::Inbox;
            }
        }
        self.state.config.rules = rules;
        self.state.mark_dirty();
        self.schedule_save();
        self.push_settings_state();
    }

    /// Both rescue buttons and the tray use the same idempotent operation. A second
    /// request must still repair Explorer's state if it changed outside PecoFence.
    pub(super) fn repair_desktop_icons(&mut self) {
        if self.apply_repair_desktop_icons() {
            self.settings_mutated();
            self.desktop_icons_setting_changed();
            self.settings_toast(pecofence_core::i18n::text("桌面图标已恢复显示。"));
        } else {
            self.push_settings_state();
            self.settings_error(pecofence_core::i18n::text(
                "桌面图标状态未能更改，请等待资源管理器恢复后重试。",
            ));
        }
    }

    /// The special desktop items (Recycle Bin, ...) enter or leave the inbox fence together
    /// with the hide-real-icons setting: resync now rather than at the next folder event.
    pub(super) fn desktop_icons_setting_changed(&mut self) {
        self.sync_desktop_if_available("hide-real-icons toggled");
        self.refresh_all();
        self.push_workspace_summary();
    }

    fn apply_repair_desktop_icons(&self) -> bool {
        let mut guard = self.anchor.borrow_mut();
        let Some(a) = guard.as_mut() else {
            return false;
        };
        a.cancel_pending_hide();
        a.restore_desktop_icons();
        if pecofence_platform::shell_icons::desktop_icons_hidden()
            && let Some(h) = desktop::resolve_icon_host(a.generation)
        {
            let _ = pecofence_platform::shell_icons::set_desktop_icons_hidden(
                false, h.def_view, h.host,
            );
            a.restore_desktop_icons();
        }
        if !pecofence_platform::shell_icons::desktop_icons_hidden() {
            a.clear_icon_recovery();
        }
        !pecofence_platform::shell_icons::desktop_icons_hidden()
    }

    fn record_settings_hotkey(&mut self, on: bool) {
        self.record_media_shortcuts(on);
        let target = if on {
            self.settings
                .as_ref()
                .map(|h| (self.control.hwnd(), h.hwnd()))
        } else {
            None
        };
        if !hotkey::record_to(target) {
            self.settings_error("无法启动原生快捷键录制，请重新打开设置后重试");
        }
    }

    fn set_clipboard_hotkey_from_page(&mut self, h: Option<Hotkey>) {
        let result = (|| -> std::result::Result<(), String> {
            if let Some(h) = h {
                h.check()
                    .map_err(|p| super::peek::hotkey_problem_text(p, h))?;
                self.state
                    .config
                    .settings
                    .tools
                    .conflicts_with(&[(h, "剪贴板")])?;
            }
            let peek = &self.state.config.settings.peek;
            if h.is_some()
                && peek.enabled
                && (peek.configured_hotkey() == h || self.peek_hotkey == h)
            {
                return Err("剪贴板与速览快捷键不能相同，已保留原设置".into());
            }
            let mut settings = self.state.config.settings.clipboard.clone();
            settings.hotkey = h.map(|h| h.to_string()).unwrap_or_default();
            self.record_media_shortcuts(false);
            self.configure_media(&self.state.config.settings.tools.clone(), &settings)?;
            self.state.config.settings.clipboard = settings;
            self.state.mark_dirty();
            self.state.save_if_dirty();
            self.notice_save_failure();
            self.push_settings_state();
            Ok(())
        })();
        self.record_media_shortcuts(false);
        self.record_settings_hotkey(false);
        if let Some(host) = &self.settings {
            host.post(crate::settings_host::HostMessage::ClipboardHotkeyResult {
                ok: result.is_ok(),
                text: result.err(),
            });
        }
    }

    /// Applies a full settings object from the page, reacting to what changed.
    pub(super) fn apply_settings(&mut self, mut new: pecofence_core::Settings) {
        let old = self.state.config.settings.clone();
        if new.launcher != old.launcher {
            if let Err(error) = self.configure_launcher(&new.launcher) {
                self.settings_error(&error);
                new.launcher = old.launcher.clone();
            } else {
                self.close_launcher();
            }
        }
        if new.tools != old.tools || new.clipboard != old.clipboard {
            let result = (|| {
                let mut peek = Vec::new();
                if new.peek.enabled {
                    peek.extend(new.peek.configured_hotkey().into_iter().map(|key| (key, "速览")));
                    peek.extend(self.peek_hotkey.into_iter().map(|key| (key, "速览")));
                }
                new.tools.conflicts_with(&peek)?;
                if let Some(key) = new.clipboard.shortcut().map_err(|error| error.to_string())? {
                    if peek.iter().any(|(other, _)| *other == key) {
                        return Err("剪贴板与速览快捷键不能相同".into());
                    }
                }
                self.configure_media(&new.tools, &new.clipboard)
            })();
            if let Err(error) = result {
                new.tools = old.tools.clone();
                new.clipboard = old.clipboard.clone();
                self.settings_error(&error);
            }
        }
        new.dock.normalize();
        new.widgets.normalize();
        if new.desktop_dock_mode != old.desktop_dock_mode || new.dock != old.dock {
            if let Err(error) = self.configure_desktop_dock(new.desktop_dock_mode, &new.dock) {
                new.desktop_dock_mode = old.desktop_dock_mode;
                new.dock = old.dock.clone();
                self.settings_error(&error);
            }
        }
        if new == old {
            self.push_settings_state();
            return;
        }
        let mut mode_only = old.clone();
        mode_only.desktop_dock_mode = new.desktop_dock_mode;
        if new == mode_only {
            self.end_peek_now();
            self.state.config.settings = new;
            self.resync_windows();
            self.settings_mutated();
            return;
        }
        if new.autostart != old.autostart {
            if let Err(e) =
                pecofence_platform::autostart::set_product_enabled(new.autostart)
            {
                tracing::warn!(error = %e, "autostart change failed");
                new.autostart = old.autostart;
                self.settings_error(pecofence_core::i18n::text(
                    "未能更改“随 Windows 启动”，请稍后重试。",
                ));
            } else if pecofence_platform::process::is_packaged() {
                // Store installs: Windows owns the startup task, so hand the user the switch.
                // The switch here keeps showing Windows' state; it is read again when the user
                // comes back to this window.
                new.autostart = old.autostart;
                let _ = shell::shell_execute(
                    std::path::Path::new("ms-settings:startupapps"),
                    None,
                    None,
                );
            }
        }
        if (new.quick_hide.enabled != old.quick_hide.enabled
            || new.dock.double_click_switch != old.dock.double_click_switch)
            && let Some(a) = self.anchor.borrow_mut().as_mut()
        {
            a.quick_hide_enabled = new.quick_hide.enabled || new.dock.double_click_switch;
            // Switched off while the fences are hidden: a double-click can no longer show them.
            if !a.quick_hide_enabled && a.fences_hidden() {
                a.toggle_fences_hidden();
            }
        }
        if new.show_desktop != old.show_desktop
            && let Some(a) = self.anchor.borrow_mut().as_mut()
        {
            a.behavior = match new.show_desktop {
                ShowDesktopSetting::KeepVisible => ShowDesktopBehavior::KeepVisible,
                ShowDesktopSetting::HideWithDesktop => ShowDesktopBehavior::HideWithDesktop,
            };
        }
        if new.zorder != old.zorder
            && let Some(a) = self.anchor.borrow_mut().as_mut()
        {
            a.mode = match new.zorder {
                ZOrderSetting::InsertAboveHost => ZMode::InsertAboveHost,
                ZOrderSetting::HwndBottom => ZMode::HwndBottom,
            };
            a.reanchor("zorder changed");
        }
        self.ctx.behavior.hover_peek.set(new.roll_up.hover_peek);
        self.ctx.behavior.snapping.set(new.snapping.enabled);
        self.ctx
            .behavior
            .snap_gap_dip
            .set(snap_gap_dip(&new.snapping));
        self.ctx
            .behavior
            .size_to_cells
            .set(new.snapping.size_to_cells);
        self.ctx.behavior.guide_lines.set(new.snapping.guide_lines);
        self.ctx
            .behavior
            .click_to_expand
            .set(new.roll_up.click_to_expand);
        self.ctx
            .behavior
            .title_on_hover
            .set(new.roll_up.title_on_hover);
        self.ctx.behavior.title_align.set(new.title_align);
        self.ctx.behavior.tab_bar.set(new.tab_bar);
        self.ctx.behavior.label_color.set(new.label_color);
        self.ctx
            .behavior
            .hide_inactive_scrollbar
            .set(new.roll_up.hide_inactive_scrollbar);
        self.ctx
            .behavior
            .switch_tab_on_hover
            .set(new.roll_up.switch_tab_on_hover);
        self.ctx
            .behavior
            .hide_count_and_chevron
            .set(new.roll_up.hide_count_and_chevron);
        // Only whole rows show with 「调整大小时按整行整列对齐」 on: redraw.
        let chrome_changed = new.roll_up.title_on_hover != old.roll_up.title_on_hover
            || new.title_align != old.title_align
            || new.label_color != old.label_color
            || new.roll_up.hide_inactive_scrollbar != old.roll_up.hide_inactive_scrollbar
            || new.roll_up.hide_count_and_chevron != old.roll_up.hide_count_and_chevron
            || new.snapping.size_to_cells != old.snapping.size_to_cells;
        if chrome_changed {
            for w in self.fences.values() {
                w.redraw();
            }
        }
        if new.tab_bar != old.tab_bar {
            // The tab column takes (or gives back) width beside the items, and an auto-height
            // fence grows to show every tab in it.
            let hosts: Vec<FenceId> = self.fences.keys().copied().collect();
            for host in hosts {
                if let Some(w) = self.fences.get(&host) {
                    w.sync_tab_bar();
                }
                self.apply_auto_height(host);
            }
        }
        let visual_changed = new.theme != old.theme;
        let icons_changed = new.icons != old.icons;
        let push_changed = new.roll_up.push_neighbors != old.roll_up.push_neighbors;
        let transparency_changed = new.background_transparency != old.background_transparency;
        let flow_changed = new.item_flow != old.item_flow;
        let snap_changed = new.snap_dropped_icons != old.snap_dropped_icons;
        let arrangement_changed = new.auto_arrange_fences != old.auto_arrange_fences
            || new.auto_arrange_desktop != old.auto_arrange_desktop;
        let widgets_changed = new.widgets != old.widgets;
        // Size snapping changes geometry only; partial rows still use the full viewport.
        self.state.config.settings = new;
        if self.state.config.settings.desktop_dock_mode != old.desktop_dock_mode {
            self.resync_windows();
        }
        if widgets_changed {
            self.sync_widgets();
            self.refresh_widget_visuals();
        }
        self.refresh_language();
        self.state.mark_dirty();
        self.schedule_save();
        self.sync_peek_hotkey();
        if icons_changed {
            self.apply_icon_variant();
        }
        if transparency_changed {
            self.refresh_transparency();
        }
        if flow_changed || arrangement_changed {
            let hosts: Vec<_> = self.fences.keys().copied().collect();
            for host in hosts {
                self.apply_fence_view(host);
            }
        }
        if flow_changed {
            // 「图标排列方向」: every fence's cells refill in the new direction; refresh_all
            // requests the ownership pass that writes the members back.
            tracing::info!(
                flow = self.state.config.settings.item_flow.as_str(),
                "icon flow changed"
            );
            self.refresh_all();
        }
        if snap_changed || arrangement_changed {
            self.sync_native_hook();
            self.request_ownership();
        }
        if visual_changed {
            self.refresh_visuals(true);
        }
        if push_changed {
            // Pushed fences go back at once when it is switched off.
            self.reflow_pushed();
        }
        self.push_settings_state();
    }

    pub(super) fn refresh_language(&mut self) {
        let language = self
            .state
            .config
            .settings
            .language
            .resolve(pecofence_platform::locale::ui_language());
        if language == pecofence_core::i18n::language() {
            return;
        }
        pecofence_core::i18n::set_language(language);
        tracing::info!(language = language.tag(), "interface language changed");
        if let Some(host) = &self.settings {
            host.update_language();
        }
        for window in self
            .fences
            .values()
            .chain(self.resources.parked_fences.values())
        {
            window.redraw();
        }
        self.push_settings_state();
    }


}

#[cfg(test)]
mod transparency_tests {
    use super::*;

    #[test]
    fn preview_is_not_saved_until_commit_and_inheritance_survives_reload() {
        let mut state = crate::state::tests::test_state();
        let ids: Vec<_> = state
            .fences()
            .iter()
            .filter(|f| f.kind == FenceKind::Virtual)
            .map(|f| f.id)
            .collect();
        let [host, separate, inherited] = ids.as_slice() else {
            panic!("expected three test fences")
        };
        state.config.settings.background_transparency = 64;
        state.set_background_transparency(*host, Some(30));
        state.set_background_transparency(*separate, Some(47));
        assert!(state.save_if_dirty());
        let path = state.config_path_on_disk();
        let original =
            serde_json::to_value(pecofence_core::ConfigStore::parse_file(&path).unwrap()).unwrap();

        let draft = TransparencyPreview {
            global: Some(72),
            fences: HashMap::from([(*host, None)]),
        };
        assert_eq!(draft.effective(*host, Some(30), 64), 72);
        assert_eq!(draft.effective(*separate, Some(47), 64), 47);
        assert_eq!(draft.effective(*inherited, None, 64), 72);

        // A normal save may run while the preview is visible.
        state.mark_dirty();
        assert!(state.save_if_dirty());
        assert_eq!(
            serde_json::to_value(pecofence_core::ConfigStore::parse_file(&path).unwrap()).unwrap(),
            original
        );

        draft.commit(&mut state);
        assert!(state.save_if_dirty());
        let reloaded = pecofence_core::ConfigStore::parse_file(&path).unwrap();
        let transparency = |id| {
            reloaded
                .layouts
                .iter()
                .flat_map(|l| l.fences.iter())
                .find(|f| f.id == id)
                .unwrap()
                .appearance
                .as_ref()
                .and_then(|a| a.background_transparency)
        };
        assert_eq!(reloaded.settings.background_transparency, 72);
        assert_eq!(transparency(*host), None);
        assert_eq!(transparency(*separate), Some(47));
        assert_eq!(transparency(*inherited), None);
    }
}
