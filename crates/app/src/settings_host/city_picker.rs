//! Unified Direct2D searchable city picker backed by an instant local catalog
//! (Chinese, pinyin, initials, and English) plus debounced Open-Meteo geocoding.

use super::state::{DropdownAction, DropdownOption, DropdownState};
use super::HostState;
use pecofence_core::text_match::matches_terms;
use pecofence_core::widgets::{WeatherLocation, WidgetKind, WidgetSettings};
use serde_json::json;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub(super) const INPUT: &str = "widget_instance_city";
pub(super) const DEFAULT_INPUT: &str = "widget_weather_city";
pub(super) const RESULTS_READY: u32 = WM_APP + 83;
const UNSET: &str = "未设置";
const MAX_VISIBLE: usize = 9;

/// Curated cities for instant 0ms dropdown & offline pinyin/English search.
/// Tuple: `(name, region, search_aliases, latitude_e4, longitude_e4)`.
const CURATED_CITIES: &[(&str, &str, &str, i32, i32)] = &[
    ("北京", "直辖市", "beijing peking", 399042, 1164074),
    ("上海", "直辖市", "shanghai", 312304, 1214737),
    ("广州", "广东", "guangzhou canton", 231291, 1132644),
    ("深圳", "广东", "shenzhen", 225431, 1140579),
    ("杭州", "浙江", "hangzhou", 302741, 1201551),
    ("成都", "四川", "chengdu", 305728, 1040668),
    ("武汉", "湖北", "wuhan", 305928, 1143055),
    ("西安", "陕西", "xian", 343416, 1089398),
    ("重庆", "直辖市", "chongqing", 295630, 1065516),
    ("南京", "江苏", "nanjing", 320603, 1187969),
    ("天津", "直辖市", "tianjin", 390842, 1172010),
    ("苏州", "江苏", "suzhou", 312989, 1205853),
    ("长沙", "湖南", "changsha", 282282, 1129388),
    ("郑州", "河南", "zhengzhou", 347466, 1136253),
    ("青岛", "山东", "qingdao", 360671, 1203826),
    ("厦门", "福建", "xiamen", 244798, 1180894),
    ("大连", "辽宁", "dalian", 389140, 1216147),
    ("沈阳", "辽宁", "shenyang", 418057, 1234315),
    ("哈尔滨", "黑龙江", "harbin", 458038, 1265349),
    ("济南", "山东", "jinan", 366512, 1171201),
    ("福州", "福建", "fuzhou", 260745, 1192965),
    ("合肥", "安徽", "hefei", 318206, 1172272),
    ("昆明", "云南", "kunming", 250389, 1027183),
    ("宁波", "浙江", "ningbo", 298683, 1215440),
    ("无锡", "江苏", "wuxi", 314912, 1203119),
    ("珠海", "广东", "zhuhai", 222710, 1135767),
    ("佛山", "广东", "foshan", 230215, 1131214),
    ("东莞", "广东", "dongguan", 230207, 1137518),
    ("南宁", "广西", "nanning", 228170, 1083665),
    ("贵阳", "贵州", "guiyang", 266470, 1066302),
    ("海口", "海南", "haikou", 200440, 1101999),
    ("拉萨", "西藏", "lhasa", 296525, 911721),
    ("乌鲁木齐", "新疆", "urumqi", 438256, 876168),
    ("香港", "中国", "hongkong hong kong hk", 223193, 1141694),
    ("澳门", "中国", "macau macao", 221987, 1135439),
    ("台北", "台湾", "taipei", 250330, 1215654),
    ("东京", "日本", "tokyo", 356762, 1396503),
    ("首尔", "韩国", "seoul", 375665, 1269780),
    ("新加坡", "新加坡", "singapore sg", 13521, 1038198),
    ("纽约", "美国", "new york nyc", 407128, -740060),
    ("伦敦", "英国", "london uk", 515072, -1276),
    ("巴黎", "法国", "paris", 488566, 23522),
    ("悉尼", "澳大利亚", "sydney", -338688, 1512093),
];

pub(super) fn static_id(id: &str) -> Option<&'static str> {
    match id {
        INPUT => Some(INPUT),
        DEFAULT_INPUT => Some(DEFAULT_INPUT),
        _ => None,
    }
}

pub(super) fn default_text(settings: &WidgetSettings) -> String {
    settings.weather_city.trim().to_owned()
}

type Match = (String, WeatherLocation);
type Choice = (String, Option<WeatherLocation>);

struct SearchWorker {
    queries: Sender<(u64, String)>,
    results: Receiver<(u64, Vec<Match>)>,
}

impl SearchWorker {
    fn start(hwnd: HWND) -> std::io::Result<Self> {
        let (queries, requests) = mpsc::channel::<(u64, String)>();
        let (replies, results) = mpsc::channel();
        let hwnd = hwnd as usize;
        std::thread::Builder::new()
            .name("cleardesk-city-search".into())
            .spawn(move || {
                while let Ok(mut request) = requests.recv() {
                    loop {
                        match requests.recv_timeout(Duration::from_millis(220)) {
                            Ok(newer) => request = newer,
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    let (id, query) = request;
                    match pecofence_platform::weather::search_cities(&query) {
                        Ok(found) => {
                            if replies.send((id, found)).is_err() {
                                return;
                            }
                            unsafe { PostMessageW(hwnd as HWND, RESULTS_READY, 0, 0) };
                        }
                        Err(error) => {
                            tracing::debug!(%error, "city search unavailable");
                            let _ = replies.send((id, Vec::new()));
                            unsafe { PostMessageW(hwnd as HWND, RESULTS_READY, 0, 0) };
                        }
                    }
                }
            })?;
        Ok(Self { queries, results })
    }
}

fn curated_location(region: &str, latitude_e4: i32, longitude_e4: i32) -> WeatherLocation {
    WeatherLocation {
        region: region.to_owned(),
        latitude_e4,
        longitude_e4,
    }
}

fn matches_curated(name: &str, region: &str, aliases: &str, query: &str) -> bool {
    matches_terms(name, query) || matches_terms(region, query) || matches_terms(aliases, query)
}

fn build_rows(
    query: &str,
    current: Option<&Choice>,
    found: Vec<Match>,
    searching: bool,
) -> (Vec<Choice>, Vec<DropdownOption>, usize) {
    let q = query.trim();
    let mut rows: Vec<Choice> = Vec::with_capacity(MAX_VISIBLE);
    let mut options: Vec<DropdownOption> = Vec::with_capacity(MAX_VISIBLE);

    let push_row = |rows: &mut Vec<Choice>,
                    options: &mut Vec<DropdownOption>,
                    name: String,
                    location: Option<WeatherLocation>,
                    detail_override: Option<&str>| {
        if rows.len() >= MAX_VISIBLE {
            return;
        }
        let label = if name.is_empty() {
            UNSET.to_owned()
        } else {
            name.clone()
        };
        let detail = detail_override
            .map(str::to_owned)
            .or_else(|| location.as_ref().map(|l| l.region.clone()))
            .unwrap_or_default();
        let idx = rows.len();
        rows.push((name, location));
        options.push(DropdownOption::with_detail(label, detail, json!(idx)));
    };

    if q.is_empty() {
        push_row(&mut rows, &mut options, String::new(), None, None);
        if let Some((cur_name, cur_loc)) = current
            && !cur_name.is_empty()
            && !CURATED_CITIES
                .iter()
                .take(MAX_VISIBLE - 1)
                .any(|&(n, ..)| n == cur_name)
        {
            push_row(
                &mut rows,
                &mut options,
                cur_name.clone(),
                cur_loc.clone(),
                None,
            );
        }
        for &(name, region, _, lat, lon) in CURATED_CITIES {
            if rows.len() >= MAX_VISIBLE {
                break;
            }
            if !rows.iter().any(|(existing, _)| existing == name) {
                push_row(
                    &mut rows,
                    &mut options,
                    name.to_owned(),
                    Some(curated_location(region, lat, lon)),
                    None,
                );
            }
        }
        let selected = current
            .and_then(|(cur_name, _)| rows.iter().position(|(n, _)| n == cur_name))
            .unwrap_or(0);
        return (rows, options, selected);
    }

    for (name, location) in found {
        let duplicate = rows.iter().any(|(n, l)| {
            n == &name && l.as_ref().map(|x| x.region.as_str()) == Some(location.region.as_str())
        });
        if !duplicate {
            push_row(&mut rows, &mut options, name, Some(location), None);
        }
    }

    for &(name, region, aliases, lat, lon) in CURATED_CITIES {
        if rows.len() >= MAX_VISIBLE {
            break;
        }
        if matches_curated(name, region, aliases, q) && !rows.iter().any(|(n, _)| n == name) {
            push_row(
                &mut rows,
                &mut options,
                name.to_owned(),
                Some(curated_location(region, lat, lon)),
                None,
            );
        }
    }

    if rows.len() < MAX_VISIBLE && matches_terms(UNSET, q) {
        push_row(&mut rows, &mut options, String::new(), None, None);
    }

    // A manually typed city stays selectable even before geocoding completes or while offline.
    if rows.is_empty() {
        let detail = searching.then_some("搜索中…");
        push_row(&mut rows, &mut options, q.to_owned(), None, detail);
    }

    (rows, options, 0)
}

#[derive(Default)]
pub(super) struct CityPicker {
    rows: Vec<Choice>,
    active_query: String,
    searching: bool,
    generation: u64,
    worker: Option<SearchWorker>,
}

impl CityPicker {
    pub(super) fn dismiss(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.searching = false;
        self.active_query.clear();
    }

    fn lookup(&mut self, hwnd: HWND, query: &str) -> bool {
        if query.chars().count() < 2 {
            self.searching = false;
            return false;
        }
        if self.worker.is_none() {
            match SearchWorker::start(hwnd) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    tracing::warn!(%error, "could not start city search");
                    self.searching = false;
                    return false;
                }
            }
        }
        self.searching = true;
        if let Some(worker) = &self.worker {
            let _ = worker.queries.send((self.generation, query.to_owned()));
        }
        true
    }
}

impl HostState {
    pub(super) fn is_city_dropdown_open(&self, id: &str) -> bool {
        matches!(
            self.ui.dropdown.as_ref().map(|d| &d.on_select),
            Some(DropdownAction::PickCity(active)) if active == id
        )
    }

    fn active_city_input(&self) -> Option<&'static str> {
        if self.ui.active_page != super::Page::Widgets || !self.ui.search_query.trim().is_empty() {
            return None;
        }
        match &self.ui.widget_editor {
            None => Some(DEFAULT_INPUT),
            Some(editor) if editor.kind == WidgetKind::Weather => Some(INPUT),
            _ => None,
        }
    }

    fn city_choice(&self, id: &str) -> Choice {
        if id == INPUT
            && let Some(editor) = &self.ui.widget_editor
        {
            let weather = editor
                .weather
                .clone()
                .unwrap_or_else(|| self.state.settings.widgets.default_weather());
            return (weather.city, weather.location);
        }
        (
            self.ui.weather_city_draft.city.clone(),
            self.ui.weather_city_draft.location.clone(),
        )
    }

    fn set_city_choice(&mut self, id: &str, (city, location): Choice) {
        let draft = if id == INPUT
            && let Some(editor) = &mut self.ui.widget_editor
        {
            editor
                .weather
                .get_or_insert_with(|| self.state.settings.widgets.default_weather())
        } else {
            self.ui.weather_city_dirty = true;
            &mut self.ui.weather_city_draft
        };
        draft.city = city;
        draft.location = location;
    }

    pub(super) fn commit_default_weather_city(&mut self) {
        let draft = &self.ui.weather_city_draft;
        self.state.settings.widgets.weather_city = draft.city.trim().to_owned();
        self.state
            .settings
            .widgets
            .weather_location
            .clone_from(&draft.location);
        self.send(json!({
            "type": "action",
            "name": "setDefaultWeatherCity",
            "weather": draft,
        }));
        self.ui.weather_city_dirty = false;
    }

    fn anchor_for_city(&self, id: &str) -> Option<[f32; 4]> {
        self.ui
            .city_field_rect
            .filter(|(active, _)| *active == id)
            .map(|(_, rect)| rect)
    }

    fn show_city_dropdown(
        &mut self,
        id: &'static str,
        rect: [f32; 4],
        options: Vec<DropdownOption>,
        selected: usize,
    ) {
        if self.is_city_dropdown_open(id)
            && let Some(dd) = self.ui.dropdown.as_mut()
        {
            dd.anchor_x = rect[0];
            dd.anchor_y = rect[3] + 4.0;
            dd.width = (rect[2] - rect[0]).max(220.0);
            dd.selected = selected.min(options.len().saturating_sub(1));
            dd.options = options;
            return;
        }
        let dd = DropdownState {
            anchor_x: rect[0],
            anchor_y: rect[3] + 4.0,
            width: (rect[2] - rect[0]).max(220.0),
            options,
            selected,
            on_select: DropdownAction::PickCity(id.to_owned()),
        };
        self.open_dropdown(rect, dd);
    }

    pub(super) fn open_city_picker(&mut self, id: &'static str) {
        let Some(rect) = self.anchor_for_city(id) else {
            return;
        };
        self.city_picker.dismiss();
        let current = self.city_choice(id);
        let (rows, options, selected) = build_rows("", Some(&current), Vec::new(), false);
        self.city_picker.rows = rows;
        self.show_city_dropdown(id, rect, options, selected);
        self.edits.focus_by_id(id);
        self.request_paint();
    }

    pub(super) fn on_city_edit_changed(&mut self, id: &'static str, text: String) {
        self.city_picker.dismiss();
        let query = text.trim().to_owned();
        self.set_city_choice(id, (text, None));
        self.city_picker.active_query.clone_from(&query);
        let searching = self.city_picker.lookup(self.hwnd.0.cast(), &query);
        let current = query.is_empty().then(|| self.city_choice(id));
        let (rows, options, selected) = build_rows(&query, current.as_ref(), Vec::new(), searching);
        self.city_picker.rows = rows;
        if let Some(rect) = self.anchor_for_city(id) {
            self.show_city_dropdown(id, rect, options, selected);
        }
        self.request_paint();
    }

    pub(super) fn pick_city_row(&mut self, id: &str, idx: usize) {
        let Some(choice) = self.city_picker.rows.get(idx).cloned() else {
            return;
        };
        self.city_picker.dismiss();
        let text = choice.0.clone();
        self.set_city_choice(id, choice);
        self.edits.force_text(id, &text);
        if id == DEFAULT_INPUT {
            self.commit_default_weather_city();
        }
        self.request_paint();
    }

    pub(super) fn on_city_key(&mut self, id: &'static str, vk: u32) -> bool {
        let now = Instant::now();
        match vk as u16 {
            VK_DOWN => {
                if self.is_city_dropdown_open(id)
                    && let Some(dd) = self.ui.dropdown.as_mut()
                    && !dd.options.is_empty()
                {
                    dd.selected = (dd.selected + 1) % dd.options.len();
                    self.request_paint();
                    return true;
                }
                self.open_city_picker(id);
                true
            }
            VK_UP => {
                if self.is_city_dropdown_open(id)
                    && let Some(dd) = self.ui.dropdown.as_mut()
                    && !dd.options.is_empty()
                {
                    dd.selected = if dd.selected == 0 {
                        dd.options.len() - 1
                    } else {
                        dd.selected - 1
                    };
                    self.request_paint();
                    return true;
                }
                false
            }
            VK_RETURN => {
                if self.is_city_dropdown_open(id)
                    && let Some(sel) = self.ui.dropdown.as_ref().map(|d| d.selected)
                {
                    self.handle_dropdown_pick(sel);
                    self.request_paint();
                    return true;
                }
                if id == DEFAULT_INPUT && self.ui.weather_city_dirty {
                    self.commit_default_weather_city();
                    self.request_paint();
                    return true;
                }
                false
            }
            VK_ESCAPE => {
                if self.is_city_dropdown_open(id) {
                    self.city_picker.dismiss();
                    self.dismiss_dropdown(now);
                    self.request_paint();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub(super) fn city_results(&mut self) {
        let Some((id, found)) = self
            .city_picker
            .worker
            .as_ref()
            .and_then(|w| w.results.try_iter().last())
        else {
            return;
        };
        if id != self.city_picker.generation {
            return;
        }
        self.city_picker.searching = false;
        let Some(field) = self.active_city_input() else {
            return;
        };
        if !self.is_city_dropdown_open(field) {
            return;
        }
        let query = self.city_picker.active_query.clone();
        if query.is_empty() {
            return;
        }
        let (rows, options, selected) = build_rows(&query, None, found, false);
        self.city_picker.rows = rows;
        if let Some(rect) = self.anchor_for_city(field) {
            self.show_city_dropdown(field, rect, options, selected);
        }
        self.request_paint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn city_rows_support_pinyin_initials_english_and_unset() {
        let (rows, options, selected) = build_rows("", None, Vec::new(), false);
        assert_eq!(selected, 0);
        assert_eq!(rows[0].0, "");
        assert_eq!(options[0].label, "未设置");
        assert!(rows.len() == MAX_VISIBLE);

        let (rows, options, _) = build_rows("cd", None, Vec::new(), false);
        assert_eq!(rows[0].0, "成都");
        assert_eq!(options[0].detail, "四川");

        let (rows, _, _) = build_rows("tokyo", None, Vec::new(), false);
        assert_eq!(rows[0].0, "东京");

        let (rows, options, _) = build_rows("大理", None, Vec::new(), true);
        assert_eq!(rows[0].0, "大理");
        assert_eq!(options[0].detail, "搜索中…");
    }
}
