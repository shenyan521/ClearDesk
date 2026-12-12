//! ClearDesk exposes only the read side of the vendored protocols.
#![allow(dead_code)]
#[path = "../source/src/backends/mod.rs"]
mod backends;
#[path = "../source/src/device.rs"]
mod device;
#[path = "../source/src/devices.rs"]
mod devices;
#[path = "../source/src/hid.rs"]
mod hid;
#[path = "../source/src/paths.rs"]
mod paths;
#[path = "../source/src/proto.rs"]
mod proto;
#[path = "../source/src/snapshot.rs"]
mod snapshot;
#[path = "../source/src/win32.rs"]
mod win32;

// Don't link the GUI's packet recorder, translation tables or configuration store.
mod capture {
    pub fn record(_: &str, _: &str, _: &[u8], _: bool) {}
}
mod settings {
    pub const DEFAULT_LOW_BATTERY_THRESHOLD: u8 = 20;
}
mod i18n {
    pub fn english() -> bool {
        false
    }
    pub fn translate(text: &str) -> &str {
        text
    }
}
#[macro_export]
macro_rules! tr {
    ($text:expr) => {
        $text
    };
}
#[macro_export]
macro_rules! trf { ($($args:tt)*) => { format!($($args)*) }; }
mod diagnostics {
    use std::{hash::BuildHasher, sync::OnceLock};
    pub fn anonymous_id(value: &str) -> u64 {
        static HASHER: OnceLock<std::collections::hash_map::RandomState> = OnceLock::new();
        HASHER.get_or_init(Default::default).hash_one(value)
    }
    pub fn unix_millis() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    }
}

pub use device::DeviceFamily;
pub struct Reading {
    pub key: String,
    pub name: String,
    pub family: DeviceFamily,
    pub backend: &'static str,
    pub percent: Option<u8>,
    pub charging: bool,
    pub asleep: bool,
}

fn reading(target: backends::Target, battery: Option<device::Battery>, asleep: bool) -> Reading {
    let sample = device::DeviceReading {
        connected: true,
        battery,
        ..Default::default()
    };
    Reading {
        key: target.key,
        name: target.name,
        family: target.family,
        backend: target.backend.name(),
        percent: sample
            .display_percent()
            .map(|p| p.value)
            .filter(|&p| p <= 100),
        charging: sample.is_charging(),
        asleep,
    }
}

pub fn scan() -> Result<Vec<Reading>, String> {
    let samples = backends::read_all(false)?;
    let mut rows = Vec::new();
    // This receiver remains visible while the RF mouse sleeps.
    if let Ok(scan) = backends::discover_backend(backends::BackendId::CompX) {
        for target in scan.targets {
            if target
                .hid()
                .is_ok_and(|i| (i.vendor_id, i.product_id) == (0x373b, 0x11fe))
                && !samples
                    .iter()
                    .any(|s| s.connected && s.target.same_channel(&target))
            {
                let battery = backends::read_target(&target, false)
                    .ok()
                    .and_then(|s| s.battery);
                let asleep = battery.is_none();
                rows.push(reading(target, battery, asleep));
            }
        }
    }
    for sample in samples.into_iter().filter(|s| s.connected) {
        rows.push(reading(sample.target, sample.battery, false));
    }
    Ok(rows)
}
