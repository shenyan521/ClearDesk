//! Theme / accent / icon-variant / shadow / tray-glyph helpers and visual refresh.

use super::*;

/// The theme for `mode`, retinted with the user's accent when it could be read (WinUI
/// AccentFillColorDefault: AccentLight2 on dark, AccentDark1 on light).
pub(super) fn theme_for(
    mode: ThemeMode,
    accent: Option<&systheme::AccentPalette>,
) -> Theme {
    let mut theme = Theme::for_mode(mode);
    theme.text_halo = true;
    match accent {
        Some(p) => theme.with_accent(if mode == ThemeMode::Dark {
            p.light2
        } else {
            p.dark1
        }),
        None => theme,
    }
}

pub(super) fn pick_theme_mode(
    setting: ThemeSetting,
    force_light: bool,
    force_dark: bool,
) -> ThemeMode {
    if force_light {
        return ThemeMode::Light;
    }
    if force_dark {
        return ThemeMode::Dark;
    }
    match setting {
        ThemeSetting::Light => ThemeMode::Light,
        ThemeSetting::Dark => ThemeMode::Dark,
        ThemeSetting::FollowAppMode => {
            if systheme::apps_use_light_theme() {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            }
        }
        ThemeSetting::FollowWindowsMode => {
            if systheme::system_uses_light_theme() {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            }
        }
    }
}

pub(super) fn icon_variant_for(s: &pecofence_core::IconSettings) -> IconVariant {
    IconVariant {
        tint: s.tint_rgb,
        tint_strength: (s.tint_strength.clamp(0.0, 1.0) * 100.0).round() as u8,
        chameleon: s.chameleon,
        shortcut_arrows: s.shortcut_arrows,
    }
}

pub(super) fn fence_style_for(f: &pecofence_core::Fence) -> FenceStyle {
    let a = f.appearance.as_ref();
    let rgb = |c: [u8; 3]| pecofence_render::ColorF::from_rgba8(c[0], c[1], c[2], 0xFF);
    FenceStyle {
        tint: a.and_then(|a| a.tint_rgb).map(rgb),
        tint_title_only: a.is_some_and(|a| a.tint_title_only),
        title_color: a.and_then(|a| a.title_rgb).map(rgb),
        title_size: match a.and_then(|a| a.title_size).unwrap_or_default() {
            TitleSize::Small => 0,
            TitleSize::Normal => 1,
            TitleSize::Large => 2,
            TitleSize::ExtraLarge => 3,
        },
        // Global (标题对齐, 标签栏位置, the count and chevron): the window takes them from
        // `Behavior` at draw time.
        title_align: pecofence_core::TitleAlign::Left,
        tab_rail: 0.0,
        hide_count_and_chevron: false,
        native_frame: f.kind == pecofence_core::FenceKind::Virtual,
    }
}

pub(super) fn shadow_style_for(theme: &Theme) -> ShadowStyle {
    let mut shadow = match theme.mode {
        ThemeMode::Dark => ShadowStyle::DARK,
        ThemeMode::Light => ShadowStyle::LIGHT,
    };
    // GLASS-C: one restrained drop shadow, still rendered by the existing shadow window once
    // per size and DPI. It is light enough that touching fences keep a single seam.
    shadow.opacity = match theme.mode {
        ThemeMode::Dark => pecofence_render::glass_c::SHADOW_OPACITY_DARK,
        ThemeMode::Light => pecofence_render::glass_c::SHADOW_OPACITY_LIGHT,
    };
    shadow.sigma = pecofence_render::glass_c::SHADOW_SIGMA_DIP;
    shadow.offset_y = pecofence_render::glass_c::SHADOW_OFFSET_Y_DIP;
    shadow.radius = theme.corner_radius;
    shadow
}

pub(super) fn tray_icon_image(size: i32, _accent: [u8; 3], _dark: bool) -> Vec<u8> {
    // The product mark, variant E: white corner brackets and a 2×2 grid on an indigo rounded
    // plate. Same geometry as scripts/make-msix-assets.py (64-unit mark), so the tray, the
    // settings window, the exe and the Store tiles all show one icon. Premultiplied BGRA.
    const PLATE: [f32; 3] = [0x47 as f32, 0x68 as f32, 0xDE as f32];
    const SS: i32 = 4; // supersampling per axis
    let side = size as f32;
    let plate_r = side * 0.22;
    // Mark occupies 76% of the side (12% margin), like the taskbar-size tiles.
    let unit = side * 0.76 / 64.0;
    let origin = side * 0.12;
    let sample = |sx: f32, sy: f32| -> (f32, f32) {
        // (plate coverage, mark alpha) at one sample point.
        let dx = (sx - side / 2.0).abs() - (side / 2.0 - plate_r);
        let dy = (sy - side / 2.0).abs() - (side / 2.0 - plate_r);
        let d = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - plate_r;
        let plate = (0.5 - d).clamp(0.0, 1.0);
        // Mark coordinates in 64-unit space.
        let mx = (sx - origin) / unit;
        let my = (sy - origin) / unit;
        let mut mark = 0.0f32;
        let stroke_half = 3.0;
        // Straight legs of the four brackets as capsules (round caps).
        let legs: [((f32, f32), (f32, f32)); 8] = [
            ((27.0, 8.0), (14.0, 8.0)),
            ((8.0, 14.0), (8.0, 27.0)),
            ((37.0, 8.0), (50.0, 8.0)),
            ((56.0, 14.0), (56.0, 27.0)),
            ((8.0, 37.0), (8.0, 50.0)),
            ((14.0, 56.0), (27.0, 56.0)),
            ((56.0, 37.0), (56.0, 50.0)),
            ((50.0, 56.0), (37.0, 56.0)),
        ];
        for ((ax, ay), (bx, by)) in legs {
            let (vx, vy) = (bx - ax, by - ay);
            let t = (((mx - ax) * vx + (my - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            let (cx, cy) = (ax + vx * t, ay + vy * t);
            let dist = ((mx - cx).powi(2) + (my - cy).powi(2)).sqrt() - stroke_half;
            mark = mark.max((0.5 - dist * unit).clamp(0.0, 1.0));
        }
        // Quarter arcs of radius 6 around the bracket corners, limited to their quadrant.
        let arcs: [((f32, f32), bool, bool); 4] = [
            ((14.0, 14.0), true, true),
            ((50.0, 14.0), false, true),
            ((14.0, 50.0), true, false),
            ((50.0, 50.0), false, false),
        ];
        for ((cx, cy), left, top) in arcs {
            let in_quadrant =
                (if left { mx <= cx } else { mx >= cx }) && (if top { my <= cy } else { my >= cy });
            if in_quadrant {
                let dist =
                    (((mx - cx).powi(2) + (my - cy).powi(2)).sqrt() - 6.0).abs() - stroke_half;
                mark = mark.max((0.5 - dist * unit).clamp(0.0, 1.0));
            }
        }
        // 2×2 rounded squares (8 units, radius 2); the off-diagonal pair is lighter.
        let squares: [(f32, f32, f32); 4] = [
            (22.0, 22.0, 1.0),
            (35.0, 22.0, 0.65),
            (22.0, 35.0, 0.65),
            (35.0, 35.0, 1.0),
        ];
        for (qx, qy, alpha) in squares {
            let (ccx, ccy) = (qx + 4.0, qy + 4.0);
            let ex = (mx - ccx).abs() - 2.0;
            let ey = (my - ccy).abs() - 2.0;
            let dist =
                (ex.max(0.0).powi(2) + ey.max(0.0).powi(2)).sqrt() + ex.max(ey).min(0.0) - 2.0;
            mark = mark.max((0.5 - dist * unit).clamp(0.0, 1.0) * alpha);
        }
        (plate, mark)
    };
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    let inv = 1.0 / (SS * SS) as f32;
    for y in 0..size {
        for x in 0..size {
            let (mut plate, mut mark) = (0.0f32, 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = x as f32 + (sx as f32 + 0.5) / SS as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SS as f32;
                    let (p, m) = sample(px, py);
                    plate += p;
                    mark += m * p;
                }
            }
            plate *= inv;
            mark *= inv;
            if plate <= 0.0 {
                continue;
            }
            // Composite white mark over the plate, then premultiply by the plate coverage.
            let mix = |c: f32| {
                (c * (plate - mark) + 255.0 * mark)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            let i = ((y * size + x) * 4) as usize;
            bgra[i] = mix(PLATE[2]);
            bgra[i + 1] = mix(PLATE[1]);
            bgra[i + 2] = mix(PLATE[0]);
            bgra[i + 3] = (plate * 255.0).round() as u8;
        }
    }
    bgra
}

impl App {
    pub(super) fn on_system_settings_changed(&mut self) {
        self.refresh_language();
        pecofence_platform::rawinput::refresh_buttons_swapped();
        let anim_enabled = sysparams::refresh_client_area_animation();
        self.ctx.motion.set_enabled(anim_enabled);
        self.ctx
            .behavior
            .wheel_lines
            .set(sysparams::wheel_scroll_lines());
        self.apply_icon_title_font();
        // Any broadcast that reaches us after the work area moved (taskbar, DPI, resolution
        // races) must re-layout, or every later set_fence_bounds normalizes against a stale
        // work area and the saved geometry drifts by the taskbar height. Once the monitors
        // settled, like a display change.
        let fresh = work_areas();
        if fresh != self.state.work_areas {
            tracing::info!("work areas changed behind a settings broadcast; re-laying out");
            self.native_display_change.schedule(&self.native_display_wait, self.control.hwnd(), DISPLAY_SETTLE_MS);
            return;
        }
        if let Some(service) = &self.ownership {
            service.reassert_parking();
        }
        self.refresh_visuals(false);
    }

    /// Icon labels follow the desktop's icon-title font (`SPI_GETICONTITLELOGFONT` times the
    /// Accessibility text-size factor, both re-read on WM_SETTINGCHANGE): when it changed,
    /// every fence refits its labels and re-lays out its grid, then settles its auto height.
    pub(super) fn apply_icon_title_font(&mut self) {
        let Some(f) = sysparams::icon_title_font() else {
            return;
        };
        let changed = self
            .ctx
            .chrome
            .set_icon_title_font(
                &f.family,
                f.size_dip,
                pecofence_render::FontWeight(f.weight),
            )
            .unwrap_or(false);
        if !changed {
            return;
        }
        tracing::info!(family = %f.family, size = f.size_dip, "icon-title font changed");
        let ids: Vec<FenceId> = self.fences.keys().copied().collect();
        for id in ids {
            if let Some(w) = self.fences.get(&id) {
                w.on_icon_font_changed();
            }
            self.apply_auto_height(id);
        }
    }

    pub(super) fn refresh_visuals(&mut self, force: bool) {
        let mode = self.theme_override.unwrap_or_else(|| {
            pick_theme_mode(self.state.config.settings.theme, false, false)
        });
        let accent = systheme::accent_palette();
        let accent_changed = accent != self.accent;
        if mode == self.theme_mode && !accent_changed && !force {
            return;
        }
        let theme_changed = mode != self.theme_mode;
        let theme = theme_for(mode, accent.as_ref());
        if mode != self.theme_mode {
            tray::set_dark_menus(mode == ThemeMode::Dark);
        }
        self.theme_mode = mode;
        if theme_changed { self.publish_desktop_dock(); }
        self.accent = accent;
        *self.ctx.theme.borrow_mut() = theme;
        if theme_changed && let Some(panel) = &self.clipboard_panel {
            let settings = super::resources::clipboard_panel_settings(&self.state.config.settings.clipboard);
            if let Err(error) = panel.configure(settings, mode) {
                tracing::warn!(%error, "clipboard panel theme update failed");
            }
        }
        // Icon bitmaps are accent-independent: an accent-only change (Settings > Colours)
        // keeps them; a mode change or a forced refresh re-extracts them.
        if theme_changed || force {
            self.ctx.bitmaps.borrow_mut().clear_keyed();
        }
        let shadow = shadow_style_for(&theme);
        self.ctx.shadow_style.set(shadow);
        if let Some(h) = &self.settings {
            if theme_changed {
                h.set_theme(mode);
            }
            self.push_settings_state();
        }
        for w in self.fences.values().chain(self.resources.parked_fences.values()) {
            w.set_theme(theme, shadow);
        }
        self.refresh_widget_visuals();
        tracing::info!(?mode, accent = ?accent.map(|a| a.accent), "theme refreshed");
    }

    /// Global icon tint / chameleon / shortcut arrows changed: flush the caches and let icons
    /// reload processed.
    pub(super) fn apply_icon_variant(&mut self) {
        let variant = icon_variant_for(&self.state.config.settings.icons);
        if self.ctx.icons.borrow_mut().set_variant(variant) {
            self.ctx.bitmaps.borrow_mut().clear_keyed();
            for w in self.fences.values().chain(self.resources.parked_fences.values()) {
                w.drop_icons();
            }
        }
    }
}

#[cfg(test)]
mod tray_icon_tests {
    use super::tray_icon_image;

    /// Every pixel is premultiplied (colour ≤ alpha) and the corners stay transparent.
    #[test]
    fn tray_icon_is_premultiplied_with_rounded_corners() {
        for size in [16, 20, 24, 32, 48] {
            let px = tray_icon_image(size, [0, 0, 0], true);
            assert_eq!(px.len(), (size * size * 4) as usize);
            for c in px.chunks(4) {
                assert!(
                    c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3],
                    "not premultiplied"
                );
            }
            assert!(
                px[3] < 40,
                "corner pixel must be (nearly) transparent at {size}"
            );
            let centre = (((size / 2) * size + size / 2) * 4) as usize;
            assert_eq!(px[centre + 3], 255, "plate must be opaque at {size}");
        }
    }
}
