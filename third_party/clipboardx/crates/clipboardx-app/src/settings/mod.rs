use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use clipboardx_core::detect_default_ditto_db_path;
use clipboardx_model::{
    AppConfig, CapsuleExpandTrigger, ClipboardPayload, HotkeyTriggerMode, LayoutSpec, Locale,
    PasteActionMode, PlatformBridge, RgbHex, SettingsTab, ThemeId, ThemeMode, WindowBlurBehavior,
    WindowPopupPosition,
};
use clipboardx_ocr::InstalledOcrPlugin;
use clipboardx_platform::{
    CapturedHotkeyEvent, DesktopSessionDiagnostics, HotkeyCaptureGuard, is_own_process_foreground,
    is_reserved_system_hotkey, list_running_desktop_apps, open_external_url, reveal_file_in_os,
    start_hotkey_capture,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    PathPromptOptions, Render, SharedString, Subscription, Window, div, px,
};
use rust_i18n::t;

use crate::icons::{AppIcon, app_icon, brand_app_icon, input_shield, was_blind_drag_consumed};
use crate::state::{AppRuntime, HotkeySlot, StorageBreakdown};
use crate::theme::{
    ThemePalette, hex_to_hsla, mono_font_family, parse_hex_str_hsla, sync_component_theme,
    ui_font_family, ui_weight_bold,
};


const KEEP_DAYS_OPTIONS: &[u32] = &[7, 30, 90, 365, 0];
const MAX_ITEMS_OPTIONS: &[u32] = &[500, 2000, 5000, 10000, 0];
const MAX_MB_OPTIONS: &[u64] = &[10, 20, 50, 100];
const UI_SCALE_PRESETS: &[u16] = &[100, 115, 125, 140];
const PIN_OPACITY_PRESETS: &[u8] = &[100, 90, 80];
const CUSTOM_SURFACE_PRESETS: &[&str] = &["#F3F1EC", "#E8F0E8", "#EAEEF3", "#121826", "#1E2025"];
const CUSTOM_ACCENT_PRESETS: &[&str] = &[
    "#475569", "#5B7FA6", "#4D8B74", "#B07D56", "#7C6FA6", "#B86B77",
];

#[inline]
fn spx(ui_scale: f32, base: f32) -> f32 {
    ((base * ui_scale) * 2.0).round() / 2.0
}

type CloseCallback = Rc<dyn Fn(&mut Window, &mut App)>;
type SegmentClickHandler = Rc<dyn Fn(&gpui_kit::ClickEvent, &mut Window, &mut App)>;

struct CustomColorRowSpec<'a> {
    key: &'static str,
    title: &'a str,
    subtitle: &'a str,
    presets: &'static [&'static str],
    active_hex: Option<&'a str>,
    input: &'a Entity<InputState>,
    is_surface: bool,
}

/// Borderless 680x420 settings center (dark & light tonal hierarchy):
/// 164px calm left navigation rail + spacious `bg/surface` content pane with soft `bg/window` groups.
pub struct SettingsView {
    runtime: Rc<AppRuntime>,
    on_close: CloseCallback,
    focus_handle: FocusHandle,
    pub active_tab: SettingsTab,
    palette: ThemePalette,
    blacklist_input: Entity<InputState>,
    blacklist_adding: bool,
    running_apps: Vec<String>,
    recording_hotkey: Option<HotkeySlot>,
    hotkey_capture_guard: Option<HotkeyCaptureGuard>,
    hotkey_capture_epoch: u64,
    hotkey_error: Option<String>,
    storage_status: Option<(String, bool)>,
    ocr_status: Option<String>,
    cached_total_count: u64,
    cached_storage_usage: StorageBreakdown,
    cached_ditto_path: Option<PathBuf>,
    ditto_importing: bool,
    cached_ocr_plugins: Vec<InstalledOcrPlugin>,
    cached_session_diag: DesktopSessionDiagnostics,
    #[allow(dead_code)]
    surface_hex_input: Entity<InputState>,
    accent_hex_input: Entity<InputState>,
    custom_color_error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SettingsView {
    pub fn new(
        runtime: Rc<AppRuntime>,
        on_close: CloseCallback,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        sync_component_theme(&palette, Some(window), cx);

        let focus_handle = cx.focus_handle();
        let blacklist_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("settings.privacy.blacklist_placeholder").to_string())
        });
        let init_surface = cfg.custom_surface_hex.clone().unwrap_or_default();
        let init_accent = cfg.custom_accent_hex.clone().unwrap_or_default();
        let surface_hex_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("#F3F1EC");
            if !init_surface.is_empty() {
                st.set_value(init_surface, window, cx);
            }
            st
        });
        let accent_hex_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("#475569");
            if !init_accent.is_empty() {
                st.set_value(init_accent, window, cx);
            }
            st
        });

        let sub = cx.subscribe_in(&blacklist_input, window, |this, state, ev, win, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let raw = state.read(cx).value().to_string();
                let trimmed = raw.trim().to_owned();
                if !trimmed.is_empty() {
                    this.runtime.update_config(|cfg| {
                        if !cfg
                            .app_blacklist
                            .iter()
                            .any(|x| x.eq_ignore_ascii_case(&trimmed))
                        {
                            cfg.app_blacklist.push(trimmed);
                        }
                    });
                    state.update(cx, |s, cx| s.set_value("", win, cx));
                    this.blacklist_adding = false;
                    cx.notify();
                }
            }
        });
        let sub_surface_hex =
            cx.subscribe_in(&surface_hex_input, window, |this, _state, ev, win, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_surface_hex_input(win, cx);
                }
            });
        let sub_accent_hex =
            cx.subscribe_in(&accent_hex_input, window, |this, _state, ev, win, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.apply_accent_hex_input(win, cx);
                }
            });

        let cached_session_diag = runtime.session_diagnostics();

        Self {
            runtime,
            on_close,
            focus_handle,
            active_tab: SettingsTab::General,
            palette,
            blacklist_input,
            blacklist_adding: false,
            running_apps: Vec::new(),
            recording_hotkey: None,
            hotkey_capture_guard: None,
            hotkey_capture_epoch: 0,
            hotkey_error: None,
            storage_status: None,
            ocr_status: None,
            cached_total_count: 0,
            cached_storage_usage: StorageBreakdown::default(),
            cached_ditto_path: detect_default_ditto_db_path(),
            ditto_importing: false,
            cached_ocr_plugins: Vec::new(),
            cached_session_diag,
            surface_hex_input,
            accent_hex_input,
            custom_color_error: None,
            _subscriptions: vec![sub, sub_surface_hex, sub_accent_hex],
        }
    }

    fn apply_surface_hex_input(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let raw = self.surface_hex_input.read(cx).value().trim().to_owned();
        if raw.is_empty() {
            self.custom_color_error = None;
            self.runtime.update_config(|c| c.custom_surface_hex = None);
            cx.notify();
            return;
        }
        if let Some(hex) = RgbHex::parse_hex(&raw) {
            let normalized = hex.to_hex_string();
            self.custom_color_error = None;
            self.surface_hex_input
                .update(cx, |s, cx| s.set_value(normalized.clone(), window, cx));
            self.runtime
                .update_config(|c| c.custom_surface_hex = Some(normalized));
        } else {
            self.custom_color_error =
                Some(t!("settings.appearance.custom_hex_invalid").to_string());
        }
        cx.notify();
    }

    fn apply_accent_hex_input(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let raw = self.accent_hex_input.read(cx).value().trim().to_owned();
        if raw.is_empty() {
            self.custom_color_error = None;
            self.runtime.update_config(|c| c.custom_accent_hex = None);
            cx.notify();
            return;
        }
        if let Some(hex) = RgbHex::parse_hex(&raw) {
            let normalized = hex.to_hex_string();
            self.custom_color_error = None;
            self.accent_hex_input
                .update(cx, |s, cx| s.set_value(normalized.clone(), window, cx));
            self.runtime
                .update_config(|c| c.custom_accent_hex = Some(normalized));
        } else {
            self.custom_color_error =
                Some(t!("settings.appearance.custom_hex_invalid").to_string());
        }
        cx.notify();
    }

    pub fn focus_self(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Refreshes disk/DB metrics for the currently active tab outside VSync animation frames.
    pub fn refresh_active_tab_metrics(&mut self) {
        self.refresh_tab_metrics(self.active_tab);
    }

    /// Switches the settings center to `tab`, clearing any transient inline form state.
    pub fn select_tab(&mut self, tab: SettingsTab, cx: &mut Context<'_, Self>) {
        self.active_tab = tab;
        self.storage_status = None;
        self.ocr_status = None;
        self.blacklist_adding = false;
        self.stop_hotkey_recording();
        self.hotkey_error = None;
        self.refresh_tab_metrics(tab);
        cx.notify();
    }

    fn refresh_tab_metrics(&mut self, tab: SettingsTab) {
        match tab {
            SettingsTab::StorageBackup => {
                self.cached_total_count = self.runtime.service.total_count().unwrap_or(0);
                self.cached_storage_usage = self.runtime.storage_breakdown();
                self.cached_ditto_path = detect_default_ditto_db_path();
            }
            SettingsTab::OcrPlugins => {
                self.cached_ocr_plugins = self.runtime.list_ocr_plugins();
            }
            SettingsTab::AboutUpdates => {
                self.cached_session_diag = self.runtime.session_diagnostics();
            }
            _ => {}
        }
    }

    /// Updates the rendered theme palette smoothly during the 280ms theme cross-fade.
    pub fn set_animated_palette(&mut self, palette: ThemePalette, cx: &mut Context<'_, Self>) {
        self.palette = palette;
        cx.notify();
    }

    pub fn refresh_locale_placeholders(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.blacklist_input.update(cx, |state, cx| {
            state.set_placeholder(
                t!("settings.privacy.blacklist_placeholder").to_string(),
                window,
                cx,
            );
        });
        cx.notify();
    }

    fn has_active_ime_composition(&self, window: &mut Window, cx: &mut App) -> bool {
        for input in [&self.blacklist_input] {
            if input.update(cx, |s, cx| {
                gpui_kit::EntityInputHandler::marked_text_range(s, window, cx).is_some()
            }) {
                return true;
            }
        }
        false
    }

    fn stop_hotkey_recording(&mut self) {
        self.recording_hotkey = None;
        self.hotkey_capture_guard = None;
        self.hotkey_capture_epoch = self.hotkey_capture_epoch.wrapping_add(1);
    }

    fn begin_hotkey_recording(
        &mut self,
        slot: HotkeySlot,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.hotkey_error = None;
        if self.recording_hotkey == Some(slot) {
            self.stop_hotkey_recording();
            self.focus_self(window, cx);
            cx.notify();
            return;
        }

        self.stop_hotkey_recording();
        self.recording_hotkey = Some(slot);
        self.focus_self(window, cx);

        match start_hotkey_capture() {
            Ok(Some(guard)) => {
                self.hotkey_capture_guard = Some(guard);
                let epoch = self.hotkey_capture_epoch;
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(20))
                            .await;
                        let keep_running = this
                            .update(cx, |view, cx| {
                                if view.hotkey_capture_epoch != epoch {
                                    return false;
                                }
                                let Some(active_slot) = view.recording_hotkey else {
                                    view.stop_hotkey_recording();
                                    return false;
                                };
                                if !is_own_process_foreground() {
                                    view.stop_hotkey_recording();
                                    cx.notify();
                                    return false;
                                }
                                let mut captured = None;
                                if let Some(guard) = view.hotkey_capture_guard.as_ref() {
                                    while let Some(ev) = guard.try_recv() {
                                        captured = Some(ev);
                                    }
                                } else {
                                    return false;
                                }
                                if let Some(ev) = captured {
                                    view.apply_captured_hotkey_event(active_slot, ev);
                                    cx.notify();
                                }
                                view.recording_hotkey.is_some()
                                    && view.hotkey_capture_guard.is_some()
                            })
                            .unwrap_or(false);
                        if !keep_running {
                            break;
                        }
                    }
                })
                .detach();
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    "Windows hotkey capture hook unavailable, falling back to window keydown: {err}"
                );
            }
        }

        cx.notify();
    }

    fn apply_captured_hotkey_event(&mut self, slot: HotkeySlot, event: CapturedHotkeyEvent) {
        match event {
            CapturedHotkeyEvent::Cancelled => {
                self.stop_hotkey_recording();
                self.hotkey_error = None;
            }
            CapturedHotkeyEvent::MissingModifier => {
                self.hotkey_error =
                    Some(t!("settings.general.hotkey_err_missing_modifier").to_string());
            }
            CapturedHotkeyEvent::ReservedBlocked(spec) => {
                self.stop_hotkey_recording();
                self.hotkey_error =
                    Some(t!("settings.general.hotkey_err_reserved", hotkey = spec).to_string());
            }
            CapturedHotkeyEvent::Unsupported(raw) => {
                self.hotkey_error =
                    Some(t!("settings.general.hotkey_err_unsupported", key = raw).to_string());
            }
            CapturedHotkeyEvent::Captured(spec) => {
                // Release the capture hook before registering the new runtime hotkey/hook.
                self.stop_hotkey_recording();
                if is_reserved_system_hotkey(&spec) {
                    self.hotkey_error =
                        Some(t!("settings.general.hotkey_err_reserved", hotkey = spec).to_string());
                    return;
                }
                match self.runtime.update_hotkey(slot, spec) {
                    Ok(()) => {
                        self.hotkey_error = None;
                    }
                    Err(err) => {
                        self.hotkey_error = Some(
                            t!("settings.general.hotkey_err_conflict", reason = err).to_string(),
                        );
                    }
                }
            }
        }
    }

    fn handle_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.has_active_ime_composition(window, cx) {
            return;
        }

        if let Some(slot) = self.recording_hotkey {
            if self.hotkey_capture_guard.is_some() {
                cx.stop_propagation();
                return;
            }
            let key = ev.keystroke.key.as_str();
            if key == "escape" {
                self.stop_hotkey_recording();
                self.hotkey_error = None;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            match format_recorded_hotkey(&ev.keystroke) {
                RecordedHotkeyOutcome::IgnoreModifierOnly => {
                    cx.stop_propagation();
                }
                RecordedHotkeyOutcome::MissingModifier => {
                    self.hotkey_error =
                        Some(t!("settings.general.hotkey_err_missing_modifier").to_string());
                    cx.notify();
                    cx.stop_propagation();
                }
                RecordedHotkeyOutcome::Unsupported(raw) => {
                    self.hotkey_error =
                        Some(t!("settings.general.hotkey_err_unsupported", key = raw).to_string());
                    cx.notify();
                    cx.stop_propagation();
                }
                RecordedHotkeyOutcome::Valid(spec) => {
                    self.apply_captured_hotkey_event(slot, CapturedHotkeyEvent::Captured(spec));
                    cx.notify();
                    cx.stop_propagation();
                }
            }
            return;
        }

        if ev.keystroke.key.as_str() == "escape" {
            if self.blacklist_adding {
                self.blacklist_adding = false;
                self.focus_self(window, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
            (self.on_close)(window, cx);
            cx.stop_propagation();
        }
    }

    fn open_blacklist_app_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.privacy.blacklist_browse_prompt").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                let name = stem.trim().to_owned();
                if !name.is_empty() {
                    let _ = this.update(cx, |view, cx| {
                        view.runtime.update_config(|cfg| {
                            if !cfg
                                .app_blacklist
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(&name))
                            {
                                cfg.app_blacklist.push(name.clone());
                            }
                        });
                        view.blacklist_adding = false;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    #[allow(dead_code)]
    fn open_ocr_zip_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.ocr.choose_zip_prompt").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    let path_str = path.to_string_lossy();
                    match view.runtime.install_ocr_plugin(&path_str, None) {
                        Ok(p) => {
                            view.ocr_status = Some(
                                t!(
                                    "settings.ocr.installed_ok",
                                    name = p.manifest.name,
                                    version = p.manifest.version
                                )
                                .to_string(),
                            );
                            view.cached_ocr_plugins = view.runtime.list_ocr_plugins();
                        }
                        Err(err) => {
                            view.ocr_status = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_cbx_export_picker(&mut self, cx: &mut Context<'_, Self>) {
        let backup_dir = self.runtime.backup_dir();
        let rx = cx.prompt_for_new_path(&backup_dir, Some("clipboardx-backup.cbx"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update(cx, |view, cx| {
                    match view.runtime.export_cbx(&path) {
                        Ok(stats) => {
                            view.storage_status = Some((
                                t!(
                                    "settings.storage.cbx_export_ok",
                                    clips = stats.history_exported,
                                    groups = stats.groups_exported
                                )
                                .to_string(),
                                false,
                            ));
                        }
                        Err(err) => {
                            view.storage_status = Some((err.to_string(), true));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_cbx_import_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.storage.cbx_choose_import").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    match view.runtime.import_cbx(&path) {
                        Ok(stats) => {
                            view.storage_status = Some((
                                t!(
                                    "settings.storage.cbx_import_ok",
                                    imported = stats.history_imported,
                                    skipped = stats.history_skipped_duplicates
                                )
                                .to_string(),
                                false,
                            ));
                            view.refresh_tab_metrics(SettingsTab::StorageBackup);
                        }
                        Err(err) => {
                            view.storage_status = Some((err.to_string(), true));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn run_ditto_import(&mut self, path: PathBuf, cx: &mut Context<'_, Self>) {
        if self.ditto_importing {
            return;
        }
        self.ditto_importing = true;
        self.storage_status = Some((t!("settings.storage.ditto_importing").to_string(), false));
        cx.notify();

        let service = self.runtime.service.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { clipboardx_core::import_ditto_database(service.store(), &path) },
                )
                .await;
            let _ = this.update(cx, |view, cx| {
                view.ditto_importing = false;
                match result {
                    Ok(stats) => {
                        view.storage_status = Some((
                            t!(
                                "settings.storage.ditto_import_ok",
                                imported = stats.imported_items,
                                groups = stats.groups_created,
                                skipped = stats.skipped_duplicates
                            )
                            .to_string(),
                            false,
                        ));
                        view.refresh_tab_metrics(SettingsTab::StorageBackup);
                        view.runtime
                            .notify_ui(crate::state::UiEvent::HistoryUpdated);
                    }
                    Err(err) => {
                        view.storage_status = Some((err.to_string(), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_ditto_import_picker(&mut self, cx: &mut Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                t!("settings.storage.ditto_choose_prompt").to_string(),
            )),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.run_ditto_import(path, cx);
                });
            }
        })
        .detach();
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if self.recording_hotkey.is_some() && !window.is_window_active() {
            self.stop_hotkey_recording();
        }
        let palette = self.palette.clone();
        let cfg = self.runtime.snapshot_config();

        let (title, content) = match self.active_tab {
            SettingsTab::General => (
                t!("settings.general.title").to_string(),
                self.render_general(&cfg, &palette, cx),
            ),
            SettingsTab::Appearance => (
                t!("settings.appearance.title").to_string(),
                self.render_appearance(&cfg, &palette, cx),
            ),
            SettingsTab::Privacy => (
                t!("settings.privacy.title").to_string(),
                self.render_privacy(&cfg, &palette, cx),
            ),
            SettingsTab::StorageBackup => (
                t!("settings.storage.title").to_string(),
                self.render_storage_backup(&cfg, &palette, cx),
            ),
            SettingsTab::OcrPlugins => (
                t!("settings.ocr.title").to_string(),
                self.render_ocr_plugins(&cfg, &palette, cx),
            ),
            SettingsTab::AboutUpdates => (
                t!("settings.about.title").to_string(),
                self.render_about(&cfg, &palette, cx),
            ),
        };

        let rt_zh = Rc::clone(&self.runtime);
        let rt_en = Rc::clone(&self.runtime);
        let ui_scale = cfg.ui_scale_factor();
        let nav_width = cfg.scaled_settings_nav_width();

        div()
            .id("settings-root")
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::handle_capture_key_down))
            .size_full()
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .p(px(8.0))
            .flex()
            .gap(px(8.0))
            .overflow_hidden()
            // Left navigation rail (scales proportionally with global UI scale)
            .child(
                div()
                    .w(px(nav_width))
                    .h_full()
                    .flex_shrink_0()
                    .pt(px(10.0))
                    .px(px(6.0))
                    .pb(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .id("settings-nav-brand-drag")
                            .pl(px(8.0))
                            .pb(px(12.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(brand_app_icon(spx(ui_scale, 22.0)))
                            .child(
                                div()
                                    .text_size(px(spx(ui_scale, 13.0)))
                                    .line_height(px(spx(ui_scale, 16.0)))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .child("ClearDesk"),
                            ),
                    )
                    .children(SettingsTab::ALL.iter().copied().map(|tab| {
                        let active = self.active_tab == tab;
                        let show_new_badge = false;
                        div()
                            .id(SharedString::from(format!(
                                "settings-nav-{}",
                                tab.i18n_key()
                            )))
                            .cursor_pointer()
                            .w_full()
                            .h(px(spx(ui_scale, 30.0)))
                            .rounded(px(8.0))
                            .bg(if active {
                                palette.bg_selected
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .text_size(px(spx(ui_scale, 12.0)))
                            .line_height(px(spx(ui_scale, 16.0)))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                palette.accent_blue
                            } else {
                                palette.text_secondary
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !was_blind_drag_consumed() && this.active_tab != tab {
                                    this.select_tab(tab, cx);
                                }
                            }))
                            .child(t!(tab.i18n_key()).to_string())
                            .when(show_new_badge, |el| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(99.0))
                                        .bg(palette.accent_green_soft)
                                        .font_family(mono_font_family())
                                        .text_size(px(8.0))
                                        .line_height(px(11.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.accent_green)
                                        .child(t!("settings.about.nav_new_badge").to_string()),
                                )
                            })
                    }))
                    .child(div().id("settings-nav-drag-spacer").flex_1().w_full())
                    .child(
                        div()
                            .w_full()
                            .h(px(28.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_surface)
                            .p(px(3.0))
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .child(lang_pill(
                                "lang-zh",
                                "中文",
                                cfg.locale == Locale::ZhCn,
                                &palette,
                                cx.listener(move |this, _, win, cx| {
                                    rt_zh.update_config(|c| c.locale = Locale::ZhCn);
                                    this.refresh_locale_placeholders(win, cx);
                                }),
                            ))
                            .child(lang_pill(
                                "lang-en",
                                "EN",
                                cfg.locale == Locale::EnUs,
                                &palette,
                                cx.listener(move |this, _, win, cx| {
                                    rt_en.update_config(|c| c.locale = Locale::EnUs);
                                    this.refresh_locale_placeholders(win, cx);
                                }),
                            )),
                    ),
            )
            // Right Clean Content Surface (bg/surface, r=12, pad=[18,22,16,22])
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .rounded(px(LayoutSpec::RIGHT_SURFACE_RADIUS))
                    .bg(palette.bg_surface)
                    .pt(px(18.0))
                    .px(px(22.0))
                    .pb(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .overflow_hidden()
                    // Single-line minimal header
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("settings-header-drag-title")
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(15.0))
                                    .line_height(px(20.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .truncate()
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id("settings-back-btn")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .size(px(26.0))
                                    .rounded(px(7.0))
                                    .bg(gpui_kit::transparent_black())
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, _| {
                                        crate::icons::reset_blind_drag_click_guard();
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if !was_blind_drag_consumed() {
                                            (this.on_close)(window, cx);
                                        }
                                    }))
                                    .child(app_icon(AppIcon::Close, 13.0, palette.text_secondary)),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-content-scroll")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .child(div().w_full().child(content)),
                    ),
            )
    }
}

impl SettingsView {
    /// Renders General, Hotkeys, and Floating Capsule settings.
    fn render_general(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_blur = Rc::clone(&self.runtime);
        let rt_cap_trig = Rc::clone(&self.runtime);
        let rt_edge_snap = Rc::clone(&self.runtime);
        let rt_trig = Rc::clone(&self.runtime);
        let rt_paste = Rc::clone(&self.runtime);
        let rt_remember = Rc::clone(&self.runtime);
        let rt_smooth = Rc::clone(&self.runtime);
        let rt_reset_hk = Rc::clone(&self.runtime);

        div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .child(section_header(
                "全局快捷键",
                Some(
                    div()
                        .id("settings-reset-hotkeys")
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .hover(|s| s.text_color(palette.accent_blue))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !was_blind_drag_consumed() {
                                this.stop_hotkey_recording();
                                this.hotkey_error = rt_reset_hk.reset_default_hotkeys().err();
                                cx.notify();
                            }
                        }))
                        .child(t!("settings.general.reset_hotkeys").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 14.0, 8.0, palette)
                    .child(interactive_hotkey_row(
                        "hotkey-row-toggle",
                        &t!("settings.general.hotkeys_toggle"),
                        &cfg.toggle_hotkey,
                        self.recording_hotkey == Some(HotkeySlot::Toggle),
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_hotkey_recording(HotkeySlot::Toggle, window, cx);
                        }),
                    ))
                    .child(interactive_hotkey_row(
                        "hotkey-row-compact",
                        &t!("settings.general.hotkeys_compact"),
                        &cfg.compact_hotkey,
                        self.recording_hotkey == Some(HotkeySlot::Compact),
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_hotkey_recording(HotkeySlot::Compact, window, cx);
                        }),
                    ))
                    .child(interactive_hotkey_row(
                        "hotkey-row-pause",
                        &t!("settings.general.hotkeys_pause"),
                        &cfg.pause_hotkey,
                        self.recording_hotkey == Some(HotkeySlot::Pause),
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.begin_hotkey_recording(HotkeySlot::Pause, window, cx);
                        }),
                    ))
                    .when_some(self.hotkey_error.clone(), |el, err| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .text_color(palette.accent_red)
                                .child(err),
                        )
                    })
                    .when(self.runtime.is_hotkey_hook_active(), |el| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .text_color(palette.text_muted)
                                .child(
                                    t!("settings.general.hotkey_system_hook_active").to_string(),
                                ),
                        )
                    }),
            )
            .child(section_header(
                &t!("settings.general.hotkey_mode"),
                None,
                palette,
            ))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.general.mode_hybrid").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::SmartHybrid,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_trig);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.hotkey_trigger_mode = HotkeyTriggerMode::SmartHybrid
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.mode_toggle").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::Toggle,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_trig);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.hotkey_trigger_mode = HotkeyTriggerMode::Toggle
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.mode_hold").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::HoldToPeek,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_trig.update_config(|c| {
                                c.hotkey_trigger_mode = HotkeyTriggerMode::HoldToPeek
                            });
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .child(section_header(
                &t!("settings.general.popup_position"),
                Some(
                    div()
                        .text_size(px(9.5))
                        .line_height(px(13.0))
                        .text_color(palette.text_muted)
                        .child(t!("settings.general.popup_position_hint").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .child(div().w_full().flex().items_stretch().gap(px(7.0)).children(
                WindowPopupPosition::ALL.iter().copied().map(|pos| {
                    let active = cfg.popup_position == pos;
                    let rt_pos = Rc::clone(&self.runtime);
                    div()
                        .id(SharedString::from(format!("popup-pos-{}", pos.i18n_key())))
                        .cursor_pointer()
                        .flex_1()
                        .min_w_0()
                        .rounded(px(9.0))
                        .bg(if active {
                            palette.bg_selected
                        } else {
                            palette.bg_window
                        })
                        .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                        .px(px(10.0))
                        .py(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if !was_blind_drag_consumed() {
                                rt_pos.update_config(|c| c.popup_position = pos);
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if active {
                                            palette.accent_blue
                                        } else {
                                            palette.text_primary
                                        })
                                        .child(t!(pos.i18n_key()).to_string()),
                                )
                                .child(div().size(px(6.5)).flex_shrink_0().rounded(px(99.0)).bg(
                                    if active {
                                        palette.accent_blue
                                    } else {
                                        palette.bg_elevated
                                    },
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(9.5))
                                .line_height(px(13.0))
                                .text_color(if active {
                                    palette.text_secondary
                                } else {
                                    palette.text_muted
                                })
                                .child(t!(pos.desc_i18n_key()).to_string()),
                        )
                }),
            ))
            .child(section_header(
                &t!("settings.general.blur_behavior"),
                None,
                palette,
            ))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.general.blur_capsule").to_string(),
                        cfg.blur_behavior == WindowBlurBehavior::DockRightCapsule,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_blur);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.blur_behavior = WindowBlurBehavior::DockRightCapsule
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.blur_auto_hide").to_string(),
                        cfg.blur_behavior == WindowBlurBehavior::AutoHide,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_blur
                                .update_config(|c| c.blur_behavior = WindowBlurBehavior::AutoHide);
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .when(
                cfg.blur_behavior == WindowBlurBehavior::DockRightCapsule,
                |el| {
                    el.child(section_header(
                        &t!("settings.general.capsule_trigger"),
                        None,
                        palette,
                    ))
                    .child(clean_segment_bar(
                        palette.bg_code,
                        vec![
                            (
                                t!("settings.general.capsule_trigger_hover").to_string(),
                                cfg.capsule_expand_trigger == CapsuleExpandTrigger::Hover,
                                Rc::new(cx.listener({
                                    let rt = Rc::clone(&rt_cap_trig);
                                    move |_, _, _, cx| {
                                        rt.update_config(|c| {
                                            c.capsule_expand_trigger = CapsuleExpandTrigger::Hover
                                        });
                                        cx.notify();
                                    }
                                })),
                            ),
                            (
                                t!("settings.general.capsule_trigger_click").to_string(),
                                cfg.capsule_expand_trigger == CapsuleExpandTrigger::Click,
                                Rc::new(cx.listener(move |_, _, _, cx| {
                                    rt_cap_trig.update_config(|c| {
                                        c.capsule_expand_trigger = CapsuleExpandTrigger::Click
                                    });
                                    cx.notify();
                                })),
                            ),
                        ],
                        palette,
                    ))
                },
            )
            .child(section_header(
                &t!("settings.general.pin_sticker_title"),
                Some(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(palette.bg_elevated)
                        .font_family(mono_font_family())
                        .text_size(px(9.5))
                        .line_height(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(if cfg!(target_os = "macos") {
                            "Cmd + T"
                        } else {
                            "Ctrl + T"
                        })
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 14.0, 10.0, palette)
                    .child(clean_toggle_row(
                        "toggle-pin-dblclick",
                        &t!("settings.general.pin_dblclick_close"),
                        &t!("settings.general.pin_dblclick_close_sub"),
                        cfg.pin_double_click_close,
                        palette,
                        cx.listener({
                            let rt = Rc::clone(&self.runtime);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.pin_double_click_close = !c.pin_double_click_close;
                                });
                                cx.notify();
                            }
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-pin-hide-panel",
                        &t!("settings.general.pin_hide_panel"),
                        &t!("settings.general.pin_hide_panel_sub"),
                        cfg.pin_hide_panel_after_pin,
                        palette,
                        cx.listener({
                            let rt = Rc::clone(&self.runtime);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.pin_hide_panel_after_pin = !c.pin_hide_panel_after_pin;
                                });
                                cx.notify();
                            }
                        }),
                    ))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.5))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .line_height(px(15.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(
                                                t!("settings.general.pin_default_opacity")
                                                    .to_string(),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(9.5))
                                            .line_height(px(13.0))
                                            .text_color(palette.text_muted)
                                            .child(
                                                t!("settings.general.pin_default_opacity_sub")
                                                    .to_string(),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .children(PIN_OPACITY_PRESETS.iter().copied().map(|pct| {
                                        let sel = cfg.pin_default_opacity_percent == pct;
                                        let rt = Rc::clone(&self.runtime);
                                        div()
                                            .id(SharedString::from(format!("pin-opacity-{pct}")))
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .bg(if sel {
                                                palette.accent_blue_soft
                                            } else {
                                                palette.bg_elevated
                                            })
                                            .hover(|s| if sel { s } else { s.bg(palette.bg_hover) })
                                            .font_family(mono_font_family())
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(if sel {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if sel {
                                                palette.accent_blue
                                            } else {
                                                palette.text_secondary
                                            })
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    rt.update_config(|c| {
                                                        c.pin_default_opacity_percent = pct;
                                                    });
                                                    cx.notify();
                                                }
                                            }))
                                            .child(format!("{pct}%"))
                                    })),
                            ),
                    ),
            )
            .child(
                soft_group(10.0, 14.0, 10.0, palette)
                    .child(clean_toggle_row(
                        "toggle-edge-snap",
                        &t!("settings.general.auto_edge_snap"),
                        &t!("settings.general.auto_edge_snap_sub"),
                        cfg.auto_edge_snap,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_edge_snap.update_config(|c| c.auto_edge_snap = !c.auto_edge_snap);
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-paste-auto",
                        "单击条目直接粘贴",
                        "左键单击立即粘贴至原焦点窗口，关闭后仅写入剪贴板",
                        cfg.paste_mode == PasteActionMode::AutoPaste,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_paste.update_config(|c| {
                                c.paste_mode = if c.paste_mode == PasteActionMode::AutoPaste {
                                    PasteActionMode::CopyOnly
                                } else {
                                    PasteActionMode::AutoPaste
                                };
                            });
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-remember-compact",
                        &t!("settings.general.remember_compact"),
                        &t!("settings.general.remember_compact_sub"),
                        cfg.remember_compact_mode,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_remember.update_config(|c| {
                                c.remember_compact_mode = !c.remember_compact_mode;
                            });
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-smooth-morph",
                        &t!("settings.general.smooth_morph"),
                        &t!("settings.general.smooth_morph_sub"),
                        cfg.smooth_collapse_animation,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_smooth.update_config(|c| {
                                c.smooth_collapse_animation = !c.smooth_collapse_animation;
                            });
                            cx.notify();
                        }),
                    ))
                    .child(clean_toggle_row(
                        "toggle-hide-fav-all",
                        &t!("settings.general.hide_favorites_in_all"),
                        &t!("settings.general.hide_favorites_in_all_sub"),
                        cfg.hide_favorites_in_all,
                        palette,
                        cx.listener({
                            let rt_hide_fav = Rc::clone(&self.runtime);
                            move |_, _, _, cx| {
                                rt_hide_fav.update_config(|c| {
                                    c.hide_favorites_in_all = !c.hide_favorites_in_all;
                                });
                                cx.notify();
                            }
                        }),
                    )),
            )
            .into_any_element()
    }

    /// Renders Appearance and dual-theme selection settings.
    fn render_appearance(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_mode = Rc::clone(&self.runtime);
        let rt_dark_1 = Rc::clone(&self.runtime);
        let rt_dark_2 = Rc::clone(&self.runtime);
        let rt_light_1 = Rc::clone(&self.runtime);
        let rt_light_2 = Rc::clone(&self.runtime);
        let rt_vib = Rc::clone(&self.runtime);

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.appearance.mode_system").to_string(),
                        cfg.theme_mode == ThemeMode::System,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_mode);
                            move |_, _, _, cx| {
                                rt.update_config(|c| c.theme_mode = ThemeMode::System);
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.appearance.mode_dark").to_string(),
                        cfg.theme_mode == ThemeMode::AlwaysDark,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_mode);
                            move |_, _, _, cx| {
                                rt.update_config(|c| c.theme_mode = ThemeMode::AlwaysDark);
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.appearance.mode_light").to_string(),
                        cfg.theme_mode == ThemeMode::AlwaysLight,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_mode.update_config(|c| c.theme_mode = ThemeMode::AlwaysLight);
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .child(section_header(
                &t!("settings.appearance.dark_palette"),
                None,
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .child(theme_preview_card(
                                ThemeId::ZedOneDark,
                                "Dark",
                                ThemeSwatch::from_theme_id(ThemeId::ZedOneDark),
                                cfg.dark_theme == ThemeId::ZedOneDark,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_dark_1.update_config(|c| c.dark_theme = ThemeId::ZedOneDark);
                                    cx.notify();
                                }),
                            ))
                            .child(theme_preview_card(
                                ThemeId::CatppuccinMocha,
                                "Mocha",
                                ThemeSwatch::from_theme_id(ThemeId::CatppuccinMocha),
                                cfg.dark_theme == ThemeId::CatppuccinMocha,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_dark_2
                                        .update_config(|c| c.dark_theme = ThemeId::CatppuccinMocha);
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .child(theme_preview_card(
                                ThemeId::MinimalLight,
                                "Light",
                                ThemeSwatch::from_theme_id(ThemeId::MinimalLight),
                                cfg.light_theme == ThemeId::MinimalLight,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_light_1
                                        .update_config(|c| c.light_theme = ThemeId::MinimalLight);
                                    cx.notify();
                                }),
                            ))
                            .child(theme_preview_card(
                                ThemeId::CatppuccinLatte,
                                "Latte",
                                ThemeSwatch::from_theme_id(ThemeId::CatppuccinLatte),
                                cfg.light_theme == ThemeId::CatppuccinLatte,
                                palette,
                                cx.listener(move |_, _, _, cx| {
                                    rt_light_2.update_config(|c| {
                                        c.light_theme = ThemeId::CatppuccinLatte
                                    });
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(section_header(
                &t!("settings.appearance.ui_scale"),
                Some(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_blue)
                        .child(format!(
                            "{:.0} × {:.0} px",
                            cfg.scaled_dual_width(),
                            cfg.scaled_window_height()
                        ))
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 12.0, 8.0, palette).child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(div().flex().items_center().gap(px(5.0)).children(
                            UI_SCALE_PRESETS.iter().copied().map(|pct| {
                                let active = cfg.normalized_ui_scale_percent() == pct;
                                let rt_scale = Rc::clone(&self.runtime);
                                div()
                                    .id(SharedString::from(format!("ui-scale-preset-{pct}")))
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(if active {
                                        palette.accent_blue_soft
                                    } else {
                                        palette.bg_elevated
                                    })
                                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                                    .font_family(mono_font_family())
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active {
                                        palette.accent_blue
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if !was_blind_drag_consumed() {
                                            rt_scale.update_config(|c| c.ui_scale_percent = pct);
                                            cx.notify();
                                        }
                                    }))
                                    .child(format!("{pct}%"))
                            }),
                        ))
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id("ui-scale-dec")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(palette.bg_elevated)
                                        .hover(|s| s.bg(palette.bg_hover))
                                        .font_family(mono_font_family())
                                        .text_size(px(11.0))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .on_click(cx.listener({
                                            let rt_dec = Rc::clone(&self.runtime);
                                            move |_, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    rt_dec.update_config(|c| {
                                                        c.ui_scale_percent =
                                                            AppConfig::step_ui_scale(
                                                                c.normalized_ui_scale_percent(),
                                                                -(AppConfig::UI_SCALE_STEP as i16),
                                                            );
                                                    });
                                                    cx.notify();
                                                }
                                            }
                                        }))
                                        .child("−"),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(palette.bg_code)
                                        .font_family(mono_font_family())
                                        .text_size(px(10.5))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("{}%", cfg.normalized_ui_scale_percent())),
                                )
                                .child(
                                    div()
                                        .id("ui-scale-inc")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(palette.bg_elevated)
                                        .hover(|s| s.bg(palette.bg_hover))
                                        .font_family(mono_font_family())
                                        .text_size(px(11.0))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.text_secondary)
                                        .on_click(cx.listener({
                                            let rt_inc = Rc::clone(&self.runtime);
                                            move |_, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    rt_inc.update_config(|c| {
                                                        c.ui_scale_percent =
                                                            AppConfig::step_ui_scale(
                                                                c.normalized_ui_scale_percent(),
                                                                AppConfig::UI_SCALE_STEP as i16,
                                                            );
                                                    });
                                                    cx.notify();
                                                }
                                            }
                                        }))
                                        .child("+"),
                                ),
                        ),
                ),
            )
            .child(section_header(
                &t!("settings.appearance.custom_colors_title"),
                None,
                palette,
            ))
            .child(
                soft_group(11.0, 12.0, 11.0, palette)
                    .child(self.render_custom_color_row(
                        CustomColorRowSpec {
                            key: "surface",
                            title: &t!("settings.appearance.custom_surface"),
                            subtitle: &t!("settings.appearance.custom_surface_sub"),
                            presets: CUSTOM_SURFACE_PRESETS,
                            active_hex: cfg.custom_surface_hex.as_deref(),
                            input: &self.surface_hex_input,
                            is_surface: true,
                        },
                        palette,
                        cx,
                    ))
                    .child(self.render_custom_color_row(
                        CustomColorRowSpec {
                            key: "accent",
                            title: &t!("settings.appearance.custom_accent"),
                            subtitle: &t!("settings.appearance.custom_accent_sub"),
                            presets: CUSTOM_ACCENT_PRESETS,
                            active_hex: cfg.custom_accent_hex.as_deref(),
                            input: &self.accent_hex_input,
                            is_surface: false,
                        },
                        palette,
                        cx,
                    )),
            )
            .child(if let Some(err) = &self.custom_color_error {
                div()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(palette.accent_amber_soft)
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_size(px(10.0))
                    .line_height(px(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_red)
                    .child(err.clone())
            } else {
                div()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(palette.accent_green_soft)
                    .px(px(10.0))
                    .py(px(6.0))
                    .text_size(px(9.5))
                    .line_height(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_green)
                    .child(t!("settings.appearance.custom_wcag_hint").to_string())
            })
            .child(soft_group(10.0, 14.0, 8.0, palette).child(clean_toggle_row(
                "toggle-vibrancy",
                "系统原生毛玻璃",
                "Mica / Vibrancy · 全站 0px 零描边色阶分层",
                cfg.window_vibrancy,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_vib.update_config(|c| c.window_vibrancy = !c.window_vibrancy);
                    cx.notify();
                }),
            )))
            .into_any_element()
    }

    fn render_custom_color_row(
        &self,
        spec: CustomColorRowSpec<'_>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let is_surface = spec.is_surface;
        let preview_dot_color =
            spec.active_hex
                .and_then(parse_hex_str_hsla)
                .unwrap_or(if is_surface {
                    palette.bg_window
                } else {
                    palette.accent_blue
                });
        let is_default = spec.active_hex.is_none();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(px(14.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(spec.title.to_owned()),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .truncate()
                                    .child(spec.subtitle.to_owned()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .w(px(92.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_input)
                                    .px(px(6.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .size(px(10.0))
                                            .flex_shrink_0()
                                            .rounded(px(99.0))
                                            .bg(preview_dot_color),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .font_family(mono_font_family())
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .child(input_shield(
                                                SharedString::from(format!(
                                                    "custom-hex-shield-{}",
                                                    spec.key
                                                )),
                                                Input::new(spec.input)
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .focus_bordered(false)
                                                    .text_size(px(10.0))
                                                    .into_any_element(),
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "custom-hex-apply-{}",
                                        spec.key
                                    )))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(palette.accent_blue_soft)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_blue)
                                    .on_click(cx.listener(move |this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            if is_surface {
                                                this.apply_surface_hex_input(win, cx);
                                            } else {
                                                this.apply_accent_hex_input(win, cx);
                                            }
                                        }
                                    }))
                                    .child(t!("settings.appearance.custom_apply").to_string()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "custom-hex-reset-{}",
                                        spec.key
                                    )))
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(move |this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.custom_color_error = None;
                                            if is_surface {
                                                this.surface_hex_input
                                                    .update(cx, |s, cx| s.set_value("", win, cx));
                                                this.runtime
                                                    .update_config(|c| c.custom_surface_hex = None);
                                            } else {
                                                this.accent_hex_input
                                                    .update(cx, |s, cx| s.set_value("", win, cx));
                                                this.runtime
                                                    .update_config(|c| c.custom_accent_hex = None);
                                            }
                                            cx.notify();
                                        }
                                    }))
                                    .child(t!("settings.appearance.custom_reset").to_string()),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.5))
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "custom-swatch-def-{}",
                                spec.key
                            )))
                            .cursor_pointer()
                            .size(px(22.0))
                            .rounded(px(99.0))
                            .bg(if is_default {
                                palette.accent_blue_soft
                            } else {
                                palette.bg_elevated
                            })
                            .hover(|s| s.bg(palette.bg_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(8.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_default {
                                palette.accent_blue
                            } else {
                                palette.text_secondary
                            })
                            .on_click(cx.listener(move |this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.custom_color_error = None;
                                    if is_surface {
                                        this.surface_hex_input
                                            .update(cx, |s, cx| s.set_value("", win, cx));
                                        this.runtime.update_config(|c| c.custom_surface_hex = None);
                                    } else {
                                        this.accent_hex_input
                                            .update(cx, |s, cx| s.set_value("", win, cx));
                                        this.runtime.update_config(|c| c.custom_accent_hex = None);
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(t!("settings.appearance.custom_default_short").to_string()),
                    )
                    .children(spec.presets.iter().copied().map(|hex_str| {
                        let selected = spec
                            .active_hex
                            .is_some_and(|cur| cur.eq_ignore_ascii_case(hex_str));
                        let dot_color = parse_hex_str_hsla(hex_str).unwrap_or(palette.accent_blue);
                        div()
                            .id(SharedString::from(format!(
                                "custom-swatch-{}-{}",
                                spec.key, hex_str
                            )))
                            .cursor_pointer()
                            .size(px(22.0))
                            .rounded(px(99.0))
                            .bg(if selected {
                                palette.accent_blue_soft
                            } else {
                                palette.bg_elevated
                            })
                            .hover(|s| s.bg(palette.bg_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(move |this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.custom_color_error = None;
                                    let hex_owned = hex_str.to_owned();
                                    if is_surface {
                                        this.surface_hex_input.update(cx, |s, cx| {
                                            s.set_value(hex_owned.clone(), win, cx)
                                        });
                                        this.runtime.update_config(|c| {
                                            c.custom_surface_hex = Some(hex_owned);
                                        });
                                    } else {
                                        this.accent_hex_input.update(cx, |s, cx| {
                                            s.set_value(hex_owned.clone(), win, cx)
                                        });
                                        this.runtime.update_config(|c| {
                                            c.custom_accent_hex = Some(hex_owned);
                                        });
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(div().size(px(14.0)).rounded(px(99.0)).bg(dot_color))
                    })),
            )
            .into_any_element()
    }

    /// Renders clipboard privacy settings.
    fn render_privacy(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_conf = Rc::clone(&self.runtime);
        div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .child(
                soft_group(10.0, 14.0, 10.0, palette).child(clean_toggle_row(
                    "toggle-ignore-confidential",
                    &t!("settings.privacy.ignore_confidential"),
                    &t!("settings.privacy.ignore_confidential_sub"),
                    cfg.ignore_confidential_clipboard,
                    palette,
                    cx.listener(move |_, _, _, cx| {
                        rt_conf.update_config(|c| {
                            c.ignore_confidential_clipboard = !c.ignore_confidential_clipboard
                        });
                        cx.notify();
                    }),
                )),
            )
            .child(section_header(
                "忽略应用黑名单",
                Some(
                    div()
                        .id("bl-toggle-add-btn")
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_blue)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if !was_blind_drag_consumed() {
                                this.blacklist_adding = !this.blacklist_adding;
                                if this.blacklist_adding {
                                    this.running_apps = list_running_desktop_apps();
                                    let fh = this.blacklist_input.read(cx).focus_handle(cx);
                                    window.focus(&fh, cx);
                                }
                                cx.notify();
                            }
                        }))
                        .child("+ 选择应用")
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(10.0, 12.0, 8.0, palette)
                    .when(self.blacklist_adding, |el| {
                        let available_apps: Vec<String> = self
                            .running_apps
                            .iter()
                            .filter(|app| {
                                !cfg.app_blacklist
                                    .iter()
                                    .any(|b| b.eq_ignore_ascii_case(app))
                            })
                            .cloned()
                            .collect();
                        el.child(
                            div()
                                .w_full()
                                .rounded(px(8.0))
                                .bg(palette.bg_surface)
                                .p(px(8.0))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .h(px(24.0))
                                                .rounded(px(6.0))
                                                .bg(palette.bg_window)
                                                .px(px(8.0))
                                                .flex()
                                                .items_center()
                                                .child(input_shield(
                                                    "bl-input-shield",
                                                    Input::new(&self.blacklist_input)
                                                        .appearance(false)
                                                        .bordered(false)
                                                        .focus_bordered(false)
                                                        .text_size(px(10.0))
                                                        .into_any_element(),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .id("bl-browse-app-btn")
                                                .cursor_pointer()
                                                .flex_shrink_0()
                                                .h(px(24.0))
                                                .px(px(8.0))
                                                .rounded(px(6.0))
                                                .bg(palette.bg_window)
                                                .hover(|s| s.bg(palette.bg_hover))
                                                .flex()
                                                .items_center()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette.accent_blue)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if !was_blind_drag_consumed() {
                                                        this.open_blacklist_app_picker(cx);
                                                    }
                                                }))
                                                .child(
                                                    t!("settings.privacy.blacklist_browse_app")
                                                        .to_string(),
                                                ),
                                        ),
                                )
                                .when(!available_apps.is_empty(), |el| {
                                    el.child(
                                        div().w_full().flex().flex_wrap().gap(px(5.0)).children(
                                            available_apps.into_iter().take(12).enumerate().map(
                                                |(idx, app)| {
                                                    let rt_add = Rc::clone(&self.runtime);
                                                    let app_add = app.clone();
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "bl-pick-{idx}"
                                                        )))
                                                        .cursor_pointer()
                                                        .px(px(7.0))
                                                        .py(px(3.0))
                                                        .rounded(px(6.0))
                                                        .bg(palette.bg_window)
                                                        .hover(|s| s.bg(palette.bg_selected))
                                                        .text_size(px(10.0))
                                                        .text_color(palette.text_primary)
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if was_blind_drag_consumed() {
                                                                    return;
                                                                }
                                                                let name = app_add.clone();
                                                                rt_add.update_config(|c| {
                                                                    if !c.app_blacklist.iter().any(
                                                                        |x| {
                                                                            x.eq_ignore_ascii_case(
                                                                                &name,
                                                                            )
                                                                        },
                                                                    ) {
                                                                        c.app_blacklist.push(name);
                                                                    }
                                                                });
                                                                this.blacklist_adding = false;
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child(format!("+ {app}"))
                                                },
                                            ),
                                        ),
                                    )
                                }),
                        )
                    })
                    .child(div().w_full().flex().flex_wrap().gap(px(6.0)).children(
                        cfg.app_blacklist.iter().enumerate().map(|(idx, app)| {
                            let app_cmp = app.clone();
                            let rt_rm = Rc::clone(&self.runtime);
                            div()
                                .id(SharedString::from(format!("bl-chip-{idx}")))
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(palette.bg_surface)
                                .hover(|s| s.bg(palette.bg_hover))
                                .text_size(px(10.5))
                                .line_height(px(13.0))
                                .text_color(palette.text_primary)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    if !was_blind_drag_consumed() {
                                        rt_rm.update_config(|c| {
                                            c.app_blacklist.retain(|item| item != &app_cmp);
                                        });
                                        cx.notify();
                                    }
                                }))
                                .child(format!("{app} ×"))
                        }),
                    )),
            )
            .into_any_element()
    }

    /// Renders storage usage and plaintext `.cbx` backups.
    fn render_storage_backup(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let count = self.cached_total_count;
        let usage = self.cached_storage_usage;
        let total = usage.total_bytes().max(1) as f32;
        let db_ratio = (usage.db_bytes as f32 / total).clamp(0.08, 0.84);
        let blob_ratio = (usage.blobs_bytes as f32 / total).clamp(0.04, 0.84);
        let thumb_ratio = (usage.thumbs_bytes as f32 / total).clamp(0.04, 0.84);
        let sum_ratio = db_ratio + blob_ratio + thumb_ratio;
        let (db_pct, blob_pct, thumb_pct) = (
            db_ratio / sum_ratio,
            blob_ratio / sum_ratio,
            thumb_ratio / sum_ratio,
        );

        let rt_prune = Rc::clone(&self.runtime);
        let rt_days = Rc::clone(&self.runtime);
        let rt_items = Rc::clone(&self.runtime);
        let rt_mb = Rc::clone(&self.runtime);
        let retention = cfg.retention.clone();
        let current_mb = (cfg.retention.max_item_bytes / (1024 * 1024)).max(1);

        div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .child(section_header(
                &t!("settings.storage.total_usage"),
                Some(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_blue)
                        .child(format!(
                            "{} · {}",
                            format_bytes(usage.total_bytes()),
                            t!("search.count_items", count = count)
                        ))
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                soft_group(12.0, 14.0, 9.0, palette)
                    .child({
                        let segments: Vec<(f32, gpui_kit::Hsla)> = [
                            (
                                usage.db_bytes > 0 || usage.total_bytes() == 0,
                                db_pct,
                                palette.accent_blue,
                            ),
                            (usage.blobs_bytes > 0, blob_pct, palette.accent_purple),
                            (usage.thumbs_bytes > 0, thumb_pct, palette.accent_green),
                        ]
                        .into_iter()
                        .filter(|(show, _, _)| *show)
                        .map(|(_, pct, color)| (pct, color))
                        .collect();
                        let seg_count = segments.len();
                        let mut bar = div()
                            .w_full()
                            .h(px(7.0))
                            .rounded(px(999.0))
                            .bg(palette.bg_surface)
                            .overflow_hidden()
                            .flex()
                            .gap(px(2.0));
                        for (idx, (pct, color)) in segments.into_iter().enumerate() {
                            let is_first = idx == 0;
                            let is_last = idx + 1 == seg_count;
                            let mut seg = div()
                                .w(gpui_kit::relative(pct))
                                .min_w(px(8.0))
                                .h_full()
                                .bg(color)
                                .rounded(px(2.0));
                            if is_first && is_last {
                                seg = seg.rounded(px(999.0));
                            } else if is_first {
                                seg = seg.rounded_l(px(999.0));
                            } else if is_last {
                                seg = seg.rounded_r(px(999.0));
                            }
                            bar = bar.child(seg);
                        }
                        bar
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.0))
                            .child(storage_legend_dot(
                                palette.accent_blue,
                                &t!(
                                    "settings.storage.legend_db",
                                    size = format_bytes(usage.db_bytes)
                                ),
                                palette,
                            ))
                            .child(storage_legend_dot(
                                palette.accent_purple,
                                &t!(
                                    "settings.storage.legend_blobs",
                                    size = format_bytes(usage.blobs_bytes)
                                ),
                                palette,
                            ))
                            .child(storage_legend_dot(
                                palette.accent_green,
                                &t!(
                                    "settings.storage.legend_thumbs",
                                    size = format_bytes(usage.thumbs_bytes)
                                ),
                                palette,
                            )),
                    ),
            )
            .child(section_header(
                &t!("settings.storage.retention_title"),
                Some(
                    div()
                        .id("settings-prune-now")
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .hover(|s| s.text_color(palette.text_primary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !was_blind_drag_consumed() {
                                let removed =
                                    rt_prune.service.prune_retention(&retention).unwrap_or(0);
                                this.storage_status = Some((
                                    t!("settings.storage.pruned_msg", count = removed).to_string(),
                                    false,
                                ));
                                this.refresh_tab_metrics(SettingsTab::StorageBackup);
                                rt_prune.notify_ui(crate::state::UiEvent::HistoryUpdated);
                                cx.notify();
                            }
                        }))
                        .child(t!("settings.storage.prune_now").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(8.0))
                    .child(retention_selector_cell(
                        "ret-days",
                        &t!("settings.storage.keep_days_label"),
                        &if cfg.retention.max_days == 0 {
                            t!("settings.storage.keep_days_never").to_string()
                        } else {
                            t!(
                                "settings.storage.keep_days_val",
                                days = cfg.retention.max_days
                            )
                            .to_string()
                        },
                        cfg.retention.max_days == 0,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_days.update_config(|c| {
                                c.retention.max_days =
                                    next_cycle(KEEP_DAYS_OPTIONS, c.retention.max_days);
                            });
                            cx.notify();
                        }),
                    ))
                    .child(retention_selector_cell(
                        "ret-items",
                        &t!("settings.storage.max_items_label"),
                        &if cfg.retention.max_items == 0 {
                            t!("settings.storage.max_items_unlimited").to_string()
                        } else {
                            t!(
                                "settings.storage.max_items_val",
                                items = format_thousands(cfg.retention.max_items)
                            )
                            .to_string()
                        },
                        cfg.retention.max_items == 0,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_items.update_config(|c| {
                                c.retention.max_items =
                                    next_cycle(MAX_ITEMS_OPTIONS, c.retention.max_items);
                            });
                            cx.notify();
                        }),
                    ))
                    .child(retention_selector_cell(
                        "ret-mb",
                        &t!("settings.storage.max_size_label"),
                        &t!("settings.storage.max_size_val", mb = current_mb),
                        false,
                        palette,
                        cx.listener(move |_, _, _, cx| {
                            rt_mb.update_config(|c| {
                                let mb = next_cycle(
                                    MAX_MB_OPTIONS,
                                    (c.retention.max_item_bytes / (1024 * 1024)).max(1),
                                );
                                c.retention.max_item_bytes = mb * 1024 * 1024;
                            });
                            cx.notify();
                        }),
                    )),
            )
            .child({
                let data_dir_str = self.runtime.data_dir().to_string_lossy().into_owned();
                let dir_for_open = data_dir_str.clone();
                let dir_for_copy = data_dir_str.clone();
                let rt_copy = Rc::clone(&self.runtime);
                soft_group(10.0, 12.0, 6.0, palette)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(t!("settings.storage.data_dir_title").to_string()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("settings-copy-data-dir")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(palette.bg_elevated)
                                            .hover(|s| s.bg(palette.bg_hover))
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.text_secondary)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    let payload = ClipboardPayload::Text {
                                                        plain: dir_for_copy.clone(),
                                                    };
                                                    let _ = PlatformBridge::write_clipboard(
                                                        rt_copy.platform.as_ref(),
                                                        &payload,
                                                    );
                                                    this.storage_status = Some((
                                                        t!("settings.storage.path_copied_msg")
                                                            .to_string(),
                                                        false,
                                                    ));
                                                    cx.notify();
                                                }
                                            }))
                                            .child(
                                                t!("settings.storage.copy_path_btn").to_string(),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("settings-open-data-dir")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(palette.accent_blue_soft)
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.accent_blue)
                                            .on_click(move |_, _, _| {
                                                if !was_blind_drag_consumed() {
                                                    let _ = reveal_file_in_os(&dir_for_open);
                                                }
                                            })
                                            .child(t!("settings.storage.open_dir_btn").to_string()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(palette.bg_code)
                            .font_family(mono_font_family())
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(data_dir_str),
                    )
            })
            .child(section_header(
                &t!("settings.storage.cbx_title"),
                None,
                palette,
            ))
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(palette.text_muted)
                    .child(t!("settings.storage.cbx_sub").to_string()),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("settings-cbx-export")
                            .cursor_pointer()
                            .flex_1()
                            .h(px(32.0))
                            .rounded(px(8.0))
                            .bg(palette.accent_blue)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent_on_primary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !was_blind_drag_consumed() {
                                    this.open_cbx_export_picker(cx);
                                }
                            }))
                            .child(t!("settings.storage.cbx_export").to_string()),
                    )
                    .child(
                        div()
                            .id("settings-cbx-import")
                            .cursor_pointer()
                            .flex_1()
                            .h(px(32.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_elevated)
                            .hover(|s| s.bg(palette.bg_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !was_blind_drag_consumed() {
                                    this.open_cbx_import_picker(cx);
                                }
                            }))
                            .child(t!("settings.storage.cbx_import").to_string()),
                    ),
            )
            .child({
                let detected_ditto = self.cached_ditto_path.clone();
                let is_importing = self.ditto_importing;
                soft_group(10.0, 12.0, 8.0, palette)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(15.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(t!("settings.storage.ditto_title").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(14.0))
                                    .text_color(palette.text_muted)
                                    .child(t!("settings.storage.ditto_sub").to_string()),
                            ),
                    )
                    .when_some(detected_ditto.as_ref(), |el, path| {
                        el.child(
                            div()
                                .w_full()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(palette.accent_green_soft)
                                .text_size(px(9.5))
                                .line_height(px(13.0))
                                .text_color(palette.accent_green)
                                .truncate()
                                .child(
                                    t!(
                                        "settings.storage.ditto_detected_hint",
                                        path = path.to_string_lossy()
                                    )
                                    .to_string(),
                                ),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when_some(detected_ditto, |row, path| {
                                row.child(
                                    div()
                                        .id("settings-ditto-quick-import")
                                        .when(!is_importing, |el| el.cursor_pointer())
                                        .flex_1()
                                        .h(px(30.0))
                                        .rounded(px(7.0))
                                        .bg(if is_importing {
                                            palette.bg_selected
                                        } else {
                                            palette.accent_blue
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(10.5))
                                        .line_height(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if is_importing {
                                            palette.accent_blue
                                        } else {
                                            palette.accent_on_primary
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if !is_importing && !was_blind_drag_consumed() {
                                                this.run_ditto_import(path.clone(), cx);
                                            }
                                        }))
                                        .child(
                                            t!("settings.storage.ditto_quick_import_btn")
                                                .to_string(),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id("settings-ditto-choose-import")
                                    .when(!is_importing, |el| el.cursor_pointer())
                                    .flex_1()
                                    .h(px(30.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| {
                                        if is_importing {
                                            s
                                        } else {
                                            s.bg(palette.bg_hover)
                                        }
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.5))
                                    .line_height(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !is_importing && !was_blind_drag_consumed() {
                                            this.open_ditto_import_picker(cx);
                                        }
                                    }))
                                    .child(t!("settings.storage.ditto_choose_btn").to_string()),
                            ),
                    )
            })
            .when_some(self.storage_status.clone(), |el, (msg, is_err)| {
                el.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(if is_err {
                            palette.accent_red
                        } else {
                            palette.accent_green
                        })
                        .truncate()
                        .child(msg),
                )
            })
            .into_any_element()
    }

    /// Renders built-in in-process native OCR settings (zero external worker processes).
    fn render_ocr_plugins(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_ocr = Rc::clone(&self.runtime);
        let native_badge_name = self.runtime.native_ocr_short_name();

        let engine_group = soft_group(12.0, 14.0, 12.0, palette).child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(16.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(t!("settings.ocr.auto_native").to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(14.0))
                                .text_color(palette.text_muted)
                                .truncate()
                                .child("进程内按需调用系统原生 OCR，关闭时也可在图片预览中随时手动点击识别"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.accent_green)
                                .child(format!("{native_badge_name} · 就绪")),
                        )
                        .child(toggle_switch(
                            "toggle-auto-ocr",
                            cfg.auto_ocr_native,
                            palette,
                            cx.listener(move |_, _, _, cx| {
                                rt_ocr.update_config(|c| c.auto_ocr_native = !c.auto_ocr_native);
                                cx.notify();
                            }),
                        )),
                ),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(section_header("识别引擎", None, palette))
            .child(engine_group)
            .child(
                div()
                    .pt(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .size(px(6.0))
                            .rounded(px(999.0))
                            .bg(palette.accent_green),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.text_muted)
                            .child("进程内按需离线识别 · 零子进程 · 零云端上传"),
                    ),
            )
            .into_any_element()
    }

    /// Renders the local ClearDesk About page.
    fn render_about(
        &self,
        _cfg: &AppConfig,
        palette: &ThemePalette,
        _cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let diag = &self.cached_session_diag;

        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .w_full()
                    .rounded(px(11.0))
                    .bg(palette.bg_window)
                    .px(px(14.0))
                    .py(px(12.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(11.0))
                            .min_w_0()
                            .flex_1()
                            .child(brand_app_icon(36.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(14.0))
                                                    .line_height(px(18.0))
                                                    .font_weight(ui_weight_bold())
                                                    .text_color(palette.text_primary)
                                                    .child("ClearDesk"),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono_font_family())
                                                    .text_size(px(10.5))
                                                    .line_height(px(14.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(palette.accent_blue)
                                                    .child(format!(
                                                        "v{} · ClearDesk 内置版",
                                                        env!("CARGO_PKG_VERSION")
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .line_height(px(14.0))
                                            .text_color(palette.text_muted)
                                            .truncate()
                                            .child(t!("settings.about.tagline").to_string()),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(9.0))
                    .bg(palette.accent_green_soft)
                    .px(px(12.0))
                    .py(px(9.0))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .size(px(6.0))
                            .flex_shrink_0()
                            .rounded(px(999.0))
                            .bg(palette.accent_green),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent_green)
                            .child("静态集成于 ClearDesk 主程序 · 100% 纯离线 · 零独立进程 · 零 Electron/WebView"),
                    ),
            )
            .child(section_header(
                &format!(
                    "{} · {}",
                    t!("settings.about.oss_title"),
                    diag.display_label
                ),
                Some(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_purple)
                        .child("MIT License")
                        .into_any_element(),
                ),
                palette,
            ))
            .into_any_element()
    }
}

fn section_header(label: &str, right: Option<AnyElement>, palette: &ThemePalette) -> AnyElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(10.0))
                .line_height(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .when_some(right, |el, node| el.child(node))
        .into_any_element()
}

fn soft_group(pad_y: f32, pad_x: f32, gap: f32, palette: &ThemePalette) -> gpui_kit::Div {
    div()
        .w_full()
        .rounded(px(LayoutSpec::SETTINGS_CARD_RADIUS))
        .bg(palette.bg_code)
        .px(px(pad_x))
        .py(px(pad_y))
        .flex()
        .flex_col()
        .gap(px(gap))
}

fn lang_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .h(px(22.0))
        .rounded(px(6.0))
        .bg(if active {
            palette.bg_selected
        } else {
            gpui_kit::transparent_black()
        })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(10.5))
        .line_height(px(14.0))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active {
            palette.accent_blue
        } else {
            palette.text_muted
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(label)
        .into_any_element()
}

fn interactive_hotkey_row(
    id: &'static str,
    label: &str,
    combo: &str,
    recording: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let pill_text = if recording {
        t!("settings.general.hotkey_press_prompt").to_string()
    } else {
        combo.replace('+', " + ")
    };
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(palette.text_primary)
                .child(label.to_owned()),
        )
        .child(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .bg(if recording {
                    palette.accent_blue_soft
                } else {
                    palette.bg_elevated
                })
                .hover(|s| if recording { s } else { s.bg(palette.bg_hover) })
                .font_family(mono_font_family())
                .text_size(px(10.0))
                .line_height(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if recording {
                    palette.accent_blue
                } else {
                    palette.text_primary
                })
                .child(pill_text),
        )
        .into_any_element()
}

fn clean_segment_bar(
    track_bg: gpui_kit::Hsla,
    items: Vec<(String, bool, SegmentClickHandler)>,
    palette: &ThemePalette,
) -> AnyElement {
    div()
        .w_full()
        .rounded(px(8.0))
        .bg(track_bg)
        .p(px(3.0))
        .flex()
        .items_center()
        .gap(px(3.0))
        .children(
            items
                .into_iter()
                .enumerate()
                .map(|(idx, (label, active, cb))| {
                    div()
                        .id(SharedString::from(format!("clean-seg-{idx}-{label}")))
                        .cursor_pointer()
                        .flex_1()
                        .py(px(5.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(if active {
                            palette.bg_selected
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            palette.accent_blue
                        } else {
                            palette.text_secondary
                        })
                        .on_click(move |ev, win, cx| {
                            if !was_blind_drag_consumed() {
                                cb(ev, win, cx);
                            }
                        })
                        .child(label)
                }),
        )
        .into_any_element()
}

#[allow(dead_code)]
fn channel_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(if active {
            palette.bg_selected
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
        .flex()
        .items_center()
        .justify_center()
        .font_family(mono_font_family())
        .text_size(px(10.0))
        .line_height(px(13.0))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active {
            palette.accent_blue
        } else {
            palette.text_secondary
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(label)
        .into_any_element()
}

fn toggle_switch(
    id: &'static str,
    enabled: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .w(px(32.0))
        .h(px(18.0))
        .flex_shrink_0()
        .rounded(px(999.0))
        .bg(if enabled {
            palette.accent_blue
        } else {
            palette.bg_elevated
        })
        .p(px(2.0))
        .flex()
        .items_center()
        .justify_end()
        .when(!enabled, |el| el.justify_start())
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(
            div()
                .size(px(14.0))
                .rounded(px(999.0))
                .bg(gpui_kit::rgb(0xFFFFFF)),
        )
        .into_any_element()
}

fn clean_toggle_row(
    id: &'static str,
    label: &str,
    sublabel: &str,
    enabled: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .truncate()
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(14.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(sublabel.to_owned()),
                ),
        )
        .child(
            div()
                .w(px(32.0))
                .h(px(18.0))
                .flex_shrink_0()
                .rounded(px(999.0))
                .bg(if enabled {
                    palette.accent_blue
                } else {
                    palette.bg_elevated
                })
                .p(px(2.0))
                .flex()
                .items_center()
                .justify_end()
                .when(!enabled, |el| el.justify_start())
                .child(
                    div()
                        .size(px(14.0))
                        .rounded(px(999.0))
                        .bg(gpui_kit::rgb(0xFFFFFF)),
                ),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
struct ThemeSwatch {
    bg: RgbHex,
    pane: RgbHex,
    accent: RgbHex,
}

impl ThemeSwatch {
    const fn from_theme_id(id: ThemeId) -> Self {
        let tokens = id.tokens();
        Self {
            bg: tokens.bg_window,
            pane: tokens.bg_surface,
            accent: tokens.accent_blue,
        }
    }
}

fn theme_preview_card(
    id: ThemeId,
    tag: &'static str,
    swatch: ThemeSwatch,
    active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "theme-card-{}",
            id.display_name()
        )))
        .cursor_pointer()
        .flex_1()
        .rounded(px(LayoutSpec::SETTINGS_CARD_RADIUS))
        .bg(if active {
            palette.bg_selected
        } else {
            palette.bg_code
        })
        .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
        .px(px(12.0))
        .py(px(10.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .w_full()
                .h(px(24.0))
                .rounded(px(6.0))
                .bg(hex_to_hsla(swatch.bg, 1.0))
                .px(px(6.0))
                .py(px(5.0))
                .flex()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .flex_1()
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(hex_to_hsla(swatch.pane, 1.0)),
                )
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(12.0))
                        .rounded(px(4.0))
                        .bg(hex_to_hsla(swatch.accent, 1.0)),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .font_weight(if active {
                            ui_weight_bold()
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            palette.accent_blue
                        } else {
                            palette.text_primary
                        })
                        .child(id.display_name()),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(if active {
                            palette.accent_blue
                        } else {
                            palette.text_muted
                        })
                        .child(tag),
                ),
        )
        .into_any_element()
}

fn storage_legend_dot(color: gpui_kit::Hsla, label: &str, palette: &ThemePalette) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(5.0))
        .child(div().size(px(6.0)).rounded(px(999.0)).bg(color))
        .child(
            div()
                .text_size(px(10.0))
                .line_height(px(13.0))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .into_any_element()
}

fn retention_selector_cell(
    id: &'static str,
    label: &str,
    value: &str,
    highlight_green: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .rounded(px(9.0))
        .bg(palette.bg_window)
        .hover(|s| s.bg(palette.bg_hover))
        .px(px(12.0))
        .py(px(9.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .text_size(px(10.0))
                .line_height(px(13.0))
                .text_color(palette.text_muted)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(px(13.0))
                .line_height(px(17.0))
                .font_weight(ui_weight_bold())
                .text_color(if highlight_green {
                    palette.accent_green
                } else {
                    palette.text_primary
                })
                .child(value.to_owned()),
        )
        .into_any_element()
}


fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn next_cycle<T: Copy + PartialEq>(options: &[T], current: T) -> T {
    let idx = options
        .iter()
        .position(|&v| v == current)
        .map(|i| (i + 1) % options.len())
        .unwrap_or(0);
    options[idx]
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordedHotkeyOutcome {
    IgnoreModifierOnly,
    MissingModifier,
    Unsupported(String),
    Valid(String),
}

fn format_recorded_hotkey(ks: &gpui_kit::Keystroke) -> RecordedHotkeyOutcome {
    let raw_key = ks.key.trim();
    let lower = raw_key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "control"
            | "ctrl"
            | "alt"
            | "option"
            | "shift"
            | "platform"
            | "cmd"
            | "super"
            | "win"
            | "capslock"
    ) {
        return RecordedHotkeyOutcome::IgnoreModifierOnly;
    }

    let is_fn_key = lower.starts_with('f')
        && lower[1..]
            .parse::<u8>()
            .is_ok_and(|n| (1..=12).contains(&n));
    let has_primary_mod = ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform;
    if !has_primary_mod && !is_fn_key {
        return RecordedHotkeyOutcome::MissingModifier;
    }

    let canonical_key = match lower.as_str() {
        "a" | "b" | "c" | "d" | "e" | "f" | "g" | "h" | "i" | "j" | "k" | "l" | "m" | "n" | "o"
        | "p" | "q" | "r" | "s" | "t" | "u" | "v" | "w" | "x" | "y" | "z" | "0" | "1" | "2"
        | "3" | "4" | "5" | "6" | "7" | "8" | "9" => raw_key.to_ascii_uppercase(),
        _ if is_fn_key => raw_key.to_ascii_uppercase(),
        "space" | " " => "Space".to_owned(),
        "tab" => "Tab".to_owned(),
        "enter" | "return" => "Enter".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "insert" => "Insert".to_owned(),
        "delete" => "Delete".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        "up" => "Up".to_owned(),
        "down" => "Down".to_owned(),
        "left" => "Left".to_owned(),
        "right" => "Right".to_owned(),
        "\\" | "backslash" => "\\".to_owned(),
        "`" | "backquote" => "`".to_owned(),
        "-" | "minus" => "-".to_owned(),
        "=" | "equal" => "=".to_owned(),
        "[" => "[".to_owned(),
        "]" => "]".to_owned(),
        ";" => ";".to_owned(),
        "'" => "'".to_owned(),
        "," => ",".to_owned(),
        "." => ".".to_owned(),
        "/" => "/".to_owned(),
        _ => return RecordedHotkeyOutcome::Unsupported(raw_key.to_owned()),
    };

    let mut parts = Vec::with_capacity(5);
    if ks.modifiers.control {
        parts.push("Ctrl".to_owned());
    }
    if ks.modifiers.alt {
        parts.push("Alt".to_owned());
    }
    if ks.modifiers.shift {
        parts.push("Shift".to_owned());
    }
    if ks.modifiers.platform {
        parts.push(if cfg!(target_os = "macos") {
            "Cmd".to_owned()
        } else {
            "Win".to_owned()
        });
    }
    parts.push(canonical_key);

    let spec = parts.join("+");
    if clipboardx_platform::parse_hotkey(&spec).is_ok() {
        RecordedHotkeyOutcome::Valid(spec)
    } else {
        RecordedHotkeyOutcome::Unsupported(raw_key.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_recorder_rejects_bare_letters_and_normalizes_valid_combos() {
        let bare = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers::default(),
            key: "v".to_owned(),
            key_char: Some("v".to_owned()),
        };
        assert_eq!(
            format_recorded_hotkey(&bare),
            RecordedHotkeyOutcome::MissingModifier
        );

        let mod_only = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                ..Default::default()
            },
            key: "control".to_owned(),
            key_char: None,
        };
        assert_eq!(
            format_recorded_hotkey(&mod_only),
            RecordedHotkeyOutcome::IgnoreModifierOnly
        );

        let combo = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers {
                control: true,
                shift: true,
                ..Default::default()
            },
            key: "\\".to_owned(),
            key_char: None,
        };
        assert_eq!(
            format_recorded_hotkey(&combo),
            RecordedHotkeyOutcome::Valid("Ctrl+Shift+\\".to_owned())
        );

        let fn_key = gpui_kit::Keystroke {
            modifiers: gpui_kit::Modifiers::default(),
            key: "f9".to_owned(),
            key_char: None,
        };
        assert_eq!(
            format_recorded_hotkey(&fn_key),
            RecordedHotkeyOutcome::Valid("F9".to_owned())
        );
    }
}
