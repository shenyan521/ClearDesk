//! Preferences shared by ClearDesk's desktop modes and its native Dock companion.
use crate::FenceId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct DockSettings {
    pub position: DockPosition,
    pub material: DockMaterial,
    pub icon_size: u32,
    pub columns: u32,
    pub smart_hide: bool,
    pub reflection: bool,
    /// Double-clicking empty desktop space switches Dock and fence modes.
    pub double_click_switch: bool,
    /// Empty selects common application fences by name. Explicit IDs override that mapping.
    pub common_fence_ids: Vec<FenceId>,
}

impl Default for DockSettings {
    fn default() -> Self {
        Self {
            position: DockPosition::Bottom,
            material: DockMaterial::Acrylic,
            icon_size: 48,
            columns: 10,
            smart_hide: true,
            reflection: true,
            double_click_switch: true,
            common_fence_ids: Vec::new(),
        }
    }
}

impl DockSettings {
    pub fn normalize(&mut self) {
        self.icon_size = self.icon_size.clamp(24, 96);
        self.columns = self.columns.clamp(4, 20);
    }

    pub fn is_common_fence(&self, id: FenceId, title: &str) -> bool {
        if !self.common_fence_ids.is_empty() {
            return self.common_fence_ids.contains(&id);
        }
        matches!(
            title.trim().to_lowercase().as_str(),
            "程序"
                | "软件"
                | "应用"
                | "常用"
                | "常用软件"
                | "常用程序"
                | "置顶"
                | "app"
                | "apps"
                | "applications"
                | "programs"
                | "favorites"
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum DockPosition {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum DockMaterial {
    #[default]
    Acrylic,
    Transparent,
    Dark,
    Light,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_and_partial_preferences_keep_defaults() {
        let old = serde_json::to_value(crate::Settings::default()).unwrap();
        let mut old = old.as_object().unwrap().clone();
        old.remove("desktopDockMode");
        old.remove("dock");
        let restored: crate::Settings = serde_json::from_value(old.into()).unwrap();
        assert!(!restored.desktop_dock_mode);
        assert_eq!(restored.dock, DockSettings::default());
        let partial: DockSettings = serde_json::from_str(r#"{"iconSize":64}"#).unwrap();
        assert_eq!(partial.icon_size, 64);
        assert_eq!(partial.columns, 10);
        assert!(partial.smart_hide);
    }

    #[test]
    fn explicit_common_fences_override_names_and_limits_are_bounded() {
        let app = FenceId::new_v4();
        let games = FenceId::new_v4();
        let mut settings = DockSettings::default();
        assert!(settings.is_common_fence(app, " APP "));
        assert!(!settings.is_common_fence(games, "游戏"));
        settings.common_fence_ids = vec![games];
        assert!(!settings.is_common_fence(app, "程序"));
        assert!(settings.is_common_fence(games, "游戏"));
        settings.icon_size = 0;
        settings.columns = u32::MAX;
        settings.normalize();
        assert_eq!((settings.icon_size, settings.columns), (24, 20));
    }
}
