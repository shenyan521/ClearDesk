//! Shared Direct2D/DirectWrite painter for all desktop widgets.
//! One GPU device + text format set serves every widget card to keep memory and GPU usage minimal.

mod cards;

use super::{FocusTimerState, WidgetTelemetrySnapshot};
use pecofence_core::widgets::{WeatherConfig, WidgetContent, WidgetField as Field, WidgetKind};
use pecofence_platform::sys_perf::format_rate;
use pecofence_render::offscreen::{OffscreenTarget, cjk_text_format, dpi_scale, icon_text_format};
use pecofence_render::{RenderStack, Theme, ThemeMode};
use std::rc::Rc;
use windows_canvas::{
    ColorF, DrawingSession, FontWeight, ParagraphAlignment, Rect, RoundedRect, TextAlignment,
    TextFormat, Vector2, WordWrapping,
};

const CARD_RADIUS: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetHitAction {
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    Refresh,
    MemoryClean,
    Menu,
    BatteryNext,
    BatterySettings,
    FocusToggle,
    FocusReset,
    FocusPreset,
}

#[derive(Clone, Copy, Debug)]
pub struct WidgetHitBox {
    pub rect: [f32; 4], // DIPs relative to widget top-left
    pub action: WidgetHitAction,
}

impl WidgetHitBox {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect[0] && x <= self.rect[2] && y >= self.rect[1] && y <= self.rect[3]
    }
}

struct WidgetFonts {
    header: TextFormat,
    title: TextFormat,
    body: TextFormat,
    body_right: TextFormat,
    small: TextFormat,
    small_right: TextFormat,
    hero: TextFormat,
    hero_center: TextFormat,
    metric: TextFormat,
    metric_center: TextFormat,
    value_center: TextFormat,
    small_center: TextFormat,
    badge_center: TextFormat,
    icon_sm: TextFormat,
    icon_md: TextFormat,
    icon_lg: TextFormat,
}

impl WidgetFonts {
    fn new() -> Result<Self, String> {
        let mk = |sz: f32, w: FontWeight, h: TextAlignment, v: ParagraphAlignment| {
            cjk_text_format(sz, w, h, v, WordWrapping::NoWrap).map_err(|e| format!("{e:?}"))
        };
        let mki = |sz: f32| icon_text_format(sz).map_err(|e| format!("{e:?}"));
        Ok(Self {
            header: mk(11.5, FontWeight(600), TextAlignment::Leading, ParagraphAlignment::Center)?,
            title: mk(13.5, FontWeight(600), TextAlignment::Leading, ParagraphAlignment::Center)?,
            body: mk(12.0, FontWeight::NORMAL, TextAlignment::Leading, ParagraphAlignment::Center)?,
            body_right: mk(12.0, FontWeight(600), TextAlignment::Trailing, ParagraphAlignment::Center)?,
            small: mk(10.5, FontWeight::NORMAL, TextAlignment::Leading, ParagraphAlignment::Center)?,
            small_right: mk(10.5, FontWeight::NORMAL, TextAlignment::Trailing, ParagraphAlignment::Center)?,
            hero: mk(30.0, FontWeight(600), TextAlignment::Leading, ParagraphAlignment::Center)?,
            hero_center: mk(34.0, FontWeight(600), TextAlignment::Center, ParagraphAlignment::Center)?,
            metric: mk(15.0, FontWeight(600), TextAlignment::Leading, ParagraphAlignment::Center)?,
            metric_center: mk(14.5, FontWeight(700), TextAlignment::Center, ParagraphAlignment::Center)?,
            value_center: mk(18.5, FontWeight(700), TextAlignment::Center, ParagraphAlignment::Center)?,
            small_center: mk(11.5, FontWeight(500), TextAlignment::Center, ParagraphAlignment::Center)?,
            badge_center: mk(10.0, FontWeight(500), TextAlignment::Center, ParagraphAlignment::Center)?,
            icon_sm: mki(12.0)?,
            icon_md: mki(15.0)?,
            icon_lg: mki(24.0)?,
        })
    }
}

struct WidgetPalette {
    surface: ColorF,
    surface_alt: ColorF,
    rim_top: ColorF,
    rim_outer: ColorF,
    text: ColorF,
    muted: ColorF,
    subtle: ColorF,
    accent: ColorF,
    ok: ColorF,
    warn: ColorF,
    danger: ColorF,
    hover_pill: ColorF,
    track: ColorF,
}

impl WidgetPalette {
    fn from_theme(theme: &Theme, opacity: u8) -> Self {
        let dark = theme.mode == ThemeMode::Dark;
        let alpha = (opacity.clamp(20, 100) as f32 / 100.0) * if dark { 0.86 } else { 0.90 };
        if dark {
            Self {
                surface: ColorF::new(0.11, 0.13, 0.17, alpha),
                surface_alt: ColorF::new(1.0, 1.0, 1.0, 0.06),
                rim_top: ColorF::new(0.92, 0.96, 1.0, 0.22),
                rim_outer: ColorF::new(1.0, 1.0, 1.0, 0.11),
                text: ColorF::new(0.96, 0.97, 0.99, 0.98),
                muted: ColorF::new(0.76, 0.80, 0.87, 0.80),
                subtle: ColorF::new(0.62, 0.67, 0.74, 0.62),
                accent: theme.accent,
                ok: ColorF::from_rgba8(0x4C, 0xD4, 0x8F, 0xFF),
                warn: ColorF::from_rgba8(0xF5, 0xB8, 0x41, 0xFF),
                danger: ColorF::from_rgba8(0xF2, 0x64, 0x64, 0xFF),
                hover_pill: ColorF::new(1.0, 1.0, 1.0, 0.14),
                track: ColorF::new(1.0, 1.0, 1.0, 0.10),
            }
        } else {
            Self {
                surface: ColorF::new(0.98, 0.985, 0.995, alpha),
                surface_alt: ColorF::new(0.05, 0.08, 0.14, 0.05),
                rim_top: ColorF::new(1.0, 1.0, 1.0, 0.85),
                rim_outer: ColorF::new(0.08, 0.12, 0.20, 0.12),
                text: ColorF::new(0.09, 0.11, 0.15, 0.96),
                muted: ColorF::new(0.28, 0.32, 0.40, 0.84),
                subtle: ColorF::new(0.42, 0.46, 0.54, 0.68),
                accent: theme.accent,
                ok: ColorF::from_rgba8(0x18, 0x9E, 0x62, 0xFF),
                warn: ColorF::from_rgba8(0xD9, 0x82, 0x0B, 0xFF),
                danger: ColorF::from_rgba8(0xD6, 0x3A, 0x3A, 0xFF),
                hover_pill: ColorF::new(0.05, 0.08, 0.14, 0.09),
                track: ColorF::new(0.05, 0.08, 0.14, 0.09),
            }
        }
    }
}

pub struct WidgetPainter {
    offscreen: OffscreenTarget,
    fonts: Rc<WidgetFonts>,
    pub(super) content: WidgetContent,
}

impl WidgetPainter {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            offscreen: OffscreenTarget::new_low_footprint().map_err(|e| format!("{e:?}"))?,
            fonts: Rc::new(WidgetFonts::new()?),
            content: WidgetContent::default(),
        })
    }

    pub fn with_stack(stack: Rc<RenderStack>) -> Result<Self, String> {
        Ok(Self {
            offscreen: OffscreenTarget::with_stack(stack),
            fonts: Rc::new(WidgetFonts::new()?),
            content: WidgetContent::default(),
        })
    }

    pub fn for_window(&self, stack: Rc<RenderStack>, content: WidgetContent) -> Self {
        Self { offscreen: OffscreenTarget::with_stack(stack), fonts: self.fonts.clone(), content }
    }

    /// Releases the offscreen GPU render target and staging texture while widgets are quiet.
    pub fn trim_idle(&mut self) {
        self.offscreen.trim();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        kind: WidgetKind,
        width_px: u32,
        height_px: u32,
        dpi: u32,
        theme: &Theme,
        opacity: u8,
        locked: bool,
        hovered: bool,
        hover_action: Option<WidgetHitAction>,
        battery_page: usize,
        focus: FocusTimerState,
        weather_config: &WeatherConfig,
        data: &WidgetTelemetrySnapshot,
    ) -> Result<(Vec<u8>, Vec<WidgetHitBox>), String> {
        let mut pixels = Vec::new();
        let hits = self.render_into(
            kind,
            width_px,
            height_px,
            dpi,
            theme,
            opacity,
            locked,
            hovered,
            hover_action,
            battery_page,
            focus,
            weather_config,
            data,
            &mut pixels,
        )?;
        Ok((pixels, hits))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_into(
        &mut self,
        kind: WidgetKind,
        width_px: u32,
        height_px: u32,
        dpi: u32,
        theme: &Theme,
        opacity: u8,
        locked: bool,
        hovered: bool,
        hover_action: Option<WidgetHitAction>,
        battery_page: usize,
        focus: FocusTimerState,
        weather_config: &WeatherConfig,
        data: &WidgetTelemetrySnapshot,
        pixels_out: &mut Vec<u8>,
    ) -> Result<Vec<WidgetHitBox>, String> {
        let scale = dpi_scale(dpi);
        let w = width_px as f32 / scale;
        let h = height_px as f32 / scale;
        let mut pal = WidgetPalette::from_theme(theme, opacity);
        if kind == WidgetKind::Battery24g && theme.mode == ThemeMode::Light {
            pal.surface = ColorF::new(0.961, 0.953, 0.937, pal.surface.a);
            pal.track = ColorF::from_rgb8(0xE6, 0xE3, 0xDC);
            pal.surface_alt = ColorF::new(0.33, 0.30, 0.24, 0.10);
            pal.ok = ColorF::from_rgb8(0x0B, 0x8A, 0x43);
            pal.danger = ColorF::from_rgb8(0xE8, 0x2B, 0x2B);
            pal.text = ColorF::from_rgb8(0x18, 0x18, 0x18);
        }
        let mut hits: Vec<WidgetHitBox> = Vec::new();
        let fonts = &self.fonts;
        let content = &self.content;
        let gpu = self.offscreen.device();
        let mode = theme.mode;

        self.offscreen
            .draw_pixels_into(width_px, height_px, Some(dpi), true, pixels_out, |s| {
                s.clear(ColorF::new(0.0, 0.0, 0.0, 0.0));

                // Outer frosted card with 1px glass rim
                let card = RoundedRect::new(Rect::new(0.5, 0.5, w - 0.5, h - 0.5), CARD_RADIUS, CARD_RADIUS);
                if let Ok(b) = s.create_solid_brush(pal.surface) {
                    s.fill_rounded_rect(&card, &b);
                }
                if let Ok(b) = s.create_solid_brush(pal.rim_outer) {
                    s.draw_rounded_rect(&card, &b, 1.0);
                }
                // Subtle top specular highlight line
                if let Ok(b) = s.create_solid_brush(pal.rim_top) {
                    s.draw_line(
                        Vector2::new(CARD_RADIUS, 1.0),
                        Vector2::new((w - CARD_RADIUS).max(CARD_RADIUS), 1.0),
                        &b,
                        1.0,
                    );
                }

                // Battery controls stay visible alongside the page selector.
                let header_h = 26.0;
                if hovered || kind == WidgetKind::Battery24g {
                    let menu_r = [w - 28.0, 6.0, w - 8.0, 26.0];
                    draw_icon_btn(s, &fonts.icon_sm, &pal, menu_r, "\u{E712}", hover_action == Some(WidgetHitAction::Menu));
                    hits.push(WidgetHitBox { rect: menu_r, action: WidgetHitAction::Menu });

                    if !matches!(kind, WidgetKind::Clock | WidgetKind::FocusTimer) {
                        let ref_r = [w - 50.0, 6.0, w - 30.0, 26.0];
                        draw_icon_btn(s, &fonts.icon_sm, &pal, ref_r, "\u{E72C}", hover_action == Some(WidgetHitAction::Refresh));
                        hits.push(WidgetHitBox { rect: ref_r, action: WidgetHitAction::Refresh });
                    }

                    if hovered && !locked {
                        if let Ok(b) = s.create_solid_brush(pal.subtle) {
                            s.draw_line(
                                Vector2::new(w - 11.0, h - 4.5),
                                Vector2::new(w - 4.5, h - 11.0),
                                &b,
                                1.2,
                            );
                            s.draw_line(
                                Vector2::new(w - 7.5, h - 4.5),
                                Vector2::new(w - 4.5, h - 7.5),
                                &b,
                                1.2,
                            );
                        }
                    }
                } else if locked {
                    draw_text(s, "\u{E72E}", &fonts.icon_sm, [w - 24.0, 7.0, w - 10.0, 23.0], pal.subtle);
                }

                let pad = 13.0;
                match kind {
                    WidgetKind::Battery24g => {
                        let settings = [8.0, 6.0, (w - 98.0).clamp(28.0, 84.0), 26.0];
                        draw_text(s, if data.battery.failed { "读取失败 ›" } else { "外设电量 ›" }, &fonts.header, settings, pal.accent);
                        hits.push(WidgetHitBox { rect: settings, action: WidgetHitAction::BatterySettings });
                        cards::battery(s, &gpu, fonts, &pal, mode, w, h, battery_page, content, data, &mut hits);
                    }
                    WidgetKind::Weather => {
                        let empty;
                        let weather = match data.weather.get(weather_config) {
                            Some(value) => value,
                            None => { empty = Default::default(); &empty }
                        };
                        let title = if !weather.city.is_empty() { &weather.city } else if !weather_config.city.is_empty() { &weather_config.city } else { "当前天气" };
                        draw_header(s, fonts, &pal, pad, w, "\u{E753}", title);
                        draw_weather_body(s, fonts, &pal, pad, header_h + 4.0, w - pad * 2.0, h - header_h - 12.0, content, weather);
                    }
                    WidgetKind::Media => {
                        let hdr = if data.media.has_session && !data.media.source_app.is_empty() {
                            data.media.source_app.as_str()
                        } else {
                            "音乐播放"
                        };
                        draw_header(s, fonts, &pal, pad, w, "\u{E8D6}", hdr);
                        draw_media_body(s, fonts, &pal, pad, header_h + 4.0, w - pad * 2.0, h - header_h - 12.0, hover_action, content, data, &mut hits);
                    }
                    WidgetKind::Performance => {
                        draw_header(s, fonts, &pal, pad, w, "\u{E9D9}", "性能监控");
                        draw_perf_body(
                            s,
                            fonts,
                            &pal,
                            pad,
                            header_h + 4.0,
                            w - pad * 2.0,
                            h - header_h - 11.0,
                            content,
                            data,
                        );
                    }
                    WidgetKind::Clock => {
                        draw_clock_body(s, fonts, &pal, pad, w, h, content, data);
                    }
                    WidgetKind::Calendar => cards::calendar(s, fonts, &pal, w, h, content, data.calendar),
                    WidgetKind::Network => cards::network(s, fonts, &pal, w, h, content, data.network),
                    WidgetKind::Disk => cards::disk(s, fonts, &pal, w, h, content, data),
                    WidgetKind::FocusTimer => cards::focus_timer(s, &gpu, fonts, &pal, w, h, hover_action, content, focus, &mut hits),
                    WidgetKind::MemoryCleaner => {
                        draw_header(s, fonts, &pal, pad, w, "\u{E74D}", "内存清理");
                        draw_memory_cleaner_body(s, fonts, &pal, pad, w, h, hover_action, content, data, &mut hits);
                    }
                }
                Ok(())
            })
            .map_err(|e| format!("{e:?}"))?;

        Ok(hits)
    }
}

fn draw_memory_cleaner_body(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    pad: f32,
    w: f32,
    h: f32,
    hover: Option<WidgetHitAction>,
    content: &WidgetContent,
    data: &WidgetTelemetrySnapshot,
    hits: &mut Vec<WidgetHitBox>,
) {
    use pecofence_platform::memory_cleaner::CleanupState;
    let m = &data.memory;
    let gib = 1024.0 * 1024.0 * 1024.0;
    let ready = m.total_bytes > 0;
    let hero = if ready { format!("{}%", m.used_percent) } else { "—".into() };
    draw_text(s, &hero, &f.hero, [pad, 33.0, w - pad, 74.0], pal.text);
    draw_text(s, "内存已用", &f.body_right, [pad + 110.0, 40.0, w - pad, 68.0], pal.muted);
    fill_round(s, [pad, 80.0, w - pad, 85.0], 2.5, pal.track);
    if ready {
        fill_round(s, [pad, 80.0, pad + (w - pad * 2.0) * m.used_percent.min(100) as f32 / 100.0, 85.0], 2.5, pal.accent);
    }
    let mut detail_y = 94.0;
    if content.shows(Field::AvailableMemory) {
        let text = if ready {
            format!("可用 {:.1} / {:.1} GB", m.available_bytes as f64 / gib, m.total_bytes as f64 / gib)
        } else { "正在读取内存状态…".into() };
        draw_text(s, &text, &f.body, [pad, detail_y, w - pad, detail_y + 21.0], pal.muted);
        detail_y += 24.0;
    }
    if content.shows(Field::CachedMemory) {
        let text = m.low_priority_cache_bytes.map_or_else(|| "低优先级缓存  暂不可读取".into(), |bytes| format!("低优先级缓存  {:.0} MB", bytes as f64 / (1024.0 * 1024.0)));
        draw_text(s, &text, &f.body, [pad, detail_y, w - pad, detail_y + 21.0], pal.muted);
    }
    let busy = data.memory_cleanup == CleanupState::Busy;
    let button = [pad, h - 78.0, w - pad, h - 44.0];
    fill_round(s, button, 8.0, if busy { pal.track } else if hover == Some(WidgetHitAction::MemoryClean) { pal.hover_pill } else { pal.surface_alt });
    let text = if busy { "等待授权 / 清理中…" } else { "清理缓存" };
    draw_text(s, text, &f.title.clone().with_alignment(TextAlignment::Center), button, if busy { pal.muted } else { pal.accent });
    if !busy {
        hits.push(WidgetHitBox { rect: button, action: WidgetHitAction::MemoryClean });
    }
    let color = if matches!(data.memory_cleanup, CleanupState::Failed(_)) { pal.danger } else { pal.muted };
    if content.shows(Field::CleanupHint) || data.memory_cleanup != CleanupState::Idle {
        draw_text(s, data.memory_cleanup.label(), &f.small, [pad, h - 40.0, w - pad, h - 22.0], color);
    }
    if content.shows(Field::CleanupHint) {
        draw_text(s, "仅最低优先级缓存 · 保留应用工作集", &f.small, [pad, h - 23.0, w - pad, h - 5.0], pal.subtle);
    }
}

fn draw_text(s: &DrawingSession<'_>, text: &str, fmt: &TextFormat, r: [f32; 4], color: ColorF) {
    if r[2] <= r[0] || r[3] <= r[1] || text.is_empty() {
        return;
    }
    if let Ok(b) = s.create_solid_brush(color) {
        s.draw_text(text, fmt, &Rect::new(r[0], r[1], r[2], r[3]), &b);
    }
}

fn fill_round(s: &DrawingSession<'_>, r: [f32; 4], radius: f32, color: ColorF) {
    if r[2] <= r[0] || r[3] <= r[1] {
        return;
    }
    if let Ok(b) = s.create_solid_brush(color) {
        s.fill_rounded_rect(
            &RoundedRect::new(Rect::new(r[0], r[1], r[2], r[3]), radius, radius),
            &b,
        );
    }
}

fn draw_icon_btn(
    s: &DrawingSession<'_>,
    fmt: &TextFormat,
    pal: &WidgetPalette,
    r: [f32; 4],
    glyph: &str,
    hovered: bool,
) {
    if hovered {
        fill_round(s, r, 6.0, pal.hover_pill);
    }
    draw_text(s, glyph, fmt, r, if hovered { pal.text } else { pal.muted });
}

fn draw_header(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    pad: f32,
    w: f32,
    glyph: &str,
    title: &str,
) {
    draw_text(s, glyph, &f.icon_sm, [pad, 8.0, pad + 16.0, 26.0], pal.accent);
    draw_text(s, title, &f.header, [pad + 20.0, 8.0, (w - 54.0).max(pad + 40.0), 26.0], pal.muted);
}

fn draw_bar(s: &DrawingSession<'_>, pal: &WidgetPalette, r: [f32; 4], ratio: f32, fill: ColorF) {
    let rad = ((r[3] - r[1]) * 0.5).max(1.5);
    fill_round(s, r, rad, pal.track);
    let clamped = ratio.clamp(0.0, 1.0);
    let fw = (r[2] - r[0]) * clamped;
    if fw > 1.5 {
        fill_round(s, [r[0], r[1], r[0] + fw.max(rad * 2.0).min(r[2] - r[0]), r[3]], rad, fill);
    }
}


fn draw_weather_body(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    content: &WidgetContent,
    weather: &pecofence_platform::weather::WeatherSnapshot,
) {
    if weather.city.is_empty() {
        let msg = weather
            .error
            .as_deref()
            .unwrap_or("正在获取当前天气…");
        draw_text(s, msg, &f.body, [x, y, x + w, y + 36.0], pal.muted);
        return;
    }

    // Main temperature + weather icon + condition
    let temp_str = format!("{}°", weather.temp_c.round() as i32);
    draw_text(s, &temp_str, &f.hero, [x, y, x + 92.0, y + 40.0], pal.text);
    draw_text(s, weather.icon_glyph, &f.icon_lg, [x + w - 36.0, y + 4.0, x + w, y + 36.0], pal.accent);
    draw_text(s, &weather.condition_text, &f.title, [x + 86.0, y + 4.0, x + w - 40.0, y + 24.0], pal.text);

    if content.shows(Field::TemperatureRange) && let (Some(hi), Some(lo)) = (weather.temp_max_c, weather.temp_min_c) {
        let range = format!("{}° / {}°", hi.round() as i32, lo.round() as i32);
        draw_text(s, &range, &f.small, [x + 86.0, y + 24.0, x + w - 40.0, y + 42.0], pal.muted);
    }

    // Bottom detail pill row (feels like, humidity, wind, update time)
    if h >= 68.0 {
        let py = (y + h - 24.0).max(y + 46.0);
        let mut parts = Vec::new();
        if content.shows(Field::FeelsLike) { parts.push(format!("体感 {}°", weather.feels_like_c.round() as i32)); }
        if content.shows(Field::Humidity) && let Some(hum) = weather.humidity {
            parts.push(format!("湿度 {hum}%"));
        }
        if content.shows(Field::Wind) && let Some(wind) = weather.wind_kmh {
            parts.push(format!("风 {:.0}km/h", wind));
        }
        let show_time = content.shows(Field::UpdateTime) && !weather.updated_label.is_empty();
        if parts.is_empty() && !show_time { return; }
        fill_round(s, [x, py, x + w, py + 22.0], 7.0, pal.surface_alt);
        let right = x + w - if show_time { 42.0 } else { 8.0 };
        draw_text(s, &parts.join(" · "), &f.small, [x + 8.0, py, right, py + 22.0], pal.muted);
        if show_time {
            draw_text(s, &weather.updated_label, &f.small_right, [right, py, x + w - 8.0, py + 22.0], pal.subtle);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_media_body(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hover_action: Option<WidgetHitAction>,
    content: &WidgetContent,
    data: &WidgetTelemetrySnapshot,
    hits: &mut Vec<WidgetHitBox>,
) {
    let m = &data.media;
    let title = if m.has_session && !m.title.is_empty() {
        m.title.as_str()
    } else if m.has_session {
        "正在播放"
    } else {
        "暂无播放中的媒体"
    };
    let sub = if m.has_session && !m.artist.is_empty() {
        m.artist.as_str()
    } else if m.has_session {
        if m.playing { "播放中" } else { "已暂停" }
    } else {
        "支持网易云 / QQ音乐 / Spotify / 浏览器"
    };

    draw_text(s, title, &f.title, [x, y + 2.0, x + w, y + 24.0], pal.text);
    if content.shows(Field::Artist) {
        draw_text(s, sub, &f.small, [x, y + 24.0, x + w, y + 40.0], pal.muted);
    }

    // Optional progress bar when duration is reported
    let ctrl_y = (y + h - 30.0).max(y + 48.0);
    if content.shows(Field::PlaybackProgress) && m.has_session && m.duration_secs > 0 && ctrl_y - (y + 42.0) >= 8.0 {
        let ratio = m.position_secs as f32 / m.duration_secs as f32;
        draw_bar(s, pal, [x, ctrl_y - 9.0, x + w, ctrl_y - 5.0], ratio, pal.accent);
    }

    // Interactive transport controls: Prev / Play-Pause / Next
    if !content.shows(Field::PlaybackControls) { return; }
    let btn_w = 34.0;
    let btn_h = 28.0;
    let gap = 10.0;
    let total_w = btn_w * 3.0 + gap * 2.0;
    let bx = x + ((w - total_w) * 0.5).max(0.0);

    let prev_r = [bx, ctrl_y, bx + btn_w, ctrl_y + btn_h];
    let play_r = [bx + btn_w + gap, ctrl_y, bx + btn_w * 2.0 + gap, ctrl_y + btn_h];
    let next_r = [bx + (btn_w + gap) * 2.0, ctrl_y, bx + btn_w * 3.0 + gap * 2.0, ctrl_y + btn_h];

    draw_icon_btn(s, &f.icon_md, pal, prev_r, "\u{E892}", hover_action == Some(WidgetHitAction::MediaPrev));
    // Highlight play/pause button subtly
    fill_round(
        s,
        play_r,
        8.0,
        if hover_action == Some(WidgetHitAction::MediaPlayPause) {
            pal.accent
        } else {
            pal.surface_alt
        },
    );
    let play_glyph = if m.playing { "\u{E769}" } else { "\u{E768}" };
    draw_text(
        s,
        play_glyph,
        &f.icon_md,
        play_r,
        if hover_action == Some(WidgetHitAction::MediaPlayPause) {
            ColorF::new(0.06, 0.08, 0.12, 1.0)
        } else {
            pal.text
        },
    );
    draw_icon_btn(s, &f.icon_md, pal, next_r, "\u{E893}", hover_action == Some(WidgetHitAction::MediaNext));

    hits.push(WidgetHitBox { rect: prev_r, action: WidgetHitAction::MediaPrev });
    hits.push(WidgetHitBox { rect: play_r, action: WidgetHitAction::MediaPlayPause });
    hits.push(WidgetHitBox { rect: next_r, action: WidgetHitAction::MediaNext });
}

fn metric_color(pal: &WidgetPalette, pct: f32) -> ColorF {
    if pct >= 85.0 {
        pal.danger
    } else if pct >= 65.0 {
        pal.warn
    } else {
        pal.accent
    }
}

fn draw_sparkline_u8(
    s: &DrawingSession<'_>,
    values: &[u8],
    rect: [f32; 4],
    color: ColorF,
    zoom: bool,
) {
    if values.len() < 2 || rect[2] - rect[0] < 16.0 || rect[3] <= rect[1] {
        return;
    }
    let sx = rect[0];
    let sy = rect[1];
    let sw = rect[2] - rect[0];
    let sh = rect[3] - rect[1];
    let (lo, span) = if zoom {
        let min_v = values.iter().copied().min().unwrap_or(0) as f32;
        let max_v = values.iter().copied().max().unwrap_or(100) as f32;
        let lo = (min_v - 4.0).max(0.0);
        let hi = (max_v + 4.0).min(100.0);
        (lo, (hi - lo).max(12.0))
    } else {
        (0.0, 100.0)
    };
    let count = values.len();
    let step = sw / count as f32;
    for (i, &val) in values.iter().enumerate() {
        let norm = ((val as f32 - lo) / span).clamp(0.0, 1.0);
        let bh = (norm * sh).max(1.5);
        let bx = sx + i as f32 * step;
        let is_latest = i + 1 == count;
        let alpha = if is_latest { 0.92 } else { 0.45 + 0.30 * (i as f32 / count as f32) };
        fill_round(
            s,
            [bx, sy + (sh - bh), bx + (step - 1.2).max(1.4), sy + sh],
            1.0,
            ColorF::new(color.r, color.g, color.b, alpha),
        );
    }
}

fn draw_sparkline_u32_zoomed(
    s: &DrawingSession<'_>,
    values: &[u32],
    rect: [f32; 4],
    color: ColorF,
    min_span: f32,
) {
    if values.len() < 2 || rect[2] - rect[0] < 16.0 || rect[3] <= rect[1] {
        return;
    }
    let sx = rect[0];
    let sy = rect[1];
    let sw = rect[2] - rect[0];
    let sh = rect[3] - rect[1];
    let min_v = values.iter().copied().min().unwrap_or(0) as f32;
    let max_v = values.iter().copied().max().unwrap_or(1) as f32;
    let pad = ((max_v - min_v) * 0.2).max(min_span * 0.25);
    let lo = (min_v - pad).max(0.0);
    let span = ((max_v + pad) - lo).max(min_span);
    let count = values.len();
    let step = sw / count as f32;
    for (i, &val) in values.iter().enumerate() {
        let norm = ((val as f32 - lo) / span).clamp(0.0, 1.0);
        let bh = (norm * sh).max(1.5);
        let bx = sx + i as f32 * step;
        let is_latest = i + 1 == count;
        let alpha = if is_latest { 0.95 } else { 0.45 + 0.32 * (i as f32 / count as f32) };
        fill_round(
            s,
            [bx, sy + (sh - bh), bx + (step - 1.2).max(1.4), sy + sh],
            1.0,
            ColorF::new(color.r, color.g, color.b, alpha),
        );
    }
}

fn format_vram_primary(used_gb: f32, total_gb: f32, used_mb: Option<u32>, wide: bool) -> String {
    if let Some(mb) = used_mb
        && used_gb < 1.0
    {
        format!("{mb}M/{total_gb:.0}G")
    } else if wide {
        format!("{used_gb:.2}/{total_gb:.0}G")
    } else {
        format!("{used_gb:.1}/{total_gb:.0}G")
    }
}

fn format_mem_primary(used_gb: f32, total_gb: f32, wide: bool) -> String {
    if wide {
        format!("{used_gb:.2}/{total_gb:.0}G")
    } else {
        format!("{used_gb:.1}/{total_gb:.0}G")
    }
}

fn format_temperature(temp_c: Option<f32>) -> String {
    match temp_c {
        Some(value) => format!("{value:.0}℃"),
        None => "—".into(),
    }
}

fn temp_color(pal: &WidgetPalette, temp_c: Option<f32>) -> ColorF {
    match temp_c {
        Some(t) if t >= 85.0 => pal.danger,
        Some(t) if t >= 72.0 => pal.warn,
        Some(_) => pal.muted,
        None => pal.subtle,
    }
}

fn draw_perf_body(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    content: &WidgetContent,
    data: &WidgetTelemetrySnapshot,
) {
    let p = &data.perf;
    let has_vram = content.shows(Field::Vram) && p.gpu_vram_used_gb.is_some()
        && p.gpu_vram_total_gb.is_some()
        && p.gpu_vram_percent.is_some();
    let net_h = if content.shows(Field::Network) { 20.0 } else { 0.0 };
    let avail_for_rows = (h - net_h - 6.0).max(40.0);
    let row_count = [Field::Cpu, Field::Gpu, Field::Memory].into_iter().filter(|&field| content.shows(field)).count() + usize::from(has_vram);
    let row_step = (avail_for_rows / row_count.max(1) as f32).clamp(21.0, 34.0);
    let compact = row_step < 27.0;
    let label_h = if compact { 14.5 } else { 17.5 };
    let bar_y_off = if compact { 16.5 } else { 20.5 };
    let bar_h = if compact { 3.5 } else { 4.5 };
    let text_fmt = if compact { &f.small } else { &f.body };
    let right_fmt = if compact { &f.small_right } else { &f.body_right };
    let wide = w >= 248.0;

    // Unified 4-column grid across CPU / GPU / RAM / VRAM:
    //   [Label]  [Sparkline (identical bounds on all rows)]  [Primary value]  [Temp / %]
    let label_w = 30.0;
    let sec_w = 40.0;
    let col_gap = 6.0;
    let pri_w = if wide {
        76.0
    } else if compact {
        64.0
    } else {
        70.0
    };
    let sec_x0 = x + w - sec_w;
    let pri_x1 = sec_x0 - col_gap;
    let pri_x0 = (pri_x1 - pri_w).max(x + label_w + 4.0);
    let spark_x0 = x + label_w + 6.0;
    let spark_x1 = pri_x0 - 8.0;
    let show_spark = spark_x1 - spark_x0 >= 22.0;

    let mut cy = y;

    if content.shows(Field::Cpu) {
        let color = metric_color(pal, p.cpu_percent);
        draw_text(s, "CPU", text_fmt, [x, cy, x + label_w, cy + label_h], pal.muted);
        if show_spark {
            draw_sparkline_u8(s, &p.cpu_history, [spark_x0, cy + 1.5, spark_x1, cy + label_h - 1.5], color, false);
        }
        let percent = if p.cpu_history.is_empty() { "—".into() } else { format!("{:.1}%", p.cpu_percent) };
        let cpu_temp = p.cpu_temp_c.or(p.thermal_zone_temp_c);
        draw_text(s, &percent, right_fmt, [pri_x0, cy, pri_x1, cy + label_h], color);
        draw_text(s, &format_temperature(cpu_temp), right_fmt, [sec_x0, cy, x + w, cy + label_h], temp_color(pal, cpu_temp));
        draw_bar(s, pal, [x, cy + bar_y_off, x + w, cy + bar_y_off + bar_h], p.cpu_percent / 100.0, color);
        cy += row_step;
    }

    // 2. GPU utilization + temperature
    if content.shows(Field::Gpu) {
        let gpu_pct = p.gpu_util_percent.unwrap_or(0.0);
        let gpu_col = if p.gpu_util_percent.is_some() {
            metric_color(pal, gpu_pct)
        } else {
            pal.muted
        };
        draw_text(s, "GPU", text_fmt, [x, cy, x + label_w, cy + label_h], pal.muted);
        if show_spark {
            draw_sparkline_u8(
                s,
                &p.gpu_history,
                [spark_x0, cy + 1.5, spark_x1, cy + label_h - 1.5],
                gpu_col,
                false,
            );
        }
        let gpu_pct_str = p
            .gpu_util_percent
            .map_or_else(|| "—".into(), |pct| format!("{pct:.1}%"));
        let gpu_temp_str = format_temperature(p.gpu_temp_c);
        draw_text(s, &gpu_pct_str, right_fmt, [pri_x0, cy, pri_x1, cy + label_h], gpu_col);
        draw_text(
            s,
            &gpu_temp_str,
            right_fmt,
            [sec_x0, cy, x + w, cy + label_h],
            temp_color(pal, p.gpu_temp_c),
        );
        draw_bar(s, pal, [x, cy + bar_y_off, x + w, cy + bar_y_off + bar_h], gpu_pct / 100.0, gpu_col);
        cy += row_step;
    }

    if content.shows(Field::Memory) {
        let color = metric_color(pal, p.mem_percent);
        draw_text(s, "内存", text_fmt, [x, cy, x + label_w, cy + label_h], pal.muted);
        if show_spark {
            draw_sparkline_u8(s, &p.mem_history, [spark_x0, cy + 1.5, spark_x1, cy + label_h - 1.5], color, true);
        }
        let memory = format_mem_primary(p.mem_used_gb, p.mem_total_gb, wide);
        draw_text(s, &memory, right_fmt, [pri_x0, cy, pri_x1, cy + label_h], color);
        draw_text(s, &format!("{:.0}%", p.mem_percent), right_fmt, [sec_x0, cy, x + w, cy + label_h], pal.muted);
        draw_bar(s, pal, [x, cy + bar_y_off, x + w, cy + bar_y_off + bar_h], p.mem_percent / 100.0, color);
        cy += row_step;
    }

    // 4. GPU VRAM usage + percentage
    if has_vram && let (Some(used), Some(total), Some(pct)) =
        (p.gpu_vram_used_gb, p.gpu_vram_total_gb, p.gpu_vram_percent)
    {
        if cy + bar_y_off + bar_h <= y + h - net_h + 2.0 {
            let vram_col = metric_color(pal, pct);
            draw_text(s, "显存", text_fmt, [x, cy, x + label_w, cy + label_h], pal.muted);
            if show_spark {
                draw_sparkline_u32_zoomed(
                    s,
                    &p.vram_history_mb,
                    [spark_x0, cy + 1.5, spark_x1, cy + label_h - 1.5],
                    vram_col,
                    128.0,
                );
            }
            let vram_str = format_vram_primary(used, total, p.gpu_vram_used_mb, wide);
            let vram_pct_str = format!("{pct:.0}%");
            draw_text(s, &vram_str, right_fmt, [pri_x0, cy, pri_x1, cy + label_h], vram_col);
            draw_text(s, &vram_pct_str, right_fmt, [sec_x0, cy, x + w, cy + label_h], pal.muted);
            draw_bar(s, pal, [x, cy + bar_y_off, x + w, cy + bar_y_off + bar_h], pct / 100.0, vram_col);
            cy += row_step;
        }
    }

    // Optional Shared GPU memory detail line when card is resized taller
    if content.shows(Field::Vram) && let Some(shared_gb) = p.gpu_shared_used_gb
        && cy + 16.0 <= y + h - net_h - 2.0
    {
        let sh_text = if shared_gb < 1.0 {
            format!("共享显存 {:.0} MB", shared_gb * 1024.0)
        } else {
            format!("共享显存 {:.2} GB", shared_gb)
        };
        draw_text(s, &sh_text, &f.small, [x, cy, x + w, cy + 14.0], pal.subtle);
        cy += 16.0;
    }

    // 5. Network throughput footer
    if net_h > 0.0 && cy + net_h - 4.0 <= y + h + 2.0 {
        let ny = (y + h - net_h).max(cy);
        fill_round(s, [x, ny, x + w, ny + net_h], 6.5, pal.surface_alt);
        let net_down = format!("↓ {}", format_rate(p.net_down_bps));
        let net_up = format!("↑ {}", format_rate(p.net_up_bps));
        draw_text(s, &net_down, &f.small, [x + 8.0, ny, x + w * 0.5, ny + net_h], pal.ok);
        draw_text(s, &net_up, &f.small_right, [x + w * 0.5, ny, x + w - 8.0, ny + net_h], pal.accent);
    }
}

fn draw_clock_body(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    pad: f32,
    w: f32,
    h: f32,
    content: &WidgetContent,
    data: &WidgetTelemetrySnapshot,
) {
    let hm = if data.clock_hm.is_empty() { "--:--" } else { &data.clock_hm };
    let date_line = [(Field::Date, &data.clock_date), (Field::Weekday, &data.clock_weekday)].into_iter()
        .filter(|(field, text)| content.shows(*field) && !text.is_empty())
        .map(|(_, text)| text.as_str()).collect::<Vec<_>>().join("  ");
    let cy = h * 0.5;
    draw_text(s, hm, &f.hero_center, [pad, cy - 30.0, w - pad, cy + 12.0], pal.text);
    if !date_line.is_empty() {
        draw_text(s, &date_line, &f.metric, [pad, cy + 10.0, w - pad, cy + 32.0], pal.muted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pecofence_platform::hid_battery::{BatteryDevice, BatterySnapshot, DeviceKind};
    use pecofence_platform::media::MediaSnapshot;
    use pecofence_platform::sys_perf::PerfSnapshot;
    use pecofence_platform::weather::WeatherSnapshot;
    use pecofence_render::ThemeMode;

    #[test]
    fn render_memory_cleaner_states_offscreen() {
        use pecofence_platform::memory_cleaner::{CleanupState, MemorySnapshot};
        let mut painter = WidgetPainter::new().expect("offscreen painter");
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            for state in [CleanupState::Idle, CleanupState::Busy, CleanupState::Completed, CleanupState::NoCache, CleanupState::Cancelled, CleanupState::Failed("未获得所需权限，未执行清理".into())] {
                let data = WidgetTelemetrySnapshot {
                    memory: MemorySnapshot {
                        total_bytes: 32 * 1024 * 1024 * 1024,
                        available_bytes: 17 * 1024 * 1024 * 1024,
                        used_percent: 47,
                        low_priority_cache_bytes: Some(384 * 1024 * 1024),
                    },
                    memory_cleanup: state,
                    ..Default::default()
                };
                // Minimum width at 150% scaling: all status text and the action must still fit.
                let (pixels, hits) = painter.render(WidgetKind::MemoryCleaner, 402, 342, 144, &Theme::for_mode(mode), 100, false, false, None, 0, FocusTimerState::default(), &WeatherConfig::default(), &data).expect("memory widget");
                let clean_hits: Vec<_> = hits.iter().filter(|h| h.action == WidgetHitAction::MemoryClean).collect();
                assert_eq!(clean_hits.len(), usize::from(data.memory_cleanup != CleanupState::Busy));
                for hit in clean_hits {
                    assert!(hit.rect[0] >= 0.0 && hit.rect[2] <= 268.0);
                    assert!(hit.rect[1] >= 139.0 && hit.rect[3] <= 228.0);
                }
                assert_eq!(pixels.len(), 402 * 342 * 4);
            }
        }
    }

    #[test]
    fn renders_all_widget_kinds_in_dark_and_light_themes() {
        let mut painter = WidgetPainter::new().expect("WidgetPainter init");
        let populated = WidgetTelemetrySnapshot {
            battery: BatterySnapshot {
                failed: false,
                devices: vec![
                    BatteryDevice {
                        key: "usb:1".into(),
                        name: "VGN V98Pro V3".into(),
                        kind: DeviceKind::Keyboard,
                        transport: "2.4G",
                        percent: Some(82),
                        charging: false,
                        asleep: false,
                    },
                    BatteryDevice {
                        key: "usb:2".into(),
                        name: "ATK F1 Ultra Max 2.0".into(),
                        kind: DeviceKind::Mouse,
                        transport: "2.4G",
                        percent: Some(54),
                        charging: true,
                        asleep: false,
                    },
                    BatteryDevice {
                        key: "bt:1".into(),
                        name: "ROSE CAMBRIAN".into(),
                        kind: DeviceKind::Headset,
                        transport: "蓝牙",
                        percent: None,
                        charging: false,
                        asleep: false,
                    },
                ],
                scanned: true,
                updated_hms: "21:30:05".into(),
            },
            weather: [(WeatherConfig::default(), WeatherSnapshot {
                city: "北京".into(),
                temp_c: 14.5,
                feels_like_c: 13.0,
                temp_max_c: Some(18.0),
                temp_min_c: Some(6.0),
                humidity: Some(48),
                wind_kmh: Some(9.2),
                weather_code: 0,
                is_day: true,
                condition_text: "晴".into(),
                icon_glyph: "\u{E706}",
                updated_label: "12:00".into(),
                error: None,
            })].into_iter().collect(),
            media: MediaSnapshot {
                has_session: true,
                playing: true,
                title: "夜曲".into(),
                artist: "周杰伦".into(),
                album: "十一月的萧邦".into(),
                source_app: "Spotify".into(),
                position_secs: 60,
                duration_secs: 226,
            },
            perf: PerfSnapshot {
                cpu_percent: 23.4,
                cpu_delta: 2.1,
                cpu_temp_c: Some(58.0),
                thermal_zone_temp_c: None,
                mem_percent: 46.2,
                mem_used_gb: 14.82,
                mem_total_gb: 32.0,
                mem_delta_mb: 36,
                gpu_vram_used_gb: Some(2.42),
                gpu_vram_total_gb: Some(12.0),
                gpu_vram_percent: Some(20.2),
                gpu_vram_used_mb: Some(2478),
                gpu_vram_delta_mb: Some(48),
                gpu_shared_used_gb: Some(0.24),
                gpu_util_percent: Some(18.5),
                gpu_temp_c: Some(62.0),
                net_down_bps: 1_500_000,
                net_up_bps: 240_000,
                cpu_history: vec![12, 18, 25, 22, 23],
                mem_history: vec![45, 45, 46, 46, 46],
                gpu_history: vec![8, 12, 15, 20, 19],
                vram_history_mb: vec![2380, 2400, 2410, 2430, 2478],
                sample_seq: 5,
                updated_hms: "21:30:05".into(),
            },
            calendar: Some(super::super::CalendarDate { year: 2026, month: 11, day: 24, weekday: 2 }),
            network: Some((1_500_000, 240_000)),
            disks: vec![
                pecofence_platform::disk_space::DriveSpace {
                    letter: 'C',
                    label: "系统".into(),
                    used_bytes: 320 * (1 << 30),
                    total_bytes: 512 * (1 << 30),
                    free_bytes: 192 * (1 << 30),
                    used_percent: 63,
                },
                pecofence_platform::disk_space::DriveSpace {
                    letter: 'D',
                    label: "数据".into(),
                    used_bytes: 920 * (1 << 30),
                    total_bytes: 1024 * (1 << 30),
                    free_bytes: 104 * (1 << 30),
                    used_percent: 90,
                },
            ],
            clock_hm: "21:30".into(),
            clock_date: "11月24日".into(),
            clock_weekday: "星期二".into(),
            memory: pecofence_platform::memory_cleaner::MemorySnapshot {
                total_bytes: 32 * 1024 * 1024 * 1024,
                available_bytes: 17 * 1024 * 1024 * 1024,
                used_percent: 47,
                low_priority_cache_bytes: Some(384 * 1024 * 1024),
            },
            memory_cleanup: Default::default(),
        };

        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let theme = Theme::for_mode(mode);
            for &kind in WidgetKind::ALL {
                let (dw, dh) = kind.default_size_dip();
                for snap in [&WidgetTelemetrySnapshot::default(), &populated] {
                    let (pixels, hits) = painter
                        .render(kind, dw as u32, dh as u32, 96, &theme, 84, false, true, None, 0, FocusTimerState::default(), &WeatherConfig::default(), snap)
                        .expect("render widget");
                    assert_eq!(pixels.len(), (dw as usize) * (dh as usize) * 4);
                    if let Some(dir) = std::env::var_os("CLEARDESK_RENDER_DIR")
                        && snap.battery.scanned && kind == WidgetKind::Battery24g {
                        let path = std::path::PathBuf::from(dir).join(format!("battery-{mode:?}-{}x{}.bgra", dw as u32, dh as u32));
                        std::fs::write(path, &pixels).unwrap();
                    }
                    assert!(pixels.chunks_exact(4).any(|px| px[3] > 0), "empty alpha for {kind:?}");
                    if kind == WidgetKind::Media {
                        assert!(hits.iter().any(|h| h.action == WidgetHitAction::MediaPlayPause));
                        assert!(hits.iter().any(|h| h.action == WidgetHitAction::MediaPrev));
                        assert!(hits.iter().any(|h| h.action == WidgetHitAction::MediaNext));
                    }
                    if kind == WidgetKind::FocusTimer {
                        assert!(hits.iter().any(|h| h.action == WidgetHitAction::FocusToggle));
                        assert!(hits.iter().any(|h| h.action == WidgetHitAction::FocusReset));
                        assert!(hits.iter().any(|h| h.action == WidgetHitAction::FocusPreset));
                    }
                }
            }
            // Also verify compact saved Performance size (248 x 160 DIP) renders cleanly.
            let (compact_px, _) = painter
                .render(WidgetKind::Performance, 248, 160, 96, &theme, 84, false, false, None, 0, FocusTimerState::default(), &WeatherConfig::default(), &populated)
                .expect("render compact perf widget");
            assert_eq!(compact_px.len(), 248 * 160 * 4);
        }
        let theme = Theme::for_mode(ThemeMode::Light);
        let weather = WeatherConfig::default();
        for &kind in WidgetKind::ALL {
            let render = |p: &mut WidgetPainter| p.render(kind, 460, 260, 96, &theme, 90, true, false, None, 0, FocusTimerState::default(), &weather, &populated).unwrap().0;
            let full = render(&mut painter);
            for &(field, _) in kind.display_fields() {
                painter.content.toggle(field);
                assert!(render(&mut painter) != full, "{kind:?} did not hide {field:?}");
                painter.content.toggle(field);
            }
        }
        let battery = |p: &mut WidgetPainter, hover, page| p.render(WidgetKind::Battery24g, 180, 120, 96, &theme, 100, true, hover, None, page, FocusTimerState::default(), &weather, &populated).unwrap();
        let (idle, hits) = battery(&mut painter, false, 0);
        assert!(idle == battery(&mut painter, true, 0).0);
        for action in [WidgetHitAction::Menu, WidgetHitAction::Refresh, WidgetHitAction::BatteryNext] {
            assert!(hits.iter().any(|hit| hit.action == action));
        }
        assert!(idle != battery(&mut painter, false, 1).0);
        painter.content.toggle(Field::DeviceName);
        assert!(idle != battery(&mut painter, false, 0).0);
        painter.content.toggle(Field::DeviceName);

        for (font, pri_w, sec_w) in [
            (&painter.fonts.body_right, 70.0, 40.0),
            (&painter.fonts.small_right, 64.0, 36.0),
        ] {
            for text in ["100.0%", "99.9/128G", "999M/8G"] {
                let metrics = windows_canvas::TextLayout::new(text, font, pri_w, 24.0)
                    .expect("performance primary layout")
                    .metrics();
                assert!(
                    metrics.width <= pri_w,
                    "performance primary metric overflows: {text}: {} > {pri_w}",
                    metrics.width
                );
            }
            for text in ["150℃", "100%", "—"] {
                let metrics = windows_canvas::TextLayout::new(text, font, sec_w, 24.0)
                    .expect("performance secondary layout")
                    .metrics();
                assert!(
                    metrics.width <= sec_w,
                    "performance secondary metric overflows: {text}: {} > {sec_w}",
                    metrics.width
                );
            }
        }
        assert_eq!(format_temperature(Some(58.4)), "58℃");
        assert_eq!(format_temperature(None), "—");
        assert_eq!(format_vram_primary(1.42, 8.0, Some(1454), false), "1.4/8G");
        assert_eq!(format_vram_primary(1.42, 8.0, Some(1454), true), "1.42/8G");
        assert_eq!(format_vram_primary(0.62, 8.0, Some(635), false), "635M/8G");
        assert_eq!(format_mem_primary(14.82, 32.0, false), "14.8/32G");
        assert_eq!(format_mem_primary(14.82, 32.0, true), "14.82/32G");
    }
}
