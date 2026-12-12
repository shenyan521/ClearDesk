//! Bound native writes to explicit fence ownership and the current mouse gesture.

use crate::grid::{Grid, GridPoint, GridRect};
use crate::ownership::{ItemState, Ledger};
use std::collections::{HashMap, HashSet};

/// End-of-drag selection is not a drag payload. Only items selected at mouse-down, visible
/// then, and actually moved may change ownership. A missing selection never means "all".
pub fn dragged_items(
    before: &HashMap<String, GridPoint>,
    after: &HashMap<String, GridPoint>,
    selected_at_start: &HashSet<String>,
    screen: GridRect,
) -> Vec<String> {
    let mut moved: Vec<_> = selected_at_start
        .iter()
        .filter(|key| {
            before.get(*key).is_some_and(|point| {
                screen.contains(*point) && after.get(*key).is_some_and(|now| now != point)
            })
        })
        .cloned()
        .collect();
    moved.sort_by_key(|key| {
        let p = before[key];
        (p.x, p.y)
    });
    moved
}

/// A desktop drag pauses visible layout changes, but must not suspend hidden members.
/// Return only already-owned parking targets that Explorer moved away from their journalled point.
pub fn parked_corrections(
    ledger: &Ledger,
    positions: &HashMap<String, GridPoint>,
) -> Vec<(String, GridPoint)> {
    ledger
        .entries
        .iter()
        .filter_map(|entry| {
            entry.owner.fence()?;
            let point = match entry.state {
                ItemState::Parked { point, .. } | ItemState::Parking { point, .. } => point,
                _ => return None,
            };
            positions
                .get(entry.key.as_str())
                .filter(|current| **current != point)
                .map(|_| (entry.parsing.clone(), point))
        })
        .collect()
}

/// Use other free cells inside the fence before leaving a blocked member at its current
/// position. Non-members are obstacles, never relocation targets.
pub fn avoid_desktop_items(
    wanted: &[(String, GridPoint)],
    content: GridRect,
    grid: Grid,
    non_members: &[GridPoint],
) -> (Vec<(String, GridPoint)>, Vec<String>) {
    let reserved: Vec<_> = wanted
        .iter()
        .map(|(_, point)| *point)
        .filter(|point| !grid.occupied(*point, non_members))
        .collect();
    let mut free = (0..grid.capacity(content))
        .filter_map(|slot| grid.slot_point(content, slot))
        .filter(|point| !grid.occupied(*point, non_members) && !reserved.contains(point));
    let mut placed = Vec::new();
    let mut blocked = Vec::new();
    for (name, wanted_point) in wanted {
        let point = if grid.occupied(*wanted_point, non_members) {
            free.next()
        } else {
            Some(*wanted_point)
        };
        if let Some(point) = point {
            placed.push((name.clone(), point));
        } else {
            blocked.push(name.clone());
        }
    }
    (placed, blocked)
}

/// Icons left on the open desktop after a drag, moved onto the nearest free cell.
/// `others` are icons that were not part of this drop. Fence rectangles in `blocked` are skipped,
/// so a drop beside a fence does not land underneath it.
pub fn snap_dropped_icons(
    grid: Grid,
    areas: &[GridRect],
    blocked: &[GridRect],
    drops: &[(String, GridPoint)],
    others: &[GridPoint],
) -> Vec<(String, GridPoint)> {
    let mut taken = others.to_vec();
    taken.extend(drops.iter().map(|(_, point)| *point));
    let mut moved = Vec::new();
    for (name, point) in drops {
        let Some(area) = areas.iter().find(|area| area.contains(*point)) else {
            continue;
        };
        // Release only this member's old point; skipped/full-screen members remain obstacles.
        let old = taken.iter().position(|candidate| candidate == point).unwrap();
        taken.remove(old);
        let Some(snapped) = grid.nearest_free_point(*area, *point, &taken, blocked) else {
            taken.push(*point);
            continue;
        };
        if snapped != *point {
            moved.push((name.clone(), snapped));
        }
        debug_assert!(!taken.contains(&snapped));
        taken.push(snapped);
    }
    moved
}

/// Pack loose icons in reading order, keeping each icon on its current monitor. Entire cells
/// must fit outside fence rectangles. An area without enough room keeps its existing layout.
pub fn arrange_desktop_icons(
    grid: Grid,
    areas: &[GridRect],
    blocked: &[GridRect],
    icons: &[(String, GridPoint)],
) -> Vec<(String, GridPoint)> {
    let mut groups = vec![Vec::new(); areas.len()];
    for icon in icons {
        let area = areas.iter().position(|area| area.contains(icon.1)).or_else(|| {
            areas.iter().enumerate().min_by_key(|(_, area)| {
                let dx = i64::from(icon.1.x) - i64::from(icon.1.x.clamp(area.left, area.right));
                let dy = i64::from(icon.1.y) - i64::from(icon.1.y.clamp(area.top, area.bottom));
                dx * dx + dy * dy
            }).map(|(i, _)| i)
        });
        if let Some(area) = area { groups[area].push(icon); }
    }
    let mut placed = Vec::new();
    for (area, mut icons) in areas.iter().zip(groups) {
        icons.sort_by_key(|(name, point)| {
            let column = (point.x - area.left - grid.item_offset.x + grid.cell[0] / 2).div_euclid(grid.cell[0]);
            let row = (point.y - area.top - grid.item_offset.y + grid.cell[1] / 2).div_euclid(grid.cell[1]);
            let order = match grid.flow {
                crate::model::ItemFlow::Row => (row, point.x),
                crate::model::ItemFlow::Column => (column, point.y),
            };
            (order, name.clone())
        });
        let free: Vec<_> = (0..grid.capacity(*area))
            .filter_map(|slot| grid.slot_point(*area, slot))
            .filter(|point| {
                let cell = grid.cell_rect(*point);
                !blocked.iter().any(|rect| rect.overlaps(cell))
            })
            .take(icons.len())
            .collect();
        if free.len() != icons.len() { continue; }
        placed.extend(icons.into_iter().zip(free).map(|((name, _), point)| (name.clone(), point)));
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ownership::ParkReason;

    fn points(items: &[(&str, i32, i32)]) -> HashMap<String, GridPoint> {
        items
            .iter()
            .map(|(name, x, y)| ((*name).into(), GridPoint::new(*x, *y)))
            .collect()
    }
    fn selected(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| (*n).into()).collect()
    }
    fn screen() -> GridRect {
        GridRect::new(0, 0, 1920, 1080)
    }

    #[test]
    fn desktop_packing_fills_rows_avoids_whole_fence_cells_and_is_stable() {
        let grid = Grid::new(100, 100).with_flow(crate::model::ItemFlow::Row);
        let area = GridRect::new(0, 0, 500, 300);
        let fence = GridRect::new(150, 0, 350, 200);
        let icons = vec![("a".into(), GridPoint::new(10, 10)), ("b".into(), GridPoint::new(0, 210)),
            ("c".into(), GridPoint::new(410, 210))];
        let arranged = arrange_desktop_icons(grid, &[area], &[fence], &icons);
        assert_eq!(arranged.iter().map(|(_, p)| *p).collect::<Vec<_>>(),
            vec![GridPoint::new(0, 0), GridPoint::new(400, 0), GridPoint::new(0, 100)]);
        assert_eq!(arrange_desktop_icons(grid, &[area], &[fence], &arranged), arranged);
        let column = grid.with_flow(crate::model::ItemFlow::Column);
        assert_eq!(arrange_desktop_icons(column, &[area], &[fence], &icons)[1].1, GridPoint::new(0, 100));
    }

    #[test]
    fn desktop_packing_keeps_monitors_and_leaves_a_full_area_untouched() {
        let grid = Grid::new(100, 100).with_flow(crate::model::ItemFlow::Row);
        let areas = [GridRect::new(-200, 0, 0, 200), GridRect::new(0, 0, 200, 200)];
        let icons = vec![("left".into(), GridPoint::new(-100, 100)), ("right".into(), GridPoint::new(100, 100))];
        let arranged = arrange_desktop_icons(grid, &areas, &[], &icons);
        assert_eq!(arranged[0].1, GridPoint::new(-200, 0));
        assert_eq!(arranged[1].1, GridPoint::new(0, 0));
        assert!(arrange_desktop_icons(grid, &areas, &areas, &icons).is_empty());
        assert!(arrange_desktop_icons(grid, &[], &[], &icons).is_empty());
    }

    #[test]
    fn dropped_icons_snap_to_free_cells_and_avoid_fences() {
        let grid = Grid::new(100, 100);
        let area = GridRect::new(0, 0, 400, 400);
        let fence = GridRect::new(0, 0, 100, 100);
        let drops = vec![
            ("a".into(), GridPoint::new(12, 20)),
            ("b".into(), GridPoint::new(18, 30)),
        ];
        let snapped = snap_dropped_icons(grid, &[area], &[fence], &drops, &[]);
        assert_eq!(snapped.len(), 2);
        assert!(snapped.iter().all(|(_, point)| !fence.contains(*point) && area.contains(*point)));
        assert_ne!(snapped[0].1, snapped[1].1);
        assert_eq!(snapped[0].1.x % 100, 0);
        assert_eq!(snapped[0].1.y % 100, 0);
        let stays = snap_dropped_icons(grid, &[area], &[], &[("c".into(), GridPoint::new(200, 0))], &[]);
        assert!(stays.is_empty());
    }

    #[test]
    fn a_cross_monitor_drop_keeps_each_member_on_its_own_monitor() {
        let grid = Grid::new(100, 100);
        let areas = [GridRect::new(-400, -300, 0, 0), GridRect::new(200, 0, 600, 300)];
        let drops = vec![
            ("left".into(), GridPoint::new(-275, -175)),
            ("right".into(), GridPoint::new(325, 125)),
            ("gap".into(), GridPoint::new(100, 0)),
        ];
        let other = GridPoint::new(200, 0);
        let moved = snap_dropped_icons(grid, &areas, &[], &drops, &[other]);
        assert_eq!(moved, vec![
            ("left".into(), GridPoint::new(-300, -200)),
            ("right".into(), GridPoint::new(300, 100)),
        ]);
        assert!(moved.iter().all(|(_, point)| !grid.occupied(*point, &[other])));
    }

    #[test]
    fn a_drop_with_no_space_remains_an_obstacle_for_other_members() {
        let grid = Grid::new(100, 100);
        let areas = [GridRect::new(0, 0, 100, 100)];
        let drops = vec![
            ("first".into(), GridPoint::new(20, 20)),
            ("second".into(), GridPoint::new(30, 30)),
        ];
        assert!(snap_dropped_icons(grid, &areas, &[], &drops, &[]).is_empty());
    }

    #[test]
    fn desktop_drag_repairs_hidden_members_without_moving_the_drag_payload() {
        use crate::ownership::Owner;
        let fence = uuid::Uuid::from_u128(1);
        let mut ledger = Ledger::new(1);
        for (name, state, owner) in [
            (
                "collapsed",
                ItemState::Parked {
                    reason: ParkReason::Collapsed,
                    point: GridPoint::new(2768, 0),
                },
                Owner::Fence(fence),
            ),
            (
                "overflow",
                ItemState::Parking {
                    reason: ParkReason::Overflow,
                    point: GridPoint::new(2768, 109),
                },
                Owner::Fence(fence),
            ),
            ("dragged", ItemState::OnDesktop, Owner::Desktop),
            (
                "visible",
                ItemState::InFence { fence, slot: 0 },
                Owner::Fence(fence),
            ),
            ("unowned", ItemState::Parked { reason: ParkReason::Collapsed, point: GridPoint::new(2768, 0) }, Owner::Desktop),
        ] {
            let entry = ledger.observe(name, name);
            entry.owner = owner;
            entry.state = state;
        }
        let during_drag = points(&[
            ("collapsed", 2423, 0),
            ("overflow", 2423, 109),
            ("dragged", 190, 420),
            ("visible", 800, 300),
            ("unowned", 100, 100),
        ]);
        assert_eq!(
            parked_corrections(&ledger, &during_drag),
            vec![
                ("collapsed".into(), GridPoint::new(2768, 0)),
                ("overflow".into(), GridPoint::new(2768, 109)),
            ]
        );
        assert_eq!(ledger.entries[2].state, ItemState::OnDesktop);
    }

    #[test]
    fn dropping_over_a_fence_does_not_adopt_other_selected_unmoved_items() {
        let before = points(&[("dragged", 0, 0), ("other-fence", 600, 100)]);
        let after = points(&[("dragged", 300, 200), ("other-fence", 600, 100)]);
        assert_eq!(
            dragged_items(
                &before,
                &after,
                &selected(&["dragged", "other-fence"]),
                screen()
            ),
            vec!["dragged"]
        );
    }
    #[test]
    fn empty_selection_and_unselected_shell_reflow_cannot_move_other_fences() {
        let before = points(&[("dragged", 0, 0), ("unselected", 600, 100)]);
        let after = points(&[("dragged", 300, 200), ("unselected", 700, 300)]);
        assert!(dragged_items(&before, &after, &HashSet::new(), screen()).is_empty());
        assert_eq!(
            dragged_items(&before, &after, &selected(&["dragged"]), screen()),
            vec!["dragged"]
        );
    }
    #[test]
    fn a_real_multi_selection_moves_together_but_parked_items_do_not_join_it() {
        let before = points(&[("a", 0, 0), ("b", 0, 109), ("parked", 3000, 0)]);
        let after = points(&[("a", 300, 200), ("b", 300, 309), ("parked", 3300, 200)]);
        assert_eq!(
            dragged_items(&before, &after, &selected(&["a", "b", "parked"]), screen()),
            vec!["a", "b"]
        );
    }
    #[test]
    fn members_use_free_fence_cells_without_relocating_desktop_items() {
        let grid = Grid::new(104, 109);
        let area = GridRect::new(0, 0, 312, 327);
        let wanted = vec![("member".into(), GridPoint::new(0, 0))];
        let (placed, blocked) = avoid_desktop_items(&wanted, area, grid, &[GridPoint::new(30, 2)]);
        assert!(blocked.is_empty());
        assert_eq!(placed, vec![("member".into(), GridPoint::new(0, 218))]);
    }
    #[test]
    fn no_space_does_not_produce_a_write_for_an_unrelated_icon() {
        let grid = Grid::new(104, 109);
        let wanted = vec![("member".into(), GridPoint::new(0, 0))];
        let (placed, blocked) = avoid_desktop_items(
            &wanted,
            GridRect::new(0, 0, 104, 109),
            grid,
            &[GridPoint::new(0, 0)],
        );
        assert!(placed.is_empty());
        assert_eq!(blocked, vec!["member"]);
    }
    #[test]
    fn a_blocked_member_does_not_shuffle_the_other_members() {
        let grid = Grid::new(104, 109);
        let wanted = vec![
            ("a".into(), GridPoint::new(0, 0)),
            ("b".into(), GridPoint::new(0, 218)),
        ];
        let (placed, blocked) = avoid_desktop_items(
            &wanted,
            GridRect::new(0, 0, 208, 327),
            grid,
            &[GridPoint::new(0, 0)],
        );
        assert!(blocked.is_empty());
        assert_eq!(placed[1], wanted[1]);
        assert_ne!(placed[0].1, placed[1].1);
    }
}
