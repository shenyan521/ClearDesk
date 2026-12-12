//! Per-frame plumbing: the client-tween tick and the window-height animation phases.

use super::*;

impl FenceViewState {
    /// Advances client-side tweens and per-frame auto-scroll for one frame: the scroll glide,
    /// marquee / drag edge auto-scroll, the scrollbar's width and alpha, and the state fades.
    /// Each surface is redrawn at most once, only when something on it moved. Returns true
    /// while anything still moves (the caller then requests another frame). Must not change
    /// window geometry or send messages synchronously (posting is fine) — the caller does
    /// that with no borrow held.
    pub(super) fn tick(&mut self, now: Instant, draw_chrome: bool) -> bool {
        let mut more = self.tick_shadow_alpha(now);
        let mut content = false;
        let mut glide_done = false;
        if let Some(t) = self.scroll_anim {
            self.scroll_y = t.value_at(now);
            let done = t.is_done(now);
            if done {
                // Exactly the (pixel-snapped) destination, whatever the eased sample was.
                self.scroll_y = t.target();
                self.scroll_anim = None;
                glide_done = true;
            }
            content = true;
            more |= !done;
        }
        if self.marquee_autoscroll(now) {
            content = true;
            more = true;
        }
        if self.drag_autoscroll(now) {
            content = true;
            more = true;
        }
        if self.tab_strip_autoscroll(now) {
            more = true;
        }
        if self.sb_busy {
            content = true;
            self.sb_arrow_fades.prune(now, |_| true);
            self.sb_busy = !self.sb_width.is_done(now)
                || !self.sb_alpha.is_done(now)
                || !self.sb_parts.is_done(now)
                || self.sb_arrow_fades.busy(now);
            more |= self.sb_busy;
        }
        if self.rolled_up && self.roll_anim.is_none() {
            // Rolled: nothing is visible, and a glide must not keep moving the hidden offset.
            self.content_busy = false;
            self.scroll_anim = None;
            self.jelly.reset();
            content = false;
        } else if self.jelly.step(now) {
            content = true;
            more = true;
        } else if self.content_busy {
            content = true;
        }
        if content {
            if glide_done {
                self.note_scroll_activity();
                self.request_hover_refresh();
            }
            if self.marquee.is_some() {
                self.update_marquee_selection();
            }
            let before = self.scroll_y;
            let _ = self.redraw_content();
            if self.scroll_y != before {
                // The draw clamped the offset (content shrank mid-glide): drop the glide.
                self.scroll_anim = None;
            }
            more |= self.content_busy;
        }
        if self.chrome_busy && draw_chrome {
            let _ = self.draw_chrome_panel();
            more |= self.chrome_busy;
        }
        more
    }
}

impl FenceWindow {
    /// One compositor frame: advances the roll / auto-height / folder-expand animation and every
    /// other client tween. Returns true while something still moves (the app then asks the frame
    /// clock for the next frame). Re-entrancy: the window is resized with no borrow held.
    pub fn on_frame(&self, now: Instant) -> bool {
        let hwnd = self.hwnd();
        let moved = flush_window_drag(&self.view, hwnd, now, None);
        enum GeomStep {
            Folder {
                left: i32,
                top: i32,
                w: i32,
                h: i32,
                done: bool,
                expanded: bool,
            },
            RollOrHeight {
                w: Option<i32>,
                h: i32,
                done: bool,
                rolled_at_end: Option<bool>,
            },
        }
        // Phase 1: compute under a short borrow.
        let (geom, more) = {
            let mut v = self.view.borrow_mut();
            let geom = if let Some(fa) = &v.folder_anim {
                let done = fa.left.is_done(now)
                    && fa.top.is_done(now)
                    && fa.width.is_done(now)
                    && fa.height.is_done(now);
                let (l, t, w, h) = if done {
                    (
                        fa.left.target().round() as i32,
                        fa.top.target().round() as i32,
                        fa.width.target().round().max(1.0) as i32,
                        fa.height.target().round().max(1.0) as i32,
                    )
                } else {
                    (
                        fa.left.value_at(now).round() as i32,
                        fa.top.value_at(now).round() as i32,
                        fa.width.value_at(now).round().max(1.0) as i32,
                        fa.height.value_at(now).round().max(1.0) as i32,
                    )
                };
                Some(GeomStep::Folder {
                    left: l,
                    top: t,
                    w,
                    h,
                    done,
                    expanded: fa.expanded,
                })
            } else {
                // A collapse to a left tab column (or an expand from it) also moves the width.
                let width = v
                    .roll_anim
                    .as_ref()
                    .and_then(|a| a.width)
                    .map(|t| t.value_at(now).round() as i32);
                v.roll_anim
                    .as_ref()
                    .map(|a| (a.height, Some(a.rolled_at_end)))
                    .or_else(|| v.height_anim.map(|t| (t, None)))
                    .map(|(t, rolled)| GeomStep::RollOrHeight {
                        w: width,
                        h: t.value_at(now).round().max(1.0) as i32,
                        done: t.is_done(now),
                        rolled_at_end: rolled,
                    })
            };
            // If the size changes, WM_SIZE will render the new chrome. Drawing hover
            // feedback here would first publish the same frame at the previous size.
            let draw_chrome = !moved
                && match &geom {
                    None => true,
                    Some(GeomStep::Folder { w, h, .. }) => {
                        let (cur_w, cur_h) = window::window_rect_size(hwnd);
                        *w == cur_w && *h == cur_h
                    }
                    Some(GeomStep::RollOrHeight { w, h, .. }) => {
                        let (cur_w, cur_h) = window::window_rect_size(hwnd);
                        *h == cur_h && w.is_none_or(|w| w == cur_w)
                    }
                };
            let more = v.tick(now, draw_chrome);
            (geom, more)
        };
        // Phase 2: window geometry with no borrow held (WM_SIZE re-enters the handler; while
        // an animation runs it only redraws the chrome and moves the shadow).
        let Some(geom) = geom else {
            return more;
        };
        match geom {
            GeomStep::Folder {
                left,
                top,
                w,
                h,
                done,
                expanded,
            } => {
                let _ = window::set_window_bounds(hwnd, left, top, w, h);
                if !done {
                    return true;
                }
                let mut v = self.view.borrow_mut();
                v.folder_anim = None;
                let _ = v.motion.stop(&v.content_panel.visual, Prop::Opacity);
                let _ = v.motion.stop(&v.content_panel.visual, Prop::Scale);
                v.content_panel.visual.set_opacity(1.0);
                v.motion.set_scale(&v.content_panel.visual, 1.0);
                let (fw, fh) = window::window_rect_size(hwnd);
                if let Err(e) = v.layout_panels(fw, fh) {
                    tracing::error!(error = %e, "layout after folder animation failed");
                }
                if expanded && let Some(i) = v.anchor_index {
                    v.scroll_into_view(i, false);
                }
                if let Err(e) = v.redraw() {
                    tracing::error!(error = %e, "redraw after folder animation failed");
                }
                v.update_shadow_now();
                more
            }
            GeomStep::RollOrHeight {
                w,
                h,
                done,
                rolled_at_end,
            } => {
                let r = window::window_rect(hwnd);
                let w = w.unwrap_or(r.right - r.left);
                let _ = window::set_window_bounds(hwnd, r.left, r.top, w, h);
                if !done {
                    return true;
                }
                // Phase 3: final geometry — lay the frozen content out once and rasterise everything.
                let (queue, behavior) = {
                    let mut v = self.view.borrow_mut();
                    v.roll_anim = None;
                    v.height_anim = None;
                    let _ = v.motion.stop(&v.content_panel.visual, Prop::Offset);
                    v.content_panel
                        .visual
                        .set_offset(v.content_x as f32, v.content_y as f32, 0.0);
                    if let Some(rolled) = rolled_at_end {
                        v.rolled_up = rolled;
                        v.content_panel.visual.set_opacity(1.0);
                        v.content_panel.visual.set_visible(!rolled);
                    }
                    let (w, h) = window::window_rect_size(hwnd);
                    if let Err(e) = v.layout_panels(w, h).and_then(|_| v.redraw()) {
                        tracing::error!(error = %e, "redraw after height animation failed");
                    }
                    v.update_shadow_now();
                    (v.queue.clone(), v.behavior.clone())
                };
                queue_bounds_changed(&queue, &behavior, self.id, hwnd);
                more
            }
        }
    }
}
