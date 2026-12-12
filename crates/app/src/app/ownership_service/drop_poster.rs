//! The drop deadline must not wait behind an IFolderView call on the ownership STA.
//! This thread only posts already-validated list moves; it owns no COM interfaces.
//!
//! Explorer lays the desktop out on mouse-up and pulls every off-screen parked member
//! on screen. The poster must already have a burst by then: waiting for the STA to
//! finish `parked_indices_hold` loses that race on a short drag.
//!
//! While the icons are dragged Explorer reads only its drag input and answers sent messages,
//! so every posted batch waits for the drop. Uncapped, a 1.5 s drag queued ~9000 moves (one
//! 3 s drag hit the 10 000-message queue limit): Explorer handled all of them after the drop
//! before it painted the dropped icon or answered the STA. Each drag batch is therefore
//! followed by a hover-time tag, and the queued drag batches stop at `MAX_QUEUED_DRAG`.

use super::{DisplayChange, GridPoint, GridRect, HWND, POINT, Request, desktop_view, msg, window};
use pecofence_platform::sysparams;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc::Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Drag batches left queued behind Explorer's drag loop: enough to beat the drop layout
/// without building a backlog or hitting Windows' 10 000-message queue limit.
const MAX_QUEUED_DRAG: usize = 16;
/// Hard ceiling on posted messages kept queued in Explorer (Windows' limit is 10 000).
const MAX_QUEUED_MESSAGES: usize = 4800;
/// Bounded wait for Explorer to answer a sent message check before treating it as busy.
const PROBE_WAIT_MS: u32 = 15;
/// Distinct tags. More than the queued batches, so a tag still queued is never reused.
const TAG_SPAN: u32 = 64;
/// Idle time before the list gets its own hover time back.
const RESTORE_AFTER: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub(super) struct Plan {
    pub list: isize,
    pub targets: Vec<(i32, POINT)>,
    pub count: i32,
    pub origin: GridPoint,
    pub display_revision: u64,
    /// Screen-coordinate cells occupied by icons other than the dragged selection.
    pub blocked: Vec<GridRect>,
}

struct Burst {
    plan: Plan,
    until: Option<Instant>,
    next: Instant,
    posts: u32,
    busy_posted: bool,
    /// The serial this burst started with: its own drag tags count against the cap.
    id: u64,
    /// Drag ticks skipped because `MAX_QUEUED_DRAG` batches were still queued.
    held: u32,
}

struct PendingRelease {
    until: Instant,
}

#[derive(Default)]
struct State {
    serial: u64,
    input_revision: u64,
    can_arm: bool,
    /// True once the held desktop press actually moved past `drag_threshold()` (or released as
    /// a drag), preventing stationary clicks from flooding Explorer's message queue.
    drag_started: bool,
    burst: Option<Burst>,
    stopped: bool,
    ready: Option<Plan>,
    press: Option<POINT>,
    pending_release: Option<PendingRelease>,
}

impl State {
    fn invalidate(&mut self, reason: &str) {
        self.serial = self.serial.wrapping_add(1);
        if let Some(burst) = self.burst.take() {
            tracing::info!(gesture = self.input_revision, posts = burst.posts, held = burst.held, reason,
                "independent parked posting stopped");
        }
    }

    fn cancel(&mut self, reason: &str) {
        self.can_arm = false;
        self.drag_started = false;
        self.pending_release = None;
        self.press = None;
        self.invalidate(reason);
    }

    fn discard(&mut self, reason: &str) {
        self.drag_started = false;
        self.ready = None;
        self.pending_release = None;
        self.invalidate(reason);
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    display: Arc<DisplayChange>,
    invalidated: Arc<AtomicBool>,
    sender: Sender<Request>,
}

#[derive(Clone)]
pub(super) struct Control(Arc<Shared>);

impl Control {
    pub fn begin(&self, revision: u64, desktop_source: bool, point: POINT) {
        let mut state = self.0.state.lock().unwrap();
        let had_burst = state.burst.is_some();
        state.cancel("next press");
        state.input_revision = revision;
        state.press = Some(point);
        state.can_arm = desktop_source && !state.stopped;
        // Wait until the pointer crosses the drag threshold (or releases non-stationary) before
        // starting the 8ms ListView position burst, so ordinary clicks post 0 messages.
        if had_burst {
            self.0.wake.notify_one();
        }
    }

    /// Arms the drag burst once the held pointer actually moves beyond `drag_threshold()`.
    pub fn begin_drag(&self, point: POINT) {
        let mut state = self.0.state.lock().unwrap();
        if !state.can_arm || state.stopped || state.drag_started {
            return;
        }
        let threshold = window::drag_threshold();
        let moved = state.press.is_some_and(|p| {
            (point.x - p.x).abs() > threshold.0 || (point.y - p.y).abs() > threshold.1
        });
        if !moved {
            return;
        }
        state.drag_started = true;
        if start_from_ready(&self.0, &mut state, None) {
            self.0.wake.notify_one();
        }
    }

    /// Last census parked moves. Mouse-down/drag and mouse-up arm from this without waiting for COM.
    pub fn publish(&self, plan: Plan) {
        let mut state = self.0.state.lock().unwrap();
        state.ready = Some(plan);
        if state.burst.is_some() {
            self.0.wake.notify_one();
            return;
        }
        if state.can_arm && state.drag_started {
            start_from_ready(&self.0, &mut state, None);
        } else if let Some(pending) = state.pending_release.take() {
            if Instant::now() < pending.until {
                start_from_ready(&self.0, &mut state, Some(pending.until));
            }
        }
        self.0.wake.notify_one();
    }

    pub fn release(&self, point: POINT, on_desktop: bool) {
        let mut state = self.0.state.lock().unwrap();
        let had_burst = state.burst.is_some();
        state.can_arm = false;
        let press = state.press;
        let threshold = window::drag_threshold();
        let stationary_click = press.is_some_and(|p| {
            (point.x - p.x).abs() <= threshold.0 && (point.y - p.y).abs() <= threshold.1
        });
        if stationary_click {
            state.cancel("stationary click");
            if had_burst {
                self.0.wake.notify_one();
            }
            return;
        }
        state.drag_started = false;
        let blocked_hit = state.burst.as_ref()
            .map(|burst| drop_is_blocked(&burst.plan.blocked, point, press))
            .or_else(|| state.ready.as_ref().map(|plan| drop_is_blocked(&plan.blocked, point, press)))
            .unwrap_or(false);
        let only_moves = on_desktop && !modified() && !blocked_hit;
        if only_moves {
            let now = Instant::now();
            let until = now + Duration::from_millis(300);
            if let Some(burst) = state.burst.as_mut() {
                burst.until = Some(until);
                burst.next = now;
                burst.busy_posted = false;
                tracing::info!(gesture = state.input_revision, "independent parked posting released");
            } else if start_from_ready(&self.0, &mut state, Some(until)) {
                // Armed from the last census; either STA hadn't finished or the drag was fast.
            } else {
                state.pending_release = Some(PendingRelease { until });
                tracing::info!(gesture = state.input_revision, "independent parked posting awaiting plan");
            }
        } else {
            state.cancel("drop may change item inventory");
        }
        self.0.wake.notify_one();
    }

    pub fn cancel(&self) {
        let mut state = self.0.state.lock().unwrap();
        let had_burst = state.burst.is_some();
        state.cancel("pointer cancelled");
        if had_burst {
            self.0.wake.notify_one();
        }
    }

    /// Stops the burst. Keeps the last census plan so an active drag can re-arm without COM.
    pub fn invalidate(&self) {
        let mut state = self.0.state.lock().unwrap();
        let had_burst = state.burst.is_some();
        state.invalidate("placement or census changed");
        if state.can_arm && state.drag_started {
            start_from_ready(&self.0, &mut state, None);
        }
        if had_burst || state.burst.is_some() {
            self.0.wake.notify_one();
        }
    }

    /// The parked indices are no longer valid. Do not re-arm from the old plan.
    pub fn discard(&self) {
        self.0.state.lock().unwrap().discard("parked list discarded");
        self.0.wake.notify_one();
    }

    pub fn active(&self) -> bool {
        self.0.state.lock().unwrap().burst.as_ref()
            .is_some_and(|burst| burst.until.is_none_or(|until| Instant::now() < until))
    }
}

pub(super) struct DropPoster {
    pub control: Control,
    join: Option<JoinHandle<()>>,
}

impl DropPoster {
    pub fn start(display: Arc<DisplayChange>, invalidated: Arc<AtomicBool>, sender: Sender<Request>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()), wake: Condvar::new(), display, invalidated, sender,
        });
        let worker = shared.clone();
        let join = thread::Builder::new().name("desktop-drop-poster".into())
            .spawn(move || run(worker)).expect("start desktop drop poster");
        Self { control: Control(shared), join: Some(join) }
    }

    pub fn stop(&mut self) {
        {
            let mut state = self.control.0.state.lock().unwrap();
            state.cancel("shutdown");
            state.stopped = true;
        }
        self.control.0.wake.notify_one();
        if let Some(join) = self.join.take() { let _ = join.join(); }
    }
}

impl Drop for DropPoster {
    fn drop(&mut self) { self.stop(); }
}

fn drag_batch_cap(target_count: usize) -> usize {
    MAX_QUEUED_DRAG.min((MAX_QUEUED_MESSAGES / (target_count + 1)).max(1))
}

fn modified() -> bool {
    [msg::VK_CONTROL, msg::VK_SHIFT, msg::VK_MENU, msg::VK_ESCAPE]
        .into_iter().any(window::key_down_async)
}

fn drop_is_blocked(blocked: &[GridRect], point: POINT, press: Option<POINT>) -> bool {
    let at = GridPoint::new(point.x, point.y);
    let origin = press.map(|p| GridPoint::new(p.x, p.y));
    blocked.iter().any(|cell| cell.contains(at) && !origin.is_some_and(|o| cell.contains(o)))
}

fn start_burst(state: &mut State, plan: Plan, until: Option<Instant>) {
    state.serial = state.serial.wrapping_add(1);
    tracing::info!(gesture = state.input_revision, count = plan.targets.len(),
        "independent parked posting armed");
    if until.is_some() {
        tracing::info!(gesture = state.input_revision, "independent parked posting released");
    }
    state.burst = Some(Burst { plan, until, next: Instant::now(), posts: 0, busy_posted: false,
        id: state.serial, held: 0 });
}

fn start_from_ready(shared: &Shared, state: &mut State, until: Option<Instant>) -> bool {
    if state.burst.is_some() { return false; }
    let Some(plan) = state.ready.clone() else { return false; };
    if state.stopped || plan.targets.is_empty()
        || shared.invalidated.load(Ordering::Acquire)
        || !shared.display.ready(plan.display_revision)
    {
        return false;
    }
    start_burst(state, plan, until);
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TagState {
    /// Not yet known whether this list keeps a hover time it was given.
    Unchecked,
    /// Tags are counted. `base + offset` is the value of a tag, `original` the list's own value.
    Ready { base: u32, original: u32 },
    /// No tags on this list: drag batches are posted as before, uncapped.
    Off,
}

/// The probe sits past every tag offset, so a probe still queued is never read as a tag.
const PROBE_OFFSET: u32 = TAG_SPAN + 1;

/// Hover-time tags behind drag batches. Explorer answers a sent LVM_GETHOVERTIME before its
/// queued posts, so the value read shows the last tag, and every batch before it, it handled.
/// The tags differ from the list's own hover time by at most `PROBE_OFFSET` ms and it gets its
/// value back once the poster is idle; the hover time only matters in single-click mode.
struct Tags {
    list: isize,
    state: TagState,
    /// Tags posted and not yet seen handled, oldest first, with the burst that posted each.
    pending: VecDeque<(u32, u64)>,
    next: u32,
    /// The list holds (or will hold) a tag instead of its own hover time.
    dirty: bool,
    /// A probe whose send timed out, with the list's own value, until a read resolves it.
    probing: Option<(u32, u32)>,
}

impl Tags {
    fn new() -> Self {
        Self { list: 0, state: TagState::Unchecked, pending: VecDeque::new(), next: 0, dirty: false,
            probing: None }
    }

    /// A new list (an Explorer restart): its predecessor's tags went with it.
    fn for_list(&mut self, list: HWND) {
        if self.list != list.0 as isize {
            *self = Self::new();
            self.list = list.0 as isize;
        }
    }

    /// Sets a probe and reads it back once; a list that does not keep it gets no tags.
    fn check(&mut self, list: HWND) {
        let Some(read) = desktop_view::list_hover_time_within(list, PROBE_WAIT_MS) else { return };
        // A probe whose send timed out may still have been handled.
        let original = match self.probing.take() {
            Some((original, probe)) if read == probe => original,
            _ => read,
        };
        // HOVER_DEFAULT (-1) means the system hover time: tags then sit just above that.
        let base = if original == u32::MAX { sysparams::mouse_hover_time_ms() } else { original };
        let Some(probe) = base.checked_add(PROBE_OFFSET)
            .filter(|probe| *probe != u32::MAX && *probe != original) else {
            self.disable(original, "hover time out of range");
            return;
        };
        self.probing = Some((original, probe));
        let Some(replaced) = desktop_view::set_list_hover_time_within(list, probe, PROBE_WAIT_MS) else { return };
        self.probing = None;
        let kept = desktop_view::list_hover_time_within(list, PROBE_WAIT_MS);
        if replaced != read || kept != Some(probe) {
            // Not ours to leave changed: put back what the list held first.
            let _ = desktop_view::set_list_hover_time_within(list, original, PROBE_WAIT_MS);
            self.disable(original, "the list does not keep a hover time");
            return;
        }
        self.state = TagState::Ready { base, original };
        // A failed put-back is retried by the idle restore.
        self.dirty = desktop_view::set_list_hover_time_within(list, original, PROBE_WAIT_MS) != Some(probe);
    }

    fn disable(&mut self, value: u32, reason: &'static str) {
        tracing::info!(value, reason, "drag batches posted without queue tags");
        self.state = TagState::Off;
        self.pending.clear();
        self.dirty = false;
        self.probing = None;
    }

    /// Drops every tag up to the one the list now holds: Explorer has handled those batches.
    fn observe(&mut self, value: u32) {
        let TagState::Ready { base, original } = self.state else { return };
        if value == original { return; }
        match value.checked_sub(base).filter(|offset| (1..=PROBE_OFFSET).contains(offset)) {
            Some(offset) => {
                if let Some(at) = self.pending.iter().position(|(tag, _)| *tag == offset) {
                    self.pending.drain(..=at);
                }
            }
            // Someone else set it (a settings change): theirs to keep.
            None => self.disable(value, "the list hover time changed"),
        }
    }

    /// Total tagged batches still queued in Explorer across all bursts, when tags are counted.
    fn total_queued(&self) -> Option<usize> {
        matches!(self.state, TagState::Ready { .. }).then_some(self.pending.len())
    }

    /// The tag to post behind the next drag batch. None also when `TAG_SPAN` tags are still
    /// queued: one more would repeat a queued tag (the batch is then posted untagged).
    fn next_tag(&mut self, burst: u64) -> Option<u32> {
        let TagState::Ready { base, .. } = self.state else { return None };
        if self.pending.len() >= TAG_SPAN as usize { return None; }
        self.next = self.next % TAG_SPAN + 1;
        self.pending.push_back((self.next, burst));
        self.dirty = true;
        Some(base + self.next)
    }

    /// Puts the list's own hover time back once Explorer handled every tag.
    fn restore(&mut self, list: HWND) {
        let TagState::Ready { original, .. } = self.state else { self.dirty = false; return };
        if let Some(value) = desktop_view::list_hover_time_within(list, PROBE_WAIT_MS) { self.observe(value); }
        if !self.pending.is_empty() || !self.dirty { return; }
        if desktop_view::set_list_hover_time_within(list, original, PROBE_WAIT_MS).is_some() {
            self.dirty = desktop_view::list_hover_time_within(list, PROBE_WAIT_MS) != Some(original);
        }
    }
}

fn run(shared: Arc<Shared>) {
    let mut tags = Tags::new();
    // When an idle poster gives the list its own hover time back.
    let mut restore_at: Option<Instant> = None;
    let mut state = shared.state.lock().unwrap();
    loop {
        if state.stopped {
            if tags.dirty && let TagState::Ready { original, .. } = tags.state {
                // Queued behind the last batch, so nothing still queued overwrites it.
                desktop_view::post_list_hover_time(HWND(tags.list as *mut core::ffi::c_void), original);
            }
            break;
        }
        let Some(burst) = state.burst.as_ref() else {
            if !tags.dirty {
                restore_at = None;
                state = shared.wake.wait(state).unwrap();
                continue;
            }
            // A published plan also wakes this thread: the deadline is kept, not restarted.
            let at = *restore_at.get_or_insert_with(|| Instant::now() + RESTORE_AFTER);
            let now = Instant::now();
            if now < at {
                state = shared.wake.wait_timeout(state, at - now).unwrap().0;
                continue;
            }
            restore_at = None;
            drop(state);
            let list = HWND(tags.list as *mut core::ffi::c_void);
            if window::is_window(list) { tags.restore(list); } else { tags = Tags::new(); }
            state = shared.state.lock().unwrap();
            continue;
        };
        restore_at = None;
        let now = Instant::now();
        if burst.until.is_some_and(|until| now >= until) {
            state.cancel("drop window elapsed");
            continue;
        }
        if now < burst.next {
            let wait = burst.next - now;
            state = shared.wake.wait_timeout(state, wait).unwrap().0;
            continue;
        }
        let serial = state.serial;
        let list = HWND(burst.plan.list as *mut core::ffi::c_void);
        let origin = burst.plan.origin;
        let revision = burst.plan.display_revision;
        // Neither a bounded cross-process wait nor a COM call holds the control lock.
        // Mouse-up/cancel can therefore supersede this check immediately.
        drop(state);
        let valid = window::is_window(list) && shared.display.ready(revision)
            && !shared.invalidated.load(Ordering::Acquire)
            && window::client_to_screen(list, POINT::default()) == POINT { x: origin.x, y: origin.y };
        let count = valid.then(|| desktop_view::list_count_within(list, PROBE_WAIT_MS)).flatten();
        tags.for_list(list);
        // A busy Explorer that did not answer the count would not answer this either.
        if count.is_some() {
            match tags.state {
                TagState::Unchecked => tags.check(list),
                TagState::Ready { .. } => if let Some(value) = desktop_view::list_hover_time_within(list, PROBE_WAIT_MS) {
                    tags.observe(value);
                },
                TagState::Off => {}
            }
        }
        state = shared.state.lock().unwrap();
        if state.serial != serial || state.stopped { continue; }
        if !valid || !shared.display.ready(revision) || shared.invalidated.load(Ordering::Acquire)
            || count.is_some_and(|count| state.burst.as_ref().is_some_and(|burst| count != burst.plan.count))
        {
            state.discard("list or placement frame invalidated");
            shared.invalidated.store(true, Ordering::Release);
            let _ = shared.sender.send(Request::Reconcile);
            continue;
        }
        if modified() {
            state.cancel("modifier or escape");
            continue;
        }
        let burst = state.burst.as_mut().unwrap();
        let dragging = burst.until.is_none();
        burst.next = Instant::now() + Duration::from_millis(if dragging { 8 } else { 6 });
        // Physical mouse-up often beats the UI release(). Explorer's drop layout runs in
        // that gap; skipping the post here is what left the scatter on screen.
        if burst.until.is_some_and(|until| Instant::now() >= until) { continue; }
        // Leave one batch queued while Explorer is busy, rather than filling its queue with
        // thousands of repeats during a stalled drag. A reply allows the next batch again.
        if count.is_none() && burst.busy_posted { continue; }
        // Cap queued batches across both drag and release phases so large parked sets can
        // never overflow Explorer's 10 000-message queue and trigger a multi-second stall.
        let max_batches = drag_batch_cap(burst.plan.targets.len());
        if tags.total_queued().is_some_and(|queued| queued >= max_batches)
            || (!dragging && tags.state == TagState::Off && burst.posts >= (max_batches * 2) as u32)
        {
            burst.held += 1;
            continue;
        }
        burst.busy_posted = count.is_none();
        // Keep the lock across these non-blocking posts, so cancel returns only after the last
        // old-frame batch. The next placement pass can then publish its own positions.
        if desktop_view::post_list_positions(list, &burst.plan.targets) {
            burst.posts += 1;
            if let Some(tag) = tags.next_tag(burst.id)
                && !desktop_view::post_list_hover_time(list, tag)
            {
                // Not queued, so never seen: forget it rather than wait for it.
                tags.pending.pop_back();
            }
        } else if window::is_window(list) {
            // Explorer's message queue temporarily rejected posts. Stop this burst and wake
            // ParkingWatch without discarding the valid census cache.
            state.cancel("list post failed");
            let _ = shared.sender.send(Request::Park);
        } else {
            state.discard("list post failed");
            shared.invalidated.store(true, Ordering::Release);
            let _ = shared.sender.send(Request::Reconcile);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Phase { Idle, Dragging, Releasing }

    impl Control {
        fn for_test() -> Self {
            let (sender, _) = mpsc::channel();
            Control(Arc::new(Shared {
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
                display: Arc::new(DisplayChange::default()),
                invalidated: Arc::new(AtomicBool::new(false)),
                sender,
            }))
        }

        fn phase(&self) -> Phase {
            match &self.0.state.lock().unwrap().burst {
                None => Phase::Idle,
                Some(burst) if burst.until.is_none() => Phase::Dragging,
                Some(_) => Phase::Releasing,
            }
        }

        fn holding(&self) -> bool { self.0.state.lock().unwrap().can_arm }

        fn has_ready(&self) -> bool { self.0.state.lock().unwrap().ready.is_some() }

        fn awaiting_plan(&self) -> bool { self.0.state.lock().unwrap().pending_release.is_some() }
    }

    fn point(x: i32, y: i32) -> POINT { POINT { x, y } }

    fn plan(blocked: Vec<GridRect>) -> Plan {
        Plan {
            list: 1,
            targets: vec![(3, POINT { x: 20_000, y: 0 })],
            count: 10,
            origin: GridPoint::new(0, 0),
            display_revision: 0,
            blocked,
        }
    }

    #[test]
    fn a_desktop_press_stays_idle_until_drag_threshold_then_arms_without_com() {
        let poster = Control::for_test();
        poster.publish(plan(Vec::new()));
        poster.begin(1, true, point(40, 40));
        assert_eq!(poster.phase(), Phase::Idle);
        assert!(poster.holding());
        assert!(!poster.active());
        // Sub-threshold jitter does not arm a burst.
        poster.begin_drag(point(42, 42));
        assert_eq!(poster.phase(), Phase::Idle);
        // Crossing the drag threshold arms immediately from ready plan.
        poster.begin_drag(point(60, 40));
        assert_eq!(poster.phase(), Phase::Dragging);
        assert!(poster.active());
    }

    #[test]
    fn a_release_before_the_sta_arm_still_starts_the_drop_window() {
        let poster = Control::for_test();
        poster.publish(plan(Vec::new()));
        poster.begin(1, true, point(40, 40));
        poster.begin_drag(point(60, 60));
        poster.release(point(80, 80), true);
        assert_eq!(poster.phase(), Phase::Releasing);
        assert!(!poster.holding());
        assert!(poster.active());
    }

    #[test]
    fn a_release_with_no_burst_yet_uses_the_ready_plan() {
        let poster = Control::for_test();
        poster.publish(plan(Vec::new()));
        poster.begin(1, true, point(40, 40));
        poster.0.state.lock().unwrap().burst = None;
        poster.release(point(80, 80), true);
        assert_eq!(poster.phase(), Phase::Releasing);
        assert!(poster.active());
    }

    #[test]
    fn placement_invalidate_rearms_active_drag_only_and_skips_stationary_press() {
        let poster = Control::for_test();
        poster.publish(plan(Vec::new()));
        poster.begin(1, true, point(40, 40));
        // Stationary press (no drag started): invalidate must NOT spuriously arm a burst.
        poster.invalidate();
        assert_eq!(poster.phase(), Phase::Idle);
        // Active drag: invalidate keeps hold + drag state and re-arms from ready.
        poster.begin_drag(point(70, 40));
        assert_eq!(poster.phase(), Phase::Dragging);
        poster.invalidate();
        assert!(poster.holding());
        assert_eq!(poster.phase(), Phase::Dragging);
        assert!(poster.has_ready());
    }

    #[test]
    fn discarding_the_list_does_not_arm_a_stale_plan() {
        let poster = Control::for_test();
        poster.publish(plan(Vec::new()));
        poster.begin(1, true, point(40, 40));
        poster.begin_drag(point(60, 60));
        poster.discard();
        assert!(poster.holding());
        assert_eq!(poster.phase(), Phase::Idle);
        assert!(!poster.has_ready());
        poster.begin(2, true, point(40, 40));
        poster.begin_drag(point(70, 70));
        assert_eq!(poster.phase(), Phase::Idle);
    }

    #[test]
    fn dropping_on_another_icon_stops_blind_posting() {
        let cell = GridRect::new(100, 100, 200, 200);
        let poster = Control::for_test();
        poster.publish(plan(vec![cell]));
        poster.begin(1, true, point(40, 40));
        poster.release(point(150, 150), true);
        assert_eq!(poster.phase(), Phase::Idle);
        assert!(!poster.active());
    }

    #[test]
    fn dropping_back_on_the_press_cell_is_still_a_position_move() {
        let cell = GridRect::new(0, 0, 100, 100);
        let poster = Control::for_test();
        poster.publish(plan(vec![cell]));
        poster.begin(1, true, point(40, 40));
        poster.release(point(50, 50), true);
        assert_eq!(poster.phase(), Phase::Releasing);
    }

    #[test]
    fn a_fence_press_does_not_arm() {
        let poster = Control::for_test();
        poster.publish(plan(Vec::new()));
        poster.begin(1, false, point(40, 40));
        assert_eq!(poster.phase(), Phase::Idle);
        assert!(!poster.holding());
    }

    /// Tags on a list whose hover time is HOVER_DEFAULT with a 400 ms system hover time.
    fn ready_tags() -> Tags {
        let mut tags = Tags::new();
        tags.state = TagState::Ready { base: 400, original: u32::MAX };
        tags
    }

    #[test]
    fn tags_cycle_without_repeating_one_that_is_still_queued() {
        let mut tags = ready_tags();
        for round in 0..10 {
            let values: Vec<u32> = (0..MAX_QUEUED_DRAG).map(|_| tags.next_tag(round).unwrap()).collect();
            let distinct: std::collections::HashSet<_> = values.iter().collect();
            assert_eq!(distinct.len(), values.len(), "round {round}");
            // Within the span, never the list's own value or the probe.
            assert!(values.iter().all(|v| (401..=400 + TAG_SPAN).contains(v)), "round {round}: {values:?}");
            tags.observe(*values.last().unwrap());
            assert!(tags.pending.is_empty());
        }
        // With TAG_SPAN tags queued the next batch goes untagged rather than repeat one.
        for _ in 0..TAG_SPAN { assert!(tags.next_tag(99).is_some()); }
        assert_eq!(tags.next_tag(99), None);
    }

    #[test]
    fn a_hover_time_someone_else_set_turns_the_tags_off_and_is_kept() {
        let mut tags = ready_tags();
        tags.next_tag(1);
        tags.observe(1_000);
        assert_eq!(tags.state, TagState::Off);
        assert!(!tags.dirty, "their value must not be overwritten");
        assert_eq!(tags.total_queued(), None, "no cap without tags");
        assert_eq!(tags.next_tag(1), None);
    }

    #[test]
    fn a_new_desktop_list_starts_unchecked() {
        let mut tags = ready_tags();
        tags.list = 5;
        tags.next_tag(1);
        tags.for_list(HWND(5 as *mut core::ffi::c_void));
        assert_eq!(tags.pending.len(), 1);
        tags.for_list(HWND(6 as *mut core::ffi::c_void));
        assert_eq!(tags.state, TagState::Unchecked);
        assert!(tags.pending.is_empty() && !tags.dirty);
    }

    #[test]
    fn drop_is_blocked_ignores_the_cell_that_contained_the_press() {
        let cell = GridRect::new(0, 0, 100, 100);
        let other = GridRect::new(200, 200, 300, 300);
        assert!(!drop_is_blocked(&[cell, other], point(20, 20), Some(point(40, 40))));
        assert!(drop_is_blocked(&[cell, other], point(250, 250), Some(point(40, 40))));
        assert!(drop_is_blocked(&[cell, other], point(20, 20), None));
    }

    #[test]
    fn cancel_clears_stale_press_and_drag_cap_stays_below_windows_queue_limit() {
        let cell = GridRect::new(0, 0, 100, 100);
        let poster = Control::for_test();
        poster.publish(plan(vec![cell]));
        poster.begin(1, true, point(40, 40));
        poster.cancel();
        // A subsequent release without begin (e.g. drag-out from a fence) uses the drop point,
        // not a stale desktop press inside `cell`.
        poster.release(point(50, 50), true);
        assert_eq!(poster.phase(), Phase::Idle);
        assert_eq!(drag_batch_cap(145), MAX_QUEUED_DRAG);
        assert!(drag_batch_cap(500) * 501 <= MAX_QUEUED_MESSAGES);
    }

    #[test]
    fn stationary_desktop_click_cancels_instead_of_bursting() {
        let poster = Control::for_test();
        poster.publish(plan(Vec::new()));
        poster.begin(1, true, point(40, 40));
        assert_eq!(poster.phase(), Phase::Idle);
        poster.release(point(41, 41), true);
        assert_eq!(poster.phase(), Phase::Idle);
        assert!(!poster.active());
        assert!(!poster.awaiting_plan());
    }

    #[test]
    fn total_queued_counts_across_bursts_to_prevent_queue_overflow() {
        let mut tags = ready_tags();
        for _ in 0..10 {
            tags.next_tag(1);
        }
        for _ in 0..6 {
            tags.next_tag(2);
        }
        assert_eq!(tags.total_queued(), Some(16));
    }
}
