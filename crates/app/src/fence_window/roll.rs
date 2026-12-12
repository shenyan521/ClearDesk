//! Roll-up / expand height tween, auto-height settle, hover-peek close, whole-window show / hide fades and shadow coordination.

use super::*;

/// The rolled state the chrome shows: the end state of a roll in flight, else the resting one.
pub(super) fn roll_target_of(rolling_to: Option<bool>, rolled_up: bool) -> bool {
    rolling_to.unwrap_or(rolled_up)
}

/// Roll-up / expand: the window height itself moves, which only the app can animate (an
/// HWND has no compositor properties), so this is a client tween ticked by the frame clock.
/// While it runs nothing is re-rasterised but the chrome (the content surface is frozen at its
/// expanded size and simply revealed / concealed by the shrinking HWND while its opacity
/// cross-fades on the compositor).
pub(super) struct RollAnim {
    pub(super) height: Tween,
    /// A fence with a left tab column collapses to that column: its width moves too.
    pub(super) width: Option<Tween>,
    pub(super) rolled_at_end: bool,
}

/// Whole-window fade (root visual opacity, plus a 0.97 scale for entrances / exits). The
/// completion arrives as `WM_APP_FADE_DONE` with the generation, so a fade that was reversed
/// or restarted in the meantime is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VisFade {
    /// Fading in; the shadow is shown at once and fades with the plate.
    Showing,
    /// Fading out; the window is hidden when the fade completes (`destroy` = the app then
    /// drops the window).
    Hiding { destroy: bool },
}

/// Shows a fence window with a 167 ms fade (`entrance` adds the 0.97 → 1 scale of a new
/// window); the shadow is shown at once at alpha 0 and fades with the plate. Already-visible
/// windows are left alone. Borrow-free around `ShowWindow`, which re-enters the handler with
/// WM_SHOWWINDOW.
pub(super) fn show_with_fade(view: &ViewCell, hwnd: HWND, entrance: bool) {
    let visible = desktop::is_visible(hwnd);
    let animate = {
        let mut v = view.borrow_mut();
        // A retired window is on its way out: nothing may bring it back.
        if v.retired || (visible && v.vis_fade.is_none()) {
            return;
        }
        v.prepare_fade_in(entrance)
    };
    if !visible {
        desktop::show_no_activate(hwnd);
    }
    if !animate {
        return;
    }
    let shadow = {
        let mut v = view.borrow_mut();
        // A refused batch rests the window (and the shadow's alpha) at once; otherwise the
        // shadow is still at alpha 0 and fades in under the frame clock.
        v.start_fade_in(entrance);
        v.shadow.hwnd()
    };
    show_shadow(shadow, hwnd);
}

/// Hides a fence window with a 167 ms fade; `exit` adds the 0.97 scale of a window going
/// away for good, `destroy` makes the completion post `Command::FadeOutDone` so the app can
/// drop the window. Returns false when the window was hidden at once (animations off, or not
/// visible) — the caller may then destroy it immediately. While the fade runs the shadow stays
/// visible and fades with the plate (its HWND is hidden on completion); on a plain hide it is
/// hidden here, with no borrow held: `ShowWindow` on it may re-enter the message loop.
pub(super) fn hide_with_fade(view: &ViewCell, hwnd: HWND, exit: bool, destroy: bool) -> bool {
    if !desktop::is_visible(hwnd) {
        return false;
    }
    let (animated, shadow) = {
        let mut v = view.borrow_mut();
        (v.begin_fade_out(exit, destroy), v.shadow.hwnd())
    };
    if !animated {
        desktop::hide_window(shadow);
        desktop::hide_window(hwnd);
    }
    animated
}

/// Shows a fence's shadow window just below it. Called with no view borrow held.
pub(super) fn show_shadow(shadow: HWND, fence: HWND) {
    desktop::show_no_activate(shadow);
    let _ = desktop::insert_after(shadow, fence);
}

impl FenceViewState {
    fn native_plate_spec(&self) -> Option<crate::shadow::NativePlate> {
        if !self.native_icons {
            return None;
        }
        let tint = self.style.tint.map(|c| {
            [
                (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
                (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
                (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        });
        let hovered = self.mouse_inside
            || self.drop_hover
            || self.merge_hint
            || self.title_renaming;
        Some(crate::shadow::NativePlate {
            fill_alpha: (self.opacity.clamp(0.0, 1.0) * 0.24 * 255.0).round() as u8,
            light: matches!(self.theme.mode, pecofence_render::ThemeMode::Light),
            tint,
            tint_title_only: self.style.tint_title_only,
            title_px: (self.title_h_px() - self.plate_inset_px).max(0),
            hovered,
        })
    }

    pub(super) fn update_shadow(&mut self) {
        if pecofence_core::brand::var_os("CLEARDESK_NO_SHADOW").is_some() {
            self.shadow.hide();
            return;
        }
        self.shadow
            .set_native_plate(self.native_plate_spec(), self.hwnd);
        let r = self.plate_rect();
        if self.shadow.body_size() == Some((r.right - r.left, r.bottom - r.top)) {
            // Move only: cheap reposition, never throttled (a lagging shadow reads as a ghost).
            self.shadow.update(r, self.dpi);
            return;
        }
        if self.height_animating() {
            // Frame-clock driven resize: one upload per frame keeps the shadow on the plate.
            self.update_shadow_now();
            return;
        }
        let now = Instant::now();
        if let Some(t) = self.shadow_uploaded
            && now.duration_since(t).as_millis() < SHADOW_MIN_INTERVAL_MS
        {
            // Too soon after the previous upload: let the body render at full rate and refresh
            // the shadow with a trailing timer instead.
            window::set_timer(self.hwnd, TIMER_SHADOW, SHADOW_MIN_INTERVAL_MS as u32);
            return;
        }
        self.update_shadow_now();
    }

    pub(super) fn update_shadow_now(&mut self) {
        window::kill_timer(self.hwnd, TIMER_SHADOW);
        self.shadow
            .set_native_plate(self.native_plate_spec(), self.hwnd);
        let r = self.plate_rect();
        self.shadow.update(r, self.dpi);
        self.shadow_uploaded = Some(Instant::now());
    }

    /// Screen rect of the visible plate: the window, minus a title row that title on hover
    /// has folded away (the shadow casts from this).
    pub(super) fn plate_rect(&self) -> RECT {
        let mut r = window::window_rect(self.hwnd);
        r.top = (r.top + self.plate_inset_px).min(r.bottom - 1);
        r
    }

    /// After a chrome draw moved the plate's top edge or changed its alpha: the root clip and
    /// the shadow follow (per frame while the fold or the 全透明 fade runs).
    pub(super) fn sync_plate_shape(&mut self, inset_px: i32, alpha: f32) {
        if inset_px != self.plate_inset_px {
            self.plate_inset_px = inset_px;
            let (w, h) = self.chrome_panel.size_px();
            if let Err(error) = self.update_shape_clip(w, h) {
                tracing::warn!(%error, "plate clip update failed");
            }
            self.update_shadow_now();
        }
        if (alpha - self.plate_alpha).abs() > f32::EPSILON {
            self.plate_alpha = alpha;
            self.apply_shadow_alpha(Instant::now());
        }
    }

    /// The shadow surface carries the selection ring even when the background is transparent.
    pub(super) fn apply_shadow_alpha(&mut self, now: Instant) {
        let a = self.shadow_alpha.value_at(now).clamp(0.0, 1.0);
        self.shadow.set_alpha((a * 255.0).round() as u8);
    }

    /// The window geometry is being animated (roll-up / expand, auto-height settle, or large
    /// folder expansion): the content surface is frozen and only the chrome and shadow follow.
    pub(super) fn height_animating(&self) -> bool {
        self.roll_anim.is_some() || self.height_anim.is_some() || self.folder_anim.is_some()
    }

    /// The rolled state the chrome should show: the end state of a roll in flight, else the
    /// resting one. Chevron, item count and tab-strip layout follow this so they animate with
    /// the collapse rather than flipping when it lands (`rolled_up` itself is committed at the
    /// end so persistence and hit-testing see the settled state).
    pub(super) fn roll_target(&self) -> bool {
        roll_target_of(
            self.roll_anim.as_ref().map(|a| a.rolled_at_end),
            self.rolled_up,
        )
    }

    /// Step 1 of a fade-in, before `ShowWindow`: the root is made transparent and scaled (and
    /// offset slightly below for new-window entrances) so the first composed frame is invisible.
    /// Returns false when animations are off — the caller then shows the window plainly.
    pub(super) fn prepare_fade_in(&mut self, entrance: bool) -> bool {
        window::kill_timer(self.hwnd, TIMER_VISIBILITY_FINISH);
        self.vis_deadline = None;
        if !self.motion.enabled() {
            self.vis_fade = None;
            self.reset_root();
            return false;
        }
        self.vis_gen += 1;
        let now = Instant::now();
        // Reversing a fade-out continues from its current opacity instead of restarting at 0.
        if self.vis_fade.is_none() {
            self.root.set_opacity(0.0);
            self.motion.set_scale(
                &self.root,
                if entrance {
                    ENTRANCE_SCALE
                } else {
                    QUICK_FADE_SCALE
                },
            );
            if entrance {
                self.root
                    .set_offset(0.0, ENTRANCE_SLIDE_DIP * self.scale(), 0.0);
            } else {
                self.root.set_offset(0.0, 0.0, 0.0);
            }
            self.shadow.set_alpha(0);
            self.shadow_alpha = Tween::at(0.0, now);
        }
        let shadow_dur = if entrance {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(180)
        };
        self.shadow_alpha
            .retarget(1.0, shadow_dur, Curve::Decelerate, now);
        self.shadow_fading = true;
        self.frames.request();
        self.vis_fade = Some(VisFade::Showing);
        true
    }

    /// Step 2 of a fade-in, after `ShowWindow`: expressive Windows 11 GPU DirectComposition
    /// pop-in — opacity 0 → 1, spring scale + optional vertical glide; zero CPU cost on DWM.
    pub(super) fn start_fade_in(&mut self, entrance: bool) -> bool {
        let root = self.root.clone();
        let motion = self.motion.clone();
        let done = self.poster(WM_APP_FADE_DONE, self.vis_gen);
        let scale_dur = if entrance {
            Duration::from_millis(280)
        } else {
            Duration::from_millis(210)
        };
        let scale_curve = if entrance {
            Curve::FluentSpring
        } else {
            Curve::Expressive
        };
        let started = motion.batch(
            || {
                motion.fade_to(&root, 1.0, motion::FAST, Curve::Decelerate)?;
                motion.scale_to(&root, 1.0, scale_dur, scale_curve)?;
                if entrance {
                    motion.move_to(&root, 0.0, 0.0, scale_dur, Curve::FluentSpring)?;
                }
                Ok(())
            },
            done,
        );
        if let Err(e) = started {
            // No completion will ever arrive: finish synchronously or the fence stays invisible.
            tracing::warn!(error = %e, "fade-in batch failed; showing plainly");
            self.vis_fade = None;
            self.reset_root();
            return false;
        }
        self.vis_deadline =
            Some(Instant::now() + Duration::from_millis(COMPOSITION_FINISH_MS as u64));
        window::set_timer(self.hwnd, TIMER_VISIBILITY_FINISH, COMPOSITION_FINISH_MS);
        if entrance && self.motion.enabled() && !self.rolled_up && !self.native_icons {
            self.jelly
                .arm_cascade(false, self.material_opacity() > 0.05);
            self.content_busy = true;
            self.frames.request();
        }
        true
    }

    /// Expressive GPU exit: opacity → 0 and scale shrinks cleanly with Accelerate curve;
    /// `exit` (fence deleted / merged away) also glides downward slightly.
    pub(super) fn begin_fade_out(&mut self, exit: bool, destroy: bool) -> bool {
        window::kill_timer(self.hwnd, TIMER_VISIBILITY_FINISH);
        self.vis_deadline = None;
        self.hide_tip();
        // A retired window must always end in `FadeOutDone`, whoever hides it (quick hide,
        // Peek) while its exit fade is still running.
        let destroy = destroy || self.retired;
        if !self.motion.enabled() {
            self.vis_fade = None;
            return false;
        }
        self.vis_gen += 1;
        self.vis_fade = Some(VisFade::Hiding { destroy });
        let root = self.root.clone();
        let motion = self.motion.clone();
        let done = self.poster(WM_APP_FADE_DONE, self.vis_gen);
        let dur = if exit {
            Duration::from_millis(180)
        } else {
            Duration::from_millis(150)
        };
        let scale_to = if exit { 0.86 } else { QUICK_FADE_SCALE };
        let drop_px = 12.0 * self.scale();
        let started = motion.batch(
            || {
                motion.fade_to(&root, 0.0, dur, Curve::Accelerate)?;
                motion.scale_to(&root, scale_to, dur, Curve::Accelerate)?;
                if exit {
                    motion.move_to(&root, 0.0, drop_px, dur, Curve::Accelerate)?;
                }
                Ok(())
            },
            done,
        );
        if let Err(e) = started {
            tracing::warn!(error = %e, "fade-out batch failed; hiding plainly");
            self.vis_fade = None;
            return false;
        }
        let now = Instant::now();
        self.shadow_alpha
            .retarget(0.0, dur, Curve::Accelerate, now);
        self.shadow_fading = true;
        self.frames.request();
        self.vis_deadline = Some(now + Duration::from_millis(COMPOSITION_FINISH_MS as u64));
        window::set_timer(self.hwnd, TIMER_VISIBILITY_FINISH, COMPOSITION_FINISH_MS);
        true
    }

    /// Resting visual state of a shown window (after a fade or a plain show): opaque,
    /// unscaled, unshifted, shadow at full alpha.
    pub(super) fn reset_root(&mut self) {
        window::kill_timer(self.hwnd, TIMER_VISIBILITY_FINISH);
        self.vis_deadline = None;
        let _ = self.motion.stop(&self.root, Prop::Opacity);
        let _ = self.motion.stop(&self.root, Prop::Scale);
        let _ = self.motion.stop(&self.root, Prop::Offset);
        self.root.set_opacity(1.0);
        self.motion.set_scale(&self.root, 1.0);
        self.root.set_offset(0.0, 0.0, 0.0);
        self.shadow_alpha = Tween::at(1.0, Instant::now());
        self.shadow_fading = false;
        self.apply_shadow_alpha(Instant::now());
    }

    /// Advances the shadow's fade for one frame (see `shadow_alpha`); true while it still moves.
    pub(super) fn tick_shadow_alpha(&mut self, now: Instant) -> bool {
        if !self.shadow_fading {
            return false;
        }
        self.apply_shadow_alpha(now);
        if self.shadow_alpha.is_done(now) {
            self.shadow_fading = false;
            return false;
        }
        true
    }

    /// Title on hover for this fence: its own choice, else the global setting. A fence whose
    /// tabs are on the left has no title row to fold away.
    pub(super) fn title_on_hover(&self) -> bool {
        !self.tabs_on_rail()
            && self
                .title_on_hover_override
                .unwrap_or_else(|| self.behavior.title_on_hover.get())
    }

    /// Whether the title row is shown right now (title-on-hover rule): also while another
    /// fence is dragged over it to merge and while the title is being renamed.
    pub(super) fn title_visible_target(&self) -> bool {
        if self.folder_footer() {
            return true;
        }
        !self.title_on_hover()
            || self.mouse_inside
            || self.roll_target()
            || self.merge_hint
            || self.title_renaming
    }

    /// No background, including on hover, while editing, or in Peek.
    pub(super) fn is_clear(&self) -> bool {
        self.opacity <= 0.0
    }

    /// Interaction feedback never restores a fully transparent background.
    pub(super) fn plate_visible_target(&self) -> bool {
        !self.is_clear()
    }

    /// End width (device px) of a collapse to (or expand from) a left tab column in flight.
    pub(super) fn width_target_px(&self) -> Option<i32> {
        self.roll_anim
            .as_ref()
            .and_then(|a| a.width)
            .map(|w| w.target().round() as i32)
    }

    /// End height (device px) of the roll / auto-height tween in flight.
    pub(super) fn height_target_px(&self) -> Option<i32> {
        self.roll_anim
            .as_ref()
            .map(|a| a.height.target())
            .or_else(|| self.height_anim.map(|t| t.target()))
            .map(|h| h.round() as i32)
    }

    /// A popup that kept a hover peek open has closed: the 400 ms close countdown starts
    /// now (a WM_MOUSEMOVE inside the fence cancels it as usual). `SetTimer` is safe under
    /// the borrow.
    pub(super) fn resume_peek_close(&self) {
        if self.peeking {
            window::kill_timer(self.hwnd, TIMER_PEEK_CLOSE);
            window::set_timer(self.hwnd, TIMER_PEEK_CLOSE, PEEK_CLOSE_MS);
        }
    }

    pub(super) fn begin_peek_unroll(&mut self) {
        self.peeking = true;
        if self.native_icons {
            self.queue.push(Command::NativeReconcile);
        }
        if self.expanded_h_px <= self.title_h_px() {
            self.expanded_h_px = self.title_h_px() + (200.0 * self.scale()) as i32;
        }
        self.start_roll_anim(false);
    }

    pub(super) fn start_roll_anim(&mut self, rolled: bool) {
        self.hide_tip();
        let now = Instant::now();
        // Painted x per tab before the target state changes: the pills slide the 64 DIP the
        // item-count reserve takes (or frees) instead of jumping there.
        let prev: Vec<(FenceId, f32)> = self
            .tabs
            .iter()
            .map(|t| t.id)
            .zip(self.tab_draw_xs(now))
            .collect();
        // The roll owns the height (and the content panel) from here on.
        self.height_anim = None;
        self.finish_content_swap_now();
        let cur = window::window_rect(self.hwnd);
        let (cur_w, cur_h) = (cur.right - cur.left, cur.bottom - cur.top);
        // A fence with a left tab column collapses to the column (its title bar) rather than
        // to a title row: the width moves with the height.
        let to_w = self.tabs_on_rail().then(|| {
            if rolled {
                self.rolled_w_px()
            } else {
                self.expanded_w_px
            }
        });
        self.column_collapsed = rolled && to_w.is_some();
        let to_h = if rolled {
            self.rolled_h_px()
        } else if self.auto_height {
            // Items may have changed while rolled (the remembered height is stale then): expand
            // straight to the fitting height so the settle does not add a second glide.
            let h = self.fitting_height_px();
            self.expanded_h_px = h;
            h
        } else {
            self.expanded_h_px.max(self.title_h_px() + 40)
        };
        let mid_roll = self.roll_anim.is_some();
        if rolled {
            // WinUI Expander: the content cross-fades out (83 ms linear) while the height
            // collapses; the surface stays at its expanded size and the shrinking HWND
            // conceals it, so nothing is re-rasterised.
            self.jelly.reset();
            let _ = self.motion.fade_to(
                &self.content_panel.visual,
                0.0,
                motion::FASTER,
                Curve::Linear,
            );
        } else {
            self.rolled_up = false;
            // Rasterise the content once at its final size; the growing HWND reveals it.
            let w = to_w.unwrap_or_else(|| self.chrome_panel.size_px().0);
            let top = self.content_y;
            let _ = self
                .content_panel
                .resize((w - self.content_x).max(1), (to_h - top).max(1));
            self.content_panel
                .visual
                .set_offset(self.content_x as f32, top as f32, 0.0);
            if !mid_roll {
                self.content_panel.visual.set_opacity(0.0);
                if self.motion.enabled() {
                    self.content_panel.visual.set_offset(
                        self.content_x as f32,
                        top as f32 - 16.0 * self.scale(),
                        0.0,
                    );
                }
            }
            self.content_panel.visual.set_visible(true);
            if self.motion.enabled() && !self.native_icons {
                self.jelly
                    .arm_cascade(false, self.material_opacity() > 0.05);
            }
            let _ = self.redraw_content();
            let _ = self.motion.fade_to(
                &self.content_panel.visual,
                1.0,
                Duration::from_millis(130),
                Curve::Decelerate,
            );
            let _ = self.motion.move_to(
                &self.content_panel.visual,
                self.content_x as f32,
                top as f32,
                Duration::from_millis(270),
                Curve::Expressive,
            );
        }
        // Expressive Windows 11 Expander: lively expand with subtle spring settle, snappy collapse.
        let (dur, curve) = if rolled {
            (Duration::from_millis(180), Curve::Collapse)
        } else {
            (Duration::from_millis(310), Curve::Expressive)
        };
        self.roll_anim = Some(RollAnim {
            height: self
                .motion
                .tween(cur_h as f32, to_h as f32, dur, curve, now),
            width: to_w.map(|w| self.motion.tween(cur_w as f32, w as f32, dur, curve, now)),
            rolled_at_end: rolled,
        });
        // Chevron angle (and anything else reading the roll progress) moves with the height:
        // same duration and curve, continuous when a roll is reversed mid-flight.
        self.roll_t
            .retarget(rolled as u8 as f32, self.anim_dur(dur), curve, now);
        // A left tab column keeps its pills where they are (it has no item count to make room
        // for, and it is hidden while rolled).
        if self.tabs.len() > 1 && self.tab_drag.is_none() && !self.tabs_on_rail() {
            self.sync_tab_slides(&prev, now);
        }
        self.frames.request();
    }

    /// Starts (or retargets) the auto-height settle towards `to_h`: expressive spring settle
    /// for a container changing size in place. Returns false when the caller should snap instead
    /// (tiny change, animations off, window hidden, or a roll owns the height). The content is
    /// rasterised once at the larger of the two sizes so the moving bottom edge only ever
    /// reveals or conceals finished rows.
    pub(super) fn start_height_anim(&mut self, to_h: i32) -> bool {
        if self.roll_anim.is_some() || self.folder_anim.is_some() {
            return false;
        }
        let cur_h = window::window_rect_size(self.hwnd).1;
        let now = Instant::now();
        if (to_h - cur_h).abs() < 2 || !self.motion.enabled() || !desktop::is_visible(self.hwnd) {
            return false;
        }
        let dur = Duration::from_millis(260);
        match self.height_anim.as_mut() {
            Some(t) => t.retarget(to_h as f32, dur, Curve::Expressive, now),
            None => {
                self.height_anim = Some(self.motion.tween(
                    cur_h as f32,
                    to_h as f32,
                    dur,
                    Curve::Expressive,
                    now,
                ));
            }
        }
        let (w, ch) = self.content_panel.size_px();
        let target_ch = (to_h - self.content_y).max(1);
        if target_ch > ch {
            let _ = self.content_panel.resize(w, target_ch);
            let _ = self.redraw_content();
        }
        self.frames.request();
        true
    }
}
