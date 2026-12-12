//! Fence placement planning (plan §5.3, §8.4): turn a fence rectangle plus its ordered members
//! into desktop positions. Pure logic: the caller writes the plan through the desktop view.
//!
//! Slots follow the grid's flow ([`pecofence_core::grid::Grid::flow`]): left to right and then
//! down by default, or top to bottom and then right as Explorer does it. Members that do not fit
//! — because the fence is small, rolled up or scrolled past — are parked outside the virtual
//! screen, which is what makes "the fence scrolls" work without a second icon layer.

use crate::grid::{Grid, GridPoint, GridRect};

/// One fence, as the planner sees it.
#[derive(Clone, Debug)]
pub struct FencePlanInput {
    /// The area the icons may occupy, in desktop list-view client coordinates. Callers subtract
    /// the title bar and the resize border.
    pub content: GridRect,
    /// Members in display order (manual order or the fence's sort).
    pub members: Vec<String>,
    /// A rolled-up fence shows only its title: every member is parked.
    pub collapsed: bool,
    /// First visible row (wheel scrolling).
    pub scroll_row: u32,
}

impl FencePlanInput {
    pub fn new(content: GridRect, members: Vec<String>) -> Self {
        Self {
            content,
            members,
            collapsed: false,
            scroll_row: 0,
        }
    }
}

/// What the planner decided.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FencePlan {
    /// Members that stay visible, with the point to write.
    pub placements: Vec<(String, GridPoint)>,
    /// Members written off screen, with their parking point.
    pub parked: Vec<(String, GridPoint)>,
    /// How many slots the visible area has.
    pub capacity: usize,
}

impl FencePlan {
    /// Every position this plan wants written, visible ones first.
    pub fn positions(&self) -> Vec<(String, GridPoint)> {
        let mut all = self.placements.clone();
        all.extend(self.parked.clone());
        all
    }
}

/// Plans one fence.
///
/// * screen: the virtual screen rectangle in client coordinates (parking sits far to its right,
///   at [`crate::grid::PARKING_X`], so a desktop layout pass leaves it alone).
/// * park_base: first parking slot this fence may use; callers pass the count already used by
///   earlier fences so two fences never share a parking cell.
pub fn plan_fence(
    input: &FencePlanInput,
    grid: &Grid,
    screen: GridRect,
    park_base: u32,
) -> FencePlan {
    let mut plan = FencePlan {
        capacity: grid.capacity(input.content) as usize,
        ..Default::default()
    };
    if input.members.is_empty() {
        return plan;
    }

    let (columns, rows) = grid.fit(input.content);
    let rows = rows as usize;
    let columns = columns as usize;
    if input.collapsed || rows == 0 || columns == 0 {
        for (index, member) in input.members.iter().enumerate() {
            plan.parked.push((
                member.clone(),
                grid.parking_point(screen, park_base + index as u32),
            ));
        }
        return plan;
    }

    // Scrolling moves the window of members: one row at a time, columns are fixed.
    let skip = input.scroll_row as usize * columns;
    let visible = rows * columns;
    let mut parked = 0u32;
    for (index, member) in input.members.iter().enumerate() {
        if index < skip {
            plan.parked.push((
                member.clone(),
                grid.parking_point(screen, park_base + parked),
            ));
            parked += 1;
            continue;
        }
        let slot = (index - skip) as u32;
        if (slot as usize) < visible {
            let point = grid
                .slot_point(input.content, slot)
                .expect("slot < visible implies valid slot in content");
            plan.placements.push((member.clone(), point));
        } else {
            plan.parked.push((
                member.clone(),
                grid.parking_point(screen, park_base + parked),
            ));
            parked += 1;
        }
    }
    plan
}

/// Keep manually placed offsets when automatic packing is off. Offsets follow the fence
/// when it moves, survive hidden tabs, and are translated by the current scroll row.
pub fn plan_manual_fence(
    input: &FencePlanInput,
    grid: &Grid,
    screen: GridRect,
    park_base: u32,
    offsets: &std::collections::HashMap<String, GridPoint>,
) -> FencePlan {
    let fallback = plan_fence(input, grid, screen, park_base);
    if input.collapsed || fallback.capacity == 0 {
        return fallback;
    }
    let defaults: std::collections::HashMap<_, _> = fallback.placements.into_iter().collect();
    let mut plan = FencePlan { capacity: fallback.capacity, ..Default::default() };
    for name in &input.members {
        let point = offsets.get(name).map(|offset| GridPoint::new(
            input.content.left + offset.x.clamp(
                grid.item_offset.x,
                input.content.width() - grid.cell[0] + grid.item_offset.x,
            ),
            input.content.top + offset.y - input.scroll_row as i32 * grid.cell[1],
        )).or_else(|| defaults.get(name).copied());
        if let Some(point) = point.filter(|p| input.content.contains(*p)
            && p.y <= input.content.bottom - grid.cell[1] + grid.item_offset.y) {
            plan.placements.push((name.clone(), point));
        } else {
            plan.parked.push((name.clone(), grid.parking_point(screen, park_base + plan.parked.len() as u32)));
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content() -> GridRect {
        // 10 columns, 4 rows.
        GridRect::new(100, 100, 100 + 10 * 104, 100 + 4 * 109)
    }

    fn screen() -> GridRect {
        GridRect::new(0, 0, 2560, 1440)
    }

    fn members(count: usize) -> Vec<String> {
        (0..count).map(|index| format!(r"C:\Users\sy\Desktop\{index}.lnk")).collect()
    }

    #[test]
    fn manual_positions_survive_moving_scrolling_and_hidden_tabs() {
        let grid = Grid::new(104, 109).with_flow(crate::model::ItemFlow::Row);
        let mut input = FencePlanInput::new(content(), members(2));
        let offsets = std::collections::HashMap::from([
            (input.members[0].clone(), GridPoint::new(220, 230)),
            (input.members[1].clone(), GridPoint::new(0, 0)),
        ]);
        let plan = plan_manual_fence(&input, &grid, screen(), 0, &offsets);
        assert_eq!(plan.placements[0].1, GridPoint::new(320, 330));
        input.content.left += 300;
        input.content.right += 300;
        let plan = plan_manual_fence(&input, &grid, screen(), 0, &offsets);
        assert_eq!(plan.placements[0].1, GridPoint::new(620, 330));
        input.scroll_row = 1;
        let plan = plan_manual_fence(&input, &grid, screen(), 0, &offsets);
        assert_eq!(plan.placements[0].1, GridPoint::new(620, 221));
        assert_eq!(plan.parked.len(), 1);
        input.collapsed = true;
        assert_eq!(plan_manual_fence(&input, &grid, screen(), 0, &offsets).parked.len(), 2);
        // Automatic packing ignores the saved gaps and starts at the first cell again.
        input.collapsed = false;
        input.scroll_row = 0;
        assert_eq!(plan_fence(&input, &grid, screen(), 0).placements[0].1, GridPoint::new(400, 100));
    }

    #[test]
    fn wheel_moves_existing_rows_up_without_moving_already_hidden_members() {
        let grid = Grid::new(100, 100).with_flow(crate::model::ItemFlow::Row);
        let mut input = FencePlanInput::new(GridRect::new(100, 100, 400, 500), members(39));
        let before = plan_fence(&input, &grid, screen(), 0);
        input.scroll_row = 1;
        let after = plan_fence(&input, &grid, screen(), 0);
        let old: std::collections::HashMap<_, _> = before.positions().into_iter().collect();
        let new: std::collections::HashMap<_, _> = after.positions().into_iter().collect();
        // Nine existing cells translate vertically; the next row enters at the bottom.
        for index in 3..12 {
            let name = &input.members[index];
            assert_eq!(new[name], GridPoint::new(old[name].x, old[name].y - 100));
        }
        for name in &input.members[15..] { assert_eq!(old[name], new[name]); }
        assert_eq!(old.iter().filter(|(name, point)| new[*name] != **point).count(), 15);
    }

    #[test]
    fn manual_hidden_members_keep_their_parking_points_when_scrolled() {
        let grid = Grid::new(100, 100).with_flow(crate::model::ItemFlow::Row);
        let mut input = FencePlanInput::new(GridRect::new(100, 100, 400, 500), members(39));
        let offsets = input.members.iter().enumerate().map(|(i, name)|
            (name.clone(), GridPoint::new((i % 3) as i32 * 100, (i / 3) as i32 * 100))).collect();
        let before = plan_manual_fence(&input, &grid, screen(), 0, &offsets);
        input.scroll_row = 1;
        let after = plan_manual_fence(&input, &grid, screen(), 0, &offsets);
        let old: std::collections::HashMap<_, _> = before.parked.into_iter().collect();
        for (name, point) in after.parked {
            if let Some(previous) = old.get(&name) { assert_eq!(*previous, point); }
        }
    }

    #[test]
    fn row_flow_scrolls_one_row_at_a_time() {
        let grid = Grid::new(104, 109).with_flow(crate::model::ItemFlow::Row);
        let mut input = FencePlanInput::new(content(), members(45));
        input.scroll_row = 1;
        let plan = plan_fence(&input, &grid, screen(), 0);
        assert_eq!(plan.parked.len(), 10);
        assert_eq!(plan.placements.len(), 35);
        assert_eq!(plan.placements[0].0, members(45)[10]);
        assert_eq!(plan.placements[0].1, GridPoint::new(100, 100));
        assert_eq!(plan.placements[1].1, GridPoint::new(204, 100));
    }

    /// Several fences on one screen: every member is either inside its own rectangle or parked
    /// outside the screen, and no two parked members share a point. This is the invariant the
    /// desktop must satisfy after a reconcile pass.
    #[test]
    fn fences_never_overlap_or_park_on_top_of_each_other() {
        let grid = Grid::new(104, 109);
        let screen = GridRect::new(0, 0, 2560, 1440);
        let fences = [
            (GridRect::new(0, 0, 5 * 104, 3 * 109), 12usize, false),
            (GridRect::new(5 * 104, 0, 10 * 104, 4 * 109), 45usize, false),
            (GridRect::new(0, 5 * 109, 4 * 104, 9 * 109), 8usize, true),
            (GridRect::new(4 * 104, 5 * 109, 12 * 104, 9 * 109), 60usize, false),
        ];
        let mut park_base = 0u32;
        let mut parked_points: Vec<GridPoint> = Vec::new();
        let mut placed_points: Vec<GridPoint> = Vec::new();
        for (content, count, collapsed) in fences {
            let mut input = FencePlanInput::new(content, members(count));
            input.collapsed = collapsed;
            let plan = plan_fence(&input, &grid, screen, park_base);
            park_base += plan.parked.len() as u32;
            for (_, point) in &plan.placements {
                assert!(content.contains(*point), "{point:?} outside {content:?}");
                assert!(!placed_points.contains(point), "{point:?} placed twice");
                placed_points.push(*point);
            }
            for (_, point) in &plan.parked {
                assert!(point.x > screen.right, "{point:?} not parked outside");
                assert!(!parked_points.contains(point), "{point:?} parked twice");
                parked_points.push(*point);
            }
            assert_eq!(
                plan.placements.len() + plan.parked.len(),
                count,
                "every member must be placed or parked"
            );
        }
    }

    #[test]
    fn a_fence_too_small_for_any_cell_parks_everything() {
        let grid = Grid::new(104, 109);
        let tiny = GridRect::new(0, 0, 10, 10);
        let plan = plan_fence(&FencePlanInput::new(tiny, members(3)), &grid, screen(), 0);
        assert!(plan.placements.is_empty());
        assert_eq!(plan.parked.len(), 3);
    }
}
