//! 表驱动通用只读外设电量后端（`ReadonlyTable`）。
//!
//! 用于以声明式配置表承载公模与只读电量外设协议，新增同家族设备只需在 `TABLE` 追加表项并补充单测。
//! 部分只读协议帧与 VID/PID 映射参考自 GPL-3.0 项目 `s0ng1v/Octans`（Copyright s0ng1v, GPL-3.0-only），
//! 并按 X-Battery 规范以 Rust 独立实现严格帧头/校验和与只读门禁。
use super::*;
use crate::hid::HidDevice;
use std::time::{Duration, Instant};

pub struct ReadonlyTable;

const UNAVAILABLE: &str = "设备暂未响应，请唤醒或检查连接后重试";
const QUERY_TIMEOUT_MS: u32 = 450;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProtoKind {
    /// 海盗船 Bragi / Slipstream：`02 <route> 02 0F` → `01 [src] 02 00 <lo> <hi>`（0.1% 精度），
    /// Virtuoso 系列可选查 `0x10` 充电属性。
    CorsairBragi { route: u8, query_charging: bool },
    /// 海盗船 Void Elite：`C9 64` → `64 .. <lvl> B1 <state>`。
    CorsairVoidElite,
    /// 赛睿 Apex Pro TKL / Mini 无线键盘：先查链路 `00 BC`，在线后查 `00 D2`。
    SteelSeriesApexPro,
    /// Keychron 无线键盘：Feature `B3 06` → `B4 06 ... [20] = pct`。
    KeychronKeyboard,
    /// Keychron 1K Telink 无线鼠标：`51 06` → `06 .. [10] = pct, [11] = state`。
    KeychronTelink,
    /// Keychron 4K/8K / Darmoshark Nordic 无线鼠标：`41 00 81 01 ... cksum` → 电量 + 充电。
    NordicMouse { wireless: bool },
    /// 索尼 DualShock 4（USB/0BA0 报告 `0x01`；蓝牙只读 GetFeature 0x05/0x02 激活 78B `0x11`）。
    DualShock4 { dongle: bool },
    /// 任天堂 Switch Pro / Joy-Con（被动监听 `0x30` 输入报告）。
    SwitchPro,
    /// 北通鲲鹏 KP40D 2.4G：`02 15` → `02 15 <pct> .. <0x50|0x51>`。
    BeitongKp40,
    /// CompX 17 字节标准 Report `0x08`：`08 04` + 校验和 → 百分比 + 充电 + 电压。
    CompX17Output,
    /// VAXEE / ZYGEN 无线鼠标：Feature `0E A5 0B 01 01` → byte 5 × 5%。
    VaxeeFeature,
    /// 酷冷至尊 MM712 / MM731：`46 81` → `47 81 ... [10]=pct [11]=chg`。
    CoolerMasterMm,
    /// 雷蛇 BlackShark V2 Pro 2020：Feature `FF 0A 00 FD 04 12 F1 02 05` → GetFeature `0xFF`。
    RazerBsV2_2020,
    /// 雷蛇 PA 系列无线耳机（BlackShark V2 Pro 2023 / V3 / Barracuda Pro / X 2022）：`PA` 唤醒 + `0x21`/`0x2A`。
    RazerPaHeadset,
    /// 赛睿 Arctis 1 Wireless / 7X / 7P：`06 12` → `[2]==1` 离线 / `[3]=pct`。
    SteelSeriesArctis1,
    /// 赛睿 Arctis 7 / Pro 2019：`06 14` 链路检测（`0x12AD`）+ `06 18` → `[2]=pct`。
    SteelSeriesArctis7 { check_link: bool },
    /// 赛睿 Arctis 9：`00 20` → `AA 01 .. <0x64..0x9A> <chg>`。
    SteelSeriesArctis9,
    /// 赛睿 Arctis Pro Wireless：`41 AA` 在线检测 + `40 AA` → `0..=4` × 25%。
    SteelSeriesProWireless,
    /// 赛睿 Arctis Nova Pro Wireless：`06 B0` → `[6]/8` 估算电量与 `[15]` 充/离线态。
    SteelSeriesNovaPro,
    /// 赛睿 Arctis Nova Elite：`01 B0` → `[6]=pct`、`[14]==1` 离线、`[15]==2` 充电。
    SteelSeriesNovaElite,
    /// 赛睿 Arctis GameBuds / GameBuds X：`00 B0` → 取在线左右耳较低电量。
    SteelSeriesGameBuds,
    /// HyperX Pulsefire Haste 2 Wireless：`50 02` → `51 02 <pct> <state> .. <mv LE>`。
    HyperXHaste2,
    /// HyperX Cloud III S：`0C 02 03 01 00 06/48` → 电量与充电态。
    HyperXCloud3S,
    /// HyperX Cloud Flight：`21 FF 05` → 电压曲线估算电量与充电态。
    HyperXFlight,
    /// Sinowealth 65B 公模无线鼠标（Glorious / WLmouse / G-Wolves / LAMZU / ThundeRobot X7s）：Feature `00 83`。
    Sinowealth65B,
    /// CompX 17 字节 Feature 变体（Pulsar X2 / AJAZZ AJ199 / i-Rocks）；WE 双集合走独立后端。
    CompX17Feature,
    /// Sony PULSE 3D：被动监听 `0xB0`。
    SonyPulse3D,
    /// Logitech Astro A50 Gen 5：`02 0C 03 00 06 0C` → `[6]=pct [8]=chg`。
    LogiAstro,
    /// Audeze Maxwell：`05 5D 04 00 D6 0C` → `[6]=pct`。
    AudezeMaxwell,
    /// JBL Quantum 910：被动监听 `0x08`。
    JblQ910,
    /// Alienware Pro Wireless Keyboard：Feature `00 0E A1` → `0E A1 <pct> <chg==4>`。
    AlienwareKb,
    /// NZXT Lift Elite Wireless：`4E 02 81 00 B0` → `4E 02 97` 电量/电压/充电态。
    NzxtLiftElite,
    /// MSI VERSA 300 Elite / VERSA PRO Wireless：`0F 20` / `0D B0 ... 05`。
    MsiVersa { pro_mode: bool },
    /// Finalmouse UltralightX：链路 `36` + 电量 `38`/`5` + 充电 `37`。
    FinalmouseUlx,
    /// NVIDIA SHIELD Controller 2017：`04 07` + `04 3A` 精确电量与充电态。
    NvidiaShield,
    /// Amazon Luna Wireless Controller：被动监听 `0x04`。
    AmazonLuna,
    /// Valve Steam Controller 2025（Proteus / Nereid）：被动监听 `0x43`。
    Steam2025,
    /// SInput 开源协议手柄（ProGCC 等）：被动监听 `0x01`。
    SInput,
    /// Darmoshark M3 V2 8K：`B5 05` → `B6 05 .. [20]=chg|pct`。
    DarmosharkV2,
    /// 融源 F7 Feature 协议（WOB Rainy S1 / Valkyrie / Akko / MonsGeek）。
    RongYuanF7,
    /// 机械师 / 雷神 ITON 私有协议（L8 MAX / ML9 mini / ML903 NearLink / X7s Pro Max）。
    MachenikeIton { prefer_50: bool },
    /// INCOTT PixArt 093A Feature `09 89`（及 Input 0x09 兼容）。
    Incott09,
    /// 联想拯救者 Legion M6X S / SE / L：`0x10` GET_INFO → `0x10`/`0xC0`。
    LenovoM6x,
    /// 联想 Wireless VoIP 耳机：Feature `24 01` → `27 01`。
    LenovoVoip,
    /// 红龙 Redragon M690 PRO：Feature `05 80` 链路检测 + `05 90` 电量。
    RedragonM690,
    /// 华硕 ROG Pelta 无线耳机：`CC 12 07` 电量 + `CC 12 08` 充电态。
    RogPelta,
    /// Zebronics 无线鼠标：零写入 `GetFeature(0x06)` → `buf[5]` 电量。
    ZebronicsF6,
    /// Jabra Link 380 / 390：GNP `05 04 00 <seq> 46 12 02`。
    JabraGnp,
    /// EPOS H3PRO Hybrid：107 字节 CRC8-EPOS 帧。
    EposH3Pro { wired: bool },
    /// JBL Quantum 810 / 910：零写入 `GetFeature(0x68)` 在线 + `GetFeature(0x49)` 电量。
    JblFeature,
    /// 杰理方案 2.4G 无线耳机：JL_RCSP TLV + CRC16-CCITT-FALSE。
    JieliTlv,
    /// 华硕 ROG Avnera 耳机（TUF Gaming H3 Wireless / ROG Strix Go 2.4）：Feature `0xFF`。
    RogAvneraHs { pid: u16 },
    /// CHAOS M1 / M2 / M3 无线鼠标：`02 11 02/01` → `02 03 <pct>`。
    ChaosM2 { wired: bool },
    /// CROCIRIS X7 / X7S 系列鼠标：`AA 12` → `55 12` 电量/充电/在线态。
    CrocirisX7,
    /// Delux M618XSD / M900 Pro+ / M800 Ultra / M700 Pro+：`04 20 00 1A 06`。
    DeluxM618,
    /// Delux M800 Pro（USB）：Feature `0C 01 20 00 01` → `[18]=pct [19]=state`。
    DeluxM800,
    /// 联想拯救者 Legion M6X Pro（Feature 33B）与 M6X Pro 8K（64B Output）。
    LenovoM6xPro { is_8k: bool },
    /// Ninjutso Sora V3：Feature `06 12 00 00 01` → `[8]=pct`。
    NinjutsoV3,
    /// 小米无线鼠标 4 Pro（M002）：Feature `05 <prefix> 16`。
    XiaomiM002 { prefix: u8 },
    /// CHERRY MW5500：Feature `00 82`（9B）→ 65B Input `[9]&0x7F`。
    CherryMw5500,
    /// 惠普 HP Engineer 1（E1LV）：8B `B5 01` 链路检测 + `B5 05 00 60` 寄存器回包。
    HpEngineer1,
    /// RAWM 无线鼠标（SA-MH01 / ES21 等）：JSON 电量流协议。
    RawmJson { wired: bool },
}

#[derive(Clone, Copy)]
struct ProtoEntry {
    name: &'static str,
    vid: u16,
    pid: u16,
    /// `0` 表示忽略该字段匹配。
    usage_page: u16,
    /// `0` 表示忽略该字段匹配。
    usage: u16,
    /// 可选 Windows 接口编号过滤（如 `Some(3)` 匹配 `mi_03`）。
    mi: Option<u8>,
    family: DeviceFamily,
    proto: ProtoKind,
}

/// 精确匹配的只读外设协议表（按具体 VID/PID 登记，避免盲扫不兼容设备）。
const TABLE: &[ProtoEntry] = &[
    // ── 海盗船 Corsair 键盘与耳机（无线鼠标由 corsair_mouse 后端负责读写）──
    ProtoEntry {
        name: "Corsair K65 PLUS Wireless",
        vid: 0x1b1c,
        pid: 0x2b07,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::CorsairBragi { route: 0x09, query_charging: false },
    },
    ProtoEntry {
        name: "Corsair Void v2 Wireless",
        vid: 0x1b1c,
        pid: 0x2a08,
        usage_page: 0,
        usage: 0,
        mi: Some(4),
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x09, query_charging: false },
    },
    ProtoEntry {
        name: "Corsair Virtuoso Max",
        vid: 0x1b1c,
        pid: 0x2a02,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x09, query_charging: false },
    },
    ProtoEntry {
        name: "Corsair Virtuoso RGB SE",
        vid: 0x1b1c,
        pid: 0x0a40,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x09, query_charging: true },
    },
    ProtoEntry {
        name: "Corsair Virtuoso RGB SE",
        vid: 0x1b1c,
        pid: 0x0a3e,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x09, query_charging: true },
    },
    ProtoEntry {
        name: "Corsair Virtuoso RGB SE",
        vid: 0x1b1c,
        pid: 0x0a3d,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x08, query_charging: true },
    },
    ProtoEntry {
        name: "Corsair Virtuoso RGB XT",
        vid: 0x1b1c,
        pid: 0x0a64,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x09, query_charging: true },
    },
    ProtoEntry {
        name: "Corsair Virtuoso RGB XT",
        vid: 0x1b1c,
        pid: 0x0a62,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x08, query_charging: true },
    },
    ProtoEntry {
        name: "Corsair HS80 Max",
        vid: 0x1b1c,
        pid: 0x0a97,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x09, query_charging: false },
    },
    ProtoEntry {
        name: "Corsair HS80 RGB Wireless",
        vid: 0x1b1c,
        pid: 0x0a69,
        usage_page: 0xff42,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairBragi { route: 0x08, query_charging: false },
    },
    ProtoEntry {
        name: "Corsair Void Elite Wireless",
        vid: 0x1b1c,
        pid: 0x0a55,
        usage_page: 0xffc5,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::CorsairVoidElite,
    },
    // ── 赛睿 SteelSeries 键盘（无线鼠标由 steelseries_mouse 后端负责读写）──
    ProtoEntry {
        name: "SteelSeries Apex Pro TKL Wireless",
        vid: 0x1038,
        pid: 0x1644,
        usage_page: 0xffc0,
        usage: 0x0001,
        mi: Some(3),
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::SteelSeriesApexPro,
    },
    ProtoEntry {
        name: "SteelSeries Apex Pro Mini Wireless",
        vid: 0x1038,
        pid: 0x1624,
        usage_page: 0xffc0,
        usage: 0x0001,
        mi: Some(3),
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::SteelSeriesApexPro,
    },
    // ── Keychron 渴创无线键盘与鼠标 ──────────────────────────
    ProtoEntry {
        name: "Keychron Wireless Keyboard",
        vid: 0x3434,
        pid: 0xd028,
        usage_page: 0,
        usage: 0,
        mi: Some(4),
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::KeychronKeyboard,
    },
    ProtoEntry {
        name: "Keychron Wireless Keyboard",
        vid: 0x3434,
        pid: 0xd048,
        usage_page: 0,
        usage: 0,
        mi: Some(4),
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::KeychronKeyboard,
    },
    ProtoEntry {
        name: "Keychron Wireless Receiver",
        vid: 0x3434,
        pid: 0xd031,
        usage_page: 0,
        usage: 0,
        mi: Some(4),
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::KeychronKeyboard,
    },
    ProtoEntry {
        name: "Keychron Nape Pro",
        vid: 0x3434,
        pid: 0xd026,
        usage_page: 0xffc1,
        usage: 0x0001,
        mi: Some(1),
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::KeychronKeyboard,
    },
    ProtoEntry {
        name: "Keychron M3 4K",
        vid: 0x3434,
        pid: 0xd03c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Keychron M3 Mini 4K",
        vid: 0x3434,
        pid: 0xd037,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Keychron M3 Mini 4K",
        vid: 0x3434,
        pid: 0xd041,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Keychron M3 Mini 4K",
        vid: 0x3434,
        pid: 0xd045,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Keychron M6 4K",
        vid: 0x3434,
        pid: 0xd046,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Keychron Wireless Mouse 8K",
        vid: 0x3434,
        pid: 0xd049,
        usage_page: 0xffc1,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Keychron Wireless Mouse",
        vid: 0x3434,
        pid: 0xd030,
        usage_page: 0x008c,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::KeychronTelink,
    },
    // ── 主机与国产热门手柄（PS4 / Switch / 北通鲲鹏）─────────
    ProtoEntry {
        name: "Sony DualShock 4",
        vid: 0x054c,
        pid: 0x05c4,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::DualShock4 { dongle: false },
    },
    ProtoEntry {
        name: "Sony DualShock 4",
        vid: 0x054c,
        pid: 0x09cc,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::DualShock4 { dongle: false },
    },
    ProtoEntry {
        name: "Sony DualShock 4 Wireless Adapter",
        vid: 0x054c,
        pid: 0x0ba0,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::DualShock4 { dongle: true },
    },
    ProtoEntry {
        name: "Nintendo Switch Pro Controller",
        vid: 0x057e,
        pid: 0x2009,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SwitchPro,
    },
    ProtoEntry {
        name: "Nintendo Joy-Con (L)",
        vid: 0x057e,
        pid: 0x2006,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SwitchPro,
    },
    ProtoEntry {
        name: "Nintendo Joy-Con (R)",
        vid: 0x057e,
        pid: 0x2007,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SwitchPro,
    },
    ProtoEntry {
        name: "Beitong KP40D",
        vid: 0x20bc,
        pid: 0x515c,
        usage_page: 0x00ff,
        usage: 0x0003,
        mi: Some(1),
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::BeitongKp40,
    },
    // ── 公模只读无线鼠标（VAXEE / 酷冷至尊）─────────
    // 注：VID=0x3554 / 0x373B 的 FF02:0002 17 字节 CompX 鼠标（如 Scyrox、EWEADN 8K 等）
    // 均由专用 `CompX` 后端统一接管并保留真实产品名，此处不再重复录入以免同机双显。
    ProtoEntry {
        name: "VAXEE Wireless Mouse",
        vid: 0x3057,
        pid: 0x0001,
        usage_page: 0xff05,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::VaxeeFeature,
    },
    ProtoEntry {
        name: "VAXEE Wireless Mouse",
        vid: 0x3057,
        pid: 0x0002,
        usage_page: 0xff05,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::VaxeeFeature,
    },
    ProtoEntry {
        name: "VAXEE Wireless Mouse",
        vid: 0x3057,
        pid: 0x0003,
        usage_page: 0xff05,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::VaxeeFeature,
    },
    ProtoEntry {
        name: "VAXEE Wireless Mouse",
        vid: 0x3057,
        pid: 0x0004,
        usage_page: 0xff05,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::VaxeeFeature,
    },
    ProtoEntry {
        name: "Cooler Master MM712 / MM731",
        vid: 0x2516,
        pid: 0x01b7,
        usage_page: 0xff0a,
        usage: 0,
        mi: Some(3),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CoolerMasterMm,
    },
    ProtoEntry {
        name: "Cooler Master MM712",
        vid: 0x2516,
        pid: 0x0169,
        usage_page: 0xff0a,
        usage: 0,
        mi: Some(3),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CoolerMasterMm,
    },
    ProtoEntry {
        name: "Cooler Master MM731",
        vid: 0x2516,
        pid: 0x0167,
        usage_page: 0xff0a,
        usage: 0,
        mi: Some(3),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CoolerMasterMm,
    },
    // ── 雷蛇 Razer 无线耳机（与现有 Kraken V4 `056C` 零冲突）──
    ProtoEntry {
        name: "Razer BlackShark V2 Pro (2020)",
        vid: 0x1532,
        pid: 0x0528,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RazerBsV2_2020,
    },
    ProtoEntry {
        name: "Razer BlackShark V2 Pro (2023)",
        vid: 0x1532,
        pid: 0x0555,
        usage_page: 0xff00,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RazerPaHeadset,
    },
    ProtoEntry {
        name: "Razer BlackShark V2 Pro (2023)",
        vid: 0x1532,
        pid: 0x0556,
        usage_page: 0xff00,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RazerPaHeadset,
    },
    ProtoEntry {
        name: "Razer Barracuda Pro",
        vid: 0x1532,
        pid: 0x053a,
        usage_page: 0xff00,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RazerPaHeadset,
    },
    ProtoEntry {
        name: "Razer Barracuda X (2022)",
        vid: 0x1532,
        pid: 0x0536,
        usage_page: 0xff00,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RazerPaHeadset,
    },
    ProtoEntry {
        name: "Razer BlackShark Wireless",
        vid: 0x1532,
        pid: 0x0583,
        usage_page: 0xff00,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RazerPaHeadset,
    },
    ProtoEntry {
        name: "Razer BlackShark V3",
        vid: 0x1532,
        pid: 0x057a,
        usage_page: 0xff14,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RazerPaHeadset,
    },
    // ── 赛睿 SteelSeries 全系无线耳机扩展（与 Nova 5/7/Arctis 7+ 零冲突）──
    ProtoEntry {
        name: "SteelSeries Arctis 1 Wireless",
        vid: 0x1038,
        pid: 0x12b3,
        usage_page: 0xff43,
        usage: 0x0202,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis1,
    },
    ProtoEntry {
        name: "SteelSeries Arctis 1 Xbox",
        vid: 0x1038,
        pid: 0x12b6,
        usage_page: 0xff43,
        usage: 0x0202,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis1,
    },
    ProtoEntry {
        name: "SteelSeries Arctis 7X",
        vid: 0x1038,
        pid: 0x12d7,
        usage_page: 0xff43,
        usage: 0x0202,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis1,
    },
    ProtoEntry {
        name: "SteelSeries Arctis 7P",
        vid: 0x1038,
        pid: 0x12d5,
        usage_page: 0xff43,
        usage: 0x0202,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis1,
    },
    ProtoEntry {
        name: "SteelSeries Arctis 7 (2018)",
        vid: 0x1038,
        pid: 0x12ad,
        usage_page: 0xffff,
        usage: 0,
        mi: Some(5),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis7 { check_link: true },
    },
    ProtoEntry {
        name: "SteelSeries Arctis 7",
        vid: 0x1038,
        pid: 0x1260,
        usage_page: 0xffff,
        usage: 0,
        mi: Some(5),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis7 { check_link: false },
    },
    ProtoEntry {
        name: "SteelSeries Arctis Pro (2019)",
        vid: 0x1038,
        pid: 0x1252,
        usage_page: 0xffff,
        usage: 0,
        mi: Some(5),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis7 { check_link: false },
    },
    ProtoEntry {
        name: "SteelSeries Arctis 9",
        vid: 0x1038,
        pid: 0x12c2,
        usage_page: 0xffff,
        usage: 0,
        mi: Some(0),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesArctis9,
    },
    ProtoEntry {
        name: "SteelSeries Arctis Pro Wireless",
        vid: 0x1038,
        pid: 0x1290,
        usage_page: 0xffff,
        usage: 0,
        mi: Some(0),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesProWireless,
    },
    ProtoEntry {
        name: "SteelSeries Arctis Nova Pro",
        vid: 0x1038,
        pid: 0x12e0,
        usage_page: 0xffc0,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesNovaPro,
    },
    ProtoEntry {
        name: "SteelSeries Arctis Nova Pro",
        vid: 0x1038,
        pid: 0x12e5,
        usage_page: 0xffc0,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesNovaPro,
    },
    ProtoEntry {
        name: "SteelSeries Arctis Nova Elite",
        vid: 0x1038,
        pid: 0x2244,
        usage_page: 0xffc0,
        usage: 0,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesNovaElite,
    },
    ProtoEntry {
        name: "SteelSeries Arctis GameBuds",
        vid: 0x1038,
        pid: 0x230a,
        usage_page: 0xffc0,
        usage: 0x0001,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesGameBuds,
    },
    ProtoEntry {
        name: "SteelSeries Arctis GameBuds X",
        vid: 0x1038,
        pid: 0x2317,
        usage_page: 0xffc0,
        usage: 0x0001,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SteelSeriesGameBuds,
    },
    // ── HyperX 极度未知（鼠标与新增耳机，与现有 hyperx.rs 零冲突）──
    ProtoEntry {
        name: "HyperX Pulsefire Haste 2 Wireless",
        vid: 0x03f0,
        pid: 0x0d97,
        usage_page: 0xff00,
        usage: 0,
        mi: Some(2),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::HyperXHaste2,
    },
    ProtoEntry {
        name: "HyperX Pulsefire Haste 2 Wireless",
        vid: 0x03f0,
        pid: 0x0f98,
        usage_page: 0xff00,
        usage: 0,
        mi: Some(2),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::HyperXHaste2,
    },
    ProtoEntry {
        name: "HyperX Cloud III S Wireless",
        vid: 0x03f0,
        pid: 0x02cc,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::HyperXCloud3S,
    },
    ProtoEntry {
        name: "HyperX Cloud III S Wireless",
        vid: 0x03f0,
        pid: 0x06be,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::HyperXCloud3S,
    },
    ProtoEntry {
        name: "HyperX Cloud Flight",
        vid: 0x0951,
        pid: 0x16c4,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::HyperXFlight,
    },
    ProtoEntry {
        name: "HyperX Cloud Flight",
        vid: 0x0951,
        pid: 0x1723,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::HyperXFlight,
    },
    // ── Sinowealth 65B 公模无线鼠标（Glorious / WLmouse / G-Wolves / LAMZU / ThundeRobot）──
    ProtoEntry {
        name: "Glorious Model O Wireless",
        vid: 0x258a,
        pid: 0x2022,
        usage_page: 0xffa0,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    ProtoEntry {
        name: "WLmouse Beast X",
        vid: 0x36a7,
        pid: 0,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    ProtoEntry {
        name: "G-Wolves 8K Wireless Mouse",
        vid: 0x33e4,
        pid: 0,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    ProtoEntry {
        name: "LAMZU Maya X",
        vid: 0x373e,
        pid: 0,
        usage_page: 0xffff,
        usage: 0,
        mi: Some(2),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    ProtoEntry {
        name: "LAMZU Inca",
        vid: 0x37b0,
        pid: 0,
        usage_page: 0xffff,
        usage: 0,
        mi: Some(2),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    ProtoEntry {
        name: "ThundeRobot X7s Pro",
        vid: 0x3973,
        pid: 0x0210,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    ProtoEntry {
        name: "ThundeRobot X7s Ultra",
        vid: 0x3973,
        pid: 0x0214,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    ProtoEntry {
        name: "ThundeRobot X7s Ultra",
        vid: 0x3973,
        pid: 0x0215,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Sinowealth65B,
    },
    // ── CompX 公模扩展（Hitscan / Endgame Gear / Pulsar / AJAZZ / i-Rocks / VXE / HECATE）──
    ProtoEntry {
        name: "Hitscan Hyperlight",
        vid: 0x3770,
        pid: 0,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Output,
    },
    ProtoEntry {
        name: "VXE R1 Wireless",
        vid: 0x3537,
        pid: 0x2106,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Output,
    },
    ProtoEntry {
        name: "HECATE G5M Pro / Ultra",
        vid: 0x35bb,
        pid: 0xd013,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Output,
    },
    ProtoEntry {
        name: "HECATE G5M Ultra",
        vid: 0x35bb,
        pid: 0xd017,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Output,
    },
    ProtoEntry {
        name: "HECATE G2M Pro",
        vid: 0x35bb,
        pid: 0xd011,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Output,
    },
    ProtoEntry {
        name: "Pulsar X2 / AJAZZ AJ199",
        vid: 0x25a7,
        pid: 0xfa7c,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Feature,
    },
    ProtoEntry {
        name: "Pulsar X2 / AJAZZ AJ199",
        vid: 0x25a7,
        pid: 0xfa7b,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Feature,
    },
    ProtoEntry {
        name: "i-Rocks M31R",
        vid: 0x14a5,
        pid: 0,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CompX17Feature,
    },
    // ── 国际大牌独立只读外设（Sony / Astro / Audeze / JBL / Alienware / NZXT / MSI / Finalmouse）──
    ProtoEntry {
        name: "Sony PULSE 3D",
        vid: 0x054c,
        pid: 0x0d5e,
        usage_page: 0xff01,
        usage: 0x0020,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::SonyPulse3D,
    },
    ProtoEntry {
        name: "Logitech Astro A50 Gen 5",
        vid: 0x046d,
        pid: 0x0b1c,
        usage_page: 0xff32,
        usage: 0x0074,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::LogiAstro,
    },
    ProtoEntry {
        name: "Audeze Maxwell",
        vid: 0x3329,
        pid: 0x4b19,
        usage_page: 0xff13,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::AudezeMaxwell,
    },
    ProtoEntry {
        name: "Audeze Maxwell",
        vid: 0x3329,
        pid: 0x4b1a,
        usage_page: 0xff13,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::AudezeMaxwell,
    },
    ProtoEntry {
        name: "JBL Quantum 910",
        vid: 0x0ecb,
        pid: 0x2088,
        usage_page: 0xff13,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JblQ910,
    },
    ProtoEntry {
        name: "Alienware Pro Wireless Keyboard",
        vid: 0x413c,
        pid: 0x211d,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::AlienwareKb,
    },
    ProtoEntry {
        name: "NZXT Lift Elite Wireless",
        vid: 0x1e71,
        pid: 0x2101,
        usage_page: 0xffca,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NzxtLiftElite,
    },
    ProtoEntry {
        name: "MSI VERSA 300 Elite Wireless",
        vid: 0x0db0,
        pid: 0x9e22,
        usage_page: 0xff0d,
        usage: 0x00b0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MsiVersa { pro_mode: false },
    },
    ProtoEntry {
        name: "MSI VERSA PRO Wireless",
        vid: 0x0db0,
        pid: 0x1fc6,
        usage_page: 0x00ff,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MsiVersa { pro_mode: true },
    },
    ProtoEntry {
        name: "Finalmouse UltralightX",
        vid: 0x361d,
        pid: 0x0100,
        usage_page: 0xff00,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::FinalmouseUlx,
    },
    // ── 主机与开源手柄补全（SHIELD / Luna / Steam 2025 / SInput）──
    ProtoEntry {
        name: "NVIDIA SHIELD Controller",
        vid: 0x0955,
        pid: 0x7214,
        usage_page: 0,
        usage: 0,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::NvidiaShield,
    },
    ProtoEntry {
        name: "Amazon Luna Controller",
        vid: 0x0171,
        pid: 0x0419,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::AmazonLuna,
    },
    ProtoEntry {
        name: "Steam Controller (Proteus)",
        vid: 0x28de,
        pid: 0x1304,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::Steam2025,
    },
    ProtoEntry {
        name: "Steam Controller (Nereid)",
        vid: 0x28de,
        pid: 0x1305,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::Steam2025,
    },
    ProtoEntry {
        name: "SInput Controller",
        vid: 0x2e8a,
        pid: 0x10c6,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SInput,
    },
    ProtoEntry {
        name: "SInput Controller",
        vid: 0x2e8a,
        pid: 0x10df,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SInput,
    },
    ProtoEntry {
        name: "SInput Controller",
        vid: 0x2e8a,
        pid: 0x10dd,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SInput,
    },
    ProtoEntry {
        name: "SInput Controller",
        vid: 0x2e8a,
        pid: 0x10e0,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SInput,
    },
    ProtoEntry {
        name: "SInput Controller",
        vid: 0x2e8a,
        pid: 0x10e5,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SInput,
    },
    ProtoEntry {
        name: "SInput Controller",
        vid: 0x38d2,
        pid: 0x1014,
        usage_page: 0x0001,
        usage: 0x0005,
        mi: None,
        family: DeviceFamily::Gamepad,
        proto: ProtoKind::SInput,
    },
    // ── CHAOS M1 / M2 / M3（精确 PID，须置于 1915 通配之前）──
    ProtoEntry {
        name: "CHAOS M1",
        vid: 0x1915,
        pid: 0x520c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    ProtoEntry {
        name: "CHAOS M1",
        vid: 0x1915,
        pid: 0x520b,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: true },
    },
    ProtoEntry {
        name: "CHAOS M1",
        vid: 0x1915,
        pid: 0x521c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    ProtoEntry {
        name: "CHAOS M1 PRO",
        vid: 0x1915,
        pid: 0x530c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    ProtoEntry {
        name: "CHAOS M1 PRO",
        vid: 0x1915,
        pid: 0x530b,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: true },
    },
    ProtoEntry {
        name: "CHAOS M1 PRO",
        vid: 0x1915,
        pid: 0x531c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    ProtoEntry {
        name: "CHAOS M2 PRO",
        vid: 0x1915,
        pid: 0x540c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    ProtoEntry {
        name: "CHAOS M2 PRO",
        vid: 0x1915,
        pid: 0x540b,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: true },
    },
    ProtoEntry {
        name: "CHAOS M2 PRO",
        vid: 0x1915,
        pid: 0x541c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    ProtoEntry {
        name: "CHAOS M3 PRO",
        vid: 0x1915,
        pid: 0x550c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    ProtoEntry {
        name: "CHAOS M3 PRO",
        vid: 0x1915,
        pid: 0x550b,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: true },
    },
    ProtoEntry {
        name: "CHAOS M3 PRO",
        vid: 0x1915,
        pid: 0x551c,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ChaosM2 { wired: false },
    },
    // ── 达摩鲨 Darmoshark & Waizowl 无线鼠标 ─────────────────
    ProtoEntry {
        name: "Waizowl OGM 8K",
        vid: 0x1915,
        pid: 0x0728,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Darmoshark Wireless Mouse",
        vid: 0x1915,
        pid: 0,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Darmoshark Wireless Mouse",
        vid: 0x362d,
        pid: 0,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Darmoshark Wireless Mouse",
        vid: 0x0bda,
        pid: 0,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NordicMouse { wireless: true },
    },
    ProtoEntry {
        name: "Darmoshark M3 / M3S / N3",
        vid: 0x248a,
        pid: 0,
        usage_page: 0x008c,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::KeychronTelink,
    },
    ProtoEntry {
        name: "Darmoshark M3 V2 (8K)",
        vid: 0x0bda,
        pid: 0xffe0,
        usage_page: 0xffc1,
        usage: 0x0001,
        mi: Some(4),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DarmosharkV2,
    },
    // ── 融源 F7 协议（WOB / Valkyrie / Akko·MonsGeek，与 gearhub/veekos/vgn_ry 零冲突）──
    ProtoEntry {
        name: "WOB Rainy S1",
        vid: 0x3151,
        pid: 0x5043,
        usage_page: 0xffff,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RongYuanF7,
    },
    ProtoEntry {
        name: "Valkyrie VK M3 Basic",
        vid: 0x374a,
        pid: 0x0331,
        usage_page: 0xffff,
        usage: 0x0002,
        mi: Some(2),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RongYuanF7,
    },
    ProtoEntry {
        name: "Valkyrie Wireless",
        vid: 0x374a,
        pid: 0,
        usage_page: 0xffff,
        usage: 0x0002,
        mi: Some(2),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RongYuanF7,
    },
    ProtoEntry {
        name: "Akko / MonsGeek Wireless",
        vid: 0x38ee,
        pid: 0,
        usage_page: 0xffff,
        usage: 0x0002,
        mi: Some(2),
        family: DeviceFamily::Keyboard,
        proto: ProtoKind::RongYuanF7,
    },
    // ── 机械师 Machenike & 雷神 ThundeRobot ITON（精确 PID，与 369B:0234 零冲突）──
    ProtoEntry {
        name: "Machenike L8 MAX",
        vid: 0x369b,
        pid: 0x0123,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MachenikeIton { prefer_50: false },
    },
    ProtoEntry {
        name: "ThundeRobot ML9 mini",
        vid: 0x369b,
        pid: 0x00f3,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MachenikeIton { prefer_50: false },
    },
    ProtoEntry {
        name: "ThundeRobot ML9 mini",
        vid: 0x369b,
        pid: 0x0114,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MachenikeIton { prefer_50: false },
    },
    ProtoEntry {
        name: "ThundeRobot ML903 NearLink",
        vid: 0x369b,
        pid: 0x0024,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MachenikeIton { prefer_50: true },
    },
    ProtoEntry {
        name: "ThundeRobot ML903 NearLink",
        vid: 0x369b,
        pid: 0x0023,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MachenikeIton { prefer_50: true },
    },
    ProtoEntry {
        name: "ThundeRobot X7s Pro Max",
        vid: 0x3973,
        pid: 0x0212,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MachenikeIton { prefer_50: false },
    },
    ProtoEntry {
        name: "ThundeRobot X7s Pro Max",
        vid: 0x3973,
        pid: 0x0213,
        usage_page: 0xffa0,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::MachenikeIton { prefer_50: false },
    },
    // ── INCOTT / 联想拯救者 / 红龙 / ROG Pelta / Zebronics ───
    ProtoEntry {
        name: "INCOTT Wireless Mouse",
        vid: 0x093a,
        pid: 0x522c,
        usage_page: 0xff05,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Incott09,
    },
    ProtoEntry {
        name: "INCOTT Wireless Mouse",
        vid: 0x093a,
        pid: 0x622c,
        usage_page: 0xff05,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::Incott09,
    },
    ProtoEntry {
        name: "Lenovo Legion M6X S",
        vid: 0x17ef,
        pid: 0x61de,
        usage_page: 0x0001,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6x,
    },
    ProtoEntry {
        name: "Lenovo Legion M6X S",
        vid: 0x17ef,
        pid: 0x61dd,
        usage_page: 0x0001,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6x,
    },
    ProtoEntry {
        name: "Lenovo Legion M6X SE",
        vid: 0x17ef,
        pid: 0x61db,
        usage_page: 0x0001,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6x,
    },
    ProtoEntry {
        name: "Lenovo Legion M6X SE",
        vid: 0x17ef,
        pid: 0x61da,
        usage_page: 0x0001,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6x,
    },
    ProtoEntry {
        name: "Lenovo Legion M6X L",
        vid: 0x17ef,
        pid: 0x62de,
        usage_page: 0x0001,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6x,
    },
    ProtoEntry {
        name: "Lenovo Legion M6X L",
        vid: 0x17ef,
        pid: 0x62dd,
        usage_page: 0x0001,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6x,
    },
    ProtoEntry {
        name: "Lenovo Wireless VoIP Headset",
        vid: 0x17ef,
        pid: 0xa07d,
        usage_page: 0,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::LenovoVoip,
    },
    ProtoEntry {
        name: "Redragon M690 PRO",
        vid: 0x258a,
        pid: 0x002f,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: Some(1),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RedragonM690,
    },
    ProtoEntry {
        name: "ASUS ROG Pelta",
        vid: 0x0b05,
        pid: 0x1b84,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::RogPelta,
    },
    ProtoEntry {
        name: "Zebronics Wireless Mouse",
        vid: 0x3554,
        pid: 0xfc0a,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::ZebronicsF6,
    },
    // ── 专业音频品牌（Jabra / EPOS / JBL Feature / 杰理方案耳机）──
    ProtoEntry {
        name: "Jabra Link 380",
        vid: 0x0b0e,
        pid: 0x24c7,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JabraGnp,
    },
    ProtoEntry {
        name: "Jabra Link 380",
        vid: 0x0b0e,
        pid: 0x24c8,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JabraGnp,
    },
    ProtoEntry {
        name: "Jabra Link 380",
        vid: 0x0b0e,
        pid: 0x24c9,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JabraGnp,
    },
    ProtoEntry {
        name: "Jabra Link 380",
        vid: 0x0b0e,
        pid: 0x24ca,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JabraGnp,
    },
    ProtoEntry {
        name: "Jabra Link 380",
        vid: 0x0b0e,
        pid: 0x24e9,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JabraGnp,
    },
    ProtoEntry {
        name: "Jabra Link 390",
        vid: 0x0b0e,
        pid: 0x2e57,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JabraGnp,
    },
    ProtoEntry {
        name: "EPOS H3PRO Hybrid",
        vid: 0x1395,
        pid: 0x0303,
        usage_page: 0xffff,
        usage: 0x0001,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::EposH3Pro { wired: false },
    },
    ProtoEntry {
        name: "EPOS H3PRO Hybrid",
        vid: 0x1395,
        pid: 0x0101,
        usage_page: 0xffff,
        usage: 0x0001,
        mi: Some(3),
        family: DeviceFamily::Headset,
        proto: ProtoKind::EposH3Pro { wired: true },
    },
    ProtoEntry {
        name: "JBL Quantum 810",
        vid: 0x0ecb,
        pid: 0x2069,
        usage_page: 0xff13,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JblFeature,
    },
    ProtoEntry {
        name: "Jieli Wireless Headset",
        vid: 0x3654,
        pid: 0,
        usage_page: 0xff02,
        usage: 0x0002,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::JieliTlv,
    },
    // ── 第五批长尾：ROG Avnera / CROCIRIS / Delux / 联想 Pro / Ninjutso / 小米 / CHERRY / HP / RAWM ──
    ProtoEntry {
        name: "ASUS TUF Gaming H3 Wireless",
        vid: 0x0b05,
        pid: 0x1963,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RogAvneraHs { pid: 0x1963 },
    },
    ProtoEntry {
        name: "ASUS ROG Strix Go 2.4",
        vid: 0x0b05,
        pid: 0x18d6,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RogAvneraHs { pid: 0x18d6 },
    },
    ProtoEntry {
        name: "ASUS ROG Strix Go 2.4",
        vid: 0x0b05,
        pid: 0x18d7,
        usage_page: 0xffff,
        usage: 0,
        mi: None,
        family: DeviceFamily::Headset,
        proto: ProtoKind::RogAvneraHs { pid: 0x18d7 },
    },
    ProtoEntry {
        name: "CROCIRIS X7",
        vid: 0x36f9,
        pid: 0xaa20,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CrocirisX7,
    },
    ProtoEntry {
        name: "CROCIRIS X7S",
        vid: 0x36f9,
        pid: 0xaa22,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CrocirisX7,
    },
    ProtoEntry {
        name: "CROCIRIS Wireless Mouse",
        vid: 0x36f9,
        pid: 0,
        usage_page: 0xff0a,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CrocirisX7,
    },
    ProtoEntry {
        name: "Delux M618XSD",
        vid: 0x320f,
        pid: 0x221d,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM618,
    },
    ProtoEntry {
        name: "Delux M900 Pro+",
        vid: 0x320f,
        pid: 0x2260,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM618,
    },
    ProtoEntry {
        name: "Delux M900 Pro+",
        vid: 0x320f,
        pid: 0x226d,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM618,
    },
    ProtoEntry {
        name: "Delux M800 / M600 Ultra",
        vid: 0x320f,
        pid: 0x225b,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM618,
    },
    ProtoEntry {
        name: "Delux M800 / M600 Ultra",
        vid: 0x320f,
        pid: 0x225a,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM618,
    },
    ProtoEntry {
        name: "Delux M700 Pro+",
        vid: 0x320f,
        pid: 0x2271,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM618,
    },
    ProtoEntry {
        name: "Delux M800 Ultra",
        vid: 0x320f,
        pid: 0x2289,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM618,
    },
    ProtoEntry {
        name: "Delux M800 Pro",
        vid: 0x248a,
        pid: 0x5b2e,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::DeluxM800,
    },
    ProtoEntry {
        name: "Lenovo Legion M6X Pro",
        vid: 0x17ef,
        pid: 0x61b8,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6xPro { is_8k: false },
    },
    ProtoEntry {
        name: "Lenovo Legion M6X Pro 8K",
        vid: 0x17ef,
        pid: 0x61e0,
        usage_page: 0xff1c,
        usage: 0x0092,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::LenovoM6xPro { is_8k: true },
    },
    ProtoEntry {
        name: "Ninjutso Sora V3",
        vid: 0x093a,
        pid: 0xeb02,
        usage_page: 0xff01,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NinjutsoV3,
    },
    ProtoEntry {
        name: "Ninjutso Sora V3",
        vid: 0x093a,
        pid: 0xe010,
        usage_page: 0xff01,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::NinjutsoV3,
    },
    ProtoEntry {
        name: "Xiaomi Wireless Mouse 4 Pro",
        vid: 0x2717,
        pid: 0x5110,
        usage_page: 0xffef,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::XiaomiM002 { prefix: 0 },
    },
    ProtoEntry {
        name: "Xiaomi Wireless Mouse 4 Pro",
        vid: 0x2717,
        pid: 0x5111,
        usage_page: 0xffef,
        usage: 0,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::XiaomiM002 { prefix: 1 },
    },
    ProtoEntry {
        name: "CHERRY MW5500",
        vid: 0x046a,
        pid: 0x0133,
        usage_page: 0xff10,
        usage: 0x0001,
        mi: Some(2),
        family: DeviceFamily::Mouse,
        proto: ProtoKind::CherryMw5500,
    },
    ProtoEntry {
        name: "HP Engineer 1 Mouse",
        vid: 0x276d,
        pid: 0x3507,
        usage_page: 0xffb5,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::HpEngineer1,
    },
    ProtoEntry {
        name: "RAWM SA-MH01",
        vid: 0x1915,
        pid: 0x232a,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM SA-MH01",
        vid: 0x1915,
        pid: 0x232c,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: true },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x232b,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2328,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2335,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2336,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x233b,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x233c,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2346,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2347,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x234b,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: false },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2348,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: true },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2349,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: true },
    },
    ProtoEntry {
        name: "RAWM Wireless Mouse",
        vid: 0x1915,
        pid: 0x2352,
        usage_page: 0xff00,
        usage: 0x0001,
        mi: None,
        family: DeviceFamily::Mouse,
        proto: ProtoKind::RawmJson { wired: true },
    },
];

fn path_has_mi(path: &str, expected: u8) -> bool {
    let lower = path.to_ascii_lowercase();
    let needle = format!("mi_{expected:02x}");
    lower
        .split('#')
        .nth(1)
        .is_some_and(|hw| hw.split('&').any(|part| part == needle))
}

fn capacities_match(proto: ProtoKind, i: &HidInterface) -> bool {
    match proto {
        ProtoKind::CorsairBragi { .. } => i.output_len >= 64 && i.input_len >= 5,
        ProtoKind::CorsairVoidElite => i.output_len >= 2 && i.input_len >= 5,
        ProtoKind::SteelSeriesApexPro => i.output_len >= 64 && i.input_len >= 3,
        ProtoKind::KeychronKeyboard => i.feature_len >= 64,
        ProtoKind::KeychronTelink => i.output_len >= 21 && i.input_len >= 11,
        ProtoKind::NordicMouse { .. } => i.output_len >= 64 && i.input_len >= 12,
        ProtoKind::DualShock4 { .. } => i.input_len == 64 || i.input_len >= 78,
        ProtoKind::SwitchPro => i.input_len >= 49,
        ProtoKind::BeitongKp40 => i.output_len >= 64 && i.input_len >= 5,
        ProtoKind::CompX17Output => {
            i.output_len == 17
                && i.input_len == 17
                && !(matches!(i.vendor_id, 0x3554 | 0x373b)
                    && i.usage_page == 0xff02
                    && i.usage == 0x0002)
        }
        ProtoKind::VaxeeFeature => i.feature_len >= 64,
        ProtoKind::CoolerMasterMm => i.output_len >= 4 && i.input_len >= 12,
        ProtoKind::RazerBsV2_2020 => i.feature_len >= 64,
        ProtoKind::RazerPaHeadset => i.output_len >= 64 && i.input_len >= 16,
        ProtoKind::SteelSeriesArctis1 | ProtoKind::SteelSeriesArctis7 { .. } | ProtoKind::SteelSeriesArctis9 => {
            i.output_len >= 8 && i.input_len >= 4
        }
        ProtoKind::SteelSeriesProWireless => i.output_len >= 31 && i.input_len >= 1,
        ProtoKind::SteelSeriesNovaPro | ProtoKind::SteelSeriesNovaElite => i.output_len >= 64 && i.input_len >= 16,
        ProtoKind::SteelSeriesGameBuds => i.output_len >= 64 && i.input_len >= 7,
        ProtoKind::HyperXHaste2 => i.output_len >= 52 && i.input_len >= 8,
        ProtoKind::HyperXCloud3S => i.output_len >= 64 && i.input_len >= 7,
        ProtoKind::HyperXFlight => i.output_len >= 20 && i.input_len >= 15,
        ProtoKind::Sinowealth65B => i.feature_len >= 64,
        ProtoKind::CompX17Feature => i.feature_len >= 17,
        ProtoKind::SonyPulse3D => i.input_len >= 5,
        ProtoKind::LogiAstro => i.output_len >= 64 && i.input_len >= 9,
        ProtoKind::AudezeMaxwell => i.output_len >= 64 && i.input_len >= 7,
        ProtoKind::JblQ910 => i.input_len >= 2,
        ProtoKind::AlienwareKb => i.feature_len >= 65,
        ProtoKind::NzxtLiftElite => i.output_len >= 64 && i.input_len >= 23,
        ProtoKind::MsiVersa { .. } => i.output_len >= 64 && i.input_len >= 10,
        ProtoKind::FinalmouseUlx => i.output_len >= 64 && i.input_len >= 6,
        ProtoKind::NvidiaShield => i.output_len >= 33 && i.input_len >= 33,
        ProtoKind::AmazonLuna => i.input_len >= 2,
        ProtoKind::Steam2025 | ProtoKind::SInput => i.input_len >= 3,
        ProtoKind::DarmosharkV2 => i.output_len == 64 && i.input_len == 64,
        ProtoKind::RongYuanF7 => i.feature_len >= 64,
        ProtoKind::MachenikeIton { .. } => i.output_len >= 3 && i.input_len >= 3,
        ProtoKind::Incott09 => i.feature_len >= 9,
        ProtoKind::LenovoM6x => {
            i.usage == 0 && matches!(i.output_len, 32 | 33) && matches!(i.input_len, 32 | 33)
        }
        ProtoKind::LenovoVoip => i.feature_len >= 61 && i.input_len >= 8,
        ProtoKind::RedragonM690 => i.feature_len >= 8,
        ProtoKind::RogPelta => i.output_len == 64 && i.input_len == 64,
        ProtoKind::ZebronicsF6 => i.feature_len >= 6,
        ProtoKind::JabraGnp => i.output_len >= 64 && i.input_len >= 9,
        ProtoKind::EposH3Pro { .. } => i.output_len >= 107 && i.input_len >= 19,
        ProtoKind::JblFeature => i.feature_len >= 2,
        ProtoKind::JieliTlv => i.output_len >= 64 && i.input_len >= 14,
        ProtoKind::RogAvneraHs { .. } => i.feature_len >= 64,
        ProtoKind::ChaosM2 { .. } => i.output_len >= 33 && i.input_len >= 3,
        ProtoKind::CrocirisX7 => i.output_len >= 64 && i.input_len >= 9,
        ProtoKind::DeluxM618 => i.output_len >= 64 && i.input_len >= 10,
        ProtoKind::DeluxM800 => i.feature_len >= 33,
        ProtoKind::LenovoM6xPro { is_8k: false } => i.feature_len == 33,
        ProtoKind::LenovoM6xPro { is_8k: true } => i.output_len == 64 && i.input_len == 64,
        ProtoKind::NinjutsoV3 => i.feature_len >= 16,
        ProtoKind::XiaomiM002 { .. } => i.feature_len >= 6,
        ProtoKind::CherryMw5500 => i.input_len == 65 && i.output_len == 65 && i.feature_len == 9,
        ProtoKind::HpEngineer1 => i.input_len == 8 && i.output_len == 8 && i.feature_len == 0,
        ProtoKind::RawmJson { .. } => i.output_len >= 64 && i.input_len >= 64,
    }
}

fn match_entry(i: &HidInterface) -> Option<&'static ProtoEntry> {
    TABLE.iter().find(|entry| {
        i.vendor_id == entry.vid
            && (entry.pid == 0 || i.product_id == entry.pid)
            && match entry.usage_page {
                0 => true,
                0xffff => i.usage_page >= 0xff00,
                up => i.usage_page == up,
            }
            && (entry.usage == 0 || i.usage == entry.usage)
            && entry.mi.is_none_or(|mi| path_has_mi(&i.path, mi))
            && capacities_match(entry.proto, i)
    })
}

fn target(i: &HidInterface, entry: &ProtoEntry) -> Target {
    let mut t = Target::new(BackendId::ReadonlyTable, i, 0);
    let product = i.product.trim();
    t.name = if product.is_empty()
        || product.eq_ignore_ascii_case("Wireless Receiver")
        || product.eq_ignore_ascii_case("2.4G Wireless Receiver")
    {
        entry.name.into()
    } else {
        product.into()
    };
    t.family = entry.family;
    t
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Parsed {
    Battery(Battery),
    Offline,
}

fn exact_battery(percent: u8, charging: Option<bool>, voltage_mv: Option<u16>) -> Parsed {
    Parsed::Battery(Battery {
        percent: Some(percent),
        estimated_percent: None,
        charging,
        voltage_mv,
        approximate: false,
        level: None,
    })
}

fn estimated_battery(percent: u8, charging: Option<bool>) -> Parsed {
    let level = match percent {
        0..=9 => BatteryLevel::Critical,
        10..=20 => BatteryLevel::Low,
        21..=50 => BatteryLevel::Medium,
        51..=99 => BatteryLevel::Good,
        _ => BatteryLevel::Full,
    };
    Parsed::Battery(Battery {
        percent: None,
        estimated_percent: Some(percent),
        charging,
        voltage_mv: None,
        approximate: true,
        level: Some(level),
    })
}

// ── 各协议家族纯解析函数（全部有独立单测覆盖）────────────────

fn build_corsair_bragi(route: u8, prop: u8, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len.clamp(64, 65)];
    let off = usize::from(buf.len() >= 65);
    buf[off] = 0x02;
    buf[off + 1] = route;
    buf[off + 2] = 0x02;
    buf[off + 3] = prop;
    buf
}

fn parse_corsair_bragi_raw(buf: &[u8]) -> Option<u16> {
    let d = if buf.len() >= 6 && buf[0] == 0x00 && buf[1] == 0x01 {
        &buf[1..]
    } else {
        buf
    };
    if d.len() < 5 || d[0] != 0x01 {
        return None;
    }
    if d[1] == 0x02 && d[2] == 0x00 {
        return Some(u16::from_le_bytes([d[3], d[4]]));
    }
    if d.len() >= 6 && d[2] == 0x02 && d[3] == 0x00 {
        return Some(u16::from_le_bytes([d[4], d[5]]));
    }
    None
}

fn parse_corsair_void_elite(buf: &[u8]) -> Option<Parsed> {
    let d = if buf.len() >= 6 && buf[0] == 0x00 && buf[1] == 0x64 {
        &buf[1..]
    } else {
        buf
    };
    if d.len() < 5 || d[0] != 0x64 || d[3] != 0xb1 {
        return None;
    }
    if d[4] == 0 {
        return Some(Parsed::Offline);
    }
    let level = d[2] & 0x7f;
    if level > 100 {
        return None;
    }
    Some(exact_battery(level, Some(d[4] == 4 || d[4] == 5), None))
}

fn parse_steelseries_aerox(buf: &[u8]) -> Option<Parsed> {
    let d = if buf.len() >= 3 && buf[0] == 0x00 && buf[1] == 0xd2 {
        &buf[1..]
    } else {
        buf
    };
    if d.len() < 2 || d[0] != 0xd2 {
        return None;
    }
    let raw = d[1];
    let charging = (raw & 0x80) != 0;
    let v = raw & 0x7f;
    if (1..=21).contains(&v) {
        Some(estimated_battery((v - 1) * 5, Some(charging)))
    } else if v <= 100 {
        Some(exact_battery(v, Some(charging), None))
    } else {
        None
    }
}

fn parse_keychron_keyboard(buf: &[u8]) -> Option<Parsed> {
    if buf.len() >= 21 && buf[0] == 0xb4 && buf[1] == 0x06 && buf[20] <= 100 {
        Some(exact_battery(buf[20], None, None))
    } else {
        None
    }
}

fn parse_keychron_telink(buf: &[u8]) -> Option<Parsed> {
    let body = if buf.len() >= 12 && buf[0] == 0x51 && buf[1] == 0x06 {
        &buf[1..]
    } else {
        buf
    };
    if body.len() < 11 || body[0] != 0x06 {
        return None;
    }
    if body[1] != 0x01 && !(body[3] == 0x34 && body[4] == 0x34) {
        return None;
    }
    let pct = body[10];
    if !(1..=100).contains(&pct) {
        return None;
    }
    let charging = body.get(11).map(|&b| (b & 0x03) == 1);
    Some(exact_battery(pct, charging, None))
}

fn build_nordic_mouse(wireless: bool, len: usize) -> Vec<u8> {
    let mut req = vec![0u8; len.clamp(64, 65)];
    let off = usize::from(req.len() >= 65);
    let body = &mut req[off..off + 64];
    body[0] = 0x01 | if wireless { 0x40 } else { 0x00 };
    body[2] = 0x81;
    body[3] = 0x01;
    let sum: u8 = body[..63].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    body[63] = 0xa1u8.wrapping_sub(sum);
    req
}

fn parse_nordic_mouse(buf: &[u8]) -> Option<Parsed> {
    let d = if buf.len() >= 13 && buf[0] == 0x00 && (buf[1] & 0x3f) == 0x01 && buf[4] == 0x01 {
        &buf[1..]
    } else {
        buf
    };
    if d.len() < 12 || (d[0] & 0x3f) != 0x01 || d[3] != 0x01 {
        return None;
    }
    let is_v2 = matches!(
        (d[6], d[7]),
        (0x15, 0x19) | (0x2d, 0x36) | (0xda, 0x0b) | (0x8a, 0x24) | (0x34, 0x34)
    ) || (d[6] > 100 && d[11] <= 100)
        || (d[6] == 0 && d[10] <= 3 && (1..=100).contains(&d[11]));
    let pct = if is_v2 { d[11] } else { d[6] };
    if pct > 100 || (pct == 0 && (!is_v2 || d[10] == 0)) {
        return None;
    }
    let raw_st = if is_v2 { d[10] } else { d[5] };
    let charging = match raw_st {
        1 => Some(true),
        0 | 2 | 3 => Some(false),
        _ => None,
    };
    Some(exact_battery(pct, charging, None))
}

fn parse_dualshock4(buf: &[u8], dongle: bool) -> Option<Parsed> {
    let b = if buf.len() >= 32 && buf[0] == 0x01 {
        if dongle && (buf[31] & 0x04) != 0 {
            return Some(Parsed::Offline);
        }
        buf[30]
    } else if buf.len() >= 34 && buf[0] == 0x11 {
        buf[32]
    } else {
        return None;
    };
    let lvl = b & 0x0f;
    let cable = (b & 0x10) != 0;
    let (pct, charging) = if cable {
        if lvl < 10 {
            ((lvl * 10 + 5).min(100), true)
        } else if lvl == 10 {
            (100, false)
        } else {
            return None;
        }
    } else if lvl <= 10 {
        ((lvl * 10 + 5).min(100), false)
    } else {
        return None;
    };
    Some(estimated_battery(pct, Some(charging)))
}

fn parse_switch_pro(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 3 || buf[0] != 0x30 {
        return None;
    }
    let hi = (buf[2] >> 4) & 0x0f;
    let charging = (hi & 0x01) != 0;
    let step = (hi >> 1) & 0x07;
    if step > 4 {
        return None;
    }
    Some(estimated_battery(step * 25, Some(charging)))
}

fn parse_beitong_kp40(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 5 || buf[0] != 0x02 || buf[1] != 0x15 {
        return None;
    }
    if buf[2] > 100 || !matches!(buf[4], 0x50 | 0x51) {
        return None;
    }
    Some(exact_battery(buf[2], Some(buf[4] == 0x51), None))
}

fn compx_checksum(frame: &[u8; 16]) -> u8 {
    let sum: u8 = frame.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    0x55u8.wrapping_sub(sum)
}

fn build_compx17_battery() -> [u8; 17] {
    let mut frame = [0u8; 17];
    frame[0] = 0x08;
    frame[1] = 0x04;
    let head: [u8; 16] = frame[..16].try_into().unwrap();
    frame[16] = compx_checksum(&head);
    frame
}

fn parse_compx17(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 17 || !matches!(buf[0], 0x08 | 0x09) || buf[1] != 0x04 {
        return None;
    }
    let head: [u8; 16] = buf[..16].try_into().ok()?;
    let expected = compx_checksum(&head);
    let mut alt = head;
    alt[0] = 0x08;
    let expected_alt = compx_checksum(&alt);
    let expected_no_rid = expected.wrapping_add(buf[0]);
    if buf[16] != expected && buf[16] != expected_alt && buf[16] != expected_no_rid {
        return None;
    }
    if buf[6] > 100 {
        return None;
    }
    let mv = u16::from_be_bytes([buf[8], buf[9]]);
    Some(exact_battery(buf[6], Some(buf[7] != 0), (mv > 0).then_some(mv)))
}

fn parse_vaxee(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 6 || buf[5] > 20 {
        return None;
    }
    Some(estimated_battery(buf[5] * 5, None))
}

fn parse_cooler_master_mm(buf: &[u8]) -> Option<Parsed> {
    let d = if buf.len() >= 13 && buf[0] == 0x00 && buf[1] == 0x47 && buf[2] == 0x81 {
        &buf[1..]
    } else {
        buf
    };
    if d.len() < 12 || d[0] != 0x47 || d[1] != 0x81 || !(1..=100).contains(&d[10]) {
        return None;
    }
    Some(exact_battery(d[10], Some(d[11] != 0), None))
}

fn interpolate_mv_curve(mv: u16, curve_mv: &[u16], curve_pct: &[u8]) -> u8 {
    if mv <= curve_mv[0] {
        return curve_pct[0];
    }
    let last = curve_mv.len() - 1;
    if mv >= curve_mv[last] {
        return curve_pct[last];
    }
    for idx in 0..last {
        if mv <= curve_mv[idx + 1] {
            let num = u32::from(mv - curve_mv[idx]) * u32::from(curve_pct[idx + 1] - curve_pct[idx]);
            let den = u32::from(curve_mv[idx + 1] - curve_mv[idx]);
            let pct = u32::from(curve_pct[idx]) + (num + den / 2) / den;
            return pct.min(100) as u8;
        }
    }
    100
}

fn parse_razer_bsv2_2020(buf: &[u8]) -> Option<Parsed> {
    const PREFIX: [u8; 9] = [0xff, 0x0f, 0x05, 0xfe, 0x12, 0x04, 0x1f, 0x08, 0x05];
    if buf.len() < 15 || !buf.starts_with(&PREFIX) || buf[14] > 100 {
        return None;
    }
    let state = buf[11];
    let mv = u16::from_be_bytes([buf[12], buf[13]]);
    let voltage = (2500..=5000).contains(&mv).then_some(mv);
    let charging = Some(state == 0x09);
    let mut b = estimated_battery(buf[14], charging);
    if let Parsed::Battery(ref mut bat) = b {
        bat.voltage_mv = voltage;
    }
    Some(b)
}

fn build_razer_pa(cmd_id: u8, cmd_type: u8, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len.clamp(64, 65)];
    out[0] = 0x02;
    out[1] = 0x80;
    out[2] = if cmd_type == 0x02 { 0x07 } else { 0x08 };
    out[5] = 0x50; // 'P'
    out[6] = 0x41; // 'A'
    out[7] = if cmd_type == 0x02 { 0x0e } else { 0x08 };
    out[9] = cmd_type;
    out[10] = cmd_id;
    if cmd_type == 0x02 {
        out[11] = 0x01;
    }
    out
}

fn parse_razer_pa(buf: &[u8], cmd_id: u8) -> Option<u8> {
    for off in [0isize, -1isize] {
        let c = (12 + off) as usize;
        if off == 0 && buf.first().copied() != Some(0x02) {
            continue;
        }
        if c + 3 < buf.len() && buf[c] == cmd_id && buf[c + 1] == 0x01 {
            return Some(buf[c + 3]);
        }
    }
    None
}

fn parse_ss_arctis1(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 4 {
        return None;
    }
    if buf[2] == 0x01 {
        return Some(Parsed::Offline);
    }
    if buf[3] > 100 {
        return None;
    }
    Some(exact_battery(buf[3], Some(false), None))
}

fn parse_ss_arctis7(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 4 || buf[0] != 0x06 || buf[1] != 0x18 || buf[2] == 0 {
        return None;
    }
    Some(exact_battery(buf[2].min(100), Some(false), None))
}

fn parse_ss_arctis9(buf: &[u8]) -> Option<Parsed> {
    let d = if buf.len() >= 6 && buf[0] == 0x00 && buf[1] == 0xaa { &buf[1..] } else { buf };
    if d.len() < 5 || d[0] != 0xaa || d[1] != 0x01 {
        return None;
    }
    let raw = d[3].clamp(0x64, 0x9a);
    let pct = (u32::from(raw - 0x64) * 100 / u32::from(0x9au8 - 0x64u8)) as u8;
    Some(exact_battery(pct, Some(d[4] == 0x01), None))
}

fn parse_ss_pro_wireless(buf: &[u8]) -> Option<Parsed> {
    if buf.is_empty() {
        return None;
    }
    let step = if buf[0] == 0x00 && buf.len() >= 2 && buf[1] <= 4 { buf[1] } else { buf[0] };
    (step <= 4).then(|| estimated_battery(step * 25, Some(false)))
}

fn parse_ss_nova_pro(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 16 || buf[0] != 0x06 || buf[15] == 0x01 || buf[6] > 8 {
        return None;
    }
    let pct = ((u32::from(buf[6]) * 100 + 4) / 8).min(100) as u8;
    Some(estimated_battery(pct, Some(buf[15] == 0x02)))
}

fn parse_ss_nova_elite(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 16 || buf[0] != 0x01 || buf[1] != 0xb0 || buf[14] == 0x01 || buf[6] > 100 {
        return None;
    }
    Some(exact_battery(buf[6], Some(buf[15] == 0x02), None))
}

fn parse_ss_gamebuds(buf: &[u8]) -> Option<Parsed> {
    let d = if buf.len() >= 8 && buf[0] == 0x00 && buf[1] == 0xb0 { &buf[1..] } else { buf };
    if d.len() < 7 || d[0] != 0xb0 {
        return None;
    }
    let left = (d[3] == 0x03 && d[5] <= 100).then_some(d[5]);
    let right = (d[4] == 0x03 && d[6] <= 100).then_some(d[6]);
    match (left, right) {
        (Some(l), Some(r)) => Some(exact_battery(l.min(r), Some(false), None)),
        (Some(p), None) | (None, Some(p)) => Some(exact_battery(p, Some(false), None)),
        (None, None) => Some(Parsed::Offline),
    }
}

fn parse_hyperx_haste2(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 8 || buf[0] != 0x51 || buf[1] != 0x02 || buf[2] > 100 {
        return None;
    }
    let mv = u16::from_le_bytes([buf[6], buf[7]]);
    let voltage = (2500..=5000).contains(&mv).then_some(mv);
    Some(exact_battery(buf[2], Some(buf[3] == 1), voltage))
}

fn parse_hyperx_cloud3s(buf: &[u8]) -> Option<(Option<u8>, Option<bool>)> {
    if buf.len() < 7 || buf[0] != 0x0c || buf[6] == 0xff {
        return None;
    }
    if buf[5] == 0x06 && buf[6] <= 100 {
        return Some((Some(buf[6]), Some(false)));
    }
    if buf[5] == 0x48 {
        return Some((None, Some(buf[6] != 0)));
    }
    None
}

fn parse_hyperx_flight(buf: &[u8]) -> Option<Parsed> {
    if !(buf.len() == 15 || buf.len() == 20 || (buf.len() >= 15 && buf[0] == 0x21)) {
        return None;
    }
    let mv = u16::from_be_bytes([buf[3], buf[4]]);
    if mv == 0 {
        return None;
    }
    if mv > 0x100b {
        let mut p = estimated_battery(100, Some(true));
        if let Parsed::Battery(ref mut b) = p {
            b.voltage_mv = Some(mv);
        }
        return Some(p);
    }
    const MV: [u16; 9] = [3300, 3648, 3700, 3750, 3800, 3850, 3900, 3940, 3975];
    const PCT: [u8; 9] = [0, 5, 15, 30, 50, 70, 85, 95, 100];
    let pct = interpolate_mv_curve(mv, &MV, &PCT);
    let mut p = estimated_battery(pct, Some(false));
    if let Parsed::Battery(ref mut b) = p {
        b.voltage_mv = Some(mv);
    }
    Some(p)
}

fn build_sinowealth65(len: usize) -> Vec<u8> {
    let mut full = [0u8; 65];
    full[3] = 0x02;
    full[4] = 0x02;
    full[5] = 0x00;
    full[6] = 0x83;
    if len == 64 {
        full[1..].to_vec()
    } else {
        full.to_vec()
    }
}

fn parse_sinowealth65(buf: &[u8]) -> Option<Parsed> {
    if buf.len() >= 4 && buf[0] == 0x03 && buf[1] == 0x00 && buf[2] <= 100 {
        return Some(exact_battery(buf[2], Some(buf[3] != 0), None));
    }
    if buf.len() < 8 {
        return None;
    }
    for idx in 5..buf.len().saturating_sub(2) {
        if buf[idx] == 0x83
            && buf[idx - 1] == 0x00
            && buf[idx - 2] == 0x02
            && (buf[idx - 5] == 0xa1 || buf[idx - 5] == 0xa2)
        {
            return Some(exact_battery(buf[idx + 2].min(100), Some(buf[idx + 1] != 0), None));
        }
    }
    None
}

fn parse_sony_pulse3d(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 5 || buf[0] != 0xb0 {
        return None;
    }
    if (buf[4] & 0x08) == 0 {
        return Some(Parsed::Offline);
    }
    if buf[3] == 0x80 {
        return Some(estimated_battery(100, Some(true)));
    }
    (buf[3] <= 100).then(|| exact_battery(buf[3], Some(false), None))
}

fn parse_logi_astro(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 9 || buf[0] != 0x02 || buf[1] != 0x0c || buf[4] != 0x06 || buf[6] > 100 {
        return None;
    }
    Some(exact_battery(buf[6], Some(buf[8] != 0), None))
}

fn parse_audeze_maxwell(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 7
        || buf[0] != 0x05
        || buf[1] != 0x5d
        || buf[4] != 0xd6
        || buf[5] != 0x0c
        || buf[6] > 100
    {
        return None;
    }
    Some(exact_battery(buf[6], Some(false), None))
}

fn parse_jbl_q910(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 2 || buf[0] != 0x08 || buf[1] > 100 {
        return None;
    }
    Some(exact_battery(buf[1], Some(false), None))
}

fn parse_alienware_kb(buf: &[u8]) -> Option<Parsed> {
    let d = if buf.len() >= 5 && buf[0] == 0x00 && buf[1] == 0x0e && buf[2] == 0xa1 {
        &buf[1..]
    } else {
        buf
    };
    if d.len() < 4 || d[0] != 0x0e || d[1] != 0xa1 || d[2] > 100 {
        return None;
    }
    Some(exact_battery(d[2], Some(d[3] == 0x04), None))
}

fn parse_nzxt_lift_elite(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 23 || buf[0] != 0x4e || buf[1] != 0x02 || buf[2] != 0x97 {
        return None;
    }
    let pct = u16::from_le_bytes([buf[17], buf[18]]);
    if pct > 100 {
        return None;
    }
    let mv = u16::from_le_bytes([buf[8], buf[9]]);
    let voltage = (2500..=5000).contains(&mv).then_some(mv);
    Some(exact_battery(pct as u8, Some((buf[22] & 0x01) != 0), voltage))
}

fn parse_msi_versa(buf: &[u8], pro_mode: bool) -> Option<Parsed> {
    if pro_mode {
        let d = if buf.len() >= 11 && buf[0] == 0x00 && buf[7] == 0x05 { &buf[1..] } else { buf };
        if d.len() < 10 || d[6] != 0x05 || !(1..=100).contains(&d[8]) {
            return None;
        }
        return Some(exact_battery(d[8], Some(d[9] == 0x01), None));
    }
    let d = if buf.len() >= 16 && buf[0] == 0x00 && buf[1] == 0x0f && buf[2] == 0x20 {
        &buf[1..]
    } else {
        buf
    };
    if d.len() < 15 || d[0] != 0x0f || d[1] != 0x20 || (d[14] & 0x7f) > 100 {
        return None;
    }
    if d[14] == 0 {
        return Some(Parsed::Offline);
    }
    Some(exact_battery(d[14] & 0x7f, Some((d[14] & 0x80) != 0), None))
}

fn build_finalmouse(cmd: u8, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len.clamp(64, 65)];
    out[0] = 0x04;
    out[1] = 0x02;
    out[2] = 0x80 | (cmd & 0x7f);
    out
}

fn parse_finalmouse(buf: &[u8], expected_cmd: u8) -> Option<Parsed> {
    if buf.len() < 4 || buf[0] != 0x05 || (buf[2] & 0x7f) != expected_cmd {
        return None;
    }
    let plen = usize::from(buf[3]);
    if buf.len() < 4 + plen {
        return None;
    }
    let p = &buf[4..4 + plen];
    match expected_cmd {
        36 if plen >= 1 => (p[0] == 0).then_some(Parsed::Offline),
        38 if plen >= 3 && p[0] <= 100 => {
            let mv = u16::from_le_bytes([p[1], p[2]]);
            let voltage = (2500..=5000).contains(&mv).then_some(mv);
            Some(exact_battery(p[0], Some(false), voltage))
        }
        5 if plen >= 2 => {
            let mv = u16::from_le_bytes([p[0], p[1]]);
            if mv == 0 || mv == 0xffff {
                return None;
            }
            const MV: [u16; 7] = [3000, 3620, 3660, 3740, 3880, 4170, 4380];
            const PCT: [u8; 7] = [0, 5, 10, 25, 50, 75, 100];
            let pct = interpolate_mv_curve(mv, &MV, &PCT);
            let mut out = estimated_battery(pct, Some(false));
            if let Parsed::Battery(ref mut b) = out {
                b.voltage_mv = Some(mv);
            }
            Some(out)
        }
        _ => None,
    }
}

fn parse_nvidia_shield_pct(buf: &[u8]) -> Option<u8> {
    if buf.len() >= 15 && buf[0] == 0x03 && buf[1] == 0x07 && buf[2] == 0x00 && buf[14] <= 100 {
        Some(buf[14])
    } else {
        None
    }
}

fn parse_nvidia_shield_charge(buf: &[u8]) -> Option<bool> {
    if buf.len() < 15 || buf[0] != 0x03 || buf[1] != 0x3a || buf[2] != 0x00 {
        return None;
    }
    let (conn, ctype, st) = (buf[3], buf[4], buf[5]);
    if conn > 1 || ctype > 2 || (st > 3 && st != 8) || (conn == 1 && st == 0) {
        return None;
    }
    Some(conn == 1 && st == 2)
}

fn parse_amazon_luna(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 2 || buf[0] != 0x04 || buf[1] == 0 {
        return None;
    }
    let pct = ((u32::from(buf[1]) * 100 + 127) / 255).min(100) as u8;
    Some(exact_battery(pct, Some(false), None))
}

fn parse_steam_2025(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 3 || buf[0] != 0x43 || buf[2] > 100 {
        return None;
    }
    Some(exact_battery(buf[2], Some(buf[1] == 2), None))
}

fn parse_sinput(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 3 || buf[0] != 0x01 || !matches!(buf[1], 2..=4) {
        return None;
    }
    if buf[1] == 3 {
        return Some(exact_battery(100, Some(false), None));
    }
    if !(1..=100).contains(&buf[2]) {
        return None;
    }
    Some(exact_battery(buf[2], Some(buf[1] == 2), None))
}

fn parse_darmoshark_v2(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 22 || buf[0] != 0xb6 || buf[1] != 0x05 {
        return None;
    }
    let p = buf[20];
    let pct = p & 0x7f;
    if pct > 100 {
        return None;
    }
    Some(exact_battery(pct, Some((p & 0x80) != 0), None))
}

fn parse_rongyuan_f7(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 7 {
        return None;
    }
    let d = if buf.len() >= 8
        && matches!(buf[0], 0x00 | 0x03)
        && ((buf[5] == 0x01 && buf[7] == 0x01)
            || (buf[1] <= 0x01 && buf[6] == 0x01 && (1..=3).contains(&buf[7])))
    {
        &buf[1..]
    } else if (buf[4] == 0x01 && buf[6] == 0x01)
        || (buf[0] <= 0x01 && buf[5] == 0x01 && (1..=3).contains(&buf[6]))
    {
        buf
    } else {
        return None;
    };
    if d.len() < 7 {
        return None;
    }
    if d[4] == 0x01 && d[6] == 0x01 {
        if d[1] > 100 || d[3] > 1 || (d[1] == 0 && d[3] == 0) {
            return None;
        }
        return Some(exact_battery(d[1], Some(d[3] == 1), None));
    }
    if d[0] <= 0x01 && d[5] == 0x01 {
        if d[6] == 0x02 || (d[6] == 0x03 && d[4] == 0 && (1..=100).contains(&d[2])) {
            if d[4] != 0 {
                return Some(Parsed::Offline);
            }
            return (1..=100).contains(&d[2]).then(|| exact_battery(d[2], Some(false), None));
        }
        if d[6] == 0x01 || d[6] == 0x03 {
            if d[3] != 0 {
                return Some(Parsed::Offline);
            }
            return (1..=100).contains(&d[1]).then(|| exact_battery(d[1], Some(false), None));
        }
    }
    None
}

fn parse_machenike_iton(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 3 {
        return None;
    }
    let p = if buf[0] == 0xa1 && buf.len() >= 3 { &buf[1..] } else { buf };
    if p[0] == 0x50 && p.len() >= 2 {
        let ws = p[1];
        if ws == 0x00 {
            return Some(Parsed::Offline);
        }
        let mut bat = None;
        if p.len() >= 5 && p[2] == 0x03 {
            let end = (4 + usize::from(p[3])).min(p.len());
            if end >= 8 && p[4] == 0x02 && p[5] == 0x04 && p[6] == 0x25 {
                bat = Some(p[7]);
            }
            if bat.is_none() {
                for k in 4..end.saturating_sub(2) {
                    if p[k] == 0x02 && p[k + 1] == 0x25 {
                        bat = Some(p[k + 2]);
                        break;
                    }
                }
            }
            if bat.is_none() {
                for k in 4..end.saturating_sub(1) {
                    if p[k] == 0x25 && (p[k + 1] == 0xbc || (1..=100).contains(&p[k + 1])) {
                        bat = Some(p[k + 1]);
                        break;
                    }
                }
            }
        }
        return match bat {
            Some(0xbc) => Some(estimated_battery(100, Some(true))),
            Some(v @ 1..=100) => Some(exact_battery(v, Some(ws == 0x02), None)),
            _ if ws == 0x02 => Some(estimated_battery(100, Some(true))),
            _ => None,
        };
    }
    if p.len() >= 3 && p[0] == 0x02 {
        let bat = if p[1] == 0x25 {
            Some(p[2])
        } else {
            (0..p.len().saturating_sub(2)).find_map(|k| (p[k] == 0x02 && p[k + 1] == 0x25).then(|| p[k + 2]))
        };
        return match bat {
            Some(0xbc) => Some(estimated_battery(100, Some(true))),
            Some(v @ 1..=100) => Some(exact_battery(v, Some(false), None)),
            _ => None,
        };
    }
    None
}

fn parse_incott09(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 3 || buf[0] != 0x09 {
        return None;
    }
    if buf[1] == 0x89 {
        if buf.len() < 9 || buf[8] != 0x5a || !(1..=100).contains(&buf[2]) {
            return None;
        }
        return Some(exact_battery(buf[2], Some(false), None));
    }
    let d = &buf[1..];
    if d.len() >= 7 && d[0] <= 1 && (1..=100).contains(&d[1]) && d[2] <= 5 && d[3] <= 6 && d[5] == 0 && d[6] == 0 {
        return Some(exact_battery(d[1], Some(d[0] != 0), None));
    }
    let pct = d[0] & 0x7f;
    (1..=100).contains(&pct).then(|| exact_battery(pct, Some((d[0] & 0x80) != 0), None))
}

fn parse_lenovo_m6x(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 6 {
        return None;
    }
    let r = if buf[0] == 0x00
        && ((buf.len() >= 33 && matches!(buf[1], 0x10 | 0xc0)) || (buf.len() >= 7 && buf[1] == 0xc0))
    {
        &buf[1..]
    } else {
        buf
    };
    let (online, bat, chg) = if r[0] == 0x10 && r.len() >= 32 && r[1] == 0x00 && r[14] <= 1 {
        (r[14], r[13], r[12])
    } else if r[0] == 0xc0 && r.len() >= 6 {
        (r[1], r[2], r[3])
    } else {
        return None;
    };
    if online == 0 {
        return Some(Parsed::Offline);
    }
    if chg > 2 || bat > 100 || (bat == 0 && chg == 0) {
        return None;
    }
    Some(exact_battery(bat, Some(chg == 1), None))
}

fn parse_lenovo_voip(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 8 || buf[0] != 0x27 || buf[1] != 0x01 {
        return None;
    }
    if buf[2] != 0 {
        return Some(Parsed::Offline);
    }
    (buf[7] <= 100).then(|| exact_battery(buf[7], Some(false), None))
}

fn parse_rog_pelta_batt(buf: &[u8]) -> Option<Parsed> {
    if buf.len() != 64 || buf[0] != 0xcc {
        return None;
    }
    let echoed = buf[1] == 0x12 && buf[2] == 0x07 && buf[3] == 0 && buf[4] == 0;
    if (buf[1] == 0xff && buf[2] == 0xaa) || (echoed && buf[5] == 0xff && buf[6] == 0xaa) {
        return Some(Parsed::Offline);
    }
    if !echoed || buf[6] > 100 {
        return None;
    }
    Some(exact_battery(buf[6], None, None))
}

fn parse_rog_pelta_charge(buf: &[u8]) -> Option<bool> {
    if buf.len() == 64 && buf[0] == 0xcc && buf[1] == 0x12 && buf[2] == 0x08 && buf[3] == 0 && buf[4] == 0 && buf[5] <= 1 {
        Some(buf[5] != 0)
    } else {
        None
    }
}

fn parse_jabra_gnp(buf: &[u8], seq: u8) -> Option<Parsed> {
    if buf.len() < 9
        || buf[0] != 0x05
        || buf[1] != 0x00
        || buf[2] != 0x04
        || buf[3] != seq
        || (buf[4] & 0xc0) != 0xc0
        || buf[5] != 0x12
        || buf[6] != 0x02
    {
        return None;
    }
    let flen = usize::from(buf[4] & 0x3f);
    if flen < 8 || flen + 1 > buf.len() || buf[8] > 100 {
        return None;
    }
    Some(exact_battery(buf[8], Some((buf[7] & 0x01) != 0), None))
}

fn crc8_epos(data: &[u8]) -> u8 {
    let mut crc = 0xffu8;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

fn build_epos_h3pro(wired: bool, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len.max(107)];
    out[0] = 0x01;
    out[1] = 0xeb;
    out[2] = 0xfe;
    out[3] = 0x01;
    out[5] = 0x04;
    out[7] = if wired { 0x01 } else { 0x05 };
    out[9] = 0x04;
    out[13] = 0x12;
    out[15] = 0x03;
    out[11] = crc8_epos(&out[13..17]);
    out
}

fn parse_epos_h3pro(buf: &[u8], wired: bool) -> Option<Parsed> {
    if buf.len() < 19 || buf[0] != 0x01 || buf[1] != 0xeb || buf[2] != 0xfe || buf[5] != 0x04 || buf[6] != 0x00 {
        return None;
    }
    let target = u16::from_le_bytes([buf[7], buf[8]]);
    if !wired && target == 0x0001 {
        return Some(Parsed::Offline);
    }
    let expected = if wired { 0x0000 } else { 0x0004 };
    if target != expected {
        return None;
    }
    let plen = u16::from_le_bytes([buf[9], buf[10]]);
    if plen < 6 || buf[13] != 0x12 || buf[14] != 0x00 || buf[15] != 0x03 || buf[16] != 0x00 || buf[17] > 100 {
        return None;
    }
    Some(exact_battery(buf[17], Some(false), None))
}

fn crc16_ccitt_false(data: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn build_jieli_tlv(seq: u8, target: u8, tlv_type: u8, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len.clamp(64, 65)];
    out[1] = 0xfe;
    out[2] = seq;
    out[3] = target;
    out[5] = 0x02;
    out[8] = 0x02;
    out[10] = tlv_type;
    let crc = crc16_ccitt_false(&out[1..12]);
    out[12] = (crc >> 8) as u8;
    out[13] = (crc & 0xff) as u8;
    out
}

fn parse_jieli_tlv(buf: &[u8], expected_seq: u8) -> Option<Parsed> {
    if buf.len() < 14 || buf[1] != 0xfe || buf[2] != expected_seq {
        return None;
    }
    let plen = usize::from(u16::from_le_bytes([buf[8], buf[9]]));
    if 10 + plen + 2 > buf.len() {
        return None;
    }
    let calc = crc16_ccitt_false(&buf[1..10 + plen]);
    let got = u16::from_be_bytes([buf[10 + plen], buf[11 + plen]]);
    if calc != got {
        return None;
    }
    let mut pos = 10;
    let end = 10 + plen;
    while pos + 2 <= end {
        let t = buf[pos];
        let l = usize::from(buf[pos + 1]);
        pos += 2;
        if pos + l > end {
            break;
        }
        if t == 0x01 && l >= 1 && buf[pos] <= 100 {
            return Some(exact_battery(buf[pos], Some(false), None));
        }
        pos += l;
    }
    None
}

fn parse_rog_avnera_hs(buf: &[u8], pid: u16) -> Option<Parsed> {
    if buf.len() < 13 || buf[0] != 0xff {
        return None;
    }
    let raw = u16::from_le_bytes([buf[11], buf[12]]);
    if pid == 0x1963 {
        if buf[1] != 0x12 || buf[3] != 0xfe || buf[9] == 0x0a {
            return None;
        }
        if raw == 0 {
            return Some(Parsed::Offline);
        }
        if !(2500..=4500).contains(&raw) {
            return None;
        }
        const MV: [u16; 8] = [3320, 3500, 3600, 3700, 3800, 3900, 4000, 4150];
        const PCT: [u8; 8] = [0, 8, 20, 35, 55, 70, 85, 100];
        let lin = interpolate_mv_curve(raw, &MV, &PCT);
        let step25 = (u16::from(lin).div_ceil(25) * 25).min(100) as u8;
        let mut p = estimated_battery(step25, Some(buf[9] == 0x05));
        if let Parsed::Battery(ref mut b) = p {
            b.voltage_mv = Some(raw);
        }
        return Some(p);
    }
    if buf[1] == 0x00 || raw == 0 {
        return Some(Parsed::Offline);
    }
    if buf[1] != 0x1b || !(2500..=4500).contains(&raw) {
        return None;
    }
    let chg = buf[9] == 0x0a || pid == 0x18d7;
    let mv = raw.saturating_sub(if chg { 160 } else { 0 });
    let pct = if mv >= 4100 { 100 } else if mv >= 3800 { 75 } else if mv >= 3700 { 50 } else if mv >= 3500 { 25 } else { 10 };
    let mut p = estimated_battery(pct, Some(chg));
    if let Parsed::Battery(ref mut b) = p {
        b.voltage_mv = Some(mv);
    }
    Some(p)
}

fn parse_chaos_m2(buf: &[u8]) -> Option<Parsed> {
    if buf.len() >= 3 && buf[0] == 0x02 && buf[1] == 0x03 && (1..=100).contains(&buf[2]) {
        return Some(exact_battery(buf[2], Some(false), None));
    }
    None
}

fn parse_crociris_x7(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 9 {
        return None;
    }
    let d = if buf.len() >= 10 && buf[0] == 0x00 && buf[1] == 0x55 && buf[2] == 0x12 { &buf[1..] } else { buf };
    if d.len() < 9 || d[0] != 0x55 || d[1] != 0x12 || d[2] < 5 || usize::from(d[2]) > d.len() - 4 || d[3] != 0x00 {
        return None;
    }
    let mode = d[7] & 0x0f;
    if (mode == 1 && d[8] != 1) || mode > 1 || d[5] == 0 {
        return Some(Parsed::Offline);
    }
    if d[5] > 100 {
        return None;
    }
    Some(exact_battery(d[5], Some(d[4] == 1 && d[6] != 1), None))
}

fn build_delux_m618() -> [u8; 64] {
    let mut out = [0u8; 64];
    out[0] = 0x04;
    out[1] = 0x20;
    out[3] = 0x1a;
    out[4] = 0x06;
    out
}

fn parse_delux_m618(buf: &[u8], pid: u16) -> Option<Parsed> {
    if buf.len() < 10 || buf[0] != 0x04 {
        return None;
    }
    if pid == 0x2260 && buf.len() == 64 && buf[1] == 0 && buf[2] == 0 && buf[3] == 0x50 && buf[4] == 0x06 {
        return Some(Parsed::Offline);
    }
    if buf[3] != 0x1a {
        return None;
    }
    if buf[8] == 0 {
        return Some(Parsed::Offline);
    }
    let pct = buf[8].min(100);
    Some(exact_battery(pct, Some(buf[9] != 0 && pct < 100), None))
}

fn parse_delux_m800(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 20 || buf[0] != 0x0c || buf[2] != 0x20 || !(1..=100).contains(&buf[18]) {
        return None;
    }
    Some(exact_battery(buf[18], Some(buf[19] == 1), None))
}

fn parse_lenovo_m6x_pro(buf: &[u8], is_8k: bool) -> Option<Parsed> {
    let (pct, state) = if is_8k {
        if buf.len() < 14 || buf[0] != 0x04 || buf[3] != 0x1a || buf[7] >= 0xfe {
            return None;
        }
        if buf[8] == 0 && buf[9] == 0 {
            return None;
        }
        (buf[8], buf[9])
    } else {
        if buf.len() < 22 || buf[0] != 0x0c {
            return None;
        }
        if buf[21] == 0 {
            return Some(Parsed::Offline);
        }
        (buf[18], buf[19])
    };
    if pct > 100 || state > 2 {
        return None;
    }
    let final_pct = if state == 2 { 100 } else { pct };
    Some(exact_battery(final_pct, Some(state == 1), None))
}

fn parse_xiaomi_m002(buf: &[u8]) -> Option<Parsed> {
    if buf.len() < 6 {
        return None;
    }
    let pos = (0..4.min(buf.len().saturating_sub(3))).find(|&idx| buf[idx] == 0x16)?;
    let chg = buf[pos + 2];
    let lvl = buf[pos + 3];
    if lvl > 100 || chg > 3 {
        return None;
    }
    Some(exact_battery(lvl, Some(chg != 0 && lvl < 100), None))
}

fn parse_cherry_mw5500(buf: &[u8]) -> Option<Parsed> {
    if buf.len() != 65 || buf[0] != 0 || buf[10] != 1 {
        return None;
    }
    let pct = buf[9] & 0x7f;
    (pct <= 100).then(|| exact_battery(pct, None, None))
}

fn parse_hp_engineer1(buf: &[u8], link_offline: bool) -> Option<Parsed> {
    if buf.len() != 8
        || buf[0] != 0xb5
        || buf[1] != 0x05
        || buf[2] != 0x20
        || buf[3] != 4
        || buf[4] > 100
        || buf[6] > 1
    {
        return None;
    }
    let pct = buf[4];
    let charging = buf[6] == 1;
    if link_offline && !charging && pct == 0 {
        return Some(Parsed::Offline);
    }
    Some(exact_battery(pct, Some(charging && pct < 100), None))
}

fn parse_rawm_json(stream: &[u8]) -> Option<Parsed> {
    let start = stream.iter().position(|&b| b == b'{')?;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut end = None;
    for (idx, &b) in stream[start..].iter().enumerate() {
        if b == 0 {
            break;
        }
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(start + idx + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let slice = std::str::from_utf8(&stream[start..end?]).ok()?;
    let val: serde_json::Value = serde_json::from_str(slice).ok()?;
    let pct = val.get("battery")?.as_u64()?;
    if pct > 100 {
        return None;
    }
    let chg = val
        .get("charging")
        .and_then(|v| v.as_bool().or_else(|| v.as_u64().map(|n| n != 0)));
    Some(exact_battery(pct as u8, chg, None))
}

fn read_passive(i: &HidInterface, mut parse: impl FnMut(&[u8]) -> Option<Parsed>) -> Result<Parsed, String> {
    let mut dev = HidDevice::open_read_only(i)?;
    let deadline = Instant::now() + Duration::from_millis(500);
    for _ in 0..32 {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else { break; };
        let Some(frame) = dev.read_report(left.as_millis().max(1) as u32) else { break; };
        if let Some(parsed) = parse(&frame) {
            return Ok(parsed);
        }
    }
    Err(UNAVAILABLE.into())
}

fn transact_any(
    dev: &mut HidDevice,
    req: &[u8],
    timeout_ms: u32,
    mut matcher: impl FnMut(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    dev.transact_control_output(req, timeout_ms, &mut matcher)
        .or_else(|| dev.transact(req, timeout_ms, matcher))
}

// ── 实时收发调度 ─────────────────────────────────────────────

fn query_entry(i: &HidInterface, entry: &ProtoEntry) -> Result<Parsed, String> {
    match entry.proto {
        ProtoKind::CorsairBragi { route, query_charging } => {
            let mut dev = HidDevice::open(i)?;
            let req = build_corsair_bragi(route, 0x0f, usize::from(i.output_len));
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_corsair_bragi_raw(r).is_some())
                .ok_or(UNAVAILABLE)?;
            let raw = parse_corsair_bragi_raw(&resp).ok_or(UNAVAILABLE)?;
            if raw == 0 || raw > 1000 {
                return Err(UNAVAILABLE.into());
            }
            let pct = ((u32::from(raw) + 5) / 10).min(100) as u8;
            let charging = if query_charging {
                let chg_req = build_corsair_bragi(route, 0x10, usize::from(i.output_len));
                dev.transact(&chg_req, 300, |r| parse_corsair_bragi_raw(r).is_some())
                    .and_then(|r| parse_corsair_bragi_raw(&r))
                    .and_then(|v| match v {
                        1 => Some(true),
                        2 => Some(false),
                        _ => None,
                    })
            } else {
                None
            };
            Ok(exact_battery(pct, charging, None))
        }
        ProtoKind::CorsairVoidElite => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(2, 65)];
            req[0] = 0xc9;
            req[1] = 0x64;
            let resp = dev
                .transact_control_output(&req, QUERY_TIMEOUT_MS, |r| parse_corsair_void_elite(r).is_some())
                .or_else(|| dev.transact(&req, QUERY_TIMEOUT_MS, |r| parse_corsair_void_elite(r).is_some()))
                .ok_or(UNAVAILABLE)?;
            parse_corsair_void_elite(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SteelSeriesApexPro => {
            let mut dev = HidDevice::open(i)?;
            let len = usize::from(i.output_len).clamp(64, 65);
            let mut link_req = vec![0u8; len];
            link_req[0] = 0x00;
            link_req[1] = 0xbc;
            let link_resp = dev
                .transact_control_output(&link_req, 300, |r| {
                    let d = if r.len() >= 3 && r[0] == 0x00 && r[1] == 0xbc { &r[1..] } else { r };
                    d.len() >= 2 && d[0] == 0xbc
                })
                .ok_or(UNAVAILABLE)?;
            let ld = if link_resp.len() >= 3 && link_resp[0] == 0x00 && link_resp[1] == 0xbc {
                &link_resp[1..]
            } else {
                &link_resp
            };
            if ld.get(1).copied() != Some(0x01) {
                return Ok(Parsed::Offline);
            }
            let mut req = vec![0u8; len];
            req[0] = 0x00;
            req[1] = 0xd2;
            let resp = dev
                .transact_control_output(&req, QUERY_TIMEOUT_MS, |r| parse_steelseries_aerox(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_steelseries_aerox(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::KeychronKeyboard => {
            let mut ch = feature::FeatureChannel::open(i)?;
            let mut req = vec![0u8; usize::from(i.feature_len).min(65)];
            req[0] = 0xb3;
            req[1] = 0x06;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(20));
            let resp = ch.receive(0xb4, 300)?;
            parse_keychron_keyboard(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::KeychronTelink => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(21, 65)];
            req[0] = 0x51;
            req[1] = 0x06;
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_keychron_telink(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_keychron_telink(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::NordicMouse { wireless } => {
            let mut dev = HidDevice::open(i)?;
            let req = build_nordic_mouse(wireless, usize::from(i.output_len));
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_nordic_mouse(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_nordic_mouse(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::DualShock4 { dongle } => {
            if i.input_len >= 78 && i.feature_len >= 2 {
                // 只读 GetFeature 激活蓝牙完整 78B Report 0x11，零写入不干扰游戏。
                let _ = feature::FeatureChannel::open_with_length(i, usize::from(i.feature_len))
                    .and_then(|mut ch| ch.receive(0x05, 250).or_else(|_| ch.receive(0x02, 250)));
            }
            let mut dev = HidDevice::open_read_only(i)?;
            let deadline = Instant::now() + Duration::from_millis(500);
            for _ in 0..32 {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else { break; };
                let Some(frame) = dev.read_report(left.as_millis().max(1) as u32) else { break; };
                if let Some(parsed) = parse_dualshock4(&frame, dongle) {
                    return Ok(parsed);
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::SwitchPro => read_passive(i, parse_switch_pro),
        ProtoKind::BeitongKp40 => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[0] = 0x02;
            req[1] = 0x15;
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_beitong_kp40(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_beitong_kp40(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::CompX17Output => {
            let mut dev = HidDevice::open(i)?;
            let req = build_compx17_battery();
            let resp = dev
                .transact_control_output(&req, QUERY_TIMEOUT_MS, |r| parse_compx17(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_compx17(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::VaxeeFeature => {
            let mut ch = feature::FeatureChannel::open(i)?;
            let mut req = vec![0u8; usize::from(i.feature_len).min(65)];
            req[0] = 0x0e;
            req[1] = 0xa5;
            req[2] = 0x0b;
            req[3] = 0x01;
            req[4] = 0x01;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(20));
            let resp = ch.receive(0x0e, 300)?;
            parse_vaxee(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::CoolerMasterMm => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(4, 65)];
            let off = usize::from(req.len() >= 65 || req.len() == 4);
            req[off] = 0x46;
            req[off + 1] = 0x81;
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_cooler_master_mm(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_cooler_master_mm(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::RazerBsV2_2020 => {
            let mut ch = feature::FeatureChannel::open(i)?;
            let mut req = vec![0u8; usize::from(i.feature_len).clamp(64, 65)];
            const HDR: [u8; 9] = [0xff, 0x0a, 0x00, 0xfd, 0x04, 0x12, 0xf1, 0x02, 0x05];
            req[..HDR.len()].copy_from_slice(&HDR);
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(20));
            let resp = ch.receive(0xff, 300)?;
            parse_razer_bsv2_2020(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::RazerPaHeadset => {
            let mut dev = HidDevice::open(i)?;
            let olen = usize::from(i.output_len);
            let wake = build_razer_pa(0xe1, 0x02, olen);
            let _ = dev.write_control_output(&wake, 200) || dev.write_output(&wake, 200);
            std::thread::sleep(Duration::from_millis(15));
            let batt_req = build_razer_pa(0x21, 0x03, olen);
            let resp = transact_any(&mut dev, &batt_req, QUERY_TIMEOUT_MS, |r| {
                parse_razer_pa(r, 0x21).is_some_and(|v| v <= 100)
            })
            .ok_or(UNAVAILABLE)?;
            let pct = parse_razer_pa(&resp, 0x21).filter(|&v| v <= 100).ok_or(UNAVAILABLE)?;
            let chg_req = build_razer_pa(0x2a, 0x03, olen);
            let charging = transact_any(&mut dev, &chg_req, 300, |r| parse_razer_pa(r, 0x2a).is_some())
                .and_then(|r| parse_razer_pa(&r, 0x2a))
                .map(|v| v != 0);
            Ok(exact_battery(pct, charging, None))
        }
        ProtoKind::SteelSeriesArctis1 => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(8, 65)];
            req[0] = 0x06;
            req[1] = 0x12;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_ss_arctis1(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_ss_arctis1(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SteelSeriesArctis7 { check_link } => {
            let mut dev = HidDevice::open(i)?;
            let len = usize::from(i.output_len).clamp(8, 65);
            if check_link {
                let mut lreq = vec![0u8; len];
                lreq[0] = 0x06;
                lreq[1] = 0x14;
                let lresp = transact_any(&mut dev, &lreq, 300, |r| r.len() >= 3 && r[0] == 0x06 && r[1] == 0x14)
                    .ok_or(UNAVAILABLE)?;
                if lresp[2] != 0x03 {
                    return Ok(Parsed::Offline);
                }
            }
            let mut req = vec![0u8; len];
            req[0] = 0x06;
            req[1] = 0x18;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_ss_arctis7(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_ss_arctis7(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SteelSeriesArctis9 => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(8, 65)];
            req[0] = 0x00;
            req[1] = 0x20;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_ss_arctis9(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_ss_arctis9(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SteelSeriesProWireless => {
            let mut dev = HidDevice::open(i)?;
            let len = usize::from(i.output_len).clamp(31, 65);
            let mut lreq = vec![0u8; len];
            lreq[0] = 0x41;
            lreq[1] = 0xaa;
            let lresp = transact_any(&mut dev, &lreq, 300, |r| matches!(r.first().copied(), Some(0x02 | 0x04)))
                .ok_or(UNAVAILABLE)?;
            if lresp[0] != 0x04 {
                return Ok(Parsed::Offline);
            }
            let mut req = vec![0u8; len];
            req[0] = 0x40;
            req[1] = 0xaa;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_ss_pro_wireless(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_ss_pro_wireless(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SteelSeriesNovaPro => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[0] = 0x06;
            req[1] = 0xb0;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_ss_nova_pro(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_ss_nova_pro(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SteelSeriesNovaElite => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[0] = 0x01;
            req[1] = 0xb0;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_ss_nova_elite(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_ss_nova_elite(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SteelSeriesGameBuds => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[0] = 0x00;
            req[1] = 0xb0;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_ss_gamebuds(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_ss_gamebuds(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::HyperXHaste2 => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(52, 65)];
            req[0] = 0x50;
            req[1] = 0x02;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_hyperx_haste2(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_hyperx_haste2(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::HyperXCloud3S => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[..6].copy_from_slice(&[0x0c, 0x02, 0x03, 0x01, 0x00, 0x06]);
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| {
                parse_hyperx_cloud3s(r).is_some_and(|(p, _)| p.is_some())
            })
            .ok_or(UNAVAILABLE)?;
            let (pct, mut chg) = parse_hyperx_cloud3s(&resp).ok_or(UNAVAILABLE)?;
            let pct = pct.ok_or(UNAVAILABLE)?;
            req[5] = 0x48;
            if let Some(cr) = transact_any(&mut dev, &req, 250, |r| {
                parse_hyperx_cloud3s(r).is_some_and(|(p, c)| p.is_none() && c.is_some())
            }) {
                if let Some((_, c)) = parse_hyperx_cloud3s(&cr) {
                    chg = c;
                }
            }
            Ok(exact_battery(pct, chg, None))
        }
        ProtoKind::HyperXFlight => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(20, 65)];
            req[0] = 0x21;
            req[1] = 0xff;
            req[2] = 0x05;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_hyperx_flight(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_hyperx_flight(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::Sinowealth65B => {
            let flen = usize::from(i.feature_len).clamp(64, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let req = build_sinowealth65(flen);
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(90));
            let resp = ch.receive(0x00, 300)?;
            parse_sinowealth65(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::CompX17Feature => {
            let flen = usize::from(i.feature_len).clamp(17, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            let pkt = build_compx17_battery();
            req[..17].copy_from_slice(&pkt);
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(25));
            let resp = ch.receive(0x08, 300)?;
            parse_compx17(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::SonyPulse3D => read_passive(i, parse_sony_pulse3d),
        ProtoKind::LogiAstro => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[..6].copy_from_slice(&[0x02, 0x0c, 0x03, 0x00, 0x06, 0x0c]);
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_logi_astro(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_logi_astro(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::AudezeMaxwell => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[..6].copy_from_slice(&[0x05, 0x5d, 0x04, 0x00, 0xd6, 0x0c]);
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_audeze_maxwell(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_audeze_maxwell(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::JblQ910 => read_passive(i, parse_jbl_q910),
        ProtoKind::AlienwareKb => {
            let flen = usize::from(i.feature_len).clamp(65, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            req[0] = 0x00;
            req[1] = 0x0e;
            req[2] = 0xa1;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(25));
            let resp = ch.receive(0x00, 300)?;
            parse_alienware_kb(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::NzxtLiftElite => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            req[0] = 0x4e;
            req[1] = 0x02;
            req[2] = 0x81;
            req[4] = 0xb0;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_nzxt_lift_elite(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_nzxt_lift_elite(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::MsiVersa { pro_mode } => {
            let mut dev = HidDevice::open(i)?;
            let len = usize::from(i.output_len).clamp(64, 65);
            let off = usize::from(len >= 65);
            let mut req = vec![0u8; len];
            if pro_mode {
                req[off..off + 7].copy_from_slice(&[0x0d, 0xb0, 0x01, 0x00, 0x00, 0x00, 0x05]);
            } else {
                req[off] = 0x0f;
                req[off + 1] = 0x20;
            }
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_msi_versa(r, pro_mode).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_msi_versa(&resp, pro_mode).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::FinalmouseUlx => {
            let mut dev = HidDevice::open(i)?;
            let olen = usize::from(i.output_len);
            let link_req = build_finalmouse(36, olen);
            if let Some(lr) = transact_any(&mut dev, &link_req, 250, |r| {
                r.len() >= 5 && r[0] == 0x05 && (r[2] & 0x7f) == 36
            }) {
                if let Some(Parsed::Offline) = parse_finalmouse(&lr, 36) {
                    return Ok(Parsed::Offline);
                }
            }
            let mut result = None;
            for cmd in [38u8, 5u8] {
                let req = build_finalmouse(cmd, olen);
                if let Some(resp) = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_finalmouse(r, cmd).is_some()) {
                    result = parse_finalmouse(&resp, cmd);
                    if result.is_some() {
                        break;
                    }
                }
            }
            let mut parsed = result.ok_or(UNAVAILABLE)?;
            if let Parsed::Battery(ref mut b) = parsed {
                let chg_req = build_finalmouse(37, olen);
                if let Some(cr) = transact_any(&mut dev, &chg_req, 250, |r| {
                    r.len() >= 5 && r[0] == 0x05 && (r[2] & 0x7f) == 37
                }) {
                    if cr[4] == 1 {
                        b.charging = Some(true);
                    }
                }
            }
            Ok(parsed)
        }
        ProtoKind::NvidiaShield => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(33, 65)];
            req[0] = 0x04;
            req[1] = 0x07;
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_nvidia_shield_pct(r).is_some())
                .ok_or(UNAVAILABLE)?;
            let pct = parse_nvidia_shield_pct(&resp).ok_or(UNAVAILABLE)?;
            req[1] = 0x3a;
            let charging = transact_any(&mut dev, &req, 300, |r| parse_nvidia_shield_charge(r).is_some())
                .and_then(|r| parse_nvidia_shield_charge(&r))
                .or(Some(false));
            Ok(exact_battery(pct, charging, None))
        }
        ProtoKind::AmazonLuna => read_passive(i, parse_amazon_luna),
        ProtoKind::Steam2025 => read_passive(i, parse_steam_2025),
        ProtoKind::SInput => read_passive(i, parse_sinput),
        ProtoKind::DarmosharkV2 => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; 64];
            req[0] = 0xb5;
            req[1] = 0x05;
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_darmoshark_v2(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_darmoshark_v2(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::RongYuanF7 => {
            let flen = usize::from(i.feature_len).clamp(64, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let off = usize::from(flen >= 65);
            for rid in [0x00u8, 0x03u8] {
                let mut req = vec![0u8; flen];
                if off == 1 {
                    req[0] = rid;
                }
                req[off] = 0xf7;
                req[off + 7] = 0x08;
                if ch.send(&req, 300).is_err() {
                    continue;
                }
                std::thread::sleep(Duration::from_millis(45));
                if let Ok(resp) = ch.receive(rid, 300) {
                    if let Some(parsed) = parse_rongyuan_f7(&resp) {
                        return Ok(parsed);
                    }
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::MachenikeIton { prefer_50 } => {
            let mut dev = HidDevice::open(i)?;
            let olen = usize::from(i.output_len).clamp(3, 65);
            let cmds = if prefer_50 { [0x50u8, 0x02u8] } else { [0x02u8, 0x50u8] };
            for cmd in cmds {
                let mut req = vec![0u8; olen];
                req[0] = 0xa0;
                req[1] = cmd;
                if let Some(resp) = dev.transact(&req, QUERY_TIMEOUT_MS, |r| parse_machenike_iton(r).is_some()) {
                    if let Some(parsed) = parse_machenike_iton(&resp) {
                        return Ok(parsed);
                    }
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::Incott09 => {
            let flen = usize::from(i.feature_len).clamp(9, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            req[0] = 0x09;
            req[1] = 0x89;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(40));
            let resp = ch.receive(0x09, 300)?;
            parse_incott09(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::LenovoM6x => {
            let mut dev = HidDevice::open(i)?;
            let olen = usize::from(i.output_len);
            let mut req = vec![0u8; olen];
            req[usize::from(olen == 33)] = 0x10;
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_lenovo_m6x(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_lenovo_m6x(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::LenovoVoip => {
            let flen = usize::from(i.feature_len).clamp(61, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            req[0] = 0x24;
            req[1] = 0x01;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(30));
            let mut dev = HidDevice::open_read_only(i)?;
            let deadline = Instant::now() + Duration::from_millis(400);
            for _ in 0..8 {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else { break; };
                let Some(frame) = dev.read_report(left.as_millis().max(1) as u32) else { break; };
                if let Some(parsed) = parse_lenovo_voip(&frame) {
                    return Ok(parsed);
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::RedragonM690 => {
            let flen = usize::from(i.feature_len).clamp(8, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            req[0] = 0x05;
            req[1] = 0x80;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(30));
            let link = ch.receive(0x05, 300)?;
            if link.len() < 3 || link[0] != 0x05 || link[1] != 0x80 || link[2] != 1 {
                return Ok(Parsed::Offline);
            }
            req[1] = 0x90;
            ch.send(&req, 300)?;
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(30));
                if let Ok(resp) = ch.receive(0x05, 300) {
                    if resp.len() >= 4
                        && resp[0] == 0x05
                        && resp[1] == 0x90
                        && resp[2] == 0x11
                        && (1..=100).contains(&resp[3])
                    {
                        return Ok(exact_battery(resp[3], None, None));
                    }
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::RogPelta => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; 64];
            req[0] = 0xcc;
            req[1] = 0x12;
            req[2] = 0x07;
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_rog_pelta_batt(r).is_some())
                .ok_or(UNAVAILABLE)?;
            let mut parsed = parse_rog_pelta_batt(&resp).ok_or(UNAVAILABLE)?;
            if let Parsed::Battery(ref mut b) = parsed {
                req[2] = 0x08;
                if let Some(cr) = dev.transact(&req, 250, |r| parse_rog_pelta_charge(r).is_some()) {
                    b.charging = parse_rog_pelta_charge(&cr);
                }
            }
            Ok(parsed)
        }
        ProtoKind::ZebronicsF6 => {
            let flen = usize::from(i.feature_len).clamp(6, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let resp = ch.receive(0x06, 300)?;
            if resp.len() >= 6 && resp[0] == 0x06 && (1..=100).contains(&resp[5]) {
                Ok(exact_battery(resp[5], None, None))
            } else {
                Err(UNAVAILABLE.into())
            }
        }
        ProtoKind::JabraGnp => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(64, 65)];
            const SEQ: u8 = 0x20;
            req[..7].copy_from_slice(&[0x05, 0x04, 0x00, SEQ, 0x46, 0x12, 0x02]);
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_jabra_gnp(r, SEQ).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_jabra_gnp(&resp, SEQ).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::EposH3Pro { wired } => {
            let mut dev = HidDevice::open(i)?;
            let req = build_epos_h3pro(wired, usize::from(i.output_len));
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_epos_h3pro(r, wired).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_epos_h3pro(&resp, wired).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::JblFeature => {
            let flen = usize::from(i.feature_len).clamp(2, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let online = ch.receive(0x68, 300)?;
            if online.len() < 2 || online[0] != 0x68 {
                return Err(UNAVAILABLE.into());
            }
            if online[1] != 1 {
                return Ok(Parsed::Offline);
            }
            let batt = ch.receive(0x49, 300)?;
            if batt.len() >= 2 && batt[0] == 0x49 && (1..=100).contains(&batt[1]) {
                Ok(estimated_battery(batt[1], None))
            } else {
                Err(UNAVAILABLE.into())
            }
        }
        ProtoKind::JieliTlv => {
            let mut dev = HidDevice::open(i)?;
            let req = build_jieli_tlv(1, 0x11, 0x01, usize::from(i.output_len));
            let resp = transact_any(&mut dev, &req, QUERY_TIMEOUT_MS, |r| parse_jieli_tlv(r, 1).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_jieli_tlv(&resp, 1).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::RogAvneraHs { pid } => {
            let flen = usize::from(i.feature_len).clamp(64, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            if pid == 0x1963 {
                req[..9].copy_from_slice(&[0xff, 0x07, 0x00, 0xfd, 0x04, 0x0c, 0xf1, 0x02, 0x01]);
            } else {
                req[..10].copy_from_slice(&[0xff, 0x08, 0x00, 0xfd, 0x04, 0x12, 0xf1, 0x03, 0x52, 0x01]);
            }
            ch.send(&req, 300)?;
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(if pid == 0x1963 { 50 } else { 35 }));
                if let Ok(resp) = ch.receive(0xff, 300) {
                    if let Some(parsed) = parse_rog_avnera_hs(&resp, pid) {
                        return Ok(parsed);
                    }
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::ChaosM2 { wired } => {
            let mut dev = HidDevice::open(i)?;
            let mut req = vec![0u8; usize::from(i.output_len).clamp(33, 65)];
            req[0] = 0x02;
            req[1] = 0x11;
            req[2] = if wired { 0x01 } else { 0x02 };
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_chaos_m2(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_chaos_m2(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::CrocirisX7 => {
            let mut dev = HidDevice::open(i)?;
            let len = usize::from(i.output_len).clamp(64, 65);
            let off = usize::from(len >= 65);
            let mut req = vec![0u8; len];
            req[off] = 0xaa;
            req[off + 1] = 0x12;
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_crociris_x7(r).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_crociris_x7(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::DeluxM618 => {
            let mut dev = HidDevice::open(i)?;
            let req = build_delux_m618();
            let resp = dev
                .transact(&req, QUERY_TIMEOUT_MS, |r| parse_delux_m618(r, i.product_id).is_some())
                .ok_or(UNAVAILABLE)?;
            parse_delux_m618(&resp, i.product_id).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::DeluxM800 => {
            let flen = usize::from(i.feature_len).clamp(33, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            req[0] = 0x0c;
            req[1] = 0x01;
            req[2] = 0x20;
            req[4] = 0x01;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(50));
            let resp = ch.receive(0x0c, 300)?;
            parse_delux_m800(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::LenovoM6xPro { is_8k } => {
            if is_8k {
                let mut dev = HidDevice::open(i)?;
                let req = build_delux_m618();
                let resp = dev
                    .transact(&req, QUERY_TIMEOUT_MS, |r| parse_lenovo_m6x_pro(r, true).is_some())
                    .ok_or(UNAVAILABLE)?;
                parse_lenovo_m6x_pro(&resp, true).ok_or_else(|| UNAVAILABLE.into())
            } else {
                let mut ch = feature::FeatureChannel::open_with_length(i, 33)?;
                let mut req = [0u8; 33];
                req[0] = 0x0c;
                req[1] = 0x01;
                req[2] = 0x20;
                ch.send(&req, 300)?;
                std::thread::sleep(Duration::from_millis(100));
                let resp = ch.receive(0x0c, 300)?;
                parse_lenovo_m6x_pro(&resp, false).ok_or_else(|| UNAVAILABLE.into())
            }
        }
        ProtoKind::NinjutsoV3 => {
            let flen = usize::from(i.feature_len).clamp(16, 65);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            req[0] = 0x06;
            req[1] = 0x12;
            req[4] = 0x01;
            ch.send(&req, 300)?;
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(30));
                if let Ok(resp) = ch.receive(0x06, 300) {
                    if resp.len() >= 9 && resp[0] == 0x06 && resp[1] == 0x12 && (1..=100).contains(&resp[8]) {
                        return Ok(exact_battery(resp[8], None, None));
                    }
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::XiaomiM002 { prefix } => {
            let flen = usize::from(i.feature_len).clamp(6, 64);
            let mut ch = feature::FeatureChannel::open_with_length(i, flen)?;
            let mut req = vec![0u8; flen];
            req[0] = 0x05;
            req[1] = prefix;
            req[2] = 0x16;
            ch.send(&req, 300)?;
            std::thread::sleep(Duration::from_millis(80));
            let resp = ch.receive(0x05, 300)?;
            parse_xiaomi_m002(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::CherryMw5500 => {
            let mut ch = feature::FeatureChannel::open_with_length(i, 9)?;
            let mut req = [0u8; 9];
            req[1] = 0x82;
            ch.send(&req, 300)?;
            let mut dev = HidDevice::open_read_only(i)?;
            let resp = dev.read_report(300).ok_or(UNAVAILABLE)?;
            parse_cherry_mw5500(&resp).ok_or_else(|| UNAVAILABLE.into())
        }
        ProtoKind::HpEngineer1 => {
            let mut dev = HidDevice::open(i)?;
            let link_req = [0xb5u8, 0x01, 0, 0, 0, 0, 0, 0];
            let lresp = dev
                .transact(&link_req, 250, |r| {
                    r.len() == 8 && r[0] == 0xb5 && r[1] == 0x01 && r[2] == 0x01 && r[3] == 0x38
                        && matches!(r[4], 0x00 | 0x1f)
                })
                .ok_or(UNAVAILABLE)?;
            let link_offline = lresp[4] == 0x1f;
            let reg_req = [0xb5u8, 0x05, 0x00, 0x60, 0, 0, 0, 0];
            if !dev.write_output(&reg_req, 200) {
                return Err(UNAVAILABLE.into());
            }
            for _ in 0..24 {
                let Some(frame) = dev.read_report(80) else { break; };
                if let Some(parsed) = parse_hp_engineer1(&frame, link_offline) {
                    return Ok(parsed);
                }
            }
            Err(UNAVAILABLE.into())
        }
        ProtoKind::RawmJson { wired } => {
            let mut dev = HidDevice::open(i)?;
            let olen = usize::from(i.output_len).clamp(64, 65);
            let off0 = usize::from(olen >= 65);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let stages: &[bool] = if wired { &[false] } else { &[false, true] };
            for &use_c0 in stages {
                let mut req = vec![0u8; olen];
                let mut o = off0;
                if use_c0 {
                    req[o] = 0xc0;
                    o += 1;
                }
                req[o..o + 6].copy_from_slice(&[0x8d, 0x01, 0x0d, 0x03, 0x00, 0x00]);
                req[o + 6..o + 14].copy_from_slice(&ts.to_le_bytes());
                if !(dev.write_output(&req, 200) || dev.write_control_output(&req, 200)) {
                    continue;
                }
                let mut accum = Vec::with_capacity(512);
                let max_polls = if !wired && !use_c0 { 8 } else { 24 };
                for _ in 0..max_polls {
                    let mut poll = vec![0u8; olen];
                    let mut po = off0;
                    if use_c0 {
                        poll[po] = 0xc0;
                        po += 1;
                    }
                    poll[po..po + 3].copy_from_slice(&[0x84, 0x0e, 0x04]);
                    if !(dev.write_output(&poll, 120) || dev.write_control_output(&poll, 120)) {
                        break;
                    }
                    let Some(frame) = dev.read_report(60) else { continue; };
                    accum.extend_from_slice(&frame);
                    if let Some(parsed) = parse_rawm_json(&accum) {
                        return Ok(parsed);
                    }
                    if accum.len() >= 2048 {
                        break;
                    }
                }
            }
            Err(UNAVAILABLE.into())
        }
    }
}

impl DeviceBackend for ReadonlyTable {
    fn discover(&self, _: &HidApi, interfaces: &[HidInterface]) -> Result<Vec<Target>, String> {
        let mut seen_groups = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for i in interfaces {
            let Some(entry) = match_entry(i) else { continue; };
            let group = channel::collection_group(i);
            if !seen_groups.insert(group) {
                continue;
            }
            out.push(target(i, entry));
        }
        Ok(out)
    }

    fn read(&self, _: &HidApi, t: &Target, _: bool) -> Result<Snapshot, String> {
        let i = t.hid()?;
        if t.backend != BackendId::ReadonlyTable || t.address != 0 {
            return Err(UNAVAILABLE.into());
        }
        let entry = match_entry(i).ok_or(UNAVAILABLE)?;
        let lock = channel::lock(&channel::collection_group(i));
        let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let started = Instant::now();
        let result = query_entry(i, entry);
        trace::record(
            i,
            BackendId::ReadonlyTable,
            "query-battery",
            0,
            0,
            0,
            0,
            started,
            match &result {
                Ok(Parsed::Battery(_)) => trace::Outcome::Ok,
                Ok(Parsed::Offline) => trace::Outcome::NoReply,
                Err(_) => trace::Outcome::InvalidData,
            },
        );
        let parsed = result?;
        let mut out_target = target(i, entry);
        out_target.verified_identity = true;
        match parsed {
            Parsed::Battery(battery) => Ok(Snapshot {
                target: out_target,
                battery: Some(battery),
                battery_at: Some(Instant::now()),
                battery_unavailable: false,
                connected: true,
                dpi: Dpi::default(),
                polling_rate: Default::default(),
                sensor_mode: Default::default(),
            }),
            Parsed::Offline => Ok(Snapshot {
                target: out_target,
                battery: None,
                battery_at: None,
                battery_unavailable: false,
                connected: false,
                dpi: Dpi::default(),
                polling_rate: Default::default(),
                sensor_mode: Default::default(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iface(
        vid: u16,
        pid: u16,
        up: u16,
        u: u16,
        mi: u8,
        lens: (u16, u16, u16),
    ) -> HidInterface {
        HidInterface {
            path: format!(
                r"\\?\hid#vid_{vid:04x}&pid_{pid:04x}&mi_{mi:02x}&col01#8&1234&0000#{{hid}}"
            ),
            vendor_id: vid,
            product_id: pid,
            usage_page: up,
            usage: u,
            input_len: lens.0,
            output_len: lens.1,
            feature_len: lens.2,
            product: String::new(),
            serial: String::new(),
        }
    }

    #[test]
    fn corsair_bragi_and_void_elite_parsers_cover_both_shapes_and_offline() {
        assert_eq!(parse_corsair_bragi_raw(&[0x01, 0x02, 0x00, 0x76, 0x03]), Some(886));
        assert_eq!(parse_corsair_bragi_raw(&[0x00, 0x01, 0x09, 0x02, 0x00, 0xE8, 0x03]), Some(1000));
        assert_eq!(parse_corsair_bragi_raw(&[0x02, 0x02, 0x00, 0x00, 0x00]), None);

        assert_eq!(
            parse_corsair_void_elite(&[0x64, 0x00, 74, 0xb1, 0x01]),
            Some(exact_battery(74, Some(false), None))
        );
        assert_eq!(
            parse_corsair_void_elite(&[0x64, 0x00, 74, 0xb1, 0x04]),
            Some(exact_battery(74, Some(true), None))
        );
        assert_eq!(
            parse_corsair_void_elite(&[0x64, 0x00, 0x00, 0xb1, 0x00]),
            Some(Parsed::Offline)
        );
    }

    #[test]
    fn steelseries_keyboard_parser_handles_steps_and_percentages() {
        assert_eq!(
            parse_steelseries_aerox(&[0x00, 0xd2, 0x80 | 15]),
            Some(estimated_battery(70, Some(true)))
        );
        assert_eq!(
            parse_steelseries_aerox(&[0xd2, 85]),
            Some(exact_battery(85, Some(false), None))
        );
    }

    #[test]
    fn keychron_and_nordic_mouse_parsers_validate_headers_and_checksums() {
        let mut kb = vec![0u8; 64];
        kb[0] = 0xb4;
        kb[1] = 0x06;
        kb[20] = 92;
        assert_eq!(parse_keychron_keyboard(&kb), Some(exact_battery(92, None, None)));

        let mut telink = vec![0u8; 21];
        telink[0] = 0x51;
        telink[1] = 0x06;
        telink[2] = 0x01;
        telink[11] = 77;
        telink[12] = 0x01;
        assert_eq!(parse_keychron_telink(&telink), Some(exact_battery(77, Some(true), None)));

        let req = build_nordic_mouse(true, 64);
        assert_eq!(req[0], 0x41);
        assert_eq!(req[2], 0x81);
        assert_eq!(req[3], 0x01);
        let mut nordic_v2 = vec![0u8; 64];
        nordic_v2[0] = 0x41;
        nordic_v2[3] = 0x01;
        nordic_v2[6] = 0x34;
        nordic_v2[7] = 0x34;
        nordic_v2[10] = 1;
        nordic_v2[11] = 88;
        assert_eq!(parse_nordic_mouse(&nordic_v2), Some(exact_battery(88, Some(true), None)));
    }

    #[test]
    fn dualshock4_switch_and_beitong_gamepad_parsers_work_correctly() {
        let mut ds4_usb = vec![0u8; 64];
        ds4_usb[0] = 0x01;
        ds4_usb[30] = 0x10 | 7; // cable + level 7 => 75% charging
        assert_eq!(parse_dualshock4(&ds4_usb, false), Some(estimated_battery(75, Some(true))));
        ds4_usb[31] = 0x04; // 0BA0 dongle disconnected bit
        assert_eq!(parse_dualshock4(&ds4_usb, true), Some(Parsed::Offline));

        let mut ds4_bt = vec![0u8; 78];
        ds4_bt[0] = 0x11;
        ds4_bt[32] = 8; // battery level 8 => 85% discharging
        assert_eq!(parse_dualshock4(&ds4_bt, false), Some(estimated_battery(85, Some(false))));

        assert_eq!(
            parse_switch_pro(&[0x30, 0x00, (3 << 5) | (1 << 4)]),
            Some(estimated_battery(75, Some(true)))
        );
        assert_eq!(
            parse_beitong_kp40(&[0x02, 0x15, 62, 0x00, 0x51]),
            Some(exact_battery(62, Some(true), None))
        );
        assert_eq!(parse_beitong_kp40(&[0x02, 0x15, 62, 0x00, 0x99]), None);
    }

    #[test]
    fn compx_vaxee_and_coolermaster_parsers_validate_payloads() {
        let mut compx = build_compx17_battery();
        compx[6] = 83;
        compx[7] = 1;
        compx[8] = 0x0f;
        compx[9] = 0xa0; // 4000 mV
        let head: [u8; 16] = compx[..16].try_into().unwrap();
        compx[16] = compx_checksum(&head);
        assert_eq!(
            parse_compx17(&compx),
            Some(exact_battery(83, Some(true), Some(4000)))
        );
        compx[16] ^= 0xff;
        assert_eq!(parse_compx17(&compx), None);

        assert_eq!(parse_vaxee(&[0x0e, 0, 0, 0, 0, 14]), Some(estimated_battery(70, None)));
        assert_eq!(parse_vaxee(&[0x0e, 0, 0, 0, 0, 21]), None);

        let mut cm = vec![0u8; 13];
        cm[0] = 0x00;
        cm[1] = 0x47;
        cm[2] = 0x81;
        cm[11] = 55;
        cm[12] = 0;
        assert_eq!(parse_cooler_master_mm(&cm), Some(exact_battery(55, Some(false), None)));
    }

    #[test]
    fn table_matching_selects_exact_entries_and_excludes_existing_backends() {
        let k65 = iface(0x1b1c, 0x2b07, 0xff42, 0x0001, 1, (65, 65, 0));
        assert_eq!(match_entry(&k65).map(|e| e.name), Some("Corsair K65 PLUS Wireless"));

        let apex = iface(0x1038, 0x1644, 0xffc0, 0x0001, 3, (65, 65, 0));
        assert_eq!(match_entry(&apex).map(|e| e.name), Some("SteelSeries Apex Pro TKL Wireless"));

        // 现有 SteelSeries Nova 耳机（0x2232）绝不能被 readonly_table 误匹配。
        let nova5 = iface(0x1038, 0x2232, 0xffc0, 0x0001, 3, (65, 65, 0));
        assert!(match_entry(&nova5).is_none());

        // 已升级为完整读写后端的赛睿/海盗船无线鼠标不再由 readonly_table 重复认领。
        let aerox3 = iface(0x1038, 0x1838, 0xffc0, 0x0001, 3, (65, 65, 0));
        assert!(match_entry(&aerox3).is_none());
        let dark_core = iface(0x1b1c, 0x1b7f, 0xff42, 0x0001, 1, (65, 65, 0));
        assert!(match_entry(&dark_core).is_none());

        let kp40 = iface(0x20bc, 0x515c, 0x00ff, 0x0003, 1, (64, 64, 0));
        assert_eq!(match_entry(&kp40).map(|e| e.name), Some("Beitong KP40D"));

        // 现有 Razer Kraken V4 (056C)、HyperX Alpha 2 (08BE)、Logitech G PRO X 2 (0AF7) 绝不冲突。
        assert!(match_entry(&iface(0x1532, 0x056c, 0xff14, 0x0001, 3, (64, 64, 0))).is_none());
        assert!(match_entry(&iface(0x03f0, 0x08be, 0xff13, 0xff00, 3, (64, 64, 0))).is_none());
        assert!(match_entry(&iface(0x046d, 0x0af7, 0xffa0, 0x0001, 3, (64, 64, 0))).is_none());
        // WE's query and reply use different collections; no same-Feature fallback.
        assert!(match_entry(&iface(0x3367, 0x1961, 0xff02, 2, 1, (0, 0, 17))).is_none());

        // 新增品牌与通配门禁精确命中。
        assert_eq!(
            match_entry(&iface(0x1532, 0x0555, 0xff00, 0x0001, 3, (64, 64, 0))).map(|e| e.name),
            Some("Razer BlackShark V2 Pro (2023)")
        );
        assert_eq!(
            match_entry(&iface(0x373e, 0x001c, 0xffa0, 0x0001, 2, (0, 0, 65))).map(|e| e.name),
            Some("LAMZU Maya X")
        );
        // 非 vendor usage page 绝不能命中 0xFFFF 通配表项。
        assert!(match_entry(&iface(0x373e, 0x001c, 0x0001, 0x0002, 2, (0, 0, 65))).is_none());
        assert_eq!(
            match_entry(&iface(0x054c, 0x0d5e, 0xff01, 0x0020, 3, (64, 64, 0))).map(|e| e.name),
            Some("Sony PULSE 3D")
        );
    }

    #[test]
    fn razer_steelseries_and_hyperx_headset_parsers_work_accurately() {
        let mut bs2020 = [0u8; 16];
        bs2020[..9].copy_from_slice(&[0xff, 0x0f, 0x05, 0xfe, 0x12, 0x04, 0x1f, 0x08, 0x05]);
        bs2020[11] = 0x09;
        bs2020[12..14].copy_from_slice(&4050u16.to_be_bytes());
        bs2020[14] = 84;
        let parsed = parse_razer_bsv2_2020(&bs2020).unwrap();
        match parsed {
            Parsed::Battery(b) => {
                assert_eq!(b.estimated_percent, Some(84));
                assert_eq!(b.charging, Some(true));
                assert_eq!(b.voltage_mv, Some(4050));
            }
            Parsed::Offline => panic!("expected battery"),
        }

        let mut pa = [0u8; 20];
        pa[0] = 0x02;
        pa[12] = 0x21;
        pa[13] = 0x01;
        pa[15] = 73;
        assert_eq!(parse_razer_pa(&pa, 0x21), Some(73));
        assert_eq!(build_razer_pa(0x21, 0x03, 64)[5..7], [b'P', b'A']);

        assert_eq!(parse_ss_arctis1(&[0x06, 0x12, 0x01, 0x00]), Some(Parsed::Offline));
        assert_eq!(parse_ss_arctis1(&[0x06, 0x12, 0x03, 64]), Some(exact_battery(64, Some(false), None)));
        assert_eq!(parse_ss_arctis7(&[0x06, 0x18, 91, 0x00]), Some(exact_battery(91, Some(false), None)));
        assert_eq!(parse_ss_arctis9(&[0x00, 0xaa, 0x01, 0x00, 0x7f, 0x01]), Some(exact_battery(50, Some(true), None)));
        assert_eq!(parse_ss_pro_wireless(&[0x00, 3]), Some(estimated_battery(75, Some(false))));

        let mut np = [0u8; 16];
        np[0] = 0x06;
        np[6] = 6;
        np[15] = 0x02;
        assert_eq!(parse_ss_nova_pro(&np), Some(estimated_battery(75, Some(true))));
        np[15] = 0x01;
        assert_eq!(parse_ss_nova_pro(&np), None);

        let mut ne = [0u8; 16];
        ne[0] = 0x01;
        ne[1] = 0xb0;
        ne[6] = 88;
        ne[15] = 0x02;
        assert_eq!(parse_ss_nova_elite(&ne), Some(exact_battery(88, Some(true), None)));

        assert_eq!(
            parse_ss_gamebuds(&[0x00, 0xb0, 0x00, 0x00, 0x03, 0x03, 82, 65]),
            Some(exact_battery(65, Some(false), None))
        );
        assert_eq!(parse_ss_gamebuds(&[0x00, 0xb0, 0x00, 0x00, 0x00, 0x00, 82, 65]), Some(Parsed::Offline));

        assert_eq!(
            parse_hyperx_haste2(&[0x51, 0x02, 79, 1, 0, 0, 0x88, 0x0f]),
            Some(exact_battery(79, Some(true), Some(3976)))
        );
        assert_eq!(parse_hyperx_cloud3s(&[0x0c, 0, 0, 0, 0, 0x06, 54]), Some((Some(54), Some(false))));
        assert_eq!(parse_hyperx_cloud3s(&[0x0c, 0, 0, 0, 0, 0x48, 1]), Some((None, Some(true))));

        let mut fl = [0u8; 20];
        fl[0] = 0x21;
        fl[3..5].copy_from_slice(&3800u16.to_be_bytes());
        match parse_hyperx_flight(&fl).unwrap() {
            Parsed::Battery(b) => {
                assert_eq!(b.estimated_percent, Some(50));
                assert_eq!(b.charging, Some(false));
                assert_eq!(b.voltage_mv, Some(3800));
            }
            Parsed::Offline => panic!("expected battery"),
        }
    }

    #[test]
    fn sinowealth_international_brands_and_controllers_parse_cleanly() {
        assert_eq!(parse_sinowealth65(&[0x03, 0x00, 68, 0x01]), Some(exact_battery(68, Some(true), None)));
        assert_eq!(
            parse_sinowealth65(&[0xa1, 0x00, 0x00, 0x02, 0x00, 0x83, 0x00, 92]),
            Some(exact_battery(92, Some(false), None))
        );
        assert_eq!(build_sinowealth65(65)[3..7], [0x02, 0x02, 0x00, 0x83]);

        assert_eq!(parse_sony_pulse3d(&[0xb0, 0, 0, 77, 0x08]), Some(exact_battery(77, Some(false), None)));
        assert_eq!(parse_sony_pulse3d(&[0xb0, 0, 0, 0x80, 0x08]), Some(estimated_battery(100, Some(true))));
        assert_eq!(parse_sony_pulse3d(&[0xb0, 0, 0, 77, 0x00]), Some(Parsed::Offline));

        assert_eq!(
            parse_logi_astro(&[0x02, 0x0c, 0, 0, 0x06, 0, 81, 0, 1]),
            Some(exact_battery(81, Some(true), None))
        );
        assert_eq!(
            parse_audeze_maxwell(&[0x05, 0x5d, 0, 0, 0xd6, 0x0c, 66]),
            Some(exact_battery(66, Some(false), None))
        );
        assert_eq!(parse_jbl_q910(&[0x08, 49]), Some(exact_battery(49, Some(false), None)));
        assert_eq!(
            parse_alienware_kb(&[0x00, 0x0e, 0xa1, 93, 0x04]),
            Some(exact_battery(93, Some(true), None))
        );

        let mut nzxt = [0u8; 23];
        nzxt[0..3].copy_from_slice(&[0x4e, 0x02, 0x97]);
        nzxt[8..10].copy_from_slice(&4020u16.to_le_bytes());
        nzxt[17..19].copy_from_slice(&74u16.to_le_bytes());
        nzxt[22] = 0x01;
        assert_eq!(parse_nzxt_lift_elite(&nzxt), Some(exact_battery(74, Some(true), Some(4020))));

        let mut msi = [0u8; 16];
        msi[1] = 0x0f;
        msi[2] = 0x20;
        msi[15] = 0x80 | 62;
        assert_eq!(parse_msi_versa(&msi, false), Some(exact_battery(62, Some(true), None)));
        assert_eq!(
            parse_msi_versa(&[0x00, 0, 0, 0, 0, 0, 0, 0x05, 0, 44, 1], true),
            Some(exact_battery(44, Some(true), None))
        );

        assert_eq!(parse_finalmouse(&[0x05, 0, 36, 1, 0], 36), Some(Parsed::Offline));
        assert_eq!(
            parse_finalmouse(&[0x05, 0, 38, 3, 87, 0xd0, 0x0f], 38),
            Some(exact_battery(87, Some(false), Some(4048)))
        );

        let mut shield = [0u8; 15];
        shield[0..3].copy_from_slice(&[0x03, 0x07, 0x00]);
        shield[14] = 58;
        assert_eq!(parse_nvidia_shield_pct(&shield), Some(58));
        shield[1] = 0x3a;
        shield[3..6].copy_from_slice(&[1, 1, 2]);
        assert_eq!(parse_nvidia_shield_charge(&shield), Some(true));

        assert_eq!(parse_amazon_luna(&[0x04, 128]), Some(exact_battery(50, Some(false), None)));
        assert_eq!(parse_steam_2025(&[0x43, 2, 71]), Some(exact_battery(71, Some(true), None)));
        assert_eq!(parse_sinput(&[0x01, 2, 42]), Some(exact_battery(42, Some(true), None)));
        assert_eq!(parse_sinput(&[0x01, 3, 0]), Some(exact_battery(100, Some(false), None)));
    }

    #[test]
    fn batch4_domestic_and_audio_parsers_and_conflict_gates_work() {
        let mut dv2 = [0u8; 22];
        dv2[0] = 0xb6;
        dv2[1] = 0x05;
        dv2[20] = 0x80 | 63;
        assert_eq!(parse_darmoshark_v2(&dv2), Some(exact_battery(63, Some(true), None)));

        assert_eq!(
            parse_rongyuan_f7(&[0x00, 0x00, 77, 0x00, 0x01, 0x01, 0x00, 0x01]),
            Some(exact_battery(77, Some(true), None))
        );
        assert_eq!(
            parse_rongyuan_f7(&[0x01, 0x00, 88, 0x00, 0x00, 0x01, 0x02]),
            Some(exact_battery(88, Some(false), None))
        );

        assert_eq!(
            parse_machenike_iton(&[0xa1, 0x50, 0x01, 0x03, 0x05, 0x02, 0x04, 0x25, 83]),
            Some(exact_battery(83, Some(false), None))
        );
        assert_eq!(parse_machenike_iton(&[0xa1, 0x50, 0x00]), Some(Parsed::Offline));
        assert_eq!(parse_machenike_iton(&[0xa1, 0x02, 0x25, 0xbc]), Some(estimated_battery(100, Some(true))));

        assert_eq!(
            parse_incott09(&[0x09, 0x89, 71, 0, 0, 0, 0, 0, 0x5a]),
            Some(exact_battery(71, Some(false), None))
        );
        assert_eq!(parse_lenovo_m6x(&[0xc0, 1, 64, 1, 0, 0]), Some(exact_battery(64, Some(true), None)));
        assert_eq!(parse_lenovo_m6x(&[0xc0, 0, 0, 0, 0, 0]), Some(Parsed::Offline));
        assert_eq!(parse_lenovo_voip(&[0x27, 0x01, 0, 0, 0, 0, 0, 52]), Some(exact_battery(52, Some(false), None)));

        let mut pelta = [0u8; 64];
        pelta[..7].copy_from_slice(&[0xcc, 0x12, 0x07, 0, 0, 0, 91]);
        assert_eq!(parse_rog_pelta_batt(&pelta), Some(exact_battery(91, None, None)));
        pelta[2] = 0x08;
        pelta[5] = 1;
        assert_eq!(parse_rog_pelta_charge(&pelta), Some(true));

        assert_eq!(
            parse_jabra_gnp(&[0x05, 0x00, 0x04, 0x20, 0xc8, 0x12, 0x02, 0x01, 86], 0x20),
            Some(exact_battery(86, Some(true), None))
        );

        let epos_req = build_epos_h3pro(false, 107);
        assert_eq!(epos_req[11], crc8_epos(&epos_req[13..17]));
        let mut epos_rep = [0u8; 19];
        epos_rep[..18].copy_from_slice(&[
            0x01, 0xeb, 0xfe, 0, 0, 0x04, 0x00, 0x04, 0x00, 0x06, 0x00, 0, 0, 0x12, 0x00, 0x03, 0x00, 69,
        ]);
        assert_eq!(parse_epos_h3pro(&epos_rep, false), Some(exact_battery(69, Some(false), None)));

        let mut jl = vec![0u8; 16];
        jl[1] = 0xfe;
        jl[2] = 1;
        jl[8] = 3; // plen = 3 (T=0x01, L=0x01, V=74)
        jl[10] = 0x01;
        jl[11] = 0x01;
        jl[12] = 74;
        let crc = crc16_ccitt_false(&jl[1..13]);
        jl[13] = (crc >> 8) as u8;
        jl[14] = (crc & 0xff) as u8;
        assert_eq!(parse_jieli_tlv(&jl, 1), Some(exact_battery(74, Some(false), None)));
        jl[14] ^= 0xff;
        assert_eq!(parse_jieli_tlv(&jl, 1), None);

        // 零冲突防回归：gearhub 3151:4026、thunderobot 369B:0234、rog FF01/FF02 均不能被误认领。
        assert!(match_entry(&iface(0x3151, 0x4026, 0xffff, 0x0002, 2, (0, 0, 65))).is_none());
        assert!(match_entry(&iface(0x369b, 0x0234, 0xffa0, 0x0002, 1, (64, 64, 0))).is_none());
        assert_eq!(
            match_entry(&iface(0x0b05, 0x1b84, 0xff00, 0x0001, 3, (64, 64, 0))).map(|e| e.name),
            Some("ASUS ROG Pelta")
        );
        assert_eq!(
            match_entry(&iface(0x38ee, 0x9999, 0xffff, 0x0002, 2, (0, 0, 65))).map(|e| e.name),
            Some("Akko / MonsGeek Wireless")
        );
    }

    #[test]
    fn batch5_longtail_parsers_and_priority_gates_work() {
        let mut h3 = [0u8; 16];
        h3[0] = 0xff;
        h3[1] = 0x12;
        h3[3] = 0xfe;
        h3[9] = 0x05;
        h3[11..13].copy_from_slice(&3800u16.to_le_bytes());
        match parse_rog_avnera_hs(&h3, 0x1963).unwrap() {
            Parsed::Battery(b) => {
                assert_eq!(b.estimated_percent, Some(75));
                assert_eq!(b.charging, Some(true));
                assert_eq!(b.voltage_mv, Some(3800));
            }
            Parsed::Offline => panic!("expected battery"),
        }

        assert_eq!(parse_chaos_m2(&[0x02, 0x03, 76]), Some(exact_battery(76, Some(false), None)));

        let mut x7 = [0u8; 10];
        x7[..9].copy_from_slice(&[0x55, 0x12, 0x05, 0x00, 0x01, 61, 0x00, 0x01, 0x01]);
        assert_eq!(parse_crociris_x7(&x7), Some(exact_battery(61, Some(true), None)));
        x7[8] = 0;
        assert_eq!(parse_crociris_x7(&x7), Some(Parsed::Offline));

        let mut m618 = [0u8; 10];
        m618[0] = 0x04;
        m618[3] = 0x1a;
        m618[8] = 84;
        m618[9] = 1;
        assert_eq!(parse_delux_m618(&m618, 0x221d), Some(exact_battery(84, Some(true), None)));

        let mut m800 = [0u8; 20];
        m800[0] = 0x0c;
        m800[2] = 0x20;
        m800[18] = 55;
        m800[19] = 1;
        assert_eq!(parse_delux_m800(&m800), Some(exact_battery(55, Some(true), None)));

        let mut m6x_pro = [0u8; 22];
        m6x_pro[0] = 0x0c;
        m6x_pro[18] = 73;
        m6x_pro[19] = 0;
        m6x_pro[21] = 1;
        assert_eq!(parse_lenovo_m6x_pro(&m6x_pro, false), Some(exact_battery(73, Some(false), None)));

        assert_eq!(
            parse_xiaomi_m002(&[0x05, 0x00, 0x16, 0x00, 0x01, 47]),
            Some(exact_battery(47, Some(true), None))
        );

        let mut mw = [0u8; 65];
        mw[9] = 89;
        mw[10] = 1;
        assert_eq!(parse_cherry_mw5500(&mw), Some(exact_battery(89, None, None)));

        assert_eq!(
            parse_hp_engineer1(&[0xb5, 0x05, 0x20, 4, 67, 0, 1, 0], false),
            Some(exact_battery(67, Some(true), None))
        );
        assert_eq!(parse_hp_engineer1(&[0xb5, 0x05, 0x20, 4, 0, 0, 0, 0], true), Some(Parsed::Offline));

        let rawm_stream = b"\x00\x84{\"battery\":92,\"charging\":true}\x00";
        assert_eq!(parse_rawm_json(rawm_stream), Some(exact_battery(92, Some(true), None)));

        // CHAOS 精确 PID 必须优先于 1915 Darmoshark 通配；248A:5B2F 由 inphic_in9 保留不冲突。
        assert_eq!(
            match_entry(&iface(0x1915, 0x540c, 0xff0a, 0x0001, 1, (64, 64, 0))).map(|e| e.name),
            Some("CHAOS M2 PRO")
        );
        assert!(match_entry(&iface(0x248a, 0x5b2f, 0xff00, 0x0001, 1, (0, 0, 33))).is_none());
        // VID=0x3554 的 FF02:0002 17B CompX 鼠标（如 EWEADN 8K 3554:F517）由 CompX 后端独占，不得重复认领。
        for pid in [0xf5f4, 0xf5f7, 0xf517, 0xf5f6, 0xf515] {
            assert!(match_entry(&iface(0x3554, pid, 0xff02, 0x0002, 1, (17, 17, 0))).is_none());
        }

        // Keychron Telink 11 字节短帧与 12 字节 0x51 前缀短帧不得越界 panic。
        let mut telink_11 = [0u8; 11];
        telink_11[0] = 0x06;
        telink_11[1] = 0x01;
        telink_11[10] = 84;
        assert_eq!(parse_keychron_telink(&telink_11), Some(exact_battery(84, None, None)));

        let mut telink_prefixed_12 = [0u8; 12];
        telink_prefixed_12[0] = 0x51;
        telink_prefixed_12[1] = 0x06;
        telink_prefixed_12[2] = 0x01;
        telink_prefixed_12[11] = 63;
        assert_eq!(parse_keychron_telink(&telink_prefixed_12), Some(exact_battery(63, None, None)));

        let mut telink_12 = [0u8; 12];
        telink_12[0] = 0x06;
        telink_12[1] = 0x01;
        telink_12[10] = 88;
        telink_12[11] = 0x01;
        assert_eq!(parse_keychron_telink(&telink_12), Some(exact_battery(88, Some(true), None)));
    }
}
