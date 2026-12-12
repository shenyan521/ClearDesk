#![forbid(unsafe_code)]

mod history;
mod icons;
mod settings;
mod shell;
mod state;
mod theme;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use gpui_kit::QuitMode;

pub use clipboardx_model::WindowPopupPosition;
pub use state::{ClipboardCore, HostClipboardSync, HostCommand};
pub use clipboardx_model::{AppConfig, HotkeyTriggerMode, WindowBlurBehavior};

pub fn read_preferences(data_root: PathBuf) -> Result<Option<AppConfig>, String> {
    let paths = clipboardx_core::AppPaths::from_root(data_root);
    clipboardx_core::ConfigStore::new(paths.config_path).read_existing().map_err(|e| e.to_string())
}

use crate::shell::ShellController;
use crate::state::AppRuntime;

rust_i18n::i18n!("../../locales", fallback = "zh-CN");

struct UiThreadSession {
    cmd_tx: Sender<HostCommand>,
    wake_ui: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    join: Option<JoinHandle<()>>,
}

impl UiThreadSession {
    fn send(&self, cmd: HostCommand) -> bool {
        if self.cmd_tx.send(cmd).is_err() {
            return false;
        }
        if let Ok(guard) = self.wake_ui.lock()
            && let Some(wake) = guard.as_ref()
        {
            wake();
        }
        true
    }
}

/// Embedded in-process ClipboardX host handle for ClearDesk.
///
/// Architecture for minimum resource footprint while keeping 100% of ClipboardX features:
/// - `core`: lightweight SQLCipher + Win32 `WM_CLIPBOARDUPDATE` background watcher (~1-2 MB, 0 GPU).
/// - `ui`: dedicated GPUI UI thread spawned lazily on first panel open (or immediately when the user
///   enables the floating mini-capsule `DockRightCapsule`), and automatically torn down after idle
///   hiding in `AutoHide` mode to release 100% of GPUI/DirectX/DirectWrite resources.
pub struct EmbeddedClipboardX {
    core: Arc<ClipboardCore>,
    ui: Mutex<Option<UiThreadSession>>,
}

impl EmbeddedClipboardX {
    pub fn start(
        data_root: PathBuf,
        initial_sync: Option<HostClipboardSync>,
    ) -> Result<Self, String> {
        let core = ClipboardCore::bootstrap(data_root, initial_sync.as_ref())
            .map_err(|err| err.to_string())?;
        let blur_behavior = core.snapshot_config().blur_behavior;
        let embedded = Self {
            core,
            ui: Mutex::new(None),
        };
        if blur_behavior == WindowBlurBehavior::DockRightCapsule {
            embedded.ensure_ui_with_initial(None, true)?;
        }
        Ok(embedded)
    }

    pub fn toggle(&self, target_hwnd: Option<isize>, hotkey_spec: Option<String>) {
        if let Some(hwnd) = target_hwnd {
            self.core.remember_target_hwnd(hwnd);
        }
        let cmd = HostCommand::Toggle {
            target_hwnd,
            hotkey_spec,
        };
        if let Err(err) = self.send_or_spawn_ui(cmd) {
            tracing::error!(error = %err, "failed to launch embedded ClipboardX UI");
        }
    }

    pub fn open_settings(&self, target_hwnd: Option<isize>) {
        if let Some(hwnd) = target_hwnd {
            self.core.remember_target_hwnd(hwnd);
        }
        let cmd = HostCommand::OpenSettings { target_hwnd };
        if let Err(err) = self.send_or_spawn_ui(cmd) {
            tracing::error!(error = %err, "failed to open embedded ClipboardX settings");
        }
    }

    pub fn sync_host_settings(&self, sync: HostClipboardSync) {
        self.core.apply_host_sync(&sync);
        if let Ok(mut guard) = self.ui.lock()
            && let Some(session) = guard.as_mut()
        {
            if !self.core.ui_running.load(Ordering::Acquire) || !session.send(HostCommand::SyncFromHost) {
                if let Some(handle) = session.join.take() {
                    let _ = handle.join();
                }
                *guard = None;
            }
        }
    }

    pub fn visible(&self) -> bool {
        self.core.panel_visible.load(Ordering::Acquire)
    }

    pub fn open_count(&self) -> u64 {
        self.core.open_count.load(Ordering::Acquire)
    }

    pub fn is_paused(&self) -> bool {
        self.core.is_paused()
    }

    pub fn on_pause_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        let _ = self.core.pause_changed.set(Box::new(callback));
    }

    pub fn on_settings_requested(&self, callback: impl Fn() + Send + Sync + 'static) {
        let _ = self.core.settings_requested.set(Box::new(callback));
    }

    pub fn archive_job(&self, path: PathBuf, importing: bool) -> impl FnOnce() -> Result<usize, String> + Send + 'static {
        let core = Arc::clone(&self.core);
        move || if importing {
            core.import_cbx(&path).map(|s| s.history_imported).map_err(|e| e.to_string())
        } else {
            core.export_cbx(&path).map(|s| s.history_exported).map_err(|e| e.to_string())
        }
    }

    pub fn has_active_ui_surface(&self) -> bool {
        self.core.panel_visible.load(Ordering::Acquire)
            || self.core.has_pin_stickers.load(Ordering::Acquire)
            || (self.core.ui_running.load(Ordering::Acquire)
                && self.core.snapshot_config().blur_behavior
                    == WindowBlurBehavior::DockRightCapsule)
    }

    fn send_or_spawn_ui(&self, cmd: HostCommand) -> Result<(), String> {
        let mut guard = self
            .ui
            .lock()
            .map_err(|_| "ClipboardX UI mutex poisoned".to_owned())?;

        if let Some(session) = guard.as_mut() {
            if self.core.ui_running.load(Ordering::Acquire) && session.send(cmd.clone()) {
                return Ok(());
            }
            if let Some(handle) = session.join.take() {
                let _ = handle.join();
            }
            *guard = None;
        }

        let session = spawn_ui_session(Arc::clone(&self.core), Some(cmd), false)?;
        *guard = Some(session);
        Ok(())
    }

    fn ensure_ui_with_initial(
        &self,
        initial_cmd: Option<HostCommand>,
        start_minimized: bool,
    ) -> Result<(), String> {
        let mut guard = self
            .ui
            .lock()
            .map_err(|_| "ClipboardX UI mutex poisoned".to_owned())?;
        if guard.is_some() && self.core.ui_running.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Some(mut stale) = guard.take()
            && let Some(handle) = stale.join.take()
        {
            let _ = handle.join();
        }
        let session = spawn_ui_session(Arc::clone(&self.core), initial_cmd, start_minimized)?;
        *guard = Some(session);
        Ok(())
    }
}

impl Drop for EmbeddedClipboardX {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.ui.lock()
            && let Some(mut session) = guard.take()
        {
            let _ = session.send(HostCommand::Shutdown);
            if let Some(handle) = session.join.take() {
                let _ = handle.join();
            }
        }
        self.core.shutdown();
    }
}

fn spawn_ui_session(
    core: Arc<ClipboardCore>,
    initial_cmd: Option<HostCommand>,
    start_minimized: bool,
) -> Result<UiThreadSession, String> {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let wake_ui: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = Arc::new(Mutex::new(None));
    let wake_ui_thread = Arc::clone(&wake_ui);
    let core_thread = Arc::clone(&core);

    core.ui_running.store(true, Ordering::Release);

    let join = thread::Builder::new()
        .name("cleardesk-clipboardx-ui".to_owned())
        .spawn(move || {
            clipboardx_platform::register_current_ui_thread();

            let rt_for_loop = AppRuntime::from_core(Arc::clone(&core_thread));
            let core_cleanup = Arc::clone(&core_thread);
            let wake_slot = Arc::clone(&wake_ui_thread);

            gpui_kit::application()
                .with_assets(crate::icons::AppAssets)
                .with_quit_mode(QuitMode::Explicit)
                .run(move |cx| {
                    clipboardx_platform::suppress_platform_window_end_session_exit();
                    gpui_kit::init(cx);
                    crate::theme::register_embedded_fonts(cx);
                    ShellController::start_embedded(
                        rt_for_loop,
                        start_minimized,
                        initial_cmd,
                        cmd_rx,
                        wake_slot,
                        cx,
                    );
                });

            core_cleanup.set_ui_wake(None);
            core_cleanup.panel_visible.store(false, Ordering::Release);
            core_cleanup.has_pin_stickers.store(false, Ordering::Release);
            core_cleanup.ui_running.store(false, Ordering::Release);
            if let Ok(mut w) = wake_ui_thread.lock() {
                *w = None;
            }
            clipboardx_platform::clear_ui_thread_id();
            core_cleanup.reclaim_storage_memory();
            clipboardx_platform::trim_process_working_set();
        })
        .map_err(|err| {
            core.ui_running.store(false, Ordering::Release);
            format!("spawn ClipboardX UI thread failed: {err}")
        })?;

    Ok(UiThreadSession {
        cmd_tx,
        wake_ui,
        join: Some(join),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    fn extract_yaml_leaf_keys(yaml: &str) -> BTreeSet<String> {
        let mut stack: Vec<(usize, String)> = Vec::new();
        let mut keys = BTreeSet::new();
        for raw_line in yaml.lines() {
            let trimmed_end = raw_line.trim_end();
            let trimmed = trimmed_end.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = trimmed_end.len() - trimmed.len();
            let Some((key_part, val_part)) = trimmed.split_once(':') else {
                continue;
            };
            let key = key_part.trim().to_owned();
            while stack.last().is_some_and(|(d, _)| *d >= indent) {
                stack.pop();
            }
            let val = val_part.trim();
            if val.is_empty() {
                stack.push((indent, key));
            } else {
                let mut full = Vec::with_capacity(stack.len() + 1);
                for (_, seg) in &stack {
                    full.push(seg.as_str());
                }
                full.push(key.as_str());
                keys.insert(full.join("."));
                assert!(
                    val != "\"\"" && val != "''",
                    "locale value must not be empty for key {}",
                    full.join(".")
                );
            }
        }
        keys
    }

    #[test]
    fn i18n_loads_both_locales_and_translates_keys() {
        let locales = rust_i18n::available_locales!();
        assert!(locales.iter().any(|l| l == "zh-CN"));
        assert!(locales.iter().any(|l| l == "en-US"));

        rust_i18n::set_locale("zh-CN");
        assert_ne!(rust_i18n::t!("search.placeholder"), "search.placeholder");
        assert_eq!(rust_i18n::t!("filter.all"), "全部");

        rust_i18n::set_locale("en-US");
        assert_eq!(rust_i18n::t!("filter.all"), "All");
        rust_i18n::set_locale("zh-CN");
    }

    #[test]
    fn zh_and_en_locale_yaml_keys_match_one_to_one() {
        let zh = include_str!("../../../locales/zh-CN.yml");
        let en = include_str!("../../../locales/en-US.yml");
        let zh_keys = extract_yaml_leaf_keys(zh);
        let en_keys = extract_yaml_leaf_keys(en);
        assert!(!zh_keys.is_empty());
        let missing_in_en: Vec<_> = zh_keys.difference(&en_keys).collect();
        let missing_in_zh: Vec<_> = en_keys.difference(&zh_keys).collect();
        assert!(
            missing_in_en.is_empty() && missing_in_zh.is_empty(),
            "locale key mismatch: missing_in_en={missing_in_en:?}, missing_in_zh={missing_in_zh:?}"
        );
    }
}
