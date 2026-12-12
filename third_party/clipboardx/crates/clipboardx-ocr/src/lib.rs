#![forbid(unsafe_code)]

//! In-process native OCR subsystem for ClearDesk's embedded ClipboardX.
//! Uses Windows WinRT `Windows.Media.Ocr` directly in-process with zero external processes or network calls.

pub mod installer;

#[cfg(target_os = "macos")]
pub mod native_macos;
#[cfg(target_os = "windows")]
pub mod native_win;

use std::path::Path;
use std::sync::Arc;

use clipboardx_model::{OcrError, OcrOutput, OcrProvider};

pub use installer::{InstalledOcrPlugin, OcrPluginManager, OcrPluginManifest};

/// Fallback no-op native provider on platforms without built-in OS OCR APIs.
#[derive(Debug, Default)]
pub struct UnavailableNativeOcrProvider;

impl OcrProvider for UnavailableNativeOcrProvider {
    fn id(&self) -> &str {
        "native.unavailable"
    }

    fn display_name(&self) -> &str {
        "Native OS OCR Unavailable"
    }

    fn is_available(&self) -> bool {
        false
    }

    fn recognize_png(&self, _: &[u8], _: Option<&str>) -> Result<OcrOutput, OcrError> {
        Err(OcrError::Unavailable(
            "no built-in OS OCR on this platform".to_owned(),
        ))
    }
}

/// Returns the platform's built-in zero-dependency, zero-subprocess native OCR provider.
pub fn native_provider() -> Arc<dyn OcrProvider> {
    #[cfg(target_os = "windows")]
    {
        Arc::new(native_win::WindowsNativeOcrProvider::new())
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(native_macos::MacosNativeOcrProvider::new())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Arc::new(UnavailableNativeOcrProvider)
    }
}

/// Resolves the active `OcrProvider` (always in-process native OS OCR in ClearDesk embedded mode).
pub fn resolve_active_provider(
    _active_plugin: Option<&str>,
    _plugins_dir: &Path,
) -> Arc<dyn OcrProvider> {
    native_provider()
}
