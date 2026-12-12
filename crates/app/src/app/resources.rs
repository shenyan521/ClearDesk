use super::*;
use pecofence_core::{clipboard::ClipboardSettings, tools::CaptureSettings};

// Each action has room to register replacements before releasing the previous keys.
pub(super) const CLIPBOARD_IDS: std::ops::Range<i32> = 100..104;
pub(super) const CAPTURE_IDS: std::ops::Range<i32> = 110..114;

#[derive(Default)]
pub(super) struct Resources {
    capture: super::capture::NativeCapture,
    shortcuts: Vec<(Hotkey, i32)>,
    recording: bool,
    clipboard_usage: crate::idle::RecentUse,
    clipboard_opens: u64,
    clipboard_archive: Option<std::thread::JoinHandle<std::result::Result<String, String>>>,
    pub(super) dock: Option<super::dock::DesktopDock>,
    pub(super) parked_fences: HashMap<FenceId, FenceWindow>,
}

fn clipboard_keys(settings: &ClipboardSettings) -> std::result::Result<Vec<Hotkey>, String> {
    let mut keys: Vec<_> = settings.shortcut().map_err(|error| error.to_string())?.into_iter().collect();
    let win_v = Hotkey::new(hotkey::mods::WIN, b'V' as u32);
    if settings.take_win_v && !keys.contains(&win_v) {
        keys.push(win_v);
    }
    Ok(keys)
}

/// Returns true only when the user has configured non-empty custom shortcuts inside SnowAir's
/// `capture/config.json` (`shortcutKey`). SnowAir ships with zero default shortcuts (ClearDesk
/// owns `Insert` and `PrintScreen`), so skipping eager SnowAir/Ling initialization avoids loading
/// WinRT/D2D/GDI capture subsystems and timers until the user actually takes a screenshot.
fn capture_has_custom_shortcuts(root: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(root.join("config.json")) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    val.get("shortcutKey")
        .and_then(|v| v.as_object())
        .is_some_and(|map| {
            map.values()
                .any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
        })
}

impl App {
    pub(super) fn configure_media(
        &mut self,
        capture: &CaptureSettings,
        clipboard: &ClipboardSettings,
    ) -> std::result::Result<(), String> {
        clipboard.validate()?;
        let clip_keys = clipboard_keys(clipboard)?;
        let reserved: Vec<_> = clip_keys.iter().map(|key| (*key, "剪贴板")).collect();
        capture.conflicts_with(&reserved)?;
        let wanted: Vec<_> = if self.resources.recording { Vec::new() } else {
            clip_keys.into_iter().map(|key| (key, CLIPBOARD_IDS))
                .chain(capture.shortcuts()?.into_iter().map(|key| (key, CAPTURE_IDS)))
                .collect()
        };
        let hwnd = self.control.hwnd();
        let previous = self.resources.shortcuts.clone();
        let mut added = Vec::new();
        let mut next = Vec::new();
        for (key, ids) in wanted {
            if let Some(binding) = previous.iter().find(|(old, id)| *old == key && ids.contains(id)) {
                next.push(*binding);
                continue;
            }
            let capture_key = ids == CAPTURE_IDS;
            let id = ids.into_iter().find(|id| {
                !previous.iter().chain(&next).any(|(_, used)| id == used)
            }).expect("two keys and two replacements per action");
            let register = if capture_key || key == Hotkey::new(hotkey::mods::WIN, b'V' as u32) {
                hotkey::register_capture
            } else {
                hotkey::register_priority
            };
            if !register(hwnd, id, key.mods | hotkey::mods::NOREPEAT, key.vk) {
                for id in added { hotkey::unregister(hwnd, id); }
                return Err(format!("无法注册快捷键 {key}，请检查是否与其他功能重复"));
            }
            added.push(id);
            next.push((key, id));
        }
        let panel_result = if let Some(panel) = &self.clipboard_panel {
            if clipboard != &self.state.config.settings.clipboard {
                panel.configure(clipboard_panel_settings(clipboard), self.theme_mode)
            } else {
                // A hotkey-only restore or a screenshot change must not wait on the panel.
                Ok(())
            }
        } else if clipboard.enabled {
            self.start_clipboard(clipboard)
        } else {
            Ok(())
        };
        if let Err(error) = panel_result {
            for id in added { hotkey::unregister(hwnd, id); }
            return Err(error);
        }
        for binding @ (_, id) in previous {
            if !next.contains(&binding) { hotkey::unregister(hwnd, id); }
        }
        self.resources.shortcuts = next;
        let capture_root = self.state.config_path_on_disk().with_file_name("capture");
        if capture.capture_enabled
            && !self.resources.recording
            && (self.resources.capture.is_initialized()
                || capture_has_custom_shortcuts(&capture_root))
        {
            if let Err(error) = self.prepare_capture() {
                tracing::warn!(%error, "capture initialization failed");
            }
        }
        self.resources.capture.shortcuts(capture.capture_enabled && !self.resources.recording);
        Ok(())
    }

    pub(super) fn restore_media_shortcuts(&mut self) {
        let settings = &self.state.config.settings;
        let (capture, clipboard) = (settings.tools.clone(), settings.clipboard.clone());
        if let Err(error) = self.configure_media(&capture, &clipboard) {
            self.settings_error(&error);
        }
    }

    pub(super) fn record_media_shortcuts(&mut self, recording: bool) {
        if recording == self.resources.recording { return; }
        self.resources.recording = recording;
        if recording { self.release_launcher(); }
        if recording {
            self.resources.capture.shortcuts(false);
            for (_, id) in self.resources.shortcuts.drain(..) { hotkey::unregister(self.control.hwnd(), id); }
        } else {
            self.restore_media_shortcuts();
            self.sync_launcher();
        }
    }

    fn start_clipboard(&mut self, settings: &ClipboardSettings) -> std::result::Result<(), String> {
        if self.clipboard_panel.is_some() { return Ok(()); }
        let root = self.state.config_path_on_disk().with_file_name("clipboard");
        let panel = cleardesk_clipboard::ClipboardHandle::start(
            root, clipboard_panel_settings(settings), self.theme_mode,
        )?;
        let hwnd = self.control.hwnd().0 as usize;
        panel.on_pause_changed(move || {
            window::post_message(HWND(hwnd as *mut _), crate::commands::WM_APP_CLIPBOARD_PAUSE, 0, 0);
        });
        panel.on_settings_requested(move || {
            window::post_message(HWND(hwnd as *mut _), crate::commands::WM_APP_CLIPBOARD_SETTINGS, 0, 0);
        });
        self.clipboard_panel = Some(panel);
        self.resources.clipboard_opens = 0;
        Ok(())
    }

    pub(super) fn sync_clipboard_pause(&mut self) {
        let Some(panel) = &self.clipboard_panel else { return };
        let paused = panel.acknowledge_pause();
        if paused == self.state.config.settings.clipboard.paused { return; }
        self.state.config.settings.clipboard.paused = paused;
        self.state.mark_dirty();
        self.state.save_if_dirty();
        self.push_settings_state();
        if self.state.is_dirty() {
            self.media_notice("剪贴板状态已更改，但未能保存到磁盘", true);
            self.schedule_save();
        }
    }

    pub(super) fn toggle_clipboard(&mut self, target: Option<cleardesk_clipboard::native::Target>) {
        let settings = self.state.config.settings.clipboard.clone();
        if let Err(error) = self.start_clipboard(&settings) {
            self.media_notice(&error, true);
            return;
        }
        if let Some(panel) = &self.clipboard_panel {
            if let Some(target) = target { panel.toggle_with_target(target); }
            else { panel.toggle(); }
        }
    }

    pub(super) fn toggle_clipboard_hotkey(&mut self, hotkey_id: i32) {
        let settings = self.state.config.settings.clipboard.clone();
        if let Err(error) = self.start_clipboard(&settings) {
            self.media_notice(&error, true);
            return;
        }
        let triggered = self
            .resources
            .shortcuts
            .iter()
            .find(|(_, id)| *id == hotkey_id)
            .map(|(key, _)| key.to_string());
        if let Some(panel) = &self.clipboard_panel {
            panel.toggle_with_hotkey(triggered);
        }
    }

    pub(super) fn open_clipboard_settings(&mut self) {
        self.open_settings();
        if let Some(host) = &self.settings { host.navigate_clipboard(); }
    }

    pub(super) fn clipboard_archive(&mut self, importing: bool) {
        if self.resources.clipboard_archive.is_some() {
            self.settings_error("正在处理剪贴板备份");
            return;
        }
        let owner = self.settings.as_ref().map(|h| h.hwnd());
        let path = if importing { pecofence_platform::filedialog::open_cbx(owner) }
                   else { pecofence_platform::filedialog::save_cbx(owner) };
        let path = match path {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => { self.settings_error(&error.to_string()); return; }
        };
        let settings = self.state.config.settings.clipboard.clone();
        if let Err(error) = self.start_clipboard(&settings) {
            self.settings_error(&error);
            return;
        }
        let Some(panel) = &self.clipboard_panel else { return; };
        let job = panel.archive_job(path, importing);
        let hwnd = self.control.hwnd().0 as usize;
        match std::thread::Builder::new().name("clipboard-archive".into()).spawn(move || {
            let result = job().map(|count| format!("已{} {count} 条剪贴板记录", if importing { "导入" } else { "导出" }));
            window::post_message(HWND(hwnd as *mut _), crate::commands::WM_APP_CLIPBOARD_ARCHIVE, 0, 0);
            result
        }) {
            Ok(worker) => {
                self.resources.clipboard_archive = Some(worker);
                self.settings_toast(if importing { "正在导入剪贴板备份…" } else { "正在导出剪贴板备份…" });
            }
            Err(error) => self.settings_error(&format!("无法启动备份任务：{error}")),
        }
    }

    pub(super) fn finish_clipboard_archive(&mut self) {
        if let Some(worker) = self.resources.clipboard_archive.take() {
            match worker.join() {
                Ok(Ok(message)) => self.settings_toast(&message),
                Ok(Err(error)) => self.settings_error(&error),
                Err(_) => self.settings_error("剪贴板备份任务异常退出"),
            }
        }
    }

    pub(super) fn request_capture(&mut self) {
        self.open_capture(false);
    }

    pub(super) fn open_capture(&mut self, from_hotkey: bool) {

        if !self.state.config.settings.tools.capture_enabled {
            return;
        }
        if let Err(error) = self.prepare_capture().and_then(|()| self.resources.capture.begin(from_hotkey)) {
            self.media_notice(&format!("无法打开截图：{error}"), true);
        }
    }

    fn prepare_capture(&mut self) -> std::result::Result<(), String> {
        let was_init = self.resources.capture.is_initialized();
        let root = self.state.config_path_on_disk().with_file_name("capture");
        self.resources.capture.init(&root)?;
        if !was_init {
            self.resources.capture.shortcuts(
                self.state.config.settings.tools.capture_enabled && !self.resources.recording,
            );
        }
        Ok(())
    }

    pub(super) fn open_capture_settings(&mut self) {
        self.open_settings();
        if let Some(host) = &self.settings { host.navigate_capture(); }
    }

    pub(super) fn embed_capture_settings(&mut self) {
        let Some(parent) = self.settings.as_ref().map(|host| host.hwnd()) else { return; };
        if let Err(error) = self.prepare_capture().and_then(|()| self.resources.capture.embed_settings(parent)) {
            self.media_notice(&format!("无法打开截图设置：{error}"), true);
        }
    }

    fn media_notice(&self, text: &str, error: bool) {
        if self.settings.is_some() {
            if error { self.settings_error(text); } else { self.settings_toast(text); }
        }
        if let Some(tray) = &self.tray { tray.show_info("ClearDesk", text, error); }
    }

    pub(super) fn release_idle_resources(&mut self) {
        if self.resources.clipboard_archive.is_some() { return; }
        let Some(panel) = &self.clipboard_panel else { return; };
        let now = Instant::now();
        let count = panel.open_count();
        for _ in 0..count.saturating_sub(self.resources.clipboard_opens).min(2) {
            self.resources.clipboard_usage.begin(now);
        }
        self.resources.clipboard_opens = count;
        if self.state.config.settings.clipboard.enabled || panel.has_active_ui_surface() {
            self.resources.clipboard_usage.active();
        } else {
            self.resources.clipboard_usage.finish(now);
            if self.resources.clipboard_usage.expired(now) { self.clipboard_panel = None; }
        }
    }

    pub(super) fn stop_optional_resources(&mut self) {
        self.finish_clipboard_archive();
        self.resources.capture.shutdown();
        self.clipboard_panel = None;
        for (_, id) in self.resources.shortcuts.drain(..) { hotkey::unregister(self.control.hwnd(), id); }
    }
}

pub(super) fn clipboard_panel_settings(settings: &ClipboardSettings) -> ClipboardSettings {
    // ClearDesk owns OS-level hotkey registration; ClipboardX uses `hotkey` only as UI label and hold-check.
    settings.clone()
}
