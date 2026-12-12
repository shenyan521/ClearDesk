//! The application: owns state, fence windows, tray, watchers; drains the command queue.

use crate::anchor::{self, AnchorCell, DesktopAnchor, ShowDesktopBehavior, ZMode};
use crate::commands::{
    Command, CommandQueue, TransferMode, WM_APP_COMMAND, WM_APP_FOREGROUND_CHANGED, WM_APP_FRAME,
    WM_APP_FS_CHANGED, WM_APP_PEEK_FOCUSED, WM_APP_SHELL_CHANGED, WM_APP_STARTUP_TASK, WM_APP_TRAY,
    WM_APP_WIDGET_DATA,
};
use crate::fence_window::{
    Behavior, FenceContext, FenceWindow, ItemView, SearchMarks, TabView,
};
use crate::icons::{IconCache, IconVariant, WM_APP_ICON_READY};
use crate::ipc_server::{IpcServer, PendingQueue};
use crate::peek::PeekOverlay;
use crate::settings_host::SettingsHost;
use crate::shadow::{ShadowStyle, ShadowWindow};
use crate::state::AppState;
use pecofence_core::geometry::WorkArea;
use pecofence_core::hotkey::Hotkey;
use pecofence_core::{
    FenceId, FenceKind, ItemId, ItemKey, ShowDesktopSetting, SortMode, Spacing, Target,
    ThemeSetting, TitleSize, ViewLayout, ZOrderSetting,
};
use pecofence_platform::clipboard;
use pecofence_platform::frameclock::FrameClock;
use pecofence_platform::hotkey;
use pecofence_platform::shell;
use pecofence_platform::shell_menu::ShellContextMenu;
use pecofence_platform::shell_notify::ShellChangeWatch;
use pecofence_platform::sysparams;
use pecofence_platform::tray::{self, PopupMenu, TrayIcon};
use pecofence_platform::watcher::{DirWatcher, FsEvent};
use pecofence_platform::window::{
    self, ClassOptions, MessageHandler, Window, WindowBuilder, WindowClass, style,
};
use pecofence_platform::{
    HWND, POINT, RECT, desktop, monitors, msg, process, theme as systheme,
};
use pecofence_render::fence_chrome::FenceChrome;
use pecofence_render::fence_chrome::FenceStyle;
use pecofence_render::motion::Motion;
use pecofence_render::{BitmapCache, RenderStack, Theme, ThemeMode};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_core::Result;

mod arrange;
mod dnd;
mod dock;
mod fence_options;
mod fences;
mod fileops;
mod group;
pub(crate) mod ipc;
mod items;
mod menus;
mod motion;
mod ownership_service;
mod peek;
mod launcher;
mod portals;
mod push;
mod capture;
mod resources;
mod settings;
mod sync;
mod tabs;
#[cfg(test)]
mod tests;
#[cfg(debug_assertions)]
mod testscript;
mod visuals;
mod welcome;
mod widgets;

use fences::work_areas;
use fileops::{FileOp, FileOpThen};
use peek::peek_hotkey_label;
use visuals::{
    fence_style_for, icon_variant_for, pick_theme_mode, shadow_style_for, theme_for,
    tray_icon_image,
};

const TIMER_SAVE: usize = 40;
const TIMER_FS: usize = 41;
/// Folder-change coalescing window: the first event of a batch is handled this soon.
const FS_DEBOUNCE_MS: u64 = 60;
/// Minimum spacing between batches while changes keep streaming in (large copies).
const FS_STORM_MS: u64 = 400;
const TIMER_HOUSEKEEPING: usize = 42;
const TIMER_ICONS: usize = 43;
const TIMER_WORKAREA: usize = 45;
/// After a display change the fences wait this long for the monitors to settle (plugging,
/// unplugging and a monitor waking pass through in-between sets) before they are laid out.
const DISPLAY_SETTLE_MS: u32 = 1000;
const TIMER_CMD_RETRY: usize = 46;
/// The frame message arrived while the App was borrowed (modal loop); retry shortly.
const TIMER_FRAME_RETRY: usize = 47;
/// `--test-script` stepper.
#[cfg(debug_assertions)]
const TIMER_TEST: usize = 48;
/// Retry a completed Peek focus handoff if the App is temporarily borrowed.
const TIMER_PEEK_FOCUS_RETRY: usize = 49;
/// `events.subscribe` diff tick while at least one CLI stream is open (see `ipc.rs`).
const TIMER_IPC_EVENTS: usize = 53;
/// Re-armed by every panel draw: fires once drawing has been quiet longer than the slowest
/// widget refresh cycle (`10s`) and releases GPU scratch memory (`RenderStack::trim`) without
/// thrashing D2D caches between active 5-10s widget polls.
const TIMER_GPU_TRIM: usize = 54;
const GPU_TRIM_IDLE_MS: u32 = 15_000;
/// The tray icon could not be added (taskbar not ready, or the App was busy on
/// `TaskbarCreated`): try again.
const TIMER_TRAY_RETRY: usize = 57;
const TRAY_RETRY_MS: u32 = 2_000;
/// WM_ENDSESSION(FALSE) arrived while the App was borrowed: hide the icons again shortly.
const TIMER_SHUTDOWN_CANCELLED: usize = 58;
/// A theme, accent or system settings change arrived while the App was borrowed: apply it
/// shortly.
const TIMER_SYSTEM_SETTINGS_RETRY: usize = 52;
/// Rebuilding the GPU device failed (driver reset in progress): try again, backing off.
const TIMER_DEVICE_RETRY: usize = 59;
const DEVICE_RETRY_FIRST_MS: u32 = 1_000;
/// `TaskbarCreated` arrived while the App was borrowed: renew the shell change registration
/// shortly.
const TIMER_SHELL_WATCH_RETRY: usize = 62;
/// The Store edition's startup switch was read (`WM_APP_STARTUP_TASK`); retried while the App
/// is borrowed.
const TIMER_STARTUP_TASK: usize = 64;
/// A `.tmp` the rules skipped as too new has lasted long enough: sync the desktop again.
const TIMER_TMP_SETTLE: usize = 65;
const TIMER_OWNERSHIP: usize = 66;
/// Two seconds after the native settings page is ready: one working-set trim. The idle trim
/// waits while Settings is open, and Settings opened soon after startup would otherwise keep
/// the cold startup pages resident beside the settings controls.
const TIMER_SETTINGS_TRIM: usize = 67;
const SETTINGS_TRIM_MS: u32 = 2_000;
const DEVICE_RETRY_MAX_MS: u32 = 30_000;
const TIMER_DOCK: usize = 68;
const TIMER_WIDGET_OCCLUSION: usize = 69;
const TIMER_WIDGET_DATA_RETRY: usize = 70;
const TIMER_CLIPBOARD_PAUSE: usize = 74;
const TIMER_WIDGET_DEVICE_CHANGE: usize = 71;
const TIMER_WIDGET_DEVICE_FOLLOWUP: usize = 72;
/// Pre-builds parked fence windows shortly after starting in Dock mode so the first
/// double-click switch back to fences has zero creation latency.
const TIMER_WARM_PARKED_FENCES: usize = 73;
/// Growth of private commit plus GPU memory that logs a memory line before the hour is up.
const MEMORY_LOG_GROWTH: u64 = 64 << 20;
const SPI_SETWORKAREA: usize = 0x002F;
const TRAY_ID: u32 = 1;
const HOTKEY_PEEK: i32 = 1;
/// Registered for a moment to learn whether a shortcut the user picks is free.
const HOTKEY_PROBE: i32 = 2;

/// How long a fence-menu "新建" keeps its claim on the next desktop item (plan §5.8).
const PENDING_CREATION_SECS: u64 = 15;
/// How long a shell drop onto a virtual fence claims the shortcuts that appear on the desktop
/// afterwards.
const SHELL_DROP_CLAIM_SECS: u64 = 5;

/// Frame cadence of one animation run (from the first requested frame to the frame nothing
/// moves any more), for the "animation run stuttered" diagnostics.
#[derive(Default, Clone, Copy)]
struct FrameRun {
    started: Option<Instant>,
    frames: u32,
    max_gap: Duration,
    max_frame: Duration,
}

/// Runtime-only: a desktop path we expect to appear shortly (created from a fence's "新建" menu,
/// or moved out of a folder portal) goes straight into `fence`, bypassing the rules.
struct PendingRoute {
    fence: FenceId,
    path: PathBuf,
    since: Instant,
    /// Open the inline rename popup once it lands ("新建").
    rename: bool,
}

pub struct Args {
    pub light: bool,
    pub dark: bool,
    pub no_hide_icons: bool,
    pub exit_after_ms: Option<u32>,
    pub dump_stats: bool,
    pub open_settings: bool,
    /// `--portal <folder>`: create (or reveal) a folder-portal fence for this folder at start.
    pub portal: Option<String>,
    /// `--test-script <file>`: drive the app from a script (see `testscript.rs`).
    #[cfg(debug_assertions)]
    pub test_script: Option<String>,
    /// `CLEARDESK_INSTANCE` (trimmed, non-empty) of this process; names the IPC pipe.
    pub instance: Option<String>,
}

pub struct App {
    clipboard_panel: Option<cleardesk_clipboard::ClipboardHandle>,
    resources: resources::Resources,
    launcher: launcher::Launcher,
    widgets: widgets::WidgetsRuntime,
    native_hook: Option<pecofence_platform::input_hook::Hook>,
    native_spacing: [i32; 2],
    ownership: Option<ownership_service::OwnershipService>,
    native_display_change: Arc<ownership_service::DisplayChange>,
    native_display_wait: Rc<Cell<Option<ownership_service::DisplayWait>>>,
    state: AppState,
    ctx: Rc<FenceContext>,
    fences: HashMap<FenceId, FenceWindow>,
    /// Windows of deleted / merged fences, kept alive while they fade out; dropped (destroyed)
    /// on `Command::FadeOutDone`.
    dying: Vec<FenceWindow>,
    /// GPU recovery retry: one is armed (`TIMER_DEVICE_RETRY`), and the delay of the next one.
    device_retry_pending: bool,
    device_retry_ms: u32,
    /// GPU memory at the first idle point after startup or the last rebuild that handed it
    /// back, and when that rebuild ran (`motion::hand_back_gpu_memory`).
    gpu_baseline: Option<u64>,
    gpu_rebuilt: Option<Instant>,
    /// `--test-script` state while a script runs.
    #[cfg(debug_assertions)]
    test: Option<testscript::TestScript>,
    /// Selection kept by a Ctrl / Shift desktop marquee in progress (empty for a plain one);
    /// `None` between marquees.
    marquee_base: Option<Vec<(HWND, FenceId)>>,
    /// Our rubber band for desktop marquees (created on first use), and whether the marquee in
    /// progress shows it (only while Explorer's icons are hidden: Explorer draws its own).
    marquee_band: Option<crate::marquee_band::MarqueeBand>,
    marquee_draws_band: bool,
    anchor: AnchorCell,
    control: Window,
    queue: CommandQueue,
    tray: Option<TrayIcon>,
    /// The user's and the public desktop folder, each with its watcher (restarted per folder
    /// by `revive_watchers`).
    watchers: Vec<(PathBuf, DirWatcher)>,
    /// Shell change notifications for the Recycle Bin and the desktop namespace, which no
    /// folder watcher sees (`None` when the shell refused the registration).
    _shell_watch: Option<ShellChangeWatch>,
    /// One watcher per folder-portal fence on the folder it currently shows (kept in sync by
    /// `ensure_portal_watchers`; navigating swaps the watcher).
    portal_watchers: HashMap<FenceId, (PathBuf, DirWatcher)>,
    /// Portal folders whose watcher could not be started after a long wait (an unreachable
    /// network share): how many times, and when to try again (see `ensure_portal_watchers`).
    watcher_retry: HashMap<PathBuf, (u32, Instant)>,
    fs_pending: Arc<Mutex<Vec<FsEvent>>>,
    /// Finished shell file operations from the worker threads (see `fileops.rs`).
    fileops_done: fileops::FileOpResults,
    /// File operations still running: their PendingRoutes must not expire mid-copy.
    fileops_running: usize,
    /// Serial of the last file operation started (`run_fileop`).
    fileop_serial: u64,
    /// CLI requests waiting for the UI thread (see `ipc_server.rs` / `ipc.rs`).
    ipc_pending: PendingQueue,
    /// The named-pipe listener; `None` when the pipe name was unavailable.
    _ipc: Option<IpcServer>,
    /// Warnings the CLI handler being run has queued for its reply (see `ipc.rs`).
    ipc_warnings: Vec<String>,
    /// Open `events.subscribe` streams and the last tick's state they are diffed against.
    ipc_subscribers: Vec<ipc::IpcSubscriber>,
    ipc_event_state: Option<ipc::EventState>,
    /// `CLEARDESK_INSTANCE` of this process (reported by `status.get`).
    instance: Option<String>,
    settings: Option<SettingsHost>,
    transparency_preview: settings::TransparencyPreview,
    /// Fence to select on the settings page once it reports `ready` (opened via 栅栏选项…).
    settings_focus_fence: Option<FenceId>,
    settings_request: u64,
    /// The first start's welcome notice while it is on screen (see `welcome.rs`).
    welcome: Option<crate::notice::Notice>,
    /// The fence Settings › 「栅栏」 is editing, which wears the selection ring (`group.rs`).
    settings_ring: Option<FenceId>,
    settings_class: WindowClass,
    theme_mode: ThemeMode,
    /// The user's accent palette at the last visual refresh (None = built-in default look).
    accent: Option<systheme::AccentPalette>,
    pending_routes: Vec<PendingRoute>,
    /// The virtual fence a shell drop just went to, and when: the first desktop change batch
    /// within `SHELL_DROP_CLAIM_SECS` that adds shortcuts puts them into it (the shell writes
    /// some after `Drop` returned), see `on_fs_changed`.
    shell_drop_claim: Option<(FenceId, Instant)>,
    /// Previous frame's timestamp while an animation runs (frame-gap diagnostics).
    frame_prev: Option<Instant>,
    /// Cadence statistics of the animation run in progress.
    frame_run: FrameRun,
    /// `--no-hide-icons`: keep Explorer's icons visible this run without persisting the choice.
    no_hide_icons: bool,
    /// The Store edition's startup switch as last read on a worker: 0 not read, 1 off, 2 on.
    store_startup: Arc<std::sync::atomic::AtomicU8>,
    /// `--light` / `--dark`: pin the theme this run.
    theme_override: Option<ThemeMode>,
    peek_class: WindowClass,
    /// Dimmer windows while a Peek is active.
    peek: Option<PeekOverlay>,
    /// Peek search matches in reading order (host window, tab, item) and the highlighted one.
    peek_hits: Vec<(FenceId, FenceId, ItemId)>,
    peek_hit: usize,
    /// Fences the search moved to another tab, with the tab each showed before.
    peek_tabs: HashMap<FenceId, FenceId>,
    /// The desktop folder could not be read at the last sync (removable / network drive).
    desktop_unavailable: bool,
    /// The tray told the user that the configuration cannot be saved (once per run).
    save_failure_shown: bool,
    /// Last run of the rules that depend on the clock ("闲置天数"); see `housekeeping`.
    idle_rules_checked: Option<Instant>,
    /// When the last memory line was logged and the total it showed; see `log_memory`.
    memory_logged: Option<(Instant, u64)>,
    /// The hotkey currently registered (None = registration failed or Peek disabled).
    peek_hotkey: Option<Hotkey>,
    /// The combination the last `sync_peek_hotkey` tried to register (the user's choice), so a
    /// persisting conflict does not re-toast on every settings apply.
    peek_hotkey_wanted: Option<Hotkey>,
    /// The settings page is recording a new shortcut: `peek_hotkey` is unregistered meanwhile,
    /// so pressing it reaches the page instead of starting a Peek.
    peek_hotkey_paused: bool,
    /// Items put on the clipboard with 剪切 (drawn dimmed) and the clipboard sequence number at
    /// that moment: any later clipboard change (Explorer pasted, something else was copied)
    /// clears the dimming.
    cut_items: HashSet<ItemId>,
    cut_clip_seq: u32,
    /// A paste of cut files is still being moved by a worker thread: the serial of that file
    /// operation and the clipboard sequence number at the paste. The clipboard is emptied when
    /// the move succeeds, unless something else was put on it meanwhile (see `paste_into`).
    cut_paste: Option<(u64, u32)>,
}

pub type AppCell = Rc<RefCell<Option<App>>>;

/// Seconds from Explorer's start to this process's, to a tenth (negative: Explorer restarted
/// since).
fn seconds_after_explorer() -> Option<f64> {
    let explorer = desktop::window_pid(desktop::shell_window());
    process::seconds_after_start_of(explorer).map(|s| (s * 10.0).round() / 10.0)
}

/// The variant name of a command (its `Debug` form up to the first `{`, `(` or space).
fn command_name(cmd: &Command) -> String {
    let s = format!("{cmd:?}");
    s.split(['{', '(', ' ']).next().unwrap_or("").to_string()
}

impl App {
    /// Creates everything and returns the shared cell the control window drives.
    pub fn create(args: Args) -> Result<AppCell> {
        let cell: AppCell = Rc::new(RefCell::new(None));

        // Elevation decides which windows the fences may be placed under; the delay after
        // Explorer shows how long a launch at sign-in waited.
        let after_explorer_s = seconds_after_explorer();
        tracing::info!(
            packaged = process::is_packaged(),
            elevated = ?process::is_elevated(process::current_pid()),
            after_explorer_s = ?after_explorer_s,
            "process started"
        );
        let stack = Rc::new(RenderStack::new()?);
        tracing::info!(
            queue = stack.queue_path,
            warp = stack.is_warp,
            "composition stack ready"
        );

        let areas = work_areas();
        fences::log_monitors(&areas);
        let mut state = AppState::load(areas);
        let clipboard_root = state.config_path_on_disk().with_file_name("clipboard");
        match cleardesk_clipboard::migrate_preferences(&clipboard_root, &mut state.config.settings.clipboard) {
            Ok(true) => state.mark_dirty(),
            Ok(false) => {},
            Err(error) => tracing::warn!(%error, "could not migrate clipboard preferences"),
        }
        tracing::info!(
            path = %state.config_path().display(),
            storage = state.storage_kind(),
            first_run = state.first_run,
            fences = state.fences().len(),
            "config loaded"
        );
        if let Some(p) = &state.recovered_from {
            tracing::warn!(from = %p.display(), "config recovered from backup");
        }
        if let Some(p) = &state.unreadable_moved_to {
            tracing::warn!(to = %p.display(), "config.json unreadable; kept aside");
        }

        let theme_mode = pick_theme_mode(state.config.settings.theme, args.light, args.dark);
        tray::set_dark_menus(theme_mode == ThemeMode::Dark);
        let accent = systheme::accent_palette();
        let theme = theme_for(theme_mode, accent.as_ref());

        let queue = CommandQueue::new();
        // The desktop anchor once it exists: WM_QUERYENDSESSION shows the real icons again
        // through it while a menu or dialog holds the App.
        let session_anchor: Rc<std::cell::OnceCell<AnchorCell>> = Rc::default();

        // Control window: timers, tray callbacks, command pump.
        let native_display_change = Arc::new(ownership_service::DisplayChange::default());
        let native_display_wait: Rc<Cell<Option<ownership_service::DisplayWait>>> =
            Rc::new(Cell::new(None));
        let control_class = WindowClass::register("ClearDesk.Control", ClassOptions::default())?;
        let control_handler: MessageHandler = {
            let cell = cell.clone();
            let native_display_change = native_display_change.clone();
            let native_display_wait = native_display_wait.clone();
            let taskbar_created = desktop::taskbar_created_message();
            // Folder-watcher debounce state (see WM_APP_FS_CHANGED / TIMER_FS).
            let fs_armed = Cell::new(false);
            let fs_flushed: Cell<Option<Instant>> = Cell::new(None);
            // The pending batch must sync the desktop even if its events all lie in portal
            // folders: a shell notice or a menu asked for it.
            let fs_desktop = Cell::new(false);
            // TIMER_ICONS is armed for a batch of results (see WM_APP_ICON_READY).
            let icons_armed = Cell::new(false);
            let peek_focus_pending: Cell<Option<usize>> = Cell::new(None);
            // A display change is waiting out DISPLAY_SETTLE_MS on TIMER_WORKAREA.
            let display_settling = Cell::new(false);
            let session_anchor = session_anchor.clone();
            let queue = queue.clone();
            Box::new(
                move |hwnd: HWND, message: u32, wparam: usize, lparam: isize| -> Option<isize> {
                    match message {
                        WM_APP_COMMAND => {
                            if let Ok(mut guard) = cell.try_borrow_mut() {
                                if let Some(app) = guard.as_mut() {
                                    app.process_commands();
                                }
                            } else {
                                // The App is borrowed (modal loop inside a handler: menu, file
                                // dialog): retry shortly. A re-post would spin the CPU for as
                                // long as the modal loop runs.
                                window::set_timer(hwnd, TIMER_CMD_RETRY, 50);
                            }
                            Some(0)
                        }
                        WM_APP_PEEK_FOCUSED => {
                            peek_focus_pending.set(Some(wparam));
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.on_peek_focused(HWND(wparam as *mut core::ffi::c_void));
                                peek_focus_pending.set(None);
                            } else {
                                window::set_timer(hwnd, TIMER_PEEK_FOCUS_RETRY, 50);
                            }
                            Some(0)
                        }
                        ownership_service::WM_NATIVE_MOUSE => {
                            if let Some(event) =
                                pecofence_platform::input_hook::MouseEvent::decode(wparam, lparam)
                            {
                                queue.push(Command::NativeMouse(event));
                            }
                            Some(0)
                        }
                        ownership_service::WM_NATIVE_RESULTS => {
                            queue.push(Command::NativeReconcile);
                            Some(0)
                        }
                        WM_APP_FS_CHANGED | WM_APP_SHELL_CHANGED => {
                            let shell_event = if message == WM_APP_SHELL_CHANGED {
                                // The shell's own notice (Recycle Bin filled or emptied, a
                                // desktop namespace item toggled, or desktop refresh/assoc rebuild).
                                let event = ShellChangeWatch::release(wparam, lparam);
                                // The Recycle Bin may have changed: ask it at the next sync.
                                // Plain folder events leave the cached answer alone (asking
                                // touches every fixed drive); without this channel the sync
                                // itself asks every time.
                                shell::recycle_bin_changed();
                                event
                            } else {
                                0
                            };
                            if let Ok(guard) = cell.try_borrow()
                                && let Some(app) = guard.as_ref()
                                && let Some(service) = &app.ownership
                            {
                                // Explorer can clamp parked icons on a shell refresh, icon-cache
                                // rebuild, or desktop inventory change (e.g. installer creating a
                                // shortcut) before TIMER_FS fires: veil/reassert immediately.
                                if ShellChangeWatch::is_view_refresh_event(shell_event) {
                                    service.desktop_refreshed();
                                } else if ShellChangeWatch::is_desktop_mutation_event(shell_event)
                                    || (message == WM_APP_FS_CHANGED
                                        && wparam >= sync::FS_DESKTOP_INVENTORY)
                                {
                                    service.desktop_mutated();
                                } else {
                                    service.reassert_parking();
                                }
                            }
                            if message == WM_APP_SHELL_CHANGED || wparam != 0 {
                                fs_desktop.set(true);
                            }
                            // Explorer reacts to a folder change within a frame or two; a file
                            // the shell just moved onto the desktop (drag-out from a portal)
                            // must be filed as fast. Coalesce for one short window, never
                            // postpone while events keep coming, and back off only when a
                            // batch has just run (a big copy in progress).
                            if !fs_armed.replace(true) {
                                let storm = fs_flushed.get().is_some_and(|t| {
                                    t.elapsed() < Duration::from_millis(FS_STORM_MS)
                                });
                                let delay = if storm { FS_STORM_MS } else { FS_DEBOUNCE_MS };
                                window::set_timer(hwnd, TIMER_FS, delay as u32);
                            }
                            Some(0)
                        }
                        WM_APP_STARTUP_TASK => {
                            window::set_timer(hwnd, TIMER_STARTUP_TASK, 1);
                            Some(0)
                        }
                        crate::commands::WM_APP_CLIPBOARD_SETTINGS => {
                            queue.push(Command::OpenClipboardSettings);
                            Some(0)
                        }
                        crate::commands::WM_APP_CLIPBOARD_ARCHIVE => {
                            queue.push(Command::ClipboardArchiveFinished);
                            Some(0)
                        }
                        crate::commands::WM_APP_CLIPBOARD_PAUSE => {
                            window::set_timer(hwnd, TIMER_CLIPBOARD_PAUSE, 10);
                            Some(0)
                        }
                        WM_APP_WIDGET_DATA => {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                window::kill_timer(hwnd, TIMER_WIDGET_DATA_RETRY);
                                app.on_widget_data();
                            } else {
                                // Busy (modal menu/dialog or still finishing startup): retry soon
                                // instead of dropping the update notification.
                                window::set_timer(hwnd, TIMER_WIDGET_DATA_RETRY, 50);
                            }
                            Some(0)
                        }
                        WM_APP_ICON_READY => {
                            // One timer per batch: SetTimer restarts a running timer, so arming
                            // it for every result would hold the drain back for as long as the
                            // workers keep finishing icons less than 40 ms apart.
                            if !icons_armed.replace(true) {
                                window::set_timer(hwnd, TIMER_ICONS, 40);
                            }
                            Some(0)
                        }
                        msg::WM_HOTKEY if wparam as i32 == hotkey::RECORD_ID => {
                            if let Ok(guard) = cell.try_borrow()
                                && let Some(app) = guard.as_ref()
                                && let Some(host) = &app.settings
                            {
                                host.post(crate::settings_host::HostMessage::HotkeyRecorded {
                                    mods: lparam as u32 & 15,
                                    vk: (lparam as u32 >> 16) & 0xffff,
                                });
                            }
                            Some(0)
                        }
                        msg::WM_HOTKEY if resources::CLIPBOARD_IDS.contains(&(wparam as i32)) => {
                            if let Ok(mut guard) = cell.try_borrow_mut() && let Some(app) = guard.as_mut() {
                                app.toggle_clipboard_hotkey(wparam as i32);
                            }
                            Some(0)
                        }
                        msg::WM_HOTKEY if resources::CAPTURE_IDS.contains(&(wparam as i32)) => {
                            if let Ok(mut guard) = cell.try_borrow_mut() && let Some(app) = guard.as_mut() {
                                app.open_capture(true);
                            }
                            Some(0)
                        }
                        msg::WM_HOTKEY if matches!(wparam as i32, launcher::KEY | launcher::TAP) => {
                            if let Ok(mut guard) = cell.try_borrow_mut() && let Some(app) = guard.as_mut() {
                                app.toggle_launcher();
                            }
                            Some(0)
                        }
                        msg::WM_HOTKEY if wparam as i32 == HOTKEY_PEEK => {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.toggle_peek();
                            }
                            Some(0)
                        }
                        WM_APP_TRAY => {
                            let ev = tray::decode_tray_message(wparam, lparam);
                            // Right click (or Shift+F10) = menu; left click (or Enter) =
                            // settings, at once: no double-click action to wait for.
                            if ev.event == tray::TRAY_EVENT_CONTEXTMENU {
                                if let Ok(mut guard) = cell.try_borrow_mut()
                                    && let Some(app) = guard.as_mut()
                                {
                                    app.show_tray_menu(ev.x, ev.y);
                                }
                            } else if (ev.event == tray::TRAY_EVENT_SELECT
                                || ev.event == tray::TRAY_EVENT_KEYSELECT)
                                && let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.open_settings();
                            }
                            Some(0)
                        }
                        msg::WM_TIMER => {
                            match wparam {
                                launcher::TIMER => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                        && let Some(search) = app.launcher.session.as_mut() {
                                        search.poll();
                                    }
                                }
                                TIMER_OWNERSHIP => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.poll_ownership();
                                    }
                                }
                                TIMER_SAVE => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        window::kill_timer(hwnd, TIMER_SAVE);
                                        app.state.queue_save_if_dirty();
                                        app.notice_save_failure();
                                    } else {
                                        // Busy (modal loop): retry shortly instead of dropping.
                                        window::set_timer(hwnd, TIMER_SAVE, 500);
                                    }
                                }
                                TIMER_FS => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        window::kill_timer(hwnd, TIMER_FS);
                                        fs_armed.set(false);
                                        app.on_fs_changed(fs_desktop.take());
                                        fs_flushed.set(Some(Instant::now()));
                                    } else {
                                        // Busy (modal loop): retry shortly; stays armed.
                                        window::set_timer(hwnd, TIMER_FS, FS_STORM_MS as u32);
                                    }
                                }
                                TIMER_GPU_TRIM => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        window::kill_timer(hwnd, TIMER_GPU_TRIM);
                                        app.trim_gpu_if_idle();
                                    }
                                }
                                TIMER_SETTINGS_TRIM => {
                                    window::kill_timer(hwnd, TIMER_SETTINGS_TRIM);
                                    pecofence_platform::memstats::compact_heap();
                                }
                                TIMER_SHELL_WATCH_RETRY
                                | TIMER_STARTUP_TASK
                                | TIMER_TMP_SETTLE => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        window::kill_timer(hwnd, wparam);
                                        match wparam {
                                            TIMER_SHELL_WATCH_RETRY => app.renew_shell_watch(),
                                            TIMER_STARTUP_TASK => app.finish_store_startup(),
                                            TIMER_TMP_SETTLE => app.sync_settled_tmp(),
                                            _ => {}
                                        }
                                    } else {
                                        window::set_timer(hwnd, wparam, 200);
                                    }
                                }
                                TIMER_DOCK => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.check_desktop_dock();
                                    }
                                }
                                TIMER_WIDGET_OCCLUSION => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.sync_widget_visibility();
                                        app.check_widget_input_wake();
                                    }
                                }
                                TIMER_CLIPBOARD_PAUSE => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        window::kill_timer(hwnd, TIMER_CLIPBOARD_PAUSE);
                                        app.sync_clipboard_pause();
                                    }
                                }
                                TIMER_WIDGET_DATA_RETRY => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        window::kill_timer(hwnd, TIMER_WIDGET_DATA_RETRY);
                                        app.on_widget_data();
                                    } else {
                                        window::set_timer(hwnd, TIMER_WIDGET_DATA_RETRY, 50);
                                    }
                                }
                                TIMER_WIDGET_DEVICE_CHANGE => {
                                    window::kill_timer(hwnd, TIMER_WIDGET_DEVICE_CHANGE);
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.on_widget_device_change(false);
                                    } else {
                                        window::set_timer(hwnd, TIMER_WIDGET_DEVICE_CHANGE, 200);
                                    }
                                }
                                TIMER_WIDGET_DEVICE_FOLLOWUP => {
                                    window::kill_timer(hwnd, TIMER_WIDGET_DEVICE_FOLLOWUP);
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.on_widget_device_change(true);
                                    } else {
                                        window::set_timer(hwnd, TIMER_WIDGET_DEVICE_FOLLOWUP, 200);
                                    }
                                }
                                TIMER_HOUSEKEEPING => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.housekeeping();
                                    }
                                }
                                TIMER_IPC_EVENTS => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.ipc_events_tick();
                                    }
                                }
                                TIMER_ICONS => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        icons_armed.set(false);
                                        window::kill_timer(hwnd, TIMER_ICONS);
                                        app.on_icons_ready();
                                    } else {
                                        // Native window creation and menus pump messages while the
                                        // App is borrowed. Keep the completed icon batch pending;
                                        // workers may have sent their final notification.
                                        window::set_timer(hwnd, TIMER_ICONS, 100);
                                    }
                                }
                                TIMER_CMD_RETRY => {
                                    window::kill_timer(hwnd, TIMER_CMD_RETRY);
                                    window::post_message(hwnd, WM_APP_COMMAND, 0, 0);
                                }
                                TIMER_FRAME_RETRY => {
                                    window::kill_timer(hwnd, TIMER_FRAME_RETRY);
                                    window::post_message(hwnd, WM_APP_FRAME, 0, 0);
                                }
                                TIMER_PEEK_FOCUS_RETRY => {
                                    window::kill_timer(hwnd, TIMER_PEEK_FOCUS_RETRY);
                                    if let Some(dimmer) = peek_focus_pending.get() {
                                        if let Ok(mut guard) = cell.try_borrow_mut()
                                            && let Some(app) = guard.as_mut()
                                        {
                                            app.on_peek_focused(HWND(
                                                dimmer as *mut core::ffi::c_void,
                                            ));
                                            peek_focus_pending.set(None);
                                        } else {
                                            window::set_timer(hwnd, TIMER_PEEK_FOCUS_RETRY, 50);
                                        }
                                    }
                                }
                                #[cfg(debug_assertions)]
                                TIMER_TEST => {
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.test_step();
                                        if app.test.is_none() {
                                            window::kill_timer(hwnd, TIMER_TEST);
                                        }
                                    }
                                }
                                TIMER_DEVICE_RETRY => {
                                    window::kill_timer(hwnd, TIMER_DEVICE_RETRY);
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.retry_device_recovery();
                                    } else {
                                        window::set_timer(hwnd, TIMER_DEVICE_RETRY, 250);
                                    }
                                }
                                TIMER_SHUTDOWN_CANCELLED => {
                                    window::kill_timer(hwnd, TIMER_SHUTDOWN_CANCELLED);
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.shutdown_cancelled();
                                    } else {
                                        window::set_timer(hwnd, TIMER_SHUTDOWN_CANCELLED, 250);
                                    }
                                }
                                TIMER_SYSTEM_SETTINGS_RETRY => {
                                    window::kill_timer(hwnd, TIMER_SYSTEM_SETTINGS_RETRY);
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.on_system_settings_changed();
                                    } else {
                                        window::set_timer(hwnd, TIMER_SYSTEM_SETTINGS_RETRY, 250);
                                    }
                                }
                                TIMER_TRAY_RETRY => {
                                    window::kill_timer(hwnd, TIMER_TRAY_RETRY);
                                    let shown = cell
                                        .try_borrow()
                                        .ok()
                                        .and_then(|g| g.as_ref().map(App::show_tray));
                                    if shown != Some(true) {
                                        window::set_timer(hwnd, TIMER_TRAY_RETRY, TRAY_RETRY_MS);
                                    }
                                }
                                TIMER_WARM_PARKED_FENCES => {
                                    window::kill_timer(hwnd, TIMER_WARM_PARKED_FENCES);
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        app.warm_parked_fences();
                                    } else {
                                        window::set_timer(hwnd, TIMER_WARM_PARKED_FENCES, 500);
                                    }
                                }
                                TIMER_WORKAREA => {
                                    window::kill_timer(hwnd, TIMER_WORKAREA);
                                    let Some(wait) = native_display_wait.get() else {
                                        return Some(0);
                                    };
                                    let Some(remaining) = wait.remaining(
                                        native_display_change.revision(),
                                        Instant::now(),
                                    ) else {
                                        return Some(0);
                                    };
                                    if !remaining.is_zero() {
                                        window::set_timer(
                                            hwnd,
                                            TIMER_WORKAREA,
                                            remaining.as_millis().max(1) as u32,
                                        );
                                        return Some(0);
                                    }
                                    if let Ok(mut guard) = cell.try_borrow_mut()
                                        && let Some(app) = guard.as_mut()
                                    {
                                        tracing::info!("work area changed; re-laying out fences");
                                        let ready = app.on_display_changed(wait.revision())
                                            && !native_display_change.pending();
                                        display_settling.set(!ready);
                                        if native_display_wait.get().map(|w| w.revision())
                                            == Some(wait.revision())
                                        {
                                            if ready {
                                                native_display_wait.set(None);
                                            } else {
                                                native_display_change.schedule(
                                                    &native_display_wait,
                                                    hwnd,
                                                    DISPLAY_SETTLE_MS,
                                                );
                                            }
                                        }
                                    } else {
                                        native_display_change.schedule(
                                            &native_display_wait,
                                            hwnd,
                                            500,
                                        );
                                    }
                                }
                                _ => {}
                            }
                            Some(0)
                        }
                        WM_APP_FRAME => {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.on_frame();
                            } else {
                                window::set_timer(hwnd, TIMER_FRAME_RETRY, 16);
                            }
                            Some(0)
                        }
                        WM_APP_FOREGROUND_CHANGED => {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                if let Some(service) = &app.ownership {
                                    service.reassert_parking();
                                }
                                app.dock_foreground_changed();
                                app.sync_widget_visibility();
                            }
                            Some(0)
                        }
                        msg::WM_SETTINGCHANGE if wparam == SPI_SETWORKAREA => {
                            // Taskbar moved/resized/auto-hide toggled. The shell may broadcast
                            // several times while the taskbar animates; coalesce (and never cut
                            // a display change's wait short).
                            let wait = if display_settling.get() {
                                DISPLAY_SETTLE_MS
                            } else {
                                250
                            };
                            native_display_change.schedule(&native_display_wait, hwnd, wait);
                            None
                        }
                        msg::WM_SETTINGCHANGE
                        | msg::WM_THEMECHANGED
                        | msg::WM_DWMCOLORIZATIONCOLORCHANGED => {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.on_system_settings_changed();
                            } else {
                                // A menu or dialog runs; Windows does not repeat the broadcast.
                                window::set_timer(hwnd, TIMER_SYSTEM_SETTINGS_RETRY, 250);
                            }
                            None
                        }
                        msg::WM_DISPLAYCHANGE | ownership_service::WM_NATIVE_DISPLAY_CHANGED => {
                            // Each change restarts the wait: lay out once the monitors settled.
                            display_settling.set(true);
                            native_display_change.schedule(
                                &native_display_wait,
                                hwnd,
                                DISPLAY_SETTLE_MS,
                            );
                            Some(0)
                        }
                        msg::WM_DEVICECHANGE
                            if matches!(wparam, 0x0007 | 0x8000 | 0x8004 | 0x8006) =>
                        {
                            // Debounce USB/HID/Bluetooth arrival, removal, and PnP property bursts.
                            window::set_timer(hwnd, TIMER_WIDGET_DEVICE_CHANGE, 500);
                            None
                        }
                        msg::WM_POWERBROADCAST
                            if matches!(
                                wparam,
                                msg::PBT_APMPOWERSTATUSCHANGE
                                    | msg::PBT_APMRESUMEAUTOMATIC
                                    | msg::PBT_APMRESUMESUSPEND
                            ) =>
                        {
                            window::set_timer(hwnd, TIMER_WIDGET_DEVICE_CHANGE, 600);
                            None
                        }
                        m if m == taskbar_created && m != 0 => {
                            // Explorer (re)started: its new taskbar has no notification icons.
                            tracing::info!("TaskbarCreated: adding the tray icon again");
                            let shown = cell
                                .try_borrow()
                                .ok()
                                .and_then(|g| g.as_ref().map(App::show_tray));
                            if shown != Some(true) {
                                window::set_timer(hwnd, TIMER_TRAY_RETRY, 250);
                            }
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.renew_shell_watch();
                            } else {
                                window::set_timer(hwnd, TIMER_SHELL_WATCH_RETRY, 250);
                            }
                            Some(0)
                        }
                        msg::WM_QUERYENDSESSION => {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.stop_native_ownership();
                                app.state.save_if_dirty();
                                if let Some(a) = app.anchor.borrow_mut().as_mut() {
                                    a.restore_desktop_icons();
                                }
                            } else if let Some(anchor) = session_anchor.get()
                                && let Ok(mut guard) = anchor.try_borrow_mut()
                                && let Some(a) = guard.as_mut()
                            {
                                // The session may end before the menu or dialog returns.
                                a.restore_desktop_icons();
                            }
                            Some(1)
                        }
                        msg::WM_CANCELMODE if window::session_ending() => {
                            // The session ends while the tray menu is open: show the real icons
                            // before the menu closes, as for a fence menu (`on_cancelmode`).
                            if let Some(anchor) = session_anchor.get()
                                && let Ok(mut guard) = anchor.try_borrow_mut()
                                && let Some(a) = guard.as_mut()
                            {
                                tracing::info!("session ending with a menu open");
                                a.restore_desktop_icons();
                            }
                            None
                        }
                        msg::WM_ENDSESSION if wparam == 0 => {
                            // The shutdown was cancelled (another program refused, or the user
                            // chose Cancel): WM_QUERYENDSESSION showed the real icons again.
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.shutdown_cancelled();
                            } else {
                                window::set_timer(hwnd, TIMER_SHUTDOWN_CANCELLED, 250);
                            }
                            Some(0)
                        }
                        msg::WM_ENDSESSION => {
                            // The session ends, or a package update or Restart Manager asks
                            // this program to close (ENDSESSION_CLOSEAPP): leave as 退出 does
                            // (WM_QUERYENDSESSION saved and showed the icons). Staying makes
                            // Windows wait, then kill it and report a hang.
                            tracing::info!(close_app = lparam & 1 != 0, "session ending: quitting");
                            if cell.try_borrow_mut().is_err() {
                                // A menu holds the App, and its loop keeps running past the
                                // quit below: close it, then quit as 退出 does (saving first)
                                // once the App is free again.
                                tray::end_menu();
                                queue.push(Command::Quit);
                            }
                            window::post_quit(0);
                            Some(0)
                        }
                        msg::WM_CLOSE => {
                            if let Ok(mut guard) = cell.try_borrow_mut()
                                && let Some(app) = guard.as_mut()
                            {
                                app.stop_native_ownership();
                                app.state.save_if_dirty();
                                if let Some(a) = app.anchor.borrow_mut().as_mut() {
                                    a.restore_desktop_icons();
                                }
                            } else {
                                queue.push(Command::Quit);
                            }
                            window::post_quit(0);
                            Some(0)
                        }
                        msg::WM_DESTROY => Some(0),
                        _ => None,
                    }
                },
            )
        };
        let control = WindowBuilder::new(&control_class)
            .title("ClearDesk")
            .style(style::POPUP)
            .ex_style(style::EX_TOOLWINDOW | style::EX_NOACTIVATE)
            .bounds(0, 0, 0, 0)
            .create(control_handler)?;
        queue.attach(&control);
        std::mem::forget(control_class); // class lives for the process

        // Desktop anchor (z-order, show desktop, quick hide, icon hiding).
        let sentinel_class = anchor::register_sentinel_class()?;
        let zmode = match state.config.settings.zorder {
            ZOrderSetting::InsertAboveHost => ZMode::InsertAboveHost,
            ZOrderSetting::HwndBottom => ZMode::HwndBottom,
        };
        let behavior = match state.config.settings.show_desktop {
            ShowDesktopSetting::KeepVisible => ShowDesktopBehavior::KeepVisible,
            ShowDesktopSetting::HideWithDesktop => ShowDesktopBehavior::HideWithDesktop,
        };
        let anchor_cell = DesktopAnchor::create(
            zmode,
            behavior,
            state.config.settings.quick_hide.enabled || state.config.settings.dock.double_click_switch,
            &sentinel_class,
        )?;
        std::mem::forget(sentinel_class);
        let _ = session_anchor.set(anchor_cell.clone());
        if let Some(a) = anchor_cell.borrow_mut().as_mut() {
            a.set_ownership_ledger(state.config_path_on_disk().with_file_name("ownership.json"));
            let native_queue = queue.clone();
            a.on_visibility_changed = Some(Box::new(move |_| {
                native_queue.push(Command::NativeReconcile);
            }));
            a.spawn_watchdog();
            let q = queue.clone();
            a.on_marquee = Some(Box::new(move |event| {
                q.push(Command::DesktopMarquee(event))
            }));
            let q = queue.clone();
            a.on_desktop_double_click = Some(Box::new(move || q.push(Command::DesktopDoubleClick)));
            let q = queue.clone();
            a.on_peek_interrupted = Some(Box::new(move || {
                q.push(Command::EndPeek("foreground changed"));
            }));
            let q = queue.clone();
            a.on_desktop_refresh = Some(Box::new(move || {
                q.push(Command::DesktopRefresh);
            }));
            let control_hwnd = control.hwnd().0 as isize;
            let post_fg = move || {
                window::post_message(
                    HWND(control_hwnd as *mut core::ffi::c_void),
                    WM_APP_FOREGROUND_CHANGED,
                    0,
                    0,
                );
            };
            a.on_foreground_changed = Some(Box::new({
                let post_fg = post_fg.clone();
                move |_| post_fg()
            }));
            a.on_desktop_front = Some(Box::new(post_fg));
        }

        let motion = Rc::new(Motion::new(&stack)?);
        motion.set_enabled(sysparams::client_area_animation());
        let frames = {
            // HWND is not Send; the clock thread only ever posts to it.
            let control_hwnd = control.hwnd().0 as isize;
            Rc::new(FrameClock::start(move || {
                window::post_message(
                    HWND(control_hwnd as *mut core::ffi::c_void),
                    WM_APP_FRAME,
                    0,
                    0,
                );
            }))
        };
        let ctx = Rc::new(FenceContext {
            stack: stack.clone(),
            motion,
            frames,
            class: WindowClass::register(
                anchor::FENCE_CLASS,
                ClassOptions {
                    double_clicks: true,
                    background: None,
                },
            )?,
            chrome: Rc::new(FenceChrome::new()?),
            theme: RefCell::new(theme),
            anchor: anchor_cell.clone(),
            taskbar_created: desktop::taskbar_created_message(),
            icons: Rc::new(RefCell::new({
                let mut c = IconCache::new(control.hwnd());
                c.set_variant(icon_variant_for(&state.config.settings.icons));
                // Started at sign-in (or before Explorer): the shell's first answers may be
                // placeholders.
                if after_explorer_s.is_none_or(|s| s < 300.0) {
                    c.recheck_after_start();
                }
                c
            })),
            bitmaps: Rc::new(RefCell::new(BitmapCache::new())),
            queue: queue.clone(),
            shadow_class: ShadowWindow::register_class()?,
            shadow_style: std::cell::Cell::new(shadow_style_for(&theme)),
            behavior: Rc::new(Behavior {
                floating: std::cell::Cell::new(false),
                hover_peek: std::cell::Cell::new(state.config.settings.roll_up.hover_peek),
                snapping: std::cell::Cell::new(state.config.settings.snapping.enabled),
                snap_gap_dip: std::cell::Cell::new(settings::snap_gap_dip(
                    &state.config.settings.snapping,
                )),
                size_to_cells: std::cell::Cell::new(state.config.settings.snapping.size_to_cells),
                guide_lines: std::cell::Cell::new(state.config.settings.snapping.guide_lines),
                click_to_expand: std::cell::Cell::new(
                    state.config.settings.roll_up.click_to_expand,
                ),
                title_on_hover: std::cell::Cell::new(state.config.settings.roll_up.title_on_hover),
                title_align: std::cell::Cell::new(state.config.settings.title_align),
                tab_bar: std::cell::Cell::new(state.config.settings.tab_bar),
                label_color: std::cell::Cell::new(state.config.settings.label_color),
                hide_inactive_scrollbar: std::cell::Cell::new(
                    state.config.settings.roll_up.hide_inactive_scrollbar,
                ),
                switch_tab_on_hover: std::cell::Cell::new(
                    state.config.settings.roll_up.switch_tab_on_hover,
                ),
                hide_count_and_chevron: std::cell::Cell::new(
                    state.config.settings.roll_up.hide_count_and_chevron,
                ),
                wheel_lines: std::cell::Cell::new(sysparams::wheel_scroll_lines()),
                drop_preview: std::cell::RefCell::new(
                    crate::drop_preview::DropPreview::create()
                        .map_err(|e| tracing::warn!(error = %e, "drop preview unavailable"))
                        .ok(),
                ),
                drag_guides: std::cell::RefCell::new(
                    crate::drag_guides::DragGuides::create()
                        .map_err(|e| tracing::warn!(error = %e, "drag guides unavailable"))
                        .ok(),
                ),
                selection: std::cell::RefCell::new(Vec::new()),
                pushed: std::cell::RefCell::new(Vec::new()),
                size_move: std::cell::RefCell::new(None),
            }),
        });

        // Tray (the glyph uses the same accent token as the selection).
        let tray_px =
            (16.0 * pecofence_render::offscreen::dpi_scale(monitors::system_dpi())).round() as i32;
        let tray = tray::icon_from_bgra(
            tray_px,
            tray_px,
            &tray_icon_image(tray_px, theme.accent_rgb8(), theme_mode == ThemeMode::Dark),
        )
        .map(|icon| TrayIcon::new(control.hwnd(), TRAY_ID, WM_APP_TRAY, icon, "ClearDesk"))
        .map_err(|e| tracing::warn!(error = %e, "tray icon image failed"))
        .ok();
        if let Some(t) = &tray
            && let Err(e) = t.show()
        {
            // At logon the taskbar may not exist yet; TaskbarCreated or the retry adds it.
            tracing::warn!(error = %e, "tray icon not added yet; retrying");
            window::set_timer(control.hwnd(), TIMER_TRAY_RETRY, TRAY_RETRY_MS);
        }

        // Watchers.
        let fs_pending: Arc<Mutex<Vec<FsEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let watchers =
            sync::start_desktop_watchers(sync::desktop_folders(), control.hwnd(), &fs_pending);

        let shell_watch = ShellChangeWatch::register_desktop(control.hwnd(), WM_APP_SHELL_CHANGED)
            .map_err(|e| tracing::warn!(error = %e, "shell change notifications unavailable"))
            .ok();

        let settings_class = SettingsHost::register_class()?;
        let peek_class = PeekOverlay::register_class()?;

        // CLI named pipe: requests land in `ipc_pending`, the control window is poked.
        let ipc_pending: PendingQueue = Arc::new(Mutex::new(VecDeque::new()));
        let ipc = match pecofence_platform::pipe::ipc_pipe_name(args.instance.as_deref()) {
            Ok(name) => IpcServer::start(&name, control.hwnd(), ipc_pending.clone()),
            Err(error) => {
                tracing::warn!(target: "pecofence::ipc", %error, "user SID unavailable; CLI disabled");
                None
            }
        };
        // Settings integration tests share Explorer with the installed application.
        // A named debug instance may explicitly leave the real desktop untouched.
        let skip_ownership = cfg!(debug_assertions)
            && args.instance.is_some()
            && pecofence_core::brand::var_os("CLEARDESK_SKIP_NATIVE_OWNERSHIP").is_some();
        let ownership = (!skip_ownership).then(|| {
            ownership_service::OwnershipService::start(
                state.config_path_on_disk().with_file_name("ownership.json"),
                control.hwnd(),
                native_display_change.clone(),
            )
        });
        // Installed by sync_fence_windows once a native fence exists. Old layouts stay unhooked.
        let native_hook = None;
        let mut app = App {
            clipboard_panel: None,
            resources: resources::Resources::default(),
            launcher: Default::default(),
            widgets: widgets::WidgetsRuntime::default(),
            native_hook,
            native_spacing: [104, 109],
            ownership,
            native_display_change,
            native_display_wait,
            state,
            ctx,
            fences: HashMap::new(),
            anchor: anchor_cell,
            control,
            queue,
            tray,
            watchers,
            _shell_watch: shell_watch,
            portal_watchers: HashMap::new(),
            watcher_retry: HashMap::new(),
            fs_pending,
            fileops_done: Arc::new(Mutex::new(Vec::new())),
            fileops_running: 0,
            fileop_serial: 0,
            ipc_pending,
            _ipc: ipc,
            ipc_warnings: Vec::new(),
            ipc_subscribers: Vec::new(),
            ipc_event_state: None,
            instance: args.instance.clone(),
            settings: None,
            transparency_preview: Default::default(),
            settings_focus_fence: None,
            settings_request: 0,
            welcome: None,
            settings_ring: None,
            settings_class,
            theme_mode,
            accent,
            pending_routes: Vec::new(),
            shell_drop_claim: None,
            frame_prev: None,
            frame_run: FrameRun::default(),
            no_hide_icons: args.no_hide_icons,
            store_startup: Arc::default(),
            theme_override: if args.light {
                Some(ThemeMode::Light)
            } else if args.dark {
                Some(ThemeMode::Dark)
            } else {
                None
            },
            peek_class,
            peek: None,
            peek_hits: Vec::new(),
            peek_hit: 0,
            peek_tabs: HashMap::new(),
            dying: Vec::new(),
            device_retry_pending: false,
            device_retry_ms: DEVICE_RETRY_FIRST_MS,
            gpu_baseline: None,
            gpu_rebuilt: None,
            #[cfg(debug_assertions)]
            test: None,
            marquee_base: None,
            marquee_band: None,
            marquee_draws_band: false,
            peek_hotkey: None,
            peek_hotkey_wanted: None,
            peek_hotkey_paused: false,
            desktop_unavailable: false,
            save_failure_shown: false,
            idle_rules_checked: None,
            memory_logged: None,
            cut_items: HashSet::new(),
            cut_clip_seq: 0,
            cut_paste: None,
        };
        app.sync_peek_hotkey();
        app.restore_media_shortcuts();
        app.sync_launcher();
        if let Some(moved) = &app.state.unreadable_moved_to
            && let Some(t) = &app.tray
        {
            t.show_info(
                "ClearDesk",
                &pecofence_core::i18n::format(
                    "无法读取配置文件（可能是较新版本的 ClearDesk 写入的），原文件已改名为 {0}。",
                    &[moved
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()],
                ),
                true,
            );
        }
        // Desktop folder moved since last run? Re-point the item records before syncing, or
        // every item would be orphaned and re-routed by the rules.
        if let Some(desk) = shell::user_desktop() {
            let n = app.state.migrate_desktop_path(&desk);
            if n > 0 {
                tracing::info!(count = n, to = %desk.display(), "desktop folder moved; records migrated");
                if let Some(t) = &app.tray {
                    t.show_info(
                        "ClearDesk",
                        &pecofence_core::i18n::format(
                            "检测到桌面文件夹已移动，已迁移 {0} 个项目的记录。",
                            &[n.to_string()],
                        ),
                        false,
                    );
                }
            }
        }
        // Installed before the first fence draws, and armed once: an idle startup with no
        // later draw must still release its scratch memory and hand its pages back.
        let control = app.control.hwnd();
        pecofence_render::stack::set_draw_hook(move || {
            window::set_timer(control, TIMER_GPU_TRIM, GPU_TRIM_IDLE_MS);
        });
        pecofence_render::stack::set_periodic_draw_hook(move || {
            window::set_timer(control, TIMER_GPU_TRIM, GPU_TRIM_IDLE_MS);
        });
        window::set_timer(control, TIMER_GPU_TRIM, GPU_TRIM_IDLE_MS);
        // Initial desktop sync + windows.
        app.sync_desktop_if_available("startup");
        app.state.refresh_all_portals();

        if let Err(error) = app.configure_desktop_dock(
            app.state.config.settings.desktop_dock_mode,
            &app.state.config.settings.dock.clone(),
        ) {
            tracing::warn!(%error, "desktop dock initialization failed; restoring fences");
            app.state.config.settings.desktop_dock_mode = false;
            app.state.mark_dirty();
        }
        app.sync_fence_windows();
        if app.state.first_run {
            app.fit_first_run_column();
        }
        // Fences never stay on top of each other: pull apart any overlap the layout brings.
        app.settle_unplaced(true);
        if let Some(folder) = args.portal.as_deref() {
            let (cx, cy) = app
                .state
                .work_areas
                .first()
                .map(|w| ((w.left + w.right) / 2, (w.top + w.bottom) / 2))
                .unwrap_or((400, 300));
            app.create_portal(PathBuf::from(folder), cx, cy, None);
        }
        if let Some(a) = app.anchor.borrow_mut().as_mut() {
            a.reanchor("startup");
        }
        for f in app.fences.values() {
            f.show(false);
        }
        app.init_widgets();
        if let Some(a) = app.anchor.borrow_mut().as_mut() {
            a.reanchor("after show");
            a.spawn_watchdog();
            tracing::debug!(
                "z-order after show:
{}",
                a.zorder_report(false)
            );
            // Only recover the shell toggle when a previous ClearDesk session left a marker.
            if a.stale_marker_present() {
                a.request_restore_desktop_icons();
            }
        }
        if app.no_hide_icons {
            tracing::info!("--no-hide-icons is obsolete; native icons stay visible");
        }

        if let Err(error) = pecofence_platform::autostart::reconcile_product(
            app.state.config.settings.autostart,
            cfg!(debug_assertions),
        ) {
            tracing::warn!(%error, "autostart reconciliation failed");
        }
        app.query_store_startup();
        // Save the reconciled membership and geometry before startup is complete.
        if app.state.is_dirty() && !app.state.save_if_dirty() {
            app.schedule_save();
        }
        app.request_ownership();
        window::set_coalescable_timer(app.control.hwnd(), TIMER_OWNERSHIP, 15_000, 3_000);
        window::set_coalescable_timer(app.control.hwnd(), TIMER_HOUSEKEEPING, 60_000, 5_000);
        window::set_timer(app.control.hwnd(), TIMER_GPU_TRIM, 2_000);
        if app.state.config.settings.desktop_dock_mode
            && app.state.config.settings.dock.double_click_switch
        {
            window::set_timer(app.control.hwnd(), TIMER_WARM_PARKED_FENCES, 600);
        }

        // Last of the startup balloons, so it is the one left showing.
        #[cfg(debug_assertions)]
        let test_script_set = args.test_script.is_some();
        #[cfg(not(debug_assertions))]
        let test_script_set = false;
        if app.state.first_run && args.exit_after_ms.is_none() && !test_script_set {
            app.offer_welcome();
        }
        if args.open_settings {
            app.queue.push(Command::OpenSettings);
        }
        #[cfg(debug_assertions)]
        if let Some(path) = args.test_script.as_deref() {
            app.test = testscript::TestScript::load(path);
            if app.test.is_some() {
                tracing::info!(target: "pecofence::test", path, "test script loaded");
                window::set_timer(app.control.hwnd(), TIMER_TEST, 50);
            }
        }
        if args.dump_stats {
            match pecofence_platform::memstats::MemoryStats::current() {
                Ok(m) => tracing::info!(memory = %m.summary(), "startup memory"),
                Err(e) => tracing::warn!(error = %e, "memstats failed"),
            }
        }
        *cell.borrow_mut() = Some(app);
        Ok(cell)
    }

    fn schedule_save(&self) {
        self.request_ownership();
        window::set_timer(self.control.hwnd(), TIMER_SAVE, 800);
    }

    /// After a save: one that failed leaves the state dirty. The first time in a run the tray
    /// says so, since the changes are lost at exit and only the log had the reason.
    fn notice_save_failure(&mut self) {
        if !self.state.is_dirty() || self.save_failure_shown {
            return;
        }
        self.settings_error("无法保存配置，退出后更改会丢失。请检查配置目录是否可写。");
        let Some(t) = &self.tray else { return };
        self.save_failure_shown = true;
        let path = self.state.config_path_on_disk();
        t.show_info(
            "ClearDesk",
            &pecofence_core::i18n::format(
                "无法保存配置，退出后更改会丢失。请检查这个文件夹能否写入：{0}",
                &[path.parent().unwrap_or(&path).display().to_string()],
            ),
            true,
        );
    }

    fn housekeeping(&mut self) {
        self.release_idle_resources();
        self.check_cut_clipboard();
        if self.state.is_dirty() {
            self.state.queue_save_if_dirty();
        }
        self.notice_save_failure();
        // Icons no window needs any more, if a change left some behind without a redraw; the
        // GPU trim then frees the released uploads.
        if self.prune_icons() {
            window::set_timer(self.control.hwnd(), TIMER_GPU_TRIM, GPU_TRIM_IDLE_MS);
        }
        self.revive_watchers();
        if self.desktop_unavailable && shell::desktop_available() {
            let report = self.sync_desktop_if_available("housekeeping");
            if report.changed() {
                self.refresh_all();
                self.schedule_save();
                self.push_workspace_summary();
            }
        }
        // Rules with an idle-days condition depend on the clock, not on desktop events: while
        // automatic filing is on, re-run the rules on the first tick and then hourly.
        let idle_rules_due = {
            let rules = &self.state.config.rules;
            rules.keep_updated
                && rules.has_idle_rules()
                && !self.desktop_unavailable
                && self
                    .idle_rules_checked
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(3600))
        };
        if idle_rules_due {
            self.idle_rules_checked = Some(Instant::now());
            let entries = shell::enumerate_desktop();
            let moved = self.state.apply_idle_rules(&entries);
            if moved > 0 {
                tracing::info!(moved, "idle-days rules re-applied");
                self.refresh_all();
                self.schedule_save();
            }
        }
        // A DPI that settled late re-lays the window out; its rectangle stays (it still shows
        // whole icons: the columns share the rest, the rows leave it empty).
        for window in self.fences.values() {
            window.check_dpi();
        }
        self.trim_if_idle();
        self.log_memory();
    }

    /// One line with the process's memory: on the first housekeeping tick, then hourly, and
    /// whenever the total grew by `MEMORY_LOG_GROWTH` since the last line, so a log sent with
    /// a high Task Manager number shows when it grew and in which kind of memory.
    fn log_memory(&mut self) {
        let Ok(m) = pecofence_platform::memstats::MemoryStats::current() else {
            return;
        };
        let gpu = self.ctx.stack.gpu_memory();
        let (gpu_local, gpu_shared) = gpu.unwrap_or_default();
        let total = m.private_commit as u64 + gpu_local + gpu_shared;
        let due = match self.memory_logged {
            None => true,
            Some((at, logged)) => {
                at.elapsed() >= Duration::from_secs(3600)
                    || total >= logged.saturating_add(MEMORY_LOG_GROWTH)
            }
        };
        if !due {
            return;
        }
        self.memory_logged = Some((Instant::now(), total));
        let mb = |b: u64| (b as f64 / (1u64 << 20) as f64 * 10.0).round() / 10.0;
        // The GPU fields are left out when the query failed: no zero that looks measured.
        tracing::info!(
            private_ws_mb = mb(m.private_working_set as u64),
            commit_mb = mb(m.private_commit as u64),
            gpu_local_mb = gpu.map(|(local, _)| mb(local)),
            gpu_shared_mb = gpu.map(|(_, shared)| mb(shared)),
            "memory"
        );
    }

    /// Drains and executes queued commands. Loops because handlers may enqueue more.
    pub fn process_commands(&mut self) {
        self.check_cut_clipboard();
        self.drain_fileops();
        self.drain_ipc();
        for _ in 0..8 {
            let cmds = self.queue.drain();
            if cmds.is_empty() {
                break;
            }
            for cmd in cmds {
                // A command that blocks the UI thread for more than a compositor frame delays
                // the first frame of any animation it started (time-based tweens then appear
                // to jump ahead): name it.
                let name = command_name(&cmd);
                let started = Instant::now();
                let in_menus = tray::time_in_menus();
                self.handle(cmd);
                // A menu it opened waited for the user, which is no delay of ours.
                let spent = started
                    .elapsed()
                    .saturating_sub(tray::time_in_menus() - in_menus);
                if spent > Duration::from_millis(8) {
                    tracing::info!(
                        ms = spent.as_secs_f32() * 1000.0,
                        command = name,
                        "slow command"
                    );
                }
            }
        }
        // After the batch, however it ended: heights it changed push the fences below now.
        self.reflow_pushed();
    }

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::NativeMouse(event) => self.on_native_mouse(event),
            Command::NativeReconcile => self.poll_ownership(),
            Command::DesktopDoubleClick => self.desktop_double_click(),
            Command::DockOpened { path, item, result } => self.dock_opened(path, item, result),
            Command::DesktopRefresh => {
                // Do not reuse the unchanged snapshot/cache: F5 can move every icon while
                // retaining the same ListView HWND, count and membership.
                if let Some(service) = &self.ownership { service.desktop_refreshed(); }
                if let Some(anchor) = self.anchor.borrow_mut().as_mut() {
                    anchor.reanchor("desktop view refreshed");
                }
            },
            Command::NativeScroll => self.request_ownership(),
            Command::FenceBoundsChanged { fence, rect } => {
                let (rolled, expanded) = self
                    .fences
                    .get(&fence)
                    .map(|w| (w.is_rolled(), w.expanded_height_px()))
                    .unwrap_or((false, rect.bottom - rect.top));
                self.record_bounds(fence, rect, rolled, expanded);
                self.schedule_save();
                self.apply_auto_height(fence);
                self.refresh_native_frames();
                self.sync_widget_visibility();
            }
            Command::FenceDropped(fence) => {
                self.move_out_of_overlap(fence);
                self.refresh_native_frames();
                self.sync_widget_visibility();
            }
            Command::ToggleRollUp(fence) => {
                self.toggle_roll(fence);
                self.refresh_native_frames();
                self.sync_widget_visibility();
            }
            Command::SetFolderExpanded { fence, expanded } => {
                if let Some(w) = self.fences.get(&fence)
                    && let Err(error) = w.set_folder_expanded(expanded)
                {
                    tracing::warn!(%error, "large folder expansion failed");
                    self.settings_toast("无法展开或收起大文件夹，请查看日志。");
                }
            }
            Command::CommitExpanded(fence) => {
                if let Some(w) = self.fences.get(&fence) {
                    w.commit_expanded();
                }
                if let Some(f) = self.state.fence_mut(fence) {
                    f.rolled_up = false;
                }
                self.state.mark_dirty();
                self.schedule_save();
                // A committed peek keeps whatever height the peek had; apply the auto-height
                // rule like every other path that expands a fence.
                self.apply_auto_height(fence);
                self.refresh_native_frames();
                self.sync_widget_visibility();
            }
            Command::LaunchItem { item, from } => self.launch(item, from),
            Command::MoveItems { items, to } => self.move_items(&items, to),
            Command::ReorderItems {
                fence,
                items,
                index,
            } => {
                if self.state.reorder_items(fence, &items, index) {
                    self.refresh_fence(fence);
                    self.schedule_save();
                }
            }
            Command::DropIntoFolder {
                paths,
                folder,
                fence,
                mode,
            } => self.transfer_files_into_folder(paths, folder, fence, mode),
            Command::DragOutFinished => {
                // The shell performs the file operation itself, often asynchronously: what is
                // not on the desktop yet arrives through the folder watcher a moment later.
                let report = self.sync_desktop_if_available("drag out");
                self.route_pending_creation();
                self.refresh_portals();
                if report.changed() {
                    tracing::info!(?report, "desktop resynced right after the drag-out");
                    self.refresh_all();
                    self.schedule_save();
                }
            }
            Command::PortalEnter { fence, path } => self.portal_enter(fence, &path),
            Command::PortalUp(fence) => self.portal_up(fence),
            Command::SwitchTab { host, tab } => self.switch_tab(host, tab),
            Command::SetColumnWidths { fence, widths } => {
                self.state.set_column_widths(fence, widths);
                self.schedule_save();
            }
            Command::MergeHint { target, at } => {
                for w in self.fences.values() {
                    w.set_merge_hint(!target.0.is_null() && w.hwnd() == target, at);
                }
            }
            Command::MergeFence { fence, into, at } => {
                // The slot the gap sat at (read before the hints — and the gap — are cleared).
                let host = self.fence_of_hwnd(into);
                let index = host
                    .and_then(|h| self.fences.get(&h))
                    .map(|w| w.merge_slot_at(at));
                for w in self.fences.values() {
                    w.set_merge_hint(false, (0, 0));
                }
                // The dragged window's tabs in their order (attach_tab adds them in storage
                // order, which may interleave them with the target's tabs).
                let moved = self.state.tabs_of(fence);
                if let Some(host) = host
                    && host != fence
                    && self.state.attach_tab(fence, host)
                {
                    if let Some(index) = index {
                        // Land where the gap was, so the neighbours do not move again, and
                        // keep the dragged window's tabs together in their order. First to
                        // the end in order (a host without a hand-made order lists them in
                        // creation order, possibly ahead of the gap), then into the gap.
                        for tab in &moved {
                            self.state.reorder_tab(host, *tab, usize::MAX);
                        }
                        for (k, tab) in moved.iter().enumerate() {
                            self.state.reorder_tab(host, *tab, index.saturating_add(k));
                        }
                    }
                    self.resync_windows();
                    self.apply_fence_view(host);
                    if let Some(w) = self.fences.get(&host) {
                        self.queue.push(Command::RaiseFence(w.hwnd()));
                    }
                    self.schedule_save();
                }
            }
            Command::DetachTab {
                tab,
                x,
                y,
                from_drag,
            } => self.detach_tab(tab, x, y, from_drag),
            Command::CancelDetach { change } => self.cancel_tab_detach(*change),
            Command::ReorderTab { host, tab, to } => self.reorder_tab(host, tab, to),
            Command::MoveItemsToDesktop { items, at } => self.return_items_to_desktop(&items, at),
            Command::ExternalDrop { paths, to, mode } if self.state.portal_path(to).is_some() => {
                self.transfer_files_into_portal(paths, to, mode);
            }
            Command::ExternalDrop {
                paths,
                to,
                mode: TransferMode::Link,
            } => {
                // Create shortcut: the .lnk lands on the desktop and goes straight into `to`
                // (a PendingRoute bypasses the rules), the originals stay where they are.
                if let Some(desktop) = shell::user_desktop() {
                    let made = self.create_shortcuts_in(&paths, &desktop);
                    for path in made {
                        self.pending_routes.push(PendingRoute {
                            fence: to,
                            path,
                            since: Instant::now(),
                            rename: false,
                        });
                    }
                    let report = self.sync_desktop_if_available("shortcut drop");
                    self.route_pending_creation();
                    if report.changed() {
                        self.refresh_all();
                        self.schedule_save();
                    }
                }
            }
            Command::ExternalDrop { paths, to, mode } => {
                let copy = mode == TransferMode::Copy;
                let desktop_dirs: Vec<PathBuf> = [shell::user_desktop(), shell::public_desktop()]
                    .into_iter()
                    .flatten()
                    .collect();
                let mut ids = Vec::new();
                let mut foreign = Vec::new();
                for p in paths {
                    if let Some(id) = self.state.item_by_path(&p) {
                        ids.push(id);
                    } else if p
                        .parent()
                        .is_some_and(|parent| desktop_dirs.iter().any(|d| d == parent))
                    {
                        // On the desktop but not yet synced: sync then retry.
                        let entries = shell::enumerate_desktop();
                        self.state.sync_desktop(&entries);
                        if let Some(id) = self.state.item_by_path(&p) {
                            ids.push(id);
                        }
                    } else {
                        foreign.push(p);
                    }
                }
                if !foreign.is_empty() {
                    // Like Fences: dropping a file from elsewhere onto a fence moves it to the
                    // desktop and puts it in that fence (a PendingRoute bypasses the rules).
                    if let Some(desktop) = shell::user_desktop() {
                        // A desktop file of the same name is not the one being dropped: a
                        // route would move it into `to` as soon as any watcher batch arrives,
                        // before the conflict dialog is even answered.
                        let routed: Vec<PathBuf> = foreign
                            .iter()
                            .filter_map(|p| p.file_name().map(|n| desktop.join(n)))
                            .filter(|p| self.state.live_item_by_path(p).is_none())
                            .collect();
                        for path in &routed {
                            self.pending_routes.push(PendingRoute {
                                fence: to,
                                path: path.clone(),
                                since: Instant::now(),
                                rename: false,
                            });
                        }
                        let owner = self.window_for(to).map(|w| w.hwnd());
                        self.start_fileop(FileOp {
                            paths: foreign,
                            dest: desktop,
                            copy,
                            rename_on_collision: false,
                            owner,
                            then: FileOpThen::ToDesktop {
                                routed,
                                copy,
                                what: "dropped files placed on the desktop",
                            },
                        });
                    }
                }
                if !ids.is_empty() {
                    self.move_items(&ids, to);
                }
            }
            Command::ExternalUrlDrop {
                url,
                name,
                to,
                folder,
            } => self.create_url_shortcut(url, name, to, folder),
            Command::ShellDrop {
                to,
                landed,
                on_desktop,
            } => self.shell_drop_landed(to, landed, on_desktop),
            Command::FenceMenu { fence, x, y } => self.show_fence_menu(fence, x, y),
            Command::HeaderMenu { fence, x, y } => self.show_header_menu(fence, x, y),
            Command::ItemMenu { fence, items, x, y } => self.show_item_menu(fence, items, x, y),
            Command::ClipboardVerb { fence, items, cut } => self.clipboard_verb(fence, &items, cut),
            Command::Paste { fence } => self.paste_into(fence),
            Command::NewFolder { fence } => self.create_desktop_item(fence, true),
            Command::StepIconSize { fence, larger } => self.step_icon_size(fence, larger),
            Command::ItemProperties { fence, items } => self.show_properties(fence, &items),
            Command::RefreshFence(fence) => self.manual_refresh(fence),
            Command::RenameFence { fence, title } => {
                self.end_item_rename_visuals();
                let title = title.trim();
                if !title.is_empty() {
                    self.state.rename_fence(fence, title);
                    self.refresh_fence(fence);
                    self.schedule_save();
                    self.push_settings_state();
                }
                if let Some(w) = self.window_for(fence) {
                    w.redraw();
                }
            }
            Command::DeleteFence(fence) => self.delete_fence(fence),
            Command::NewFence { x, y } => self.new_fence_near(x, y),
            Command::NewAndroidFolder { x, y } => self.new_android_folder_near(x, y),
            Command::NewFenceRect(rect) => self.offer_new_fence(rect),
            Command::DesktopMarquee(event) => self.on_desktop_marquee(event),
            Command::ClearFenceSelection => self.set_fence_selection(Vec::new()),
            Command::RaiseFence(hwnd) => {
                if let Some(a) = self.anchor.borrow_mut().as_mut() {
                    a.raise_fence(hwnd);
                }
            }
            Command::SortColumn { fence, sort } => {
                // Explorer: clicking the active column flips the direction.
                if let Some(f) = self.state.fence(fence) {
                    let reverse = f.view.sort == sort && !f.view.reverse;
                    self.state.set_sort(fence, sort);
                    self.state.set_reverse(fence, reverse);
                    self.refresh_fence(fence);
                    self.schedule_save();
                }
            }
            Command::RenameItem { fence, item } => self.begin_item_rename(fence, item),
            Command::RenameItemCommit { item, name } => {
                self.end_item_rename_visuals();
                self.rename_item_file(item, &name);
            }
            Command::RenameItemInvalid => self.invalid_name_toast(),
            Command::EndItemRename { commit } => crate::rename::end_active(commit),
            Command::DeleteItems {
                fence,
                items,
                permanent,
            } => self.delete_items(fence, &items, permanent),
            Command::DeviceLost => self.recover_device(),
            Command::ToggleAllFences => self.toggle_all_fences(),
            Command::TogglePeek => self.toggle_peek(),
            Command::EndPeek(reason) => self.end_peek(reason),
            Command::PeekSearchType(text) => self.peek_search_type(&text),
            Command::LauncherScope(kind) => {
                if let Some(search) = self.launcher.session.as_mut() { search.update(Some(kind)); }
            }
            Command::LauncherLocation => self.launch_result(true),
            Command::PeekSearchChanged => self.update_peek_search(),
            Command::PeekSearchStep(step) => self.step_peek_search(step),
            Command::PeekSearchOpen => self.open_peek_hit(),
            Command::ApplyRulesNow => {
                let entries = shell::enumerate_desktop();
                let moved = self.state.apply_rules_all(&entries);
                self.refresh_all();
                self.schedule_save();
                if let Some(t) = &self.tray {
                    t.show_info(
                        "ClearDesk",
                        &pecofence_core::i18n::format(
                            "已按规则整理 {0} 个项目。",
                            &[moved.to_string()],
                        ),
                        false,
                    );
                }
            }
            Command::OpenSettings => self.open_settings(),
            Command::OpenClipboardSettings => self.open_clipboard_settings(),
            Command::ClipboardArchiveFinished => self.finish_clipboard_archive(),
            Command::OpenOptionsForFence(fence) => self.open_fence_options(fence),
            Command::RedrawAll => {
                // Also the rename edit's cancel path: the edited label may unfold again.
                self.end_item_rename_visuals();
                for w in self.fences.values() {
                    w.redraw();
                }
            }
            Command::Quit => {
                // Restore parked desktop icons FIRST before tearing down optional subsystems
                // (ClipboardX GPUI, capture, widgets) so exit can never leave desktop icons missing.
                window::kill_timer(self.control.hwnd(), TIMER_OWNERSHIP);
                self.stop_native_ownership();
                self.shutdown_widgets();
                self.stop_optional_resources();
                self.state.save_if_dirty();
                if let Some(a) = self.anchor.borrow_mut().as_mut() {
                    a.restore_desktop_icons();
                }
                window::post_quit(0);
            }
            Command::SettingsActivated => self.query_store_startup(),
            Command::WindowGone(hwnd) => {
                if self.settings.as_ref().is_some_and(|h| h.hwnd() == hwnd) {
                    hotkey::record_to(None);
                    self.settings = None;
                    pecofence_platform::memstats::compact_heap();
                    self.cancel_transparency_preview();
                    self.set_settings_ring(None);
                    self.resume_peek_hotkey();
                    self.record_media_shortcuts(false);
                }
            }
            Command::FadeOutDone(hwnd) => {
                // Dropping the window destroys it (RevokeDragDrop + DestroyWindow).
                self.dying.retain(|w| w.hwnd() != hwnd);
            }
            Command::SettingsMessage(json) => self.on_settings_message(&json),
            Command::Notice(event) => self.on_notice(event),
            Command::WidgetBoundsChanged { widget, rect } => {
                self.on_widget_bounds_changed(widget, rect);
            }
            Command::WidgetMenu { widget, x, y } => self.show_widget_menu(widget, x, y),
            Command::WidgetSettings => self.open_widget_settings(),
            Command::WidgetRefreshNow => self.widget_refresh_now(),
            Command::WidgetRaise(hwnd) => {
                if let Some(a) = self.anchor.borrow_mut().as_mut() {
                    a.raise_widget(hwnd);
                }
            }
            Command::WidgetAddNear { kind, x, y } => {
                self.create_widget_near(kind, x, y);
            }
        }
    }

    /// The session did not end after all: hide the real desktop icons again if the setting
    /// wants them hidden (WM_QUERYENDSESSION restored them, as for a real logoff).
    fn shutdown_cancelled(&mut self) {
        tracing::info!("shutdown cancelled");
        if self.ownership.is_none() {
            self.ownership = Some(ownership_service::OwnershipService::start(
                self.state
                    .config_path_on_disk()
                    .with_file_name("ownership.json"),
                self.control.hwnd(),
                self.native_display_change.clone(),
            ));
            self.sync_native_hook();
            self.renew_shell_watch();
            self.revive_watchers();
        }
        self.request_ownership();
    }

    /// Explorer (re)started: the new Explorer knows nothing of the old shell change
    /// registration. Its id is not deregistered: the new Explorer may have handed the same
    /// number to another program, or to one of its own views. Should the old registration
    /// still be alive, the duplicate notices merge in the same 60 ms batch.
    fn renew_shell_watch(&mut self) {
        if let Some(service) = &self.ownership {
            service.desktop_refreshed();
        }
        self.request_ownership();
        std::mem::forget(self._shell_watch.take());
        self._shell_watch =
            ShellChangeWatch::register_desktop(self.control.hwnd(), WM_APP_SHELL_CHANGED)
                .map_err(|e| tracing::warn!(error = %e, "shell change notifications unavailable"))
                .ok();
    }

    /// (Re)adds the notification icon; false while the taskbar does not take it.
    fn show_tray(&self) -> bool {
        let Some(t) = &self.tray else {
            return true;
        };
        match t.show() {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(error = %e, "tray icon not added");
                false
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.close_launcher();
        self.release_launcher();
        window::kill_timer(self.control.hwnd(), TIMER_OWNERSHIP);
        self.stop_native_ownership();
        self.shutdown_widgets();
        self.stop_optional_resources();
        self.end_peek_now();
        self.state.save_if_dirty();
        self.fences.clear();
        self.dying.clear();
        if let Some(a) = self.anchor.borrow_mut().as_mut() {
            a.restore_desktop_icons();
        }
        self.tray = None;
    }
}
