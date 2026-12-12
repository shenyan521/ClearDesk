use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use clipboardx_core::{
    AppPaths, CbxArchive, CbxExportStats, CbxImportStats, ClipboardService, ConfigStore,
};
use clipboardx_model::{
    AppConfig, ClipItemId, ClipKind, ClipSummary, ClipboardPayload, ClipboardXError,
    ForegroundWindowToken, HotkeyEventKind, PasteActionMode, PlatformBridge, SecretStore,
    ThemeMode as CxThemeMode, UpdateReleaseInfo, WindowPopupPosition,
};
use clipboardx_ocr::{InstalledOcrPlugin, OcrPluginManager, native_provider};
use clipboardx_platform::clipboard::ClipboardWatcherHandle;
use clipboardx_platform::hotkey::TriggerOutcome;
use clipboardx_platform::{
    CaptureGate, DesktopPlatformBridge, DesktopSessionDiagnostics, HotkeyService,
    HotkeyTriggerStateMachine, SelfWriteSuppressor, TrayAction, TrayService,
    collect_session_diagnostics, start_clipboard_watcher,
};
use clipboardx_storage::{BlobStore, HistoryStore, OsSecretStore, crypto::CryptoKeys};
use gpui_kit::{Image, ImageFormat};

/// Events sent from background listeners or settings actions to the GPUI UI loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiEvent {
    HistoryUpdated,
    ConfigUpdated,
    UpdateStateChanged,
    ActivateExistingInstance,
}

/// Identifies one of the three global shortcut slots (retained for Settings UI compatibility).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeySlot {
    Toggle,
    Compact,
    Pause,
}

/// Host-synced clipboard settings pushed from ClearDesk's native settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostClipboardSync {
    pub enabled: bool,
    pub paused: Option<bool>,
    pub hotkey: String,
    pub position_mode: Option<WindowPopupPosition>,
    pub max_history: Option<u32>,
    pub retention_days: Option<u32>,
    pub max_image_mib: Option<u32>,
    pub excluded_apps: Option<Vec<String>>,
    pub trigger_mode: Option<clipboardx_model::HotkeyTriggerMode>,
    pub blur_behavior: Option<clipboardx_model::WindowBlurBehavior>,
    pub ignore_confidential: Option<bool>,
    pub auto_ocr: Option<bool>,
    pub native_preferences: bool,
    pub dark_theme: Option<bool>,
}

/// Commands pushed directly from ClearDesk's main thread into the ClipboardX GPUI UI thread.
#[derive(Debug, Clone)]
pub enum HostCommand {
    Toggle {
        target_hwnd: Option<isize>,
        hotkey_spec: Option<String>,
    },
    OpenSettings {
        target_hwnd: Option<isize>,
    },
    SyncFromHost,
    Shutdown,
}

/// Embedded update status (always idle offline in ClearDesk).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(UpdateReleaseInfo),
    Downloading(UpdateReleaseInfo),
    ReadyToRestart {
        info: UpdateReleaseInfo,
        staged_binary: PathBuf,
    },
    AppliedPendingRelaunch(String),
    Error(String),
}

impl UpdateStatus {
    pub fn release_info(&self) -> Option<&UpdateReleaseInfo> {
        match self {
            Self::Available(info) | Self::Downloading(info) | Self::ReadyToRestart { info, .. } => {
                Some(info)
            }
            _ => None,
        }
    }

    pub fn has_actionable_update(&self) -> bool {
        false
    }
}

/// Retained stub for Settings UI compatibility (in-process Windows WinRT OCR requires no downloads).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum OcrDownloadStatus {
    #[default]
    Idle,
    Downloading {
        stage: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Error(String),
}

/// Breakdown of local encrypted storage disk usage in bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct StorageBreakdown {
    pub db_bytes: u64,
    pub blobs_bytes: u64,
    pub thumbs_bytes: u64,
}

impl StorageBreakdown {
    pub fn total_bytes(self) -> u64 {
        self.db_bytes
            .saturating_add(self.blobs_bytes)
            .saturating_add(self.thumbs_bytes)
    }
}

const MAX_SHARED_IMAGE_CACHE: usize = 24;

type SharedImageLruCache = (HashMap<ClipItemId, CachedImageThumb>, VecDeque<ClipItemId>);

#[derive(Clone)]
pub struct CachedImageThumb {
    pub image: Arc<Image>,
    pub orig_w: u32,
    pub orig_h: u32,
}

/// Lightweight, GPU-free, Send+Sync background clipboard engine that stays resident
/// inside `cleardesk.exe` even when the GPUI window & DirectX device are torn down.
pub struct ClipboardCore {
    data_dir: PathBuf,
    history_db_path: PathBuf,
    blobs_dir: PathBuf,
    thumbs_dir: PathBuf,
    config_store: ConfigStore,
    pub config: Arc<Mutex<AppConfig>>,
    pub service: ClipboardService,
    pub ocr_plugins: OcrPluginManager,
    ocr_queue: Arc<(Mutex<VecDeque<ClipItemId>>, Condvar)>,
    ocr_worker_running: Arc<AtomicBool>,
    ocr_in_flight: Arc<Mutex<HashSet<ClipItemId>>>,
    ocr_download_status: Arc<Mutex<OcrDownloadStatus>>,
    update_status: Arc<Mutex<UpdateStatus>>,
    update_banner_dismissed: AtomicBool,
    pub platform: Arc<DesktopPlatformBridge>,
    capture_gate: CaptureGate,
    pub suppressor: SelfWriteSuppressor,
    pub recording_enabled: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub pause_changed: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    pub settings_requested: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    pub hotkey_service: Mutex<Option<HotkeyService>>,
    pub trigger_sm: Mutex<HotkeyTriggerStateMachine>,
    pub tray: Mutex<Option<TrayService>>,
    pub last_foreground: Mutex<Option<ForegroundWindowToken>>,
    watcher: Mutex<Option<ClipboardWatcherHandle>>,
    ui_events: Arc<Mutex<VecDeque<UiEvent>>>,
    ui_wake: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    shutdown_signal: Arc<(Mutex<bool>, Condvar)>,
    maintenance_thread: Mutex<Option<JoinHandle<()>>>,
    pub panel_visible: AtomicBool,
    pub open_count: AtomicU64,
    pub has_pin_stickers: AtomicBool,
    pub ui_running: AtomicBool,
}

impl ClipboardCore {
    /// Initializes encrypted SQLite stores, master keys, and the lightweight Win32 clipboard watcher.
    /// Does NOT initialize GPUI, DirectX, DirectWrite, or any child processes.
    pub fn bootstrap(
        data_root: PathBuf,
        initial_sync: Option<&HostClipboardSync>,
    ) -> Result<Arc<Self>, ClipboardXError> {
        let paths = AppPaths::from_root(data_root);
        ensure_runtime_dirs(&paths)?;

        let config_store = ConfigStore::new(paths.config_path.clone());
        let fresh = !paths.config_path.exists();
        let mut config = config_store.load_or_default()?;
        // Never enable standalone background auto-update or standalone auto-launch inside ClearDesk.
        config.background_auto_update = false;
        config.launch_at_startup = false;
        let mut config_dirty = false;
        if let Some(sync) = initial_sync {
            let mut startup = sync.clone();
            if !fresh && !startup.native_preferences {
                startup.position_mode = None;
                startup.max_history = None;
                startup.retention_days = None;
                startup.max_image_mib = None;
                startup.excluded_apps = None;
            }
            config_dirty |= apply_host_sync_to_config(&mut config, &startup, fresh);
        }
        if config_dirty {
            let _ = config_store.save(&config);
        }
        rust_i18n::set_locale(config.locale.code());

        let secret_store = Arc::new(OsSecretStore::new(paths.history_db_path.exists()));
        let master_key = secret_store.get_or_create_master_key()?;
        let keys = CryptoKeys::derive_from_master(&master_key)?;

        let blobs = BlobStore::new(paths.blobs_dir.clone(), keys.blob_key)?;
        let store = HistoryStore::open(&paths.history_db_path, &keys.db_key_hex, blobs)?;
        let service = ClipboardService::new(store);

        let suppressor = SelfWriteSuppressor::new();
        let platform = Arc::new(DesktopPlatformBridge::new(suppressor.clone()));
        let gate = CaptureGate::from_config(&config);
        let recording_enabled = Arc::new(AtomicBool::new(
            initial_sync.map(|s| s.enabled).unwrap_or(true),
        ));
        let paused = Arc::new(AtomicBool::new(
            initial_sync.and_then(|s| s.paused).unwrap_or(false),
        ));
        if paused.load(Ordering::Acquire) || !recording_enabled.load(Ordering::Acquire) {
            gate.pause_indefinitely();
        }
        let shared_config = Arc::new(Mutex::new(config));

        let plugins_dir = paths.plugins_dir.clone();
        let ocr_plugins = OcrPluginManager::new(plugins_dir);
        let ocr_queue = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        let ocr_worker_running = Arc::new(AtomicBool::new(false));
        let ocr_in_flight = Arc::new(Mutex::new(HashSet::new()));
        let ui_events = Arc::new(Mutex::new(VecDeque::new()));
        let ui_wake: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = Arc::new(Mutex::new(None));
        let shutdown_signal = Arc::new((Mutex::new(false), Condvar::new()));

        let watcher = {
            let service = service.clone();
            let config_arc = Arc::clone(&shared_config);
            let enabled_flag = Arc::clone(&recording_enabled);
            let paused_flag = Arc::clone(&paused);
            let events_arc = Arc::clone(&ui_events);
            let wake_arc = Arc::clone(&ui_wake);
            let ocr_q = Arc::clone(&ocr_queue);
            let ocr_running = Arc::clone(&ocr_worker_running);
            let in_flight = Arc::clone(&ocr_in_flight);
            let shutdown_sig = Arc::clone(&shutdown_signal);
            let svc_for_ocr = service.clone();
            match start_clipboard_watcher(
                gate.clone(),
                suppressor.clone(),
                Box::new(move |event| {
                    if !enabled_flag.load(Ordering::Acquire) || paused_flag.load(Ordering::Acquire)
                    {
                        return;
                    }
                    let cfg_snap = config_arc
                        .lock()
                        .map(|c| c.clone())
                        .unwrap_or_else(|_| AppConfig::default());
                    let is_image = event.payload.kind() == ClipKind::Image;
                    if paused_flag.load(Ordering::Acquire) || !enabled_flag.load(Ordering::Acquire) {
                        return;
                    }
                    match service.ingest_event(event, &cfg_snap) {
                        Ok(Some(id)) => {
                            if is_image && cfg_snap.auto_ocr_native {
                                enqueue_lazy_in_process_ocr(
                                    id,
                                    &ocr_q,
                                    &ocr_running,
                                    &in_flight,
                                    &svc_for_ocr,
                                    &events_arc,
                                    &wake_arc,
                                    &shutdown_sig,
                                );
                            }
                            push_ui_event(&events_arc, &wake_arc, UiEvent::HistoryUpdated);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(error = %err, "clipboard event ingestion failed");
                        }
                    }
                }),
            ) {
                Ok(handle) => Some(handle),
                Err(err) => {
                    tracing::warn!(error = %err, "clipboard watcher initialization failed");
                    None
                }
            }
        };

        let maintenance_thread = spawn_idle_maintenance(
            service.clone(),
            Arc::clone(&shared_config),
            Arc::clone(&ui_events),
            Arc::clone(&ui_wake),
            Arc::clone(&shutdown_signal),
        );

        let thumbs_dir = paths.data_dir.join("thumbs");
        Ok(Arc::new(Self {
            data_dir: paths.data_dir,
            history_db_path: paths.history_db_path,
            blobs_dir: paths.blobs_dir,
            thumbs_dir,
            config_store,
            config: shared_config,
            service,
            ocr_plugins,
            ocr_queue,
            ocr_worker_running,
            ocr_in_flight,
            ocr_download_status: Arc::new(Mutex::new(OcrDownloadStatus::Idle)),
            update_status: Arc::new(Mutex::new(UpdateStatus::Idle)),
            update_banner_dismissed: AtomicBool::new(true),
            platform,
            capture_gate: gate,
            suppressor,
            recording_enabled,
            paused,
            pause_changed: Default::default(),
            settings_requested: Default::default(),
            hotkey_service: Mutex::new(None),
            trigger_sm: Mutex::new(HotkeyTriggerStateMachine::new()),
            tray: Mutex::new(None),
            last_foreground: Mutex::new(None),
            watcher: Mutex::new(watcher),
            ui_events,
            ui_wake,
            shutdown_signal,
            maintenance_thread: Mutex::new(maintenance_thread),
            panel_visible: AtomicBool::new(false),
            open_count: AtomicU64::new(0),
            has_pin_stickers: AtomicBool::new(false),
            ui_running: AtomicBool::new(false),
        }))
    }

    pub fn set_ui_wake(&self, wake: Option<Box<dyn Fn() + Send + Sync>>) {
        if let Ok(mut guard) = self.ui_wake.lock() {
            *guard = wake;
        }
    }

    fn persist_config(&self) {
        let store = self.config_store.clone();
        let config = Arc::clone(&self.config);
        thread::spawn(move || {
            if let Err(error) = store.save_shared(&config) {
                tracing::warn!(%error, "failed to persist clipboard settings");
            }
        });
    }

    pub fn apply_host_sync(&self, sync: &HostClipboardSync) {
        self.recording_enabled
            .store(sync.enabled, Ordering::Release);
        if let Some(paused) = sync.paused {
            self.paused.store(paused, Ordering::Release);
        }
        self.refresh_recording_gate();

        let changed_cfg = if let Ok(mut cfg) = self.config.lock() {
            let changed = apply_host_sync_to_config(&mut cfg, sync, false);
            changed.then(|| cfg.clone())
        } else {
            None
        };

        if let Some(snap) = changed_cfg {
            self.capture_gate.update_from_config(&snap);
            self.persist_config();
            self.notify_ui(UiEvent::ConfigUpdated);
        } else {
            self.notify_ui(UiEvent::HistoryUpdated);
        }
    }

    pub fn remember_target_hwnd(&self, raw_hwnd: isize) {
        if raw_hwnd != 0
            && let Ok(mut guard) = self.last_foreground.lock()
        {
            *guard = Some(ForegroundWindowToken(raw_hwnd));
        }
    }

    pub fn shutdown(&self) {
        self.set_ui_wake(None);
        if let Ok(mut w) = self.watcher.lock() {
            *w = None;
        }
        {
            let (lock, cvar) = &*self.shutdown_signal;
            if let Ok(mut stop) = lock.lock() {
                *stop = true;
            }
            cvar.notify_all();
        }
        self.ocr_queue.1.notify_all();
        if let Ok(mut t) = self.maintenance_thread.lock()
            && let Some(handle) = t.take()
        {
            let _ = handle.join();
        }
        self.reclaim_storage_memory();
    }

    pub fn init_desktop_integrations(&self) {
        // ClearDesk owns the single tray icon and global hotkey registration.
    }

    pub fn notify_ui(&self, ev: UiEvent) {
        push_ui_event(&self.ui_events, &self.ui_wake, ev);
    }

    pub fn drain_ui_events(&self) -> Vec<UiEvent> {
        let mut events = Vec::new();
        if let Ok(mut q) = self.ui_events.lock() {
            while let Some(ev) = q.pop_front() {
                events.push(ev);
            }
        }
        events
    }

    pub fn poll_tray_action(&self) -> Option<TrayAction> {
        None
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    fn refresh_recording_gate(&self) {
        if self.is_paused() || !self.recording_enabled.load(Ordering::Acquire) {
            self.capture_gate.pause_indefinitely();
        } else {
            self.capture_gate.resume();
        }
    }

    pub fn toggle_pause(&self) -> bool {
        let next = !self.paused.fetch_xor(true, Ordering::AcqRel);
        self.refresh_recording_gate();
        if let Some(notify) = self.pause_changed.get() { notify(); }
        next
    }

    pub fn snapshot_config(&self) -> AppConfig {
        self.config
            .lock()
            .map(|c| c.clone())
            .unwrap_or_else(|_| AppConfig::default())
    }

    pub fn reclaim_storage_memory(&self) {
        self.service.store().shrink_memory();
    }

    pub fn update_config(&self, mutator: impl FnOnce(&mut AppConfig)) -> AppConfig {
        let mut prev_locale = clipboardx_model::Locale::ZhCn;
        let snapshot = if let Ok(mut cfg) = self.config.lock() {
            prev_locale = cfg.locale;
            mutator(&mut cfg);
            cfg.launch_at_startup = false;
            cfg.background_auto_update = false;
            cfg.clone()
        } else {
            AppConfig::default()
        };

        if snapshot.locale != prev_locale {
            rust_i18n::set_locale(snapshot.locale.code());
        }
        self.capture_gate.update_from_config(&snapshot);
        self.notify_ui(UiEvent::ConfigUpdated);

        self.persist_config();
        snapshot
    }

    pub fn set_compact_mode(&self, compact: bool) {
        let remember = if let Ok(mut cfg) = self.config.lock() {
            if cfg.is_compact_mode == compact {
                return;
            }
            cfg.is_compact_mode = compact;
            cfg.remember_compact_mode
        } else {
            false
        };
        if remember {
            self.persist_config();
        }
    }

    pub fn remember_foreground_window(&self) {
        if clipboardx_platform::is_own_process_foreground() {
            return;
        }
        let token = self.platform.capture_foreground_window();
        if token.is_some()
            && let Ok(mut guard) = self.last_foreground.lock()
        {
            *guard = token;
        }
    }

    pub fn execute_paste(
        &self,
        id: ClipItemId,
        plain_text_only: bool,
        copy_only: bool,
    ) -> Result<(), ClipboardXError> {
        let payload = self.service.load_payload_for_paste(id, plain_text_only)?;
        self.platform.write_clipboard(&payload)?;

        let cfg = self.snapshot_config();
        let should_auto_paste = !copy_only
            && cfg.paste_mode == PasteActionMode::AutoPaste
            && !self.platform.is_restricted_wayland();

        if should_auto_paste {
            let token = self
                .last_foreground
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            let platform = Arc::clone(&self.platform);
            thread::spawn(move || {
                if let Some(target) = token {
                    let _ = platform.restore_foreground_window(target);
                }
                thread::sleep(Duration::from_millis(65));
                if let Err(err) = platform.simulate_paste() {
                    tracing::warn!(error = %err, "auto-paste simulation failed");
                }
            });
        }

        Ok(())
    }

    pub fn execute_raw_text_paste(&self, plain: String) {
        let payload = clipboardx_model::ClipboardPayload::Text { plain };
        if let Err(err) = self.platform.write_clipboard(&payload) {
            tracing::warn!(error = %err, "write raw text payload failed");
            return;
        }
        let cfg = self.snapshot_config();
        let should_auto_paste =
            cfg.paste_mode == PasteActionMode::AutoPaste && !self.platform.is_restricted_wayland();
        if should_auto_paste {
            let token = self
                .last_foreground
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            let platform = Arc::clone(&self.platform);
            thread::spawn(move || {
                if let Some(target) = token {
                    let _ = platform.restore_foreground_window(target);
                }
                thread::sleep(Duration::from_millis(65));
                if let Err(err) = platform.simulate_paste() {
                    tracing::warn!(error = %err, "raw text auto-paste simulation failed");
                }
            });
        }
    }

    pub fn handle_hotkey_tick(&self) -> (Option<HotkeyEventKind>, TriggerOutcome) {
        (None, TriggerOutcome::None)
    }

    pub fn is_hotkey_hook_active(&self) -> bool {
        false
    }

    pub fn update_hotkey(&self, _slot: HotkeySlot, _new_spec: String) -> Result<(), String> {
        Err("呼出快捷键与 Win+V 请在 ClearDesk 设置 → 常规 → 剪贴板呼出 中修改".to_owned())
    }

    pub fn reset_default_hotkeys(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn backup_dir(&self) -> PathBuf {
        let dir = self.data_dir.join("backups");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    pub fn storage_breakdown(&self) -> StorageBreakdown {
        let db_bytes = file_len(&self.history_db_path);
        let all_blobs = dir_size(&self.blobs_dir);
        let legacy_thumbs = dir_size(&self.thumbs_dir);
        let cas_thumbs: u64 = self
            .service
            .store()
            .distinct_thumb_refs()
            .unwrap_or_default()
            .iter()
            .map(|h| self.service.store().blobs().blob_file_len(h))
            .fold(0_u64, u64::saturating_add);
        let thumbs_bytes = legacy_thumbs.saturating_add(cas_thumbs.min(all_blobs));
        let blobs_bytes = all_blobs.saturating_sub(cas_thumbs);
        StorageBreakdown {
            db_bytes,
            blobs_bytes,
            thumbs_bytes,
        }
    }

    pub fn export_cbx(&self, path: &Path) -> Result<CbxExportStats, ClipboardXError> {
        CbxArchive::export_to_path(path, self.service.store())
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn import_cbx(&self, path: &Path) -> Result<CbxImportStats, ClipboardXError> {
        let stats = CbxArchive::import_from_path(path, self.service.store())?;
        self.notify_ui(UiEvent::HistoryUpdated);
        Ok(stats)
    }

    /// Runs Windows WinRT OCR lazily in-process on a transient worker thread (zero child processes).
    pub fn trigger_ocr_now(&self, id: ClipItemId) {
        enqueue_lazy_in_process_ocr(
            id,
            &self.ocr_queue,
            &self.ocr_worker_running,
            &self.ocr_in_flight,
            &self.service,
            &self.ui_events,
            &self.ui_wake,
            &self.shutdown_signal,
        );
        self.notify_ui(UiEvent::HistoryUpdated);
    }

    pub fn is_ocr_running(&self, id: ClipItemId) -> bool {
        self.ocr_in_flight
            .lock()
            .map(|set| set.contains(&id))
            .unwrap_or(false)
    }

    pub fn native_ocr_short_name(&self) -> &'static str {
        let provider = native_provider();
        let full = provider.display_name();
        if full.contains("WinRT") {
            "WinRT"
        } else if full.contains("Vision") {
            "Vision"
        } else {
            "Native"
        }
    }

    pub fn active_ocr_short_name(&self) -> String {
        self.native_ocr_short_name().to_owned()
    }

    pub fn list_ocr_plugins(&self) -> Vec<InstalledOcrPlugin> {
        Vec::new()
    }

    pub fn install_ocr_plugin(
        &self,
        _source: &str,
        _expected_sha256: Option<&str>,
    ) -> Result<InstalledOcrPlugin, ClipboardXError> {
        Err(ClipboardXError::Ocr(
            clipboardx_model::OcrError::Unavailable(
                "ClearDesk 使用内置 Windows 原生进程内 OCR，零额外进程".to_owned(),
            ),
        ))
    }

    pub fn uninstall_ocr_plugin(&self, _plugin_id: &str) -> Result<(), ClipboardXError> {
        Ok(())
    }

    pub fn ocr_download_status(&self) -> OcrDownloadStatus {
        self.ocr_download_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn clear_ocr_download_error(&self) {}

    pub fn download_rapidocr_async(&self) {}

    pub fn session_diagnostics(&self) -> DesktopSessionDiagnostics {
        collect_session_diagnostics()
    }

    pub fn can_self_update(&self) -> bool {
        false
    }

    pub fn update_status(&self) -> UpdateStatus {
        self.update_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn is_update_banner_dismissed(&self) -> bool {
        self.update_banner_dismissed.load(Ordering::Acquire)
    }

    pub fn dismiss_update_banner(&self) {
        self.update_banner_dismissed.store(true, Ordering::Release);
    }

    pub fn ignore_update_version(&self, _version: &str) {}

    pub fn check_updates_manual(&self) {}

    pub fn download_update_async(&self, _info: UpdateReleaseInfo) {}

    pub fn apply_staged_update(&self) -> Result<bool, ClipboardXError> {
        Ok(false)
    }
}

/// UI-thread runtime wrapper over `Arc<ClipboardCore>` holding the GPUI image LRU cache.
pub struct AppRuntime {
    core: Arc<ClipboardCore>,
    image_cache: RefCell<SharedImageLruCache>,
}

impl Deref for AppRuntime {
    type Target = ClipboardCore;

    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl AppRuntime {
    pub fn from_core(core: Arc<ClipboardCore>) -> Rc<Self> {
        Rc::new(Self {
            core,
            image_cache: RefCell::new((HashMap::new(), VecDeque::new())),
        })
    }

    pub fn core(&self) -> &Arc<ClipboardCore> {
        &self.core
    }

    pub fn cached_image_thumb(&self, id: ClipItemId) -> Option<CachedImageThumb> {
        let mut cache = self.image_cache.borrow_mut();
        let hit = cache.0.get(&id).cloned()?;
        if cache.1.back().copied() != Some(id) {
            cache.1.retain(|&x| x != id);
            cache.1.push_back(id);
        }
        Some(hit)
    }

    fn insert_image_cache(&self, id: ClipItemId, entry: CachedImageThumb) {
        let mut cache = self.image_cache.borrow_mut();
        cache.1.retain(|&x| x != id);
        while cache.0.len() >= MAX_SHARED_IMAGE_CACHE && !cache.0.contains_key(&id) {
            if let Some(evicted) = cache.1.pop_front() {
                cache.0.remove(&evicted);
            } else {
                break;
            }
        }
        cache.0.insert(id, entry);
        cache.1.push_back(id);
    }

    pub fn drain_image_cache(&self) -> Vec<Arc<Image>> {
        let mut cache = self.image_cache.borrow_mut();
        cache.1.clear();
        cache.1.shrink_to_fit();
        let drained = cache.0.drain().map(|(_, entry)| entry.image).collect();
        cache.0.shrink_to_fit();
        drained
    }

    pub fn warm_image_thumb_from_summary(&self, summary: &ClipSummary) -> Option<CachedImageThumb> {
        if summary.kind != ClipKind::Image {
            return None;
        }
        if let Some(hit) = self.cached_image_thumb(summary.id) {
            return Some(hit);
        }
        let meta: serde_json::Value = serde_json::from_str(&summary.meta_json).unwrap_or_default();
        let orig_w = meta["width"].as_u64().unwrap_or(0) as u32;
        let orig_h = meta["height"].as_u64().unwrap_or(0) as u32;

        let blobs = self.service.store().blobs();
        let bytes = summary
            .thumb_ref
            .as_deref()
            .and_then(|r| blobs.get_bytes(r).ok())
            .or_else(|| {
                self.service
                    .get_item(summary.id)
                    .ok()
                    .and_then(|it| it.blob_ref)
                    .and_then(|r| blobs.get_bytes(&r).ok())
            })?;
        let entry = CachedImageThumb {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
            orig_w,
            orig_h,
        };
        self.insert_image_cache(summary.id, entry.clone());
        Some(entry)
    }

    pub fn get_or_load_image_thumb(&self, id: ClipItemId) -> Option<CachedImageThumb> {
        if let Some(hit) = self.cached_image_thumb(id) {
            return Some(hit);
        }
        let item = self.service.get_item(id).ok()?;
        if item.summary.kind != ClipKind::Image {
            return None;
        }
        let meta: serde_json::Value =
            serde_json::from_str(&item.summary.meta_json).unwrap_or_default();
        let orig_w = meta["width"].as_u64().unwrap_or(0) as u32;
        let orig_h = meta["height"].as_u64().unwrap_or(0) as u32;

        let blobs = self.service.store().blobs();
        let bytes = item
            .summary
            .thumb_ref
            .as_deref()
            .and_then(|r| blobs.get_bytes(r).ok())
            .or_else(|| {
                item.blob_ref
                    .as_deref()
                    .and_then(|r| blobs.get_bytes(r).ok())
            })?;
        let entry = CachedImageThumb {
            image: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
            orig_w,
            orig_h,
        };
        self.insert_image_cache(id, entry.clone());
        Some(entry)
    }
}

fn apply_host_sync_to_config(
    cfg: &mut AppConfig,
    sync: &HostClipboardSync,
    is_fresh_install: bool,
) -> bool {
    let mut changed = false;
    if cfg.toggle_hotkey != sync.hotkey {
        cfg.toggle_hotkey = sync.hotkey.clone();
        changed = true;
    }
    if let Some(pos) = sync.position_mode
        && cfg.popup_position != pos
    {
        cfg.popup_position = pos;
        changed = true;
    }
    if let Some(max_items) = sync.max_history
        && cfg.retention.max_items != max_items
    {
        cfg.retention.max_items = max_items;
        changed = true;
    }
    if let Some(max_days) = sync.retention_days
        && cfg.retention.max_days != max_days
    {
        cfg.retention.max_days = max_days;
        changed = true;
    }
    if let Some(max_mib) = sync.max_image_mib {
        let bytes = u64::from(max_mib).saturating_mul(1024 * 1024);
        if cfg.retention.max_item_bytes != bytes {
            cfg.retention.max_item_bytes = bytes;
            changed = true;
        }
    }
    if let Some(excluded) = &sync.excluded_apps {
        if sync.native_preferences {
            if cfg.app_blacklist != *excluded || !cfg.host_excluded_apps.is_empty() {
                cfg.app_blacklist.clone_from(excluded);
                cfg.host_excluded_apps.clear();
                changed = true;
            }
        } else {
            changed |= cfg.sync_host_excluded_apps(excluded);
        }
    }
    for modified in [
        sync.trigger_mode.is_some_and(|v| std::mem::replace(&mut cfg.hotkey_trigger_mode, v) != v),
        sync.blur_behavior.is_some_and(|v| std::mem::replace(&mut cfg.blur_behavior, v) != v),
        sync.ignore_confidential.is_some_and(|v| std::mem::replace(&mut cfg.ignore_confidential_clipboard, v) != v),
        sync.auto_ocr.is_some_and(|v| std::mem::replace(&mut cfg.auto_ocr_native, v) != v),
    ] { changed |= modified; }
    if let Some(dark) = sync.dark_theme {
        let target = if dark {
            CxThemeMode::AlwaysDark
        } else {
            CxThemeMode::AlwaysLight
        };
        if is_fresh_install || cfg.theme_mode != target {
            cfg.theme_mode = target;
            changed = true;
        }
    }
    changed
}

fn push_ui_event(
    events: &Arc<Mutex<VecDeque<UiEvent>>>,
    wake: &Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    ev: UiEvent,
) {
    if let Ok(mut q) = events.lock() {
        if !q.contains(&ev) {
            q.push_back(ev);
        }
    }
    if let Ok(guard) = wake.lock()
        && let Some(cb) = guard.as_ref()
    {
        cb();
    }
}

/// Spawns a transient in-process WinRT OCR worker thread only when an OCR request is queued.
/// Exits automatically after 5 seconds of idle time and trims working set (ZERO child processes).
#[allow(clippy::too_many_arguments)]
fn enqueue_lazy_in_process_ocr(
    id: ClipItemId,
    ocr_queue: &Arc<(Mutex<VecDeque<ClipItemId>>, Condvar)>,
    worker_running: &Arc<AtomicBool>,
    in_flight: &Arc<Mutex<HashSet<ClipItemId>>>,
    service: &ClipboardService,
    ui_events: &Arc<Mutex<VecDeque<UiEvent>>>,
    ui_wake: &Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    shutdown_signal: &Arc<(Mutex<bool>, Condvar)>,
) {
    if let Ok(mut set) = in_flight.lock() {
        set.insert(id);
    }
    {
        let (lock, cvar) = &**ocr_queue;
        if let Ok(mut q) = lock.lock() {
            if !q.contains(&id) {
                q.push_back(id);
            }
        }
        cvar.notify_one();
    }

    if worker_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let q_arc = Arc::clone(ocr_queue);
    let running_arc = Arc::clone(worker_running);
    let in_flight_arc = Arc::clone(in_flight);
    let service = service.clone();
    let events_arc = Arc::clone(ui_events);
    let wake_arc = Arc::clone(ui_wake);
    let shutdown_arc = Arc::clone(shutdown_signal);

    let spawned = thread::Builder::new()
        .name("clipboardx-ocr-lazy".to_owned())
        .spawn(move || {
            let (lock, cvar) = &*q_arc;
            loop {
                if shutdown_arc.0.lock().map(|g| *g).unwrap_or(true) {
                    break;
                }
                let next_id = {
                    let Ok(mut guard) = lock.lock() else { break };
                    if guard.is_empty() {
                        let Ok((mut g2, _)) = cvar.wait_timeout(guard, Duration::from_secs(5))
                        else {
                            break;
                        };
                        g2.pop_front()
                    } else {
                        guard.pop_front()
                    }
                };

                let Some(item_id) = next_id else {
                    break;
                };

                let recognized = if let Ok(ClipboardPayload::Image { png_bytes, .. }) =
                    service.load_payload_for_paste(item_id, false)
                {
                    let provider = native_provider();
                    if provider.is_available() {
                        provider
                            .recognize_png(&png_bytes, None)
                            .ok()
                            .map(|out| out.full_text)
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Ok(mut set) = in_flight_arc.lock() {
                    set.remove(&item_id);
                }
                if let Some(full_text) = recognized
                    && !full_text.trim().is_empty()
                    && let Err(err) = service.update_ocr_text(item_id, &full_text)
                {
                    tracing::warn!(error = %err, "failed to store OCR text");
                }
                push_ui_event(&events_arc, &wake_arc, UiEvent::HistoryUpdated);
                clipboardx_platform::trim_process_working_set();
            }
            running_arc.store(false, Ordering::Release);
            // Re-check once after clearing running flag to prevent a lost wake race.
            let has_more = lock.lock().map(|q| !q.is_empty()).unwrap_or(false);
            if has_more
                && !shutdown_arc.0.lock().map(|g| *g).unwrap_or(true)
                && running_arc
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                let (first_opt, q_next) = (
                    lock.lock().ok().and_then(|mut q| q.pop_front()),
                    Arc::clone(&q_arc),
                );
                running_arc.store(false, Ordering::Release);
                if let Some(id) = first_opt {
                    enqueue_lazy_in_process_ocr(
                        id,
                        &q_next,
                        &running_arc,
                        &in_flight_arc,
                        &service,
                        &events_arc,
                        &wake_arc,
                        &shutdown_arc,
                    );
                }
            }
        });

    if spawned.is_err() {
        worker_running.store(false, Ordering::Release);
        if let Ok(mut set) = in_flight.lock() {
            set.remove(&id);
        }
    }
}

/// Zero-polling maintenance worker: sleeps cleanly on a Condvar (10s initial prune, then 30 min),
/// waking immediately on shutdown.
fn spawn_idle_maintenance(
    service: ClipboardService,
    config: Arc<Mutex<AppConfig>>,
    ui_events: Arc<Mutex<VecDeque<UiEvent>>>,
    ui_wake: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    shutdown_signal: Arc<(Mutex<bool>, Condvar)>,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("clipboardx-maintenance".to_owned())
        .spawn(move || {
            let (lock, cvar) = &*shutdown_signal;
            let mut wait_dur = Duration::from_secs(10);
            loop {
                let stop = {
                    let Ok(guard) = lock.lock() else { return };
                    if *guard {
                        true
                    } else {
                        cvar.wait_timeout(guard, wait_dur)
                            .map(|(g, _)| *g)
                            .unwrap_or(true)
                    }
                };
                if stop {
                    return;
                }
                let policy = config
                    .lock()
                    .map(|c| c.retention.clone())
                    .unwrap_or_default();
                if let Ok(pruned) = service.prune_retention(&policy)
                    && pruned > 0
                {
                    push_ui_event(&ui_events, &ui_wake, UiEvent::HistoryUpdated);
                }
                service.store().shrink_memory();
                clipboardx_platform::trim_process_working_set();
                wait_dur = Duration::from_secs(30 * 60);
            }
        })
        .ok()
}

fn ensure_runtime_dirs(paths: &AppPaths) -> Result<(), ClipboardXError> {
    for dir in [&paths.data_dir, &paths.blobs_dir] {
        std::fs::create_dir_all(dir).map_err(|err| {
            ClipboardXError::Config(format!("create data directory failed: {err}"))
        })?;
    }
    Ok(())
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0_u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                total = total.saturating_add(dir_size(&p));
            }
        }
    }
    total
}

#[allow(dead_code)]
fn _channel_pair() -> (Sender<UiEvent>, Receiver<UiEvent>) {
    mpsc::channel()
}

#[cfg(test)]
mod host_sync_tests {
    use super::*;

    #[test]
    fn replacing_host_exclusions_removes_stale_entries() {
        let mut cfg = AppConfig::default();
        let original = cfg.app_blacklist.clone();
        let mut sync = HostClipboardSync {
            enabled: true,
            paused: Some(false),
            hotkey: String::new(),
            position_mode: None,
            max_history: None,
            retention_days: None,
            max_image_mib: None,
            excluded_apps: Some(vec!["editor.exe".into()]),
            trigger_mode: None,
            blur_behavior: None,
            ignore_confidential: None,
            auto_ocr: None,
            native_preferences: false,
            dark_theme: None,
        };
        assert!(apply_host_sync_to_config(&mut cfg, &sync, false));
        assert!(cfg.app_blacklist.iter().any(|app| app == "editor.exe"));
        sync.excluded_apps = Some(Vec::new());
        assert!(apply_host_sync_to_config(&mut cfg, &sync, false));
        assert_eq!(cfg.app_blacklist, original);
        assert!(!apply_host_sync_to_config(&mut cfg, &sync, false));
    }
}
