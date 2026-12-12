//! Lightweight layered Win32 desktop widget window (`ClearDesk.Widget`).
//! Supports drag-to-move, 8-edge resize, hover buttons, right-click context menu, and
//! zero-allocation pixel updates (`LayeredImage::update_pixels`).

use super::{FocusTimerState, WidgetHitAction, WidgetHitBox, WidgetPainter, WidgetTelemetrySnapshot};
use crate::commands::{Command, CommandQueue};
use pecofence_core::widgets::{WeatherConfig, WidgetContent, WidgetId, WidgetKind};
use crate::fence_window::{Behavior, snap_among};
use pecofence_platform::layered::LayeredImage;
use pecofence_platform::window::{
    self, ClassOptions, MessageHandler, StandardCursor, Window, WindowBuilder, WindowClass, style,
};
use pecofence_platform::{HWND, POINT, RECT, Result, desktop, monitors, msg};
use pecofence_render::Theme;
use pecofence_render::offscreen::dpi_scale;
use std::cell::RefCell;
use std::rc::Rc;

pub const WIDGET_CLASS: &str = "ClearDesk.Widget";

const RESIZE_BORDER_DIP: f32 = 9.0;
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    Move,
    Resize { left: bool, top: bool, right: bool, bottom: bool },
}

struct DragState {
    mode: DragMode,
    start_cursor: POINT,
    start_rect: RECT,
    moved: bool,
    peers: Vec<RECT>,
    monitors: Vec<monitors::MonitorInfo>,
}

fn visible_peers(hwnd: HWND) -> Vec<RECT> {
    desktop::windows_of_class(WIDGET_CLASS).into_iter()
        .filter(|&w| w != hwnd && desktop::is_visible(w) && desktop::window_pid(w) == std::process::id())
        .map(window::window_rect).collect()
}

struct Inner {
    id: WidgetId,
    kind: WidgetKind,
    hwnd: HWND,
    rect: RECT,
    dpi: u32,
    locked: bool,
    visible: bool,
    hovered: bool,
    tracking_leave: bool,
    hover_action: Option<WidgetHitAction>,
    battery_page: usize,
    focus: FocusTimerState,
    hits: Vec<WidgetHitBox>,
    drag: Option<DragState>,
    image: Option<LayeredImage>,
    pixel_buf: Vec<u8>,
    queue: CommandQueue,
    painter: WidgetPainter,
    behavior: Rc<Behavior>,
    weather: WeatherConfig,
    theme: Theme,
    opacity: u8,
    snapshot: Rc<WidgetTelemetrySnapshot>,
}

impl Inner {
    fn scale(&self) -> f32 {
        dpi_scale(self.dpi)
    }

    fn client_to_dip(&self, lparam: isize) -> (f32, f32) {
        let s = self.scale();
        (msg::lo_i16(lparam) as f32 / s, msg::hi_i16(lparam) as f32 / s)
    }

    fn hit_action(&self, x_dip: f32, y_dip: f32) -> Option<WidgetHitAction> {
        self.hits
            .iter()
            .rev()
            .find(|h| h.contains(x_dip, y_dip))
            .map(|h| h.action)
    }

    fn hit_resize(&self, x_dip: f32, y_dip: f32) -> Option<(bool, bool, bool, bool)> {
        if self.locked {
            return None;
        }
        let s = self.scale();
        let w = (self.rect.right - self.rect.left) as f32 / s;
        let h = (self.rect.bottom - self.rect.top) as f32 / s;
        let b = RESIZE_BORDER_DIP;
        let left = x_dip <= b;
        let right = x_dip >= w - b;
        let top = y_dip <= b;
        let bottom = y_dip >= h - b;
        (left || right || top || bottom).then_some((left, top, right, bottom))
    }

    fn update_cursor(&self, x_dip: f32, y_dip: f32) {
        if self.hit_action(x_dip, y_dip).is_some() {
            window::set_standard_cursor(StandardCursor::Hand);
            return;
        }
        if let Some((l, t, r, b)) = self.hit_resize(x_dip, y_dip) {
            let cur = match (l, t, r, b) {
                (true, true, _, _) | (_, _, true, true) => StandardCursor::SizeNWSE,
                (true, _, _, true) | (_, true, true, _) => StandardCursor::SizeNESW,
                (true, _, _, _) | (_, _, true, _) => StandardCursor::SizeWE,
                _ => StandardCursor::SizeNS,
            };
            window::set_standard_cursor(cur);
            return;
        }
        window::set_standard_cursor(StandardCursor::Arrow);
    }

    fn paint_now(&mut self) {
        if !self.visible {
            return;
        }
        let w = (self.rect.right - self.rect.left).max(1);
        let h = (self.rect.bottom - self.rect.top).max(1);
        let mut pixel_buf = std::mem::take(&mut self.pixel_buf);
        let render = self.painter.render_into(
            self.kind,
            w as u32,
            h as u32,
            self.dpi,
            &self.theme,
            self.opacity,
            self.locked,
            self.hovered,
            self.hover_action,
            self.battery_page,
            self.focus,
            &self.weather,
            &self.snapshot,
            &mut pixel_buf,
        );
        if render.is_err() {
            pixel_buf.clear();
        }
        self.pixel_buf = pixel_buf;
        let Ok(hits) = render else {
            return;
        };
        self.hits = hits;
        let reuse = self
            .image
            .as_ref()
            .is_some_and(|img| img.size() == (w, h));
        if reuse {
            if let Some(img) = self.image.as_mut() {
                if img.update_pixels(&self.pixel_buf).is_ok() {
                    let _ = img.present(self.hwnd, self.rect.left, self.rect.top, 255);
                }
            }
        } else if let Ok(img) = LayeredImage::new(w, h, &self.pixel_buf) {
            let _ = img.present(self.hwnd, self.rect.left, self.rect.top, 255);
            self.image = Some(img);
        }
    }

    fn clamp_drag_rect(&self, mut next: RECT, mode: DragMode) -> (RECT, u32) {
        let cx = (next.left + next.right) / 2;
        let cy = (next.top + next.bottom) / 2;
        let mon = monitors::monitor_from_point(cx, cy);
        let Some(drag) = self.drag.as_ref() else {
            return (next, self.dpi);
        };
        let Some(info) = drag.monitors.iter().find(|info| info.handle == mon) else {
            return (next, self.dpi);
        };
        let wa = info.work_area;
        let scale = dpi_scale(info.dpi);
        let (min_w_dip, min_h_dip) = self.kind.min_size_dip();
        let (max_w_dip, max_h_dip) = self.kind.max_size_dip();
        let min_w = (min_w_dip * scale).round() as i32;
        let min_h = (min_h_dip * scale).round() as i32;
        let max_w = ((max_w_dip * scale).round() as i32).min(wa.right - wa.left);
        let max_h = ((max_h_dip * scale).round() as i32).min(wa.bottom - wa.top);

        let rect = match mode {
            DragMode::Move => {
                if self.behavior.snapping.get() && !window::key_down_async(msg::VK_MENU) {
                    let gap = (self.behavior.snap_gap_dip.get() as f32 * scale).round() as i32;
                    snap_among(&mut next, &drag.peers, None, gap, (12.0 * scale).round() as i32);
                }
                let w = next.right - next.left;
                let h = next.bottom - next.top;
                let left = next.left.clamp(wa.left, (wa.right - w).max(wa.left));
                let top = next.top.clamp(wa.top, (wa.bottom - h).max(wa.top));
                RECT {
                    left,
                    top,
                    right: left + w,
                    bottom: top + h,
                }
            }
            DragMode::Resize {
                left,
                top,
                right,
                bottom,
            } => {
                if left {
                    let max_l = next.right - min_w;
                    let min_l = (next.right - max_w).max(wa.left);
                    next.left = next.left.clamp(min_l, max_l);
                } else if right {
                    let min_r = next.left + min_w;
                    let max_r = (next.left + max_w).min(wa.right);
                    next.right = next.right.clamp(min_r, max_r);
                }
                if top {
                    let max_t = next.bottom - min_h;
                    let min_t = (next.bottom - max_h).max(wa.top);
                    next.top = next.top.clamp(min_t, max_t);
                } else if bottom {
                    let min_b = next.top + min_h;
                    let max_b = (next.top + max_h).min(wa.bottom);
                    next.bottom = next.bottom.clamp(min_b, max_b);
                }
                next
            }
        };
        (rect, info.dpi.max(96))
    }

    fn dispatch_action(&mut self, action: WidgetHitAction) {
        match action {
            WidgetHitAction::MediaPrev | WidgetHitAction::MediaPlayPause | WidgetHitAction::MediaNext | WidgetHitAction::MemoryClean => {}
            WidgetHitAction::Refresh => {
                self.queue.push(Command::WidgetRefreshNow);
            }
            WidgetHitAction::BatterySettings => {
                self.queue.push(Command::WidgetSettings);
            }
            WidgetHitAction::BatteryNext => {
                self.battery_page = self.battery_page.wrapping_add(1);
                self.paint_now();
            }
            WidgetHitAction::FocusToggle | WidgetHitAction::FocusReset | WidgetHitAction::FocusPreset => {}
            WidgetHitAction::Menu => {
                let pt = window::cursor_pos();
                self.queue.push(Command::WidgetMenu {
                    widget: self.id,
                    x: pt.x,
                    y: pt.y,
                });
            }
        }
    }
}

pub struct WidgetWindow {
    window: Window,
    inner: Rc<RefCell<Inner>>,
}

impl WidgetWindow {
    pub fn register_class() -> Result<WindowClass> {
        WindowClass::register(
            WIDGET_CLASS,
            ClassOptions {
                double_clicks: false,
                background: None,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create(
        class: &WindowClass,
        id: WidgetId,
        kind: WidgetKind,
        rect: RECT,
        locked: bool,
        theme: Theme,
        opacity: u8,
        snapshot: Rc<WidgetTelemetrySnapshot>,
        painter: WidgetPainter,
        behavior: Rc<Behavior>,
        weather: WeatherConfig,
        queue: CommandQueue,
    ) -> Result<Self> {
        let mon = monitors::monitor_from_point(
            (rect.left + rect.right) / 2,
            (rect.top + rect.bottom) / 2,
        );
        let dpi = monitors::query(mon).map_or(monitors::system_dpi(), |m| m.dpi);

        let inner = Rc::new(RefCell::new(Inner {
            id,
            kind,
            hwnd: HWND::default(),
            rect,
            dpi,
            locked,
            visible: false,
            hovered: false,
            tracking_leave: false,
            hover_action: None,
            battery_page: 0,
            focus: FocusTimerState::default(),
            hits: Vec::new(),
            drag: None,
            image: None,
            pixel_buf: Vec::new(),
            queue,
            painter,
            behavior,
            weather,
            theme,
            opacity,
            snapshot,
        }));

        let handler: MessageHandler = {
            let inner = inner.clone();
            Box::new(move |hwnd, message, wparam, lparam| match message {
                msg::WM_MOUSEACTIVATE => Some(msg::MA_NOACTIVATE),
                msg::WM_WINDOWPOSCHANGING => {
                    if !crate::anchor::is_anchoring() {
                        // SAFETY: lparam is the WINDOWPOS of the message being processed.
                        unsafe { window::windowpos_deny_zorder_change(lparam) };
                    }
                    None
                }
                msg::WM_SETCURSOR => {
                    if let Ok(st) = inner.try_borrow() {
                        let pt = window::cursor_pos();
                        let s = st.scale();
                        st.update_cursor(
                            (pt.x - st.rect.left) as f32 / s,
                            (pt.y - st.rect.top) as f32 / s,
                        );
                    }
                    Some(1)
                }
                msg::WM_MOUSEMOVE => {
                    let mut st = inner.borrow_mut();
                    if !st.tracking_leave {
                        window::track_mouse_leave(hwnd);
                        st.tracking_leave = true;
                    }
                    if let Some(drag) = st.drag.as_mut() {
                        let cur = window::cursor_pos();
                        let dx = cur.x - drag.start_cursor.x;
                        let dy = cur.y - drag.start_cursor.y;
                        if dx.abs() >= 2 || dy.abs() >= 2 {
                            drag.moved = true;
                        }
                        if !drag.moved { return Some(0); }
                        let mode = drag.mode;
                        let start = drag.start_rect;
                        let raw = match mode {
                            DragMode::Move => RECT {
                                left: start.left + dx,
                                top: start.top + dy,
                                right: start.right + dx,
                                bottom: start.bottom + dy,
                            },
                            DragMode::Resize {
                                left,
                                top,
                                right,
                                bottom,
                            } => RECT {
                                left: if left { start.left + dx } else { start.left },
                                top: if top { start.top + dy } else { start.top },
                                right: if right { start.right + dx } else { start.right },
                                bottom: if bottom { start.bottom + dy } else { start.bottom },
                            },
                        };
                        let (clamped, dpi) = st.clamp_drag_rect(raw, mode);
                        if clamped != st.rect || dpi != st.dpi {
                            let size_changed = (clamped.right - clamped.left)
                                != (st.rect.right - st.rect.left)
                                || (clamped.bottom - clamped.top)
                                    != (st.rect.bottom - st.rect.top);
                            st.rect = clamped;
                            let dpi_changed = dpi != st.dpi;
                            st.dpi = dpi;
                            if size_changed || dpi_changed || st.image.is_none() {
                                st.paint_now();
                            } else {
                                if pecofence_platform::layered::move_to(hwnd, clamped.left, clamped.top).is_err()
                                    && let Some(image) = &st.image
                                {
                                    let _ = image.present(hwnd, clamped.left, clamped.top, 255);
                                }
                            }
                        }
                        return Some(0);
                    }
                    let (x_dip, y_dip) = st.client_to_dip(lparam);
                    let next_action = st.hit_action(x_dip, y_dip);
                    let changed = !st.hovered || st.hover_action != next_action;
                    st.hovered = true;
                    st.hover_action = next_action;
                    st.update_cursor(x_dip, y_dip);
                    if changed {
                        st.paint_now();
                    }
                    Some(0)
                }
                WM_MOUSELEAVE => {
                    let mut st = inner.borrow_mut();
                    st.tracking_leave = false;
                    if st.drag.is_none() && (st.hovered || st.hover_action.is_some()) {
                        st.hovered = false;
                        st.hover_action = None;
                        st.paint_now();
                    }
                    Some(0)
                }
                msg::WM_LBUTTONDOWN => {
                    let capture = {
                        let mut st = inner.borrow_mut();
                        st.queue.push(Command::WidgetRaise(hwnd));
                        let (x_dip, y_dip) = st.client_to_dip(lparam);
                        if let Some(action) = st.hit_action(x_dip, y_dip) {
                            st.dispatch_action(action);
                            return Some(0);
                        }
                        if st.locked {
                            false
                        } else {
                            let mode = match st.hit_resize(x_dip, y_dip) {
                                Some((left, top, right, bottom)) => DragMode::Resize {
                                    left,
                                    top,
                                    right,
                                    bottom,
                                },
                                None => DragMode::Move,
                            };
                            st.drag = Some(DragState {
                                mode,
                                start_cursor: window::cursor_pos(),
                                start_rect: st.rect,
                                moved: false,
                                peers: if mode == DragMode::Move && st.behavior.snapping.get() {
                                    visible_peers(hwnd)
                                } else { Vec::new() },
                                monitors: monitors::enumerate(),
                            });
                            true
                        }
                    };
                    if capture {
                        window::set_capture(hwnd);
                    }
                    Some(0)
                }
                msg::WM_LBUTTONUP => {
                    let finished = {
                        let mut st = inner.borrow_mut();
                        st.drag
                            .take()
                            .map(|drag| (drag.moved, st.id, st.rect, st.queue.clone()))
                    };
                    if let Some((moved, widget, rect, queue)) = finished {
                        window::release_capture();
                        if moved {
                            queue.push(Command::WidgetBoundsChanged { widget, rect });
                        }
                    }
                    Some(0)
                }
                msg::WM_CAPTURECHANGED => {
                    let mut st = inner.borrow_mut();
                    if let Some(drag) = st.drag.take()
                        && drag.moved
                    {
                        st.queue.push(Command::WidgetBoundsChanged {
                            widget: st.id,
                            rect: st.rect,
                        });
                    }
                    Some(0)
                }
                msg::WM_RBUTTONUP => {
                    let st = inner.borrow();
                    let pt = window::cursor_pos();
                    st.queue.push(Command::WidgetMenu {
                        widget: st.id,
                        x: pt.x,
                        y: pt.y,
                    });
                    Some(0)
                }
                _ => None,
            })
        };

        let window = WindowBuilder::new(class)
            .title(kind.title())
            .style(style::POPUP)
            .ex_style(style::EX_LAYERED | style::EX_TOOLWINDOW | style::EX_NOACTIVATE)
            .bounds(
                rect.left,
                rect.top,
                (rect.right - rect.left).max(1),
                (rect.bottom - rect.top).max(1),
            )
            .create(handler)?;

        inner.borrow_mut().hwnd = window.hwnd();
        Ok(Self { window, inner })
    }

    pub fn hwnd(&self) -> HWND {
        self.window.hwnd()
    }

    pub fn rect(&self) -> RECT {
        self.inner.borrow().rect
    }

    pub fn is_visible(&self) -> bool {
        self.inner.borrow().visible
    }

    pub fn set_rect(&self, rect: RECT) {
        let mut st = self.inner.borrow_mut();
        if st.drag.is_some() || st.rect == rect {
            return;
        }
        st.rect = rect;
        let mon = monitors::monitor_from_point(
            (rect.left + rect.right) / 2,
            (rect.top + rect.bottom) / 2,
        );
        if let Some(info) = monitors::query(mon) {
            st.dpi = info.dpi.max(96);
        }
        if st.visible {
            st.paint_now();
        }
    }

    pub fn set_locked(&self, locked: bool) {
        let mut st = self.inner.borrow_mut();
        if st.locked != locked {
            st.locked = locked;
            if st.visible {
                st.paint_now();
            }
        }
    }

    pub fn trim_idle(&self) {
        if let Ok(mut st) = self.inner.try_borrow_mut() { st.painter.trim_idle(); }
    }

    pub fn set_content(&self, weather: WeatherConfig, content: &WidgetContent) {
        let mut st = self.inner.borrow_mut();
        if st.weather != weather || &st.painter.content != content {
            st.weather = weather;
            st.painter.content.clone_from(content);
            st.paint_now();
        }
    }

    pub fn set_visuals(&self, theme: Theme, opacity: u8) {
        let mut st = self.inner.borrow_mut();
        if st.opacity == opacity && st.theme.mode == theme.mode && st.theme.accent == theme.accent {
            return;
        }
        st.theme = theme;
        st.opacity = opacity;
        if st.visible {
            st.paint_now();
        }
    }

    pub fn update_data(&self, snapshot: &Rc<WidgetTelemetrySnapshot>) {
        let mut st = self.inner.borrow_mut();
        if Rc::ptr_eq(&st.snapshot, snapshot) {
            return;
        }
        let changed = match st.kind {
            WidgetKind::Battery24g => st.snapshot.battery != snapshot.battery,
            WidgetKind::Weather => st.snapshot.weather.get(&st.weather) != snapshot.weather.get(&st.weather),
            WidgetKind::Media => st.snapshot.media != snapshot.media,
            WidgetKind::Performance => st.snapshot.perf != snapshot.perf,
            WidgetKind::Network => st.snapshot.network != snapshot.network,
            WidgetKind::Calendar => st.snapshot.calendar != snapshot.calendar,
            WidgetKind::Disk => st.snapshot.disks != snapshot.disks,
            WidgetKind::FocusTimer => false,
            WidgetKind::MemoryCleaner => {
                st.snapshot.memory != snapshot.memory
                    || st.snapshot.memory_cleanup != snapshot.memory_cleanup
            }
            WidgetKind::Clock => {
                st.snapshot.clock_hm != snapshot.clock_hm
                    || st.snapshot.clock_date != snapshot.clock_date
                    || st.snapshot.clock_weekday != snapshot.clock_weekday
            }
        };
        st.snapshot = snapshot.clone();
        if changed && st.visible {
            st.paint_now();
        }
    }

    pub fn set_visible(&self, show: bool) {
        let mut st = self.inner.borrow_mut();
        if st.visible == show {
            return;
        }
        st.visible = show;
        if show {
            st.paint_now();
            desktop::show_no_activate(st.hwnd);
        } else {
            st.hovered = false;
            st.hover_action = None;
            st.drag = None;
            desktop::hide_window(st.hwnd);
            // Release GDI DIB memory and staging buffer while hidden.
            st.image = None;
            st.pixel_buf.clear();
            st.pixel_buf.shrink_to_fit();
            st.painter.trim_idle();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_widget_snaps_to_visible_peers_and_keeps_its_size() {
        let class = WidgetWindow::register_class().unwrap();
        let window = |x| WindowBuilder::new(&class).style(style::POPUP)
            .ex_style(style::EX_TOOLWINDOW | style::EX_NOACTIVATE | style::EX_LAYERED)
            .bounds(x, -12000, 180, 120).create(Box::new(|_, _, _, _| None)).unwrap();
        let peer = window(-12000);
        let moving = window(-11500);
        let hidden = window(-11000);
        let image = LayeredImage::new(180, 120, &vec![200; 180 * 120 * 4]).unwrap();
        image.present(peer.hwnd(), -12000, -12000, 255).unwrap();
        image.present(moving.hwnd(), -11500, -12000, 255).unwrap();
        desktop::show_no_activate(peer.hwnd());
        desktop::show_no_activate(moving.hwnd());
        let peers = visible_peers(moving.hwnd());
        let target = window::window_rect(peer.hwnd());
        assert!(peers.contains(&target));
        assert!(!peers.contains(&window::window_rect(hidden.hwnd())));
        assert!(!peers.contains(&window::window_rect(moving.hwnd())));
        let mut raw = RECT { left: target.right + 5, top: target.top + 3, right: target.right + 185, bottom: target.top + 123 };
        snap_among(&mut raw, &peers, None, 8, 12);
        assert_eq!((raw.left, raw.top), (target.right + 8, target.top));
        pecofence_platform::layered::move_to(moving.hwnd(), raw.left, raw.top).unwrap();
        assert_eq!(window::window_rect(moving.hwnd()), raw);
    }
}
