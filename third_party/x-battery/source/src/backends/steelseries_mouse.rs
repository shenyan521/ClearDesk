//! 赛睿（SteelSeries）无线鼠标读写协议后端（`SteelSeriesMouse`）。
//!
//! 支持 Rival 3 Wireless / Gen 2、Aerox 3/5/9 Wireless 与 Prime / Prime Mini Wireless
//! 的电量读取、DPI 数值写入与回报率设置（2.4 GHz 无线与有线双模）。
//! 协议命令字节与 TrueMove Air 传感器 CPI 编码表参考自 `flozz/rivalcfg`（WTFPL 许可）
//! 及 `s0ng1v/Octans`（GPL-3.0-only），并按 X-Battery 规范以 Rust 独立实现严格通道门禁。
use super::*;
use crate::device::{DpiWriteEffect, PollingRate, PollingRateConnection};
use crate::hid::HidDevice;
use std::time::{Duration, Instant};

pub struct SteelSeriesMouse;

const VID_STEELSERIES: u16 = 0x1038;
const USAGE_PAGE_VENDOR: u16 = 0xffc0;
const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";
const QUERY_TIMEOUT_MS: u32 = 450;
const WRITE_TIMEOUT_MS: u32 = 450;
const READBACK_TIMEOUT_MS: u32 = 200;
const COMMAND_DELAY_MS: u64 = 50;

/// TrueMove Air 传感器 100..=18000 DPI（步进 100，共 180 档）寄存器编码表。
/// 源自 `flozz/rivalcfg` `truemove_air.py`（WTFPL）。
const TRUEMOVE_AIR_CODES: [u8; 180] = [
    0x00, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x09, 0x0A, 0x0B, // 100..=1000
    0x0C, 0x0D, 0x0E, 0x10, 0x11, 0x12, 0x13, 0x14, 0x16, 0x17, // 1100..=2000
    0x18, 0x19, 0x1A, 0x1B, 0x1D, 0x1E, 0x1F, 0x20, 0x21, 0x23, // 2100..=3000
    0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x2C, 0x2D, 0x2E, 0x2F, // 3100..=4000
    0x30, 0x32, 0x33, 0x34, 0x35, 0x36, 0x38, 0x39, 0x3A, 0x3B, // 4100..=5000
    0x3C, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x44, 0x45, 0x46, 0x47, // 5100..=6000
    0x48, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x50, 0x51, 0x52, 0x53, // 6100..=7000
    0x54, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x5C, 0x5D, 0x5E, 0x5F, // 7100..=8000
    0x60, 0x62, 0x63, 0x64, 0x65, 0x66, 0x68, 0x69, 0x6A, 0x6B, // 8100..=9000
    0x6C, 0x6E, 0x6F, 0x70, 0x71, 0x72, 0x74, 0x75, 0x76, 0x77, // 9100..=10000
    0x78, 0x7A, 0x7B, 0x7C, 0x7D, 0x7E, 0x80, 0x81, 0x82, 0x83, // 10100..=11000
    0x84, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x8C, 0x8D, 0x8E, 0x8F, // 11100..=12000
    0x90, 0x92, 0x93, 0x94, 0x95, 0x96, 0x98, 0x99, 0x9A, 0x9B, // 12100..=13000
    0x9C, 0x9E, 0x9F, 0xA0, 0xA1, 0xA2, 0xA4, 0xA5, 0xA6, 0xA7, // 13100..=14000
    0xA8, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xB0, 0xB1, 0xB2, 0xB3, // 14100..=15000
    0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xBB, 0xBC, 0xBD, // 15100..=16000
    0xBF, 0xC0, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, // 16100..=17000
    0xCB, 0xCC, 0xCD, 0xCF, 0xD0, 0xD1, 0xD2, 0xD3, 0xD5, 0xD6, // 17100..=18000
];

const POLLING_RATES: [(u16, u8); 4] = [
    (125, 0x03),
    (250, 0x02),
    (500, 0x01),
    (1000, 0x00),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol {
    /// Rival 3 Wireless（`0x1830`）：电量 `AA 01`，DPI `20`，回报率 `17`，保存 `09`。
    Rival3,
    /// Rival 3 Wireless Gen 2（`0x1872`）：电量 `AA 01`，DPI `2C`（xxyy 5+5），回报率 `17`，保存 `09`。
    Rival3Gen2,
    /// Aerox 3/5/9 & Prime Wireless：有线命令原样，2.4G 无线按位或 `0x40` 并读回 64 字节。
    AeroxPrime { wireless: bool },
}

#[derive(Clone, Copy, Debug)]
struct Model {
    pid: u16,
    name: &'static str,
    protocol: Protocol,
}

const MODELS: &[Model] = &[
    Model { pid: 0x1830, name: "SteelSeries Rival 3 Wireless", protocol: Protocol::Rival3 },
    Model { pid: 0x1872, name: "SteelSeries Rival 3 Wireless Gen 2", protocol: Protocol::Rival3Gen2 },
    // Aerox 3 Wireless
    Model { pid: 0x1838, name: "SteelSeries Aerox 3 Wireless", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x183a, name: "SteelSeries Aerox 3 Wireless", protocol: Protocol::AeroxPrime { wireless: false } },
    Model { pid: 0x1878, name: "SteelSeries Aerox 3 Wireless CS2", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x187a, name: "SteelSeries Aerox 3 Wireless CS2", protocol: Protocol::AeroxPrime { wireless: false } },
    // Aerox 5 Wireless
    Model { pid: 0x1852, name: "SteelSeries Aerox 5 Wireless", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x1854, name: "SteelSeries Aerox 5 Wireless", protocol: Protocol::AeroxPrime { wireless: false } },
    Model { pid: 0x185c, name: "SteelSeries Aerox 5 Wireless Destiny 2", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x185e, name: "SteelSeries Aerox 5 Wireless Destiny 2", protocol: Protocol::AeroxPrime { wireless: false } },
    Model { pid: 0x1860, name: "SteelSeries Aerox 5 Wireless Diablo IV", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x1862, name: "SteelSeries Aerox 5 Wireless Diablo IV", protocol: Protocol::AeroxPrime { wireless: false } },
    // Aerox 9 Wireless
    Model { pid: 0x1858, name: "SteelSeries Aerox 9 Wireless", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x185a, name: "SteelSeries Aerox 9 Wireless", protocol: Protocol::AeroxPrime { wireless: false } },
    Model { pid: 0x1874, name: "SteelSeries Aerox 9 Wireless WOW", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x1876, name: "SteelSeries Aerox 9 Wireless WOW", protocol: Protocol::AeroxPrime { wireless: false } },
    // Prime / Prime Mini Wireless
    Model { pid: 0x1840, name: "SteelSeries Prime Wireless", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x1842, name: "SteelSeries Prime Wireless", protocol: Protocol::AeroxPrime { wireless: false } },
    Model { pid: 0x1848, name: "SteelSeries Prime Mini Wireless", protocol: Protocol::AeroxPrime { wireless: true } },
    Model { pid: 0x184a, name: "SteelSeries Prime Mini Wireless", protocol: Protocol::AeroxPrime { wireless: false } },
];

fn path_mi(path: &str) -> Option<u8> {
    let lower = path.to_ascii_lowercase();
    let hw = lower.split('#').nth(1)?;
    hw.split('&')
        .find_map(|part| part.strip_prefix("mi_").and_then(|hex| u8::from_str_radix(hex, 16).ok()))
}

fn match_model(i: &HidInterface) -> Option<&'static Model> {
    if i.vendor_id != VID_STEELSERIES
        || i.usage_page != USAGE_PAGE_VENDOR
        || i.output_len < 64
        || i.input_len < 3
    {
        return None;
    }
    // 赛睿鼠标配置接口均位于 MI_03；若测试路径未含 `mi_`，仍允许放行。
    if path_mi(&i.path).is_some_and(|mi| mi != 3) {
        return None;
    }
    MODELS.iter().find(|m| m.pid == i.product_id)
}

fn target_for(i: &HidInterface, model: &Model) -> Target {
    let mut t = Target::new(BackendId::SteelSeriesMouse, i, 0);
    let product = i.product.trim();
    t.name = if product.is_empty() || product.eq_ignore_ascii_case("SteelSeries") {
        model.name.into()
    } else {
        product.into()
    };
    t.family = DeviceFamily::Mouse;
    t
}

fn encode_truemove_air(dpi: u16) -> Option<u8> {
    if !(100..=18000).contains(&dpi) || !dpi.is_multiple_of(100) {
        return None;
    }
    TRUEMOVE_AIR_CODES.get(usize::from(dpi / 100 - 1)).copied()
}

fn supported_dpis() -> Vec<u16> {
    (1..=180).map(|step| step * 100).collect()
}

fn encode_polling_rate(hz: u16) -> Option<u8> {
    POLLING_RATES.iter().find_map(|&(rate, code)| (rate == hz).then_some(code))
}

fn build_report(payload: &[u8], output_len: u16) -> Vec<u8> {
    let len = usize::from(output_len).clamp(64, 65);
    let mut buf = vec![0u8; len];
    let off = usize::from(len >= 65);
    let copy_len = payload.len().min(len - off);
    buf[off..off + copy_len].copy_from_slice(&payload[..copy_len]);
    buf
}

fn build_battery_request(proto: Protocol, output_len: u16) -> Vec<u8> {
    match proto {
        Protocol::Rival3 | Protocol::Rival3Gen2 => build_report(&[0xaa, 0x01], output_len),
        Protocol::AeroxPrime { wireless: true } => build_report(&[0xd2], output_len),
        Protocol::AeroxPrime { wireless: false } => build_report(&[0x92], output_len),
    }
}

fn build_dpi_request(proto: Protocol, dpi: u16, output_len: u16) -> Option<Vec<u8>> {
    let code = encode_truemove_air(dpi)?;
    let packet = match proto {
        // [0x20, count=1, selected=1 (1-based), code]
        Protocol::Rival3 => build_report(&[0x20, 0x01, 0x01, code], output_len),
        // [0x2C, count=1, selected=1 (1-based), x0..x4, y0..y4]
        Protocol::Rival3Gen2 => {
            build_report(&[0x2c, 0x01, 0x01, code, 0, 0, 0, 0, code, 0, 0, 0, 0], output_len)
        }
        // [0x2D | (0x40 if wireless), count=1, selected=0 (0-based), code]
        Protocol::AeroxPrime { wireless } => {
            let cmd = if wireless { 0x6d } else { 0x2d };
            build_report(&[cmd, 0x01, 0x00, code], output_len)
        }
    };
    Some(packet)
}

fn build_polling_request(proto: Protocol, hz: u16, output_len: u16) -> Option<Vec<u8>> {
    let code = encode_polling_rate(hz)?;
    let packet = match proto {
        Protocol::Rival3 | Protocol::Rival3Gen2 => build_report(&[0x17, code], output_len),
        Protocol::AeroxPrime { wireless } => {
            let cmd = if wireless { 0x6b } else { 0x2b };
            build_report(&[cmd, code], output_len)
        }
    };
    Some(packet)
}

fn build_save_request(proto: Protocol, output_len: u16) -> Vec<u8> {
    match proto {
        Protocol::Rival3 | Protocol::Rival3Gen2 => build_report(&[0x09], output_len),
        Protocol::AeroxPrime { wireless } => {
            let cmd = if wireless { 0x51 } else { 0x11 };
            build_report(&[cmd, 0x00], output_len)
        }
    }
}

fn parse_battery(proto: Protocol, buf: &[u8]) -> Option<Battery> {
    match proto {
        Protocol::Rival3 | Protocol::Rival3Gen2 => {
            let d = if buf.len() >= 5 && buf[0] == 0x00 && buf[1] == 0xaa {
                &buf[1..]
            } else {
                buf
            };
            if d.len() >= 4 && d[0] == 0xaa && d[1] <= 100 {
                return Some(Battery {
                    percent: Some(d[1]),
                    estimated_percent: None,
                    charging: Some(d[3] != 0),
                    voltage_mv: None,
                    approximate: false,
                    level: None,
                });
            }
            None
        }
        Protocol::AeroxPrime { wireless } => {
            let cmd = if wireless { 0xd2 } else { 0x92 };
            let d = if buf.len() >= 3 && buf[0] == 0x00 && buf[1] == cmd {
                &buf[1..]
            } else {
                buf
            };
            if d.len() < 2 || d[0] != cmd {
                return None;
            }
            let raw = d[1];
            let charging = (raw & 0x80) != 0;
            let v = raw & 0x7f;
            if (1..=21).contains(&v) {
                let pct = (v - 1) * 5;
                let level = match pct {
                    0..=9 => BatteryLevel::Critical,
                    10..=20 => BatteryLevel::Low,
                    21..=50 => BatteryLevel::Medium,
                    51..=99 => BatteryLevel::Good,
                    _ => BatteryLevel::Full,
                };
                Some(Battery {
                    percent: None,
                    estimated_percent: Some(pct),
                    charging: Some(charging),
                    voltage_mv: None,
                    approximate: true,
                    level: Some(level),
                })
            } else if v <= 100 {
                Some(Battery {
                    percent: Some(v),
                    estimated_percent: None,
                    charging: Some(charging),
                    voltage_mv: None,
                    approximate: false,
                    level: None,
                })
            } else {
                None
            }
        }
    }
}

fn connection_kind(proto: Protocol) -> PollingRateConnection {
    match proto {
        Protocol::AeroxPrime { wireless: false } => PollingRateConnection::Wired,
        _ => PollingRateConnection::Wireless,
    }
}

fn needs_readback(proto: Protocol) -> bool {
    matches!(proto, Protocol::AeroxPrime { wireless: true })
}

trait Channel {
    fn transact(&mut self, packet: &[u8], timeout_ms: u32, matcher: &mut dyn FnMut(&[u8]) -> bool) -> Option<Vec<u8>>;
    fn write_output(&mut self, packet: &[u8], timeout_ms: u32) -> bool;
    fn drain_read(&mut self, timeout_ms: u32);
    fn settle(&self) {}
}

struct DeviceChannel(HidDevice);

impl Channel for DeviceChannel {
    fn transact(&mut self, packet: &[u8], timeout_ms: u32, matcher: &mut dyn FnMut(&[u8]) -> bool) -> Option<Vec<u8>> {
        self.0
            .transact_control_output(packet, timeout_ms, &mut *matcher)
            .or_else(|| self.0.transact(packet, timeout_ms, matcher))
    }

    fn write_output(&mut self, packet: &[u8], timeout_ms: u32) -> bool {
        self.0.write_control_output(packet, timeout_ms) || self.0.write_output(packet, timeout_ms)
    }

    fn drain_read(&mut self, timeout_ms: u32) {
        let _ = self.0.read_report(timeout_ms);
    }

    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(COMMAND_DELAY_MS));
    }
}

fn read_battery<C: Channel>(ch: &mut C, proto: Protocol, output_len: u16) -> Option<Battery> {
    let req = build_battery_request(proto, output_len);
    let reply = ch.transact(&req, QUERY_TIMEOUT_MS, &mut |r| parse_battery(proto, r).is_some())?;
    parse_battery(proto, &reply)
}

fn read_snapshot<C: Channel>(
    ch: &mut C,
    target: &Target,
    model: &Model,
    output_len: u16,
    detail: bool,
) -> Result<Snapshot, String> {
    let Some(battery) = read_battery(ch, model.protocol, output_len) else {
        return Err(UNAVAILABLE.into());
    };
    let mut snapshot = Snapshot {
        target: target.clone(),
        battery: Some(battery),
        dpi: Dpi::default(),
        polling_rate: PollingRate::default(),
        sensor_mode: Default::default(),
        connected: true,
        battery_at: Some(Instant::now()),
        battery_unavailable: false,
    };
    if detail {
        // 赛睿鼠标固件未提供 DPI / 回报率实时读回命令，不伪造当前值，仅开放经协议确认的写入能力。
        snapshot.dpi = Dpi {
            current: None,
            values: supported_dpis(),
            writable: true,
            write_effect: Some(DpiWriteEffect::Stored),
            ..Default::default()
        };
        snapshot.polling_rate = PollingRate {
            current: None,
            values: POLLING_RATES.iter().map(|&(hz, _)| hz).collect(),
            writable: true,
            connection: Some(connection_kind(model.protocol)),
            onboard_mode: false,
        };
    }
    Ok(snapshot)
}

fn send_and_save<C: Channel>(
    ch: &mut C,
    proto: Protocol,
    output_len: u16,
    command: &[u8],
) -> Result<(), String> {
    // 写入前先探测电量帧，确认无线鼠标在线且处于唤醒状态。
    if read_battery(ch, proto, output_len).is_none() {
        return Err(UNAVAILABLE.into());
    }
    if !ch.write_output(command, WRITE_TIMEOUT_MS) {
        return Err("发送设置命令失败，请检查设备连接".into());
    }
    if needs_readback(proto) {
        ch.drain_read(READBACK_TIMEOUT_MS);
    }
    ch.settle();
    let save = build_save_request(proto, output_len);
    if !ch.write_output(&save, WRITE_TIMEOUT_MS) {
        return Err("保存设置到板载内存失败，请重试".into());
    }
    if needs_readback(proto) {
        ch.drain_read(READBACK_TIMEOUT_MS);
    }
    Ok(())
}

fn apply_dpi<C: Channel>(ch: &mut C, proto: Protocol, output_len: u16, dpi: u16) -> Result<(), String> {
    let packet = build_dpi_request(proto, dpi, output_len)
        .ok_or_else(|| "DPI 需为 100 至 18000 之间的 100 的整数倍".to_string())?;
    send_and_save(ch, proto, output_len, &packet)
}

fn apply_polling_rate<C: Channel>(ch: &mut C, proto: Protocol, output_len: u16, hz: u16) -> Result<(), String> {
    let packet = build_polling_request(proto, hz, output_len)
        .ok_or_else(|| "该设备仅支持 125 / 250 / 500 / 1000 Hz 回报率".to_string())?;
    send_and_save(ch, proto, output_len, &packet)
}

impl DeviceBackend for SteelSeriesMouse {
    fn discover(&self, _api: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for iface in interfaces {
            let Some(model) = match_model(iface) else { continue; };
            let t = target_for(iface, model);
            if seen.insert(t.key.clone()) {
                out.push(t);
            }
        }
        Ok(out)
    }

    fn read(&self, _api: &HidApi, target: &Target, detail: bool) -> Result<Snapshot, String> {
        let iface = target.hid()?;
        let model = match_model(iface).ok_or_else(|| "设备通信数据格式异常".to_string())?;
        let lock = channel::lock(&channel::collection_group(iface));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut ch = DeviceChannel(HidDevice::open(iface)?);
        read_snapshot(&mut ch, target, model, iface.output_len, detail)
    }

    fn set_dpi(&self, _api: &HidApi, target: &Target, dpi: u16) -> Result<(), String> {
        let iface = target.hid()?;
        let model = match_model(iface).ok_or_else(|| "设备通信数据格式异常".to_string())?;
        let lock = channel::lock(&channel::collection_group(iface));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut ch = DeviceChannel(HidDevice::open(iface)?);
        apply_dpi(&mut ch, model.protocol, iface.output_len, dpi)
    }

    fn set_polling_rate(&self, _api: &HidApi, target: &Target, hz: u16) -> Result<(), String> {
        let iface = target.hid()?;
        let model = match_model(iface).ok_or_else(|| "设备通信数据格式异常".to_string())?;
        let lock = channel::lock(&channel::collection_group(iface));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut ch = DeviceChannel(HidDevice::open(iface)?);
        apply_polling_rate(&mut ch, model.protocol, iface.output_len, hz)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn mock_iface(pid: u16, path: &str) -> HidInterface {
        HidInterface {
            path: path.into(),
            vendor_id: VID_STEELSERIES,
            product_id: pid,
            usage_page: USAGE_PAGE_VENDOR,
            usage: 0x0001,
            input_len: 65,
            output_len: 65,
            feature_len: 0,
            product: String::new(),
            serial: String::new(),
        }
    }

    struct MockChannel {
        replies: VecDeque<Vec<u8>>,
        writes: Vec<Vec<u8>>,
        drains: usize,
        fail_write: bool,
    }

    impl MockChannel {
        fn new(replies: Vec<Vec<u8>>) -> Self {
            Self { replies: replies.into(), writes: Vec::new(), drains: 0, fail_write: false }
        }
    }

    impl Channel for MockChannel {
        fn transact(&mut self, _packet: &[u8], _timeout_ms: u32, matcher: &mut dyn FnMut(&[u8]) -> bool) -> Option<Vec<u8>> {
            while let Some(reply) = self.replies.pop_front() {
                if matcher(&reply) {
                    return Some(reply);
                }
            }
            None
        }

        fn write_output(&mut self, packet: &[u8], _timeout_ms: u32) -> bool {
            self.writes.push(packet.to_vec());
            !self.fail_write
        }

        fn drain_read(&mut self, _timeout_ms: u32) {
            self.drains += 1;
        }
    }

    #[test]
    fn truemove_air_encoding_matches_reference_points() {
        assert_eq!(encode_truemove_air(100), Some(0x00));
        assert_eq!(encode_truemove_air(400), Some(0x04));
        assert_eq!(encode_truemove_air(800), Some(0x09));
        assert_eq!(encode_truemove_air(1600), Some(0x12));
        assert_eq!(encode_truemove_air(3200), Some(0x26));
        assert_eq!(encode_truemove_air(18000), Some(0xD6));
        assert_eq!(encode_truemove_air(0), None);
        assert_eq!(encode_truemove_air(850), None);
        assert_eq!(encode_truemove_air(18100), None);
        assert_eq!(supported_dpis().len(), 180);
    }

    #[test]
    fn interface_matching_enforces_mi03_and_excludes_keyboards_and_headsets() {
        let ok = mock_iface(0x1838, r"\\?\hid#vid_1038&pid_1838&mi_03#test");
        assert!(match_model(&ok).is_some());

        let wrong_mi = mock_iface(0x1838, r"\\?\hid#vid_1038&pid_1838&mi_01#test");
        assert!(match_model(&wrong_mi).is_none());

        let apex_kbd = mock_iface(0x1644, r"\\?\hid#vid_1038&pid_1644&mi_03#test");
        assert!(match_model(&apex_kbd).is_none());

        let nova_headset = mock_iface(0x2202, r"\\?\hid#vid_1038&pid_2202&mi_03#test");
        assert!(match_model(&nova_headset).is_none());
    }

    #[test]
    fn dpi_and_polling_packets_match_each_protocol_variant() {
        // Rival 3 Wireless: 0x20, count=1, preset=1, code(800)=0x09
        let p = build_dpi_request(Protocol::Rival3, 800, 65).unwrap();
        assert_eq!(p.len(), 65);
        assert_eq!(&p[..5], &[0x00, 0x20, 0x01, 0x01, 0x09]);

        // Rival 3 Gen 2: 0x2C, count=1, preset=1, x[5], y[5]
        let p2 = build_dpi_request(Protocol::Rival3Gen2, 1600, 65).unwrap();
        assert_eq!(&p2[..14], &[0x00, 0x2c, 0x01, 0x01, 0x12, 0, 0, 0, 0, 0x12, 0, 0, 0, 0]);

        // Aerox 3 Wireless (2.4G): 0x6D, count=1, preset=0, code(1600)=0x12
        let p3 = build_dpi_request(Protocol::AeroxPrime { wireless: true }, 1600, 65).unwrap();
        assert_eq!(&p3[..5], &[0x00, 0x6d, 0x01, 0x00, 0x12]);

        // Aerox 3 Wired: 0x2D, count=1, preset=0, code(400)=0x04
        let p4 = build_dpi_request(Protocol::AeroxPrime { wireless: false }, 400, 64).unwrap();
        assert_eq!(p4.len(), 64);
        assert_eq!(&p4[..4], &[0x2d, 0x01, 0x00, 0x04]);

        // Polling rate: wireless 0x6B, wired 0x2B, Rival 3 0x17
        assert_eq!(&build_polling_request(Protocol::AeroxPrime { wireless: true }, 1000, 65).unwrap()[..3], &[0x00, 0x6b, 0x00]);
        assert_eq!(&build_polling_request(Protocol::AeroxPrime { wireless: false }, 500, 65).unwrap()[..3], &[0x00, 0x2b, 0x01]);
        assert_eq!(&build_polling_request(Protocol::Rival3, 125, 65).unwrap()[..3], &[0x00, 0x17, 0x03]);
    }

    #[test]
    fn detail_snapshot_and_write_flow_verify_online_and_save() {
        let iface = mock_iface(0x1838, r"\\?\hid#vid_1038&pid_1838&mi_03#test");
        let model = match_model(&iface).unwrap();
        let target = target_for(&iface, model);

        let mut ch = MockChannel::new(vec![vec![0x00, 0xd2, 0x91]]); // 17 -> (17-1)*5=80%, charging
        let snap = read_snapshot(&mut ch, &target, model, 65, true).unwrap();
        let bat = snap.battery.unwrap();
        assert_eq!(bat.estimated_percent, Some(80));
        assert_eq!(bat.charging, Some(true));
        assert!(snap.dpi.writable && snap.dpi.current.is_none());
        assert_eq!(snap.dpi.write_effect, Some(DpiWriteEffect::Stored));
        assert!(snap.polling_rate.writable && snap.polling_rate.values == vec![125, 250, 500, 1000]);

        let mut wch = MockChannel::new(vec![vec![0x00, 0xd2, 0x11]]);
        apply_dpi(&mut wch, model.protocol, 65, 1600).unwrap();
        assert_eq!(wch.writes.len(), 2);
        assert_eq!(&wch.writes[0][..5], &[0x00, 0x6d, 0x01, 0x00, 0x12]);
        assert_eq!(&wch.writes[1][..3], &[0x00, 0x51, 0x00]);
        assert_eq!(wch.drains, 2);

        // Offline mouse refuses writes instead of reporting false success
        let mut offline = MockChannel::new(vec![]);
        assert!(apply_polling_rate(&mut offline, model.protocol, 65, 500).is_err());
        assert!(offline.writes.is_empty());
    }

    #[test]
    fn rival3_battery_and_polling_rate_write_flow() {
        let mut ch = MockChannel::new(vec![vec![0x00, 0xaa, 72, 0x00, 0x01]]);
        let bat = read_battery(&mut ch, Protocol::Rival3, 65).unwrap();
        assert_eq!(bat.percent, Some(72));
        assert_eq!(bat.charging, Some(true));

        let mut wch = MockChannel::new(vec![vec![0x00, 0xaa, 72, 0x00, 0x00]]);
        apply_polling_rate(&mut wch, Protocol::Rival3, 65, 500).unwrap();
        assert_eq!(wch.writes.len(), 2);
        assert_eq!(&wch.writes[0][..3], &[0x00, 0x17, 0x01]);
        assert_eq!(&wch.writes[1][..2], &[0x00, 0x09]);
        assert_eq!(wch.drains, 0);
    }
}
