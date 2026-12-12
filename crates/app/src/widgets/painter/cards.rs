use super::*;
use crate::widgets::{CalendarDate, FocusTimerState};
use pecofence_platform::disk_space::format_capacity;
use pecofence_platform::hid_battery::DeviceKind;
use pecofence_render::ThemeMode;
use std::f32::consts::{FRAC_PI_2, TAU};
use windows_canvas::{CapStyle, Ellipse, GpuDevice, LineJoin, PathBuilder, StrokeStyleBuilder};

/// Draws a mathematically smooth circular progress arc starting at 12 o'clock clockwise
/// using cubic Bezier quadrant segments (zero polygonal chord notches).
#[allow(clippy::too_many_arguments)]
fn draw_smooth_ring_arc(
    s: &DrawingSession<'_>,
    gpu: &GpuDevice,
    center: Vector2,
    arc_radius: f32,
    stroke_width: f32,
    ratio: f32,
    color: ColorF,
    round_caps: bool,
) {
    let ratio = ratio.clamp(0.0, 1.0);
    if ratio <= 0.001 || arc_radius <= 0.5 {
        return;
    }
    let Ok(ink) = s.create_solid_brush(color) else {
        return;
    };
    if ratio >= 0.999 {
        s.draw_ellipse(&Ellipse::circle(center, arc_radius), &ink, stroke_width);
        return;
    }

    let sweep = TAU * ratio;
    let segments = (sweep / FRAC_PI_2).ceil().clamp(1.0, 4.0) as usize;
    let da = sweep / segments as f32;
    let tangent_len = arc_radius * (4.0 / 3.0) * (da * 0.25).tan();

    let pt = |a: f32| {
        let (sin, cos) = a.sin_cos();
        Vector2::new(center.x + arc_radius * sin, center.y - arc_radius * cos)
    };
    let tan = |a: f32| {
        let (sin, cos) = a.sin_cos();
        Vector2::new(cos, sin)
    };

    let Ok(builder) = PathBuilder::new(gpu) else {
        return;
    };
    let mut fig = builder.begin_hollow(pt(0.0));
    for i in 0..segments {
        let a0 = i as f32 * da;
        let a1 = (i + 1) as f32 * da;
        let p0 = pt(a0);
        let p1 = pt(a1);
        let t0 = tan(a0);
        let t1 = tan(a1);
        let c1 = Vector2::new(p0.x + tangent_len * t0.x, p0.y + tangent_len * t0.y);
        let c2 = Vector2::new(p1.x - tangent_len * t1.x, p1.y - tangent_len * t1.y);
        fig = fig.bezier_to(c1, c2, p1);
    }
    let Ok(path) = fig.end_open().build() else {
        return;
    };
    let style = gpu.create_stroke_style(
        &StrokeStyleBuilder::new()
            .caps(if round_caps {
                CapStyle::Round
            } else {
                CapStyle::Flat
            })
            .line_join(LineJoin::Round),
    );
    match style {
        Ok(st) => s.draw_path_styled(&path, &ink, stroke_width, &st),
        Err(_) => s.draw_path(&path, &ink, stroke_width),
    }
}

/// Draws crisp minimalist outline vector icons matching the circular gauge style
/// for Mouse, Headset, Keyboard, and Gamepad/Controller, falling back to Fluent glyphs.
#[allow(clippy::too_many_arguments)]
fn draw_peripheral_icon(
    s: &DrawingSession<'_>,
    gpu: &GpuDevice,
    f: &WidgetFonts,
    kind: DeviceKind,
    cx: f32,
    cy: f32,
    inner_r: f32,
    color: ColorF,
) {
    let u = (inner_r * 0.56).clamp(6.5, 16.5);
    let sw = (u * 0.19).clamp(1.4, 2.5);
    let Ok(ink) = s.create_solid_brush(color) else {
        return;
    };
    let round_style = gpu
        .create_stroke_style(
            &StrokeStyleBuilder::new()
                .caps(CapStyle::Round)
                .line_join(LineJoin::Round),
        )
        .ok();

    match kind {
        DeviceKind::Mouse => {
            let mw = u * 1.12;
            let mh = u * 1.64;
            let body = RoundedRect::new(
                Rect::new(cx - mw * 0.5, cy - mh * 0.5, cx + mw * 0.5, cy + mh * 0.5),
                mw * 0.5,
                mw * 0.5,
            );
            s.draw_rounded_rect(&body, &ink, sw);
            let p0 = Vector2::new(cx, cy - mh * 0.5 + sw * 1.15);
            let p1 = Vector2::new(cx, cy - mh * 0.02);
            match &round_style {
                Some(st) => s.draw_line_styled(p0, p1, &ink, sw, st),
                None => s.draw_line(p0, p1, &ink, sw),
            }
        }
        DeviceKind::Headset => {
            let aw = u * 0.76;
            let arch_cy = cy + u * 0.04;
            let arch_r = aw;
            // Semicircular headband arch from 9 o'clock over 12 o'clock to 3 o'clock.
            if let Ok(builder) = PathBuilder::new(gpu) {
                let k = arch_r * 0.552_284_8;
                let left = Vector2::new(cx - arch_r, arch_cy);
                let top = Vector2::new(cx, arch_cy - arch_r);
                let right = Vector2::new(cx + arch_r, arch_cy);
                let path = builder
                    .begin_hollow(left)
                    .bezier_to(
                        Vector2::new(left.x, left.y - k),
                        Vector2::new(top.x - k, top.y),
                        top,
                    )
                    .bezier_to(
                        Vector2::new(top.x + k, top.y),
                        Vector2::new(right.x, right.y - k),
                        right,
                    )
                    .end_open()
                    .build();
                if let Ok(path) = path {
                    match &round_style {
                        Some(st) => s.draw_path_styled(&path, &ink, sw, st),
                        None => s.draw_path(&path, &ink, sw),
                    }
                }
            }
            let ew = u * 0.38;
            let eh = u * 0.78;
            let ey0 = arch_cy - u * 0.05;
            for sign in [-1.0_f32, 1.0_f32] {
                let ex = cx + sign * (aw - ew * 0.14);
                let cup = RoundedRect::new(
                    Rect::new(ex - ew * 0.5, ey0, ex + ew * 0.5, ey0 + eh),
                    ew * 0.48,
                    ew * 0.48,
                );
                s.draw_rounded_rect(&cup, &ink, sw);
            }
        }
        DeviceKind::Keyboard => {
            let kw = u * 1.88;
            let kh = u * 1.24;
            let r = (u * 0.24).max(2.0);
            let frame = RoundedRect::new(
                Rect::new(cx - kw * 0.5, cy - kh * 0.5, cx + kw * 0.5, cy + kh * 0.5),
                r,
                r,
            );
            s.draw_rounded_rect(&frame, &ink, sw);
            let dot_r = (sw * 0.50).max(0.85);
            let cols = 5;
            let span_x = kw * 0.62;
            for row in 0..2 {
                let dy = cy - kh * 0.19 + row as f32 * (kh * 0.23);
                for col in 0..cols {
                    let t = col as f32 / (cols - 1) as f32 - 0.5;
                    let dx = cx + t * span_x;
                    s.fill_ellipse(&Ellipse::circle(Vector2::new(dx, dy), dot_r), &ink);
                }
            }
            let bar_y = cy + kh * 0.26;
            let p0 = Vector2::new(cx - kw * 0.23, bar_y);
            let p1 = Vector2::new(cx + kw * 0.23, bar_y);
            match &round_style {
                Some(st) => s.draw_line_styled(p0, p1, &ink, sw * 0.92, st),
                None => s.draw_line(p0, p1, &ink, sw * 0.92),
            }
        }
        DeviceKind::Controller => {
            let gw = u * 1.90;
            let gh = u * 1.12;
            let body = RoundedRect::new(
                Rect::new(cx - gw * 0.5, cy - gh * 0.5, cx + gw * 0.5, cy + gh * 0.5),
                gh * 0.5,
                gh * 0.5,
            );
            s.draw_rounded_rect(&body, &ink, sw);
            // Left D-pad cross
            let dpx = cx - gw * 0.22;
            let arm = u * 0.22;
            let dsw = (sw * 0.88).max(1.3);
            let h0 = Vector2::new(dpx - arm, cy);
            let h1 = Vector2::new(dpx + arm, cy);
            let v0 = Vector2::new(dpx, cy - arm);
            let v1 = Vector2::new(dpx, cy + arm);
            match &round_style {
                Some(st) => {
                    s.draw_line_styled(h0, h1, &ink, dsw, st);
                    s.draw_line_styled(v0, v1, &ink, dsw, st);
                }
                None => {
                    s.draw_line(h0, h1, &ink, dsw);
                    s.draw_line(v0, v1, &ink, dsw);
                }
            }
            // Right angled action dots
            let dot_r = (sw * 0.58).max(1.0);
            s.fill_ellipse(
                &Ellipse::circle(Vector2::new(cx + gw * 0.16, cy - gh * 0.11), dot_r),
                &ink,
            );
            s.fill_ellipse(
                &Ellipse::circle(Vector2::new(cx + gw * 0.28, cy + gh * 0.11), dot_r),
                &ink,
            );
        }
        DeviceKind::System | DeviceKind::Other => {
            let icon = if inner_r >= 18.0 {
                &f.icon_lg
            } else {
                &f.icon_md
            };
            draw_text(
                s,
                kind.glyph(),
                icon,
                [cx - inner_r, cy - inner_r, cx + inner_r, cy + inner_r],
                color,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn battery(
    s: &DrawingSession<'_>,
    gpu: &GpuDevice,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    mode: ThemeMode,
    w: f32,
    h: f32,
    page: usize,
    content: &WidgetContent,
    data: &WidgetTelemetrySnapshot,
    hits: &mut Vec<WidgetHitBox>,
) {
    let devices = &data.battery.devices;
    if devices.is_empty() {
        let msg = if data.battery.failed {
            "读取失败，请重新刷新"
        } else if data.battery.scanned {
            "未检测到 2.4G / 蓝牙外设"
        } else {
            "正在检测外设电量…"
        };
        draw_text(s, msg, &f.body, [13.0, 32.0, w - 13.0, 56.0], pal.muted);
        if data.battery.scanned {
            draw_text(
                s,
                "支持 ATK / VGN / 罗技 / 雷蛇 / 蓝牙",
                &f.small,
                [13.0, 54.0, w - 13.0, 76.0],
                pal.subtle,
            );
        }
        return;
    }

    let dark = mode == ThemeMode::Dark;
    let side_pad = 10.0;
    let top_y = 28.0;
    let width = (w - side_pad * 2.0).max(40.0);
    let height = (h - top_y - 8.0).max(60.0);
    let cols = ((width / 62.0) as usize).clamp(1, devices.len());
    let rows = ((height / 82.0) as usize).clamp(1, devices.len().div_ceil(cols));
    let capacity = rows * cols;
    let pages = devices.len().div_ceil(capacity);
    let page = page % pages;
    if pages > 1 {
        let rect = [w - 97.0, 6.0, w - 51.0, 26.0];
        fill_round(s, rect, 8.0, pal.surface_alt);
        draw_text(
            s,
            &format!("{}/{} ›", page + 1, pages),
            &f.small_center,
            rect,
            pal.text,
        );
        hits.push(WidgetHitBox {
            rect,
            action: WidgetHitAction::BatteryNext,
        });
    }

    let cell_w = width / cols as f32;
    let cell_h = height / rows as f32;
    let show_pct = content.shows(Field::Percentage);
    let show_conn = content.shows(Field::Connection);
    let show_name = content.shows(Field::DeviceName);

    let pct_gap = if show_pct { 4.0 } else { 0.0 };
    let pct_h = if show_pct {
        if cell_h >= 112.0 && cell_w >= 72.0 { 22.0 } else { 18.0 }
    } else {
        0.0
    };
    let badge_gap = if show_conn { 2.0 } else { 0.0 };
    let badge_h = if show_conn { 16.0 } else { 0.0 };
    let name_gap = if show_name { 2.0 } else { 0.0 };
    let name_h = if show_name { 13.0 } else { 0.0 };
    let details_h = pct_gap + pct_h + badge_gap + badge_h + name_gap + name_h;
    let radius = ((cell_h - details_h - 4.0).min(cell_w - 10.0) * 0.5).clamp(13.0, 52.0);
    let compact_pct = radius < 23.0 || cell_w < 72.0;

    let disk_fill = if dark {
        ColorF::from_rgba8(0x23, 0x28, 0x34, 0xF5)
    } else {
        ColorF::from_rgba8(0xFD, 0xFD, 0xFB, 0xFF)
    };
    let disk_rim = if dark {
        ColorF::new(1.0, 1.0, 1.0, 0.13)
    } else {
        ColorF::new(0.0, 0.0, 0.0, 0.06)
    };
    let pill_bg = if dark {
        ColorF::new(1.0, 1.0, 1.0, 0.10)
    } else {
        ColorF::from_rgba8(0xE8, 0xE5, 0xDE, 0xEE)
    };
    let ring_track = if dark {
        ColorF::new(1.0, 1.0, 1.0, 0.13)
    } else {
        ColorF::from_rgb8(0xE6, 0xE3, 0xDC)
    };
    let ok_arc = if dark {
        ColorF::from_rgb8(0x2E, 0xCC, 0x7A)
    } else {
        ColorF::from_rgb8(0x0B, 0x8A, 0x43)
    };
    let low_arc = if dark {
        ColorF::from_rgb8(0xF5, 0x52, 0x52)
    } else {
        ColorF::from_rgb8(0xE8, 0x2B, 0x2B)
    };

    for (i, device) in devices
        .iter()
        .skip(page * capacity)
        .take(capacity)
        .enumerate()
    {
        let x = side_pad + (i % cols) as f32 * cell_w;
        let y = top_y + (i / cols) as f32 * cell_h;
        let cx = x + cell_w * 0.5;
        let total_block_h = 2.0 * radius + details_h;
        let top = y + ((cell_h - total_block_h) * 0.5).max(1.0);
        let cy = top + radius;
        let center = Vector2::new(cx, cy);

        let low = device.percent.is_some_and(|pct| pct <= 20);
        let arc_color = if low {
            low_arc
        } else if device.percent.is_none() && device.charging {
            pal.accent
        } else {
            ok_arc
        };

        // Layered soft circular drop shadow matching the floating circular dial aesthetic.
        let shadow_alpha_outer = if dark { 0.24 } else { 0.05 };
        let shadow_alpha_inner = if dark { 0.18 } else { 0.08 };
        if let Ok(sh_outer) = s.create_solid_brush(ColorF::new(0.0, 0.0, 0.0, shadow_alpha_outer)) {
            s.fill_ellipse(
                &Ellipse::circle(Vector2::new(cx, cy + 2.6), radius + 1.4),
                &sh_outer,
            );
        }
        if let Ok(sh_inner) = s.create_solid_brush(ColorF::new(0.0, 0.0, 0.0, shadow_alpha_inner)) {
            s.fill_ellipse(
                &Ellipse::circle(Vector2::new(cx, cy + 1.3), radius + 0.4),
                &sh_inner,
            );
        }

        // Crisp circular disk with outer white/elevated bezel + hairline rim.
        if let Ok(face) = s.create_solid_brush(disk_fill) {
            s.fill_ellipse(&Ellipse::circle(center, radius), &face);
        }
        if let Ok(rim) = s.create_solid_brush(disk_rim) {
            s.draw_ellipse(&Ellipse::circle(center, radius - 0.4), &rim, 0.85);
        }

        // Progress ring inset by a crisp outer bezel margin just like the reference image.
        let bezel = (radius * 0.105).clamp(2.2, 4.4);
        let ring = (radius * 0.145).clamp(2.8, 6.2);
        let arc_radius = (radius - bezel - ring * 0.5).max(4.0);
        let inner_r = (arc_radius - ring * 0.5).max(4.0);
        if let Ok(track) = s.create_solid_brush(ring_track) {
            s.draw_ellipse(&Ellipse::circle(center, arc_radius), &track, ring);
        }
        if let Some(pct) = device.percent {
            draw_smooth_ring_arc(
                s,
                gpu,
                center,
                arc_radius,
                ring,
                f32::from(pct) / 100.0,
                arc_color,
                false,
            );
        }

        // Minimalist outline device icon centered inside the dial.
        draw_peripheral_icon(s, gpu, f, device.kind, cx, cy, inner_r, pal.text);

        // Bold percentage directly underneath the dial.
        let mut cur_y = cy + radius;
        if show_pct {
            cur_y += pct_gap;
            let percent_str = match (device.percent, device.charging) {
                (Some(v), _) => format!("{v}%"),
                (None, true) => "充电中".into(),
                (None, false) => "未知".into(),
            };
            let pct_font = if compact_pct {
                &f.metric_center
            } else {
                &f.value_center
            };
            let pct_color = if low { low_arc } else { pal.text };
            draw_text(s, &percent_str, pct_font, [x, cur_y, x + cell_w, cur_y + pct_h], pct_color);
            cur_y += pct_h;
        }

        // Rounded transport pill badge (`2.4G` / `蓝牙`).
        if show_conn {
            cur_y += badge_gap;
            let tag = if data.battery.failed {
                format!("上次 {}", data.battery.updated_hms.get(..5).unwrap_or(""))
            } else if device.charging {
                "充电中".into()
            } else if device.asleep {
                "休眠".into()
            } else {
                pecofence_render::text::fit_width(device.transport, &f.badge_center, cell_w - 18.0)
            };
            let tag_w = (pecofence_render::text::measure_width(&tag, &f.badge_center) + 14.0)
                .clamp(34.0, (cell_w - 4.0).max(34.0));
            let badge = [cx - tag_w * 0.5, cur_y, cx + tag_w * 0.5, cur_y + badge_h];
            fill_round(s, badge, badge_h * 0.5, pill_bg);
            draw_text(s, &tag, &f.badge_center, badge, pal.muted);
            cur_y += badge_h;
        }

        // Optional compact device model name.
        if show_name {
            cur_y += name_gap;
            let name = pecofence_render::text::fit_width(&device.name, &f.badge_center, cell_w - 4.0);
            draw_text(s, &name, &f.badge_center, [x, cur_y, x + cell_w, cur_y + name_h], pal.subtle);
        }
    }
}

pub(super) fn calendar(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    w: f32,
    h: f32,
    content: &WidgetContent,
    date: Option<CalendarDate>,
) {
    let title = date.map_or_else(|| "月历".into(), |d| format!("{}年{}月", d.year, d.month));
    draw_header(s, f, pal, 13.0, w, "\u{E787}", &title);
    let Some(date) = date else { return };
    let columns = if content.shows(Field::Weekends) { 7 } else { 5 };
    let cell_w = (w - 20.0) / f32::from(columns);
    let offset = date.monday_offset();
    let rows = (offset + date.days_in_month()).div_ceil(7);
    let cell_h = (h - 58.0) / f32::from(rows);
    for (i, day) in ["一", "二", "三", "四", "五", "六", "日"]
        .iter()
        .take(usize::from(columns))
        .enumerate()
    {
        let left = 10.0 + i as f32 * cell_w;
        draw_text(
            s,
            day,
            &f.small_center,
            [left, 29.0, left + cell_w, 48.0],
            pal.muted,
        );
    }
    for day in 1..=date.days_in_month() {
        let index = offset + day - 1;
        if index % 7 >= columns {
            continue;
        }
        let left = 10.0 + f32::from(index % 7) * cell_w;
        let top = 49.0 + f32::from(index / 7) * cell_h;
        let rect = [left, top, left + cell_w, top + cell_h];
        let highlight = day == date.day && content.shows(Field::HighlightToday);
        if highlight {
            fill_round(s, rect, 7.0, pal.track);
        }
        draw_text(
            s,
            &day.to_string(),
            &f.small_center,
            rect,
            if highlight { pal.accent } else { pal.text },
        );
    }
}

pub(super) fn network(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    w: f32,
    h: f32,
    content: &WidgetContent,
    rates: Option<(u64, u64)>,
) {
    draw_header(s, f, pal, 13.0, w, "\u{E968}", "实时网速");
    let lines = [
        (Field::Download, "↓ 下载", rates.map(|r| r.0), pal.ok),
        (Field::Upload, "↑ 上传", rates.map(|r| r.1), pal.accent),
    ]
    .into_iter()
    .filter(|(field, ..)| content.shows(*field));
    let line_h = (h - 38.0) / lines.clone().count().max(1) as f32;
    for (i, (_, label, rate, ink)) in lines.enumerate() {
        let y = 30.0 + i as f32 * line_h;
        draw_text(s, label, &f.body, [13.0, y, w * 0.45, y + line_h], ink);
        let value = rate.map_or_else(|| "—".into(), format_rate);
        draw_text(
            s,
            &value,
            &f.body_right,
            [w * 0.45, y, w - 13.0, y + line_h],
            pal.text,
        );
    }
}

pub(super) fn disk(
    s: &DrawingSession<'_>,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    w: f32,
    h: f32,
    content: &WidgetContent,
    data: &WidgetTelemetrySnapshot,
) {
    draw_header(s, f, pal, 13.0, w, "\u{EDA2}", "磁盘空间");
    let x = 13.0;
    let y = 31.0;
    let inner_w = (w - 26.0).max(40.0);
    let inner_h = (h - y - 10.0).max(32.0);
    if data.disks.is_empty() {
        draw_text(s, "正在读取本地磁盘…", &f.body, [x, y, x + inner_w, y + 26.0], pal.muted);
        return;
    }

    let show_free = content.shows(Field::DiskFree);
    let show_bar = content.shows(Field::DiskBar);
    let base_row_h: f32 = if show_bar { 32.0 } else { 24.0 };
    let max_rows = ((inner_h / 24.0).floor() as usize).clamp(1, 6);
    let visible = data.disks.len().min(max_rows);
    let row_h = (inner_h / visible as f32).clamp(22.0, base_row_h.max(36.0));
    let compact = row_h < 28.0;
    let text_fmt = if compact { &f.small } else { &f.body };
    let right_fmt = if compact { &f.small_right } else { &f.body_right };
    let label_h = if compact { 15.0 } else { 18.0 };

    for (idx, drive) in data.disks.iter().take(visible).enumerate() {
        let ry = y + idx as f32 * row_h;
        let col = if drive.used_percent >= 90 {
            pal.danger
        } else if drive.used_percent >= 80 {
            pal.warn
        } else {
            pal.accent
        };

        let pct_str = format!("{}%", drive.used_percent);
        let pct_w = 36.0;
        let pct_x0 = x + inner_w - pct_w;

        let cap_str = if show_free {
            format!("剩余 {}", format_capacity(drive.free_bytes))
        } else {
            format!(
                "{} / {}",
                format_capacity(drive.used_bytes),
                format_capacity(drive.total_bytes)
            )
        };
        let cap_w = pecofence_render::text::measure_width(&cap_str, &f.small_right).clamp(48.0, 96.0);
        let cap_x1 = pct_x0 - 6.0;
        let cap_x0 = (cap_x1 - cap_w).max(x + 34.0);

        let title_raw = if drive.label.is_empty() || inner_w < 210.0 {
            format!("{}:", drive.letter)
        } else {
            format!("{}: {}", drive.letter, drive.label)
        };
        let title_w = (cap_x0 - x - 6.0).max(24.0);
        let title = pecofence_render::text::fit_width(&title_raw, text_fmt, title_w);

        draw_text(s, &title, text_fmt, [x, ry, x + title_w, ry + label_h], pal.text);
        if cap_x1 - cap_x0 >= 32.0 {
            draw_text(s, &cap_str, &f.small_right, [cap_x0, ry, cap_x1, ry + label_h], pal.muted);
        }
        draw_text(s, &pct_str, right_fmt, [pct_x0, ry, x + inner_w, ry + label_h], col);

        if show_bar {
            let bar_y = ry + label_h + if compact { 2.0 } else { 3.5 };
            let bar_h = if compact { 3.5 } else { 4.5 };
            draw_bar(
                s,
                pal,
                [x, bar_y, x + inner_w, bar_y + bar_h],
                f32::from(drive.used_percent) / 100.0,
                col,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn focus_timer(
    s: &DrawingSession<'_>,
    gpu: &GpuDevice,
    f: &WidgetFonts,
    pal: &WidgetPalette,
    w: f32,
    h: f32,
    hover: Option<WidgetHitAction>,
    content: &WidgetContent,
    focus: FocusTimerState,
    hits: &mut Vec<WidgetHitBox>,
) {
    draw_header(s, f, pal, 13.0, w, "\u{E916}", "专注计时");
    let pad = 13.0;
    let body_y = 30.0;
    let body_h = (h - body_y - 10.0).max(60.0);
    let show_ring = content.shows(Field::TimerRing) && w >= 200.0;
    let show_preset = content.shows(Field::TimerPreset);

    let done = focus.remaining_secs == 0;
    let ring_col = if done {
        pal.ok
    } else if focus.running {
        pal.accent
    } else {
        pal.muted
    };

    let right_x = if show_ring {
        let radius = ((body_h * 0.44).min((w - pad * 2.0) * 0.22)).clamp(24.0, 44.0);
        let cx = pad + radius + 4.0;
        let cy = body_y + body_h * 0.5;
        let ring_w = (radius * 0.16).clamp(3.5, 5.5);
        let center = Vector2::new(cx, cy);
        if let Ok(track) = s.create_solid_brush(pal.track) {
            s.draw_ellipse(&Ellipse::circle(center, radius - ring_w * 0.5), &track, ring_w);
        }
        draw_smooth_ring_arc(
            s,
            gpu,
            center,
            radius - ring_w * 0.5,
            ring_w,
            focus.ratio(),
            ring_col,
            true,
        );
        let pct = (focus.ratio() * 100.0).round() as u32;
        draw_text(
            s,
            &format!("{pct}%"),
            &f.small_center,
            [cx - radius, cy - 10.0, cx + radius, cy + 10.0],
            pal.muted,
        );
        cx + radius + 12.0
    } else {
        pad
    };

    let right_w = (w - pad - right_x).max(88.0);
    let mins = focus.remaining_secs / 60;
    let secs = focus.remaining_secs % 60;
    let time_str = format!("{mins:02}:{secs:02}");
    let status_str = if done {
        "本轮已完成"
    } else if focus.running {
        "专注进行中"
    } else if focus.remaining_secs < focus.total_secs {
        "已暂停"
    } else {
        "准备就绪"
    };

    let time_y = body_y + 2.0;
    draw_text(
        s,
        &time_str,
        &f.hero,
        [right_x, time_y, right_x + right_w, time_y + 34.0],
        if done { pal.ok } else { pal.text },
    );
    draw_text(
        s,
        status_str,
        &f.small,
        [right_x, time_y + 34.0, right_x + right_w, time_y + 50.0],
        if focus.running { pal.accent } else { pal.muted },
    );

    // Interactive action controls along the bottom of the right column.
    let btn_h = 26.0;
    let btn_y = (body_y + body_h - btn_h).max(time_y + 52.0);
    let reset_w = 28.0;
    let preset_w = if show_preset { 44.0 } else { 0.0 };
    let gap = 6.0;
    let toggle_w = (right_w - reset_w - gap - if show_preset { preset_w + gap } else { 0.0 }).max(48.0);

    let toggle_r = [right_x, btn_y, right_x + toggle_w, btn_y + btn_h];
    let toggle_bg = if hover == Some(WidgetHitAction::FocusToggle) {
        pal.accent
    } else if focus.running {
        pal.hover_pill
    } else {
        pal.surface_alt
    };
    fill_round(s, toggle_r, 8.0, toggle_bg);
    let toggle_lbl = if focus.running {
        "暂停"
    } else if done {
        "再来"
    } else {
        "开始"
    };
    let toggle_fg = if hover == Some(WidgetHitAction::FocusToggle) {
        ColorF::new(0.06, 0.08, 0.12, 1.0)
    } else {
        pal.text
    };
    draw_text(s, toggle_lbl, &f.small_center, toggle_r, toggle_fg);
    hits.push(WidgetHitBox {
        rect: toggle_r,
        action: WidgetHitAction::FocusToggle,
    });

    let reset_x = right_x + toggle_w + gap;
    let reset_r = [reset_x, btn_y, reset_x + reset_w, btn_y + btn_h];
    fill_round(
        s,
        reset_r,
        8.0,
        if hover == Some(WidgetHitAction::FocusReset) {
            pal.hover_pill
        } else {
            pal.surface_alt
        },
    );
    draw_text(s, "\u{E72C}", &f.icon_sm, reset_r, pal.muted);
    hits.push(WidgetHitBox {
        rect: reset_r,
        action: WidgetHitAction::FocusReset,
    });

    if show_preset {
        let preset_x = reset_x + reset_w + gap;
        let preset_r = [preset_x, btn_y, preset_x + preset_w, btn_y + btn_h];
        fill_round(
            s,
            preset_r,
            8.0,
            if hover == Some(WidgetHitAction::FocusPreset) {
                pal.hover_pill
            } else {
                pal.surface_alt
            },
        );
        draw_text(
            s,
            &format!("{}分", focus.preset_minutes()),
            &f.badge_center,
            preset_r,
            pal.muted,
        );
        hits.push(WidgetHitBox {
            rect: preset_r,
            action: WidgetHitAction::FocusPreset,
        });
    }
}
