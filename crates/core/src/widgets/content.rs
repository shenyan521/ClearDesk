use super::WidgetKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum WidgetField {
    DeviceName,
    Connection,
    Percentage,
    Cpu,
    Gpu,
    Memory,
    Vram,
    Network,
    TemperatureRange,
    FeelsLike,
    Humidity,
    Wind,
    UpdateTime,
    Artist,
    PlaybackProgress,
    PlaybackControls,
    Date,
    Weekday,
    Weekends,
    HighlightToday,
    Download,
    Upload,
    AvailableMemory,
    CachedMemory,
    CleanupHint,
    DiskFree,
    DiskBar,
    TimerRing,
    TimerPreset,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct WidgetContent(BTreeSet<WidgetField>);

impl WidgetContent {
    pub fn shows(&self, field: WidgetField) -> bool {
        !self.0.contains(&field)
    }
    pub fn is_default(&self) -> bool {
        self.0.is_empty()
    }
    pub fn toggle(&mut self, field: WidgetField) {
        if !self.0.remove(&field) {
            self.0.insert(field);
        }
    }
}

impl WidgetKind {
    pub fn display_fields(self) -> &'static [(WidgetField, &'static str)] {
        use WidgetField::*;
        match self {
            Self::Battery24g => &[
                (DeviceName, "设备名称"),
                (Connection, "连接方式"),
                (Percentage, "电量百分比"),
            ],
            Self::Performance => &[
                (Cpu, "CPU"),
                (Gpu, "GPU"),
                (Memory, "内存"),
                (Vram, "显存"),
                (Network, "实时网速"),
            ],
            Self::Weather => &[
                (TemperatureRange, "最高 / 最低温"),
                (FeelsLike, "体感温度"),
                (Humidity, "湿度"),
                (Wind, "风速"),
                (UpdateTime, "更新时间"),
            ],
            Self::Media => &[
                (Artist, "歌手 / 播放状态"),
                (PlaybackProgress, "播放进度"),
                (PlaybackControls, "播放按钮"),
            ],
            Self::Clock => &[(Date, "日期"), (Weekday, "星期")],
            Self::Calendar => &[(Weekends, "周末"), (HighlightToday, "高亮今天")],
            Self::Network => &[(Download, "下载速度"), (Upload, "上传速度")],
            Self::MemoryCleaner => &[
                (AvailableMemory, "可用内存"),
                (CachedMemory, "低优先级缓存"),
                (CleanupHint, "清理说明"),
            ],
            Self::Disk => &[
                (DiskFree, "剩余容量"),
                (DiskBar, "使用进度条"),
            ],
            Self::FocusTimer => &[
                (TimerRing, "进度圆环"),
                (TimerPreset, "时长切换"),
            ],
        }
    }
}
