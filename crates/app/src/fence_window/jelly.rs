//! Frameless Q-elastic spring physics for desktop Fence icons: hover pop, buoyant hop,
//! squash & stretch, sweep-direction tilt, sympathetic neighbour nudge, click/launch
//! translucent glass ripples, staggered wave-pop entrance cascade, diagonal glass sheen,
//! and scroll boundary rubber-band flex.
//!
//! Entries live in a sparse `HashMap<ItemId, FenceTileJelly>` and are pruned the moment
//! their springs settle back to rest, keeping idle CPU strictly at 0%.

use super::ItemView;
use pecofence_core::ItemId;
use pecofence_render::fence_chrome::{ContentRipple, ItemJellyPose};
use pecofence_render::jelly::{JellyStepParams, RippleRing, TileJelly, ortho_neighbors};
use pecofence_render::motion::Spring;
use std::collections::HashMap;
use std::time::Instant;

const MAX_CASCADE_ITEMS: usize = 48;

#[derive(Default)]
pub(super) struct FenceJelly {
    engaged: bool,
    tiles: HashMap<ItemId, TileJelly>,
    hovered: Option<ItemId>,
    pressed: Option<ItemId>,
    /// Neighbour ids currently pushed aside around `hovered`, so they clear cleanly on leave.
    nudged: Vec<ItemId>,
    /// Vertical rubber-band bounce in DIPs when hitting top / bottom scroll boundary.
    scroll_bounce: Spring,
    /// Pure-white diagonal Liquid-Glass sheen progress (0.0..=1.0).
    sheen: f32,
    sheen_active: bool,
    /// Expanding neutral glass ripple rings on click / launch.
    ripples: [RippleRing; 4],
    ripple_next: usize,
    /// Cascade armed to run on the next content draw.
    armed_cascade: Option<PendingCascade>,
    /// Cascade deferred until `replace_items` delivers the new tab / portal folder items.
    next_items_cascade: Option<PendingCascade>,
    last_tick: Option<Instant>,
}

#[derive(Clone, Copy, Debug)]
struct PendingCascade {
    light: bool,
    sheen: bool,
}

impl FenceJelly {
    pub(super) fn reset(&mut self) {
        self.engaged = false;
        self.tiles.clear();
        self.hovered = None;
        self.pressed = None;
        self.nudged.clear();
        self.scroll_bounce.snap(0.0);
        self.sheen = 0.0;
        self.sheen_active = false;
        self.ripples = [RippleRing::default(); 4];
        self.armed_cascade = None;
        self.next_items_cascade = None;
        self.last_tick = None;
    }

    pub(super) fn arm_cascade(&mut self, light: bool, sheen: bool) {
        self.armed_cascade = Some(PendingCascade { light, sheen });
    }

    pub(super) fn arm_cascade_for_next_items(&mut self, light: bool, sheen: bool) {
        self.next_items_cascade = Some(PendingCascade { light, sheen });
    }

    pub(super) fn promote_next_items_cascade(&mut self) {
        if let Some(c) = self.next_items_cascade.take() {
            self.armed_cascade = Some(c);
        }
    }

    pub(super) fn has_armed_cascade(&self) -> bool {
        self.armed_cascade.is_some()
    }

    /// Consumes an armed cascade and launches staggered wave-pop springs on `visible_cells`
    /// (`(item_id, row, col)` for items in the current viewport).
    pub(super) fn consume_cascade(
        &mut self,
        visible_cells: &[(ItemId, usize, usize)],
        animate: bool,
        now: Instant,
    ) -> bool {
        let Some(cfg) = self.armed_cascade.take() else {
            return false;
        };
        if !animate || visible_cells.is_empty() {
            self.sheen = 0.0;
            self.sheen_active = false;
            return false;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        let step_s = if cfg.light { 0.012 } else { 0.018 };
        let max_delay = if cfg.light { 0.095 } else { 0.175 };
        let start_val = if cfg.light { 0.48 } else { 0.06 };
        let init_vel = if cfg.light { 2.4 } else { 1.7 };
        let min_r = visible_cells.iter().map(|&(_, r, _)| r).min().unwrap_or(0);
        for &(id, r, c) in visible_cells.iter().take(MAX_CASCADE_ITEMS) {
            let dr = r.saturating_sub(min_r) as f32;
            let dist = dr + (c as f32) * 0.42;
            let tile = self.tiles.entry(id).or_default();
            tile.arm_entrance(
                start_val,
                init_vel,
                (dist * step_s).min(max_delay),
                if (r + c).is_multiple_of(2) { 1.0 } else { -1.0 },
            );
        }
        if cfg.sheen {
            self.sheen = 0.0;
            self.sheen_active = true;
        }
        true
    }

    pub(super) fn spawn_ripple(&mut self, cx: f32, cy: f32, now: Instant) {
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        RippleRing::spawn(&mut self.ripples, &mut self.ripple_next, cx, cy);
    }

    fn clear_nudged(&mut self) {
        for id in self.nudged.drain(..) {
            if let Some(t) = self.tiles.get_mut(&id) {
                t.nudge_x.set_target(0.0);
                t.nudge_y.set_target(0.0);
            }
        }
    }

    /// Updates hover physics when the hovered item changes.
    pub(super) fn on_hover(
        &mut self,
        items: &[ItemView],
        cols: usize,
        prev_idx: Option<usize>,
        next_idx: Option<usize>,
        animate: bool,
        now: Instant,
    ) -> bool {
        let next_id = next_idx.and_then(|i| items.get(i)).map(|it| it.id);
        let prev_id = self.hovered;
        if prev_id == next_id {
            return false;
        }
        self.hovered = next_id;
        if !animate {
            self.reset();
            return false;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);

        if let Some(old) = prev_id
            && let Some(t) = self.tiles.get_mut(&old)
        {
            t.scale.set_target(0.0);
            t.squash.set_target(0.0);
            t.squash.impulse(-1.3);
        }
        self.clear_nudged();

        if let Some(cur_i) = next_idx
            && let Some(cur_id) = next_id
        {
            let cols = cols.max(1);
            let is_pressed = self.pressed == Some(cur_id);
            let tile = self.tiles.entry(cur_id).or_default();
            tile.nudge_x.set_target(0.0);
            tile.nudge_y.set_target(0.0);
            if is_pressed {
                tile.scale.set_target(0.45);
                tile.squash.set_target(-0.25);
            } else {
                tile.scale.set_target(1.0);
                tile.squash.set_target(0.0);
                tile.hop(108.0, 1, 0.36);
                tile.squash.impulse(3.0);
                let sweep_tilt = match prev_idx {
                    Some(p) if (cur_i % cols) > (p % cols) => 145.0,
                    Some(p) if (cur_i % cols) < (p % cols) => -145.0,
                    Some(p) if cur_i > p => 105.0,
                    Some(p) if cur_i < p => -105.0,
                    _ => {
                        if cur_i.is_multiple_of(2) {
                            110.0
                        } else {
                            -110.0
                        }
                    }
                };
                tile.tilt.impulse(sweep_tilt);
            }
            // Sympathetic micro-nudge on immediate orthogonal grid neighbours.
            if cols > 1 || items.len() > 1 {
                for (ni, dr, dc) in ortho_neighbors(cols, items.len(), cur_i) {
                    let nb_id = items[ni].id;
                    if nb_id != cur_id {
                        let nt = self.tiles.entry(nb_id).or_default();
                        nt.nudge_x.set_target(dc as f32 * 2.6);
                        nt.nudge_y.set_target(dr as f32 * 2.6);
                        nt.nudge_x.impulse(dc as f32 * 16.0);
                        nt.nudge_y.impulse(dr as f32 * 16.0);
                        nt.squash.impulse(0.75);
                        self.nudged.push(nb_id);
                    }
                }
            }
        }
        true
    }

    /// Playful pop & directional tilt when moving the keyboard cursor across items.
    pub(super) fn on_keyboard_focus(
        &mut self,
        items: &[ItemView],
        cols: usize,
        prev_idx: Option<usize>,
        next_idx: usize,
        animate: bool,
        now: Instant,
    ) {
        if !animate {
            return;
        }
        let Some(item) = items.get(next_idx) else {
            return;
        };
        let cols = cols.max(1);
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        let tile = self.tiles.entry(item.id).or_default();
        tile.hop(96.0, 1, 0.34);
        tile.squash.impulse(2.6);
        tile.scale.impulse(2.6);
        let tilt = match prev_idx {
            Some(p) if (next_idx % cols) > (p % cols) => 130.0,
            Some(p) if (next_idx % cols) < (p % cols) => -130.0,
            Some(p) if next_idx > p => 95.0,
            Some(p) if next_idx < p => -95.0,
            _ => {
                if next_idx.is_multiple_of(2) {
                    100.0
                } else {
                    -100.0
                }
            }
        };
        tile.tilt.impulse(tilt);
    }

    /// Tactile elastic press squish when holding the mouse button on an item.
    pub(super) fn on_press(&mut self, item: Option<ItemId>, animate: bool, now: Instant) {
        let prev = self.pressed;
        self.pressed = item;
        if !animate {
            return;
        }
        if let Some(old) = prev
            && prev != item
            && let Some(t) = self.tiles.get_mut(&old)
        {
            t.scale.set_target(if self.hovered == Some(old) { 1.0 } else { 0.0 });
            t.squash.set_target(0.0);
        }
        if let Some(id) = item {
            self.engaged = true;
            self.last_tick.get_or_insert(now);
            let tile = self.tiles.entry(id).or_default();
            tile.cancel_hop();
            tile.scale.set_target(0.45);
            tile.squash.set_target(-0.25);
            tile.squash.impulse(-3.2);
        }
    }

    /// Release bounce or celebratory launch super-hop + expanding translucent glass ripple ring.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_release_or_launch(
        &mut self,
        item: Option<ItemId>,
        center_dip: Option<(f32, f32)>,
        launch: bool,
        items: &[ItemView],
        idx: Option<usize>,
        cols: usize,
        animate: bool,
        now: Instant,
    ) {
        let prev_pressed = self.pressed.take();
        if !animate {
            return;
        }
        if let Some(old) = prev_pressed
            && Some(old) != item
            && let Some(t) = self.tiles.get_mut(&old)
        {
            t.scale.set_target(if self.hovered == Some(old) { 1.0 } else { 0.0 });
            t.squash.set_target(0.0);
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        if let Some((cx, cy)) = center_dip {
            self.spawn_ripple(cx, cy, now);
        }
        if let Some(id) = item {
            let tile = self.tiles.entry(id).or_default();
            tile.scale.set_target(if self.hovered == Some(id) { 1.0 } else { 0.0 });
            tile.squash.set_target(0.0);
            if launch {
                tile.hop(172.0, 1, 0.44);
                tile.squash.impulse(4.8);
                let sign = if idx.unwrap_or(0).is_multiple_of(2) {
                    1.0
                } else {
                    -1.0
                };
                tile.tilt.impulse(175.0 * sign);
                if let Some(cur_i) = idx {
                    for (ni, dr, dc) in ortho_neighbors(cols, items.len(), cur_i) {
                        let nb_id = items[ni].id;
                        if nb_id != id {
                            let nt = self.tiles.entry(nb_id).or_default();
                            nt.squash.impulse(1.4);
                            nt.nudge_x.impulse(dc as f32 * 24.0);
                            nt.nudge_y.impulse(dr as f32 * 24.0);
                        }
                    }
                }
            } else {
                tile.hop(76.0, 0, 0.36);
                tile.squash.impulse(2.4);
            }
        }
    }

    /// Rubber-band bounce when wheel input hits the top (+1) or bottom (-1) scroll limit.
    pub(super) fn trigger_scroll_bounce(
        &mut self,
        visible_ids: &[ItemId],
        dir: f32,
        animate: bool,
        now: Instant,
    ) {
        if !animate || dir == 0.0 {
            return;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        self.scroll_bounce.set_target(0.0);
        self.scroll_bounce.impulse(dir * 135.0);
        let tilt = dir * 38.0;
        for &id in visible_ids.iter().take(MAX_CASCADE_ITEMS) {
            self.tiles.entry(id).or_default().tilt.impulse(tilt);
        }
    }

    /// Subtle playful inertia sway when wheel-scrolling rows inside a fence.
    pub(super) fn trigger_scroll_inertia(
        &mut self,
        visible_ids: &[ItemId],
        dir: f32,
        animate: bool,
        now: Instant,
    ) {
        if !animate || dir == 0.0 {
            return;
        }
        self.engaged = true;
        self.last_tick.get_or_insert(now);
        let tilt = dir * 24.0;
        for &id in visible_ids.iter().take(MAX_CASCADE_ITEMS) {
            self.tiles.entry(id).or_default().tilt.impulse(tilt);
        }
    }

    pub(super) fn prune_missing(&mut self, keep: impl Fn(&ItemId) -> bool) {
        self.tiles.retain(|id, _| keep(id));
        self.nudged.retain(|id| keep(id));
        if self.hovered.is_some_and(|id| !keep(&id)) {
            self.hovered = None;
        }
        if self.pressed.is_some_and(|id| !keep(&id)) {
            self.pressed = None;
        }
    }

    pub(super) fn rekey(&mut self, old: ItemId, new: ItemId) {
        if let Some(t) = self.tiles.remove(&old) {
            self.tiles.insert(new, t);
        }
        if self.hovered == Some(old) {
            self.hovered = Some(new);
        }
        if self.pressed == Some(old) {
            self.pressed = Some(new);
        }
        for id in &mut self.nudged {
            if *id == old {
                *id = new;
            }
        }
    }

    /// Advances all active springs by `now - last_tick`. Returns `true` if any visible state
    /// changed this frame (so the caller should redraw content).
    pub(super) fn step(&mut self, now: Instant) -> bool {
        if !self.engaged {
            self.last_tick = None;
            return false;
        }
        let dt = self
            .last_tick
            .map_or(0.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0, 0.05);
        self.last_tick = Some(now);

        let mut moved = false;
        for tile in self.tiles.values_mut() {
            moved |= tile.step(dt, &JellyStepParams::FENCE).0;
        }
        moved |= self.scroll_bounce.step(dt, 340.0, 18.5, 0.05, 0.35);
        if self.sheen_active {
            self.sheen += dt / 0.42;
            if self.sheen >= 1.0 {
                self.sheen = 1.0;
                self.sheen_active = false;
            }
            moved = true;
        }
        moved |= RippleRing::step_all(&mut self.ripples, dt, 0.36);

        // Drop completely resting entries so sparse memory & idle CPU stay at zero.
        let hovered = self.hovered;
        let pressed = self.pressed;
        self.tiles
            .retain(|id, t| Some(*id) == hovered || Some(*id) == pressed || !t.is_at_rest(&JellyStepParams::FENCE));

        if !moved {
            self.last_tick = None;
            if self.tiles.is_empty()
                && self.hovered.is_none()
                && self.pressed.is_none()
                && !self.sheen_active
                && self.ripples.iter().all(|r| !r.active)
                && self.scroll_bounce.is_settled(0.05, 0.35)
            {
                self.engaged = false;
            }
        }
        moved
    }

    pub(super) fn is_busy(&self) -> bool {
        if self.armed_cascade.is_some() {
            return true;
        }
        if !self.engaged {
            return false;
        }
        self.sheen_active
            || self.ripples.iter().any(|r| r.active)
            || !self.scroll_bounce.is_settled(0.05, 0.35)
            || self.tiles.values().any(|t| !t.is_settled(&JellyStepParams::FENCE))
    }

    pub(super) fn pose_for(&self, id: ItemId, icon_size: f32, pressed: bool) -> ItemJellyPose {
        if !self.engaged {
            return ItemJellyPose::default();
        }
        self.tiles
            .get(&id)
            .map_or_else(ItemJellyPose::default, |t| t.fence_pose(icon_size, pressed))
    }

    pub(super) fn scroll_bounce_dip(&self) -> f32 {
        if self.engaged {
            self.scroll_bounce.pos.clamp(-14.0, 14.0)
        } else {
            0.0
        }
    }

    pub(super) fn sheen_progress(&self) -> Option<f32> {
        (self.engaged && self.sheen_active).then_some(self.sheen.clamp(0.0, 1.0))
    }

    /// Active expanding ripples translated into scrolled content DIPs (`scroll_y` subtracted,
    /// `header_h` added for row layouts).
    pub(super) fn active_ripples(&self, scroll_y: f32, header_h: f32) -> Vec<ContentRipple> {
        if !self.engaged {
            return Vec::new();
        }
        self.ripples
            .iter()
            .filter(|r| r.active)
            .map(|r| ContentRipple {
                cx: r.cx,
                cy: r.cy - scroll_y + header_h,
                progress: r.progress.clamp(0.0, 1.0),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pecofence_core::IconKey;
    use std::path::PathBuf;
    use std::time::Duration;

    fn sample_items(n: usize) -> Vec<ItemView> {
        (0..n)
            .map(|i| {
                ItemView::new(
                    ItemId::new_v4(),
                    PathBuf::from(format!("C:\\Desktop\\App{i}.lnk")),
                    format!("App {i}"),
                    false,
                    IconKey::ByExt(".lnk".into()),
                    false,
                    0,
                    0,
                )
            })
            .collect()
    }

    #[test]
    fn fence_jelly_hovers_hops_nudges_ripples_cascades_and_settles_to_zero_idle() {
        let items = sample_items(12);
        let mut jelly = FenceJelly::default();
        let mut now = Instant::now();
        let dt = Duration::from_micros(8_333);

        // 1. Armed staggered wave-pop cascade + diagonal sheen on fence expand / open.
        jelly.arm_cascade(false, true);
        let visible: Vec<(ItemId, usize, usize)> = items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id, i / 4, i % 4))
            .collect();
        assert!(jelly.consume_cascade(&visible, true, now));
        assert!(jelly.sheen_progress().is_some());

        let mut max_first_scale = 0.0f32;
        for _ in 0..140 {
            now += dt;
            jelly.step(now);
            let p = jelly.pose_for(items[0].id, 32.0, false);
            max_first_scale = max_first_scale.max(p.scale);
        }
        assert!(
            max_first_scale > 1.02,
            "wave-pop entrance should spring-overshoot, got {max_first_scale}"
        );
        assert!(jelly.sheen_progress().is_none(), "sheen must finish cleanly");
        assert!(!jelly.is_busy());
        assert!(!jelly.engaged, "settled cascade must return to 0% idle");
        assert!(jelly.tiles.is_empty(), "settled entries must be pruned");

        // 2. Hovering tile 5 (row 1, col 1 in 4-col grid): frameless pop, hop, tilt, neighbor nudge!
        assert!(jelly.on_hover(&items, 4, None, Some(5), true, now));
        let mut max_scale = 0.0f32;
        let mut max_lift = 0.0f32;
        let mut max_tilt = 0.0f32;
        let mut max_neighbor_nudge = 0.0f32;
        for _ in 0..95 {
            now += dt;
            jelly.step(now);
            let p = jelly.pose_for(items[5].id, 32.0, false);
            max_scale = max_scale.max(p.scale);
            max_lift = max_lift.max(p.lift_dip);
            max_tilt = max_tilt.max(p.tilt_deg.abs());
            let nb = jelly.pose_for(items[6].id, 32.0, false);
            max_neighbor_nudge = max_neighbor_nudge.max(nb.nudge_x.abs());
        }
        assert!(max_scale > 1.25, "hovered icon should pop + overshoot, got {max_scale}");
        assert!(max_lift > 5.0, "hovered icon should levitate + hop, got {max_lift}");
        assert!(max_tilt > 2.0, "hover should give playful tilt sway, got {max_tilt}");
        assert!(
            max_neighbor_nudge > 1.8,
            "adjacent neighbor should nudge sympathetically, got {max_neighbor_nudge}"
        );
        // Holding mouse still on tile 5 must settle to 0% CPU while keeping icon popped!
        for _ in 0..160 {
            now += dt;
            jelly.step(now);
        }
        assert!(!jelly.is_busy(), "stationary hover must settle to 0% idle CPU");
        assert!(
            jelly.pose_for(items[5].id, 32.0, false).scale > 1.20,
            "stationary hovered icon must stay popped"
        );

        // 3. Press squishes; double-click launch emits ripple + celebratory super-hop.
        jelly.on_press(Some(items[5].id), true, now);
        for _ in 0..20 {
            now += dt;
            jelly.step(now);
        }
        assert!(
            jelly.pose_for(items[5].id, 32.0, false).squash < -0.15,
            "pressed icon should squish"
        );

        jelly.on_release_or_launch(
            Some(items[5].id),
            Some((120.0, 96.0)),
            true,
            &items,
            Some(5),
            4,
            true,
            now,
        );
        assert_eq!(jelly.active_ripples(0.0, 0.0).len(), 1);
        let mut launch_lift = 0.0f32;
        for _ in 0..60 {
            now += dt;
            jelly.step(now);
            launch_lift = launch_lift.max(jelly.pose_for(items[5].id, 32.0, false).lift_dip);
        }
        assert!(
            launch_lift > 8.0,
            "launch must trigger celebratory hop, got {launch_lift}"
        );

        // 4. Scroll boundary rubber-band + hover leave settle cleanly to 0% idle CPU & 0 entries.
        let ids: Vec<ItemId> = items.iter().map(|it| it.id).collect();
        jelly.trigger_scroll_bounce(&ids, 1.0, true, now);
        jelly.on_hover(&items, 4, Some(5), None, true, now);

        let mut max_bounce = 0.0f32;
        let mut settled = false;
        for _ in 0..260 {
            now += dt;
            jelly.step(now);
            max_bounce = max_bounce.max(jelly.scroll_bounce_dip().abs());
            if !jelly.is_busy() && !jelly.engaged {
                settled = true;
                break;
            }
        }
        assert!(max_bounce > 2.0, "scroll bounce should flex visibly, got {max_bounce}");
        assert!(settled, "all fence jelly springs must settle to 0% idle CPU");
        assert!(jelly.tiles.is_empty(), "idle fence must prune all sparse entries");
    }

    #[test]
    fn fence_jelly_stays_idle_when_animations_disabled() {
        let items = sample_items(6);
        let mut jelly = FenceJelly::default();
        let now = Instant::now();
        jelly.arm_cascade(false, true);
        let visible: Vec<(ItemId, usize, usize)> = items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id, i / 3, i % 3))
            .collect();
        assert!(!jelly.consume_cascade(&visible, false, now));
        assert!(!jelly.on_hover(&items, 3, None, Some(1), false, now));
        jelly.on_press(Some(items[1].id), false, now);
        jelly.on_release_or_launch(Some(items[1].id), Some((40.0, 40.0)), true, &items, Some(1), 3, false, now);
        assert!(!jelly.is_busy());
        assert!(!jelly.engaged);
        assert!(jelly.pose_for(items[1].id, 32.0, false).is_identity());
    }
}
