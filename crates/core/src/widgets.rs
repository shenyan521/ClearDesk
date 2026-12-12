//! Desktop widgets: data model, settings, visibility/conflict rules, and free-spot placement.
//! Pure data and geometry logic; no Windows APIs so every rule is unit-tested cleanly.

mod content;
pub use content::{WidgetContent, WidgetField};

use crate::geometry::{PxRect, WorkArea};
use crate::model::NormGeometry;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type WidgetId = Uuid;

/// Minimum and maximum polling interval (seconds) exposed in Settings.
pub const MIN_POLL_INTERVAL_SECS: u32 = 5;
pub const MAX_POLL_INTERVAL_SECS: u32 = 10;
pub const DEFAULT_POLL_INTERVAL_SECS: u32 = 5;

/// Card opacity range (percent, 20..=100).
pub const MIN_WIDGET_OPACITY: u8 = 20;
pub const MAX_WIDGET_OPACITY: u8 = 100;
pub const DEFAULT_WIDGET_OPACITY: u8 = 84;

/// Overlap threshold in physical pixels: touching edges (0..=2 px) do not count as a conflict.
pub const FENCE_OVERLAP_TOLERANCE_PX: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum WidgetKind {
    /// 2.4GHz wireless dongles (ATK/VGN/Logitech/Razer/etc.) + Bluetooth + HID battery monitor.
    Battery24g,
    /// Current local or configured city weather.
    Weather,
    /// Windows SMTC music / media playback status and controls.
    Media,
    /// Lightweight CPU / RAM / GPU-VRAM / network monitor with CPU/GPU temperatures.
    Performance,
    /// Clean desktop clock and date.
    Clock,
    /// Manual priority-0 standby cache reclamation; never trims active application memory.
    MemoryCleaner,
    Calendar,
    Network,
    /// Fixed local drives storage capacity monitor.
    Disk,
    /// Interactive desktop Pomodoro / focus countdown card.
    FocusTimer,
}

impl WidgetKind {
    // Legacy variants remain deserializable but are no longer offered for creation.
    pub const ALL: &'static [WidgetKind] = &[WidgetKind::Battery24g];

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "battery24g" | "battery" | "2.4g" | "24g" => Some(Self::Battery24g),
            "weather" => Some(Self::Weather),
            "media" | "music" => Some(Self::Media),
            "performance" | "perf" | "monitor" => Some(Self::Performance),
            "clock" | "time" => Some(Self::Clock),
            "memorycleaner" | "memory-cleaner" => Some(Self::MemoryCleaner),
            "calendar" => Some(Self::Calendar),
            "network" => Some(Self::Network),
            "disk" | "storage" => Some(Self::Disk),
            "focustimer" | "focus-timer" | "pomodoro" | "timer" => Some(Self::FocusTimer),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Battery24g => "battery24g",
            Self::Weather => "weather",
            Self::Media => "media",
            Self::Performance => "performance",
            Self::Clock => "clock",
            Self::MemoryCleaner => "memoryCleaner",
            Self::Calendar => "calendar",
            Self::Network => "network",
            Self::Disk => "disk",
            Self::FocusTimer => "focusTimer",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Battery24g => "2.4G / 外设电量",
            Self::Weather => "当前天气",
            Self::Media => "音乐播放",
            Self::Performance => "性能监控",
            Self::Clock => "时钟日期",
            Self::MemoryCleaner => "内存清理",
            Self::Calendar => "月历",
            Self::Network => "实时网速",
            Self::Disk => "磁盘空间",
            Self::FocusTimer => "专注计时",
        }
    }

    /// Default card dimensions in DIPs when created from a menu or Settings.
    pub fn default_size_dip(self) -> (f32, f32) {
        match self {
            Self::Battery24g => (390.0, 154.0),
            Self::Weather => (240.0, 136.0),
            Self::Media => (272.0, 128.0),
            Self::Performance => (276.0, 184.0),
            Self::Clock => (216.0, 108.0),
            Self::MemoryCleaner => (288.0, 228.0),
            Self::Calendar => (248.0, 216.0),
            Self::Network => (224.0, 108.0),
            Self::Disk => (264.0, 148.0),
            Self::FocusTimer => (264.0, 140.0),
        }
    }

    /// Minimum interactive card dimensions in DIPs.
    pub fn min_size_dip(self) -> (f32, f32) {
        match self {
            Self::Battery24g => (180.0, 120.0),
            Self::Weather => (176.0, 96.0),
            Self::Media => (208.0, 96.0),
            Self::Performance => (196.0, 160.0),
            Self::Clock => (152.0, 80.0),
            Self::MemoryCleaner => (268.0, 228.0),
            Self::Calendar => (196.0, 178.0),
            Self::Network => (180.0, 96.0),
            Self::Disk => (196.0, 104.0),
            Self::FocusTimer => (204.0, 112.0),
        }
    }

    /// Maximum interactive card dimensions in DIPs.
    pub fn max_size_dip(self) -> (f32, f32) {
        (680.0, 520.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum WeatherSource {
    #[default]
    OpenMeteo,
    WttrIn,
}

/// A chosen geocoding result. Coordinates use 1/10,000 degrees so forecasts can share a cache key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct WeatherLocation {
    pub region: String,
    pub latitude_e4: i32,
    pub longitude_e4: i32,
}

impl WeatherLocation {
    pub fn degrees(&self) -> (f64, f64) {
        (f64::from(self.latitude_e4) / 10_000.0, f64::from(self.longitude_e4) / 10_000.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct WeatherConfig {
    pub city: String,
    pub source: WeatherSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<WeatherLocation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct DesktopWidget {
    pub id: WidgetId,
    pub kind: WidgetKind,
    pub geometry: NormGeometry,
    #[serde(default)]
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather: Option<WeatherConfig>,
    #[serde(default, skip_serializing_if = "WidgetContent::is_default")]
    pub content: WidgetContent,
}

impl DesktopWidget {
    pub fn new(kind: WidgetKind, geometry: NormGeometry) -> Self {
        Self {
            id: Uuid::new_v4(),
            kind,
            geometry,
            locked: false,
            opacity: None,
            weather: None,
            content: WidgetContent::default(),
        }
    }

    pub fn weather_config(&self, defaults: &WidgetSettings) -> WeatherConfig {
        self.weather.clone().unwrap_or_else(|| defaults.default_weather())
    }
}

fn default_poll_interval_secs() -> u32 {
    DEFAULT_POLL_INTERVAL_SECS
}

fn default_widget_opacity() -> u8 {
    DEFAULT_WIDGET_OPACITY
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct WidgetSettings {
    /// Master switch for all desktop widgets.
    #[serde(default = "crate::default_true")]
    pub enabled: bool,
    /// Detection / refresh cadence in seconds (5..=10s) to keep CPU usage minimal.
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u32,
    /// Automatically pause polling and repainting whenever another window is maximized
    /// on the widget's monitor, and resume immediately upon returning to the desktop.
    #[serde(default = "crate::default_true")]
    pub pause_when_maximized: bool,
    /// Keep desktop widgets visible while Dock mode is active.
    #[serde(default = "crate::default_true")]
    pub show_in_dock_mode: bool,
    /// When fences are visible (e.g. after leaving Dock mode), temporarily hide any widget
    /// whose area overlaps an original desktop fence; show it again once no longer overlapping.
    #[serde(default = "crate::default_true")]
    pub hide_on_fence_overlap: bool,
    /// Optional city name for the Weather widget; an empty string leaves the city unset.
    #[serde(default)]
    pub weather_city: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather_location: Option<WeatherLocation>,
    /// Card surface opacity percentage (20..=100).
    #[serde(default = "default_widget_opacity")]
    pub opacity: u8,
}

impl Default for WidgetSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            pause_when_maximized: true,
            show_in_dock_mode: true,
            hide_on_fence_overlap: true,
            weather_city: String::new(),
            weather_location: None,
            opacity: DEFAULT_WIDGET_OPACITY,
        }
    }
}

impl WidgetSettings {
    pub fn default_weather(&self) -> WeatherConfig {
        WeatherConfig { city: self.weather_city.trim().to_owned(), location: self.weather_location.clone(), ..Default::default() }
    }

    pub fn normalize(&mut self) {
        self.poll_interval_secs = self
            .poll_interval_secs
            .clamp(MIN_POLL_INTERVAL_SECS, MAX_POLL_INTERVAL_SECS);
        self.opacity = self.opacity.clamp(MIN_WIDGET_OPACITY, MAX_WIDGET_OPACITY);
        let trimmed = self.weather_city.trim();
        if trimmed.len() != self.weather_city.len() {
            self.weather_city = trimmed.to_string();
        }
    }
}

/// Effective runtime state of one desktop widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetVisibility {
    /// Shown on the desktop and actively receiving telemetry updates.
    Visible,
    /// Hidden because widgets are globally disabled.
    HiddenDisabled,
    /// Hidden because Dock mode is active and `show_in_dock_mode` is off.
    HiddenInDockMode,
    /// Temporarily hidden because its rectangle overlaps a visible original desktop fence.
    HiddenByFenceOverlap,
    /// Hidden because a fullscreen application covers its monitor (prevents ever overlaying fullscreen).
    HiddenByFullscreen,
    /// Covered by a maximized application on its monitor; telemetry is paused.
    PausedByMaximized,
}

impl WidgetVisibility {
    pub fn should_show_window(self) -> bool {
        matches!(self, Self::Visible | Self::PausedByMaximized)
    }

    pub fn should_poll(self) -> bool {
        matches!(self, Self::Visible)
    }

    pub fn status_label(self) -> &'static str {
        match self {
            Self::Visible => "显示中",
            Self::HiddenDisabled => "已关闭",
            Self::HiddenInDockMode => "Dock 模式隐藏",
            Self::HiddenByFenceOverlap => "与分区重叠已暂隐",
            Self::HiddenByFullscreen => "全屏应用时已隐藏",
            Self::PausedByMaximized => "最大化已暂停",
        }
    }
}

/// Returns true when two screen-pixel rectangles overlap by strictly more than `tolerance_px`
/// along both axes.
pub fn rects_overlap_px(a: PxRect, b: PxRect, tolerance_px: i32) -> bool {
    let ox = a.right.min(b.right) - a.left.max(b.left);
    let oy = a.bottom.min(b.bottom) - a.top.max(b.top);
    ox > tolerance_px && oy > tolerance_px
}

/// Computes the exact visibility and polling state of a desktop widget.
pub fn evaluate_widget_visibility(
    settings: &WidgetSettings,
    dock_mode: bool,
    widget_rect: PxRect,
    visible_fence_rects: &[PxRect],
    monitor_maximized: bool,
    monitor_fullscreen: bool,
) -> WidgetVisibility {
    if !settings.enabled {
        return WidgetVisibility::HiddenDisabled;
    }
    if monitor_fullscreen {
        return WidgetVisibility::HiddenByFullscreen;
    }
    if dock_mode {
        if !settings.show_in_dock_mode {
            return WidgetVisibility::HiddenInDockMode;
        }
    } else if settings.hide_on_fence_overlap
        && visible_fence_rects
            .iter()
            .any(|&f| rects_overlap_px(widget_rect, f, FENCE_OVERLAP_TOLERANCE_PX))
    {
        return WidgetVisibility::HiddenByFenceOverlap;
    }
    if settings.pause_when_maximized && monitor_maximized {
        return WidgetVisibility::PausedByMaximized;
    }
    WidgetVisibility::Visible
}

/// Clamps a drawn rectangle (from desktop marquee or resize) to the widget kind's min/max DIP
/// limits and keeps it inside the target monitor's work area.
pub fn clamp_widget_rect(kind: WidgetKind, raw: PxRect, work: &WorkArea) -> PxRect {
    let scale = work.scale();
    let (min_w_dip, min_h_dip) = kind.min_size_dip();
    let (max_w_dip, max_h_dip) = kind.max_size_dip();
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let min_w = ((min_w_dip * scale).round() as i32).min(work_w);
    let min_h = ((min_h_dip * scale).round() as i32).min(work_h);
    let max_w = ((max_w_dip * scale).round() as i32).min(work_w).max(min_w);
    let max_h = ((max_h_dip * scale).round() as i32).min(work_h).max(min_h);
    let w = raw.width().clamp(min_w, max_w);
    let h = raw.height().clamp(min_h, max_h);
    let left = raw.left.clamp(work.left, (work.right - w).max(work.left));
    let top = raw.top.clamp(work.top, (work.bottom - h).max(work.top));
    PxRect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// Finds an open spot on `work` for a widget of pixel size `(w, h)` that avoids `occupied`
/// rectangles (visible fences and other widgets), preferring near `preferred_origin` first.
pub fn find_free_spot(
    work: &WorkArea,
    w: i32,
    h: i32,
    preferred_origin: Option<(i32, i32)>,
    occupied: &[PxRect],
) -> PxRect {
    let scale = work.scale();
    let margin = (16.0 * scale).round() as i32;
    let step = (24.0 * scale).round().max(12.0) as i32;
    let min_x = work.left + margin;
    let min_y = work.top + margin;
    let max_x = (work.right - margin - w).max(work.left);
    let max_y = (work.bottom - margin - h).max(work.top);

    let make = |x: i32, y: i32| {
        let left = x.clamp(work.left, (work.right - w).max(work.left));
        let top = y.clamp(work.top, (work.bottom - h).max(work.top));
        PxRect {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    };
    let is_free = |cand: PxRect| !occupied.iter().any(|&o| rects_overlap_px(cand, o, 0));

    if let Some((px, py)) = preferred_origin {
        let cand = make(px, py);
        if is_free(cand) {
            return cand;
        }
    }

    // Try right-side column top-to-bottom first (typical desktop widget zone), then full grid.
    let mut y = min_y;
    while y <= max_y {
        let cand = make(max_x, y);
        if is_free(cand) {
            return cand;
        }
        y += step;
    }

    let mut y = min_y;
    while y <= max_y {
        let mut x = min_x;
        while x <= max_x {
            let cand = make(x, y);
            if is_free(cand) {
                return cand;
            }
            x += step;
        }
        y += step;
    }

    preferred_origin
        .map(|(px, py)| make(px, py))
        .unwrap_or_else(|| make(max_x, min_y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_cleaner_kind_roundtrips_without_changing_existing_kinds() {
        let kind = WidgetKind::MemoryCleaner;
        assert_eq!(WidgetKind::parse(kind.as_str()), Some(kind));
        assert_eq!(serde_json::to_string(&kind).unwrap(), "\"memoryCleaner\"");
        assert_eq!(serde_json::from_str::<WidgetKind>("\"memoryCleaner\"").unwrap(), kind);
        assert_eq!(serde_json::from_str::<WidgetKind>("\"performance\"").unwrap(), WidgetKind::Performance);
    }

    fn test_work() -> WorkArea {
        WorkArea {
            device_path: "MON1".into(),
            gdi_name: r"\\.\DISPLAY1".into(),
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
            dpi: 96,
            mon_left: 0,
            mon_top: 0,
            mon_right: 1920,
            mon_bottom: 1080,
        }
    }

    #[test]
    fn weather_cards_keep_separate_content_and_inherit_legacy_city() {
        let geometry = crate::geometry::normalize(PxRect { left: 0, top: 0, right: 240, bottom: 136 }, &test_work());
        let first = DesktopWidget::new(WidgetKind::Weather, geometry.clone());
        let mut second = DesktopWidget::new(WidgetKind::Weather, geometry);
        second.content.toggle(WidgetField::Humidity);
        second.weather = Some(WeatherConfig { city: "广州".into(), source: WeatherSource::WttrIn, location: None });
        let json = serde_json::to_value([first, second]).unwrap();
        assert!(json[0].get("content").is_none() && json[0].get("weather").is_none());
        let [first, second]: [DesktopWidget; 2] = serde_json::from_value(json).unwrap();
        assert_ne!(first.id, second.id);
        assert!(first.content.shows(WidgetField::Humidity));
        assert!(!second.content.shows(WidgetField::Humidity));
        let defaults = WidgetSettings { weather_city: "北京".into(), weather_location: Some(WeatherLocation {
            region: "中国".into(), latitude_e4: 399042, longitude_e4: 1164074,
        }), ..Default::default() };
        assert_eq!(first.weather_config(&defaults), defaults.default_weather());
        assert_eq!(second.weather_config(&defaults), WeatherConfig { city: "广州".into(), source: WeatherSource::WttrIn, location: None });
    }

    #[test]
    fn settings_normalize_clamps_poll_interval_to_5_through_10_secs() {
        let mut s = WidgetSettings::default();
        assert!(s.enabled);
        assert_eq!(s.poll_interval_secs, 5);
        assert!(s.pause_when_maximized);
        assert!(s.show_in_dock_mode);
        assert!(s.hide_on_fence_overlap);

        s.poll_interval_secs = 1;
        s.opacity = 5;
        s.weather_city = "  上海  ".into();
        s.normalize();
        assert_eq!(s.poll_interval_secs, 5);
        assert_eq!(s.opacity, 20);
        assert_eq!(s.weather_city, "上海");

        s.poll_interval_secs = 60;
        s.opacity = 200;
        s.normalize();
        assert_eq!(s.poll_interval_secs, 10);
        assert_eq!(s.opacity, 100);
    }

    #[test]
    fn dock_mode_shows_widget_and_leaving_dock_hides_overlapping_widget_only() {
        let settings = WidgetSettings::default();
        let fence = PxRect { left: 100, top: 100, right: 420, bottom: 420 };
        let overlapping = PxRect { left: 200, top: 200, right: 440, bottom: 340 };
        let clear = PxRect { left: 1500, top: 100, right: 1740, bottom: 240 };

        // In Dock mode, fences are hidden: widget shows even if its spot matches a parked fence.
        assert_eq!(
            evaluate_widget_visibility(&settings, true, overlapping, &[fence], false, false),
            WidgetVisibility::Visible
        );
        // Cancel Dock mode: overlapping widget temporarily hides (fences take priority).
        assert_eq!(
            evaluate_widget_visibility(&settings, false, overlapping, &[fence], false, false),
            WidgetVisibility::HiddenByFenceOverlap
        );
        assert!(!WidgetVisibility::HiddenByFenceOverlap.should_show_window());
        assert!(!WidgetVisibility::HiddenByFenceOverlap.should_poll());

        // Non-overlapping widget stays visible alongside fences.
        assert_eq!(
            evaluate_widget_visibility(&settings, false, clear, &[fence], false, false),
            WidgetVisibility::Visible
        );
        // Touching edges by <= 2px does not count as overlap.
        let adjacent = PxRect { left: 420, top: 100, right: 660, bottom: 240 };
        assert_eq!(
            evaluate_widget_visibility(&settings, false, adjacent, &[fence], false, false),
            WidgetVisibility::Visible
        );
    }

    #[test]
    fn maximized_window_pauses_polling_and_returning_resumes() {
        let settings = WidgetSettings::default();
        let rect = PxRect { left: 1500, top: 100, right: 1740, bottom: 240 };

        let paused = evaluate_widget_visibility(&settings, false, rect, &[], true, false);
        assert_eq!(paused, WidgetVisibility::PausedByMaximized);
        assert!(paused.should_show_window());
        assert!(!paused.should_poll());

        let resumed = evaluate_widget_visibility(&settings, false, rect, &[], false, false);
        assert_eq!(resumed, WidgetVisibility::Visible);
        assert!(resumed.should_poll());
    }

    #[test]
    fn fullscreen_application_hides_widget_unconditionally() {
        let mut settings = WidgetSettings::default();
        settings.pause_when_maximized = false;
        let rect = PxRect { left: 1500, top: 100, right: 1740, bottom: 240 };

        for dock_mode in [false, true] {
            let hidden = evaluate_widget_visibility(&settings, dock_mode, rect, &[], true, true);
            assert_eq!(hidden, WidgetVisibility::HiddenByFullscreen);
            assert!(!hidden.should_show_window());
            assert!(!hidden.should_poll());
        }
    }

    #[test]
    fn free_spot_avoids_existing_fences() {
        let work = test_work();
        let fence = PxRect { left: 1500, top: 0, right: 1920, bottom: 1040 };
        let spot = find_free_spot(&work, 240, 140, Some((1600, 100)), &[fence]);
        assert!(!rects_overlap_px(spot, fence, 0));
    }

    #[test]
    fn legacy_settings_without_widgets_field_deserializes_with_defaults() {
        let mut val = serde_json::to_value(crate::Settings::default()).unwrap();
        val.as_object_mut().unwrap().remove("widgets");
        let restored: crate::Settings = serde_json::from_value(val).unwrap();
        assert_eq!(restored.widgets, WidgetSettings::default());
    }
}
