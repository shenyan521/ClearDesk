//! Direct2D/DirectWrite widget painter and hit-region recorder for SettingsHost.

use super::style::{
    AnimState, BtnVariant, CTRL_RADIUS, HitId, NAV_W, Palette, ToastKind, mix, parse_hex_color,
    with_alpha,
};
use pecofence_render::RenderStack;
use pecofence_render::offscreen::{OffscreenTarget, cjk_text_format, dpi_scale, icon_text_format};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;
use windows_canvas::{
    ColorF, DrawingSession, Ellipse, FontWeight, ParagraphAlignment, Rect, RoundedRect,
    TextAlignment, TextFormat, Vector2, WordWrapping,
};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, SetDIBitsToDevice,
};

#[derive(Clone, Debug)]
pub struct HitBox {
    pub rect: [f32; 4],
    pub id: HitId,
    pub hand: bool,
}

impl HitBox {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect[0] && x <= self.rect[2] && y >= self.rect[1] && y <= self.rect[3]
    }
}

pub struct Fonts {
    pub title: TextFormat,
    pub section: TextFormat,
    pub body: TextFormat,
    pub body_bold: TextFormat,
    pub body_center: TextFormat,
    pub small: TextFormat,
    pub small_center: TextFormat,
    pub small_right: TextFormat,
    pub icon_sm: TextFormat,
    pub icon_md: TextFormat,
    pub brand: TextFormat,
}

impl Fonts {
    pub fn new() -> Result<Self, String> {
        let mk = |sz: f32, w: FontWeight, h: TextAlignment, v: ParagraphAlignment, wrap: WordWrapping| {
            cjk_text_format(sz, w, h, v, wrap).map_err(|e| format!("{e:?}"))
        };
        let mki = |sz: f32| icon_text_format(sz).map_err(|e| format!("{e:?}"));
        Ok(Self {
            title: mk(16.0, FontWeight(600), TextAlignment::Leading, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            section: mk(12.0, FontWeight(500), TextAlignment::Leading, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            body: mk(13.0, FontWeight::NORMAL, TextAlignment::Leading, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            body_bold: mk(13.0, FontWeight(600), TextAlignment::Leading, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            body_center: mk(12.5, FontWeight::NORMAL, TextAlignment::Center, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            small: mk(12.0, FontWeight::NORMAL, TextAlignment::Leading, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            small_center: mk(11.5, FontWeight(500), TextAlignment::Center, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            small_right: mk(12.0, FontWeight::NORMAL, TextAlignment::Trailing, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
            icon_sm: mki(12.5)?,
            icon_md: mki(15.0)?,
            brand: mk(14.5, FontWeight(600), TextAlignment::Leading, ParagraphAlignment::Center, WordWrapping::NoWrap)?,
        })
    }
}

pub struct Painter {
    offscreen: OffscreenTarget,
    pixels: Vec<u8>,
    pub fonts: Fonts,
}

impl Painter {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            offscreen: OffscreenTarget::new_low_footprint().map_err(|e| format!("{e:?}"))?,
            pixels: Vec::new(),
            fonts: Fonts::new()?,
        })
    }

    pub fn with_stack(stack: Rc<RenderStack>) -> Result<Self, String> {
        Ok(Self {
            offscreen: OffscreenTarget::with_stack(stack),
            pixels: Vec::new(),
            fonts: Fonts::new()?,
        })
    }

    pub fn render_with_hits<F>(
        &mut self,
        width_px: u32,
        height_px: u32,
        dpi: u32,
        pal: &Palette,
        draw_fn: F,
    ) -> Result<Vec<HitBox>, String>
    where
        F: FnOnce(&Canvas<'_>),
    {
        let scale = dpi_scale(dpi);
        let w_dips = width_px as f32 / scale;
        let h_dips = height_px as f32 / scale;
        let recorded = RefCell::new(Vec::new());
        let fonts = &self.fonts;
        self.pixels = self
            .offscreen
            .draw_pixels(width_px, height_px, Some(dpi), false, |dpi_session| {
                dpi_session.clear(pal.bg);
                let canvas = Canvas {
                    session: dpi_session,
                    pal,
                    fonts,
                    width: w_dips,
                    height: h_dips,
                    dpi: dpi.max(96),
                    clip_rect: RefCell::new(None),
                    hits: RefCell::new(Vec::new()),
                };
                draw_fn(&canvas);
                *recorded.borrow_mut() = canvas.hits.into_inner();
                Ok(())
            })
            .map_err(|e| format!("{e:?}"))?;
        Ok(recorded.into_inner())
    }

    pub fn present_hdc(&self, hdc: HDC) {
        let (w, h) = self.offscreen.size_px();
        if w == 0 || h == 0 || self.pixels.len() < (w as usize) * (h as usize) * 4 {
            return;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            bmiColors: [Default::default(); 1],
        };
        unsafe {
            SetDIBitsToDevice(
                hdc,
                0,
                0,
                w,
                h,
                0,
                0,
                0,
                h,
                self.pixels.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
            );
        }
    }

    #[cfg(test)]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

/// Immediate-mode Direct2D widget drawing & hit recording context (in DIPs).
pub struct Canvas<'a> {
    pub session: &'a DrawingSession<'a>,
    pub pal: &'a Palette,
    pub fonts: &'a Fonts,
    pub width: f32,
    pub height: f32,
    pub dpi: u32,
    clip_rect: RefCell<Option<[f32; 4]>>,
    hits: RefCell<Vec<HitBox>>,
}

impl<'a> Canvas<'a> {
    pub fn add_hit(&self, mut rect: [f32; 4], id: HitId, hand: bool) {
        if let Some(c) = *self.clip_rect.borrow() {
            rect = [
                rect[0].max(c[0]),
                rect[1].max(c[1]),
                rect[2].min(c[2]),
                rect[3].min(c[3]),
            ];
            if rect[2] <= rect[0] || rect[3] <= rect[1] {
                return;
            }
        }
        self.hits.borrow_mut().push(HitBox { rect, id, hand });
    }

    pub fn set_hit_clip(&self, clip: Option<[f32; 4]>) {
        *self.clip_rect.borrow_mut() = clip;
    }

    pub fn fill_rect(&self, r: [f32; 4], color: ColorF) {
        if let Ok(b) = self.session.create_solid_brush(color) {
            self.session
                .fill_rect(&Rect::new(r[0], r[1], r[2], r[3]), &b);
        }
    }

    pub fn fill_rounded(&self, r: [f32; 4], radius: f32, color: ColorF) {
        if let Ok(b) = self.session.create_solid_brush(color) {
            self.session.fill_rounded_rect(
                &RoundedRect::new(Rect::new(r[0], r[1], r[2], r[3]), radius, radius),
                &b,
            );
        }
    }

    pub fn stroke_rounded(&self, r: [f32; 4], radius: f32, color: ColorF, width: f32) {
        if let Ok(b) = self.session.create_solid_brush(color) {
            self.session.draw_rounded_rect(
                &RoundedRect::new(Rect::new(r[0], r[1], r[2], r[3]), radius, radius),
                &b,
                width,
            );
        }
    }

    pub fn line(&self, p0: [f32; 2], p1: [f32; 2], color: ColorF, width: f32) {
        if let Ok(b) = self.session.create_solid_brush(color) {
            self.session
                .draw_line(Vector2::new(p0[0], p0[1]), Vector2::new(p1[0], p1[1]), &b, width);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: ColorF) {
        if let Ok(b) = self.session.create_solid_brush(color) {
            self.session
                .fill_ellipse(&Ellipse::circle(Vector2::new(cx, cy), r), &b);
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, color: ColorF, width: f32) {
        if let Ok(b) = self.session.create_solid_brush(color) {
            self.session
                .draw_ellipse(&Ellipse::circle(Vector2::new(cx, cy), r), &b, width);
        }
    }

    pub fn text(&self, r: [f32; 4], s: &str, fmt: &TextFormat, color: ColorF) {
        if s.is_empty() {
            return;
        }
        if let Ok(b) = self.session.create_solid_brush(color) {
            self.session
                .draw_text_clipped(s, fmt, &Rect::new(r[0], r[1], r[2], r[3]), &b);
        }
    }

    /// Flat hairline grouped card surface.
    pub fn draw_card(&self, r: [f32; 4], radius: f32, hover_t: f32) {
        let bg = mix(self.pal.card, self.pal.card_hover, hover_t * 0.5);
        self.fill_rounded(r, radius, bg);
        self.stroke_rounded(r, radius, self.pal.card_border, 1.0);
    }

    pub fn draw_input_frame(&self, r: [f32; 4], focused: bool) {
        self.fill_rounded(r, CTRL_RADIUS, self.pal.ctrl_bg);
        let stroke = if focused { self.pal.accent } else { self.pal.ctrl_border };
        self.stroke_rounded(r, CTRL_RADIUS, stroke, if focused { 1.4 } else { 1.0 });
    }

    /// Unified Direct2D searchable combobox (left inline EDIT + right dropdown chevron).
    /// Returns the inner edit rect to pass into `InlineEditSpec`.
    pub fn draw_city_combobox(
        &self,
        r: [f32; 4],
        id: &str,
        focused: bool,
        open: bool,
        anim: &AnimState,
        now: Instant,
    ) -> [f32; 4] {
        let active = focused || open;
        self.draw_input_frame(r, active);
        let btn_w = 28.0;
        let split_x = (r[2] - btn_w).max(r[0] + 40.0);
        let btn_rect = [split_x, r[1], r[2], r[3]];
        let hit = HitId::CityDropdownToggle(id.to_owned());
        let ht = anim.hover_t(&hit, now);
        if ht > 0.01 || open {
            let tint = if open {
                self.pal.ctrl_hover
            } else {
                with_alpha(self.pal.ctrl_hover, ht)
            };
            self.fill_rounded(
                [split_x + 1.0, r[1] + 2.0, r[2] - 2.0, r[3] - 2.0],
                CTRL_RADIUS - 1.5,
                tint,
            );
        }
        self.line(
            [split_x, r[1] + 6.0],
            [split_x, r[3] - 6.0],
            self.pal.divider,
            1.0,
        );
        self.text(
            btn_rect,
            if open { "\u{E70E}" } else { "\u{E70D}" },
            &self.fonts.icon_sm,
            if active || ht > 0.01 { self.pal.text } else { self.pal.muted },
        );
        self.add_hit(btn_rect, hit, true);
        [r[0], r[1], split_x, r[3]]
    }

    /// Recessed Linear/Apple segmented choice without shared fence-tab animation state.
    pub fn draw_segmented_choice<T: Copy + PartialEq>(
        &self,
        r: [f32; 4],
        options: &[(T, &str)],
        active: T,
        hit_for: impl Fn(T) -> HitId,
        anim: &AnimState,
        now: Instant,
    ) {
        if options.is_empty() {
            return;
        }
        self.fill_rounded(r, CTRL_RADIUS + 1.0, self.pal.card_alt);
        let pad = 2.5;
        let seg_w = (r[2] - r[0] - pad * 2.0).max(1.0) / options.len() as f32;
        for (i, &(opt, label)) in options.iter().enumerate() {
            let sr = [
                r[0] + pad + i as f32 * seg_w,
                r[1] + pad,
                r[0] + pad + (i + 1) as f32 * seg_w,
                r[3] - pad,
            ];
            let hit = hit_for(opt);
            let selected = opt == active;
            if selected {
                self.fill_rounded(sr, CTRL_RADIUS - 1.0, self.pal.card);
                self.stroke_rounded(sr, CTRL_RADIUS - 1.0, self.pal.card_border, 1.0);
            } else {
                let ht = anim.hover_t(&hit, now);
                if ht > 0.01 {
                    self.fill_rounded(sr, CTRL_RADIUS - 1.0, with_alpha(self.pal.card, ht * 0.55));
                }
            }
            self.text(
                sr,
                label,
                &self.fonts.body_center,
                if selected { self.pal.text } else { self.pal.muted },
            );
            self.add_hit(sr, hit, true);
        }
    }

    pub fn draw_button(
        &self,
        r: [f32; 4],
        label: &str,
        variant: BtnVariant,
        id: Option<HitId>,
        disabled: bool,
        anim: &AnimState,
        now: Instant,
    ) {
        let (ht, pt) = match &id {
            Some(h) if !disabled => (anim.hover_t(h, now), anim.press_t(h, now)),
            _ => (0.0, 0.0),
        };
        let is_pill = matches!(variant, BtnVariant::Pill(_));
        let radius = if is_pill { (r[3] - r[1]) * 0.5 } else { CTRL_RADIUS };
        let (bg, border, fg) = match variant {
            BtnVariant::Primary => {
                let c = mix(self.pal.accent, self.pal.accent_hover, ht);
                let c = mix(c, self.pal.bg, pt * 0.14);
                (c, c, self.pal.accent_text)
            }
            BtnVariant::Danger => {
                let base = self.pal.danger_soft;
                let bg = mix(base, self.pal.danger, ht * 0.18);
                (bg, with_alpha(self.pal.danger, 0.35), self.pal.danger)
            }
            BtnVariant::Pill(active) => {
                if active {
                    let bg = mix(self.pal.accent_soft, with_alpha(self.pal.accent, 0.22), ht);
                    (bg, with_alpha(self.pal.accent, 0.55), self.pal.accent)
                } else {
                    let bg = mix(self.pal.ctrl_bg, self.pal.ctrl_hover, ht);
                    (bg, self.pal.ctrl_border, self.pal.muted)
                }
            }
            BtnVariant::Secondary => {
                let bg = mix(self.pal.ctrl_bg, self.pal.ctrl_hover, ht);
                let bg = mix(bg, self.pal.ctrl_press, pt);
                (bg, self.pal.ctrl_border, self.pal.text)
            }
        };
        let alpha = if disabled { 0.42 } else { 1.0 };
        let inset = pt * 1.2;
        let dr = [
            r[0] + inset,
            r[1] + inset,
            (r[2] - inset).max(r[0] + inset + 2.0),
            (r[3] - inset).max(r[1] + inset + 2.0),
        ];
        self.fill_rounded(dr, radius, with_alpha(bg, alpha));
        if border.a > 0.01 {
            self.stroke_rounded(dr, radius, with_alpha(border, alpha), 1.0);
        }
        self.text(
            [r[0], r[1] + pt * 0.6, r[2], r[3] + pt * 0.6],
            label,
            &self.fonts.body_center,
            with_alpha(fg, alpha),
        );
        if let Some(hit) = id.filter(|_| !disabled) {
            self.add_hit(r, hit, true);
        }
    }

    /// Recessed segmented control with gliding Windows 11 pill and bottom accent indicator.
    pub fn draw_segmented_tabs<T: Copy + PartialEq>(
        &self,
        r: [f32; 4],
        tabs: &[(T, &str)],
        active: T,
        hit_for: impl Fn(T) -> HitId,
        anim: &mut AnimState,
        now: Instant,
    ) {
        if tabs.is_empty() {
            return;
        }
        self.fill_rounded(r, CTRL_RADIUS + 1.0, self.pal.card_alt);
        let pad = 2.5;
        let inner_w = (r[2] - r[0] - pad * 2.0).max(1.0);
        let seg_w = inner_w / tabs.len() as f32;
        let active_idx = tabs.iter().position(|(t, _)| *t == active).unwrap_or(0);
        let target_x = r[0] + pad + active_idx as f32 * seg_w;
        let (gx, gw) = anim.sync_fence_tab(target_x, seg_w, now);
        // Hover tint behind inactive items first
        for (i, &(tab, _)) in tabs.iter().enumerate() {
            if tab == active {
                continue;
            }
            let sr = [
                r[0] + pad + i as f32 * seg_w,
                r[1] + pad,
                r[0] + pad + (i + 1) as f32 * seg_w,
                r[3] - pad,
            ];
            let hit = hit_for(tab);
            let ht = anim.hover_t(&hit, now);
            if ht > 0.01 {
                self.fill_rounded(sr, CTRL_RADIUS - 1.0, with_alpha(self.pal.card, ht * 0.55));
            }
        }
        // Gliding active pill + Windows 11 bottom accent bar
        let pill = [gx, r[1] + pad, gx + gw, r[3] - pad];
        self.fill_rounded(pill, CTRL_RADIUS - 1.0, self.pal.card);
        self.stroke_rounded(pill, CTRL_RADIUS - 1.0, self.pal.card_border, 1.0);
        let bar_half = (gw * 0.22).clamp(10.0, 26.0);
        let bar_cx = gx + gw * 0.5;
        self.fill_rounded(
            [bar_cx - bar_half, pill[3] - 3.0, bar_cx + bar_half, pill[3] - 0.6],
            1.2,
            self.pal.accent,
        );
        for (i, &(tab, label)) in tabs.iter().enumerate() {
            let sr = [
                r[0] + pad + i as f32 * seg_w,
                r[1] + pad,
                r[0] + pad + (i + 1) as f32 * seg_w,
                r[3] - pad,
            ];
            let hit = hit_for(tab);
            let is_active = tab == active;
            let fg = if is_active { self.pal.text } else { self.pal.muted };
            self.text(
                sr,
                label,
                if is_active {
                    &self.fonts.body_center
                } else {
                    &self.fonts.body_center
                },
                fg,
            );
            self.add_hit(sr, hit, true);
        }
    }

    /// Minimal 36x20 WinUI 3 pill toggle switch with elastic horizontal thumb stretch.
    pub fn draw_toggle(
        &self,
        right_x: f32,
        center_y: f32,
        t: f32,
        id: Option<HitId>,
        disabled: bool,
        anim: &AnimState,
        now: Instant,
    ) {
        let w = 36.0;
        let h = 20.0;
        let r = [right_x - w, center_y - h * 0.5, right_x, center_y + h * 0.5];
        let (ht, pt) = id.as_ref().filter(|_| !disabled).map_or((0.0, 0.0), |h| {
            (anim.hover_t(h, now), anim.press_t(h, now))
        });
        let t_color = t.clamp(0.0, 1.0);
        let t_pos = t.clamp(-0.06, 1.06);
        let off_bg = mix(self.pal.toggle_off, self.pal.ctrl_hover, ht * 0.45);
        let on_bg = mix(self.pal.accent, self.pal.accent_hover, ht * 0.5);
        let bg = mix(off_bg, on_bg, t_color);
        let alpha = if disabled { 0.42 } else { 1.0 };
        self.fill_rounded(r, h * 0.5, with_alpha(bg, alpha));
        let border = mix(self.pal.toggle_off_border, on_bg, t_color);
        self.stroke_rounded(r, h * 0.5, with_alpha(border, alpha), 1.0);

        let thumb_ry = 7.0 + ht * 0.6;
        // WinUI 3 thumb stretches horizontally mid-slide and on press.
        let travel_stretch = (1.0 - (2.0 * t_color - 1.0).abs()) * 3.8;
        let thumb_rx = thumb_ry + travel_stretch + pt * 2.2;
        let start_x = r[0] + 10.0;
        let end_x = r[2] - 10.0;
        let cx = (start_x + (end_x - start_x) * t_pos).clamp(r[0] + thumb_rx + 2.0, r[2] - thumb_rx - 2.0);
        let thumb_color = mix(self.pal.toggle_knob_off, self.pal.accent_text, t_color);
        self.fill_rounded(
            [cx - thumb_rx, center_y - thumb_ry, cx + thumb_rx, center_y + thumb_ry],
            thumb_ry,
            with_alpha(thumb_color, alpha),
        );
        if let Some(hit) = id.filter(|_| !disabled) {
            self.add_hit([r[0] - 6.0, r[1] - 6.0, r[2] + 4.0, r[3] + 6.0], hit, true);
        }
    }

    pub fn draw_combo(
        &self,
        r: [f32; 4],
        value_label: &str,
        id: HitId,
        disabled: bool,
        anim: &AnimState,
        now: Instant,
    ) {
        let ht = if disabled { 0.0 } else { anim.hover_t(&id, now) };
        let bg = mix(self.pal.ctrl_bg, self.pal.ctrl_hover, ht);
        let alpha = if disabled { 0.42 } else { 1.0 };
        self.fill_rounded(r, CTRL_RADIUS, with_alpha(bg, alpha));
        self.stroke_rounded(r, CTRL_RADIUS, with_alpha(self.pal.ctrl_border, alpha), 1.0);
        self.text(
            [r[0] + 10.0, r[1], r[2] - 26.0, r[3]],
            value_label,
            &self.fonts.body,
            with_alpha(self.pal.text, alpha),
        );
        self.text(
            [r[2] - 24.0, r[1], r[2] - 4.0, r[3]],
            "\u{E70D}",
            &self.fonts.icon_sm,
            with_alpha(self.pal.muted, alpha),
        );
        if !disabled {
            self.add_hit(r, id, true);
        }
    }

    pub fn draw_slider(
        &self,
        r: [f32; 4],
        min: f32,
        max: f32,
        val: f32,
        id: HitId,
        disabled: bool,
        anim: &AnimState,
        now: Instant,
    ) {
        let ht = if disabled { 0.0 } else { anim.hover_t(&id, now) };
        let frac = ((val - min) / (max - min).max(0.001)).clamp(0.0, 1.0);
        let cy = (r[1] + r[3]) * 0.5;
        let track_l = r[0] + 8.0;
        let track_r = (r[2] - 8.0).max(track_l + 4.0);
        let kx = track_l + (track_r - track_l) * frac;
        let alpha = if disabled { 0.42 } else { 1.0 };

        self.fill_rounded(
            [track_l, cy - 1.5, track_r, cy + 1.5],
            1.5,
            with_alpha(self.pal.toggle_off, alpha),
        );
        self.fill_rounded(
            [track_l, cy - 1.5, kx.max(track_l + 2.0), cy + 1.5],
            1.5,
            with_alpha(self.pal.accent, alpha),
        );

        let pt = if disabled { 0.0 } else { anim.press_t(&id, now) };
        let kr = 6.8 + ht * 1.4 - pt * 0.4;
        let dark = self.pal.bg.r < 0.5;
        let thumb_fill = if dark {
            ColorF::new(0.95, 0.96, 0.98, 1.0)
        } else {
            self.pal.card
        };
        let thumb_stroke = if ht > 0.01 {
            self.pal.accent
        } else if dark {
            ColorF::new(0.10, 0.11, 0.14, 0.45)
        } else {
            self.pal.ctrl_border
        };
        self.fill_circle(kx, cy, kr, with_alpha(thumb_fill, alpha));
        self.stroke_circle(kx, cy, kr, with_alpha(thumb_stroke, alpha), 1.1);
        // WinUI 3 inner accent dot expands on hover and shrinks slightly while dragging.
        let inner_r = (3.2 + ht * 1.1 - pt * 0.8).max(1.8);
        self.fill_circle(kx, cy, inner_r, with_alpha(self.pal.accent, alpha));

        if !disabled {
            self.add_hit([r[0], r[1] - 4.0, r[2], r[3] + 4.0], id, true);
        }
    }

    /// Circular swatch dot with clean selection ring.
    pub fn draw_swatch(
        &self,
        cx: f32,
        cy: f32,
        radius: f32,
        color_hex: Option<&str>,
        selected: bool,
        id: HitId,
        anim: &AnimState,
        now: Instant,
    ) {
        let ht = anim.hover_t(&id, now);
        let rr = radius + ht * 1.6;
        if selected {
            self.stroke_circle(cx, cy, rr + 3.0, self.pal.accent, 1.8);
        }
        if let Some(c) = parse_hex_color(color_hex) {
            self.fill_circle(cx, cy, rr, c);
            self.stroke_circle(cx, cy, rr, self.pal.card_border, 1.0);
        } else {
            self.fill_circle(cx, cy, rr, self.pal.ctrl_hover);
            self.stroke_circle(cx, cy, rr, self.pal.ctrl_border, 1.0);
            let d = rr * 0.55;
            self.line([cx - d, cy + d], [cx + d, cy - d], self.pal.muted, 1.4);
        }
        self.add_hit([cx - rr - 4.0, cy - rr - 4.0, cx + rr + 4.0, cy + rr + 4.0], id, true);
    }

    pub fn draw_hotkey_pill(
        &self,
        r: [f32; 4],
        label: &str,
        recording: bool,
        disabled: bool,
        id: HitId,
        anim: &AnimState,
        now: Instant,
    ) {
        let ht = if disabled { 0.0 } else { anim.hover_t(&id, now) };
        let alpha = if disabled { 0.45 } else { 1.0 };
        let bg = if recording && !disabled {
            self.pal.accent_soft
        } else {
            mix(self.pal.ctrl_bg, self.pal.ctrl_hover, ht)
        };
        let stroke = if recording && !disabled { self.pal.accent } else { self.pal.ctrl_border };
        self.fill_rounded(r, CTRL_RADIUS, with_alpha(bg, alpha));
        self.stroke_rounded(r, CTRL_RADIUS, with_alpha(stroke, alpha), if recording && !disabled { 1.4 } else { 1.0 });
        let txt = if recording && !disabled { "按下组合键..." } else { label };
        let fg = if recording && !disabled { self.pal.accent } else { self.pal.text };
        self.text(r, txt, &self.fonts.body_center, with_alpha(fg, alpha));
        if !disabled {
            self.add_hit(r, id, true);
        }
    }

    pub fn draw_scrollbar(
        &self,
        viewport: [f32; 4],
        scroll_y: f32,
        max_scroll: f32,
        content_h: f32,
        anim: &AnimState,
        now: Instant,
    ) {
        if max_scroll <= 1.0 || content_h <= 1.0 {
            return;
        }
        let vh = viewport[3] - viewport[1];
        let thumb_h = scrollbar_thumb_height(vh, content_h);
        let frac = (scroll_y / max_scroll).clamp(0.0, 1.0);
        let y = viewport[1] + (vh - thumb_h) * frac;
        let hit = HitId::ScrollbarThumb;
        let ht = anim.hover_t(&hit, now);
        let w = 4.0 + ht * 2.5;
        let rx = viewport[2] - 4.0;
        let rect = [rx - w, y + 4.0, rx, y + thumb_h - 4.0];
        let color = mix(self.pal.scroll_thumb, self.pal.scroll_thumb_hover, ht);
        self.fill_rounded(rect, w * 0.5, color);
        self.add_hit([rx - 14.0, rect[1], viewport[2], rect[3]], hit, true);
    }

    pub fn draw_toast(&self, anim: &AnimState, now: Instant) {
        let Some(t) = anim.toast.as_ref() else {
            return;
        };
        let raw_p = t.reveal.value_at(now);
        let p = raw_p.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }
        let w = (self.width - NAV_W - 64.0).clamp(220.0, 380.0);
        let h = 36.0;
        let x0 = (self.width + NAV_W - w) * 0.5;
        let y0 = self.height - 52.0 + (1.0 - raw_p) * 24.0;
        let rect = [x0, y0, x0 + w, y0 + h];
        self.fill_rounded([rect[0], rect[1] + 2.0, rect[2], rect[3] + 2.0], 8.0, with_alpha(self.pal.shadow, p * 0.7));
        self.fill_rounded(rect, 8.0, with_alpha(self.pal.card, p));
        let accent = match t.kind {
            ToastKind::Success => self.pal.ok,
            ToastKind::Error => self.pal.danger,
            ToastKind::Info => self.pal.accent,
        };
        self.stroke_rounded(rect, 8.0, with_alpha(self.pal.ctrl_border, p), 1.0);
        let icon = match t.kind {
            ToastKind::Success => "\u{E73E}",
            ToastKind::Error => "\u{EA39}",
            ToastKind::Info => "\u{E946}",
        };
        self.text([rect[0] + 10.0, rect[1], rect[0] + 32.0, rect[3]], icon, &self.fonts.icon_sm, with_alpha(accent, p));
        self.text([rect[0] + 34.0, rect[1], rect[2] - 30.0, rect[3]], &t.message, &self.fonts.body, with_alpha(self.pal.text, p));
        self.text([rect[2] - 30.0, rect[1], rect[2] - 6.0, rect[3]], "\u{E711}", &self.fonts.icon_sm, with_alpha(self.pal.muted, p));
        self.add_hit([rect[2] - 32.0, rect[1], rect[2], rect[3]], HitId::ToastClose, true);
    }

    pub fn draw_input_fallback_text(&self, spec: &super::state::InlineEditSpec) {
        let [left, top, right, bottom] = spec.rect_dips;
        let inner = [left + 10.0, top, right - 10.0, bottom];
        if inner[2] <= inner[0] || inner[3] <= inner[1] {
            return;
        }
        if spec.text.is_empty() {
            if !spec.placeholder.is_empty() {
                self.text(inner, spec.placeholder, &self.fonts.body, self.pal.subtle_text);
            }
        } else {
            self.text(inner, &spec.text, &self.fonts.body, self.pal.text);
        }
    }

    pub fn dropdown_overlay_rect(
        &self,
        dd: &super::state::DropdownState,
        anim: &AnimState,
        now: Instant,
    ) -> Option<([f32; 4], f32, usize)> {
        let raw_p = anim.dropdown_open.value_at(now);
        let p = raw_p.clamp(0.0, 1.0);
        if p <= 0.01 || dd.options.is_empty() {
            return None;
        }
        let item_h = 30.0;
        let space_below = (self.height - dd.anchor_y - 12.0).max(0.0);
        let anchor_top = dd.anchor_y - 38.0;
        let space_above = (anchor_top - 12.0).max(0.0);
        let want_items = dd.options.len().min(9);
        let want_h = want_items as f32 * item_h + 8.0;
        let open_above = space_below < want_h && space_above > space_below;
        let avail = if open_above { space_above } else { space_below };
        let max_items = want_items.min((((avail - 8.0) / item_h).floor() as usize).max(1));
        let full_h = max_items as f32 * item_h + 8.0;
        let box_h = (full_h * (0.84 + 0.16 * raw_p.clamp(0.0, 1.04))).max(item_h);
        let box_w = dd.width.clamp(140.0, (self.width - 32.0).max(140.0));
        let x0 = dd.anchor_x.clamp(12.0, (self.width - box_w - 12.0).max(12.0));
        let y0 = if open_above {
            (anchor_top - full_h).max(12.0)
        } else {
            dd.anchor_y
        };
        let animated_y = if open_above {
            y0 + (1.0 - raw_p) * 3.5
        } else {
            y0 - (1.0 - raw_p) * 3.5
        };
        Some(([x0, animated_y, x0 + box_w, animated_y + box_h], p, max_items))
    }

    pub fn draw_dropdown_overlay(
        &self,
        dd: &super::state::DropdownState,
        anim: &AnimState,
        now: Instant,
    ) -> Option<[f32; 4]> {
        let (rect, p, max_items) = self.dropdown_overlay_rect(dd, anim, now)?;
        let item_h = 30.0;
        let box_w = rect[2] - rect[0];
        let detail_w = (box_w * 0.42).clamp(64.0, 116.0);
        self.fill_rounded([rect[0] + 1.0, rect[1] + 3.0, rect[2] + 1.0, rect[3] + 5.0], 8.0, with_alpha(self.pal.shadow, 0.85 * p));
        self.fill_rounded(rect, 8.0, with_alpha(self.pal.card, p));
        self.stroke_rounded(rect, 8.0, with_alpha(self.pal.ctrl_border, p), 1.0);

        for (i, opt) in dd.options.iter().take(max_items).enumerate() {
            let iy = rect[1] + 4.0 + i as f32 * item_h;
            let ir = [rect[0] + 4.0, iy, rect[2] - 4.0, iy + item_h - 2.0];
            let hit = HitId::DropdownItem(i);
            let ht = anim.hover_t(&hit, now);
            let selected = i == dd.selected;
            let row_bg = if selected {
                mix(self.pal.accent_soft, with_alpha(self.pal.accent, 0.20), ht)
            } else {
                mix(ColorF::new(0.0, 0.0, 0.0, 0.0), self.pal.ctrl_hover, ht)
            };
            if row_bg.a > 0.005 {
                self.fill_rounded(ir, 5.0, with_alpha(row_bg, p));
            }
            let label_right = if opt.detail.is_empty() {
                ir[2] - 10.0
            } else {
                self.text(
                    [ir[2] - detail_w - 8.0, ir[1], ir[2] - 10.0, ir[3]],
                    &opt.detail,
                    &self.fonts.small_right,
                    with_alpha(self.pal.muted, p),
                );
                ir[2] - detail_w - 14.0
            };
            self.text(
                [ir[0] + 10.0, ir[1], label_right, ir[3]],
                &opt.label,
                if selected { &self.fonts.body_bold } else { &self.fonts.body },
                with_alpha(if selected { self.pal.accent } else { self.pal.text }, p),
            );
            self.add_hit(ir, hit, true);
        }
        Some(rect)
    }
}

pub fn scrollbar_thumb_height(viewport: f32, content: f32) -> f32 {
    let max_height = viewport * 0.85;
    (viewport * viewport / content).clamp(28.0_f32.min(max_height), max_height)
}
