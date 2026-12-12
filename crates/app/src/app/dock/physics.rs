use super::layout::vertical;
use super::*;
use pecofence_core::dock::DockPosition;
use pecofence_render::jelly::{JellyStepParams, RippleRing, TileJelly, ortho_neighbors};
use pecofence_render::motion::Spring;
use std::time::Instant;
use windows_canvas::{Rect as DrawRect, RoundedRect};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CanvasOverhang {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) right: i32,
    pub(super) bottom: i32,
}

#[derive(Default)]
pub(super) struct DockJelly {
    pub(super) engaged: bool,
    pub(super) slots: Vec<TileJelly>,
    pub(super) hovered: Option<usize>,
    pub(super) pressed: Option<usize>,
    /// Whole-pill volume-preserving squash & stretch (- = squished flat onto edge, + = stretched tall).
    pub(super) bar_squash: Spring,
    /// Dynamic outward expansion of both ends of the frosted glass pill in DIPs when hovered.
    pub(super) bar_expand: Spring,
    /// Whole-window screen-space elastic recoil along cross-axis in DIPs (+ = toward edge, - = away).
    pub(super) bar_recoil: Spring,
    /// Along-bar elastic scroll / rubber-band offset in DIPs.
    pub(super) bar_scroll: Spring,
    /// Smart-hide reveal spring (1.0 = tucked off-edge, 0.0 = resting; overshoots to ~-0.13).
    pub(super) reveal_slide: Spring,
    pub(super) reveal_spring_active: bool,
    pub(super) last_tick: Option<Instant>,
}

impl DockJelly {
    pub(super) fn reset(&mut self) {
        self.engaged = false;
        self.slots.clear();
        self.hovered = None;
        self.pressed = None;
        self.bar_squash.snap(0.0);
        self.bar_expand.snap(0.0);
        self.bar_recoil.snap(0.0);
        self.bar_scroll.snap(0.0);
        self.reveal_slide.snap(0.0);
        self.reveal_spring_active = false;
        self.last_tick = None;
    }

    pub(super) fn ensure_slots(&mut self, count: usize) {
        if self.slots.len() != count {
            self.slots.resize_with(count, TileJelly::default);
        }
    }

    pub(super) fn sync_slot_targets(&mut self) {
        let count = self.slots.len();
        for i in 0..count {
            let mut target_scale = 0.0f32;
            let mut target_squash = 0.0f32;
            let mut target_nudge = 0.0f32;
            if let Some(h) = self.hovered {
                let dist = i.abs_diff(h);
                if dist == 0 {
                    target_scale = 1.0;
                } else if dist == 1 {
                    target_scale = 0.52;
                    target_nudge = if i < h { -13.5 } else { 13.5 };
                } else if dist == 2 {
                    target_scale = 0.22;
                    target_nudge = if i < h { -7.0 } else { 7.0 };
                } else if dist == 3 {
                    target_scale = 0.08;
                    target_nudge = if i < h { -2.5 } else { 2.5 };
                }
            }
            if let Some(p) = self.pressed {
                if i == p {
                    target_scale = 0.65;
                    target_squash = -0.24;
                    target_nudge = 0.0;
                } else if i.abs_diff(p) == 1 {
                    target_nudge += if i < p { -4.5 } else { 4.5 };
                }
            }
            self.slots[i].scale.set_target(target_scale);
            self.slots[i].squash.set_target(target_squash);
            self.slots[i].nudge_x.set_target(target_nudge);
            self.slots[i].tilt.set_target(0.0);
        }
        let has_focus = self.hovered.is_some() || self.pressed.is_some();
        self.bar_expand.set_target(if has_focus { 13.0 } else { 0.0 });
    }

    pub(super) fn set_hover(
        &mut self,
        offset: Option<usize>,
        visible: usize,
        now: Instant,
    ) -> bool {
        self.ensure_slots(visible);
        let next = offset.filter(|&o| o < visible);
        let prev = self.hovered;
        if prev == next {
            return false;
        }
        self.engaged = true;
        self.hovered = next;
        self.last_tick.get_or_insert(now);
        if prev.is_none() && next.is_some() {
            self.bar_squash.impulse(2.5);
            self.bar_expand.impulse(42.0);
            self.bar_recoil.impulse(-26.0);
        } else if prev.is_some() && next.is_none() {
            self.bar_squash.impulse(-1.6);
            self.bar_recoil.impulse(12.0);
        }
        if let Some(old) = prev
            && old < self.slots.len()
        {
            self.slots[old].squash.impulse(-1.8);
        }
        if let Some(cur) = next {
            self.slots[cur].hop(178.0, 1, 0.40);
            self.slots[cur].squash.impulse(4.2);
            let sweep_tilt = match prev {
                Some(p) if cur > p => 195.0,
                Some(p) if cur < p => -195.0,
                _ => if cur % 2 == 0 { 140.0 } else { -140.0 },
            };
            self.slots[cur].tilt.impulse(sweep_tilt);
            self.bar_squash.impulse(1.1);

            for d in [-1isize, 1] {
                if let Some(nb) = cur.checked_add_signed(d)
                    && nb < self.slots.len()
                {
                    self.slots[nb].squash.impulse(1.6);
                    self.slots[nb].hop(66.0, 0, 0.34);
                    self.slots[nb].tilt.impulse(d as f32 * 58.0);
                }
            }
            for d in [-2isize, 2] {
                if let Some(nb) = cur.checked_add_signed(d)
                    && nb < self.slots.len()
                {
                    self.slots[nb].squash.impulse(0.75);
                }
            }
        }
        self.sync_slot_targets();
        true
    }

    pub(super) fn press(&mut self, offset: usize, visible: usize, now: Instant) -> bool {
        self.ensure_slots(visible);
        if offset >= visible {
            return false;
        }
        self.engaged = true;
        self.pressed = Some(offset);
        self.last_tick.get_or_insert(now);
        self.slots[offset].cancel_hop();
        self.slots[offset].squash.impulse(-3.2);
        self.bar_squash.set_target(-0.85);
        self.bar_squash.impulse(-2.8);
        self.bar_recoil.set_target(2.4);
        self.bar_recoil.impulse(20.0);
        for d in [-1isize, 1] {
            if let Some(nb) = offset.checked_add_signed(d)
                && nb < visible
            {
                self.slots[nb].nudge_x.impulse(d as f32 * 34.0);
                self.slots[nb].squash.impulse(1.2);
                self.slots[nb].tilt.impulse(d as f32 * 42.0);
            }
        }
        self.sync_slot_targets();
        true
    }

    pub(super) fn release_cancel(&mut self, now: Instant) -> bool {
        let Some(p) = self.pressed.take() else {
            return false;
        };
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        if p < self.slots.len() {
            self.slots[p].squash.impulse(3.2);
            self.slots[p].hop(95.0, 0, 0.35);
        }
        self.bar_squash.set_target(0.0);
        self.bar_squash.impulse(2.8);
        self.bar_recoil.set_target(0.0);
        self.bar_recoil.impulse(-28.0);
        self.sync_slot_targets();
        true
    }

    pub(super) fn trigger_launch(
        &mut self,
        offset: usize,
        visible: usize,
        launches_panel: bool,
        now: Instant,
    ) -> bool {
        self.ensure_slots(visible);
        self.engaged = true;
        self.pressed = None;
        self.last_tick.get_or_insert(now);
        self.bar_squash.set_target(0.0);
        self.bar_recoil.set_target(0.0);
        if offset < visible {
            if launches_panel {
                self.slots[offset].squash.impulse(5.0);
                self.slots[offset].hop(170.0, 1, 0.42);
                self.slots[offset].tilt.impulse(190.0);
                self.bar_squash.impulse(-3.8);
                self.bar_recoil.impulse(42.0);
            } else {
                // Exaggerated 3-hop celebratory super-bounce + jelly wag!
                self.slots[offset].squash.impulse(6.2);
                self.slots[offset].hop_vel = 248.0;
                self.slots[offset].hop_bounces = 2;
                self.slots[offset].hop_restitution = 0.50;
                self.slots[offset].tilt.impulse(if offset.is_multiple_of(2) {
                    250.0
                } else {
                    -250.0
                });
                self.bar_squash.impulse(5.2);
                self.bar_recoil.impulse(-58.0);
            }
            for (dist, weight) in [(1isize, 1.0f32), (2isize, 0.48f32)] {
                for sign in [-1isize, 1] {
                    if let Some(nb) = offset.checked_add_signed(sign * dist)
                        && nb < visible
                    {
                        self.slots[nb].nudge_x.impulse(sign as f32 * 56.0 * weight);
                        self.slots[nb].squash.impulse(2.1 * weight);
                        self.slots[nb].tilt.impulse(sign as f32 * 95.0 * weight);
                        self.slots[nb].hop(if dist == 1 { 102.0 } else { 52.0 }, 0, 0.36);
                    }
                }
            }
        }
        self.sync_slot_targets();
        true
    }

    pub(super) fn trigger_scroll(
        &mut self,
        shifted_slots: isize,
        wheel_dir: isize,
        step_dip: f32,
        visible: usize,
        now: Instant,
    ) {
        self.ensure_slots(visible);
        self.engaged = true;
        self.hovered = None;
        self.pressed = None;
        self.bar_squash.set_target(0.0);
        self.bar_recoil.set_target(0.0);
        self.sync_slot_targets();
        self.last_tick.get_or_insert(now);
        if shifted_slots != 0 {
            let max_shift = step_dip * 1.4;
            self.bar_scroll.pos = (self.bar_scroll.pos + shifted_slots as f32 * step_dip * 0.68)
                .clamp(-max_shift, max_shift);
            self.bar_scroll.set_target(0.0);
            self.bar_squash.impulse(-1.8);
            let tilt = if shifted_slots > 0 { -90.0 } else { 90.0 };
            for s in &mut self.slots {
                s.tilt.impulse(tilt);
            }
        } else {
            self.bar_scroll.set_target(0.0);
            self.bar_scroll.impulse((wheel_dir as f32) * 145.0);
            self.bar_squash.impulse(-1.6);
            let tilt = (wheel_dir as f32) * 75.0;
            for s in &mut self.slots {
                s.tilt.impulse(tilt);
            }
        }
    }

    pub(super) fn trigger_reveal(&mut self, from_slide: f32, now: Instant) {
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        self.reveal_slide.pos = from_slide.clamp(0.0, 1.0);
        self.reveal_slide.vel = -1.1;
        self.reveal_slide.set_target(0.0);
        self.reveal_spring_active = true;
        self.bar_squash.impulse(4.0);
    }

    /// Advances all Dock jelly springs. Returns `(needs_repaint, needs_present, still_busy)`.
    pub(super) fn step(&mut self, now: Instant) -> (bool, bool, bool) {
        if !self.engaged && !self.reveal_spring_active {
            self.last_tick = None;
            return (false, false, false);
        }
        let dt = self
            .last_tick
            .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0, 0.05);
        self.last_tick = Some(now);

        let mut repaint = false;
        let mut present = false;
        let mut impact_total = 0.0f32;
        for slot in &mut self.slots {
            let (slot_moving, impact) = slot.step(dt, &JellyStepParams::DOCK_BAR);
            repaint |= slot_moving;
            impact_total += impact;
        }
        if impact_total > 22.0 {
            self.bar_squash.impulse(-(impact_total / 58.0).min(3.2));
            self.bar_recoil.impulse((impact_total / 7.5).min(24.0));
        }
        repaint |= self.bar_squash.step(dt, 340.0, 13.0, 0.002, 0.01);
        repaint |= self.bar_expand.step(dt, 300.0, 14.5, 0.05, 0.3);
        let scroll_moving = self.bar_scroll.step(dt, 320.0, 15.0, 0.05, 0.3);
        repaint |= scroll_moving;
        present |= scroll_moving;
        present |= self.bar_recoil.step(dt, 300.0, 13.0, 0.03, 0.2);
        if self.reveal_spring_active {
            let rev_moving = self.reveal_slide.step(dt, 310.0, 17.5, 0.001, 0.008);
            present = true;
            if !rev_moving {
                self.reveal_spring_active = false;
            }
        }
        let busy = repaint || present;
        if !busy {
            self.last_tick = None;
            if self.hovered.is_none()
                && self.pressed.is_none()
                && !self.reveal_spring_active
                && self.bar_squash.target == 0.0
                && self.bar_squash.is_settled(0.002, 0.01)
                && self.bar_expand.target == 0.0
                && self.bar_expand.is_settled(0.05, 0.3)
                && self.bar_recoil.target == 0.0
                && self.bar_recoil.is_settled(0.03, 0.2)
                && self.bar_scroll.target == 0.0
                && self.bar_scroll.is_settled(0.05, 0.3)
                && self.slots.iter().all(|s| s.is_at_rest(&JellyStepParams::DOCK_BAR))
            {
                self.engaged = false;
            }
        }
        (repaint, present, busy)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HeaderButton {
    #[default]
    None,
    Back,
    Close,
}

#[derive(Default)]
pub(super) struct PanelMotion {
    pub(super) engaged: bool,
    pub(super) tiles: Vec<TileJelly>,
    pub(super) cols: usize,
    pub(super) rows: usize,
    pub(super) hovered_local: Option<usize>,
    pub(super) selected_local: Option<usize>,
    pub(super) pressed_local: Option<usize>,
    /// Horizontal spring slide for folder navigation in DIPs.
    pub(super) slide_x: Spring,
    /// Vertical spring glide / rubber-band for mouse wheel scrolling in DIPs.
    pub(super) scroll_y: Spring,
    /// Diagonal Liquid-Glass sheen sweep across panel on open / folder switch (0.0..=1.0).
    pub(super) sheen: f32,
    pub(super) sheen_active: bool,
    /// Header button hover/press highlight springs.
    pub(super) header_back: Spring,
    pub(super) header_close: Spring,
    /// Expanding click/launch energy ripple rings (fixed inline buffer -> zero heap allocation).
    pub(super) ripples: [RippleRing; 3],
    pub(super) ripple_next: usize,
    pub(super) last_tick: Option<Instant>,
}

impl PanelMotion {
    pub(super) fn reset(&mut self) {
        self.engaged = false;
        self.tiles.clear();
        self.cols = 0;
        self.rows = 0;
        self.hovered_local = None;
        self.selected_local = None;
        self.pressed_local = None;
        self.slide_x.snap(0.0);
        self.scroll_y.snap(0.0);
        self.sheen = 0.0;
        self.sheen_active = false;
        self.header_back.snap(0.0);
        self.header_close.snap(0.0);
        self.ripples = [RippleRing::default(); 3];
        self.last_tick = None;
    }

    pub(super) fn ensure_grid(&mut self, rows: usize, cols: usize) {
        let count = rows.saturating_mul(cols);
        self.rows = rows;
        self.cols = cols;
        if self.tiles.len() != count {
            self.tiles.resize_with(count, TileJelly::default);
        }
    }

    pub(super) fn spawn_ripple(&mut self, cx_dip: f32, cy_dip: f32, now: Instant) {
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        RippleRing::spawn(&mut self.ripples, &mut self.ripple_next, cx_dip, cy_dip);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn trigger_cascade(
        &mut self,
        rows: usize,
        cols: usize,
        visible_items: usize,
        edge: DockPosition,
        light: bool,
        animate: bool,
        now: Instant,
    ) {
        self.rows = rows;
        self.cols = cols;
        let count = rows.saturating_mul(cols);
        self.tiles.clear();
        self.tiles.resize_with(count, TileJelly::default);
        if !animate {
            self.sheen = 0.0;
            self.sheen_active = false;
            return;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        let step_s = if light { 0.011 } else { 0.018 };
        let max_delay = if light { 0.095 } else { 0.175 };
        let start_val = if light { 0.45 } else { 0.0 };
        let init_vel = if light { 2.4 } else { 1.6 };
        let max_r = rows.saturating_sub(1);
        let max_c = cols.saturating_sub(1);
        let center_c = max_c as f32 * 0.5;
        let center_r = max_r as f32 * 0.5;
        let active_n = visible_items.min(count);
        for i in 0..active_n {
            let r = i / cols.max(1);
            let c = i % cols.max(1);
            // Radiate outward from the Dock anchor side so items bloom out of the Dock icon.
            let dist = match edge {
                DockPosition::Bottom => (max_r - r) as f32 + (c as f32 - center_c).abs() * 0.55,
                DockPosition::Top => r as f32 + (c as f32 - center_c).abs() * 0.55,
                DockPosition::Left => c as f32 + (r as f32 - center_r).abs() * 0.55,
                DockPosition::Right => (max_c - c) as f32 + (r as f32 - center_r).abs() * 0.55,
            };
            self.tiles[i].arm_entrance(
                start_val,
                init_vel,
                (dist * step_s).min(max_delay),
                if (r + c).is_multiple_of(2) { 1.0 } else { -1.0 },
            );
        }
        if !light {
            self.sheen = 0.0;
            self.sheen_active = true;
        }
    }

    pub(super) fn sync_tile_targets(&mut self) {
        let cols = self.cols.max(1);
        let focus = self.hovered_local.or(self.selected_local);
        for i in 0..self.tiles.len() {
            let mut target_scale = 0.0f32;
            let mut target_squash = 0.0f32;
            let mut target_nx = 0.0f32;
            let mut target_ny = 0.0f32;
            if let Some(h) = self.hovered_local {
                if i == h {
                    target_scale = 1.0;
                }
            } else if let Some(s) = self.selected_local
                && i == s
            {
                target_scale = 0.85;
            }
            if let Some(f) = focus
                && i != f
            {
                let dr = (i / cols) as isize - (f / cols) as isize;
                let dc = (i % cols) as isize - (f % cols) as isize;
                if dr.abs() + dc.abs() == 1 {
                    let push = if self.hovered_local.is_some() { 3.2 } else { 2.0 };
                    target_nx = dc as f32 * push;
                    target_ny = dr as f32 * push;
                }
            }
            if let Some(p) = self.pressed_local
                && i == p
            {
                target_scale = 0.45;
                target_squash = -0.26;
                target_nx = 0.0;
                target_ny = 0.0;
            }
            self.tiles[i].scale.set_target(target_scale);
            self.tiles[i].squash.set_target(target_squash);
            self.tiles[i].nudge_x.set_target(target_nx);
            self.tiles[i].nudge_y.set_target(target_ny);
            self.tiles[i].tilt.set_target(0.0);
        }
    }

    pub(super) fn focus_tile(
        &mut self,
        local: Option<usize>,
        from_hover: bool,
        animate: bool,
        now: Instant,
    ) -> bool {
        let cols = self.cols.max(1);
        let prev_focus = if from_hover {
            self.hovered_local.or(self.selected_local)
        } else {
            self.selected_local
        };
        if from_hover {
            self.hovered_local = local;
        }
        self.selected_local = local;

        let changed_focus = prev_focus != local;
        if !animate {
            self.sync_tile_targets();
            for t in &mut self.tiles {
                t.scale.snap(t.scale.target);
                t.squash.snap(t.squash.target);
                t.nudge_x.snap(t.nudge_x.target);
                t.nudge_y.snap(t.nudge_y.target);
                t.tilt.snap(0.0);
                t.cancel_hop();
            }
            return changed_focus;
        }

        self.engaged = true;
        self.last_tick.get_or_insert(now);
        if changed_focus {
            if let Some(old) = prev_focus
                && old < self.tiles.len()
            {
                self.tiles[old].squash.impulse(-1.4);
            }
            if let Some(cur) = local
                && cur < self.tiles.len()
            {
                self.tiles[cur].hop(118.0, 1, 0.38);
                self.tiles[cur].squash.impulse(3.2);
                let sweep_tilt = match prev_focus {
                    Some(p) if (cur % cols) > (p % cols) => 155.0,
                    Some(p) if (cur % cols) < (p % cols) => -155.0,
                    Some(p) if cur > p => 110.0,
                    Some(p) if cur < p => -110.0,
                    _ => if cur % 2 == 0 { 115.0 } else { -115.0 },
                };
                self.tiles[cur].tilt.impulse(sweep_tilt);
                for (ni, dr, dc) in ortho_neighbors(cols, self.tiles.len(), cur) {
                    self.tiles[ni].squash.impulse(0.85);
                    self.tiles[ni].nudge_x.impulse(dc as f32 * 18.0);
                    self.tiles[ni].nudge_y.impulse(dr as f32 * 18.0);
                }
            }
        }
        self.sync_tile_targets();
        true
    }

    pub(super) fn press_tile(&mut self, local: Option<usize>, animate: bool, now: Instant) {
        self.pressed_local = local;
        if !animate {
            self.sync_tile_targets();
            return;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        if let Some(i) = local
            && i < self.tiles.len()
        {
            self.tiles[i].cancel_hop();
            self.tiles[i].squash.impulse(-3.4);
        }
        self.sync_tile_targets();
    }

    pub(super) fn launch_tile(
        &mut self,
        local: Option<usize>,
        center_dip: Option<(f32, f32)>,
        animate: bool,
        now: Instant,
    ) {
        self.pressed_local = None;
        if !animate {
            self.sync_tile_targets();
            return;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        if let Some((cx, cy)) = center_dip {
            self.spawn_ripple(cx, cy, now);
        }
        if let Some(i) = local
            && i < self.tiles.len()
        {
            self.tiles[i].hop(168.0, 1, 0.42);
            self.tiles[i].squash.impulse(4.8);
            self.tiles[i].tilt.impulse(if i % 2 == 0 { 175.0 } else { -175.0 });
        }
        self.sync_tile_targets();
    }

    pub(super) fn trigger_slide(&mut self, from_dip: f32, animate: bool, now: Instant) {
        if !animate {
            self.slide_x.snap(0.0);
            return;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        self.slide_x.pos = from_dip;
        self.slide_x.vel = -from_dip * 2.5;
        self.slide_x.set_target(0.0);
        self.sheen = 0.0;
        self.sheen_active = true;
    }

    pub(super) fn trigger_scroll(&mut self, shifted_rows: isize, wheel_dir: isize, row_h_dip: f32, animate: bool, now: Instant) {
        if !animate {
            self.scroll_y.snap(0.0);
            return;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        if shifted_rows != 0 {
            let max_off = row_h_dip * 1.45;
            self.scroll_y.pos =
                (self.scroll_y.pos + shifted_rows as f32 * row_h_dip * 0.72).clamp(-max_off, max_off);
            self.scroll_y.set_target(0.0);
            let tilt = if shifted_rows > 0 { -55.0 } else { 55.0 };
            for t in &mut self.tiles {
                t.tilt.impulse(tilt);
            }
        } else {
            self.scroll_y.set_target(0.0);
            self.scroll_y.impulse((wheel_dir as f32) * 145.0);
            let tilt = (wheel_dir as f32) * 45.0;
            for t in &mut self.tiles {
                t.tilt.impulse(tilt);
            }
        }
    }

    pub(super) fn set_header_hover(&mut self, btn: HeaderButton, animate: bool, now: Instant) -> bool {
        let back_t = if btn == HeaderButton::Back { 1.0 } else { 0.0 };
        let close_t = if btn == HeaderButton::Close { 1.0 } else { 0.0 };
        let changed = (self.header_back.target - back_t).abs() > 1e-3
            || (self.header_close.target - close_t).abs() > 1e-3;
        if !changed {
            return false;
        }
        if !animate {
            self.header_back.snap(back_t);
            self.header_close.snap(close_t);
            return true;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        self.header_back.set_target(back_t);
        self.header_close.set_target(close_t);
        true
    }

    /// Advances all panel springs. Returns `(needs_repaint, still_busy)`.
    pub(super) fn step(&mut self, now: Instant) -> (bool, bool) {
        if !self.engaged {
            self.last_tick = None;
            return (false, false);
        }
        let dt = self
            .last_tick
            .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0, 0.05);
        self.last_tick = Some(now);

        let mut busy = false;
        for tile in &mut self.tiles {
            busy |= tile.step(dt, &JellyStepParams::DOCK_PANEL).0;
        }
        busy |= self.slide_x.step(dt, 330.0, 18.5, 0.05, 0.35);
        busy |= self.scroll_y.step(dt, 340.0, 19.0, 0.05, 0.35);
        busy |= self.header_back.step(dt, 340.0, 22.0, 0.005, 0.02);
        busy |= self.header_close.step(dt, 340.0, 22.0, 0.005, 0.02);

        if self.sheen_active {
            self.sheen += dt / 0.44;
            if self.sheen >= 1.0 {
                self.sheen = 1.0;
                self.sheen_active = false;
            }
            busy = true;
        }
        busy |= RippleRing::step_all(&mut self.ripples, dt, 0.36);
        if !busy {
            self.last_tick = None;
            if self.hovered_local.is_none()
                && self.pressed_local.is_none()
                && !self.sheen_active
                && self.ripples.iter().all(|r| !r.active)
                && self.tiles.iter().all(|t| t.is_settled(&JellyStepParams::DOCK_PANEL))
            {
                self.engaged = false;
            }
        }
        (true, busy)
    }

    pub(super) fn is_busy(&self) -> bool {
        if !self.engaged {
            return false;
        }
        self.sheen_active
            || self.ripples.iter().any(|r| r.active)
            || !self.slide_x.is_settled(0.05, 0.35)
            || !self.scroll_y.is_settled(0.05, 0.35)
            || !self.header_back.is_settled(0.005, 0.02)
            || !self.header_close.is_settled(0.005, 0.02)
            || self.tiles.iter().any(|t| !t.is_settled(&JellyStepParams::DOCK_PANEL))
    }
}

pub(super) fn clamp_span(start: f32, end: f32, min_v: f32, max_v: f32) -> (f32, f32) {
    let len = (end - start).max(1.0);
    let avail = (max_v - min_v).max(1.0);
    if len >= avail {
        return (min_v, max_v);
    }
    let mut s = start;
    let mut e = end;
    if s < min_v {
        let d = min_v - s;
        s += d;
        e += d;
    }
    if e > max_v {
        let d = e - max_v;
        s -= d;
        e -= d;
    }
    (s, e)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn jelly_pill_rect(
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
    canvas_w: f32,
    canvas_h: f32,
    base_radius: f32,
    edge: DockPosition,
    bar_squash: f32,
    bar_expand_dip: f32,
    dpi_scale: f32,
) -> RoundedRect {
    if bar_squash.abs() < 1e-4 && bar_expand_dip.abs() < 1e-3 {
        return RoundedRect::uniform(
            DrawRect::from_xywh(ox + 0.7, oy + 0.7, w - 1.4, h - 1.4),
            base_radius,
        );
    }
    let s = bar_squash.clamp(-1.0, 1.0);
    let max_cross_in = (5.0 * dpi_scale).min((if vertical(edge) { w } else { h }) * 0.14);
    let max_cross_out = (5.5 * dpi_scale).min(match edge {
        DockPosition::Bottom => oy,
        DockPosition::Top => (canvas_h - (oy + h)).max(0.0),
        DockPosition::Left => (canvas_w - (ox + w)).max(0.0),
        DockPosition::Right => ox,
    });
    let max_main_pinch = (5.0 * dpi_scale).min((if vertical(edge) { h } else { w }) * 0.06);
    let max_main_expand = if vertical(edge) {
        oy.min((canvas_h - (oy + h)).max(0.0))
    } else {
        ox.min((canvas_w - (ox + w)).max(0.0))
    };
    let expand_px = (bar_expand_dip * dpi_scale).clamp(-max_main_pinch, max_main_expand);
    let cross_in = (-s).max(0.0) * max_cross_in;
    let cross_out = s.max(0.0) * max_cross_out;
    let main_delta = expand_px - s.max(0.0) * max_main_pinch * 0.55;
    let (mut left, mut top, mut right, mut bottom) = match edge {
        DockPosition::Bottom => (
            ox + 0.7 - main_delta,
            oy + 0.7 + cross_in - cross_out,
            ox + w - 0.7 + main_delta,
            oy + h - 0.7,
        ),
        DockPosition::Top => (
            ox + 0.7 - main_delta,
            oy + 0.7,
            ox + w - 0.7 + main_delta,
            oy + h - 0.7 - cross_in + cross_out,
        ),
        DockPosition::Left => (
            ox + 0.7,
            oy + 0.7 - main_delta,
            ox + w - 0.7 - cross_in + cross_out,
            oy + h - 0.7 + main_delta,
        ),
        DockPosition::Right => (
            ox + 0.7 + cross_in - cross_out,
            oy + 0.7 - main_delta,
            ox + w - 0.7,
            oy + h - 0.7 + main_delta,
        ),
    };
    left = left.clamp(0.7, canvas_w - 4.7);
    top = top.clamp(0.7, canvas_h - 4.7);
    right = right.clamp(left + 4.0, canvas_w - 0.7);
    bottom = bottom.clamp(top + 4.0, canvas_h - 0.7);
    let radius = (base_radius * (1.0 - (-s).max(0.0) * 0.14 + s.max(0.0) * 0.08)).max(2.0);
    RoundedRect::uniform(
        DrawRect::from_xywh(left, top, right - left, bottom - top),
        radius,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn jelly_icon_rect(
    slot_x: f32,
    slot_y: f32,
    step: f32,
    px: f32,
    canvas_w: f32,
    canvas_h: f32,
    edge: DockPosition,
    dpi_scale: f32,
    slot: &TileJelly,
    scroll_dip: f32,
    bar_squash: f32,
    pressed: bool,
) -> (DrawRect, f32) {
    // Exaggerated macOS-plus magnification: +44% steady hover, overshooting up to ~1.58x!
    let scale_factor = (1.0 + slot.scale.pos * 0.44).clamp(0.72, 1.62);
    let max_base = (px * 1.62).max(step);
    let base_size = (px * scale_factor).min(max_base);
    let sq = slot.squash.pos.clamp(-0.28, 0.28);
    let cross_ratio = (1.0 + sq).clamp(0.72, 1.28);
    let main_ratio = (1.0 / cross_ratio).clamp(0.76, 1.36);
    let size_main = base_size * main_ratio;
    let size_cross = base_size * cross_ratio;

    // Dramatic levitation above the glass pill on hover + elastic hop bounce!
    let lift_px = slot.scale.pos.max(0.0) * 16.0 * dpi_scale;
    let press_dip_px = if pressed { 5.5 * dpi_scale } else { 0.0 };
    let bar_dip_px = (-bar_squash).max(0.0) * 2.2 * dpi_scale;
    let hop_px = slot.hop.max(0.0) * dpi_scale;
    let elevation = lift_px + hop_px - press_dip_px - bar_dip_px;
    let shift_main = (slot.nudge_x.pos + scroll_dip) * dpi_scale;
    let grow_toward_edge = (base_size - px).max(0.0) * 0.22;
    let margin = 2.0f32;

    let rect = match edge {
        DockPosition::Bottom => {
            let cx = slot_x + step * 0.5 + shift_main;
            let bottom_base = slot_y + (step + px) * 0.5 + grow_toward_edge;
            let bottom = bottom_base - elevation;
            let (top, bottom) = clamp_span(bottom - size_cross, bottom, margin, canvas_h - margin);
            DrawRect::from_xywh(cx - size_main * 0.5, top, size_main, bottom - top)
        }
        DockPosition::Top => {
            let cx = slot_x + step * 0.5 + shift_main;
            let top_base = slot_y + (step - px) * 0.5 - grow_toward_edge;
            let top = top_base + elevation;
            let (top, bottom) = clamp_span(top, top + size_cross, margin, canvas_h - margin);
            DrawRect::from_xywh(cx - size_main * 0.5, top, size_main, bottom - top)
        }
        DockPosition::Left => {
            let cy = slot_y + step * 0.5 + shift_main;
            let left_base = slot_x + (step - px) * 0.5 - grow_toward_edge;
            let left = left_base + elevation;
            let (left, right) = clamp_span(left, left + size_cross, margin, canvas_w - margin);
            DrawRect::from_xywh(left, cy - size_main * 0.5, right - left, size_main)
        }
        DockPosition::Right => {
            let cy = slot_y + step * 0.5 + shift_main;
            let right_base = slot_x + (step + px) * 0.5 + grow_toward_edge;
            let right = right_base - elevation;
            let (left, right) = clamp_span(right - size_cross, right, margin, canvas_w - margin);
            DrawRect::from_xywh(left, cy - size_main * 0.5, right - left, size_main)
        }
    };
    (rect, elevation.max(0.0))
}

pub(super) fn bar_icon_bounds(x: f32, y: f32, step: f32, px: f32) -> DrawRect {
    let size = px.min((step - 2.0).max(px));
    let inset = (step - size) / 2.0;
    DrawRect::from_xywh(x + inset, y + inset, size, size)
}
