//! Desktop z-order anchoring and "Show desktop" survival (plan §5.1, §5.2).

use crate::commands::WM_APP_SET_VISIBLE;
use pecofence_platform::desktop::{self, Generation, IconHost};
use pecofence_platform::window::{
    self, ClassOptions, MessageHandler, Window, WindowBuilder, WindowClass, style,
};
use pecofence_platform::winevent::{self, WinEventHook};
use pecofence_platform::{HWND, POINT, RECT, Result, msg, rawinput, shell_icons};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

// ClearDesk modification: independent window classes and recovery identity.
pub const FENCE_CLASS: &str = "ClearDesk.Fence";
pub const SENTINEL_CLASS: &str = "ClearDesk.Sentinel";

static RECOVERY_ICONS_HIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Best-effort in-process crash/panic recovery: restores Explorer's desktop icons and list redraw
/// without keeping a separate `cleardesk-watchdog.exe` child process resident.
pub fn emergency_restore_icons() {
    if let Some(list) = pecofence_platform::listview_redraw::desktop_list_view() {
        let _ = pecofence_platform::listview_redraw::restore(list);
        pecofence_platform::desktop_view::show_list_icons(list);
    }
    let had_flag = RECOVERY_ICONS_HIDDEN.swap(false, std::sync::atomic::Ordering::AcqRel);
    if had_flag
        && let Some(host) = desktop::resolve_icon_host(desktop::detect_generation())
    {
        let _ = shell_icons::set_desktop_icons_hidden(false, host.def_view, host.host);
    }
}

const TIMER_ANCHOR_CHECK: usize = 10;
const TIMER_RETRY: usize = 11;

const RETRY_DELAYS_MS: [u32; 6] = [50, 150, 350, 750, 1500, 1200];
/// Retries of a failed "hide desktop icons" request (logon: Explorer's desktop not ready yet),
/// one per TIMER_ANCHOR_CHECK tick (~30 s at the 2 s cadence) before giving up.
const HIDE_ICONS_MAX_ATTEMPTS: u32 = 15;

thread_local! {
    static ANCHORING: Cell<bool> = const { Cell::new(false) };
}

/// Shows / hides a fence through its own window (`WM_APP_SET_VISIBLE`): the fence fades and
/// shows / hides its shadow itself. A window that does not answer (not ours, or gone) gets the
/// plain `ShowWindow` for itself and its shadow.
fn set_fence_visible(fence: HWND, shadow: Option<HWND>, show: bool) {
    if window::send_message(fence, WM_APP_SET_VISIBLE, show as usize, 0) == 1 {
        return;
    }
    for h in std::iter::once(fence).chain(shadow) {
        if show {
            desktop::show_no_activate(h);
        } else {
            desktop::hide_window(h);
        }
    }
}

/// Our own click-through drag feedback (the drop outline sits directly below the dragged fence,
/// the desktop marquee band directly above the icon host, both inside the block): not a
/// foreign window that broke the anchoring.
fn is_drag_overlay(hwnd: HWND) -> bool {
    let cls = desktop::class_name(hwnd);
    (cls == crate::drop_preview::DROP_PREVIEW_CLASS
        || cls == crate::drag_guides::DRAG_GUIDE_CLASS
        || cls.starts_with(crate::marquee_band::MARQUEE_BAND_CLASS))
        && desktop::window_pid(hwnd) == std::process::id()
}

/// True while this module is repositioning windows; fence handlers let z-order changes through
/// only in that case.
pub fn is_anchoring() -> bool {
    ANCHORING.with(|a| a.get())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZMode {
    /// Insert every fence directly above the icon host (default).
    InsertAboveHost,
    /// Push every fence to HWND_BOTTOM.
    HwndBottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowDesktopBehavior {
    /// Keep fences visible on top of the raised desktop (Stardock default).
    KeepVisible,
    /// Let Win+D hide fences together with everything else.
    HideWithDesktop,
}

pub type AnchorCell = Rc<RefCell<Option<DesktopAnchor>>>;

/// Double-click-on-empty-desktop quick hide (plan §5.4).
#[derive(Default)]
struct QuickHide {
    fences_hidden: bool,
    sink_registered: bool,
    /// First click candidate: when and where.
    pending_click: Option<(u32, POINT)>,
    toggle_on_release: bool,
    /// Left button went down on the bare desktop here (marquee candidate).
    marquee_origin: Option<POINT>,
    /// The pointer left the drag threshold since that press: the marquee is being drawn.
    marquee_live: bool,
    /// Cursor position last reported with `MarqueeEvent::Moved`.
    marquee_last: Option<POINT>,
}

/// Smallest marquee (device pixels, either axis) that counts as "draw a fence here".
pub const MARQUEE_MIN_PX: i32 = 48;

/// A drag on the bare desktop as it happens (Explorer's own marquee selects nothing while the
/// icons are hidden): the fences it touches are selected, and one that touches no fence offers
/// a new fence there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MarqueeEvent {
    /// The left button went down on the empty desktop (or the desktop was just activated);
    /// `additive` = Ctrl or Shift held, which keeps the current selection.
    Pressed { additive: bool },
    /// The marquee now spans this screen rectangle (past the drag threshold).
    Moved(RECT),
    /// Released: the final marquee.
    Released(RECT),
    /// Another window took the foreground mid-drag: the marquee ends where it was.
    Cancelled,
}

fn marquee_rect(a: POINT, b: POINT) -> RECT {
    RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x),
        bottom: a.y.max(b.y),
    }
}

/// A press on one of Windows' own desktop icons (they show while 「隐藏 Windows 桌面图标」 is off)
/// selects, opens or drags that icon: it starts no marquee and counts for no quick hide.
fn on_icon(hit: HWND, pt: POINT) -> bool {
    let on = shell_icons::desktop_icon_hovered(hit);
    if on {
        tracing::debug!(?pt, "press on a Windows desktop icon");
    }
    on
}

/// Ctrl or Shift is down (physical state; the desktop, not us, has the keyboard focus).
fn additive_modifier() -> bool {
    window::key_down_async(msg::VK_CONTROL) || window::key_down_async(msg::VK_SHIFT)
}

/// Real desktop icon visibility management (plan §5.3).
struct DesktopIcons {
    ledger: Option<PathBuf>,
    we_hid_them: bool,
    marker: PathBuf,
    /// A hide was requested (setting on) but has not succeeded yet; retried from ensure_anchored.
    pending: bool,
    /// A restore was requested (crash recovery or the setting turned off) but Explorer has not
    /// shown the icons yet; retried from ensure_anchored.
    pending_restore: bool,
    pending_attempts: u32,
    /// The watchdog started this run (one at most); it waits for this process to exit.
    watchdogs: Vec<u32>,
}

impl DesktopIcons {
    fn new() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(pecofence_core::brand::NAME);
        // A second (test) instance keeps its own marker so it never adopts the main one's.
        let marker = match pecofence_core::brand::var("CLEARDESK_INSTANCE") {
            Ok(n) if !n.trim().is_empty() => format!("icons-hidden.{}.marker", n.trim()),
            _ => "icons-hidden.marker".to_string(),
        };
        let current = base.join(&marker);
        let marker = current; // Never adopt PecoFence/OpenFence recovery state.
        Self {
            ledger: None,
            we_hid_them: false,
            marker,
            pending: false,
            pending_restore: false,
            pending_attempts: 0,
            watchdogs: Vec::new(),
        }
    }
}

pub struct DesktopAnchor {
    pub generation: Generation,
    pub mode: ZMode,
    pub behavior: ShowDesktopBehavior,
    host: Option<IconHost>,
    sentinel: Window,
    fences: Vec<(HWND, Option<HWND>)>,
    /// Currently visible desktop widget windows anchored in the desktop z-band.
    widgets: Vec<HWND>,
    show_desktop_active: bool,
    retry_step: usize,
    _hook: Option<WinEventHook>,
    _object_hooks: Vec<WinEventHook>,
    quick: QuickHide,
    icons: DesktopIcons,
    pub quick_hide_enabled: bool,
    /// Presses, drags and releases on the empty desktop (fence selection / new fence).
    pub on_marquee: Option<Box<dyn Fn(MarqueeEvent)>>,
    pub on_visibility_changed: Option<Box<dyn Fn(bool)>>,
    pub on_desktop_double_click: Option<Box<dyn Fn()>>,
    /// Fence windows (as raw handles) that stay visible during quick hide.
    quick_hide_excluded: std::collections::HashSet<isize>,
    /// Peek in progress: fences are topmost and anchoring is suspended.
    peeking: bool,
    /// Active peek dimmer overlays kept topmost directly underneath our fences.
    peek_dimmers: Vec<HWND>,
    /// Fences (hidden by quick hide) that Peek showed and must hide again afterwards.
    peek_shown: Vec<HWND>,
    /// Called when another application takes the foreground during a peek.
    pub on_peek_interrupted: Option<Box<dyn Fn()>>,
    /// Foreground transitions also signal virtual-desktop switches before registry writes
    /// (called with the new foreground window).
    pub on_foreground_changed: Option<Box<dyn Fn(HWND)>>,
    /// The desktop came to the front: clicked, or shown with Win+D (which Windows 10 does not
    /// always report as a foreground change).
    pub on_desktop_front: Option<Box<dyn Fn()>>,
    /// Explorer rebuilt/reordered its desktop view; queued outside the event callback.
    pub on_desktop_refresh: Option<Box<dyn Fn()>>,
    /// The last refused placement above the host (window above it, HRESULT), logged once until
    /// the cause changes or the placement works again.
    anchor_refused: Option<(isize, i32)>,
    /// A topmost-band placement failed during this peek / show desktop (logged once).
    topmost_refused: bool,
}

/// Windows shell popups can briefly take focus without opening an application window.
/// Taken for an app, they ended a Peek, turned the desktop's double-click off, or ended show desktop.
fn is_shell_popup(class: &str) -> bool {
    class == "XamlExplorerHostIslandWindow"
}

/// Foreground windows that keep Win+D / click-desktop floating active.
fn holds_show_desktop(is_desktop: bool, is_own: bool, shell_popup: bool) -> bool {
    is_desktop || shell_popup || is_own
}

/// Top-level REORDER is also emitted by our own reanchor (Explorer owns the host).
/// Only changes inside its desktop view may invalidate icon coordinates.
fn is_desktop_refresh_event(event: u32, class: &str, root_class: &str) -> bool {
    if !matches!(root_class, "Progman" | "WorkerW") { return false; }
    match event {
        winevent::OBJECT_CREATE => matches!(class,
            "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32"),
        winevent::OBJECT_REORDER => matches!(class, "SHELLDLL_DefView" | "SysListView32"),
        _ => false,
    }
}

impl DesktopAnchor {
    /// Creates the anchor state, its sentinel window and the foreground hook. Returns the shared
    /// cell so window handlers can reach it.
    pub fn create(
        mode: ZMode,
        behavior: ShowDesktopBehavior,
        quick_hide_enabled: bool,
        sentinel_class: &WindowClass,
    ) -> Result<AnchorCell> {
        let cell: AnchorCell = Rc::new(RefCell::new(None));
        let generation = desktop::detect_generation();
        tracing::info!(
            ?generation,
            build = desktop::os_build(),
            ?mode,
            ?behavior,
            "desktop generation"
        );

        let handler: MessageHandler = {
            let cell = cell.clone();
            Box::new(move |_hwnd, message, wparam, _lparam| match message {
                msg::WM_MOUSEACTIVATE => Some(msg::MA_NOACTIVATE),
                msg::WM_TIMER => {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(anchor) = guard.as_mut()
                    {
                        anchor.on_timer(wparam);
                    }
                    Some(0)
                }
                msg::WM_INPUT => {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(anchor) = guard.as_mut()
                    {
                        anchor.on_raw_input(_lparam);
                    }
                    // Per docs, WM_INPUT must still reach DefWindowProc for cleanup.
                    None
                }
                msg::WM_DESTROY => Some(0),
                _ => None,
            })
        };
        let sentinel = WindowBuilder::new(sentinel_class)
            .title("ClearDesk sentinel")
            .style(style::POPUP)
            .ex_style(style::EX_NOACTIVATE | style::EX_TOOLWINDOW)
            .bounds(0, 0, 0, 0)
            .create(handler)?;
        sentinel.show_no_activate();

        let hook = {
            let cell = cell.clone();
            WinEventHook::install(
                winevent::SYSTEM_FOREGROUND,
                winevent::SYSTEM_FOREGROUND,
                Box::new(move |_event, hwnd| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(anchor) = guard.as_mut()
                    {
                        anchor.on_foreground(hwnd);
                    }
                }),
            )
        };
        let hook = match hook {
            Ok(h) => Some(h),
            Err(e) => {
                tracing::error!(error = %e, "SetWinEventHook failed; show-desktop detection disabled");
                None
            }
        };

        // Exact subscriptions avoid receiving the whole object-event range (focus,
        // selection, location changes). Filtering below also excludes Explorer folders.
        let mut object_hooks = Vec::new();
        for event in [winevent::OBJECT_CREATE, winevent::OBJECT_REORDER] {
            let cell = cell.clone();
            match WinEventHook::install(event, event, Box::new(move |event, hwnd| {
                if let Ok(guard) = cell.try_borrow()
                    && let Some(anchor) = guard.as_ref()
                {
                    anchor.on_object_event(event, hwnd);
                }
            })) {
                Ok(hook) => object_hooks.push(hook),
                Err(e) => tracing::warn!(error = %e, event, "desktop refresh hook unavailable"),
            }
        }

        let mut anchor = DesktopAnchor {
            generation,
            mode,
            behavior,
            host: None,
            sentinel,
            fences: Vec::new(),
            widgets: Vec::new(),
            show_desktop_active: false,
            retry_step: 0,
            _hook: hook,
            _object_hooks: object_hooks,
            quick: QuickHide::default(),
            icons: DesktopIcons::new(),
            quick_hide_enabled,
            on_marquee: None,
            on_visibility_changed: None,
            on_desktop_double_click: None,
            quick_hide_excluded: std::collections::HashSet::new(),
            peeking: false,
            peek_dimmers: Vec::new(),
            peek_shown: Vec::new(),
            on_peek_interrupted: None,
            on_foreground_changed: None,
            on_desktop_front: None,
            on_desktop_refresh: None,
            anchor_refused: None,
            topmost_refused: false,
        };
        // The hook reports only changes of the foreground. With the desktop already in front
        // (a start at sign-in before any window opens) its clicks are followed from now on.
        if anchor.is_desktop_window(desktop::foreground_window()) {
            tracing::info!("desktop in front at start; following its clicks");
            anchor.set_raw_input_sink(true);
        }
        anchor
            .sentinel
            .set_coalescable_timer(TIMER_ANCHOR_CHECK, 5000, 2000);
        *cell.borrow_mut() = Some(anchor);
        Ok(cell)
    }

    pub fn register_fence(&mut self, hwnd: HWND, shadow: Option<HWND>) {
        if !self.fences.iter().any(|(h, _)| *h == hwnd) {
            self.fences.push((hwnd, shadow));
        }
    }

    pub fn unregister_fence(&mut self, hwnd: HWND) {
        self.fences.retain(|(h, _)| *h != hwnd);
    }

    pub fn register_widget(&mut self, hwnd: HWND) {
        if !self.widgets.contains(&hwnd) {
            self.widgets.push(hwnd);
        }
    }

    pub fn unregister_widget(&mut self, hwnd: HWND) {
        self.widgets.retain(|&h| h != hwnd);
        // Never leave a hidden/removed widget with a stale WS_EX_TOPMOST flag from show-desktop.
        if desktop::is_topmost(hwnd) {
            self.with_anchoring(|_| {
                let _ = desktop::set_topmost(hwnd, false);
            });
        }
    }

    /// Places a widget into the desktop z-band before it becomes visible so `ShowWindow`
    /// (with `WM_WINDOWPOSCHANGING` denying non-anchoring z-order changes) never flashes it
    /// above normal or fullscreen windows.
    pub fn prepare_widget_for_show(&mut self, hwnd: HWND) {
        if self.show_desktop_active && self.behavior == ShowDesktopBehavior::KeepVisible {
            return;
        }
        let host = self
            .host
            .or_else(|| desktop::resolve_icon_host(self.generation));
        self.with_anchoring(|s| {
            if desktop::is_topmost(hwnd) {
                let _ = desktop::set_topmost(hwnd, false);
            }
            match (s.mode, host) {
                (ZMode::InsertAboveHost, Some(h)) => {
                    let _ = desktop::insert_above(hwnd, h.host);
                }
                _ => {
                    let _ = desktop::send_to_bottom(hwnd);
                }
            }
        });
    }

    /// Ends a lingering show-desktop topmost state when a fullscreen application takes over
    /// a monitor while the foreground is no longer the desktop.
    pub fn end_show_desktop_for_fullscreen(&mut self) {
        if !self.show_desktop_active {
            return;
        }
        let fg = desktop::foreground_window();
        if !self.is_desktop_window(fg) {
            self.end_show_desktop("fullscreen application detected");
            self.reanchor("fullscreen ended show desktop");
        }
    }

    pub fn raise_widget(&mut self, hwnd: HWND) {
        let Some(pos) = self.widgets.iter().position(|&h| h == hwnd) else {
            return;
        };
        if pos + 1 == self.widgets.len() {
            return;
        }
        let entry = self.widgets.remove(pos);
        self.widgets.push(entry);
        self.reanchor("raise widget");
    }

    pub fn is_show_desktop_active(&self) -> bool {
        self.show_desktop_active
    }

    fn on_object_event(&self, event: u32, hwnd: HWND) {
        if hwnd.0.is_null() || is_anchoring() { return; }
        // Reject other applications before inspecting classes/ancestry. The shell PID is
        // looked up each time so Explorer restart does not leave the hook pinned to its old PID.
        let shell_pid = desktop::window_pid(desktop::shell_window());
        if shell_pid == 0 || desktop::window_pid(hwnd) != shell_pid { return; }
        let class = desktop::class_name(hwnd);
        if !matches!(class.as_str(), "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32") {
            return;
        }
        let root = desktop::root_ancestor(hwnd);
        if is_desktop_refresh_event(event, &class, &desktop::class_name(root))
            && let Some(callback) = self.on_desktop_refresh.as_ref()
        {
            callback();
        }
    }

    /// Puts `hwnd` above the other fences (clicked / newly created), keeping all of them just
    /// above the icon host.
    pub fn raise_fence(&mut self, hwnd: HWND) {
        let Some(pos) = self.fences.iter().position(|(h, _)| *h == hwnd) else {
            return;
        };
        if pos + 1 == self.fences.len() {
            return;
        }
        let entry = self.fences.remove(pos);
        self.fences.push(entry);
        self.reanchor("raise fence");
    }

    #[allow(dead_code)]
    pub fn sentinel_window(&self) -> &Window {
        &self.sentinel
    }

    #[allow(dead_code)]
    pub fn host(&self) -> Option<IconHost> {
        self.host
    }

    fn all_windows(&self) -> Vec<HWND> {
        let mut v: Vec<HWND> = Vec::with_capacity(self.fences.len() * 2 + self.widgets.len() + 1);
        for (f, s) in &self.fences {
            v.push(*f);
            if let Some(s) = s {
                v.push(*s);
            }
        }
        v.extend(self.widgets.iter().copied());
        v.push(self.sentinel.hwnd());
        v
    }

    /// Peek or show desktop in progress: keep every fence (and shadow) in the topmost band,
    /// ordered like `fences` (last = on top). Used instead of host insertion while `peeking`
    /// or while the raised desktop would cover the fences, so windows created / detached /
    /// raised meanwhile end up above the dimmer or the desktop instead of behind it.
    fn place_topmost_band(&mut self) {
        let mut refused = None;
        self.with_anchoring(|s| {
            for (f, shadow) in s.fences.clone() {
                for h in std::iter::once(f).chain(shadow) {
                    if let Err(e) = desktop::set_topmost(h, true) {
                        refused.get_or_insert(e);
                    }
                }
                if let Err(e) = desktop::raise_in_band(f) {
                    refused.get_or_insert(e);
                }
                if let Some(sh) = shadow {
                    let _ = desktop::insert_after(sh, f);
                }
            }
            if !s.peeking {
                for w in s.widgets.clone() {
                    if let Err(e) = desktop::set_topmost(w, true) {
                        refused.get_or_insert(e);
                    }
                    let _ = desktop::raise_in_band(w);
                }
            }
            if !s.peek_dimmers.is_empty() {
                let floor = s
                    .fences
                    .first()
                    .and_then(|(f, sh)| sh.or(Some(*f)));
                for &w in &s.peek_dimmers {
                    let _ = desktop::set_topmost(w, true);
                    if let Some(anchor_above) = floor
                        && anchor_above != w
                    {
                        let _ = desktop::insert_after(w, anchor_above);
                    }
                }
            }
        });
        if let Some(e) = refused
            && !std::mem::replace(&mut self.topmost_refused, true)
        {
            tracing::warn!(error = %e, "topmost placement failed");
        }
    }

    /// Re-resolves the icon host and re-inserts every fence (and the sentinel) above it.
    pub fn reanchor(&mut self, reason: &'static str) {
        if self.peeking {
            // Fences live in the topmost band during Peek; insert_above / send_to_bottom would
            // strip WS_EX_TOPMOST and drop them behind the dimmer. Re-apply the peek band
            // instead. (`set_peek(false)` clears `peeking` before calling us, so the restore
            // path still does the normal desktop-band placement.)
            tracing::debug!(reason, "reanchor during peek: reordering in topmost band");
            self.place_topmost_band();
            return;
        }
        if self.show_desktop_active && self.behavior == ShowDesktopBehavior::KeepVisible {
            tracing::debug!(
                reason,
                "reanchor during show desktop: reordering in topmost band"
            );
            self.place_topmost_band();
            return;
        }
        let resolved = desktop::resolve_icon_host(self.generation);
        if resolved != self.host {
            tracing::info!(reason, old = ?self.host, new = ?resolved, "icon host changed");
            self.host = resolved;
        } else {
            tracing::debug!(reason, "reanchor");
        }
        let Some(host) = self.host else {
            tracing::warn!("no icon host found; falling back to HWND_BOTTOM");
            self.with_anchoring(|s| {
                for w in s.all_windows() {
                    if desktop::is_topmost(w) {
                        let _ = desktop::set_topmost(w, false);
                    }
                    let _ = desktop::send_to_bottom(w);
                }
            });
            return;
        };
        let mut refused = None;
        let mut failed = 0;
        self.with_anchoring(|s| {
            let mode = s.mode;
            let place = |w: HWND| -> Result<()> {
                if desktop::is_topmost(w) {
                    let _ = desktop::set_topmost(w, false);
                }
                match mode {
                    ZMode::InsertAboveHost => desktop::insert_above(w, host.host),
                    ZMode::HwndBottom => desktop::send_to_bottom(w),
                }
            };
            let _ = place(s.sentinel.hwnd());
            // Each fence is inserted directly above the host, so the *last* one placed ends up
            // lowest. Iterate in reverse: the end of `fences` (newest / last raised) is on top.
            for (f, shadow) in s.fences.clone().into_iter().rev() {
                if let Err(e) = place(f) {
                    tracing::debug!(hwnd = ?f, error = %e, "anchor SetWindowPos failed");
                    failed += 1;
                    refused.get_or_insert((f, e));
                }
                if let Some(sh) = shadow {
                    let _ = desktop::insert_after(sh, f);
                }
            }
            for w in s.widgets.clone().into_iter().rev() {
                if let Err(e) = place(w) {
                    tracing::debug!(hwnd = ?w, error = %e, "anchor widget SetWindowPos failed");
                    failed += 1;
                    refused.get_or_insert((w, e));
                }
            }
        });
        self.note_refusal(host.host, refused, failed);
    }

    /// Logs a refused placement once per cause (the window it had to go under, the error):
    /// the anchor check repeats it every pass. Access denied there means that window belongs
    /// to a process running as administrator.
    fn note_refusal(
        &mut self,
        host: HWND,
        refused: Option<(HWND, pecofence_platform::Error)>,
        failed: u32,
    ) {
        let Some((fence, e)) = refused else {
            if self.anchor_refused.take().is_some() {
                tracing::info!("anchoring works again");
            }
            return;
        };
        let above = desktop::surface_window_above(host, fence);
        let cause = (above.0 as isize, e.code().0);
        if self.anchor_refused == Some(cause) {
            return;
        }
        self.anchor_refused = Some(cause);
        let class = desktop::class_name(above);
        let above_elevated = (!above.0.is_null())
            .then(|| pecofence_platform::process::is_elevated(desktop::window_pid(above)))
            .flatten();
        tracing::warn!(
            error = %e,
            failed,
            above = ?above,
            class = %class,
            above_elevated = ?above_elevated,
            "anchor SetWindowPos failed"
        );
    }

    fn with_anchoring(&mut self, f: impl FnOnce(&mut Self)) {
        ANCHORING.with(|a| a.set(true));
        f(self);
        ANCHORING.with(|a| a.set(false));
    }

    /// Is `hwnd`'s root window the desktop icon host (or another Explorer desktop window)?
    fn is_desktop_window(&self, hwnd: HWND) -> bool {
        if hwnd.0.is_null() {
            return false;
        }
        let root = desktop::root_ancestor(hwnd);
        if let Some(h) = self.host
            && root == h.host
        {
            return true;
        }
        let cls = desktop::class_name(root);
        (cls == "Progman" || cls == "WorkerW")
            && desktop::window_pid(root) == desktop::window_pid(desktop::shell_window())
    }

    /// A window of this process (fence, shadow, settings, menu, rename popup).
    fn is_own_window(&self, hwnd: HWND) -> bool {
        desktop::window_pid(desktop::root_ancestor(hwnd)) == std::process::id()
    }

    fn foreground_holds_show_desktop(&self, hwnd: HWND) -> bool {
        let class = desktop::class_name(desktop::root_ancestor(hwnd));
        holds_show_desktop(
            self.is_desktop_window(hwnd),
            self.is_own_window(hwnd),
            is_shell_popup(&class),
        )
    }

    /// Have our windows ended up *below* the host? (Explorer raised the desktop.)
    fn desktop_is_raised_over_us(&self) -> bool {
        let Some(h) = self.host else { return false };
        desktop::is_below(h.host, SENTINEL_CLASS)
            || desktop::is_below(h.host, FENCE_CLASS)
            || desktop::is_below(h.host, crate::widgets::WIDGET_CLASS)
    }

    /// Show desktop (Win+D): Explorer raises the desktop window over every other window, the
    /// fences included, and gives it the foreground; it is over once another window comes to
    /// the front. On 24H2+ Progman itself moves up (the fences keep their place in the z-order,
    /// so inserting them "just above" it again is not reliable), on older builds the WorkerW
    /// the icons were moved into, which `reanchor` follows as a host change.
    fn check_show_desktop(&mut self) {
        let foreground = desktop::foreground_window();
        if !self.show_desktop_active {
            if self.desktop_is_raised_over_us() && self.is_desktop_window(foreground) {
                self.show_desktop_active = true;
                if let Some(callback) = self.on_desktop_front.as_ref() {
                    callback();
                }
                match self.behavior {
                    ShowDesktopBehavior::KeepVisible => {
                        tracing::info!("show desktop: floating the fences above the raised desktop")
                    }
                    ShowDesktopBehavior::HideWithDesktop => {
                        tracing::info!("show desktop: fences stay behind the raised desktop")
                    }
                }
            }
        } else if desktop::is_d3d_or_presentation_fullscreen() {
            self.end_show_desktop("exclusive fullscreen application active");
        } else if !foreground.0.is_null() && !self.foreground_holds_show_desktop(foreground) {
            self.end_show_desktop("another window came to the front");
        }
    }

    /// Leaves the topmost band; the caller re-anchors above the host.
    fn end_show_desktop(&mut self, reason: &'static str) {
        self.show_desktop_active = false;
        self.topmost_refused = false;
        tracing::info!(reason, "show desktop ended");
        if self.behavior == ShowDesktopBehavior::KeepVisible {
            self.with_anchoring(|s| {
                for (f, shadow) in s.fences.clone() {
                    for h in std::iter::once(f).chain(shadow) {
                        let _ = desktop::set_topmost(h, false);
                    }
                }
                for w in s.widgets.clone() {
                    let _ = desktop::set_topmost(w, false);
                }
            });
        }
    }

    /// Are all our visible windows directly above the host (contiguous block ending at host)?
    fn is_anchored(&self) -> bool {
        let Some(h) = self.host else { return false };
        let ours: Vec<HWND> = self
            .all_windows()
            .into_iter()
            .filter(|&w| w == self.sentinel.hwnd() || desktop::is_visible(w))
            .collect();
        if ours.is_empty() {
            return true;
        }
        // Any stale WS_EX_TOPMOST outside show-desktop/peek means we are not anchored.
        if ours.iter().any(|&w| desktop::is_topmost(w)) {
            return false;
        }
        let windows = desktop::top_level_windows();
        let Some(host_index) = windows.iter().position(|&w| w == h.host) else {
            return false;
        };
        let mut remaining = ours.len();
        for &cursor in windows[..host_index].iter().rev() {
            if ours.contains(&cursor) {
                remaining -= 1;
                if remaining == 0 {
                    return true;
                }
            } else if desktop::has_visible_surface(cursor) && !is_drag_overlay(cursor) {
                return false;
            }
        }
        false
    }

    pub fn on_foreground(&mut self, hwnd: HWND) {
        if let Some(callback) = self.on_foreground_changed.as_ref() {
            callback(hwnd);
        }
        let root = desktop::root_ancestor(hwnd);
        let cls = desktop::class_name(root);
        // The window the user goes to from a shell popup is the real change.
        if is_shell_popup(&cls) {
            tracing::debug!(%cls, "shell popup in front; foreground change ignored");
            return;
        }
        if self.peeking {
            // Peek is a glance: the first foreign window that comes to the front ends it. Our
            // own windows (fences, dimmer, rename popup, menus) do not.
            let ours = cls == FENCE_CLASS
                || cls == SENTINEL_CLASS
                || cls.starts_with("ClearDesk.")
                || cls == "#32768";
            if !ours && !root.0.is_null() {
                tracing::info!(class = %cls, "foreground changed during peek; ending it");
                if let Some(cb) = self.on_peek_interrupted.as_ref() {
                    cb();
                }
            }
            return;
        }
        let is_desktop = self.is_desktop_window(hwnd);
        let raised = self.desktop_is_raised_over_us();
        tracing::debug!(?hwnd, %cls, is_desktop, raised, "foreground changed");

        if is_desktop {
            if let Some(callback) = self.on_desktop_front.as_ref() {
                callback();
            }
            let was_listening = self.quick.sink_registered;
            self.set_raw_input_sink(true);
            let pt = window::cursor_pos();
            // The press that activated the desktop reached Explorer before the sink existed: a
            // drag it starts still draws a marquee (from where the pointer is now). Activated
            // any other way, the desktop ends the fence selection like a click on it does.
            if window::primary_button_down_async() {
                if !was_listening && self.is_bare_desktop_press(pt) {
                    if self.quick_hide_enabled {
                        self.quick.pending_click = Some((rawinput::message_time_ms(), pt));
                    }
                    self.start_marquee(pt);
                }
            } else {
                self.emit_marquee(MarqueeEvent::Pressed {
                    additive: additive_modifier(),
                });
            }
        } else {
            self.set_raw_input_sink(false);
            self.quick.pending_click = None;
            self.quick.toggle_on_release = false;
            if self.quick.marquee_origin.take().is_some()
                && std::mem::take(&mut self.quick.marquee_live)
            {
                self.emit_marquee(MarqueeEvent::Cancelled);
            }
        }

        // Explorer may reorder the host slightly after the foreground event (Win+D activates
        // the desktop before raising it), so verify now and again on a short retry ladder.
        self.ensure_anchored("foreground");
        self.retry_step = 0;
        self.sentinel.set_timer(TIMER_RETRY, RETRY_DELAYS_MS[0]);
    }

    /// Peek (Fences Win+Space): float every fence into the topmost band above `over` (the
    /// dimmer windows, if any) and pause anchoring; `false` restores the desktop z-band.
    pub fn set_peek(&mut self, on: bool, over: &[HWND]) {
        if on == self.peeking {
            return;
        }
        self.peeking = on;
        if on {
            self.peek_dimmers = over.to_vec();
            self.with_anchoring(|s| {
                for (f, shadow) in s.fences.clone() {
                    // One that quick hide is still fading out is visible until the fade ends.
                    let quick_hidden =
                        s.quick.fences_hidden && !s.quick_hide_excluded.contains(&(f.0 as isize));
                    if !desktop::is_visible(f) || quick_hidden {
                        // Quick-hidden: fade it in for the peek (its shadow follows on its own).
                        set_fence_visible(f, shadow, true);
                        s.peek_shown.push(f);
                    }
                }
            });
            self.place_topmost_band();
            tracing::info!(count = self.fences.len(), "peek on");
        } else {
            self.peek_dimmers.clear();
            self.topmost_refused = false;
            self.with_anchoring(|s| {
                for (f, shadow) in s.fences.clone() {
                    for h in std::iter::once(f).chain(shadow) {
                        let _ = desktop::set_topmost(h, false);
                    }
                }
                for h in std::mem::take(&mut s.peek_shown) {
                    let shadow = s.fences.iter().find(|(f, _)| *f == h).and_then(|(_, s)| *s);
                    set_fence_visible(h, shadow, false);
                }
            });
            // Show desktop may have ended during the peek, which suspends its checks; left
            // active, the fences would float above the window that came to the front.
            self.check_show_desktop();
            self.reanchor("peek off");
            tracing::info!("peek off");
        }
    }

    /// Re-anchors only if the host changed or our block is no longer directly above it.
    fn ensure_anchored(&mut self, reason: &'static str) {
        if self.peeking {
            return;
        }
        // A hide that failed at startup (desktop not ready) is retried on every tick, not only
        // when the z-order is off, so the setting converges with reality without a toggle.
        if self.icons.pending_restore {
            self.icons.pending_attempts = self.icons.pending_attempts.saturating_add(1);
            self.restore_desktop_icons();
            if !self.icons.we_hid_them {
                tracing::info!(
                    attempts = self.icons.pending_attempts,
                    "desktop icons restored on retry"
                );
            }
        }
        let resolved = desktop::resolve_icon_host(self.generation);
        if resolved != self.host && self.show_desktop_active {
            // Explorer restarted: the raised desktop went with it.
            self.end_show_desktop("icon host changed");
        }
        if self.fences.is_empty() && self.widgets.is_empty() && !self.show_desktop_active {
            if resolved != self.host {
                self.host = resolved;
            }
            return;
        }
        self.check_show_desktop();
        if self.show_desktop_active {
            if self.behavior == ShowDesktopBehavior::KeepVisible
                && (!self.fences.iter().all(|(f, _)| desktop::is_topmost(*f))
                    || !self.widgets.iter().all(|w| desktop::is_topmost(*w)))
            {
                self.place_topmost_band();
            }
            return;
        }
        if resolved != self.host || !self.is_anchored() {
            self.reanchor(reason);
            for (w, _) in self.fences.clone() {
                if desktop::is_cloaked(w) {
                    tracing::info!(hwnd = ?w, "fence was cloaked; uncloaking");
                    let _ = desktop::set_cloak(w, false);
                }
                if (!desktop::is_visible(w) || desktop::is_iconic(w)) && !self.quick.fences_hidden {
                    tracing::info!(hwnd = ?w, "fence hidden/minimized; showing");
                    desktop::show_no_activate(w);
                }
            }
        }
    }

    fn set_raw_input_sink(&mut self, on: bool) {
        if on == self.quick.sink_registered {
            return;
        }
        let r = if on {
            rawinput::register_mouse_sink(self.sentinel.hwnd())
        } else {
            rawinput::unregister_mouse_sink()
        };
        match r {
            Ok(()) => {
                self.quick.sink_registered = on;
                tracing::debug!(on, "raw input sink");
            }
            Err(e) => tracing::warn!(on, error = %e, "RegisterRawInputDevices failed"),
        }
    }

    /// `WM_INPUT` on the sentinel: left button down/up on the bare desktop drive quick hide
    /// (double-click) and the marquee (fence selection / new fence); moves in between draw it.
    fn on_raw_input(&mut self, lparam: isize) {
        let Some(buttons) = rawinput::mouse_buttons_from_wm_input(lparam) else {
            return;
        };
        if !buttons.left_down && !buttons.left_up {
            self.track_marquee();
            return;
        }
        if buttons.left_up {
            self.on_desktop_button_up();
        }
        if !buttons.left_down {
            return;
        }
        let pt = window::cursor_pos();
        self.quick.toggle_on_release = false;
        if !self.is_bare_desktop_press(pt) {
            self.quick.pending_click = None;
            return;
        }
        if self.quick_hide_enabled {
            let now = rawinput::message_time_ms();
            let (sx, sy) = rawinput::double_click_slop_px();
            let limit = rawinput::double_click_time_ms();
            if let Some((t0, p0)) = self.quick.pending_click.take()
                && now.wrapping_sub(t0) <= limit
                && (pt.x - p0.x).abs() <= sx.max(4)
                && (pt.y - p0.y).abs() <= sy.max(4)
            {
                self.quick.toggle_on_release = true;
            } else {
                self.quick.pending_click = Some((now, pt));
            }
        }
        self.start_marquee(pt);
    }

    /// True when the left button went down on the bare desktop (not over one of our windows or
    /// one of Windows' own icons).
    fn is_bare_desktop_press(&mut self, pt: POINT) -> bool {
        let hit = desktop::window_from_point(pt.x, pt.y);
        let root = desktop::root_ancestor(hit);
        if self.all_windows().contains(&root) || !self.is_desktop_window(hit) || on_icon(hit, pt) {
            self.quick.marquee_origin = None;
            self.quick.marquee_live = false;
            return false;
        }
        true
    }

    fn start_marquee(&mut self, pt: POINT) {
        self.quick.marquee_origin = Some(pt);
        self.quick.marquee_live = false;
        self.quick.marquee_last = None;
        if !self.quick.fences_hidden {
            self.emit_marquee(MarqueeEvent::Pressed {
                additive: additive_modifier(),
            });
        }
    }

    /// The pointer moved with the button down since a press on the bare desktop: past the drag
    /// threshold the marquee is live and reported on every move.
    fn track_marquee(&mut self) {
        let Some(origin) = self.quick.marquee_origin else {
            return;
        };
        if !window::primary_button_down_async() {
            // The release went unseen: finish the marquee here.
            self.on_desktop_button_up();
            return;
        }
        let pt = window::cursor_pos();
        if !self.quick.marquee_live {
            let (sx, sy) = window::drag_threshold();
            if (pt.x - origin.x).abs() <= sx && (pt.y - origin.y).abs() <= sy {
                return;
            }
            self.quick.marquee_live = true;
            self.quick.pending_click = None;
            self.quick.toggle_on_release = false;
        }
        if self.quick.fences_hidden {
            return;
        }
        if self.quick.marquee_last == Some(pt) {
            return;
        }
        self.quick.marquee_last = Some(pt);
        self.emit_marquee(MarqueeEvent::Moved(marquee_rect(origin, pt)));
    }

    /// Left button released after a drag that started on the bare desktop: the fences the
    /// marquee touches are selected, or a large enough one that touches none offers a new
    /// fence there (the App decides).
    fn on_desktop_button_up(&mut self) {
        let Some(origin) = self.quick.marquee_origin.take() else {
            return;
        };
        let pt = window::cursor_pos();
        let (sx, sy) = window::drag_threshold();
        let dragged = std::mem::take(&mut self.quick.marquee_live)
            || (pt.x - origin.x).abs() > sx || (pt.y - origin.y).abs() > sy;
        let toggle = std::mem::take(&mut self.quick.toggle_on_release);
        if dragged {
            self.quick.pending_click = None;
            if !self.quick.fences_hidden {
                self.emit_marquee(MarqueeEvent::Released(marquee_rect(origin, pt)));
            }
        } else if toggle && self.quick_hide_enabled {
            self.desktop_double_click();
        }
    }

    fn emit_marquee(&self, event: MarqueeEvent) {
        if let Some(cb) = self.on_marquee.as_ref() {
            cb(event);
        }
    }

    pub fn fences_hidden(&self) -> bool {
        self.quick.fences_hidden
    }

    /// Marks a fence as exempt from quick hide (Fences "排除出快速隐藏").
    pub fn set_quick_hide_excluded(&mut self, hwnd: HWND, excluded: bool) {
        if excluded {
            self.quick_hide_excluded.insert(hwnd.0 as isize);
        } else {
            self.quick_hide_excluded.remove(&(hwnd.0 as isize));
        }
    }

    fn desktop_double_click(&mut self) {
        if let Some(callback) = &self.on_desktop_double_click {
            callback();
        } else {
            self.toggle_fences_hidden();
        }
    }

    pub fn toggle_fences_hidden(&mut self) {
        let hide = !self.quick.fences_hidden;
        self.quick.fences_hidden = hide;
        if let Some(callback) = &self.on_visibility_changed {
            callback(hide);
        }
        for (w, shadow) in self.fences.clone() {
            if self.quick_hide_excluded.contains(&(w.0 as isize)) {
                continue;
            }
            set_fence_visible(w, shadow, !hide);
        }
        if !hide {
            // Shown during a peek: ending it must not hide them again.
            self.peek_shown.clear();
            self.reanchor("fences shown again");
        }
        tracing::info!(
            hidden = hide,
            count = self.fences.len(),
            "fences visibility toggled"
        );
    }

    /// Hides the real desktop icons (writing the crash-recovery marker first).
    /// Takes ownership of icons left hidden by a previous run and tries to show them.
    pub fn request_restore_desktop_icons(&mut self) -> bool {
        self.icons.pending = false;
        self.adopt_hidden_icons();
        self.restore_desktop_icons();
        if !self.icons.we_hid_them {
            return true;
        }
        self.icons.pending_restore = true;
        self.icons.pending_attempts = 0;
        tracing::warn!("restoring desktop icons failed; will retry when the desktop is ready");
        false
    }

    /// Crash-recovery marker is ours: hide or restore on this run.
    pub fn adopt_hidden_icons(&mut self) {
        if !self.icons.marker.exists() {
            let _ = (|| -> std::io::Result<()> {
                use std::io::Write;
                if let Some(dir) = self.icons.marker.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let mut file = std::fs::File::create(&self.icons.marker)?;
                file.write_all(b"ClearDesk hid desktop icons\n")?;
                file.sync_all()
            })();
        }
        self.icons.we_hid_them = true;
        RECOVERY_ICONS_HIDDEN.store(true, std::sync::atomic::Ordering::Release);
        self.spawn_watchdog();
    }

    /// True after the retry budget was exhausted without success (caller should stop the
    /// retries and tell the user).
    pub fn hide_desktop_icons_gave_up(&self) -> bool {
        self.icons.pending && self.icons.pending_attempts >= HIDE_ICONS_MAX_ATTEMPTS
    }

    pub fn cancel_pending_hide(&mut self) {
        self.icons.pending = false;
        self.icons.pending_restore = false;
        self.icons.pending_attempts = 0;
    }

    /// Icons are showing: drop ownership and the crash-recovery marker even if this run did
    /// not hide them (a manual repair, or Explorer already restored them).
    pub fn clear_icon_recovery(&mut self) {
        self.cancel_pending_hide();
        self.icons.we_hid_them = false;
        RECOVERY_ICONS_HIDDEN.store(false, std::sync::atomic::Ordering::Release);
        let _ = std::fs::remove_file(&self.icons.marker);
    }

    /// Optional external watchdog. Disabled by default so ClearDesk stays strictly single-process
    /// (in-process panic/SEH hooks + next-startup marker/ledger recovery protect desktop icons);
    /// set `CLEARDESK_WATCHDOG=1` to opt into the external watchdog process.
    pub fn spawn_watchdog(&mut self) -> bool {
        if !pecofence_core::brand::var_os("CLEARDESK_WATCHDOG")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        {
            return false;
        }
        // One per run: it checks the marker when we exit, whatever happened before.
        if !self.icons.watchdogs.is_empty() {
            return true;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let Some(dir) = exe.parent() else {
            return false;
        };
        let wd = dir.join("cleardesk-watchdog.exe");
        if !wd.exists() {
            tracing::warn!(path = %wd.display(), "watchdog executable missing; no crash protection");
            return false;
        }
        let pid = pecofence_platform::process::current_pid().to_string();
        let marker = self.icons.marker.to_string_lossy().to_string();
        let ledger = self.icons.ledger.as_ref().map(|p| p.to_string_lossy().into_owned());
        let mut args = vec![pid.as_str(), marker.as_str()];
        if let Some(path) = ledger.as_deref() { args.push(path); }
        // Test instances and timed probes must never restart into the user's desktop.
        if ledger.is_some()
            && dir.join("cleardesk-installed").exists()
            && pecofence_core::brand::var_os("CLEARDESK_INSTANCE").is_none()
            && !std::env::args().any(|a| a == "--exit-after" || a == "--test-script")
        {
            args.push("--restart");
        }
        match pecofence_platform::process::spawn_detached(&wd.to_string_lossy(), &args) {
            Ok(wpid) => {
                tracing::info!(watchdog_pid = wpid, "watchdog started");
                self.icons.watchdogs.push(wpid);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "watchdog spawn failed");
                false
            }
        }
    }

    pub fn set_ownership_ledger(&mut self, path: PathBuf) { self.icons.ledger = Some(path); }

    /// The watchdog processes setup has to wait for before it replaces their executable.
    pub fn watchdog_pids(&self) -> &[u32] {
        &self.icons.watchdogs
    }

    /// Restores the icons if (and only if) we hid them. Cancels a pending hide so turning the
    /// setting off never hides the icons later. A failed restore keeps the marker and retries.
    pub fn restore_desktop_icons(&mut self) {
        self.icons.pending = false;
        if !self.icons.we_hid_them {
            return;
        }
        self.icons.pending_restore = true;
        let host = self
            .host
            .or_else(|| desktop::resolve_icon_host(self.generation));
        if let Some(h) = host {
            match shell_icons::set_desktop_icons_hidden(false, h.def_view, h.host) {
                Some(false) => tracing::info!("desktop icons restored"),
                other => {
                    tracing::warn!(?other, "restoring desktop icons failed");
                    // Keep ownership and the crash-recovery marker until restoration
                    // succeeds. Explorer can be restarting or temporarily unresponsive.
                    return;
                }
            }
        } else {
            return;
        }
        self.clear_icon_recovery();
    }

    /// True when a previous run left the marker behind (crashed without restoring).
    pub fn stale_marker_present(&self) -> bool {
        self.icons.marker.exists()
    }

    fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_ANCHOR_CHECK => self.ensure_anchored("periodic check"),
            TIMER_RETRY => {
                self.sentinel.kill_timer(TIMER_RETRY);
                self.ensure_anchored("retry");
                self.retry_step += 1;
                if self.retry_step < RETRY_DELAYS_MS.len() {
                    self.sentinel
                        .set_timer(TIMER_RETRY, RETRY_DELAYS_MS[self.retry_step]);
                }
            }
            _ => {}
        }
    }

    pub fn zorder_report(&self, all_visible: bool) -> String {
        desktop::describe_zorder(&self.all_windows(), all_visible)
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    #[test]
    fn desktop_view_creation_and_reorder_trigger_refresh() {
        for root in ["Progman", "WorkerW"] {
            for class in ["SHELLDLL_DefView", "SysListView32"] {
                assert!(is_desktop_refresh_event(winevent::OBJECT_CREATE, class, root));
                assert!(is_desktop_refresh_event(winevent::OBJECT_REORDER, class, root));
            }
            assert!(is_desktop_refresh_event(winevent::OBJECT_CREATE, root, root));
        }
    }

    #[test]
    fn screenshot_overlay_does_not_keep_show_desktop_floating() {
        assert!(holds_show_desktop(true, false, false));
        assert!(holds_show_desktop(false, true, false));
        assert!(holds_show_desktop(false, false, true));
        assert!(!holds_show_desktop(false, false, false));
    }

    #[test]
    fn reanchoring_and_non_desktop_objects_do_not_trigger_refresh() {
        // Reanchoring changes the desktop host's top-level z-order, not icon layout.
        for root in ["Progman", "WorkerW"] {
            assert!(!is_desktop_refresh_event(winevent::OBJECT_REORDER, root, root));
            for class in [FENCE_CLASS, SENTINEL_CLASS, "DirectUIHWND", "Button"] {
                assert!(!is_desktop_refresh_event(winevent::OBJECT_CREATE, class, root));
                assert!(!is_desktop_refresh_event(winevent::OBJECT_REORDER, class, root));
            }
            assert!(!is_desktop_refresh_event(winevent::SYSTEM_FOREGROUND, "SysListView32", root));
        }
        // Explorer folder windows can contain identical view classes.
        for root in ["CabinetWClass", "ExploreWClass", ""] {
            for class in ["SHELLDLL_DefView", "SysListView32"] {
                assert!(!is_desktop_refresh_event(winevent::OBJECT_CREATE, class, root));
                assert!(!is_desktop_refresh_event(winevent::OBJECT_REORDER, class, root));
            }
        }
    }
}

/// Registers the sentinel window class.
pub fn register_sentinel_class() -> Result<WindowClass> {
    WindowClass::register(SENTINEL_CLASS, ClassOptions::default())
}

impl Drop for DesktopAnchor {
    fn drop(&mut self) {
        self.restore_desktop_icons();
        self.set_raw_input_sink(false);
    }
}
