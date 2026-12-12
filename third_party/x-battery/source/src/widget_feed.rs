//! ClearDesk's local, read-only device feed. No configuration or hardware writes.
use crate::{backends, device::DeviceReading};
use serde_json::{json, Value};

pub fn path() -> std::path::PathBuf {
    crate::paths::cache_dir().join("cleardesk-devices-v1.json")
}

pub fn row(r: &DeviceReading, backend: &str) -> Value {
    json!({"key": r.key, "name": r.name, "kind": format!("{:?}", r.family),
        "bluetooth": backend == "Bluetooth", "percent": r.display_percent().map(|p| p.value),
        "charging": r.is_charging()})
}

pub fn scan() -> Result<String, String> {
    let devices = backends::read_all(false)?;
    let mut rows: Vec<_> = devices.iter().filter(|s| s.connected).map(|s| {
        row(&DeviceReading { key: s.target.key.clone(), name: s.target.name.clone(), family: s.target.family,
            connected: true, battery: s.battery.clone(), ..Default::default() }, s.target.backend.name())
    }).collect();
    // This receiver can be enumerated while the RF mouse sleeps or the GUI owns the read channel.
    // Only supplement an actual, missing physical channel; never carry a removed receiver forward.
    if let Ok(scan) = backends::discover_backend(backends::BackendId::CompX) {
        for target in scan.targets {
            if !target.hid().is_ok_and(|i| (i.vendor_id, i.product_id) == (0x373b, 0x11fe))
                || devices.iter().any(|s| s.target.same_channel(&target)) { continue; }
            let battery = backends::read_target(&target, false).ok().and_then(|s| s.battery);
            rows.push(row(&DeviceReading { key: target.key, name: target.name, family: target.family,
                connected: true, battery, ..Default::default() }, "CompX"));
        }
    }
    serde_json::to_string(&rows).map_err(|e| e.to_string())
}
