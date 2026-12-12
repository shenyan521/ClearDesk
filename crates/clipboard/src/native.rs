//! Captures the foreground window handle before ClearDesk opens a tray menu so
//! embedded ClipboardX can restore focus and auto-paste into the original target window.

use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Target(isize);

impl Target {
    pub fn capture() -> Self {
        let hwnd = unsafe { GetForegroundWindow() };
        Self(hwnd as isize)
    }

    pub fn raw_hwnd(self) -> Option<isize> {
        (self.0 != 0).then_some(self.0)
    }
}
