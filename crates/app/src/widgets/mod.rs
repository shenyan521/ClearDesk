//! Desktop widget subsystem: shared low-overhead telemetry worker, Fluent Direct2D painter,
//! and lightweight layered widget windows.

pub mod painter;
pub mod window;

pub use painter::{WidgetHitAction, WidgetHitBox, WidgetPainter};
pub use window::{WIDGET_CLASS, WidgetWindow};

use pecofence_core::widgets::WeatherConfig;
use pecofence_platform::disk_space::DriveSpace;
use pecofence_platform::hid_battery::{BatteryPoller, BatterySnapshot};
use pecofence_platform::media::MediaSnapshot;
use pecofence_platform::memory_cleaner::{CleanupState, MemorySnapshot};
use pecofence_platform::sys_perf::PerfSnapshot;
use pecofence_platform::weather::WeatherSnapshot;
use pecofence_platform::{HWND, window as win};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WidgetTelemetrySnapshot {
    pub battery: BatterySnapshot,
    pub weather: HashMap<WeatherConfig, WeatherSnapshot>,
    pub media: MediaSnapshot,
    pub perf: PerfSnapshot,
    pub memory: MemorySnapshot,
    pub memory_cleanup: CleanupState,
    pub clock_hm: String,
    pub clock_date: String,
    pub clock_weekday: String,
    pub calendar: Option<CalendarDate>,
    pub network: Option<(u64, u64)>,
    pub disks: Vec<DriveSpace>,
}

pub const FOCUS_PRESETS_MINS: &[u32] = &[25, 15, 5, 45];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FocusTimerState {
    pub preset_idx: usize,
    pub total_secs: u32,
    pub remaining_secs: u32,
    pub running: bool,
}

impl Default for FocusTimerState {
    fn default() -> Self {
        let secs = FOCUS_PRESETS_MINS[0] * 60;
        Self {
            preset_idx: 0,
            total_secs: secs,
            remaining_secs: secs,
            running: false,
        }
    }
}

impl FocusTimerState {
    pub fn preset_minutes(self) -> u32 {
        FOCUS_PRESETS_MINS[self.preset_idx % FOCUS_PRESETS_MINS.len()]
    }

    pub fn toggle_running(&mut self) {
        if self.remaining_secs == 0 {
            self.remaining_secs = self.total_secs;
        }
        self.running = !self.running;
    }

    pub fn reset(&mut self) {
        self.running = false;
        self.remaining_secs = self.total_secs;
    }

    pub fn next_preset(&mut self) {
        self.preset_idx = (self.preset_idx + 1) % FOCUS_PRESETS_MINS.len();
        self.total_secs = self.preset_minutes() * 60;
        self.remaining_secs = self.total_secs;
        self.running = false;
    }

    pub fn tick(&mut self) -> bool {
        if !self.running {
            return false;
        }
        if self.remaining_secs > 0 {
            self.remaining_secs -= 1;
        }
        if self.remaining_secs == 0 {
            self.running = false;
        }
        true
    }

    pub fn ratio(self) -> f32 {
        if self.total_secs == 0 {
            0.0
        } else {
            (self.remaining_secs as f32 / self.total_secs as f32).clamp(0.0, 1.0)
        }
    }
}

#[derive(Clone, Debug)]
struct WorkerControl {
    paused: bool,
    force_refresh: bool,
    resume_wake: bool,
    device_change_refresh: bool,
    battery_wake: bool,
    shutdown: bool,
}

impl Default for WorkerControl {
    fn default() -> Self {
        Self {
            paused: true,
            force_refresh: false,
            resume_wake: false,
            device_change_refresh: false,
            battery_wake: false,
            shutdown: false,
        }
    }
}

/// Shared background telemetry service for all desktop widgets.
pub struct WidgetTelemetryService {
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
    snapshot: Arc<Mutex<WidgetTelemetrySnapshot>>,
    published_seq: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
}

impl WidgetTelemetryService {
    pub fn start(notify_hwnd: HWND, notify_msg: u32) -> Self {
        let control = Arc::new((Mutex::new(WorkerControl::default()), Condvar::new()));
        let snapshot = Arc::new(Mutex::new(WidgetTelemetrySnapshot::default()));
        let published_seq = Arc::new(AtomicU64::new(0));
        let hwnd_raw = notify_hwnd.0 as isize;

        let ctrl_bg = control.clone();
        let snap_bg = snapshot.clone();
        let seq_bg = published_seq.clone();
        let worker = std::thread::Builder::new()
            .name("cleardesk-battery".into())
            .spawn(move || {
                lower_current_thread_priority();
                run_worker(ctrl_bg, snap_bg, seq_bg, hwnd_raw, notify_msg);
            })
            .ok();

        Self {
            control,
            snapshot,
            published_seq,
            worker,
        }
    }

    pub fn configure(&self, paused: bool) {
        let (lock, cvar) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let woke = guard.paused != paused;
        guard.paused = paused;
        if woke {
            cvar.notify_one();
        }
    }

    /// Wakes the worker immediately after a widget returns from fullscreen/occluded pause so
    /// fresh telemetry is published right away without waiting for the remainder of a 5s sleep.
    pub fn wake_for_resume(&self) {
        let (lock, cvar) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.resume_wake = true;
        cvar.notify_one();
    }

    pub fn request_refresh_now(&self) {
        let (lock, cvar) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.force_refresh = true;
        cvar.notify_one();
    }

    /// Notifies the worker that a USB/HID/Bluetooth/power state change occurred so peripheral
    /// battery enumeration and live readings refresh promptly (even while paused, so returning to
    /// the desktop immediately shows newly connected/disconnected or charging devices).
    pub fn notify_device_change(&self) {
        let (lock, cvar) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.device_change_refresh = true;
        cvar.notify_one();
    }

    /// Wakes the worker to immediately re-poll wireless peripherals (for example when user input
    /// resumes after an idle period and a sleeping 2.4G mouse or keyboard wakes up).
    pub fn wake_battery_now(&self) {
        let (lock, cvar) = &*self.control;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.battery_wake = true;
        cvar.notify_one();
    }

    /// Monotonically increasing sequence counter incremented whenever new telemetry is published.
    pub fn published_seq(&self) -> u64 {
        self.published_seq.load(Ordering::Acquire)
    }

    /// Reads the latest telemetry snapshot together with its sequence counter.
    pub fn take_snapshot(&self) -> (u64, WidgetTelemetrySnapshot) {
        let snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let seq = self.published_seq.load(Ordering::Acquire);
        (seq, snap.clone())
    }

    pub fn shutdown(&mut self) {
        {
            let (lock, cvar) = &*self.control;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WidgetTelemetryService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn lower_current_thread_priority() {
    windows_core::link!("kernel32.dll" "system" fn GetCurrentThread() -> *mut core::ffi::c_void);
    windows_core::link!("kernel32.dll" "system" fn SetThreadPriority(h: *mut core::ffi::c_void, prio: i32) -> i32);
    // THREAD_PRIORITY_BELOW_NORMAL = -1
    unsafe {
        SetThreadPriority(GetCurrentThread(), -1);
    }
}

fn publish_notify(hwnd_raw: isize, msg: u32, published_seq: &AtomicU64) {
    published_seq.fetch_add(1, Ordering::AcqRel);
    if hwnd_raw != 0 {
        win::post_message(HWND(hwnd_raw as *mut core::ffi::c_void), msg, 0, 0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarDate {
    year: u16,
    month: u16,
    day: u16,
    weekday: u16, // Sunday = 0 in SYSTEMTIME.
}

impl CalendarDate {
    fn days_in_month(self) -> u16 {
        match self.month {
            2 if self.year.is_multiple_of(400)
                || (self.year.is_multiple_of(4) && !self.year.is_multiple_of(100)) =>
            {
                29
            }
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        }
    }

    fn monday_offset(self) -> u16 {
        (i32::from(self.weekday) - i32::from(self.day)).rem_euclid(7) as u16
    }
}

fn run_worker(
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
    snapshot: Arc<Mutex<WidgetTelemetrySnapshot>>,
    published_seq: Arc<AtomicU64>,
    hwnd_raw: isize,
    notify_msg: u32,
) {
    let mut poller = BatteryPoller::default();
    let (lock, cv) = &*control;
    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        while state.paused
            && !state.force_refresh
            && !state.device_change_refresh
            && !state.shutdown
        {
            state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.shutdown {
            return;
        }
        let force = std::mem::take(&mut state.force_refresh)
            | std::mem::take(&mut state.device_change_refresh);
        let wake = std::mem::take(&mut state.battery_wake);
        state.resume_wake = false;
        drop(state);
        let next = poller.poll_with_wake(force, wake);
        let mut current = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if next != current.battery {
            current.battery = next;
            publish_notify(hwnd_raw, notify_msg, &published_seq);
        }
        drop(current);
        state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !state.paused
            && !state.shutdown
            && !state.resume_wake
            && !state.force_refresh
            && !state.device_change_refresh
            && !state.battery_wake
        {
            state = cv
                .wait_timeout(state, Duration::from_secs(15))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}
