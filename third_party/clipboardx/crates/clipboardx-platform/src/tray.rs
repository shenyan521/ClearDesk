#![forbid(unsafe_code)]

use clipboardx_model::PlatformError;

/// Actions routed from host menu or tray triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowOrHide,
    OpenMenu { x: i32, y: i32 },
    TogglePause,
    OpenSettings,
    Quit,
}

/// Embedded in ClearDesk: ClearDesk owns the single system tray icon, so no second tray icon
/// is created here.
pub struct TrayService;

impl TrayService {
    pub fn create(
        _show_label: &str,
        _pause_label: &str,
        _settings_label: &str,
        _quit_label: &str,
    ) -> Result<Self, PlatformError> {
        Ok(Self)
    }

    pub fn set_paused_label(&self, _label: &str) {}

    pub fn poll_action(&self) -> Option<TrayAction> {
        None
    }
}
