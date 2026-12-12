use std::fs;
use std::path::{Path, PathBuf};

use clipboardx_model::{AppConfig, ClipboardXError};

/// Loads and persists `AppConfig` atomically as TOML.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read_existing(&self) -> Result<Option<AppConfig>, ClipboardXError> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(ClipboardXError::Config(format!("read config failed: {err}"))),
        };
        toml::from_str(&raw).map(Some)
            .map_err(|err| ClipboardXError::Config(format!("invalid clipboard config: {err}")))
    }

    pub fn load_or_default(&self) -> Result<AppConfig, ClipboardXError> {
        if !self.path.exists() {
            let defaults = AppConfig::default();
            self.save(&defaults)?;
            return Ok(defaults);
        }
        let raw = fs::read_to_string(&self.path)
            .map_err(|err| ClipboardXError::Config(format!("read config failed: {err}")))?;
        match toml::from_str(&raw) {
            Ok(cfg) => Ok(cfg),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "config.toml schema mismatch; resetting to current defaults"
                );
                let defaults = AppConfig::default();
                let _ = self.save(&defaults);
                Ok(defaults)
            }
        }
    }

    /// Snapshot and save under the same lock, so queued background saves cannot write
    /// stale settings or race over the shared temporary file.
    pub fn save_shared(&self, config: &std::sync::Mutex<AppConfig>) -> Result<(), ClipboardXError> {
        let config = config
            .lock()
            .map_err(|err| ClipboardXError::Config(format!("config lock poisoned: {err}")))?;
        self.save(&config)
    }

    pub fn save(&self, config: &AppConfig) -> Result<(), ClipboardXError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                ClipboardXError::Config(format!("create config dir failed: {err}"))
            })?;
        }
        let encoded = toml::to_string_pretty(config)
            .map_err(|err| ClipboardXError::Config(format!("serialize config failed: {err}")))?;
        let tmp = self.path.with_extension("toml.tmp");
        fs::write(&tmp, encoded)
            .map_err(|err| ClipboardXError::Config(format!("write temp config failed: {err}")))?;
        fs::rename(&tmp, &self.path)
            .map_err(|err| ClipboardXError::Config(format!("replace config.toml failed: {err}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip() {
        let dir = std::env::temp_dir().join(format!("clipboardx_cfg_{}", std::process::id()));
        let store = ConfigStore::new(dir.join("config.toml"));
        let mut cfg = store.load_or_default().unwrap();
        cfg.retention.max_items = 5000;
        store.save(&cfg).unwrap();

        let reloaded = store.load_or_default().unwrap();
        assert_eq!(reloaded.retention.max_items, 5000);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn queued_shared_saves_write_the_latest_config_and_preserve_host_exclusions() {
        use std::sync::{Arc, Mutex};
        let dir =
            std::env::temp_dir().join(format!("clipboardx_cfg_shared_{}", std::process::id()));
        let store = ConfigStore::new(dir.join("config.toml"));
        let config = Arc::new(Mutex::new(AppConfig::default()));
        let mut guard = config.lock().unwrap();
        let defaults = guard.app_blacklist.clone();
        guard.retention.max_items = 100;
        let saves: Vec<_> = (0..4)
            .map(|_| {
                let store = store.clone();
                let config = Arc::clone(&config);
                std::thread::spawn(move || store.save_shared(&config))
            })
            .collect();
        guard.retention.max_items = 999;
        guard.sync_host_excluded_apps(&["editor.exe".into()]);
        drop(guard);
        for save in saves {
            save.join().unwrap().unwrap();
        }
        let mut reloaded = store.load_or_default().unwrap();
        assert_eq!(reloaded.retention.max_items, 999);
        assert!(reloaded.sync_host_excluded_apps(&[]));
        assert_eq!(reloaded.app_blacklist, defaults);
        assert!(!store.path().with_extension("toml.tmp").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn partial_toml_config_fills_missing_fields_from_defaults() {
        let partial: AppConfig = toml::from_str(
            r#"
            locale = "en-US"
            [retention]
            max_days = 90
            "#,
        )
        .unwrap_or_else(|_| AppConfig::default());
        assert_eq!(partial.locale, clipboardx_model::Locale::EnUs);
        assert_eq!(partial.retention.max_days, 90);
        assert_eq!(partial.retention.max_items, 2000);
    }
}
