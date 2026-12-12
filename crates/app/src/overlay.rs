//! Shared click-through layered fade-in overlay window for `drag_guides` and `drop_preview`.

use pecofence_platform::layered::{self, LayeredImage};
use pecofence_platform::window::{
    self, MessageHandler, Window, WindowBuilder, WindowClass, style,
};
use pecofence_platform::{HWND, RECT, msg, sysparams};
use pecofence_render::motion::{Curve, Tween};
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows_core::Result;

pub struct FadeOverlay<K: PartialEq> {
    window: Window,
    fade_timer: usize,
    last: Option<K>,
    fade: Rc<Cell<Option<Tween>>>,
    shown: bool,
}

impl<K: PartialEq> FadeOverlay<K> {
    pub fn create(class: &WindowClass, title: &str, fade_timer: usize) -> Result<Self> {
        let fade: Rc<Cell<Option<Tween>>> = Rc::new(Cell::new(None));
        let h_fade = fade.clone();
        let handler: MessageHandler = Box::new(move |hwnd, message, wparam, _lparam| match message {
            msg::WM_MOUSEACTIVATE => Some(msg::MA_NOACTIVATE),
            msg::WM_NCHITTEST => Some(msg::HTTRANSPARENT),
            msg::WM_TIMER if wparam == fade_timer => {
                if let Some(tween) = h_fade.get() {
                    let now = Instant::now();
                    let alpha = tween.value_at(now).round().clamp(0.0, 255.0) as u8;
                    let _ = layered::set_alpha(hwnd, alpha);
                    if tween.is_done(now) {
                        h_fade.set(None);
                        window::kill_timer(hwnd, fade_timer);
                    }
                } else {
                    window::kill_timer(hwnd, fade_timer);
                }
                Some(0)
            }
            msg::WM_DESTROY => Some(0),
            _ => None,
        });
        let window = WindowBuilder::new(class)
            .title(title)
            .style(style::POPUP)
            .ex_style(
                style::EX_LAYERED
                    | style::EX_TRANSPARENT
                    | style::EX_NOACTIVATE
                    | style::EX_TOOLWINDOW,
            )
            .bounds(0, 0, 1, 1)
            .create(handler)?;
        Ok(Self {
            window,
            fade_timer,
            last: None,
            fade,
            shown: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show_with(
        &mut self,
        key: K,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        fade_ms: u64,
        label: &str,
        place_z: impl FnOnce(HWND),
        render_bgra: impl FnOnce() -> Vec<u8>,
    ) {
        if w <= 0 || h <= 0 {
            self.hide();
            return;
        }
        let first_show = !self.shown;
        let animate = first_show && sysparams::client_area_animation();
        let init_alpha = if animate { 0 } else { 255 };
        if self.last.as_ref() == Some(&key) {
            let _ = self
                .window
                .set_bounds_z(x, y, w, h, window::ZOrder::Keep, window::swp::NOSIZE);
            if first_show {
                let _ = layered::set_alpha(self.window.hwnd(), init_alpha);
            }
        } else {
            let presented = LayeredImage::new(w, h, &render_bgra())
                .and_then(|img| img.present(self.window.hwnd(), x, y, init_alpha));
            if let Err(e) = presented {
                tracing::warn!(error = %e, "{label} present failed");
                return;
            }
            self.last = Some(key);
        }
        place_z(self.window.hwnd());
        if first_show {
            self.window.show_no_activate();
            self.shown = true;
            if animate {
                self.fade.set(Some(Tween::new(
                    0.0,
                    255.0,
                    Duration::from_millis(fade_ms),
                    Curve::Decelerate,
                    Instant::now(),
                )));
                self.window.set_timer(self.fade_timer, 16);
            }
        }
    }

    pub fn hide(&mut self) {
        if self.shown {
            self.fade.set(None);
            self.window.kill_timer(self.fade_timer);
            self.window.hide();
            self.shown = false;
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    pub fn window_rect(&self) -> RECT {
        self.window.window_rect()
    }
}
