//! GLASS-C: the single, texture-free fence material.
//!
//! Historical configurations could ask for Mica, Acrylic or Liquid Glass. They now all map to
//! this one recipe: a translucent fill of the theme surface, one hairline rim and an optional
//! per-fence colour wash. Nothing here captures the desktop, decodes a wallpaper, builds a
//! displacement map or uploads a texture, so moving and animating a fence only repaints a
//! rounded rectangle.

use crate::Theme;
use windows_canvas::ColorF;

/// The body colour at `alpha` (0 = invisible, 1 = the theme's solid colour).
///
/// `alpha` is the effective background opacity: the global `backgroundTransparency` setting
/// and the per-fence override already decide it, so this function must not apply a second
/// material opacity of its own.
pub fn body_fill(theme: &Theme, alpha: f32) -> ColorF {
    ColorF {
        a: alpha.clamp(0.0, 1.0),
        ..theme.solid_fill
    }
}

/// Effective body alpha from the per-fence opacity and the plate reveal. This is the single
/// mapping used by the renderer; changing transparency in the settings only changes this value.
pub fn plate_alpha(opacity: f32, plate_alpha: f32) -> f32 {
    (opacity * plate_alpha).clamp(0.0, 1.0)
}

/// A very small drop shadow keeps a plate readable over a busy wallpaper without turning the
/// desktop into a stack of dark cards. It is rendered once per fence size and DPI by the
/// existing shadow window; it costs nothing per frame.
pub const SHADOW_OPACITY_DARK: f32 = 0.14;
pub const SHADOW_OPACITY_LIGHT: f32 = 0.07;
pub const SHADOW_SIGMA_DIP: f32 = 10.0;
pub const SHADOW_OFFSET_Y_DIP: f32 = 3.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ThemeMode;

    #[test]
    fn body_alpha_is_exactly_the_configured_background_opacity() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let theme = Theme::for_mode(mode);
            for alpha in [0.0, 0.2, 0.55, 1.0] {
                let fill = body_fill(&theme, alpha);
                assert!((fill.a - alpha).abs() < 1e-6);
                // The theme's colour is kept; only the material's alpha changes.
                assert_eq!(
                    (fill.r, fill.g, fill.b),
                    (theme.solid_fill.r, theme.solid_fill.g, theme.solid_fill.b)
                );
            }
            // Out-of-range input cannot make the plate more than solid.
            assert_eq!(body_fill(&theme, 4.0).a, 1.0);
            assert_eq!(body_fill(&theme, -1.0).a, 0.0);
        }
    }

    #[test]
    fn plate_alpha_maps_background_transparency_without_extra_material_fade() {
        // 100 % transparency (opacity 0) draws no body; 0 % (opacity 1) is the solid anchor.
        assert_eq!(plate_alpha(0.0, 1.0), 0.0);
        assert_eq!(plate_alpha(1.0, 1.0), 1.0);
        assert!((plate_alpha(0.55, 1.0) - 0.55).abs() < 1e-6);
        // A transparent title row still reduces the body proportionally.
        assert!((plate_alpha(0.8, 0.5) - 0.4).abs() < 1e-6);
        // Both inputs clamp, so no fade can exceed the configured opacity.
        assert_eq!(plate_alpha(2.0, 1.0), 1.0);
        assert_eq!(plate_alpha(-1.0, 1.0), 0.0);
    }
}
