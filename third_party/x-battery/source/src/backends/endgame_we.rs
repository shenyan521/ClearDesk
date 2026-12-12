//! Endgame Gear WE: Feature 08 query, Input 09 reply on a sibling collection.
//! Protocol facts: BatteryHub endgame_we.rs / compx.rs, pinned in docs/PROTOCOLS.md.
use super::*;
use crate::hid::{HidDevice, Skipped};
use std::time::{Duration, Instant};

pub struct EndgameWe;
const LENGTH: u16 = 17;
const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";

fn identity(i: &HidInterface) -> bool { i.vendor_id == 0x3367 && i.product_id == 0x1961 }
fn command(i: &HidInterface) -> bool { identity(i) && i.usage_page == 0xff02 && i.usage == 2 }
fn notification(i: &HidInterface) -> bool { identity(i) && i.usage_page == 0xff01 && i.usage == 0 }
fn command_caps(i: &HidInterface) -> bool {
    command(i) && i.input_len == 0 && i.output_len == 0 && i.feature_len == LENGTH
}
fn notification_caps(i: &HidInterface) -> bool {
    notification(i) && i.input_len == LENGTH && i.output_len == 0 && i.feature_len == 0
}

fn pairs<'a>(interfaces: &'a [HidInterface], skipped: &[Skipped]) -> Vec<(&'a HidInterface, &'a HidInterface)> {
    interfaces.iter().filter(|i| command_caps(i)).filter_map(|tx| {
        let group = channel::collection_group(tx);
        // The observed pair shares MI_01. Do not manufacture cross-interface or
        // cross-receiver links from a common serial, VID/PID or model name.
        if interfaces.iter().filter(|i| command(i) && channel::collection_group(i) == group).count() != 1
            || skipped.iter().any(|s| {
                let mut inaccessible = tx.clone(); inaccessible.path = s.path.clone();
                channel::collection_group(&inaccessible) == group
            }) { return None; }
        let receivers: Vec<_> = interfaces.iter().filter(|i|
            notification(i) && channel::collection_group(i) == group).collect();
        match receivers.as_slice() {
            [rx] if notification_caps(rx) => Some((tx, *rx)),
            _ => None,
        }
    }).collect()
}

fn proven(api: &HidApi, tx: &HidInterface, rx: &HidInterface) -> bool {
    command_caps(tx) && notification_caps(rx)
        && descriptor::Descriptor::open(api, tx).is_some_and(|d|
            d.feature_reports(tx, LENGTH, &[8], &[8]) && d.feature_byte_report(tx, 8, LENGTH))
        && descriptor::Descriptor::open(api, rx).is_some_and(|d|
            d.single_input_byte_report_id(rx, LENGTH) == Some(9))
}

fn target(i: &HidInterface) -> Target {
    let mut t = Target::new(BackendId::EndgameWe, i, 0);
    t.name = match i.product.trim().to_ascii_lowercase().as_str() {
        "xm2we gaming receiver" => "Endgame Gear XM2we",
        "op1we gaming receiver" => "Endgame Gear OP1we",
        _ => "Endgame Gear WE Series",
    }.into();
    t.family = DeviceFamily::Mouse; t
}

fn request() -> [u8; LENGTH as usize] {
    let mut r = [0; LENGTH as usize]; r[0] = 8; r[1] = 4; r[16] = 0x49; r
}

fn battery(frame: &[u8]) -> Option<Battery> {
    if frame.len() != usize::from(LENGTH) || frame[..3] != [9, 4, 0] || frame[5] != 2
        || frame.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)) != 0x55
        || frame[6] > 100 || frame[7] > 1 { return None; }
    Some(Battery { percent: Some(frame[6]), charging: Some(frame[7] == 1),
        estimated_percent: None, voltage_mv: None, approximate: false, level: None })
}

trait Transport {
    fn now(&self) -> Instant;
    fn receive(&mut self, timeout: u32) -> Option<Vec<u8>>;
    fn send(&mut self, packet: &[u8], timeout: u32) -> Result<(), String>;
}

struct Native { input: HidDevice, output: feature::FeatureChannel }
impl Transport for Native {
    fn now(&self) -> Instant { Instant::now() }
    fn receive(&mut self, timeout: u32) -> Option<Vec<u8>> { self.input.read_report(timeout) }
    fn send(&mut self, packet: &[u8], timeout: u32) -> Result<(), String> { self.output.send(packet, timeout) }
}

fn exchange(io: &mut impl Transport) -> Option<Battery> {
    // The input handle is opened before sending; discard queued old replies.
    let mut quiet = false;
    for _ in 0..8 { if io.receive(0).is_none() { quiet = true; break; } }
    if !quiet { return None; }
    let deadline = io.now() + Duration::from_millis(800);
    io.send(&request(), 250).ok()?;
    for _ in 0..32 {
        let left = deadline.checked_duration_since(io.now())?.as_millis();
        if left == 0 { return None; }
        let frame = io.receive(left.min(550) as u32)?;
        if io.now() >= deadline { return None; }
        if let Some(value) = battery(&frame) { return Some(value); }
    }
    None
}

fn read_with(t: &Target, io: &mut impl Transport) -> Result<Snapshot, String> {
    let i = t.hid()?;
    if t.backend != BackendId::EndgameWe || t.address != 0 || !command_caps(i) || t.key != target(i).key {
        return Err(UNAVAILABLE.into());
    }
    let battery = exchange(io).ok_or(UNAVAILABLE)?;
    let mut target = target(i); target.verified_identity = true;
    Ok(Snapshot { target, battery: Some(battery), battery_at: Some(Instant::now()),
        connected: true, battery_unavailable: false, dpi: Dpi::default(),
        polling_rate: Default::default(), sensor_mode: Default::default() })
}

impl DeviceBackend for EndgameWe {
    fn discover(&self, api: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        Ok(pairs(interfaces, &[]).into_iter().filter(|(tx, rx)| proven(api, tx, rx))
            .map(|(tx, _)| target(tx)).collect())
    }

    fn read(&self, api: &HidApi, t: &Target, _: bool) -> Result<Snapshot, String> {
        let i = t.hid()?;
        if t.backend != BackendId::EndgameWe || !command_caps(i) { return Err(UNAVAILABLE.into()); }
        let lock = channel::lock(&channel::collection_group(i));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let report = enumeration::scan(api)?;
        let (tx, rx) = pairs(&report.interfaces, &report.skipped).into_iter().find(|(tx, _)|
            tx.path.eq_ignore_ascii_case(&i.path) && tx.serial == i.serial).ok_or(UNAVAILABLE)?;
        if !proven(api, tx, rx) { return Err(UNAVAILABLE.into()); }
        let input = HidDevice::open_read_only(rx)?;
        let output = feature::FeatureChannel::open(tx)?;
        let started = Instant::now();
        let result = read_with(t, &mut Native { input, output });
        trace::record(tx, BackendId::EndgameWe, "query-battery", 8, 4, 17,
            if result.is_ok() { 17 } else { 0 }, started,
            if result.is_ok() { trace::Outcome::Ok } else { trace::Outcome::NoReply });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn interface(instance: &str, tx: bool) -> HidInterface {
        let col = if tx { 5 } else { 3 };
        HidInterface { path: format!(r"\\?\hid#vid_3367&pid_1961&mi_01&col{col:02x}#8&{instance}&0&00{:02x}#{{hid}}", col - 1),
            vendor_id: 0x3367, product_id: 0x1961, usage_page: if tx { 0xff02 } else { 0xff01 },
            usage: if tx { 2 } else { 0 }, input_len: if tx { 0 } else { 17 },
            output_len: 0, feature_len: if tx { 17 } else { 0 }, product: "WE Series Gaming Receiver".into(), serial: "shared".into() }
    }

    fn reply(percent: u8, charging: u8) -> Vec<u8> {
        let mut r = vec![0; 17]; r[..8].copy_from_slice(&[9, 4, 0, 0, 0, 2, percent, charging]);
        r[16] = 0x55u8.wrapping_sub(r[..16].iter().fold(0u8, |a, b| a.wrapping_add(*b))); r
    }

    struct Mock { frames: VecDeque<Option<Vec<u8>>>, sends: usize, reads: usize, now: Instant, fail_send: bool }
    impl Mock {
        fn new(frames: Vec<Option<Vec<u8>>>) -> Self {
            Self { frames: frames.into(), sends: 0, reads: 0, now: Instant::now(), fail_send: false }
        }
    }
    impl Transport for Mock {
        fn now(&self) -> Instant { self.now }
        fn receive(&mut self, _: u32) -> Option<Vec<u8>> {
            self.reads += 1; self.now += Duration::from_millis(1); self.frames.pop_front().flatten()
        }
        fn send(&mut self, packet: &[u8], _: u32) -> Result<(), String> {
            self.sends += 1; assert!(self.reads > 0); assert_eq!(packet, request());
            if self.fail_send { Err("unavailable".into()) } else { Ok(()) }
        }
    }

    #[test]
    fn strict_response_rejects_echo_errors_truncation_and_invalid_checksum() {
        let r = reply(65, 0);
        assert_eq!(r, [9, 4, 0, 0, 0, 2, 0x41, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5]);
        assert_eq!(battery(&r).unwrap().percent, Some(65));
        assert_eq!(battery(&reply(0, 1)).unwrap().charging, Some(true));
        for len in 0..17 { assert!(battery(&r[..len]).is_none()); }
        let mut long = r.clone(); long.push(0); assert!(battery(&long).is_none());
        assert!(battery(&request()).is_none());
        for (index, value) in [(0, 8), (1, 3), (2, 1), (5, 0), (6, 101), (7, 2)] {
            let mut wrong = r.clone(); wrong[index] = value;
            wrong[16] = 0x55u8.wrapping_sub(wrong[..16].iter().fold(0u8, |a, b| a.wrapping_add(*b)));
            assert!(battery(&wrong).is_none());
        }
        let mut bad = r; bad[16] ^= 1; assert!(battery(&bad).is_none());
    }

    #[test]
    fn pairing_never_borrows_another_receiver_or_ambiguous_collection() {
        let tx = interface("one", true); let rx = interface("one", false);
        assert!(pairs(&[tx.clone(), interface("two", false)], &[]).is_empty());
        let interfaces = [tx.clone(), rx.clone(), interface("two", true), interface("two", false)];
        let p = pairs(&interfaces, &[]); assert_eq!(p.len(), 2);
        assert_ne!(target(p[0].0).key, target(p[1].0).key);
        let skipped = [Skipped { path: rx.path.clone(), reason: "locked".into() }];
        assert_eq!(pairs(&interfaces, &skipped).len(), 1);
        let mut bad = rx.clone(); bad.input_len = 8;
        assert!(pairs(&[tx.clone(), rx.clone(), bad], &[]).is_empty());
        let mut other_interface = rx.clone(); other_interface.path = other_interface.path.replace("mi_01", "mi_02");
        assert!(pairs(&[tx.clone(), other_interface], &[]).is_empty());
        let mut wrong = tx.clone(); wrong.feature_len = 65;
        assert!(pairs(&[wrong, rx.clone()], &[]).is_empty());
        let mut wrong = rx; wrong.usage = 1;
        assert!(pairs(&[tx.clone(), wrong], &[]).is_empty());
        assert_eq!(target(&tx).name, "Endgame Gear WE Series");
        assert_eq!(target(&tx).key, Target::new(BackendId::ReadonlyTable, &tx, 0).key);
    }

    #[test]
    fn query_discards_stale_frames_sends_once_and_does_not_publish_on_failure() {
        let t = target(&interface("one", true));
        let mut io = Mock::new(vec![Some(reply(90, 1)), None, Some(request().to_vec()), Some(reply(65, 0))]);
        let sample = read_with(&t, &mut io).unwrap();
        assert_eq!(sample.battery.unwrap().percent, Some(65)); assert_eq!(io.sends, 1);
        assert!(!sample.dpi.writable && !sample.polling_rate.writable);
        let mut io = Mock::new(vec![Some(reply(90, 0)); 8]);
        assert!(read_with(&t, &mut io).is_err()); assert_eq!(io.sends, 0);
        let mut io = Mock::new(vec![None, Some(reply(65, 0))]); io.fail_send = true;
        assert!(read_with(&t, &mut io).is_err()); assert_eq!(io.reads, 1);
        let mut io = Mock::new(vec![None]);
        assert!(read_with(&t, &mut io).is_err()); assert_eq!(io.sends, 1);
        let mut frames = vec![None]; frames.extend(vec![Some(vec![0; 17]); 40]);
        let mut io = Mock::new(frames); assert!(read_with(&t, &mut io).is_err()); assert_eq!(io.reads, 33);
        let mut wrong = t; wrong.backend = BackendId::ReadonlyTable;
        let mut io = Mock::new(vec![]); assert!(read_with(&wrong, &mut io).is_err());
        assert_eq!((io.reads, io.sends), (0, 0));
    }
}
