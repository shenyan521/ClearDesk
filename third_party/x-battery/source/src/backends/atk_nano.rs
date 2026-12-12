//! ATK / VXE 0xFF05 V2（64 字节）协议后端。
//! 覆盖 373B:1216 / 11DC 无线接收器及 373B:1264 / 124C 有线鼠标，
//! 支持电量、电压、充电状态、设备身份识别，以及已验证传感器的 DPI 与回报率读写。
use super::*;
use crate::{
    device::{DpiStage, DpiWriteEffect, PollingRate, SensorMode, SensorSamplingMode, StageContext},
    hid::HidDevice,
    win32::to_wide,
};
use std::{collections::BTreeMap, time::Instant};
use winapi::um::cfgmgr32::{CM_Get_Device_IDW, CM_Get_Parent, CM_Locate_DevNodeW};

pub struct AtkNano;

const OUTPUT_ID: u8 = 8;
const OUTPUT_LENGTH: u16 = 64;
const V2_MARKER: u8 = 0x72;
const V2_TARGET_DONGLE: u8 = 0;
const V2_TARGET_MOUSE: u8 = 1;
const V2_CMD_SET_RATE: u8 = 0x01;
const V2_CMD_SET_DPI: u8 = 0x02;
const V2_CMD_BATTERY: u8 = 0x07;
const V2_CMD_CONFIG: u8 = 0x09;
const V2_CMD_CHARGE: u8 = 0x0f;
const V2_CMD_READ_MEM: u8 = 0x17;
const V2_CMD_SET_SENSOR_MODE: u8 = 0x1f;
const V2_CMD_IDENTIFY: u8 = 0x4a;
const V2_CMD_ONLINE: u8 = 0x81;
const DPI_TABLE_ADDR: u16 = 1;
const DPI_TABLE_LEN: usize = 66;
const SENSOR_MODE_ADDR: u16 = 74;
const READ_MEM_CHUNK: usize = 10;
const TIMEOUT_MS: u32 = 1_000;
const PROBE_TIMEOUT_MS: u32 = 300;
const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";

/// 已验证的 0xFF05 V2 协议 PID 列表（VID 固定 0x373B）。
const SUPPORTED_PIDS: [u16; 4] = [0x1216, 0x11dc, 0x1264, 0x124c];

/// V2 回报率枚举编码（与 atk-control V2_RATE_TO_CODE 对齐）。
const V2_RATES: [(u8, u16); 7] = [
    (3, 125),
    (2, 250),
    (1, 500),
    (0, 1000),
    (6, 2000),
    (5, 4000),
    (4, 8000),
];

fn is_wireless_pid(pid: u16) -> bool {
    matches!(pid, 0x1216 | 0x11dc)
}

fn mouse_target_for_pid(pid: u16) -> u8 {
    if is_wireless_pid(pid) {
        V2_TARGET_MOUSE
    } else {
        V2_TARGET_DONGLE
    }
}

fn transport_max_rate(pid: u16) -> u16 {
    match pid {
        0x11dc | 0x1264 => 8000,
        _ => 1000,
    }
}

fn default_name_for_pid(pid: u16) -> &'static str {
    match pid {
        0x1264 => "ATK Dragonfly A9 Pro Max 2.0",
        0x124c => "VXE R1 NK",
        0x11dc => "ATK 8K NANO",
        _ => "ATK / VXE NANO",
    }
}

fn management(i: &HidInterface) -> bool {
    i.vendor_id == 0x373b
        && SUPPORTED_PIDS.contains(&i.product_id)
        && i.usage_page == 0xff05
        && i.usage == 1
}

fn capacities(i: &HidInterface) -> bool {
    management(i) && (8..=64).contains(&i.input_len) && i.output_len == OUTPUT_LENGTH
}

fn device_instance(i: &HidInterface) -> Option<String> {
    if !management(i) {
        return None;
    }
    let path = i.path.to_ascii_lowercase();
    let parts: Vec<_> = path.split('#').collect();
    if parts.len() != 4
        || parts[0] != r"\\?\hid"
        || parts[2].is_empty()
        || parts[3].is_empty()
        || path.contains('\0')
        || parts[1].contains('\\')
        || parts[2].contains('\\')
    {
        return None;
    }
    let fields: Vec<_> = parts[1].split('&').collect();
    let expected_pid = format!("pid_{:04x}", i.product_id);
    for required in ["vid_373b", expected_pid.as_str()] {
        if fields.iter().filter(|field| **field == required).count() != 1 {
            return None;
        }
    }
    if fields.iter().filter(|field| field.starts_with("vid_")).count() != 1
        || fields.iter().filter(|field| field.starts_with("pid_")).count() != 1
    {
        return None;
    }
    for prefix in ["mi_", "col"] {
        let indices: Vec<_> = fields
            .iter()
            .filter_map(|field| field.strip_prefix(prefix))
            .collect();
        if indices.len() > 1
            || indices.iter().any(|index| {
                index.len() != 2 || !index.bytes().all(|b| b.is_ascii_hexdigit())
            })
        {
            return None;
        }
    }
    Some(format!("hid\\{}\\{}", parts[1], parts[2]))
}

fn physical_parent_name(name: &str) -> bool {
    let parts: Vec<_> = name.split('\\').collect();
    if parts.len() != 3 || parts[0] != "usb" || parts[2].is_empty() {
        return false;
    }
    let fields: Vec<_> = parts[1].split('&').collect();
    fields.len() == 2
        && fields.contains(&"vid_373b")
        && SUPPORTED_PIDS
            .iter()
            .any(|pid| fields.contains(&format!("pid_{pid:04x}").as_str()))
}

fn usb_parent(i: &HidInterface) -> Option<String> {
    let mut instance = to_wide(&device_instance(i)?);
    let mut node = 0;
    if unsafe { CM_Locate_DevNodeW(&mut node, instance.as_mut_ptr(), 0) } != 0 {
        return None;
    }
    // 沿设备树向上追溯物理 USB 父节点，避免错合并不同接收器或多接口。
    for _ in 0..8 {
        let mut parent = 0;
        if unsafe { CM_Get_Parent(&mut parent, node, 0) } != 0 {
            return None;
        }
        let mut buffer = [0u16; 512];
        if unsafe { CM_Get_Device_IDW(parent, buffer.as_mut_ptr(), buffer.len() as u32, 0) } != 0 {
            return None;
        }
        let length = buffer.iter().position(|c| *c == 0)?;
        let name = String::from_utf16(&buffer[..length]).ok()?.to_ascii_lowercase();
        if physical_parent_name(&name) {
            return Some(name);
        }
        node = parent;
    }
    None
}

fn report_id(api: &HidApi, i: &HidInterface) -> Option<u8> {
    if !capacities(i) || device_instance(i).is_none() {
        return None;
    }
    let d = descriptor::Descriptor::open(api, i)?;
    let (input, output) = d.single_input_output_byte_report_ids(i, i.input_len, OUTPUT_LENGTH)?;
    (output == OUTPUT_ID).then_some(input)
}

fn select_with(
    interfaces: &[HidInterface],
    mut parent: impl FnMut(&HidInterface) -> Option<String>,
    mut proof: impl FnMut(&HidInterface) -> Option<u8>,
) -> Vec<(&HidInterface, String, u8)> {
    let mut groups: BTreeMap<String, Vec<&HidInterface>> = BTreeMap::new();
    for i in interfaces.iter().filter(|i| management(i)) {
        // 拓扑未知时保守跳过，避免把同一物理设备的多个集合当成独立通道。
        let Some(key) = parent(i).filter(|key| physical_parent_name(key)) else {
            return Vec::new();
        };
        groups.entry(key).or_default().push(i);
    }
    let mut result = Vec::new();
    for (parent, members) in groups {
        let [i] = members.as_slice() else {
            continue;
        };
        if !capacities(i) || device_instance(i).is_none() {
            continue;
        }
        if let Some(input) = proof(i) {
            result.push((*i, parent, input));
        }
    }
    result
}

fn target(i: &HidInterface, parent: &str) -> Target {
    let mut t = Target::new(BackendId::AtkNano, i, 0);
    t.key = crate::device::stable_key(&format!("atk-nano:{parent}"));
    t.name = default_name_for_pid(i.product_id).into();
    t.family = DeviceFamily::Mouse;
    t
}

/// V2 传感器步进规格；未知传感器返回 `None`，保持只读不写入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum V2Sensor {
    Step50 { min: u16, max: u16 },
    Ultra { min: u16, max: u16 },
}

impl V2Sensor {
    fn valid(self, dpi: u16) -> bool {
        match self {
            Self::Step50 { min, max } => {
                (min..=max).contains(&dpi) && dpi.is_multiple_of(if dpi <= 30000 { 50 } else { 100 })
            }
            Self::Ultra { min, max } => {
                (min..=max).contains(&dpi)
                    && dpi.is_multiple_of(if dpi <= 10000 {
                        10
                    } else if dpi <= 30000 {
                        50
                    } else {
                        100
                    })
            }
        }
    }

    fn options(self) -> Vec<u16> {
        let (min, max) = match self {
            Self::Step50 { min, max } | Self::Ultra { min, max } => (min, max),
        };
        (min..=max).filter(|dpi| self.valid(*dpi)).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct V2Profile {
    name: &'static str,
    sensor: Option<V2Sensor>,
    max_rate: u16,
    sensor_mode: bool,
}

impl V2Profile {
    fn for_identity(id: [u8; 2]) -> Option<Self> {
        match id {
            [2, 1] => Some(Self {
                name: "ATK Dragonfly A9 Pro Max 2.0",
                sensor: Some(V2Sensor::Step50 { min: 100, max: 30000 }),
                max_rate: 8000,
                sensor_mode: true,
            }),
            [2, 14] => Some(Self {
                name: "ATK Dragonfly A9 Pro Max 2.0",
                sensor: Some(V2Sensor::Ultra { min: 10, max: 42000 }),
                max_rate: 8000,
                sensor_mode: true,
            }),
            [2, 27] => Some(Self {
                name: "ATK Dragonfly A9 Pro Max 2.0",
                sensor: Some(V2Sensor::Step50 { min: 50, max: 36000 }),
                max_rate: 8000,
                sensor_mode: true,
            }),
            [2, 8] => Some(Self {
                name: "VXE R1 NK",
                sensor: Some(V2Sensor::Step50 { min: 100, max: 18000 }),
                max_rate: 1000,
                sensor_mode: false,
            }),
            // 以下型号传感器编码尚未确认，仅识别名称并禁止写入。
            [2, 34] => Some(Self {
                name: "ATK A9 Plus 3.0",
                sensor: None,
                max_rate: 1000,
                sensor_mode: false,
            }),
            [2, 19] => Some(Self {
                name: "VXE Dragonfly R2",
                sensor: None,
                max_rate: 1000,
                sensor_mode: false,
            }),
            _ => None,
        }
    }
}

fn decode_v2_sensor_mode(code: u8) -> Option<SensorSamplingMode> {
    match code {
        0 => Some(SensorSamplingMode::Basic),
        4 => Some(SensorSamplingMode::Competitive),
        5 => Some(SensorSamplingMode::CompetitiveMax),
        _ => None,
    }
}

fn encode_v2_sensor_mode(mode: SensorSamplingMode) -> Option<u8> {
    match mode {
        SensorSamplingMode::Basic => Some(0),
        SensorSamplingMode::Competitive => Some(4),
        SensorSamplingMode::CompetitiveMax => Some(5),
        SensorSamplingMode::CompetitiveMax13k => None,
    }
}

/// 构造 64 字节 V2 HID 报告帧。
fn build_v2_frame(
    target: u8,
    cmd: u8,
    param_len: u8,
    cmd_len: u8,
    data: &[u8],
) -> [u8; OUTPUT_LENGTH as usize] {
    let mut r = [0u8; OUTPUT_LENGTH as usize];
    r[0] = OUTPUT_ID;
    r[2] = V2_MARKER;
    r[3] = param_len;
    r[4] = 0;
    r[5] = target;
    r[6] = cmd;
    r[7] = cmd_len;
    let copy_len = data.len().min(r.len() - 8);
    r[8..8 + copy_len].copy_from_slice(&data[..copy_len]);
    r[1] = r[2..].iter().fold(0u8, |sum, b| sum.wrapping_add(*b));
    r
}

/// 默认无线接收器电量查询帧（与历史 `373B:1216` 抓包字节完全一致）。
#[cfg(test)]
fn request() -> [u8; OUTPUT_LENGTH as usize] {
    build_v2_frame(V2_TARGET_MOUSE, V2_CMD_BATTERY, 2, 1, &[])
}

/// 解码 0xFF05 V2 应答载荷；过滤非匹配命令、主动推送（0x73）和错误应答。
fn decode_v2_reply(r: &[u8], input: u8, capacity: u16, expected_cmd: u8) -> Option<&[u8]> {
    if !(8..=64).contains(&capacity) {
        return None;
    }
    let body = if input == 0 {
        // HidDevice 读取后会自动剥离 Windows 的 0 号报告 ID。
        if r.len() != usize::from(capacity) - 1 {
            return None;
        }
        r
    } else {
        if r.len() != usize::from(capacity) || r[0] != input {
            return None;
        }
        &r[1..]
    };
    if body.len() < 7
        || body[0] != V2_MARKER
        || body[1] != 0
        || body[3] != 0
        || body[4] != expected_cmd
    {
        return None;
    }
    let len = usize::from(body[5]);
    if len == 0 || 6 + len > body.len() {
        return None;
    }
    Some(&body[6..6 + len])
}

fn battery(r: &[u8], input: u8, capacity: u16) -> Option<Battery> {
    let payload = decode_v2_reply(r, input, capacity, V2_CMD_BATTERY)?;
    // 兼容 len == 1（仅电量百分比）和 len >= 3（百分比 + 小端毫伏电压）；拒绝截断的 len == 2。
    if payload.len() == 2 || !(1..=100).contains(&payload[0]) {
        return None;
    }
    let voltage_mv = (payload.len() >= 3)
        .then(|| u16::from_le_bytes([payload[1], payload[2]]))
        .filter(|mv| (1000..=6000).contains(mv));
    Some(Battery {
        percent: Some(payload[0]),
        charging: None,
        estimated_percent: None,
        voltage_mv,
        approximate: false,
        level: None,
    })
}

fn parse_charging(r: &[u8], input: u8, capacity: u16) -> Option<bool> {
    let payload = decode_v2_reply(r, input, capacity, V2_CMD_CHARGE)?;
    Some(payload[0] == 1 || payload[0] == 0x3b)
}

fn parse_online(r: &[u8], input: u8, capacity: u16) -> Option<bool> {
    let payload = decode_v2_reply(r, input, capacity, V2_CMD_ONLINE)?;
    Some(payload[0] != 0)
}

fn parse_identity(r: &[u8], input: u8, capacity: u16) -> Option<[u8; 2]> {
    let payload = decode_v2_reply(r, input, capacity, V2_CMD_IDENTIFY)?;
    if payload.len() < 3 {
        return None;
    }
    let id = [payload[1], payload[2]];
    (id != [0, 0] && id != [0xff, 0xff]).then_some(id)
}

fn parse_polling_rate(r: &[u8], input: u8, capacity: u16) -> Option<u16> {
    let payload = decode_v2_reply(r, input, capacity, V2_CMD_CONFIG)?;
    if payload.len() < 3 {
        return None;
    }
    V2_RATES
        .iter()
        .find(|(code, _)| *code == payload[2])
        .map(|(_, hz)| *hz)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct V2DpiEntry {
    x: u16,
    y: u16,
    bgr: [u8; 3],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct V2DpiTable {
    active: u8,
    entries: Vec<V2DpiEntry>,
    token: u64,
}

fn dpi_table_token(id: Option<[u8; 2]>, raw: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    if let Some([cid, mid]) = id {
        for b in [cid, mid] {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    for &b in raw {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn parse_v2_dpi_table(raw: &[u8], id: Option<[u8; 2]>) -> Option<V2DpiTable> {
    if raw.len() < DPI_TABLE_LEN {
        return None;
    }
    let active = raw[0];
    let count = usize::from(raw[1].clamp(1, 8));
    let mut entries = Vec::with_capacity(count);
    for idx in 0..count {
        let off = 2 + idx * 8;
        let x = u16::from_le_bytes([raw[off], raw[off + 1]]);
        let y = u16::from_le_bytes([raw[off + 2], raw[off + 3]]);
        let bgr = [raw[off + 4], raw[off + 5], raw[off + 6]];
        entries.push(V2DpiEntry { x, y, bgr });
    }
    // 裁剪当前激活档位之后的尾部空槽 (0, 0)。
    while entries.len() > usize::from(active) + 1
        && entries.last().is_some_and(|e| e.x == 0 && e.y == 0)
    {
        entries.pop();
    }
    if usize::from(active) >= entries.len()
        || entries.iter().any(|e| e.x == 0 || e.y == 0 || e.x > 50000 || e.y > 50000)
    {
        return None;
    }
    Some(V2DpiTable {
        active,
        entries,
        token: dpi_table_token(id, &raw[..DPI_TABLE_LEN]),
    })
}

trait V2Channel {
    fn exchange(
        &mut self,
        request: &[u8],
        cmd: u8,
        timeout_ms: u32,
        matcher: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Option<Vec<u8>>;
}

struct DeviceChannel {
    device: HidDevice,
    interface: HidInterface,
    input: u8,
}

impl V2Channel for DeviceChannel {
    fn exchange(
        &mut self,
        request: &[u8],
        cmd: u8,
        timeout_ms: u32,
        matcher: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Option<Vec<u8>> {
        let started = Instant::now();
        let mut remaining = 32;
        let mut matched = false;
        let response = self.device.transact_with_input_report(
            request,
            self.input,
            timeout_ms,
            |r| {
                remaining -= 1;
                if matcher(r) {
                    matched = true;
                    true
                } else {
                    remaining == 0
                }
            },
        );
        trace::record(
            &self.interface,
            BackendId::AtkNano,
            "v2-query",
            u16::from(cmd),
            OUTPUT_ID,
            request.len(),
            response
                .as_ref()
                .map_or(0, |r| r.len() + usize::from(self.input == 0)),
            started,
            match response.as_deref() {
                Some(_) if matched => trace::Outcome::Ok,
                Some(_) => trace::Outcome::InvalidData,
                None => trace::Outcome::NoReply,
            },
        );
        matched.then_some(response).flatten()
    }
}

struct Session<C> {
    channel: C,
    interface: HidInterface,
    input: u8,
    id: Option<[u8; 2]>,
    profile: Option<V2Profile>,
}

impl<C: V2Channel> Session<C> {
    fn open(channel: C, interface: &HidInterface, input: u8) -> Self {
        Self {
            channel,
            interface: interface.clone(),
            input,
            id: None,
            profile: None,
        }
    }

    fn mouse_target(&self) -> u8 {
        mouse_target_for_pid(self.interface.product_id)
    }

    fn query(
        &mut self,
        target: u8,
        cmd: u8,
        param_len: u8,
        cmd_len: u8,
        data: &[u8],
        timeout_ms: u32,
    ) -> Option<Vec<u8>> {
        let frame = build_v2_frame(target, cmd, param_len, cmd_len, data);
        let input = self.input;
        let cap = self.interface.input_len;
        self.channel.exchange(&frame, cmd, timeout_ms, &mut |r| {
            decode_v2_reply(r, input, cap, cmd).is_some()
        })
    }

    fn check_online(&mut self) -> Option<bool> {
        if !is_wireless_pid(self.interface.product_id) {
            return Some(true);
        }
        let reply = self.query(V2_TARGET_DONGLE, V2_CMD_ONLINE, 3, 1, &[], PROBE_TIMEOUT_MS)?;
        parse_online(&reply, self.input, self.interface.input_len)
    }

    fn query_battery(&mut self) -> Option<Battery> {
        let frame = build_v2_frame(self.mouse_target(), V2_CMD_BATTERY, 2, 1, &[]);
        let input = self.input;
        let cap = self.interface.input_len;
        let reply = self.channel.exchange(&frame, V2_CMD_BATTERY, TIMEOUT_MS, &mut |r| {
            battery(r, input, cap).is_some()
        })?;
        battery(&reply, input, cap)
    }

    fn query_charging(&mut self) -> Option<bool> {
        let reply = self.query(
            self.mouse_target(),
            V2_CMD_CHARGE,
            2,
            1,
            &[],
            PROBE_TIMEOUT_MS,
        )?;
        parse_charging(&reply, self.input, self.interface.input_len)
    }

    fn identify(&mut self) {
        self.id = self
            .query(
                self.mouse_target(),
                V2_CMD_IDENTIFY,
                8,
                6,
                &[],
                PROBE_TIMEOUT_MS,
            )
            .and_then(|r| parse_identity(&r, self.input, self.interface.input_len));
        self.profile = self.id.and_then(V2Profile::for_identity);
    }

    fn query_polling_rate(&mut self) -> Option<u16> {
        let reply = self.query(
            self.mouse_target(),
            V2_CMD_CONFIG,
            20,
            18,
            &[],
            PROBE_TIMEOUT_MS,
        )?;
        parse_polling_rate(&reply, self.input, self.interface.input_len)
    }

    fn read_memory(&mut self, addr: u16, total: usize) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(total);
        let mut offset = 0usize;
        let target = self.mouse_target();
        let input = self.input;
        let cap = self.interface.input_len;
        while offset < total {
            let chunk = (total - offset).min(READ_MEM_CHUNK);
            let cur_addr = addr.checked_add(offset as u16)?;
            let [lo, hi] = cur_addr.to_le_bytes();
            let data = [lo, hi, chunk as u8];
            let frame = build_v2_frame(target, V2_CMD_READ_MEM, 10, 13, &data);
            let reply = self.channel.exchange(&frame, V2_CMD_READ_MEM, TIMEOUT_MS, &mut |r| {
                decode_v2_reply(r, input, cap, V2_CMD_READ_MEM).is_some_and(|p| {
                    p.len() >= 3 + chunk && p[0] == lo && p[1] == hi && usize::from(p[2]) >= chunk
                })
            })?;
            let payload = decode_v2_reply(&reply, input, cap, V2_CMD_READ_MEM)?;
            out.extend_from_slice(&payload[3..3 + chunk]);
            offset += chunk;
        }
        Some(out)
    }

    fn read_dpi_table(&mut self) -> Option<V2DpiTable> {
        let raw = self.read_memory(DPI_TABLE_ADDR, DPI_TABLE_LEN)?;
        parse_v2_dpi_table(&raw, self.id)
    }

    fn query_sensor_mode(&mut self) -> Option<SensorSamplingMode> {
        let raw = self.read_memory(SENSOR_MODE_ADDR, 1)?;
        decode_v2_sensor_mode(*raw.first()?)
    }

    fn build_sensor_mode(&self, current: Option<SensorSamplingMode>) -> SensorMode {
        if !self.profile.is_some_and(|p| p.sensor_mode) {
            return SensorMode::default();
        }
        let Some(current) = current else {
            return SensorMode::default();
        };
        let writable = self.profile.is_some_and(|p| p.sensor.is_some());
        SensorMode {
            current: Some(current),
            values: if writable {
                vec![
                    SensorSamplingMode::Basic,
                    SensorSamplingMode::Competitive,
                    SensorSamplingMode::CompetitiveMax,
                ]
            } else {
                Vec::new()
            },
            writable,
        }
    }

    fn build_dpi(&self, table: &V2DpiTable) -> Dpi {
        let sensor = self.profile.and_then(|p| p.sensor);
        let all_valid = sensor.is_some_and(|s| {
            table.entries.iter().all(|e| s.valid(e.x) && s.valid(e.y))
        });
        let mut dpi = Dpi {
            active_stage: Some(table.active),
            configuration_token: all_valid.then_some(table.token),
            values: if all_valid {
                sensor.map(V2Sensor::options).unwrap_or_default()
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        for (idx, entry) in table.entries.iter().enumerate() {
            let index = idx as u8;
            dpi.stages.push(DpiStage {
                index,
                value: entry.x,
            });
            dpi.stage_y.insert(index, entry.y);
            if index == table.active {
                dpi.current = Some(entry.x);
                dpi.current_y = Some(entry.y);
            }
        }
        if all_valid {
            dpi.writable = dpi.current == dpi.current_y;
            dpi.write_effect = Some(DpiWriteEffect::Stored);
            dpi.stage_writable = true;
            dpi.stage_editable = true;
        }
        dpi
    }

    fn build_polling_rate(&self, current: Option<u16>) -> PollingRate {
        let Some(hz) = current else {
            return PollingRate::default();
        };
        let Some(profile) = self.profile else {
            return PollingRate {
                current: Some(hz),
                ..Default::default()
            };
        };
        let ceiling = profile
            .max_rate
            .min(transport_max_rate(self.interface.product_id));
        let writable = profile.sensor.is_some();
        let values = if writable {
            V2_RATES
                .iter()
                .filter_map(|(_, rate)| (*rate <= ceiling).then_some(*rate))
                .collect()
        } else {
            Vec::new()
        };
        PollingRate {
            current: Some(hz),
            values,
            writable,
            ..Default::default()
        }
    }

    fn snapshot(&mut self, base: &Target, detail: bool) -> Result<Snapshot, String> {
        if self.check_online() == Some(false) {
            return Err(UNAVAILABLE.into());
        }
        let mut bat = self.query_battery().ok_or(UNAVAILABLE)?;
        let battery_at = Some(Instant::now());
        if let Some(charging) = self.query_charging() {
            bat.charging = Some(charging);
        }
        self.identify();
        let mut target = base.clone();
        if let Some(profile) = self.profile {
            target.name = profile.name.into();
        }
        target.verified_identity = true;

        let (dpi, polling_rate, sensor_mode) = if detail {
            let current_rate = self.query_polling_rate();
            let rate = self.build_polling_rate(current_rate);
            let dpi = self
                .read_dpi_table()
                .map(|table| self.build_dpi(&table))
                .unwrap_or_default();
            let sensor_mode = if self.profile.is_some_and(|p| p.sensor_mode) {
                let current_mode = self.query_sensor_mode();
                self.build_sensor_mode(current_mode)
            } else {
                SensorMode::default()
            };
            (dpi, rate, sensor_mode)
        } else {
            (Dpi::default(), PollingRate::default(), SensorMode::default())
        };

        Ok(Snapshot {
            target,
            battery: Some(bat),
            battery_at,
            battery_unavailable: false,
            connected: true,
            dpi,
            polling_rate,
            sensor_mode,
        })
    }

    fn write_dpi_entry(
        &mut self,
        stage_index: u8,
        x: u16,
        y: u16,
        bgr: [u8; 3],
        active: bool,
    ) -> Result<(), String> {
        let [x_lo, x_hi] = x.to_le_bytes();
        let [y_lo, y_hi] = y.to_le_bytes();
        let data = [
            stage_index,
            x_lo,
            x_hi,
            y_lo,
            y_hi,
            bgr[0],
            bgr[1],
            bgr[2],
            0,
            u8::from(active),
        ];
        let _ = self.query(
            self.mouse_target(),
            V2_CMD_SET_DPI,
            12,
            10,
            &data,
            TIMEOUT_MS,
        );
        Ok(())
    }

    fn require_writable_sensor(&mut self) -> Result<(V2Profile, V2Sensor), String> {
        if self.check_online() == Some(false) {
            return Err(UNAVAILABLE.into());
        }
        self.identify();
        let profile = self
            .profile
            .ok_or("尚未识别到设备型号，请刷新后重试")?;
        let sensor = profile
            .sensor
            .ok_or("此型号尚未确认传感器 DPI 写入协议")?;
        Ok((profile, sensor))
    }

    fn set_dpi(&mut self, dpi: u16) -> Result<(), String> {
        let (_, sensor) = self.require_writable_sensor()?;
        if !sensor.valid(dpi) {
            return Err("DPI 不在设备报告的可用范围内".into());
        }
        let table = self
            .read_dpi_table()
            .ok_or("未读取到当前 DPI 档位，请刷新后重试")?;
        let active = table.active;
        let entry = table
            .entries
            .get(usize::from(active))
            .ok_or("未读取到当前 DPI 档位，请刷新后重试")?;
        if entry.x != entry.y {
            return Err("请分别设置 X/Y DPI".into());
        }
        self.write_dpi_entry(active, dpi, dpi, entry.bgr, true)?;
        let after = self
            .read_dpi_table()
            .ok_or("无法确认设备已保存设置，请刷新后检查")?;
        if after.active != active
            || after
                .entries
                .get(usize::from(active))
                .is_none_or(|e| e.x != dpi || e.y != dpi)
        {
            return Err("无法确认设备已保存设置，请刷新后检查".into());
        }
        Ok(())
    }

    fn switch_stage(&mut self, stage: DpiStage, context: StageContext) -> Result<(), String> {
        let (_, _) = self.require_writable_sensor()?;
        let table = self
            .read_dpi_table()
            .ok_or("未读取到当前 DPI 档位，请刷新后重试")?;
        if context != StageContext::Configuration(table.token) {
            return Err("设备配置已变化，请刷新后重试".into());
        }
        let entry = table
            .entries
            .get(usize::from(stage.index))
            .filter(|e| e.x == stage.value)
            .ok_or("设备档位已变化，请刷新后重试")?;
        if table.active == stage.index {
            return Ok(());
        }
        self.write_dpi_entry(stage.index, entry.x, entry.y, entry.bgr, true)?;
        let after = self
            .read_dpi_table()
            .ok_or("无法确认 DPI 档位切换")?;
        if after.active != stage.index {
            return Err("无法确认 DPI 档位切换".into());
        }
        Ok(())
    }

    fn edit_stage(
        &mut self,
        stage: DpiStage,
        context: StageContext,
        expected_y: u16,
        x: u16,
        y: u16,
    ) -> Result<(), String> {
        let (_, sensor) = self.require_writable_sensor()?;
        if !sensor.valid(x) || !sensor.valid(y) {
            return Err("DPI 不在设备报告的可用范围内".into());
        }
        let table = self
            .read_dpi_table()
            .ok_or("未读取到当前 DPI 档位，请刷新后重试")?;
        if context != StageContext::Configuration(table.token) {
            return Err("设备配置已变化，请刷新后重试".into());
        }
        let entry = table
            .entries
            .get(usize::from(stage.index))
            .filter(|e| e.x == stage.value && e.y == expected_y)
            .ok_or("设备档位已变化，请刷新后重试")?;
        let is_active = table.active == stage.index;
        self.write_dpi_entry(stage.index, x, y, entry.bgr, is_active)?;
        let after = self
            .read_dpi_table()
            .ok_or("无法确认设备已保存设置，请刷新后检查")?;
        if after
            .entries
            .get(usize::from(stage.index))
            .is_none_or(|e| e.x != x || e.y != y)
        {
            return Err("无法确认设备已保存设置，请刷新后检查".into());
        }
        Ok(())
    }

    fn set_polling_rate(&mut self, hz: u16) -> Result<(), String> {
        let (profile, _) = self.require_writable_sensor()?;
        let ceiling = profile
            .max_rate
            .min(transport_max_rate(self.interface.product_id));
        if hz > ceiling {
            return Err("回报率不在此连接的可用范围内".into());
        }
        let code = V2_RATES
            .iter()
            .find(|(_, rate)| *rate == hz)
            .ok_or("回报率无效")?
            .0;
        let _ = self.query(
            self.mouse_target(),
            V2_CMD_SET_RATE,
            3,
            1,
            &[code],
            TIMEOUT_MS,
        );
        if self.query_polling_rate() != Some(hz) {
            return Err("无法确认设备已保存设置，请刷新后检查".into());
        }
        Ok(())
    }

    fn set_sensor_mode(&mut self, mode: SensorSamplingMode) -> Result<(), String> {
        let (profile, _) = self.require_writable_sensor()?;
        if !profile.sensor_mode {
            return Err("此设备暂不支持该传感器采样率模式".into());
        }
        let code = encode_v2_sensor_mode(mode).ok_or("不支持写入该传感器采样率模式")?;
        let _ = self.query(
            self.mouse_target(),
            V2_CMD_SET_SENSOR_MODE,
            3,
            1,
            &[code],
            TIMEOUT_MS,
        );
        if self.query_sensor_mode() != Some(mode) {
            return Err("无法确认设备已保存设置，请刷新后检查".into());
        }
        Ok(())
    }
}

fn with_live_session<T>(
    api: &HidApi,
    t: &Target,
    f: impl FnOnce(&mut Session<DeviceChannel>, &Target) -> Result<T, String>,
) -> Result<T, String> {
    if t.backend != BackendId::AtkNano {
        return Err(UNAVAILABLE.into());
    }
    // 每次通信前重新校验物理父节点与唯一报告形状，避免错用变更后的接口。
    let interfaces = crate::hid::enumerate_all_report(api)?.interfaces;
    let candidates = select_with(&interfaces, usb_parent, |i| report_id(api, i));
    let (i, parent, input) = candidates
        .into_iter()
        .find(|(i, _, _)| {
            t.hid()
                .is_ok_and(|original| i.path.eq_ignore_ascii_case(&original.path))
        })
        .ok_or(UNAVAILABLE)?;
    let lock = channel::lock(&parent);
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let current = target(i, &parent);
    if current.key != t.key {
        return Err(UNAVAILABLE.into());
    }
    let channel = DeviceChannel {
        device: HidDevice::open(i)?,
        interface: i.clone(),
        input,
    };
    let mut session = Session::open(channel, i, input);
    f(&mut session, &current)
}

#[cfg(test)]
fn read_with(
    t: &Target,
    input: u8,
    mut exchange: impl FnMut(&[u8]) -> Option<Vec<u8>>,
) -> Result<Snapshot, String> {
    let i = t.hid()?;
    if t.backend != BackendId::AtkNano || !capacities(i) || device_instance(i).is_none() {
        return Err(UNAVAILABLE.into());
    }
    let response = exchange(&request()).ok_or(UNAVAILABLE)?;
    let battery = battery(&response, input, i.input_len).ok_or(UNAVAILABLE)?;
    let mut target = t.clone();
    target.verified_identity = true;
    Ok(Snapshot {
        target,
        battery: Some(battery),
        battery_at: Some(Instant::now()),
        battery_unavailable: false,
        connected: true,
        dpi: Dpi::default(),
        polling_rate: Default::default(),
        sensor_mode: Default::default(),
    })
}

impl DeviceBackend for AtkNano {
    fn discover(&self, api: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        Ok(select_with(interfaces, usb_parent, |i| report_id(api, i))
            .into_iter()
            .map(|(i, parent, _)| target(i, &parent))
            .collect())
    }

    fn read(&self, api: &HidApi, t: &Target, detail: bool) -> Result<Snapshot, String> {
        with_live_session(api, t, |session, current| session.snapshot(current, detail))
    }

    fn set_dpi(&self, api: &HidApi, t: &Target, dpi: u16) -> Result<(), String> {
        with_live_session(api, t, |session, _| session.set_dpi(dpi))
    }

    fn set_dpi_stage(
        &self,
        api: &HidApi,
        t: &Target,
        stage: DpiStage,
        context: StageContext,
    ) -> Result<(), String> {
        with_live_session(api, t, |session, _| session.switch_stage(stage, context))
    }

    fn edit_dpi_stage(
        &self,
        api: &HidApi,
        t: &Target,
        stage: DpiStage,
        context: StageContext,
        expected_y: u16,
        x: u16,
        y: u16,
    ) -> Result<(), String> {
        with_live_session(api, t, |session, _| {
            session.edit_stage(stage, context, expected_y, x, y)
        })
    }

    fn set_polling_rate(&self, api: &HidApi, t: &Target, hz: u16) -> Result<(), String> {
        with_live_session(api, t, |session, _| session.set_polling_rate(hz))
    }

    fn set_sensor_mode(
        &self,
        api: &HidApi,
        t: &Target,
        mode: SensorSamplingMode,
    ) -> Result<(), String> {
        with_live_session(api, t, |session, _| session.set_sensor_mode(mode))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface_pid(pid: u16, instance: &str) -> HidInterface {
        HidInterface {
            path: format!(
                r"\\?\hid#vid_373b&pid_{pid:04x}&mi_01&col01#8&{instance}&0&0000#{{hid}}"
            ),
            vendor_id: 0x373b,
            product_id: pid,
            usage_page: 0xff05,
            usage: 1,
            input_len: 64,
            output_len: 64,
            feature_len: 0,
            product: "NK mouse NANO dongle".into(),
            serial: "shared".into(),
        }
    }

    fn interface(instance: &str) -> HidInterface {
        interface_pid(0x1216, instance)
    }

    fn parent_pid(pid: u16, instance: &str) -> String {
        format!(r"usb\vid_373b&pid_{pid:04x}\{instance}")
    }

    fn parent(instance: &str) -> String {
        parent_pid(0x1216, instance)
    }

    fn v2_reply(input: u8, capacity: u16, cmd: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![0; usize::from(capacity) - 1];
        body[0] = V2_MARKER;
        body[1] = 0;
        body[2] = 5;
        body[3] = 0;
        body[4] = cmd;
        body[5] = payload.len() as u8;
        body[6..6 + payload.len()].copy_from_slice(payload);
        if input == 0 {
            body
        } else {
            let mut r = vec![input];
            r.extend(body);
            r
        }
    }

    fn synthetic_frame(input: u8, capacity: u16, percent: u8) -> Vec<u8> {
        v2_reply(input, capacity, V2_CMD_BATTERY, &[percent])
    }

    struct MockV2 {
        online: Option<bool>,
        percent: u8,
        voltage_mv: Option<u16>,
        charge_raw: Option<u8>,
        id: Option<[u8; 2]>,
        rate_code: u8,
        sensor_mode_code: u8,
        dpi_raw: [u8; DPI_TABLE_LEN],
        accept_writes: bool,
        writes: Vec<(u8, Vec<u8>)>,
    }

    impl MockV2 {
        fn a9_pro_max() -> Self {
            let mut dpi_raw = [0u8; DPI_TABLE_LEN];
            dpi_raw[0] = 1; // active = stage 1
            dpi_raw[1] = 4; // count = 4 (最后一个槽刻意置零以测试尾部裁剪)
            for (idx, (x, y, bgr)) in [
                (400u16, 400u16, [0x00u8, 0x00, 0xff]),
                (800, 800, [0x00, 0xff, 0x00]),
                (1600, 1600, [0xff, 0x00, 0x00]),
                (0, 0, [0, 0, 0]),
            ]
            .into_iter()
            .enumerate()
            {
                let off = 2 + idx * 8;
                dpi_raw[off..off + 2].copy_from_slice(&x.to_le_bytes());
                dpi_raw[off + 2..off + 4].copy_from_slice(&y.to_le_bytes());
                dpi_raw[off + 4..off + 7].copy_from_slice(&bgr);
            }
            Self {
                online: Some(true),
                percent: 82,
                voltage_mv: Some(4085),
                charge_raw: Some(0x3b),
                id: Some([2, 14]),
                rate_code: 4, // 8000 Hz
                sensor_mode_code: 4, // Competitive
                dpi_raw,
                accept_writes: true,
                writes: Vec::new(),
            }
        }
    }

    impl V2Channel for MockV2 {
        fn exchange(
            &mut self,
            request: &[u8],
            cmd: u8,
            _timeout_ms: u32,
            matcher: &mut dyn FnMut(&[u8]) -> bool,
        ) -> Option<Vec<u8>> {
            assert_eq!(request.len(), 64);
            assert_eq!(request[0], OUTPUT_ID);
            assert_eq!(request[2], V2_MARKER);
            assert_eq!(request[6], cmd);
            assert_eq!(
                request[1],
                request[2..].iter().fold(0u8, |s, b| s.wrapping_add(*b))
            );
            let reply = match cmd {
                V2_CMD_ONLINE => {
                    let online = self.online?;
                    v2_reply(8, 64, cmd, &[u8::from(online)])
                }
                V2_CMD_BATTERY => {
                    if let Some(mv) = self.voltage_mv {
                        let [lo, hi] = mv.to_le_bytes();
                        v2_reply(8, 64, cmd, &[self.percent, lo, hi])
                    } else {
                        v2_reply(8, 64, cmd, &[self.percent])
                    }
                }
                V2_CMD_CHARGE => {
                    let raw = self.charge_raw?;
                    v2_reply(8, 64, cmd, &[raw])
                }
                V2_CMD_IDENTIFY => {
                    let [cid, mid] = self.id?;
                    v2_reply(8, 64, cmd, &[0, cid, mid, 0, 0, 0])
                }
                V2_CMD_CONFIG => {
                    let mut payload = [0u8; 18];
                    payload[2] = self.rate_code;
                    v2_reply(8, 64, cmd, &payload)
                }
                V2_CMD_READ_MEM => {
                    let addr = u16::from_le_bytes([request[8], request[9]]);
                    let count = usize::from(request[10]);
                    let mut payload = vec![request[8], request[9], count as u8];
                    if addr == SENSOR_MODE_ADDR && count == 1 {
                        payload.push(self.sensor_mode_code);
                    } else {
                        let start = usize::from(addr.checked_sub(DPI_TABLE_ADDR)?);
                        payload.extend_from_slice(&self.dpi_raw[start..start + count]);
                    }
                    v2_reply(8, 64, cmd, &payload)
                }
                V2_CMD_SET_DPI => {
                    let data = request[8..18].to_vec();
                    self.writes.push((cmd, data.clone()));
                    if self.accept_writes {
                        let idx = usize::from(data[0]);
                        let off = 2 + idx * 8;
                        self.dpi_raw[off..off + 7].copy_from_slice(&data[1..8]);
                        if data[9] != 0 {
                            self.dpi_raw[0] = data[0];
                        }
                    }
                    v2_reply(8, 64, cmd, &[0])
                }
                V2_CMD_SET_RATE => {
                    let code = request[8];
                    self.writes.push((cmd, vec![code]));
                    if self.accept_writes {
                        self.rate_code = code;
                    }
                    v2_reply(8, 64, cmd, &[0])
                }
                V2_CMD_SET_SENSOR_MODE => {
                    let code = request[8];
                    self.writes.push((cmd, vec![code]));
                    if self.accept_writes {
                        self.sensor_mode_code = code;
                    }
                    v2_reply(8, 64, cmd, &[0])
                }
                _ => return None,
            };
            matcher(&reply).then_some(reply)
        }
    }

    #[test]
    fn fixed_query_is_only_the_official_receiver_battery_get() {
        let r = request();
        assert_eq!(&r[..8], &[8, 0x7d, 0x72, 2, 0, 1, 7, 1]);
        assert_eq!(r[1], r[2..].iter().fold(0u8, |sum, b| sum.wrapping_add(*b)));
        assert!(r[8..].iter().all(|b| *b == 0));
        assert!(battery(&r, 8, 64).is_none());
    }

    #[test]
    fn public_nano_prefix_retains_percent_but_not_unproven_charging_or_voltage() {
        // atk-tool #15 publishes this prefix; the remainder is synthetic padding.
        let mut r = vec![0; 64];
        r[..11].copy_from_slice(&[8, 0x72, 0, 5, 0, 7, 1, 0x5a, 0xbc, 0x10, 0]);
        let b = battery(&r, 8, 64).unwrap();
        assert_eq!((b.percent, b.charging, b.voltage_mv), (Some(90), None, None));
        r[3] = 0x3b;
        assert_eq!(battery(&r, 8, 64).unwrap().charging, None);
        for percent in 1..=100 {
            assert_eq!(
                battery(&synthetic_frame(8, 64, percent), 8, 64)
                    .unwrap()
                    .percent,
                Some(percent)
            );
        }
        for percent in [0, 101, 127, 128, 255] {
            assert!(battery(&synthetic_frame(8, 64, percent), 8, 64).is_none());
        }
    }

    #[test]
    fn runtime_input_id_and_exact_capacity_control_normalization() {
        for input in [0, 1, 8, 0x80, 0xff] {
            for capacity in 8..=64 {
                let r = synthetic_frame(input, capacity, 90);
                assert_eq!(battery(&r, input, capacity).unwrap().percent, Some(90));
                let mut short = r.clone();
                short.pop();
                assert!(battery(&short, input, capacity).is_none());
                let mut long = r.clone();
                long.push(0);
                assert!(battery(&long, input, capacity).is_none());
                if input != 0 {
                    let mut wrong = r;
                    wrong[0] = input.wrapping_add(1);
                    assert!(battery(&wrong, input, capacity).is_none());
                }
            }
        }
        for (offset, value) in [
            (1, 0),
            (2, 2),
            (2, 0x73),
            (2, 0xff),
            (4, 1),
            (5, 0xf),
            (6, 0),
            (6, 2),
        ] {
            let mut r = synthetic_frame(8, 64, 90);
            r[offset] = value;
            assert!(battery(&r, 8, 64).is_none());
        }
    }

    #[test]
    fn physical_parent_and_unique_collection_are_required_before_report_proof() {
        let one = interface("one");
        let two = interface("two");
        let pick_parent = |i: &HidInterface| {
            Some(parent(if i.path.contains("&two&") { "two" } else { "one" }))
        };
        assert_eq!(
            select_with(&[one.clone(), two.clone()], pick_parent, |_| Some(8)).len(),
            2
        );
        assert_ne!(
            target(&one, &parent("one")).key,
            target(&two, &parent("two")).key
        );
        let mut sibling = one.clone();
        sibling.path = sibling.path.replace("mi_01", "mi_02").replace("col01", "col02");
        sibling.input_len = 7;
        assert!(select_with(
            &[one.clone(), sibling],
            pick_parent,
            |_| panic!("ambiguous parent must not inspect a command report")
        )
        .is_empty());
        assert!(select_with(std::slice::from_ref(&one), |_| None, |_| panic!(
            "unknown parent"
        ))
        .is_empty());
        assert!(select_with(
            std::slice::from_ref(&one),
            |_| Some("shared".into()),
            |_| panic!("invalid parent")
        )
        .is_empty());
        assert!(select_with(&[one], pick_parent, |_| None).is_empty());
        assert!(!physical_parent_name(r"usb\vid_373b&pid_1216&mi_01\one"));
        assert!(!physical_parent_name(r"usb\vid_373b&pid_1178\one"));
        for pid in SUPPORTED_PIDS {
            assert!(physical_parent_name(&parent_pid(pid, "dev")));
        }
    }

    #[test]
    fn compx_other_nano_receivers_and_firmware_collections_never_use_this_command() {
        let i = interface("one");
        assert!(capacities(&i));
        for (vid, pid, page, usage, input, output) in [
            (0x373b, 0x1216, 0xff02, 2, 17, 17),
            (0x373b, 0x1216, 0xffb1, 1, 64, 64),
            (0x373b, 0x1216, 0xffb3, 1, 64, 64),
            (0x373b, 0x1178, 0xff10, 1, 65, 65),
            (0x373b, 0x1263, 0xff05, 1, 64, 64),
            (0x373b, 0x1216, 0xff05, 2, 64, 64),
            (0x373b, 0x1216, 0xff05, 1, 7, 64),
            (0x373b, 0x1216, 0xff05, 1, 65, 64),
            (0x373b, 0x1216, 0xff05, 1, 64, 17),
        ] {
            let mut wrong = i.clone();
            wrong.vendor_id = vid;
            wrong.product_id = pid;
            wrong.usage_page = page;
            wrong.usage = usage;
            wrong.input_len = input;
            wrong.output_len = output;
            assert!(read_with(&target(&wrong, &parent("one")), 8, |_| panic!(
                "ineligible interface must not send"
            ))
            .is_err());
        }
        for path in [
            "unstructured",
            r"\\?\hid#vid_373b&pid_1178&mi_01#one#{hid}",
            r"\\?\hid#vid_373b&pid_1216&pid_1178&mi_01#one#{hid}",
        ] {
            let mut wrong = i.clone();
            wrong.path = path.into();
            assert!(device_instance(&wrong).is_none());
        }
    }

    #[test]
    fn one_query_publishes_only_valid_samples_and_recovers_after_silence() {
        let t = target(&interface("one"), &parent("one"));
        for reply in [None, Some(vec![0; 64]), Some(synthetic_frame(8, 64, 0))] {
            let mut calls = 0;
            assert!(read_with(&t, 8, |request_bytes| {
                calls += 1;
                assert_eq!(request_bytes, request());
                reply.clone()
            })
            .is_err());
            assert_eq!(calls, 1);
        }
        let sample = read_with(&t, 8, |_| Some(synthetic_frame(8, 64, 90))).unwrap();
        assert_eq!(sample.battery.unwrap().percent, Some(90));
        assert!(sample.battery_at.is_some() && sample.connected && !sample.battery_unavailable);
        assert!(
            sample.dpi.stages.is_empty() && !sample.dpi.writable && !sample.polling_rate.writable
        );
        let mut wrong = t;
        wrong.backend = BackendId::CompX;
        assert!(read_with(&wrong, 8, |_| panic!("wrong backend must not send")).is_err());
    }

    #[test]
    fn v2_session_reads_charging_voltage_dpi_polling_and_verifies_writes() {
        let iface = interface_pid(0x11dc, "nano8k");
        let base = target(&iface, &parent_pid(0x11dc, "nano8k"));
        let mut session = Session::open(MockV2::a9_pro_max(), &iface, 8);

        let snap = session.snapshot(&base, true).unwrap();
        assert_eq!(snap.target.name, "ATK Dragonfly A9 Pro Max 2.0");
        let bat = snap.battery.unwrap();
        assert_eq!(bat.percent, Some(82));
        assert_eq!(bat.voltage_mv, Some(4085));
        assert_eq!(bat.charging, Some(true));
        assert_eq!(snap.dpi.active_stage, Some(1));
        assert_eq!(snap.dpi.current, Some(800));
        assert_eq!(snap.dpi.stages.len(), 3);
        assert!(snap.dpi.writable && snap.dpi.stage_writable && snap.dpi.stage_editable);
        assert_eq!(snap.polling_rate.current, Some(8000));
        assert!(snap.polling_rate.values.contains(&8000));
        assert!(snap.polling_rate.writable);

        // 切换档位并校验回读
        let ctx = snap.dpi.stage_context().unwrap();
        session
            .switch_stage(DpiStage { index: 2, value: 1600 }, ctx)
            .unwrap();
        let after_switch = session.snapshot(&base, true).unwrap();
        assert_eq!(after_switch.dpi.active_stage, Some(2));
        assert_eq!(after_switch.dpi.current, Some(1600));

        // 编辑档位 X/Y 并保持原颜色不变
        let ctx2 = after_switch.dpi.stage_context().unwrap();
        session
            .edit_stage(DpiStage { index: 2, value: 1600 }, ctx2, 1600, 2400, 2400)
            .unwrap();
        assert_eq!(session.snapshot(&base, true).unwrap().dpi.current, Some(2400));

        // 设置回报率并校验回读
        session.set_polling_rate(4000).unwrap();
        assert_eq!(
            session.snapshot(&base, true).unwrap().polling_rate.current,
            Some(4000)
        );

        // 读取并切换 V2 传感器采样率模式（0/4/5）并校验回读
        assert_eq!(snap.sensor_mode.current, Some(SensorSamplingMode::Competitive));
        assert!(snap.sensor_mode.writable);
        session.set_sensor_mode(SensorSamplingMode::CompetitiveMax).unwrap();
        assert_eq!(
            session.snapshot(&base, true).unwrap().sensor_mode.current,
            Some(SensorSamplingMode::CompetitiveMax)
        );
        assert!(session.set_sensor_mode(SensorSamplingMode::CompetitiveMax13k).is_err());

        // 1K 接收器限制最高回报率为 1000 Hz
        let iface_1k = interface_pid(0x1216, "nano1k");
        let mut s1k = Session::open(MockV2::a9_pro_max(), &iface_1k, 8);
        assert!(s1k.set_polling_rate(8000).is_err());
        s1k.set_polling_rate(1000).unwrap();
    }

    #[test]
    fn v2_session_handles_offline_mouse_and_blocks_writes_for_unknown_sensors() {
        let iface = interface_pid(0x11dc, "nano8k");
        let base = target(&iface, &parent_pid(0x11dc, "nano8k"));

        // 无线鼠标离线时绝不发布陈旧电量
        let mut offline_mock = MockV2::a9_pro_max();
        offline_mock.online = Some(false);
        let mut offline = Session::open(offline_mock, &iface, 8);
        assert!(offline.snapshot(&base, true).is_err());

        // ATK A9 Plus 3.0 ([2, 34]) 未确认传感器，允许只读展示但不允许写入
        let mut unknown_sensor = MockV2::a9_pro_max();
        unknown_sensor.id = Some([2, 34]);
        unknown_sensor.charge_raw = Some(0);
        let mut s = Session::open(unknown_sensor, &iface, 8);
        let snap = s.snapshot(&base, true).unwrap();
        assert_eq!(snap.target.name, "ATK A9 Plus 3.0");
        assert_eq!(snap.battery.unwrap().charging, Some(false));
        assert_eq!(snap.dpi.current, Some(800));
        assert!(!snap.dpi.writable && !snap.dpi.stage_writable && !snap.dpi.stage_editable);
        assert!(!snap.polling_rate.writable);
        assert!(s.set_dpi(1600).is_err());
        assert!(s.set_polling_rate(1000).is_err());
    }
}
