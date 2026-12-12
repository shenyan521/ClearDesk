//! Recovery from the ledger (plan §8.8, §8.9, §11 watchdog): after a crash — or on a normal
//! exit — every item that might be parked off screen is written back where the user can see it.
//!
//! The function needs only the ledger, the desktop view and the current display, so the
//! watchdog calls exactly the same code as the app and the CLI.

use crate::bindings::*;
use crate::desktop_view::{DesktopItem, DesktopView, PlaceReport};
use crate::{desktop, shell_icons};
use pecofence_core::display::{DesktopPosition, DisplayStamp};
use pecofence_core::grid::{Grid, GridPoint, GridRect};
use pecofence_core::ownership::{self, Event, ItemKey, ItemState, Ledger, LedgerEntry, Owner, RestoreTarget};
use std::collections::{HashMap, HashSet};

/// Local I/O boundary for testing recovery without a live Explorer desktop.
trait RecoveryDesktop {
    fn current_origin(&self) -> Result<GridPoint, String>;
    fn current_display(&self) -> DisplayStamp;
    fn read_items(&self) -> Result<Vec<DesktopItem>, String>;
    fn place_items(&self, targets: &[(String, POINT)], items: &[DesktopItem], still_current: &dyn Fn() -> bool) -> PlaceReport;
}

impl RecoveryDesktop for DesktopView {
    fn current_origin(&self) -> Result<GridPoint, String> {
        let mut origin = POINT::default();
        // SAFETY: the out-pointer references a local; a failed/removed HWND is not origin zero.
        if !unsafe { ClientToScreen(self.list_view(), &mut origin) }.as_bool() {
            return Err("cannot read desktop client origin for recovery".into());
        }
        Ok(GridPoint::new(origin.x, origin.y))
    }
    fn current_display(&self) -> DisplayStamp {
        DisplayStamp::from_work_areas(&crate::monitors::work_areas())
    }
    fn read_items(&self) -> Result<Vec<DesktopItem>, String> {
        self.items().map_err(|error| error.to_string())
    }
    fn place_items(&self, targets: &[(String, POINT)], items: &[DesktopItem], still_current: &dyn Fn() -> bool) -> PlaceReport {
        self.place_from_items_checked(targets, items, still_current)
    }
}

struct RecoveryFrame<'a> {
    origin: GridPoint,
    display: &'a DisplayStamp,
}

impl RecoveryFrame<'_> {
    fn validate(&self, view: &impl RecoveryDesktop) -> Result<(), String> {
        if view.current_origin()? != self.origin || &view.current_display() != self.display {
            return Err("desktop coordinate frame changed during recovery; retry required".into());
        }
        Ok(())
    }

    fn check(&self, view: &impl RecoveryDesktop, report: &mut RecoveryReport) -> bool {
        if let Err(error) = self.validate(view) {
            report.error = Some(error);
            return false;
        }
        true
    }
}

/// What a recovery pass did.
#[derive(Clone, Debug, Default)]
pub struct RecoveryReport {
    /// The "show desktop icons" switch was off and has been turned back on.
    pub icons_shown: bool,
    /// Quick hide was in effect and the list view was made visible again.
    pub quick_hide_cleared: bool,
    /// Items moved back into the visible area.
    pub restored: usize,
    /// Names of the items moved back (diagnostics).
    pub restored_names: Vec<String>,
    /// Targets the pass decided to write.
    pub planned: usize,
    /// Items the view refused to move.
    pub failed: Vec<String>,
    /// Items still reported outside real monitor work areas after the pass.
    pub still_offscreen: Vec<String>,
    /// Set when the desktop view could not be reached.
    pub error: Option<String>,
}

impl RecoveryReport {
    pub fn is_clean(&self) -> bool {
        self.error.is_none() && self.failed.is_empty() && self.still_offscreen.is_empty()
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "icons_shown": self.icons_shown,
            "quick_hide_cleared": self.quick_hide_cleared,
            "restored": self.restored,
            "restored_names": self.restored_names,
            "planned": self.planned,
            "failed": self.failed,
            "still_offscreen": self.still_offscreen,
            "error": self.error,
        })
    }
}

/// Complete a GUI/CLI/watchdog session only after all potentially hidden items are visible.
pub fn finish_session(ledger: &mut Ledger, view: &DesktopView) -> RecoveryReport {
    finish_session_inner(ledger, view, false)
}

/// User-requested emergency repair, including Explorer's Show desktop icons switch.
pub fn force_restore_session(ledger: &mut Ledger, view: &DesktopView) -> RecoveryReport {
    finish_session_inner(ledger, view, true)
}

fn finish_session_inner(ledger: &mut Ledger, view: &DesktopView, force_show: bool) -> RecoveryReport {
    let display = DisplayStamp::from_work_areas(&crate::monitors::work_areas());
    let initial_origin = view.current_origin();
    let spacing = view.spacing().unwrap_or(POINT { x: 104, y: 109 });
    let mut report = restore_from_ledger(
        ledger,
        view,
        &display,
        Grid::new(spacing.x, spacing.y),
        force_show,
    );
    if report.is_clean() {
        let origin = match initial_origin {
            Ok(origin) => origin,
            Err(error) => { report.error = Some(error); return report; }
        };
        let frame = RecoveryFrame { origin, display: &display };
        if !frame.check(view, &mut report) { return report; }
        if let Some(flags) = ledger.user_flags {
            let value = u32::from(flags.auto_arrange) | (u32::from(flags.snap_to_grid) << 2);
            if let Err(e) = view.set_folder_flags(0x5, value) {
                report.error = Some(format!("restore folder flags: {e}"));
                return report;
            }
            if !frame.check(view, &mut report) { return report; }
            ledger.user_flags = None;
        }
        ledger.mark_clean_shutdown();
    }
    report
}

/// Puts parked items and any item outside real monitor work areas back into the visible area.
///
/// * display: current monitor identities and work areas, in screen coordinates.
/// * grid: the desktop grid (cell size), used for the fallback cells.
///
/// The ledger is updated in place; the caller saves it afterwards.
pub fn restore_from_ledger(
    ledger: &mut Ledger,
    view: &DesktopView,
    display: &DisplayStamp,
    grid: Grid,
    force_show: bool,
) -> RecoveryReport {
    let mut report = RecoveryReport::default();

    // The ledger owns quick-hide changes, not Explorer's Show desktop icons preference.
    let redraw_enabled = crate::listview_redraw::restore(view.list_view());
    let was_quick_hidden = ledger.quick_hidden || view.icons_veiled();
    if force_show && shell_icons::desktop_icons_hidden()
        && let Some(host) = desktop::resolve_icon_host(desktop::detect_generation())
    {
        report.icons_shown =
            shell_icons::set_desktop_icons_hidden(false, host.def_view, host.host) == Some(false);
    }
    let shell_hidden = shell_icons::desktop_icons_hidden();
    if force_show || was_quick_hidden {
        view.show_icons();
    }
    let visible = redraw_enabled && if force_show {
        !shell_hidden && view.icons_restored()
    } else {
        !was_quick_hidden || shell_hidden || view.icons_restored()
    };
    if visible {
        ledger.quick_hidden = false;
        report.quick_hide_cleared = was_quick_hidden;
    }

    let mut restored = restore_items(ledger, view, display, grid);
    if !visible {
        restored.error.get_or_insert_with(|| "Explorer desktop icons are still hidden or redraw is disabled".into());
    }
    restored.icons_shown = report.icons_shown;
    restored.quick_hide_cleared = report.quick_hide_cleared;
    // Windows 11 Explorer can defer painting IFolderView position writes for ~250ms+;
    // invalidate and flush immediately so restored desktop icons appear right away on exit.
    if restored.planned > 0 || restored.quick_hide_cleared || restored.icons_shown {
        view.invalidate_all();
        view.repaint_now();
    }
    restored
}

fn restore_items(
    ledger: &mut Ledger,
    view: &impl RecoveryDesktop,
    display: &DisplayStamp,
    grid: Grid,
) -> RecoveryReport {
    let mut report = RecoveryReport::default();
    if display.monitors.is_empty() {
        report.error = Some("no monitor work area available for recovery".into());
        return report;
    }

    // 2. Convert each work area into list-view client coordinates. A virtual-screen bounding
    // rectangle includes holes between monitors and areas behind their taskbars.
    let client_origin = match view.current_origin() {
        Ok(origin) => origin,
        Err(error) => { report.error = Some(error); return report; }
    };
    let frame = RecoveryFrame { origin: client_origin, display };
    let areas_client: Vec<_> = display.monitors.iter().map(|monitor| GridRect::new(
        monitor.work[0] - client_origin.x,
        monitor.work[1] - client_origin.y,
        monitor.work[2] - client_origin.x,
        monitor.work[3] - client_origin.y,
    )).collect();
    let visible = |point| areas_client.iter().any(|area| area.contains(point));

    let items = match view.read_items() {
        Ok(items) => items,
        Err(error) => {
            report.error = Some(format!("{error}"));
            return report;
        }
    };
    if !frame.check(view, &mut report) { return report; }
    let positions: HashMap<String, GridPoint> = items
        .iter()
        .map(|item| (item.key(), GridPoint::new(item.position.x, item.position.y)))
        .collect();

    // Every cell that already holds a visible icon is off limits for the fallback placement:
    // a restore must never stack items on top of each other.
    let mut taken: Vec<GridPoint> = positions
        .values()
        .copied()
        .filter(|point| visible(*point))
        .collect();
    let mut targets: Vec<(String, GridPoint)> = Vec::new();
    let mut planned: Vec<(usize, GridPoint)> = Vec::new();
    let mut absent = Vec::new();

    // 3. Every entry the ledger says may be hidden.
    for (index, entry) in ledger.entries.iter().enumerate() {
        if !positions.contains_key(entry.key.as_str()) {
            if !matches!(entry.state, ItemState::Gone) { absent.push(index); }
            continue;
        }
        let current = positions.get(entry.key.as_str()).copied();
        let point = match plan_entry_restore(entry, grid, &areas_client, current, &taken,
            display, GridPoint::new(client_origin.x, client_origin.y)) {
            Ok(Some(point)) => point,
            Ok(None) => continue,
            Err(error) => {
                report.error = Some(error.into());
                continue;
            }
        };
        if !taken.contains(&point) {
            taken.push(point);
        }
        targets.push((entry.parsing.clone(), point));
        planned.push((index, point));
    }
    // 4. Any item the view reports outside the screen, whatever the ledger says about it.
    let known: HashSet<String> = targets
        .iter()
        .map(|(parsing, _)| ItemKey::from_parsing(parsing).as_str().to_string())
        .collect();
    for (key, position) in &positions {
        if visible(*position) || known.contains(key) {
            continue;
        }
        let Some(point) = grid.first_free_in_areas(&areas_client, &[], &taken) else {
            report.error = Some("no free cell for recovery".into());
            continue;
        };
        taken.push(point);
        targets.push((key.clone(), point));
    }

    if targets.is_empty() && absent.is_empty() {
        if !frame.check(view, &mut report) { return report; }
        return report;
    }
    report.planned = targets.len();

    // 5. Write one batch if needed. Final positions, not intermediate read-back, confirm it.
    if !targets.is_empty() {
        let batch: Vec<_> = targets.iter().map(|(parsing, point)| {
            (parsing.clone(), POINT { x: point.x, y: point.y })
        }).collect();
        if !frame.check(view, &mut report) { return report; }
        let placed = view.place_items(&batch, &items, &|| frame.validate(view).is_ok());
        if let Some(error) = placed.error {
            report.error = Some(error);
            return report;
        }
        if !frame.check(view, &mut report) { return report; }
    }

    // 6. Final verification must succeed in the same frame before confirming any ledger intent.
    let after = match view.read_items() {
        Ok(after) => after,
        Err(error) => { report.error = Some(format!("verify recovery: {error}")); return report; }
    };
    if !frame.check(view, &mut report) { return report; }
    let after_positions: HashMap<_, _> = after.iter().map(|item| {
        (item.key(), GridPoint::new(item.position.x, item.position.y))
    }).collect();
    for item in &after {
        let point = GridPoint::new(item.position.x, item.position.y);
        if !visible(point) { report.still_offscreen.push(item.parsing.clone()); }
    }

    let mut confirmed = HashSet::new();
    for (parsing, point) in &targets {
        let key = ItemKey::from_parsing(parsing);
        if after_positions.get(key.as_str()) == Some(point) {
            confirmed.insert(key);
            report.restored += 1;
            report.restored_names.push(parsing.clone());
        } else {
            report.failed.push(parsing.clone());
        }
    }

    // 7. Commit final confirmations only; mismatched entries retain their recovery intents.
    for index in absent {
        let entry = &mut ledger.entries[index];
        if after_positions.contains_key(entry.key.as_str()) {
            report.error.get_or_insert_with(|| "desktop membership changed during recovery; retry required".into());
        } else {
            entry.state = ItemState::Gone;
        }
    }
    for (index, point) in planned {
        let entry = &mut ledger.entries[index];
        if !confirmed.contains(&entry.key) {
            continue;
        }
        let updated = entry.updated + 1;
        entry.original.get_or_insert(point);
        if entry.original_location.is_none() {
            entry.original_location = DesktopPosition::capture_client(point,
                GridPoint::new(client_origin.x, client_origin.y), display);
        }
        entry.state = ItemState::Restoring { target: RestoreTarget::Point(point) };
        let _ = ownership::apply(entry, Event::Restored, updated);
        entry.owner = Owner::Desktop;
    }

    report
}

fn plan_entry_restore(
    entry: &LedgerEntry,
    grid: Grid,
    areas: &[GridRect],
    current: Option<GridPoint>,
    taken: &[GridPoint],
    display: &DisplayStamp,
    origin: GridPoint,
) -> Result<Option<GridPoint>, &'static str> {
    let original = match &entry.original_location {
        Some(position) => position.to_client(display, origin),
        None => entry.original,
    };
    let wanted = match &entry.state {
        ItemState::Parking { .. } | ItemState::Parked { .. } => original,
        ItemState::Restoring { target } => match target {
            RestoreTarget::Point(point) | RestoreTarget::NearestFreeCell(point) => match &entry.restore_location {
                Some(position) => position.to_client(display, origin),
                None => Some(*point),
            },
            RestoreTarget::FenceSlot { .. } => original,
        },
        ItemState::Placing { .. } => original.or(current),
        // A scroll burst may not have flushed its presentation-only state yet. Its original
        // location is already durable, so recover an off-screen former visible member there.
        ItemState::InFence { .. }
            if current.is_some_and(|point| !areas.iter().any(|area| area.contains(point))) => original,
        _ => return Ok(None),
    };
    restore_point(grid, areas, wanted, original, current, taken)
        .map(Some).ok_or("no free cell for recovery")
}

fn restore_point(
    grid: Grid,
    areas: &[GridRect],
    wanted: Option<GridPoint>,
    original: Option<GridPoint>,
    current: Option<GridPoint>,
    taken: &[GridPoint],
) -> Option<GridPoint> {
    let visible = |point| areas.iter().any(|area| area.contains(point));
    let candidate = wanted.filter(|point| visible(*point))
        .or_else(|| original.filter(|point| visible(*point)));
    let others: Vec<_> = taken.iter().copied().filter(|point| Some(*point) != current).collect();
    candidate.filter(|point| !grid.occupied(*point, &others))
        .or_else(|| grid.first_free_in_areas(areas, &[], taken))
        .or_else(|| current.filter(|point| visible(*point) && !grid.occupied(*point, &others)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use pecofence_core::ownership::ParkReason;
    use pecofence_core::display::MonitorStamp;

    fn primary_stamp() -> MonitorStamp {
        MonitorStamp { device: "primary".into(), rect: [0, 0, 1920, 1080],
            work: [0, 0, 1920, 1040], dpi: 96, primary: true }
    }

    #[derive(Clone, Copy)]
    enum Change {
        None, FirstRead, BeforeWrite, AfterWrite, FinalRead, WorkArea, FailedRead, FailedOrigin,
        FinalVisibleMove, FinalOffscreenMove, FinalMissing, FinalReappearance, DelayedReadback,
    }

    struct MemoryDesktop {
        origin: Cell<GridPoint>,
        display: RefCell<DisplayStamp>,
        items: RefCell<Vec<DesktopItem>>,
        reads: Cell<usize>,
        writes: Cell<usize>,
        change: Change,
    }

    impl MemoryDesktop {
        fn new(change: Change) -> Self {
            Self {
                origin: Cell::new(GridPoint::default()),
                display: RefCell::new(DisplayStamp::new(vec![primary_stamp()])),
                items: RefCell::new(vec![DesktopItem { parsing: "member".into(), index: 0,
                    position: POINT { x: 5000, y: 0 }, pidl: None }]),
                reads: Cell::new(0), writes: Cell::new(0), change,
            }
        }
        fn change_origin(&self) { self.origin.set(GridPoint::new(-1000, 0)); }
    }

    impl RecoveryDesktop for MemoryDesktop {
        fn current_origin(&self) -> Result<GridPoint, String> {
            if matches!(self.change, Change::FailedOrigin) { return Err("origin query failed".into()); }
            Ok(self.origin.get())
        }
        fn current_display(&self) -> DisplayStamp { self.display.borrow().clone() }
        fn read_items(&self) -> Result<Vec<DesktopItem>, String> {
            let read = self.reads.get() + 1;
            self.reads.set(read);
            match (self.change, read) {
                (Change::FirstRead, 1) | (Change::FinalRead, 2) => self.change_origin(),
                (Change::WorkArea, 1) => self.display.borrow_mut().monitors[0].work[2] = 960,
                (Change::FailedRead, 2) => return Err("final position read failed".into()),
                (Change::FinalVisibleMove, 2) => self.items.borrow_mut()[0].position = POINT { x: 200, y: 200 },
                (Change::FinalOffscreenMove, 2) => self.items.borrow_mut()[0].position = POINT { x: 5000, y: 0 },
                (Change::FinalMissing, 2) => self.items.borrow_mut().clear(),
                (Change::FinalReappearance, 2) => self.items.borrow_mut().push(DesktopItem {
                    parsing: "missing".into(), index: 1, position: POINT { x: 100, y: 100 }, pidl: None,
                }),
                _ => {}
            }
            Ok(self.items.borrow().clone())
        }
        fn place_items(&self, targets: &[(String, POINT)], _items: &[DesktopItem], still_current: &dyn Fn() -> bool) -> PlaceReport {
            if matches!(self.change, Change::BeforeWrite) { self.change_origin(); }
            if !still_current() {
                return PlaceReport { error: Some("coordinate frame changed before write".into()), ..Default::default() };
            }
            self.writes.set(self.writes.get() + 1);
            let mut report = PlaceReport { requested: targets.len(), ..Default::default() };
            for (name, point) in targets {
                let mut items = self.items.borrow_mut();
                let item = items.iter_mut().find(|item| item.key() == ItemKey::from_parsing(name).as_str()).unwrap();
                item.position = *point;
                report.applied.push((name.clone(), *point, !matches!(self.change, Change::DelayedReadback)));
            }
            if matches!(self.change, Change::AfterWrite) { self.change_origin(); }
            report
        }
    }

    fn pending_ledger() -> Ledger {
        let mut ledger = Ledger::new(1);
        ledger.observe("member", "").state = ItemState::Parked {
            reason: ParkReason::Collapsed, point: GridPoint::new(5000, 0),
        };
        ledger
    }

    #[test]
    fn final_position_must_still_match_before_confirming_a_recovery() {
        for change in [Change::FinalVisibleMove, Change::FinalOffscreenMove] {
            let desktop = MemoryDesktop::new(change);
            let display = desktop.current_display();
            let mut ledger = pending_ledger();
            let before = serde_json::to_value(&ledger).unwrap();
            let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
            assert!(!report.is_clean());
            assert_eq!(report.failed, ["member"]);
            assert_eq!(report.restored, 0);
            assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
        }
    }

    #[test]
    fn a_target_missing_from_the_final_snapshot_stays_pending_for_a_fresh_pass() {
        let desktop = MemoryDesktop::new(Change::FinalMissing);
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let before = serde_json::to_value(&ledger).unwrap();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(report.failed, ["member"]);
        assert_eq!(report.restored, 0);
        assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
    }

    #[test]
    fn a_reappearing_entry_is_not_marked_gone_while_other_targets_are_restored() {
        let desktop = MemoryDesktop::new(Change::FinalReappearance);
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let missing = ledger.observe("missing", "").clone();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(ledger.entries[1], missing);
        assert_eq!(ledger.entries[0].state, ItemState::OnDesktop);
        assert_eq!(report.restored, 1);
    }

    #[test]
    fn missing_entries_are_rechecked_even_when_there_is_no_write_batch() {
        let desktop = MemoryDesktop::new(Change::FinalReappearance);
        desktop.items.borrow_mut()[0].position = POINT { x: 100, y: 100 };
        let display = desktop.current_display();
        let mut ledger = Ledger::new(1);
        ledger.observe("member", "");
        ledger.observe("missing", "");
        let before = serde_json::to_value(&ledger).unwrap();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(desktop.reads.get(), 2);
        assert_eq!(desktop.writes.get(), 0);
        assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
    }

    #[test]
    fn a_delayed_write_can_be_confirmed_by_the_final_snapshot() {
        let desktop = MemoryDesktop::new(Change::DelayedReadback);
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(report.is_clean());
        assert!(report.failed.is_empty());
        assert_eq!(report.restored, 1);
        assert_eq!(ledger.entries[0].state, ItemState::OnDesktop);
        assert_eq!(ledger.entries[0].original, Some(GridPoint::default()));
    }

    #[test]
    fn an_unconfirmed_target_does_not_prevent_confirming_the_other_visible_targets() {
        let desktop = MemoryDesktop::new(Change::FinalVisibleMove);
        desktop.items.borrow_mut().push(DesktopItem { parsing: "other".into(), index: 1,
            position: POINT { x: 5000, y: 100 }, pidl: None });
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        ledger.observe("other", "").state = ItemState::Parked {
            reason: ParkReason::Collapsed, point: GridPoint::new(5000, 100),
        };
        let member = ledger.entries[0].clone();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(report.failed, ["member"]);
        assert_eq!(report.restored_names, ["other"]);
        assert_eq!(report.restored, 1);
        assert_eq!(ledger.entries[0], member);
        assert_eq!(ledger.entries[1].state, ItemState::OnDesktop);
    }

    #[test]
    fn changed_recovery_frames_do_not_confirm_entries_or_create_provenance() {
        for (change, expected_writes) in [(Change::FirstRead, 0), (Change::BeforeWrite, 0),
            (Change::AfterWrite, 1), (Change::FinalRead, 1)] {
            let desktop = MemoryDesktop::new(change);
            let display = desktop.current_display();
            let mut ledger = pending_ledger();
            let before = serde_json::to_value(&ledger).unwrap();
            let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
            assert!(!report.is_clean(), "a mixed coordinate frame must not be clean");
            assert_eq!(desktop.writes.get(), expected_writes);
            assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
        }
    }

    #[test]
    fn work_area_change_without_origin_motion_also_cancels_recovery() {
        let desktop = MemoryDesktop::new(Change::WorkArea);
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let before = serde_json::to_value(&ledger).unwrap();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(desktop.writes.get(), 0);
        assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
    }

    #[test]
    fn failed_final_read_keeps_recovery_entries_pending() {
        let desktop = MemoryDesktop::new(Change::FailedRead);
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let before = serde_json::to_value(&ledger).unwrap();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(desktop.writes.get(), 1);
        assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
    }

    #[test]
    fn a_scroll_crash_recovers_the_original_position_before_the_deferred_journal() {
        let desktop = MemoryDesktop::new(Change::None);
        let display = desktop.current_display();
        let mut ledger = Ledger::new(1);
        let fence = pecofence_core::FenceId::new_v4();
        let entry = ledger.observe("member", "");
        entry.owner = Owner::Fence(fence);
        entry.state = ItemState::InFence { fence, slot: 0 };
        entry.original = Some(GridPoint::new(100, 100));
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(report.is_clean());
        assert_eq!(desktop.items.borrow()[0].position, POINT { x: 100, y: 100 });
        assert_eq!(ledger.entries[0].state, ItemState::OnDesktop);
    }

    #[test]
    fn stable_recovery_confirms_the_original_source_in_the_same_frame() {
        let desktop = MemoryDesktop::new(Change::None);
        desktop.origin.set(GridPoint::new(-1000, 0));
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(report.is_clean());
        assert_eq!(desktop.writes.get(), 1);
        assert_eq!(ledger.entries[0].state, ItemState::OnDesktop);
        assert_eq!(ledger.entries[0].original, Some(GridPoint::new(1000, 0)));
        assert_eq!(ledger.entries[0].original_location.as_ref().unwrap().screen, GridPoint::default());
    }

    #[test]
    fn a_frame_change_with_no_targets_does_not_mark_missing_entries_gone() {
        let desktop = MemoryDesktop::new(Change::FirstRead);
        desktop.items.borrow_mut()[0].position = POINT { x: 100, y: 100 };
        let display = desktop.current_display();
        let mut ledger = Ledger::new(1);
        ledger.observe("member", "");
        ledger.observe("missing", "");
        let before = serde_json::to_value(&ledger).unwrap();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(desktop.writes.get(), 0);
        assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
    }

    #[test]
    fn stable_recovery_without_targets_can_confirm_missing_entries() {
        let desktop = MemoryDesktop::new(Change::None);
        desktop.items.borrow_mut().clear();
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(report.is_clean());
        assert_eq!(desktop.writes.get(), 0);
        assert_eq!(ledger.entries[0].state, ItemState::Gone);
    }

    #[test]
    fn already_gone_entries_do_not_force_a_redundant_confirmation_read() {
        let desktop = MemoryDesktop::new(Change::None);
        desktop.items.borrow_mut().clear();
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        ledger.entries[0].state = ItemState::Gone;
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(report.is_clean());
        assert_eq!(desktop.reads.get(), 1);
        assert_eq!(desktop.writes.get(), 0);
    }

    #[test]
    fn an_unavailable_client_origin_is_not_treated_as_origin_zero() {
        let desktop = MemoryDesktop::new(Change::FailedOrigin);
        let display = desktop.current_display();
        let mut ledger = pending_ledger();
        let before = serde_json::to_value(&ledger).unwrap();
        let report = restore_items(&mut ledger, &desktop, &display, Grid::new(100, 100));
        assert!(!report.is_clean());
        assert_eq!(desktop.writes.get(), 0);
        assert_eq!(serde_json::to_value(&ledger).unwrap(), before);
    }

    #[test]
    fn recovery_uses_screen_provenance_even_when_the_old_client_number_still_looks_visible() {
        let before = DisplayStamp::new(vec![primary_stamp(), MonitorStamp {
            device: "left".into(), rect: [-1000, 0, 0, 1080], work: [-1000, 0, 0, 1040], dpi: 96, primary: false,
        }]);
        let mut ledger = Ledger::new(1);
        let entry = ledger.observe("member", "");
        entry.original = Some(GridPoint::new(1500, 300));
        entry.original_location = DesktopPosition::capture_client(entry.original.unwrap(), GridPoint::new(-1000, 0), &before);
        let parking = GridPoint::new(5000, 0);
        entry.state = ItemState::Parked { reason: ParkReason::Collapsed, point: parking };
        let areas = [GridRect::new(0, 0, 1920, 1040)];
        let after = DisplayStamp::new(vec![primary_stamp()]);
        assert_eq!(plan_entry_restore(entry, Grid::new(100, 100), &areas, Some(parking), &[], &after, GridPoint::default()).unwrap(),
            Some(GridPoint::new(500, 300)));
        assert_eq!(entry.original, Some(GridPoint::new(1500, 300)));
    }

    #[test]
    fn an_interrupted_explicit_restore_follows_its_target_instead_of_its_old_client_number() {
        let display = DisplayStamp::new(vec![primary_stamp()]);
        let before = DisplayStamp::new(vec![primary_stamp(), MonitorStamp {
            device: "left".into(), rect: [-1000, 0, 0, 1080], work: [-1000, 0, 0, 1040], dpi: 96, primary: false,
        }]);
        let mut ledger = Ledger::new(1);
        let entry = ledger.observe("member", "");
        entry.original = Some(GridPoint::new(1500, 300));
        entry.original_location = DesktopPosition::capture_client(GridPoint::new(1500, 300), GridPoint::new(-1000, 0), &before);
        entry.restore_location = DesktopPosition::capture_client(GridPoint::new(1300, 300), GridPoint::new(-1000, 0), &before);
        entry.state = ItemState::Restoring { target: RestoreTarget::Point(GridPoint::new(1300, 300)) };
        let areas = [GridRect::new(0, 0, 1920, 1040)];
        assert_eq!(plan_entry_restore(entry, Grid::new(100, 100), &areas, Some(GridPoint::new(5000, 0)), &[],
            &display, GridPoint::default()).unwrap(), Some(GridPoint::new(300, 300)));
    }

    #[test]
    fn a_new_monitor_covering_parking_does_not_turn_parking_into_a_restore_target() {
        let mut ledger = Ledger::new(1);
        let entry = ledger.observe("member", "");
        entry.original = Some(GridPoint::new(100, 100));
        let parking = GridPoint::new(2200, 0);
        let areas = [GridRect::new(0, 0, 1920, 1040), GridRect::new(1920, 0, 3840, 1040)];
        for state in [
            ItemState::Parking { reason: ParkReason::Collapsed, point: parking },
            ItemState::Parked { reason: ParkReason::Collapsed, point: parking },
        ] {
            entry.state = state;
            assert_eq!(plan_entry_restore(entry, Grid::new(100, 100), &areas, Some(parking), &[parking],
                &DisplayStamp::default(), GridPoint::default()).unwrap(), entry.original);
        }
    }

    #[test]
    fn a_parked_entry_without_an_original_still_gets_a_visible_recovery_cell() {
        let mut ledger = Ledger::new(1);
        let entry = ledger.observe("member", "");
        let parking = GridPoint::new(2200, 0);
        entry.state = ItemState::Parked { reason: ParkReason::Collapsed, point: parking };
        let areas = [GridRect::new(0, 0, 3840, 1040)];
        assert_eq!(plan_entry_restore(entry, Grid::new(100, 100), &areas, Some(parking), &[parking],
            &DisplayStamp::default(), GridPoint::default()).unwrap(),
            Some(GridPoint::new(0, 0)));
    }

    #[test]
    fn a_full_work_area_can_keep_its_already_visible_noncolliding_member() {
        let grid = Grid::new(100, 100);
        let areas = [GridRect::new(0, 0, 200, 100)];
        let current = GridPoint::new(100, 0);
        let taken = [GridPoint::new(0, 0), current];
        assert_eq!(restore_point(grid, &areas, None, None, Some(current), &taken), Some(current));
        assert_eq!(restore_point(grid, &areas, None, None, Some(GridPoint::new(30000, 0)), &taken), None);
        assert_eq!(restore_point(grid, &areas, None, None, Some(GridPoint::new(50, 0)), &taken), None);
    }

    #[test]
    fn recovery_skips_monitor_gaps_and_taskbars() {
        let grid = Grid::new(100, 100);
        let areas = [GridRect::new(-400, -300, 0, -100), GridRect::new(200, 0, 600, 200)];
        let taken: Vec<_> = (0..grid.capacity(areas[0]))
            .filter_map(|slot| grid.slot_point(areas[0], slot)).collect();
        for wanted in [GridPoint::new(100, 0), GridPoint::new(-100, -50), GridPoint::new(30000, 30000)] {
            assert_eq!(restore_point(grid, &areas, Some(wanted), None, None, &taken),
                Some(GridPoint::new(200, 0)));
        }
    }

    #[test]
    fn recovery_keeps_a_valid_original_without_moving_other_icons() {
        let grid = Grid::new(100, 100);
        let areas = [GridRect::new(-400, -300, 0, -100)];
        let original = GridPoint::new(-200, -200);
        let taken = [original, GridPoint::new(-400, -300)];
        assert_eq!(restore_point(grid, &areas, Some(GridPoint::new(30000, 0)),
            Some(original), Some(original), &taken), Some(original));
        let occupied = restore_point(grid, &areas, Some(original), None, None, &taken).unwrap();
        assert!(!grid.occupied(occupied, &taken));
        assert!(areas[0].contains(occupied));
    }

    #[test]
    fn recovery_without_work_areas_has_no_target() {
        assert_eq!(restore_point(Grid::default(), &[], Some(GridPoint::default()), None, None, &[]), None);
    }
}
