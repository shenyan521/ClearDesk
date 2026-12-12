//! A notice in the corner above the taskbar, styled like a fence (`pecofence_render::notice`).
//! Windows decides how long a tray balloon stays (5 s by default) and keeps none in the
//! notification centre, so the one-time rating offer (`app/rating.rs`) uses this instead: it
//! stays for [`SHOW_FOR`], longer while the pointer rests on it. It appears without taking
//! focus; a click on it is the user's input to PecoFence, so what the click opens (the Store's
//! rating dialog) may come to the front.

use crate::commands::{Command, CommandQueue};
use crate::fence_window::FenceContext;
use crate::shadow::ShadowWindow;
use pecofence_platform::window::{
    self, ClassOptions, StandardCursor, Window, WindowBuilder, WindowClass, style,
};
use pecofence_platform::{HWND, RECT, desktop, dwm, monitors, msg};
use pecofence_render::motion::{Curve, Fades, Motion, Tween};
use pecofence_render::notice::{NoticeCard, NoticeHit, NoticeLayout, WIDTH};
use pecofence_render::{ContainerVisual, DesktopWindowTarget, Panel, RenderStack, Theme};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows_core::Result;

const CLASS: &str = "ClearDesk.Notice";
const TIMER_DISMISS: usize = 1;
/// Steps the slide + fade + hover animations of the card together with its shadow.
const TIMER_FADE: usize = 2;
/// How long the notice stays when the pointer leaves it alone.
const SHOW_FOR_MS: u32 = 30_000;
/// Re-check interval while the pointer rests on it.
const HOVER_RECHECK_MS: u32 = 1_500;
/// Gap to the work area's edge, in DIPs.
const MARGIN: f32 = 12.0;
const ENTER_SLIDE_DIP: f32 = 56.0;
const EXIT_SLIDE_DIP: f32 = 44.0;

/// The `locale` for [`Notice::show`] in the UI language (fonts for Han, kana, Hangul).
pub fn locale() -> &'static str {
    match pecofence_core::i18n::language().tag() {
        "zh-CN" => "zh-CN",
        "zh-TW" => "zh-TW",
        "ja" => "ja-JP",
        "ko" => "ko-KR",
        _ => "en-US",
    }
}

/// What the user did with the notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeEvent {
    /// The card or its button was clicked.
    Action,
    /// Closed with ×, or left alone until it timed out.
    Dismissed,
}

struct View {
    panel: Panel,
    stack: Rc<RenderStack>,
    card: NoticeCard,
    layout: NoticeLayout,
    theme: Theme,
    dpi: u32,
    rest_rect: RECT,
    last_dx: i32,
    hover: NoticeHit,
    hover_fades: Fades<NoticeHit>,
    root: ContainerVisual,
    motion: Rc<Motion>,
    shadow: ShadowWindow,
    /// Opacity while fading in or out.
    fade: Option<Tween>,
    /// Horizontal slide offset in DIPs (positive = off to the right edge).
    slide_x: Option<Tween>,
    /// Fading out; the notice no longer reacts.
    closing: bool,
    timer_running: bool,
}

impl View {
    fn ensure_timer(&mut self, hwnd: HWND, now: Instant) {
        let busy = self.fade.is_some() || self.slide_x.is_some() || self.hover_fades.busy(now);
        if busy && !self.timer_running {
            window::set_timer(hwnd, TIMER_FADE, 16);
            self.timer_running = true;
        } else if !busy && self.timer_running {
            window::kill_timer(hwnd, TIMER_FADE);
            self.timer_running = false;
        }
    }

    /// Slides & fades the card and its shadow to `opacity` (1.0 = enter, 0.0 = dismiss).
    fn start_transition(&mut self, hwnd: HWND, entering: bool) {
        let now = Instant::now();
        let from_op = self.fade.map_or(if entering { 0.0 } else { 1.0 }, |t| t.value_at(now));
        let from_x = self
            .slide_x
            .map_or(if entering { ENTER_SLIDE_DIP } else { 0.0 }, |t| {
                t.value_at(now)
            });
        let (fade_dur, fade_curve, slide_to, slide_dur, slide_curve) = if entering {
            (
                Duration::from_millis(180),
                Curve::Decelerate,
                0.0,
                Duration::from_millis(280),
                Curve::FluentSpring,
            )
        } else {
            (
                Duration::from_millis(180),
                Curve::Accelerate,
                EXIT_SLIDE_DIP,
                Duration::from_millis(180),
                Curve::Accelerate,
            )
        };
        let to_op = if entering { 1.0 } else { 0.0 };
        self.fade = Some(self.motion.tween(from_op, to_op, fade_dur, fade_curve, now));
        self.slide_x = Some(self.motion.tween(from_x, slide_to, slide_dur, slide_curve, now));
        self.ensure_timer(hwnd, now);
    }

    fn apply_slide_dx(&mut self, hwnd: HWND, dx_px: i32) {
        if dx_px == self.last_dx {
            return;
        }
        self.last_dx = dx_px;
        let r = RECT {
            left: self.rest_rect.left + dx_px,
            top: self.rest_rect.top,
            right: self.rest_rect.right + dx_px,
            bottom: self.rest_rect.bottom,
        };
        let _ = window::set_window_bounds(hwnd, r.left, r.top, r.right - r.left, r.bottom - r.top);
        self.shadow.update(r, self.dpi);
    }

    /// False when the GPU device is gone and a surface from the stack's current device (the
    /// app rebuilds it when a fence loses it too) cannot be drawn either.
    fn redraw(&mut self) -> bool {
        self.draw() || (self.panel.recreate(&self.stack).is_ok() && self.draw())
    }

    /// False on device loss.
    fn draw(&self) -> bool {
        let now = Instant::now();
        let card_h = self.hover_fades.value(&NoticeHit::Card, now);
        let btn_h = self.hover_fades.value(&NoticeHit::Button, now);
        let close_h = self.hover_fades.value(&NoticeHit::Close, now);
        let drawn = self.panel.draw(self.dpi, |s, _, _| {
            self.card
                .draw_animated(s, &self.layout, &self.theme, card_h, btn_h, close_h)
        });
        !matches!(drawn, Ok(false))
    }

    fn hit(&self, lparam: isize) -> NoticeHit {
        let scale = self.dpi as f32 / 96.0;
        let x = msg::lo_i16(lparam) as f32 / scale;
        let y = msg::hi_i16(lparam) as f32 / scale;
        self.layout.hit(x, y)
    }
}

/// A visible notice; dropping it closes it.
pub struct Notice {
    window: Window,
    _target: DesktopWindowTarget,
    view: Rc<RefCell<View>>,
    _class: WindowClass,
}

impl Notice {
    /// Shows `title`, `body` and an `action` button at the bottom-right of the primary
    /// monitor's work area. `locale` is the text's language (fonts for Han, kana, Hangul).
    /// Clicks and the timeout arrive as [`Command::Notice`].
    pub fn show(
        ctx: &FenceContext,
        title: &str,
        body: &str,
        action: &str,
        locale: &str,
    ) -> Result<Self> {
        let monitor = monitors::enumerate()
            .into_iter()
            .find(|m| m.primary)
            .ok_or_else(windows_core::Error::empty)?;
        let dpi = monitor.dpi.max(96);
        let scale = dpi as f32 / 96.0;
        let card = NoticeCard::new(title, body, action, locale)?;
        let layout = card.layout()?;
        let (w, h) = (
            (WIDTH * scale).round() as i32,
            (layout.height * scale).round() as i32,
        );
        let margin = (MARGIN * scale).round() as i32;
        let work = monitor.work_area;
        let rect = RECT {
            left: work.right - margin - w,
            top: work.bottom - margin - h,
            right: work.right - margin,
            bottom: work.bottom - margin,
        };

        let animate = ctx.motion.enabled();
        let init_dx = if animate {
            (ENTER_SLIDE_DIP * scale).round() as i32
        } else {
            0
        };
        let init_rect = RECT {
            left: rect.left + init_dx,
            top: rect.top,
            right: rect.right + init_dx,
            bottom: rect.bottom,
        };
        let class = WindowClass::register(CLASS, ClassOptions::default())?;
        let view: Rc<std::cell::OnceCell<Rc<RefCell<View>>>> = Rc::new(std::cell::OnceCell::new());
        let handler_view = view.clone();
        let queue: CommandQueue = ctx.queue.clone();
        let window = WindowBuilder::new(&class)
            .title(title)
            .style(style::POPUP)
            .ex_style(style::EX_TOPMOST | style::EX_TOOLWINDOW | style::EX_NOREDIRECTIONBITMAP)
            .bounds(init_rect.left, init_rect.top, w, h)
            .create(Box::new(move |hwnd, m, wparam, lparam| {
                let view = handler_view.get()?;
                handle(hwnd, m, wparam, lparam, view, &queue)
            }))?;
        let hwnd = window.hwnd();
        let _ = dwm::set_corner_preference(hwnd, dwm::CornerPreference::Round);
        let _ = dwm::set_immersive_dark_mode(
            hwnd,
            matches!(ctx.theme.borrow().mode, pecofence_render::ThemeMode::Dark),
        );

        let target = ctx.stack.create_target(hwnd)?;
        let root = ctx.stack.compositor.create_container_visual();
        target.set_root(&root);
        let mut panel = Panel::new(&ctx.stack)?;
        panel.resize(w, h)?;
        root.children().insert_at_top(&panel.visual);
        let mut shadow = ShadowWindow::create(&ctx.shadow_class, ctx.shadow_style.get())?;
        shadow.update(init_rect, dpi);
        // Fades and slides in from the right edge: the first frame shows nothing.
        root.set_opacity(if animate { 0.0 } else { 1.0 });
        shadow.set_alpha(if animate { 0 } else { 255 });
        let shared = Rc::new(RefCell::new(View {
            panel,
            stack: ctx.stack.clone(),
            card,
            layout,
            theme: *ctx.theme.borrow(),
            dpi,
            rest_rect: rect,
            last_dx: init_dx,
            hover: NoticeHit::None,
            hover_fades: Fades::new(
                Duration::from_millis(95),
                Duration::from_millis(130),
                Curve::Decelerate,
            ),
            root,
            motion: ctx.motion.clone(),
            shadow,
            fade: animate.then(|| Tween::at(0.0, Instant::now())),
            slide_x: animate.then(|| Tween::at(ENTER_SLIDE_DIP, Instant::now())),
            closing: false,
            timer_running: false,
        }));
        shared.borrow_mut().redraw();
        let _ = view.set(shared.clone());

        window.show_no_activate();
        {
            let mut v = shared.borrow_mut();
            desktop::show_no_activate(v.shadow.hwnd());
            let _ = desktop::insert_after(v.shadow.hwnd(), hwnd);
            if animate {
                v.start_transition(hwnd, true);
            }
        }
        window.set_timer(TIMER_DISMISS, SHOW_FOR_MS);
        Ok(Self {
            window,
            _target: target,
            view: shared,
            _class: class,
        })
    }

    /// The app rebuilt the render stack (device loss): the card moves to a surface of the new
    /// device, or goes away when it cannot be drawn there either.
    pub fn redraw(&self) {
        let drawn = {
            let mut v = self.view.borrow_mut();
            v.closing || v.redraw()
        };
        if !drawn {
            fade_out(self.window.hwnd(), &self.view);
        }
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        self.view.borrow().shadow.hide();
        self.window.hide();
    }
}

/// × or the timeout: the app hears of it, and drops the notice, once it has faded out.
fn fade_out(hwnd: HWND, view: &Rc<RefCell<View>>) {
    let mut v = view.borrow_mut();
    if !std::mem::replace(&mut v.closing, true) {
        v.start_transition(hwnd, false);
    }
}

fn handle(
    hwnd: HWND,
    m: u32,
    wparam: usize,
    lparam: isize,
    view: &Rc<RefCell<View>>,
    queue: &CommandQueue,
) -> Option<isize> {
    let set_hover = |hit: NoticeHit| {
        let mut v = view.borrow_mut();
        if v.hover != hit {
            let prev = v.hover;
            v.hover = hit;
            let now = Instant::now();
            let animate = v.motion.enabled();
            if prev != NoticeHit::None {
                v.hover_fades.set(animate, prev, 0.0, now);
            }
            if hit != NoticeHit::None {
                v.hover_fades.set(animate, hit, 1.0, now);
            }
            v.hover_fades.prune(now, |_| true);
            v.ensure_timer(hwnd, now);
            // A failure means the device is gone and the app has not rebuilt the stack yet;
            // its rebuild redraws the card (`Notice::redraw`).
            v.redraw();
        }
    };
    // Re-entrant Win32 messages (e.g. WM_WINDOWPOSCHANGED from `SetWindowPos` during the
    // fade/slide timer tick) can arrive while `view` is mutably borrowed; defer to DefWindowProc.
    let Ok(v) = view.try_borrow() else {
        return None;
    };
    if v.closing && m != msg::WM_TIMER {
        return None;
    }
    drop(v);
    match m {
        msg::WM_MOUSEMOVE => {
            let hit = view.borrow().hit(lparam);
            set_hover(hit);
            window::track_mouse_leave(hwnd);
            Some(0)
        }
        msg::WM_MOUSELEAVE => {
            set_hover(NoticeHit::None);
            Some(0)
        }
        msg::WM_SETCURSOR => {
            window::set_standard_cursor(StandardCursor::Hand);
            Some(1)
        }
        msg::WM_LBUTTONUP => {
            let hit = view.borrow().hit(lparam);
            if hit == NoticeHit::None {
                return Some(0);
            }
            window::kill_timer(hwnd, TIMER_DISMISS);
            if hit == NoticeHit::Close {
                fade_out(hwnd, view);
            } else {
                // What the click opens should not wait for the exit fade.
                queue.push(Command::Notice(NoticeEvent::Action));
            }
            Some(0)
        }
        msg::WM_TIMER if wparam == TIMER_DISMISS => {
            if view.borrow().hover != NoticeHit::None {
                window::set_timer(hwnd, TIMER_DISMISS, HOVER_RECHECK_MS);
            } else {
                window::kill_timer(hwnd, TIMER_DISMISS);
                fade_out(hwnd, view);
            }
            Some(0)
        }
        msg::WM_TIMER if wparam == TIMER_FADE => {
            let mut v = view.borrow_mut();
            let now = Instant::now();
            if let Some(fade) = v.fade {
                let opacity = fade.value_at(now).clamp(0.0, 1.0);
                v.root.set_opacity(opacity);
                v.shadow.set_alpha((opacity * 255.0).round() as u8);
                if fade.is_done(now) {
                    v.fade = None;
                }
            }
            if let Some(slide) = v.slide_x {
                let scale = v.dpi as f32 / 96.0;
                let dx_dip = if slide.is_done(now) {
                    slide.target()
                } else {
                    slide.value_at(now)
                };
                let dx_px = (dx_dip * scale).round() as i32;
                v.apply_slide_dx(hwnd, dx_px);
                if slide.is_done(now) {
                    v.slide_x = None;
                }
            }
            let hover_busy = v.hover_fades.busy(now);
            v.hover_fades.prune(now, |_| true);
            if hover_busy || !v.closing {
                v.redraw();
            }
            v.ensure_timer(hwnd, now);
            if v.closing && v.fade.is_none() && v.slide_x.is_none() {
                queue.push(Command::Notice(NoticeEvent::Dismissed));
            }
            Some(0)
        }
        _ => None,
    }
}
