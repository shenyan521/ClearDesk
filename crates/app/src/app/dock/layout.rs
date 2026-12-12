use super::panel::PANEL_MIN_SCALE;
use super::*;
use pecofence_core::dock::DockPosition;
use std::time::{Duration, Instant};

pub(super) fn contains(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
pub(super) fn vertical(edge: DockPosition) -> bool {
    matches!(edge, DockPosition::Left | DockPosition::Right)
}

pub(super) fn anchored_panel_rect(anchor: (f32, f32), target: RECT, progress: f32) -> RECT {
    anchored_panel_rect_jelly(anchor, target, progress, 0.0, DockPosition::Bottom)
}

pub(super) fn anchored_panel_rect_jelly(
    anchor: (f32, f32),
    target: RECT,
    progress: f32,
    jelly: f32,
    edge: DockPosition,
) -> RECT {
    let p = progress.clamp(0.0, 1.12);
    let s = PANEL_MIN_SCALE + (1.0 - PANEL_MIN_SCALE) * p;
    let j = jelly.clamp(-0.14, 0.14);
    let (sx, sy) = if j.abs() < 1e-4 {
        (s, s)
    } else if vertical(edge) {
        (s * (1.0 + j), s / (1.0 + j))
    } else {
        (s / (1.0 + j), s * (1.0 + j))
    };
    let (ax, ay) = anchor;
    let left = (ax + (target.left as f32 - ax) * sx).round() as i32;
    let top = (ay + (target.top as f32 - ay) * sy).round() as i32;
    let right = (ax + (target.right as f32 - ax) * sx).round() as i32;
    let bottom = (ay + (target.bottom as f32 - ay) * sy).round() as i32;
    RECT {
        left,
        top,
        right: right.max(left + 1),
        bottom: bottom.max(top + 1),
    }
}

pub(super) fn panel_transition_alpha(progress: f32) -> u8 {
    let p = progress.clamp(0.0, 1.0);
    (p.powf(0.75) * 255.0).round().clamp(0.0, 255.0) as u8
}

pub(super) fn bar_layout(
    work: RECT,
    dpi: u32,
    settings: &DockSettings,
    count: usize,
) -> (RECT, usize, i32, i32, i32) {
    let d = |n: i32| n * dpi as i32 / 96;
    let pad = d(8);
    let v = vertical(settings.position);
    let major = if v {
        work.bottom - work.top
    } else {
        work.right - work.left
    };
    let minor = if v {
        work.right - work.left
    } else {
        work.bottom - work.top
    };
    let step = d(settings.icon_size as i32 + 12).min((major - 2 * pad).max(1));
    let usable = (major - 2 * pad).max(1);
    let visible = count.min((usable / step).max(1) as usize);
    // Scale the previous six-app bar as a whole, keeping icon size and thickness intact.
    let previous_slots = count.saturating_sub(COMMON_APP_SLOTS - 6) as i64;
    let target = (previous_slots * i64::from(step) + 2 * i64::from(pad)) * 3 / 2;
    let desired = (target - 2 * i64::from(pad)).min(i64::from(usable)) as i32;
    let pitch = (desired / visible.max(1) as i32).max(step);
    let length = (pitch * visible as i32 + 2 * pad).min(major);
    let reflection = if !v && settings.reflection { d(10) } else { 0 };
    let thick = (step + 2 * pad + reflection).min(minor);
    let (w, h) = if v { (thick, length) } else { (length, thick) };
    let mut x = work.left + (work.right - work.left - w) / 2;
    let mut y = work.top + (work.bottom - work.top - h) / 2;
    match settings.position {
        DockPosition::Bottom => y = work.bottom - h,
        DockPosition::Top => y = work.top,
        DockPosition::Left => x = work.left,
        DockPosition::Right => x = work.right - w,
    }
    (
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        visible,
        step,
        pad,
        pitch,
    )
}

pub(super) const EDGE_REVEAL_DELAY: Duration = Duration::from_millis(190);
pub(super) const LEAVE_RETRACT_DELAY: Duration = Duration::from_millis(180);
pub(super) const TASKBAR_BRIDGE_DELAY: Duration = Duration::from_millis(350);
pub(super) const LAUNCH_REVEAL_COOLDOWN: Duration = Duration::from_millis(800);

pub(super) fn hot_edge(edge: DockPosition, full: RECT, bar: RECT, x: i32, y: i32) -> bool {
    contains(full, x, y)
        && match edge {
            DockPosition::Bottom => y >= full.bottom - 2 && x >= bar.left && x < bar.right,
            DockPosition::Top => y < full.top + 2 && x >= bar.left && x < bar.right,
            DockPosition::Left => x < full.left + 2 && y >= bar.top && y < bar.bottom,
            DockPosition::Right => x >= full.right - 2 && y >= bar.top && y < bar.bottom,
        }
}

pub(super) fn is_desktop_class(name: &str) -> bool {
    matches!(
        name,
        "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32"
    )
}

pub(super) fn is_ignored_cover_class(name: &str) -> bool {
    is_desktop_class(name)
        || matches!(
            name,
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "Windows.UI.Core.CoreWindow"
                | "Shell_InputSwitchTopLevelWindow"
                | "ForegroundStaging"
                | "ApplicationManager_DesktopShellWindow"
                | "EdgeUiInputTopWndClass"
                | "EdgeUiInputWndClass"
                | "ClearDesk.NativeDock"
                | "ClearDesk.NativeDock.Panel"
                | "ClearDesk.Fence"
                | "ClearDesk.Widget"
                | "ClearDesk.DesktopSentinel"
                | "ClearDesk.Control"
                | "ClearDesk.Tray"
        )
}

pub(super) fn window_covers_dock(win: RECT, bar: RECT, full: RECT) -> bool {
    let w = win.right - win.left;
    let h = win.bottom - win.top;
    if w <= 0 || h <= 0 {
        return false;
    }
    let fullscreen = win.left <= full.left + 2
        && win.top <= full.top + 2
        && win.right >= full.right - 2
        && win.bottom >= full.bottom - 2;
    if fullscreen {
        return true;
    }
    let ox = win.right.min(bar.right) - win.left.max(bar.left);
    let oy = win.bottom.min(bar.bottom) - win.top.max(bar.top);
    ox > 4 && oy > 4
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SmartHideInput {
    pub(super) active: bool,
    pub(super) covered: bool,
    pub(super) allow_edge: bool,
    pub(super) keep_open: bool,
    pub(super) button_down: bool,
    pub(super) edge: DockPosition,
    pub(super) full: RECT,
    pub(super) bar: RECT,
    pub(super) cursor: POINT,
    pub(super) leave_margin: i32,
    pub(super) now: Instant,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SmartHideState {
    pub(super) revealed: bool,
    pub(super) edge_since: Option<(Instant, i32, i32)>,
    pub(super) leave_since: Option<Instant>,
    pub(super) reveal_cooldown_until: Option<Instant>,
}

impl SmartHideState {
    pub(super) fn reset_reveal(&mut self) {
        self.revealed = false;
        self.edge_since = None;
        self.leave_since = None;
    }
}

pub(super) fn step_smart_hide(state: &mut SmartHideState, input: SmartHideInput) -> bool {
    if !input.active {
        state.reset_reveal();
        return false;
    }
    if !input.covered {
        state.reset_reveal();
        return true;
    }
    if input.keep_open {
        state.edge_since = None;
        state.leave_since = None;
        return true;
    }
    let on_bar = contains(input.bar, input.cursor.x, input.cursor.y);
    let on_edge = input.allow_edge
        && hot_edge(input.edge, input.full, input.bar, input.cursor.x, input.cursor.y);
    let in_cooldown = state
        .reveal_cooldown_until
        .is_some_and(|until| input.now < until);
    if !in_cooldown {
        state.reveal_cooldown_until = None;
    }
    if !state.revealed {
        state.leave_since = None;
        if on_edge && !in_cooldown && !input.button_down {
            if let Some((at, x, y)) = state.edge_since.filter(|&(_, x, y)| {
                (x - input.cursor.x).abs() <= 3 && (y - input.cursor.y).abs() <= 3
            }) {
                if input.now.duration_since(at) >= EDGE_REVEAL_DELAY {
                    state.revealed = true;
                    state.edge_since = None;
                } else {
                    state.edge_since = Some((at, x, y));
                }
            } else {
                state.edge_since = Some((input.now, input.cursor.x, input.cursor.y));
            }
        } else {
            state.edge_since = None;
        }
    } else {
        state.edge_since = None;
        if on_bar || on_edge {
            state.leave_since = None;
        } else {
            let in_full = contains(input.full, input.cursor.x, input.cursor.y);
            let between = in_full
                && match input.edge {
                    DockPosition::Bottom => {
                        input.cursor.y >= input.bar.bottom
                            && input.cursor.x >= input.bar.left
                            && input.cursor.x < input.bar.right
                    }
                    DockPosition::Top => {
                        input.cursor.y < input.bar.top
                            && input.cursor.x >= input.bar.left
                            && input.cursor.x < input.bar.right
                    }
                    DockPosition::Left => {
                        input.cursor.x < input.bar.left
                            && input.cursor.y >= input.bar.top
                            && input.cursor.y < input.bar.bottom
                    }
                    DockPosition::Right => {
                        input.cursor.x >= input.bar.right
                            && input.cursor.y >= input.bar.top
                            && input.cursor.y < input.bar.bottom
                    }
                };
            let dx = (input.bar.left - input.cursor.x)
                .max(input.cursor.x - input.bar.right + 1)
                .max(0);
            let dy = (input.bar.top - input.cursor.y)
                .max(input.cursor.y - input.bar.bottom + 1)
                .max(0);
            let far = !in_full || dx > input.leave_margin || dy > input.leave_margin;
            if between {
                let since = *state.leave_since.get_or_insert(input.now);
                if input.now.duration_since(since) >= TASKBAR_BRIDGE_DELAY {
                    state.revealed = false;
                    state.leave_since = None;
                }
            } else if far {
                state.revealed = false;
                state.leave_since = None;
            } else {
                let since = *state.leave_since.get_or_insert(input.now);
                if input.now.duration_since(since) >= LEAVE_RETRACT_DELAY {
                    state.revealed = false;
                    state.leave_since = None;
                }
            }
        }
    }
    state.revealed
}
