//! Desktop grid math (plan §5.3, §7.2): cells, slots, collision, parking columns.
//!
//! A fence fills its cells in the order [`Grid::flow`] names: row by row from the left
//! (ClearDesk's default), or column by column from the top (the order Explorer itself fills the
//! desktop in). The coordinate space is the desktop list view's client area, which on a normal
//! setup starts at the virtual screen's top-left corner; callers convert through
//! platform::desktop_view (screen = client + origin).

use crate::model::ItemFlow;
use serde::{Deserialize, Serialize};

/// Left edge of the first parking column, in list-view client pixels: past every monitor, and far
/// enough that Explorer's layout pass leaves parked members alone instead of pulling them into the
/// icon grid that stays on screen.
pub const PARKING_X: i32 = 20_000;

/// A point in desktop list-view client coordinates (physical pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GridPoint {
    pub x: i32,
    pub y: i32,
}

impl GridPoint {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// A rectangle in desktop list-view client coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl GridRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn contains(self, point: GridPoint) -> bool {
        point.x >= self.left && point.x < self.right && point.y >= self.top && point.y < self.bottom
    }

    /// True when the two rectangles share any surface. Touching edges do not count.
    pub fn overlaps(self, other: GridRect) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

/// The desktop icon grid: the cell size Explorer uses and where the first cell starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grid {
    /// Cell size in physical pixels (the view's spacing).
    pub cell: [i32; 2],
    /// Explorer positions the image inside its cell, rather than at the cell's left edge.
    #[serde(default)]
    pub item_offset: GridPoint,
    /// Slot order inside a fence. Constructors keep Explorer's column order; the app overrides
    /// it with the `itemFlow` setting.
    #[serde(default)]
    pub flow: ItemFlow,
}

impl Default for Grid {
    fn default() -> Self {
        Self {
            cell: [104, 109],
            item_offset: GridPoint::default(),
            flow: ItemFlow::Column,
        }
    }
}

impl Grid {
    /// Explorer positions need not share our grid origin (snap-to-grid is disabled).
    /// Comparing exact points would stack a new cell on an icon offset by a few pixels.
    pub fn occupied(&self, point: GridPoint, taken: &[GridPoint]) -> bool {
        taken.iter().any(|p| {
            (i64::from(p.x) - i64::from(point.x)).abs() < i64::from(self.cell[0])
                && (i64::from(p.y) - i64::from(point.y)).abs() < i64::from(self.cell[1])
        })
    }
    /// A grid with the given cell size. Sizes below 1 are raised to 1 so nothing divides by zero.
    pub fn new(cell_width: i32, cell_height: i32) -> Self {
        Self {
            cell: [cell_width.max(1), cell_height.max(1)],
            item_offset: GridPoint::default(),
            flow: ItemFlow::Column,
        }
    }

    /// The same cells filled in another order (the `itemFlow` setting).
    pub fn with_flow(mut self, flow: ItemFlow) -> Self {
        self.flow = flow;
        self
    }

    pub fn with_item_offset(mut self, offset: GridPoint) -> Self {
        self.item_offset = offset;
        self
    }

    /// How many whole cells fit in a rectangle.
    pub fn fit(&self, rect: GridRect) -> (u32, u32) {
        (
            (rect.width() / self.cell[0]) as u32,
            (rect.height() / self.cell[1]) as u32,
        )
    }

    /// Point of a slot inside a rectangle: slots run row by row from the left ([`ItemFlow::Row`])
    /// or column by column from the top ([`ItemFlow::Column`], Explorer's desktop order). None
    /// when the slot is outside the rectangle.
    pub fn slot_point(&self, rect: GridRect, slot: u32) -> Option<GridPoint> {
        let (columns, rows) = self.fit(rect);
        if columns == 0 || rows == 0 {
            return None;
        }
        if slot >= columns * rows {
            return None;
        }
        let (column, row) = match self.flow {
            ItemFlow::Row => (slot % columns, slot / columns),
            ItemFlow::Column => (slot / rows, slot % rows),
        };
        Some(GridPoint::new(
            rect.left + self.item_offset.x + column as i32 * self.cell[0],
            rect.top + self.item_offset.y + row as i32 * self.cell[1],
        ))
    }

    /// How many slots a rectangle holds.
    pub fn capacity(&self, rect: GridRect) -> u32 {
        let (columns, rows) = self.fit(rect);
        columns * rows
    }

    /// Whole image/label cell belonging to an Explorer icon anchor.
    pub fn cell_rect(&self, anchor: GridPoint) -> GridRect {
        let left = anchor.x - self.item_offset.x;
        let top = anchor.y - self.item_offset.y;
        GridRect::new(left, top, left + self.cell[0], top + self.cell[1])
    }

    /// The slot of a point inside a rectangle, counted like slot_point.
    pub fn slot_at(&self, rect: GridRect, point: GridPoint) -> Option<u32> {
        let (columns, rows) = self.fit(rect);
        if columns == 0 || rows == 0 || !rect.contains(point) {
            return None;
        }
        let column = ((point.x - rect.left) / self.cell[0]).min(columns as i32 - 1) as u32;
        let row = ((point.y - rect.top) / self.cell[1]).min(rows as i32 - 1) as u32;
        Some(match self.flow {
            ItemFlow::Row => row * columns + column,
            ItemFlow::Column => column * rows + row,
        })
    }

    /// The nearest available cell anchor in this area. Enumerate the area's own slots rather
    /// than expanding rings around a global grid origin: monitors may have any signed origin.
    pub fn nearest_free_point(
        &self,
        area: GridRect,
        point: GridPoint,
        taken: &[GridPoint],
        blocked: &[GridRect],
    ) -> Option<GridPoint> {
        (0..self.capacity(area))
            .filter_map(|slot| self.slot_point(area, slot))
            .filter(|candidate| {
                !self.occupied(*candidate, taken)
                    && !blocked.iter().any(|rect| rect.overlaps(self.cell_rect(*candidate)))
            })
            .min_by_key(|candidate| distance_squared(*candidate, point))
    }

    /// The first cell point inside the area that is not inside any blocked rectangle and not
    /// taken, in the grid's own fill order ([`Grid::flow`]).
    pub fn first_free_outside(
        &self,
        area: GridRect,
        blocked: &[GridRect],
        taken: &[GridPoint],
    ) -> Option<GridPoint> {
        let slots = (0..self.capacity(area)).filter_map(|slot| self.slot_point(area, slot));
        for point in slots {
            if self.occupied(point, taken) {
                continue;
            }
            if blocked.iter().any(|rect| rect.overlaps(self.cell_rect(point))) {
                continue;
            }
            return Some(point);
        }
        None
    }

    /// Search real monitor work areas, never the empty space inside their bounding rectangle.
    pub fn first_free_in_areas(
        &self,
        areas: &[GridRect],
        blocked: &[GridRect],
        taken: &[GridPoint],
    ) -> Option<GridPoint> {
        areas.iter().find_map(|area| self.first_free_outside(*area, blocked, taken))
    }

    /// The parking point for a slot: far right of the virtual screen, one column per block of rows,
    /// so parked items never overlap each other (plan §9.1). It sits at 20000 px rather than just
    /// past the right edge: Explorer's desktop layout pass pulls members parked close to the edge
    /// back into the last visible column during a drag, which shows them on screen. 20000 stays
    /// inside the signed 16 bits `LVM_SETITEMPOSITION` packs, so ~120 columns stay addressable.
    pub fn parking_point(&self, screen: GridRect, slot: u32) -> GridPoint {
        let rows = ((screen.height() / self.cell[1]).max(1)) as u32;
        let column = slot / rows;
        let row = slot % rows;
        GridPoint::new(
            PARKING_X + self.cell[0] * column as i32,
            screen.top + row as i32 * self.cell[1],
        )
    }
}

fn distance_squared(a: GridPoint, b: GridPoint) -> i128 {
    let dx = i128::from(a.x) - i128::from(b.x);
    let dy = i128::from(a.y) - i128::from(b.y);
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_anchors_leave_room_for_the_whole_label_cell() {
        let grid = Grid::new(104, 109).with_item_offset(GridPoint::new(31, 0));
        let area = GridRect::new(100, 50, 412, 268);
        assert_eq!(grid.capacity(area), 6);
        for slot in 0..grid.capacity(area) {
            let anchor = grid.slot_point(area, slot).unwrap();
            let cell_left = anchor.x - grid.item_offset.x;
            assert!(cell_left >= area.left);
            assert!(cell_left + grid.cell[0] <= area.right);
            assert_eq!(grid.slot_at(area, anchor), Some(slot));
        }
        assert_eq!(
            grid.first_free_outside(area, &[], &[]),
            Some(GridPoint::new(131, 50))
        );
    }

    #[test]
    fn free_desktop_cells_do_not_overlap_off_grid_explorer_positions() {
        let grid = Grid::new(104, 109);
        let taken = [GridPoint::new(30, 2)];
        let free = grid
            .first_free_outside(GridRect::new(0, 0, 500, 500), &[], &taken)
            .unwrap();
        assert!(!grid.occupied(free, &taken));
        assert_ne!(free, GridPoint::new(0, 0));
        let nearest = grid
            .nearest_free_point(GridRect::new(0, 0, 500, 500), GridPoint::new(0, 0), &taken, &[])
            .unwrap();
        assert!(!grid.occupied(nearest, &taken));
    }

    fn rect() -> GridRect {
        GridRect::new(100, 100, 100 + 4 * 104, 100 + 3 * 109)
    }

    #[test]
    fn slots_run_top_to_bottom_then_left_to_right() {
        let grid = Grid::new(104, 109);
        assert_eq!(grid.fit(rect()), (4, 3));
        assert_eq!(grid.capacity(rect()), 12);
        assert_eq!(grid.slot_point(rect(), 0), Some(GridPoint::new(100, 100)));
        assert_eq!(grid.slot_point(rect(), 2), Some(GridPoint::new(100, 318)));
        assert_eq!(grid.slot_point(rect(), 3), Some(GridPoint::new(204, 100)));
        assert_eq!(grid.slot_point(rect(), 12), None);
    }

    #[test]
    fn row_flow_runs_left_to_right_then_down() {
        let grid = Grid::new(104, 109).with_flow(ItemFlow::Row);
        assert_eq!(grid.fit(rect()), (4, 3));
        assert_eq!(grid.slot_point(rect(), 0), Some(GridPoint::new(100, 100)));
        assert_eq!(grid.slot_point(rect(), 1), Some(GridPoint::new(204, 100)));
        assert_eq!(grid.slot_point(rect(), 3), Some(GridPoint::new(412, 100)));
        assert_eq!(grid.slot_point(rect(), 4), Some(GridPoint::new(100, 209)));
        assert_eq!(grid.slot_point(rect(), 11), Some(GridPoint::new(412, 318)));
        assert_eq!(grid.slot_point(rect(), 12), None);
        for slot in 0..grid.capacity(rect()) {
            let point = grid.slot_point(rect(), slot).expect("slot");
            assert_eq!(grid.slot_at(rect(), point), Some(slot), "slot {slot}");
        }
    }

    #[test]
    fn every_slot_round_trips_through_its_point() {
        let grid = Grid::new(104, 109);
        for slot in 0..grid.capacity(rect()) {
            let point = grid.slot_point(rect(), slot).expect("slot");
            assert_eq!(grid.slot_at(rect(), point), Some(slot), "slot {slot}");
            assert!(rect().contains(point));
            assert!(
                point.x >= rect().left
                    && point.y >= rect().top
                    && point.x + grid.cell[0] <= rect().right
                    && point.y + grid.cell[1] <= rect().bottom,
                "slot {slot} -> {point:?} outside {:?}",
                rect()
            );
        }
    }

    #[test]
    fn nearest_cell_is_independent_of_monitor_origins() {
        let grid = Grid::new(100, 100).with_item_offset(GridPoint::new(25, 0));
        for (x, y) in [(0, 0), (-2400, -800), (1920, 300), (30000, -1200)] {
            let area = GridRect::new(x, y, x + 400, y + 300);
            assert_eq!(
                grid.nearest_free_point(area, GridPoint::new(x + 210, y + 180), &[], &[]),
                Some(GridPoint::new(x + 225, y + 200)),
                "monitor origin ({x}, {y})"
            );
        }
        let plain = Grid::new(100, 100);
        let far_area = GridRect::new(-400, -300, 0, 0);
        assert_eq!(
            plain.nearest_free_point(far_area, GridPoint::new(30000, 30000), &[], &[]),
            Some(GridPoint::new(-100, -100))
        );
        let area = GridRect::new(0, 0, 104 * 10, 109 * 10);
        assert_eq!(
            Grid::new(104, 109).nearest_free_point(area, GridPoint::new(10, 10), &[GridPoint::new(0, 0)], &[]),
            Some(GridPoint::new(104, 0))
        );
    }

    #[test]
    fn parking_points_are_outside_the_screen_and_distinct() {
        let grid = Grid::new(104, 109);
        let screen = GridRect::new(0, 0, 2560, 1440);
        let first = grid.parking_point(screen, 0);
        let second = grid.parking_point(screen, 1);
        assert_eq!(first.x, PARKING_X);
        assert!(first.x > screen.right);
        assert!(second.x > screen.right);
        assert_ne!(first, second);
        let below = grid.parking_point(screen, 13);
        assert!(below.x > first.x, "{below:?} {first:?}");
        // The desktop drag clamp reached a member parked 272 px past the screen edge; 20000 is
        // far enough outside to stay out of its reach.
        assert!(first.x - screen.right > 10_000, "{first:?}");
    }

    #[test]
    fn parking_columns_stay_inside_the_list_view_coordinate_range() {
        let grid = Grid::new(104, 109);
        let screen = GridRect::new(0, 0, 2560, 1440);
        // 120 columns of 13 rows each is far beyond any real fence, and LVM_SETITEMPOSITION still
        // packs both coordinates into signed 16 bits.
        let last = grid.parking_point(screen, 120 * 13);
        assert!(i16::try_from(last.x).is_ok(), "{last:?}");
        assert!(i16::try_from(last.y).is_ok(), "{last:?}");
        assert!(last.x > screen.right);
    }

    #[test]
    fn free_cells_use_real_work_areas_and_skip_gaps_blockers_and_taken_cells() {
        let grid = Grid::new(100, 100).with_item_offset(GridPoint::new(25, 0));
        let areas = [GridRect::new(-400, -300, -200, -200), GridRect::new(200, 0, 400, 100)];
        let blocked = [areas[0]];
        let taken = [GridPoint::new(225, 0)];
        assert_eq!(grid.first_free_in_areas(&areas, &blocked, &taken), Some(GridPoint::new(325, 0)));
        assert_eq!(grid.first_free_in_areas(&areas, &areas, &[]), None);
        assert_eq!(grid.first_free_in_areas(&[], &[], &[]), None);
    }

    #[test]
    fn available_cells_cannot_overlap_fences_even_when_their_anchor_is_outside() {
        let grid = Grid::new(100, 100).with_item_offset(GridPoint::new(25, 0));
        for x in [-300, 0, 30000] {
            let area = GridRect::new(x, -100, x + 400, 0);
            let blocked = [GridRect::new(x + 80, -100, x + 120, 0)];
            let expected = Some(GridPoint::new(x + 225, -100));
            assert_eq!(grid.first_free_outside(area, &blocked, &[]), expected);
            assert_eq!(grid.nearest_free_point(area, GridPoint::new(x + 75, -100), &[], &blocked), expected);
        }
    }
}
