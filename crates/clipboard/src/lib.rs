pub mod native;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use clipboardx_app::{AppConfig, EmbeddedClipboardX, HostClipboardSync, HotkeyTriggerMode, WindowPopupPosition};
use clipboardx_app::WindowBlurBehavior;
use pecofence_core::clipboard::ClipboardSettings;
use pecofence_render::ThemeMode;

use crate::native::Target;

fn map_position_mode(mode: &str) -> WindowPopupPosition {
    match mode {
        "remember" => WindowPopupPosition::RememberLast,
        "edge" => WindowPopupPosition::AutoEdge,
        _ => WindowPopupPosition::FollowCursor,
    }
}

pub fn migrate_preferences(root: &Path, settings: &mut ClipboardSettings) -> Result<bool, String> {
    if settings.native_preferences { return Ok(false); }
    if let Some(old) = clipboardx_app::read_preferences(root.join("clipboardx"))? {
        merge_preferences(settings, old);
    }
    settings.native_preferences = true;
    Ok(true)
}

pub fn retain_preferences_on_legacy_import(current: &ClipboardSettings, imported: &mut ClipboardSettings) {
    if !imported.native_preferences && current.native_preferences {
        imported.trigger_mode.clone_from(&current.trigger_mode);
        imported.blur_behavior.clone_from(&current.blur_behavior);
        imported.ignore_confidential = current.ignore_confidential;
        imported.auto_ocr = current.auto_ocr;
        imported.native_preferences = true;
    }
}

fn merge_preferences(settings: &mut ClipboardSettings, old: AppConfig) {
    settings.position_mode = match old.popup_position {
        WindowPopupPosition::FollowCursor => "follow", WindowPopupPosition::RememberLast => "remember",
        WindowPopupPosition::AutoEdge => "edge",
    }.into();
    settings.trigger_mode = match old.hotkey_trigger_mode {
        HotkeyTriggerMode::Toggle => "toggle", HotkeyTriggerMode::SmartHybrid => "hybrid",
        HotkeyTriggerMode::HoldToPeek => "hold",
    }.into();
    settings.blur_behavior = if old.blur_behavior == WindowBlurBehavior::DockRightCapsule { "capsule" } else { "hide" }.into();
    settings.max_history = old.retention.max_items.min(100_000);
    settings.retention_days = old.retention.max_days.min(3650);
    settings.max_image_mib = old.retention.max_item_bytes.div_ceil(1024 * 1024).clamp(1, 102_400) as u32;
    settings.ignore_confidential = old.ignore_confidential_clipboard;
    settings.auto_ocr = old.auto_ocr_native;
    for entry in old.app_blacklist {
        if !settings.excluded_apps.iter().any(|saved| saved.eq_ignore_ascii_case(&entry)) {
            settings.excluded_apps.push(entry);
        }
    }
}

fn trigger_mode(s: &ClipboardSettings) -> HotkeyTriggerMode {
    match s.trigger_mode.as_str() {
        "hold" => HotkeyTriggerMode::HoldToPeek, "hybrid" => HotkeyTriggerMode::SmartHybrid,
        _ => HotkeyTriggerMode::Toggle,
    }
}

fn blur_behavior(s: &ClipboardSettings) -> WindowBlurBehavior {
    if s.blur_behavior == "capsule" { WindowBlurBehavior::DockRightCapsule } else { WindowBlurBehavior::AutoHide }
}

fn initial_host_sync(settings: &ClipboardSettings, mode: ThemeMode) -> HostClipboardSync {
    HostClipboardSync {
        enabled: settings.enabled,
        paused: Some(settings.paused),
        hotkey: settings.hotkey.clone(),
        position_mode: Some(map_position_mode(&settings.position_mode)),
        max_history: Some(settings.max_history),
        retention_days: Some(settings.retention_days),
        max_image_mib: Some(settings.max_image_mib),
        excluded_apps: Some(settings.excluded_apps.clone()),
        trigger_mode: settings.native_preferences.then(|| trigger_mode(settings)),
        blur_behavior: settings.native_preferences.then(|| blur_behavior(settings)),
        ignore_confidential: settings.native_preferences.then_some(settings.ignore_confidential),
        auto_ocr: settings.native_preferences.then_some(settings.auto_ocr),
        native_preferences: settings.native_preferences,
        dark_theme: Some(mode == ThemeMode::Dark),
    }
}

fn diff_host_sync(
    prev: &ClipboardSettings,
    next: &ClipboardSettings,
    prev_mode: ThemeMode,
    next_mode: ThemeMode,
) -> HostClipboardSync {
    HostClipboardSync {
        enabled: next.enabled,
        paused: (prev.paused != next.paused).then_some(next.paused),
        hotkey: next.hotkey.clone(),
        position_mode: (next.position_mode != prev.position_mode)
            .then(|| map_position_mode(&next.position_mode)),
        max_history: (next.max_history != prev.max_history).then_some(next.max_history),
        retention_days: (next.retention_days != prev.retention_days).then_some(next.retention_days),
        max_image_mib: (next.max_image_mib != prev.max_image_mib).then_some(next.max_image_mib),
        excluded_apps: (next.excluded_apps != prev.excluded_apps)
            .then(|| next.excluded_apps.clone()),
        dark_theme: (next_mode != prev_mode).then_some(next_mode == ThemeMode::Dark),
        trigger_mode: (next.trigger_mode != prev.trigger_mode).then(|| trigger_mode(next)),
        blur_behavior: (next.blur_behavior != prev.blur_behavior).then(|| blur_behavior(next)),
        ignore_confidential: (next.ignore_confidential != prev.ignore_confidential).then_some(next.ignore_confidential),
        auto_ocr: (next.auto_ocr != prev.auto_ocr).then_some(next.auto_ocr),
        native_preferences: next.native_preferences,
    }
}

/// ClearDesk host handle wrapping the statically embedded ClipboardX v0.4.0 engine.
pub struct ClipboardHandle {
    inner: EmbeddedClipboardX,
    last: Mutex<(ClipboardSettings, ThemeMode)>,
}

impl ClipboardHandle {
    pub fn start(
        root: PathBuf,
        settings: ClipboardSettings,
        mode: ThemeMode,
    ) -> Result<Self, String> {
        let data_root = root.join("clipboardx");
        let sync = initial_host_sync(&settings, mode);
        let inner = EmbeddedClipboardX::start(data_root, Some(sync))?;
        Ok(Self {
            inner,
            last: Mutex::new((settings, mode)),
        })
    }

    pub fn has_active_ui_surface(&self) -> bool {
        self.inner.has_active_ui_surface()
    }

    pub fn open_count(&self) -> u64 {
        self.inner.open_count()
    }

    pub fn is_paused(&self) -> bool {
        self.inner.is_paused()
    }

    pub fn on_pause_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.inner.on_pause_changed(callback);
    }

    pub fn acknowledge_pause(&self) -> bool {
        let mut last = self.last.lock().expect("clipboard settings lock poisoned");
        last.0.paused = self.inner.is_paused();
        last.0.paused
    }

    pub fn toggle(&self) {
        self.inner.toggle(Target::capture().raw_hwnd(), None);
    }

    pub fn toggle_with_hotkey(&self, hotkey: Option<String>) {
        self.inner.toggle(Target::capture().raw_hwnd(), hotkey);
    }

    pub fn toggle_with_target(&self, target: Target) {
        self.inner.toggle(target.raw_hwnd(), None);
    }

    pub fn on_settings_requested(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.inner.on_settings_requested(callback);
    }

    pub fn archive_job(&self, path: PathBuf, importing: bool) -> impl FnOnce() -> Result<usize, String> + Send + 'static {
        self.inner.archive_job(path, importing)
    }

    pub fn configure(&self, settings: ClipboardSettings, mode: ThemeMode) -> Result<(), String> {
        let mut guard = self
            .last
            .lock()
            .map_err(|_| "剪贴板设置不可用".to_string())?;
        let sync = diff_host_sync(&guard.0, &settings, guard.1, mode);
        self.inner.sync_host_settings(sync);
        *guard = (settings, mode);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_reads_old_panel_preferences_once_without_touching_host_shortcuts() {
        let root = std::env::temp_dir().join(format!("cleardesk-clipboard-preferences-{}", std::process::id()));
        let legacy = root.join("clipboardx");
        std::fs::create_dir_all(&legacy).unwrap();
        let cfg = legacy.join("config.toml");
        let old = r#"
popup_position = "remember_last"
hotkey_trigger_mode = "hold_to_peek"
blur_behavior = "dock_right_capsule"
ignore_confidential_clipboard = false
auto_ocr_native = true
app_blacklist = ["editor.exe", "KeePass.exe"]
[retention]
max_days = 0
max_items = 0
max_item_bytes = 20971520
"#;
        std::fs::write(&cfg, old).unwrap();
        let mut settings = ClipboardSettings {
            enabled: true,
            paused: true,
            hotkey: "Ctrl+Shift+V".into(),
            take_win_v: true,
            excluded_apps: vec!["Editor.exe".into()],
            ..Default::default()
        };
        assert!(migrate_preferences(&root, &mut settings).unwrap());
        settings.validate().unwrap();
        assert!(settings.enabled && settings.paused && settings.take_win_v);
        assert_eq!(settings.hotkey, "Ctrl+Shift+V");
        assert_eq!(settings.position_mode, "remember");
        assert_eq!(settings.trigger_mode, "hold");
        assert_eq!(settings.blur_behavior, "capsule");
        assert_eq!((settings.max_history, settings.retention_days, settings.max_image_mib), (0, 0, 20));
        assert!(!settings.ignore_confidential && settings.auto_ocr);
        assert_eq!(settings.excluded_apps, ["Editor.exe", "KeePass.exe"]);
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), old);
        settings.trigger_mode = "hybrid".into();
        assert!(!migrate_preferences(&root, &mut settings).unwrap());
        let mut imported = ClipboardSettings { max_history: 1234, ..Default::default() };
        retain_preferences_on_legacy_import(&settings, &mut imported);
        assert_eq!(imported.trigger_mode, "hybrid");
        assert_eq!(imported.blur_behavior, "capsule");
        assert!(!imported.ignore_confidential && imported.auto_ocr && imported.native_preferences);
        assert_eq!(imported.max_history, 1234);
        let _ = std::fs::remove_file(cfg);
        let _ = std::fs::remove_dir(legacy);
        let _ = std::fs::remove_dir(root);
    }

    #[test]
    fn only_an_explicit_pause_change_overrides_the_panel() {
        let mut next = ClipboardSettings::default();
        let prev = next.clone();
        next.max_history += 1;
        assert_eq!(
            diff_host_sync(&prev, &next, ThemeMode::Dark, ThemeMode::Light).paused,
            None
        );
        next.paused = !prev.paused;
        assert_eq!(
            diff_host_sync(&prev, &next, ThemeMode::Dark, ThemeMode::Dark).paused,
            Some(next.paused)
        );
        assert_eq!(
            initial_host_sync(&next, ThemeMode::Dark).paused,
            Some(next.paused)
        );
    }
}
