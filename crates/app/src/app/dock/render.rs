use super::layout::*;
use super::panel::*;
use super::physics::*;
use super::*;
use pecofence_core::{dock::{DockMaterial, DockPosition}, i18n::text as tr};
use pecofence_platform::layered::LayeredImage;
use pecofence_render::jelly::TileJelly;
use pecofence_render::offscreen::{cjk_text_format, dpi_scale};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use windows_canvas::{
    AlphaMode, Bitmap, ColorF, DrawingSession, Ellipse, FontWeight, GradientStop, Matrix3x2,
    ParagraphAlignment, Rect as DrawRect, RoundedRect, TextAlignment, TextFormat, Vector2,
    WordWrapping,
};
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub(super) struct IconLoader {
    pub(super) worker: Option<(
        std::sync::mpsc::SyncSender<(PathBuf, u32)>,
        std::sync::mpsc::Receiver<((PathBuf, u32), Option<shell::ShellImage>)>,
    )>,
    pub(super) pending: HashSet<(PathBuf, u32)>,
    pub(super) icons: HashMap<(PathBuf, u32), Option<shell::ShellImage>>,
    pub(super) cached_order: VecDeque<(PathBuf, u32)>,
}

impl IconLoader {
    pub(super) const MAX_CACHED: usize = 512;

    pub(super) fn new() -> std::io::Result<Self> {
        Ok(Self {
            worker: None,
            pending: HashSet::new(),
            icons: HashMap::new(),
            cached_order: VecDeque::new(),
        })
    }

    pub(super) fn ensure_worker(
        &mut self,
    ) -> Option<&std::sync::mpsc::SyncSender<(PathBuf, u32)>> {
        if self.worker.is_none() {
            let (jobs, work) = std::sync::mpsc::sync_channel::<(PathBuf, u32)>(512);
            let (done, results) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("cleardesk-dock-icons".into())
                .spawn(move || {
                    let _com = pecofence_platform::com::OleGuard::init();
                    // Auto-exit after 5s idle so Dock keeps 0 background COM-STA threads resident.
                    while let Ok((path, size)) = work.recv_timeout(Duration::from_secs(5)) {
                        let icon = shell::shell_image(&path, size, true).ok();
                        if done.send(((path, size), icon)).is_err() {
                            break;
                        }
                    }
                })
                .ok()?;
            self.worker = Some((jobs, results));
        }
        self.worker.as_ref().map(|(jobs, _)| jobs)
    }

    pub(super) fn request(&mut self, path: &Path, size: u32) {
        let key = (path.to_owned(), size);
        if self.icons.contains_key(&key) || self.pending.contains(&key) {
            return;
        }
        for _ in 0..2 {
            let Some(jobs) = self.ensure_worker() else {
                return;
            };
            match jobs.try_send(key.clone()) {
                Ok(()) => {
                    self.pending.insert(key);
                    return;
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                    // Previous worker auto-exited on idle; drain any last results and respawn.
                    let _ = self.collect();
                    self.worker = None;
                }
                Err(std::sync::mpsc::TrySendError::Full(_)) => return,
            }
        }
    }

    pub(super) fn get(&mut self, path: &Path, size: u32) -> Option<&shell::ShellImage> {
        self.request(path, size);
        self.icons.get(&(path.to_owned(), size)).and_then(Option::as_ref)
    }

    pub(super) fn cache(&mut self, key: (PathBuf, u32), image: Option<shell::ShellImage>) -> bool {
        if self.icons.contains_key(&key) {
            return false;
        }
        if self.cached_order.len() >= Self::MAX_CACHED
            && let Some(oldest) = self.cached_order.pop_front()
        {
            self.icons.remove(&oldest);
        }
        self.cached_order.push_back(key.clone());
        self.icons.insert(key, image);
        true
    }

    pub(super) fn collect(&mut self) -> bool {
        let mut collected = Vec::new();
        if let Some((_, results)) = &self.worker {
            while let Ok(item) = results.try_recv() {
                collected.push(item);
            }
        }
        let mut changed = false;
        for (key, image) in collected {
            self.pending.remove(&key);
            changed |= self.cache(key, image);
        }
        changed
    }

    #[allow(dead_code)]
    pub(super) fn clear(&mut self) {
        self.icons.clear();
        self.cached_order.clear();
        self.pending.clear();
    }
}

pub(super) struct CachedBarIcon {
    pub(super) ptr: usize,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) main: Bitmap,
    pub(super) reflection: Option<Bitmap>,
}

pub(super) fn rgba(r: u8, g: u8, b: u8, a: u8) -> ColorF {
    ColorF::from_rgba8(r, g, b, a)
}

pub(super) fn colorref(color: ColorF) -> u32 {
    let byte = |channel: f32| (channel * 255.0).round() as u32;
    byte(color.r) | (byte(color.g) << 8) | (byte(color.b) << 16)
}

pub(super) fn round(
    s: &DrawingSession,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: ColorF,
) -> windows_core::Result<()> {
    let brush = s.create_solid_brush(color)?;
    s.fill_rounded_rect(
        &RoundedRect::uniform(DrawRect::from_xywh(x, y, w, h), r),
        &brush,
    );
    Ok(())
}

pub(super) fn format(
    dpi: u32,
    size: f32,
    bold: bool,
    align: TextAlignment,
) -> windows_core::Result<TextFormat> {
    cjk_text_format(
        size * dpi_scale(dpi),
        if bold {
            FontWeight(600)
        } else {
            FontWeight::NORMAL
        },
        align,
        ParagraphAlignment::Center,
        WordWrapping::NoWrap,
    )
}

pub(super) fn reflection_pixels(art: &shell::ShellImage) -> (u32, Vec<u8>) {
    let rows = art.height.min(12);
    let stride = art.width as usize * 4;
    let mut pixels = Vec::with_capacity(rows as usize * stride);
    for row in 0..rows {
        let at = (art.height - 1 - row) as usize * stride;
        let alpha = 0.26 * (1.0 - row as f32 / rows as f32);
        pixels.extend(
            art.bgra[at..at + stride]
                .iter()
                .map(|n| (*n as f32 * alpha) as u8),
        );
    }
    (rows, pixels)
}

pub(super) fn all_apps_icon(s: &DrawingSession, bounds: DrawRect) -> windows_core::Result<()> {
    let bw = bounds.width();
    let bh = bounds.height();
    let pitch_x = bw * 0.18;
    let pitch_y = bh * 0.18;
    let rx = bw * 0.054;
    let ry = bh * 0.054;
    let edge = (bw.min(bh) * 0.018).max(0.65);
    let center_x = bounds.left + bw * 0.5;
    let center_y = bounds.top + bh * 0.5;
    let outline = s.create_solid_brush(rgba(26, 31, 48, 204))?;
    let fill = s.create_solid_brush(rgba(247, 249, 255, 255))?;
    for row in -1..=1 {
        for column in -1..=1 {
            let x = center_x + column as f32 * pitch_x;
            let y = center_y + row as f32 * pitch_y;
            for ((dx, dy), brush) in [((rx + edge, ry + edge), &outline), ((rx, ry), &fill)] {
                s.fill_rounded_rect(
                    &RoundedRect::uniform(
                        DrawRect::from_xywh(x - dx, y - dy, dx * 2.0, dy * 2.0),
                        dx.min(dy),
                    ),
                    brush,
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn icon(
    s: &DrawingSession,
    r: DrawRect,
    art: Option<&shell::ShellImage>,
    folder: bool,
    reflect: bool,
    reflect_elevation: f32,
    dpi: u32,
    opacity: f32,
) -> windows_core::Result<()> {
    let op = opacity.clamp(0.0, 1.0);
    if let Some(art) = art {
        if let Ok(bitmap) =
            s.create_bitmap_with_alpha(&art.bgra, art.width, art.height, AlphaMode::Premultiplied)
        {
            s.draw_bitmap(&bitmap, &r, op);
            if reflect {
                let (rows, pixels) = reflection_pixels(art);
                if let Ok(refl) =
                    s.create_bitmap_with_alpha(&pixels, art.width, rows, AlphaMode::Premultiplied)
                {
                    let scale = dpi_scale(dpi);
                    let fade = (1.0 - reflect_elevation / (22.0 * scale)).clamp(0.32, 1.0) * op;
                    let floor_gap = 1.0 + reflect_elevation * 0.35;
                    s.draw_bitmap(
                        &refl,
                        &DrawRect::from_xywh(
                            r.left,
                            r.bottom + floor_gap,
                            r.width(),
                            10.0 * scale,
                        ),
                        fade,
                    );
                }
            }
            return Ok(());
        }
    }
    let a = (255.0 * op).round().clamp(0.0, 255.0) as u8;
    let (x, y, w, h) = (r.left, r.top, r.width(), r.height());
    if folder {
        round(
            s,
            x + w * 0.12,
            y + h * 0.20,
            w * 0.45,
            h * 0.25,
            3.0,
            rgba(196, 145, 59, a),
        )?;
        round(
            s,
            x + w * 0.08,
            y + h * 0.32,
            w * 0.84,
            h * 0.55,
            5.0,
            rgba(240, 184, 83, a),
        )?;
    } else {
        round(
            s,
            x + w * 0.16,
            y + h * 0.10,
            w * 0.68,
            h * 0.80,
            4.0,
            rgba(122, 161, 195, a),
        )?;
        round(
            s,
            x + w * 0.28,
            y + h * 0.30,
            w * 0.44,
            h * 0.08,
            1.0,
            rgba(233, 243, 253, a),
        )?;
        round(
            s,
            x + w * 0.28,
            y + h * 0.49,
            w * 0.33,
            h * 0.07,
            1.0,
            rgba(233, 243, 253, a),
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_cached_icon(
    s: &DrawingSession,
    cache: &mut HashMap<(PathBuf, u32), CachedBarIcon>,
    path: &Path,
    source_size: u32,
    r: DrawRect,
    art: Option<&shell::ShellImage>,
    folder: bool,
    reflect: bool,
    reflect_elevation: f32,
    dpi: u32,
    opacity: f32,
) -> windows_core::Result<()> {
    let op = opacity.clamp(0.0, 1.0);
    if let Some(art) = art {
        let ptr = art.bgra.as_ptr() as usize;
        let key = (path.to_owned(), source_size);
        let hit_valid = cache.get(&key).is_some_and(|c| {
            c.ptr == ptr
                && c.width == art.width
                && c.height == art.height
                && (!reflect || c.reflection.is_some())
        });
        if !hit_valid {
            if let Ok(main) = s.create_bitmap_with_alpha(
                &art.bgra,
                art.width,
                art.height,
                AlphaMode::Premultiplied,
            ) {
                let reflection = if reflect {
                    let (rows, pixels) = reflection_pixels(art);
                    s.create_bitmap_with_alpha(&pixels, art.width, rows, AlphaMode::Premultiplied)
                        .ok()
                } else {
                    None
                };
                if cache.len() >= 512 {
                    cache.clear();
                }
                cache.insert(
                    key.clone(),
                    CachedBarIcon {
                        ptr,
                        width: art.width,
                        height: art.height,
                        main,
                        reflection,
                    },
                );
            }
        }
        if let Some(entry) = cache.get(&key) {
            s.draw_bitmap(&entry.main, &r, op);
            if reflect
                && let Some(refl) = &entry.reflection
            {
                let scale = dpi_scale(dpi);
                let fade = (1.0 - reflect_elevation / (28.0 * scale)).clamp(0.18, 1.0) * op;
                let floor_gap = 1.0 + reflect_elevation * 0.42;
                s.draw_bitmap(
                    refl,
                    &DrawRect::from_xywh(r.left, r.bottom + floor_gap, r.width(), 10.0 * scale),
                    fade,
                );
            }
            return Ok(());
        }
    }
    icon(s, r, None, folder, false, 0.0, dpi, op)
}

impl View {
    pub(super) fn dark_surface(&self) -> bool {
        match self.settings.material {
            DockMaterial::Light => false,
            DockMaterial::Dark => true,
            _ => self.dark,
        }
    }

    pub(super) fn palette(&self) -> (ColorF, ColorF, ColorF) {
        let dark = self.dark_surface();
        let alpha = match self.settings.material {
            DockMaterial::Acrylic => 223,
            _ => 255,
        };
        if dark {
            (
                rgba(22, 23, 27, alpha),
                rgba(255, 255, 255, 34),
                rgba(242, 243, 245, 255),
            )
        } else {
            (
                rgba(250, 250, 252, alpha),
                rgba(0, 0, 0, 28),
                rgba(22, 23, 26, 255),
            )
        }
    }

    pub(super) fn search_colors(&self) -> (ColorF, ColorF) {
        let fill = if self.dark_surface() {
            rgba(34, 36, 42, 255)
        } else {
            rgba(244, 245, 247, 255)
        };
        (self.palette().2, fill)
    }

    pub(super) fn search_input_bounds(&self, panel_width: i32) -> (i32, i32, i32, i32) {
        let x = self.d(24);
        (x, self.d(54), (panel_width - 2 * x).max(1), self.d(19))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn render_bar(&mut self) -> windows_core::Result<Vec<u8>> {
        let mut pixels = Vec::new();
        self.render_bar_into(&mut pixels)?;
        Ok(pixels)
    }

    pub(super) fn render_bar_in_place(&mut self) -> windows_core::Result<()> {
        let mut pixels = std::mem::take(&mut self.bar_pixels);
        let res = self.render_bar_into(&mut pixels);
        if res.is_err() {
            pixels.clear();
        }
        self.bar_pixels = pixels;
        res
    }

    fn render_bar_into(&mut self, out: &mut Vec<u8>) -> windows_core::Result<()> {
        let r = self.bar_rect;
        let oh = self.bar_overhang();
        let bar_w = (r.right - r.left).max(1) as f32;
        let bar_h = (r.bottom - r.top).max(1) as f32;
        let w = (r.right - r.left + oh.left + oh.right).max(1) as u32;
        let h = (r.bottom - r.top + oh.top + oh.bottom).max(1) as u32;
        if self.bar_target.prepare(w, h)?.1 {
            self.bar_bitmaps.clear();
        }
        let colors = self.palette();
        let v = vertical(self.settings.position);
        let px = self.d(self.settings.icon_size as i32).min(self.step) as f32;
        let source_size = self.icon_source_size();
        let dpi = self.dpi;
        let dpi_scale = dpi_scale(dpi);
        let step = self.step as f32;
        let pad = self.pad as f32;
        let ox = oh.left as f32;
        let oy = oh.top as f32;
        let reflect = !v && self.settings.reflection;
        let dock_edge = self.settings.position;
        let jelly_engaged = self.jelly.engaged;
        let bar_squash = if jelly_engaged {
            self.jelly.bar_squash.pos
        } else {
            0.0
        };
        let bar_scroll = if jelly_engaged {
            self.jelly.bar_scroll.pos
        } else {
            0.0
        };
        let pressed_slot = if jelly_engaged {
            self.jelly.pressed
        } else {
            None
        };
        let expand = if jelly_engaged { self.jelly.bar_expand.pos } else { 0.0 };
        let shape = jelly_pill_rect(
            ox, oy, bar_w, bar_h, w as f32, h as f32, self.d(13) as f32,
            dock_edge, bar_squash, expand, dpi_scale,
        );
        let first = self.first;
        let visible = self.visible;
        let slot_jellies: Vec<TileJelly> = if jelly_engaged {
            (0..visible)
                .map(|o| self.jelly.slots.get(o).copied().unwrap_or_default())
                .collect()
        } else {
            Vec::new()
        };
        let slots: Vec<_> = (first..first + visible)
            .map(|index| (self.slot(index), self.slot_icon_start(index - first)))
            .collect();
        // Draw lowest slots first and highest jumped/hovered slot last so magnified icons always layer cleanly on top.
        let mut draw_order: Vec<usize> = (0..slots.len()).collect();
        if jelly_engaged {
            draw_order.sort_by(|&a, &b| {
                let za = slot_jellies[a].scale.pos + slot_jellies[a].hop * 0.05;
                let zb = slot_jellies[b].scale.pos + slot_jellies[b].hop * 0.05;
                za.total_cmp(&zb)
            });
        }
        let open_panel = self.panel.clone();
        let (common, groups, icons, bitmaps) = (
            &self.common,
            &self.groups,
            &mut self.icons,
            &mut self.bar_bitmaps,
        );
        self.bar_target.draw_pixels_into(w, h, None, false, out, |s| {
            s.clear(rgba(0, 0, 0, 0));
            // Alpha 1 keeps the clear gaps clickable in a Win32 layered window.
            s.fill_rounded_rect(&shape, &s.create_solid_brush(rgba(0, 0, 0, 1))?);

            let dot_brush = s.create_solid_brush(ColorF::new(
                colors.2.r,
                colors.2.g,
                colors.2.b,
                0.82,
            ))?;
            let spacer_brush = s.create_solid_brush(colors.1)?;

            for &offset in &draw_order {
                let (slot, start) = slots[offset];
                let at = start as f32;
                let (x, y) = if v { (ox + pad, oy + at) } else { (ox + at, oy + pad) };
                let sj = if jelly_engaged {
                    slot_jellies[offset]
                } else {
                    TileJelly::default()
                };
                let (bounds, elevation, slot_shift) = if jelly_engaged {
                    let (b, elev) = jelly_icon_rect(
                        x,
                        y,
                        step,
                        px,
                        w as f32,
                        h as f32,
                        dock_edge,
                        dpi_scale,
                        &sj,
                        bar_scroll,
                        bar_squash,
                        pressed_slot == Some(offset),
                    );
                    (b, elev, (sj.nudge_x.pos + bar_scroll) * dpi_scale)
                } else {
                    (bar_icon_bounds(x, y, step, px), 0.0, 0.0)
                };
                let bw = bounds.width();
                let bh = bounds.height();
                let icon_cx = bounds.left + bw * 0.5;
                let icon_cy = bounds.top + bh * 0.5;

                let tilt_deg = if jelly_engaged {
                    sj.tilt.pos.clamp(-14.0, 14.0)
                } else {
                    0.0
                };
                let mut draw_slot_body = |s: &DrawingSession| -> windows_core::Result<()> {
                    match slot {
                        Some(Slot::App(i)) => {
                            let path = &common[i].path;
                            let art = icons.get(path, source_size);
                            draw_cached_icon(
                                s,
                                bitmaps,
                                path,
                                source_size,
                                bounds,
                                art,
                                false,
                                reflect,
                                elevation,
                                dpi,
                                1.0,
                            )?;
                        }
                        Some(Slot::Group(i)) => {
                            let preview_scale = 0.35 * 0.88;
                            if groups[i].members.is_empty() {
                                round(
                                    s,
                                    bounds.left + bw * 0.36,
                                    bounds.top + bh * 0.47,
                                    bw * 0.28,
                                    bh * 0.06,
                                    bw.min(bh) * 0.03,
                                    colors.2,
                                )?;
                            }
                            let art_w = bw * preview_scale;
                            let art_h = bh * preview_scale;
                            let inset_x = bw * 0.149;
                            let inset_y = bh * 0.149;
                            let pitch_x = bw * 0.394;
                            let pitch_y = bh * 0.394;
                            for (j, m) in groups[i].members.iter().take(4).enumerate() {
                                let gx = bounds.left + inset_x + (j % 2) as f32 * pitch_x;
                                let gy = bounds.top + inset_y + (j / 2) as f32 * pitch_y;
                                let art = icons.get(&m.path, source_size);
                                draw_cached_icon(
                                    s,
                                    bitmaps,
                                    &m.path,
                                    source_size,
                                    DrawRect::from_xywh(gx, gy, art_w, art_h),
                                    art,
                                    m.folder,
                                    false,
                                    0.0,
                                    dpi,
                                    1.0,
                                )?;
                            }
                        }
                        Some(Slot::All) => all_apps_icon(s, bounds)?,
                        None => {
                            let sx = x + step / 2.0 - 2.0 + if v { 0.0 } else { slot_shift };
                            let sy = y + step / 2.0 - 2.0 + if v { slot_shift } else { 0.0 };
                            s.fill_rounded_rect(
                                &RoundedRect::uniform(DrawRect::from_xywh(sx, sy, 4.0, 4.0), 2.0),
                                &spacer_brush,
                            );
                        }
                    }
                    Ok(())
                };

                if tilt_deg.abs() > 0.12 && slot.is_some() {
                    let mut draw_res = Ok(());
                    s.with_transform(
                        &Matrix3x2::rotation_around(tilt_deg, Vector2::new(icon_cx, icon_cy)),
                        || {
                            draw_res = draw_slot_body(s);
                        },
                    );
                    draw_res?;
                } else {
                    draw_slot_body(s)?;
                }

                let slot_active = match slot {
                    Some(Slot::Group(gi)) => open_panel == Some(Panel::Group(groups[gi].id)),
                    Some(Slot::All) => open_panel == Some(Panel::All),
                    _ => false,
                };
                if slot_active {
                    if v {
                        s.fill_rounded_rect(
                            &RoundedRect::uniform(
                                DrawRect::from_xywh(
                                    x + 2.0,
                                    y + slot_shift + step * 0.32,
                                    3.0,
                                    step * 0.36,
                                ),
                                1.5,
                            ),
                            &dot_brush,
                        );
                    } else {
                        s.fill_rounded_rect(
                            &RoundedRect::uniform(
                                DrawRect::from_xywh(
                                    x + slot_shift + step * 0.32,
                                    y + step + (pad * 0.45).max(1.0) - 3.0,
                                    step * 0.36,
                                    3.0,
                                ),
                                1.5,
                            ),
                            &dot_brush,
                        );
                    }
                }
            }
            Ok(())
        })
    }

    pub(super) fn present_bar_at(&mut self, now: Instant) -> windows_core::Result<()> {
        if self.bar_pixels.is_empty()
            || (!self.bar_want_show
                && !desktop::is_visible(self.bar)
                && self.bar_alpha.is_done(now)
                && !self.jelly.reveal_spring_active)
        {
            return Ok(());
        }
        let r = self.bar_rect;
        let oh = self.bar_overhang();
        let cw = (r.right - r.left + oh.left + oh.right).max(1);
        let ch = (r.bottom - r.top + oh.top + oh.bottom).max(1);
        if self.bar_pixels.len() != (cw * ch * 4) as usize {
            return Ok(());
        }
        let alpha = self.bar_alpha.value_at(now);
        let dpi_scale = self.dpi as f32 / 96.0;
        let thick = if vertical(self.settings.position) {
            r.right - r.left
        } else {
            r.bottom - r.top
        };
        let reveal_frac = self.current_reveal_slide(now).clamp(-0.24, 1.05);
        let reveal_px = reveal_frac * (thick + self.d(8)) as f32;
        let recoil_px = if self.jelly.engaged {
            (self.jelly.bar_recoil.pos * dpi_scale).clamp(-12.0 * dpi_scale, 9.0 * dpi_scale)
        } else {
            0.0
        };
        let cross_slide = (reveal_px + recoil_px).round() as i32;
        let along_nudge = if self.jelly.engaged {
            (self.jelly.bar_scroll.pos * 0.16 * dpi_scale).round() as i32
        } else {
            0
        };
        let (dx, dy) = match self.settings.position {
            DockPosition::Bottom => (along_nudge, cross_slide),
            DockPosition::Top => (along_nudge, -cross_slide),
            DockPosition::Left => (-cross_slide, along_nudge),
            DockPosition::Right => (cross_slide, along_nudge),
        };
        let reuse = self
            .bar_surface
            .as_ref()
            .is_some_and(|img| img.size() == (cw, ch));
        if !reuse {
            self.bar_surface = Some(LayeredImage::new(cw, ch, &self.bar_pixels)?);
        } else if let Some(surface) = &mut self.bar_surface {
            surface.update_pixels(&self.bar_pixels)?;
        }
        self.bar_surface.as_ref().unwrap().present(
            self.bar,
            r.left - oh.left + dx,
            r.top - oh.top + dy,
            alpha.round().clamp(0.0, 255.0) as u8,
        )
    }

    pub(super) fn paint_bar(&mut self) -> windows_core::Result<()> {
        self.render_bar_in_place()?;
        self.present_bar_at(Instant::now())
    }

    pub(super) fn render_panel(
        &mut self,
        w: i32,
        h: i32,
        draw_search_chrome: bool,
    ) -> windows_core::Result<Vec<u8>> {
        let uw = w.max(1) as u32;
        let uh = h.max(1) as u32;
        if self.panel_target.prepare(uw, uh)?.1 {
            self.panel_bitmaps.clear();
        }
        let dpi = self.dpi;
        if self.panel_fonts.as_ref().is_none_or(|(d, _, _, _)| *d != dpi) {
            self.panel_fonts = Some((
                dpi,
                format(dpi, 16.0, true, TextAlignment::Leading)?,
                format(dpi, 12.0, false, TextAlignment::Center)?,
                format(dpi, 14.0, false, TextAlignment::Leading)?,
            ));
        }
        let dark = self.dark_surface();
        let (_, line, text) = self.palette();
        let background = if dark {
            rgba(24, 25, 30, 255)
        } else {
            rgba(255, 255, 255, 255)
        };
        let (_, search_fill) = self.search_colors();
        let muted_text = if dark {
            rgba(139, 144, 154, 255)
        } else {
            rgba(110, 115, 125, 255)
        };
        let source_size = self.icon_source_size();
        let scale = dpi_scale(dpi);
        let (edit_x, edit_y, edit_w, edit_h) = self.search_input_bounds(w);
        let title = self.title();
        let query = self.query.clone();
        let back = !self.directories.is_empty();
        let top = self.grid_top() as f32;
        let left = self.d(12) as f32;
        let cell = self.d(86) as f32;
        let label_pad = self.d(7) as f32;
        let label_width = cell - 2.0 * label_pad;
        let row_height = self.d(74) as f32;
        let cols = self.cols;
        let first = self.row * cols;
        let all = self.panel == Some(Panel::All);
        let dock_edge = self.settings.position;
        let engaged = self.panel_motion.engaged;
        let slide_x = if engaged {
            self.panel_motion.slide_x.pos * scale
        } else {
            0.0
        };
        let scroll_y = if engaged {
            self.panel_motion.scroll_y.pos * scale
        } else {
            0.0
        };
        let sheen_active = engaged && self.panel_motion.sheen_active;
        let sheen_t = self.panel_motion.sheen.clamp(0.0, 1.0);
        let header_back_t = self.panel_motion.header_back.pos.clamp(0.0, 1.0);
        let header_close_t = self.panel_motion.header_close.pos.clamp(0.0, 1.0);
        let header_back_pressed = self.panel_header_pressed == HeaderButton::Back;
        let header_close_pressed = self.panel_header_pressed == HeaderButton::Close;
        let ripples = self.panel_motion.ripples;
        let pressed_item = self.panel_pressed;
        let items: Vec<_> = self
            .filtered
            .iter()
            .skip(first)
            .take(self.rows * cols)
            .filter_map(|&i| self.members().get(i).cloned())
            .collect();
        let tile_states: Vec<TileJelly> = (0..items.len())
            .map(|i| {
                if engaged {
                    self.panel_motion
                        .tiles
                        .get(i)
                        .copied()
                        .unwrap_or_default()
                } else {
                    TileJelly::default()
                }
            })
            .collect();
        let mut draw_order: Vec<usize> = (0..items.len()).collect();
        if engaged {
            draw_order.sort_by(|&a, &b| {
                let za = tile_states[a].scale.pos + tile_states[a].hop * 0.08;
                let zb = tile_states[b].scale.pos + tile_states[b].hop * 0.08;
                za.total_cmp(&zb)
            });
        }
        let feedback = self.feedback.clone();
        let search_padding = self.d(16);
        let search_top = self.d(48);
        let search_h = self.d(31);
        let search_radius = self.d(6) as f32;
        let (_, big, small, search_fmt_ref) = self.panel_fonts.as_ref().unwrap();
        let label_w_key = label_width.round() as i32;
        if self.panel_label_cache.len() > 1024 {
            self.panel_label_cache.clear();
        }
        let fitted_labels: Vec<String> = items
            .iter()
            .map(|m| {
                let key = (m.title.clone(), dpi, label_w_key);
                if let Some(cached) = self.panel_label_cache.get(&key) {
                    cached.clone()
                } else {
                    let fitted = pecofence_render::text::fit_width(&m.title, small, label_width);
                    self.panel_label_cache.insert(key, fitted.clone());
                    fitted
                }
            })
            .collect();
        let (icons, bitmaps) = (&mut self.icons, &mut self.panel_bitmaps);

        self.panel_target.draw_pixels(uw, uh, None, false, |s| {
            let ink = s.create_solid_brush(text)?;
            s.clear(background);

            // 1. Grid content layer (frameless floating icons with elastic pop, 3D shadow & ripples).
            if items.is_empty() {
                s.draw_text(
                    tr(if all {
                        "没有匹配的应用"
                    } else {
                        "此分组为空"
                    }),
                    small,
                    &DrawRect::from_xywh(0.0, top, w as f32, 50.0 * scale),
                    &ink,
                );
            } else {
                // Expanding click/launch neutral glass ripple rings.
                if engaged {
                    for rip in ripples {
                        if !rip.active {
                            continue;
                        }
                        let u = rip.progress.clamp(0.0, 1.0);
                        let ease = 1.0 - (1.0 - u) * (1.0 - u);
                        let alpha = ((1.0 - u).powf(1.45) * if dark { 140.0 } else { 72.0 })
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        if alpha == 0 {
                            continue;
                        }
                        let c = Vector2::new(
                            rip.cx * scale + slide_x,
                            rip.cy * scale + scroll_y,
                        );
                        let (rr, rg, rb) = if dark { (255, 255, 255) } else { (40, 46, 58) };
                        let r1 = (12.0 + ease * 40.0) * scale;
                        let ring1 = s.create_solid_brush(rgba(rr, rg, rb, alpha))?;
                        s.draw_ellipse(
                            &Ellipse::new(c, r1, r1 * 0.88),
                            &ring1,
                            ((2.0 - u * 1.2) * scale).max(0.8),
                        );
                    }
                }

                // Z-sorted tiles so hopping / magnified icons always layer cleanly on top.
                for &i in &draw_order {
                    let m = &items[i];
                    let tj = tile_states[i];
                    let ent = if engaged {
                        tj.entrance.pos.clamp(0.0, 1.24)
                    } else {
                        1.0
                    };
                    let ent_offset_px = (1.0 - ent) * 14.0 * scale;
                    let (ent_dx, ent_dy) = match dock_edge {
                        DockPosition::Bottom => (0.0, ent_offset_px),
                        DockPosition::Top => (0.0, -ent_offset_px),
                        DockPosition::Left => (-ent_offset_px, 0.0),
                        DockPosition::Right => (ent_offset_px, 0.0),
                    };
                    let x = left
                        + (i % cols) as f32 * cell
                        + slide_x
                        + ent_dx
                        + if engaged { tj.nudge_x.pos * scale } else { 0.0 };
                    let y = top
                        + (i / cols) as f32 * row_height
                        + scroll_y
                        + ent_dy
                        + if engaged { tj.nudge_y.pos * scale } else { 0.0 };

                    let base_px = (38.0 * scale).round();
                    let is_pressed = pressed_item == Some(i + first);
                    let ent_scale = if engaged {
                        (0.64 + 0.36 * ent).clamp(0.60, 1.12)
                    } else {
                        1.0
                    };
                    let pop_scale = if engaged {
                        (1.0 + tj.scale.pos * 0.30).clamp(0.76, 1.40)
                    } else {
                        1.0
                    };
                    let sq = if engaged {
                        tj.squash.pos.clamp(-0.26, 0.26)
                    } else {
                        0.0
                    };
                    let (iw, ih, lift) = if engaged {
                        let base = base_px * ent_scale * pop_scale;
                        let cy_ratio = (1.0 + sq).clamp(0.74, 1.26);
                        let cx_ratio = (1.0 / cy_ratio).clamp(0.78, 1.32);
                        let hover_lift = tj.scale.pos.max(0.0) * 6.2 * scale;
                        let hop_lift = tj.hop.max(0.0) * scale;
                        let press_dip = if is_pressed { 3.2 * scale } else { 0.0 };
                        (base * cx_ratio, base * cy_ratio, hover_lift + hop_lift - press_dip)
                    } else if is_pressed {
                        (base_px * 1.12, base_px * 0.86, -1.8 * scale)
                    } else {
                        (base_px, base_px, 0.0)
                    };
                    let icon_rect = DrawRect::from_xywh(
                        x + (cell - iw) * 0.5,
                        y + 6.0 * scale + (base_px - ih) * 0.5 - lift,
                        iw,
                        ih,
                    );
                    let icon_cx = icon_rect.left + iw * 0.5;
                    let icon_cy = icon_rect.top + ih * 0.5;
                    let tile_opacity = if engaged {
                        (0.65 + 0.35 * ent.clamp(0.0, 1.0)).clamp(0.65, 1.0)
                    } else {
                        1.0
                    };

                    // Dynamic 3D floating contact shadow beneath levitating icon.
                    if engaged {
                        let elev = lift.max(0.0);
                        if elev > 1.2 * scale {
                            let lift_t = (elev / (16.0 * scale)).clamp(0.0, 1.0);
                            let sh_a =
                                ((0.28 - lift_t * 0.09) * lift_t.sqrt() * 255.0 * tile_opacity)
                                    .round()
                                    .clamp(0.0, 255.0) as u8;
                            if sh_a > 2 {
                                let sh_c = Vector2::new(icon_cx, y + 6.0 * scale + base_px + 1.4 * scale);
                                let sh_rx = base_px * (0.38 + lift_t * 0.16);
                                let sh_ry = (3.4 + lift_t * 1.8) * scale;
                                let sh_grad = s.create_radial_gradient(
                                    sh_c,
                                    sh_rx,
                                    sh_ry,
                                    &[
                                        GradientStop::new(0.0, rgba(0, 0, 0, sh_a)),
                                        GradientStop::new(1.0, rgba(0, 0, 0, 0)),
                                    ],
                                )?;
                                s.fill_ellipse(&Ellipse::new(sh_c, sh_rx, sh_ry), &sh_grad);
                            }
                        }
                    }

                    let ent_tilt = if engaged {
                        (1.0 - ent.clamp(0.0, 1.0)) * 7.0 * tj.entrance_tilt_sign
                    } else {
                        0.0
                    };
                    let tilt_deg = if engaged {
                        (tj.tilt.pos + ent_tilt).clamp(-12.0, 12.0)
                    } else {
                        0.0
                    };
                    let art = icons.get(&m.path, source_size);
                    if tilt_deg.abs() > 0.12 {
                        let mut res = Ok(());
                        s.with_transform(
                            &Matrix3x2::rotation_around(tilt_deg, Vector2::new(icon_cx, icon_cy)),
                            || {
                                res = draw_cached_icon(
                                    s,
                                    bitmaps,
                                    &m.path,
                                    source_size,
                                    icon_rect,
                                    art,
                                    m.folder,
                                    false,
                                    0.0,
                                    dpi,
                                    tile_opacity,
                                );
                            },
                        );
                        res?;
                    } else {
                        draw_cached_icon(
                            s,
                            bitmaps,
                            &m.path,
                            source_size,
                            icon_rect,
                            art,
                            m.folder,
                            false,
                            0.0,
                            dpi,
                            tile_opacity,
                        )?;
                    }

                    let label = &fitted_labels[i];
                    let label_brush = if tile_opacity < 0.99 {
                        s.create_solid_brush(ColorF::new(
                            text.r,
                            text.g,
                            text.b,
                            text.a * tile_opacity,
                        ))?
                    } else {
                        s.create_solid_brush(text)?
                    };
                    s.draw_text_clipped(
                        &label,
                        small,
                        &DrawRect::from_xywh(
                            x + label_pad,
                            y + 49.0 * scale,
                            label_width,
                            18.0 * scale,
                        ),
                        &label_brush,
                    );
                }
            }

            // 2. Opaque header band (clips scrolled tiles cleanly beneath header while leaving
            // breathing room for row-0 tiles to hop above grid_top).
            let header_cover_h = if all { 81.0 * scale } else { 46.0 * scale };
            s.fill_rect(
                &DrawRect::from_xywh(0.0, 0.0, w as f32, header_cover_h),
                &s.create_solid_brush(background)?,
            );

            // 3. Pure white diagonal Liquid-Glass light sheen sweeping across panel on open.
            if sheen_active {
                let fade = (1.0 - (sheen_t * 2.0 - 1.0).powi(2)).max(0.0);
                let peak = ((if dark { 38.0 } else { 78.0 }) * fade).round() as u8;
                let mid = peak / 2;
                if peak > 2 {
                    let diag = (w as f32 + h as f32) * 0.55;
                    let center_x = -0.35 * w as f32 + sheen_t * (w as f32 * 1.7);
                    let center_y = -0.25 * h as f32 + sheen_t * (h as f32 * 1.5);
                    let sheen_grad = s.create_linear_gradient(
                        Vector2::new(center_x - diag * 0.28, center_y - diag * 0.28),
                        Vector2::new(center_x + diag * 0.28, center_y + diag * 0.28),
                        &[
                            GradientStop::new(0.0, rgba(255, 255, 255, 0)),
                            GradientStop::new(0.35, rgba(255, 255, 255, mid)),
                            GradientStop::new(0.50, rgba(255, 255, 255, peak)),
                            GradientStop::new(0.65, rgba(255, 255, 255, mid)),
                            GradientStop::new(1.0, rgba(255, 255, 255, 0)),
                        ],
                    )?;
                    let sheen_shape = RoundedRect::uniform(
                        DrawRect::from_xywh(1.0, 1.0, (w as f32 - 2.0).max(1.0), (h as f32 - 2.0).max(1.0)),
                        8.0 * scale,
                    );
                    s.fill_rounded_rect(&sheen_shape, &sheen_grad);
                }
            }

            // 4. Header divider, animated Back / Close buttons, title, and search chrome.
            round(
                s,
                14.0 * scale,
                45.0 * scale,
                (w as f32 - 28.0 * scale).max(1.0),
                scale.max(1.0),
                0.0,
                line,
            )?;
            if back {
                if header_back_t > 0.02 || header_back_pressed {
                    let strength = if header_back_pressed { 1.0 } else { header_back_t };
                    let bg_a = ((if dark { 32.0 } else { 18.0 }) * strength).round() as u8;
                    let (br, bg, bb) = if dark { (255, 255, 255) } else { (0, 0, 0) };
                    round(
                        s,
                        10.0 * scale,
                        10.0 * scale,
                        28.0 * scale,
                        28.0 * scale,
                        7.0 * scale,
                        rgba(br, bg, bb, bg_a.max(1)),
                    )?;
                }
                let nudge = -1.8 * scale * header_back_t;
                s.draw_text(
                    "‹",
                    big,
                    &DrawRect::from_xywh(
                        15.0 * scale + nudge,
                        5.0 * scale,
                        22.0 * scale,
                        38.0 * scale,
                    ),
                    &ink,
                );
            }
            let title_x = if back { 42.0 } else { 16.0 };
            s.draw_text(
                &title,
                big,
                &DrawRect::from_xywh(
                    title_x * scale,
                    5.0 * scale,
                    (w as f32 - (title_x + 49.0) * scale).max(1.0),
                    38.0 * scale,
                ),
                &ink,
            );
            if header_close_t > 0.02 || header_close_pressed {
                let strength = if header_close_pressed { 1.0 } else { header_close_t };
                let bg_a = ((if header_close_pressed { 185.0 } else { 145.0 }) * strength)
                    .round() as u8;
                round(
                    s,
                    w as f32 - 36.0 * scale,
                    10.0 * scale,
                    28.0 * scale,
                    28.0 * scale,
                    7.0 * scale,
                    rgba(220, 62, 68, bg_a.max(1)),
                )?;
            }
            let close_brush = if header_close_t > 0.45 || header_close_pressed {
                s.create_solid_brush(rgba(255, 255, 255, 255))?
            } else {
                s.create_solid_brush(text)?
            };
            s.draw_text(
                "×",
                big,
                &DrawRect::from_xywh(
                    w as f32 - 34.0 * scale,
                    5.0 * scale,
                    28.0 * scale,
                    38.0 * scale,
                ),
                &close_brush,
            );
            if all {
                let srect = RoundedRect::uniform(
                    DrawRect::from_xywh(
                        search_padding as f32,
                        search_top as f32,
                        (w - 2 * search_padding).max(1) as f32,
                        search_h as f32,
                    ),
                    search_radius,
                );
                s.fill_rounded_rect(&srect, &s.create_solid_brush(search_fill)?);
                s.draw_rounded_rect(&srect, &s.create_solid_brush(line)?, scale.max(1.0));
                if draw_search_chrome {
                    let (label, brush_color) = if query.is_empty() {
                        (tr("搜索"), muted_text)
                    } else {
                        (query.as_str(), text)
                    };
                    s.draw_text(
                        label,
                        search_fmt_ref,
                        &DrawRect::from_xywh(
                            edit_x as f32,
                            edit_y as f32,
                            edit_w as f32,
                            edit_h as f32,
                        ),
                        &s.create_solid_brush(brush_color)?,
                    );
                }
            }
            if let Some(feedback) = &feedback {
                round(
                    s,
                    0.0,
                    h as f32 - 25.0 * scale,
                    w as f32,
                    25.0 * scale,
                    0.0,
                    background,
                )?;
                s.draw_text(
                    feedback,
                    small,
                    &DrawRect::from_xywh(0.0, h as f32 - 25.0 * scale, w as f32, 25.0 * scale),
                    &ink,
                );
            }

            // 5. Crisp neutral glass outer border.
            let frame = RoundedRect::uniform(
                DrawRect::from_xywh(0.5, 0.5, (w as f32 - 1.0).max(1.0), (h as f32 - 1.0).max(1.0)),
                8.0 * scale,
            );
            s.draw_rounded_rect(&frame, &s.create_solid_brush(line)?, scale.max(1.0));
            Ok(())
        })
    }

    pub(super) fn paint_panel(&mut self) {
        unsafe fn blit_bgra(
            dc: HDC,
            dst_w: i32,
            dst_h: i32,
            src_w: i32,
            src_h: i32,
            pixels: &[u8],
            stretch: bool,
        ) {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: 40,
                    biWidth: src_w,
                    biHeight: -src_h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            unsafe {
                if stretch {
                    let prev_mode = SetStretchBltMode(dc, COLORONCOLOR as i32);
                    StretchDIBits(
                        dc,
                        0,
                        0,
                        dst_w,
                        dst_h,
                        0,
                        0,
                        src_w,
                        src_h,
                        pixels.as_ptr().cast(),
                        &info,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                    SetStretchBltMode(dc, prev_mode);
                } else {
                    SetDIBitsToDevice(
                        dc,
                        0,
                        0,
                        src_w as u32,
                        src_h as u32,
                        0,
                        0,
                        0,
                        src_h as u32,
                        pixels.as_ptr().cast(),
                        &info,
                        DIB_RGB_COLORS,
                    );
                }
            }
        }
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(self.popup.0, &mut ps);
            let mut r = windows_sys::Win32::Foundation::RECT::default();
            GetClientRect(self.popup.0, &mut r);
            if r.right > 0 && r.bottom > 0 {
                if let Some((sw, sh, pixels)) = &self.panel_snapshot {
                    blit_bgra(dc, r.right, r.bottom, *sw, *sh, pixels, true);
                } else if self.panel.is_some()
                    && let Ok(pixels) = self.render_panel(r.right, r.bottom, false)
                {
                    blit_bgra(dc, r.right, r.bottom, r.right, r.bottom, &pixels, false);
                }
            }
            EndPaint(self.popup.0, &ps);
        }
    }
}
