//! Temporarily stop the desktop icon list from painting while Explorer normalises off-screen
//! members into its last visible column. The list view owns the icons; the fence windows and the
//! wallpaper are separate surfaces, so suppressing this one window does not freeze them.
//!
//! `WM_SETREDRAW` is not reference counted: any number of FALSE calls is undone by one TRUE.
//! Every caller must restore — the ownership STA restores on every exit path and the watchdog
//! restores before its ledger recovery, because a process that dies while painting is off would
//! otherwise leave the user with a desktop that does not repaint until Explorer restarts.

use crate::bindings::{HWND, InvalidateRect, LPARAM, SendMessageTimeoutW, WPARAM, WM_PAINT};
use crate::desktop_view;
use std::sync::atomic::{AtomicIsize, Ordering};

/// `WM_SETREDRAW` (winuser.h); the generated bindings only list the constants we used before.
const WM_SETREDRAW: u32 = 0x000B;
/// `SMTO_BLOCK | SMTO_ABORTIFHUNG`: a busy Explorer must not hang the ownership STA forever.
const SEND_FLAGS: u32 = 0x0001 | 0x0002;
const SEND_TIMEOUT_MS: u32 = 100;

/// The window this process last suppressed, so stop/error paths can restore without a view.
static SUPPRESSED: AtomicIsize = AtomicIsize::new(0);

/// The live desktop icon list, found without a COM view (usable from the watchdog process).
pub fn desktop_list_view() -> Option<HWND> {
    desktop_view::desktop_list_view()
}

fn set_redraw(hwnd: HWND, enabled: bool) -> bool {
    let mut result = 0usize;
    // SAFETY: a plain window message to Explorer's list view; no pointer outlives the call.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_SETREDRAW,
            WPARAM(usize::from(enabled)),
            LPARAM(0),
            SEND_FLAGS,
            SEND_TIMEOUT_MS,
            Some(&mut result),
        )
    };
    sent.0 != 0
}

/// Stops the icon list from painting. Returns false when Explorer did not answer in time.
pub fn suppress(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    SUPPRESSED.store(hwnd.0 as isize, Ordering::Release);
    set_redraw(hwnd, false)
}

/// Re-enables painting and forces the deferred paint, optionally repairing parked points
/// before painting. `repair` runs between toggling `WM_SETREDRAW`.
pub fn restore_between<F: FnMut()>(hwnd: HWND, mut repair: F) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    // The list view defers part of its layout while painting is off. Re-enable once to let that
    // deferred pass run, switch painting off again, repair the parked points, then allow repaint
    // and repair once more before invalidating.
    if !set_redraw(hwnd, true) {
        return false;
    }
    if !set_redraw(hwnd, false) {
        return false;
    }
    repair();
    finish_restore(hwnd, Some(&mut repair))
}

fn finish_restore(hwnd: HWND, repair: Option<&mut dyn FnMut()>) -> bool {
    if !set_redraw(hwnd, true) {
        return false;
    }
    if let Some(repair) = repair {
        repair();
    }
    // SAFETY: InvalidateRect on Explorer's list view; a null update area means the whole window.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
    if SUPPRESSED.load(Ordering::Acquire) == hwnd.0 as isize {
        SUPPRESSED.store(0, Ordering::Release);
    }
    true
}

/// Re-enables painting with a single `WM_SETREDRAW(TRUE)` and forces the deferred paint.
pub fn restore(hwnd: HWND) -> bool {
    !hwnd.0.is_null() && finish_restore(hwnd, None)
}

/// Whether a FALSE message still needs a matching successful TRUE.
pub fn restore_pending() -> bool {
    SUPPRESSED.load(Ordering::Acquire) != 0
}

/// Flush the desktop's pending paint after an interactive position/visibility change.
/// Invalidating only the parking band leaves the visible fence cells to Explorer's idle
/// paint scheduling. Use the normal WM_PAINT path with a bounded cross-process wait.
pub fn repaint_now(hwnd: HWND) -> bool {
    repaint_region(hwnd, None)
}

/// Invalidate only the affected fence. Whole-desktop erasure on every notch makes unrelated
/// icons flash and turns an otherwise small native move into a full desktop refresh.
pub fn repaint_region(hwnd: HWND, region: Option<&crate::bindings::RECT>) -> bool {
    if hwnd.0.is_null() { return false; }
    let mut result = 0usize;
    unsafe {
        let _ = InvalidateRect(Some(hwnd), region.map(|r| r as *const _), true);
        SendMessageTimeoutW(hwnd, WM_PAINT as u32, WPARAM(0), LPARAM(0),
            SEND_FLAGS, SEND_TIMEOUT_MS, Some(&mut result)).0 != 0
    }
}

/// Animation frames invalidate every moving fence first and then wait for one paint, bounded
/// by `wait_ms`. A timed-out wait does not lose the paint: the message is still delivered, the
/// caller only stops blocking so the next frame keeps its compositor cadence.
pub fn repaint_regions_within(hwnd: HWND, regions: &[crate::bindings::RECT], wait_ms: u32) -> bool {
    if hwnd.0.is_null() || regions.is_empty() { return false; }
    let mut result = 0usize;
    // SAFETY: InvalidateRect reads each rectangle during the call; the paint message carries
    // no pointer.
    unsafe {
        for region in regions {
            let _ = InvalidateRect(Some(hwnd), Some(region as *const _), true);
        }
        SendMessageTimeoutW(hwnd, WM_PAINT as u32, WPARAM(0), LPARAM(0),
            SEND_FLAGS, wait_ms.max(1), Some(&mut result)).0 != 0
    }
}

/// Bounded WM_PAINT without invalidating anything: paints what the list view itself invalidated
/// (posted item moves invalidate the old and the new cell).
pub fn paint_within(hwnd: HWND, wait_ms: u32) -> bool {
    if hwnd.0.is_null() { return false; }
    let mut result = 0usize;
    // SAFETY: a plain window message without pointers.
    unsafe {
        SendMessageTimeoutW(hwnd, WM_PAINT as u32, WPARAM(0), LPARAM(0),
            SEND_FLAGS, wait_ms.max(1), Some(&mut result)).0 != 0
    }
}

/// Restore the actual suppressed window, including when the COM view has been replaced.
pub fn restore_last_between<F: FnMut()>(repair: F) -> bool {
    let raw = SUPPRESSED.load(Ordering::Acquire);
    if raw == 0 {
        let mut repair = repair;
        repair();
        return true;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    if !crate::window::is_window(hwnd) {
        SUPPRESSED.compare_exchange(raw, 0, Ordering::AcqRel, Ordering::Acquire).ok();
        return true;
    }
    restore_between(hwnd, repair)
}

/// Restores the window this process last suppressed, if any. Safe to call from stop paths.
pub fn restore_last() -> bool {
    restore_last_between(|| {})
}
