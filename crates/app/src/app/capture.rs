use std::{os::windows::ffi::OsStrExt, path::Path};
use windows_core::HRESULT;

unsafe extern "C" {
    fn cleardesk_capture_init(root: *const u16) -> HRESULT;
    fn cleardesk_capture_enable(enabled: i32) -> HRESULT;
    fn cleardesk_capture_begin(from_hotkey: i32) -> HRESULT;

    fn cleardesk_capture_embed(parent: *mut std::ffi::c_void) -> HRESULT;
    fn cleardesk_capture_shutdown();
}

/// Owns the native module on ClearDesk's STA, with the same Win32 message pump.
#[derive(Default)]
pub(super) struct NativeCapture {
    initialized: bool,
}

impl NativeCapture {
    pub(super) fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub(super) fn init(&mut self, root: &Path) -> Result<(), String> {
        if !self.initialized {
            let path: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
            unsafe { cleardesk_capture_init(path.as_ptr()) }.ok().map_err(|e| e.to_string())?;
            self.initialized = true;
        }
        Ok(())
    }

    pub(super) fn shortcuts(&self, enabled: bool) {
        if self.initialized
            && let Err(error) = unsafe { cleardesk_capture_enable(i32::from(enabled)) }.ok()
        {
            tracing::warn!(%error, "capture shortcut update failed");
        }
    }

    pub(super) fn begin(&self, from_hotkey: bool) -> Result<(), String> {
        if !self.initialized {
            return Err("capture not initialized".into());
        }
        unsafe { cleardesk_capture_begin(i32::from(from_hotkey)) }.ok().map_err(|e| e.to_string())
    }

    pub(super) fn embed_settings(&self, parent: pecofence_platform::HWND) -> Result<(), String> {
        if !self.initialized {
            return Err("capture not initialized".into());
        }
        unsafe { cleardesk_capture_embed(parent.0.cast()) }.ok().map_err(|e| e.to_string())
    }

    pub(super) fn shutdown(&mut self) {
        if std::mem::take(&mut self.initialized) {
            unsafe { cleardesk_capture_shutdown() };
        }
    }
}
