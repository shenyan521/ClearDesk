use super::*;

// ───────────────────────── 性能页 ─────────────────────────

/// 设备状态是不是「占位值」。
///
/// `State::default()` 解出来正好是 800 DPI + 纯黑，和真实读数长得一模一样：
/// 读不到设备时把 `enc/rgb` 原样画出来，用户会以为那就是设备当前设置，
/// 点「应用」才发现改的是个编出来的值。这里把「全零 = 没读到」判出来。
pub(crate) fn placeholder_state(st: &crate::proto::State) -> bool {
    st.enc.iter().all(|&e| e == 0) && st.rgb.iter().all(|c| *c == [0, 0, 0])
}

/// 可信的设备状态：读不到设备、或只有占位值时给 `None`。
pub(super) fn known_state<'a>(d: &'a Data) -> Option<&'a crate::proto::State> {
    d.state.filter(|s| !placeholder_state(s))
}

fn dpi_preset_editor(p: &mut Painter, ui: &mut Ui, basic: &crate::backends::Snapshot,
    presets: &crate::device::DpiPresets, c: &mut Cursor) {
    let t = p.t;
    let title = R::new(c.x, c.y + 4.0, c.w - 200.0, 32.0);
    p.text(crate::tr!("DPI 预设"), title, font::H2, true, t.text, Align::Left);
    let count_width = 176.0;
    let count = R::new(c.x + c.w - count_width, c.y + 4.0, count_width, 28.0);
    p.text(crate::tr!("启用档数"), R::new(count.x - 76.0, count.y, 68.0, count.h),
        11.5, false, t.text3, Align::Right);
    segmented(p, ui, count, &["1", "2", "3", "4"], presets.values.len().saturating_sub(1),
        |index| Act::DpiPresetCount(index as u8 + 1));
    c.y = count.bottom() + 12.0;
    let count_len = presets.values.len();
    let card_height = count_len as f32 * 46.0 + 44.0;
    let card = c.card(p, card_height);
    let mut row_y = card.y + 4.0;
    for (index, value) in presets.values.iter().enumerate() {
        let row = R::new(card.x, row_y, card.w, 46.0);
        let active = basic.dpi.current == Some(*value) && basic.dpi.current_y.is_none_or(|y| y == *value);
        let valid = basic.dpi.values.contains(value);
        let edit = Edit::DpiPreset(index as u8);
        if active {
            p.rect(row, t.accent_soft);
        }
        ui.hot(row, Act::None);
        p.text(
            &crate::trf!("档位 {}", index + 1),
            R::new(card.x + 18.0, row.y, 52.0, row.h),
            11.5,
            active,
            if active { t.accent } else { t.text3 },
            Align::Left,
        );
        let input = R::new(card.x + 74.0, row.cy() - 15.0, 76.0, 30.0);
        let text = ui.edit_text(edit).map(str::to_string).unwrap_or_else(|| value.to_string());
        num_box(p, input, &text, ui.focus == Some(edit));
        if basic.dpi.write_effect.is_some() && !basic.dpi.values.is_empty() {
            ui.hot(input, Act::Focus(edit));
            let apply_button = R::new(row.right() - 62.0, row.cy() - 15.0, 52.0, 30.0);
            button(p, ui, apply_button, crate::tr!("应用"), false, Act::ApplyEdit(edit));
        }
        p.text("DPI", R::new(input.right() + 8.0, row.y, 30.0, row.h), 12.0, false, t.text3, Align::Left);
        if active {
            p.text(
                crate::tr!("● 当前使用"),
                R::new(row.right() - 146.0, row.y, 76.0, row.h),
                11.0,
                true,
                t.accent,
                Align::Left,
            );
        } else if valid && basic.connected && basic.dpi.writable && basic.dpi.write_effect.is_some() {
            let use_rect = R::new(row.right() - 124.0, row.cy() - 15.0, 54.0, 30.0);
            button(p, ui, use_rect, crate::tr!("切换"), false, Act::UseDpiPreset(*value));
        } else {
            let use_rect = R::new(row.right() - 124.0, row.y, 54.0, row.h);
            p.text(if valid { "—" } else { crate::tr!("不可用") }, use_rect, 11.0, false, t.text3, Align::Center);
        }
        row_y += 46.0;
    }
    p.text_wrap(
        crate::tr!("预设保存在软件中。点击「切换」可切换当前 DPI，修改数值后点击「应用」即可保存预设。"),
        R::new(card.x + 18.0, row_y + 6.0, card.w - 36.0, 32.0),
        11.5,
        t.text3,
    );
    c.y = card.bottom();
}

fn basic_dpi(p: &mut Painter, ui: &mut Ui, basic: &crate::backends::Snapshot,
    cfg: &crate::settings::Settings, c: &mut Cursor) {
    let presets = cfg.presets_for(&basic.target.key, &basic.dpi);
    let has_stages = !basic.dpi.stages.is_empty();
    if basic.dpi.write_effect.is_some() || cfg.dpi_presets.contains_key(&basic.target.key) {
        let mode_rect = R::new(c.x, c.y + 4.0, c.w.min(320.0), 34.0);
        segmented(p, ui, mode_rect, &[
            if has_stages { crate::tr!("设备档位") } else { crate::tr!("快捷数值") },
            crate::tr!("自定义预设"),
        ], usize::from(presets.enabled), |index| Act::DpiPresetMode(index == 1));
        c.y = mode_rect.bottom() + 12.0;
        if presets.enabled {
            dpi_preset_editor(p, ui, basic, &presets, c);
            return;
        }
    }
    if has_stages {
        let t = p.t;
        let stages_count = basic.dpi.stages.len();
        let can_add = basic.connected && basic.dpi.stage_editable && basic.dpi.max_stages > 1;
        let can_delete = can_add && stages_count > 1;
        let delete_mode = can_delete && ui.dpi_delete_mode;
        if can_delete {
            let top = c.y + 4.0;
            let del_btn = R::new(c.x + c.w - 88.0, top, 88.0, 28.0);
            p.text(crate::tr!("DPI 档位"), R::new(c.x, top, (c.w - 98.0).max(80.0), layout::H2_H),
                font::H2, true, t.text2, Align::Left);
            button(p, ui, del_btn, if delete_mode { crate::tr!("完成") } else { crate::tr!("删除档位") },
                delete_mode, Act::ToggleDpiDeleteMode);
            c.y = del_btn.bottom().max(top + layout::H2_H) + 10.0;
        } else {
            c.h2(p, crate::tr!("DPI 档位"), true);
        }
        let max_add = if can_add { usize::from(basic.dpi.max_stages).saturating_sub(stages_count) } else { 0 };
        let pending = usize::from(ui.new_basic_dpi_count).min(max_add);
        let show_add = can_add && stages_count + pending < usize::from(basic.dpi.max_stages);
        let add_h = if show_add { 42.0 } else { 0.0 };
        let card_height = (stages_count + pending) as f32 * 46.0 + add_h + 40.0;
        let card = c.card(p, card_height);
        let mut row_y = card.y + 4.0;
        for (position, stage) in basic.dpi.stages.iter().enumerate() {
            let row = R::new(card.x, row_y, card.w, 46.0);
            let active = basic.dpi.active_stage == Some(stage.index)
                || (basic.dpi.active_stage.is_none() && basic.dpi.current == Some(stage.value));
            if active {
                p.rect(row, t.accent_soft);
            }
            ui.hot(row, Act::None);
            p.text(
                &crate::trf!("档位 {}", position + 1),
                R::new(card.x + 18.0, row.y, 52.0, row.h),
                11.5,
                active,
                if active { t.accent } else { t.text3 },
                Align::Left,
            );
            let edit_x = Edit::BasicDpiX(stage.index);
            let dual_axis = !basic.dpi.stage_y.is_empty();
            let (dirty, dpi_end_x) = if dual_axis {
                let edit_y = Edit::BasicDpiY(stage.index);
                let text_x = ui.edit_text(edit_x).map(str::to_string)
                    .unwrap_or_else(|| stage.value.to_string());
                let vertical = basic.dpi.stage_y.get(&stage.index).copied().unwrap_or(stage.value);
                let text_y = ui.edit_text(edit_y).map(str::to_string)
                    .unwrap_or_else(|| vertical.to_string());
                p.text("X", R::new(card.x + 74.0, row.y, 14.0, row.h), 11.5, false, t.text3, Align::Left);
                let box_x = R::new(card.x + 90.0, row.cy() - 15.0, 68.0, 30.0);
                p.text("Y", R::new(box_x.right() + 10.0, row.y, 14.0, row.h), 11.5, false, t.text3, Align::Left);
                let box_y = R::new(box_x.right() + 26.0, row.cy() - 15.0, 68.0, 30.0);
                if basic.dpi.stage_editable {
                    num_box(p, box_x, &text_x, ui.focus == Some(edit_x));
                    num_box(p, box_y, &text_y, ui.focus == Some(edit_y));
                    if basic.connected {
                        ui.hot(box_x, Act::Focus(edit_x));
                        ui.hot(box_y, Act::Focus(edit_y));
                    }
                } else {
                    p.text(&text_x, box_x, 12.5, active, if active { t.accent } else { t.text2 }, Align::Center);
                    p.text(&text_y, box_y, 12.5, active, if active { t.accent } else { t.text2 }, Align::Center);
                }
                p.text("DPI", R::new(box_y.right() + 8.0, row.y, 30.0, row.h), 12.0, false, t.text3, Align::Left);
                (text_x != stage.value.to_string() || text_y != vertical.to_string(), box_y.right() + 38.0)
            } else {
                let text = ui.edit_text(edit_x).map(str::to_string)
                    .unwrap_or_else(|| stage.value.to_string());
                let value_box = R::new(card.x + 74.0, row.cy() - 15.0, 76.0, 30.0);
                if basic.dpi.stage_editable {
                    num_box(p, value_box, &text, ui.focus == Some(edit_x));
                    if basic.connected {
                        ui.hot(value_box, Act::Focus(edit_x));
                    }
                } else {
                    p.text(&text, value_box, 12.5, active, if active { t.accent } else { t.text2 }, Align::Center);
                }
                p.text("DPI", R::new(value_box.right() + 8.0, row.y, 30.0, row.h), 12.0, false, t.text3, Align::Left);
                (text != stage.value.to_string(), value_box.right() + 38.0)
            };
            if basic.connected && basic.dpi.stage_editable && dirty {
                button(p, ui, R::new(dpi_end_x + 8.0, row.cy() - 15.0, 52.0, 30.0),
                    crate::tr!("确认"), true, Act::ApplyEdit(edit_x));
            }
            if delete_mode {
                if active {
                    p.text(
                        crate::tr!("当前使用 · 不可删"),
                        R::new(row.right() - 160.0, row.y, 144.0, row.h),
                        11.0,
                        false,
                        t.text3,
                        Align::Right,
                    );
                } else if let Some(context) = basic.dpi.stage_context() {
                    danger_button(p, ui, R::new(row.right() - 68.0, row.cy() - 15.0, 54.0, 30.0),
                        crate::tr!("删除"), Act::BasicDpiStageRemove(*stage, context));
                }
            } else if active {
                p.text(
                    crate::tr!("● 当前使用"),
                    R::new(row.right() - 110.0, row.y, 94.0, row.h),
                    11.0,
                    true,
                    t.accent,
                    Align::Right,
                );
            } else if basic.connected && basic.dpi.stage_writable {
                let switch_button = R::new(row.right() - 68.0, row.cy() - 15.0, 54.0, 30.0);
                if let Some(context) = basic.dpi.stage_context() {
                    button(p, ui, switch_button, crate::tr!("切换"), false, Act::BasicDpiStage(*stage, context));
                } else if basic.dpi.writable {
                    button(p, ui, switch_button, crate::tr!("切换"), false, Act::BasicDpi(stage.value));
                }
            }
            row_y += 46.0;
        }
        for slot in 0..pending {
            let row = R::new(card.x, row_y, card.w, 46.0);
            ui.hot(row, Act::None);
            p.text(
                &crate::trf!("档位 {}", stages_count + slot + 1),
                R::new(card.x + 18.0, row.y, 52.0, row.h),
                11.5,
                false,
                t.text3,
                Align::Left,
            );
            let edit_x = Edit::NewBasicDpiX(slot as u8);
            let edit_y = Edit::NewBasicDpiY(slot as u8);
            let text_x = ui.edit_text(edit_x).unwrap_or("");
            let text_y = ui.edit_text(edit_y).unwrap_or("");
            p.text("X", R::new(card.x + 74.0, row.y, 14.0, row.h), 11.5, false, t.text3, Align::Left);
            let box_x = R::new(card.x + 90.0, row.cy() - 15.0, 68.0, 30.0);
            p.text("Y", R::new(box_x.right() + 10.0, row.y, 14.0, row.h), 11.5, false, t.text3, Align::Left);
            let box_y = R::new(box_x.right() + 26.0, row.cy() - 15.0, 68.0, 30.0);
            let has_input = !text_x.trim().is_empty() || !text_y.trim().is_empty();
            num_box(p, box_x, text_x, ui.focus == Some(edit_x));
            num_box(p, box_y, text_y, ui.focus == Some(edit_y));
            ui.hot(box_x, Act::Focus(edit_x));
            ui.hot(box_y, Act::Focus(edit_y));
            p.text("DPI", R::new(box_y.right() + 8.0, row.y, 30.0, row.h), 12.0, false, t.text3, Align::Left);
            if has_input {
                button(p, ui, R::new(box_y.right() + 46.0, row.cy() - 15.0, 52.0, 30.0),
                    crate::tr!("确认"), true, Act::ApplyEdit(edit_x));
            }
            button(p, ui, R::new(row.right() - 68.0, row.cy() - 15.0, 54.0, 30.0),
                crate::tr!("取消"), false, Act::RemoveNewBasicDpiStage(slot as u8));
            row_y += 46.0;
        }
        if show_add {
            button(p, ui, R::new(card.x + 18.0, row_y + 4.0, card.w - 36.0, 32.0),
                "＋", false, Act::AddBasicDpiStage);
            row_y += 42.0;
        }
        p.text_wrap(
            crate::tr!("保存在鼠标板载内存中，步进 50 DPI。点击「切换」可切换档位，修改数值后点击「确认」即可写入设备。"),
            R::new(card.x + 18.0, row_y + 6.0, card.w - 36.0, 32.0),
            11.5,
            t.text3,
        );
        c.y = card.bottom();
        return;
    }
    let configured = !basic.dpi.stages.is_empty();
    c.h2(p, if configured { crate::tr!("DPI 档位") } else { "DPI" }, true);
    let choices: Vec<_> = if configured { basic.dpi.stages.clone() } else {
        basic.dpi.quick_values().into_iter().enumerate().map(|(index, value)|
            crate::device::DpiStage { index: index as u8, value }).collect()
    };
    let card = c.card(p, if choices.is_empty() { layout::ROW_H } else { 102.0 });
    let area = row_area(card, card.y);
    let control = row_label(p, area, crate::tr!("当前 DPI"), None, 180.0);
    let edit = Edit::Dpi(0);
    if basic.dpi.writable && basic.connected {
        let text = ui.edit_text(edit).map(str::to_string)
            .or_else(|| basic.dpi.current.map(|dpi| dpi.to_string())).unwrap_or_else(|| "—".into());
        let box_r = R::new(control.x, control.cy() - 15.0, 95.0, 30.0);
        num_box(p, box_r, &text, ui.focus == Some(edit));
        ui.hot(box_r, Act::Focus(edit));
        button(p, ui, R::new(control.right() - 65.0, control.cy() - 15.0, 65.0, 30.0),
            crate::tr!("应用"), false, Act::ApplyEdit(edit));
    } else {
        let text = basic.dpi.current.map(|dpi| match basic.dpi.current_y {
            Some(y) if y != dpi => format!("X {dpi} / Y {y}"), _ => dpi.to_string()
        }).unwrap_or_else(|| "—".into());
        p.text(&text, control, font::BODY, true, p.t.text, Align::Right);
    }
    if !choices.is_empty() {
        let t = p.t;
        let segment = R::new(card.x + 18.0, card.bottom() - 49.0, card.w - 36.0, 36.0);
        p.round(segment, 9.0, t.bg_sunken);
        p.round_stroke(segment, 9.0, t.border, 1.0);
        let width = segment.w / choices.len() as f32;
        let can_write = basic.connected && if configured { basic.dpi.stage_writable } else { basic.dpi.writable };
        for (position, stage) in choices.iter().enumerate() {
            let r = R::new(segment.x + position as f32 * width + 3.0, segment.y + 3.0, width - 6.0, segment.h - 6.0);
            let active = if configured { basic.dpi.active_stage == Some(stage.index) }
                else { basic.dpi.current == Some(stage.value) };
            let act = if configured {
                basic.dpi.stage_context().map(|context| Act::BasicDpiStage(*stage, context))
            } else {
                Some(Act::BasicDpi(stage.value))
            };
            if active {
                p.round(r, 7.0, t.accent);
            } else if ui.hover == act {
                p.round(r, 7.0, with_alpha(t.text, 0x0E));
            }
            p.text(&stage.value.to_string(), r, 12.0, active,
                if active { t.accent_fg } else if can_write { t.text2 } else { t.text3 }, Align::Center);
            if can_write {
                if let Some(act) = act {
                    ui.hot(r, act);
                }
            }
        }
    }
    c.y = card.bottom();
}

pub(super) fn perf(p: &mut Painter, ui: &mut Ui, d: &Data, c: &mut Cursor) {
    if let Some(basic) = d.basic {
        basic_dpi(p, ui, basic, d.cfg, c);
        if basic.polling_rate.current.is_some() || !basic.polling_rate.values.is_empty() {
            c.h2(p, crate::tr!("回报率"), false);
            let rate = &basic.polling_rate;
            let card = c.card(p, layout::ROW_H);
            let area = row_area(card, card.y);
            let value_strings: Vec<String> = rate.values.iter().map(|value| value.to_string()).collect();
            let labels: Vec<&str> = value_strings.iter().map(String::as_str).collect();
            let selected = rate.current.and_then(|current| rate.values.iter().position(|&value| value == current)).unwrap_or(usize::MAX);
            let segment_width = (labels.len() as f32 * 64.0).clamp(160.0, 320.0);
            let frequency_label = match rate.connection {
                Some(crate::device::PollingRateConnection::Wired) => crate::tr!("有线回报率"),
                Some(crate::device::PollingRateConnection::Wireless) => crate::tr!("无线回报率"),
                None => crate::tr!("当前回报率"),
            };
            let control = row_label(
                p,
                area,
                frequency_label,
                Some(crate::tr!("越高越跟手，也越耗电")),
                segment_width + 40.0,
            );
            if !rate.values.is_empty() && basic.connected && rate.writable {
                let values = rate.values.clone();
                segmented(
                    p,
                    ui,
                    R::new(control.x, control.cy() - 15.0, segment_width, 30.0),
                    &labels,
                    selected,
                    move |index| Act::BasicPollingRate(values[index]),
                );
                p.text(
                    "Hz",
                    R::new(control.x + segment_width + 8.0, control.y, 24.0, control.h),
                    11.0,
                    false,
                    p.t.text3,
                    Align::Left,
                );
            } else {
                let text = rate.current.map(|hz| format!("{hz} Hz")).unwrap_or_else(|| "—".into());
                p.text(&text, control, font::BODY, true, p.t.text, Align::Right);
            }
            c.y = card.bottom();
            if basic.connected && rate.onboard_mode {
                let top = c.y + 10.0;
                let height = note(p, R::new(c.x, top, c.w, 0.0),
                    crate::tr!("设备当前处于板载内存模式，暂不支持直接改写板载回报率。请在 Logitech G HUB（写入板载配置后退出）或罗技 OMM 中修改，再刷新设备。"), false);
                c.y = top + height;
            } else if basic.connected && basic.target.backend == crate::backends::BackendId::Logitech && rate.writable {
                let top = c.y + 10.0;
                let height = note(p, R::new(c.x, top, c.w, 0.0),
                    crate::tr!("如果切换回报率后选项又跳回原值，通常是后台的 Logitech G HUB 在强制覆盖配置；如需固定生效，建议在 G HUB 写入板载配置后完全退出，或改用罗技 OMM 修改。"), false);
                c.y = top + height;
            }
        }
        if basic.sensor_mode.current.is_some() || !basic.sensor_mode.values.is_empty() {
            c.h2(p, crate::tr!("传感器采样率模式"), false);
            let mode = &basic.sensor_mode;
            let card = c.card(p, layout::ROW_H);
            let area = row_area(card, card.y);
            let labels: Vec<&str> = mode.values.iter().map(|value| value.label()).collect();
            let selected = mode
                .current
                .and_then(|current| mode.values.iter().position(|&value| value == current))
                .unwrap_or(usize::MAX);
            let segment_width = labels
                .iter()
                .map(|label| p.measure(label, 12.0, true).0 + 24.0)
                .sum::<f32>()
                .clamp(210.0, 360.0);
            let control = row_label(
                p,
                area,
                crate::tr!("性能模式"),
                Some(crate::tr!("高采样率响应更快，也更耗电")),
                segment_width,
            );
            if !mode.values.is_empty() && basic.connected && mode.writable {
                let values = mode.values.clone();
                segmented(
                    p,
                    ui,
                    R::new(control.x, control.cy() - 15.0, segment_width, 30.0),
                    &labels,
                    selected,
                    move |index| Act::BasicSensorMode(values[index]),
                );
            } else {
                let text = mode
                    .current
                    .map(|current| current.label())
                    .unwrap_or("—");
                p.text(text, control, font::BODY, true, p.t.text, Align::Right);
            }
            c.y = card.bottom();
            if basic.connected
                && mode.current == Some(crate::device::SensorSamplingMode::CompetitiveMax13k)
            {
                let top = c.y + 10.0;
                let height = note(
                    p,
                    R::new(c.x, top, c.w, 0.0),
                    crate::tr!("当前为竞技 MAX 13K 模式（固件只读），可切换至其他模式或通过官方驱动调整。"),
                    false,
                );
                c.y = top + height;
            }
        }
        return;
    }
    let t = p.t;
    let st = known_state(d);
    let cur = st.map(cur_stage);

    // ---- DPI 档位 ----
    c.h2(p, crate::tr!("DPI 档位"), true);
    let dpi_h = 4.0 * 46.0 + 40.0;
    let card = c.card(p, dpi_h);
    let mut y = card.y + 4.0;
    for i in 0..crate::proto::DPI_STAGES {
        let is_cur = Some(i) == cur;
        let row = R::new(card.x, y, card.w, 46.0);
        if is_cur {
            p.rect(row, t.accent_soft);
        }

        // 整行的「底板」命中区**必须先登记**。
        //
        // `Ui::hit()` 在内容区里是**倒序**取的（后登记的赢），所以这条
        // 宽区域一旦在输入框之后登记，就会把输入框、颜色框、应用按钮
        // 统统盖掉 —— 表现是「点 DPI 数字框没反应、点颜色框没反应、
        // 点应用没反应」，而每次点击都触发了一个 `Act::Nav(Page::Perf)`
        // （导航到当前页，等价于什么都不做）。真机点一遍才能发现。
        //
        // 动作用 `Act::None` 而不是「切到此档」：要切档位有行首标签区
        // （下面那段），把整行都做成切档会让「没点准输入框」变成
        // 意外改设备。
        ui.hot(row, Act::None);

        // 档位标签
        p.text(
            &crate::trf!("档位 {}", i + 1),
            R::new(card.x + 18.0, row.y, 52.0, row.h),
            11.5,
            is_cur,
            if is_cur { t.accent } else { t.text3 },
            Align::Left,
        );
        // 数值输入框
        //
        // 读不到设备时显示「—」而不是编一个 800 出来：`State::default()` 的
        // `enc` 也解得出 800 DPI、`rgb` 也解得出 `#000000`，两者都是**合法值**，
        // 画出来和真读数一模一样。用户在休眠时看到「档位 1 = 800 DPI」会以为
        // 那是鼠标当前的设置，改完点「应用」才发现改的是他不知道的东西。
        let edit = Edit::Dpi(i as u8);
        let val = st.map(|s| s.dpi(i));
        let txt = ui
            .edit_text(edit)
            .map(|s| s.to_string())
            .unwrap_or_else(|| val.map(|v| v.to_string()).unwrap_or_else(|| "—".into()));
        let box_r = R::new(card.x + 74.0, row.cy() - 15.0, 76.0, 30.0);
        num_box(p, box_r, &txt, ui.focus == Some(edit));
        ui.hot(box_r, Act::Focus(edit));
        p.text(
            "DPI",
            R::new(box_r.right() + 8.0, row.y, 30.0, row.h),
            12.0,
            false,
            t.text3,
            Align::Left,
        );
        // 颜色小方块（点它开色盘）+ 颜色框（精确输入）
        let ce = Edit::DpiColor(i as u8);
        let rgb = st.map(|s| s.rgb[i]);
        let sw = R::new(box_r.right() + 46.0, row.cy() - 15.0, 30.0, 30.0);
        color_button(p, ui, sw, i as u8, rgb);
        let ctxt = ui.edit_text(ce).map(|s| s.to_string()).unwrap_or_else(|| {
            rgb.map(|c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
                .unwrap_or_else(|| "—".into())
        });
        let cbox = R::new(sw.right() + 8.0, row.cy() - 15.0, 84.0, 30.0);
        num_box(p, cbox, &ctxt, ui.focus == Some(ce));
        ui.hot(cbox, Act::Focus(ce));

        // 右侧：当前标记 / 切换与应用按钮
        if is_cur {
            p.text(
                crate::tr!("● 当前使用"),
                R::new(row.right() - 146.0, row.y, 76.0, row.h),
                11.0,
                true,
                t.accent,
                Align::Left,
            );
        } else {
            let switch_btn = R::new(row.right() - 124.0, row.cy() - 15.0, 54.0, 30.0);
            button(
                p,
                ui,
                switch_btn,
                crate::tr!("切换"),
                false,
                Act::PickDrop(Drop::Stage, i),
            );
        }
        let apply_btn = R::new(row.right() - 62.0, row.cy() - 15.0, 52.0, 30.0);
        button(
            p,
            ui,
            apply_btn,
            crate::tr!("应用"),
            false,
            Act::ApplyEdit(edit),
        );

        y += 46.0;
    }
    // 说明
    p.text_wrap(
        crate::tr!("范围 100–42000 DPI，步进 50。颜色是该档位在设备上的指示灯颜色。"),
        R::new(card.x + 18.0, y + 6.0, card.w - 36.0, 32.0),
        11.5,
        t.text3,
    );
    c.y = card.bottom();

    // ---- 回报率 ----
    c.h2(p, crate::tr!("回报率"), false);
    let card = c.card(p, layout::ROW_H * 2.0);
    {
        let area = row_area(card, card.y);
        let ctl = row_label(
            p,
            area,
            crate::tr!("当前回报率"),
            Some(crate::tr!("越高越跟手，也越耗电")),
            330.0,
        );
        // 读不到设备时不高亮任何一档（默认 1000Hz 是编出来的值）
        let sel = st.map(|s| (s.poll_code as usize).min(3)).unwrap_or(usize::MAX);
        let seg_w = 300.0;
        segmented(
            p,
            ui,
            R::new(ctl.x, ctl.cy() - 15.0, seg_w, 30.0),
            &["125", "250", "500", "1000"],
            sel,
            |i| Act::PickDrop(Drop::Poll, i),
        );
        p.text(
            "Hz",
            R::new(ctl.x + seg_w + 8.0, ctl.y, 22.0, ctl.h),
            11.0,
            false,
            t.text3,
            Align::Left,
        );
        row_rule(p, card, area);
    }
    {
        let area = row_area(card, card.y + layout::ROW_H);
        let ctl = row_label(
            p,
            area,
            crate::tr!("当前档位"),
            Some(crate::tr!("同时决定设备的 DPI 和档位指示灯")),
            220.0,
        );
        segmented(
            p,
            ui,
            R::new(ctl.x, ctl.cy() - 15.0, 220.0, 30.0),
            &["1", "2", "3", "4"],
            // 读不到设备时不给任何一项打高亮
            cur.unwrap_or(usize::MAX),
            |i| Act::PickDrop(Drop::Stage, i),
        );
    }
    c.y = card.bottom();

    // ---- 去抖 ----
    c.h2(p, crate::tr!("去抖"), false);
    let card = c.card(p, layout::ROW_H);
    {
        let area = row_area(card, card.y);
        let ctl = row_label(
            p,
            area,
            crate::tr!("按键去抖时间"),
            Some(crate::tr!("双击被识别成单击时调大")),
            150.0,
        );
        drop_button(
            p,
            ui,
            R::new(ctl.x, ctl.cy() - 15.0, 150.0, 30.0),
            Drop::Debounce,
            d,
        );
    }
    c.y = card.bottom();

    // ---- 角度 ----
    c.h2(p, crate::tr!("角度"), false);
    let adv_open = ui.adv[0];
    let base_h = layout::ROW_H + if adv_open { 46.0 + 46.0 + 46.0 } else { 46.0 };
    let card = c.card(p, base_h);
    {
        let area = row_area(card, card.y);
        let ctl = row_label(
            p,
            area,
            crate::tr!("角度吸附"),
            Some(crate::tr!("斜向移动时自动贴合水平/垂直")),
            40.0,
        );
        let on = st.map(|s| s.angle_snap != 0).unwrap_or(false);
        let sw = R::new(ctl.x + 4.0, ctl.cy() - 10.0, 40.0, 20.0);
        p.switch(sw, on, st.is_some());
        ui.hot(sw, Act::Toggle(Pref::AngleSnap));
        row_rule(p, card, area);
    }
    // 「高级」折叠头
    {
        let hy = card.y + layout::ROW_H;
        let head = R::new(card.x + 18.0, hy, card.w - 36.0, 46.0);
        let act = Act::ToggleAdv(0);
        if ui.hover == Some(act) {
            p.round(head, layout::R_CTL, with_alpha(t.text, 0x08));
        }
        // 三角：展开时朝下
        let cx = head.x + 6.0;
        let cy = head.cy();
        if adv_open {
            p.polyline(
                &[(cx - 3.5, cy - 1.5), (cx, cy + 2.0), (cx + 3.5, cy - 1.5)],
                t.text3,
                1.3,
            );
        } else {
            p.polyline(
                &[(cx - 1.5, cy - 3.5), (cx + 2.0, cy), (cx - 1.5, cy + 3.5)],
                t.text3,
                1.3,
            );
        }
        p.text(
            crate::tr!("高级"),
            R::new(head.x + 18.0, head.y, head.w - 30.0, head.h),
            13.0,
            false,
            t.text2,
            Align::Left,
        );
        ui.hot(head, act);
        p.hline(card.x, card.right(), head.bottom(), t.border);
    }
    if adv_open {
        // 角度微调滑块
        let sy = card.y + layout::ROW_H + 46.0;
        let area = R::new(card.x + 18.0, sy, card.w - 36.0, 46.0);
        let dev_val = st.map(|s| s.angle_tuning).unwrap_or(0);
        // 拖拽中优先用瞬时值：写设备要几十毫秒，只显示设备值的话滑块不跟手。
        let frac = ui
            .live_frac(Slide::Tune)
            .unwrap_or(((dev_val as f32) + 20.0) / 40.0);
        // 数字也跟着走，否则「滑块动了但数字不动」比不跟手更让人困惑。
        let val = (frac * 40.0 - 20.0).round() as i16;
        let ctl = row_label(p, area, crate::tr!("角度微调"), None, 260.0);
        let track = R::new(ctl.x, ctl.cy() - 9.0, 190.0, 18.0);
        p.slider(track, frac, st.is_some());
        ui.hot(track, Act::SetSlide(Slide::Tune, frac));
        p.text(
            &format!("{val:+}"),
            R::new(ctl.right() - 40.0, ctl.y, 40.0, ctl.h),
            12.0,
            false,
            t.text2,
            Align::Right,
        );
        row_rule(p, card, area);

        // 加减速：设备不支持，明确说明而不是画一个假控件
        let ny = sy + 46.0;
        let area = R::new(card.x + 18.0, ny, card.w - 36.0, 46.0);
        row_label(p, area, crate::tr!("加减速曲线"), None, 120.0);
        p.text(
            crate::tr!("本型号不支持"),
            R::new(area.right() - 110.0, area.y, 110.0, area.h),
            12.0,
            false,
            t.text3,
            Align::Right,
        );
    }
    c.y = card.bottom();

    // ---- 抬起距离 ----
    c.h2(p, crate::tr!("抬起距离"), false);
    let card = c.card(p, layout::ROW_H);
    {
        let area = row_area(card, card.y);
        let ctl = row_label(
            p,
            area,
            crate::tr!("抬起距离（LOD）"),
            Some(crate::tr!("低省电，高更容易追踪")),
            160.0,
        );
        let sel = st.map(|s| (s.lod as usize).min(1)).unwrap_or(usize::MAX);
        segmented(
            p,
            ui,
            R::new(ctl.x, ctl.cy() - 15.0, 160.0, 30.0),
            &["Low", "High"],
            sel,
            |i| Act::PickDrop(Drop::Lod, i),
        );
    }
    c.y = card.bottom() + 10.0;

    let nw = note(
        p,
        R::new(c.x, c.y, c.w, 20.0),
        crate::tr!("调整抬起距离会清除设备当前的表面校准，校准后可恢复最佳追踪效果。"),
        true,
    );
    c.y += nw;
}
