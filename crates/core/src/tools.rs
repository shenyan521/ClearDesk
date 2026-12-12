//! Screenshot preferences (`tools` config key).
use crate::hotkey::{Hotkey, PRINT_SCREEN};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, rename_all = "camelCase")]
pub struct CaptureSettings {
    pub capture_enabled: bool,
    pub capture_hotkey: String,
    pub print_screen: bool,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            capture_enabled: false,
            capture_hotkey: "Ctrl+Alt+A".into(),
            print_screen: false,
        }
    }
}

impl CaptureSettings {
    pub fn shortcuts(&self) -> Result<Vec<Hotkey>, String> {
        let custom = if self.capture_hotkey.is_empty() {
            None
        } else {
            Some(
                Hotkey::parse(&self.capture_hotkey)
                    .and_then(Hotkey::check)
                    .map_err(|error| error.to_string())?,
            )
        };
        if !self.capture_enabled {
            return Ok(vec![]);
        }
        let mut keys: Vec<_> = custom.into_iter().collect();
        let print_screen = Hotkey::new(0, PRINT_SCREEN);
        if self.print_screen && !keys.contains(&print_screen) {
            keys.push(print_screen);
        }
        Ok(keys)
    }

    pub fn conflicts_with(&self, reserved: &[(Hotkey, &str)]) -> Result<(), String> {
        let capture = self.shortcuts()?;
        for (key, name) in reserved {
            if capture.contains(key) {
                return Err(format!("截图与{name}不能使用同一个快捷键 {key}"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_shortcuts_include_print_screen_when_enabled() {
        let settings = CaptureSettings {
            capture_enabled: true,
            capture_hotkey: String::new(),
            print_screen: true,
        };
        assert_eq!(settings.shortcuts().unwrap(), vec![Hotkey::new(0, PRINT_SCREEN)]);
    }
}
