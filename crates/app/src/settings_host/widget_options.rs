//! Clean per-widget settings editor (Linear / Apple Notes layout).

use super::city_picker;
use super::pages::draw_section_header;
use super::painter::Canvas;
use super::state::{DropdownAction, InlineEditSpec, UiSessionState, WidgetEditor};
use super::style::{AnimState, BtnVariant, CARD_RADIUS, CTRL_RADIUS, HitId, Page, with_alpha};
use super::HostState;
use pecofence_core::widgets::{WeatherSource, WidgetKind, WidgetSettings};
use serde_json::json;
use std::time::Instant;

const ROW_H: f32 = 44.0;
const SLIDER_H: f32 = 58.0;
const SECTION_GAP: f32 = 20.0;

impl HostState {
    pub(super) fn edit_widget(&mut self, id: &str) {
        let Some(item) = self.state.widgets.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let Some(kind) = WidgetKind::parse(item.kind) else {
            return;
        };
        let now = Instant::now();
        self.city_picker.dismiss();
        self.dismiss_dropdown(now);
        let city = item
            .weather
            .as_ref()
            .map(|w| w.city.trim().to_owned())
            .unwrap_or_else(|| city_picker::default_text(&self.state.settings.widgets));
        self.edits.force_text(city_picker::INPUT, &city);
        self.ui.widget_editor = Some(WidgetEditor {
            id: item.id.clone(),
            kind,
            content: item.content.clone(),
            opacity: item.opacity,
            weather: item.weather.clone(),
        });
        self.ui.search_query.clear();
        self.anim.snap_scroll(0.0, now);
        self.edits.force_text("search", "");
        self.set_page(Page::Widgets);
    }

    pub(super) fn close_widget_editor(&mut self) {
        let now = Instant::now();
        self.city_picker.dismiss();
        self.dismiss_dropdown(now);
        self.ui.widget_editor = None;
        self.anim.snap_scroll(0.0, now);
        self.request_paint();
    }

    pub(super) fn set_widget_weather_source(&mut self, source: WeatherSource) {
        let Some(editor) = &mut self.ui.widget_editor else {
            return;
        };
        let weather = editor
            .weather
            .get_or_insert_with(|| self.state.settings.widgets.default_weather());
        weather.source = source;
        self.request_paint();
    }

    pub(super) fn widget_editor_action(&mut self, action: &str) {
        let Some(editor) = &mut self.ui.widget_editor else {
            return;
        };
        match action {
            "defaultWidget" => {
                let now = Instant::now();
                self.city_picker.dismiss();
                editor.opacity = None;
                editor.weather = None;
                editor.content = Default::default();
                let default_city = city_picker::default_text(&self.state.settings.widgets);
                self.edits.force_text(city_picker::INPUT, &default_city);
                self.dismiss_dropdown(now);
            }
            "saveWidget" => {
                let now = Instant::now();
                if let Some(weather) = &mut editor.weather {
                    weather.city = weather.city.trim().to_owned();
                }
                let message = json!({
                    "type": "action",
                    "name": "saveWidgetOptions",
                    "id": editor.id,
                    "opacity": editor.opacity,
                    "weather": editor.weather,
                    "content": editor.content,
                });
                self.send(message);
                self.city_picker.dismiss();
                self.dismiss_dropdown(now);
                self.ui.widget_editor = None;
                self.anim.snap_scroll(0.0, now);
            }
            "cancelWidget" => {
                self.close_widget_editor();
                return;
            }
            _ => {}
        }
        self.request_paint();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    c: &Canvas<'_>,
    ui: &mut UiSessionState,
    defaults: &WidgetSettings,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    x: f32,
    mut y: f32,
    w: f32,
    focused: Option<&str>,
) -> f32 {
    let Some(editor) = ui.widget_editor.clone() else {
        return y;
    };
    let city_open = matches!(
        ui.dropdown.as_ref().map(|d| &d.on_select),
        Some(DropdownAction::PickCity(active)) if active == city_picker::INPUT
    );
    let action = |name: &str| Some(HitId::WidgetAction(name.to_owned(), editor.id.clone()));
    let left = x + 14.0;
    let right = x + w - 14.0;

    if editor.kind == WidgetKind::Weather {
        y = draw_section_header(c, "天气", x, y, w);
        c.draw_card([x, y, x + w, y + ROW_H * 2.0], CARD_RADIUS, 0.0);

        // Row 1: Searchable City Combobox
        let combo_w = (w * 0.44).clamp(210.0, 260.0);
        c.text([left, y, right - combo_w - 12.0, y + ROW_H], "城市", &c.fonts.body, c.pal.text);
        let city = editor
            .weather
            .as_ref()
            .map(|v| v.city.clone())
            .unwrap_or_else(|| city_picker::default_text(defaults));
        let city_rect = [right - combo_w, y + 7.0, right, y + 37.0];
        ui.city_field_rect = Some((city_picker::INPUT, city_rect));
        let edit_rect = c.draw_city_combobox(
            city_rect,
            city_picker::INPUT,
            focused == Some(city_picker::INPUT),
            city_open,
            anim,
            now,
        );
        edits.push(InlineEditSpec {
            id: city_picker::INPUT.into(),
            rect_dips: edit_rect,
            text: city,
            placeholder: "请选择城市",
            numeric: false,
        });
        y += ROW_H;

        // Row 2: Weather Data Source Segmented Control
        c.line([left, y], [right, y], c.pal.divider, 1.0);
        c.text([left, y, right - 216.0, y + ROW_H], "数据源", &c.fonts.body, c.pal.text);
        let source = editor
            .weather
            .as_ref()
            .map_or(WeatherSource::default(), |v| v.source);
        c.draw_segmented_choice(
            [right - 204.0, y + 7.0, right, y + 37.0],
            &[
                (WeatherSource::OpenMeteo, "Open-Meteo"),
                (WeatherSource::WttrIn, "wttr.in"),
            ],
            source,
            HitId::WidgetSource,
            anim,
            now,
        );
        y += ROW_H + SECTION_GAP;
    }

    // Display Content Card
    let fields = editor.kind.display_fields();
    y = draw_section_header(c, "显示内容", x, y, w);
    c.draw_card([x, y, x + w, y + fields.len() as f32 * ROW_H], CARD_RADIUS, 0.0);
    for (i, &(field, label)) in fields.iter().enumerate() {
        if i > 0 {
            c.line([left, y], [right, y], c.pal.divider, 1.0);
        }
        let hit = HitId::WidgetField(field);
        let ht = anim.hover_t(&hit, now);
        if ht > 0.01 {
            c.fill_rounded(
                [x + 4.0, y + 3.0, x + w - 4.0, y + ROW_H - 3.0],
                CTRL_RADIUS,
                with_alpha(c.pal.nav_hover, ht * 1.4),
            );
        }
        c.text([left, y, right - 54.0, y + ROW_H], label, &c.fonts.body, c.pal.text);
        c.add_hit([x, y, right - 44.0, y + ROW_H], hit.clone(), true);
        let t = anim.toggle_value(&format!("widget_field:{field:?}"), editor.content.shows(field), now);
        c.draw_toggle(right, y + ROW_H * 0.5, t, Some(hit), false, anim, now);
        y += ROW_H;
    }
    y += SECTION_GAP;

    // Opacity Card (Direct Slider + optional one-click Follow Global reset)
    y = draw_section_header(c, "外观", x, y, w);
    c.draw_card([x, y, x + w, y + SLIDER_H], CARD_RADIUS, 0.0);
    let effective_opacity = editor.opacity.unwrap_or(defaults.opacity) as f32;
    c.text([left, y + 8.0, right - 150.0, y + 28.0], "不透明度", &c.fonts.body, c.pal.text);
    if let Some(custom) = editor.opacity {
        c.text(
            [right - 134.0, y + 8.0, right - 74.0, y + 28.0],
            &format!("{custom}%"),
            &c.fonts.small_right,
            c.pal.muted,
        );
        c.draw_button(
            [right - 66.0, y + 6.0, right, y + 28.0],
            "跟随全局",
            BtnVariant::Secondary,
            Some(HitId::WidgetOpacityReset),
            false,
            anim,
            now,
        );
    } else {
        c.text(
            [right - 140.0, y + 8.0, right, y + 28.0],
            &format!("跟随全局 · {}%", defaults.opacity),
            &c.fonts.small_right,
            c.pal.muted,
        );
    }
    c.draw_slider(
        [left, y + 30.0, right, y + 52.0],
        20.0,
        100.0,
        effective_opacity,
        HitId::WidgetOpacitySlider,
        false,
        anim,
        now,
    );
    y += SLIDER_H + SECTION_GAP;

    // Footer Actions
    for (btn_x, btn_w, label, name, variant) in [
        (x, 88.0, "恢复默认", "defaultWidget", BtnVariant::Secondary),
        (x + w - 146.0, 68.0, "取消", "cancelWidget", BtnVariant::Secondary),
        (x + w - 70.0, 70.0, "保存", "saveWidget", BtnVariant::Primary),
    ] {
        c.draw_button(
            [btn_x, y, btn_x + btn_w, y + 32.0],
            label,
            variant,
            action(name),
            false,
            anim,
            now,
        );
    }
    y + 52.0
}
