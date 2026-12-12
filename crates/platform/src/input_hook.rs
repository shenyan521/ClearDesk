//! A low-level mouse hook (WH_MOUSE_LL) that reports drag starts/ends and the wheel to the app
//! (plan §8.3, §8.4). Runs on its own lightweight message-pumping thread so heavy UI work never
//! delays OS-wide mouse hook delivery toward `LowLevelHooksTimeout`.

use crate::bindings::*;
use crate::wide::to_wide;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use windows_core::PCWSTR;

const PM_NOREMOVE_FLAG: u32 = 0;

/// Posted as WPARAM. Low byte: kind; high 16 bits: the wheel delta for WM_MOUSEWHEEL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEvent {
    /// Left button pressed at a virtual-screen point.
    LeftDown(POINT),
    /// Left button released at a virtual-screen point: the end of a possible drag.
    LeftUp(POINT),
    /// Wheel turned while the cursor was at a virtual-screen point.
    Wheel { point: POINT, delta: i32 },
    /// Left-button drag crossed the system drag threshold while held.
    DragStarted(POINT),
}

impl MouseEvent {
    fn encode(self) -> (usize, isize) {
        match self {
            MouseEvent::LeftDown(point) => (1, pack(point)),
            MouseEvent::LeftUp(point) => (2, pack(point)),
            MouseEvent::Wheel { point, delta } => {
                let delta = (delta as i16 as u16 as usize) << 16;
                (3 | delta, pack(point))
            }
            MouseEvent::DragStarted(point) => (4, pack(point)),
        }
    }

    /// Decodes the WPARAM/LPARAM pair a hook posted to the host window.
    pub fn decode(wparam: usize, lparam: isize) -> Option<Self> {
        let point = unpack(lparam);
        match wparam & 0xFFFF {
            1 => Some(MouseEvent::LeftDown(point)),
            2 => Some(MouseEvent::LeftUp(point)),
            3 => Some(MouseEvent::Wheel {
                point,
                delta: ((wparam >> 16) as u16 as i16) as i32,
            }),
            4 => Some(MouseEvent::DragStarted(point)),
            _ => None,
        }
    }
}

fn pack(point: POINT) -> isize {
    ((point.y as u32 as u64) << 32 | (point.x as u32 as u64)) as isize
}

fn unpack(value: isize) -> POINT {
    let bits = value as u64;
    POINT {
        x: bits as u32 as i32,
        y: (bits >> 32) as u32 as i32,
    }
}

/// Where the hook posts its events: the host window and the message id it chose.
static TARGET: AtomicIsize = AtomicIsize::new(0);
static MESSAGE: AtomicIsize = AtomicIsize::new(0);
static HAS_WHEEL_REGIONS: AtomicBool = AtomicBool::new(false);
static WHEEL_REGIONS: std::sync::Mutex<Vec<(RECT, isize)>> = std::sync::Mutex::new(Vec::new());

thread_local! {
    static PRESS_ORIGIN: Cell<Option<POINT>> = const { Cell::new(None) };
    static DRAG_THRESHOLD: Cell<(i32, i32)> = const { Cell::new((4, 4)) };
}

pub fn set_wheel_regions(regions: Vec<(RECT, HWND)>) {
    let mut guard = WHEEL_REGIONS.lock().unwrap();
    HAS_WHEEL_REGIONS.store(!regions.is_empty(), Ordering::Release);
    *guard = regions
        .into_iter()
        .map(|(r, h)| (r, h.0 as isize))
        .collect();
}

fn point_hits_any_region(regions: &[(RECT, isize)], point: POINT) -> bool {
    regions.iter().any(|(r, _)| {
        point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom
    })
}

pub fn wheel_is_captured(point: POINT) -> bool {
    // Skip expensive cross-process window hit-testing unless the cursor actually lies inside
    // an overflowing fence's screen rectangle (always false in Dock mode).
    if !HAS_WHEEL_REGIONS.load(Ordering::Acquire) {
        return false;
    }
    let in_bounds = WHEEL_REGIONS
        .try_lock()
        .is_ok_and(|regions| point_hits_any_region(&regions, point));
    if !in_bounds {
        return false;
    }
    // Route by the window under the pointer, independently of keyboard focus and Windows'
    // inactive-window scrolling preference. An application covering a fence keeps its wheel.
    let under = crate::desktop::window_from_point(point.x, point.y);
    let root = crate::desktop::root_ancestor(under);
    let on_desktop = matches!(crate::desktop::class_name(root).as_str(), "Progman" | "WorkerW")
        && matches!(
            crate::desktop::class_name(under).as_str(),
            "SysListView32" | "SHELLDLL_DefView" | "Progman" | "WorkerW"
        );
    WHEEL_REGIONS.try_lock().is_ok_and(|regions| {
        regions.iter().any(|(r, fence)| {
            (on_desktop || root.0 as isize == *fence)
                && point.x >= r.left
                && point.x < r.right
                && point.y >= r.top
                && point.y < r.bottom
        })
    })
}

/// Installs the global low-level mouse hook on a dedicated lightweight message thread so UI
/// operations cannot stall system mouse delivery.
pub fn install(target: HWND, message: u32) -> Option<Hook> {
    TARGET.store(target.0 as isize, Ordering::Release);
    MESSAGE.store(message as isize, Ordering::Release);
    let (tx, rx) = mpsc::sync_channel::<Option<u32>>(1);
    let join = std::thread::Builder::new()
        .name("cleardesk-mouse-hook".into())
        .spawn(move || unsafe {
            let mut msg: MSG = core::mem::zeroed();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE_FLAG);
            let tid = GetCurrentThreadId();
            let module = GetModuleHandleW(PCWSTR::null());
            // SAFETY: the callback is a plain extern fn with the documented signature; a null
            // thread id makes it global, pumped on this dedicated message loop.
            let handle =
                SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), Some(HINSTANCE(module.0)), 0);
            if handle.0.is_null() {
                let _ = tx.send(None);
                return;
            }
            let _ = tx.send(Some(tid));
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            PRESS_ORIGIN.with(|p| p.set(None));
            let _ = UnhookWindowsHookEx(handle);
        })
        .ok()?;
    let thread_id = match rx.recv() {
        Ok(Some(tid)) => tid,
        _ => {
            TARGET.store(0, Ordering::Release);
            MESSAGE.store(0, Ordering::Release);
            let _ = join.join();
            return None;
        }
    };
    Some(Hook {
        thread_id,
        join: Some(join),
    })
}

/// Stops the hook thread and removes the hook on drop.
pub struct Hook {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl Drop for Hook {
    fn drop(&mut self) {
        if self.thread_id != 0 {
            // SAFETY: thread_id belongs to our live hook thread; WM_QUIT ends GetMessageW cleanly.
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT as u32, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        TARGET.store(0, Ordering::Release);
        MESSAGE.store(0, Ordering::Release);
        HAS_WHEEL_REGIONS.store(false, Ordering::Release);
        WHEEL_REGIONS.lock().unwrap().clear();
    }
}

fn post_event(event: MouseEvent) -> bool {
    let target = TARGET.load(Ordering::Acquire);
    let message = MESSAGE.load(Ordering::Acquire) as u32;
    if target == 0 || message == 0 {
        return false;
    }
    let (wparam, lparam) = event.encode();
    // SAFETY: posting a message to a window of our own process; no pointer is sent.
    unsafe {
        PostMessageW(
            Some(HWND(target as *mut core::ffi::c_void)),
            message,
            WPARAM(wparam),
            LPARAM(lparam),
        )
    }
    .as_bool()
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(|| handle_mouse_hook(code, wparam, lparam)) {
        Ok(result) => result,
        Err(_) => {
            tracing::error!("panic in mouse hook");
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        }
    }
}

fn handle_mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: the shell passes a pointer to a live MSLLHOOKSTRUCT for every call.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        if msg == WM_MOUSEMOVE as u32 {
            if let Some(origin) = PRESS_ORIGIN.with(|p| p.get()) {
                let (tx, ty) = DRAG_THRESHOLD.with(|t| t.get());
                if (info.pt.x - origin.x).abs() > tx || (info.pt.y - origin.y).abs() > ty {
                    PRESS_ORIGIN.with(|p| p.set(None));
                    post_event(MouseEvent::DragStarted(POINT {
                        x: info.pt.x,
                        y: info.pt.y,
                    }));
                }
            }
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
        let event = match msg {
            m if m == WM_LBUTTONDOWN as u32 => {
                let pt = POINT {
                    x: info.pt.x,
                    y: info.pt.y,
                };
                DRAG_THRESHOLD.with(|t| t.set(crate::window::drag_threshold()));
                PRESS_ORIGIN.with(|p| p.set(Some(pt)));
                Some(MouseEvent::LeftDown(pt))
            }
            m if m == WM_LBUTTONUP as u32 => {
                PRESS_ORIGIN.with(|p| p.set(None));
                Some(MouseEvent::LeftUp(POINT {
                    x: info.pt.x,
                    y: info.pt.y,
                }))
            }
            0x020A => Some(MouseEvent::Wheel {
                point: POINT {
                    x: info.pt.x,
                    y: info.pt.y,
                },
                delta: (info.mouseData >> 16) as i16 as i32,
            }),
            _ => None,
        };
        if let Some(event) = event {
            let swallow =
                matches!(event, MouseEvent::Wheel { point, .. } if wheel_is_captured(point));
            if matches!(event, MouseEvent::Wheel { .. }) && !swallow {
                return unsafe { CallNextHookEx(None, code, wparam, lparam) };
            }
            let posted = post_event(event);
            if swallow && posted {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: forwards the call to the next hook, as the contract requires.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Installs a hook whose callback checks whether Explorer's desktop list is still the target
/// class; used by the probe to measure the hook round-trip.
pub fn debug_window_class(hwnd: HWND) -> String {
    crate::desktop::class_name(hwnd)
}

#[allow(dead_code)]
fn unused(_: &str) {
    let _ = to_wide("");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_event_roundtrips_including_drag_started() {
        for ev in [
            MouseEvent::LeftDown(POINT { x: -120, y: 45 }),
            MouseEvent::LeftUp(POINT { x: 2559, y: 1439 }),
            MouseEvent::Wheel {
                point: POINT { x: 100, y: 200 },
                delta: -120,
            },
            MouseEvent::DragStarted(POINT { x: 300, y: 400 }),
        ] {
            let (w, l) = ev.encode();
            assert_eq!(MouseEvent::decode(w, l), Some(ev));
        }
    }

    #[test]
    fn point_hits_region_rejects_outside_bounds() {
        let regions = [(
            RECT {
                left: 10,
                top: 20,
                right: 110,
                bottom: 220,
            },
            1isize,
        )];
        assert!(point_hits_any_region(&regions, POINT { x: 10, y: 20 }));
        assert!(!point_hits_any_region(&regions, POINT { x: 110, y: 20 }));
        assert!(!point_hits_any_region(&regions, POINT { x: 5, y: 50 }));
        assert!(!point_hits_any_region(&[], POINT { x: 50, y: 50 }));
    }
}
