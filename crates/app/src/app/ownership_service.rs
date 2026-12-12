//! Dedicated STA: desktop COM, reconciliation, native drag completion and recovery.
//! The UI submits immutable snapshots and applies ownership changes returned by this worker.

use super::*;
use pecofence_core::display::{DesktopPosition, DisplayStamp};
use pecofence_core::grid::{Grid, GridPoint, GridRect};
use pecofence_core::ownership::{ItemKey as NativeKey, ItemState, Ledger, Owner, SavedFolderFlags};
use pecofence_platform::{arrange, com, desktop_view, input_hook, listview_redraw, recovery};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};

mod drop_poster;
use drop_poster::DropPoster;

pub(super) const WM_NATIVE_MOUSE: u32 = msg::WM_APP + 92;
pub(super) const WM_NATIVE_RESULTS: u32 = msg::WM_APP + 93;
pub(super) const WM_NATIVE_DISPLAY_CHANGED: u32 = msg::WM_APP + 94;

/// Odd revisions are waiting for display geometry; an old completion cannot release a newer
/// notification. Stable revisions also invalidate a pass that missed the whole transition.
#[derive(Default)]
pub(super) struct DisplayChange {
    revision: AtomicU64,
}

/// UI-thread deadline: resetting SetTimer cannot discard an already queued WM_TIMER.
#[derive(Clone, Copy)]
pub(super) struct DisplayWait {
    revision: u64,
    until: Instant,
}

impl DisplayWait {
    pub(super) fn revision(self) -> u64 { self.revision }

    pub(super) fn remaining(self, revision: u64, now: Instant) -> Option<Duration> {
        (self.revision == revision).then(|| self.until.saturating_duration_since(now))
    }
}

impl DisplayChange {
    pub(super) fn begin(&self) -> u64 {
        let previous = self.revision.try_update(Ordering::AcqRel, Ordering::Acquire,
            |revision| Some(revision.wrapping_add(2) | 1)).unwrap();
        previous.wrapping_add(2) | 1
    }

    fn begin_wait(&self, previous: Option<DisplayWait>, now: Instant, delay: Duration) -> DisplayWait {
        let until = previous.map_or(now + delay, |wait| wait.until.max(now + delay));
        DisplayWait { revision: self.begin(), until }
    }

    /// Called only by the UI thread that owns the control window and this Cell.
    pub(super) fn schedule(&self, pending: &Cell<Option<DisplayWait>>, hwnd: HWND, delay_ms: u32) {
        let now = Instant::now();
        let wait = self.begin_wait(pending.get(), now, Duration::from_millis(delay_ms as u64));
        pending.set(Some(wait));
        window::set_timer(hwnd, TIMER_WORKAREA, wait.until.saturating_duration_since(now).as_millis().max(1) as u32);
    }

    pub(super) fn revision(&self) -> u64 { self.revision.load(Ordering::Acquire) }
    pub(super) fn pending(&self) -> bool { self.revision() & 1 != 0 }
    pub(super) fn ready(&self, revision: u64) -> bool {
        revision & 1 == 0 && self.revision() == revision
    }
    pub(super) fn finish(&self, revision: u64) -> bool {
        self.revision.compare_exchange(revision, revision.wrapping_add(revision & 1),
            Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

#[derive(Clone, PartialEq)]
struct Snapshot {
    fences: Vec<arrange::FenceSpec>,
    work_areas: Vec<pecofence_core::geometry::WorkArea>,
    quick_hidden: bool,
    /// Snap icons that remain on the open desktop when a drag ends (`settings.snapDroppedIcons`).
    snap_dropped_icons: bool,
    auto_arrange_desktop: bool,
    item_flow: pecofence_core::model::ItemFlow,
    animate_scroll: bool,
}

impl Snapshot {
    /// A scroll changes presentation only. Membership, geometry, visibility and desktop
    /// settings must still use the fully journaled reconciliation path.
    fn is_scroll_of(&self, previous: &Self) -> bool {
        if self == previous || self.fences.len() != previous.fences.len()
            || self.fences.iter().any(|f| f.moving) {
            return false;
        }
        let mut unscrolled = self.clone();
        for (fence, old) in unscrolled.fences.iter_mut().zip(&previous.fences) {
            fence.scroll_row = old.scroll_row;
        }
        unscrolled == *previous
    }
}

enum Request {
    Reconcile,
    Park,
    Begin {
        point: POINT,
        desktop_source: bool,
    },
    End {
        point: POINT,
        on_desktop: bool,
        target: Option<FenceId>,
    },
    Resume,
    Rename(String),
    Stop,
    #[cfg(debug_assertions)]
    TestDrag {
        names: Vec<String>,
        point: POINT,
        target: Option<FenceId>,
    },
}

#[derive(Clone, Debug)]
struct Change {
    parsing: String,
    fence: Option<FenceId>,
    index: Option<usize>,
}

#[derive(Default)]
struct Feedback {
    changes: Vec<Change>,
    spacing: Option<[i32; 2]>,
    removed_hidden: usize,
}

struct Drag {
    start: POINT,
    source: bool,
    active: bool,
    before: Option<HashMap<String, POINT>>,
    /// Parsing keys selected when the button went down. Empty means the click had not
    /// selected anything yet; it never means "every icon that moved".
    selected: HashSet<String>,
    maintenance_passes: usize,
    maintenance_repairs: usize,
    maintenance_errors: usize,
}

impl Drag {
    /// Capture the gesture before attempting COM. Missing data disables ownership adoption,
    /// never the pause on visible layout or maintenance of hidden members.
    fn begin(start: POINT, source: bool) -> Self {
        Self {
            start, source, active: false, before: None, selected: HashSet::new(),
            maintenance_passes: 0, maintenance_repairs: 0, maintenance_errors: 0,
        }
    }

    fn moved(&self, point: POINT, threshold: (i32, i32)) -> bool {
        (point.x - self.start.x).abs() > threshold.0
            || (point.y - self.start.y).abs() > threshold.1
    }

    fn should_activate(&self, point: POINT, threshold: (i32, i32), over_desktop: bool) -> bool {
        (self.source || over_desktop) && self.moved(point, threshold)
    }
}

struct DropClaim {
    before: HashSet<String>,
    fence: FenceId,
    until: Instant,
}

/// A mouse-up the STA has not finished yet. It used to wait a fixed 120 ms and then read every
/// desktop icon (~440 cross-process calls): together 250–730 ms before a dropped icon snapped,
/// and longer before a fence arranged it. Now the dragged icons alone are read until Explorer
/// has moved them.
#[derive(Clone, Copy)]
struct PendingEnd {
    received: Instant,
    point: POINT,
    on_desktop: bool,
    target: Option<FenceId>,
    /// The dragged icons cannot be read by their census id lists: wait, then read every icon.
    unprobed: bool,
    /// The selection was read once after the mouse-up.
    selection_read: bool,
}

/// What `END_SETTLE` was for: a drop Explorer gives no sign of (a copy, a cancel) or one the
/// census cannot follow is read in full after this.
const END_SETTLE: Duration = Duration::from_millis(120);
/// Dragged icons still on their pressed points this long after the mouse-up did not move (a
/// cancelled or copying drag); every icon is read then.
const END_PROBE_LIMIT: Duration = Duration::from_millis(250);

/// Whether a mouse-up can be finished now. `moved`: the dragged icons were read off their
/// pressed points.
fn end_ready(pending: &PendingEnd, moved: bool, now: Instant) -> bool {
    let waited = now.saturating_duration_since(pending.received);
    moved || waited >= if pending.unprobed { END_SETTLE } else { END_PROBE_LIMIT }
}

/// Whether `OwnershipService` needs the low-level mouse hook installed: any active native
/// fences (including in Dock mode, which parks members off-screen) or desktop auto-arrange.
fn should_install_native_hook(
    has_ownership: bool,
    has_native_fences: bool,
    dock_mode: bool,
    auto_arrange_desktop: bool,
) -> bool {
    has_ownership && (has_native_fences || (!dock_mode && auto_arrange_desktop))
}

/// Whether the post-drag settle branch should skip running the census/reconcile pass on this tick.
fn should_pause_reconcile_in_settle(
    gesture: bool,
    dirty: bool,
    need_census: bool,
    has_parked_list: bool,
    has_cached_items: bool,
) -> bool {
    gesture || (!dirty && !need_census && has_parked_list && has_cached_items)
}

/// The parked members as list-view moves, from the census that holds their indices and id lists.
/// Explorer lays the desktop out after a drop and moves every off-screen icon into the nearest
/// free cells, which shows all the hidden fence members at once. These moves put them back on the
/// list's next paint (see `arrange::post_parked`).
struct ParkedList {
    moves: Vec<arrange::ListMove>,
    /// The item count the indices belong to: a new or deleted icon shifts them.
    count: i32,
}

const CENSUS_INTERVAL: Duration = Duration::from_secs(30);
const FULL_CENSUS_INTERVAL: Duration = Duration::from_secs(300);
const PARKING_IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(2);

fn parked_point(state: &ItemState) -> Option<GridPoint> {
    match state {
        ItemState::Parked { point, .. } | ItemState::Parking { point, .. } => Some(*point),
        _ => None,
    }
}

/// Evenly-spaced sample indices (including first and last) so partial Explorer clamps across
/// any fence or parking column are detected with at most `max_samples` cheap PIDL reads.
fn sample_indices(len: usize, max_samples: usize) -> Vec<usize> {
    if len == 0 || max_samples == 0 {
        return Vec::new();
    }
    if len <= max_samples {
        return (0..len).collect();
    }
    let mut out = Vec::with_capacity(max_samples);
    for i in 0..max_samples {
        let idx = i * (len - 1) / (max_samples - 1);
        if out.last().copied() != Some(idx) {
            out.push(idx);
        }
    }
    out
}

impl ParkedList {
    fn build(ledger: &Ledger, items: &[desktop_view::DesktopItem]) -> Option<Self> {
        Some(Self { moves: arrange::parked_moves(ledger, items)?, count: items.len() as i32 })
    }

    /// Up to 8 evenly-spaced members across all fences/columns catch both full and partial clamps.
    fn sentinels(&self) -> Vec<arrange::ListMove> {
        sample_indices(self.moves.len(), 8)
            .into_iter()
            .map(|i| self.moves[i].clone())
            .collect()
    }
}

/// The same watch runs between census items and in the idle loop. A slow census must not
/// leave the parked members exposed until its last cross-process COM call returns.
struct ParkingWatch {
    next_check: Instant,
    guard_until: Instant,
    next_guard: Instant,
    requested: Arc<AtomicBool>,
}

#[derive(Default, Clone, Copy)]
struct MaintainOutcome {
    stale_list: bool,
    repaired_via_list: bool,
    committed_folder_view: bool,
}

struct ParkingContext<'a> {
    desktop: &'a desktop_view::DesktopView,
    ledger: &'a Ledger,
    known_pidls: &'a HashMap<String, desktop_view::ChildPidl>,
    snapshot: &'a Snapshot,
    snapshot_unchanged: bool,
    parking: Option<(u64, GridPoint)>,
    display: &'a DisplayChange,
    listed: Option<&'a ParkedList>,
}

impl<'a> ParkingContext<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        desktop: &'a desktop_view::DesktopView,
        ledger: &'a Ledger,
        known_pidls: &'a HashMap<String, desktop_view::ChildPidl>,
        snapshot: &'a Snapshot,
        refresh_placement: Option<&Snapshot>,
        applied_snapshot: Option<&Snapshot>,
        parking: Option<(u64, GridPoint)>,
        display: &'a DisplayChange,
        listed: Option<&'a ParkedList>,
    ) -> Self {
        Self {
            desktop,
            ledger,
            known_pidls,
            snapshot,
            snapshot_unchanged: refresh_placement.or(applied_snapshot) == Some(snapshot),
            parking,
            display,
            listed,
        }
    }
}

impl ParkingWatch {
    fn new(requested: Arc<AtomicBool>) -> Self {
        let now = Instant::now();
        Self { next_check: now, guard_until: now, next_guard: now, requested }
    }

    fn reset(&mut self) {
        let now = Instant::now();
        self.next_check = now;
        self.guard_until = now;
        self.next_guard = now;
    }

    fn protect_for(&mut self, duration: Duration) {
        let now = Instant::now();
        self.guard_until = self.guard_until.max(now + duration);
        self.next_guard = now;
    }

    fn is_guarding(&self, now: Instant) -> bool {
        now < self.guard_until
    }

    fn due(&self, now: Instant) -> bool {
        self.requested.load(Ordering::Acquire) || now >= self.next_check
            || (now < self.guard_until && now >= self.next_guard)
    }

    fn maintain(
        &mut self,
        ctx: &ParkingContext<'_>,
        cached_items: Option<&mut Vec<desktop_view::DesktopItem>>,
    ) -> MaintainOutcome {
        let now = Instant::now();
        if !self.due(now) { return MaintainOutcome::default(); }
        if !ctx.ledger.entries.iter().any(|entry| entry.owner.fence().is_some() && entry.state.is_parked()) {
            self.requested.store(false, Ordering::Release);
            self.next_check = now + PARKING_IDLE_CHECK_INTERVAL;
            self.guard_until = now;
            return MaintainOutcome::default();
        }
        let requested = self.requested.swap(false, Ordering::AcqRel);
        let checking = requested || now >= self.next_check;
        // A foreground change, settings broadcast, or Show desktop can come just before Explorer
        // lays the desktop out again: look now, and keep looking closely for a moment.
        if requested { self.protect_for(Duration::from_millis(800)); }
        let mut outcome = MaintainOutcome::default();
        let mut need_pidl_fallback = false;
        if let (Some(listed), Some(items)) = (ctx.listed, cached_items) {
            match repark_parked(ctx.desktop, ctx.ledger, items, ctx.parking, ctx.display, Some(listed)) {
                Ok(Some(count)) => {
                    if count > 0 {
                        let _ = ctx.desktop.paint_within(16);
                        tracing::info!(count, requested, listed = true, "parked members put back after Explorer moved them on screen");
                        self.protect_for(Duration::from_millis(1200));
                        outcome.repaired_via_list = true;
                    }
                }
                // The census list no longer addresses the members (e.g. an installer added a
                // shortcut): drop the stale index list and immediately repair via cached PIDLs.
                Ok(None) => {
                    outcome.stale_list = true;
                    need_pidl_fallback = true;
                }
                Err(e) => {
                    tracing::debug!(%e, "parked list check failed; trying PIDL fallback");
                    need_pidl_fallback = !e.disconnected;
                }
            }
        } else {
            need_pidl_fallback = true;
        }
        if need_pidl_fallback && !ctx.known_pidls.is_empty() {
            match repark_displaced_by_pidl(ctx) {
                Ok(count) if count > 0 => {
                    let _ = ctx.desktop.paint_within(16);
                    tracing::info!(
                        count,
                        requested,
                        stale_list = outcome.stale_list,
                        "parked members put back via PIDL after Explorer moved them on screen"
                    );
                    self.protect_for(Duration::from_millis(1500));
                    outcome.committed_folder_view = true;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::debug!(%e, "parked PIDL watch awaiting a current desktop census");
                }
            }
        }
        let now = Instant::now();
        if checking { self.next_check = now + PARKING_IDLE_CHECK_INTERVAL; }
        self.next_guard = now + Duration::from_millis(20);
        outcome
    }
}

const REFRESH_VEIL_SLIDE: Duration = Duration::from_millis(1200);
const REFRESH_VEIL_CAP: Duration = Duration::from_millis(3000);

/// Veil Explorer's rebuilding icon surface, while the fence windows keep drawing.
/// The UI arms it before waking the STA; placement, timeout and shutdown release it.
/// IMPORTANT: Never hold the `RefreshVeil` mutex across Win32 or cross-process COM calls —
/// the UI thread calls `begin_veil_unlocked` from shell notifications while the STA thread
/// calls `finish_veil_unlocked` during Explorer placement; holding the lock across COM causes
/// UI-thread deadlocks.
#[derive(Default)]
struct RefreshVeil {
    list: Option<isize>,
    layered: bool,
    until: Option<Instant>,
    hard_until: Option<Instant>,
}

impl RefreshVeil {
    fn arm_at(&mut self, list: isize, layered: bool, now: Instant) {
        self.list = Some(list);
        self.layered = layered;
        self.until = Some(now + REFRESH_VEIL_SLIDE);
        self.hard_until = Some(now + REFRESH_VEIL_CAP);
    }

    fn extend_at(&mut self, now: Instant) {
        if let Some(cap) = self.hard_until {
            self.until = Some((now + REFRESH_VEIL_SLIDE).min(cap));
        }
    }

    fn is_expired_at(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now >= until)
            || self.hard_until.is_some_and(|cap| now >= cap)
    }

    fn active(&self) -> bool { self.list.is_some() }

    fn take_active(&mut self) -> Option<(isize, bool)> {
        let list = self.list.take()?;
        let layered = self.layered;
        self.layered = false;
        self.until = None;
        self.hard_until = None;
        Some((list, layered))
    }

    fn take_expired(&mut self, now: Instant) -> Option<(isize, bool)> {
        if self.is_expired_at(now) {
            self.take_active()
        } else {
            None
        }
    }
}

fn begin_veil_unlocked(veil: &Mutex<RefreshVeil>) {
    let now = Instant::now();
    {
        let mut guard = veil.lock().unwrap_or_else(|e| e.into_inner());
        if guard.active() {
            guard.extend_at(now);
            return;
        }
    }
    let Some(list) = desktop_view::desktop_list_view() else {
        return;
    };
    if !desktop::is_visible(list) || desktop_view::list_icons_veiled(list) {
        return;
    }
    let layered = desktop_view::hide_list_icons(list);
    let mut guard = veil.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if guard.active() {
        guard.extend_at(now);
    } else {
        guard.arm_at(list.0 as isize, layered, now);
        tracing::debug!(veiled = layered, "desktop refresh veiled until member placement");
    }
}

fn finish_veil_unlocked(
    taken: Option<(isize, bool)>,
    before_show: impl FnOnce(),
    after_hidden_show: impl FnOnce(),
    keep_hidden: bool,
) -> bool {
    let Some((list, layered)) = taken else {
        return false;
    };
    before_show();
    let list = HWND(list as *mut core::ffi::c_void);
    if !keep_hidden && window::is_window(list) {
        desktop_view::show_list_icons(list);
        if !layered {
            // Only the non-layered SW_HIDE fallback shows a hidden list, which can itself
            // run a layout. On a layered DefView, repeating an IFolderView write after alpha
            // returns to 255 would stall Explorer's repaint for ~250 ms.
            after_hidden_show();
        }
    }
    true
}

impl Drop for RefreshVeil {
    fn drop(&mut self) {
        finish_veil_unlocked(self.take_active(), || {}, || {}, false);
    }
}

pub(super) struct OwnershipService {
    latest: Arc<Mutex<Option<Snapshot>>>,
    /// When the UI last submitted a changed snapshot, so a slow pass can say how long the
    /// request waited before the STA reached it (a settle window used to hold it back).
    requested_at: Arc<Mutex<Option<Instant>>>,
    drops: Arc<Mutex<Vec<(String, [i32; 2])>>>,
    feedback: Arc<Mutex<Feedback>>,
    sender: Sender<Request>,
    join: Option<std::thread::JoinHandle<()>>,
    // 0 not requested, 1 prompt pending, 2 accepted, 3 declined.
    consent: Arc<AtomicU8>,
    wake_pending: Arc<AtomicBool>,
    census_invalidated: Arc<AtomicBool>,
    refresh_pending: Arc<AtomicBool>,
    mutation_pending: Arc<AtomicBool>,
    drag_active: Arc<AtomicBool>,
    refresh_veil: Arc<Mutex<RefreshVeil>>,
    parking_requested: Arc<AtomicBool>,
    stop_requested: Arc<AtomicBool>,
    input_revision: Arc<AtomicU64>,
    drop_poster: DropPoster,
}

fn notify(control: isize) {
    window::post_message(
        HWND(control as *mut core::ffi::c_void),
        WM_NATIVE_RESULTS,
        0,
        0,
    );
}

impl OwnershipService {
    pub fn start(
        path: PathBuf,
        control: HWND,
        display: Arc<DisplayChange>,
    ) -> Self {
        let latest = Arc::new(Mutex::new(None::<Snapshot>));
        let drops = Arc::new(Mutex::new(Vec::<(String, [i32; 2])>::new()));
        let consent = Arc::new(AtomicU8::new(0));
        let feedback = Arc::new(Mutex::new(Feedback::default()));
        let wake_pending = Arc::new(AtomicBool::new(false));
        let pending_wake = wake_pending.clone();
        let census_invalidated = Arc::new(AtomicBool::new(false));
        let invalidated = census_invalidated.clone();
        let refresh_pending = Arc::new(AtomicBool::new(false));
        let refresh = refresh_pending.clone();
        let mutation_pending = Arc::new(AtomicBool::new(false));
        let mutation = mutation_pending.clone();
        let drag_active = Arc::new(AtomicBool::new(false));
        let drag_active_sta = drag_active.clone();
        let refresh_veil = Arc::new(Mutex::new(RefreshVeil::default()));
        let veil = refresh_veil.clone();
        let parking_requested = Arc::new(AtomicBool::new(false));
        let repark = parking_requested.clone();
        let stop_requested = Arc::new(AtomicBool::new(false));
        let stop_flag = stop_requested.clone();
        let input_revision = Arc::new(AtomicU64::new(0));
        let input = input_revision.clone();
        let requested_at = Arc::new(Mutex::new(None::<Instant>));
        let requested = requested_at.clone();
        let (sender, receiver) = mpsc::channel();
        let drop_poster = DropPoster::start(display.clone(), census_invalidated.clone(), sender.clone());
        let poster = drop_poster.control.clone();
        let (snapshots, pending_drops, approval, results) = (
            latest.clone(),
            drops.clone(),
            consent.clone(),
            feedback.clone(),
        );
        let control = control.0 as isize;
        let join = std::thread::Builder::new().name("desktop-ownership-sta".into()).spawn(move || {
            let Ok(_ole) = com::OleGuard::init() else { tracing::error!("ownership STA initialization failed"); return };
            let mut ledger = match Ledger::load_or_new(&path, std::process::id()) {
                Ok(l) => l,
                Err(e) => { tracing::error!(%e, "ownership ledger unreadable; placement disabled"); return; }
            };
            let mut view: Option<desktop_view::DesktopView> = None;
            let mut started = false;
            let mut drag: Option<Drag> = None;
            let mut end: Option<PendingEnd> = None;
            let mut claim: Option<DropClaim> = None;
            // Until when the reconcile after a drop shows its moves at once (`drop_settle` below).
            let mut drop_settle: Option<Instant> = None;
            let mut awaiting_ui = false;
            let mut identified = HashSet::new();
            let mut pending_rename = None;
            let mut dirty = true;
            // Placement must not restart the census clock: repeated tab switches may reuse
            // the same items, but the next idle pass still has to discover external changes.
            let mut last_census = None;
            let mut last_full_census = None::<Instant>;
            let mut acquire_backoff_ms: u64 = 0;
            let mut acquire_retry_at: Option<Instant> = None;
            let mut cached_items: Option<Vec<desktop_view::DesktopItem>> = None;
            let mut cached_areas = Vec::new();
            let mut cached_origin = None;
            let mut parking_frame = None;
            let mut display_revision = display.revision();
            let mut last_com_warning = None::<Instant>;
            let mut last_exposed_log = None::<Instant>;
            // The independent poster covers the drop deadline even while this STA is inside COM.
            // The remaining settle window reads sentinels and repairs any later displacement.
            let mut settle_until = Instant::now();
            let mut next_settle_repair = Instant::now();
            let mut baseline_pending = false;
            let mut reconnect = false;
            let mut shell_visibility_pending = true;
            let mut parked_list: Option<ParkedList> = None;
            // Desktop-folder child PIDLs survive item-count changes and index shifts, so parked
            // members can be re-parked in one call even while an installer is adding shortcuts.
            let mut known_pidls: HashMap<String, desktop_view::ChildPidl> = HashMap::new();
            let mut parked_commit_due: Option<Instant> = None;
            let mut parking_watch = ParkingWatch::new(repark);
            // A refresh reports zero items while Explorer rebuilds the view. Existing
            // member files, rather than an arbitrary timeout, distinguish it from deletion.
            let mut empty_since: Option<Instant> = None;
            // Pre-F5 census of the open desktop. Explorer auto-arranges ungrouped icons
            // during the rebuild; fence members are placed by reconcile, these are not.
            let mut refresh_restore: Option<Vec<desktop_view::DesktopItem>> = None;
            let mut applied_snapshot: Option<Snapshot> = None;
            let mut refresh_placement: Option<Snapshot> = None;
            let mut refresh_parking_done = false;
            let mut journal_due: Option<Instant> = None;
            let mut scroll_resume = false;
            let mut handled_input = 0u64;
            // Offsets of fences still gliding to their rows, and the frame clock they use.
            let mut scroll_state = arrange::ScrollState::default();
            // When a pass last moved icons through the list view; the commit waits for quiet.
            let mut list_motion_at: Option<Instant> = None;
            let mut refresh_or_fs = false;
            loop {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                let keep_hidden = snapshots.lock().unwrap().as_ref().is_some_and(|s| s.quick_hidden);
                let expired_veil = veil.lock().unwrap().take_expired(Instant::now());
                if expired_veil.is_some() {
                    tracing::warn!("desktop refresh veil expired; returning to normal parking watch");
                    finish_veil_unlocked(expired_veil, || {}, || {}, keep_hidden);
                    parking_watch.protect_for(Duration::from_millis(1500));
                }
                let veil_active = veil.lock().unwrap().active();
                let gesture_now = drag.is_some() || awaiting_ui;
                let now_loop = Instant::now();
                let settling = now_loop < settle_until;
                let wait = if gesture_now {
                    Duration::from_millis(8)
                } else if parking_watch.is_guarding(now_loop) {
                    Duration::from_millis(20)
                } else if settling || veil_active {
                    Duration::from_millis(40)
                } else if (dirty || scroll_resume) && acquire_retry_at.is_none_or(|at| now_loop >= at) {
                    Duration::from_millis(20)
                } else {
                    let mut next = Duration::from_secs(2);
                    if let Some(due) = parked_commit_due {
                        next = next.min(due.saturating_duration_since(now_loop));
                    }
                    if let Some(due) = journal_due {
                        next = next.min(due.saturating_duration_since(now_loop));
                    }
                    if let Some(retry_at) = acquire_retry_at {
                        next = next.min(retry_at.saturating_duration_since(now_loop));
                    }
                    next.max(Duration::from_millis(20))
                };
                let request = match receiver.recv_timeout(wait) {
                    Ok(r) => Some(r),
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => None,
                };
                if request.is_some() {
                    acquire_backoff_ms = 0;
                    acquire_retry_at = None;
                }
                if stop_flag.load(Ordering::Acquire) || matches!(request, Some(Request::Stop)) { break; }
                if matches!(request, Some(Request::Begin { .. } | Request::End { .. })) {
                    handled_input = handled_input.wrapping_add(1);
                }
                if matches!(request, Some(Request::Reconcile)) { pending_wake.store(false, Ordering::Release); }
                if let Some(Request::Rename(name)) = &request {
                    pending_rename = Some(name.clone());
                    dirty = true;
                }
                let pass_revision = display.revision();
                if pass_revision != display_revision || !display.ready(pass_revision) {
                    let taken = veil.lock().unwrap().take_active();
                    finish_veil_unlocked(taken, || {}, || {}, keep_hidden);
                    poster.cancel();
                    // Old drag/census coordinates belong to the old display: no parking writes,
                    // reacquire after the UI publishes.
                    view = None;
                    cached_items = None;
                    parked_list = None;
                    known_pidls.clear();
                    parked_commit_due = None;
                    cached_origin = None;
                    parking_frame = None;
                    last_census = None;
                    dirty = true;
                    shell_visibility_pending = true;
                    drag = None;
                    end = None;
                    drag_active_sta.store(false, Ordering::Release);
                    claim = None;
                    awaiting_ui = false;
                    drop_settle = None;
                    baseline_pending = false;
                    identified.clear();
                    settle_until = Instant::now();
                    parking_watch.reset();
                    display_revision = pass_revision;
                    refresh_restore = None;
                    refresh_placement = None;
                    refresh_parking_done = false;
                    refresh_or_fs = false;
                }
                if !display.ready(pass_revision) {
                    continue;
                }
                // Input must survive every early return below, including an unavailable view.
                match &request {
                    Some(Request::Begin { point, desktop_source }) => {
                        let mut candidate = Drag::begin(*point, *desktop_source);
                        candidate.before = cached_items.as_ref().filter(|items| !items.is_empty())
                            .map(|items| items.iter().map(|item| (item.parsing.clone(), item.position)).collect());
                        drag = Some(candidate);
                        end = None;
                        baseline_pending = true;
                        if *desktop_source { tracing::info!(x = point.x, y = point.y, "native pointer begin"); }
                    }
                    Some(Request::End { point, on_desktop, target }) => {
                        // Only a press that began on the desktop (Begin) can be dragging
                        // desktop icons. A click on a fence — a tab switch, the title, a
                        // scrollbar — never sent Begin, so there is no drop layout to wait
                        // for; opening the settle window here held the tab's reconcile back
                        // for the whole 1.2 s. A press that did not move is a click too: it
                        // cannot make Explorer run a drop layout.
                        if let Some(gesture) = drag.as_ref() {
                            let moved = gesture.moved(*point, window::drag_threshold());
                            if moved && (gesture.source || *on_desktop || gesture.active) {
                                end = Some(PendingEnd { received: Instant::now(), point: *point,
                                    on_desktop: *on_desktop, target: *target,
                                    unprobed: false, selection_read: false });
                                settle_until = Instant::now() + Duration::from_millis(1200);
                            } else {
                                // A click on the desktop: drop the gesture Begin opened, so the
                                // next reconcile is not held back. Nothing was dragged, so there
                                // is nothing to reconcile or repair either.
                                drag = None;
                                baseline_pending = false;
                                settle_until = Instant::now();
                            }
                        }
                    }
                    _ => {},
                }
                drag_active_sta.store(drag.is_some() || end.is_some(), Ordering::Release);
                window::pump_messages();
                if let Some(previous_census) = invalidate_refreshed_desktop(&refresh, &mut view, &mut cached_items, &mut last_census) {
                    refresh_parking_done = false;
                    remember_pre_refresh_census(&mut refresh_restore, Some(previous_census));
                    if let Some(previous) = applied_snapshot.take() {
                        refresh_placement = Some(previous);
                    }
                    poster.discard();
                    parked_list = None;
                    parked_commit_due = None;
                    dirty = true;
                    shell_visibility_pending = true;
                    // A scrolling continuation belongs to the old census too. The next pass
                    // must apply the current snapshot in full, even with the same ListView.
                    scroll_state = arrange::ScrollState::default();
                    scroll_resume = false;
                    list_motion_at = None;
                    parking_watch.reset();
                    parking_watch.protect_for(Duration::from_millis(2000));
                    refresh_or_fs = true;
                }
                if mutation.swap(false, Ordering::AcqRel) {
                    refresh_parking_done = false;
                    if refresh_placement.is_none() {
                        refresh_placement = applied_snapshot.clone();
                    }
                    poster.discard();
                    cached_items = None;
                    parked_list = None;
                    dirty = true;
                    parking_watch.protect_for(Duration::from_millis(2000));
                    refresh_or_fs = true;
                }
                if invalidated.swap(false, Ordering::AcqRel) {
                    refresh_parking_done = false;
                    if refresh_placement.is_none() {
                        refresh_placement = applied_snapshot.clone();
                    }
                    poster.discard();
                    cached_items = None;
                    parked_list = None;
                    dirty = true;
                    refresh_or_fs = true;
                }
                if reconnect {
                    poster.discard();
                    view = None;
                    cached_items = None;
                    parked_list = None;
                    reconnect = false;
                }
                let Some(snapshot) = snapshots.lock().unwrap().clone() else { continue };
                if invalidate_for_display_change(&mut cached_areas, &snapshot.work_areas, &mut cached_items) {
                    poster.discard();
                    dirty = true;
                    parked_list = None;
                    parked_commit_due = None;
                }
                // A proxy kept across Explorer's own layout can still report the parked
                // coordinates while a newly acquired view shows those icons in the last column.
                // An ordinary same-list proxy renewal preserves the tab-switch cache. A shell
                // refresh event explicitly drops both proxy and census above, even on that list.
                // A scroll continuation writes the id lists of the census it already holds; a new
                // proxy would put several cross-process calls before its first frame. Explorer
                // replacing its view invalidates that census, which ends the exception.
                let scroll_pending = cached_items.is_some() && applied_snapshot.as_ref().is_some_and(|old|
                    snapshot.is_scroll_of(old) || (scroll_resume && old == &snapshot));
                let refresh_after = if scroll_pending {
                    Duration::from_secs(2)
                } else if dirty || gesture_now || parking_watch.is_guarding(Instant::now()) || settling || veil_active {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(30)
                };
                let refreshed = view.as_ref().filter(|current| current.age() >= refresh_after).and_then(|current| {
                    let fresh = desktop_view::DesktopView::acquire().ok()?;
                    let same_list = fresh.list_view() == current.list_view();
                    Some((fresh, same_list))
                });
                if let Some((fresh, same_list)) = refreshed {
                    if !same_list {
                        poster.discard();
                        cached_items = None;
                        parked_list = None;
                        known_pidls.clear();
                        parked_commit_due = None;
                        dirty = true;
                        shell_visibility_pending = true;
                        tracing::info!("desktop shell view changed; icon cache dropped");
                    }
                    view = Some(fresh);
                }
                if view.as_ref().is_none_or(|v| !v.is_alive()) {
                    if acquire_retry_at.is_some_and(|at| Instant::now() < at) {
                        continue;
                    }
                    poster.discard();
                    view = match desktop_view::DesktopView::acquire() {
                        Ok(view) => {
                            acquire_backoff_ms = 0;
                            acquire_retry_at = None;
                            Some(view)
                        }
                        Err(e) => {
                            acquire_backoff_ms = match acquire_backoff_ms {
                                0 => 500,
                                ms => (ms * 2).min(5_000),
                            };
                            acquire_retry_at =
                                Some(Instant::now() + Duration::from_millis(acquire_backoff_ms));
                            if last_com_warning.is_none_or(|at| at.elapsed() >= Duration::from_secs(5)) {
                                tracing::warn!(%e, hresult = format_args!("{:#x}", e.code().0 as u32), gesture = drag.is_some(), backoff_ms = acquire_backoff_ms, "native desktop acquisition failed");
                                last_com_warning = Some(Instant::now());
                            }
                            None
                        }
                    };
                    cached_items = None;
                    parked_list = None;
                    shell_visibility_pending = true;
                    dirty = true;
                }
                let Some(desktop) = view.as_ref() else { continue };
                let native_origin = desktop.client_to_screen(POINT::default());
                let pass_origin = GridPoint::new(native_origin.x, native_origin.y);
                let origin_changed = cached_origin.is_some_and(|origin| origin != pass_origin);
                if invalidate_for_origin_change(&mut cached_origin, pass_origin, &mut cached_items) {
                    poster.discard();
                    dirty = true;
                    last_census = None;
                    parked_list = None;
                    parked_commit_due = None;
                }
                if origin_changed {
                    known_pidls.clear();
                    refresh_restore = None;
                    refresh_placement = None;
                    display.begin();
                    window::post_message(HWND(control as *mut core::ffi::c_void), WM_NATIVE_DISPLAY_CHANGED, 0, 0);
                    continue;
                }
                let current = || !stop_flag.load(Ordering::Acquire) && display.ready(pass_revision) && !refresh.load(Ordering::Acquire);
                let frame = arrange::PlacementFrame { areas: Some(&snapshot.work_areas), origin: pass_origin, still_current: &current };
                let parking_current = parking_frame == Some((pass_revision, pass_origin));
                if !started {
                    if !ledger.session.clean_shutdown {
                        // Adopt the unclean ledger directly instead of calling recovery::finish_session:
                        // dumping all parked members onto overlapping original desktop cells and turning
                        // Explorer's AutoArrange/SnapToGrid back ON causes icons to stack on the desktop
                        // and blocks re-parking behind a modal consent prompt after every restart.
                        let _ = listview_redraw::restore(desktop.list_view());
                        if !snapshot.quick_hidden && (ledger.quick_hidden || desktop.icons_veiled()) {
                            desktop.show_icons();
                            ledger.quick_hidden = false;
                        }
                        if ledger.user_flags.is_some()
                            && ledger.entries.iter().any(|e| e.owner.fence().is_some())
                        {
                            let _ = approval.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
                        }
                        tracing::info!(
                            parked = ledger.possibly_hidden().len(),
                            "adopted previous unclean ownership session without dumping icons"
                        );
                    }
                    ledger.session = pecofence_core::ownership::SessionInfo { pid: std::process::id(), started: pecofence_core::now_unix(), clean_shutdown: false };
                    started = true;
                    dirty = true;
                }
                // Hiding is independent of a census or an icon move. Journal it and hide
                // immediately, before the periodic/drag maintenance work below. Lifting a veil
                // is too: the list never went away, so the icons come back with the fences.
                match quick_hide_step(snapshot.quick_hidden, ledger.quick_hidden,
                    shell_visibility_pending || veil.lock().unwrap().active(),
                    || desktop.icons_exposed(), || desktop.icons_veiled())
                {
                    QuickHide::Hide => {
                        let was_hidden = ledger.quick_hidden;
                        if !was_hidden || shell_visibility_pending {
                            ledger.quick_hidden = true;
                            if let Err(e) = ledger.save(&path) {
                                ledger.quick_hidden = was_hidden;
                                tracing::error!(%e, "cannot journal quick hide");
                                continue;
                            }
                        } else if last_exposed_log.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(5)) {
                            tracing::info!("desktop icons exposed during quick hide; veiling them again");
                            last_exposed_log = Some(Instant::now());
                        }
                        let veiled = desktop.hide_icons();
                        if !was_hidden || shell_visibility_pending {
                            tracing::info!(veiled, "desktop icons hidden for quick hide");
                        }
                        shell_visibility_pending = false;
                    }
                    QuickHide::Show => {
                        desktop.show_icons();
                        // Clear the recovery journal only after the icons are shown.
                        ledger.quick_hidden = false;
                        if let Err(e) = ledger.save(&path) { tracing::warn!(%e, "cannot journal quick show"); }
                        tracing::info!("desktop icons shown; quick hide veil lifted");
                    }
                    QuickHide::Keep => {}
                }
                if frame.validate_view(desktop).is_err() { dirty = true; continue; }
                match request {
                    #[cfg(debug_assertions)]
                    Some(Request::TestDrag { names, mut point, target }) => {
                        let before = desktop.positions().unwrap_or_default();
                        let origin = desktop.client_to_screen(POINT::default());
                        if let Some(first) = names.first().and_then(|n| before.get(NativeKey::from_parsing(n).as_str())).copied() {
                            if target.is_none() {
                                let spacing = desktop.spacing().unwrap_or(POINT { x: 104, y: 109 });
                                let grid = Grid::new(spacing.x, spacing.y);
                                let screen = desktop_view::virtual_screen();
                                let area = GridRect::new(screen.left - origin.x, screen.top - origin.y, screen.right - origin.x, screen.bottom - origin.y);
                                let taken: Vec<_> = before.iter().filter(|(n, _)| !names.iter().any(|name| NativeKey::from_parsing(name).as_str() == *n)).map(|(_, p)| GridPoint::new(p.x, p.y)).collect();
                                let blocked: Vec<_> = snapshot.fences.iter().filter(|f| !f.collapsed).map(|f| GridRect::new(f.rect.left - origin.x, f.rect.top - origin.y, f.rect.right - origin.x, f.rect.bottom - origin.y)).collect();
                                if let Some(free) = grid.first_free_outside(area, &blocked, &taken) { point = POINT { x: free.x + origin.x, y: free.y + origin.y }; }
                            }
                            desktop.deselect_all();
                            let batch: Vec<_> = names.iter().filter_map(|name| {
                                let p = before.get(NativeKey::from_parsing(name).as_str())?;
                                desktop.set_selected(name, true);
                                Some((name.clone(), POINT { x: point.x - origin.x + p.x - first.x, y: point.y - origin.y + p.y - first.y }))
                            }).collect();
                            let placed = desktop.place(&batch);
                            tracing::info!(target: "pecofence::test", requested = batch.len(), applied = placed.applied.len(), "native COM drag simulation");
                            drag = Some(Drag {
                                start: POINT { x: first.x + origin.x, y: first.y + origin.y },
                                source: true,
                                active: true,
                                before: Some(before),
                                selected: names.iter().map(|n| NativeKey::from_parsing(n).as_str().to_owned()).collect(),
                                maintenance_passes: 0, maintenance_repairs: 0, maintenance_errors: 0,
                            });
                            end = Some(PendingEnd { received: Instant::now(), point, on_desktop: true, target,
                                unprobed: false, selection_read: false });
                        }
                    }
                    Some(Request::Begin { .. }) => {},
                    Some(Request::End { .. }) => {},
                    Some(Request::Resume) => {
                        awaiting_ui = false;
                        dirty = true;
                        // The UI applied a drop's membership: the pass that places it follows.
                        drop_settle = Some(Instant::now() + Duration::from_secs(2));
                    }
                    Some(Request::Rename(_)) => {},
                    Some(Request::Reconcile) => dirty = true,
                    Some(Request::Park) => parking_watch.protect_for(Duration::from_millis(600)),
                    _ => {},
                }
                if let Some(mut pending) = end {
                    let mut probed = None;
                    if !pending.unprobed {
                        // A desktop icon drag: its icons are read until Explorer has moved them.
                        match drag.as_mut().filter(|g| g.source && pending.on_desktop && g.before.is_some()
                            && g.moved(pending.point, window::drag_threshold()))
                        {
                            None => pending.unprobed = true,
                            Some(gesture) => {
                                if !pending.selection_read {
                                    // The hook can see the press before Explorer selects the pressed
                                    // icon; after the drop the selection is what was dragged.
                                    gesture.selected.extend(desktop.selected_names().unwrap_or_default()
                                        .iter().map(|n| NativeKey::from_parsing(n).as_str().to_owned()));
                                    pending.selection_read = true;
                                }
                                match drop_probe(desktop, cached_items.as_deref(), gesture) {
                                    DropProbe::Moved(current) => probed = Some(current),
                                    DropProbe::Unchanged => {}
                                    DropProbe::Unknown => pending.unprobed = true,
                                }
                            }
                        }
                        end = Some(pending);
                    }
                    if end_ready(&pending, probed.is_some(), Instant::now()) {
                        end = None;
                        let PendingEnd { point, on_desktop, target, .. } = pending;
                        if let Some(gesture) = drag.take() {
                            drag_active_sta.store(false, Ordering::Release);
                            baseline_pending = false;
                            if gesture.source || target.is_some() {
                                tracing::info!(desktop_source = gesture.source, baseline = gesture.before.is_some(), passes = gesture.maintenance_passes, repaired = gesture.maintenance_repairs, errors = gesture.maintenance_errors,
                                    waited_ms = pending.received.elapsed().as_millis() as u64, probed = probed.is_some(), "native pointer end");
                            }
                            // Never infer an external drop's "new items" from an absent baseline.
                            let Some(baseline) = gesture.before.as_ref() else { dirty = true; continue; };
                            let threshold = window::drag_threshold();
                            let moved_pointer = (point.x - gesture.start.x).abs() > threshold.0 || (point.y - gesture.start.y).abs() > threshold.1;
                            if on_desktop && moved_pointer {
                                if gesture.source {
                                    let current = match probed.take() {
                                        Some(current) => current,
                                        None => match desktop.positions() {
                                            Ok(current) => current,
                                            Err(e) => { tracing::warn!(%e, "native drag completion read failed; ownership unchanged"); dirty = true; continue; }
                                        },
                                    };
                                    if frame.validate_view(desktop).is_err() { dirty = true; continue; }
                                    // The low-level hook runs before Explorer selects the icon under
                                    // the cursor, so a single-item drag has an empty mouse-down
                                    // selection. The mouse-up selection is the fallback, and an
                                    // empty one still means nothing: a shell reflow must not be
                                    // adopted as a drag of every icon that shifted.
                                    let mut selected = gesture.selected.clone();
                                    if selected.is_empty() {
                                        selected.extend(desktop.selected_names().unwrap_or_default().iter().map(|n| NativeKey::from_parsing(n).as_str().to_owned()));
                                    }
                                    let origin = frame.origin;
                                    let bounds = desktop_view::virtual_screen();
                                    let screen = GridRect::new(bounds.left - origin.x, bounds.top - origin.y, bounds.right - origin.x, bounds.bottom - origin.y);
                                    let before: HashMap<_, _> = baseline.iter().map(|(key, p)| (NativeKey::from_parsing(key).as_str().to_owned(), GridPoint::new(p.x, p.y))).collect();
                                    let after: HashMap<_, _> = current.iter().map(|(key, p)| (NativeKey::from_parsing(key).as_str().to_owned(), GridPoint::new(p.x, p.y))).collect();
                                    let moved = pecofence_core::native_scope::dragged_items(&before, &after, &selected, screen);
                                    if let Some(items) = cached_items.as_mut() {
                                        for item in items.iter_mut().filter(|item| moved.contains(&item.key())) {
                                            if let Some(point) = current.get(&item.key()) { item.position = *point; }
                                        }
                                    }
                                    if let Some(fence) = target.and_then(|id| snapshot.fences.iter().find(|f| f.id == id)) {
                                        remember_manual_drop(desktop, fence, &moved, &after, &mut ledger, &path, &frame);
                                    }
                                    if snapshot.snap_dropped_icons && !snapshot.auto_arrange_desktop && target.is_none() {
                                        snap_open_desktop(desktop, &snapshot, &moved, &after, cached_items.as_mut(), &frame);
                                    }
                                    let mut changes: Vec<_> = moved.into_iter().filter(|key| !NativeKey::from_parsing(key).is_namespace()).filter_map(|key| {
                                        let parsing = current.keys().find(|name| NativeKey::from_parsing(name).as_str() == key)?.clone();
                                        Some(Change { parsing, fence: target, index: target.and_then(|id| drop_index(&snapshot.fences, id, point, desktop)) })
                                    }).collect();
                                    changes.sort_by_key(|c| baseline.get(NativeKey::from_parsing(&c.parsing).as_str()).map(|p| (p.x, p.y)).unwrap_or((i32::MAX, i32::MAX)));
                                    tracing::debug!(selected = selected.len(), changes = changes.len(), ?target, "native drag completed");
                                    if !changes.is_empty() {
                                        results.lock().unwrap().changes.extend(changes);
                                        awaiting_ui = true;
                                        notify(control);
                                    }
                                } else if let Some(fence) = target {
                                    claim = Some(DropClaim { before: baseline.keys().cloned().collect(), fence, until: Instant::now() + Duration::from_secs(5) });
                                }
                            }
                            dirty = true;
                        }
                    }
                }
                if let Some(c) = &claim {
                    if Instant::now() > c.until { claim = None; }
                    else if let Ok(items) = desktop.items() {
                        if frame.validate_view(desktop).is_err() { dirty = true; continue; }
                        let fence = snapshot.fences.iter().find(|f| f.id == c.fence);
                        let changes: Vec<_> = items.iter().filter(|i| {
                            let screen = desktop.client_to_screen(i.position);
                            !c.before.contains(&i.key()) && !NativeKey::from_parsing(&i.parsing).is_namespace()
                                && fence.is_some_and(|f| f.content.contains(GridPoint::new(screen.x, screen.y)))
                        }).map(|i| Change { parsing: i.parsing.clone(), fence: Some(c.fence), index: None }).collect();
                        if frame.validate_view(desktop).is_err() { dirty = true; continue; }
                        if !changes.is_empty() {
                            if let Some(fence) = fence {
                                let names = changes.iter().map(|c| NativeKey::from_parsing(&c.parsing).as_str().to_owned()).collect::<Vec<_>>();
                                let positions = items.iter().map(|i| (i.key(), GridPoint::new(i.position.x, i.position.y))).collect();
                                remember_manual_drop(desktop, fence, &names, &positions, &mut ledger, &path, &frame);
                            }
                            results.lock().unwrap().changes.extend(changes);
                            awaiting_ui = true;
                            claim = None;
                            notify(control);
                        }
                    }
                }
                let now = Instant::now();
                if let Some(candidate) = drag.as_mut() {
                    if window::key_down_async(msg::VK_LBUTTON) && !candidate.active {
                        let point = window::cursor_pos();
                        let under = desktop::window_from_point(point.x, point.y);
                        let over_desktop = matches!(desktop::class_name(under).as_str(),
                            "SysListView32" | "SHELLDLL_DefView" | "Progman" | "WorkerW" | "ClearDesk.Fence");
                        if candidate.should_activate(point, window::drag_threshold(), over_desktop) {
                            candidate.active = true;
                            settle_until = now + Duration::from_millis(1200);
                        }
                    }
                    // Publish without IFolderView: mouse-up already arms from this plan. A COM
                    // identity check here is what lost the drop-layout race on short drags.
                    if candidate.source && parking_current
                        && applied_snapshot.as_ref() == Some(&snapshot)
                        && let Some(list) = parked_list.as_ref()
                    {
                        if !poster.active()
                            && let Some(plan) = parked_plan(desktop, list, cached_items.as_deref(),
                                Some(candidate), pass_origin, pass_revision)
                        {
                            poster.publish(plan);
                        }
                        if candidate.active && candidate.selected.is_empty() {
                            candidate.selected.extend(desktop.selected_names().unwrap_or_default()
                                .iter().map(|name| NativeKey::from_parsing(name).as_str().to_owned()));
                        }
                    }
                }
                let gesture = drag.as_ref().is_some_and(|d| d.active) || awaiting_ui;
                if frame.validate_view(desktop).is_err() { dirty = true; continue; }
                if gesture && !parking_current { continue; }
                if drop_settle.is_some_and(|until| Instant::now() >= until) { drop_settle = None; }
                // A drop's placement is due as well: the settle window must not hold it back, even
                // when the drop left the UI snapshot as it was.
                let placement_pending = requested.lock().unwrap().is_some() || drop_settle.is_some();
                let mut need_census = false;
                if parking_current && (gesture || (now < settle_until && !placement_pending)) {
                    if !poster.active() && now >= next_settle_repair {
                        // During the drag and the rest of the settle window: two reads, and the
                        // moves follow when the members left their points. No IFolderView write
                        // here: it would hold the list's painting and keep a scatter on screen.
                        let items = cached_items.get_or_insert_with(Vec::new);
                        if let Some(gesture) = drag.as_mut() { gesture.maintenance_passes += 1; }
                        match repark_parked(desktop, &ledger, items, parking_frame, &display, parked_list.as_ref()) {
                            Ok(Some(count)) => if count > 0 {
                                if drag.is_none() { let _ = desktop.paint_within(16); }
                                parked_commit_due = Some(Instant::now() + Duration::from_millis(300));
                                tracing::info!(count, drag = drag.is_some(), "parked members put back after Explorer moved them on screen");
                                if let Some(gesture) = drag.as_mut() {
                                    gesture.maintenance_repairs = gesture.maintenance_repairs.max(count);
                                }
                            },
                            Ok(None) => {
                                poster.discard();
                                // An icon came, went or moved in the list: rebuild the census so
                                // parked maintenance and DropPoster do not stall with stale indices.
                                parked_list = None;
                                dirty = true;
                                need_census = true;
                            }
                            Err(e) => {
                                if let Some(gesture) = drag.as_mut() { gesture.maintenance_errors += 1; }
                                if last_com_warning.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                                    tracing::warn!(%e, disconnected = e.disconnected, "hidden native maintenance failed");
                                    last_com_warning = Some(Instant::now());
                                }
                                // COM refusal is not a destroyed view: retry instead of
                                // reacquiring on every frame.
                                if e.disconnected { reconnect = true; }
                                else {
                                    dirty = true;
                                    need_census = true;
                                }
                            }
                        }
                        next_settle_repair = Instant::now() + Duration::from_millis(16);
                    }
                    // The baseline is taken after the first check. The cached snapshot already
                    // holds the pre-gesture positions, so the drag loop is not blocked by a full
                    // desktop enumeration.
                    if std::mem::take(&mut baseline_pending) && let Some(gesture) = drag.as_mut() {
                        let cached: HashMap<_, _> = cached_items
                            .iter()
                            .flatten()
                            .map(|item| (item.parsing.clone(), item.position))
                            .collect();
                        if !cached.is_empty() {
                            gesture.before = Some(cached);
                        } else {
                            match desktop.positions() {
                                Ok(before) => gesture.before = Some(before),
                                Err(e) => tracing::warn!(%e, hresult = format_args!("{:#x}", e.code().0 as u32), "native drag baseline unavailable; hidden maintenance remains active"),
                            }
                        }
                        match desktop.selected_names() {
                            Ok(names) => gesture.selected = names.iter().map(|n| NativeKey::from_parsing(n).as_str().to_owned()).collect(),
                            Err(e) => tracing::warn!(%e, "native drag selection unavailable"),
                        }
                    }
                    if gesture && need_census && !reconnect && (!snapshot.quick_hidden || desktop.icons_veiled())
                        && let Ok(Some(fresh)) = desktop.items_while(|| {
                            !refresh.load(Ordering::Acquire)
                                && census_current(&pending_wake, &input, handled_input, &display, pass_revision)
                        })
                        && (!fresh.is_empty() || !empty_census_has_live_members(&snapshot, &ledger))
                    {
                        last_census = Some(Instant::now());
                        remember_known_pidls(&mut known_pidls, &fresh, &ledger);
                        parked_list = ParkedList::build(&ledger, &fresh);
                        cached_items = Some(fresh);
                        if let Some(items) = cached_items.as_mut()
                            && let Ok(Some(count)) = repark_parked(
                                desktop, &ledger, items, parking_frame, &display, parked_list.as_ref(),
                            )
                            && count > 0
                        {
                            tracing::info!(count, drag = drag.is_some(), "parked members put back after census rebuild during gesture");
                            if let Some(gesture) = drag.as_mut() {
                                gesture.maintenance_repairs = gesture.maintenance_repairs.max(count);
                            }
                        }
                        sync_parked_poster(
                            &poster,
                            desktop,
                            parked_list.as_ref(),
                            cached_items.as_deref(),
                            drag.as_ref(),
                            pass_origin,
                            pass_revision,
                        );
                        need_census = false;
                    }
                    let has_cached = cached_items.as_ref().is_some_and(|items| !items.is_empty());
                    let has_parked = parked_list.is_some()
                        || !ledger.entries.iter().any(|e| e.owner.fence().is_some() && e.state.is_parked());
                    // A live gesture pauses visible layout changes; post-drop settle pauses idle
                    // census polling unless dirty or missing census data needs immediate repair.
                    if should_pause_reconcile_in_settle(gesture, dirty, need_census, has_parked, has_cached) {
                        continue;
                    }
                }
                // A veiled list is still shown: keep its parked icons pinned, so the icons come
                // back exactly as they were when the veil is lifted. Works even while cached_items
                // is None (between an installer's file creation and the next full census) via PIDLs.
                if parking_current && !gesture && !placement_pending && (!snapshot.quick_hidden || desktop.icons_veiled()) {
                    let ctx = ParkingContext::new(
                        desktop,
                        &ledger,
                        &known_pidls,
                        &snapshot,
                        refresh_placement.as_ref(),
                        applied_snapshot.as_ref(),
                        parking_frame,
                        &display,
                        parked_list.as_ref(),
                    );
                    let outcome = parking_watch.maintain(&ctx, cached_items.as_mut());
                    let snapshot_unchanged = ctx.snapshot_unchanged;
                    if outcome.repaired_via_list {
                        parked_commit_due = Some(Instant::now() + Duration::from_millis(250));
                    } else if outcome.committed_folder_view {
                        parked_commit_due = None;
                    }
                    if outcome.stale_list {
                        poster.discard();
                        parked_list = None;
                        dirty = true;
                    }
                    // List-view reparks hide scattered icons within one paint frame, but Explorer's
                    // internal IFolderView model still holds the clamped coordinates until we
                    // commit them once the burst quiets down.
                    if drag.is_none() && parked_commit_due.is_some_and(|due| now >= due) {
                        let batch = known_parked_targets(&known_pidls, &ledger, &snapshot, snapshot_unchanged);
                        if !batch.is_empty() && frame.validate_view(desktop).is_ok() {
                            match position_pidls_resilient(desktop, &batch) {
                                Ok(count) => {
                                    if let Some(list) = parked_list.as_ref()
                                        && arrange::parked_indices_hold(desktop, &list.moves).unwrap_or(false)
                                    {
                                        let _ = arrange::post_parked(desktop, &list.moves);
                                    }
                                    invalidate_parked_count(desktop, count);
                                    let _ = desktop.paint_within(16);
                                    parked_commit_due = None;
                                    tracing::debug!(count, "committed list-repaired parked positions to IFolderView");
                                }
                                Err(e) => {
                                    tracing::debug!(%e, "deferred parked IFolderView commit postponed");
                                    if e.disconnected {
                                        reconnect = true;
                                    } else {
                                        parked_commit_due = Some(now + Duration::from_millis(250));
                                    }
                                }
                            }
                        } else {
                            parked_commit_due = None;
                        }
                    }
                }
                // A wheel burst only changes the presentation of already-journaled members.
                // Persist its final state once idle, never fsync ahead of each visible move.
                if !placement_pending && journal_due.is_some_and(|due| now >= due) {
                    match ledger.save(&path) {
                        Ok(()) => journal_due = None,
                        Err(e) => {
                            tracing::error!(%e, "cannot save native scroll state");
                            journal_due = Some(now + Duration::from_secs(2));
                        }
                    }
                }
                // Scroll frames move icons through the list view. Commit them through IFolderView
                // once the wheel is quiet: that call holds Explorer's painting for ~250 ms, and a
                // notch inside that time was measured to stall exactly like before. So it waits
                // until the pointer rests on another application's window (it must come back to
                // the desktop before the next notch), or 30 s at the latest.
                if scroll_state.has_uncommitted() && !placement_pending && !gesture && drag.is_none()
                    && !scroll_state.in_motion()
                    && let Some(quiet) = list_motion_at.map(|at| at.elapsed())
                    && quiet >= Duration::from_millis(1500)
                    && let Some(items) = cached_items.as_ref()
                {
                    let cursor = window::cursor_pos();
                    let under = desktop::root_ancestor(desktop::window_from_point(cursor.x, cursor.y));
                    let on_desktop = matches!(desktop::class_name(under).as_str(),
                        "Progman" | "WorkerW" | "ClearDesk.Fence")
                        || snapshot.fences.iter().any(|f| !f.collapsed && f.rect.contains(GridPoint::new(cursor.x, cursor.y)));
                    if !on_desktop || quiet >= Duration::from_secs(30) {
                        let moved = scroll_state.take_uncommitted();
                        let started = Instant::now();
                        match frame.validate_view(desktop).and_then(|()| arrange::commit_list_moves(desktop, items, &moved)) {
                            Ok(count) => {
                                tracing::info!(target: "cleardesk::perf", count, pending = moved.len(),
                                    commit_us = started.elapsed().as_micros() as u64, "scrolled icon positions committed");
                                list_motion_at = None;
                            }
                            Err(e) => {
                                tracing::warn!(%e, "scrolled icon commit deferred");
                                scroll_state.restore_uncommitted(moved);
                                list_motion_at = Some(Instant::now());
                            }
                        }
                    }
                }
                // An ordinary held click must not freeze painting or start an expensive
                // census. A new tab/visibility request can still use the cached layout.
                if scroll_resume && drag.is_some() { continue; }
                if !dirty && (drag.is_some() || !census_due(last_census, Instant::now())) { continue; }
                // A rename while ClearDesk was stopped has no paired watcher event. Recover
                // its fence from the volume/file id before the outsider rule can move it away.
                // Do not stop a live drop burst: Explorer's layout is in that window.
                if !poster.active() { poster.invalidate(); }
                let pass_started = Instant::now();
                // How long the UI's latest change waited for this pass (settle windows and a
                // running pass both hold it back). Perf probe only.
                let wait_us = requested
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map_or(0, |at| at.elapsed().as_micros() as u64);
                let moving = snapshot.fences.iter().any(|f| f.moving);
                // A tab switch only moves icons that are already in the last census. Reusing it
                // skips the cross-process walk of every desktop item, which is the whole delay.
                // Only a snapshot change (a tab, a scroll, a flow change) may reuse the census.
                // The two-second pass still reads the desktop, so a rename or a new file is not missed.
                let post_drop = now < settle_until || drop_settle.is_some();
                let mut fast = dirty
                    && !need_census
                    && !moving
                    && pending_rename.is_none()
                    && cache_covers(desktop, cached_items.as_deref(), &snapshot);
                if fast
                    && post_drop
                    && parking_current
                    && !poster.active()
                    && (!snapshot.quick_hidden || desktop.icons_veiled())
                    && let Some(items) = cached_items.as_mut()
                {
                    match repark_parked(desktop, &ledger, items, parking_frame, &display, parked_list.as_ref()) {
                        Ok(Some(count)) => {
                            if count > 0 {
                                let _ = desktop.paint_within(16);
                                tracing::info!(count, drag = false, "parked members put back after Explorer moved them on screen");
                            }
                        }
                        Ok(None) | Err(_) => {
                            poster.discard();
                            parked_list = None;
                            fast = false;
                        }
                    }
                }
                let from_cache = fast || (moving && cached_items.is_some());
                // Refresh or desktop mutations destroy the index cache before Explorer's first paint.
                // Cached desktop-folder PIDLs still name the same files after a sort/rebuild or an
                // installer adding a shortcut, so put confirmed members back in one call before
                // walking every desktop item again.
                if !from_cache && !refresh_parking_done && parking_current && !gesture
                    && (!snapshot.quick_hidden || desktop.icons_veiled())
                    && (!known_pidls.is_empty()
                        || refresh_restore.as_ref().is_some_and(|items| !items.is_empty()))
                {
                    // A refresh rebuilds through an empty view. Preserve the old identities
                    // until it has items again instead of enumerating/placing an empty list.
                    if desktop.item_count().ok() == Some(0) { continue; }
                    let unchanged = refresh_placement.as_ref().or(applied_snapshot.as_ref()) == Some(&snapshot);
                    let batch = known_parked_targets(&known_pidls, &ledger, &snapshot, unchanged);
                    if !batch.is_empty()
                        && frame.validate_view(desktop).is_ok()
                        && !refresh.load(Ordering::Acquire)
                        && snapshots.lock().unwrap().as_ref() == Some(&snapshot)
                    {
                        match position_pidls_resilient(desktop, &batch) {
                            Ok(count) if count > 0 => {
                                refresh_parking_done = true;
                                parked_commit_due = None;
                                invalidate_parked_count(desktop, count);
                                parking_watch.protect_for(Duration::from_millis(1500));
                                // Showing an already visible list would repeat the batch and defer
                                // painting again, even though this refresh needs no reveal.
                                if unchanged && !ledger.quick_hidden && desktop::is_visible(desktop.list_view()) {
                                    shell_visibility_pending = false;
                                }
                                tracing::info!(count, "parked members restored before refresh census");
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::debug!(%e, "pre-census PIDL parking skipped");
                                if e.disconnected {
                                    view = None;
                                    continue;
                                }
                            }
                        }
                    }
                }
                // Idle periodic fast-path: if nothing changed, Explorer's item count matches our
                // cached census, and sampled parked sentinels are all still parked, skip the full
                // cross-process COM walk (~450 calls for 150 items) until `FULL_CENSUS_INTERVAL`.
                if !dirty
                    && !from_cache
                    && drag.is_none()
                    && pending_rename.is_none()
                    && !veil_active
                    && !refresh_or_fs
                    && let Some(cached) = cached_items.as_ref()
                    && last_full_census.is_some_and(|at| at.elapsed() < FULL_CENSUS_INTERVAL)
                    && desktop.item_count().ok() == Some(cached.len() as i32)
                    && parked_list.as_ref().is_none_or(|list| {
                        !arrange::parked_displaced(desktop, &list.sentinels()).unwrap_or(true)
                    })
                {
                    last_census = Some(Instant::now());
                    continue;
                }
                let enum_started = Instant::now();
                let mut list_stale = false;
                let mut items = if from_cache {
                    cached_items.take().unwrap_or_default()
                } else {
                    match desktop.items_while(|| {
                        if refresh.load(Ordering::Acquire)
                            || !census_current(&pending_wake, &input, handled_input, &display, pass_revision) { return false; }
                        if parking_current && (!snapshot.quick_hidden || desktop.icons_veiled()) {
                            let ctx = ParkingContext::new(
                                desktop,
                                &ledger,
                                &known_pidls,
                                &snapshot,
                                refresh_placement.as_ref(),
                                applied_snapshot.as_ref(),
                                parking_frame,
                                &display,
                                parked_list.as_ref(),
                            );
                            let outcome = parking_watch.maintain(&ctx, cached_items.as_mut());
                            list_stale |= outcome.stale_list;
                            if outcome.repaired_via_list {
                                parked_commit_due = Some(Instant::now() + Duration::from_millis(250));
                            } else if outcome.committed_folder_view {
                                parked_commit_due = None;
                            }
                        }
                        !refresh.load(Ordering::Acquire)
                            && census_current(&pending_wake, &input, handled_input, &display, pass_revision)
                    }) {
                        Ok(Some(items)) => items,
                        Ok(None) => {
                            tracing::debug!("desktop enumeration yielded to an input or placement request");
                            continue;
                        }
                        Err(e) => {
                            tracing::warn!(%e, "native desktop enumeration failed");
                            refresh_parking_done = false;
                            if desktop_view::connection_lost(e.code().0) {
                                view = None;
                            } else if parking_current && !gesture && (!snapshot.quick_hidden || desktop.icons_veiled())
                                && !known_pidls.is_empty()
                            {
                                let ctx = ParkingContext::new(
                                    desktop,
                                    &ledger,
                                    &known_pidls,
                                    &snapshot,
                                    refresh_placement.as_ref(),
                                    applied_snapshot.as_ref(),
                                    parking_frame,
                                    &display,
                                    None,
                                );
                                if let Ok(count) = repark_displaced_by_pidl(&ctx) && count > 0 {
                                    let _ = desktop.paint_within(16);
                                    parked_commit_due = None;
                                    parking_watch.protect_for(Duration::from_millis(1500));
                                    tracing::info!(count, "parked members put back after interrupted desktop census");
                                }
                            }
                            continue;
                        }
                    }
                };
                if !display.ready(pass_revision) { dirty = true; continue; }
                let after_origin = desktop.client_to_screen(POINT::default());
                if GridPoint::new(after_origin.x, after_origin.y) != pass_origin {
                    display.begin();
                    window::post_message(HWND(control as *mut core::ffi::c_void), WM_NATIVE_DISPLAY_CHANGED, 0, 0);
                    dirty = true;
                    continue;
                }
                if !from_cache && items.is_empty() && empty_census_has_live_members(&snapshot, &ledger) {
                    // A shell rebuild may last longer than 800 ms and clears the cache on
                    // reconnect. Existing files prove this is not a deletion of every icon.
                    if empty_since.is_none() {
                        refresh_parking_done = false;
                        tracing::warn!("desktop view empty while member files still exist; ownership retained");
                        empty_since = Some(Instant::now());
                        if let Some(previous) = applied_snapshot.take() {
                            refresh_placement = Some(previous);
                        }
                    }
                    remember_pre_refresh_census(&mut refresh_restore, cached_items.take());
                    continue;
                }
                empty_since = None;
                if list_stale {
                    poster.discard();
                    parked_list = None;
                }
                if !from_cache {
                    let census_now = Instant::now();
                    last_census = Some(census_now);
                    last_full_census = Some(census_now);
                    remember_known_pidls(&mut known_pidls, &items, &ledger);
                    let refresh_snapshot_matches = refresh_placement
                        .take()
                        .is_some_and(|previous| previous == snapshot);
                    let snapshot_unchanged = refresh_snapshot_matches
                        || applied_snapshot.as_ref() == Some(&snapshot);
                    let was_refresh_or_fs = std::mem::take(&mut refresh_or_fs);
                    if parking_current && !gesture
                        && (!snapshot.quick_hidden || desktop.icons_veiled())
                        && frame.validate_view(desktop).is_ok()
                    {
                        // Restore already-journaled parked points before the normal layout pass,
                        // on refresh, filesystem changes, or any census where Explorer pulled
                        // parked icons back on screen. List moves draw on the next paint instead
                        // of waiting behind a full IFolderView batch; schedule a deferred
                        // IFolderView commit because updating `items` here suppresses drift below.
                        let targets = displaced_parked_members(
                            &items,
                            &ledger,
                            &snapshot,
                            snapshot_unchanged,
                        );
                        if !targets.is_empty()
                            && arrange::move_listed_checked(desktop, &targets, &mut items, || {
                                frame.validate_view(desktop).is_ok()
                                    && !invalidated.load(Ordering::Acquire)
                                    && snapshots.lock().unwrap().as_ref() == Some(&snapshot)
                            }).unwrap_or(false)
                        {
                            let _ = desktop.paint_within(16);
                            parked_commit_due = Some(Instant::now() + Duration::from_millis(250));
                            parking_watch.protect_for(Duration::from_millis(1500));
                            // An already visible list needs no reveal. Revealing would submit
                            // the same positions to IFolderView again and hold the next paint.
                            if refresh_snapshot_matches
                                && !ledger.quick_hidden
                                && desktop::is_visible(desktop.list_view())
                            {
                                shell_visibility_pending = false;
                            }
                            tracing::info!(
                                count = targets.len(),
                                refresh = refresh_snapshot_matches,
                                "parked members restored before desktop layout"
                            );
                        } else if (was_refresh_or_fs || refresh_snapshot_matches)
                            && ledger.entries.iter().any(|entry| entry.owner.fence().is_some() && entry.state.is_parked())
                        {
                            // Explorer can clamp off-screen icons back into the work area slightly
                            // after OBJECT_REORDER / SHCNE_UPDATEDIR. Guard closely so any delayed
                            // clamp is put back within ~20 ms.
                            parking_watch.protect_for(Duration::from_millis(1500));
                        }
                    }
                    // A new census holds the indices every list move addresses.
                    parked_list = ParkedList::build(&ledger, &items);
                }
                sync_parked_poster(
                    &poster,
                    desktop,
                    parked_list.as_ref(),
                    Some(&items),
                    drag.as_ref(),
                    pass_origin,
                    pass_revision,
                );
                let mut enum_us = if from_cache { 0 } else { enum_started.elapsed().as_micros() as u64 };
                if !moving && !fast {
                    let present: HashSet<_> = items.iter().map(|i| i.key()).collect();
                    identified.retain(|key| present.contains(key));
                    let mut renamed = Vec::new();
                    for item in &items {
                        let key = NativeKey::from_parsing(&item.parsing);
                        if key.is_namespace() || ledger.entry(&key).is_some() || !identified.insert(item.key()) { continue; }
                        let Some(file_id) = pecofence_platform::item_identity::file_id(&item.parsing) else { continue };
                        let old = ledger.entries.iter().find(|e| e.file_id == Some(file_id) && e.owner.fence().is_some() && !present.contains(e.key.as_str())).map(|e| (e.key.clone(), e.owner.fence(), e.order));
                        if let Some((old, fence, order)) = old {
                            ledger.rename(&old, &item.parsing);
                            renamed.push(Change { parsing: item.parsing.clone(), fence, index: Some(order as usize) });
                        }
                    }
                    if !renamed.is_empty() {
                        let _ = ledger.save(&path);
                        results.lock().unwrap().changes.extend(renamed);
                        awaiting_ui = true;
                        notify(control);
                        continue;
                    }
                    let mut removed = 0;
                    for entry in &mut ledger.entries {
                        if entry.state.is_parked() && !present.contains(entry.key.as_str()) {
                            entry.state = ItemState::Gone;
                            removed += 1;
                        }
                    }
                    if removed > 0 { results.lock().unwrap().removed_hidden += removed; notify(control); }
                }
                let parked = ledger.entries.iter().any(|e| e.state.is_parked() || e.state.needs_restore());
                let show_after_placement = !snapshot.quick_hidden && (ledger.quick_hidden || shell_visibility_pending)
                    && !veil.lock().unwrap().active();
                // Old layouts stay paused: with no native fence there is nothing to place,
                // and a desktop drag must not turn into a reposition of every icon.
                if snapshot.fences.is_empty() && !parked && !snapshot.auto_arrange_desktop
                    && pending_drops.lock().unwrap().is_empty()
                {
                    if show_after_placement {
                        if let Err(e) = reveal_desktop(desktop, &items, &snapshot, &mut ledger, &path, &frame) {
                            tracing::warn!(%e, "native desktop reveal failed");
                            view = None;
                            continue;
                        }
                        shell_visibility_pending = false;
                    }
                    apply_refresh_restore(&mut refresh_restore, desktop, &mut items, &snapshot, &frame, drag.is_some());
                    let taken = veil.lock().unwrap().take_active();
                    finish_veil_unlocked(taken, || {}, || {}, snapshot.quick_hidden);
                    cached_items = Some(items);
                    dirty = refresh_restore.is_some();
                    continue;
                }
                if !display.ready(pass_revision) || invalidated.load(Ordering::Acquire)
                    || refresh.load(Ordering::Acquire) || snapshots.lock().unwrap().as_ref() != Some(&snapshot) {
                    cached_items = Some(items);
                    dirty = true;
                    continue;
                }
                if approval.load(Ordering::Acquire) == 3 { continue; }
                // Scrolling an applied layout changes no desktop flag or spacing; the next layout
                // pass reads them again.
                let scroll_candidate = fast && !show_after_placement && pending_drops.lock().unwrap().is_empty()
                    && applied_snapshot.as_ref().is_some_and(|old| snapshot.is_scroll_of(old)
                        || (scroll_resume && old == &snapshot));
                if !scroll_candidate {
                    let Some(flags) = desktop.folder_flags() else { view = None; continue };
                    if flags & 0x5 != 0 && approval.load(Ordering::Acquire) != 2 {
                        if approval.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() { notify(control); }
                        continue;
                    }
                    if ledger.user_flags.is_none() {
                        ledger.user_flags = Some(SavedFolderFlags { auto_arrange: flags & 1 != 0, snap_to_grid: flags & 4 != 0 });
                        if let Err(e) = ledger.save(&path) { tracing::error!(%e, "cannot journal desktop flags"); continue; }
                    }
                    if flags & 0x5 != 0 && desktop.set_folder_flags(0x5, 0).is_err() { continue; }
                }
                let pending = std::mem::take(&mut *pending_drops.lock().unwrap());
                if !pending.is_empty() {
                    let returned = (|| -> std::result::Result<(), String> {
                        frame.validate_view(desktop)?;
                        if from_cache {
                            let started = Instant::now();
                            let fresh = desktop.items_while(|| !pending_wake.load(Ordering::Acquire) && display.ready(pass_revision))
                                .map_err(|error| error.to_string())?.ok_or("desktop return census superseded")?;
                            frame.validate_view(desktop)?;
                            if fresh.is_empty() && empty_census_has_live_members(&snapshot, &ledger) {
                                return Err("desktop return census is temporarily empty".into());
                            }
                            items = fresh;
                            enum_us += started.elapsed().as_micros() as u64;
                            last_census = Some(Instant::now());
                            fast = false;
                        }
                        return_positions(desktop, &pending, &snapshot.fences, &mut ledger, &path, &mut items, &frame)
                    })();
                    if let Err(error) = returned {
                        requeue_desktop_returns(&mut pending_drops.lock().unwrap(), pending);
                        tracing::warn!(%error, "native desktop return retained for retry");
                        cached_items = None;
                        dirty = false; // Retry on a new request or the existing census clock.
                        continue;
                    }
                }
                if !scroll_candidate && let Some(spacing) = desktop.spacing() {
                    let spacing = [spacing.x, spacing.y];
                    let mut feedback = results.lock().unwrap();
                    if feedback.spacing != Some(spacing) { feedback.spacing = Some(spacing); notify(control); }
                }
                let scroll_only = fast && !show_after_placement
                    && applied_snapshot.as_ref().is_some_and(|old| snapshot.is_scroll_of(old)
                        || (scroll_resume && old == &snapshot));
                if scroll_only {
                    journal_due = Some(Instant::now() + Duration::from_millis(100));
                } else if journal_due.is_some() {
                    if let Err(e) = ledger.save(&path) {
                        tracing::error!(%e, "cannot flush native scroll state before layout change");
                        cached_items = Some(items);
                        continue;
                    }
                    journal_due = None;
                }
                let animation_input = handled_input;
                let keep_animation = || input.load(Ordering::Acquire) == animation_input
                    && !invalidated.load(Ordering::Acquire)
                    && snapshots.lock().unwrap().as_ref() == Some(&snapshot);
                // Every scroll goes through the list-view path; with Windows animations off it
                // writes the destination in one frame, which Explorer then shows at once too.
                let animate = scroll_only && drag.is_none();
                // The pass that places a drop's membership goes through the list view too, as one
                // frame at the goal: Explorer shows it on its next paint, where an IFolderView write
                // stayed unpainted ~250 ms. The moves are committed through IFolderView once idle.
                let settle_drop = drop_settle.take().is_some() && !animate && fast && drag.is_none()
                    && !show_after_placement;
                if !animate || !snapshot.animate_scroll { scroll_state.clear(); }
                let request_time = *requested.lock().unwrap();
                let scroll_motion = if animate {
                    Some(arrange::ScrollMotion { previous: &applied_snapshot.as_ref().unwrap().fences,
                        keep_going: &keep_animation, state: &mut scroll_state, requested_at: request_time,
                        instant: !snapshot.animate_scroll })
                } else if settle_drop {
                    // The same fences as before: nothing scrolls, every move is written at its goal.
                    Some(arrange::ScrollMotion { previous: &snapshot.fences, keep_going: &keep_animation,
                        state: &mut scroll_state, requested_at: request_time, instant: true })
                } else {
                    None
                };
                let reconcile_started = Instant::now();
                let mut force_census = false;
                match arrange::reconcile_items(desktop, &mut items, &snapshot.fences, &mut ledger, &path, true, true, true, !fast, !fast,
                    &frame, snapshot.auto_arrange_desktop.then_some(snapshot.item_flow), !scroll_only, scroll_motion) {
                    Ok(report) => {
                        scroll_resume = report["write"]["animation_interrupted"].as_bool().unwrap_or(false);
                        // A written id list no longer found its icon: replace the census before the
                        // next write instead of waiting for the periodic one.
                        force_census = report["write"]["stale_identity"].as_bool().unwrap_or(false);
                        if report["write"]["motion"]["list_frames"].as_u64().unwrap_or(0) > 0 {
                            list_motion_at = Some(Instant::now());
                        }
                        if show_after_placement {
                            if let Err(e) = reveal_desktop(desktop, &items, &snapshot, &mut ledger, &path, &frame) {
                                tracing::warn!(%e, "native desktop reveal failed; reacquiring desktop");
                                view = None;
                                continue;
                            }
                            shell_visibility_pending = false;
                        } else if report["write"]["applied"].as_u64().unwrap_or(0) > 0 && !snapshot.quick_hidden
                            // Animated frames already painted what they wrote.
                            && report["write"]["animation_writes"].as_u64().unwrap_or(0) == 0
                        {
                            if scroll_only {
                                if let Some(old) = applied_snapshot.as_ref() {
                                    for (fence, previous) in snapshot.fences.iter().zip(&old.fences) {
                                        if fence.scroll_row != previous.scroll_row {
                                            desktop.repaint_region(fence.rect);
                                        }
                                    }
                                }
                            } else {
                                desktop.repaint_now();
                            }
                        }
                        applied_snapshot = Some(snapshot.clone());
                        let pass_us = pass_started.elapsed().as_micros() as u64;
                        let pre_us = reconcile_started.saturating_duration_since(pass_started).as_micros() as u64;
                        let reconcile_us = reconcile_started.elapsed().as_micros() as u64;
                        let drift = report["drift"]["items"].as_u64().unwrap_or(0);
                        let applied = report["write"]["applied"].as_u64().unwrap_or(0);
                        let animation_frames = report["write"]["animation_frames"].as_u64().unwrap_or(0);
                        let plan_us = report["write"]["plan_us"].as_u64().unwrap_or(0);
                        let select_us = report["write"]["select_us"].as_u64().unwrap_or(0);
                        tracing::debug!(drift, applied, elapsed_us = pass_us, moving, fast, "native ownership pass");
                        if fast {
                            // wait: request → pass start; pre: pass start → reconcile; motion: the
                            // animated frames (first write, write/paint/wait spreads, intervals).
                            let motion = report["write"]["motion"].to_string();
                            tracing::info!(target: "cleardesk::perf", drift, applied, moving, wait_us, enum_us, pre_us, plan_us, select_us, reconcile_us, pass_us, animation_frames, interrupted=scroll_resume, settle_drop, %motion, "fast native ownership pass");
                        } else if pass_us >= 120_000 || wait_us >= 100_000 {
                            tracing::info!(target: "cleardesk::perf", drift, applied, moving, wait_us, enum_us, pass_us, "slow native ownership pass");
                        }
                        apply_refresh_restore(&mut refresh_restore, desktop, &mut items, &snapshot, &frame, drag.is_some());
                        remember_known_pidls(&mut known_pidls, &items, &ledger);
                        parked_list = ParkedList::build(&ledger, &items);
                        let unconfirmed_parked =
                            report["write"]["unconfirmed_parked"].as_u64().unwrap_or(0);
                        if !scroll_only && !settle_drop && applied > 0 && unconfirmed_parked == 0 {
                            parked_commit_due = None;
                        }
                        if unconfirmed_parked > 0 && !snapshot.quick_hidden {
                            if let Some(list) = parked_list.as_ref()
                                && arrange::parked_indices_hold(desktop, &list.moves)
                                    .unwrap_or(false)
                            {
                                let _ = arrange::post_parked(desktop, &list.moves);
                            }
                            desktop.invalidate_all();
                            let _ = desktop.paint_within(32);
                            parked_commit_due = Some(Instant::now() + Duration::from_millis(300));
                            parking_watch.protect_for(Duration::from_millis(2000));
                            tracing::info!(
                                unconfirmed_parked,
                                "re-asserted unconfirmed parked members via ListView"
                            );
                        }
                        if frame.validate_view(desktop).is_ok()
                            && !invalidated.load(Ordering::Acquire)
                            && !refresh.load(Ordering::Acquire)
                            && !mutation.load(Ordering::Acquire)
                            && desktop.item_count().ok() == Some(items.len() as i32)
                            && snapshots.lock().unwrap().as_ref() == Some(&snapshot)
                        {
                            let taken = veil.lock().unwrap().take_active();
                            if taken.is_some() {
                                let targets = refresh_parking_members(&items, &ledger, &snapshot, true);
                                let batch: Vec<_> = targets.iter().filter_map(|(at, point)|
                                    Some((items[*at].pidl.as_ref()?, *point))).collect();
                                let posted_moves = parked_list.as_ref().map(|list| list.moves.as_slice());
                                if finish_veil_unlocked(taken, || {
                                    // While still veiled (DefView alpha = 1): commit parked positions
                                    // to IFolderView, then post LVM_SETITEMPOSITION and flush paint
                                    // BEFORE returning alpha to 255.
                                    apply_veil_parked(desktop, &frame, &batch, posted_moves, 50);
                                }, || {
                                    // Non-layered SW_HIDE fallback only: showing the list can trigger
                                    // a layout, so re-assert after ShowWindow(SW_SHOWNOACTIVATE).
                                    apply_veil_parked(desktop, &frame, &batch, posted_moves, 16);
                                }, snapshot.quick_hidden) {
                                    shell_visibility_pending = false;
                                    parked_commit_due = None;
                                    parking_watch.protect_for(Duration::from_millis(2500));
                                    tracing::info!(count = batch.len(), "desktop refresh veil lifted after member placement");
                                }
                            }
                        }
                        cached_items = Some(items);
                        parking_frame = Some((pass_revision, pass_origin));
                        sync_parked_poster(
                            &poster,
                            desktop,
                            parked_list.as_ref(),
                            cached_items.as_deref(),
                            drag.as_ref(),
                            pass_origin,
                            pass_revision,
                        );
                        // Members moved (a tab switch, an icon-flow change, startup): keep the
                        // parked ones pinned for a moment, see the guard below.
                        if !scroll_only && drift > 0
                            && ledger.entries.iter().any(|entry| entry.state.is_parked())
                        {
                            parking_watch.protect_for(Duration::from_millis(1200));
                        }
                        if let Some(path) = pending_rename.take() { if let Err(e) = desktop.begin_rename(&path) { tracing::warn!(%e, "native desktop rename failed"); } }
                    }
                    Err(e) => {
                        tracing::warn!(%e, "native ownership pass failed; reacquiring desktop");
                        view = None;
                        scroll_state.clear();
                    }
                }
                if force_census {
                    tracing::info!("a scrolled icon identity was not confirmed; desktop census replaced");
                    cached_items = None;
                    scroll_state.clear();
                }
                // A newer selection may arrive during journalling/writes. Do not clear its
                // timestamp or wait for a periodic census before applying it.
                // Never lock `veil` while holding `snapshots`.
                let veil_still_active = veil.lock().unwrap().active();
                let latest = snapshots.lock().unwrap();
                dirty = force_census
                    || scroll_resume
                    || refresh.load(Ordering::Acquire)
                    || mutation.load(Ordering::Acquire)
                    || invalidated.load(Ordering::Acquire)
                    || veil_still_active
                    || refresh_restore.is_some()
                    || latest.as_ref() != Some(&snapshot);
                if !dirty { *requested.lock().unwrap() = None; }
                drop(latest);
            }
            poster.cancel();
            let _ = listview_redraw::restore_last();
            let taken = veil.lock().unwrap().take_active();
            finish_veil_unlocked(taken, || {}, || {}, false);
            // List-moved icons get Explorer's own record before recovery reads the desktop.
            if let (Some(desktop), Some(items)) = (view.as_ref(), cached_items.as_ref())
                && scroll_state.has_uncommitted()
            {
                let moved = scroll_state.take_uncommitted();
                if let Err(e) = arrange::commit_list_moves(desktop, items, &moved) {
                    tracing::warn!(%e, "scrolled icon positions not committed at stop");
                }
            }
            // Drop any potentially stale cached COM proxy and retry with fresh desktop views so
            // transient Explorer/COM errors on exit never leave parked desktop icons off-screen.
            let mut fallback_view = view.take();
            let mut restored_ok = false;
            let mut last_report: Option<recovery::RecoveryReport> = None;
            for attempt in 0..5 {
                let fresh = desktop_view::DesktopView::acquire().ok();
                let target = fresh.as_ref().or_else(|| (attempt == 0).then_some(fallback_view.as_ref()).flatten());
                if let Some(desktop) = target {
                    let report = recovery::finish_session(&mut ledger, desktop);
                    let clean = report.is_clean();
                    last_report = Some(report);
                    if clean {
                        restored_ok = true;
                        break;
                    }
                }
                fallback_view = None;
                if attempt + 1 < 5 {
                    window::pump_messages();
                    std::thread::sleep(Duration::from_millis(80 * (attempt as u64 + 1)));
                }
            }
            if !restored_ok {
                // HWND-only fallback if COM acquisition failed completely on shutdown.
                if let Some(list) = desktop_view::desktop_list_view() {
                    let _ = listview_redraw::restore(list);
                    desktop_view::show_list_icons(list);
                }
            }
            if let Err(e) = ledger.save(&path) {
                tracing::error!(%e, "cannot save native recovery");
            }
            tracing::info!(restored_ok, report = ?last_report, "native ownership stopped");
        }).expect("start desktop ownership STA");
        Self {
            latest,
            requested_at,
            drops,
            feedback,
            sender,
            join: Some(join),
            consent,
            wake_pending,
            census_invalidated,
            refresh_pending,
            mutation_pending,
            drag_active,
            refresh_veil,
            parking_requested,
            stop_requested,
            input_revision,
            drop_poster,
        }
    }

    fn desktop_changed(&self) {
        self.drop_poster.control.discard();
        self.census_invalidated.store(true, Ordering::Release);
        if !self.wake_pending.swap(true, Ordering::AcqRel) {
            let _ = self.sender.send(Request::Reconcile);
        }
    }

    pub(super) fn desktop_refreshed(&self) {
        // Coalesce a shell event burst while the STA is busy, while still extending the sliding
        // veil deadline on multi-wave installer notifications. Unlike an ordinary file
        // notification this invalidates the COM proxy, including same-HWND rebuilds.
        let protect = self.latest.lock().unwrap().as_ref().is_some_and(|snapshot|
            !snapshot.quick_hidden && snapshot.fences.iter().any(|fence| !fence.members.is_empty()));
        if protect { begin_veil_unlocked(&self.refresh_veil); }
        if !self.refresh_pending.swap(true, Ordering::AcqRel) {
            self.desktop_changed();
        }
    }

    pub(super) fn desktop_mutated(&self) {
        // Desktop inventory changed (e.g. an installer creating a desktop shortcut): Explorer can
        // clamp all parked off-screen icons back into the visible grid as it inserts the new item.
        // Veil immediately unless a desktop drag or quick-hide is active, and wake the STA.
        let protect = !self.drag_active.load(Ordering::Acquire)
            && self.latest.lock().unwrap().as_ref().is_some_and(|snapshot| {
                !snapshot.quick_hidden
                    && snapshot.fences.iter().any(|fence| !fence.members.is_empty())
            });
        if protect {
            begin_veil_unlocked(&self.refresh_veil);
        }
        self.mutation_pending.store(true, Ordering::Release);
        self.parking_requested.store(true, Ordering::Release);
        self.desktop_changed();
    }

    pub(super) fn reassert_parking(&self) {
        if !self.parking_requested.swap(true, Ordering::AcqRel) {
            let _ = self.sender.send(Request::Park);
        }
    }

    fn send_input(&self, request: Request) {
        let revision = self.input_revision.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        match &request {
            Request::Begin { desktop_source, point } => {
                if *desktop_source {
                    self.drag_active.store(true, Ordering::Release);
                }
                self.drop_poster.control.begin(revision, *desktop_source, *point);
            }
            Request::End { point, on_desktop, .. } => self.drop_poster.control.release(*point, *on_desktop),
            Request::Stop => self.drag_active.store(false, Ordering::Release),
            _ => {}
        }
        let _ = self.sender.send(request);
    }

    fn request(&self, snapshot: Snapshot) {
        let mut latest = self.latest.lock().unwrap();
        if latest.as_ref() == Some(&snapshot) { return; }
        self.drop_poster.control.invalidate();
        *latest = Some(snapshot);
        *self.requested_at.lock().unwrap() = Some(Instant::now());
        drop(latest);
        if !self.wake_pending.swap(true, Ordering::AcqRel) {
            let _ = self.sender.send(Request::Reconcile);
        }
    }
    pub fn stop(&mut self) {
        // Signal immediate stop before waking the STA so in-flight passes abort instead of
        // re-parking icons, then join until parked members are restored on the desktop.
        self.stop_requested.store(true, Ordering::Release);
        self.drop_poster.stop();
        if let Some(join) = self.join.take() {
            self.send_input(Request::Stop);
            let _ = join.join();
        }
    }
}
impl Drop for OwnershipService {
    fn drop(&mut self) {
        self.stop();
    }
}

fn census_current(
    placement: &AtomicBool, input: &AtomicU64, input_revision: u64,
    display: &DisplayChange, display_revision: u64,
) -> bool {
    !placement.load(Ordering::Acquire) && input.load(Ordering::Acquire) == input_revision
        && display.ready(display_revision)
}

/// Maintenance may only reuse parking coordinates confirmed by a completed placement pass.
/// Reads every parked member and writes the strays through IFolderView: the fallback for when
/// no census list addresses them.
fn repair_parked(
    desktop: &desktop_view::DesktopView,
    ledger: &Ledger,
    items: &mut Vec<desktop_view::DesktopItem>,
    parking: Option<(u64, GridPoint)>,
    display: &DisplayChange,
) -> std::result::Result<usize, arrange::ParkingError> {
    let Some((revision, origin)) = parking else { return Ok(0); };
    let current = || display.ready(revision);
    let frame = arrange::PlacementFrame { areas: None, origin, still_current: &current };
    arrange::maintain_parked(desktop, ledger, items, &frame)
}

/// Puts parked members back if Explorer moved them on screen. With a census list: two reads, then
/// list moves with every index checked first. Without one (an icon came, went or was renamed since
/// the census) the fallback reads every member and writes the strays through IFolderView.
fn repark_parked(
    desktop: &desktop_view::DesktopView,
    ledger: &Ledger,
    items: &mut Vec<desktop_view::DesktopItem>,
    parking: Option<(u64, GridPoint)>,
    display: &DisplayChange,
    listed: Option<&ParkedList>,
) -> std::result::Result<Option<usize>, arrange::ParkingError> {
    let Some(list) = listed else { return repair_parked(desktop, ledger, items, parking, display).map(Some) };
    let Some((revision, origin)) = parking else { return Ok(Some(0)); };
    let current = || display.ready(revision);
    let frame = arrange::PlacementFrame { areas: None, origin, still_current: &current };
    arrange::repark_listed(desktop, &list.moves, &list.sentinels(), &frame)
}

/// Keeps desktop-folder child PIDLs across census invalidations so parked members remain
/// addressable by identity even when Explorer's item count or sort order changes mid-install.
fn remember_known_pidls(
    known: &mut HashMap<String, desktop_view::ChildPidl>,
    items: &[desktop_view::DesktopItem],
    ledger: &Ledger,
) {
    let present: HashSet<String> = items.iter().map(desktop_view::DesktopItem::key).collect();
    for item in items {
        if let Some(pidl) = &item.pidl {
            known.insert(item.key(), pidl.clone());
        }
    }
    known.retain(|key, _| {
        present.contains(key)
            || ledger
                .entries
                .iter()
                .any(|entry| entry.key.as_str() == key && entry.state != ItemState::Gone)
    });
}

fn invalidate_parked_count(desktop: &desktop_view::DesktopView, count: usize) {
    if count > 12 {
        desktop.invalidate_all();
    } else {
        desktop.invalidate_clamp_band();
    }
}

fn apply_veil_parked(
    desktop: &desktop_view::DesktopView,
    frame: &arrange::PlacementFrame<'_>,
    batch: &[(&desktop_view::ChildPidl, POINT)],
    moves: Option<&[arrange::ListMove]>,
    paint_ms: u32,
) {
    if frame.validate_view(desktop).is_err() {
        return;
    }
    let _ = position_pidls_resilient(desktop, batch);
    if let Some(moves) = moves
        && arrange::parked_indices_hold(desktop, moves).unwrap_or(false)
    {
        let _ = arrange::post_parked(desktop, moves);
    }
    invalidate_parked_count(desktop, batch.len());
    let _ = desktop.paint_within(paint_ms);
}

fn snapshot_parked_members(
    snapshot: &Snapshot,
    include_expanded: bool,
) -> HashSet<(FenceId, NativeKey)> {
    snapshot
        .fences
        .iter()
        .filter(|fence| include_expanded || fence.collapsed || fence.composited)
        .flat_map(|fence| {
            fence
                .members
                .iter()
                .map(move |name| (fence.id, NativeKey::from_parsing(name)))
        })
        .collect()
}

/// Resolves parked fence members that must remain parked under `snapshot` against any PIDL map.
fn known_parked_entries<'a, T>(
    known: &'a HashMap<String, T>,
    ledger: &Ledger,
    snapshot: &Snapshot,
    snapshot_unchanged: bool,
) -> Vec<(&'a T, POINT)> {
    let members = snapshot_parked_members(snapshot, snapshot_unchanged);
    ledger
        .entries
        .iter()
        .filter_map(|entry| {
            let fence = entry.owner.fence()?;
            if !members.contains(&(fence, entry.key.clone())) {
                return None;
            }
            let point = parked_point(&entry.state)?;
            let pidl = known.get(entry.key.as_str())?;
            Some((pidl, POINT { x: point.x, y: point.y }))
        })
        .collect()
}

fn known_parked_targets<'a>(
    known_pidls: &'a HashMap<String, desktop_view::ChildPidl>,
    ledger: &Ledger,
    snapshot: &Snapshot,
    snapshot_unchanged: bool,
) -> Vec<(&'a desktop_view::ChildPidl, POINT)> {
    known_parked_entries(known_pidls, ledger, snapshot, snapshot_unchanged)
}

/// Writes parked PIDL positions in a single COM call. If Explorer rejects the batch because one
/// cached PIDL was deleted or renamed, retries once with only the PIDLs Explorer still resolves.
fn position_pidls_resilient(
    desktop: &desktop_view::DesktopView,
    batch: &[(&desktop_view::ChildPidl, POINT)],
) -> std::result::Result<usize, arrange::ParkingError> {
    if batch.is_empty() {
        return Ok(0);
    }
    match desktop.position_pidls(batch) {
        Ok(()) => Ok(batch.len()),
        Err(err) if desktop_view::connection_lost(err.code().0) => Err(err.into()),
        Err(_) => {
            let live: Vec<_> = batch
                .iter()
                .copied()
                .filter(|(pidl, _)| desktop.pidl_positions(&[*pidl]).is_ok())
                .collect();
            if live.is_empty() {
                return Ok(0);
            }
            desktop.position_pidls(&live)?;
            Ok(live.len())
        }
    }
}

/// Index- and item-count-independent parked repair using cached `ChildPidl`s.
/// Probes up to three sentinel members first so an undisturbed desktop costs at most 3 reads.
fn repark_displaced_by_pidl(ctx: &ParkingContext<'_>) -> std::result::Result<usize, arrange::ParkingError> {
    let Some((revision, origin)) = ctx.parking else { return Ok(0); };
    let current = || ctx.display.ready(revision);
    let frame = arrange::PlacementFrame { areas: None, origin, still_current: &current };
    if frame.validate_view(ctx.desktop).is_err() {
        return Ok(0);
    }
    if ctx.desktop.item_count()?.max(0) == 0 {
        return Ok(0);
    }
    let batch = known_parked_targets(
        ctx.known_pidls,
        ctx.ledger,
        ctx.snapshot,
        ctx.snapshot_unchanged,
    );
    if batch.is_empty() {
        return Ok(0);
    }
    let sentinels = sample_indices(batch.len(), 8);
    let mut displaced = false;
    let mut checked = 0usize;
    for idx in sentinels {
        let (pidl, wanted) = batch[idx];
        if let Ok(pos) = ctx.desktop.pidl_positions(&[pidl]) {
            checked += 1;
            if pos[0].x != wanted.x || pos[0].y != wanted.y {
                displaced = true;
                break;
            }
        }
    }
    if !displaced && checked == 0 {
        for (pidl, wanted) in &batch {
            if let Ok(pos) = ctx.desktop.pidl_positions(&[*pidl]) {
                if pos[0].x != wanted.x || pos[0].y != wanted.y {
                    displaced = true;
                }
                break;
            }
        }
    }
    if !displaced || frame.validate_view(ctx.desktop).is_err() {
        return Ok(0);
    }
    let count = position_pidls_resilient(ctx.desktop, &batch)?;
    if count > 0 {
        invalidate_parked_count(ctx.desktop, count);
    }
    Ok(count)
}

fn sync_parked_poster(
    poster: &drop_poster::Control,
    desktop: &desktop_view::DesktopView,
    list: Option<&ParkedList>,
    items: Option<&[desktop_view::DesktopItem]>,
    gesture: Option<&Drag>,
    origin: GridPoint,
    revision: u64,
) {
    match list.and_then(|l| parked_plan(desktop, l, items, gesture, origin, revision)) {
        Some(plan) => poster.publish(plan),
        None => poster.discard(),
    }
}

/// Parked list moves for the independent poster. Built from the last census, so mouse-down
/// and mouse-up can arm without waiting for IFolderView.
fn parked_plan(
    desktop: &desktop_view::DesktopView,
    list: &ParkedList,
    items: Option<&[desktop_view::DesktopItem]>,
    gesture: Option<&Drag>,
    origin: GridPoint,
    revision: u64,
) -> Option<drop_poster::Plan> {
    if list.moves.is_empty() { return None; }
    let blocked = match (desktop.grid(), items) {
        (Ok(grid), Some(items)) => match gesture {
            Some(gesture) => drop_blocked_cells(gesture, items, grid, origin),
            None => items.iter().map(|item| {
                let cell = grid.cell_rect(GridPoint::new(item.position.x, item.position.y));
                GridRect::new(cell.left + origin.x, cell.top + origin.y,
                    cell.right + origin.x, cell.bottom + origin.y)
            }).collect(),
        },
        _ => Vec::new(),
    };
    Some(drop_poster::Plan {
        list: desktop.list_view().0 as isize,
        targets: list.moves.iter().map(|m| (m.index, m.point)).collect(),
        count: list.count,
        origin,
        display_revision: revision,
        blocked,
    })
}

/// Cells the UI must not treat as a position-only drop (folders, Recycle Bin, other icons).
/// Convert once on the STA; mouse-up then needs no COM or ownership-worker round trip.
fn drop_blocked_cells(
    gesture: &Drag,
    items: &[desktop_view::DesktopItem],
    grid: Grid,
    origin: GridPoint,
) -> Vec<GridRect> {
    let pressed = GridPoint::new(gesture.start.x - origin.x, gesture.start.y - origin.y);
    items.iter().filter_map(|item| {
        let cell = grid.cell_rect(GridPoint::new(item.position.x, item.position.y));
        let dragged = gesture.selected.contains(&item.key()) || cell.contains(pressed);
        (!dragged).then_some(GridRect::new(cell.left + origin.x, cell.top + origin.y,
            cell.right + origin.x, cell.bottom + origin.y))
    }).collect()
}

fn invalidate_for_origin_change(
    cached_origin: &mut Option<GridPoint>,
    origin: GridPoint,
    cached_items: &mut Option<Vec<desktop_view::DesktopItem>>,
) -> bool {
    if *cached_origin == Some(origin) { return false; }
    *cached_origin = Some(origin);
    *cached_items = None;
    true
}

fn invalidate_for_display_change(
    cached_areas: &mut Vec<pecofence_core::geometry::WorkArea>,
    areas: &[pecofence_core::geometry::WorkArea],
    cached_items: &mut Option<Vec<desktop_view::DesktopItem>>,
) -> bool {
    if cached_areas == areas { return false; }
    *cached_areas = areas.to_vec();
    *cached_items = None;
    true
}

/// Refresh invalidation depends on the event, never on HWND, count or membership changes.
/// `T` is the STA's COM view; keeping this state transition separate also permits testing it
/// without acquiring or changing the user's desktop.
fn invalidate_refreshed_desktop<T>(
    refresh: &AtomicBool,
    view: &mut Option<T>,
    cached_items: &mut Option<Vec<desktop_view::DesktopItem>>,
    last_census: &mut Option<Instant>,
) -> Option<Vec<desktop_view::DesktopItem>> {
    if !refresh.swap(false, Ordering::AcqRel) { return None; }
    *view = None;
    *last_census = None;
    Some(cached_items.take().unwrap_or_default())
}

/// Keep the census from before Explorer rebuilt the list. A later empty or overlapping
/// snapshot must not replace it: those are the positions F5 has to put back.
fn remember_pre_refresh_census(
    stored: &mut Option<Vec<desktop_view::DesktopItem>>,
    previous: Option<Vec<desktop_view::DesktopItem>>,
) {
    if stored.is_some() {
        return;
    }
    if let Some(items) = previous {
        if !items.is_empty() {
            *stored = Some(items);
        }
    }
}

fn filter_displaced_parked(
    items: &[desktop_view::DesktopItem],
    ledger: &Ledger,
    snapshot_members: Option<&HashSet<(FenceId, NativeKey)>>,
) -> Vec<(String, POINT)> {
    let parked: HashMap<_, _> = ledger
        .entries
        .iter()
        .filter_map(|entry| {
            let fence = entry.owner.fence()?;
            if let Some(members) = snapshot_members
                && !members.contains(&(fence, entry.key.clone()))
            {
                return None;
            }
            let point = parked_point(&entry.state)?;
            Some((entry.key.as_str(), point))
        })
        .collect();
    items
        .iter()
        .filter_map(|item| {
            let point = parked.get(item.key().as_str())?;
            (item.position.x != point.x || item.position.y != point.y)
                .then(|| (item.parsing.clone(), POINT { x: point.x, y: point.y }))
        })
        .collect()
}

/// Source-census offsets and journalled points, never refreshed ListView indices. A member
/// released or expanded since the old snapshot must not be parked by a refresh repair.
fn refresh_parking_members(
    previous: &[desktop_view::DesktopItem],
    ledger: &Ledger,
    snapshot: &Snapshot,
    snapshot_unchanged: bool,
) -> Vec<(usize, POINT)> {
    let members = snapshot_parked_members(snapshot, snapshot_unchanged);
    previous.iter().enumerate().filter_map(|(at, item)| {
        let entry = ledger.entry(&NativeKey::from_parsing(&item.parsing))?;
        let fence = entry.owner.fence()?;
        if !members.contains(&(fence, entry.key.clone())) { return None; }
        let point = parked_point(&entry.state)?;
        Some((at, POINT { x: point.x, y: point.y }))
    }).collect()
}

fn displaced_parked_members(
    items: &[desktop_view::DesktopItem],
    ledger: &Ledger,
    snapshot: &Snapshot,
    snapshot_unchanged: bool,
) -> Vec<(String, POINT)> {
    let members = (!snapshot_unchanged).then(|| snapshot_parked_members(snapshot, false));
    filter_displaced_parked(items, ledger, members.as_ref())
}

/// Ungrouped icons Explorer auto-arranged during F5. Fence members are placed by reconcile;
/// parked coordinates are not desktop layout.
fn loose_positions_to_restore(
    previous: &[desktop_view::DesktopItem],
    current: &[desktop_view::DesktopItem],
    members: &HashSet<String>,
    auto_arrange_desktop: bool,
) -> Vec<(String, POINT)> {
    if auto_arrange_desktop || previous.is_empty() {
        return Vec::new();
    }
    let owned: HashSet<String> = members
        .iter()
        .map(|name| NativeKey::from_parsing(name).as_str().to_owned())
        .collect();
    let now: HashMap<String, POINT> = current
        .iter()
        .map(|item| (item.key(), item.position))
        .collect();
    let mut restored = Vec::new();
    for item in previous {
        let key = item.key();
        if owned.contains(&key) || item.position.x >= pecofence_core::grid::PARKING_X {
            continue;
        }
        let Some(&here) = now.get(&key) else { continue };
        if here == item.position {
            continue;
        }
        restored.push((item.parsing.clone(), item.position));
    }
    restored
}

enum PlacedOutcome {
    Listed,
    Placed(pecofence_platform::desktop_view::PlaceReport),
    Invalid,
}

fn move_listed_or_place(
    desktop: &desktop_view::DesktopView,
    batch: &[(String, POINT)],
    items: &mut Vec<desktop_view::DesktopItem>,
    frame: &arrange::PlacementFrame<'_>,
    kind: &str,
) -> PlacedOutcome {
    if frame.validate_view(desktop).is_err() {
        return PlacedOutcome::Invalid;
    }
    match arrange::move_listed(desktop, batch, items) {
        Ok(true) => return PlacedOutcome::Listed,
        Ok(false) => {}
        Err(e) => tracing::debug!(%e, "list {kind} unavailable; writing through IFolderView"),
    }
    if frame.validate_view(desktop).is_err() {
        return PlacedOutcome::Invalid;
    }
    let result = frame.place_items(desktop, batch, items, false);
    for (name, point, ok) in &result.applied {
        if !ok {
            continue;
        }
        let key = NativeKey::from_parsing(name);
        if let Some(item) = items.iter_mut().find(|item| item.key() == key.as_str()) {
            item.position = *point;
        }
    }
    PlacedOutcome::Placed(result)
}

/// Write ungrouped icons back to the pre-refresh census. List-view posts first; IFolderView
/// is the fallback when an index/id list is missing after the rebuild.
fn restore_loose_icons(
    desktop: &desktop_view::DesktopView,
    items: &mut Vec<desktop_view::DesktopItem>,
    batch: &[(String, POINT)],
    frame: &arrange::PlacementFrame<'_>,
) -> bool {
    if batch.is_empty() {
        return true;
    }
    match move_listed_or_place(desktop, batch, items, frame, "restore") {
        PlacedOutcome::Listed => {
            tracing::info!(
                count = batch.len(),
                listed = true,
                "loose desktop icons restored after shell refresh"
            );
            true
        }
        PlacedOutcome::Invalid => false,
        PlacedOutcome::Placed(result) => {
            if frame.validate_view(desktop).is_err() {
                return false;
            }
            let applied = result.applied.iter().filter(|(_, _, ok)| *ok).count();
            if applied > 0 {
                tracing::info!(
                    count = applied,
                    listed = false,
                    "loose desktop icons restored after shell refresh"
                );
            }
            applied == batch.len() && result.error.is_none() && result.missing.is_empty()
        }
    }
}

fn apply_refresh_restore(
    restore: &mut Option<Vec<desktop_view::DesktopItem>>,
    desktop: &desktop_view::DesktopView,
    items: &mut Vec<desktop_view::DesktopItem>,
    snapshot: &Snapshot,
    frame: &arrange::PlacementFrame<'_>,
    dragging: bool,
) {
    let Some(previous) = restore.as_ref() else { return };
    let members: HashSet<String> = snapshot
        .fences
        .iter()
        .flat_map(|fence| fence.members.iter().cloned())
        .collect();
    let batch = loose_positions_to_restore(previous, items, &members, snapshot.auto_arrange_desktop);
    if snapshot.auto_arrange_desktop || batch.is_empty() {
        *restore = None;
        return;
    }
    if dragging {
        return;
    }
    if restore_loose_icons(desktop, items, &batch, frame) {
        *restore = None;
        desktop.repaint_now();
    }
}

fn census_due(last_census: Option<Instant>, now: Instant) -> bool {
    last_census.is_none_or(|at| now.duration_since(at) >= CENSUS_INTERVAL)
}

/// What the worker does about quick hide on this pass.
#[derive(Debug, PartialEq, Eq)]
enum QuickHide {
    /// Journal the hide (when it is new) and hide or veil the icons.
    Hide,
    /// Lift the veil now, before any census: the list never went away.
    Show,
    Keep,
}

/// * wanted: quick hide is on.
/// * journaled: the ledger records the icons as hidden.
/// * view_changed: a new desktop view (or display) that has been neither hidden nor shown yet.
/// * exposed, veiled: read Explorer's windows, so they are asked only when they decide.
fn quick_hide_step(
    wanted: bool, journaled: bool, view_changed: bool,
    exposed: impl FnOnce() -> bool, veiled: impl FnOnce() -> bool,
) -> QuickHide {
    if wanted {
        if !journaled || view_changed || exposed() { QuickHide::Hide } else { QuickHide::Keep }
    } else if journaled && !view_changed && veiled() {
        QuickHide::Show
    } else {
        // A hidden list or a new view is shown after placement (`reveal_desktop`).
        QuickHide::Keep
    }
}

/// Reassert only current fence members, using the positions just reconciled while hidden.
/// Showing a hidden Explorer list can reflow it without changing the cached coordinates. Waiting
/// for the next census would expose that intermediate layout and then jump two seconds later.
/// A veiled list never went away; `QuickHide::Show` lifts its veil without any of this.
fn reveal_targets(items: &[desktop_view::DesktopItem], snapshot: &Snapshot, ledger: &Ledger) -> Vec<(String, POINT)> {
    let members: HashSet<_> = snapshot.fences.iter().flat_map(|f| &f.members)
        .map(|name| NativeKey::from_parsing(name)).collect();
    items.iter().filter(|item| {
        let key = NativeKey::from_parsing(&item.parsing);
        members.contains(&key) && ledger.entry(&key).is_some_and(|e| e.owner.fence().is_some())
    }).map(|item| (item.parsing.clone(), item.position)).collect()
}

fn reveal_desktop(
    desktop: &desktop_view::DesktopView, items: &[desktop_view::DesktopItem], snapshot: &Snapshot,
    ledger: &mut Ledger, path: &std::path::Path,
    frame: &arrange::PlacementFrame<'_>,
) -> std::result::Result<(), String> {
    frame.validate_view(desktop)?;
    let targets = reveal_targets(items, snapshot, ledger);
    desktop.show_icons();
    frame.validate_view(desktop)?;
    let placed = frame.place_items(desktop, &targets, items, false);
    if let Some(error) = placed.error { return Err(error); }
    frame.validate_view(desktop)?;
    if placed.applied.len() != targets.len() || !placed.missing.is_empty() {
        return Err("desktop reveal needs a fresh member census".into());
    }
    desktop.repaint_now();
    // Clear the recovery journal only after visibility and placement have been applied.
    ledger.quick_hidden = false;
    ledger.save(path).map_err(|e| e.to_string())
}

fn empty_census_has_live_members(snapshot: &Snapshot, ledger: &Ledger) -> bool {
    snapshot.fences.iter().flat_map(|f| &f.members)
        .chain(ledger.entries.iter().filter(|e| e.state != ItemState::Gone).map(|e| &e.parsing))
        .any(|name| !NativeKey::from_parsing(name).is_namespace() && std::path::Path::new(name).exists())
}

/// True when the cached census still names every fence member and the view has not gained or
/// lost an icon. A rename or a new file fails the check and takes the full enumeration.
fn cache_covers(
    desktop: &desktop_view::DesktopView,
    items: Option<&[desktop_view::DesktopItem]>,
    snapshot: &Snapshot,
) -> bool {
    let Some(items) = items else { return false };
    if items.is_empty() { return false; }
    let Ok(count) = desktop.item_count() else { return false };
    if count.max(0) as usize != items.len() { return false; }
    let have: HashSet<String> = items.iter().map(|item| item.key()).collect();
    snapshot.fences.iter().flat_map(|fence| fence.members.iter()).all(|name| {
        have.contains(NativeKey::from_parsing(name).as_str())
    })
}

/// How far Explorer is with a drop of desktop icons, read from the dragged icons alone.
enum DropProbe {
    /// Every icon's position, the dragged ones read now: Explorer has moved at least one.
    Moved(HashMap<String, POINT>),
    /// The dragged icons are still on their pressed points.
    Unchanged,
    /// The census cannot read them by their id lists: the caller reads every icon.
    Unknown,
}

/// Reads the dragged (selected) icons by their census id lists: a few cross-process calls instead
/// of every icon on the desktop. The other icons keep their census points. Right after a drop
/// Explorer's layout can still show parked members on screen; they are not obstacles for a snap.
fn drop_probe(
    desktop: &desktop_view::DesktopView,
    items: Option<&[desktop_view::DesktopItem]>,
    gesture: &Drag,
) -> DropProbe {
    let (Some(items), Some(before)) = (items, gesture.before.as_ref()) else { return DropProbe::Unknown };
    if gesture.selected.is_empty() { return DropProbe::Unknown; }
    let dragged: Vec<&desktop_view::DesktopItem> = items.iter()
        .filter(|item| gesture.selected.contains(&item.key())).collect();
    if dragged.len() != gesture.selected.len() { return DropProbe::Unknown; }
    let Some(pidls) = dragged.iter().map(|item| item.pidl.as_ref()).collect::<Option<Vec<_>>>() else {
        return DropProbe::Unknown;
    };
    // A list that names no icon any more (dropped into a folder, renamed) fails here.
    let Ok(now) = desktop.pidl_positions(&pidls) else { return DropProbe::Unknown };
    let moved = dragged.iter().zip(&now).any(|(item, point)| {
        before.get(&item.parsing).or_else(|| before.get(&item.key())).is_some_and(|was| was != point)
    });
    if !moved { return DropProbe::Unchanged; }
    let mut current: HashMap<String, POINT> = items.iter().map(|item| (item.key(), item.position)).collect();
    for (item, point) in dragged.iter().zip(now) { current.insert(item.key(), point); }
    DropProbe::Moved(current)
}

/// Snap icons that are not fence members onto the work-area grid. Members are placed by the
/// reconcile that follows the drop, so snapping them here would only move them twice.
fn snap_open_desktop(
    desktop: &desktop_view::DesktopView,
    snapshot: &Snapshot,
    moved: &[String],
    after: &HashMap<String, GridPoint>,
    items: Option<&mut Vec<desktop_view::DesktopItem>>,
    frame: &arrange::PlacementFrame<'_>,
) {
    if frame.validate_view(desktop).is_err() { return; }
    let Some(items) = items else { return };
    let members: HashSet<String> = snapshot
        .fences
        .iter()
        .flat_map(|fence| fence.members.iter())
        .map(|name| NativeKey::from_parsing(name).as_str().to_owned())
        .collect();
    let drops: Vec<(String, GridPoint)> = moved
        .iter()
        .filter(|key| !members.contains(key.as_str()))
        .filter_map(|key| after.get(key).map(|point| ((*key).clone(), *point)))
        .collect();
    if drops.is_empty() { return; }
    let Ok(grid) = desktop.grid() else { return };
    let origin = frame.origin;
    let areas: Vec<_> = snapshot.work_areas.iter().map(|work| GridRect::new(
        work.left - origin.x,
        work.top - origin.y,
        work.right - origin.x,
        work.bottom - origin.y,
    )).collect();
    let blocked: Vec<GridRect> = snapshot
        .fences
        .iter()
        .filter(|fence| !fence.collapsed)
        .map(|fence| GridRect::new(
            fence.rect.left - origin.x,
            fence.rect.top - origin.y,
            fence.rect.right - origin.x,
            fence.rect.bottom - origin.y,
        ))
        .collect();
    let dropping: HashSet<&str> = drops.iter().map(|(key, _)| key.as_str()).collect();
    let others: Vec<GridPoint> = after
        .iter()
        .filter(|(key, _)| !dropping.contains(key.as_str()))
        .map(|(_, point)| *point)
        .collect();
    let snapped = pecofence_core::native_scope::snap_dropped_icons(grid, &areas, &blocked, &drops, &others);
    if snapped.is_empty() { return; }
    let batch: Vec<(String, POINT)> = snapped
        .iter()
        .map(|(name, point)| (name.clone(), POINT { x: point.x, y: point.y }))
        .collect();
    match move_listed_or_place(desktop, &batch, items, frame, "snap") {
        PlacedOutcome::Listed => {
            tracing::info!(count = batch.len(), listed = true, "dropped desktop icons snapped to the grid");
        }
        PlacedOutcome::Invalid => {}
        PlacedOutcome::Placed(result) => {
            if frame.validate_view(desktop).is_ok() && !result.applied.is_empty() {
                tracing::info!(count = result.applied.len(), "dropped desktop icons snapped to the grid");
            }
        }
    }
}

fn remember_manual_drop(
    desktop: &desktop_view::DesktopView,
    fence: &arrange::FenceSpec,
    moved: &[String],
    positions: &HashMap<String, GridPoint>,
    ledger: &mut Ledger,
    path: &std::path::Path,
    frame: &arrange::PlacementFrame<'_>,
) {
    if frame.validate_view(desktop).is_err() { return; }
    if fence.auto_arrange { return; }
    let Ok(grid) = desktop.grid() else { return };
    let origin = frame.origin;
    let mut changed = false;
    for name in moved {
        let Some(point) = positions.get(name) else { continue };
        let entry = ledger.observe(name, "");
        entry.fence_position = Some(pecofence_core::ownership::FencePosition {
            fence: fence.id,
            offset: GridPoint::new(
                point.x + origin.x - fence.content.left,
                (point.y + origin.y - fence.content.top).clamp(0, (fence.content.height() - grid.cell[1]).max(0))
                    + fence.scroll_row as i32 * grid.cell[1],
            ),
        });
        changed = true;
    }
    if changed && frame.validate_view(desktop).is_ok() && let Err(e) = ledger.save(path) {
        tracing::warn!(%e, "cannot save manual icon positions");
    }
}

fn drop_index(
    fences: &[arrange::FenceSpec],
    id: FenceId,
    point: POINT,
    view: &desktop_view::DesktopView,
) -> Option<usize> {
    let f = fences.iter().find(|f| f.id == id)?;
    if !f.auto_arrange { return None; }
    let spacing = view.spacing()?;
    let grid = Grid::new(spacing.x, spacing.y).with_flow(f.flow);
    let slot = grid
        .slot_at(f.content, GridPoint::new(point.x, point.y))
        .unwrap_or(0);
    Some((f.scroll_row * grid.fit(f.content).0 + slot) as usize)
}

fn plan_desktop_returns(
    pending: &[(String, [i32; 2])],
    positions: &HashMap<String, GridPoint>,
    grid: Grid,
    areas: &[GridRect],
    blocked: &[GridRect],
    origin: GridPoint,
) -> std::result::Result<Vec<(String, GridPoint)>, String> {
    if areas.is_empty() { return Err("no desktop work area available".into()); }
    let names: HashSet<_> = pending.iter().map(|(name, _)| NativeKey::from_parsing(name)).collect();
    let mut taken: Vec<_> = positions.iter().filter(|(name, _)| !names.contains(&NativeKey::from_parsing(name)))
        .map(|(_, point)| *point).collect();
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    let mut latest: Vec<_> = pending.iter().rev().filter(|(name, _)| seen.insert(NativeKey::from_parsing(name))).collect();
    latest.reverse();
    for (name, point) in latest {
        if !positions.contains_key(NativeKey::from_parsing(name).as_str()) { continue; }
        let wanted = GridPoint::new(point[0] - origin.x, point[1] - origin.y);
        let cell = grid.cell_rect(wanted);
        let fits = areas.iter().any(|area| cell.left >= area.left && cell.top >= area.top
            && cell.right <= area.right && cell.bottom <= area.bottom);
        let free = if fits && !blocked.iter().any(|area| area.overlaps(cell))
            && !grid.occupied(wanted, &taken)
        {
            wanted
        } else {
            grid.first_free_in_areas(areas, blocked, &taken).ok_or("no free desktop cell")?
        };
        taken.push(free);
        targets.push((name.clone(), free));
    }
    Ok(targets)
}

fn requeue_desktop_returns(waiting: &mut Vec<(String, [i32; 2])>, failed: Vec<(String, [i32; 2])>) {
    let newer: HashSet<_> = waiting.iter().map(|(name, _)| NativeKey::from_parsing(name)).collect();
    let mut combined: Vec<_> = failed.into_iter().filter(|(name, _)| !newer.contains(&NativeKey::from_parsing(name))).collect();
    combined.append(waiting);
    *waiting = combined;
}

fn journal_desktop_returns(
    ledger: &Ledger, targets: &[(String, GridPoint)], origin: GridPoint, display: &DisplayStamp,
) -> std::result::Result<Ledger, String> {
    let mut planned = ledger.clone();
    for (name, point) in targets {
        let location = DesktopPosition::capture_client(*point, origin, display)
            .ok_or("desktop return target has no valid screen provenance")?;
        let entry = planned.observe(name, "");
        entry.owner = Owner::Desktop;
        entry.state = ItemState::Restoring { target: pecofence_core::ownership::RestoreTarget::Point(*point) };
        entry.restore_location = Some(location);
    }
    Ok(planned)
}

fn confirm_desktop_returns(ledger: &Ledger, applied: &[(String, POINT, bool)]) -> (Ledger, usize) {
    let mut confirmed = ledger.clone();
    let mut count = 0;
    for (name, point, ok) in applied {
        if !ok { continue; }
        let Some(entry) = confirmed.entry_mut(&NativeKey::from_parsing(name)) else { continue; };
        if !matches!(&entry.state, ItemState::Restoring { target: pecofence_core::ownership::RestoreTarget::Point(wanted) }
            if wanted.x == point.x && wanted.y == point.y) { continue; }
        let updated = entry.updated + 1;
        if pecofence_core::ownership::apply(entry, pecofence_core::ownership::Event::Restored, updated).is_ok() { count += 1; }
    }
    (confirmed, count)
}

fn return_positions(
    view: &desktop_view::DesktopView,
    pending: &[(String, [i32; 2])],
    fences: &[arrange::FenceSpec],
    ledger: &mut Ledger,
    path: &Path,
    items: &mut Vec<desktop_view::DesktopItem>,
    frame: &arrange::PlacementFrame<'_>,
) -> std::result::Result<(), String> {
    frame.validate_view(view)?;
    let origin = frame.origin;
    let work_areas = frame.areas.ok_or("desktop return needs current work areas")?;
    let display = DisplayStamp::from_work_areas(work_areas);
    let areas: Vec<_> = work_areas.iter().map(|area| GridRect::new(
        area.left - origin.x, area.top - origin.y, area.right - origin.x, area.bottom - origin.y,
    )).collect();
    let grid = view.grid().map_err(|error| error.to_string())?;
    let positions: HashMap<_, _> = items.iter().map(|item|
        (item.key(), GridPoint::new(item.position.x, item.position.y))).collect();
    let blocked: Vec<_> = fences
        .iter()
        .filter(|f| !f.collapsed)
        .map(|f| {
            GridRect::new(
                f.rect.left - origin.x,
                f.rect.top - origin.y,
                f.rect.right - origin.x,
                f.rect.bottom - origin.y,
            )
        })
        .collect();
    let targets = plan_desktop_returns(pending, &positions, grid, &areas, &blocked, origin)?;
    if targets.is_empty() { return Ok(()); }
    let planned = journal_desktop_returns(ledger, &targets, origin, &display)?;
    planned.save(path).map_err(|error| error.to_string())?;
    *ledger = planned;
    let batch: Vec<_> = targets.iter().map(|(name, point)| (name.clone(), POINT { x: point.x, y: point.y })).collect();
    frame.validate_view(view)?;
    let placed = frame.place_items(view, &batch, items, true);
    if let Some(error) = placed.error { return Err(error); }
    frame.validate_view(view)?;
    let (confirmed, count) = confirm_desktop_returns(ledger, &placed.applied);
    if count > 0 {
        confirmed.save(path).map_err(|error| error.to_string())?;
        *ledger = confirmed;
    }
    if count != batch.len() || !placed.missing.is_empty() {
        return Err("desktop return needs a fresh census to confirm every item".into());
    }
    let applied: HashMap<_, _> = placed.applied.iter().map(|(name, point, _)| (NativeKey::from_parsing(name), *point)).collect();
    for item in items {
        if let Some(point) = applied.get(&NativeKey::from_parsing(&item.parsing)) { item.position = *point; }
    }
    Ok(())
}

impl App {
    pub(super) fn invalidate_native_census(&self) {
        if let Some(service) = &self.ownership {
            service.desktop_changed();
        }
    }

    pub(super) fn native_rename(&self, path: String) {
        if let Some(service) = &self.ownership {
            let _ = service.sender.send(Request::Rename(path));
        }
    }
    #[cfg(debug_assertions)]
    pub(super) fn test_native_drag(&self, from: FenceId, to: Option<FenceId>, count: usize) {
        let Some(source) = self.state.fence(from) else {
            return;
        };
        let names: Vec<_> = self
            .state
            .items_of(source)
            .into_iter()
            .take(count)
            .filter_map(|i| i.path().map(str::to_owned))
            .collect();
        let point = to
            .and_then(|id| self.native_specs().into_iter().find(|s| s.id == id))
            .map(|s| POINT {
                x: s.content.left + 20,
                y: s.content.top + 20,
            })
            .unwrap_or(POINT { x: 32, y: 960 });
        if let Some(service) = &self.ownership {
            let _ = service.sender.send(Request::TestDrag {
                names,
                point,
                target: to,
            });
        }
    }
    /// The mouse hook exists whenever native ownership is parking or placing icons, or
    /// auto-arranging desktop icons (Dock mode still parks fence members off-screen).
    pub(super) fn sync_native_hook(&mut self) {
        let needed = should_install_native_hook(
            self.ownership.is_some(),
            !self.native_specs().is_empty(),
            self.state.config.settings.desktop_dock_mode,
            self.state.config.settings.auto_arrange_desktop,
        );
        if needed {
            if self.native_hook.is_none() {
                self.native_hook = pecofence_platform::input_hook::install(
                    self.control.hwnd(),
                    WM_NATIVE_MOUSE,
                );
            }
        } else {
            self.native_hook.take();
        }
    }

    pub(super) fn stop_native_ownership(&mut self) {
        self.native_hook.take();
        self.watchers.clear();
        self._shell_watch = None;
        self.ownership.take();
    }
    pub(super) fn return_items_to_desktop(&mut self, items: &[ItemId], at: (i32, i32)) {
        let Some(inbox) = self.state.inbox_id() else {
            return;
        };
        let names: Vec<_> = items
            .iter()
            .filter_map(|id| self.state.item(*id)?.path().map(str::to_owned))
            .collect();
        let queued = !names.is_empty();
        self.state.move_items(items, inbox);
        if let Some(service) = &self.ownership {
            service.drops.lock().unwrap().extend(
                names
                    .into_iter()
                    .enumerate()
                    .map(|(i, name)| (name, [at.0 + i as i32 * self.native_spacing[0], at.1])),
            );
        }
        self.refresh_all();
        self.schedule_save();
        // Returning an already-loose item may leave the ownership snapshot unchanged.
        if queued && let Some(service) = &self.ownership
            && !service.wake_pending.swap(true, Ordering::AcqRel)
        {
            let _ = service.sender.send(Request::Reconcile);
        }
    }

    pub(super) fn native_specs(&self) -> Vec<arrange::FenceSpec> {
        let mut specs = arrange::config_fences(
            &self.state.config,
            self.state.layout,
            &self.state.work_areas,
            40.0,
        );
        if self.state.config.settings.desktop_dock_mode {
            // The Dock replaces the fence renderer; keep original Explorer members parked.
            for spec in &mut specs {
                spec.collapsed = true;
                spec.composited = true;
            }
            return specs;
        }
        // A failed or absent host cannot display replacements for parked originals.
        specs.retain(|spec| self.window_for(spec.id).is_some());
        let size_move = self.ctx.behavior.size_move.borrow();
        let custom_drag = self.fences.values().any(FenceWindow::is_dragging);
        for spec in &mut specs {
            spec.composited = self.composited_fences();
            if let Some(w) = self.window_for(spec.id) {
                let r = w.rect();
                spec.moving = custom_drag || size_move.as_ref().is_some_and(|m| m.moving
                    && (m.hwnd == w.hwnd() || m.group.contains(&w.hwnd())));
                spec.rect = GridRect::new(r.left, r.top, r.right, r.bottom);
                if let Some((content, row, _)) = w.native_layout() {
                    spec.content =
                        GridRect::new(content.left, content.top, content.right, content.bottom);
                    spec.scroll_row = row;
                }
                spec.collapsed = self.state.active_tab_of(self.state.host_of(spec.id)) != spec.id
                    || (w.is_rolled() && !w.is_peeking());
            }
        }
        specs
    }

    pub(super) fn request_ownership(&self) {
        self.publish_desktop_dock();
        let Some(service) = &self.ownership else {
            return;
        };
        let quick_hidden = self
            .anchor
            .borrow()
            .as_ref()
            .is_some_and(|a| a.fences_hidden());
        service.request(Snapshot {
            fences: self.native_specs(),
            work_areas: self.state.work_areas.clone(),
            quick_hidden,
            snap_dropped_icons: !self.state.config.settings.desktop_dock_mode
                && self.state.config.settings.snap_dropped_icons,
            auto_arrange_desktop: !self.state.config.settings.desktop_dock_mode
                && self.state.config.settings.auto_arrange_desktop,
            item_flow: self.state.config.settings.item_flow,
            animate_scroll: self.ctx.motion.enabled(),
        });
    }

    pub(super) fn on_native_mouse(&mut self, event: input_hook::MouseEvent) {
        match event {
            input_hook::MouseEvent::LeftDown(point) => {
                // Even a fence-title press ends the previous drop burst; it has no Begin below.
                if let Some(service) = &self.ownership { service.drop_poster.control.cancel(); }
                let under = desktop::window_from_point(point.x, point.y);
                let root = desktop::root_ancestor(under);
                if self
                        .fences
                        .values()
                        .any(|w| w.hwnd() == under || w.hwnd() == root)
                {
                    return;
                }
                let source = desktop::class_name(under) == "SysListView32"
                    && matches!(desktop::class_name(root).as_str(), "Progman" | "WorkerW");
                if let Some(service) = &self.ownership
                    && (source || !self.state.config.settings.desktop_dock_mode)
                {
                    service.send_input(Request::Begin {
                        point,
                        desktop_source: source,
                    });
                }
            }
            input_hook::MouseEvent::DragStarted(point) => {
                if let Some(service) = &self.ownership {
                    service.drop_poster.control.begin_drag(point);
                }
            }
            input_hook::MouseEvent::LeftUp(point) => {
                let under = desktop::window_from_point(point.x, point.y);
                let root = desktop::root_ancestor(under);
                let on_desktop = (matches!(
                    desktop::class_name(under).as_str(),
                    "SysListView32" | "SHELLDLL_DefView" | "Progman" | "WorkerW"
                ) && matches!(
                    desktop::class_name(root).as_str(),
                    "Progman" | "WorkerW"
                )) || self.fences.values().any(|w| w.hwnd() == root);
                let target = if self.state.config.settings.desktop_dock_mode {
                    None
                } else {
                    self.native_specs()
                        .iter()
                        .find(|f| {
                            self.state.active_tab_of(self.state.host_of(f.id)) == f.id
                                && self.window_for(f.id).is_some_and(|w| desktop::is_visible(w.hwnd()))
                                && f.rect.contains(GridPoint::new(point.x, point.y))
                        })
                        .map(|f| f.id)
                };
                if let Some(service) = &self.ownership
                    && (on_desktop
                        || !self.state.config.settings.desktop_dock_mode
                        || service.drag_active.load(Ordering::Acquire))
                {
                    service.send_input(Request::End {
                        point,
                        on_desktop,
                        target,
                    });
                }
            }
            input_hook::MouseEvent::Wheel { point, delta } => {
                if !input_hook::wheel_is_captured(point) {
                    return;
                }
                let under = desktop::window_from_point(point.x, point.y);
                let root = desktop::root_ancestor(under);
                if desktop::class_name(under) != "SysListView32"
                    && !self.fences.values().any(|w| w.hwnd() == root)
                {
                    return;
                }
                for w in self.fences.values() {
                    if let Some((r, _, overflow)) = w.native_layout() {
                        if overflow
                            && point.x >= r.left
                            && point.x < r.right
                            && point.y >= r.top
                            && point.y < r.bottom
                        {
                            w.native_wheel(delta);
                            break;
                        }
                    }
                }
            }
        }
    }

    pub(super) fn poll_ownership(&mut self) {
        let Some(service) = &self.ownership else {
            return;
        };
        let (changes, spacing, removed_hidden) = {
            let mut f = service.feedback.lock().unwrap();
            (
                std::mem::take(&mut f.changes),
                f.spacing,
                std::mem::take(&mut f.removed_hidden),
            )
        };
        let spacing_changed = spacing.is_some_and(|s| s != self.native_spacing);
        let consent_state = service.consent.load(Ordering::Acquire);
        let has_visible_virtual = consent_state == 3
            && self.fences.iter().any(|(id, w)| {
                desktop::is_visible(w.hwnd())
                    && self
                        .state
                        .fence(self.state.active_tab_of(*id))
                        .is_some_and(|f| f.kind == FenceKind::Virtual)
            });
        // Fast no-op path on periodic timer ticks when nothing changed: avoids rebuilding
        // native specs and cloning/sorting all Dock items every tick while idle.
        if changes.is_empty()
            && !spacing_changed
            && removed_hidden == 0
            && consent_state != 1
            && !has_visible_virtual
        {
            return;
        }
        if removed_hidden > 0 {
            if let Some(tray) = &self.tray {
                tray.show_info("ClearDesk", &format!("有 {removed_hidden} 个处于收起或滚动隐藏状态的桌面项已被移走或删除，请在目标文件夹或回收站检查。"), false);
            }
        }
        if let Some(spacing) = spacing
            && spacing != self.native_spacing
        {
            self.native_spacing = spacing;
            for w in self.fences.values() {
                w.set_native_spacing(spacing);
            }
        }
        let mut approved_now = false;
        if consent_state == 1 {
            let yes = window::confirm(
                self.control.hwnd(),
                "原生分区需要暂时关闭桌面的“自动排列图标”和“将图标与网格对齐”。退出 ClearDesk 时会恢复原设置。是否允许？",
                "ClearDesk 原生分区",
            );
            service
                .consent
                .store(if yes { 2 } else { 3 }, Ordering::Release);
            approved_now = yes;
        }
        let declined = service.consent.load(Ordering::Acquire) == 3;
        if declined {
            for (id, w) in &self.fences {
                if self
                    .state
                    .fence(self.state.active_tab_of(*id))
                    .is_some_and(|f| f.kind == FenceKind::Virtual)
                {
                    w.hide();
                }
            }
        }
        let resume = !changes.is_empty();
        if resume {
            // Re-listing the desktop is only needed for a file ClearDesk does not know yet; a
            // dragged desktop icon is known, and the placement waited for this listing.
            if changes.iter().any(|change| !self.state.config.items.values().any(|item|
                item.path().is_some_and(|p| NativeKey::from_parsing(p) == NativeKey::from_parsing(&change.parsing))))
            {
                self.sync_desktop_if_available("native drop");
            }
            let inbox = self.state.inbox_id();
            let mut grouped: HashMap<(FenceId, Option<usize>), Vec<ItemId>> = HashMap::new();
            for change in changes {
                let id = self
                    .state
                    .config
                    .items
                    .iter()
                    .find(|(_, i)| {
                        i.path().is_some_and(|p| {
                            NativeKey::from_parsing(p) == NativeKey::from_parsing(&change.parsing)
                        })
                    })
                    .map(|(id, _)| *id);
                if let (Some(id), Some(target)) = (id, change.fence.or(inbox)) {
                    grouped.entry((target, change.index)).or_default().push(id);
                }
            }
            for ((target, index), ids) in grouped {
                self.state.move_items(&ids, target);
                if let Some(index) = index {
                    self.state.reorder_items(target, &ids, index);
                }
            }
            self.refresh_all();
            self.schedule_save();
        }
        for window in self.fences.values() { window.refresh_native_frame(); }
        self.refresh_native_wheel_regions();
        self.request_ownership();
        if approved_now && let Some(service) = &self.ownership {
            let _ = service.sender.send(Request::Reconcile);
        }
        // After the new snapshot: the pass Resume starts places the drop at once, instead of a
        // pass on the old membership first.
        if resume && let Some(service) = &self.ownership {
            let _ = service.sender.send(Request::Resume);
        }
    }

    pub(super) fn refresh_native_wheel_regions(&self) {
        let mut regions = Vec::new();
        for w in self.fences.values() {
            if !desktop::is_visible(w.hwnd()) { continue; }
            if let Some((r, _, true)) = w.native_layout() {
                regions.push((r, w.hwnd()));
            }
        }
        input_hook::set_wheel_regions(regions);
    }
}

#[cfg(test)]
mod quick_hide_tests {
    use super::*;

    fn unasked() -> bool { panic!("read Explorer's windows when the answer was already known") }

    #[test]
    fn a_new_or_exposed_hide_is_applied_and_a_kept_one_is_left_alone() {
        assert_eq!(quick_hide_step(true, false, false, unasked, unasked), QuickHide::Hide);
        assert_eq!(quick_hide_step(true, true, true, unasked, unasked), QuickHide::Hide);
        // Explorer reset DefView's alpha or enabled the list while the fences are hidden.
        assert_eq!(quick_hide_step(true, true, false, || true, unasked), QuickHide::Hide);
        assert_eq!(quick_hide_step(true, true, false, || false, unasked), QuickHide::Keep);
    }

    #[test]
    fn only_a_veil_on_the_same_view_is_lifted_before_placement() {
        assert_eq!(quick_hide_step(false, true, false, unasked, || true), QuickHide::Show);
        // A hidden list (no layered DefView) or a new view waits for `reveal_desktop`.
        assert_eq!(quick_hide_step(false, true, false, unasked, || false), QuickHide::Keep);
        assert_eq!(quick_hide_step(false, true, true, unasked, unasked), QuickHide::Keep);
        assert_eq!(quick_hide_step(false, false, false, unasked, unasked), QuickHide::Keep);
    }
}

#[cfg(test)]
mod census_tests {
    use super::*;

    #[test]
    fn desktop_returns_skip_monitor_gaps_and_taskbars() {
        let areas = [GridRect::new(-400, -300, 0, -100), GridRect::new(200, 0, 600, 200)];
        let positions = HashMap::from([("member".into(), GridPoint::new(10000, 0))]);
        for wanted in [[100, 0], [-100, -50], [599, 199]] {
            let plan = plan_desktop_returns(&[("member".into(), wanted)], &positions, Grid::new(100, 100),
                &areas, &[], GridPoint::default()).unwrap();
            assert_eq!(plan.len(), 1);
            let cell = Grid::new(100, 100).cell_rect(plan[0].1);
            assert!(areas.iter().any(|area| cell.left >= area.left && cell.top >= area.top
                && cell.right <= area.right && cell.bottom <= area.bottom));
        }
    }

    #[test]
    fn a_returned_icon_cannot_overlap_a_fence_with_its_label_cell() {
        let grid = Grid::new(100, 100);
        let screen = GridRect::new(0, 0, 600, 300);
        let blocked = [GridRect::new(150, 0, 250, 100)];
        let positions = HashMap::from([("member".into(), GridPoint::new(10000, 0))]);
        let plan = plan_desktop_returns(&[("member".into(), [100, 0])], &positions, grid,
            &[screen], &blocked, GridPoint::default()).unwrap();
        assert!(!blocked.iter().any(|area| area.overlaps(grid.cell_rect(plan[0].1))));
    }

    #[test]
    fn only_the_latest_return_for_each_shell_identity_is_planned() {
        let screen = GridRect::new(0, 0, 600, 300);
        let positions = HashMap::from([("member".into(), GridPoint::new(10000, 0))]);
        let plan = plan_desktop_returns(&[("MEMBER".into(), [0, 0]), ("member".into(), [200, 0])],
            &positions, Grid::new(100, 100), &[screen], &[], GridPoint::default()).unwrap();
        assert_eq!(plan, [("member".into(), GridPoint::new(200, 0))]);
    }

    #[test]
    fn desktop_returns_require_space_in_real_work_areas() {
        let positions = HashMap::from([("member".into(), GridPoint::new(10000, 0)),
            ("bystander".into(), GridPoint::default())]);
        for areas in [vec![], vec![GridRect::new(0, 0, 100, 100)]] {
            assert!(plan_desktop_returns(&[("member".into(), [0, 0])], &positions, Grid::new(100, 100),
                &areas, &[], GridPoint::default()).is_err());
        }
    }

    #[test]
    fn a_desktop_return_keeps_the_requested_point_with_a_negative_client_origin() {
        let screen = GridRect::new(0, 0, 600, 300);
        let positions = HashMap::from([("member".into(), GridPoint::new(10000, 0)),
            ("bystander".into(), GridPoint::default())]);
        let plan = plan_desktop_returns(&[("member".into(), [-900, -400])], &positions, Grid::new(100, 100),
            &[screen], &[], GridPoint::new(-1000, -500)).unwrap();
        assert_eq!(plan, [("member".into(), GridPoint::new(100, 100))]);
    }

    #[test]
    fn failed_returns_are_requeued_without_overwriting_newer_return_positions() {
        let mut waiting = vec![("MEMBER".into(), [200, 0]), ("new".into(), [300, 0])];
        requeue_desktop_returns(&mut waiting, vec![("member".into(), [0, 0]), ("retry".into(), [100, 0])]);
        assert_eq!(waiting, [("retry".into(), [100, 0]), ("MEMBER".into(), [200, 0]), ("new".into(), [300, 0])]);
    }

    fn return_display() -> DisplayStamp {
        DisplayStamp::new(vec![pecofence_core::display::MonitorStamp {
            device: "primary".into(), rect: [0, 0, 1920, 1080], work: [0, 0, 1920, 1040], dpi: 96, primary: true,
        }])
    }

    #[test]
    fn a_return_journal_replaces_the_pending_source_and_preserves_original_coordinates() {
        let display = return_display();
        let origin = GridPoint::new(-1000, 0);
        let mut ledger = Ledger::new(1);
        let entry = ledger.observe("member", "");
        entry.original = Some(GridPoint::new(1500, 300));
        entry.original_location = DesktopPosition::capture_client(entry.original.unwrap(), origin, &display);
        entry.restore_location = DesktopPosition::capture_client(GridPoint::new(1300, 300), origin, &display);
        let before = serde_json::to_value(&ledger).unwrap();
        let planned = journal_desktop_returns(&ledger, &[("member".into(), GridPoint::new(1700, 300))], origin, &display).unwrap();
        assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
        assert_eq!(planned.entries[0].original, ledger.entries[0].original);
        assert_eq!(planned.entries[0].original_location, ledger.entries[0].original_location);
        assert_eq!(planned.entries[0].restore_location.as_ref().unwrap().screen, GridPoint::new(700, 300));
        assert_eq!(planned.entries[0].state, ItemState::Restoring {
            target: pecofence_core::ownership::RestoreTarget::Point(GridPoint::new(1700, 300)),
        });
    }

    #[test]
    fn only_matching_confirmed_returns_clear_their_pending_source() {
        let display = return_display();
        let mut ledger = Ledger::new(1);
        ledger.observe("member", "").original = Some(GridPoint::new(500, 300));
        ledger.observe("other", "");
        ledger.observe("bystander", "");
        let planned = journal_desktop_returns(&ledger,
            &[("member".into(), GridPoint::new(100, 100)), ("other".into(), GridPoint::new(200, 100))],
            GridPoint::default(), &display).unwrap();
        let (unconfirmed, count) = confirm_desktop_returns(&planned, &[
            ("member".into(), POINT { x: 100, y: 100 }, false),
            ("other".into(), POINT { x: 201, y: 100 }, true),
        ]);
        assert_eq!(count, 0);
        assert_eq!(serde_json::to_value(&unconfirmed).unwrap(), serde_json::to_value(&planned).unwrap());
        let (confirmed, count) = confirm_desktop_returns(&planned, &[
            ("member".into(), POINT { x: 100, y: 100 }, true),
            ("bystander".into(), POINT::default(), true),
        ]);
        assert_eq!(count, 1);
        assert_eq!(confirmed.entries[0].state, ItemState::OnDesktop);
        assert!(confirmed.entries[0].restore_location.is_none());
        assert_eq!(confirmed.entries[0].original, ledger.entries[0].original);
        assert_eq!(confirmed.entries[1], planned.entries[1]);
        assert_eq!(confirmed.entries[2], planned.entries[2]);
    }

    #[test]
    fn queued_timer_must_wait_for_the_latest_display_notification_deadline() {
        let display = DisplayChange::default();
        let now = Instant::now();
        let first = display.begin_wait(None, now, Duration::from_millis(1000));
        let latest = display.begin_wait(Some(first), now + Duration::from_millis(900), Duration::from_millis(1000));
        // A message queued for the old 1000 ms deadline runs after SetTimer was reset.
        assert_eq!(latest.remaining(display.revision(), now + Duration::from_millis(1000)), Some(Duration::from_millis(900)));
        assert_eq!(latest.remaining(display.revision(), now + Duration::from_millis(1900)), Some(Duration::ZERO));
        assert!(!display.finish(first.revision()));
        assert!(display.pending());
    }

    #[test]
    fn display_changes_suspend_old_passes_until_the_matching_layout_finishes() {
        let display = DisplayChange::default();
        let old = display.revision();
        assert!(display.ready(old));
        display.begin();
        let pending = display.revision();
        assert!(display.pending());
        assert!(!display.ready(old));
        assert!(!display.ready(pending));
        assert!(display.finish(pending));
        assert!(!display.pending());
        assert!(display.ready(display.revision()));
        assert!(!display.ready(old));
    }

    #[test]
    fn an_old_display_completion_cannot_release_a_new_nested_notification() {
        let display = DisplayChange::default();
        display.begin();
        let first = display.revision();
        display.begin();
        let newer = display.revision();
        assert!(!display.finish(first));
        assert!(display.pending());
        assert!(display.finish(newer));
        assert!(display.ready(display.revision()));
    }

    #[test]
    fn reveal_reasserts_only_owned_current_members_and_keeps_manual_coordinates() {
        let id = FenceId::new_v4();
        let mut ledger = Ledger::new(1);
        let member = "C:\\desktop\\member.lnk";
        let released = "C:\\desktop\\released.lnk";
        let loose = "C:\\desktop\\loose.lnk";
        ledger.observe(member, "").owner = Owner::Fence(id);
        ledger.observe(released, "").owner = Owner::Fence(id);
        ledger.observe(loose, "");
        let items = vec![
            desktop_view::DesktopItem { parsing: member.into(), index: 0, position: POINT { x: 210, y: 330 }, pidl: None },
            desktop_view::DesktopItem { parsing: released.into(), index: 1, position: POINT { x: 100, y: 100 }, pidl: None },
            desktop_view::DesktopItem { parsing: loose.into(), index: 2, position: POINT { x: 20, y: 40 }, pidl: None },
        ];
        let snapshot = Snapshot {
            fences: vec![arrange::FenceSpec { id, title: "test".into(), rect: GridRect::new(0,0,500,500),
                content: GridRect::new(0,0,500,500), members: vec![member.into(),loose.into()], collapsed:false,
                scroll_row:0, moving:false, flow:pecofence_core::model::ItemFlow::Row, auto_arrange:false, composited:false }],
            quick_hidden:false, snap_dropped_icons:false, auto_arrange_desktop:false,
            work_areas: vec![],
            item_flow:pecofence_core::model::ItemFlow::Row,
            animate_scroll:false,
        };
        let targets = reveal_targets(&items, &snapshot, &ledger);
        assert_eq!(targets, vec![(member.to_owned(), POINT { x: 210, y: 330 })]);
    }

    #[test]
    fn only_scroll_changes_can_defer_the_ownership_journal() {
        let id = FenceId::new_v4();
        let previous = Snapshot {
            fences: vec![arrange::FenceSpec {
                id, title: "scroll".into(), rect: GridRect::new(0, 0, 500, 500),
                content: GridRect::new(0, 40, 500, 500), members: vec!["member.lnk".into()],
                collapsed: false, scroll_row: 0, moving: false,
                flow: pecofence_core::model::ItemFlow::Row, auto_arrange: true,
                composited: false,
            }],
            work_areas: vec![], quick_hidden: false, snap_dropped_icons: false,
            auto_arrange_desktop: false, item_flow: pecofence_core::model::ItemFlow::Row,
            animate_scroll:false,
        };
        assert!(!previous.is_scroll_of(&previous));
        let mut scroll = previous.clone();
        scroll.fences[0].scroll_row = 3;
        assert!(scroll.is_scroll_of(&previous));
        assert!(previous.is_scroll_of(&scroll));
        for change in 0..6 {
            let mut changed = scroll.clone();
            match change {
                0 => changed.fences[0].members.push("new.lnk".into()),
                1 => changed.fences[0].content.bottom += 100,
                2 => changed.fences[0].collapsed = true,
                3 => changed.fences[0].moving = true,
                4 => changed.quick_hidden = true,
                _ => changed.auto_arrange_desktop = true,
            }
            assert!(!changed.is_scroll_of(&previous));
        }
    }

    #[test]
    fn desktop_refresh_discards_same_list_proxy_and_coordinates_immediately() {
        let refresh = AtomicBool::new(false);
        // Same ListView HWND, item count and identity; only Explorer's positions changed.
        let list_hwnd = 42usize;
        let mut view = Some(list_hwnd);
        let mut items = Some(vec![desktop_view::DesktopItem {
            parsing: "member.lnk".into(), index: 0,
            position: POINT { x: 210, y: 330 }, pidl: None,
        }]);
        let now = Instant::now();
        let mut last_census = Some(now);
        assert!(invalidate_refreshed_desktop(&refresh, &mut view, &mut items, &mut last_census).is_none());
        assert_eq!(view, Some(list_hwnd));
        assert!(items.is_some());
        assert!(!census_due(last_census, now));

        refresh.store(true, Ordering::Release);
        let previous = invalidate_refreshed_desktop(&refresh, &mut view, &mut items, &mut last_census);
        assert_eq!(previous.as_ref().unwrap()[0].position, POINT { x: 210, y: 330 });
        assert!(view.is_none());
        assert!(items.is_none());
        assert!(census_due(last_census, now)); // No two-second wait or cached fast placement.

        // A successful new census can reuse the same HWND and member with fresh coordinates.
        view = Some(list_hwnd);
        items = Some(vec![desktop_view::DesktopItem {
            parsing: "member.lnk".into(), index: 0,
            position: POINT { x: 0, y: 0 }, pidl: None,
        }]);
        last_census = Some(now);
        assert!(invalidate_refreshed_desktop(&refresh, &mut view, &mut items, &mut last_census).is_none());
        assert_eq!(view, Some(list_hwnd));
        assert_eq!(items.unwrap()[0].position.x, 0);
        assert!(!census_due(last_census, now + CENSUS_INTERVAL - Duration::from_millis(1)));
    }

    fn desktop_item(parsing: &str, x: i32, y: i32) -> desktop_view::DesktopItem {
        desktop_view::DesktopItem {
            parsing: parsing.into(),
            index: 0,
            position: POINT { x, y },
            pidl: None,
        }
    }

    #[test]
    fn f5_reparking_only_moves_displaced_confirmed_fence_members() {
        let mut ledger = Ledger::new(1);
        let parked = pecofence_core::grid::PARKING_X;
        let fence = pecofence_core::FenceId::from_u128(1);
        let confirmed = ItemState::Parked {
            reason: pecofence_core::ownership::ParkReason::Collapsed,
            point: GridPoint::new(parked, 80),
        };
        for name in ["moved.lnk", "still.lnk", "missing.lnk"] {
            let entry = ledger.observe(name, "");
            entry.owner = Owner::Fence(fence);
            entry.state = confirmed.clone();
        }
        ledger.observe("loose.lnk", "");
        let visible = ledger.observe("visible.lnk", "");
        visible.owner = Owner::Fence(fence);
        visible.state = ItemState::InFence { fence, slot: 0 };
        let current = [
            desktop_item("loose.lnk", 0, 0),
            desktop_item("moved.lnk", 80, 0),
            desktop_item("visible.lnk", 160, 0),
            desktop_item("still.lnk", parked, 80),
        ];
        assert_eq!(filter_displaced_parked(&current, &ledger, None), vec![
            ("moved.lnk".into(), POINT { x: parked, y: 80 }),
        ]);
    }

    #[test]
    fn fs_census_reparks_composited_and_collapsed_members_but_skips_expanded_or_released() {
        let mut ledger = Ledger::new(1);
        let parked = pecofence_core::grid::PARKING_X;
        let f_dock = pecofence_core::FenceId::from_u128(1);
        let f_open = pecofence_core::FenceId::from_u128(2);
        for (name, fence, y) in [
            ("dock_item.lnk", f_dock, 80),
            ("released.lnk", f_dock, 160),
            ("expanded.lnk", f_open, 240),
        ] {
            let entry = ledger.observe(name, "");
            entry.owner = Owner::Fence(fence);
            entry.state = ItemState::Parked {
                reason: pecofence_core::ownership::ParkReason::Collapsed,
                point: GridPoint::new(parked, y),
            };
        }
        let snapshot = Snapshot {
            fences: vec![
                arrange::FenceSpec {
                    id: f_dock, title: "dock".into(), rect: GridRect::new(0, 0, 400, 400),
                    content: GridRect::new(0, 40, 400, 400), members: vec!["dock_item.lnk".into()],
                    collapsed: true, scroll_row: 0, moving: false,
                    flow: pecofence_core::model::ItemFlow::Row, auto_arrange: true, composited: true,
                },
                arrange::FenceSpec {
                    id: f_open, title: "open".into(), rect: GridRect::new(500, 0, 900, 400),
                    content: GridRect::new(500, 40, 900, 400), members: vec!["expanded.lnk".into()],
                    collapsed: false, scroll_row: 0, moving: false,
                    flow: pecofence_core::model::ItemFlow::Row, auto_arrange: true, composited: false,
                },
            ],
            work_areas: vec![], quick_hidden: false, snap_dropped_icons: false,
            auto_arrange_desktop: false, item_flow: pecofence_core::model::ItemFlow::Row,
            animate_scroll: false,
        };
        let current = [
            desktop_item("dock_item.lnk", 0, 0),
            desktop_item("released.lnk", 80, 0),
            desktop_item("expanded.lnk", 160, 0),
        ];
        // When snapshot changed, only still-collapsed/composited members are pre-reparked.
        assert_eq!(displaced_parked_members(&current, &ledger, &snapshot, false), vec![
            ("dock_item.lnk".into(), POINT { x: parked, y: 80 }),
        ]);
        // Before the new census, use source offsets for PIDLs, with the ledger's points.
        // The released member is excluded even when the rest of the snapshot is unchanged.
        assert_eq!(refresh_parking_members(&current, &ledger, &snapshot, false), vec![
            (0, POINT { x: parked, y: 80 }),
        ]);
        assert_eq!(refresh_parking_members(&current, &ledger, &snapshot, true), vec![
            (0, POINT { x: parked, y: 80 }),
            (2, POINT { x: parked, y: 240 }),
        ]);
        let mut before_refresh = current.to_vec();
        before_refresh[0].position = POINT { x: parked, y: 80 };
        before_refresh[0].index = 99; // The old ListView index is deliberately irrelevant.
        assert_eq!(refresh_parking_members(&before_refresh, &ledger, &snapshot, false), vec![
            (0, POINT { x: parked, y: 80 }),
        ]);
        // When snapshot is unchanged, every displaced parked ledger member is pre-reparked.
        assert_eq!(displaced_parked_members(&current, &ledger, &snapshot, true).len(), 3);
    }

    #[test]
    fn f5_restores_loose_icons_and_ignores_members_parked_and_unchanged() {
        let previous = vec![
            desktop_item(r"C:\Desktop\loose.lnk", 40, 80),
            desktop_item(r"C:\Desktop\member.lnk", 200, 40),
            desktop_item(r"C:\Desktop\parked.lnk", pecofence_core::grid::PARKING_X, 0),
            desktop_item(r"C:\Desktop\gone.lnk", 12, 24),
            desktop_item(r"C:\Desktop\still.lnk", 300, 400),
        ];
        let current = vec![
            desktop_item(r"C:\Desktop\loose.lnk", 0, 0),
            desktop_item(r"C:\Desktop\member.lnk", 0, 80),
            desktop_item(r"C:\Desktop\parked.lnk", 0, 160),
            desktop_item(r"C:\Desktop\still.lnk", 300, 400),
            desktop_item(r"C:\Desktop\new.lnk", 80, 0),
        ];
        let members = HashSet::from([r"C:\Desktop\member.lnk".into()]);
        let restored = loose_positions_to_restore(&previous, &current, &members, false);
        assert_eq!(restored, vec![(r"C:\Desktop\loose.lnk".into(), POINT { x: 40, y: 80 })]);
        assert!(loose_positions_to_restore(&previous, &current, &members, true).is_empty());
    }

    #[test]
    fn a_second_refresh_keeps_the_pre_f5_loose_positions() {
        let first = vec![desktop_item("loose.lnk", 40, 80)];
        let overlapping = vec![desktop_item("loose.lnk", 0, 0)];
        let mut stored = None;
        remember_pre_refresh_census(&mut stored, Some(first.clone()));
        remember_pre_refresh_census(&mut stored, Some(overlapping));
        remember_pre_refresh_census(&mut stored, None);
        assert_eq!(stored.unwrap()[0].position, POINT { x: 40, y: 80 });
        let mut empty = None;
        remember_pre_refresh_census(&mut empty, Some(Vec::new()));
        assert!(empty.is_none());
    }

    #[test]
    fn an_empty_shell_after_reconnect_does_not_forget_existing_files() {
        let file = std::env::temp_dir().join(format!("cleardesk-empty-census-{}", uuid::Uuid::new_v4()));
        std::fs::write(&file, b"member").unwrap();
        let mut ledger = Ledger::new(1);
        ledger.observe(&file.to_string_lossy(), "");
        let snapshot = Snapshot { fences: vec![], work_areas: vec![], quick_hidden: false, snap_dropped_icons: false,
            auto_arrange_desktop: false, item_flow: Default::default(), animate_scroll:false };
        assert!(empty_census_has_live_members(&snapshot, &ledger));
        std::fs::remove_file(file).unwrap();
        assert!(!empty_census_has_live_members(&snapshot, &ledger));
    }

    #[test]
    fn desktop_cache_survives_tab_requests_but_not_display_changes() {
        use pecofence_core::geometry::WorkArea;
        let area = WorkArea {
            device_path: "monitor-A".into(), gdi_name: "display1".into(),
            left: -1920, top: 0, right: 0, bottom: 1040, dpi: 96,
            mon_left: -1920, mon_top: 0, mon_right: 0, mon_bottom: 1080,
        };
        let mut cached_areas = vec![area.clone()];
        let mut cached_items = Some(vec![]);
        assert!(!invalidate_for_display_change(&mut cached_areas, &[area.clone()], &mut cached_items));
        assert!(cached_items.is_some());
        let mut changes = vec![area.clone(); 4];
        changes[0].left = -2560;
        changes[1].dpi = 144;
        changes[2].mon_bottom = 1440;
        changes[3].device_path = "monitor-B".into();
        for changed in changes {
            assert!(invalidate_for_display_change(&mut cached_areas, &[changed.clone()], &mut cached_items));
            assert!(cached_items.is_none());
            cached_items = Some(vec![]);
            assert!(!invalidate_for_display_change(&mut cached_areas, &[changed], &mut cached_items));
            assert!(cached_items.is_some());
        }
    }
}

#[cfg(test)]
mod drop_end_tests {
    use super::*;

    fn pending(unprobed: bool) -> PendingEnd {
        PendingEnd { received: Instant::now(), point: POINT { x: 0, y: 0 }, on_desktop: true,
            target: None, unprobed, selection_read: true }
    }

    #[test]
    fn a_drop_explorer_has_applied_finishes_without_the_old_fixed_wait() {
        let end = pending(false);
        assert!(end_ready(&end, true, end.received));
        // Not moved yet: Explorer may still be handling the drop.
        assert!(!end_ready(&end, false, end.received + END_SETTLE));
        assert!(end_ready(&end, false, end.received + END_PROBE_LIMIT));
    }

    #[test]
    fn a_drop_the_census_cannot_follow_keeps_the_old_settle_time() {
        let end = pending(true);
        assert!(!end_ready(&end, false, end.received + END_SETTLE - Duration::from_millis(1)));
        assert!(end_ready(&end, false, end.received + END_SETTLE));
    }

    #[test]
    fn refresh_veil_extends_on_multi_wave_events_and_respects_hard_cap() {
        let start = Instant::now();
        let mut veil = RefreshVeil::default();
        veil.arm_at(0, true, start);
        assert!(veil.active());
        assert!(!veil.is_expired_at(start + Duration::from_millis(1199)));
        assert!(veil.is_expired_at(start + REFRESH_VEIL_SLIDE));

        // A second installer wave at +800 ms slides the deadline to +2000 ms.
        veil.extend_at(start + Duration::from_millis(800));
        assert!(!veil.is_expired_at(start + Duration::from_millis(1999)));
        assert!(veil.is_expired_at(start + Duration::from_millis(2000)));

        // Repeated waves cannot stretch past the hard cap.
        veil.extend_at(start + Duration::from_millis(2500));
        assert!(!veil.is_expired_at(start + REFRESH_VEIL_CAP - Duration::from_millis(1)));
        assert!(veil.is_expired_at(start + REFRESH_VEIL_CAP));

        // Prevent Drop from touching any real window handle (list = 0).
        veil.list = None;
    }

    #[test]
    fn known_parked_entries_excludes_expanded_and_released_members_when_snapshot_changed() {
        let mut ledger = Ledger::new(1);
        let parked = pecofence_core::grid::PARKING_X;
        let f_comp = FenceId::from_u128(10);
        let f_open = FenceId::from_u128(11);
        for (name, fence, y) in [
            ("comp.lnk", f_comp, 80),
            ("released.lnk", f_comp, 160),
            ("open.lnk", f_open, 240),
        ] {
            let entry = ledger.observe(name, "");
            entry.owner = Owner::Fence(fence);
            entry.state = ItemState::Parked {
                reason: pecofence_core::ownership::ParkReason::Collapsed,
                point: GridPoint::new(parked, y),
            };
        }
        let known: HashMap<String, &'static str> = HashMap::from([
            ("comp.lnk".into(), "pidl-comp"),
            ("released.lnk".into(), "pidl-released"),
            ("open.lnk".into(), "pidl-open"),
        ]);
        let snapshot = Snapshot {
            fences: vec![
                arrange::FenceSpec {
                    id: f_comp, title: "comp".into(), rect: GridRect::new(0, 0, 300, 300),
                    content: GridRect::new(0, 40, 300, 300), members: vec!["comp.lnk".into()],
                    collapsed: false, scroll_row: 0, moving: false,
                    flow: pecofence_core::model::ItemFlow::Row, auto_arrange: true, composited: true,
                },
                arrange::FenceSpec {
                    id: f_open, title: "open".into(), rect: GridRect::new(400, 0, 700, 300),
                    content: GridRect::new(400, 40, 700, 300), members: vec!["open.lnk".into()],
                    collapsed: false, scroll_row: 0, moving: false,
                    flow: pecofence_core::model::ItemFlow::Row, auto_arrange: true, composited: false,
                },
            ],
            work_areas: vec![], quick_hidden: false, snap_dropped_icons: false,
            auto_arrange_desktop: false, item_flow: pecofence_core::model::ItemFlow::Row,
            animate_scroll: false,
        };
        let changed = known_parked_entries(&known, &ledger, &snapshot, false);
        assert_eq!(changed, vec![(&"pidl-comp", POINT { x: parked, y: 80 })]);

        let unchanged = known_parked_entries(&known, &ledger, &snapshot, true);
        assert_eq!(
            unchanged,
            vec![
                (&"pidl-comp", POINT { x: parked, y: 80 }),
                (&"pidl-open", POINT { x: parked, y: 240 }),
            ]
        );
    }

    #[test]
    fn parking_state_and_expanded_sentinels_repair_unconfirmed_parked_members() {
        let mut ledger = Ledger::new(1);
        let parked = pecofence_core::grid::PARKING_X;
        let f_comp = FenceId::from_u128(20);
        let entry = ledger.observe("clamped.lnk", "");
        entry.owner = Owner::Fence(f_comp);
        entry.state = ItemState::Parking {
            reason: pecofence_core::ownership::ParkReason::Collapsed,
            point: GridPoint::new(parked, 120),
        };
        let known: HashMap<String, &'static str> = HashMap::from([("clamped.lnk".into(), "pidl-c")]);
        let snapshot = Snapshot {
            fences: vec![arrange::FenceSpec {
                id: f_comp,
                title: "comp".into(),
                rect: GridRect::new(0, 0, 300, 300),
                content: GridRect::new(0, 40, 300, 300),
                members: vec!["clamped.lnk".into()],
                collapsed: false,
                scroll_row: 0,
                moving: false,
                flow: pecofence_core::model::ItemFlow::Row,
                auto_arrange: true,
                composited: true,
            }],
            work_areas: vec![],
            quick_hidden: false,
            snap_dropped_icons: false,
            auto_arrange_desktop: false,
            item_flow: pecofence_core::model::ItemFlow::Row,
            animate_scroll: false,
        };
        let current = [desktop_view::DesktopItem {
            parsing: "clamped.lnk".into(),
            index: 0,
            position: POINT { x: 30, y: 220 },
            pidl: None,
        }];
        assert_eq!(
            known_parked_entries(&known, &ledger, &snapshot, false),
            vec![(&"pidl-c", POINT { x: parked, y: 120 })]
        );
        assert_eq!(
            displaced_parked_members(&current, &ledger, &snapshot, false),
            vec![("clamped.lnk".into(), POINT { x: parked, y: 120 })]
        );
        assert_eq!(
            refresh_parking_members(&current, &ledger, &snapshot, false),
            vec![(0, POINT { x: parked, y: 120 })]
        );
        // Sentinel sampling spans first, interior, and last items across 151 parked icons.
        let idxs = sample_indices(151, 8);
        assert_eq!(idxs.len(), 8);
        assert_eq!(idxs[0], 0);
        assert_eq!(*idxs.last().unwrap(), 150);
        assert!(idxs.windows(2).all(|w| w[0] < w[1]));
    }
}
