//! MAX102 2.4 GHz SONiX battery query. Protocol source: BatteryHub 7f78da5.
//! Exact model/interface only; no configuration commands or inferred charging flags.
use super::*;
use crate::hid::HidDevice;
use std::time::Instant;

pub struct WeikavMax102;
const LENGTH: u16 = 33;
const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";

fn management(i: &HidInterface) -> bool {
    i.vendor_id == 0x342d && i.product_id == 0xe537 && i.usage_page == 0xff60 && i.usage == 0x61
}

fn control(i: &HidInterface) -> bool {
    management(i) && i.product.eq_ignore_ascii_case("MAX102-2.4G")
        && i.input_len == LENGTH && i.output_len == LENGTH && i.feature_len == 0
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
    let mut t = Target::new(BackendId::WeikavMax102, i, 0);
    t.name = "WEIKAV MAX102".into();
    t.family = DeviceFamily::Keyboard;
    t
}

fn request() -> [u8; LENGTH as usize] {
    let mut r = [0; LENGTH as usize];
    r[1] = 0x20;
    r[2] = 1;
    r[32] = 0x21; // Additive checksum of payload bytes 0..30.
    r
}

fn percent(frame: &[u8]) -> Option<u8> {
    // Report 0 has already been stripped by the descriptor-proven transport.
    if frame.len() != 32 || frame[..3] != [0x20, 1, 0] || frame[3] > 100
        || frame == &request()[1..] { return None; }
    Some(frame[3])
}

fn read_with(t: &Target, exchange: impl FnOnce(&[u8]) -> Option<Vec<u8>>) -> Result<Snapshot, String> {
    let i = t.hid()?;
    if t.backend != BackendId::WeikavMax102 || t.address != 0 || !control(i) || t.key != target(i).key {
        return Err(UNAVAILABLE.into());
    }
    let frame = exchange(&request()).ok_or(UNAVAILABLE)?;
    let value = percent(&frame).ok_or(UNAVAILABLE)?;
    // This protocol uses zero for an absent/offline keyboard, not a fresh 0% sample.
    let mut target = target(i);
    target.verified_identity = true;
    Ok(Snapshot { target, connected: value != 0,
        battery: (value != 0).then_some(Battery { percent: Some(value), charging: None,
            estimated_percent: None, voltage_mv: None, approximate: false, level: None }),
        battery_at: (value != 0).then(Instant::now), battery_unavailable: value == 0,
        dpi: Dpi::default(), polling_rate: Default::default(), sensor_mode: Default::default() })
}

impl DeviceBackend for WeikavMax102 {
    fn discover(&self, api: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        Ok(candidates(interfaces).into_iter().filter(|i| proven(api, i)).map(target).collect())
    }

    fn read(&self, api: &HidApi, t: &Target, _: bool) -> Result<Snapshot, String> {
        let i = t.hid()?;
        if t.backend != BackendId::WeikavMax102 || !control(i) { return Err(UNAVAILABLE.into()); }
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
            let response = device.transact_with_input_report(packet, 0, 800, |frame| {
                remaining = remaining.saturating_sub(1);
                percent(frame).is_some() || remaining == 0
            });
            trace::record(current, BackendId::WeikavMax102, "query-battery", 0, 0x20, packet.len(),
                response.as_ref().map_or(0, Vec::len), started, match response.as_deref() {
                    Some(frame) if percent(frame).is_some() => trace::Outcome::Ok,
                    Some(_) => trace::Outcome::InvalidData, None => trace::Outcome::NoReply,
                });
            response
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(instance: &str) -> HidInterface {
        HidInterface { path: format!(r"\\?\hid#vid_342d&pid_e537&mi_02&col01#8&{instance}&0001#{{hid}}"),
            vendor_id: 0x342d, product_id: 0xe537, usage_page: 0xff60, usage: 0x61,
            input_len: LENGTH, output_len: LENGTH, feature_len: 0,
            product: "MAX102-2.4G".into(), serial: "same".into() }
    }

    fn reply(value: u8) -> Vec<u8> {
        let mut r = vec![0; 32]; r[..4].copy_from_slice(&[0x20, 1, 0, value]); r
    }

    #[test]
    fn exact_query_accepts_percentages_and_zero_only_means_disconnected() {
        let t = target(&interface("one"));
        for value in [0, 1, 40, 100] {
            let s = read_with(&t, |packet| {
                assert_eq!(packet.len(), 33);
                assert_eq!(&packet[..4], &[0, 0x20, 1, 0]);
                assert!(packet[4..32].iter().all(|b| *b == 0));
                assert_eq!(packet[32], 0x21);
                Some(reply(value))
            }).unwrap();
            assert_eq!(s.connected, value != 0);
            assert_eq!(s.battery_at.is_some(), value != 0);
            assert_eq!(s.battery_unavailable, value == 0);
            assert_eq!(s.battery.as_ref().and_then(|b| b.percent), (value != 0).then_some(value));
            assert_eq!(s.battery.as_ref().and_then(|b| b.charging), None);
            assert!(!s.dpi.writable && !s.polling_rate.writable);
        }
        assert!(read_with(&t, |_| None).is_err());
    }

    #[test]
    fn echoes_truncation_wrong_headers_and_invalid_levels_are_not_samples() {
        let r = reply(40);
        for len in 0..32 { assert!(percent(&r[..len]).is_none()); }
        let mut long = r.clone(); long.push(0); assert!(percent(&long).is_none());
        assert!(percent(&request()).is_none());
        assert!(percent(&request()[1..]).is_none());
        for index in 0..3 { let mut wrong = r.clone(); wrong[index] ^= 1; assert!(percent(&wrong).is_none()); }
        for value in 101..=255 { assert!(percent(&reply(value)).is_none()); }
    }

    #[test]
    fn admission_is_exact_and_same_serial_receivers_remain_independent() {
        let i = interface("one"); let j = interface("two");
        assert_eq!(candidates(&[i.clone(), j.clone()]).len(), 2);
        assert_ne!(target(&i).key, target(&j).key);
        assert!(!target(&i).same_channel(&target(&j)));
        let mut sibling = i.clone(); sibling.path = sibling.path.replace("col01", "col02");
        sibling.input_len = 0;
        assert!(candidates(&[i.clone(), sibling]).is_empty());
        for change in [|i: &mut HidInterface| i.vendor_id = 0x05ac,
            |i: &mut HidInterface| i.product_id = 0xe411,
            |i: &mut HidInterface| i.product = "other keyboard".into(),
            |i: &mut HidInterface| i.usage_page = 1,
            |i: &mut HidInterface| i.usage = 0,
            |i: &mut HidInterface| i.input_len = 64,
            |i: &mut HidInterface| i.output_len = 64,
            |i: &mut HidInterface| i.feature_len = 33] {
            let mut wrong = i.clone(); change(&mut wrong);
            assert!(candidates(std::slice::from_ref(&wrong)).is_empty());
            assert!(read_with(&target(&wrong), |_| panic!("out of scope")).is_err());
        }
        for change in [|t: &mut Target| t.backend = BackendId::ViaKeyboard,
            |t: &mut Target| t.address = 1, |t: &mut Target| t.key.push('x')] {
            let mut wrong = target(&i); change(&mut wrong);
            assert!(read_with(&wrong, |_| panic!("forged target")).is_err());
        }
    }
}
