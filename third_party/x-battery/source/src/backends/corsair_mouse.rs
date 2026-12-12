//! 海盗船（Corsair）Bragi / Slipstream 无线鼠标读写协议后端（`CorsairMouse`）。
//!
//! 支持 Dark Core RGB Pro / Pro SE、M75 Wireless / Air、M65 RGB Ultra Wireless、
//! Sabre RGB Pro Wireless、Nightsabre Wireless、Katar Pro Wireless、Ironclaw RGB Wireless、
//! Harpoon RGB Wireless、Scimitar RGB Elite Wireless 等 Bragi 协议无线鼠标的电量/充电读取、
//! DPI 读写与回报率读写（全程保持设备原有硬件模式，不切入软件灯控模式）。
//! Bragi 属性号、Slipstream 路由与鼠标 PID 映射参考自 GPL-3.0 项目
//! `jurkovic-nikola/OpenLinkHub`（Copyright Nikola Jurkovic, GPL-3.0）及 `s0ng1v/Octans`（GPL-3.0-only），
//! 并按 X-Battery 规范以 Rust 独立实现严格帧校验与安全门禁。
use super::*;
use crate::device::{DpiWriteEffect, PollingRate, PollingRateConnection};
use crate::hid::HidDevice;
use std::time::Instant;

pub struct CorsairMouse;

const VID_CORSAIR: u16 = 0x1b1c;
const USAGE_PAGE_BRAGI: u16 = 0xff42;
const USAGE_BRAGI: u16 = 0x0001;
const ROUTE_LOCAL: u8 = 0x08;
const ROUTE_WIRELESS: u8 = 0x09;

const CMD_SET_PROP: u8 = 0x01;
const CMD_GET_PROP: u8 = 0x02;

const PROP_POLLING_RATE: u8 = 0x01;
const PROP_BATTERY_LEVEL: u8 = 0x0f;
const PROP_BATTERY_CHARGE: u8 = 0x10;
const PROP_DPI_SINGLE: u8 = 0x20;
const PROP_DPI_X: u8 = 0x21;
const PROP_DPI_Y: u8 = 0x22;

const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";
const QUERY_TIMEOUT_MS: u32 = 450;

const RATES_1K: &[u16] = &[125, 250, 500, 1000];
const RATES_2K: &[u16] = &[125, 250, 500, 1000, 2000];
const RATES_8K: &[u16] = &[125, 250, 500, 1000, 2000, 4000, 8000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DpiMode {
    /// 独立 X/Y 属性（`0x21` / `0x22`），用于 Dark Core、M75、M65 Ultra、Ironclaw。
    DualXY,
    /// 单一 DPI 属性（`0x20`），用于 Sabre RGB Pro、Nightsabre、Katar Pro、Harpoon、Scimitar。
    Single,
    /// 通用 Slipstream 接收器：运行时先读 `0x21` 再读 `0x20`，均无有效 DPI 则仅提供只读电量。
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollingWrite {
    None,
    /// 写入指定 Bragi 路由节点（有线鼠标为 `0x08`，Slipstream 接收器亦为 `0x08`）。
    Route(u8),
    /// Katar Pro Wireless 需同步写入鼠标 (`0x09`) 与接收器 (`0x08`) 以免失配断链。
    MouseAndDongle,
}

#[derive(Clone, Copy, Debug)]
struct Model {
    pid: u16,
    name: &'static str,
    route: u8,
    wireless: bool,
    dpi_mode: DpiMode,
    min_dpi: u16,
    max_dpi: u16,
    polling_rates: &'static [u16],
    polling_write: PollingWrite,
}

const MODELS: &[Model] = &[
    // ── 专用鼠标 2.4G 接收器 ─────────────────────────────────
    Model {
        pid: 0x1b7f,
        name: "Corsair Dark Core RGB Pro SE",
        route: ROUTE_WIRELESS,
        wireless: true,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 18000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1b81,
        name: "Corsair Dark Core RGB Pro",
        route: ROUTE_WIRELESS,
        wireless: true,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 18000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1b94,
        name: "Corsair Katar Pro Wireless",
        route: ROUTE_WIRELESS,
        wireless: true,
        dpi_mode: DpiMode::Single,
        min_dpi: 200,
        max_dpi: 10000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::MouseAndDongle,
    },
    Model {
        pid: 0x1b65,
        name: "Corsair Harpoon RGB Wireless",
        route: ROUTE_WIRELESS,
        wireless: true,
        dpi_mode: DpiMode::Single,
        min_dpi: 200,
        max_dpi: 10000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    // ── Slipstream 通用接收器（配对 M75 / Nightsabre / Sabre / M65 / Scimitar 等）──
    Model {
        pid: 0x1bdc,
        name: "Corsair Slipstream Wireless Mouse",
        route: ROUTE_WIRELESS,
        wireless: true,
        dpi_mode: DpiMode::Auto,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::Route(ROUTE_LOCAL),
    },
    Model {
        pid: 0x2b00,
        name: "Corsair Slipstream Wireless Mouse",
        route: ROUTE_WIRELESS,
        wireless: true,
        dpi_mode: DpiMode::Auto,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::Route(ROUTE_LOCAL),
    },
    Model {
        pid: 0x1ba6,
        name: "Corsair Slipstream Wireless Mouse",
        route: ROUTE_WIRELESS,
        wireless: true,
        dpi_mode: DpiMode::Auto,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    // ── 无线鼠标 USB 有线模式 ────────────────────────────────
    Model {
        pid: 0x1b7e,
        name: "Corsair Dark Core RGB Pro SE",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 18000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1b80,
        name: "Corsair Dark Core RGB Pro",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 18000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1bf1,
        name: "Corsair M75 Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_8K,
        polling_write: PollingWrite::Route(ROUTE_LOCAL),
    },
    Model {
        pid: 0x2b08,
        name: "Corsair M75 Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_8K,
        polling_write: PollingWrite::Route(ROUTE_LOCAL),
    },
    Model {
        pid: 0x1bf2,
        name: "Corsair M75 Air Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_2K,
        polling_write: PollingWrite::Route(ROUTE_LOCAL),
    },
    Model {
        pid: 0x1bb5,
        name: "Corsair M65 RGB Ultra Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_2K,
        polling_write: PollingWrite::Route(ROUTE_LOCAL),
    },
    Model {
        pid: 0x1bd6,
        name: "Corsair M65 RGB Ultra Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_2K,
        polling_write: PollingWrite::Route(ROUTE_LOCAL),
    },
    Model {
        pid: 0x1b98,
        name: "Corsair Sabre RGB Pro Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::Single,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1bb8,
        name: "Corsair Nightsabre Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::Single,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1bdb,
        name: "Corsair Scimitar RGB Elite Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::Single,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x2b22,
        name: "Corsair Scimitar Elite Wireless SE",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::Single,
        min_dpi: 100,
        max_dpi: 26000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1b4c,
        name: "Corsair Ironclaw RGB Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 200,
        max_dpi: 18000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x2b32,
        name: "Corsair Ironclaw Wireless SE",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::DualXY,
        min_dpi: 200,
        max_dpi: 18000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
    Model {
        pid: 0x1b5e,
        name: "Corsair Harpoon RGB Wireless",
        route: ROUTE_LOCAL,
        wireless: false,
        dpi_mode: DpiMode::Single,
        min_dpi: 200,
        max_dpi: 10000,
        polling_rates: RATES_1K,
        polling_write: PollingWrite::None,
    },
];

fn match_model(i: &HidInterface) -> Option<&'static Model> {
    if i.vendor_id != VID_CORSAIR
        || i.usage_page != USAGE_PAGE_BRAGI
        || i.usage != USAGE_BRAGI
        || i.output_len < 64
        || i.input_len < 5
    {
        return None;
    }
    MODELS.iter().find(|m| m.pid == i.product_id)
}

fn target_for(i: &HidInterface, model: &Model) -> Target {
    let mut t = Target::new(BackendId::CorsairMouse, i, 0);
    let product = i.product.trim();
    t.name = if product.is_empty()
        || product.eq_ignore_ascii_case("CORSAIR SLIPSTREAM WIRELESS USB Receiver")
        || product.eq_ignore_ascii_case("SLIPSTREAM WIRELESS USB Receiver")
    {
        model.name.into()
    } else {
        product.into()
    };
    t.family = DeviceFamily::Mouse;
    t
}

fn polling_code_to_hz(code: u8) -> Option<u16> {
    match code {
        1 => Some(125),
        2 => Some(250),
        3 => Some(500),
        4 => Some(1000),
        5 => Some(2000),
        6 => Some(4000),
        7 => Some(8000),
        _ => None,
    }
}

fn hz_to_polling_code(hz: u16) -> Option<u8> {
    match hz {
        125 => Some(1),
        250 => Some(2),
        500 => Some(3),
        1000 => Some(4),
        2000 => Some(5),
        4000 => Some(6),
        8000 => Some(7),
        _ => None,
    }
}

fn supported_dpis(min: u16, max: u16) -> Vec<u16> {
    (min..=max).step_by(50).collect()
}

fn build_get_packet(route: u8, prop: u8, prefixed: bool, output_len: u16) -> Vec<u8> {
    let len = usize::from(output_len).clamp(64, 65);
    let mut buf = vec![0u8; len];
    let off = usize::from(len >= 65);
    if prefixed {
        buf[off] = 0x02;
        buf[off + 1] = route;
        buf[off + 2] = CMD_GET_PROP;
        buf[off + 3] = prop;
    } else {
        buf[off] = route;
        buf[off + 1] = CMD_GET_PROP;
        buf[off + 2] = prop;
    }
    buf
}

fn build_set_packet(route: u8, prop: u8, value: &[u8], prefixed: bool, output_len: u16) -> Vec<u8> {
    let len = usize::from(output_len).clamp(64, 65);
    let mut buf = vec![0u8; len];
    let off = usize::from(len >= 65);
    let payload_off = if prefixed {
        buf[off] = 0x02;
        buf[off + 1] = route;
        buf[off + 2] = CMD_SET_PROP;
        buf[off + 3] = prop;
        buf[off + 4] = 0x00;
        off + 5
    } else {
        buf[off] = route;
        buf[off + 1] = CMD_SET_PROP;
        buf[off + 2] = prop;
        buf[off + 3] = 0x00;
        off + 4
    };
    let n = value.len().min(len - payload_off);
    buf[payload_off..payload_off + n].copy_from_slice(&value[..n]);
    buf
}

fn strip_leading_zero(buf: &[u8]) -> &[u8] {
    if buf.len() >= 6 && buf[0] == 0x00 && buf[1] == 0x01 && (buf[2] == CMD_GET_PROP || buf[2] == CMD_SET_PROP || buf[3] == CMD_GET_PROP || buf[3] == CMD_SET_PROP) {
        &buf[1..]
    } else {
        buf
    }
}

/// 解析 Bragi GET (`0x02`) 应答，兼容 Shape A（`01/00 02 00 <lo> <hi>`）与 Shape B（`01/00 <src> 02 00 <lo> <hi>`）。
fn parse_get_u16(buf: &[u8]) -> Option<u16> {
    let d = strip_leading_zero(buf);
    if d.len() < 5 || (d[0] != 0x01 && d[0] != 0x00) {
        return None;
    }
    if d[1] == CMD_GET_PROP && d[2] == 0x00 {
        return Some(u16::from_le_bytes([d[3], d[4]]));
    }
    if d.len() >= 6 && d[2] == CMD_GET_PROP && d[3] == 0x00 {
        return Some(u16::from_le_bytes([d[4], d[5]]));
    }
    None
}

fn parse_get_u8(buf: &[u8]) -> Option<u8> {
    parse_get_u16(buf).map(|v| (v & 0xff) as u8)
}

/// 解析 Bragi SET (`0x01`) 成功应答（状态码 `0x00`）。
fn parse_set_ack(buf: &[u8]) -> bool {
    let d = strip_leading_zero(buf);
    if d.len() < 3 || (d[0] != 0x01 && d[0] != 0x00) {
        return false;
    }
    (d[1] == CMD_SET_PROP && d[2] == 0x00)
        || (d.len() >= 4 && d[2] == CMD_SET_PROP && d[3] == 0x00)
}

trait Channel {
    fn transact(&mut self, packet: &[u8], timeout_ms: u32, matcher: &mut dyn FnMut(&[u8]) -> bool) -> Option<Vec<u8>>;
}

struct DeviceChannel(HidDevice);

impl Channel for DeviceChannel {
    fn transact(&mut self, packet: &[u8], timeout_ms: u32, matcher: &mut dyn FnMut(&[u8]) -> bool) -> Option<Vec<u8>> {
        self.0.transact(packet, timeout_ms, matcher)
    }
}

fn query_prop_u16<C: Channel>(ch: &mut C, route: u8, prop: u8, prefixed: bool, output_len: u16) -> Option<u16> {
    let req = build_get_packet(route, prop, prefixed, output_len);
    let reply = ch.transact(&req, QUERY_TIMEOUT_MS, &mut |r| parse_get_u16(r).is_some())?;
    parse_get_u16(&reply)
}

fn set_prop<C: Channel>(ch: &mut C, route: u8, prop: u8, value: &[u8], prefixed: bool, output_len: u16) -> bool {
    let req = build_set_packet(route, prop, value, prefixed, output_len);
    ch.transact(&req, QUERY_TIMEOUT_MS, &mut parse_set_ack).is_some()
}

/// 探测电量和实际响应的 Bragi 帧格式（优先标准无前缀帧，失败回退 `0x02` 前缀帧）。
fn probe_battery<C: Channel>(ch: &mut C, route: u8, output_len: u16) -> Option<(Battery, bool)> {
    for prefixed in [false, true] {
        let Some(raw) = query_prop_u16(ch, route, PROP_BATTERY_LEVEL, prefixed, output_len) else {
            continue;
        };
        if !(1..=1000).contains(&raw) {
            continue;
        }
        let percent = ((u32::from(raw) + 5) / 10).min(100) as u8;
        let charging = query_prop_u16(ch, route, PROP_BATTERY_CHARGE, prefixed, output_len)
            .and_then(|c| match (c & 0xff) as u8 {
                1 => Some(true),
                0 | 2 | 3 => Some(false),
                _ => None,
            });
        return Some((
            Battery {
                percent: Some(percent),
                estimated_percent: None,
                charging,
                voltage_mv: None,
                approximate: false,
                level: None,
            },
            prefixed,
        ));
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedDpiMode {
    DualXY,
    Single,
}

fn valid_dpi_reading(v: u16, model: &Model) -> bool {
    (model.min_dpi..=model.max_dpi).contains(&v)
}

fn read_dpi_state<C: Channel>(
    ch: &mut C,
    model: &Model,
    prefixed: bool,
    output_len: u16,
) -> Option<(ResolvedDpiMode, Option<u16>, Option<u16>)> {
    match model.dpi_mode {
        DpiMode::DualXY => {
            let x = query_prop_u16(ch, model.route, PROP_DPI_X, prefixed, output_len)
                .filter(|&v| valid_dpi_reading(v, model));
            let y = query_prop_u16(ch, model.route, PROP_DPI_Y, prefixed, output_len)
                .filter(|&v| valid_dpi_reading(v, model));
            Some((ResolvedDpiMode::DualXY, x, y.filter(|&vy| Some(vy) != x)))
        }
        DpiMode::Single => {
            let x = query_prop_u16(ch, model.route, PROP_DPI_SINGLE, prefixed, output_len)
                .filter(|&v| valid_dpi_reading(v, model));
            Some((ResolvedDpiMode::Single, x, None))
        }
        DpiMode::Auto => {
            if let Some(x) = query_prop_u16(ch, model.route, PROP_DPI_X, prefixed, output_len)
                .filter(|&v| valid_dpi_reading(v, model))
            {
                let y = query_prop_u16(ch, model.route, PROP_DPI_Y, prefixed, output_len)
                    .filter(|&v| valid_dpi_reading(v, model));
                return Some((ResolvedDpiMode::DualXY, Some(x), y.filter(|&vy| vy != x)));
            }
            if let Some(x) = query_prop_u16(ch, model.route, PROP_DPI_SINGLE, prefixed, output_len)
                .filter(|&v| valid_dpi_reading(v, model))
            {
                return Some((ResolvedDpiMode::Single, Some(x), None));
            }
            None
        }
    }
}

fn read_polling_rate<C: Channel>(
    ch: &mut C,
    model: &Model,
    prefixed: bool,
    output_len: u16,
) -> Option<u16> {
    let route = match model.polling_write {
        PollingWrite::Route(r) => r,
        PollingWrite::MouseAndDongle | PollingWrite::None => model.route,
    };
    let req = build_get_packet(route, PROP_POLLING_RATE, prefixed, output_len);
    let reply = ch.transact(&req, QUERY_TIMEOUT_MS, &mut |r| parse_get_u8(r).is_some())?;
    let hz = polling_code_to_hz(parse_get_u8(&reply)?)?;
    model.polling_rates.contains(&hz).then_some(hz)
}

fn read_snapshot<C: Channel>(
    ch: &mut C,
    target: &Target,
    model: &Model,
    output_len: u16,
    detail: bool,
) -> Result<Snapshot, String> {
    let Some((battery, prefixed)) = probe_battery(ch, model.route, output_len) else {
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
        let dpi_state = read_dpi_state(ch, model, prefixed, output_len);
        let is_mouse_confirmed = dpi_state.is_some();
        if let Some((_mode, current, current_y)) = dpi_state {
            snapshot.dpi = Dpi {
                current,
                current_y,
                values: supported_dpis(model.min_dpi, model.max_dpi),
                writable: true,
                write_effect: Some(DpiWriteEffect::Current),
                ..Default::default()
            };
        }
        let current_hz = read_polling_rate(ch, model, prefixed, output_len);
        let rate_writable = model.polling_write != PollingWrite::None
            && (model.dpi_mode != DpiMode::Auto || is_mouse_confirmed);
        if current_hz.is_some() || rate_writable {
            snapshot.polling_rate = PollingRate {
                current: current_hz,
                values: model.polling_rates.to_vec(),
                writable: rate_writable,
                connection: Some(if model.wireless {
                    PollingRateConnection::Wireless
                } else {
                    PollingRateConnection::Wired
                }),
                onboard_mode: false,
            };
        }
    }
    Ok(snapshot)
}

fn apply_dpi<C: Channel>(ch: &mut C, model: &Model, output_len: u16, dpi: u16) -> Result<(), String> {
    if !(model.min_dpi..=model.max_dpi).contains(&dpi) || !dpi.is_multiple_of(50) {
        return Err(format!("DPI 需为 {} 至 {} 之间的 50 的整数倍", model.min_dpi, model.max_dpi));
    }
    let Some((_battery, prefixed)) = probe_battery(ch, model.route, output_len) else {
        return Err(UNAVAILABLE.into());
    };
    let Some((mode, _, _)) = read_dpi_state(ch, model, prefixed, output_len) else {
        return Err("当前接收器未识别到支持 DPI 写入的海盗船鼠标".into());
    };
    let le = dpi.to_le_bytes();
    let ok = match mode {
        ResolvedDpiMode::DualXY => {
            set_prop(ch, model.route, PROP_DPI_X, &le, prefixed, output_len)
                && set_prop(ch, model.route, PROP_DPI_Y, &le, prefixed, output_len)
        }
        ResolvedDpiMode::Single => {
            set_prop(ch, model.route, PROP_DPI_SINGLE, &le, prefixed, output_len)
        }
    };
    if !ok {
        return Err("发送 DPI 写入命令失败，请检查设备连接".into());
    }
    // 若固件支持读回，则校验写入确实生效，避免静默失败。
    let readback_prop = match mode {
        ResolvedDpiMode::DualXY => PROP_DPI_X,
        ResolvedDpiMode::Single => PROP_DPI_SINGLE,
    };
    if let Some(actual) = query_prop_u16(ch, model.route, readback_prop, prefixed, output_len)
        .filter(|&v| valid_dpi_reading(v, model))
    {
        if actual != dpi {
            return Err("设备未应用新的 DPI 值，请确认鼠标未被其他驱动锁定".into());
        }
    }
    Ok(())
}

fn apply_polling_rate<C: Channel>(ch: &mut C, model: &Model, output_len: u16, hz: u16) -> Result<(), String> {
    if model.polling_write == PollingWrite::None {
        return Err("该型号暂不支持回报率写入".into());
    }
    if !model.polling_rates.contains(&hz) {
        return Err("所选回报率超出该型号支持范围".into());
    }
    let code = hz_to_polling_code(hz).ok_or_else(|| "不支持的回报率档位".to_string())?;
    let Some((_battery, prefixed)) = probe_battery(ch, model.route, output_len) else {
        return Err(UNAVAILABLE.into());
    };
    // 通用 Slipstream 接收器可能热换配对非鼠标设备，写入前必须在同一通道锁内重新确认当前鼠标 DPI 能力。
    if model.dpi_mode == DpiMode::Auto
        && read_dpi_state(ch, model, prefixed, output_len).is_none()
    {
        return Err("当前接收器未识别到支持回报率写入的海盗船鼠标".into());
    }
    let ok = match model.polling_write {
        PollingWrite::None => false,
        PollingWrite::Route(route) => {
            set_prop(ch, route, PROP_POLLING_RATE, &[code], prefixed, output_len)
        }
        PollingWrite::MouseAndDongle => {
            set_prop(ch, ROUTE_WIRELESS, PROP_POLLING_RATE, &[code], prefixed, output_len)
                && set_prop(ch, ROUTE_LOCAL, PROP_POLLING_RATE, &[code], prefixed, output_len)
        }
    };
    if !ok {
        return Err("发送回报率设置命令失败，请检查设备连接".into());
    }
    Ok(())
}

impl DeviceBackend for CorsairMouse {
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
        apply_dpi(&mut ch, model, iface.output_len, dpi)
    }

    fn set_polling_rate(&self, _api: &HidApi, target: &Target, hz: u16) -> Result<(), String> {
        let iface = target.hid()?;
        let model = match_model(iface).ok_or_else(|| "设备通信数据格式异常".to_string())?;
        let lock = channel::lock(&channel::collection_group(iface));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut ch = DeviceChannel(HidDevice::open(iface)?);
        apply_polling_rate(&mut ch, model, iface.output_len, hz)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn mock_iface(pid: u16) -> HidInterface {
        HidInterface {
            path: format!(r"\\?\hid#vid_1b1c&pid_{pid:04x}&mi_01#test"),
            vendor_id: VID_CORSAIR,
            product_id: pid,
            usage_page: USAGE_PAGE_BRAGI,
            usage: USAGE_BRAGI,
            input_len: 65,
            output_len: 65,
            feature_len: 0,
            product: String::new(),
            serial: String::new(),
        }
    }

    struct MockChannel {
        sent: Vec<Vec<u8>>,
        replies: VecDeque<Option<Vec<u8>>>,
    }

    impl MockChannel {
        fn new(replies: Vec<Option<Vec<u8>>>) -> Self {
            Self { sent: Vec::new(), replies: replies.into() }
        }
    }

    impl Channel for MockChannel {
        fn transact(&mut self, packet: &[u8], _timeout_ms: u32, matcher: &mut dyn FnMut(&[u8]) -> bool) -> Option<Vec<u8>> {
            self.sent.push(packet.to_vec());
            let reply = self.replies.pop_front().flatten()?;
            matcher(&reply).then_some(reply)
        }
    }

    fn bragi_get_reply_a(val: u16) -> Option<Vec<u8>> {
        let [lo, hi] = val.to_le_bytes();
        Some(vec![0x00, 0x01, 0x02, 0x00, lo, hi])
    }

    fn bragi_get_reply_b(val: u16) -> Option<Vec<u8>> {
        let [lo, hi] = val.to_le_bytes();
        Some(vec![0x00, 0x01, 0x09, 0x02, 0x00, lo, hi])
    }

    fn bragi_set_ack() -> Option<Vec<u8>> {
        Some(vec![0x00, 0x01, 0x01, 0x00, 0x00])
    }

    #[test]
    fn packet_builders_and_parsers_support_both_bragi_shapes() {
        let g0 = build_get_packet(0x09, PROP_BATTERY_LEVEL, false, 65);
        assert_eq!(&g0[..4], &[0x00, 0x09, 0x02, 0x0f]);

        let g1 = build_get_packet(0x09, PROP_BATTERY_LEVEL, true, 65);
        assert_eq!(&g1[..5], &[0x00, 0x02, 0x09, 0x02, 0x0f]);

        let s0 = build_set_packet(0x09, PROP_DPI_X, &1600u16.to_le_bytes(), false, 65);
        assert_eq!(&s0[..7], &[0x00, 0x09, 0x01, 0x21, 0x00, 0x40, 0x06]);

        assert_eq!(parse_get_u16(&bragi_get_reply_a(865).unwrap()), Some(865));
        assert_eq!(parse_get_u16(&bragi_get_reply_b(1600).unwrap()), Some(1600));
        assert!(parse_set_ack(&bragi_set_ack().unwrap()));
        assert!(!parse_set_ack(&[0x00, 0x01, 0x01, 0x05]));
    }

    #[test]
    fn model_matching_excludes_keyboards_and_headsets() {
        assert!(match_model(&mock_iface(0x1b7f)).is_some());
        assert!(match_model(&mock_iface(0x1bdc)).is_some());
        assert!(match_model(&mock_iface(0x1bf1)).is_some());
        assert!(match_model(&mock_iface(0x2b07)).is_none()); // K65 PLUS keyboard
        assert!(match_model(&mock_iface(0x0a40)).is_none()); // Virtuoso headset
    }

    #[test]
    fn dark_core_reads_battery_charging_dual_dpi_and_writes_xy_with_verify() {
        let iface = mock_iface(0x1b7f);
        let model = match_model(&iface).unwrap();
        let target = target_for(&iface, model);

        let mut ch = MockChannel::new(vec![
            bragi_get_reply_a(855),  // battery 85.5% -> 86%
            bragi_get_reply_a(1),    // charging = true
            bragi_get_reply_a(1600), // DPI X
            bragi_get_reply_a(1600), // DPI Y
            bragi_get_reply_a(4),    // 1000 Hz
        ]);
        let snap = read_snapshot(&mut ch, &target, model, 65, true).unwrap();
        let bat = snap.battery.unwrap();
        assert_eq!(bat.percent, Some(86));
        assert_eq!(bat.charging, Some(true));
        assert_eq!(snap.dpi.current, Some(1600));
        assert_eq!(snap.dpi.current_y, None);
        assert!(snap.dpi.writable);
        assert_eq!(snap.polling_rate.current, Some(1000));
        assert!(!snap.polling_rate.writable);

        let mut wch = MockChannel::new(vec![
            bragi_get_reply_a(855),  // probe battery
            bragi_get_reply_a(2),    // probe charge
            bragi_get_reply_a(1600), // read_dpi_state X
            bragi_get_reply_a(1600), // read_dpi_state Y
            bragi_set_ack(),         // SET X
            bragi_set_ack(),         // SET Y
            bragi_get_reply_a(2400), // readback verify
        ]);
        apply_dpi(&mut wch, model, 65, 2400).unwrap();
        assert_eq!(&wch.sent[4][..7], &[0x00, 0x09, 0x01, 0x21, 0x00, 0x60, 0x09]);
        assert_eq!(&wch.sent[5][..7], &[0x00, 0x09, 0x01, 0x22, 0x00, 0x60, 0x09]);
    }

    #[test]
    fn slipstream_auto_degrades_cleanly_when_non_mouse_paired() {
        let iface = mock_iface(0x1bdc);
        let model = match_model(&iface).unwrap();
        let target = target_for(&iface, model);

        let mut ch = MockChannel::new(vec![
            bragi_get_reply_a(700), // battery 70%
            bragi_get_reply_a(2),   // discharging
            None,                   // GET 0x21 fails
            None,                   // GET 0x20 fails
            None,                   // GET polling fails
        ]);
        let snap = read_snapshot(&mut ch, &target, model, 65, true).unwrap();
        assert_eq!(snap.battery.unwrap().percent, Some(70));
        assert!(!snap.dpi.writable);
        assert!(!snap.polling_rate.writable);

        // 即便旧界面状态或排队命令触发回报率写入，通用接收器在重新确认鼠标 DPI 能力失败时也必须拒绝发送 SET。
        let mut wch = MockChannel::new(vec![
            bragi_get_reply_a(700), // battery 70%
            bragi_get_reply_a(2),   // discharging
            None,                   // GET 0x21 fails
            None,                   // GET 0x20 fails
            bragi_set_ack(),        // 若误发 SET 会消耗此项，断言必须不被发送
        ]);
        assert!(apply_polling_rate(&mut wch, model, 65, 500).is_err());
        assert_eq!(wch.sent.len(), 4);
        assert!(wch.sent.iter().all(|pkt| pkt[2] != CMD_SET_PROP));
    }

    #[test]
    fn katar_pro_writes_polling_rate_to_both_mouse_and_dongle() {
        let iface = mock_iface(0x1b94);
        let model = match_model(&iface).unwrap();
        let mut ch = MockChannel::new(vec![
            bragi_get_reply_a(900),
            bragi_get_reply_a(2),
            bragi_set_ack(), // route 0x09
            bragi_set_ack(), // route 0x08
        ]);
        apply_polling_rate(&mut ch, model, 65, 500).unwrap();
        assert_eq!(&ch.sent[2][..5], &[0x00, 0x09, 0x01, 0x01, 0x00]);
        assert_eq!(ch.sent[2][5], 3);
        assert_eq!(&ch.sent[3][..5], &[0x00, 0x08, 0x01, 0x01, 0x00]);
        assert_eq!(ch.sent[3][5], 3);
    }

    #[test]
    fn dpi_write_fails_honestly_when_readback_mismatches() {
        let iface = mock_iface(0x1bf1); // M75 Wireless USB
        let model = match_model(&iface).unwrap();
        let mut ch = MockChannel::new(vec![
            bragi_get_reply_a(500),
            bragi_get_reply_a(1),
            bragi_get_reply_a(800),
            bragi_get_reply_a(800),
            bragi_set_ack(),
            bragi_set_ack(),
            bragi_get_reply_a(800), // device kept 800 instead of 3200
        ]);
        assert!(apply_dpi(&mut ch, model, 65, 3200).is_err());
    }
}
