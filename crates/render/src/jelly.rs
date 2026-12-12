//! Shared Q-elastic tile/slot spring physics and ripple helpers for Fence items and Dock.

use crate::fence_chrome::ItemJellyPose;
use crate::motion::Spring;

#[derive(Clone, Copy, Debug)]
pub struct JellyStepParams {
    pub entrance: (f32, f32, f32, f32),
    pub scale: (f32, f32, f32, f32),
    pub nudge: (f32, f32, f32, f32),
    pub tilt: (f32, f32, f32, f32),
    pub squash: (f32, f32, f32, f32),
    pub gravity: f32,
    pub default_restitution: f32,
    pub impact_threshold: f32,
    pub impact_div: f32,
    pub impact_max_squash: f32,
    pub bounce_min_vel: f32,
}

impl JellyStepParams {
    pub const FENCE: Self = Self {
        entrance: (380.0, 14.5, 0.002, 0.01),
        scale: (410.0, 14.0, 0.001, 0.008),
        nudge: (320.0, 15.0, 0.02, 0.15),
        tilt: (340.0, 12.5, 0.05, 0.35),
        squash: (450.0, 13.5, 0.001, 0.008),
        gravity: 1550.0,
        default_restitution: 0.36,
        impact_threshold: 20.0,
        impact_div: 44.0,
        impact_max_squash: 3.8,
        bounce_min_vel: 28.0,
    };

    pub const DOCK_BAR: Self = Self {
        entrance: (380.0, 14.5, 0.002, 0.01),
        scale: (400.0, 13.5, 0.001, 0.008),
        nudge: (310.0, 14.0, 0.02, 0.15),
        tilt: (340.0, 12.0, 0.05, 0.35),
        squash: (460.0, 12.8, 0.001, 0.008),
        gravity: 1550.0,
        default_restitution: 0.44,
        impact_threshold: 22.0,
        impact_div: 36.0,
        impact_max_squash: 4.8,
        bounce_min_vel: 36.0,
    };

    pub const DOCK_PANEL: Self = Self {
        entrance: (380.0, 14.5, 0.002, 0.01),
        scale: (410.0, 14.0, 0.001, 0.008),
        nudge: (320.0, 15.0, 0.02, 0.15),
        tilt: (340.0, 12.5, 0.05, 0.35),
        squash: (450.0, 13.5, 0.001, 0.008),
        gravity: 1600.0,
        default_restitution: 0.42,
        impact_threshold: 20.0,
        impact_div: 42.0,
        impact_max_squash: 4.0,
        bounce_min_vel: 30.0,
    };
}

#[derive(Clone, Copy, Debug)]
pub struct TileJelly {
    /// Hover / selection pop magnification (0.0 = rest, 1.0 = active, overshoots cleanly).
    pub scale: Spring,
    /// Volume-preserving squash & stretch (- = wide/flat squish, + = tall/narrow stretch).
    pub squash: Spring,
    /// Playful jelly tilt sway in degrees.
    pub tilt: Spring,
    /// Horizontal / lateral neighbour push offset in DIPs.
    pub nudge_x: Spring,
    /// Vertical neighbour push offset in DIPs.
    pub nudge_y: Spring,
    /// Physical elastic hop height in DIPs (>= 0.0).
    pub hop: f32,
    /// Upward hop velocity in DIPs/s.
    pub hop_vel: f32,
    /// Remaining elastic rebounds.
    pub hop_bounces: u8,
    /// Bounce restitution coefficient.
    pub hop_restitution: f32,
    /// Staggered wave-pop entrance spring (0.0 -> 1.0 with overshoot; starts settled at 1.0).
    pub entrance: Spring,
    /// Remaining stagger delay before `entrance` launches, in seconds.
    pub entrance_delay: f32,
    /// Entrance tilt direction (+1.0 or -1.0).
    pub entrance_tilt_sign: f32,
}

impl Default for TileJelly {
    fn default() -> Self {
        Self {
            scale: Spring::new(0.0),
            squash: Spring::new(0.0),
            tilt: Spring::new(0.0),
            nudge_x: Spring::new(0.0),
            nudge_y: Spring::new(0.0),
            hop: 0.0,
            hop_vel: 0.0,
            hop_bounces: 0,
            hop_restitution: 0.0,
            entrance: Spring::new(1.0),
            entrance_delay: 0.0,
            entrance_tilt_sign: 1.0,
        }
    }
}

impl TileJelly {
    pub fn arm_entrance(&mut self, start_val: f32, init_vel: f32, delay_s: f32, tilt_sign: f32) {
        self.entrance.pos = start_val;
        self.entrance.vel = init_vel;
        self.entrance.target = 1.0;
        self.entrance_delay = delay_s;
        self.entrance_tilt_sign = tilt_sign;
    }

    pub fn hop(&mut self, min_vel: f32, bounces: u8, restitution: f32) {
        self.hop_vel = self.hop_vel.max(min_vel);
        self.hop_bounces = self.hop_bounces.max(bounces);
        self.hop_restitution = restitution;
    }

    pub fn cancel_hop(&mut self) {
        self.hop = 0.0;
        self.hop_vel = 0.0;
        self.hop_bounces = 0;
    }

    pub fn step(&mut self, dt: f32, p: &JellyStepParams) -> (bool, f32) {
        let mut moving = false;
        if self.entrance_delay > 0.0 {
            self.entrance_delay = (self.entrance_delay - dt).max(0.0);
            moving = true;
        } else {
            moving |= self.entrance.step(dt, p.entrance.0, p.entrance.1, p.entrance.2, p.entrance.3);
        }
        moving |= self.scale.step(dt, p.scale.0, p.scale.1, p.scale.2, p.scale.3);
        moving |= self.tilt.step(dt, p.tilt.0, p.tilt.1, p.tilt.2, p.tilt.3);
        moving |= self.nudge_x.step(dt, p.nudge.0, p.nudge.1, p.nudge.2, p.nudge.3);
        moving |= self.nudge_y.step(dt, p.nudge.0, p.nudge.1, p.nudge.2, p.nudge.3);

        let mut impact_total = 0.0f32;
        if self.hop > 0.0 || self.hop_vel > 0.0 {
            let mut rem = dt.clamp(0.0, 0.05);
            let restitution = if self.hop_restitution > 0.0 {
                self.hop_restitution
            } else {
                p.default_restitution
            };
            while rem > 0.0 {
                let h = rem.min(0.004);
                self.hop_vel -= p.gravity * h;
                self.hop += self.hop_vel * h;
                if self.hop <= 0.0 {
                    self.hop = 0.0;
                    let impact = (-self.hop_vel).max(0.0);
                    if impact > p.impact_threshold {
                        self.squash.impulse(-(impact / p.impact_div).min(p.impact_max_squash));
                        impact_total += impact;
                    }
                    if self.hop_bounces > 0 && impact * restitution > p.bounce_min_vel {
                        self.hop_bounces -= 1;
                        self.hop_vel = impact * restitution;
                    } else {
                        self.hop_vel = 0.0;
                        self.hop_bounces = 0;
                        break;
                    }
                }
                rem -= h;
            }
            if self.hop > 0.0 || self.hop_vel > 0.0 {
                moving = true;
            }
        }
        // Step squash after hop so landing impact squishes on the same frame.
        moving |= self.squash.step(dt, p.squash.0, p.squash.1, p.squash.2, p.squash.3);
        (moving, impact_total)
    }

    pub fn is_settled(&self, p: &JellyStepParams) -> bool {
        self.entrance_delay <= 0.0
            && self.entrance.is_settled(p.entrance.2, p.entrance.3)
            && self.scale.is_settled(p.scale.2, p.scale.3)
            && self.squash.is_settled(p.squash.2, p.squash.3)
            && self.tilt.is_settled(p.tilt.2, p.tilt.3)
            && self.nudge_x.is_settled(p.nudge.2, p.nudge.3)
            && self.nudge_y.is_settled(p.nudge.2, p.nudge.3)
            && self.hop == 0.0
            && self.hop_vel == 0.0
    }

    pub fn is_at_rest(&self, p: &JellyStepParams) -> bool {
        self.is_settled(p)
            && self.scale.target == 0.0
            && self.squash.target == 0.0
            && self.tilt.target == 0.0
            && self.nudge_x.target == 0.0
            && self.nudge_y.target == 0.0
            && (self.entrance.target - 1.0).abs() < 1e-4
    }

    pub fn fence_pose(&self, icon_size: f32, pressed: bool) -> ItemJellyPose {
        let ent = self.entrance.pos.clamp(0.0, 1.24);
        let ent_scale = (0.64 + 0.36 * ent).clamp(0.60, 1.12);
        let size_gain = (48.0 / icon_size.max(16.0)).clamp(0.65, 1.05);
        let pop_scale = (1.0 + self.scale.pos * 0.28 * size_gain).clamp(0.76, 1.40);
        let hover_lift = self.scale.pos.max(0.0) * 5.2 * (icon_size / 38.0).clamp(0.85, 1.25);
        let hop_lift = self.hop.max(0.0) * (icon_size / 38.0).clamp(0.82, 1.15);
        let press_dip = if pressed { 2.8 } else { 0.0 };
        let ent_dy = (1.0 - ent) * 11.0;
        let ent_tilt = (1.0 - ent.clamp(0.0, 1.0)) * 7.0 * self.entrance_tilt_sign;
        ItemJellyPose {
            scale: ent_scale * pop_scale,
            squash: self.squash.pos.clamp(-0.26, 0.26),
            lift_dip: hover_lift + hop_lift - press_dip,
            tilt_deg: (self.tilt.pos + ent_tilt).clamp(-12.0, 12.0),
            nudge_x: self.nudge_x.pos,
            nudge_y: self.nudge_y.pos + ent_dy,
            opacity: (0.55 + 0.45 * ent.clamp(0.0, 1.0)).clamp(0.55, 1.0),
            z_order: self.scale.pos.max(0.0) + self.hop.max(0.0) * 0.08,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RippleRing {
    pub active: bool,
    pub cx: f32,
    pub cy: f32,
    pub progress: f32,
}

impl RippleRing {
    pub fn spawn(buf: &mut [Self], next: &mut usize, cx: f32, cy: f32) {
        let idx = *next % buf.len();
        *next = next.wrapping_add(1);
        buf[idx] = Self {
            active: true,
            cx,
            cy,
            progress: 0.0,
        };
    }

    pub fn step_all(buf: &mut [Self], dt: f32, duration_s: f32) -> bool {
        let mut moved = false;
        for rip in buf {
            if rip.active {
                rip.progress += dt / duration_s;
                if rip.progress >= 1.0 {
                    *rip = Self::default();
                }
                moved = true;
            }
        }
        moved
    }
}

/// Yields `(neighbor_index, dr, dc)` for the orthogonal neighbours of `index` in a grid of `cols` columns.
pub fn ortho_neighbors(cols: usize, len: usize, index: usize) -> impl Iterator<Item = (usize, isize, isize)> {
    let cols = cols.max(1);
    let cr = index / cols;
    let cc = index % cols;
    [(-1isize, 0isize), (1, 0), (0, -1), (0, 1)]
        .into_iter()
        .filter_map(move |(dr, dc)| {
            let nr = cr as isize + dr;
            let nc = cc as isize + dc;
            if nr >= 0 && nc >= 0 && (nc as usize) < cols {
                let ni = nr as usize * cols + nc as usize;
                (ni < len && ni != index).then_some((ni, dr, dc))
            } else {
                None
            }
        })
}
