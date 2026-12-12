//! Shared native placement engine for the GUI and `cleardesk-cli arrange`.
//! All coordinates supplied by callers are physical screen pixels.

use crate::{
    POINT,
    desktop_view::{ChildPidl, DesktopItem, DesktopView, PlaceReport},
};
use pecofence_core::geometry::{WorkArea, denormalize, resolve_work_area};
use pecofence_core::display::{DesktopPosition, DisplayStamp};
use pecofence_core::grid::{GridPoint, GridRect};
use pecofence_core::model::{Config, FenceId, FenceKind, ItemFlow};
use pecofence_core::ownership::{FencePosition, ItemKey, ItemState, Ledger, Owner, ParkReason};
use pecofence_core::plan::{FencePlanInput, plan_fence, plan_manual_fence};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

mod scroll;
pub use scroll::{MotionStats, ScrollMotion, ScrollState, commit_list_moves};

#[derive(Clone, Debug, PartialEq)]
pub struct FenceSpec {
    pub id: FenceId,
    pub title: String,
    pub rect: GridRect,
    pub content: GridRect,
    pub members: Vec<String>,
    pub collapsed: bool,
    pub scroll_row: u32,
    pub moving: bool,
    /// Which way this fence fills its cells (`settings.itemFlow`).
    pub flow: ItemFlow,
    pub auto_arrange: bool,
    /// The fence paints its own clipped icons; Explorer originals stay parked.
    pub composited: bool,
}

impl FenceSpec {
    fn plan_input(&self, content: GridRect, members: Vec<String>) -> FencePlanInput {
        FencePlanInput {
            content,
            members,
            collapsed: self.collapsed || self.composited,
            scroll_row: self.scroll_row,
        }
    }
}

pub fn config_fences(
    config: &Config,
    layout_index: usize,
    areas: &[WorkArea],
    title_dip: f32,
) -> Vec<FenceSpec> {
    let Some(layout) = config.layouts.get(layout_index) else {
        return Vec::new();
    };
    layout
        .fences
        .iter()
        .filter(|f| f.kind == FenceKind::Virtual && f.native_enabled)
        .filter_map(|f| {
            let host_id = layout.host_of(f.id);
            let host = layout.fences.iter().find(|h| h.id == host_id)?;
            let work = resolve_work_area(&host.geometry, areas)?;
            let r = denormalize(&host.geometry, work);
            let pad = (6.0 * work.scale()).round() as i32;
            Some(FenceSpec {
                id: f.id,
                title: f.title.clone(),
                rect: GridRect::new(r.left, r.top, r.right, r.bottom),
                content: GridRect::new(
                    r.left + pad,
                    r.top + (title_dip * work.scale()).round() as i32,
                    r.right - pad,
                    r.bottom - pad,
                ),
                members: pecofence_core::item_order::ordered(
                    f.items
                        .iter()
                        .filter_map(|r| {
                            config
                                .items
                                .get(&r.item_id)
                                .filter(|i| i.orphaned_since.is_none())
                                .map(|i| (Some(r), i))
                        })
                        .collect(),
                    &f.view,
                )
                .into_iter()
                .filter_map(|i| i.path().map(str::to_owned))
                .collect(),
                collapsed: host.rolled_up || layout.active_tab_of(host_id) != f.id,
                scroll_row: 0,
                moving: false,
                flow: config.settings.item_flow,
                auto_arrange: config.settings.auto_arrange_fences,
                composited: false,
            })
        })
        .collect()
}

struct Target {
    name: String,
    point: GridPoint,
    state: ItemState,
    owner: Owner,
    slot: u32,
    fence_position: Option<FencePosition>,
}

/// The coordinate frame the census belongs to. GUI work areas and its display revision come
/// from one UI snapshot; CLI callers bind the origin before enumerating.
pub struct PlacementFrame<'a> {
    pub areas: Option<&'a [WorkArea]>,
    pub origin: GridPoint,
    pub still_current: &'a dyn Fn() -> bool,
}

impl PlacementFrame<'_> {
    pub fn validate_view(&self, view: &DesktopView) -> Result<(), String> {
        let mut origin = POINT::default();
        // SAFETY: local out-pointer; a failed HWND query is not a valid zero origin.
        if !unsafe { crate::bindings::ClientToScreen(view.list_view(), &mut origin) }.as_bool() {
            return Err("cannot read desktop client origin for placement".into());
        }
        self.validate(GridPoint::new(origin.x, origin.y))
    }

    /// Carry this frame through PIDL resolution to the last check before the native write.
    pub fn place_items(
        &self,
        view: &DesktopView,
        targets: &[(String, POINT)],
        items: &[DesktopItem],
        verify: bool,
    ) -> PlaceReport {
        let current = || self.validate_view(view).is_ok();
        if verify {
            view.place_from_items_checked(targets, items, &current)
        } else {
            view.place_from_items_fast_checked(targets, items, &current)
        }
    }
    fn validate(&self, origin: GridPoint) -> Result<(), String> {
        if origin != self.origin || !(self.still_current)() {
            return Err("desktop coordinate frame changed; a fresh census is required".into());
        }
        Ok(())
    }
}

/// Read, plan, journal, write only drift, then confirm each written position from Explorer.
pub fn reconcile(
    view: &DesktopView,
    fences: &[FenceSpec],
    ledger: &mut Ledger,
    ledger_path: &Path,
    apply: bool,
    park: bool,
    live_session: bool,
    desktop_flow: Option<ItemFlow>,
) -> Result<Value, String> {
    let origin = view.client_to_screen(POINT::default());
    let current = || true;
    let frame = PlacementFrame { areas: None, origin: GridPoint::new(origin.x, origin.y), still_current: &current };
    let mut items = view.items().map_err(|e| e.to_string())?;
    reconcile_items(
        view,
        &mut items,
        fences,
        ledger,
        ledger_path,
        apply,
        park,
        live_session,
        true,
        true,
        &frame,
        desktop_flow,
        true,
        None,
    )
}

/// The GUI shares one enumeration with rename detection and keeps confirmed positions while
/// a title drag is in progress. A full enumeration resumes as soon as the drag ends.
///
/// `verify` reads positions back after the write. `census` is set when `items` is a fresh
/// enumeration: only then may a missing name be marked gone or an outsider be relocated.
/// `persist_journal` may be false only for scrolling an already-journaled fence; the caller
/// must flush its updated ledger after the scroll burst. Recovery keeps the original owners
/// and locations recorded before the burst, including for icons moved off screen meanwhile.
pub fn reconcile_items(
    view: &DesktopView,
    items: &mut [DesktopItem],
    fences: &[FenceSpec],
    ledger: &mut Ledger,
    ledger_path: &Path,
    apply: bool,
    park: bool,
    live_session: bool,
    verify: bool,
    census: bool,
    frame: &PlacementFrame<'_>,
    desktop_flow: Option<ItemFlow>,
    persist_journal: bool,
    scroll_motion: Option<ScrollMotion<'_>>,
) -> Result<Value, String> {
    let reconcile_started = std::time::Instant::now();
    let positions: HashMap<_, _> = items
        .iter()
        .map(|i| (i.key(), GridPoint::new(i.position.x, i.position.y)))
        .collect();
    let origin = view.client_to_screen(POINT::default());
    let check_frame = || frame.validate_view(view);
    frame.validate(GridPoint::new(origin.x, origin.y))?;
    let screen = crate::desktop_view::virtual_screen();
    let screen = GridRect::new(
        screen.left - origin.x,
        screen.top - origin.y,
        screen.right - origin.x,
        screen.bottom - origin.y,
    );
    let grid = view.grid().map_err(|e| e.to_string())?;
    let client = |r: GridRect| {
        GridRect::new(
            r.left - origin.x,
            r.top - origin.y,
            r.right - origin.x,
            r.bottom - origin.y,
        )
    };
    // Membership is collected before planning any fence. Another fence's old positions must
    // never become obstacles just because it appears later in configuration order.
    let members: HashSet<_> = fences
        .iter()
        .flat_map(|f| f.members.iter())
        .map(|name| ItemKey::from_parsing(name))
        .filter(|key| !key.is_namespace() && positions.contains_key(key.as_str()))
        .map(|key| key.as_str().to_owned())
        .collect();
    let rects: Vec<_> = fences.iter().map(|f| client(f.rect)).collect();
    let work_areas = std::cell::LazyCell::new(|| match frame.areas {
        Some(areas) => std::borrow::Cow::Borrowed(areas),
        None => std::borrow::Cow::Owned(crate::monitors::work_areas()),
    });
    let display = std::cell::LazyCell::new(|| DisplayStamp::from_work_areas(&work_areas));
    let desktop_areas = std::cell::LazyCell::new(|| {
        work_areas.iter().map(|area| client(
            GridRect::new(area.left, area.top, area.right, area.bottom)
        )).collect::<Vec<_>>()
    });
    let desktop_layout = if let Some(flow) = desktop_flow.filter(|_| !fences.iter().any(|f| f.moving)) {
        let loose: Vec<_> = items.iter().filter(|item| !members.contains(&item.key()))
            .map(|item| (item.parsing.clone(), GridPoint::new(item.position.x, item.position.y))).collect();
        pecofence_core::native_scope::arrange_desktop_icons(grid.with_flow(flow), &desktop_areas, &rects, &loose)
    } else { Vec::new() };
    let desktop_points: HashMap<_, _> = desktop_layout.iter()
        .map(|(name, point)| (ItemKey::from_parsing(name).as_str().to_owned(), *point)).collect();
    let obstacles: Vec<_> = positions
        .iter()
        .filter(|(key, _)| !members.contains(*key))
        .map(|(key, point)| desktop_points.get(key).copied().unwrap_or(*point))
        .collect();
    let mut planned_members = HashSet::new();
    let mut targets = Vec::new();
    let mut reports = Vec::new();
    let mut park_base = 0;
    // Animated scrolling draws every member from its cell in the unscrolled layout, so a jump
    // of more rows than the fence shows still passes through the rows in between.
    let want_virtual = scroll_motion.is_some();
    let mut virtual_cells: HashMap<String, GridPoint> = HashMap::new();
    for f in fences {
        let names: Vec<_> = f
            .members
            .iter()
            .filter(|name| {
                let key = ItemKey::from_parsing(name);
                members.contains(key.as_str()) && planned_members.insert(key.as_str().to_owned())
            })
            .cloned()
            .collect();
        let content = client(f.content);
        // The fence's own fill order; the parking grid is order independent.
        let grid = grid.with_flow(f.flow);
        let input = f.plan_input(content, names);
        let offsets: HashMap<String, GridPoint> = if f.auto_arrange { HashMap::new() } else {
            input.members.iter().filter_map(|name| {
                let saved = ledger.entry(&ItemKey::from_parsing(name))?.fence_position?;
                (saved.fence == f.id).then(|| (name.clone(), saved.offset))
            }).collect()
        };
        let plan = if f.auto_arrange {
            plan_fence(&input, &grid, screen, park_base)
        } else {
            plan_manual_fence(&input, &grid, screen, park_base, &offsets)
        };
        // Row flow translates whole rows, so the same planner on a content area tall enough for
        // every member, at row 0, gives each member's unscrolled cell.
        if want_virtual && !f.collapsed && !f.composited && f.flow == ItemFlow::Row && grid.fit(content).0 > 0 {
            let rows = (input.members.len() as u32).div_ceil(grid.fit(content).0) + f.scroll_row + 1;
            let mut tall = input.clone();
            tall.scroll_row = 0;
            tall.content.bottom = content.bottom.saturating_add((rows as i32).saturating_mul(grid.cell[1]));
            let unscrolled = if f.auto_arrange {
                plan_fence(&tall, &grid, screen, park_base)
            } else {
                plan_manual_fence(&tall, &grid, screen, park_base, &offsets)
            };
            virtual_cells.extend(unscrolled.placements.into_iter()
                .map(|(name, point)| (ItemKey::from_parsing(&name).as_str().to_owned(), point)));
        }
        park_base += plan.parked.len() as u32;
        reports.push(json!({"fence": f.title, "id": f.id.to_string(), "rect": f.rect, "content": f.content,
            "members": f.members.len(), "capacity": plan.capacity, "placements": plan.placements.len(),
            "overflow": plan.parked.len(), "rolled_up": f.collapsed}));
        // During a title drag keep every member's cell: collision-based reflow waits for drop.
        let placed = if f.moving || !f.auto_arrange {
            plan.placements
        } else {
            pecofence_core::native_scope::avoid_desktop_items(
                &plan.placements,
                content,
                grid,
                &obstacles,
            )
            .0
        };
        for (slot, (name, point)) in placed.into_iter().enumerate() {
            targets.push(Target {
                name,
                point,
                state: ItemState::InFence {
                    fence: f.id,
                    slot: slot as u32,
                },
                owner: Owner::Fence(f.id),
                slot: slot as u32,
                fence_position: Some(FencePosition {
                    fence: f.id,
                    offset: GridPoint::new(point.x - content.left,
                        point.y - content.top + f.scroll_row as i32 * grid.cell[1]),
                }),
            });
        }
        if park {
            for (name, point) in plan.parked {
                targets.push(Target {
                    name,
                    point,
                    state: ItemState::Parked {
                        reason: if f.collapsed || f.composited {
                            ParkReason::Collapsed
                        } else {
                            ParkReason::Overflow
                        },
                        point,
                    },
                    owner: Owner::Fence(f.id),
                    slot: 0,
                    fence_position: None,
                });
            }
        }
    }
    let mut occupied: Vec<_> = positions
        .values()
        .copied()
        .chain(targets.iter().map(|t| t.point))
        .collect();
    if !fences.iter().any(|f| f.moving || !f.auto_arrange) {
        let visible: Vec<_> = targets
            .iter()
            .filter(|t| screen.contains(t.point))
            .map(|t| t.point)
            .collect();
        for (i, point) in visible.iter().enumerate() {
            if visible[..i].iter().any(|p| {
                (i64::from(p.x) - i64::from(point.x)).abs() < 60
                    && (i64::from(p.y) - i64::from(point.y)).abs() < 60
            }) {
                return Err(
                    "fence cells overlap; separate the fence rectangles before placing icons"
                        .into(),
                );
            }
        }
    }
    let mut outsiders = 0;
    let mut arranged = HashSet::new();
        for (name, point) in desktop_layout {
            arranged.insert(ItemKey::from_parsing(&name).as_str().to_owned());
            occupied.push(point);
            targets.push(Target { name, point, state: ItemState::OnDesktop,
                owner: Owner::Desktop, slot: 0, fence_position: None });
            outsiders += 1;
        }
    // Releasing a removed/disabled fence is also needed on a cached tab pass.
    for item in items.iter() {
        if members.contains(&item.key()) || arranged.contains(&item.key()) {
            continue;
        }
        let released = ledger
            .entry(&ItemKey::from_parsing(&item.parsing))
            .is_some_and(|e| e.state.is_parked() || e.state.needs_restore());
        if !released {
            continue;
        }
        let Some(free) = grid
            .first_free_in_areas(&desktop_areas, &rects, &occupied)
            .or_else(|| grid.first_free_in_areas(&desktop_areas, &[], &occupied))
        else {
            // Crowded desktop: skip relocating this loose icon instead of aborting the entire
            // fence parking pass (which would leave all fenced icons stacked on the desktop).
            continue;
        };
        occupied.push(free);
        targets.push(Target {
            name: item.parsing.clone(),
            point: free,
            state: ItemState::OnDesktop,
            owner: Owner::Desktop,
            slot: 0,
            fence_position: None,
        });
        outsiders += 1;
    }
    let drift: Vec<_> = targets
        .iter()
        .filter(|t| positions.get(ItemKey::from_parsing(&t.name).as_str()) != Some(&t.point))
        .collect();
    let details: Vec<_> = drift
        .iter()
        .map(|t| {
            json!({"parsing": t.name, "wanted": t.point,
        "now": positions.get(ItemKey::from_parsing(&t.name).as_str())})
        })
        .collect();
    let mut written = json!({"applied": false, "hint": "add --apply to write the positions"});
    if apply {
        check_frame()?;
        let mut changed = ledger.session.clean_shutdown;
        ledger.session.clean_shutdown = false;
        let targeted: HashSet<_> = targets
            .iter()
            .map(|t| ItemKey::from_parsing(&t.name))
            .collect();
        for entry in &mut ledger.entries {
            if !positions.contains_key(entry.key.as_str()) {
                if census && entry.state != ItemState::Gone {
                    entry.state = ItemState::Gone;
                    changed = true;
                }
            } else if !members.contains(entry.key.as_str())
                && !targeted.contains(&entry.key)
                && (entry.owner != Owner::Desktop || entry.state != ItemState::OnDesktop)
            {
                entry.owner = Owner::Desktop;
                entry.state = ItemState::OnDesktop;
                changed = true;
            }
        }
        // Journal before a positional write; an unchanged pass neither touches entries nor fsyncs.
        for t in &targets {
            let key = ItemKey::from_parsing(&t.name);
            let moving = positions.get(key.as_str()) != Some(&t.point);
            let state = if moving {
                match &t.state {
                    ItemState::Parked { reason, point } => ItemState::Parking {
                        reason: *reason,
                        point: *point,
                    },
                    ItemState::InFence { fence, slot } => ItemState::Placing {
                        fence: *fence,
                        slot: *slot,
                    },
                    _ => ItemState::Restoring {
                        target: pecofence_core::ownership::RestoreTarget::Point(t.point),
                    },
                }
            } else {
                t.state.clone()
            };
            let may_capture = ledger.entry(&key).is_none_or(|entry| {
                entry.original_location.is_none() && entry.owner == Owner::Desktop
                    && entry.state == ItemState::OnDesktop
            });
            let original_location = if may_capture {
                positions.get(key.as_str()).and_then(|point| DesktopPosition::capture_client(
                    *point, GridPoint::new(origin.x, origin.y), &display,
                ))
            } else { None };
            let restore_location = if matches!(&state, ItemState::Restoring { .. }) {
                DesktopPosition::capture_client(t.point, GridPoint::new(origin.x, origin.y), &display)
            } else { None };
            if original_location.is_none() && ledger.entry(&key).is_some_and(|e| {
                e.original.is_some() && e.owner == t.owner && e.order == t.slot && e.state == state
                    && t.fence_position.is_none_or(|p| e.fence_position == Some(p))
                    && e.restore_location == restore_location
            }) {
                continue;
            }
            let entry = ledger.observe(&t.name, "");
            if entry.file_id.is_none() {
                entry.file_id = crate::item_identity::file_id(&t.name);
            }
            if entry.original.is_none() {
                entry.original = positions.get(key.as_str()).copied();
            }
            if let Some(location) = original_location {
                entry.original_location = Some(location);
            }
            entry.owner = t.owner.clone();
            entry.order = t.slot;
            if let Some(position) = t.fence_position {
                entry.fence_position = Some(position);
            }
            entry.state = state;
            entry.restore_location = restore_location;
            changed = true;
        }
        check_frame()?;
        if changed && persist_journal {
            ledger.save(ledger_path).map_err(|e| e.to_string())?;
        }
        let parking: HashSet<_> = targets
            .iter()
            .filter(|t| t.state.is_parked() && (persist_journal
                || positions.get(ItemKey::from_parsing(&t.name).as_str()) != Some(&t.point)))
            .map(|t| ItemKey::from_parsing(&t.name).as_str().to_owned())
            .collect();
        check_frame()?;
        let plan_us = reconcile_started.elapsed().as_micros() as u64;
        let select_started = std::time::Instant::now();
        view.deselect_items(items, &parking);
        let select_us = select_started.elapsed().as_micros() as u64;
        let batch: Vec<_> = drift
            .iter()
            .map(|t| {
                (
                    t.name.clone(),
                    POINT {
                        x: t.point.x,
                        y: t.point.y,
                    },
                )
            })
            .collect();
        check_frame()?;
        let (result, motion_stats) = if let Some(motion) = scroll_motion {
            let (result, stats) = scroll::place(view, items, &targets, &positions, &virtual_cells,
                fences, grid, frame, motion)?;
            (result, Some(stats))
        } else {
            (frame.place_items(view, &batch, items, verify), None)
        };
        if let Some(error) = result.error {
            return Err(error);
        }
        check_frame()?;
        let applied: HashMap<_, _> = result
            .applied
            .iter()
            .map(|(name, point, _)| (ItemKey::from_parsing(name).as_str().to_owned(), *point))
            .collect();
        for item in items.iter_mut() {
            if let Some(point) = applied.get(&item.key()) {
                item.position = *point;
            }
        }
        let after: HashMap<_, _> = items
            .iter()
            .map(|item| (item.key(), item.position))
            .collect();
        changed = false;
        let mut unconfirmed_parked = 0usize;
        for t in &targets {
            let key = ItemKey::from_parsing(&t.name);
            let confirmed = after.get(key.as_str())
                == Some(&POINT {
                    x: t.point.x,
                    y: t.point.y,
                });
            if confirmed {
                if let Some(entry) = ledger.entry_mut(&key)
                    && entry.state != t.state
                {
                    entry.state = t.state.clone();
                    entry.restore_location = None;
                    changed = true;
                }
            } else if t.state.is_parked() {
                unconfirmed_parked += 1;
            }
        }
        if !live_session && ledger.possibly_hidden().is_empty() {
            ledger.mark_clean_shutdown();
            changed = true;
        }
        if changed && persist_journal {
            ledger.save(ledger_path).map_err(|e| e.to_string())?;
        }
        written = json!({"requested": batch.len(), "applied": result.applied.iter().filter(|(_, _, ok)| *ok).count(),
            "missing": result.missing.len(), "unconfirmed_parked": unconfirmed_parked,
            "ledger": ledger_path, "ledger_saved": persist_journal,
            "animation_frames": motion_stats.as_ref().map_or(0, |s| s.frames),
            "animation_writes": motion_stats.as_ref().map_or(0, |s| s.writes),
            "animation_interrupted": motion_stats.as_ref().is_some_and(|s| s.interrupted),
            "stale_identity": motion_stats.as_ref().is_some_and(|s| s.stale_identity),
            "plan_us": plan_us, "select_us": select_us,
            "motion": motion_stats.as_ref().map(MotionStats::to_json)});
    }
    Ok(
        json!({"spacing": {"x": grid.cell[0], "y": grid.cell[1]}, "item_offset": grid.item_offset,
        "fences": reports, "outsiders_moved": outsiders, "drift": {"items": details.len(), "planned": targets.len(), "detail": details}, "write": written}),
    )
}

#[derive(Debug)]
pub struct ParkingError {
    message: String,
    pub disconnected: bool,
}

#[cfg(test)]
mod frame_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_placement_frame_rejects_a_new_origin_or_invalidated_revision() {
        let active = Cell::new(true);
        let current = || active.get();
        let origin = GridPoint::new(-1920, -1080);
        let frame = PlacementFrame { areas: None, origin, still_current: &current };
        assert!(frame.validate(origin).is_ok());
        assert!(frame.validate(GridPoint::default()).is_err());
        active.set(false);
        assert!(frame.validate(origin).is_err());
    }
}

impl std::fmt::Display for ParkingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<windows_core::Error> for ParkingError {
    fn from(error: windows_core::Error) -> Self {
        Self {
            message: format!("{:#x}: {error}", error.code().0 as u32),
            disconnected: crate::desktop_view::connection_lost(error.code().0),
        }
    }
}

fn check_parking_frame(frame: &PlacementFrame<'_>, view: &DesktopView) -> Result<(), ParkingError> {
    frame.validate_view(view).map_err(|message| ParkingError { message, disconnected: false })
}

/// During a drag, preserve visible positions and only repair previously journalled parking.
pub fn maintain_parked(
    view: &DesktopView,
    ledger: &Ledger,
    items: &mut Vec<DesktopItem>,
    frame: &PlacementFrame<'_>,
) -> Result<usize, ParkingError> {
    let keys: HashSet<_> = ledger
        .entries
        .iter()
        .filter(|entry| entry.owner.fence().is_some() && entry.state.is_parked())
        .map(|entry| entry.key.as_str().to_owned())
        .collect();
    if keys.is_empty() {
        return Ok(0);
    }
    check_parking_frame(frame, view)?;
    if !view.refresh_cached_positions(items, &keys)? {
        return Err(ParkingError { message: "parked check needs a fresh desktop census".into(), disconnected: false });
    }
    check_parking_frame(frame, view)?;
    let positions = items
        .iter()
        .filter(|item| keys.contains(&item.key()))
        .map(|item| (item.key(), GridPoint::new(item.position.x, item.position.y)))
        .collect();
    let corrections = pecofence_core::native_scope::parked_corrections(ledger, &positions);
    if corrections.is_empty() {
        return Ok(0);
    }
    let batch: Vec<_> = corrections
        .into_iter()
        .map(|(name, point)| {
            (
                name,
                POINT {
                    x: point.x,
                    y: point.y,
                },
            )
        })
        .collect();
    view.deselect_items(items, &keys);
    let result = frame.place_items(view, &batch, items, false);
    if let Some(error) = result.error {
        return Err(ParkingError {
            message: error,
            disconnected: result.hresult.is_some_and(crate::desktop_view::connection_lost),
        });
    }
    check_parking_frame(frame, view)?;
    for (name, position, _) in &result.applied {
        let key = ItemKey::from_parsing(name);
        if let Some(item) = items.iter_mut().find(|item| item.key() == key.as_str()) {
            item.position = *position;
        }
    }
    if !result.missing.is_empty()
        || result.applied.len() != batch.len()
        || result.applied.iter().any(|(_, _, ok)| !ok)
    {
        return Err(ParkingError {
            message: "Explorer did not confirm the hidden member positions during drag".into(),
            disconnected: false,
        });
    }
    Ok(result.applied.len())
}

/// The parked points the ledger wants its fence-owned members to occupy.
fn parked_targets(ledger: &Ledger) -> Vec<(String, POINT)> {
    ledger
        .entries
        .iter()
        .filter_map(|entry| {
            entry.owner.fence()?;
            match entry.state {
                ItemState::Parked { point, .. } | ItemState::Parking { point, .. } => {
                    Some((
                        entry.parsing.clone(),
                        POINT {
                            x: point.x,
                            y: point.y,
                        },
                    ))
                }
                _ => None,
            }
        })
        .collect()
}

fn parked_keys(ledger: &Ledger) -> HashSet<String> {
    ledger
        .entries
        .iter()
        .filter(|entry| entry.owner.fence().is_some() && entry.state.is_parked())
        .map(|entry| entry.key.as_str().to_owned())
        .collect()
}

/// While the icon list is not painting, write every parked point unconditionally. The stale
/// coordinates after Explorer's layout normalisation are exactly what this write repairs, so a
/// position read would only add a round trip. A changed item count yields to the next census.
pub fn maintain_parked_write_only(
    view: &DesktopView,
    ledger: &Ledger,
    items: &mut Vec<DesktopItem>,
    frame: &PlacementFrame<'_>,
) -> Result<usize, ParkingError> {
    let targets = parked_targets(ledger);
    if targets.is_empty() {
        return Ok(0);
    }
    check_parking_frame(frame, view)?;
    let count = view.item_count().map_err(ParkingError::from)? as usize;
    // Refresh rebuilds the view through an empty count. Replacing the snapshot then would
    // forget every icon and the next census would mark the ledger Gone.
    if count == 0 {
        return Ok(0);
    }
    if items.len() != count {
        return Err(ParkingError { message: "parking write needs a fresh desktop census".into(), disconnected: false });
    }
    let keys: HashSet<_> = targets
        .iter()
        .map(|(name, _)| ItemKey::from_parsing(name).as_str().to_owned())
        .collect();
    view.deselect_items(items, &keys);
    let result = frame.place_items(view, &targets, items, false);
    if let Some(error) = result.error {
        return Err(ParkingError {
            message: error,
            disconnected: result.hresult.is_some_and(crate::desktop_view::connection_lost),
        });
    }
    check_parking_frame(frame, view)?;
    for (name, position, _) in &result.applied {
        let key = ItemKey::from_parsing(name);
        if let Some(item) = items.iter_mut().find(|item| item.key() == key.as_str()) {
            item.position = *position;
        }
    }
    if !result.missing.is_empty() || result.applied.len() != targets.len() {
        return Err(ParkingError {
            message: "Explorer did not accept every parked position".into(),
            disconnected: false,
        });
    }
    if result.applied.len() > 12 {
        view.invalidate_all();
    } else {
        view.invalidate_clamp_band();
    }
    Ok(result.applied.len())
}

/// True when every fence-owned parked member currently sits on its journalled point. Used before
/// the redraw guard is released, so the user never sees a half-repaired layout.
pub fn parked_verified(
    view: &DesktopView,
    ledger: &Ledger,
    items: &mut Vec<DesktopItem>,
) -> Result<bool, ParkingError> {
    let keys = parked_keys(ledger);
    if keys.is_empty() {
        return Ok(true);
    }
    view.refresh_positions(items, &keys)?;
    let positions = items
        .iter()
        .filter(|item| keys.contains(&item.key()))
        .map(|item| (item.key(), GridPoint::new(item.position.x, item.position.y)))
        .collect();
    Ok(pecofence_core::native_scope::parked_corrections(ledger, &positions).is_empty())
}

/// One icon moved through the list view: the census index that addresses it, the id list that
/// proves the index still does, and the point it goes to.
#[derive(Clone, Debug)]
pub struct ListMove {
    pub index: i32,
    pub point: POINT,
    pidl: ChildPidl,
}

/// Where each fence-owned parked member sits in the census, and its parked point. None when the
/// census misses one of them: only a new census can address it.
fn parked_census(ledger: &Ledger, items: &[DesktopItem]) -> Option<Vec<(usize, POINT)>> {
    let at: HashMap<String, usize> = items.iter().enumerate().map(|(at, item)| (item.key(), at)).collect();
    parked_targets(ledger)
        .into_iter()
        .map(|(name, point)| Some((*at.get(ItemKey::from_parsing(&name).as_str())?, point)))
        .collect()
}

/// Every fence-owned parked member as a list-view move, from the census that holds its index and
/// id list. None when the census misses one of them.
pub fn parked_moves(ledger: &Ledger, items: &[DesktopItem]) -> Option<Vec<ListMove>> {
    parked_census(ledger, items)?
        .into_iter()
        .map(|(at, point)| {
            let item = &items[at];
            Some(ListMove { index: item.index, point, pidl: item.pidl.clone()? })
        })
        .collect()
}

/// Whether every move's index still holds its member: a posted move names an index, not an icon.
pub fn parked_indices_hold(view: &DesktopView, moves: &[ListMove]) -> Result<bool, ParkingError> {
    let pairs: Vec<(i32, &ChildPidl)> = moves.iter().map(|m| (m.index, &m.pidl)).collect();
    Ok(view.list_indices_match(&pairs)?)
}

/// Whether any of these members has left its parked point. Explorer's drop layout moves every
/// off-screen icon into free cells at once, so a couple of members stand for all of them.
pub fn parked_displaced(view: &DesktopView, sentinels: &[ListMove]) -> Result<bool, ParkingError> {
    let pidls: Vec<&ChildPidl> = sentinels.iter().map(|m| &m.pidl).collect();
    let now = view.pidl_positions(&pidls)?;
    Ok(now.iter().zip(sentinels).any(|(point, m)| point.x != m.point.x || point.y != m.point.y))
}

/// Puts parked members back through the list view: posted LVM_SETITEMPOSITION, which the list
/// shows on its next paint. IFolderView::SelectAndPositionItems holds the list's painting for
/// ~250 ms after every call, so whatever a drop layout had drawn stayed on screen for as long as
/// such repairs kept coming (measured 330–535 ms, against 17 ms after a list move). The caller
/// has checked the indices. False when a point does not fit 16 bits or a post failed.
pub fn post_parked(view: &DesktopView, moves: &[ListMove]) -> bool {
    let targets: Vec<(i32, POINT)> = moves.iter().map(|m| (m.index, m.point)).collect();
    view.post_list_positions(&targets)
}

/// Puts parked members back when Explorer moved them on screen: reads two of them, and only then
/// checks every index and posts the moves. Some(0) while they are still parked, None when the
/// indices no longer address the members (a new census is required).
pub fn repark_listed(
    view: &DesktopView,
    moves: &[ListMove],
    sentinels: &[ListMove],
    frame: &PlacementFrame<'_>,
) -> Result<Option<usize>, ParkingError> {
    if moves.is_empty() {
        return Ok(Some(0));
    }
    check_parking_frame(frame, view)?;
    if !parked_displaced(view, sentinels)? {
        return Ok(Some(0));
    }
    if !parked_indices_hold(view, moves)? {
        return Ok(None);
    }
    check_parking_frame(frame, view)?;
    if !post_parked(view, moves) {
        return Err(ParkingError { message: "the parked list moves were not posted".into(), disconnected: false });
    }
    if moves.len() > 12 {
        view.invalidate_all();
    } else {
        view.invalidate_clamp_band();
    }
    Ok(Some(moves.len()))
}

/// Moves visible icons through the list view, shown on the list's next paint, and confirms them
/// from Explorer. Ok(false) when an index no longer holds its icon, a point does not fit or
/// Explorer did not apply the move: the caller then writes through IFolderView.
pub fn move_listed(view: &DesktopView, targets: &[(String, POINT)], items: &mut [DesktopItem]) -> Result<bool, ParkingError> {
    move_listed_checked(view, targets, items, || true)
}

pub fn move_listed_checked(
    view: &DesktopView,
    targets: &[(String, POINT)],
    items: &mut [DesktopItem],
    current: impl Fn() -> bool,
) -> Result<bool, ParkingError> {
    let mut moves = Vec::with_capacity(targets.len());
    for (name, point) in targets {
        let key = ItemKey::from_parsing(name);
        let Some(item) = items.iter().find(|item| item.key() == key.as_str()) else { return Ok(false) };
        let Some(pidl) = item.pidl.clone() else { return Ok(false) };
        moves.push(ListMove { index: item.index, point: *point, pidl });
    }
    if moves.is_empty() { return Ok(true); }
    if !parked_indices_hold(view, &moves)? || !current() || !post_parked(view, &moves) {
        return Ok(false);
    }
    // The read is answered after the posted moves: Explorer handles its messages in order.
    let pidls: Vec<&ChildPidl> = moves.iter().map(|m| &m.pidl).collect();
    let now = view.pidl_positions(&pidls)?;
    if now.iter().zip(&moves).any(|(point, m)| point.x != m.point.x || point.y != m.point.y) {
        return Ok(false);
    }
    for m in &moves {
        if let Some(item) = items.iter_mut().find(|item| item.index == m.index) { item.position = m.point; }
    }
    Ok(true)
}

#[cfg(test)]
mod parked_list_tests {
    use super::*;
    use pecofence_core::model::FenceId;

    #[test]
    fn composited_fences_park_originals_without_changing_membership() {
        let area = GridRect::new(0, 40, 349, 481);
        let mut fence = FenceSpec {
            id: FenceId::from_u128(1), title: "programs".into(), rect: area, content: area,
            members: (0..42).map(|i| format!("member-{i}.lnk")).collect(),
            collapsed: false, scroll_row: 0, moving: false,
            flow: ItemFlow::Row, auto_arrange: true, composited: true,
        };
        let grid = pecofence_core::grid::Grid::new(101, 109).with_flow(ItemFlow::Row);
        let screen = GridRect::new(0, 0, 2560, 1440);
        for scroll_row in [0, 1, 7] {
            fence.scroll_row = scroll_row;
            let input = fence.plan_input(area, fence.members.clone());
            let plan = plan_fence(&input, &grid, screen, 0);
            assert!(plan.placements.is_empty());
            assert_eq!(plan.parked.len(), 42);
            assert!(plan.parked.iter().all(|(_, point)| !screen.contains(*point)));
            assert_eq!(input.members, fence.members);
        }
        fence.composited = false;
        let plan = plan_fence(&fence.plan_input(area, fence.members.clone()), &grid, screen, 0);
        assert!(!plan.placements.is_empty(), "native placement is still available");
    }

    fn item(parsing: &str, index: i32) -> DesktopItem {
        DesktopItem { parsing: parsing.into(), position: POINT { x: 0, y: 0 }, index, pidl: None }
    }

    fn park(ledger: &mut Ledger, parsing: &str, x: i32, y: i32) {
        let entry = ledger.observe(parsing, "");
        entry.owner = Owner::Fence(FenceId::from_u128(1));
        entry.state = ItemState::Parked { reason: ParkReason::Overflow, point: GridPoint::new(x, y) };
    }

    #[test]
    fn every_fence_owned_parked_member_is_addressed_by_its_census_index() {
        let mut ledger = Ledger::new(1);
        park(&mut ledger, r"C:\Users\sy\Desktop\a.lnk", 20000, 0);
        park(&mut ledger, r"C:\Users\sy\Desktop\b.lnk", 20104, 109);
        // Visible members and bare desktop icons are never moved by a repark.
        ledger.observe(r"C:\Users\sy\Desktop\c.lnk", "").state = ItemState::InFence { fence: FenceId::from_u128(1), slot: 0 };
        let desktop_only = ledger.observe(r"C:\Users\sy\Desktop\d.lnk", "");
        desktop_only.state = ItemState::Parked { reason: ParkReason::QuickHide, point: GridPoint::new(20208, 0) };
        let items = [
            item(r"C:\Users\sy\Desktop\c.lnk", 0),
            item(r"C:\Users\sy\Desktop\B.LNK", 3),
            item(r"C:\Users\sy\Desktop\d.lnk", 4),
            item(r"C:\Users\sy\Desktop\a.lnk", 7),
        ];
        let mut found = parked_census(&ledger, &items).unwrap();
        found.sort_by_key(|(at, _)| *at);
        let found: Vec<_> = found.iter().map(|(at, point)| (items[*at].index, point.x, point.y)).collect();
        assert_eq!(found, vec![(3, 20104, 109), (7, 20000, 0)]);
    }

    #[test]
    fn a_parked_member_the_census_does_not_hold_needs_a_new_census() {
        let mut ledger = Ledger::new(1);
        park(&mut ledger, r"C:\Users\sy\Desktop\a.lnk", 20000, 0);
        park(&mut ledger, r"C:\Users\sy\Desktop\gone.lnk", 20104, 0);
        let items = [item(r"C:\Users\sy\Desktop\a.lnk", 0)];
        assert!(parked_census(&ledger, &items).is_none());
        // Without the census id lists there is nothing to check the indices against either.
        assert!(parked_moves(&ledger, &[item(r"C:\Users\sy\Desktop\a.lnk", 0), item(r"C:\Users\sy\Desktop\gone.lnk", 1)]).is_none());
    }
}
