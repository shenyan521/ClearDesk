use std::path::{Path, PathBuf};

use clipboardx_model::OcrError;
use serde::{Deserialize, Serialize};

/// Metadata stub retained for Settings UI compatibility; embedded ClearDesk uses
/// built-in in-process Windows WinRT OCR exclusively (no external worker processes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrPluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub languages: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledOcrPlugin {
    pub manifest: OcrPluginManifest,
    pub install_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct OcrPluginManager {
    plugins_dir: PathBuf,
}

impl OcrPluginManager {
    pub fn new(plugins_dir: PathBuf) -> Self {
        Self { plugins_dir }
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    pub fn list_installed(&self) -> Result<Vec<InstalledOcrPlugin>, OcrError> {
        Ok(Vec::new())
    }

    pub fn install_from_local_zip(
        &self,
        _zip_path: &Path,
        _expected_sha256: Option<&str>,
    ) -> Result<InstalledOcrPlugin, OcrError> {
        Err(OcrError::Unavailable(
            "ClearDesk 已内置 Windows 原生进程内 OCR，不再启动外部 OCR 插件进程".to_owned(),
        ))
    }

    pub fn uninstall(&self, _plugin_id: &str) -> Result<(), OcrError> {
        Ok(())
    }
}
