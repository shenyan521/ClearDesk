//! WOBKEY Rainy75 V2 battery read. This is not the first Rainy75's protocol.
//! Source: BatteryHub rainy75v2.rs / issue 1126, pinned in docs/PROTOCOLS.md.
use super::*;
use crate::hid::HidDevice;
use std::time::Instant;

pub struct Rainy75V2;
const LENGTH: u16 = 257;
const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";

fn management(i: &HidInterface) -> bool {
    i.vendor_id == 0x36b0 && matches!(i.product_id, 0x3071 | 0x3075)
        && i.usage_page == 0xff60 && i.usage == 0x61
}

fn control(i: &HidInterface) -> bool {
    management(i) && i.input_len == LENGTH && i.output_len == LENGTH && i.feature_len == 0
}

fn candidates(interfaces: &[HidInterface]) -> Vec<&HidInterface> {
    interfaces.iter().filter(|i| control(i) && interfaces.iter().filter(|other|
        management(other) && channel::collection_group(i) == channel::collection_group(other)
    ).count() == 1).collect()
}

fn proven(api: &HidApi, i: &HidInterface) -> bool {
    control(i) && descriptor::Descriptor::open(api, i)
        .is_some_and(|d| d.only_reports(i, 0, LENGTH, 0, LENGTH))
}

fn target(i: &HidInterface) -> Target {
    let mut t = Target::new(BackendId::Rainy75V2, i, 0);
    t.name = "WOBKEY Rainy75 V2".into(); t.family = DeviceFamily::Keyboard; t
}

fn request() -> [u8; LENGTH as usize] {
    let mut r = [0; LENGTH as usize]; r[..5].copy_from_slice(&[0, 0xbe, 0xbb, 4, 0xed]); r
}

fn battery(frame: &[u8]) -> Option<Battery> {
    // Capacity is 256 payload bytes, but the complete embedded frame can be
    // returned without padding. Validate its boundary rather than requiring padding.
    if !(6..=usize::from(LENGTH - 1)).contains(&frame.len()) || frame[..2] != [0xbe, 0xbb]
        || !matches!(frame[2], 6 | 10 | 14) || frame.get(usize::from(frame[2]) - 1) != Some(&0xed)
        || !(1..=100).contains(&frame[3]) || frame[4] > 2 { return None; }
    // Full is a state, not permission to replace the device's value with 100.
    Some(Battery { percent: Some(frame[3]), charging: Some(frame[4] == 2),
        estimated_percent: None, voltage_mv: None, approximate: false, level: None })
}

fn read_with(t: &Target, exchange: impl FnOnce(&[u8]) -> Option<Vec<u8>>) -> Result<Snapshot, String> {
    let i = t.hid()?;
    if t.backend != BackendId::Rainy75V2 || t.address != 0 || !control(i) || t.key != target(i).key {
        return Err(UNAVAILABLE.into());
    }
    let frame = exchange(&request()).ok_or(UNAVAILABLE)?;
    let battery = battery(&frame).ok_or(UNAVAILABLE)?;
    let mut target = target(i); target.verified_identity = true;
    Ok(Snapshot { target, battery: Some(battery), battery_at: Some(Instant::now()),
        connected: true, battery_unavailable: false, dpi: Dpi::default(),
        polling_rate: Default::default(), sensor_mode: Default::default() })
}

impl DeviceBackend for Rainy75V2 {
    fn discover(&self, api: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        Ok(candidates(interfaces).into_iter().filter(|i| proven(api, i)).map(target).collect())
    }

    fn read(&self, api: &HidApi, t: &Target, _: bool) -> Result<Snapshot, String> {
        let i = t.hid()?;
        if t.backend != BackendId::Rainy75V2 || !control(i) { return Err(UNAVAILABLE.into()); }
        let lock = channel::lock(&channel::collection_group(i));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let interfaces = enumeration::scan(api)?.interfaces;
        let current = candidates(&interfaces).into_iter().find(|current|
            current.path.eq_ignore_ascii_case(&i.path) && current.serial == i.serial && proven(api, current))
            .ok_or(UNAVAILABLE)?;
        let mut device = HidDevice::open(current)?;
        read_with(t, |packet| {
            let started = Instant::now();
            let mut remaining = 32u8;
            let response = device.transact_with_input_report(packet, 0, 2000, |frame| {
                remaining = remaining.saturating_sub(1);
                battery(frame).is_some() || remaining == 0
            });
            trace::record(current, BackendId::Rainy75V2, "query-battery", 0, 0xbb, packet.len(),
                response.as_ref().map_or(0, Vec::len), started, match response.as_deref() {
                    Some(frame) if battery(frame).is_some() => trace::Outcome::Ok,
                    Some(_) => trace::Outcome::InvalidData, None => trace::Outcome::NoReply,
                });
            response
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(pid: u16, instance: &str) -> HidInterface {
        HidInterface { path: format!(r"\\?\hid#vid_36b0&pid_{pid:04x}&mi_02#8&{instance}#{{hid}}"),
            vendor_id: 0x36b0, product_id: pid, usage_page: 0xff60, usage: 0x61,
            input_len: LENGTH, output_len: LENGTH, feature_len: 0, product: "Rainy75 V2".into(), serial: "same".into() }
    }

    fn reply(length: u8, percent: u8, state: u8) -> Vec<u8> {
        let mut r = vec![0; 256]; r[..5].copy_from_slice(&[0xbe, 0xbb, length, percent, state]);
        r[usize::from(length) - 1] = 0xed; r
    }

    #[test]
    fn owner_frame_and_all_embedded_lengths_preserve_reported_percentage() {
        // Public issue 1126 vector, padded to the descriptor's full payload.
        let owner = reply(6, 87, 0);
        assert_eq!(&owner[..6], &[0xbe, 0xbb, 6, 0x57, 0, 0xed]);
        assert_eq!(battery(&owner).unwrap().percent, Some(87));
        assert_eq!(battery(&[0xbe, 0xbb, 6, 0x57, 0, 0xed, 0]).unwrap().percent, Some(87));
        for len in [6, 10, 14] { for state in 0..=2 {
            let r = reply(len, 40, state);
            for received in 0..usize::from(len) { assert!(battery(&r[..received]).is_none()); }
            for received in usize::from(len)..=256 {
                let b = battery(&r[..received]).unwrap();
                assert_eq!(b.percent, Some(40)); assert_eq!(b.charging, Some(state == 2));
            }
        }}
    }

    #[test]
    fn truncated_echo_and_malformed_packets_never_publish() {
        let r = reply(6, 87, 0);
        for len in 0..6 { assert!(battery(&r[..len]).is_none()); }
        let mut long = r.clone(); long.push(0); assert!(battery(&long).is_none());
        assert!(battery(&request()).is_none()); assert!(battery(&request()[1..]).is_none());
        for (index, value) in [(0, 0), (1, 0x65), (2, 0), (2, 4), (2, 255),
            (3, 0), (3, 101), (4, 3), (5, 0)] {
            let mut wrong = r.clone(); wrong[index] = value; assert!(battery(&wrong).is_none());
        }
    }

    #[test]
    fn every_read_requeries_and_sleep_does_not_republish_cached_battery() {
        let t = target(&interface(0x3071, "one"));
        let mut calls = 0;
        for value in [87, 86] {
            let s = read_with(&t, |packet| {
                calls += 1; assert_eq!(packet.len(), 257);
                assert_eq!(&packet[..5], &[0, 0xbe, 0xbb, 4, 0xed]);
                assert!(packet[5..].iter().all(|b| *b == 0)); Some(reply(6, value, 0))
            }).unwrap();
            assert_eq!(s.battery.unwrap().percent, Some(value));
            assert!(s.battery_at.is_some()); assert!(!s.dpi.writable && !s.polling_rate.writable);
        }
        assert_eq!(calls, 2); assert!(read_with(&t, |_| None).is_err());
    }

    #[test]
    fn instance_isolation_and_exact_endpoint_admission() {
        let one = interface(0x3071, "one"); let two = interface(0x3071, "two");
        let cable = interface(0x3075, "one");
        assert_eq!(candidates(&[one.clone(), two.clone(), cable.clone()]).len(), 3);
        assert_ne!(target(&one).key, target(&two).key); assert_ne!(target(&one).key, target(&cable).key);
        let mut duplicate = one.clone(); duplicate.output_len = 0;
        assert!(candidates(&[one.clone(), duplicate]).is_empty());
        for change in [|i: &mut HidInterface| i.product_id = 0x3002,
            |i: &mut HidInterface| i.vendor_id = 0x320f,
            |i: &mut HidInterface| i.usage = 6,
            |i: &mut HidInterface| i.usage_page = 1,
            |i: &mut HidInterface| i.input_len = 65,
            |i: &mut HidInterface| i.output_len = 65,
            |i: &mut HidInterface| i.feature_len = 257] {
            let mut wrong = one.clone(); change(&mut wrong);
            assert!(!control(&wrong)); assert!(read_with(&target(&wrong), |_| panic!("out of scope")).is_err());
        }
        let mut wrong = target(&one); wrong.backend = BackendId::ViaKeyboard;
        assert!(read_with(&wrong, |_| panic!("wrong backend")).is_err());
        let mut wrong = target(&one); wrong.key = target(&two).key;
        assert!(read_with(&wrong, |_| panic!("wrong key")).is_err());
    }
}
