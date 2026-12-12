//! Theme tokens for the GLASS-C fence chrome.
//!
//! Interaction tokens follow WinUI; cool neutral surfaces and directional edges give the
//! desktop and settings a shared palette. GLASS-C paints a translucent fill of `solid_fill`
//! (see [`crate::glass_c`]).

use windows_canvas::ColorF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub mode: ThemeMode,
    /// Fence body fill (SolidBackgroundFillColorBase).
    pub solid_fill: ColorF,
    /// Extra translucent layer (scrollbar track, etc.).
    pub layer_fill: ColorF,
    /// The single glass edge: a 1 px rim, brighter at the top (ControlElevationBorder idiom).
    pub glass_rim_top: ColorF,
    pub glass_rim_bottom: ColorF,
    /// Tertiary text (TextFillColorTertiary): empty state, item count.
    pub text_tertiary: ColorF,
    /// ControlStrongFillColorDefault: the overlay scrollbar thumb in every state (WinUI keeps
    /// the colour and only changes the width on hover / press).
    pub control_strong: ColorF,
    /// Accent wash shown while a drop hovers the fence.
    pub drop_highlight: ColorF,
    /// Active tab pill in a tabbed fence (LayerOnAcrylicFill-ish).
    pub tab_active_fill: ColorF,
    /// 1px outer stroke (CardStrokeColorDefault / SurfaceStrokeColorDefault).
    pub stroke: ColorF,
    /// Divider between title bar and content (DividerStrokeColorDefault).
    pub divider: ColorF,
    /// Primary text (TextFillColorPrimary).
    pub text_primary: ColorF,
    /// Secondary text (TextFillColorSecondary).
    pub text_secondary: ColorF,
    /// Hover fill for items/buttons (SubtleFillColorSecondary: #0FFFFFFF dark / #09000000 light).
    pub subtle_hover: ColorF,
    /// Pressed fill (SubtleFillColorTertiary: #0AFFFFFF dark / #06000000 light).
    pub subtle_pressed: ColorF,
    /// Selected item fill / stroke (accent-tinted, like the desktop ListView) while the fence
    /// is the active window.
    pub selection_fill: ColorF,
    pub selection_stroke: ColorF,
    /// Neutral selection look while another window is active (Explorer LISS_SELECTEDNOTFOCUS):
    /// a step stronger than `subtle_hover` so it still reads as "selected", not "hovered".
    pub selection_fill_inactive: ColorF,
    pub selection_stroke_inactive: ColorF,
    /// Keyboard focus visual (FocusStrokeColorOuter / FocusStrokeColorInner): a 2 px outer and
    /// 1 px inner ring around the cursor item after keyboard navigation.
    pub focus_outer: ColorF,
    pub focus_inner: ColorF,
    /// The opaque accent the selection tokens derive from (tray icon, settings page brand).
    pub accent: ColorF,
    /// Window corner radius in DIPs, shared by the compositor clip and the roomy GLASS-C rim.
    pub corner_radius: f32,
    /// Title bar height in DIPs.
    pub title_height: f32,
    /// Captions sit on bare wallpaper (a fully transparent plate): titles, tabs and labels
    /// get the legibility halo Liquid Glass labels always have.
    pub text_halo: bool,
}

impl Theme {
    pub const fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            solid_fill: ColorF::from_rgba8(0x1B, 0x22, 0x2E, 0xFF),
            layer_fill: ColorF::from_rgba8(0x22, 0x2C, 0x3A, 0x66),
            glass_rim_top: ColorF::from_rgba8(0xE8, 0xF2, 0xFC, 0x52),
            glass_rim_bottom: ColorF::from_rgba8(0xC8, 0xDC, 0xF0, 0x16),
            text_tertiary: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x8C),
            control_strong: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x8F),
            drop_highlight: ColorF::from_rgba8(0x60, 0xCD, 0xFF, 0x18),
            tab_active_fill: ColorF::from_rgba8(0xE4, 0xF0, 0xFA, 0x28),
            stroke: ColorF::from_rgba8(0xE2, 0xEE, 0xFA, 0x28),
            divider: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x14),
            text_primary: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0xFF),
            text_secondary: ColorF::from_rgba8(0xF0, 0xF5, 0xFC, 0xCC),
            subtle_hover: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x14),
            subtle_pressed: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x0C),
            selection_fill: ColorF::from_rgba8(0x60, 0xCD, 0xFF, 0x33),
            selection_stroke: ColorF::from_rgba8(0x60, 0xCD, 0xFF, 0x70),
            selection_fill_inactive: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x1F),
            selection_stroke_inactive: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x2E),
            focus_outer: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0xFF),
            focus_inner: ColorF::from_rgba8(0x00, 0x00, 0x00, 0xB3),
            accent: ColorF::from_rgba8(0x60, 0xCD, 0xFF, 0xFF),
            corner_radius: 8.0,
            title_height: 36.0,
            text_halo: false,
        }
    }

    pub const fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            solid_fill: ColorF::from_rgba8(0xF6, 0xF9, 0xFD, 0xFF),
            layer_fill: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0x88),
            glass_rim_top: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0xBD),
            glass_rim_bottom: ColorF::from_rgba8(0x1E, 0x36, 0x50, 0x24),
            text_tertiary: ColorF::from_rgba8(0x12, 0x20, 0x32, 0x78),
            control_strong: ColorF::from_rgba8(0x12, 0x20, 0x32, 0x78),
            drop_highlight: ColorF::from_rgba8(0x00, 0x5F, 0xB8, 0x16),
            tab_active_fill: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0xA8),
            stroke: ColorF::from_rgba8(0x1E, 0x36, 0x50, 0x22),
            divider: ColorF::from_rgba8(0x18, 0x2A, 0x40, 0x12),
            text_primary: ColorF::from_rgba8(0x11, 0x1C, 0x2B, 0xEE),
            text_secondary: ColorF::from_rgba8(0x20, 0x32, 0x4A, 0xAD),
            subtle_hover: ColorF::from_rgba8(0x10, 0x22, 0x38, 0x0C),
            subtle_pressed: ColorF::from_rgba8(0x10, 0x22, 0x38, 0x08),
            selection_fill: ColorF::from_rgba8(0x00, 0x5F, 0xB8, 0x29),
            selection_stroke: ColorF::from_rgba8(0x00, 0x5F, 0xB8, 0x6E),
            selection_fill_inactive: ColorF::from_rgba8(0x00, 0x00, 0x00, 0x12),
            selection_stroke_inactive: ColorF::from_rgba8(0x00, 0x00, 0x00, 0x1F),
            focus_outer: ColorF::from_rgba8(0x00, 0x00, 0x00, 0xE4),
            focus_inner: ColorF::from_rgba8(0xFF, 0xFF, 0xFF, 0xB3),
            accent: ColorF::from_rgba8(0x00, 0x5F, 0xB8, 0xFF),
            corner_radius: 8.0,
            title_height: 36.0,
            text_halo: false,
        }
    }

    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    /// The theme the item names are drawn with. 「图标名称颜色」 白色 / 黑色 takes the text of
    /// this material's dark / light theme whatever the backdrop; the plate, hover and focus
    /// tokens stay as picked for it, and the halo follows the text.
    pub fn with_label_color(mut self, color: pecofence_core::LabelColor) -> Self {
        let mode = match color {
            pecofence_core::LabelColor::Auto => return self,
            pecofence_core::LabelColor::White => ThemeMode::Dark,
            pecofence_core::LabelColor::Black => ThemeMode::Light,
        };
        let ink = Self::for_mode(mode);
        self.text_primary = ink.text_primary;
        self.text_secondary = ink.text_secondary;
        self.text_tertiary = ink.text_tertiary;
        self
    }

    /// Retints the accent-derived tokens (selection, marquee, drop wash, caret) from the user's
    /// system accent — WinUI `AccentFillColorDefault`: pass `AccentLight2` for the dark theme
    /// and `AccentDark1` for the light theme. The alphas stay as in the defaults.
    pub fn with_accent(mut self, rgb: [u8; 3]) -> Self {
        let [r, g, b] = rgb;
        let tint = |a: f32| ColorF {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        };
        self.selection_fill = tint(self.selection_fill.a);
        self.selection_stroke = tint(self.selection_stroke.a);
        self.drop_highlight = tint(self.drop_highlight.a);
        self.accent = tint(1.0);
        self
    }

    /// The accent as 8-bit RGB (tray icon, settings page).
    pub fn accent_rgb8(&self) -> [u8; 3] {
        let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        [c(self.accent.r), c(self.accent.g), c(self.accent.b)]
    }
}

/// `c` with its alpha multiplied by `a` (fading a token in or out).
pub fn with_alpha(c: ColorF, a: f32) -> ColorF {
    ColorF { a: c.a * a, ..c }
}

/// Straight per-channel RGBA interpolation from `a` (t = 0) to `b` (t = 1).
pub fn lerp(a: ColorF, b: ColorF, t: f32) -> ColorF {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: f32, y: f32| x + (y - x) * t;
    ColorF {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        a: mix(a.a, b.a),
    }
}

/// Segoe UI Variable is the Windows 11 system font; DirectWrite exposes the optical sizes as
/// separate legacy family names. Windows 10 does not ship it, so these resolve to Segoe UI
/// there (see `pecofence_platform::fonts`).
pub fn font_text() -> &'static str {
    pecofence_platform::fonts::text_face()
}
pub fn font_small() -> &'static str {
    pecofence_platform::fonts::small_face()
}
pub fn font_display() -> &'static str {
    pecofence_platform::fonts::display_face()
}
/// Glyph font (chevrons, close, etc.): Segoe Fluent Icons, or Segoe MDL2 Assets on Windows 10.
pub fn font_icons() -> &'static str {
    pecofence_platform::fonts::icon_face()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_retints_only_accent_tokens_and_keeps_alphas() {
        let base = Theme::dark();
        let t = base.with_accent([0x4C, 0xC2, 0xFF]);
        assert_eq!(t.accent_rgb8(), [0x4C, 0xC2, 0xFF]);
        assert_eq!(t.selection_fill.a, base.selection_fill.a);
        assert_eq!(t.selection_stroke.a, base.selection_stroke.a);
        assert_eq!(t.drop_highlight.a, base.drop_highlight.a);
        assert!((t.selection_fill.r - 0x4C as f32 / 255.0).abs() < 1e-6);
        assert_eq!(t.subtle_hover, base.subtle_hover);
        assert_eq!(t.text_primary, base.text_primary);
        // The documented default accent reproduces today's literals exactly.
        let d = Theme::dark().with_accent([0x60, 0xCD, 0xFF]);
        assert_eq!(d.selection_fill, Theme::dark().selection_fill);
    }

    #[test]
    fn lerp_and_with_alpha() {
        let a = ColorF::from_rgba8(0, 0, 0, 0);
        let b = ColorF::from_rgba8(255, 255, 255, 255);
        let m = lerp(a, b, 0.5);
        assert!((m.r - 0.5).abs() < 1e-6 && (m.a - 0.5).abs() < 1e-6);
        assert_eq!(lerp(a, b, -1.0), a);
        assert_eq!(lerp(a, b, 2.0), b);
        let h = with_alpha(ColorF::from_rgba8(1, 2, 3, 0x80), 0.5);
        assert!((h.a - 0x80 as f32 / 255.0 * 0.5).abs() < 1e-6);
    }
}
