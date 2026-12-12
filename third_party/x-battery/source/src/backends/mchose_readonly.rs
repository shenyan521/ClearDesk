//! Additional MCHOSE battery-only Feature protocols; no configuration commands.
//! Sources and admitted USB identities are pinned in docs/PROTOCOLS.md.
use super::*;
use super::feature::FeatureChannel;
use std::time::{Duration, Instant};

pub struct MchoseReadonly;
const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol { LegacyA5, Realtek, A5V2, Ultra }

// The first A5 Ultra shares a receiver PID with A5 V2, but returns a different
// status identity. Keep the existing notification-gated A5 V2 path disjoint.
pub(super) fn first_a5_ultra(i: &HidInterface) -> bool {
    i.vendor_id == 0x3837 && i.product_id == 0x100c && i.product.trim().eq_ignore_ascii_case("a5 ultra")
}

fn protocol(i: &HidInterface) -> Option<Protocol> {
    match (i.vendor_id, i.product_id) {
        (0x2023, 0xf013 | 0xf015 | 0xf018 | 0xf017 | 0xf019) if i.usage_page == 0xffff => Some(Protocol::LegacyA5),
        _ if i.usage_page != 0xff01 || i.usage != 1 => None,
        (0x3837, 0x1001 | 0x100a | 0x1012) => Some(Protocol::Realtek),
        (0x41e4, 0x1101 | 0x1102) => Some(Protocol::A5V2),
        _ if first_a5_ultra(i) => Some(Protocol::Ultra),
        (0x0bda, 0x4762) if matches!(i.product.trim().to_ascii_lowercase().as_str(),
            "a5 ultra" | "mchose a5 ultra" | "g3 mouse 8k") => Some(Protocol::Ultra),
        _ => None,
    }
}

fn control(i: &HidInterface) -> bool { protocol(i).is_some() && i.feature_len == 65 }

fn candidates(interfaces: &[HidInterface]) -> Vec<&HidInterface> {
    interfaces.iter().filter(|i| control(i) && interfaces.iter().filter(|other|
        other.vendor_id == i.vendor_id && other.product_id == i.product_id
            && other.usage_page == i.usage_page && other.usage == i.usage
            && channel::collection_group(i) == channel::collection_group(other)
    ).count() == 1).collect()
}

fn reports_with(p: Protocol, mut proven: impl FnMut(u8, u16) -> bool) -> Vec<(u8, u16)> {
    let reports: &[(u8, u16)] = match p {
        Protocol::LegacyA5 => &[(0, 65)],
        Protocol::Ultra => &[(0x11, 21)],
        Protocol::Realtek | Protocol::A5V2 => &[(0x12, 65), (0x11, 21)],
    };
    reports.iter().copied().filter(|&(id, length)| proven(id, length)).collect()
}

fn reports(api: &HidApi, i: &HidInterface) -> Vec<(u8, u16)> {
    if !control(i) { return Vec::new(); }
    let Some(d) = descriptor::Descriptor::open(api, i) else { return Vec::new(); };
    reports_with(protocol(i).unwrap(), |id, length| d.feature_byte_report(i, id, length))
}

fn target(i: &HidInterface) -> Target {
    let mut t = Target::new(BackendId::MchoseReadonly, i, 0);
    t.family = DeviceFamily::Mouse;
    t.name = match protocol(i) {
        Some(Protocol::LegacyA5) => "MCHOSE A5 Pro / Pro Max".into(),
        Some(Protocol::A5V2) => "MCHOSE A5 V2 Ultra".into(),
        _ if !i.product.trim().is_empty() => i.product.trim().into(),
        _ => "MCHOSE Mouse".into(),
    };
    t
}

fn request(p: Protocol, report: u8, length: u16) -> Vec<u8> {
    let mut packet = vec![if p == Protocol::LegacyA5 { 0 } else { 0xff }; usize::from(length)];
    if p == Protocol::LegacyA5 {
        packet[..7].copy_from_slice(&[0, 0, 0, 2, 2, 0, 0x83]);
    } else {
        packet[0] = report; packet[1] = 0xf9;
    }
    packet
}

fn battery(p: Protocol, report: u8, frame: &[u8]) -> Option<Battery> {
    let (level, charge) = if p == Protocol::LegacyA5 {
        if report != 0 || frame.len() > 65 { return None; }
        let body = if frame.first() == Some(&0) { frame.get(1..)? } else { frame };
        if body.len() < 8 || body[0] != 0xa1 || body[4..6] != [0, 0x83] { return None; }
        (body[7], body[6])
    } else {
        let length = match report { 0x11 => 21, 0x12 if p != Protocol::Ultra => 65, _ => return None };
        if !(13..=length).contains(&frame.len()) || frame[..2] != [report, 0xf9] { return None; }
        let vid = u16::from_le_bytes([!frame[2], !frame[3]]);
        let model = u16::from_le_bytes([!frame[4], !frame[5]]);
        let identity = match p {
            Protocol::Ultra => matches!(vid, 0x0001 | 0x0bda) && model == 0x4762,
            Protocol::A5V2 => matches!(vid, 0x41e4 | 0x3837) && matches!(model, 0x1101 | 0x1102 | 0x100c),
            Protocol::Realtek => matches!(vid, 0x41e4 | 0x3837) && !matches!(model, 0 | 0xffff),
            Protocol::LegacyA5 => false,
        };
        if !identity { return None; }
        (!frame[11], !frame[12])
    };
    // RF zero is an asleep placeholder on these families. Never clamp FF or
    // promote an echoed/all-zero status to a fresh measurement.
    if !(1..=100).contains(&level) { return None; }
    Some(Battery { percent: Some(level), charging: match charge {
        0 => Some(false), 1 => Some(true), _ => None,
    }, estimated_percent: None, voltage_mv: None, approximate: false, level: None })
}

trait Transport {
    fn now(&self) -> Instant;
    fn send(&mut self, packet: &[u8], timeout: u32) -> Result<(), String>;
    fn receive(&mut self, report: u8, timeout: u32) -> Result<Vec<u8>, String>;
    fn pause(&mut self, duration: Duration);
}

struct Native(FeatureChannel);
impl Transport for Native {
    fn now(&self) -> Instant { Instant::now() }
    fn send(&mut self, packet: &[u8], timeout: u32) -> Result<(), String> { self.0.send(packet, timeout) }
    fn receive(&mut self, report: u8, timeout: u32) -> Result<Vec<u8>, String> { self.0.receive_raw(report, timeout) }
    fn pause(&mut self, duration: Duration) { std::thread::sleep(duration); }
}

fn remaining(deadline: Instant, now: Instant) -> Option<u32> {
    let ms = deadline.checked_duration_since(now)?.as_millis().min(200) as u32;
    (ms > 0).then_some(ms)
}

fn query_with(p: Protocol, report: u8, length: u16, deadline: Instant, io: &mut impl Transport) -> Option<Battery> {
    let packet = request(p, report, length);
    for _ in 0..3 {
        io.send(&packet, remaining(deadline, io.now())?).ok()?;
        let pause = Duration::from_millis(if p == Protocol::LegacyA5 { 34 } else { 120 });
        if deadline.checked_duration_since(io.now())? <= pause { return None; }
        io.pause(pause);
        let frame = io.receive(report, remaining(deadline, io.now())?).ok();
        if io.now() >= deadline { return None; }
        if let Some(value) = frame.as_deref().and_then(|r| battery(p, report, r)) { return Some(value); }
    }
    None
}

fn read_with(t: &Target, available: &[(u8, u16)],
    mut query: impl FnMut(Protocol, u8, u16) -> Option<Battery>) -> Result<Snapshot, String> {
    let i = t.hid()?;
    if t.backend != BackendId::MchoseReadonly || t.address != 0 || !control(i) || t.key != target(i).key {
        return Err(UNAVAILABLE.into());
    }
    let p = protocol(i).ok_or(UNAVAILABLE)?;
    // Intersect with the fixed protocol list: even a bad caller cannot send
    // configuration commands or an unproved report through this reader.
    let battery = reports_with(p, |id, length| available.contains(&(id, length))).into_iter()
        .find_map(|(id, length)| query(p, id, length)).ok_or(UNAVAILABLE)?;
    let mut target = target(i); target.verified_identity = true;
    Ok(Snapshot { target, battery: Some(battery), battery_at: Some(Instant::now()),
        connected: true, battery_unavailable: false, dpi: Dpi::default(),
        polling_rate: Default::default(), sensor_mode: Default::default() })
}

impl DeviceBackend for MchoseReadonly {
    fn discover(&self, api: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        Ok(candidates(interfaces).into_iter().filter(|i| !reports(api, i).is_empty()).map(target).collect())
    }

    fn read(&self, api: &HidApi, t: &Target, _: bool) -> Result<Snapshot, String> {
        let i = t.hid()?;
        if t.backend != BackendId::MchoseReadonly { return Err(UNAVAILABLE.into()); }
        let lock = channel::lock(&channel::collection_group(i));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let interfaces = enumeration::scan(api)?.interfaces;
        let current = candidates(&interfaces).into_iter().find(|current|
            current.path.eq_ignore_ascii_case(&i.path) && current.serial == i.serial
                && protocol(current) == protocol(i)).ok_or(UNAVAILABLE)?;
        let available = reports(api, current);
        let deadline = Instant::now() + Duration::from_millis(1800);
        read_with(t, &available, |p, report, length| {
            let started = Instant::now();
            let mut io = Native(FeatureChannel::open_with_length(current, usize::from(length)).ok()?);
            let sample = query_with(p, report, length, deadline, &mut io);
            trace::record(current, BackendId::MchoseReadonly, "query-battery", u16::from(report),
                if p == Protocol::LegacyA5 { 0x83 } else { 6 }, usize::from(length), 0, started,
                if sample.is_some() { trace::Outcome::Ok } else { trace::Outcome::NoReply });
            sample
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn interface(vid: u16, pid: u16, name: &str, instance: &str) -> HidInterface {
        HidInterface { path: format!(r"\\?\hid#vid_{vid:04x}&pid_{pid:04x}&mi_02&col01#8&{instance}&0001#{{hid}}"),
            vendor_id: vid, product_id: pid, usage_page: if vid == 0x2023 { 0xffff } else { 0xff01 },
            usage: 1, input_len: 0, output_len: 0, feature_len: 65,
            product: name.into(), serial: "shared".into() }
    }

    fn inverted(report: u8, vid: u16, model: u16, level: u8, charge: u8) -> Vec<u8> {
        let mut frame = vec![0xff; if report == 0x11 { 21 } else { 65 }];
        frame[0] = report; frame[1] = 0xf9;
        for (index, byte) in vid.to_le_bytes().into_iter().chain(model.to_le_bytes()).enumerate() {
            frame[2 + index] = !byte;
        }
        frame[10] = !9; frame[11] = !level; frame[12] = !charge; frame
    }

    #[test]
    fn feature_admission_keeps_shared_ids_and_existing_control_backends_disjoint() {
        for (vid, pid, name, expected) in [(0x2023, 0xf013, "", Protocol::LegacyA5),
            (0x2023, 0xf015, "", Protocol::LegacyA5), (0x2023, 0xf018, "", Protocol::LegacyA5),
            (0x2023, 0xf017, "", Protocol::LegacyA5), (0x2023, 0xf019, "", Protocol::LegacyA5),
            (0x3837, 0x1001, "", Protocol::Realtek), (0x3837, 0x100a, "", Protocol::Realtek),
            (0x3837, 0x1012, "", Protocol::Realtek), (0x41e4, 0x1101, "", Protocol::A5V2),
            (0x41e4, 0x1102, "", Protocol::A5V2), (0x0bda, 0x4762, "A5 Ultra", Protocol::Ultra),
            (0x0bda, 0x4762, "MCHOSE A5 Ultra", Protocol::Ultra),
            (0x0bda, 0x4762, "g3 mouse 8k", Protocol::Ultra), (0x3837, 0x100c, "A5 Ultra", Protocol::Ultra)] {
            let i = interface(vid, pid, name, "one"); assert_eq!(protocol(&i), Some(expected)); assert!(control(&i));
            let other = interface(vid, pid, name, "two");
            assert_eq!(candidates(&[i.clone(), other.clone()]).len(), 2);
            assert_ne!(target(&i).key, target(&other).key);
            let mut sibling = i.clone();
            sibling.path = sibling.path.replace("col01", "col02").replace("&0001#", "&0002#");
            sibling.product = "Other".into();
            assert!(candidates(&[i.clone(), sibling]).is_empty());
            let mut wrong = i; wrong.usage_page = 1; assert!(!control(&wrong));
        }
        for (vid, pid, name) in [(0x2023, 0xf024, "AX5"), (0x0bda, 0x4762, "USB Receiver"),
            (0x0bda, 0x4762, "AX5 ProMax"), (0x3837, 0x100c, "A5 V2 Ultra"),
            (0x3837, 0x100b, "A7 V2"), (0x5253, 0x1020, "M7"), (0x41e4, 0x2001, "Keyboard")] {
            let i = interface(vid, pid, name, "one"); assert!(!control(&i));
            assert!(read_with(&target(&i), &[(0x11, 21)], |_, _, _| panic!("excluded device")).is_err());
        }
    }

    #[test]
    fn report_proof_is_per_report_and_fallback_remains_read_only() {
        let i = interface(0x3837, 0x1001, "K7 Ultra", "one");
        assert_eq!(reports_with(Protocol::Realtek, |id, size| id == 0x11 && size == 21), [(0x11, 21)]);
        assert!(reports_with(Protocol::Ultra, |id, _| id == 0x12).is_empty());
        let mut asked = Vec::new();
        let sample = read_with(&target(&i), &[(0x12, 65), (0x11, 21), (0x14, 65)], |p, id, len| {
            asked.push((id, len));
            if id == 0x12 { None } else { battery(p, id, &inverted(id, 0x3837, 0x1001, 58, 0)) }
        }).unwrap();
        assert_eq!(asked, [(0x12, 65), (0x11, 21)]);
        assert_eq!(sample.battery.unwrap().percent, Some(58));
        assert!(!sample.dpi.writable && !sample.polling_rate.writable);
        assert!(read_with(&target(&i), &[], |_, _, _| panic!("no proven report")).is_err());
        assert!(read_with(&target(&i), &[(0x11, 21)], |_, _, _| None).is_err());
    }

    #[test]
    fn legacy_a5_rejects_echo_ff_and_out_of_range_instead_of_clamping() {
        let valid = [0, 0xa1, 0, 0, 0, 0, 0x83, 1, 64];
        let parse = |r: &[u8]| battery(Protocol::LegacyA5, 0, r);
        assert_eq!(parse(&valid).unwrap().percent, Some(64));
        assert_eq!(parse(&valid[1..]).unwrap().charging, Some(true));
        for len in 0..valid.len() { assert!(parse(&valid[..len]).is_none()); }
        for (index, value) in [(1, 0xa3), (5, 1), (6, 0x82), (8, 0), (8, 101), (8, 255)] {
            let mut wrong = valid; wrong[index] = value; assert!(parse(&wrong).is_none());
        }
        assert!(parse(&request(Protocol::LegacyA5, 0, 65)).is_none());
        let mut unknown = valid; unknown[7] = 3; assert_eq!(parse(&unknown).unwrap().charging, None);
    }

    #[test]
    fn inverted_families_require_their_own_status_identity_and_complete_fields() {
        for (p, vid, model) in [(Protocol::Realtek, 0x3837, 0x1001),
            (Protocol::A5V2, 0x41e4, 0x1101), (Protocol::Ultra, 0x0bda, 0x4762)] {
            let valid = inverted(0x11, vid, model, 72, 1);
            assert_eq!(battery(p, 0x11, &valid).unwrap().charging, Some(true));
            for len in 0..13 { assert!(battery(p, 0x11, &valid[..len]).is_none()); }
            for (index, value) in [(0, 0x13), (1, 0xfc), (2, 0), (11, !0), (11, !101), (11, !255)] {
                let mut wrong = valid.clone(); wrong[index] = value; assert!(battery(p, 0x11, &wrong).is_none());
            }
            assert!(battery(p, 0x11, &request(p, 0x11, 21)).is_none());
            assert!(battery(p, 0x11, &[0; 21]).is_none());
        }
        // Upstream #1135 published status: first A5 Ultra, not A5 V2.
        let captured = [0x11, 0xf9, 0x25, 0xf4, 0x9d, 0xb8, 0xff, 0xfd, 0xf5, 0xfc, 0xf6, 0xaa, 0xff, 0xa6, 0xff];
        assert_eq!(battery(Protocol::Ultra, 0x11, &captured).unwrap().percent, Some(85));
        assert!(battery(Protocol::A5V2, 0x11, &captured).is_none());
        assert!(battery(Protocol::Ultra, 0x12, &inverted(0x12, 0x0bda, 0x4762, 60, 0)).is_none());
    }

    struct Mock {
        now: Instant, operations: Vec<Vec<u8>>, replies: VecDeque<Vec<u8>>, slow: bool,
    }
    impl Transport for Mock {
        fn now(&self) -> Instant { self.now }
        fn send(&mut self, packet: &[u8], timeout: u32) -> Result<(), String> {
            assert!((1..=200).contains(&timeout)); self.operations.push(packet.to_vec()); Ok(())
        }
        fn receive(&mut self, _: u8, timeout: u32) -> Result<Vec<u8>, String> {
            assert!((1..=200).contains(&timeout));
            if self.slow { self.now += Duration::from_secs(3); }
            self.replies.pop_front().ok_or_else(|| "timeout".into())
        }
        fn pause(&mut self, duration: Duration) { self.now += duration; }
    }

    #[test]
    fn feature_query_is_bounded_reissues_status_and_rejects_late_success() {
        let start = Instant::now();
        let frame = inverted(0x11, 0x3837, 0x1001, 50, 0);
        let mut io = Mock { now: start, operations: Vec::new(), replies: VecDeque::from([
            request(Protocol::Realtek, 0x11, 21), frame.clone()]), slow: false };
        let deadline = start + Duration::from_millis(1800);
        assert!(query_with(Protocol::Realtek, 0x11, 21, deadline, &mut io).is_some());
        assert_eq!(io.operations, vec![request(Protocol::Realtek, 0x11, 21); 2]);
        io.operations.clear();
        assert!(query_with(Protocol::Realtek, 0x11, 21, deadline, &mut io).is_none());
        assert_eq!(io.operations.len(), 3);
        io.now = start; io.slow = true; io.replies.push_back(frame);
        assert!(query_with(Protocol::Realtek, 0x11, 21, deadline, &mut io).is_none());
        io.operations.clear();
        assert!(query_with(Protocol::Realtek, 0x11, 21, start, &mut io).is_none());
        assert!(io.operations.is_empty());
    }
}
