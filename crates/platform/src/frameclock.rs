//! A frame tick aligned with the compositor (`DCompositionWaitForCompositorClock`, or
//! `DwmFlush` on Windows 10, which does not have the compositor clock).
//!
//! Compositor-side animations (opacity, offset, clip…) never need this. It exists for the few
//! values that are rasterised *inside* a Direct2D surface each frame — a hover highlight
//! fading, the scroll offset gliding — where the app itself has to redraw. `SetTimer` ticks
//! at 15.6 ms granularity and drifts against vsync; the compositor clock does not.
//!
//! One thread waits on the clock and calls `on_frame` (typically a `PostMessage`) once per
//! vsync **while armed**. Consumers call [`FrameClock::request`] whenever they still have
//! work for the next frame; the clock disarms itself after each delivered frame, so an idle
//! app costs nothing.

use crate::bindings::*;
use crate::wide::to_wide;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_core::{PCSTR, PCWSTR};

/// A missing compositor tick must not hold a short client animation past its endpoint.
const COMPOSITOR_TIMEOUT_MS: u32 = 16;
/// Some Windows builds occasionally return from the zero-handle wait without waiting at all.
const IMMEDIATE_WAIT: Duration = Duration::from_millis(1);
/// Pace that fast-return path without limiting a real high-refresh compositor signal.
const FALLBACK_FRAME: Duration = Duration::from_micros(8_333);

/// `DCompositionWaitForCompositorClock(count, handles, timeout_ms)`.
type WaitForCompositorClock = unsafe extern "system" fn(u32, *const HANDLE, u32) -> u32;

/// The compositor clock exists from Windows 11 on. It is looked up at run time so the
/// executable still loads on Windows 10.
fn compositor_clock() -> Option<WaitForCompositorClock> {
    let name = to_wide("dcomp.dll");
    // SAFETY: loading a system DLL by name from System32 and looking up an export; the
    // transmute matches the documented signature of that export.
    unsafe {
        let dll = LoadLibraryExW(
            PCWSTR(name.as_ptr()),
            None,
            LOAD_LIBRARY_SEARCH_SYSTEM32 as u32,
        );
        if dll.0.is_null() {
            return None;
        }
        let proc = GetProcAddress(
            dll,
            PCSTR(c"DCompositionWaitForCompositorClock".as_ptr().cast()),
        )?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            WaitForCompositorClock,
        >(proc))
    }
}

/// A wait shorter than this is not a frame boundary. Twice the 180 Hz-and-faster frame time
/// would reject real ticks, so the limit stays far below any display's refresh period.
const MIN_FRAME_GAP: Duration = Duration::from_millis(2);

/// Blocks the calling thread until the compositor starts its next frame. For a worker that
/// updates another process's window once per displayed frame: work, wait, work again keeps one
/// update per composition instead of drifting against vsync like a fixed sleep does.
pub struct FrameWaiter {
    clock: Option<WaitForCompositorClock>,
    last: Option<Instant>,
}

impl FrameWaiter {
    pub fn new() -> Self {
        static CLOCK: std::sync::OnceLock<Option<WaitForCompositorClock>> = std::sync::OnceLock::new();
        Self { clock: *CLOCK.get_or_init(compositor_clock), last: None }
    }

    /// Returns when the next frame begins. A missing signal is bounded to the 60 Hz period,
    /// and an implementation that returns without waiting is paced by `FALLBACK_FRAME`.
    pub fn wait(&mut self) {
        let started = Instant::now();
        let waited = match self.clock {
            // SAFETY: no handles, plain timeout wait.
            Some(wait) => unsafe { wait(0, std::ptr::null(), COMPOSITOR_TIMEOUT_MS) },
            // SAFETY: plain FFI call without arguments.
            None => if unsafe { DwmFlush() }.is_ok() { 0 } else { WAIT_FAILED },
        };
        let now = Instant::now();
        let since_last = self.last.map_or(Duration::MAX, |last| now.saturating_duration_since(last));
        if waited == WAIT_FAILED
            || (now.saturating_duration_since(started) < IMMEDIATE_WAIT && since_last < MIN_FRAME_GAP)
        {
            if let Some(left) = FALLBACK_FRAME.checked_sub(since_last.min(FALLBACK_FRAME)) {
                std::thread::sleep(left);
            }
        }
        self.last = Some(Instant::now());
    }
}

impl Default for FrameWaiter {
    fn default() -> Self {
        Self::new()
    }
}

struct ClockState {
    armed: bool,
    quit: bool,
    running: bool,
}

struct Shared {
    state: Mutex<ClockState>,
    cv: Condvar,
    on_frame: Box<dyn Fn() + Send + Sync>,
}

/// Auto-exiting idle timeout: once animations settle for 2s, the frame-clock thread exits so an
/// idle ClearDesk keeps 0 frame-clock threads alive across fences and Dock.
const IDLE_EXIT: Duration = Duration::from_secs(2);

pub struct FrameClock {
    shared: Arc<Shared>,
}

impl FrameClock {
    /// Creates a lazy frame clock. Its worker thread spawns on the first [`Self::request`] and
    /// automatically exits after `IDLE_EXIT` of inactivity, respawning transparently on demand.
    /// `on_frame` runs on the clock thread once per requested frame and must be cheap and
    /// thread-safe (post a message; never touch UI state).
    pub fn start(on_frame: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(ClockState {
                    armed: false,
                    quit: false,
                    running: false,
                }),
                cv: Condvar::new(),
                on_frame: Box::new(on_frame),
            }),
        }
    }

    /// Asks for one more frame callback. Idempotent within a frame.
    pub fn request(&self) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.quit {
            return;
        }
        let was_armed = guard.armed;
        guard.armed = true;
        if !guard.running {
            guard.running = true;
            let worker = self.shared.clone();
            drop(guard);
            if std::thread::Builder::new()
                .name("frame-clock".into())
                .stack_size(128 * 1024)
                .spawn(move || run_clock(worker))
                .is_err()
            {
                let mut g = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                g.running = false;
                g.armed = false;
            }
        } else if !was_armed {
            self.shared.cv.notify_one();
        }
    }
}

fn run_clock(worker: Arc<Shared>) {
    static CLOCK: std::sync::OnceLock<Option<WaitForCompositorClock>> = std::sync::OnceLock::new();
    let clock = *CLOCK.get_or_init(compositor_clock);
    loop {
        {
            let mut guard = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            while !guard.armed && !guard.quit {
                let (next, timeout) = worker
                    .cv
                    .wait_timeout(guard, IDLE_EXIT)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next;
                if timeout.timed_out() && !guard.armed && !guard.quit {
                    guard.running = false;
                    return;
                }
            }
            if guard.quit {
                guard.running = false;
                return;
            }
        }
        let wait_started = Instant::now();
        let waited = match clock {
            // SAFETY: no handles, plain timeout wait. A real compositor signal
            // keeps the display's native cadence; timeout bounds a missing signal
            // to 60 Hz.
            Some(wait) => unsafe { wait(0, std::ptr::null(), COMPOSITOR_TIMEOUT_MS) },
            // Windows 10: block until the next desktop composition pass.
            // SAFETY: plain FFI call without arguments.
            None => {
                if unsafe { DwmFlush() }.is_ok() {
                    0
                } else {
                    WAIT_FAILED
                }
            }
        };
        let waited_for = wait_started.elapsed();
        if waited == WAIT_FAILED || waited_for < IMMEDIATE_WAIT {
            // On unsupported or fast-returning implementations, prevent a busy loop
            // while still giving short client tweens several samples.
            if let Some(left) = FALLBACK_FRAME.checked_sub(waited_for) {
                std::thread::sleep(left);
            }
        }
        let fire = {
            let mut guard = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.quit {
                guard.running = false;
                return;
            }
            let was = guard.armed;
            guard.armed = false;
            was
        };
        if fire {
            (worker.on_frame)();
        }
    }
}

impl Drop for FrameClock {
    fn drop(&mut self) {
        let mut guard = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.quit = true;
        self.shared.cv.notify_one();
    }
}
