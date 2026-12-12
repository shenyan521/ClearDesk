//! BenQ ZOWIE 无线鼠标只读电量后端：
//! - DW 系列（FK2-DW / U2-DW / S2-DW / EC-DW 等，`04A5:800A`）与 U2（`04A5:8008`）：
//!   同一接收器的两个厂商集合 `FF03`（16 字节 Output Report `08`）与 `FF04`（16 字节 Input Report `09`），
//!   仅发送只读电压查询 `08 B4 15`，按鼠标 LED 电压阈值曲线换算估算百分比并通过电压趋势推断底座充电态。
//! - EC-CW 系列（EC1 / EC2 / EC3-CW，有线 `04A5:8005` / 2.4G 接收器 `04A5:8006`）：
//!   65 字节双向无编号 Report `0`，仅发送只读查询 `00 A5 03`。
//!
//! 协议事实参考自 `zowie-battery-tray`（MIT）与 `Wireless-Device-Battery-Monitor`（GPL-3.0-or-later），
//! 仅发送上述只读电量指令，严禁发送其他可能重启接收器或解除配对的指令。
use super::*;
use crate::hid::HidDevice;
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock, TryLockError},
    time::{Duration, Instant},
};

pub struct Zowie;

const VID: u16 = 0x04a5;
const PID_EC_CW_WIRED: u16 = 0x8005;
const PID_EC_CW_WIRELESS: u16 = 0x8006;
const PID_U2_RECEIVER: u16 = 0x8008;
const PID_DW_RECEIVER: u16 = 0x800a;

const DW_LENGTH: u16 = 16;
const DW_OUTPUT_PAGE: u16 = 0xff03;
const DW_INPUT_PAGE: u16 = 0xff04;
const DW_OUT_REPORT: u8 = 0x08;
const DW_IN_REPORT: u8 = 0x09;

const CW_LENGTH: u16 = 65;

const DW_TIMEOUT_MS: u64 = 1500;
const CW_TIMEOUT_MS: u32 = 1000;
const SILENT_BACKOFF: Duration = Duration::from_secs(60);
const MAX_DRAIN_FRAMES: usize = 16;
const MAX_REPLY_FRAMES: usize = 32;
const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Dw,
    EcCw,
}

fn kind_of(pid: u16) -> Option<Kind> {
    match pid {
        PID_DW_RECEIVER | PID_U2_RECEIVER => Some(Kind::Dw),
        PID_EC_CW_WIRED | PID_EC_CW_WIRELESS => Some(Kind::EcCw),
        _ => None,
    }
}

fn default_name(pid: u16) -> &'static str {
    match pid {
        PID_U2_RECEIVER => "ZOWIE U2",
        PID_DW_RECEIVER => "ZOWIE DW Wireless",
        PID_EC_CW_WIRED | PID_EC_CW_WIRELESS => "ZOWIE EC-CW",
        _ => "ZOWIE Wireless",
    }
}

fn dw_output(i: &HidInterface) -> bool {
    i.vendor_id == VID
        && kind_of(i.product_id) == Some(Kind::Dw)
        && i.usage_page == DW_OUTPUT_PAGE
        && i.output_len == DW_LENGTH
}

fn dw_input(i: &HidInterface) -> bool {
    i.vendor_id == VID
        && kind_of(i.product_id) == Some(Kind::Dw)
        && i.usage_page == DW_INPUT_PAGE
        && i.input_len == DW_LENGTH
}

fn cw_control(i: &HidInterface) -> bool {
    i.vendor_id == VID
        && kind_of(i.product_id) == Some(Kind::EcCw)
        && (i.usage_page >= 0xff00 || i.usage_page == 0x00ff)
        && i.input_len == CW_LENGTH
        && i.output_len == CW_LENGTH
}

fn dw_pair<'a>(
    interfaces: &'a [HidInterface],
    cmd: &'a HidInterface,
) -> Option<&'a HidInterface> {
    let group = channel::collection_group(cmd);
    let outs = interfaces
        .iter()
        .filter(|i| dw_output(i) && channel::collection_group(i) == group)
        .count();
    if outs != 1 {
        return None;
    }
    let mut ins = interfaces
        .iter()
        .filter(|i| dw_input(i) && channel::collection_group(i) == group);
    let first = ins.next()?;
    ins.next().is_none().then_some(first)
}

fn cw_unique(interfaces: &[HidInterface], iface: &HidInterface) -> bool {
    let group = channel::collection_group(iface);
    interfaces
        .iter()
        .filter(|i| cw_control(i) && channel::collection_group(i) == group)
        .count()
        == 1
}

fn prove_dw(api: &HidApi, cmd: &HidInterface, rep: &HidInterface) -> bool {
    dw_output(cmd)
        && dw_input(rep)
        && descriptor::Descriptor::open(api, cmd)
            .is_some_and(|d| d.output_report_ids(cmd, DW_LENGTH, &[DW_OUT_REPORT]))
        && descriptor::Descriptor::open(api, rep)
            .is_some_and(|d| d.input_report_ids(rep, DW_LENGTH, &[DW_IN_REPORT]))
}

fn prove_cw(api: &HidApi, iface: &HidInterface) -> bool {
    cw_control(iface)
        && descriptor::Descriptor::open(api, iface)
            .is_some_and(|d| d.only_input_output_report(iface, 0, CW_LENGTH))
}

fn target(interface: &HidInterface) -> Target {
    let mut target = Target::new(BackendId::Zowie, interface, 0);
    target.name = default_name(interface.product_id).into();
    target.family = DeviceFamily::Mouse;
    target
}

fn valid_target(original: &Target) -> bool {
    original.backend == BackendId::Zowie
        && original.address == 0
        && original.hid().is_ok_and(|iface| {
            (dw_output(iface) || cw_control(iface)) && original.key == target(iface).key
        })
}

fn discover_with(
    interfaces: &[HidInterface],
    mut prove_dw_pair: impl FnMut(&HidInterface, &HidInterface) -> bool,
    mut prove_cw_iface: impl FnMut(&HidInterface) -> bool,
) -> Vec<Target> {
    let mut targets = Vec::new();
    for iface in interfaces {
        if dw_output(iface) {
            if let Some(rep) = dw_pair(interfaces, iface) {
                if prove_dw_pair(iface, rep) {
                    targets.push(target(iface));
                }
            }
        } else if cw_control(iface) && cw_unique(interfaces, iface) && prove_cw_iface(iface) {
            targets.push(target(iface));
        }
    }
    targets
}

/// 构造 DW / U2 只读电量查询帧（16 字节）：`08 B4 15 00 ...`。
fn dw_request() -> [u8; DW_LENGTH as usize] {
    let mut r = [0u8; DW_LENGTH as usize];
    r[..3].copy_from_slice(&[DW_OUT_REPORT, 0xb4, 0x15]);
    r
}

/// 解析 DW / U2 电量回包，返回毫伏电压；`Some(0)` 表示鼠标未连接/已关机。
fn parse_dw_voltage_mv(r: &[u8]) -> Option<u16> {
    if r.len() < 5 || r[0] != DW_IN_REPORT || r[1] == 0xe6 || r[4] != 0xc8 {
        return None;
    }
    let raw = u16::from_be_bytes([r[1], r[2]]);
    let mv = raw.checked_mul(10)?;
    if mv == 0 || (3000..=4500).contains(&mv) {
        Some(mv)
    } else {
        None
    }
}

/// 构造 EC-CW 只读电量查询帧（65 字节）：`00 A5 03 00 ...`。
fn cw_request() -> [u8; CW_LENGTH as usize] {
    let mut r = [0u8; CW_LENGTH as usize];
    r[1] = 0xa5;
    r[2] = 0x03;
    r
}

/// 解析 EC-CW 电量回包（含 Windows 首个零 Report ID 槽）：
/// 返回 `(mv, optional_exact_percent)`；`mv == 0` 表示未连接。
fn parse_cw_reply(packet: &[u8], r: &[u8]) -> Option<(u16, Option<u8>)> {
    if r.len() < 4 || r[0] != 0 || r == packet {
        return None;
    }
    let mv = u16::from_le_bytes([r[1], r[2]]);
    if mv != 0 && !(3000..=4500).contains(&mv) {
        return None;
    }
    let exact = (1..=100).contains(&r[3]).then_some(r[3]);
    Some((mv, exact))
}

/// 按 ZOWIE 鼠标 LED 电压阈值曲线分段线性插值估算电量百分比。
fn voltage_to_percent(mv: u16) -> u8 {
    const MV: [i32; 6] = [4200, 4000, 3890, 3760, 3680, 3500];
    const PCT: [i32; 6] = [100, 75, 50, 25, 10, 0];
    let mv = i32::from(mv);
    if mv >= MV[0] {
        return 100;
    }
    for idx in 0..MV.len() - 1 {
        if mv >= MV[idx + 1] {
            let span = MV[idx] - MV[idx + 1];
            let delta = mv - MV[idx + 1];
            let pct = PCT[idx + 1] + (PCT[idx] - PCT[idx + 1]) * delta / span;
            return pct.clamp(0, 100) as u8;
        }
    }
    0
}

/// 依据单台接收器的电压变化趋势推断充电底座在位状态：
/// 静置锂电高于 4.25 V 视为充电中；相对最低值上升 ≥ 50 mV 判定开始充电，
/// 相对最高值下降 ≥ 20 mV 判定离开底座停止充电；未确认前保持 `None`。
#[derive(Default)]
struct ChargeTrend {
    has: bool,
    charging: Option<bool>,
    peak: u16,
    trough: u16,
}

impl ChargeTrend {
    fn update(&mut self, mv: u16) -> Option<bool> {
        if !self.has {
            self.has = true;
            self.peak = mv;
            self.trough = mv;
            self.charging = (mv >= 4250).then_some(true);
            return self.charging;
        }
        match self.charging {
            Some(true) => {
                self.peak = self.peak.max(mv);
                if mv <= self.peak.saturating_sub(20) {
                    self.charging = Some(false);
                    self.trough = mv;
                }
            }
            Some(false) => {
                self.trough = self.trough.min(mv);
                if mv >= self.trough.saturating_add(50) {
                    self.charging = Some(true);
                    self.peak = mv;
                }
            }
            None => {
                self.peak = self.peak.max(mv);
                self.trough = self.trough.min(mv);
                if mv >= 4250 || mv >= self.trough.saturating_add(50) {
                    self.charging = Some(true);
                    self.peak = mv;
                } else if mv <= self.peak.saturating_sub(20) {
                    self.charging = Some(false);
                    self.trough = mv;
                }
            }
        }
        self.charging
    }
}

#[derive(Default)]
struct RuntimeState {
    trends: BTreeMap<String, ChargeTrend>,
    backoff_until: BTreeMap<String, Instant>,
}

fn runtime_state() -> &'static Mutex<RuntimeState> {
    static STATE: OnceLock<Mutex<RuntimeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RuntimeState::default()))
}

fn snapshot(interface: &HidInterface, battery: Option<Battery>, measured_at: Option<Instant>) -> Snapshot {
    let connected = battery.is_some();
    Snapshot {
        target: target(interface),
        battery,
        battery_at: measured_at,
        battery_unavailable: !connected,
        connected,
        dpi: Dpi::default(),
        polling_rate: Default::default(),
        sensor_mode: Default::default(),
    }
}

fn battery_from_dw_mv(key: &str, mv: u16, state: &mut RuntimeState) -> Option<Battery> {
    if mv == 0 {
        state.trends.remove(key);
        return None;
    }
    let charging = state.trends.entry(key.into()).or_default().update(mv);
    Some(Battery {
        percent: None,
        estimated_percent: Some(voltage_to_percent(mv)),
        charging,
        voltage_mv: Some(mv),
        approximate: true,
        level: None,
    })
}

fn battery_from_cw(pid: u16, mv: u16, exact: Option<u8>) -> Option<Battery> {
    if mv == 0 {
        return None;
    }
    let charging = (pid == PID_EC_CW_WIRED).then_some(true);
    match exact {
        Some(pct) => Some(Battery {
            percent: Some(pct),
            estimated_percent: None,
            charging,
            voltage_mv: Some(mv),
            approximate: false,
            level: None,
        }),
        None => Some(Battery {
            percent: None,
            estimated_percent: Some(voltage_to_percent(mv)),
            charging,
            voltage_mv: Some(mv),
            approximate: true,
            level: None,
        }),
    }
}

fn query_dw_with(
    cmd_iface: &HidInterface,
    now: Instant,
    state: &mut RuntimeState,
    mut write_and_read: impl FnMut(&[u8]) -> Option<Vec<u8>>,
) -> Result<Snapshot, String> {
    let key = target(cmd_iface).key;
    if state.backoff_until.get(&key).is_some_and(|until| now < *until) {
        return Err(UNAVAILABLE.into());
    }
    let packet = dw_request();
    let started = Instant::now();
    let reply = write_and_read(&packet);
    let parsed = reply.as_deref().and_then(parse_dw_voltage_mv);
    trace::record(
        cmd_iface,
        BackendId::Zowie,
        "query",
        0,
        DW_OUT_REPORT,
        packet.len(),
        reply.as_ref().map_or(0, Vec::len),
        started,
        if parsed.is_some() {
            trace::Outcome::Ok
        } else if reply.is_some() {
            trace::Outcome::InvalidData
        } else {
            trace::Outcome::NoReply
        },
    );
    let Some(mv) = parsed else {
        if reply.is_none() {
            state.backoff_until.insert(key, now + SILENT_BACKOFF);
        }
        return Err(UNAVAILABLE.into());
    };
    state.backoff_until.remove(&key);
    let measured = Instant::now();
    let battery = battery_from_dw_mv(&key, mv, state);
    Ok(snapshot(cmd_iface, battery, (mv > 0).then_some(measured)))
}

fn query_cw_with(
    iface: &HidInterface,
    mut exchange: impl FnMut(&[u8], u32) -> Option<Vec<u8>>,
) -> Result<Snapshot, String> {
    let packet = cw_request();
    let started = Instant::now();
    let reply = exchange(&packet, CW_TIMEOUT_MS);
    let parsed = reply.as_deref().and_then(|r| parse_cw_reply(&packet, r));
    trace::record(
        iface,
        BackendId::Zowie,
        "query",
        0,
        0xa5,
        packet.len(),
        reply.as_ref().map_or(0, Vec::len),
        started,
        if parsed.is_some() {
            trace::Outcome::Ok
        } else if reply.is_some() {
            trace::Outcome::InvalidData
        } else {
            trace::Outcome::NoReply
        },
    );
    let Some((mv, exact)) = parsed else {
        return Err(UNAVAILABLE.into());
    };
    let measured = Instant::now();
    let battery = battery_from_cw(iface.product_id, mv, exact);
    Ok(snapshot(iface, battery, (mv > 0).then_some(measured)))
}

impl DeviceBackend for Zowie {
    fn discover(&self, api: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        Ok(discover_with(
            interfaces,
            |cmd, rep| prove_dw(api, cmd, rep),
            |iface| prove_cw(api, iface),
        ))
    }

    fn read(&self, api: &HidApi, original: &Target, _: bool) -> Result<Snapshot, String> {
        if !valid_target(original) {
            return Err(UNAVAILABLE.into());
        }
        let interfaces = enumeration::scan(api)?.interfaces;
        let orig_path = &original.hid()?.path;
        let iface = interfaces
            .iter()
            .find(|i| i.path.eq_ignore_ascii_case(orig_path))
            .ok_or(UNAVAILABLE)?;
        let lock = channel::lock(&channel::collection_group(iface));
        let _guard = match lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(UNAVAILABLE.into()),
        };

        if dw_output(iface) {
            let rep = dw_pair(&interfaces, iface).ok_or(UNAVAILABLE)?;
            if !prove_dw(api, iface, rep) {
                return Err(UNAVAILABLE.into());
            }
            let mut state = runtime_state()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let result = query_dw_with(iface, Instant::now(), &mut state, |packet| {
                // 先打开输入通道再发送查询，防止错过回包。
                let mut input = HidDevice::open_read_only(rep).ok()?;
                let mut output = HidDevice::open(iface).ok()?;
                if !output.writable
                    || output.output_len() != DW_LENGTH
                    || input.input_len() != DW_LENGTH
                {
                    return None;
                }
                for _ in 0..MAX_DRAIN_FRAMES {
                    if input.read_report(0).is_none() {
                        break;
                    }
                }
                if !output.write_output(packet, 400) {
                    return None;
                }
                let deadline = Instant::now() + Duration::from_millis(DW_TIMEOUT_MS);
                let mut last_invalid = None;
                for _ in 0..MAX_REPLY_FRAMES {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let ms = rem.as_millis().min(DW_TIMEOUT_MS as u128) as u32;
                    if ms == 0 {
                        break;
                    }
                    let Some(r) = input.read_report(ms) else {
                        break;
                    };
                    if r.first() == Some(&DW_IN_REPORT) {
                        if parse_dw_voltage_mv(&r).is_some() {
                            return Some(r);
                        }
                        last_invalid = Some(r);
                    }
                }
                last_invalid
            })?;
            if !prove_dw(api, iface, rep) {
                return Err(UNAVAILABLE.into());
            }
            Ok(result)
        } else if cw_control(iface) && cw_unique(&interfaces, iface) {
            if !prove_cw(api, iface) {
                return Err(UNAVAILABLE.into());
            }
            let mut device = HidDevice::open(iface)?;
            if !device.writable
                || device.input_len() != CW_LENGTH
                || device.output_len() != CW_LENGTH
            {
                return Err(UNAVAILABLE.into());
            }
            let result = query_cw_with(iface, |packet, timeout| {
                let mut invalid = None;
                let response = device.transact(packet, timeout, |r| {
                    if parse_cw_reply(packet, r).is_some() {
                        return true;
                    }
                    invalid = Some(r.to_vec());
                    false
                });
                response.or(invalid)
            })?;
            if !prove_cw(api, iface) {
                return Err(UNAVAILABLE.into());
            }
            Ok(result)
        } else {
            Err(UNAVAILABLE.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dw_iface(pid: u16, page: u16, instance: &str) -> HidInterface {
        let is_out = page == DW_OUTPUT_PAGE;
        HidInterface {
            path: format!(
                r"\\?\hid#vid_04a5&pid_{pid:04x}&mi_01&col0{}#8&{instance}&0&0000#{{hid}}",
                if is_out { 2 } else { 3 }
            ),
            vendor_id: VID,
            product_id: pid,
            usage_page: page,
            usage: 1,
            input_len: if is_out { 0 } else { DW_LENGTH },
            output_len: if is_out { DW_LENGTH } else { 0 },
            feature_len: 0,
            serial: String::new(),
            product: "ZOWIE Wireless Receiver".into(),
        }
    }

    fn cw_iface(pid: u16, instance: &str) -> HidInterface {
        HidInterface {
            path: format!(
                r"\\?\hid#vid_04a5&pid_{pid:04x}&mi_01&col02#8&{instance}&0&0000#{{hid}}"
            ),
            vendor_id: VID,
            product_id: pid,
            usage_page: 0xff00,
            usage: 1,
            input_len: CW_LENGTH,
            output_len: CW_LENGTH,
            feature_len: 0,
            serial: String::new(),
            product: "ZOWIE EC-CW".into(),
        }
    }

    #[test]
    fn dw_request_and_replies_match_protocol_spec() {
        let req = dw_request();
        assert_eq!(req.len(), 16);
        assert_eq!(&req[..3], &[0x08, 0xb4, 0x15]);
        assert!(req[3..].iter().all(|&b| b == 0));

        let mut r = [0u8; 16];
        r[..5].copy_from_slice(&[0x09, 0x01, 0x86, 0x00, 0xc8]); // 390 -> 3900 mV
        assert_eq!(parse_dw_voltage_mv(&r), Some(3900));
        r[1] = 0;
        r[2] = 0;
        assert_eq!(parse_dw_voltage_mv(&r), Some(0)); // 未连接 / 关机

        // 错误哨兵 0xE6、错误标记、错误 Report ID、短帧与越界电压均应拒绝。
        assert_eq!(parse_dw_voltage_mv(&[0x09, 0xe6, 0x00, 0x00, 0xc8]), None);
        assert_eq!(parse_dw_voltage_mv(&[0x09, 0x01, 0x86, 0x00, 0x00]), None);
        assert_eq!(parse_dw_voltage_mv(&[0x08, 0x01, 0x86, 0x00, 0xc8]), None);
        assert_eq!(parse_dw_voltage_mv(&[0x09, 0x01]), None);
        assert_eq!(parse_dw_voltage_mv(&[0x09, 0x00, 0x64, 0x00, 0xc8]), None); // 1000 mV 越界
    }

    #[test]
    fn voltage_curve_and_dock_charge_trend_behave_predictably() {
        assert_eq!(voltage_to_percent(4300), 100);
        assert_eq!(voltage_to_percent(4200), 100);
        assert_eq!(voltage_to_percent(4000), 75);
        assert_eq!(voltage_to_percent(3890), 50);
        assert_eq!(voltage_to_percent(3760), 25);
        assert_eq!(voltage_to_percent(3680), 10);
        assert_eq!(voltage_to_percent(3500), 0);
        assert_eq!(voltage_to_percent(3400), 0);

        let mut trend = ChargeTrend::default();
        assert_eq!(trend.update(3900), None);
        assert_eq!(trend.update(3880), Some(false)); // -20 mV -> 放电
        assert_eq!(trend.update(3930), Some(true)); // +50 mV -> 底座充电
        assert_eq!(trend.update(4300), Some(true));
        assert_eq!(trend.update(4270), Some(false)); // -30 mV -> 离开底座

        let mut high = ChargeTrend::default();
        assert_eq!(high.update(4260), Some(true)); // 首次读数高于 4.25 V -> 充电中
    }

    #[test]
    fn dw_discovery_requires_unique_sibling_collections_and_isolates_dual_receivers() {
        let out1 = dw_iface(PID_DW_RECEIVER, DW_OUTPUT_PAGE, "one");
        let in1 = dw_iface(PID_DW_RECEIVER, DW_INPUT_PAGE, "one");
        let out2 = dw_iface(PID_U2_RECEIVER, DW_OUTPUT_PAGE, "two");
        let in2 = dw_iface(PID_U2_RECEIVER, DW_INPUT_PAGE, "two");

        let found = discover_with(
            &[out1.clone(), in1.clone(), out2.clone(), in2.clone()],
            |_, _| true,
            |_| true,
        );
        assert_eq!(found.len(), 2);
        assert_ne!(found[0].key, found[1].key);
        assert_eq!(found[0].name, "ZOWIE DW Wireless");
        assert_eq!(found[1].name, "ZOWIE U2");

        // 缺少 FF04 输入集合时绝不发现设备。
        assert!(discover_with(std::slice::from_ref(&out1), |_, _| true, |_| true).is_empty());

        // 同接收器存在重复输入集合时拒绝（歧义门禁）。
        let mut dup_in = in1.clone();
        dup_in.path = dup_in.path.replace("col03", "col04");
        assert!(discover_with(&[out1, in1, dup_in], |_, _| true, |_| true).is_empty());
    }

    #[test]
    fn dw_silent_backoff_and_offline_clearance_work_without_stale_percent() {
        let cmd = dw_iface(PID_DW_RECEIVER, DW_OUTPUT_PAGE, "one");
        let mut state = RuntimeState::default();
        let t0 = Instant::now();

        // 无回复时记录 60 秒退避，期间不再反复发包。
        assert!(query_dw_with(&cmd, t0, &mut state, |_| None).is_err());
        let mut called = false;
        assert!(query_dw_with(&cmd, t0 + Duration::from_secs(10), &mut state, |_| {
            called = true;
            None
        })
        .is_err());
        assert!(!called);

        // 退避期满后收到有效电压包，发布估算电量并清除退避。
        let mut ok_reply = vec![0u8; 16];
        ok_reply[..5].copy_from_slice(&[0x09, 0x01, 0x90, 0x00, 0xc8]); // 400 -> 4000 mV -> 75%
        let snap = query_dw_with(&cmd, t0 + SILENT_BACKOFF, &mut state, |_| {
            Some(ok_reply.clone())
        })
        .unwrap();
        let bat = snap.battery.unwrap();
        assert!(snap.connected && !snap.battery_unavailable);
        assert_eq!(bat.percent, None);
        assert_eq!(bat.estimated_percent, Some(75));
        assert!(bat.approximate);
        assert_eq!(bat.voltage_mv, Some(4000));
        assert!(!snap.dpi.writable && !snap.polling_rate.writable && !snap.sensor_mode.writable);

        // 鼠标休眠/断开返回 0 mV 时立即清空电量并标为离线。
        let mut offline_reply = vec![0u8; 16];
        offline_reply[..5].copy_from_slice(&[0x09, 0x00, 0x00, 0x00, 0xc8]);
        let off = query_dw_with(&cmd, t0 + SILENT_BACKOFF + Duration::from_secs(1), &mut state, |_| {
            Some(offline_reply.clone())
        })
        .unwrap();
        assert!(!off.connected && off.battery.is_none() && off.battery_unavailable);
    }

    #[test]
    fn ec_cw_parses_exact_level_voltage_fallback_and_rejects_echo() {
        let req = cw_request();
        assert_eq!(req.len(), 65);
        assert_eq!(&req[..3], &[0x00, 0xa5, 0x03]);
        // 原样回显必须被拒绝。
        assert_eq!(parse_cw_reply(&req, &req), None);

        let mut reply = vec![0u8; 65];
        reply[1..3].copy_from_slice(&4000u16.to_le_bytes());
        reply[3] = 64;
        let wireless = cw_iface(PID_EC_CW_WIRELESS, "cw1");
        let snap = query_cw_with(&wireless, |_, _| Some(reply.clone())).unwrap();
        let bat = snap.battery.unwrap();
        assert_eq!(bat.percent, Some(64));
        assert!(!bat.approximate);
        assert_eq!(bat.voltage_mv, Some(4000));
        assert_eq!(bat.charging, None);

        // 电量字节为 0 时按电压换算估算百分比，有线模式标为充电中。
        reply[3] = 0;
        let wired = cw_iface(PID_EC_CW_WIRED, "cw2");
        let wired_snap = query_cw_with(&wired, |_, _| Some(reply.clone())).unwrap();
        let wired_bat = wired_snap.battery.unwrap();
        assert_eq!(wired_bat.percent, None);
        assert_eq!(wired_bat.estimated_percent, Some(75));
        assert!(wired_bat.approximate);
        assert_eq!(wired_bat.charging, Some(true));

        // 0 mV 表示未连接。
        reply[1..3].copy_from_slice(&0u16.to_le_bytes());
        let off = query_cw_with(&wireless, |_, _| Some(reply.clone())).unwrap();
        assert!(!off.connected && off.battery.is_none());
    }
}
