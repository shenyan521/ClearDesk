//! Typed state projection, dropdown definitions, rules/snapshots helpers,
//! and Ctrl+F search index over all active Settings pages.

use super::style::{FenceSubTab, HotkeyTarget, Page};
use pecofence_platform::RECT as Rect;
use pecofence_core::{
    LabelColor, Settings, ShowDesktopSetting, TabBar, ThemeSetting, TitleAlign,
    dock::{DockMaterial, DockPosition},
    rules::{Cond, Rule, RuleSet, Target, TypeCategory},
};
use pecofence_render::theme::ThemeMode;
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HotkeySummary {
    pub mods: u32,
    pub vk: u32,
    pub label: String,
}

#[derive(Clone, Debug, Default)]
pub struct PeekHotkeyState {
    pub chosen: Option<HotkeySummary>,
    pub active: Option<HotkeySummary>,
    pub presets: Vec<HotkeySummary>,
}

#[derive(Clone, Debug)]
pub struct FenceViewState {
    pub id: String,
    pub title: String,
    pub item_count: usize,
    pub active: bool,
    pub window_visible: bool,
    pub rolled_up: bool,
    pub enabled: bool,
    pub rect: Rect,
    pub layout: &'static str,
    pub sort: &'static str,
    pub reverse: bool,
    pub group_by_date: bool,
    pub label_lines: u8,
    pub source_path: Option<String>,
    pub native_enabled: bool,
    pub android_folder: bool,
    pub kind: &'static str,
    pub icon_size: Option<u32>,
    pub spacing: &'static str,
    pub auto_height: bool,
    pub locked: bool,
    pub exclude_from_quick_hide: bool,
    pub opacity: &'static str,
    pub background_transparency: Option<u8>,
    pub tint: Option<String>,
    pub tint_title_only: bool,
    pub tab_color: Option<String>,
    pub title_color: String,
    pub title_size: &'static str,
    pub title_on_hover: &'static str,
    pub hide_when_empty: bool,
    pub portal_navigate: bool,
    pub portal_title_icon: bool,
}

impl FenceViewState {
    pub fn combo_value(&self, prop: &str) -> Option<String> {
        Some(match prop {
            "layout" => self.layout.to_string(),
            "iconSize" => self.icon_size?.to_string(),
            "spacing" => self.spacing.to_string(),
            "titleSize" => self.title_size.to_string(),
            "titleColor" => self.title_color.clone(),
            "titleOnHover" => self.title_on_hover.to_string(),
            "sort" => self.sort.to_string(),
            _ => return None,
        })
    }

    pub fn apply_ui_prop(&mut self, prop: &str, value: &Value) {
        match prop {
            "nativeEnabled" => {
                if let Some(b) = value.as_bool() {
                    self.native_enabled = b;
                }
            }
            "locked" => {
                if let Some(b) = value.as_bool() {
                    self.locked = b;
                }
            }
            "autoHeight" => {
                if let Some(b) = value.as_bool() {
                    self.auto_height = b;
                }
            }
            "excludeFromQuickHide" => {
                if let Some(b) = value.as_bool() {
                    self.exclude_from_quick_hide = b;
                }
            }
            "hideWhenEmpty" => {
                if let Some(b) = value.as_bool() {
                    self.hide_when_empty = b;
                }
            }
            "tintTitleOnly" => {
                if let Some(b) = value.as_bool() {
                    self.tint_title_only = b;
                }
            }
            "portalNavigate" => {
                if let Some(b) = value.as_bool() {
                    self.portal_navigate = b;
                }
            }
            "portalTitleIcon" => {
                if let Some(b) = value.as_bool() {
                    self.portal_title_icon = b;
                }
            }
            "reverse" => {
                if let Some(b) = value.as_bool() {
                    self.reverse = b;
                }
            }
            "groupByDate" => {
                if let Some(b) = value.as_bool() {
                    self.group_by_date = b;
                }
            }
            "backgroundTransparency" => {
                self.background_transparency = value.as_u64().map(|n| n as u8);
            }
            "tint" => self.tint = value.as_str().map(str::to_string),
            "tabColor" => self.tab_color = value.as_str().map(str::to_string),
            "iconSize" => self.icon_size = value.as_u64().map(|n| n as u32),
            "layout" => {
                if let Some(s) = value.as_str() {
                    self.layout = match s {
                        "list" => "list",
                        "details" => "details",
                        _ => "icons",
                    };
                }
            }
            "spacing" => {
                if let Some(s) = value.as_str() {
                    self.spacing = match s {
                        "compact" => "compact",
                        "loose" => "loose",
                        _ => "normal",
                    };
                }
            }
            "titleSize" => {
                if let Some(s) = value.as_str() {
                    self.title_size = match s {
                        "small" => "small",
                        "large" => "large",
                        "extraLarge" => "extraLarge",
                        _ => "normal",
                    };
                }
            }
            "titleColor" => {
                if let Some(s) = value.as_str() {
                    self.title_color = s.to_string();
                }
            }
            "titleOnHover" => {
                if let Some(s) = value.as_str() {
                    self.title_on_hover = match s {
                        "hover" => "hover",
                        "always" => "always",
                        _ => "default",
                    };
                }
            }
            "sort" => {
                if let Some(s) = value.as_str() {
                    self.sort = match s {
                        "name" => "name",
                        "type" => "type",
                        "date" => "date",
                        "size" => "size",
                        "openCount" => "openCount",
                        _ => "manual",
                    };
                }
            }
            _ => {}
        }
    }
}

impl Default for FenceViewState {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            item_count: 0,
            active: true,
            window_visible: true,
            rolled_up: false,
            enabled: true,
            rect: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            layout: "icons",
            sort: "manual",
            reverse: false,
            group_by_date: false,
            label_lines: 2,
            source_path: None,
            native_enabled: true,
            android_folder: false,
            kind: "virtual",
            icon_size: None,
            spacing: "normal",
            auto_height: false,
            locked: false,
            exclude_from_quick_hide: false,
            opacity: "default",
            background_transparency: None,
            tint: None,
            tint_title_only: false,
            tab_color: None,
            title_color: "theme".into(),
            title_size: "normal",
            title_on_hover: "default",
            hide_when_empty: false,
            portal_navigate: true,
            portal_title_icon: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WidgetViewState {
    pub id: String,
    pub kind: &'static str,
    pub title: &'static str,
    pub locked: bool,
    pub opacity: Option<u8>,
    pub weather: Option<pecofence_core::widgets::WeatherConfig>,
    pub content: pecofence_core::widgets::WidgetContent,
    pub status: &'static str,
    pub overlapping_fence: bool,
    pub visible: bool,
}

#[derive(Clone, Debug)]
pub struct SnapshotViewItem {
    pub id: String,
    pub name: String,
    pub date: String,
    pub fence_count: usize,
}

#[derive(Clone, Debug)]
pub struct BackupViewItem {
    pub path: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct MonitorViewItem {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct SettingsState {
    pub settings: Settings,
    pub desktop_icons_hidden: bool,
    pub rules: RuleSet,
    pub fences: Vec<FenceViewState>,
    pub widgets: Vec<WidgetViewState>,
    pub snapshots: Vec<SnapshotViewItem>,
    pub backups: Vec<BackupViewItem>,
    pub monitors: Vec<MonitorViewItem>,
    pub tint_palette: Vec<String>,
    pub version: &'static str,
    pub config_path: String,
    pub memory_mb: u64,
    pub item_count: usize,
    pub theme_mode: ThemeMode,
    pub accent: String,
    pub peek_hotkey: PeekHotkeyState,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            desktop_icons_hidden: false,
            rules: RuleSet::default(),
            fences: Vec::new(),
            widgets: Vec::new(),
            snapshots: Vec::new(),
            backups: Vec::new(),
            monitors: Vec::new(),
            tint_palette: Vec::new(),
            version: env!("CLEARDESK_VERSION"),
            config_path: String::new(),
            memory_mb: 0,
            item_count: 0,
            theme_mode: ThemeMode::Light,
            accent: String::new(),
            peek_hotkey: PeekHotkeyState::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DropdownOption {
    pub label: String,
    pub detail: String,
    pub value: Value,
}

impl DropdownOption {
    pub fn new(label: impl Into<String>, value: Value) -> Self {
        Self {
            label: label.into(),
            detail: String::new(),
            value,
        }
    }

    pub fn with_detail(label: impl Into<String>, detail: impl Into<String>, value: Value) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            value,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DropdownState {
    pub anchor_x: f32,
    pub anchor_y: f32,
    pub width: f32,
    pub options: Vec<DropdownOption>,
    pub selected: usize,
    pub on_select: DropdownAction,
}

#[derive(Clone, Debug)]
pub enum DropdownAction {
    SetSetting(String),
    SetFenceProp { fence_id: String, prop: String },
    SetFenceInt { fence_id: String, prop: String },
    RuleTargetFence,
    SwapMonitorA,
    SwapMonitorB,
    PickCity(String),
}

#[derive(Clone, Debug)]
pub struct InlineEditSpec {
    pub id: String,
    pub rect_dips: [f32; 4],
    pub text: String,
    pub placeholder: &'static str,
    pub numeric: bool,
}

#[derive(Clone, Debug)]
pub struct SearchCatalogItem {
    pub page: Page,
    pub anchor: String,
    pub title: &'static str,
    pub keywords: &'static str,
}

pub const SEARCH_CATALOG: &[SearchCatalogItem] = &[
    SearchCatalogItem { page: Page::General, anchor: String::new(), title: "快捷搜索", keywords: "搜索条 搜索框 快捷键 双击 Ctrl Alt 空格 搜索结果优先级 排序 桌面优先 开始菜单优先 应用优先 拼音 首字母 launcher search" },
    SearchCatalogItem { page: Page::General, anchor: String::new(), title: "Dock 模式", keywords: "dock mode 桌面 形态 模式" },
    SearchCatalogItem { page: Page::General, anchor: String::new(), title: "开机自启动", keywords: "autostart startup 开机 启动" },
    SearchCatalogItem { page: Page::General, anchor: String::new(), title: "界面语言", keywords: "language 语言 中文 英文 english" },
    SearchCatalogItem { page: Page::General, anchor: String::new(), title: "双击空白隐藏分区", keywords: "quickhide 双击 隐藏" },
    SearchCatalogItem { page: Page::General, anchor: String::new(), title: "分区速览与快捷键", keywords: "peek hotkey 分区 速览 快捷键" },
    SearchCatalogItem { page: Page::General, anchor: String::new(), title: "收起与标签", keywords: "rollup hoverpeek pushneighbors 收起 展开 分页" },
    SearchCatalogItem { page: Page::Appearance, anchor: String::new(), title: "外观模式", keywords: "theme dark light 主题 深色 浅色" },
    SearchCatalogItem { page: Page::Appearance, anchor: String::new(), title: "背景透明度", keywords: "transparency 透明 背景" },
    SearchCatalogItem { page: Page::Appearance, anchor: String::new(), title: "图标大小与标签颜色", keywords: "iconsize labelcolor 图标 字体 颜色" },
    SearchCatalogItem { page: Page::Appearance, anchor: String::new(), title: "标题与标签栏样式", keywords: "titlealign tabbar 标题 分页 滚动条" },
    SearchCatalogItem { page: Page::Fences, anchor: String::new(), title: "分区管理与配色", keywords: "fence portal 新建 分区 颜色 透明度 位置 映射" },
    SearchCatalogItem { page: Page::Dock, anchor: String::new(), title: "Dock 位置、材质与常用分组", keywords: "dock position material reflection column 倒影" },
    SearchCatalogItem { page: Page::Widgets, anchor: String::new(), title: "外设电量", keywords: "widget 小组件 2.4g 蓝牙 鼠标 键盘 耳机 电量 刷新 最大化 暂停 重叠" },
    SearchCatalogItem { page: Page::Tools, anchor: String::new(), title: "截图与 PrintScreen", keywords: "capture screenshot printscreen 截图 热键" },
    SearchCatalogItem { page: Page::Clipboard, anchor: String::new(), title: "剪贴板", keywords: "clipboard win+v ocr 快捷键 暂停记录 保留天数 隐私 排除" },
    SearchCatalogItem { page: Page::Layout, anchor: String::new(), title: "图标排列与边缘吸附", keywords: "arrange flow snap 整理 吸附 间距" },
    SearchCatalogItem { page: Page::Layout, anchor: String::new(), title: "自动分类规则", keywords: "rules template 规则 分类 模板" },
    SearchCatalogItem { page: Page::Layout, anchor: String::new(), title: "布局快照、双屏与备份", keywords: "snapshot backup export import monitor 快照 备份 双屏" },
    SearchCatalogItem { page: Page::About, anchor: String::new(), title: "版本、桌面图标恢复与快捷操作", keywords: "about manual repair icons 关于 手册 恢复 图标" },
];

pub fn setting_bool(s: &Settings, path: &str) -> bool {
    match path {
        "launcher.enabled" => s.launcher.enabled,
        "launcher.doubleCtrl" => s.launcher.double_ctrl,
        "launcher.commonFolders" => s.launcher.common_folders,
        "desktopDockMode" => s.desktop_dock_mode,
        "autostart" => s.autostart,
        "quickHide.enabled" => s.quick_hide.enabled,
        "offerNewFence" => s.offer_new_fence,
        "peek.enabled" => s.peek.enabled,
        "peek.dim" => s.peek.dim,
        "rollUp.hoverPeek" => s.roll_up.hover_peek,
        "rollUp.clickToExpand" => s.roll_up.click_to_expand,
        "rollUp.pushNeighbors" => s.roll_up.push_neighbors,
        "rollUp.switchTabOnHover" => s.roll_up.switch_tab_on_hover,
        "rollUp.titleOnHover" => s.roll_up.title_on_hover,
        "rollUp.hideCountAndChevron" => s.roll_up.hide_count_and_chevron,
        "rollUp.hideInactiveScrollbar" => s.roll_up.hide_inactive_scrollbar,
        "dock.doubleClickSwitch" => s.dock.double_click_switch,
        "dock.reflection" => s.dock.reflection,
        "dock.smartHide" => s.dock.smart_hide,
        "widgets.enabled" => s.widgets.enabled,
        "widgets.pauseWhenMaximized" => s.widgets.pause_when_maximized,
        "widgets.showInDockMode" => s.widgets.show_in_dock_mode,
        "widgets.hideOnFenceOverlap" => s.widgets.hide_on_fence_overlap,
        "autoArrangeFences" => s.auto_arrange_fences,
        "autoArrangeDesktop" => s.auto_arrange_desktop,
        "snapDroppedIcons" => s.snap_dropped_icons,
        "snapping.enabled" => s.snapping.enabled,
        "tools.captureEnabled" => s.tools.capture_enabled,
        "tools.printScreen" => s.tools.print_screen,
        "clipboard.enabled" => s.clipboard.enabled,
        "clipboard.paused" => s.clipboard.paused,
        "clipboard.takeWinV" => s.clipboard.take_win_v,
        "clipboard.ignoreConfidential" => s.clipboard.ignore_confidential,
        "clipboard.autoOcr" => s.clipboard.auto_ocr,
        _ => {
            debug_assert!(false, "unknown bool setting path: {path}");
            false
        }
    }
}

pub fn setting_str<'a>(s: &'a Settings, path: &str) -> &'a str {
    match path {
        "launcher.theme" => &s.launcher.theme,
        "launcher.priority" => {
            use pecofence_core::launcher::Priority;
            match s.launcher.priority {
                Priority::Desktop => "desktop",
                Priority::StartMenu => "startMenu",
                Priority::Apps => "apps",
                Priority::Name => "name",
            }
        }
        "language" => s.language.tag(),
        "showDesktop" => match s.show_desktop {
            ShowDesktopSetting::KeepVisible => "keepVisible",
            ShowDesktopSetting::HideWithDesktop => "hideWithDesktop",
        },
        "theme" => match s.theme {
            ThemeSetting::FollowWindowsMode => "followWindowsMode",
            ThemeSetting::FollowAppMode => "followAppMode",
            ThemeSetting::Light => "light",
            ThemeSetting::Dark => "dark",
        },
        "labelColor" => match s.label_color {
            LabelColor::Auto => "auto",
            LabelColor::White => "white",
            LabelColor::Black => "black",
        },
        "titleAlign" => match s.title_align {
            TitleAlign::Left => "left",
            TitleAlign::Center => "center",
            TitleAlign::Right => "right",
        },
        "tabBar" => match s.tab_bar {
            TabBar::Top => "top",
            TabBar::Left => "left",
        },
        "dock.position" => match s.dock.position {
            DockPosition::Bottom => "bottom",
            DockPosition::Top => "top",
            DockPosition::Left => "left",
            DockPosition::Right => "right",
        },
        "dock.material" => match s.dock.material {
            DockMaterial::Acrylic => "acrylic",
            DockMaterial::Transparent => "transparent",
            DockMaterial::Dark => "dark",
            DockMaterial::Light => "light",
        },
        "itemFlow" => s.item_flow.as_str(),
        "clipboard.positionMode" => s.clipboard.position_mode.as_str(),
        "clipboard.triggerMode" => s.clipboard.trigger_mode.as_str(),
        "clipboard.blurBehavior" => s.clipboard.blur_behavior.as_str(),
        "widgets.weatherCity" => s.widgets.weather_city.as_str(),
        _ => {
            debug_assert!(false, "unknown str setting path: {path}");
            ""
        }
    }
}

pub fn setting_i64(s: &Settings, path: &str) -> i64 {
    match path {
        "launcher.width" => s.launcher.width as i64,
        "launcher.rows" => s.launcher.rows as i64,
        "iconSize" => s.icon_size as i64,
        "dock.iconSize" => s.dock.icon_size as i64,
        "clipboard.maxHistory" => i64::from(s.clipboard.max_history),
        "clipboard.retentionDays" => i64::from(s.clipboard.retention_days),
        "clipboard.maxImageMib" => i64::from(s.clipboard.max_image_mib),
        _ => {
            debug_assert!(false, "unknown int setting path: {path}");
            0
        }
    }
}

pub fn setting_f32(s: &Settings, path: &str) -> f32 {
    match path {
        "backgroundTransparency" => s.background_transparency as f32,
        "dock.columns" => s.dock.columns as f32,
        "widgets.pollIntervalSecs" => s.widgets.poll_interval_secs as f32,
        "widgets.opacity" => s.widgets.opacity as f32,
        "snapping.gapPx" => s.snapping.gap_px as f32,
        _ => {
            debug_assert!(false, "unknown f32 setting path: {path}");
            0.0
        }
    }
}

pub fn search_matches(query: &str) -> Vec<&'static SearchCatalogItem> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    SEARCH_CATALOG
        .iter()
        .filter(|item| {
            item.title.to_ascii_lowercase().contains(&q)
                || item.keywords.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

pub fn format_hotkey_label(hotkey: &str, empty_fallback: &str) -> String {
    let t = hotkey.trim();
    if t.is_empty() {
        empty_fallback.to_string()
    } else {
        t.to_string()
    }
}

/// Interactive state scoped to Settings pages (persisted across renders & refreshes).
#[derive(Clone, Debug)]
pub struct WidgetEditor {
    pub id: String,
    pub opacity: Option<u8>,
    pub weather: Option<pecofence_core::widgets::WeatherConfig>,
    pub kind: pecofence_core::widgets::WidgetKind,
    pub content: pecofence_core::widgets::WidgetContent,
}

pub struct UiSessionState {
    pub active_page: Page,
    pub search_query: String,
    pub selected_fence_id: String,
    pub fence_sub_tab: FenceSubTab,
    pub recording_hotkey: Option<HotkeyTarget>,
    pub snapshot_name_draft: String,
    pub rule_name_draft: String,
    pub rule_pattern_draft: String,
    pub rule_target_id: String,
    pub weather_city_draft: pecofence_core::widgets::WeatherConfig,
    pub weather_city_dirty: bool,
    pub city_field_rect: Option<(&'static str, [f32; 4])>,
    pub widget_editor: Option<WidgetEditor>,
    pub swap_monitor_a: usize,
    pub swap_monitor_b: usize,
    pub drag_slider: Option<SliderDrag>,
    pub scroll_drag: Option<(f32, f32)>,
    pub dropdown: Option<DropdownState>,
}

#[derive(Clone, Debug)]
pub struct SliderDrag {
    pub rect_x: f32,
    pub rect_w: f32,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub current: f32,
    pub kind: SliderTarget,
}

#[derive(Clone, Debug)]
pub enum SliderTarget {
    Setting(String),
    GlobalTransparency,
    FenceTransparency(String),
    WidgetEditorOpacity,
}

impl Default for UiSessionState {
    fn default() -> Self {
        Self {
            active_page: Page::General,
            search_query: String::new(),
            selected_fence_id: String::new(),
            fence_sub_tab: FenceSubTab::General,
            recording_hotkey: None,
            snapshot_name_draft: String::new(),
            rule_name_draft: String::new(),
            rule_pattern_draft: String::new(),
            rule_target_id: String::new(),
            weather_city_draft: Default::default(),
            weather_city_dirty: false,
            city_field_rect: None,
            widget_editor: None,
            swap_monitor_a: 0,
            swap_monitor_b: 1,
            drag_slider: None,
            scroll_drag: None,
            dropdown: None,
        }
    }
}

pub const DEFAULT_RULE_TARGET: &str = "默认分区";

pub fn rule_templates() -> Vec<(&'static str, String)> {
    pecofence_core::rules::Template::ALL
        .into_iter()
        .map(|t| (t.key(), t.title()))
        .collect()
}

pub fn describe_rule(rule: &Rule, fences: &[FenceViewState]) -> String {
    let target_name = match rule.target {
        Target::Inbox => DEFAULT_RULE_TARGET.to_string(),
        Target::Fence(id) => {
            let sid = id.to_string();
            fences
                .iter()
                .find(|f| f.id == sid)
                .map(|f| f.title.as_str())
                .unwrap_or("分区已移除")
                .to_string()
        }
    };
    let conditions = rule.all_of.iter().map(|cond| {
        match cond {
            Cond::Type(cats) => cats
                .iter()
                .map(|c| match c {
                    TypeCategory::Programs => "程序",
                    TypeCategory::Folders => "文件夹",
                    TypeCategory::Documents => "文档",
                    TypeCategory::Images => "图片",
                    TypeCategory::Music => "音乐",
                    TypeCategory::Video => "视频",
                    TypeCategory::Archives => "压缩包",
                    TypeCategory::Shortcuts => "快捷方式",
                    TypeCategory::Installers => "安装包",
                })
                .collect::<Vec<_>>()
                .join("/"),
            Cond::Ext(exts) => format!("扩展名 {}", exts.join("、")),
            Cond::Glob(p) => format!("文件名匹配 {p}"),
            Cond::ExactName(names) => format!("文件名为 {}", names.join("、")),
            Cond::Name { value, .. } => format!("文件名关键词 {value}"),
            Cond::ShortcutTarget { .. } => "快捷方式目标".into(),
            Cond::FoldersOnly => "文件夹".into(),
            Cond::FilesOnly | Cond::PlainFiles => "文件".into(),
            Cond::SizeMb { .. } => "大小".into(),
            Cond::IdleDays { min } => format!("至少 {min} 天未使用"),
            Cond::CreatedTime { .. } | Cond::CreatedWeekday(_) => {
                "时间".into()
            }
            Cond::Origin(_) => "来源".into(),
        }
    }).collect::<Vec<_>>().join("，且");
    let conditions = if conditions.is_empty() { "所有项目" } else { &conditions };
    format!("移到 {target_name} · {conditions}")
}

pub fn build_custom_rule(name: &str, pattern: &str, target_fence_id: &str) -> Result<Rule, &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err("请输入规则名称");
    }
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Err("请输入扩展名或文件名通配符");
    }
    let target = if target_fence_id.is_empty() {
        Target::Inbox
    } else {
        Target::Fence(Uuid::parse_str(target_fence_id).map_err(|_| "请重新选择目标分区")?)
    };

    let extensions = pattern
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '、'))
        .filter(|token| !token.is_empty())
        .map(|token| {
            let ext = token.strip_prefix("*.").or_else(|| token.strip_prefix('.')).unwrap_or(token);
            (!ext.is_empty() && ext.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '+')))
                .then(|| format!(".{}", ext.to_ascii_lowercase()))
        })
        .collect::<Option<Vec<_>>>();
    let condition = if let Some(exts) = extensions.filter(|exts| !exts.is_empty()) {
        Cond::Ext(exts)
    } else if pattern.contains(['*', '?']) && !pattern.contains([',', '，', ';', '；', '、', '/', '\\']) {
        Cond::Glob(pattern.to_string())
    } else {
        return Err("请输入扩展名（如 .pdf、.docx）或一条通配符（如 报告*.pdf）");
    };
    Ok(Rule::new(name, target, vec![condition]))
}

pub fn mutate_ruleset<F>(rules: &RuleSet, f: F) -> RuleSet
where
    F: FnOnce(&mut RuleSet),
{
    let mut next = rules.clone();
    f(&mut next);
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_form_only_uses_explicit_conditions() {
        let ui = UiSessionState::default();
        assert!(ui.rule_pattern_draft.is_empty());
        assert!(build_custom_rule("", ".pdf", "").is_err());
        assert!(build_custom_rule("文档", "，；", "").is_err());
        let rule = build_custom_rule(" 文档 ", "*.PDF、docx", "").unwrap();
        assert_eq!(rule.name, "文档");
        assert!(matches!(&rule.all_of[..], [Cond::Ext(exts)] if exts == &[".pdf", ".docx"]));
        let rule = build_custom_rule("报告", "报告*.pdf", "").unwrap();
        assert!(matches!(&rule.all_of[..], [Cond::Glob(pattern)] if pattern == "报告*.pdf"));
    }
}
