use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows_core::GUID;

const BATTERY_POLL_INTERVAL: Duration = Duration::from_secs(180);
const BATTERY_CHARGING_POLL_INTERVAL: Duration = Duration::from_secs(60);
const BATTERY_WAKE_MIN_GAP: Duration = Duration::from_secs(15);
const BATTERY_FORCE_DEBOUNCE: Duration = Duration::from_millis(1500);
pub const BATTERY_IDLE_TIMEOUT_MS: u32 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Mouse,
    Keyboard,
    Headset,
    Controller,
    System,
    Other,
}

impl DeviceKind {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Mouse => "\u{E962}",      // Mouse
            Self::Keyboard => "\u{E765}",   // KeyboardClassic
            Self::Headset => "\u{E7F6}",    // Headphone
            Self::Controller => "\u{E7FC}", // Game
            Self::System => "\u{E7F8}",     // Laptop / Battery
            Self::Other => "\u{E95F}",      // Devices
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatteryDevice {
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    pub transport: &'static str, // "2.4G" | "蓝牙" | "HID" | "系统"
    pub percent: Option<u8>,
    pub charging: bool,
    pub asleep: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatterySnapshot {
    pub devices: Vec<BatteryDevice>,
    pub scanned: bool,
    pub updated_hms: String,
    pub failed: bool,
}
windows_core::link!("kernel32.dll" "system" fn GetTickCount() -> u32);
windows_core::link!("user32.dll" "system" fn GetLastInputInfo(info: *mut LASTINPUTINFO) -> i32);
windows_core::link!("user32.dll" "system" fn RegisterDeviceNotificationW(recipient: *mut c_void, filter: *const c_void, flags: u32) -> *mut c_void);
windows_core::link!("user32.dll" "system" fn UnregisterDeviceNotification(handle: *mut c_void) -> i32);

#[repr(C)]
#[allow(clippy::upper_case_acronyms)]
struct LASTINPUTINFO {
    cb_size: u32,
    dw_time: u32,
}

#[repr(C)]
struct DEV_BROADCAST_DEVICEINTERFACE_W {
    dbcc_size: u32,
    dbcc_devicetype: u32,
    dbcc_reserved: u32,
    dbcc_classguid: GUID,
    dbcc_name: [u16; 1],
}

/// RAII handle for Win32 `RegisterDeviceNotificationW` (HID + Bluetooth arrival/removal).
pub struct DeviceNotifyGuard {
    handle: *mut c_void,
}

impl Drop for DeviceNotifyGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle was returned by `RegisterDeviceNotificationW`.
            unsafe {
                UnregisterDeviceNotification(self.handle);
            }
        }
    }
}

/// Registers `hwnd` to receive `WM_DEVICECHANGE` for all device interface classes
/// (covering USB HID dongles/cables and Classic/LE Bluetooth connections).
pub fn register_device_notifications(hwnd: crate::HWND) -> Option<DeviceNotifyGuard> {
    if hwnd.0.is_null() {
        return None;
    }
    const DBT_DEVTYP_DEVICEINTERFACE: u32 = 5;
    const DEVICE_NOTIFY_ALL_INTERFACE_CLASSES: u32 = 0x0000_0004;
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE,
        dbcc_reserved: 0,
        dbcc_classguid: GUID::zeroed(),
        dbcc_name: [0],
    };
    // SAFETY: `filter` has valid `dbcc_size` and lives for the synchronous registration call.
    let handle = unsafe {
        RegisterDeviceNotificationW(
            hwnd.0,
            (&raw const filter).cast(),
            DEVICE_NOTIFY_ALL_INTERFACE_CLASSES,
        )
    };
    (!handle.is_null()).then_some(DeviceNotifyGuard { handle })
}

/// Returns milliseconds elapsed since the last mouse/keyboard input on the desktop.
pub fn last_input_idle_ms() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cb_size: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dw_time: 0,
    };
    // SAFETY: plain Win32 query on stack-allocated `LASTINPUTINFO`.
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return None;
    }
    let now = unsafe { GetTickCount() };
    Some(now.wrapping_sub(info.dw_time))
}

/// Formats the current local wall-clock time as `HH:MM:SS`.
pub fn local_hms_string() -> String {
    crate::sys_perf::local_hms()
}
#[derive(Default)]
pub struct BatteryPoller {
    last_poll: Option<Instant>,
    snapshot: BatterySnapshot,
    input_idle: bool,
}
impl BatteryPoller {
    #[cfg(test)]
    fn poll_due(&mut self, now: Instant, idle_ms: Option<u32>, force: bool) -> bool {
        self.poll_due_with_wake(now, idle_ms, force, false)
    }

    fn poll_due_with_wake(
        &mut self,
        now: Instant,
        idle_ms: Option<u32>,
        force: bool,
        wake: bool,
    ) -> bool {
        let idle = idle_ms.is_some_and(|ms| ms >= BATTERY_IDLE_TIMEOUT_MS);
        let resumed = self.input_idle && !idle;
        if idle != self.input_idle {
            tracing::info!(idle, "Peripheral battery input idle state changed");
        }
        self.input_idle = idle;
        if force {
            if self
                .last_poll
                .is_some_and(|last| now.saturating_duration_since(last) < BATTERY_FORCE_DEBOUNCE)
            {
                return false;
            }
            self.last_poll = Some(now);
            return true;
        }
        if idle {
            return false;
        }
        let any_charging = self.snapshot.devices.iter().any(|d| d.charging);
        let interval = if any_charging {
            BATTERY_CHARGING_POLL_INTERVAL
        } else {
            BATTERY_POLL_INTERVAL
        };
        let wake_due = (resumed || wake)
            && self
                .last_poll
                .is_none_or(|last| now.saturating_duration_since(last) >= BATTERY_WAKE_MIN_GAP);
        if !wake_due
            && self
                .last_poll
                .is_some_and(|last| now.saturating_duration_since(last) < interval)
        {
            return false;
        }
        self.last_poll = Some(now);
        true
    }

    pub fn poll_with_wake(&mut self, force: bool, wake: bool) -> BatterySnapshot {
        if self.poll_due_with_wake(Instant::now(), last_input_idle_ms(), force, wake) {
            self.apply_scan(x_battery_reader::scan());
        }
        self.snapshot.clone()
    }

    fn apply_scan(&mut self, result: Result<Vec<x_battery_reader::Reading>, String>) {
        use x_battery_reader::DeviceFamily;
        self.snapshot.scanned = true;
        self.snapshot.failed = result.is_err();
        let rows = match result {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "Peripheral scan failed");
                return;
            }
        };
        let mut devices = Vec::with_capacity(rows.len());
        for row in rows {
            let previous = self.snapshot.devices.iter().find(|d| d.key == row.key);
            devices.push(BatteryDevice {
                kind: match row.family {
                    DeviceFamily::Mouse => DeviceKind::Mouse,
                    DeviceFamily::Keyboard => DeviceKind::Keyboard,
                    DeviceFamily::Headset => DeviceKind::Headset,
                    DeviceFamily::Gamepad => DeviceKind::Controller,
                    DeviceFamily::Unknown => DeviceKind::Other,
                },
                transport: if row.backend == "Bluetooth" {
                    "蓝牙"
                } else {
                    row.backend
                },
                key: row.key,
                name: row.name,
                asleep: row.asleep,
                charging: row.charging,
                percent: if row.asleep {
                    previous.and_then(|d| d.percent)
                } else {
                    row.percent
                },
            });
        }
        self.snapshot.devices = devices;
        self.snapshot.updated_hms = local_hms_string();
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_poll_interval_is_three_minutes() {
        let mut poller = BatteryPoller::default();
        let start = Instant::now();
        assert!(poller.poll_due(start, Some(0), false));
        for seconds in (5..180).step_by(5) {
            assert!(!poller.poll_due(start + Duration::from_secs(seconds), Some(0), false));
        }
        assert!(poller.poll_due(start + Duration::from_secs(180), Some(0), false));
    }

    #[test]
    fn input_idle_stops_device_reads_until_activity_resumes() {
        let mut poller = BatteryPoller::default();
        let start = Instant::now();
        assert!(poller.poll_due(start, Some(0), false));
        assert!(!poller.poll_due(start + Duration::from_secs(30), Some(30_000), false));
        assert!(!poller.poll_due(start + Duration::from_secs(300), Some(300_000), false));
        assert!(poller.poll_due(start + Duration::from_secs(301), Some(0), false));
        assert!(!poller.poll_due(start + Duration::from_secs(306), Some(0), false));
    }

    #[test]
    fn explicit_refresh_can_read_once_while_idle_without_restarting_automatic_reads() {
        let mut poller = BatteryPoller::default();
        let start = Instant::now();
        assert!(!poller.poll_due(start, Some(30_000), false));
        assert!(poller.poll_due(start, Some(30_000), true));
        assert!(!poller.poll_due(start + Duration::from_secs(60), Some(90_000), false));
    }

    #[test]
    fn failure_keeps_last_success_but_disconnect_clears_it() {
        let mut poller = BatteryPoller::default();
        poller.last_poll = Some(Instant::now());
        poller.snapshot = BatterySnapshot {
            devices: vec![BatteryDevice {
                key: "test:keyboard".into(),
                name: "Keyboard".into(),
                kind: DeviceKind::Keyboard,
                transport: "2.4G",
                percent: Some(75),
                charging: false,
                asleep: false,
            }],
            scanned: true,
            failed: false,
            updated_hms: "12:34:56".into(),
        };
        let previous = poller.snapshot.clone();
        poller.apply_scan(Err("busy".into()));
        assert!(poller.snapshot.failed);
        assert_eq!(poller.snapshot.devices, previous.devices);
        assert_eq!(poller.snapshot.updated_hms, previous.updated_hms);
        poller.apply_scan(Ok(vec![]));
        assert!(!poller.snapshot.failed);
        assert!(poller.snapshot.devices.is_empty());
    }
}
