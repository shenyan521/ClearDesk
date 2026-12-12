//! Explorer restart detection (plan §9.2).
//!
//! Three independent signals, because none of them is reliable alone: the TaskbarCreated
//! broadcast (only top-level windows receive it), a changed GetShellWindow() handle, and the
//! HRESULT of any COM call on the desktop view.

use crate::bindings::*;
use crate::{desktop, wide};
use windows_core::PCWSTR;

/// RPC_E_DISCONNECTED: the proxied object's server went away.
pub const RPC_E_DISCONNECTED: i32 = 0x8001_0108u32 as i32;
/// RPC_S_SERVER_UNAVAILABLE.
pub const RPC_S_SERVER_UNAVAILABLE: i32 = 0x8007_06BAu32 as i32;
/// CO_E_OBJNOTCONNECTED.
pub const CO_E_OBJNOTCONNECTED: i32 = 0x8004_01FDu32 as i32;

/// True for the HRESULTs Explorer returning while it restarts (plan §9.2).
pub fn is_disconnected(code: i32) -> bool {
    matches!(
        code,
        RPC_E_DISCONNECTED | RPC_S_SERVER_UNAVAILABLE | CO_E_OBJNOTCONNECTED
    )
}

/// The TaskbarCreated broadcast, registered once per process.
pub fn taskbar_created_message() -> u32 {
    let name = wide::to_wide("TaskbarCreated");
    // SAFETY: the string outlives the call.
    unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
}

/// True when the shell window handle changed since previous: Explorer restarted.
pub fn shell_restarted(previous: HWND) -> bool {
    let current = desktop::shell_window();
    current.0.is_null() == false && current != previous
}

/// Waits until Explorer has a desktop view window, and returns it: Explorer enumerates the
/// desktop asynchronously, so a fresh handle is not yet a usable one (plan §9.2).
pub fn wait_for_desktop(timeout: std::time::Duration) -> Option<desktop::IconHost> {
    let deadline = std::time::Instant::now() + timeout;
    let generation = desktop::detect_generation();
    let mut previous: Option<HWND> = None;
    while std::time::Instant::now() < deadline {
        if let Some(host) = desktop::resolve_icon_host(generation)
            && !host.def_view.0.is_null()
        {
            // Two identical readings in a row: the list view is there to stay.
            if previous == Some(host.def_view) {
                return Some(host);
            }
            previous = Some(host.def_view);
        } else {
            previous = None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}
