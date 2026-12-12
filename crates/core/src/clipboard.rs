//! Clipboard configuration. Clipboard bodies and image assets never enter config exports.
use crate::hotkey::{Hotkey, Problem, WIN};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, rename_all = "camelCase")]
pub struct ClipboardSettings {
    pub enabled: bool,
    pub paused: bool,
    pub hotkey: String,
    pub take_win_v: bool,
    pub max_history: u32,
    pub retention_days: u32,
    pub max_image_mib: u32,
    pub position_mode: String,
    pub trigger_mode: String,
    pub blur_behavior: String,
    pub ignore_confidential: bool,
    pub auto_ocr: bool,
    pub native_preferences: bool,
    /// Full executable paths, compared without case. No process names or titles are logged.
    pub excluded_apps: Vec<String>,
}

impl Default for ClipboardSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            hotkey: "Ctrl+Alt+V".into(),
            take_win_v: false,
            max_history: 500,
            retention_days: 30,
            max_image_mib: 512,
            position_mode: "follow".into(),
            trigger_mode: "toggle".into(),
            blur_behavior: "hide".into(),
            ignore_confidential: true,
            auto_ocr: false,
            native_preferences: false,
            excluded_apps: vec![],
        }
    }
}

impl ClipboardSettings {
    pub fn shortcut(&self) -> Result<Option<Hotkey>, Problem> {
        if self.hotkey.is_empty() {
            return Ok(None);
        }
        Hotkey::parse(&self.hotkey).and_then(Hotkey::check).map(Some)
    }

    pub fn shortcuts(&self) -> Result<Vec<Hotkey>, String> {
        let mut keys: Vec<_> = self
            .shortcut()
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        let win_v = Hotkey::new(WIN, b'V' as u32);
        if self.take_win_v && !keys.contains(&win_v) {
            keys.push(win_v);
        }
        Ok(keys)
    }

    pub fn conflicts_with(&self, reserved: &[(Hotkey, &str)]) -> Result<(), String> {
        let win_v = Hotkey::new(WIN, b'V' as u32);
        let custom = self.shortcut().map_err(|e| e.to_string())?;
        for (key, name) in reserved {
            if custom == Some(*key) {
                return Err(format!("剪贴板与{name}不能使用同一个快捷键 {key}"));
            }
            if self.take_win_v && *key == win_v {
                return Err(format!("Win+V 与{name}不能使用同一个快捷键"));
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        self.shortcut().map_err(|e| e.to_string())?;
        if self.max_history > 100_000
            || self.retention_days > 3650
            || !(1..=102_400).contains(&self.max_image_mib)
        {
            return Err("历史容量、保留天数或图片容量超出允许范围".into());
        }
        if !matches!(self.position_mode.as_str(), "follow" | "remember" | "edge") {
            return Err("未知面板位置模式".into());
        }
        if !matches!(self.trigger_mode.as_str(), "toggle" | "hybrid" | "hold")
            || !matches!(self.blur_behavior.as_str(), "hide" | "capsule")
        {
            return Err("未知剪贴板面板行为".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_shortcut_is_valid_and_survives_serialization() {
        let settings = ClipboardSettings {
            hotkey: String::new(),
            ..Default::default()
        };
        settings.validate().unwrap();
        let restored: ClipboardSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.shortcut(), Ok(None));
    }
}
