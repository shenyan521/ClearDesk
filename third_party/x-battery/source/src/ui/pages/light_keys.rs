use super::*;

// ───────────────────────── 灯光页 ─────────────────────────

pub(super) fn light(p: &mut Painter, ui: &mut Ui, _d: &Data, _f: &Frame, c: &mut Cursor) {
    let t = p.t;

    let lamp = crate::dynlight::info();

    // ---- 控制方式 ----
    c.h2(p, crate::tr!("控制方式"), true);
    let card = c.card(p, layout::ROW_H + 8.0);
    {
        let area = row_area(card, card.y + 4.0);
        p.circle(area.x + 5.0, area.cy(), 4.5, t.green);
        p.text(
            crate::tr!("由 Windows 动态光效控制"),
            R::new(area.x + 20.0, area.y, (area.w - 200.0).max(80.0), area.h),
            font::BODY,
            false,
            t.text,
            Align::Left,
        );
        let btn = R::new(area.right() - 160.0, area.cy() - 15.0, 160.0, 30.0);
        button(
            p,
            ui,
            btn,
            crate::tr!("打开动态光效设置"),
            true,
            Act::OpenLightingSettings,
        );
    }
    c.y = card.bottom();
    c.y += 12.0;
    p.text_wrap(
        crate::tr!("纯色、呼吸、波浪等灯效可在 Windows「设置 → 个性化 → 动态光效」中调节，由系统统一接管，避免与第三方灯效冲突。"),
        R::new(c.x, c.y, c.w, 44.0),
        font::HINT,
        t.text3,
    );
    c.y += 52.0;

    // ---- 灯效设备 ----
    c.h2(p, crate::tr!("灯效设备"), false);
    let extra = if lamp.is_some() { layout::ROW_H } else { 0.0 };
    let card = c.card(p, layout::ROW_H + extra);
    {
        let area = row_area(card, card.y);
        let found = lamp.is_some();
        p.circle(
            area.x + 5.0,
            area.cy(),
            4.5,
            if found { t.green } else { t.text3 },
        );
        p.text(
            if found {
                crate::tr!("已检测到支持系统动态光效的设备")
            } else {
                crate::tr!("未检测到支持系统动态光效的设备")
            },
            R::new(area.x + 20.0, area.y, (area.w - 130.0).max(80.0), area.h),
            font::BODY,
            false,
            if found { t.text } else { t.text2 },
            Align::Left,
        );
        let btn = R::new(area.right() - 96.0, area.cy() - 15.0, 96.0, 30.0);
        button(
            p,
            ui,
            btn,
            crate::tr!("重新检测"),
            false,
            Act::RefreshLighting,
        );
    }
    if let Some(l) = lamp {
        let area = R::new(
            card.x + 18.0,
            card.y + layout::ROW_H,
            card.w - 36.0,
            layout::ROW_H,
        );
        p.hline(card.x, card.right(), area.y, t.border);
        let ctl = row_label(p, area, crate::tr!("灯珠数量 / 类型"), None, 240.0);
        p.text(
            &crate::trf!("{} 颗灯珠 · {}", l.lamp_count, l.kind_name()),
            R::new(ctl.x, ctl.y, ctl.w, ctl.h),
            font::BODY,
            false,
            t.text2,
            Align::Right,
        );
    }
    c.y = card.bottom();
    c.y += 14.0;

    // ---- 提示 ----
    let nw = note(
        p,
        R::new(c.x, c.y, c.w, 20.0),
        crate::tr!("如果灯光没有随系统设置变化，可能是奥创中心（Armoury Crate）正在控制灯效；请先在其中关闭灯光接管或退出该软件，再回到系统「动态光效」页面。"),
        false,
    );
    c.y += nw + 16.0;
}

// ───────────────────────── 按键页 ─────────────────────────

pub(super) fn keys(p: &mut Painter, ui: &mut Ui, d: &Data, _f: &Frame, c: &mut Cursor) {
    let t = p.t;

    // 顶部警告提示条（用户反馈置顶更醒目）
    c.y += 4.0;
    let nw = note(
        p,
        R::new(c.x, c.y, c.w, 20.0),
        crate::tr!("将按键设为「停用」后按下将不再响应；需要时可随时重新绑定功能或从备份恢复。"),
        true,
    );
    c.y += nw + 16.0;

    c.h2(p, crate::tr!("按键映射"), true);
    let rows = crate::proto::BUTTON_SLOTS;
    let card = c.card(p, rows as f32 * layout::ROW_H);
    for slot in 0..rows {
        let y = card.y + slot as f32 * layout::ROW_H;
        let area = row_area(card, y);
        let src = crate::proto::BUTTON_SRC[slot];
        let name = crate::i18n::translate(crate::proto::BUTTON_NAME[slot]);

        // 左：源键名（统一宽 96px）
        p.text(
            name,
            R::new(area.x, area.cy() - 10.0, 96.0, 20.0),
            13.5,
            false,
            t.text,
            Align::Left,
        );

        // 中：十六进制原码（现代代码胶囊微标，垂直与水平居中对齐）
        let tag_r = R::new(area.x + 102.0, area.cy() - 9.0, 48.0, 18.0);
        p.round(tag_r, 4.0, t.bg_sunken);
        p.round_stroke(tag_r, 4.0, t.border, 1.0);
        p.text(
            &format!("{src:04X}"),
            tag_r,
            10.5,
            false,
            t.text3,
            Align::Center,
        );

        // 右：当前绑定下拉框
        let dst = R::new(area.right() - 160.0, area.cy() - 15.0, 160.0, 30.0);
        drop_button(p, ui, dst, Drop::ButtonTarget(slot as u8), d);
        if slot + 1 < rows {
            row_rule(p, card, area);
        }
    }
    c.y = card.bottom() + 16.0;

    // 底部操作按钮
    let bw = 160.0;
    let br = R::new(c.x, c.y, bw, 34.0);
    button(
        p,
        ui,
        br,
        crate::tr!("从备份恢复全部按键"),
        false,
        Act::Restore,
    );
    let br2 = R::new(br.right() + 12.0, c.y, bw, 34.0);
    button(p, ui, br2, crate::tr!("导出当前配置"), false, Act::Backup);
    c.y += 34.0;
}

