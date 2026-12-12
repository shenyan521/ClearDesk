use super::*;

// ───────────────────────── 色盘 ─────────────────────────

/// 色盘弹层的逻辑尺寸（含内边距）。
fn palette_size(tab: u8) -> (f32, f32) {
    let w = PAL_COLS as f32 * PAL_CELL + (PAL_COLS - 1) as f32 * PAL_GAP + 16.0;
    let h = if tab == 1 {
        // 标签栏(28) + 间距 + 色环(136) + 标题 + 9 色阶(26) + 应用按钮(28) + 内边距
        282.0
    } else {
        // 标签栏(28) + 间距 + 3 行网格(102) + 内边距
        156.0
    };
    (w, h)
}

/// 画色盘本体，支持「常用预设」网格与「自定义色环+深浅色阶」双模式。
pub(crate) fn draw_palette(
    p: &mut Painter,
    ui: &mut Ui,
    slot: u8,
    anchor: R,
    cur: Option<[u8; 3]>,
    f: &Frame,
) {
    let (w, h) = palette_size(ui.palette_tab);
    let scroll = ui.scroll_y(ui.page);
    let view_h = f.viewport.bottom();
    let x = anchor
        .x
        .min((f.content.right() - w).max(f.content.x))
        .max(f.content.x);
    let y = anchor
        .y
        .min((scroll + view_h - h - 8.0).max(scroll + f.viewport.y + 8.0))
        .max(scroll + f.viewport.y + 8.0);
    let r = R::new(x, y, w, h);

    // 阴影 + 卡片，和文字弹层同一套观感
    p.round(
        R::new(r.x + 1.0, r.y + 2.0, r.w, r.h),
        layout::R_CARD,
        with_alpha(0x0000_0000, 0x28),
    );
    p.card(r, layout::R_CARD, p.t.card, p.t.border_strong);

    let drop = Drop::Palette(slot);

    // 顶部分段标签：[ 常用预设 | 自定义色环 ]
    // 和页面里的 `segmented` 用同一套观感：沉底槽 + 选中项 accent 药丸。
    let pad = 8.0;
    let bar = R::new(r.x + pad, r.y + pad, r.w - pad * 2.0, 28.0);
    p.round(bar, 9.0, p.t.bg_sunken);
    p.round_stroke(bar, 9.0, p.t.border, 1.0);

    let inner = bar.inset(3.0);
    let tab_w = (inner.w - 2.0) / 2.0;
    let tab0 = R::new(inner.x, inner.y, tab_w, inner.h);
    let tab1 = R::new(tab0.right() + 2.0, inner.y, tab_w, inner.h);

    for (i, tab) in [(0u8, tab0), (1u8, tab1)] {
        let label = if i == 0 {
            crate::tr!("常用预设")
        } else {
            crate::tr!("自定义色环")
        };
        if ui.palette_tab == i {
            // 选中项：一枚投影 + accent 药丸，和页面里的分段控件一致
            p.round(
                R::new(tab.x, tab.y + 1.0, tab.w, tab.h),
                7.0,
                with_alpha(0x0000_0000, 0x1C),
            );
            p.round(tab, 7.0, p.t.accent);
            p.text(label, tab, 11.5, true, p.t.accent_fg, Align::Center);
        } else {
            p.text(label, tab, 11.5, false, p.t.text2, Align::Center);
            ui.hot(tab, Act::SetPaletteTab(i));
        }
    }

    let body_top = bar.bottom() + 10.0;

    if ui.palette_tab == 0 {
        // ---- 模式 0：常用预设网格 ----
        let colors = palette_colors();
        let cur_idx = cur.and_then(palette_index);
        for (i, c) in colors.iter().enumerate() {
            let col = i % PAL_COLS;
            let row = i / PAL_COLS;
            let cr = R::new(
                r.x + 8.0 + col as f32 * (PAL_CELL + PAL_GAP),
                body_top + row as f32 * (PAL_CELL + PAL_GAP),
                PAL_CELL,
                PAL_CELL,
            );
            let fill = 0xFF00_0000 | ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32;
            p.round(cr, 4.0, fill);
            p.round_stroke(cr, 4.0, with_alpha(p.t.text, 0x24), 1.0);
            let act = Act::PickDrop(drop, i);
            if Some(i) == cur_idx {
                p.round_stroke(
                    R::new(cr.x - 2.0, cr.y - 2.0, cr.w + 4.0, cr.h + 4.0),
                    6.0,
                    p.t.accent,
                    2.0,
                );
            } else if ui.hover == Some(act) {
                p.round_stroke(
                    R::new(cr.x - 2.0, cr.y - 2.0, cr.w + 4.0, cr.h + 4.0),
                    6.0,
                    with_alpha(p.t.text, 0x60),
                    2.0,
                );
            }
            ui.hot(cr, act);
        }
    } else {
        // ---- 模式 1：自定义色环 + 深浅色阶 ----
        let active_hue = if ui.custom_hue > 0.0 {
            ui.custom_hue
        } else if let Some(c) = cur {
            rgb_to_hsv(c).0
        } else {
            0.0
        };

        // 1. 色环区：中心位于卡片水平中央
        let cx = r.cx();
        let ring_radius = 60.0;
        let ring_width = 16.0;
        let cy = body_top + ring_radius + ring_width * 0.5 + 2.0;

        // 绘制 36 段连续彩虹色环
        for seg in 0..36 {
            let start = seg as f32 * 10.0;
            let c = hsv_to_rgb(start + 5.0, 1.0, 1.0);
            let argb = 0xFF00_0000 | ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
            p.arc(cx, cy, ring_radius, ring_width, start, 10.5, argb);
        }

        // 环上交互点：24 个径向扇区（命中盒按环带宽放大，窄环也好点）
        let hit = ring_width + 12.0;
        for a in 0..24 {
            let deg = a as f32 * 15.0;
            let rad = deg.to_radians();
            let bx = cx + ring_radius * rad.cos() - hit * 0.5;
            let by = cy + ring_radius * rad.sin() - hit * 0.5;
            ui.hot(R::new(bx, by, hit, hit), Act::SetCustomHue(drop, deg));
        }

        // 当前色相指示标（外圈白色圆环标针）
        let rad = active_hue.to_radians();
        let hx = cx + ring_radius * rad.cos();
        let hy = cy + ring_radius * rad.sin();
        p.circle(hx, hy, 6.5, 0xFFFFFFFF);
        p.circle_stroke(hx, hy, 6.5, 0xFF222222, 1.5);

        // 色环中心：当前色相的纯色圆片 + 十六进制预览
        let active_rgb = hsv_to_rgb(active_hue, 1.0, 1.0);
        let active_packed = pack_custom_rgb(active_rgb);
        let center_r = 30.0;
        let center_argb = 0xFF00_0000 | ((active_rgb[0] as u32) << 16) | ((active_rgb[1] as u32) << 8) | (active_rgb[2] as u32);
        p.circle(cx, cy, center_r, center_argb);
        p.circle_stroke(cx, cy, center_r, p.t.border_strong, 1.0);
        ui.hot(R::new(cx - center_r, cy - center_r, center_r * 2.0, center_r * 2.0), Act::PickDrop(drop, active_packed));

        let hex_now = format!("#{:02X}{:02X}{:02X}", active_rgb[0], active_rgb[1], active_rgb[2]);
        p.text(&hex_now, R::new(cx - 44.0, cy + 34.0, 88.0, 14.0), 10.5, true, p.t.text3, Align::Center);

        // 2. 深浅色阶区：9 级渐变深浅档位
        let sy = cy + ring_radius + ring_width * 0.5 + 8.0;
        p.text(
            crate::tr!("选择深浅（点击直接应用）"),
            R::new(r.x + 8.0, sy, 220.0, 14.0),
            11.0,
            false,
            p.t.text3,
            Align::Left,
        );

        let shades = [
            [255, 255, 255],                   // 0: 纯白
            hsv_to_rgb(active_hue, 0.25, 1.0), // 1: 极浅
            hsv_to_rgb(active_hue, 0.50, 1.0), // 2: 柔和
            hsv_to_rgb(active_hue, 0.75, 1.0), // 3: 靓丽
            hsv_to_rgb(active_hue, 1.0, 1.0),  // 4: 饱和纯色
            hsv_to_rgb(active_hue, 1.0, 0.80), // 5: 浓郁
            hsv_to_rgb(active_hue, 1.0, 0.60), // 6: 深暗
            hsv_to_rgb(active_hue, 1.0, 0.35), // 7: 极深
            [0, 0, 0],                         // 8: 纯黑
        ];

        // 9 格等分卡片宽度，避免右侧留一截空白
        let swatch_y = sy + 18.0;
        let swatch_h = 26.0;
        let swatch_gap = 6.0;
        let inner_w = r.w - 16.0;
        let swatch_w = (inner_w - swatch_gap * 8.0) / 9.0;

        for (k, sc) in shades.iter().enumerate() {
            let sx = r.x + 8.0 + k as f32 * (swatch_w + swatch_gap);
            let sr = R::new(sx, swatch_y, swatch_w, swatch_h);
            let s_argb = 0xFF00_0000 | ((sc[0] as u32) << 16) | ((sc[1] as u32) << 8) | (sc[2] as u32);
            p.round(sr, 5.0, s_argb);
            p.round_stroke(sr, 5.0, with_alpha(p.t.text, 0x24), 1.0);

            let s_act = Act::PickDrop(drop, pack_custom_rgb(*sc));
            if cur == Some(*sc) {
                p.round_stroke(R::new(sr.x - 2.0, sr.y - 2.0, sr.w + 4.0, sr.h + 4.0), 6.0, p.t.accent, 2.0);
            } else if ui.hover == Some(s_act) {
                p.round_stroke(R::new(sr.x - 2.0, sr.y - 2.0, sr.w + 4.0, sr.h + 4.0), 6.0, with_alpha(p.t.text, 0x60), 2.0);
            }
            ui.hot(sr, s_act);
        }

        // 3. 底部快捷栏：一键应用当前色相的饱和纯色
        let by = swatch_y + swatch_h + 8.0;
        let btn_r = R::new(r.x + 8.0, by, r.w - 16.0, 28.0);
        button(
            p,
            ui,
            btn_r,
            &crate::trf!("应用当前纯色 ({hex_now})", hex_now = hex_now),
            true,
            Act::PickDrop(drop, active_packed),
        );
    }

    ui.set_drop_rect(r);
}

/// 色块按钮：画一个颜色方块，点它开色盘。
pub(super) fn color_button(p: &mut Painter, ui: &mut Ui, r: R, slot: u8, rgb: Option<[u8; 3]>) {
    swatch(p, r, rgb);
    let drop = Drop::Palette(slot);
    ui.hot(r, Act::OpenDrop(drop));
    if ui.open_drop() == Some(drop) {
        let (w, _) = palette_size(ui.palette_tab);
        ui.set_drop_rect(R::new(r.x, r.bottom() + 4.0, w, 0.0));
    }
}

pub(super) fn ring_color(
    t: &Theme,
    has_state: bool,
    charging: bool,
    level: u8,
    low_threshold: u8,
) -> u32 {
    if !has_state {
        t.track
    } else if charging {
        crate::ui::theme::CHARGING_GREEN
    } else if level <= low_threshold {
        t.red
    } else {
        t.accent
    }
}

/// 说明条（`.note`）。警告用 warn 配色，中性用 sunken。
///
/// 返回它占的高度，方便调用方推进游标。
pub(super) fn note(p: &mut Painter, r: R, text: &str, warn: bool) -> f32 {
    let t = p.t;
    let (bg, icon) = if warn {
        (t.warn_soft, t.warn)
    } else {
        (t.accent_soft, t.accent)
    };
    let pad = 12.0;
    let icon_d = 16.0;
    let gap = 10.0;
    let text_x = r.x + pad + icon_d + gap;
    let text_w = (r.w - (text_x - r.x) - pad).max(80.0);
    // 高度按文本长度估：12px 中文一行约 40 字，行高 1.55 倍。
    // 这不是精确排版，但说明条只有一两行，误差在 2px 内看不出来。
    let per_line = (text_w / 12.0).max(10.0);
    let lines = (text.chars().count() as f32 / per_line).ceil().max(1.0);
    let h = pad * 2.0 + lines * 12.0 * 1.55;
    let rr = R::new(r.x, r.y, r.w, h);

    // 圆角胶囊 + 与图标同色的细描边，比纯色块更有层次。
    p.round(rr, 10.0, bg);
    p.round_stroke(rr, 10.0, with_alpha(icon, 0x33), 1.0);

    // 左侧圆形徽标
    let cx = rr.x + pad + icon_d / 2.0;
    let cy = rr.cy();
    p.circle(cx, cy, icon_d / 2.0, with_alpha(icon, 0x26));
    p.text(
        if warn { "!" } else { "i" },
        R::new(cx - 6.0, cy - 7.0, 12.0, 14.0),
        10.5,
        true,
        icon,
        Align::Center,
    );

    p.text_wrap(
        text,
        R::new(text_x, rr.y + pad, text_w, rr.h - pad * 2.0),
        12.0,
        with_alpha(t.text, 0xD2),
    );
    h
}

