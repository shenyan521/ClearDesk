//! Display stamps (plan §7.2, §9.1): remember which monitor a fence or an original position
//! belonged to and map it back when the display configuration changes.

use crate::grid::GridPoint;
use crate::geometry::{WorkArea, monitor_model};
use serde::{Deserialize, Serialize};

/// One monitor as it was when the stamp was taken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorStamp {
    /// Stable monitor identity when available, otherwise a GDI device name.
    pub device: String,
    /// Full monitor rectangle in virtual-screen pixels: left, top, right, bottom.
    pub rect: [i32; 4],
    /// Work area rectangle in virtual-screen pixels.
    pub work: [i32; 4],
    /// Effective DPI (96 = 100%).
    pub dpi: u32,
    pub primary: bool,
}

impl MonitorStamp {
    /// Where a point sits inside the work area, 0..1 on each axis.
    pub fn normalize(&self, point: GridPoint) -> [f32; 2] {
        let work_width = (self.work[2] - self.work[0]).max(1) as f32;
        let work_height = (self.work[3] - self.work[1]).max(1) as f32;
        [
            ((point.x - self.work[0]) as f32 / work_width).clamp(0.0, 1.0),
            ((point.y - self.work[1]) as f32 / work_height).clamp(0.0, 1.0),
        ]
    }

    /// The point a normalized position names on this monitor.
    pub fn denormalize(&self, relative: [f32; 2]) -> GridPoint {
        let work_width = (self.work[2] - self.work[0]).max(1);
        let work_height = (self.work[3] - self.work[1]).max(1);
        GridPoint::new(
            self.work[0] + (relative[0].clamp(0.0, 1.0) * work_width as f32) as i32,
            self.work[1] + (relative[1].clamp(0.0, 1.0) * work_height as f32) as i32,
        )
    }

    pub fn contains(&self, point: GridPoint) -> bool {
        point.x >= self.rect[0]
            && point.x < self.rect[2]
            && point.y >= self.rect[1]
            && point.y < self.rect[3]
    }
}

/// The display configuration one ledger was written under.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayStamp {
    pub monitors: Vec<MonitorStamp>,
}

impl DisplayStamp {
    pub fn new(monitors: Vec<MonitorStamp>) -> Self {
        Self { monitors }
    }

    /// Work areas from platform enumeration are ordered primary first.
    pub fn from_work_areas(areas: &[WorkArea]) -> Self {
        Self::new(areas.iter().enumerate().filter(|(_, area)| {
            area.right > area.left && area.bottom > area.top
        }).map(|(index, area)| MonitorStamp {
            device: area.device_path.clone(),
            rect: [area.mon_left, area.mon_top, area.mon_right, area.mon_bottom],
            work: [area.left, area.top, area.right, area.bottom],
            dpi: area.dpi,
            primary: index == 0,
        }).collect())
    }

    /// The monitor whose rectangle contains the point, or the primary one, or the first.
    pub fn monitor_at(&self, point: GridPoint) -> Option<&MonitorStamp> {
        self.monitors
            .iter()
            .find(|monitor| monitor.contains(point))
            .or_else(|| self.monitors.iter().find(|monitor| monitor.primary))
            .or_else(|| self.monitors.first())
    }

    fn model_is_unique(&self, source: &MonitorStamp) -> bool {
        monitor_model(&source.device).is_some_and(|model| self.monitors.iter()
            .filter(|monitor| monitor_model(&monitor.device) == Some(model)).take(2).count() == 1)
    }

    fn match_monitor(&self, source: &MonitorStamp, model_unique: bool) -> Option<&MonitorStamp> {
        self.monitors.iter().find(|monitor| monitor.device == source.device)
            .or_else(|| {
                if !model_unique { return None; }
                let model = monitor_model(&source.device)?;
                let mut matches = self.monitors.iter()
                    .filter(|monitor| monitor_model(&monitor.device) == Some(model));
                let first = matches.next()?;
                matches.next().is_none().then_some(first)
            })
            .or_else(|| self.monitors.iter().find(|monitor| monitor.primary))
            .or_else(|| self.monitors.first())
    }
}

/// A desktop position with its coordinate provenance. Unlike a raw ledger GridPoint, `screen`
/// is in virtual-screen physical pixels; the source monitor belongs to this capture only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPosition {
    pub screen: GridPoint,
    pub monitor: MonitorStamp,
    /// True only when the model was unique in the capture's complete active monitor set.
    #[serde(default)]
    pub model_unique: bool,
}

impl DesktopPosition {
    pub fn capture_client(point: GridPoint, origin: GridPoint, display: &DisplayStamp) -> Option<Self> {
        let screen = GridPoint::new(point.x + origin.x, point.y + origin.y);
        let monitor = display.monitors.iter().find(|monitor| {
            screen.x >= monitor.work[0] && screen.x < monitor.work[2]
                && screen.y >= monitor.work[1] && screen.y < monitor.work[3]
        })?;
        Some(Self { screen, monitor: monitor.clone(), model_unique: display.model_is_unique(monitor) })
    }

    pub fn to_client(&self, display: &DisplayStamp, origin: GridPoint) -> Option<GridPoint> {
        let target = display.match_monitor(&self.monitor, self.model_unique)?;
        let screen = if target.work == self.monitor.work {
            self.screen
        } else {
            target.denormalize(self.monitor.normalize(self.screen))
        };
        Some(GridPoint::new(screen.x - origin.x, screen.y - origin.y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn primary() -> MonitorStamp {
        MonitorStamp {
            device: r"\\.\DISPLAY1".into(),
            rect: [0, 0, 1920, 1080],
            work: [0, 0, 1920, 1040],
            dpi: 96,
            primary: true,
        }
    }

    fn left_of_primary() -> MonitorStamp {
        MonitorStamp {
            device: r"\\.\DISPLAY2".into(),
            rect: [-2560, 0, 0, 1440],
            work: [-2560, 0, 0, 1400],
            dpi: 144,
            primary: false,
        }
    }

    #[test]
    fn normalization_round_trips_on_both_positive_and_negative_monitors() {
        for (monitor, points) in [
            (primary(), vec![GridPoint::new(0, 0), GridPoint::new(500, 300), GridPoint::new(1919, 1039)]),
            (left_of_primary(), vec![GridPoint::new(-1280, 720)]),
        ] {
            for point in points {
                let back = monitor.denormalize(monitor.normalize(point));
                assert!((back.x - point.x).abs() <= 2, "{point:?} -> {back:?}");
                assert!((back.y - point.y).abs() <= 2, "{point:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn captured_screen_position_survives_a_client_origin_change() {
        let display = DisplayStamp::new(vec![primary(), left_of_primary()]);
        let position = DesktopPosition::capture_client(GridPoint::new(3060, 300), GridPoint::new(-2560, 0), &display).unwrap();
        assert_eq!(position.screen, GridPoint::new(500, 300));
        assert_eq!(position.to_client(&DisplayStamp::new(vec![primary()]), GridPoint::default()), Some(GridPoint::new(500, 300)));
    }

    #[test]
    fn captured_position_follows_monitor_identity_and_maps_a_disconnected_monitor() {
        let source = DisplayStamp::new(vec![primary(), left_of_primary()]);
        let position = DesktopPosition::capture_client(GridPoint::new(1280, 700), GridPoint::new(-2560, 0), &source).unwrap();
        let mut moved = left_of_primary();
        moved.rect = [1920, -200, 4480, 1240];
        moved.work = [1920, -200, 4480, 1200];
        let display = DisplayStamp::new(vec![primary(), moved]);
        assert_eq!(position.to_client(&display, GridPoint::new(0, -200)), Some(GridPoint::new(3200, 700)));
        let fallback = position.to_client(&DisplayStamp::new(vec![primary()]), GridPoint::default()).unwrap();
        assert_eq!(fallback, GridPoint::new(960, 520));
        assert!(position.to_client(&DisplayStamp::default(), GridPoint::default()).is_none());
    }

    #[test]
    fn capture_rejects_parking_gaps_and_taskbars() {
        let display = DisplayStamp::new(vec![primary(), left_of_primary()]);
        for point in [GridPoint::new(30000, 0), GridPoint::new(10, 1070), GridPoint::new(-100, 1500)] {
            assert!(DesktopPosition::capture_client(point, GridPoint::default(), &display).is_none());
        }
    }

    fn external_stamp(device: &str, left: i32) -> MonitorStamp {
        MonitorStamp { device: device.into(), rect: [left, 0, left + 1920, 1080],
            work: [left, 0, left + 1920, 1040], dpi: 96, primary: false }
    }

    #[test]
    fn a_unique_monitor_model_survives_a_port_identity_change() {
        let old = external_stamp("DEL1234#old-port", 1920);
        let position = DesktopPosition { screen: GridPoint::new(2400, 300), monitor: old, model_unique: true };
        let after = DisplayStamp::new(vec![primary(), external_stamp("DEL1234#new-port", 1920)]);
        assert_eq!(position.to_client(&after, GridPoint::default()), Some(position.screen));
    }

    #[test]
    fn identical_models_are_not_guessed_and_exact_identity_still_wins() {
        let old = external_stamp("DEL1234#old-port", 1920);
        let position = DesktopPosition { screen: GridPoint::new(2400, 300), monitor: old.clone(), model_unique: true };
        let ambiguous = DisplayStamp::new(vec![primary(), external_stamp("DEL1234#new-port", 1920),
            external_stamp("DEL1234#another-port", 3840)]);
        assert_eq!(position.to_client(&ambiguous, GridPoint::default()), Some(GridPoint::new(480, 300)));
        let exact = DisplayStamp::new(vec![primary(), old, external_stamp("DEL1234#another-port", 3840)]);
        assert_eq!(position.to_client(&exact, GridPoint::default()), Some(position.screen));
    }

    #[test]
    fn a_previously_ambiguous_model_does_not_become_identity_when_one_copy_disappears() {
        let before = DisplayStamp::new(vec![primary(), external_stamp("DEL1234#old-port", 1920),
            external_stamp("DEL1234#other-port", 3840)]);
        let position = DesktopPosition::capture_client(GridPoint::new(2400, 300), GridPoint::default(), &before).unwrap();
        let after = DisplayStamp::new(vec![primary(), external_stamp("DEL1234#other-new-port", 1920)]);
        assert_eq!(position.to_client(&after, GridPoint::default()), Some(GridPoint::new(480, 300)));
    }

    #[test]
    fn old_position_metadata_does_not_claim_historical_model_uniqueness() {
        let position = DesktopPosition { screen: GridPoint::new(2400, 300),
            monitor: external_stamp("DEL1234#old-port", 1920), model_unique: true };
        let mut value = serde_json::to_value(position).unwrap();
        value.as_object_mut().unwrap().remove("model_unique");
        let legacy: DesktopPosition = serde_json::from_value(value).unwrap();
        assert!(!legacy.model_unique);
        let after = DisplayStamp::new(vec![primary(), external_stamp("DEL1234#new-port", 1920)]);
        assert_eq!(legacy.to_client(&after, GridPoint::default()), Some(GridPoint::new(480, 300)));
    }
}
