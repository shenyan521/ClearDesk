//! A dedicated, message-pumping hook thread handles explicitly chosen shortcuts which
//! RegisterHotKey cannot acquire, plus capture chords that must precede a game's input hook.
//! Foreground changes restore the capture hook's position and recover a silently removed hook.
//! No file, UI or clipboard work runs inside the keyboard callback.
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc,
};
use windows_sys::Win32::{
    Foundation::*,
    System::Threading::GetCurrentThreadId,
    UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Clone, Copy)]
struct Binding {
    hwnd: usize,
    id: i32,
    mods: u32,
    vk: u32,
    via_hook: bool,
    capture: bool,
}
#[derive(Default)]
struct State {
    bindings: Vec<Binding>,
    recorder: Option<(usize, usize)>,
    tap: CtrlTap,
    search: Option<(usize, i32)>,
}
static STATE: Mutex<State> = Mutex::new(State {
    bindings: Vec::new(),
    recorder: None,
    tap: CtrlTap { pressed: None, released: None },
    search: None,
});
static THREAD: AtomicBool = AtomicBool::new(false);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static START: Mutex<()> = Mutex::new(());
pub const RECORD_ID: i32 = 0x6ffe;
const MASK_TAG: usize = 0x4344484b;
const REARM: u32 = WM_APP + 240;
const LOG_TRACE: u32 = WM_APP + 241;
struct CaptureTrace {
    vk: u32,
    scan: u32,
    flags: u32,
    mods: u32,
    matched: bool,
    posted: bool,
    error: u32,
    foreground: u32,
}
thread_local! { static TRACE: std::cell::RefCell<Option<mpsc::SyncSender<CaptureTrace>>> = const { std::cell::RefCell::new(None) }; }

fn request_rearm() {
    let thread = THREAD_ID.load(Ordering::Acquire);
    if thread != 0 {
        unsafe { PostThreadMessageW(thread, REARM, 0, 0) };
    }
}

unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    // Reinstall on the owning message thread, outside this reentrant WinEvent callback.
    if std::panic::catch_unwind(request_rearm).is_err() {
        tracing::error!("panic in foreground_changed WinEvent callback");
    }
}

fn start() -> bool {
    if THREAD.load(Ordering::Acquire) {
        return true;
    }
    let _start = START.lock().unwrap_or_else(|e| e.into_inner());
    if THREAD.load(Ordering::Acquire) {
        return true;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("cleardesk-shortcuts".into())
        .spawn(move || unsafe {
            let (trace_tx, trace_rx) = mpsc::sync_channel::<CaptureTrace>(16);
            TRACE.with(|t| *t.borrow_mut() = Some(trace_tx));
            let mut msg: MSG = std::mem::zeroed();
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            THREAD_ID.store(GetCurrentThreadId(), Ordering::Release);
            let mut hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), std::ptr::null_mut(), 0);
            if hook.is_null() {
                THREAD_ID.store(0, Ordering::Release);
                let _ = tx.send(false);
                return;
            }
            // Seed keys held at startup. Capture now runs with the foreground app's
            // integrity level; after re-arming we can also reconcile missed releases.
            MODIFIERS.with(|m| *m.borrow_mut() = Modifiers::current());
            let foreground = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND,
                std::ptr::null_mut(), Some(foreground_changed), 0, 0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if foreground.is_null() {
                tracing::warn!(error = %std::io::Error::last_os_error(), "capture foreground listener unavailable");
            }
            let _ = tx.send(true);
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == LOG_TRACE {
                    while let Ok(e) = trace_rx.try_recv() {
                        tracing::info!(
                            vk = e.vk,
                            scan = e.scan,
                            flags = e.flags,
                            mods = e.mods,
                            matched = e.matched,
                            posted = e.posted,
                            error = e.error,
                            foreground_pid = e.foreground,
                            "capture key observed"
                        );
                    }
                    continue;
                }
                if msg.message == REARM {
                    let capture_enabled = STATE.lock().unwrap_or_else(|e| e.into_inner())
                        .bindings.iter().any(|b| b.capture);
                    if capture_enabled {
                        // Install first, then remove the previous handle: no listening gap.
                        // The previous hook may already have been removed by Windows after
                        // LowLevelHooksTimeout; the fresh handle recovers that case too.
                        let fresh = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), std::ptr::null_mut(), 0);
                        if !fresh.is_null() {
                            UnhookWindowsHookEx(hook);
                            hook = fresh;
                            // Foreground switches (elevated windows, UAC, lock screen, fullscreen
                            // games) can drop key-up events. Reconcile modifiers and clear stale
                            // swallowed keys so subsequent capture chords are never blocked.
                            MODIFIERS.with(|m| *m.borrow_mut() = Modifiers::current());
                            PRESSES.with(|p| *p.borrow_mut() = Presses::default());
                            tracing::debug!("capture priority hook re-armed after foreground change");
                        } else {
                            tracing::warn!(error = %std::io::Error::last_os_error(), "capture priority hook re-arm failed");
                        }
                    }
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !foreground.is_null() { UnhookWinEvent(foreground); }
            UnhookWindowsHookEx(hook);
            THREAD_ID.store(0, Ordering::Release);
            THREAD.store(false, Ordering::Release);
        })
        .is_err()
    {
        return false;
    }
    let ready = rx.recv().unwrap_or(false);
    THREAD.store(ready, Ordering::Release);
    ready
}

pub fn register(hwnd: usize, id: i32, mods: u32, vk: u32) -> bool {
    register_mode(hwnd, id, mods, vk, false)
}
pub fn register_capture(hwnd: usize, id: i32, mods: u32, vk: u32) -> bool {
    register_mode(hwnd, id, mods, vk, true)
}
fn register_mode(hwnd: usize, id: i32, mods: u32, vk: u32, capture: bool) -> bool {
    let hook_ready = start();
    let mods = mods & 15;
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(b) = state.bindings.iter().find(|b| b.hwnd == hwnd && b.id == id) {
        let same = b.mods == mods && b.vk == vk;
        drop(state);
        if same && capture && hook_ready {
            request_rearm();
        }
        return same;
    }
    // A user shortcut may take priority over another app, never over another ClearDesk action.
    if state.bindings.iter().any(|b| b.mods == mods && b.vk == vk) {
        return false;
    }
    // Win+V always goes through the hook: it must not also reach the Windows flyout.
    let native = !(mods == 8 && vk == b'V' as u32)
        && unsafe { RegisterHotKey(hwnd as HWND, id, mods | 0x4000, vk) } != 0;
    // A failure in the new priority/recording capability must not break a free native key.
    if !native && !hook_ready {
        return false;
    }
    state.bindings.push(Binding {
        hwnd,
        id,
        mods,
        vk,
        // A later keyboard hook can swallow the key before WM_HOTKEY is generated,
        // even though RegisterHotKey succeeded. Capture must claim its chord first.
        // Consuming it prevents duplicate native delivery; the reservation stays as
        // a fallback wherever Windows does not deliver the hook callback.
        via_hook: !native || (capture && hook_ready),
        capture,
    });
    // Do not hold the hook's state lock across logging or native re-arming.
    drop(state);
    if capture && hook_ready {
        request_rearm();
    }
    tracing::info!(
        id,
        mods,
        vk,
        native,
        capture_priority = capture && hook_ready,
        "ClearDesk shortcut acquired"
    );
    true
}

pub fn unregister(hwnd: usize, id: i32) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.bindings.retain(|b| b.hwnd != hwnd || b.id != id);
}

pub fn hooked(hwnd: usize, id: i32) -> bool {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .bindings
        .iter()
        .any(|b| b.hwnd == hwnd && b.id == id && b.via_hook)
}

/// Recording outranks every shortcut, but only while the actual settings window is foreground.
pub fn record(target: Option<(usize, usize)>) -> bool {
    if target.is_some() && !start() {
        return false;
    }
    STATE.lock().unwrap_or_else(|e| e.into_inner()).recorder = target;
    true
}

struct Presses {
    swallowed: [bool; 256],
}
impl Default for Presses {
    fn default() -> Self {
        Self {
            swallowed: [false; 256],
        }
    }
}
impl Presses {
    fn feed(
        &mut self,
        vk: u32,
        down: bool,
        target: Option<(usize, i32)>,
    ) -> (bool, Option<(usize, i32)>) {
        let Some(held) = self.swallowed.get_mut(vk as usize) else {
            return (false, None);
        };
        if !down {
            return (std::mem::take(held), None);
        }
        if *held {
            return (true, None);
        }
        if target.is_some() {
            *held = true;
            (true, target)
        } else {
            (false, None)
        }
    }
}
thread_local! { static PRESSES: std::cell::RefCell<Presses> = std::cell::RefCell::new(Presses::default()); }

#[derive(Default)]
struct Modifiers {
    held: [bool; 8],
}
impl Modifiers {
    const KEYS: [u32; 8] = [0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0x5b, 0x5c];

    fn current() -> Self {
        Self {
            held: Self::KEYS.map(|vk| unsafe { GetAsyncKeyState(vk as i32) < 0 }),
        }
    }
    fn feed(&mut self, vk: u32, down: bool) -> bool {
        let index = match vk {
            0x10 | 0xa0 => 0,
            0xa1 => 1,
            0x11 | 0xa2 => 2,
            0xa3 => 3,
            0x12 | 0xa4 => 4,
            0xa5 => 5,
            0x5b => 6,
            0x5c => 7,
            _ => return false,
        };
        self.held[index] = down;
        true
    }
    fn bits(&self) -> u32 {
        u32::from(self.held[4] || self.held[5])
            | (u32::from(self.held[2] || self.held[3]) << 1)
            | (u32::from(self.held[0] || self.held[1]) << 2)
            | (u32::from(self.held[6] || self.held[7]) << 3)
    }
}
thread_local! { static MODIFIERS: std::cell::RefCell<Modifiers> = std::cell::RefCell::new(Modifiers::default()); }

unsafe extern "system" fn keyboard(code: i32, w: usize, l: isize) -> isize {
    match std::panic::catch_unwind(|| handle_keyboard(code, w, l)) {
        Ok(result) => result,
        Err(_) => {
            tracing::error!("panic in keyboard hook");
            unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
        }
    }
}

fn handle_keyboard(code: i32, w: usize, l: isize) -> isize {
    unsafe {
        if code != HC_ACTION as i32 {
            return CallNextHookEx(std::ptr::null_mut(), code, w, l);
        }
        let k = &*(l as *const KBDLLHOOKSTRUCT);
        if k.dwExtraInfo == MASK_TAG {
            return CallNextHookEx(std::ptr::null_mut(), code, w, l);
        }
        let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if !matches!(
            w as u32,
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
        ) {
            return CallNextHookEx(std::ptr::null_mut(), code, w, l);
        }
        let (mut mods, modifier) = MODIFIERS.with(|m| {
            let mut m = m.borrow_mut();
            let modifier = m.feed(k.vkCode, down);
            (m.bits(), modifier)
        });
        if k.flags & LLKHF_INJECTED == 0 {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((target, id)) = state.search {
                if state.recorder.is_some() || mods & !2 != 0 {
                    state.tap = CtrlTap::default();
                } else if state.tap.feed(k.vkCode, down, k.time) {
                    PostMessageW(target as HWND, WM_HOTKEY, id as usize, 0);
                }
            }
        }
        let mut capture_key = false;
        let target = if down && !modifier {
            let (is_watched, recorder) = {
                let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                let recorder = state.recorder.filter(|(_, window)| {
                    GetAncestor(GetForegroundWindow(), GA_ROOT) as usize == *window
                });
                let has_vk = state.bindings.iter().any(|b| b.vk == k.vkCode);
                capture_key = state.bindings.iter().any(|b| b.capture && b.vk == k.vkCode);
                (has_vk || recorder.is_some(), recorder)
            };
            if is_watched {
                // Only pay the 8x GetAsyncKeyState reconciliation cost when this key actually
                // matches a registered shortcut or while recording a hotkey, never on ordinary
                // typing across the OS.
                mods = MODIFIERS.with(|m| {
                    let mut m = m.borrow_mut();
                    *m = Modifiers::current();
                    m.bits()
                });
                // If a previous swallowed press lost its key-up (e.g. during capture overlay or
                // window transition), GetAsyncKeyState reports it up before this new press takes effect.
                PRESSES.with(|p| {
                    let mut p = p.borrow_mut();
                    if let Some(held) = p.swallowed.get_mut(k.vkCode as usize)
                        && *held
                        && GetAsyncKeyState(k.vkCode as i32) >= 0
                    {
                        *held = false;
                    }
                });
            }
            if let Some((target, _)) = recorder {
                // The page handles plain Esc (clear) and Tab (leave recording) itself.
                if mods == 0 && matches!(k.vkCode, 0x09 | 0x1b) {
                    None
                } else {
                    Some((target, RECORD_ID))
                }
            } else if is_watched {
                let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                state
                    .bindings
                    .iter()
                    .find(|b| b.via_hook && b.mods == mods && b.vk == k.vkCode)
                    .map(|b| (b.hwnd, b.id))
            } else {
                None
            }
        } else {
            None
        };
        let (swallow, fire) = PRESSES.with(|p| p.borrow_mut().feed(k.vkCode, down, target));
        let mut post_error = 0;
        if let Some((hwnd, id)) = fire {
            if PostMessageW(
                hwnd as HWND,
                WM_HOTKEY,
                id as usize,
                ((k.vkCode << 16) | mods) as isize,
            ) == 0
            {
                post_error = GetLastError();
                PRESSES.with(|p| {
                    p.borrow_mut().swallowed[k.vkCode as usize] = false;
                });
                trace_capture(capture_key, k, mods, target.is_some(), false, post_error);
                return CallNextHookEx(std::ptr::null_mut(), code, w, l);
            }
            // A consumed Win/Alt chord must not open Start/the menu when its modifier is released.
            if mods & (1 | 8) != 0 {
                let mut input: [INPUT; 2] = std::mem::zeroed();
                for (i, event) in input.iter_mut().enumerate() {
                    event.r#type = INPUT_KEYBOARD;
                    event.Anonymous.ki = KEYBDINPUT {
                        wVk: 0xfc,
                        dwFlags: if i == 1 { KEYEVENTF_KEYUP } else { 0 },
                        dwExtraInfo: MASK_TAG,
                        ..std::mem::zeroed()
                    };
                }
                SendInput(2, input.as_ptr(), std::mem::size_of::<INPUT>() as i32);
            }
        }
        if capture_key && (fire.is_some() || !swallow) {
            trace_capture(true, k, mods, target.is_some(), fire.is_some(), post_error);
        }
        if swallow {
            1
        } else {
            CallNextHookEx(std::ptr::null_mut(), code, w, l)
        }
    }
}

fn trace_capture(
    on: bool,
    k: &KBDLLHOOKSTRUCT,
    mods: u32,
    matched: bool,
    posted: bool,
    error: u32,
) {
    if !on {
        return;
    }
    let mut foreground = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut foreground);
    }
    TRACE.with(|tx| {
        if let Some(tx) = tx.borrow().as_ref() {
            // Bounded and nonblocking: logging never waits in the keyboard hook.
            if tx
                .try_send(CaptureTrace {
                    vk: k.vkCode,
                    scan: k.scanCode,
                    flags: k.flags,
                    mods,
                    matched,
                    posted,
                    error,
                    foreground,
                })
                .is_ok()
            {
                let tid = THREAD_ID.load(Ordering::Acquire);
                if tid != 0 {
                    unsafe { PostThreadMessageW(tid, LOG_TRACE, 0, 0) };
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hook_modifiers_follow_events_even_when_async_state_is_unavailable() {
        let mut m = Modifiers::default();
        for (vk, bit) in [(0xa0, 4), (0xa2, 2), (0xa4, 1), (0x5b, 8)] {
            assert!(m.feed(vk, true));
            assert_eq!(m.bits() & bit, bit);
        }
        assert_eq!(m.bits(), 15);
        assert!(!m.feed(0x2d, true));
        assert_eq!(m.bits(), 15);
        // Releasing one side must not release the other side of the same modifier.
        for (left, right, bit) in [
            (0xa0, 0xa1, 4),
            (0xa2, 0xa3, 2),
            (0xa4, 0xa5, 1),
            (0x5b, 0x5c, 8),
        ] {
            m.feed(right, true);
            m.feed(left, false);
            assert_eq!(m.bits() & bit, bit);
            m.feed(right, false);
            assert_eq!(m.bits() & bit, 0);
        }
        assert_eq!(m.bits(), 0);
    }
    #[test]
    fn hook_fallback_fires_only_once_per_press() {
        let mut presses = Presses::default();
        let target = Some((123, 602));
        assert_eq!(presses.feed(0x7c, true, target), (true, target));
        assert_eq!(presses.feed(0x7c, true, target), (true, None));
        assert_eq!(presses.feed(0x7c, false, None), (true, None));
    }
    #[test]
    fn capture_keeps_native_reservation_and_claims_the_chord_before_other_hooks() {
        let class = crate::window::WindowClass::register(
            "ClearDesk.CapturePriorityTest",
            crate::window::ClassOptions::default(),
        )
        .unwrap();
        let window = crate::window::WindowBuilder::new(&class)
            .create(Box::new(|_, _, _, _| None))
            .unwrap();
        let hwnd = window.hwnd().0 as usize;
        let vk = 0x7c; // Ctrl+Alt+Shift+F13, not a normal user shortcut.
        assert!(register_capture(hwnd, 974, 7, vk));
        assert!(hooked(hwnd, 974));
        unsafe {
            assert_eq!(RegisterHotKey(std::ptr::null_mut(), 975, 7, vk), 0);
        }
        crate::hotkey::unregister(window.hwnd(), 974);
        assert!(!hooked(hwnd, 974));
        unsafe {
            assert_ne!(RegisterHotKey(std::ptr::null_mut(), 975, 7, vk), 0);
            UnregisterHotKey(std::ptr::null_mut(), 975);
        }
        // Other actions retain their original free-native-key contract.
        assert!(register(hwnd, 976, 7, vk));
        assert!(!hooked(hwnd, 976));
        crate::hotkey::unregister(window.hwnd(), 976);
    }
    #[test]
    fn a_consumed_chord_fires_once_and_eats_keyup_even_after_reconfiguration() {
        let mut p = Presses::default();
        assert_eq!(p.feed(86, true, Some((123, 603))), (true, Some((123, 603))));
        assert_eq!(p.feed(86, true, Some((123, 603))), (true, None));
        assert_eq!(p.feed(86, false, None), (true, None));
        assert_eq!(p.feed(86, true, None), (false, None));
        assert_eq!(p.feed(86, false, None), (false, None));
    }
    #[test]
    fn external_native_owner_does_not_block_priority_and_internal_duplicates_are_rejected() {
        unsafe {
            let vk = 0x86;
            assert_ne!(RegisterHotKey(std::ptr::null_mut(), 971, 7, vk), 0);
            // A message-only test window belongs to this thread, as native registration requires.
            let class = crate::window::WindowClass::register(
                "ClearDesk.PriorityTest",
                crate::window::ClassOptions::default(),
            )
            .unwrap();
            let window = crate::window::WindowBuilder::new(&class)
                .create(Box::new(|_, _, _, _| None))
                .unwrap();
            let hwnd = window.hwnd().0 as usize;
            assert!(register_capture(hwnd, 972, 7, vk));
            assert!(hooked(hwnd, 972));
            assert!(!register(hwnd, 973, 7, vk));
            unregister(hwnd, 972);
            UnregisterHotKey(std::ptr::null_mut(), 971);
        }
    }
}

/// Observe only isolated Ctrl taps. Do not consume the user's modifier events.
#[derive(Default)]
struct CtrlTap {
    pressed: Option<(u32, u32)>,
    released: Option<u32>,
}
impl CtrlTap {
    fn feed(&mut self, vk: u32, down: bool, time: u32) -> bool {
        if !matches!(vk, 0x11 | 0xa2 | 0xa3) {
            *self = Self::default();
        } else if down {
            if self.pressed.is_none() {
                self.pressed = Some((vk, time));
            } else if self.pressed.is_some_and(|(key, _)| key != vk) {
                *self = Self::default();
            }
        } else if let Some((key, start)) = self.pressed.take()
            && key == vk && time.wrapping_sub(start) <= 240 {
            if self.released.take().is_some_and(|last| time.wrapping_sub(last) <= 380) {
                return true;
            }
            self.released = Some(time);
        } else {
            self.released = None;
        }
        false
    }
}

pub fn double_ctrl(target: Option<(usize, i32)>) -> bool {
    if target.is_some() && !start() { return false; }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.search = target;
    state.tap = CtrlTap::default();
    true
}

#[test]
fn isolated_ctrl_taps_exclude_chords_holds_and_repeats() {
    let mut t = CtrlTap::default();
    let mut press = |vk, time| { assert!(!t.feed(vk,true,time)); t.feed(vk,false,time+40) };
    assert!(!press(0xa2,10)); assert!(press(0xa3,190));
    assert!(!press(0xa2,250)); assert!(!press(0xa2,700));
    assert!(!t.feed(0xa2,true,810)); assert!(!t.feed(67,true,830));
    assert!(!t.feed(0xa2,false,860)); assert!(!t.feed(0xa2,true,900));
    assert!(!t.feed(0xa2,true,940)); assert!(!t.feed(0xa2,false,1300));
    assert!(!t.feed(0xa2,true,1350)); assert!(!t.feed(0xa2,false,1400));
}
