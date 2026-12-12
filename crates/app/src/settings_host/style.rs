//! Visual tokens, system accent resolution, and motion state for native Settings.

use pecofence_platform::{sysparams, theme::accent_palette};
use pecofence_render::{
    motion::{Curve, Fades, FAST, Tween},
    theme::ThemeMode,
};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows_canvas::ColorF;

/// Window-level spacing and geometry tokens (DIPs).
pub const NAV_W: f32 = 196.0;
pub const TOPBAR_H: f32 = 52.0;
pub const CTRL_RADIUS: f32 = 6.0;
pub const CARD_RADIUS: f32 = 10.0;
pub const PAGE_PAD_X: f32 = 32.0;
pub const PAGE_MAX_W: f32 = 680.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    General,
    Appearance,
    Fences,
    Dock,
    Widgets,
    Tools,
    Clipboard,
    Layout,
    About,
}

impl Page {
    pub const ALL: &'static [(Page, &'static str, &'static str)] = &[
        (Page::General, "常规", "\u{E713}"),
        (Page::Appearance, "外观", "\u{E790}"),
        (Page::Fences, "分区", "\u{E8A9}"),
        (Page::Dock, "Dock", "\u{E737}"),
        (Page::Widgets, "外设电量", "\u{E83F}"),
        (Page::Tools, "截图", "\u{E7A8}"),
        (Page::Clipboard, "剪贴板", "\u{F0E3}"),
        (Page::Layout, "整理", "\u{E8FD}"),
        (Page::About, "关于", "\u{E946}"),
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::Appearance => "外观",
            Self::Fences => "分区",
            Self::Dock => "Dock",
            Self::Widgets => "外设电量",
            Self::Tools => "截图",
            Self::Clipboard => "剪贴板",
            Self::Layout => "整理",
            Self::About => "关于",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FenceSubTab {
    General,
    Appearance,
    Portal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyTarget {
    Launcher,
    Peek,
    Clipboard,
    ToolsCapture,
}

impl HotkeyTarget {
    pub fn tools_path(self) -> Option<&'static str> {
        match self {
            Self::ToolsCapture => Some("captureHotkey"),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnVariant {
    Primary,
    Secondary,
    Danger,
    Pill(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

/// Interactive hit-target identifiers for unified Direct2D hover, press, and click dispatch.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HitId {
    Nav(Page),
    SearchClear,
    SearchJump(Page, String),
    SettingToggle(String),
    SettingButton(String, String),
    SettingCombo(String),
    SettingSlider(String),
    DockFenceToggle(String),
    WidgetToggle(String),
    WidgetAction(String, String),
    WidgetField(pecofence_core::widgets::WidgetField),
    WidgetEditorBack,
    WidgetOpacitySlider,
    WidgetOpacityReset,
    WidgetSource(pecofence_core::widgets::WeatherSource),
    CityDropdownToggle(String),
    FenceSelect(String),
    FenceTab(FenceSubTab),
    FenceBool(String, String),
    FenceSlider(String, String),
    FenceCombo(String, String),
    FenceSwatch(String, String, Option<String>),
    FenceAction(String, String),
    HotkeyRecord(HotkeyTarget),
    HotkeyAction(HotkeyTarget, &'static str),
    HotkeyPreset(u32, u32),
    RuleTemplate(String),
    RuleToggle(usize),
    RuleMove(usize, i32),
    RuleDelete(usize),
    SnapshotRestore(String),
    SnapshotDelete(String),
    BackupRestore(String),
    DropdownItem(usize),
    ToastClose,
    ScrollbarThumb,
}

#[derive(Clone, Debug)]
pub struct Palette {
    pub bg: ColorF,
    pub nav_bg: ColorF,
    pub nav_hover: ColorF,
    pub nav_active: ColorF,
    pub card: ColorF,
    pub card_alt: ColorF,
    pub card_hover: ColorF,
    pub card_border: ColorF,
    pub divider: ColorF,
    pub text: ColorF,
    pub muted: ColorF,
    pub subtle_text: ColorF,
    pub ctrl_bg: ColorF,
    pub ctrl_hover: ColorF,
    pub ctrl_press: ColorF,
    pub ctrl_border: ColorF,
    pub toggle_off: ColorF,
    pub toggle_off_border: ColorF,
    pub toggle_knob_off: ColorF,
    pub accent: ColorF,
    pub accent_hover: ColorF,
    pub accent_soft: ColorF,
    pub accent_text: ColorF,
    pub ok: ColorF,
    pub danger: ColorF,
    pub danger_soft: ColorF,
    pub shadow: ColorF,
    pub scroll_thumb: ColorF,
    pub scroll_thumb_hover: ColorF,
    pub input_bg_u32: u32,
    pub input_text_u32: u32,
}

impl Palette {
    pub fn resolve(mode: ThemeMode, accent_override: Option<&str>) -> Self {
        let dark = mode == ThemeMode::Dark;
        let accent_rgb = parse_hex_rgb(accent_override).unwrap_or_else(|| {
            accent_palette()
                .map(|p| if dark { p.light1 } else { p.accent })
                .unwrap_or(if dark { [0x60, 0xCD, 0xFF] } else { [0x00, 0x67, 0xC0] })
        });
        let accent = rgb(accent_rgb);
        let accent_hover = if dark {
            mix(accent, ColorF::new(1.0, 1.0, 1.0, 1.0), 0.12)
        } else {
            mix(accent, ColorF::new(0.0, 0.0, 0.0, 1.0), 0.10)
        };
        let accent_text = contrast_on(accent_rgb);

        if dark {
            Self {
                bg: hex(0x15161A),
                nav_bg: hex(0x111215),
                nav_hover: ColorF::new(1.0, 1.0, 1.0, 0.045),
                nav_active: ColorF::new(1.0, 1.0, 1.0, 0.085),
                card: hex(0x1C1D22),
                card_alt: hex(0x23252C),
                card_hover: hex(0x22242B),
                card_border: ColorF::new(1.0, 1.0, 1.0, 0.07),
                divider: ColorF::new(1.0, 1.0, 1.0, 0.06),
                text: hex(0xF2F3F5),
                muted: hex(0x8B909A),
                subtle_text: hex(0x5E646F),
                ctrl_bg: hex(0x22242A),
                ctrl_hover: hex(0x2B2E36),
                ctrl_press: hex(0x1E2026),
                ctrl_border: ColorF::new(1.0, 1.0, 1.0, 0.10),
                toggle_off: hex(0x2B2E36),
                toggle_off_border: ColorF::new(1.0, 1.0, 1.0, 0.14),
                toggle_knob_off: hex(0xD2D6DF),
                accent,
                accent_hover,
                accent_soft: ColorF::new(accent.r, accent.g, accent.b, 0.16),
                accent_text,
                ok: hex(0x4CC38A),
                danger: hex(0xF26868),
                danger_soft: ColorF::new(0.95, 0.41, 0.41, 0.14),
                shadow: ColorF::new(0.0, 0.0, 0.0, 0.42),
                scroll_thumb: ColorF::new(1.0, 1.0, 1.0, 0.18),
                scroll_thumb_hover: ColorF::new(1.0, 1.0, 1.0, 0.36),
                input_bg_u32: 0x002A_2422,
                input_text_u32: 0x00F5_F3F2,
            }
        } else {
            Self {
                bg: hex(0xF9F9FB),
                nav_bg: hex(0xF3F4F6),
                nav_hover: ColorF::new(0.0, 0.0, 0.0, 0.035),
                nav_active: ColorF::new(0.0, 0.0, 0.0, 0.065),
                card: hex(0xFFFFFF),
                card_alt: hex(0xF3F4F6),
                card_hover: hex(0xF7F8FA),
                card_border: ColorF::new(0.0, 0.0, 0.0, 0.07),
                divider: ColorF::new(0.0, 0.0, 0.0, 0.055),
                text: hex(0x16171A),
                muted: hex(0x6E737D),
                subtle_text: hex(0x9BA0AA),
                ctrl_bg: hex(0xFFFFFF),
                ctrl_hover: hex(0xF4F5F7),
                ctrl_press: hex(0xEBEDF0),
                ctrl_border: ColorF::new(0.0, 0.0, 0.0, 0.10),
                toggle_off: hex(0xDFE2E8),
                toggle_off_border: ColorF::new(0.0, 0.0, 0.0, 0.08),
                toggle_knob_off: hex(0xFFFFFF),
                accent,
                accent_hover,
                accent_soft: ColorF::new(accent.r, accent.g, accent.b, 0.11),
                accent_text,
                ok: hex(0x18794E),
                danger: hex(0xC92A2A),
                danger_soft: ColorF::new(0.79, 0.16, 0.16, 0.10),
                shadow: ColorF::new(0.0, 0.0, 0.0, 0.12),
                scroll_thumb: ColorF::new(0.0, 0.0, 0.0, 0.18),
                scroll_thumb_hover: ColorF::new(0.0, 0.0, 0.0, 0.36),
                input_bg_u32: 0x00FF_FFFF,
                input_text_u32: 0x001A_1716,
            }
        }
    }
}

pub fn hex(rgb_hex: u32) -> ColorF {
    ColorF::new(
        ((rgb_hex >> 16) & 0xFF) as f32 / 255.0,
        ((rgb_hex >> 8) & 0xFF) as f32 / 255.0,
        (rgb_hex & 0xFF) as f32 / 255.0,
        1.0,
    )
}

pub fn rgb(c: [u8; 3]) -> ColorF {
    ColorF::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, 1.0)
}

pub fn parse_hex_color(raw: Option<&str>) -> Option<ColorF> {
    parse_hex_rgb(raw).map(rgb)
}

pub fn parse_hex_rgb(raw: Option<&str>) -> Option<[u8; 3]> {
    let s = raw?.trim();
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some([r, g, b])
}

pub fn mix(a: ColorF, b: ColorF, t: f32) -> ColorF {
    let t = t.clamp(0.0, 1.0);
    ColorF::new(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

pub fn with_alpha(c: ColorF, a: f32) -> ColorF {
    ColorF::new(c.r, c.g, c.b, (c.a * a).clamp(0.0, 1.0))
}

fn contrast_on(rgb_val: [u8; 3]) -> ColorF {
    let lin = |v: u8| {
        let s = v as f32 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * lin(rgb_val[0]) + 0.7152 * lin(rgb_val[1]) + 0.0722 * lin(rgb_val[2]);
    if lum > 0.36 {
        ColorF::new(0.08, 0.09, 0.11, 1.0)
    } else {
        ColorF::new(1.0, 1.0, 1.0, 1.0)
    }
}

#[derive(Clone, Debug)]
pub struct ToastState {
    pub message: String,
    pub kind: ToastKind,
    pub reveal: Tween,
    pub expires_at: Instant,
    pub closing: bool,
}

/// Central motion controller shared across all Settings pages.
pub struct AnimState {
    pub enabled: bool,
    pub scroll: Tween,
    pub page_enter: Tween,
    pub nav_y: Tween,
    pub fence_sel_y: Tween,
    pub fence_sel_init: bool,
    pub fence_tab_x: Tween,
    pub fence_tab_w: Tween,
    pub fence_tab_init: bool,
    pub hover_fades: Fades<u64>,
    pub press_fades: Fades<u64>,
    last_hover: Option<u64>,
    last_press: Option<u64>,
    pub toggles: HashMap<String, Tween>,
    pub dropdown_open: Tween,
    pub toast: Option<ToastState>,
}

fn hit_key(id: &HitId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

impl AnimState {
    pub fn new(now: Instant) -> Self {
        Self {
            enabled: sysparams::client_area_animation(),
            scroll: Tween::at(0.0, now),
            page_enter: Tween::at(1.0, now),
            nav_y: Tween::at(0.0, now),
            fence_sel_y: Tween::at(0.0, now),
            fence_sel_init: false,
            fence_tab_x: Tween::at(0.0, now),
            fence_tab_w: Tween::at(0.0, now),
            fence_tab_init: false,
            hover_fades: Fades::new(
                Duration::from_millis(95),
                Duration::from_millis(145),
                Curve::Decelerate,
            ),
            press_fades: Fades::new(
                Duration::from_millis(60),
                Duration::from_millis(110),
                Curve::Decelerate,
            ),
            last_hover: None,
            last_press: None,
            toggles: HashMap::new(),
            dropdown_open: Tween::at(0.0, now),
            toast: None,
        }
    }

    pub fn refresh_system_setting(&mut self) {
        self.enabled = sysparams::client_area_animation();
    }

    fn dur(&self, d: Duration) -> Duration {
        if self.enabled { d } else { Duration::ZERO }
    }

    pub fn set_scroll_target(&mut self, y: f32, now: Instant) {
        let dur = self.dur(FAST);
        if dur.is_zero() {
            self.scroll = Tween::at(y, now);
        } else {
            self.scroll.retarget(y, dur, Curve::Decelerate, now);
        }
    }

    pub fn snap_scroll(&mut self, y: f32, now: Instant) {
        self.scroll = Tween::at(y, now);
    }

    pub fn trigger_page_enter(&mut self, nav_target_y: f32, now: Instant) {
        let d_page = self.dur(Duration::from_millis(280));
        let d_nav = self.dur(Duration::from_millis(260));
        self.fence_sel_init = false;
        self.fence_tab_init = false;
        if d_page.is_zero() {
            self.page_enter = Tween::at(1.0, now);
            self.nav_y = Tween::at(nav_target_y, now);
        } else {
            self.page_enter = Tween::new(0.0, 1.0, d_page, Curve::FluentSpring, now);
            self.nav_y
                .retarget(nav_target_y, d_nav, Curve::FluentSpring, now);
        }
    }

    pub fn sync_fence_sel(&mut self, target_y: f32, now: Instant) -> f32 {
        let d = self.dur(Duration::from_millis(220));
        if !self.fence_sel_init || d.is_zero() {
            self.fence_sel_y = Tween::at(target_y, now);
            self.fence_sel_init = true;
        } else if (self.fence_sel_y.target() - target_y).abs() > 0.5 {
            self.fence_sel_y
                .retarget(target_y, d, Curve::FluentSpring, now);
        }
        self.fence_sel_y.value_at(now)
    }

    pub fn sync_fence_tab(&mut self, target_x: f32, target_w: f32, now: Instant) -> (f32, f32) {
        let d = self.dur(Duration::from_millis(220));
        if !self.fence_tab_init || d.is_zero() {
            self.fence_tab_x = Tween::at(target_x, now);
            self.fence_tab_w = Tween::at(target_w, now);
            self.fence_tab_init = true;
        } else if (self.fence_tab_x.target() - target_x).abs() > 0.5
            || (self.fence_tab_w.target() - target_w).abs() > 0.5
        {
            self.fence_tab_x
                .retarget(target_x, d, Curve::FluentSpring, now);
            self.fence_tab_w
                .retarget(target_w, d, Curve::FluentSpring, now);
        }
        (self.fence_tab_x.value_at(now), self.fence_tab_w.value_at(now))
    }

    pub fn toggle_value(&mut self, key: &str, target: bool, now: Instant) -> f32 {
        let to = if target { 1.0 } else { 0.0 };
        let d = self.dur(Duration::from_millis(220));
        let entry = self
            .toggles
            .entry(key.to_string())
            .or_insert_with(|| Tween::at(to, now));
        if (entry.target() - to).abs() > f32::EPSILON {
            if d.is_zero() {
                *entry = Tween::at(to, now);
            } else {
                entry.retarget(to, d, Curve::FluentSpring, now);
            }
        }
        entry.value_at(now)
    }

    pub fn show_toast(&mut self, msg: impl Into<String>, kind: ToastKind, now: Instant) {
        let d = self.dur(Duration::from_millis(240));
        let reveal = if d.is_zero() {
            Tween::at(1.0, now)
        } else {
            Tween::new(0.0, 1.0, d, Curve::FluentSpring, now)
        };
        self.toast = Some(ToastState {
            message: msg.into(),
            kind,
            reveal,
            expires_at: now + Duration::from_millis(3200),
            closing: false,
        });
    }

    pub fn tick_toast(&mut self, now: Instant) {
        let d = self.dur(FAST);
        if let Some(t) = self.toast.as_mut() {
            if !t.closing && now >= t.expires_at {
                t.closing = true;
                if d.is_zero() {
                    t.reveal = Tween::at(0.0, now);
                } else {
                    t.reveal.retarget(0.0, d, Curve::Accelerate, now);
                }
            }
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.closing && t.reveal.is_done(now))
        {
            self.toast = None;
        }
    }

    pub fn dismiss_toast(&mut self, now: Instant) {
        let d = self.dur(Duration::from_millis(130));
        if let Some(t) = self.toast.as_mut() {
            if !t.closing {
                t.closing = true;
                if d.is_zero() {
                    self.toast = None;
                } else {
                    t.reveal.retarget(0.0, d, Curve::Accelerate, now);
                }
            }
        }
    }

    pub fn open_dropdown(&mut self, open: bool, now: Instant) {
        let to = if open { 1.0 } else { 0.0 };
        let d = self.dur(if open {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(130)
        });
        if d.is_zero() {
            self.dropdown_open = Tween::at(to, now);
        } else if open {
            self.dropdown_open = Tween::new(0.0, 1.0, d, Curve::FluentSpring, now);
        } else {
            self.dropdown_open.retarget(0.0, d, Curve::Accelerate, now);
        }
    }

    pub fn update_pointer(&mut self, hover: Option<&HitId>, press: Option<&HitId>, now: Instant) {
        let animate = self.enabled;
        let hk = hover.map(hit_key);
        let pk = press.map(hit_key);
        if self.last_hover != hk {
            if let Some(prev) = self.last_hover {
                self.hover_fades.set(animate, prev, 0.0, now);
            }
            if let Some(h) = hk {
                self.hover_fades.set(animate, h, 1.0, now);
            }
            self.last_hover = hk;
        }
        if self.last_press != pk {
            if let Some(prev) = self.last_press {
                self.press_fades.set(animate, prev, 0.0, now);
            }
            if let Some(p) = pk {
                self.press_fades.set(animate, p, 1.0, now);
            }
            self.last_press = pk;
        }
        self.hover_fades.prune(now, |_| true);
        self.press_fades.prune(now, |_| true);
    }

    pub fn hover_t(&self, id: &HitId, now: Instant) -> f32 {
        self.hover_fades.value(&hit_key(id), now).clamp(0.0, 1.0)
    }

    pub fn press_t(&self, id: &HitId, now: Instant) -> f32 {
        self.press_fades.value(&hit_key(id), now).clamp(0.0, 1.0)
    }

    pub fn is_busy(&self, now: Instant) -> bool {
        !self.scroll.is_done(now)
            || !self.page_enter.is_done(now)
            || !self.nav_y.is_done(now)
            || (self.fence_sel_init && !self.fence_sel_y.is_done(now))
            || (self.fence_tab_init
                && (!self.fence_tab_x.is_done(now) || !self.fence_tab_w.is_done(now)))
            || self.hover_fades.busy(now)
            || self.press_fades.busy(now)
            || !self.dropdown_open.is_done(now)
            || self.toggles.values().any(|t| !t.is_done(now))
            || self.toast.is_some()
    }
}

pub fn accent_from_state(state: &super::state::SettingsState) -> Option<&str> {
    (!state.accent.is_empty()).then_some(state.accent.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_leave_fades_out_previous_hover_instead_of_snapping_to_zero() {
        let t0 = Instant::now();
        let mut anim = AnimState::new(t0);
        anim.enabled = true;
        let a = HitId::Nav(Page::General);
        let b = HitId::Nav(Page::Appearance);

        anim.update_pointer(Some(&a), None, t0);
        let settled = t0 + Duration::from_millis(200);
        assert!((anim.hover_t(&a, settled) - 1.0).abs() < 0.01);

        // Switching pointer to B must keep A fading smoothly downward rather than dropping to 0.
        anim.update_pointer(Some(&b), None, settled);
        let mid = settled + Duration::from_millis(40);
        let a_mid = anim.hover_t(&a, mid);
        let b_mid = anim.hover_t(&b, mid);
        assert!(a_mid > 0.05 && a_mid < 0.95, "expected smooth fade-out for A, got {a_mid}");
        assert!(b_mid > 0.05 && b_mid <= 1.0, "expected smooth fade-in for B, got {b_mid}");
        assert!(anim.is_busy(mid));

        let done = settled + Duration::from_millis(260);
        anim.update_pointer(Some(&b), None, done);
        assert!(anim.hover_t(&a, done) < 0.01);
        assert!(!anim.is_busy(done));
    }
}
