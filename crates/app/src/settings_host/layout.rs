//! Single-source declarative settings rows, option tables, and slider specs.

use super::style::Page;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
pub enum ControlSpec {
    Toggle,
    Combo(&'static [(&'static str, &'static str)]),
    IntCombo(&'static [(i64, &'static str)]),
    Slider { min: f32, max: f32, step: f32, suffix: &'static str, live_preview: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct RowSpec {
    pub path: &'static str,
    pub title: &'static str,
    pub control: ControlSpec,
    pub default_bool: bool,
    pub default_str: &'static str,
    pub default_num: f32,
}

impl RowSpec {
    const fn toggle(path: &'static str, title: &'static str, default_bool: bool) -> Self {
        Self {
            path,
            title,
            control: ControlSpec::Toggle,
            default_bool,
            default_str: "",
            default_num: 0.0,
        }
    }

    const fn combo(
        path: &'static str,
        title: &'static str,
        opts: &'static [(&'static str, &'static str)],
        default_str: &'static str,
    ) -> Self {
        Self {
            path,
            title,
            control: ControlSpec::Combo(opts),
            default_bool: false,
            default_str,
            default_num: 0.0,
        }
    }

    const fn int_combo(
        path: &'static str,
        title: &'static str,
        opts: &'static [(i64, &'static str)],
        default_num: f32,
    ) -> Self {
        Self {
            path,
            title,
            control: ControlSpec::IntCombo(opts),
            default_bool: false,
            default_str: "",
            default_num,
        }
    }

    const fn slider(
        path: &'static str,
        title: &'static str,
        min: f32,
        max: f32,
        step: f32,
        suffix: &'static str,
        live_preview: bool,
        default_num: f32,
    ) -> Self {
        Self {
            path,
            title,
            control: ControlSpec::Slider { min, max, step, suffix, live_preview },
            default_bool: false,
            default_str: "",
            default_num,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SectionSpec {
    pub title: &'static str,
    pub rows: &'static [RowSpec],
}

const THEME_MODES: &[(&str, &str)] = &[
    ("followWindowsMode", "跟随 Windows"),
    ("followAppMode", "跟随应用"),
    ("light", "浅色"),
    ("dark", "深色"),
];

const LANGUAGES: &[(&str, &str)] = &[
    ("system", "跟随系统"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("en", "English"),
    ("ja", "日本語"),
];

const SHOW_DESKTOP: &[(&str, &str)] = &[
    ("keepVisible", "保持可见"),
    ("hideWithDesktop", "一同隐藏"),
];

const LABEL_COLORS: &[(&str, &str)] = &[
    ("auto", "自动"),
    ("white", "白色"),
    ("black", "黑色"),
];

const TITLE_ALIGNS: &[(&str, &str)] = &[
    ("left", "靠左"),
    ("center", "居中"),
    ("right", "靠右"),
];

const TAB_BARS: &[(&str, &str)] = &[
    ("top", "顶部"),
    ("left", "左侧"),
];

const ICON_SIZES: &[(i64, &str)] = &[
    (32, "32 px"),
    (48, "48 px"),
    (64, "64 px"),
    (96, "96 px"),
];

const DOCK_POSITIONS: &[(&str, &str)] = &[
    ("bottom", "底部"),
    ("top", "顶部"),
    ("left", "左侧"),
    ("right", "右侧"),
];

const DOCK_MATERIALS: &[(&str, &str)] = &[
    ("acrylic", "亚克力"),
    ("transparent", "透明"),
    ("dark", "深色"),
    ("light", "浅色"),
];

const DOCK_ICON_SIZES: &[(i64, &str)] = &[
    (36, "36 px"),
    (44, "44 px"),
    (48, "48 px"),
    (56, "56 px"),
    (64, "64 px"),
];

pub const CLIPBOARD_POSITION_MODES: &[(&str, &str)] = &[
    ("follow", "跟随光标"),
    ("remember", "记住位置"),
    ("edge", "自动贴边"),
];

const CLIPBOARD_SECTIONS: &[SectionSpec] = &[
    SectionSpec { title: "面板行为", rows: &[
        RowSpec::combo("clipboard.positionMode", "弹出位置", CLIPBOARD_POSITION_MODES, "follow"),
        RowSpec::combo("clipboard.triggerMode", "快捷键触发方式", &[("toggle", "点击切换"), ("hybrid", "智能混合"), ("hold", "按住显示")], "toggle"),
        RowSpec::combo("clipboard.blurBehavior", "失去焦点时", &[("hide", "隐藏面板"), ("capsule", "收为贴边胶囊")], "hide"),
    ]},
    SectionSpec { title: "隐私与识别", rows: &[
        RowSpec::toggle("clipboard.ignoreConfidential", "跳过标记为机密的内容", true),
        RowSpec::toggle("clipboard.autoOcr", "自动识别历史图片文字", false),
    ]},
    SectionSpec { title: "历史保留", rows: &[
        RowSpec::int_combo("clipboard.maxHistory", "最多保留条数", &[(100,"100 条"),(500,"500 条"),(1000,"1,000 条"),(5000,"5,000 条"),(10000,"10,000 条"),(0,"不限条数")], 500.0),
        RowSpec::int_combo("clipboard.retentionDays", "保留时间", &[(7,"7 天"),(30,"30 天"),(90,"90 天"),(365,"365 天"),(3650,"3,650 天"),(0,"不限时间")], 30.0),
        RowSpec::int_combo("clipboard.maxImageMib", "单条容量上限", &[(20,"20 MiB"),(64,"64 MiB"),(128,"128 MiB"),(256,"256 MiB"),(512,"512 MiB"),(1024,"1 GiB")], 512.0),
    ]},
];

pub const ITEM_FLOWS: &[(&str, &str)] = &[
    ("row", "按行"),
    ("column", "按列"),
];

pub const GENERAL_SECTIONS: &[SectionSpec] = &[
    SectionSpec {
        title: "启动与形态",
        rows: &[
            RowSpec::toggle("desktopDockMode", "Dock 模式", false),
            RowSpec::toggle("autostart", "开机自启动", false),
            RowSpec::combo("language", "界面语言", LANGUAGES, "zh-CN"),
        ],
    },
    SectionSpec {
        title: "桌面",
        rows: &[
            RowSpec::toggle("quickHide.enabled", "双击空白隐藏分区", true),
            RowSpec::toggle("offerNewFence", "框选新建分区", true),
            RowSpec::combo("showDesktop", "显示桌面时", SHOW_DESKTOP, "keepVisible"),
        ],
    },
    SectionSpec {
        title: "速览",
        rows: &[
            RowSpec::toggle("peek.enabled", "启用分区速览", true),
            RowSpec::toggle("peek.dim", "暗化背景", true),
        ],
    },
    SectionSpec {
        title: "快捷搜索",
        rows: &[
            RowSpec::toggle("launcher.enabled", "启用快捷搜索", true),
            RowSpec::toggle("launcher.doubleCtrl", "双击 Ctrl 呼出", true),
            RowSpec::toggle("launcher.commonFolders", "搜索文档、下载和图片", true),
            RowSpec::combo(
                "launcher.priority", "搜索结果优先级",
                &[("desktop", "桌面优先"), ("startMenu", "开始菜单优先"), ("apps", "应用优先"), ("name", "按名称匹配")],
                "desktop",
            ),
            RowSpec::int_combo("launcher.width", "搜索条宽度", &[(520,"紧凑 · 520"),(680,"标准 · 680"),(840,"宽屏 · 840")], 680.0),
            RowSpec::int_combo("launcher.rows", "每页结果", &[(4,"4 条"),(6,"6 条"),(8,"8 条"),(10,"10 条")], 6.0),
            RowSpec::combo("launcher.theme", "搜索条外观", &[("auto","跟随应用"),("light","浅色"),("dark","深色")], "auto"),
        ],
    },
    SectionSpec {
        title: "收起与标签",
        rows: &[
            RowSpec::toggle("rollUp.hoverPeek", "悬停展开", true),
            RowSpec::toggle("rollUp.clickToExpand", "点击固定展开", false),
            RowSpec::toggle("rollUp.pushNeighbors", "展开时推开下方分区", true),
            RowSpec::toggle("rollUp.switchTabOnHover", "拖拽悬停切换标签", true),
        ],
    },
];

pub const APPEARANCE_SECTIONS: &[SectionSpec] = &[
    SectionSpec {
        title: "主题",
        rows: &[
            RowSpec::combo("theme", "外观模式", THEME_MODES, "followWindowsMode"),
            RowSpec::slider("backgroundTransparency", "背景透明度", 0.0, 100.0, 1.0, "%", true, 100.0),
        ],
    },
    SectionSpec {
        title: "图标",
        rows: &[
            RowSpec::int_combo("iconSize", "图标大小", ICON_SIZES, 48.0),
            RowSpec::combo("labelColor", "标签颜色", LABEL_COLORS, "auto"),
        ],
    },
    SectionSpec {
        title: "分区样式",
        rows: &[
            RowSpec::combo("titleAlign", "标题对齐", TITLE_ALIGNS, "left"),
            RowSpec::combo("tabBar", "标签栏位置", TAB_BARS, "top"),
            RowSpec::toggle("rollUp.titleOnHover", "悬停时显示标题栏", false),
            RowSpec::toggle("rollUp.hideCountAndChevron", "隐藏计数与折叠按钮", false),
            RowSpec::toggle("rollUp.hideInactiveScrollbar", "静止时隐藏滚动条", false),
        ],
    },
];

pub const DOCK_SECTIONS: &[SectionSpec] = &[
    SectionSpec {
        title: "模式",
        rows: &[
            RowSpec::toggle("desktopDockMode", "启用 Dock", false),
            RowSpec::toggle("dock.doubleClickSwitch", "双击空白切换模式", true),
        ],
    },
    SectionSpec {
        title: "外观",
        rows: &[
            RowSpec::combo("dock.position", "位置", DOCK_POSITIONS, "bottom"),
            RowSpec::combo("dock.material", "展开面板材质", DOCK_MATERIALS, "acrylic"),
            RowSpec::int_combo("dock.iconSize", "图标大小", DOCK_ICON_SIZES, 48.0),
            RowSpec::toggle("dock.reflection", "镜像倒影", true),
            RowSpec::toggle("dock.smartHide", "窗口遮挡时隐藏", true),
            RowSpec::slider("dock.columns", "面板列数", 4.0, 16.0, 1.0, " 列", false, 10.0),
        ],
    },
];

pub const WIDGET_SECTIONS: &[SectionSpec] = &[
    SectionSpec {
        title: "通用",
        rows: &[
            RowSpec::toggle("widgets.enabled", "启用电量监测", true),
            RowSpec::slider("widgets.opacity", "不透明度", 20.0, 100.0, 1.0, "%", false, 84.0),
        ],
    },
    SectionSpec {
        title: "显示时机",
        rows: &[
            RowSpec::toggle("widgets.pauseWhenMaximized", "其他窗口最大化时暂停", true),
            RowSpec::toggle("widgets.showInDockMode", "Dock 模式保持显示", true),
            RowSpec::toggle("widgets.hideOnFenceOverlap", "与分区重叠时隐藏", true),
        ],
    },
];

pub fn sections_for(page: Page) -> &'static [SectionSpec] {
    match page {
        Page::General => GENERAL_SECTIONS,
        Page::Appearance => APPEARANCE_SECTIONS,
        Page::Dock => DOCK_SECTIONS,
        Page::Widgets => WIDGET_SECTIONS,
        Page::Clipboard => CLIPBOARD_SECTIONS,
        _ => &[],
    }
}

pub fn label_for_str<'a>(opts: &'static [(&'static str, &'static str)], value: &'a str) -> &'a str {
    opts.iter().find(|(k, _)| *k == value).map_or(value, |(_, l)| *l)
}

pub fn combo_options_for(path: &str) -> Option<Vec<(Value, &'static str)>> {
    if path == "clipboard.positionMode" {
        return Some(CLIPBOARD_POSITION_MODES.iter().map(|&(k, l)| (json!(k), l)).collect());
    }
    if path == "itemFlow" {
        return Some(ITEM_FLOWS.iter().map(|&(k, l)| (json!(k), l)).collect());
    }
    for page in [Page::General, Page::Appearance, Page::Dock, Page::Clipboard] {
        for sec in sections_for(page) {
            for row in sec.rows {
                if row.path == path {
                    return match row.control {
                        ControlSpec::Combo(opts) => {
                            Some(opts.iter().map(|&(k, l)| (json!(k), l)).collect())
                        }
                        ControlSpec::IntCombo(opts) => {
                            Some(opts.iter().map(|&(k, l)| (json!(k), l)).collect())
                        }
                        _ => None,
                    };
                }
            }
        }
    }
    None
}

pub fn slider_spec_for(path: &str) -> Option<(f32, f32, f32, bool)> {
    if path == "snapping.gapPx" {
        return Some((0.0, 48.0, 1.0, false));
    }
    for page in [Page::General, Page::Appearance, Page::Dock, Page::Widgets] {
        for sec in sections_for(page) {
            for row in sec.rows {
                if row.path == path {
                    if let ControlSpec::Slider { min, max, step, live_preview, .. } = row.control {
                        return Some((min, max, step, live_preview));
                    }
                }
            }
        }
    }
    None
}
