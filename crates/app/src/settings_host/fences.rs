//! Clean Direct2D Fences management page and per-fence inspector.

pub mod options;

use super::painter::Canvas;
use super::state::{FenceViewState, InlineEditSpec, SettingsState, setting_f32};
use super::style::{
    AnimState, BtnVariant, CARD_RADIUS, CTRL_RADIUS, FenceSubTab, HitId, mix,
};
use serde_json::{Value, json};
use std::time::Instant;

const ROW_H: f32 = 44.0;

#[derive(Clone, Debug, Default)]
pub struct FenceDrafts {
    pub fence_id: String,
    pub title: String,
    pub x: String,
    pub y: String,
    pub w: String,
    pub h: String,
    pub tint_hex: String,
    pub dirty_title: bool,
    pub dirty_bounds: bool,
}

const DEFAULT_TINT_PALETTE: &[&str] = &[
    "#E74856", "#F7630C", "#FFB900", "#10893E", "#00B7C3", "#0078D4", "#8764B8", "#E3008C",
    "#7A7574",
];

pub fn fence_combo_options(prop: &str) -> &'static [(&'static str, &'static str)] {
    match prop {
        "layout" => &[("icons", "图标"), ("list", "列表"), ("details", "详细信息")],
        "iconSize" => &[("32", "32 px"), ("48", "48 px"), ("64", "64 px"), ("96", "96 px")],
        "spacing" => &[("compact", "紧凑"), ("normal", "标准"), ("loose", "宽松")],
        "titleSize" => &[("small", "小号"), ("normal", "标准"), ("large", "大号"), ("extraLarge", "特大")],
        "titleColor" => &[("theme", "跟随主题"), ("tint", "跟随色调"), ("white", "白色"), ("black", "黑色")],
        "titleOnHover" => &[("default", "跟随全局"), ("hover", "仅悬停"), ("always", "始终显示")],
        "sort" => &[
            ("manual", "手动"),
            ("name", "名称"),
            ("type", "类型"),
            ("date", "修改日期"),
            ("size", "大小"),
            ("openCount", "打开频率"),
        ],
        _ => &[],
    }
}

pub fn fence_combo_label(prop: &str, value: &str) -> &'static str {
    let opts = fence_combo_options(prop);
    opts.iter()
        .find(|(k, _)| *k == value)
        .or_else(|| opts.first())
        .map(|(_, label)| *label)
        .unwrap_or("")
}

impl FenceDrafts {
    pub fn sync_for(&mut self, fence: &FenceViewState) {
        let switched = self.fence_id != fence.id;
        if switched {
            self.fence_id = fence.id.clone();
            self.dirty_title = false;
            self.dirty_bounds = false;
        }
        if switched || !self.dirty_title {
            self.title = fence.title.clone();
        }
        if switched || !self.dirty_bounds {
            let r = fence.rect;
            self.x = r.left.to_string();
            self.y = r.top.to_string();
            self.w = (r.right - r.left).max(0).to_string();
            self.h = (r.bottom - r.top).max(0).to_string();
        }
        if switched {
            let raw = fence.tint.as_deref().unwrap_or("").trim();
            let bare = raw.trim_start_matches('#');
            self.tint_hex = if bare.len() == 6 {
                format!("#{}", bare.to_ascii_uppercase())
            } else {
                raw.to_string()
            };
        }
    }
}

pub fn selected_fence<'a>(state: &'a SettingsState, selected_id: &str) -> Option<&'a FenceViewState> {
    state
        .fences
        .iter()
        .find(|f| f.id == selected_id)
        .or_else(|| state.fences.first())
}

pub fn draw_fences_page(
    c: &Canvas<'_>,
    state: &SettingsState,
    selected_id: &str,
    sub_tab: FenceSubTab,
    drafts: &mut FenceDrafts,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    x0: f32,
    y_start: f32,
    w: f32,
    focused_edit: Option<&str>,
) -> f32 {
    let mut y = y_start;

    // 1. Borderless top action strip
    let btn_specs = [
        ("newFence", "+ 新建分区", BtnVariant::Primary),
        ("newFolderPortal", "文件夹映射", BtnVariant::Secondary),
        ("newAndroidFolder", "大文件夹", BtnVariant::Secondary),
        ("packFences", "整理排版", BtnVariant::Secondary),
    ];
    let gap = 8.0;
    let bw = ((w - gap * 3.0) / 4.0).max(86.0);
    for (i, (act, label, var)) in btn_specs.iter().enumerate() {
        let bx = x0 + i as f32 * (bw + gap);
        let hit = HitId::FenceAction((*act).to_string(), (*act).to_string());
        c.draw_button([bx, y, bx + bw, y + 32.0], label, *var, Some(hit), false, anim, now);
    }
    y += 46.0;

    let Some(cur) = selected_fence(state, selected_id) else {
        return draw_empty_fences(c, x0, y, w);
    };
    let fences = &state.fences;
    drafts.sync_for(cur);
    let cur_id = drafts.fence_id.clone();

    // 2. Clean Apple Notes / Linear 2-column split
    let list_w = (w * 0.28).clamp(164.0, 200.0);
    let detail_x = x0 + list_w + 14.0;
    let detail_w = w - list_w - 14.0;

    // Left list card: single-line title + quiet count + gliding selection indicator
    let row_h = 36.0;
    let list_h = (fences.len() as f32 * (row_h + 2.0) + 12.0).max(200.0);
    c.draw_card([x0, y, x0 + list_w, y + list_h], CARD_RADIUS, 0.0);
    let sel_idx = fences.iter().position(|f| f.id == cur_id).unwrap_or(0);
    let sel_target_y = y + 6.0 + sel_idx as f32 * (row_h + 2.0);
    let sel_y = anim.sync_fence_sel(sel_target_y, now);
    let sel_stretch = (sel_target_y - sel_y).abs().min(28.0) * 0.25;
    c.fill_rounded(
        [x0 + 6.0, sel_y, x0 + list_w - 6.0, sel_y + row_h],
        CTRL_RADIUS,
        c.pal.nav_active,
    );
    let pill_cy = sel_y + row_h * 0.5;
    let pill_half = (8.5 + sel_stretch).min(row_h * 0.5 - 3.0);
    c.fill_rounded(
        [x0 + 8.0, pill_cy - pill_half, x0 + 11.2, pill_cy + pill_half],
        1.6,
        c.pal.accent,
    );
    let mut ly = y + 6.0;
    for f in fences {
        let is_portal = f.kind == "portal";
        let selected = f.id == cur_id;
        let hit = HitId::FenceSelect(f.id.clone());
        let ht = anim.hover_t(&hit, now);
        let rr = [x0 + 6.0, ly, x0 + list_w - 6.0, ly + row_h];
        if !selected && ht > 0.01 {
            c.fill_rounded(rr, CTRL_RADIUS, mix(c.pal.card, c.pal.nav_hover, ht));
        }
        let text_left = if is_portal {
            c.text(
                [rr[0] + 10.0, rr[1], rr[0] + 26.0, rr[3]],
                "\u{E8B7}",
                &c.fonts.icon_sm,
                if selected { c.pal.accent } else { c.pal.muted },
            );
            rr[0] + 28.0
        } else {
            rr[0] + 12.0
        };
        let title = if f.title.is_empty() { "未命名" } else { f.title.as_str() };
        c.text(
            [text_left, rr[1], rr[2] - 34.0, rr[3]],
            title,
            if selected { &c.fonts.body_bold } else { &c.fonts.body },
            c.pal.text,
        );
        c.text(
            [rr[2] - 34.0, rr[1], rr[2] - 8.0, rr[3]],
            &f.item_count.to_string(),
            &c.fonts.small_right,
            c.pal.subtle_text,
        );
        c.add_hit(rr, hit, true);
        ly += row_h + 2.0;
    }

    // Right inspector: Header + Segmented Tabs + Content
    let mut dy = y;
    let is_inbox = cur.kind == "inbox";
    let is_portal = cur.kind == "portal";

    let hdr_h = 92.0;
    c.draw_card([detail_x, dy, detail_x + detail_w, dy + hdr_h], CARD_RADIUS, 0.0);
    let title_box = [detail_x + 12.0, dy + 12.0, detail_x + detail_w - 196.0, dy + 42.0];
    c.draw_input_frame(title_box, focused_edit == Some("fence_title"));
    edits.push(InlineEditSpec {
        id: "fence_title".into(),
        rect_dips: title_box,
        text: drafts.title.clone(),
        placeholder: "分区名称",
        numeric: false,
    });
    let bx1 = detail_x + detail_w - 188.0;
    c.draw_button(
        [bx1, dy + 12.0, bx1 + 54.0, dy + 42.0],
        "保存",
        BtnVariant::Primary,
        Some(HitId::FenceAction("renameFence".into(), cur_id.clone())),
        false,
        anim,
        now,
    );
    c.draw_button(
        [bx1 + 60.0, dy + 12.0, bx1 + 114.0, dy + 42.0],
        "定位",
        BtnVariant::Secondary,
        Some(HitId::FenceAction("locateFence".into(), cur_id.clone())),
        false,
        anim,
        now,
    );
    c.draw_button(
        [bx1 + 120.0, dy + 12.0, detail_x + detail_w - 12.0, dy + 42.0],
        "删除",
        BtnVariant::Danger,
        Some(HitId::FenceAction("deleteFence".into(), cur_id.clone())),
        is_inbox,
        anim,
        now,
    );

    let active_tab = if !is_portal && sub_tab == FenceSubTab::Portal {
        FenceSubTab::General
    } else {
        sub_tab
    };
    let mut tabs = vec![
        (FenceSubTab::General, "常规"),
        (FenceSubTab::Appearance, "外观"),
    ];
    if is_portal {
        tabs.push((FenceSubTab::Portal, "文件夹"));
    }
    c.draw_segmented_tabs(
        [detail_x + 12.0, dy + 52.0, detail_x + detail_w - 12.0, dy + 80.0],
        &tabs,
        active_tab,
        HitId::FenceTab,
        anim,
        now,
    );
    dy += hdr_h + 12.0;

    match active_tab {
        FenceSubTab::General => {
            dy = draw_fence_general_tab(c, cur, &cur_id, drafts, edits, anim, now, detail_x, dy, detail_w, focused_edit);
        }
        FenceSubTab::Appearance => {
            dy = draw_fence_appearance_tab(c, state, cur, &cur_id, drafts, edits, anim, now, detail_x, dy, detail_w, focused_edit);
        }
        FenceSubTab::Portal => {
            dy = draw_fence_portal_tab(c, cur, &cur_id, anim, now, detail_x, dy, detail_w);
        }
    }

    y + list_h.max(dy - y) + 16.0
}

fn draw_empty_fences(c: &Canvas<'_>, x0: f32, y: f32, w: f32) -> f32 {
    c.draw_card([x0, y, x0 + w, y + 64.0], CARD_RADIUS, 0.0);
    c.text([x0 + 16.0, y, x0 + w - 16.0, y + 64.0], "暂无分区", &c.fonts.body, c.pal.muted);
    y + 80.0
}

fn draw_fence_general_tab(
    c: &Canvas<'_>,
    cur: &FenceViewState,
    cur_id: &str,
    drafts: &FenceDrafts,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    x: f32,
    mut y: f32,
    w: f32,
    focused_edit: Option<&str>,
) -> f32 {
    let mut rows: Vec<(&str, &str, bool)> = Vec::new();
    if cur.kind == "virtual" {
        rows.push(("nativeEnabled", "在桌面显示", cur.native_enabled));
    }
    rows.push(("locked", "锁定位置与大小", cur.locked));
    rows.push(("autoHeight", "高度自适应", cur.auto_height));
    rows.push(("excludeFromQuickHide", "不受双击隐藏影响", cur.exclude_from_quick_hide));
    rows.push(("hideWhenEmpty", "为空时隐藏", cur.hide_when_empty));

    let card_h = rows.len() as f32 * ROW_H;
    c.draw_card([x, y, x + w, y + card_h], CARD_RADIUS, 0.0);
    for (idx, (prop, title, val)) in rows.iter().enumerate() {
        let ry = y + idx as f32 * ROW_H;
        if idx > 0 {
            c.line([x + 14.0, ry], [x + w - 14.0, ry], c.pal.divider, 1.0);
        }
        c.text([x + 14.0, ry, x + w - 66.0, ry + ROW_H], title, &c.fonts.body, c.pal.text);
        let t = anim.toggle_value(&format!("fence:{cur_id}:{prop}"), *val, now);
        c.draw_toggle(
            x + w - 14.0,
            ry + ROW_H * 0.5,
            t,
            Some(HitId::FenceBool(cur_id.to_string(), (*prop).to_string())),
            false,
            anim,
            now,
        );
    }
    y += card_h + 12.0;

    // Position & size card
    let geo_h = 92.0;
    c.draw_card([x, y, x + w, y + geo_h], CARD_RADIUS, 0.0);
    c.text([x + 14.0, y + 8.0, x + w - 14.0, y + 26.0], "位置与尺寸", &c.fonts.small, c.pal.muted);
    let field_w = ((w - 114.0) / 4.0).max(52.0);
    let fields = [
        ("fence_x", "X", &drafts.x),
        ("fence_y", "Y", &drafts.y),
        ("fence_w", "宽", &drafts.w),
        ("fence_h", "高", &drafts.h),
    ];
    for (i, (id, lbl, val)) in fields.iter().enumerate() {
        let fx = x + 14.0 + i as f32 * (field_w + 8.0);
        c.text([fx, y + 30.0, fx + field_w, y + 46.0], lbl, &c.fonts.small, c.pal.subtle_text);
        let box_r = [fx, y + 48.0, fx + field_w, y + 78.0];
        c.draw_input_frame(box_r, focused_edit == Some(*id));
        edits.push(InlineEditSpec {
            id: (*id).to_string(),
            rect_dips: box_r,
            text: (*val).clone(),
            placeholder: "",
            numeric: false,
        });
    }
    c.draw_button(
        [x + w - 74.0, y + 48.0, x + w - 14.0, y + 78.0],
        "应用",
        BtnVariant::Primary,
        Some(HitId::FenceAction("applyBounds".into(), cur_id.to_string())),
        false,
        anim,
        now,
    );
    y + geo_h
}

fn draw_fence_appearance_tab(
    c: &Canvas<'_>,
    state: &SettingsState,
    cur: &FenceViewState,
    cur_id: &str,
    drafts: &FenceDrafts,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    x: f32,
    mut y: f32,
    w: f32,
    focused_edit: Option<&str>,
) -> f32 {
    // 1. Tint & tab accent swatches
    let tint_cur = cur.tint.as_deref();
    let tab_cur = cur.tab_color.as_deref();
    let sw_card_h = 152.0;
    c.draw_card([x, y, x + w, y + sw_card_h], CARD_RADIUS, 0.0);
    c.text([x + 14.0, y + 8.0, x + w - 14.0, y + 26.0], "色调", &c.fonts.small, c.pal.muted);
    let norm_hex = |s: &str| -> String {
        let bare = s.trim().trim_start_matches('#');
        if bare.len() == 6 {
            format!("#{}", bare.to_ascii_uppercase())
        } else {
            s.trim().to_string()
        }
    };
    let same_hex = |a: Option<&str>, b: &str| -> bool {
        a.is_some_and(|cur| cur.trim().trim_start_matches('#').eq_ignore_ascii_case(b.trim().trim_start_matches('#')))
    };
    let palette_hexes: Vec<String> = if state.tint_palette.is_empty() {
        DEFAULT_TINT_PALETTE.iter().map(|s| (*s).to_string()).collect()
    } else {
        state.tint_palette.iter().map(|s| norm_hex(s)).collect()
    };
    let mut sx = x + 26.0;
    let sy = y + 44.0;
    c.draw_swatch(sx, sy, 10.0, None, tint_cur.is_none(), HitId::FenceSwatch(cur_id.to_string(), "tint".into(), None), anim, now);
    sx += 28.0;
    for hex_str in palette_hexes.iter().take(9) {
        if sx + 12.0 > x + w - 14.0 {
            break;
        }
        let sel = same_hex(tint_cur, hex_str);
        c.draw_swatch(sx, sy, 10.0, Some(hex_str), sel, HitId::FenceSwatch(cur_id.to_string(), "tint".into(), Some(hex_str.clone())), anim, now);
        sx += 28.0;
    }

    let hex_box = [x + 14.0, y + 66.0, x + 124.0, y + 96.0];
    c.draw_input_frame(hex_box, focused_edit == Some("fence_tint"));
    edits.push(InlineEditSpec {
        id: "fence_tint".into(),
        rect_dips: hex_box,
        text: drafts.tint_hex.clone(),
        placeholder: "#RRGGBB",
        numeric: false,
    });
    c.draw_button(
        [x + 132.0, y + 66.0, x + 190.0, y + 96.0],
        "应用",
        BtnVariant::Secondary,
        Some(HitId::FenceAction("applyTintHex".into(), cur_id.to_string())),
        false,
        anim,
        now,
    );
    c.text([x + 206.0, y + 66.0, x + w - 64.0, y + 96.0], "仅标题栏", &c.fonts.body, c.pal.text);
    let t_only = anim.toggle_value(
        &format!("fence:{cur_id}:tintTitleOnly"),
        cur.tint_title_only,
        now,
    );
    c.draw_toggle(x + w - 14.0, y + 81.0, t_only, Some(HitId::FenceBool(cur_id.to_string(), "tintTitleOnly".into())), false, anim, now);

    c.line([x + 14.0, y + 108.0], [x + w - 14.0, y + 108.0], c.pal.divider, 1.0);
    c.text([x + 14.0, y + 114.0, x + 84.0, y + 146.0], "标签色", &c.fonts.small, c.pal.muted);
    let mut tx = x + 94.0;
    let ty = y + 130.0;
    c.draw_swatch(tx, ty, 9.0, None, tab_cur.is_none(), HitId::FenceSwatch(cur_id.to_string(), "tabColor".into(), None), anim, now);
    tx += 26.0;
    for hex_str in palette_hexes.iter().take(9) {
        if tx + 11.0 > x + w - 14.0 {
            break;
        }
        let sel = same_hex(tab_cur, hex_str);
        c.draw_swatch(tx, ty, 9.0, Some(hex_str), sel, HitId::FenceSwatch(cur_id.to_string(), "tabColor".into(), Some(hex_str.clone())), anim, now);
        tx += 26.0;
    }
    y += sw_card_h + 12.0;

    // 2. Per-fence transparency card
    let global_tr = setting_f32(&state.settings, "backgroundTransparency");
    let custom_tr = cur.background_transparency.map(|v| v as f32);
    let follow_global = custom_tr.is_none();
    let tr_val = custom_tr.unwrap_or(global_tr);
    let tr_h = 98.0;
    c.draw_card([x, y, x + w, y + tr_h], CARD_RADIUS, 0.0);
    c.text([x + 14.0, y, x + w - 66.0, y + ROW_H], "透明度跟随全局", &c.fonts.body, c.pal.text);
    let t_fg = anim.toggle_value(&format!("fence:{cur_id}:followGlobalTr"), follow_global, now);
    c.draw_toggle(x + w - 14.0, y + ROW_H * 0.5, t_fg, Some(HitId::FenceAction("toggleGlobalTr".into(), cur_id.to_string())), false, anim, now);
    c.line([x + 14.0, y + ROW_H], [x + w - 14.0, y + ROW_H], c.pal.divider, 1.0);
    c.text([x + 14.0, y + ROW_H + 6.0, x + w - 70.0, y + ROW_H + 24.0], "背景透明度", &c.fonts.small, if follow_global { c.pal.subtle_text } else { c.pal.text });
    c.text([x + w - 68.0, y + ROW_H + 6.0, x + w - 14.0, y + ROW_H + 24.0], &format!("{tr_val:.0}%"), &c.fonts.small_right, if follow_global { c.pal.subtle_text } else { c.pal.muted });
    c.draw_slider(
        [x + 14.0, y + ROW_H + 26.0, x + w - 14.0, y + ROW_H + 48.0],
        0.0,
        100.0,
        tr_val,
        HitId::FenceSlider(cur_id.to_string(), "backgroundTransparency".into()),
        follow_global,
        anim,
        now,
    );
    y += tr_h + 12.0;

    // 3. View & Title style dropdowns
    let icon_sz = cur.icon_size.map(|n| format!("{n} px")).unwrap_or_else(|| "跟随全局".into());
    let combo_rows = [
        ("layout", "视图", fence_combo_label("layout", cur.layout)),
        ("iconSize", "图标大小", &icon_sz),
        ("spacing", "间距", fence_combo_label("spacing", cur.spacing)),
        ("titleSize", "标题字号", fence_combo_label("titleSize", cur.title_size)),
        ("titleColor", "标题颜色", fence_combo_label("titleColor", &cur.title_color)),
        ("titleOnHover", "标题栏", fence_combo_label("titleOnHover", cur.title_on_hover)),
    ];
    let ch = combo_rows.len() as f32 * ROW_H;
    c.draw_card([x, y, x + w, y + ch], CARD_RADIUS, 0.0);
    for (i, (prop, lbl, val_txt)) in combo_rows.iter().enumerate() {
        let ry = y + i as f32 * ROW_H;
        if i > 0 {
            c.line([x + 14.0, ry], [x + w - 14.0, ry], c.pal.divider, 1.0);
        }
        c.text([x + 14.0, ry, x + w - 166.0, ry + ROW_H], lbl, &c.fonts.body, c.pal.text);
        c.draw_combo(
            [x + w - 154.0, ry + 7.0, x + w - 14.0, ry + 37.0],
            val_txt,
            HitId::FenceCombo(cur_id.to_string(), (*prop).to_string()),
            false,
            anim,
            now,
        );
    }
    y + ch
}

fn draw_fence_portal_tab(
    c: &Canvas<'_>,
    cur: &FenceViewState,
    cur_id: &str,
    anim: &mut AnimState,
    now: Instant,
    x: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let path = cur.source_path.as_deref().unwrap_or("未绑定");
    let path_h = 56.0;
    c.draw_card([x, y, x + w, y + path_h], CARD_RADIUS, 0.0);
    c.text([x + 14.0, y + 8.0, x + w - 14.0, y + 26.0], "映射目录", &c.fonts.small, c.pal.muted);
    c.text([x + 14.0, y + 28.0, x + w - 14.0, y + 48.0], path, &c.fonts.body, c.pal.text);
    y += path_h + 12.0;

    let toggles = [
        ("portalNavigate", "双击进入子文件夹", cur.portal_navigate),
        ("portalTitleIcon", "标题栏显示图标", cur.portal_title_icon),
        ("reverse", "倒序排列", cur.reverse),
        ("groupByDate", "按日期分组", cur.group_by_date),
    ];
    let ch = (toggles.len() + 1) as f32 * ROW_H;
    c.draw_card([x, y, x + w, y + ch], CARD_RADIUS, 0.0);
    for (i, (prop, title, on)) in toggles.iter().enumerate() {
        let ry = y + i as f32 * ROW_H;
        if i > 0 {
            c.line([x + 14.0, ry], [x + w - 14.0, ry], c.pal.divider, 1.0);
        }
        c.text([x + 14.0, ry, x + w - 66.0, ry + ROW_H], title, &c.fonts.body, c.pal.text);
        let t = anim.toggle_value(&format!("fence:{cur_id}:{prop}"), *on, now);
        c.draw_toggle(
            x + w - 14.0,
            ry + ROW_H * 0.5,
            t,
            Some(HitId::FenceBool(cur_id.to_string(), (*prop).to_string())),
            false,
            anim,
            now,
        );
    }
    let ry = y + toggles.len() as f32 * ROW_H;
    c.line([x + 14.0, ry], [x + w - 14.0, ry], c.pal.divider, 1.0);
    c.text([x + 14.0, ry, x + w - 166.0, ry + ROW_H], "排序", &c.fonts.body, c.pal.text);
    c.draw_combo(
        [x + w - 154.0, ry + 7.0, x + w - 14.0, ry + 37.0],
        fence_combo_label("sort", cur.sort),
        HitId::FenceCombo(cur_id.to_string(), "sort".into()),
        false,
        anim,
        now,
    );
    y + ch
}

pub fn fence_action_json(action: &str, id: &str, drafts: &FenceDrafts) -> Option<Value> {
    match action {
        "newFence" => Some(json!({ "type": "action", "name": "newFence" })),
        "newFolderPortal" => Some(json!({ "type": "action", "name": "newFolderPortal" })),
        "newAndroidFolder" => Some(json!({ "type": "action", "name": "newAndroidFolder" })),
        "packFences" => Some(json!({ "type": "action", "name": "packFences" })),
        "locateFence" => Some(json!({ "type": "action", "name": "locateFence", "id": id })),
        "deleteFence" => Some(json!({ "type": "action", "name": "deleteFence", "id": id })),
        "renameFence" => {
            let t = drafts.title.trim();
            if t.is_empty() {
                None
            } else {
                Some(json!({ "type": "setFence", "id": id, "prop": "title", "value": t }))
            }
        }
        "applyTintHex" => {
            let t = drafts.tint_hex.trim();
            let v = if t.is_empty() { Value::Null } else { json!(t) };
            Some(json!({ "type": "setFence", "id": id, "prop": "tint", "value": v }))
        }
        "applyBounds" => {
            let (x, y, w, h) =
                options::parse_signed_bounds(&drafts.x, &drafts.y, &drafts.w, &drafts.h).ok()?;
            Some(json!({ "type": "setFenceBounds", "id": id, "rect": { "left": x, "top": y, "right": x + w, "bottom": y + h } }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_accept_signed_coordinates_without_overflowing_edges() {
        let parsed = options::parse_signed_bounds("-1920", "-40", "480", "360").unwrap();
        assert_eq!(parsed, (-1920, -40, 480, 360));
        let drafts = FenceDrafts {
            fence_id: "f1".into(),
            x: "-1920".into(),
            y: "-40".into(),
            w: "480".into(),
            h: "360".into(),
            ..Default::default()
        };
        let msg = fence_action_json("applyBounds", "f1", &drafts).unwrap();
        assert_eq!(msg["rect"]["left"], -1920);
        assert_eq!(msg["rect"]["top"], -40);
        assert_eq!(msg["rect"]["right"], -1440);
        assert_eq!(msg["rect"]["bottom"], 320);

        let mut bad = drafts;
        bad.w = "20".into();
        assert!(fence_action_json("applyBounds", "f1", &bad).is_none());
    }

    #[test]
    fn hidden_native_panel_routes_actions_and_preserves_edit_drafts() {
        let mut drafts = FenceDrafts::default();
        let fence = FenceViewState {
            id: "f-123".into(),
            title: "开发工具".into(),
            rect: pecofence_platform::RECT { left: 100, top: 50, right: 500, bottom: 450 },
            tint: Some("#2B579A".into()),
            ..Default::default()
        };
        drafts.sync_for(&fence);
        assert_eq!(drafts.title, "开发工具");
        assert_eq!(drafts.w, "400");

        drafts.title = "重命名草稿".into();
        drafts.dirty_title = true;
        drafts.sync_for(&fence);
        assert_eq!(drafts.title, "重命名草稿");

        let rename_msg = fence_action_json("renameFence", "f-123", &drafts).unwrap();
        assert_eq!(rename_msg["type"], "setFence");
        assert_eq!(rename_msg["prop"], "title");
        assert_eq!(rename_msg["value"], "重命名草稿");
    }
}
