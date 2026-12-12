//! Minimal Direct2D page renderers (Linear / Apple Notes layout).

use super::fences;
use super::layout::{
    ControlSpec, ITEM_FLOWS, RowSpec, SectionSpec, label_for_str,
    sections_for,
};
use super::painter::Canvas;
use super::state::{
    DEFAULT_RULE_TARGET, InlineEditSpec, SettingsState, UiSessionState, describe_rule,
    format_hotkey_label, rule_templates, search_matches, setting_bool, setting_f32, setting_i64,
    setting_str,
};
use super::style::{
    AnimState, BtnVariant, CARD_RADIUS, CTRL_RADIUS, HitId, HotkeyTarget, Page, mix, with_alpha,
};
use std::time::Instant;

const SECTION_GAP: f32 = 20.0;
const ROW_H: f32 = 44.0;
const SLIDER_H: f32 = 58.0;

pub fn draw_active_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &mut UiSessionState,
    fence_drafts: &mut fences::FenceDrafts,
    tr_lifecycle: &mut fences::options::TransparencyLifecycle,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    y0: f32,
    w: f32,
    focused_edit: Option<&str>,
) -> f32 {
    if !ui.search_query.trim().is_empty() {
        return draw_search_results(c, ui, anim, now, x0, y0, w);
    }

    match ui.active_page {
        Page::General => draw_general_page(c, state, ui, anim, now, x0, y0, w),
        Page::Appearance => draw_appearance_page(c, state, tr_lifecycle, anim, now, x0, y0, w),
        Page::Fences => fences::draw_fences_page(
            c,
            state,
            &ui.selected_fence_id,
            ui.fence_sub_tab,
            fence_drafts,
            edits,
            anim,
            now,
            x0,
            y0,
            w,
            focused_edit,
        ),
        Page::Dock => draw_dock_page(c, state, anim, now, x0, y0, w),
        Page::Widgets => draw_widgets_page(c, state, ui, edits, anim, now, x0, y0, w, focused_edit),
        Page::Tools => draw_tools_page(c, state, ui, anim, now, x0, y0, w),
        Page::Clipboard => draw_clipboard_page(c, state, ui, anim, now, x0, y0, w),
        Page::Layout => draw_layout_page(c, state, ui, edits, anim, now, x0, y0, w, focused_edit),
        Page::About => draw_about_page(c, state, anim, now, x0, y0, w),
    }
}

fn draw_general_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &UiSessionState,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    for (idx, sec) in sections_for(Page::General).iter().enumerate() {
        if sec.rows.first().is_some_and(|r| r.path == "launcher.enabled") {
            y = draw_section_card(c, state, sec, None, anim, now, x0, y, w) - SECTION_GAP + 6.0;
            let search = &state.settings.launcher;
            c.draw_card([x0,y,x0+w,y+ROW_H*2.0], CARD_RADIUS, 0.0);
            c.text([x0+14.0,y,x0+110.0,y+ROW_H],"呼出快捷键",&c.fonts.body,c.pal.text);
            c.draw_hotkey_pill([x0+114.0,y+7.0,x0+w-146.0,y+37.0],
                &format_hotkey_label(&search.hotkey,"未设置"),ui.recording_hotkey==Some(HotkeyTarget::Launcher),false,
                HitId::HotkeyRecord(HotkeyTarget::Launcher),anim,now);
            for (op,label,right) in [("reset","默认",80.0),("clear","清除",14.0)] {
                c.draw_button([x0+w-right-60.0,y+7.0,x0+w-right,y+37.0],label,BtnVariant::Secondary,
                    Some(HitId::HotkeyAction(HotkeyTarget::Launcher,op)),false,anim,now);
            }
            y+=ROW_H;
            c.line([x0+14.0,y],[x0+w-14.0,y],c.pal.divider,1.0);
            let folder=if search.folder.is_empty(){"附加搜索目录"}else{&search.folder};
            c.text([x0+14.0,y,x0+w-166.0,y+ROW_H],folder,&c.fonts.body,c.pal.text);
            c.draw_button([x0+w-158.0,y+7.0,x0+w-80.0,y+37.0],"选择目录",BtnVariant::Secondary,
                Some(HitId::HotkeyAction(HotkeyTarget::Launcher,"folder")),false,anim,now);
            c.draw_button([x0+w-74.0,y+7.0,x0+w-14.0,y+37.0],"移除",BtnVariant::Secondary,
                Some(HitId::HotkeyAction(HotkeyTarget::Launcher,"remove")),search.folder.is_empty(),anim,now);
            y+=ROW_H+SECTION_GAP;
        } else if idx == 2 {
            y = draw_peek_section(c, state, ui, sec, anim, now, x0, y, w);
        } else {
            y = draw_section_card(c, state, sec, None, anim, now, x0, y, w);
        }
    }
    y
}

fn draw_clipboard_controls(
    c: &Canvas<'_>, state: &SettingsState, ui: &UiSessionState,
    anim: &mut AnimState, now: Instant, x0: f32, mut y: f32, w: f32,
) -> f32 {
    y = draw_section_header(c, "记录与呼出", x0, y, w);
    let clip = &state.settings.clipboard;
    c.draw_card([x0, y, x0 + w, y + 4.0 * ROW_H], CARD_RADIUS, 0.0);
    for (path, title, on) in [
        ("clipboard.enabled", "记录剪贴板历史", clip.enabled),
        ("clipboard.paused", "暂停记录", clip.paused),
        ("clipboard.takeWinV", "接管 Win+V", clip.take_win_v),
    ] {
        c.text([x0 + 14.0, y, x0 + w - 66.0, y + ROW_H], title, &c.fonts.body, c.pal.text);
        let t = anim.toggle_value(path, on, now);
        c.draw_toggle(x0 + w - 14.0, y + ROW_H * 0.5, t, Some(HitId::SettingToggle(path.into())), false, anim, now);
        y += ROW_H;
        c.line([x0 + 14.0, y], [x0 + w - 14.0, y], c.pal.divider, 1.0);
    }
    c.text([x0 + 14.0, y, x0 + 116.0, y + ROW_H], "呼出快捷键", &c.fonts.body, c.pal.text);
    c.draw_hotkey_pill([x0 + 120.0, y + 7.0, x0 + w - 82.0, y + 37.0],
        &format_hotkey_label(&clip.hotkey, "未设置"), ui.recording_hotkey == Some(HotkeyTarget::Clipboard),
        false, HitId::HotkeyRecord(HotkeyTarget::Clipboard), anim, now);
    c.draw_button([x0 + w - 74.0, y + 7.0, x0 + w - 14.0, y + 37.0], "清除", BtnVariant::Secondary,
        Some(HitId::HotkeyAction(HotkeyTarget::Clipboard, "clear")), false, anim, now);
    y + ROW_H + SECTION_GAP
}

fn draw_peek_section(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &UiSessionState,
    sec: &SectionSpec,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let peek_label = state
        .peek_hotkey
        .chosen
        .as_ref()
        .map(|h| h.label.as_str())
        .unwrap_or("未设置");
    let presets: Vec<(&str, u32, u32)> = if state.peek_hotkey.presets.is_empty() {
        vec![
            ("Ctrl+Alt+Space", 3, 0x20),
            ("Ctrl+Shift+Space", 6, 0x20),
            ("Win+Alt+Space", 9, 0x20),
        ]
    } else {
        state
            .peek_hotkey
            .presets
            .iter()
            .map(|p| (p.label.as_str(), p.mods, p.vk))
            .collect()
    };

    y = draw_section_header(c, sec.title, x0, y, w);
    let rows_h = sec.rows.len() as f32 * ROW_H;
    let hk_h = 84.0;
    let card_h = rows_h + hk_h;
    c.draw_card([x0, y, x0 + w, y + card_h], CARD_RADIUS, 0.0);

    for (i, row) in sec.rows.iter().enumerate() {
        let ry = y + i as f32 * ROW_H;
        if i > 0 {
            c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
        }
        draw_declarative_row(c, state, row, None, anim, now, x0, ry, w);
    }

    let hy = y + rows_h;
    c.line([x0 + 14.0, hy], [x0 + w - 14.0, hy], c.pal.divider, 1.0);
    c.text([x0 + 14.0, hy + 8.0, x0 + 116.0, hy + 38.0], "快捷键", &c.fonts.body, c.pal.text);
    c.draw_hotkey_pill(
        [x0 + 120.0, hy + 8.0, x0 + w - 82.0, hy + 38.0],
        &format_hotkey_label(peek_label, "未设置"),
        ui.recording_hotkey == Some(HotkeyTarget::Peek),
        false,
        HitId::HotkeyRecord(HotkeyTarget::Peek),
        anim,
        now,
    );
    c.draw_button(
        [x0 + w - 74.0, hy + 8.0, x0 + w - 14.0, hy + 38.0],
        "清除",
        BtnVariant::Secondary,
        Some(HitId::HotkeyAction(HotkeyTarget::Peek, "clear")),
        false,
        anim,
        now,
    );

    let mut px = x0 + 120.0;
    for (lbl, mods, vk) in presets.into_iter().take(4) {
        let pw = (lbl.len() as f32 * 7.2 + 20.0).clamp(80.0, 144.0);
        if px + pw > x0 + w - 14.0 {
            break;
        }
        let active = peek_label.eq_ignore_ascii_case(lbl);
        c.draw_button(
            [px, hy + 46.0, px + pw, hy + 72.0],
            lbl,
            BtnVariant::Pill(active),
            Some(HitId::HotkeyPreset(mods, vk)),
            false,
            anim,
            now,
        );
        px += pw + 8.0;
    }

    y + card_h + SECTION_GAP
}

fn draw_appearance_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    tr_lifecycle: &mut fences::options::TransparencyLifecycle,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let tr = state.settings.background_transparency;
    tr_lifecycle.sync_from_state(tr);
    let override_tr = tr_lifecycle.previewing.then_some(tr_lifecycle.draft as f32);
    for sec in sections_for(Page::Appearance) {
        y = draw_section_card(c, state, sec, override_tr, anim, now, x0, y, w);
    }
    y
}

fn draw_dock_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    for sec in sections_for(Page::Dock) {
        y = draw_section_card(c, state, sec, None, anim, now, x0, y, w);
    }

    let fences: Vec<_> = state.fences.iter().filter(|f| f.kind != "portal").collect();
    let common_ids: Vec<String> = state
        .settings
        .dock
        .common_fence_ids
        .iter()
        .map(ToString::to_string)
        .collect();

    y = draw_section_header(c, if common_ids.is_empty() { "常用应用 · 自动排序" } else { "常用应用 · 所选分区优先" }, x0, y, w);
    c.draw_button(
        [x0 + w - 84.0, y - 32.0, x0 + w, y - 6.0],
        "自动选择",
        BtnVariant::Secondary,
        Some(HitId::SettingButton("dockAutoCommon".into(), "dockAuto".into())),
        fences.is_empty(),
        anim,
        now,
    );

    let grid_rows = fences.len().div_ceil(2).max(1);
    let card_h = if fences.is_empty() {
        ROW_H
    } else {
        grid_rows as f32 * 42.0 + 18.0
    };
    c.draw_card([x0, y, x0 + w, y + card_h], CARD_RADIUS, 0.0);

    if fences.is_empty() {
        c.text([x0 + 14.0, y, x0 + w - 14.0, y + ROW_H], "暂无分区", &c.fonts.body, c.pal.muted);
    } else {
        let gap = 8.0;
        let cw = (w - 28.0 - gap) * 0.5;
        for (i, f) in fences.iter().enumerate() {
            let fid = f.id.as_str();
            let title = if f.title.is_empty() { "未命名" } else { f.title.as_str() };
            let count = f.item_count;
            let checked = common_ids.iter().any(|id| id == fid);
            let col = i % 2;
            let row = i / 2;
            let cx = x0 + 14.0 + col as f32 * (cw + gap);
            let cy = y + 12.0 + row as f32 * 42.0;
            let rr = [cx, cy, cx + cw, cy + 36.0];
            let hit = HitId::DockFenceToggle(fid.to_string());
            let ht = anim.hover_t(&hit, now);
            let fill = if checked {
                mix(c.pal.accent_soft, with_alpha(c.pal.accent, 0.22), ht)
            } else {
                mix(c.pal.card_alt, c.pal.ctrl_hover, ht)
            };
            c.fill_rounded(rr, CTRL_RADIUS, fill);
            c.stroke_rounded(
                rr,
                CTRL_RADIUS,
                if checked { with_alpha(c.pal.accent, 0.55) } else { c.pal.ctrl_border },
                1.0,
            );
            let chk = [rr[0] + 10.0, rr[1] + 10.0, rr[0] + 26.0, rr[1] + 26.0];
            c.fill_rounded(chk, 4.0, if checked { c.pal.accent } else { c.pal.ctrl_bg });
            c.stroke_rounded(chk, 4.0, if checked { c.pal.accent } else { c.pal.toggle_off_border }, 1.0);
            if checked {
                c.text(chk, "\u{E73E}", &c.fonts.icon_sm, c.pal.accent_text);
            }
            c.text([rr[0] + 34.0, rr[1], rr[2] - 34.0, rr[3]], title, &c.fonts.body, c.pal.text);
            c.text(
                [rr[2] - 34.0, rr[1], rr[2] - 10.0, rr[3]],
                &count.to_string(),
                &c.fonts.small_right,
                if checked { c.pal.accent } else { c.pal.subtle_text },
            );
            c.add_hit(rr, hit, true);
        }
    }
    y + card_h + SECTION_GAP
}

fn draw_widgets_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &mut UiSessionState,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
    focused_edit: Option<&str>,
) -> f32 {
    if ui.widget_editor.is_some() {
        return super::widget_options::draw(c, ui, &state.settings.widgets, edits, anim, now, x0, y, w, focused_edit);
    }

    let widgets = &state.widgets;

    y = draw_section_header(c, "在桌面显示", x0, y, w);
    c.draw_button(
        [x0 + w - 90.0, y - 32.0, x0 + w, y - 6.0],
        "立即刷新",
        BtnVariant::Secondary,
        Some(HitId::SettingButton("refreshWidgets".into(), "refreshWidgets".into())),
        false,
        anim,
        now,
    );

    const WIDGETS: &[(&str, &str, &str)] = &[
        ("battery24g", "\u{E83F}", "外设电量"),
    ];
    let cols = 1;
    let row_h = ROW_H;
    let col_w = w / cols as f32;
    let total_rows = WIDGETS.len().div_ceil(cols);
    let picker_h = total_rows as f32 * row_h;
    c.draw_card([x0, y, x0 + w, y + picker_h], CARD_RADIUS, 0.0);
    if cols == 2 {
        c.line([x0 + col_w, y + 10.0], [x0 + col_w, y + picker_h - 10.0], c.pal.divider, 1.0);
    }
    for row_idx in 1..total_rows {
        let ly = y + row_idx as f32 * row_h;
        c.line([x0 + 14.0, ly], [x0 + w - 14.0, ly], c.pal.divider, 1.0);
    }
    for (i, &(kind, glyph, title)) in WIDGETS.iter().enumerate() {
        let left = x0 + (i % cols) as f32 * col_w;
        let top = y + (i / cols) as f32 * row_h;
        let right = left + col_w;
        let active = widgets.iter().any(|item| item.kind == kind);
        let hit = HitId::WidgetToggle(kind.into());
        let ht = anim.hover_t(&hit, now);
        if ht > 0.01 {
            c.fill_rounded(
                [left + 4.0, top + 3.0, right - 4.0, top + row_h - 3.0],
                CTRL_RADIUS,
                with_alpha(c.pal.nav_hover, ht * 1.4),
            );
        }
        c.text([left + 13.0, top, left + 32.0, top + row_h], glyph, &c.fonts.icon_sm, c.pal.muted);
        c.text([left + 40.0, top, right - 60.0, top + row_h], title, &c.fonts.body, c.pal.text);
        let t = anim.toggle_value(&format!("widget_kind:{kind}"), active, now);
        c.draw_toggle(right - 14.0, top + row_h * 0.5, t, None, false, anim, now);
        c.add_hit([left, top, right, top + row_h], hit, true);
    }
    y += picker_h + SECTION_GAP;

    // 2. Placed widgets management (shown when at least one widget is placed)
    if !widgets.is_empty() {
        y = draw_section_header(c, "已放置", x0, y, w);
        let list_h = widgets.len() as f32 * 52.0;
        c.draw_card([x0, y, x0 + w, y + list_h], CARD_RADIUS, 0.0);
        let mut ry = y;
        for (i, item) in widgets.iter().enumerate() {
            if i > 0 {
                c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
            }
            let id = item.id.clone();
            let title = item.title;
            let status = item.status;
            let locked = item.locked;
            let overlapping = item.overlapping_fence;
            let visible = item.visible;
            let text_right = x0 + w - 274.0;
            if visible {
                c.text([x0 + 14.0, ry, text_right, ry + 52.0], title, &c.fonts.body, c.pal.text);
            } else {
                c.text([x0 + 14.0, ry + 5.0, text_right, ry + 27.0], title, &c.fonts.body, c.pal.text);
                c.text([x0 + 14.0, ry + 26.0, text_right, ry + 46.0], status, &c.fonts.small, c.pal.muted);
            }
            c.draw_button(
                [x0 + w - 268.0, ry + 12.0, x0 + w - 216.0, ry + 40.0], "设置",
                BtnVariant::Secondary, Some(HitId::WidgetAction("editWidget".into(), id.clone())), false, anim, now,
            );
            c.draw_button(
                [x0 + w - 208.0, ry + 12.0, x0 + w - 134.0, ry + 40.0],
                "移至空位",
                if overlapping { BtnVariant::Primary } else { BtnVariant::Secondary },
                Some(HitId::WidgetAction("moveWidgetFree".into(), id.clone())),
                locked,
                anim,
                now,
            );
            c.draw_button(
                [x0 + w - 126.0, ry + 12.0, x0 + w - 72.0, ry + 40.0],
                if locked { "解锁" } else { "锁定" },
                BtnVariant::Secondary,
                Some(HitId::WidgetAction("toggleWidgetLock".into(), id.clone())),
                false,
                anim,
                now,
            );
            c.draw_button(
                [x0 + w - 64.0, ry + 12.0, x0 + w - 14.0, ry + 40.0],
                "删除",
                BtnVariant::Danger,
                Some(HitId::WidgetAction("deleteWidget".into(), id)),
                false,
                anim,
                now,
            );
            ry += 52.0;
        }
        y += list_h + SECTION_GAP;
    }

    // 3. Declarative polling, appearance, maximize-pause, Dock mode, and fence-overlap cards
    for sec in sections_for(Page::Widgets) {
        y = draw_section_card(c, state, sec, None, anim, now, x0, y, w);
    }

    // 4. Weather default city card (unified searchable combobox)
    y = draw_section_header(c, "天气", x0, y, w);
    c.draw_card([x0, y, x0 + w, y + ROW_H], CARD_RADIUS, 0.0);
    let combo_w = (w * 0.44).clamp(210.0, 260.0);
    let right = x0 + w - 14.0;
    c.text(
        [x0 + 14.0, y, right - combo_w - 12.0, y + ROW_H],
        "默认城市",
        &c.fonts.body,
        c.pal.text,
    );
    let city_box = [right - combo_w, y + 7.0, right, y + 37.0];
    let city_open = matches!(
        ui.dropdown.as_ref().map(|d| &d.on_select),
        Some(super::state::DropdownAction::PickCity(active)) if active == super::city_picker::DEFAULT_INPUT
    );
    ui.city_field_rect = Some((super::city_picker::DEFAULT_INPUT, city_box));
    let edit_rect = c.draw_city_combobox(
        city_box,
        super::city_picker::DEFAULT_INPUT,
        focused_edit == Some(super::city_picker::DEFAULT_INPUT),
        city_open,
        anim,
        now,
    );
    edits.push(InlineEditSpec {
        id: super::city_picker::DEFAULT_INPUT.into(),
        rect_dips: edit_rect,
        text: ui.weather_city_draft.city.clone(),
        placeholder: "请选择城市",
        numeric: false,
    });

    y + ROW_H + SECTION_GAP
}

fn draw_tools_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &UiSessionState,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let tools = &state.settings.tools;
    let enabled = tools.capture_enabled;
    let print_scr = tools.print_screen;
    let cap_hk = tools.capture_hotkey.as_str();

    y = draw_section_header(c, "截图", x0, y, w);
    c.draw_button(
        [x0 + w - 90.0, y - 32.0, x0 + w, y - 6.0],
        "立即截图",
        BtnVariant::Primary,
        Some(HitId::SettingButton("captureNow".into(), "captureNow".into())),
        !enabled,
        anim,
        now,
    );

    let card_h = ROW_H * 3.0;
    c.draw_card([x0, y, x0 + w, y + card_h], CARD_RADIUS, 0.0);
    for (i, (path, title, on, disabled)) in [
        ("tools.captureEnabled", "启用截图", enabled, false),
        ("tools.printScreen", "接管 PrintScreen", print_scr, !enabled),
    ]
    .iter()
    .enumerate()
    {
        let ry = y + i as f32 * ROW_H;
        if i > 0 {
            c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
        }
        let label_fg = if *disabled { with_alpha(c.pal.text, 0.45) } else { c.pal.text };
        c.text([x0 + 14.0, ry, x0 + w - 66.0, ry + ROW_H], title, &c.fonts.body, label_fg);
        let t = anim.toggle_value(path, *on, now);
        c.draw_toggle(x0 + w - 14.0, ry + ROW_H * 0.5, t, Some(HitId::SettingToggle((*path).into())), *disabled, anim, now);
    }

    let hy = y + ROW_H * 2.0;
    c.line([x0 + 14.0, hy], [x0 + w - 14.0, hy], c.pal.divider, 1.0);
    let hk_fg = if !enabled { with_alpha(c.pal.text, 0.45) } else { c.pal.text };
    c.text([x0 + 14.0, hy, x0 + 116.0, hy + ROW_H], "快捷键", &c.fonts.body, hk_fg);
    c.draw_hotkey_pill(
        [x0 + 120.0, hy + 7.0, x0 + w - 134.0, hy + 37.0],
        &format_hotkey_label(cap_hk, "未设置"),
        ui.recording_hotkey == Some(HotkeyTarget::ToolsCapture),
        !enabled,
        HitId::HotkeyRecord(HotkeyTarget::ToolsCapture),
        anim,
        now,
    );
    c.draw_button(
        [x0 + w - 126.0, hy + 7.0, x0 + w - 74.0, hy + 37.0],
        "清除",
        BtnVariant::Secondary,
        Some(HitId::HotkeyAction(HotkeyTarget::ToolsCapture, "clear")),
        !enabled,
        anim,
        now,
    );
    c.draw_button(
        [x0 + w - 66.0, hy + 7.0, x0 + w - 14.0, hy + 37.0],
        "重置",
        BtnVariant::Secondary,
        Some(HitId::HotkeyAction(HotkeyTarget::ToolsCapture, "reset")),
        !enabled,
        anim,
        now,
    );
    y + card_h + SECTION_GAP
}

fn draw_clipboard_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &UiSessionState,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    y = draw_clipboard_controls(c, state, ui, anim, now, x0, y, w);
    for section in sections_for(Page::Clipboard) {
        y = draw_section_card(c, state, section, None, anim, now, x0, y, w);
    }
    y = draw_section_header(c, "不记录的应用", x0, y, w);
    let paths = &state.settings.clipboard.excluded_apps;
    let bottom = y + (paths.len() as f32 + 1.0) * ROW_H;
    c.draw_card([x0, y, x0 + w, bottom], CARD_RADIUS, 0.0);
    if paths.is_empty() {
        c.text([x0 + 14.0, y, x0 + w - 120.0, y + ROW_H], "未排除应用", &c.fonts.body, c.pal.muted);
    }
    c.draw_button([x0 + w - 104.0, y + 7.0, x0 + w - 14.0, y + 37.0], "添加应用", BtnVariant::Secondary,
        Some(HitId::SettingButton("clipboardAddExclusion".into(), String::new())), false, anim, now);
    for path in paths {
        y += ROW_H;
        c.line([x0 + 14.0, y], [x0 + w - 14.0, y], c.pal.divider, 1.0);
        let name = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path);
        let right = x0 + w - 83.0;
        c.text([x0 + 14.0, y + 2.0, right, y + 24.0], name, &c.fonts.body, c.pal.text);
        if name != path {
            c.text([x0 + 14.0, y + 22.0, right, y + 42.0], path, &c.fonts.small, c.pal.muted);
        }
        c.draw_button([x0 + w - 72.0, y + 7.0, x0 + w - 14.0, y + 37.0], "移除", BtnVariant::Secondary,
            Some(HitId::SettingButton("clipboardRemoveExclusion".into(), path.clone())), false, anim, now);
    }
    y = draw_section_header(c, "剪贴板备份", x0, bottom + SECTION_GAP, w);
    c.draw_card([x0, y, x0 + w, y + ROW_H], CARD_RADIUS, 0.0);
    c.text([x0 + 14.0, y, x0 + w - 180.0, y + ROW_H], ".cbx 备份（未加密）", &c.fonts.body, c.pal.text);
    for (offset, action, label) in [(170.0, "clipboardExport", "导出"), (88.0, "clipboardImport", "导入")] {
        c.draw_button([x0 + w - offset, y + 7.0, x0 + w - offset + 74.0, y + 37.0], label, BtnVariant::Secondary,
            Some(HitId::SettingButton(action.into(), String::new())), false, anim, now);
    }
    y + ROW_H + SECTION_GAP
}

fn draw_layout_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &UiSessionState,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
    focused_edit: Option<&str>,
) -> f32 {
    // 1. Arrange & Snapping Card
    y = draw_section_header(c, "排列与吸附", x0, y, w);
    c.draw_button(
        [x0 + w - 90.0, y - 32.0, x0 + w, y - 6.0],
        "对齐分区",
        BtnVariant::Primary,
        Some(HitId::SettingButton("packFences".into(), "packFences".into())),
        false,
        anim,
        now,
    );
    let flow = setting_str(&state.settings, "itemFlow");
    let arr_fences = setting_bool(&state.settings, "autoArrangeFences");
    let arr_desktop = setting_bool(&state.settings, "autoArrangeDesktop");
    let snap_drop = setting_bool(&state.settings, "snapDroppedIcons");
    let snap_on = setting_bool(&state.settings, "snapping.enabled");
    let snap_gap = setting_f32(&state.settings, "snapping.gapPx");

    let card1_h = ROW_H * 5.0 + SLIDER_H;
    c.draw_card([x0, y, x0 + w, y + card1_h], CARD_RADIUS, 0.0);
    c.text([x0 + 14.0, y, x0 + w - 180.0, y + ROW_H], "排列方向", &c.fonts.body, c.pal.text);
    c.draw_combo(
        [x0 + w - 170.0, y + 7.0, x0 + w - 14.0, y + 37.0],
        label_for_str(ITEM_FLOWS, flow),
        HitId::SettingCombo("itemFlow".into()),
        false,
        anim,
        now,
    );

    for (i, (path, title, on)) in [
        ("autoArrangeFences", "分区自动排列", arr_fences),
        ("autoArrangeDesktop", "桌面自动排列", arr_desktop),
        ("snapDroppedIcons", "拖拽对齐网格", snap_drop),
        ("snapping.enabled", "边缘吸附", snap_on),
    ]
    .iter()
    .enumerate()
    {
        let ry = y + (i + 1) as f32 * ROW_H;
        c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
        c.text([x0 + 14.0, ry, x0 + w - 66.0, ry + ROW_H], title, &c.fonts.body, c.pal.text);
        let t = anim.toggle_value(path, *on, now);
        c.draw_toggle(x0 + w - 14.0, ry + ROW_H * 0.5, t, Some(HitId::SettingToggle((*path).into())), false, anim, now);
    }

    let sy = y + ROW_H * 5.0;
    c.line([x0 + 14.0, sy], [x0 + w - 14.0, sy], c.pal.divider, 1.0);
    c.text([x0 + 14.0, sy + 8.0, x0 + w - 80.0, sy + 28.0], "吸附间距", &c.fonts.body, if snap_on { c.pal.text } else { c.pal.subtle_text });
    c.text([x0 + w - 80.0, sy + 8.0, x0 + w - 14.0, sy + 28.0], &format!("{snap_gap:.0} px"), &c.fonts.small_right, if snap_on { c.pal.muted } else { c.pal.subtle_text });
    c.draw_slider(
        [x0 + 14.0, sy + 30.0, x0 + w - 14.0, sy + 52.0],
        0.0,
        48.0,
        snap_gap,
        HitId::SettingSlider("snapping.gapPx".into()),
        !snap_on,
        anim,
        now,
    );
    y += card1_h + SECTION_GAP;

    // 2. Auto-Sorting Rules Card
    y = draw_section_header(c, "自动分类规则", x0, y, w);
    c.draw_button(
        [x0 + w - 90.0, y - 32.0, x0 + w, y - 6.0],
        "应用规则",
        BtnVariant::Primary,
        Some(HitId::SettingButton("applyRules".into(), "applyRules".into())),
        false,
        anim,
        now,
    );
    let parsed_rules = &state.rules;
    let fences = &state.fences;
    let templates = rule_templates();
    let columns = (((w - 28.0 + 8.0) / 92.0) as usize).clamp(1, templates.len());
    let template_rows = templates.len().div_ceil(columns);
    let template_h = template_rows as f32 * 36.0 + 16.0;
    let stacked_form = w < 540.0;
    let form_h = if stacked_form { 92.0 } else { 54.0 };
    let rule_rows_h = if parsed_rules.list.is_empty() {
        ROW_H
    } else {
        parsed_rules.list.len() as f32 * 48.0
    };
    let rules_h = ROW_H + template_h + form_h + rule_rows_h;
    c.draw_card([x0, y, x0 + w, y + rules_h], CARD_RADIUS, 0.0);

    c.text([x0 + 14.0, y, x0 + w - 66.0, y + ROW_H], "新增文件自动归类", &c.fonts.body, c.pal.text);
    let kt = anim.toggle_value("rules.keepUpdated", parsed_rules.keep_updated, now);
    c.draw_toggle(x0 + w - 14.0, y + ROW_H * 0.5, kt, Some(HitId::SettingToggle("rules.keepUpdated".into())), false, anim, now);

    // Templates
    let tpl_top = y + ROW_H;
    c.line([x0 + 14.0, tpl_top], [x0 + w - 14.0, tpl_top], c.pal.divider, 1.0);
    let tw = (w - 28.0 - (columns - 1) as f32 * 8.0) / columns as f32;
    for (i, (key, title)) in templates.iter().enumerate() {
        let tx = x0 + 14.0 + (i % columns) as f32 * (tw + 8.0);
        let ty = tpl_top + 10.0 + (i / columns) as f32 * 36.0;
        let exists = parsed_rules.list.iter().any(|r| r.template.as_deref() == Some(*key));
        let label = if exists { title.clone() } else { format!("+ {title}") };
        c.draw_button(
            [tx, ty, tx + tw, ty + 28.0],
            &label,
            BtnVariant::Pill(exists),
            Some(HitId::RuleTemplate((*key).into())),
            false,
            anim,
            now,
        );
    }

    // Inline custom rule form
    let form_top = tpl_top + template_h;
    c.line([x0 + 14.0, form_top], [x0 + w - 14.0, form_top], c.pal.divider, 1.0);
    let field_y = form_top + 12.0;
    let action_y = if stacked_form { field_y + 38.0 } else { field_y };
    let f1 = [x0 + 14.0, field_y, x0 + 138.0, field_y + 30.0];
    let pattern_right = x0 + w - if stacked_form { 14.0 } else { 226.0 };
    let f2 = [x0 + 146.0, field_y, pattern_right, field_y + 30.0];
    let target_left = if stacked_form { x0 + 14.0 } else { x0 + w - 218.0 };
    let f_tgt = [target_left, action_y, x0 + w - 82.0, action_y + 30.0];
    c.draw_input_frame(f1, focused_edit == Some("rule_name"));
    c.draw_input_frame(f2, focused_edit == Some("rule_pattern"));
    edits.push(InlineEditSpec { id: "rule_name".into(), rect_dips: f1, text: ui.rule_name_draft.clone(), placeholder: "规则名称", numeric: false });
    edits.push(InlineEditSpec { id: "rule_pattern".into(), rect_dips: f2, text: ui.rule_pattern_draft.clone(), placeholder: "扩展名，如 .pdf", numeric: false });
    let tgt_title = fences
        .iter()
        .find(|f| f.id == ui.rule_target_id)
        .map(|f| f.title.as_str())
        .unwrap_or(DEFAULT_RULE_TARGET);
    c.draw_combo(f_tgt, tgt_title, HitId::SettingCombo("ruleTargetFence".into()), false, anim, now);
    c.draw_button(
        [x0 + w - 74.0, action_y, x0 + w - 14.0, action_y + 30.0],
        "添加",
        BtnVariant::Primary,
        Some(HitId::SettingButton("addCustomRule".into(), "addRule".into())),
        false,
        anim,
        now,
    );

    // Rules list
    let mut ry = form_top + form_h;
    c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
    if parsed_rules.list.is_empty() {
        c.text([x0 + 14.0, ry, x0 + w - 14.0, ry + ROW_H], "暂无规则", &c.fonts.body, c.pal.muted);
    } else {
        for (i, rule) in parsed_rules.list.iter().enumerate() {
            if i > 0 {
                c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
            }
            let desc = describe_rule(rule, fences);
            let t = anim.toggle_value(&format!("rule:{i}"), rule.enabled, now);
            let text_width = w - 200.0;
            let name = if rule.name.trim().is_empty() { "未命名规则" } else { rule.name.trim() };
            let name = pecofence_render::text::fit_width(name, &c.fonts.body, text_width);
            let desc = pecofence_render::text::fit_width(&desc, &c.fonts.small, text_width);
            c.text([x0 + 14.0, ry + 5.0, x0 + 14.0 + text_width, ry + 24.0], &name, &c.fonts.body, c.pal.text);
            c.text([x0 + 14.0, ry + 24.0, x0 + 14.0 + text_width, ry + 42.0], &desc, &c.fonts.small, c.pal.muted);
            c.draw_toggle(x0 + w - 140.0, ry + 24.0, t, Some(HitId::RuleToggle(i)), false, anim, now);
            c.draw_button([x0 + w - 126.0, ry + 11.0, x0 + w - 98.0, ry + 37.0], "↑", BtnVariant::Secondary, Some(HitId::RuleMove(i, -1)), i == 0, anim, now);
            c.draw_button([x0 + w - 92.0, ry + 11.0, x0 + w - 64.0, ry + 37.0], "↓", BtnVariant::Secondary, Some(HitId::RuleMove(i, 1)), i + 1 == parsed_rules.list.len(), anim, now);
            c.draw_button([x0 + w - 58.0, ry + 11.0, x0 + w - 14.0, ry + 37.0], "×", BtnVariant::Danger, Some(HitId::RuleDelete(i)), false, anim, now);
            ry += 48.0;
        }
    }
    y += rules_h + SECTION_GAP;

    // 3. Snapshots & Multi-monitor Swap Card
    y = draw_section_header(c, "快照与多屏", x0, y, w);
    let snapshots = &state.snapshots;
    let monitors = &state.monitors;
    let stacked_monitors = w < 580.0;
    let mon_h = if monitors.len() < 2 { 0.0 } else if stacked_monitors { 92.0 } else { 54.0 };
    let snap_rows_h = snapshots.len() as f32 * 48.0;
    let card3_h = 54.0 + snap_rows_h + mon_h;
    c.draw_card([x0, y, x0 + w, y + card3_h], CARD_RADIUS, 0.0);

    let sbox = [x0 + 14.0, y + 12.0, x0 + w - 112.0, y + 42.0];
    c.draw_input_frame(sbox, focused_edit == Some("snapshot_name"));
    edits.push(InlineEditSpec { id: "snapshot_name".into(), rect_dips: sbox, text: ui.snapshot_name_draft.clone(), placeholder: "快照名称", numeric: false });
    c.draw_button([x0 + w - 104.0, y + 12.0, x0 + w - 14.0, y + 42.0], "保存快照", BtnVariant::Primary, Some(HitId::SettingButton("saveSnapshot".into(), "saveSnap".into())), false, anim, now);

    let mut sy = y + 54.0;
    for snap in snapshots {
        c.line([x0 + 14.0, sy], [x0 + w - 14.0, sy], c.pal.divider, 1.0);
        let sname = if snap.name.is_empty() { "快照" } else { snap.name.as_str() };
        c.text([x0 + 14.0, sy + 5.0, x0 + w - 148.0, sy + 24.0], sname, &c.fonts.body, c.pal.text);
        c.text([x0 + 14.0, sy + 24.0, x0 + w - 148.0, sy + 42.0], &format!("{} · {} 分区", snap.date, snap.fence_count), &c.fonts.small, c.pal.muted);
        c.draw_button([x0 + w - 138.0, sy + 10.0, x0 + w - 78.0, sy + 38.0], "恢复", BtnVariant::Secondary, Some(HitId::SnapshotRestore(snap.id.clone())), false, anim, now);
        c.draw_button([x0 + w - 70.0, sy + 10.0, x0 + w - 14.0, sy + 38.0], "删除", BtnVariant::Danger, Some(HitId::SnapshotDelete(snap.id.clone())), false, anim, now);
        sy += 48.0;
    }

    if monitors.len() >= 2 {
        c.line([x0 + 14.0, sy], [x0 + w - 14.0, sy], c.pal.divider, 1.0);
        let la = monitors.get(ui.swap_monitor_a).map(|m| m.label.as_str()).unwrap_or("显示器 1");
        let lb = monitors.get(ui.swap_monitor_b).map(|m| m.label.as_str()).unwrap_or("显示器 2");
        c.text([x0 + 14.0, sy + 12.0, x0 + 96.0, sy + 42.0], "双屏互换", &c.fonts.body, c.pal.text);
        let (left, right, picker_y) = if stacked_monitors {
            (x0 + 14.0, x0 + w - 14.0, sy + 50.0)
        } else {
            (x0 + 100.0, x0 + w - 92.0, sy + 12.0)
        };
        let split = (left + right) * 0.5;
        c.draw_combo([left, picker_y, split - 4.0, picker_y + 30.0], la, HitId::SettingCombo("swapMonitorA".into()), false, anim, now);
        c.draw_combo([split + 4.0, picker_y, right, picker_y + 30.0], lb, HitId::SettingCombo("swapMonitorB".into()), false, anim, now);
        c.draw_button([x0 + w - 82.0, sy + 12.0, x0 + w - 14.0, sy + 42.0], "互换", BtnVariant::Primary, Some(HitId::SettingButton("swapMonitors".into(), "swapMon".into())), false, anim, now);
    }
    y += card3_h + SECTION_GAP;

    // 4. Config & Backups Card
    y = draw_section_header(c, "配置与备份", x0, y, w);
    let backups = &state.backups;
    let bk_rows_h = backups.len().min(5) as f32 * 40.0;
    let card4_h = 54.0 + bk_rows_h;
    c.draw_card([x0, y, x0 + w, y + card4_h], CARD_RADIUS, 0.0);
    let bw = ((w - 44.0) / 3.0).max(96.0);
    c.draw_button([x0 + 14.0, y + 12.0, x0 + 14.0 + bw, y + 42.0], "导出配置", BtnVariant::Secondary, Some(HitId::SettingButton("exportConfig".into(), "expCfg".into())), false, anim, now);
    c.draw_button([x0 + 22.0 + bw, y + 12.0, x0 + 22.0 + bw * 2.0, y + 42.0], "导入配置", BtnVariant::Secondary, Some(HitId::SettingButton("importConfig".into(), "impCfg".into())), false, anim, now);
    c.draw_button([x0 + 30.0 + bw * 2.0, y + 12.0, x0 + w - 14.0, y + 42.0], "配置目录", BtnVariant::Secondary, Some(HitId::SettingButton("openConfigFolder".into(), "openCfg".into())), false, anim, now);

    let mut by = y + 54.0;
    for bk in backups.iter().take(5) {
        c.line([x0 + 14.0, by], [x0 + w - 14.0, by], c.pal.divider, 1.0);
        let bname = if bk.name.is_empty() { "backup" } else { bk.name.as_str() };
        c.text([x0 + 14.0, by, x0 + w - 94.0, by + 40.0], bname, &c.fonts.body, c.pal.text);
        c.draw_button([x0 + w - 82.0, by + 6.0, x0 + w - 14.0, by + 34.0], "恢复", BtnVariant::Secondary, Some(HitId::BackupRestore(bk.path.clone())), false, anim, now);
        by += 40.0;
    }

    y + card4_h + SECTION_GAP
}

fn draw_about_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let ver = state.version;
    let mem = state.memory_mb;
    let fence_n = state.fences.len();
    let item_n = state.item_count;
    let cfg_path = state.config_path.as_str();
    let desktop_hidden = state.desktop_icons_hidden;

    // 1. Minimal identity + metrics + config path card
    let h1 = 104.0;
    c.draw_card([x0, y, x0 + w, y + h1], CARD_RADIUS, 0.0);
    c.text([x0 + 16.0, y + 12.0, x0 + 130.0, y + 34.0], "ClearDesk", &c.fonts.brand, c.pal.text);
    c.text([x0 + 114.0, y + 13.0, x0 + w - 180.0, y + 34.0], &format!("v{ver}"), &c.fonts.small, c.pal.muted);
    c.text(
        [x0 + w - 210.0, y + 12.0, x0 + w - 16.0, y + 34.0],
        &format!("{fence_n} 分区 · {item_n} 项 · {mem} MB"),
        &c.fonts.small_right,
        c.pal.muted,
    );
    c.line([x0 + 14.0, y + 50.0], [x0 + w - 14.0, y + 50.0], c.pal.divider, 1.0);
    c.text([x0 + 16.0, y + 56.0, x0 + w - 114.0, y + 96.0], cfg_path, &c.fonts.small, c.pal.muted);
    c.draw_button(
        [x0 + w - 102.0, y + 61.0, x0 + w - 14.0, y + 91.0],
        "打开目录",
        BtnVariant::Secondary,
        Some(HitId::SettingButton("openConfigFolder".into(), "openCfg".into())),
        false,
        anim,
        now,
    );
    y += h1 + SECTION_GAP;

    // 2. Desktop icon recovery row
    y = draw_section_header(c, "桌面图标", x0, y, w);
    c.draw_card([x0, y, x0 + w, y + ROW_H], CARD_RADIUS, 0.0);
    c.text([x0 + 14.0, y, x0 + w - 190.0, y + ROW_H], "系统桌面图标", &c.fonts.body, c.pal.text);
    if desktop_hidden {
        c.text([x0 + w - 210.0, y, x0 + w - 116.0, y + ROW_H], "已托管", &c.fonts.small_right, c.pal.muted);
    }
    c.draw_button(
        [x0 + w - 104.0, y + 7.0, x0 + w - 14.0, y + 37.0],
        "恢复显示",
        BtnVariant::Secondary,
        Some(HitId::SettingButton("repairIcons".into(), "repairIcons".into())),
        false,
        anim,
        now,
    );
    y += ROW_H + SECTION_GAP;

    // 3. Concise reference sheet (no walls of prose, no accordions)
    y = draw_section_header(c, "快捷操作", x0, y, w);
    let cheats = [
        ("收纳图标", "拖入任意分区"),
        ("合并标签", "拖至另一分区标题栏"),
        ("收起 / 展开", "双击分区标题栏"),
        ("全局速览", "按速览快捷键"),
    ];
    let h3 = cheats.len() as f32 * ROW_H;
    c.draw_card([x0, y, x0 + w, y + h3], CARD_RADIUS, 0.0);
    for (i, (action, gesture)) in cheats.iter().enumerate() {
        let ry = y + i as f32 * ROW_H;
        if i > 0 {
            c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
        }
        c.text([x0 + 14.0, ry, x0 + w * 0.45, ry + ROW_H], action, &c.fonts.body, c.pal.text);
        c.text([x0 + w * 0.45, ry, x0 + w - 14.0, ry + ROW_H], gesture, &c.fonts.small_right, c.pal.muted);
    }

    y + h3 + SECTION_GAP
}

fn draw_search_results(
    c: &Canvas<'_>,
    ui: &UiSessionState,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    y: f32,
    w: f32,
) -> f32 {
    let matches = search_matches(&ui.search_query);
    if matches.is_empty() {
        c.draw_card([x0, y, x0 + w, y + ROW_H], CARD_RADIUS, 0.0);
        c.text([x0 + 14.0, y, x0 + w - 14.0, y + ROW_H], "无匹配项", &c.fonts.body, c.pal.muted);
        return y + ROW_H + SECTION_GAP;
    }
    let card_h = matches.len() as f32 * ROW_H;
    c.draw_card([x0, y, x0 + w, y + card_h], CARD_RADIUS, 0.0);
    for (i, item) in matches.iter().enumerate() {
        let ry = y + i as f32 * ROW_H;
        if i > 0 {
            c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
        }
        let hit = HitId::SearchJump(item.page, item.anchor.clone());
        let ht = anim.hover_t(&hit, now);
        if ht > 0.01 {
            c.fill_rounded([x0 + 4.0, ry + 3.0, x0 + w - 4.0, ry + ROW_H - 3.0], CTRL_RADIUS, with_alpha(c.pal.nav_hover, ht * 1.4));
        }
        c.text([x0 + 14.0, ry, x0 + w - 110.0, ry + ROW_H], item.title, &c.fonts.body, c.pal.text);
        c.text([x0 + w - 110.0, ry, x0 + w - 30.0, ry + ROW_H], item.page.title(), &c.fonts.small_right, c.pal.muted);
        c.text([x0 + w - 28.0, ry, x0 + w - 10.0, ry + ROW_H], "\u{E76C}", &c.fonts.icon_sm, c.pal.subtle_text);
        c.add_hit([x0, ry, x0 + w, ry + ROW_H], hit, true);
    }
    y + card_h + SECTION_GAP
}

pub fn draw_section_header(c: &Canvas<'_>, title: &str, x: f32, y: f32, w: f32) -> f32 {
    c.text([x + 2.0, y, x + w, y + 24.0], title, &c.fonts.section, c.pal.muted);
    y + 28.0
}

fn draw_section_card(
    c: &Canvas<'_>,
    state: &SettingsState,
    sec: &SectionSpec,
    override_tr: Option<f32>,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    y = draw_section_header(c, sec.title, x0, y, w);
    let mut card_h = 0.0;
    for row in sec.rows {
        card_h += match row.control {
            ControlSpec::Slider { .. } => SLIDER_H,
            _ => ROW_H,
        };
    }
    c.draw_card([x0, y, x0 + w, y + card_h], CARD_RADIUS, 0.0);

    let mut ry = y;
    for (i, row) in sec.rows.iter().enumerate() {
        let rh = match row.control {
            ControlSpec::Slider { .. } => SLIDER_H,
            _ => ROW_H,
        };
        if i > 0 {
            c.line([x0 + 14.0, ry], [x0 + w - 14.0, ry], c.pal.divider, 1.0);
        }
        draw_declarative_row(c, state, row, override_tr, anim, now, x0, ry, w);
        ry += rh;
    }
    y + card_h + SECTION_GAP
}

fn draw_declarative_row(
    c: &Canvas<'_>,
    state: &SettingsState,
    row: &RowSpec,
    override_tr: Option<f32>,
    anim: &mut AnimState,
    now: Instant,
    x: f32,
    y: f32,
    w: f32,
) {
    match row.control {
        ControlSpec::Toggle => {
            c.text([x + 14.0, y, x + w - 66.0, y + ROW_H], row.title, &c.fonts.body, c.pal.text);
            let val = setting_bool(&state.settings, row.path);
            let t = anim.toggle_value(row.path, val, now);
            c.draw_toggle(
                x + w - 14.0,
                y + ROW_H * 0.5,
                t,
                Some(HitId::SettingToggle(row.path.to_string())),
                false,
                anim,
                now,
            );
        }
        ControlSpec::Combo(opts) => {
            c.text([x + 14.0, y, x + w - 180.0, y + ROW_H], row.title, &c.fonts.body, c.pal.text);
            let cur = setting_str(&state.settings, row.path);
            c.draw_combo(
                [x + w - 170.0, y + 7.0, x + w - 14.0, y + 37.0],
                label_for_str(opts, cur),
                HitId::SettingCombo(row.path.to_string()),
                false,
                anim,
                now,
            );
        }
        ControlSpec::IntCombo(opts) => {
            c.text([x + 14.0, y, x + w - 180.0, y + ROW_H], row.title, &c.fonts.body, c.pal.text);
            let cur = setting_i64(&state.settings, row.path);
            let fallback = format!("{cur}");
            let label = opts
                .iter()
                .find(|(k, _)| *k == cur)
                .map(|(_, l)| *l)
                .unwrap_or(fallback.as_str());
            c.draw_combo(
                [x + w - 170.0, y + 7.0, x + w - 14.0, y + 37.0],
                label,
                HitId::SettingCombo(row.path.to_string()),
                false,
                anim,
                now,
            );
        }
        ControlSpec::Slider { min, max, suffix, .. } => {
            let val = if row.path == "backgroundTransparency" {
                override_tr.unwrap_or_else(|| setting_f32(&state.settings, row.path))
            } else {
                setting_f32(&state.settings, row.path)
            };
            c.text([x + 14.0, y + 8.0, x + w - 80.0, y + 28.0], row.title, &c.fonts.body, c.pal.text);
            c.text(
                [x + w - 80.0, y + 8.0, x + w - 14.0, y + 28.0],
                &format!("{val:.0}{suffix}"),
                &c.fonts.small_right,
                c.pal.muted,
            );
            c.draw_slider(
                [x + 14.0, y + 30.0, x + w - 14.0, y + 52.0],
                min,
                max,
                val,
                HitId::SettingSlider(row.path.to_string()),
                false,
                anim,
                now,
            );
        }
    }
}
