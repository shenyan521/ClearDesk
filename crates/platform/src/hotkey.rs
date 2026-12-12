//! Global hotkeys (`RegisterHotKey`): the owning window receives `WM_HOTKEY` with the id in
//! `wParam`.

use crate::bindings::*;
mod priority;
pub use priority::{RECORD_ID, double_ctrl};

/// Explicitly configured ClearDesk shortcuts take priority over external native registrations.
/// Duplicate actions inside ClearDesk still fail. Keep `register` for availability probes.
pub fn register_priority(hwnd: HWND, id: i32, modifiers: u32, vk: u32) -> bool {
    priority::register(hwnd.0 as usize, id, modifiers, vk)
}
/// Capture gets a priority hook as well as a native reservation. Foreground changes re-arm
/// the hook so a game/utility installed later cannot permanently take over the capture key.
pub fn register_capture(hwnd: HWND, id: i32, modifiers: u32, vk: u32) -> bool {
    priority::register_capture(hwnd.0 as usize, id, modifiers, vk)
}
pub fn uses_priority_hook(hwnd: HWND, id: i32) -> bool {
    priority::hooked(hwnd.0 as usize, id)
}
pub fn record_to(target: Option<(HWND, HWND)>) -> bool {
    priority::record(target.map(|(target, foreground)| (target.0 as usize, foreground.0 as usize)))
}

/// Modifier bits for [`register`].
pub mod mods {
    use crate::bindings as b;
    pub const ALT: u32 = b::MOD_ALT as u32;
    pub const CONTROL: u32 = b::MOD_CONTROL as u32;
    pub const SHIFT: u32 = b::MOD_SHIFT as u32;
    pub const WIN: u32 = b::MOD_WIN as u32;
    /// Do not repeat while the keys stay held.
    pub const NOREPEAT: u32 = b::MOD_NOREPEAT as u32;
}

pub const VK_SPACE: u32 = crate::bindings::VK_SPACE as u32;

/// Registers `id` on `hwnd`. Returns false when the combination is taken by another process
/// (the caller should tell the user or pick a fallback).
pub fn register(hwnd: HWND, id: i32, modifiers: u32, vk: u32) -> bool {
    // SAFETY: plain FFI call; `hwnd` belongs to this thread.
    unsafe { RegisterHotKey(Some(hwnd), id, modifiers, vk).as_bool() }
}

pub fn unregister(hwnd: HWND, id: i32) {
    priority::unregister(hwnd.0 as usize, id);
    // SAFETY: plain FFI call.
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), id);
    }
}
