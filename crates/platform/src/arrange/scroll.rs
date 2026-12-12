//! Real Explorer positions, animated on the ownership STA.
//!
//! Every scrolling fence has one continuous offset (pixels) that chases its requested row.
//! Each member is drawn at its unscrolled cell minus the rounded offset, so the whole fence
//! moves as one sheet; a cell that is not entirely inside the content area waits at its hidden
//! point instead. A new notch or a reversal retargets the same offset: the running pass stops
//! at a frame boundary and the next pass continues from the offset it reached, on the same
//! frame clock.
//!
//! A frame moves the icons through the list view (posted LVM_SETITEMPOSITION), reads one moved
//! icon back through IFolderView, and waits for the paint. IFolderView::SelectAndPositionItems
//! is not used for frames: Explorer spends a fixed ~8 ms of its desktop thread on every call and
//! does not paint the list until ~250 ms after the last one, so a burst of such writes is never
//! seen as motion, only as one late jump (measured on Windows 11 build 26340; the 0.1.18 frames
//! were never on screen). List moves are shown on the next paint and Explorer reports the moved
//! positions; once the motion is over the caller commits them through IFolderView so Explorer's
//! own layout record matches. A list that Explorer did not apply falls back to IFolderView.
//!
//! Frames are spaced by a whole number of refresh periods that the recent frame cost fits in,
//! and each frame starts so that it completes inside the period before its slot: every frame
//! stays on screen equally long.
use super::*;
use crate::desktop_view::ChildPidl;
use crate::frameclock::FrameWaiter;
use pecofence_core::grid::Grid;
use std::time::{Duration, Instant};

/// Exponential approach: the remaining distance shrinks by a factor e every TAU.
const TAU_S: f64 = 0.045;
/// The approach never crawls: its tail moves at least this many rows per second.
const MIN_SPEED_ROWS: f64 = 3.0;
/// Closer than this, the offset lands on its target.
const SNAP_PX: f64 = 0.5;
/// One sample never advances further than this, so a stalled frame does not leap ahead.
const MAX_STEP: Duration = Duration::from_millis(34);
/// Paint wait per frame. A timed-out wait keeps the paint; it only stops blocking the next frame.
const PAINT_WAIT_MS: u32 = 20;
/// Frame costs remembered for the schedule; the slowest of them decides the frame spacing.
const COST_SAMPLES: usize = 16;
/// Assumed before a fence's frames have been measured: list moves of 38 icons with the read
/// that follows them (~1.6 ms) and their paint, measured 6–15 ms, median 8.6 ms, on real input.
const DEFAULT_COST: Duration = Duration::from_millis(14);
const DEFAULT_TYPICAL_COST: Duration = Duration::from_millis(9);
/// Frame costs older than this no longer shape the schedule: Explorer was measured answering a
/// frame in 30–120 ms for ~4 s while busy, and those samples must not slow the next burst.
const COST_WINDOW: Duration = Duration::from_secs(2);
/// Longest frame spacing (~30 frames a second) and the largest cost a sample is counted with.
const MAX_FRAME_COST: Duration = Duration::from_millis(34);
/// Room left between the slowest recent frame and its deadline.
const COST_MARGIN: Duration = Duration::from_millis(1);
/// Refresh period used when the display mode does not report a rate.
const DEFAULT_PERIOD: Duration = Duration::from_micros(16_667);
/// How long a looked-up refresh rate is trusted.
const PERIOD_TTL: Duration = Duration::from_secs(2);

/// Advances an offset by `dt` seconds towards `target`: an exponential approach with a minimum
/// speed, so a notch moves on its first frame, decelerates, and stops instead of trailing.
fn chase(current: f64, target: f64, dt: f64, cell: f64) -> f64 {
    let remaining = target - current;
    if remaining.abs() <= SNAP_PX {
        return target;
    }
    let eased = remaining.abs() * (1.0 - (-dt / TAU_S).exp());
    let floor = MIN_SPEED_ROWS * cell * dt;
    let next = current + eased.max(floor).min(remaining.abs()).copysign(remaining);
    if (target - next).abs() <= SNAP_PX { target } else { next }
}

/// One fence's offset between passes.
#[derive(Clone, Copy, Debug)]
struct Offset {
    /// Pixels scrolled; equal to the requested row times the cell height once settled.
    y: f64,
    /// The geometry the offset belongs to. A resize or a new icon spacing starts from rest.
    cell: i32,
    content: GridRect,
}

/// Owned by the ownership STA across passes: the offsets still moving and the frame clock.
pub struct ScrollState {
    offsets: HashMap<FenceId, Offset>,
    /// The motion time of the last written frame: when it reached the screen. None at rest.
    last_sample: Option<Instant>,
    /// The compositor frame that showed the last written frame. None at rest.
    composed: Option<Instant>,
    /// Write + paint time of recent frames per fence, newest last, with when each was measured:
    /// the paint grows with the icons a fence moves. Kept at rest; old samples age out.
    costs: HashMap<FenceId, Vec<(Instant, Duration)>>,
    /// Refresh period of the moving fence's display and when it was looked up.
    period: Option<(Duration, Instant, (i32, i32))>,
    waiter: FrameWaiter,
    /// When list indices were last proved against the census; a burst reuses the proof briefly.
    indices_checked: Option<Instant>,
    /// Consecutive list frames Explorer did not apply; three switch list moves off for good.
    list_rejections: u32,
    /// Icons moved through the list view and not yet written through IFolderView, with the
    /// point they were left at. Kept across `clear`: the caller commits them once idle.
    uncommitted: HashMap<String, GridPoint>,
}

impl Default for ScrollState {
    fn default() -> Self {
        Self { offsets: HashMap::new(), last_sample: None, composed: None, costs: HashMap::new(),
            period: None, waiter: FrameWaiter::new(), indices_checked: None, list_rejections: 0,
            uncommitted: HashMap::new() }
    }
}

/// How long a list-index check covers the following passes of a burst. Explorer reorders its
/// items only on a sort or a refresh; a check per notch would delay every notch's first frame.
const INDEX_PROOF: Duration = Duration::from_millis(400);
/// List moves Explorer must not reject in a row before the IFolderView path is used for good.
const LIST_REJECTIONS: u32 = 3;

/// Frame spacing and start for the measured costs: `interval` is the smallest whole number of
/// refresh periods the slowest recent frame (plus margin) fits in, so frames never overlap;
/// `lead` is how long before its slot a frame starts, so the typical frame completes in the
/// middle of the period before the slot. A frame is shown on the first refresh after it
/// completes, and Explorer's paint varies by more than one period (measured 6–15 ms), so a lead
/// sized for the slowest frame showed the typical one a period early; centred on the typical
/// cost, most frames land on their slot and a slow one a period late.
fn schedule(period: Duration, typical: Duration, slowest: Duration) -> (u32, Duration, Duration) {
    let period = period.max(Duration::from_millis(2));
    // Spacing frames further than ~30 per second never helps: a slower frame only slips.
    let most = (MAX_FRAME_COST.as_secs_f64() / period.as_secs_f64()).floor().max(1.0) as u32;
    let ticks = (((slowest + COST_MARGIN).as_secs_f64() / period.as_secs_f64()).ceil().max(1.0) as u32).min(most);
    let interval = period * ticks;
    (ticks, interval, (period / 2 + typical).min(interval))
}

/// Typical (median) and slow (85th percentile) cost of the samples measured within
/// `COST_WINDOW` before `now`. A frame slower than the slow cost slips by one refresh, so the
/// spacing follows most frames instead of the worst one.
fn recent_costs(samples: &[(Instant, Duration)], now: Instant) -> Option<(Duration, Duration)> {
    let mut recent: Vec<Duration> = samples.iter()
        .filter(|(at, _)| now.saturating_duration_since(*at) < COST_WINDOW)
        .map(|(_, cost)| *cost).collect();
    if recent.is_empty() {
        return None;
    }
    recent.sort();
    Some((recent[recent.len() / 2], recent[(recent.len() * 85 / 100).min(recent.len() - 1)]))
}

impl ScrollState {
    /// Positions were written without animation (layout change, drag, motion off): nothing
    /// is in flight any more. Measured frame costs are kept.
    pub fn clear(&mut self) {
        self.offsets.clear();
        self.last_sample = None;
        self.composed = None;
    }

    /// Typical and slow recent frame cost of a fence, or the defaults when it has none.
    fn costs(&self, fence: Option<FenceId>) -> (Duration, Duration) {
        fence.and_then(|id| self.costs.get(&id))
            .and_then(|samples| recent_costs(samples, Instant::now()))
            .unwrap_or((DEFAULT_TYPICAL_COST, DEFAULT_COST))
    }

    fn record_cost(&mut self, fence: Option<FenceId>, cost: Duration) {
        let Some(id) = fence else { return };
        let now = Instant::now();
        let samples = self.costs.entry(id).or_default();
        samples.retain(|(at, _)| now.saturating_duration_since(*at) < COST_WINDOW);
        if samples.len() == COST_SAMPLES { samples.remove(0); }
        samples.push((now, cost.min(MAX_FRAME_COST)));
    }

    /// The display refresh period at a screen point, looked up again after `PERIOD_TTL` or
    /// when the fence is on another monitor.
    fn period_at(&mut self, point: (i32, i32)) -> Duration {
        if let Some((period, at, cached)) = self.period
            && cached == point && at.elapsed() < PERIOD_TTL
        {
            return period;
        }
        let period = crate::monitors::refresh_hz_at(point.0, point.1)
            .map_or(DEFAULT_PERIOD, |hz| Duration::from_secs_f64(1.0 / f64::from(hz)));
        self.period = Some((period, Instant::now(), point));
        period
    }

    /// A fence still on its way to its row, for example after a pass that a notch of another
    /// fence interrupted.
    pub fn in_motion(&self) -> bool {
        !self.offsets.is_empty()
    }

    /// Whether icons were moved through the list view since the last commit.
    pub fn has_uncommitted(&self) -> bool {
        !self.uncommitted.is_empty()
    }

    /// The icons to commit, with the point each was left at; restore them when the commit fails.
    pub fn take_uncommitted(&mut self) -> HashMap<String, GridPoint> {
        std::mem::take(&mut self.uncommitted)
    }

    /// Puts back a failed commit without overwriting newer list moves.
    pub fn restore_uncommitted(&mut self, failed: HashMap<String, GridPoint>) {
        for (key, point) in failed { self.uncommitted.entry(key).or_insert(point); }
    }
}

/// Writes list-moved icons through IFolderView, so Explorer's own layout record matches what
/// the list view shows. Only icons still at the point the list left them: anything moved since
/// then belongs to whoever moved it. One call; Explorer then holds its painting ~250 ms.
pub fn commit_list_moves(
    view: &DesktopView, items: &[DesktopItem], moved: &HashMap<String, GridPoint>,
) -> Result<usize, String> {
    let writes: Vec<(&ChildPidl, POINT)> = items.iter().filter_map(|item| {
        let point = moved.get(&item.key())?;
        (item.position.x == point.x && item.position.y == point.y)
            .then(|| item.pidl.as_ref().map(|pidl| (pidl, item.position))).flatten()
    }).collect();
    if writes.is_empty() { return Ok(0); }
    view.position_pidls(&writes).map_err(|e| format!("SelectAndPositionItems: {:#x}", e.code().0 as u32))?;
    Ok(writes.len())
}

pub struct ScrollMotion<'a> {
    /// The fences as the previous pass placed them.
    pub previous: &'a [FenceSpec],
    /// False once a newer request is waiting; the pass then stops at a frame boundary.
    pub keep_going: &'a dyn Fn() -> bool,
    pub state: &'a mut ScrollState,
    /// When the UI submitted the request this pass serves (diagnostics only).
    pub requested_at: Option<Instant>,
    /// Windows animations are off: one frame at the destination, through the same fast path.
    pub instant: bool,
}

/// What one animated pass did, for the perf log.
#[derive(Debug, Default)]
pub struct MotionStats {
    pub frames: u32,
    pub writes: u32,
    pub icon_writes: u32,
    pub tracks: usize,
    pub resolved: usize,
    pub resolve_us: u64,
    pub verified: usize,
    pub interrupted: bool,
    /// A written list no longer found its icon: the caller replaces the census.
    pub stale_identity: bool,
    pub first_write_us: Option<u64>,
    pub request_to_first_write_us: Option<u64>,
    /// Pass start → the compositor frame that showed the first write.
    pub first_shown_us: Option<u64>,
    pub request_to_first_shown_us: Option<u64>,
    pub write_us: Spread,
    pub paint_us: Spread,
    /// Waiting for the compositor after a frame, and sleeping until the next frame starts.
    pub wait_us: Spread,
    pub lead_us: Spread,
    /// Between the compositor frames that showed consecutive writes: the visible cadence.
    pub shown_interval_us: Spread,
    /// The same gap from the previous pass's last frame to this pass's first one.
    pub restart_interval_us: Option<u64>,
    /// Frames shown more than half a refresh period away from their slot.
    pub off_slot: u32,
    pub period_us: u64,
    pub ticks_per_frame: u32,
    pub paint_timeouts: u32,
    /// Frames written through the list view and through IFolderView.
    pub list_frames: u32,
    pub commit_frames: u32,
    /// The list-index check of this pass (None: covered by a recent one).
    pub index_check_us: Option<u64>,
    /// A list frame Explorer did not apply; the frame was written through IFolderView instead.
    pub list_rejected: u32,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Spread {
    pub count: u32,
    pub total: u64,
    pub max: u64,
}

impl Spread {
    fn add(&mut self, value: Duration) {
        let us = value.as_micros() as u64;
        self.count += 1;
        self.total += us;
        self.max = self.max.max(us);
    }

    fn json(&self) -> Value {
        json!({"avg": if self.count == 0 { 0 } else { self.total / self.count as u64 }, "max": self.max, "n": self.count})
    }
}

impl MotionStats {
    pub fn to_json(&self) -> Value {
        json!({"frames": self.frames, "writes": self.writes, "icon_writes": self.icon_writes,
            "tracks": self.tracks, "resolved": self.resolved, "resolve_us": self.resolve_us, "verified": self.verified,
            "interrupted": self.interrupted, "stale_identity": self.stale_identity,
            "first_write_us": self.first_write_us, "request_to_first_write_us": self.request_to_first_write_us,
            "first_shown_us": self.first_shown_us, "request_to_first_shown_us": self.request_to_first_shown_us,
            "write_us": self.write_us.json(), "paint_us": self.paint_us.json(), "wait_us": self.wait_us.json(),
            "lead_us": self.lead_us.json(), "shown_interval_us": self.shown_interval_us.json(),
            "restart_interval_us": self.restart_interval_us,
            "off_slot": self.off_slot, "period_us": self.period_us, "ticks_per_frame": self.ticks_per_frame,
            "paint_timeouts": self.paint_timeouts, "list_frames": self.list_frames,
            "commit_frames": self.commit_frames, "index_check_us": self.index_check_us,
            "list_rejected": self.list_rejected})
    }
}

/// One fence that moves in this pass, in client coordinates.
#[derive(Clone, Copy, Debug)]
struct Sheet {
    id: FenceId,
    /// Screen coordinates: the area repainted after a frame wrote one of its members.
    screen_rect: GridRect,
    /// Screen coordinates, kept with the offset to detect a changed geometry.
    screen_content: GridRect,
    content: GridRect,
    from: f64,
    to: f64,
}

/// How one member is drawn while its fence moves.
#[derive(Clone, Copy, Debug)]
enum Path {
    /// The member's unscrolled cell: drawn at `base - offset` while that cell is entirely
    /// inside the content area, otherwise at `hidden`.
    Rigid { sheet: usize, base: GridPoint, hidden: GridPoint },
    /// A member whose cells do not translate with the fence (an obstacle moved it): it
    /// follows the fence's progress from `from` to `to`, hidden whenever it is not inside.
    Blend { sheet: usize, from: GridPoint, to: GridPoint, hidden: GridPoint },
    /// Not part of a moving fence: written at its goal on the first frame.
    Goal,
}

#[derive(Clone, Debug)]
struct Track {
    key: String,
    name: String,
    start: GridPoint,
    goal: GridPoint,
    path: Path,
    /// The goal is a visible cell of a moving fence: read back after the motion settles.
    visible_goal: bool,
}

fn inside(point: GridPoint, content: GridRect, grid: Grid) -> bool {
    let cell = grid.cell_rect(point);
    cell.left >= content.left && cell.top >= content.top
        && cell.right <= content.right && cell.bottom <= content.bottom
}

impl Track {
    /// Where this member is drawn while the moving fences are at `offsets`.
    fn at(&self, offsets: &[f64], sheets: &[Sheet], grid: Grid) -> GridPoint {
        match self.path {
            Path::Goal => self.goal,
            Path::Rigid { sheet, base, hidden } => {
                let point = GridPoint::new(base.x, base.y - offsets[sheet].round() as i32);
                if inside(point, sheets[sheet].content, grid) { point } else { hidden }
            }
            Path::Blend { sheet, from, to, hidden } => {
                let s = &sheets[sheet];
                let span = s.to - s.from;
                let t = if span.abs() < f64::EPSILON { 1.0 } else { ((offsets[sheet] - s.from) / span).clamp(0.0, 1.0) };
                let lerp = |a: i32, b: i32| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as i32;
                let point = GridPoint::new(lerp(from.x, to.x), lerp(from.y, to.y));
                if inside(point, s.content, grid) { point } else { hidden }
            }
        }
    }
}

fn client(r: GridRect, origin: GridPoint) -> GridRect {
    GridRect::new(r.left - origin.x, r.top - origin.y, r.right - origin.x, r.bottom - origin.y)
}

/// The fences whose offset moves in this pass: a changed row, or an offset an interrupted pass
/// left in flight. An offset recorded for another geometry restarts from the previous row.
fn sheets_for(
    fences: &[FenceSpec], previous: &[FenceSpec], offsets: &HashMap<FenceId, Offset>,
    cell: i32, origin: GridPoint,
) -> Vec<Sheet> {
    fences.iter().filter(|fence| !fence.collapsed).filter_map(|fence| {
        let to = f64::from(fence.scroll_row) * f64::from(cell);
        let kept = offsets.get(&fence.id).filter(|o| o.cell == cell && o.content == fence.content);
        let from = match kept {
            Some(offset) => offset.y,
            None => {
                let old = previous.iter().find(|old| old.id == fence.id && !old.collapsed
                    && old.content == fence.content)?;
                f64::from(old.scroll_row) * f64::from(cell)
            }
        };
        (from != to).then(|| Sheet {
            id: fence.id,
            screen_rect: fence.rect,
            screen_content: fence.content,
            content: client(fence.content, origin),
            from,
            to,
        })
    }).collect()
}

/// Decides how every planned target moves in this pass. Pure, so the geometry is tested
/// without a desktop. `virtual_cells` is each member's cell in the fence's unscrolled layout;
/// it is trusted only when it agrees with every member visible at the goal.
fn plan_tracks(
    targets: &[Target],
    positions: &HashMap<String, GridPoint>,
    virtual_cells: &HashMap<String, GridPoint>,
    sheets: &[Sheet],
    grid: Grid,
) -> Vec<Track> {
    let shown = |target: &Target, sheet: &Sheet| matches!(target.state, ItemState::InFence { .. })
        && inside(target.point, sheet.content, grid);
    let trusted: Vec<bool> = sheets.iter().map(|sheet| {
        let to = sheet.to.round() as i32;
        targets.iter().filter(|t| t.owner.fence() == Some(sheet.id) && shown(t, sheet)).all(|t| {
            virtual_cells.get(ItemKey::from_parsing(&t.name).as_str())
                .is_some_and(|cell| cell.x == t.point.x && cell.y - to == t.point.y)
        })
    }).collect();
    targets.iter().filter_map(|target| {
        let key = ItemKey::from_parsing(&target.name).as_str().to_owned();
        let start = *positions.get(&key)?;
        let goal = target.point;
        let Some(at) = target.owner.fence().and_then(|id| sheets.iter().position(|s| s.id == id)) else {
            return (start != goal).then(|| Track { key, name: target.name.clone(), start, goal,
                path: Path::Goal, visible_goal: false });
        };
        let sheet = &sheets[at];
        let (s0, s1) = (sheet.from.round() as i32, sheet.to.round() as i32);
        let goal_shown = shown(target, sheet);
        let start_shown = inside(start, sheet.content, grid);
        let base = if goal_shown {
            Some(GridPoint::new(goal.x, goal.y + s1))
        } else if start_shown {
            Some(GridPoint::new(start.x, start.y + s0))
        } else if trusted[at] {
            virtual_cells.get(&key).copied()
        } else {
            None
        };
        // A member waits where it is until its cell enters, and leaves for its goal.
        let hidden = if goal_shown { start } else { goal };
        let path = match base {
            Some(base) if !start_shown || (base.x == start.x && base.y - s0 == start.y) =>
                Path::Rigid { sheet: at, base, hidden },
            // Visible at both ends but not one translation apart: follow the fence's progress.
            Some(_) => Path::Blend { sheet: at, from: start, to: goal, hidden },
            None => Path::Goal,
        };
        if matches!(path, Path::Goal) && start == goal {
            return None;
        }
        Some(Track { key, name: target.name.clone(), start, goal, path, visible_goal: goal_shown })
    }).collect()
}

pub(super) fn place(
    view: &DesktopView, items: &mut [DesktopItem], targets: &[Target],
    positions: &HashMap<String, GridPoint>, virtual_cells: &HashMap<String, GridPoint>,
    fences: &[FenceSpec], grid: Grid, frame: &PlacementFrame<'_>, motion: ScrollMotion<'_>,
) -> Result<(PlaceReport, MotionStats), String> {
    let started = Instant::now();
    let ScrollMotion { previous, keep_going, state, requested_at, instant } = motion;
    let cell = grid.cell[1].max(1);
    state.offsets.retain(|id, _| fences.iter().any(|f| f.id == *id && !f.collapsed));
    let sheets = sheets_for(fences, previous, &state.offsets, cell, frame.origin);
    let tracks = plan_tracks(targets, positions, virtual_cells, &sheets, grid);
    let mut stats = MotionStats { tracks: tracks.len(), ..Default::default() };
    // Identities are resolved once per pass; every frame reuses the same id lists.
    let wanted: HashSet<String> = tracks.iter().map(|t| t.key.clone()).collect();
    let resolve_started = Instant::now();
    stats.resolved = view.resolve_pidls(items, &wanted)
        .map_err(|e| format!("{:#x}: {e}", e.code().0 as u32))?;
    stats.resolve_us = resolve_started.elapsed().as_micros() as u64;
    let index: HashMap<String, usize> = items.iter().enumerate().map(|(at, item)| (item.key(), at)).collect();
    let pidls: Vec<ChildPidl> = tracks.iter().map(|track| {
        index.get(&track.key).and_then(|&at| items[at].pidl.clone())
            .ok_or_else(|| "desktop members changed during scroll animation".to_owned())
    }).collect::<Result<_, _>>()?;
    // List moves address icons by list index: prove the census indices first (one id list read
    // per icon), at most once per INDEX_PROOF of a burst. A different order (a sort) writes this
    // pass through IFolderView and replaces the census.
    let list_index: Vec<i32> = tracks.iter().map(|track| index.get(&track.key).map_or(-1, |&at| items[at].index)).collect();
    let mut use_list = state.list_rejections < LIST_REJECTIONS && list_index.iter().all(|i| *i >= 0);
    if use_list && !tracks.is_empty() && state.indices_checked.is_none_or(|at| at.elapsed() >= INDEX_PROOF) {
        let check_started = Instant::now();
        let pairs: Vec<(i32, &ChildPidl)> = list_index.iter().copied().zip(&pidls).collect();
        let matches = view.list_indices_match(&pairs).map_err(|e| format!("{:#x}: {e}", e.code().0 as u32))?;
        stats.index_check_us = Some(check_started.elapsed().as_micros() as u64);
        if matches {
            state.indices_checked = Some(Instant::now());
        } else {
            tracing::warn!("desktop list order differs from the census; this pass writes through IFolderView");
            use_list = false;
            state.indices_checked = None;
            stats.stale_identity = true;
        }
    }
    let mut drawn: Vec<GridPoint> = tracks.iter().map(|t| t.start).collect();
    let mut offsets: Vec<f64> = sheets.iter().map(|s| s.from).collect();
    let period = sheets.first().map_or(DEFAULT_PERIOD, |s|
        state.period_at(((s.screen_rect.left + s.screen_rect.right) / 2, (s.screen_rect.top + s.screen_rect.bottom) / 2)));
    let cost_key = sheets.first().map(|s| s.id);
    let (typical, slowest) = state.costs(cost_key);
    let (ticks, interval, lead) = schedule(period, typical, slowest);
    stats.period_us = period.as_micros() as u64;
    stats.ticks_per_frame = ticks;
    let mut first_frame = true;
    loop {
        // The slot this frame should be shown in. Continuing a motion it is one frame interval
        // after the last shown frame, later by whole periods when this frame cannot make that.
        let slot = state.composed
            .filter(|composed| composed.elapsed() < MAX_STEP * 2)
            .map(|composed| {
                let mut slot = composed + interval;
                // A slot a typical frame can no longer make moves on by whole periods.
                while slot < Instant::now() + typical { slot += period; }
                slot
            });
        if let Some(slot) = slot {
            let start = slot.checked_sub(lead).unwrap_or(slot);
            let sleep = start.saturating_duration_since(Instant::now());
            if !sleep.is_zero() {
                std::thread::sleep(sleep);
                stats.lead_us.add(sleep);
            }
        }
        let top = Instant::now();
        // Motion time is when the frame reaches the screen. From rest (or after a long pause)
        // the first frame moves by one frame interval, the step the following frames take.
        let dt = match (slot, state.last_sample) {
            (Some(slot), Some(last)) => slot.saturating_duration_since(last),
            _ => interval,
        }.clamp(Duration::from_millis(1), MAX_STEP).as_secs_f64();
        for (offset, sheet) in offsets.iter_mut().zip(&sheets) {
            *offset = if instant { sheet.to } else { chase(*offset, sheet.to, dt, f64::from(cell)) };
        }
        let settled = offsets.iter().zip(&sheets).all(|(offset, sheet)| *offset == sheet.to);
        let batch: Vec<(usize, GridPoint)> = tracks.iter().enumerate().filter_map(|(at, track)| {
            let point = if settled { track.goal } else { track.at(&offsets, &sheets, grid) };
            (drawn[at] != point).then_some((at, point))
        }).collect();
        stats.frames += 1;
        if !batch.is_empty() {
            frame.validate_view(view)?;
            let write_started = Instant::now();
            // A list frame: posted list moves, then one IFolderView read. Explorer answers it only
            // after the moves (one message queue), so it proves where one moved icon now is.
            let mut listed = false;
            if use_list {
                let moves: Vec<(i32, POINT)> = batch.iter()
                    .map(|(at, p)| (list_index[*at], POINT { x: p.x, y: p.y })).collect();
                if view.post_list_positions(&moves) {
                    let (probe, want) = batch[stats.frames as usize % batch.len()];
                    listed = view.pidl_positions(&[&pidls[probe]]).ok()
                        .and_then(|read| read.first().copied())
                        .is_some_and(|p| p.x == want.x && p.y == want.y);
                    if listed {
                        state.list_rejections = 0;
                    } else {
                        state.list_rejections += 1;
                        stats.list_rejected += 1;
                        state.indices_checked = None;
                        stats.stale_identity = true;
                        tracing::warn!(index = list_index[probe], rejections = state.list_rejections,
                            "a list move was not applied; this pass continues through IFolderView");
                    }
                }
                use_list = listed;
            }
            if listed {
                stats.list_frames += 1;
            } else {
                let writes: Vec<(&ChildPidl, POINT)> = batch.iter()
                    .map(|(at, point)| (&pidls[*at], POINT { x: point.x, y: point.y })).collect();
                view.position_pidls(&writes).map_err(|e| format!("SelectAndPositionItems: {:#x}", e.code().0 as u32))?;
                stats.commit_frames += 1;
            }
            stats.write_us.add(write_started.elapsed());
            stats.writes += 1;
            stats.icon_writes += batch.len() as u32;
            if stats.first_write_us.is_none() {
                stats.first_write_us = Some(started.elapsed().as_micros() as u64);
                stats.request_to_first_write_us = requested_at.map(|at| at.elapsed().as_micros() as u64);
            }
            let mut touched = vec![false; sheets.len()];
            for &(at, point) in &batch {
                drawn[at] = point;
                if listed { state.uncommitted.insert(tracks[at].key.clone(), point); }
                else { state.uncommitted.remove(&tracks[at].key); }
                if let Path::Rigid { sheet, .. } | Path::Blend { sheet, .. } = tracks[at].path {
                    touched[sheet] = true;
                }
            }
            let paint_started = Instant::now();
            if listed {
                // The list invalidated the cells it moved; this frame is shown once they are painted.
                if !view.paint_within(PAINT_WAIT_MS) { stats.paint_timeouts += 1; }
                stats.paint_us.add(paint_started.elapsed());
            } else {
                let rects: Vec<GridRect> = sheets.iter().zip(&touched)
                    .filter(|(_, touched)| **touched).map(|(sheet, _)| sheet.screen_rect).collect();
                if !rects.is_empty() {
                    if !view.repaint_regions_within(&rects, PAINT_WAIT_MS) { stats.paint_timeouts += 1; }
                    stats.paint_us.add(paint_started.elapsed());
                }
            }
        }
        let cost = top.elapsed();
        if !batch.is_empty() { state.record_cost(cost_key, cost); }
        for (offset, sheet) in offsets.iter().zip(&sheets) {
            if *offset == sheet.to {
                state.offsets.remove(&sheet.id);
            } else {
                state.offsets.insert(sheet.id, Offset { y: *offset, cell, content: sheet.screen_content });
            }
        }
        if settled {
            tracing::debug!(target: "cleardesk::frames", frame = stats.frames, dt_us = (dt * 1e6) as u64,
                icons = batch.len(), cost_us = cost.as_micros() as u64, "native scroll frame (settled)");
            state.last_sample = None;
            state.composed = None;
            break;
        }
        // The compositor frame that shows this write; the next frame is scheduled from it.
        let wait_started = Instant::now();
        state.waiter.wait();
        let shown = Instant::now();
        stats.wait_us.add(shown - wait_started);
        if !batch.is_empty() && stats.first_shown_us.is_none() {
            stats.first_shown_us = Some(shown.saturating_duration_since(started).as_micros() as u64);
            stats.request_to_first_shown_us = requested_at.map(|at| shown.saturating_duration_since(at).as_micros() as u64);
        }
        if let Some(previous) = state.composed {
            // Across a pass boundary (a new notch) the gap includes restarting the pass.
            let gap = shown.saturating_duration_since(previous);
            if first_frame { stats.restart_interval_us = Some(gap.as_micros() as u64); }
            else { stats.shown_interval_us.add(gap); }
        }
        if let Some(slot) = slot
            && (shown.max(slot) - shown.min(slot)) > period / 2
        {
            stats.off_slot += 1;
        }
        tracing::debug!(target: "cleardesk::frames", frame = stats.frames, dt_us = (dt * 1e6) as u64,
            icons = batch.len(), cost_us = cost.as_micros() as u64,
            slot_error_us = slot.map(|slot| if shown >= slot { (shown - slot).as_micros() as i64 } else { -((slot - shown).as_micros() as i64) }),
            offsets = ?offsets, "native scroll frame");
        state.composed = Some(shown);
        // The motion clock follows the planned slots; a frame without one (from rest) is placed
        // at the compositor frame that actually showed it.
        state.last_sample = Some(slot.unwrap_or(shown));
        first_frame = false;
        if !keep_going() {
            stats.interrupted = true;
            break;
        }
    }
    if !stats.interrupted {
        // Proves the id lists still named their icons. Yields to the next request at once.
        for (at, track) in tracks.iter().enumerate() {
            if !track.visible_goal || drawn[at] != track.goal { continue; }
            if !keep_going() { break; }
            match view.pidl_positions(&[&pidls[at]]) {
                Ok(read) if read.first().is_some_and(|p| p.x == track.goal.x && p.y == track.goal.y) => stats.verified += 1,
                _ => { stats.stale_identity = true; break; }
            }
        }
    }
    for (at, track) in tracks.iter().enumerate() {
        if let Some(&item) = index.get(&track.key) {
            items[item].position = POINT { x: drawn[at].x, y: drawn[at].y };
        }
    }
    let mut report = PlaceReport { requested: tracks.len(), ..Default::default() };
    report.applied = tracks.iter().zip(&drawn)
        .map(|(track, point)| (track.name.clone(), POINT { x: point.x, y: point.y }, true)).collect();
    Ok((report, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(from: f64, to: f64, hz: f64, cell: f64) -> Vec<f64> {
        let mut path = vec![from];
        let mut y = from;
        while y != to && path.len() < 1000 {
            y = chase(y, to, 1.0 / hz, cell);
            path.push(y);
        }
        path
    }

    #[test]
    fn a_notch_moves_on_its_first_frame_decelerates_and_lands_exactly() {
        for hz in [60.0, 144.0, 180.0] {
            let path = run(0.0, 109.0, hz, 109.0);
            assert_eq!(*path.last().unwrap(), 109.0);
            assert!(path[1] >= 5.0, "{hz} Hz: first frame moved {}", path[1]);
            let steps: Vec<f64> = path.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(steps.iter().all(|s| *s > 0.0), "{hz} Hz: {steps:?}");
            // Decelerating: no step is larger than the one before, except the landing.
            assert!(steps[..steps.len() - 1].windows(2).all(|w| w[1] <= w[0] + 1e-9), "{hz} Hz: {steps:?}");
            let ms = (path.len() - 1) as f64 * 1000.0 / hz;
            assert!((80.0..=170.0).contains(&ms), "{hz} Hz: settled after {ms} ms");
        }
    }

    #[test]
    fn frames_are_spaced_by_whole_refresh_periods_that_fit_the_slowest_frame() {
        let ms = |v: f64| Duration::from_secs_f64(v / 1000.0);
        // The 38-icon fence on the 180 Hz display, real input: list frames of 6–15 ms, median 8.6.
        let period = ms(1000.0 / 180.0);
        let (ticks, interval, lead) = schedule(period, ms(8.6), ms(14.4));
        assert_eq!(ticks, 3);
        assert!((interval.as_secs_f64() * 1000.0 - 16.667).abs() < 0.01);
        assert!(interval >= ms(14.4) + COST_MARGIN, "frames overlap");
        // A frame is shown on the first refresh after it completes. The typical frame completes
        // half a period before its slot, inside the one period that shows it at the slot; a
        // lead sized for the slowest frame (15.4 ms) completed it 6.8 ms early, a period early.
        let typical_done = lead - ms(8.6);
        assert!(typical_done < period && (typical_done.as_secs_f64() - period.as_secs_f64() / 2.0).abs() < 1e-6);
        // 60 Hz: every refresh, even when the centred start would precede the previous slot.
        let (ticks, interval, lead) = schedule(ms(1000.0 / 60.0), ms(10.5), ms(11.5));
        assert_eq!(ticks, 1);
        assert_eq!(lead, interval);
        assert!(lead - ms(10.5) < interval);
        // 144 Hz: every second refresh. A light frame on a 60 Hz display never waits two.
        assert_eq!(schedule(ms(1000.0 / 144.0), ms(10.5), ms(11.5)).0, 2);
        assert_eq!(schedule(ms(1000.0 / 60.0), ms(2.0), ms(3.0)).0, 1);
    }

    #[test]
    fn frame_costs_are_kept_per_fence() {
        let (big, small) = (FenceId::from_u128(10), FenceId::from_u128(11));
        let mut state = ScrollState::default();
        for _ in 0..COST_SAMPLES { state.record_cost(Some(small), Duration::from_millis(5)); }
        for _ in 0..4 { state.record_cost(Some(big), Duration::from_millis(14)); }
        // The small fence's light frames do not shorten the large fence's frame spacing.
        assert_eq!(state.costs(Some(big)).1, Duration::from_millis(14));
        assert_eq!(state.costs(Some(small)).1, Duration::from_millis(5));
        assert_eq!(state.costs(None), (DEFAULT_TYPICAL_COST, DEFAULT_COST));
        // Kept at rest: a new burst of the same fence starts from what was measured.
        state.clear();
        assert_eq!(state.costs(Some(big)).1, Duration::from_millis(14));
    }

    #[test]
    fn a_busy_explorer_does_not_keep_slowing_the_frames_after_it_recovers() {
        let ms = Duration::from_millis;
        let now = Instant::now();
        // Measured on real input: Explorer answered frames in 30-120 ms for ~4 s, then 8-10 ms.
        let mut samples: Vec<(Instant, Duration)> = [62, 119, 122, 85, 80].iter()
            .map(|&c| (now - ms(2500), ms(c).min(MAX_FRAME_COST))).collect();
        samples.extend([9, 8, 10, 9, 13].iter().map(|&c| (now - ms(100), ms(c))));
        let (typical, slow) = recent_costs(&samples, now).unwrap();
        assert_eq!((typical, slow), (ms(9), ms(13)));
        assert_eq!(schedule(ms(1000) / 180, typical, slow).0, 3);
        // While Explorer is slow the spacing stops at ~30 frames a second instead of 10.
        let busy: Vec<(Instant, Duration)> = [62, 119, 122].iter().map(|&c| (now, ms(c).min(MAX_FRAME_COST))).collect();
        let (typical, slow) = recent_costs(&busy, now).unwrap();
        let (ticks, interval, _) = schedule(ms(1000) / 180, typical, slow);
        assert!(interval <= MAX_FRAME_COST && ticks == 6, "{ticks} ticks, {interval:?}");
        // One slow frame among sixteen does not lower the frame rate of the burst.
        let mut burst: Vec<(Instant, Duration)> = (0..15).map(|_| (now, ms(9))).collect();
        burst.push((now, ms(16)));
        assert_eq!(schedule(ms(1000) / 180, ms(9), recent_costs(&burst, now).unwrap().1).0, 2);
    }

    #[test]
    fn a_reversal_answers_on_the_next_frame_and_another_notch_never_slows_down() {
        let (dt, cell) = (1.0 / 180.0, 109.0);
        let mut y = 0.0;
        for _ in 0..5 { y = chase(y, 109.0, dt, cell); }
        assert!(chase(y, 0.0, dt, cell) < y, "a reversal kept moving forward");
        let one = chase(y, 109.0, dt, cell) - y;
        let two = chase(y, 218.0, dt, cell) - y;
        assert!(two > one, "a second notch slowed the motion: {one} vs {two}");
    }

    fn fence(id: FenceId, content: GridRect, row: u32) -> FenceSpec {
        FenceSpec { id, title: "t".into(), rect: content, content, members: vec![], collapsed: false,
            scroll_row: row, moving: false, flow: ItemFlow::Row, auto_arrange: true, composited: false }
    }

    fn target(name: &str, point: GridPoint, id: FenceId, visible: bool) -> Target {
        Target {
            name: name.into(),
            point,
            state: if visible { ItemState::InFence { fence: id, slot: 0 } }
                else { ItemState::Parked { reason: ParkReason::Overflow, point } },
            owner: Owner::Fence(id),
            slot: 0,
            fence_position: None,
        }
    }

    /// Six members in one column, three rows visible, row 0 → row 2 in one request (a coalesced
    /// fast spin). Every offset on the way shows exactly the members whose unscrolled cell is
    /// inside, each inside the fence and none on top of another.
    #[test]
    fn a_multi_row_jump_moves_every_member_as_one_sheet_and_never_leaves_the_fence() {
        let grid = Grid::new(100, 100);
        let id = FenceId::from_u128(1);
        let content = GridRect::new(0, 0, 100, 300);
        let park = |slot: i32| GridPoint::new(5000, slot * 100);
        let names: Vec<String> = (0..6).map(|i| format!(r"C:\d\{i}.lnk")).collect();
        let key = |i: usize| ItemKey::from_parsing(&names[i]).as_str().to_owned();
        let virtual_cells: HashMap<_, _> = (0..6).map(|i| (key(i), GridPoint::new(0, i as i32 * 100))).collect();
        let positions: HashMap<_, _> = (0..6).map(|i| (key(i),
            if i < 3 { GridPoint::new(0, i as i32 * 100) } else { park(i as i32 - 3) })).collect();
        let targets: Vec<Target> = (0..6).map(|i| match i {
            2..=4 => target(&names[i], GridPoint::new(0, (i as i32 - 2) * 100), id, true),
            5 => target(&names[i], park(2), id, false),
            _ => target(&names[i], park(i as i32), id, false),
        }).collect();
        let sheets = sheets_for(&[fence(id, content, 2)], &[fence(id, content, 0)], &HashMap::new(), 100, GridPoint::default());
        assert_eq!(sheets.len(), 1);
        let tracks = plan_tracks(&targets, &positions, &virtual_cells, &sheets, grid);
        assert_eq!(tracks.len(), 6);
        assert!(tracks.iter().all(|t| matches!(t.path, Path::Rigid { .. })));
        for y in 0..=200 {
            let points: Vec<_> = tracks.iter().map(|t| t.at(&[f64::from(y)], &sheets, grid)).collect();
            let visible: Vec<_> = points.iter().filter(|p| p.x < 1000).collect();
            for p in &visible { assert!(inside(**p, content, grid), "offset {y}: {p:?}"); }
            for (i, a) in visible.iter().enumerate() {
                assert!(visible[i + 1..].iter().all(|b| a != b), "offset {y}: overlap");
            }
            let expected = (0..6).filter(|i| i * 100 - y >= 0 && i * 100 - y + 100 <= 300).count();
            assert_eq!(visible.len(), expected, "offset {y}");
        }
        let settled: Vec<_> = tracks.iter().map(|t| t.at(&[200.0], &sheets, grid)).collect();
        assert_eq!(settled, tracks.iter().map(|t| t.goal).collect::<Vec<_>>());
    }

    #[test]
    fn a_member_displaced_by_an_obstacle_blends_inside_the_fence() {
        let grid = Grid::new(100, 100);
        let id = FenceId::from_u128(2);
        let content = GridRect::new(0, 0, 200, 300);
        let name = r"C:\d\displaced.lnk";
        // Row 1 → row 0 would translate it to (0,200); an obstacle placed it at (100,200).
        let positions = HashMap::from([(ItemKey::from_parsing(name).as_str().to_owned(), GridPoint::new(0, 100))]);
        let targets = [target(name, GridPoint::new(100, 200), id, true)];
        let sheets = sheets_for(&[fence(id, content, 0)], &[fence(id, content, 1)], &HashMap::new(), 100, GridPoint::default());
        let tracks = plan_tracks(&targets, &positions, &HashMap::new(), &sheets, grid);
        assert!(matches!(tracks[0].path, Path::Blend { .. }));
        for y in (0..=100).rev() {
            let p = tracks[0].at(&[f64::from(y)], &sheets, grid);
            assert!(inside(p, content, grid), "offset {y}: {p:?}");
        }
        assert_eq!(tracks[0].at(&[0.0], &sheets, grid), GridPoint::new(100, 200));
    }

    #[test]
    fn an_interrupted_offset_continues_and_a_resized_fence_starts_from_its_row() {
        let id = FenceId::from_u128(3);
        let content = GridRect::new(0, 0, 100, 300);
        let fences = [fence(id, content, 2)];
        let previous = [fence(id, content, 1)];
        let kept = HashMap::from([(id, Offset { y: 137.0, cell: 100, content })]);
        let sheets = sheets_for(&fences, &previous, &kept, 100, GridPoint::default());
        assert_eq!((sheets[0].from, sheets[0].to), (137.0, 200.0));
        let resized = HashMap::from([(id, Offset { y: 137.0, cell: 100, content: GridRect::new(0, 0, 100, 400) })]);
        let sheets = sheets_for(&fences, &previous, &resized, 100, GridPoint::default());
        assert_eq!((sheets[0].from, sheets[0].to), (100.0, 200.0));
        assert!(sheets_for(&previous, &previous, &HashMap::new(), 100, GridPoint::default()).is_empty());
    }

    #[test]
    fn icons_outside_moving_fences_are_written_only_when_their_goal_changed() {
        let grid = Grid::new(100, 100);
        let id = FenceId::from_u128(4);
        let still = target(r"C:\d\still.lnk", GridPoint::new(0, 0), id, true);
        let moved = target(r"C:\d\moved.lnk", GridPoint::new(0, 100), id, true);
        let positions = HashMap::from([
            (ItemKey::from_parsing(&still.name).as_str().to_owned(), GridPoint::new(0, 0)),
            (ItemKey::from_parsing(&moved.name).as_str().to_owned(), GridPoint::new(0, 200)),
        ]);
        let tracks = plan_tracks(&[still, moved], &positions, &HashMap::new(), &[], grid);
        assert_eq!(tracks.len(), 1);
        assert!(matches!(tracks[0].path, Path::Goal));
        assert_eq!(tracks[0].at(&[], &[], grid), GridPoint::new(0, 100));
    }
}
