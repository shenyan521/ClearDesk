//! ClearDesk: independent Android-style large folders; expansion is view-only state.
use super::*;

pub(super) const FOLDER_CAPACITY: usize = 9;

/// Smooth geometry tween for Android large-folder expand / collapse.
pub(super) struct FolderAnim {
    pub(super) left: Tween,
    pub(super) top: Tween,
    pub(super) width: Tween,
    pub(super) height: Tween,
    pub(super) expanded: bool,
}

pub(super) fn folder_direct_count(count: usize) -> usize {
    if count > FOLDER_CAPACITY {
        FOLDER_CAPACITY - 1
    } else {
        count
    }
}

pub(super) fn folder_expanded_rect(rect: RECT, work: RECT, scale: f32) -> RECT {
    let w = ((600.0 * scale) as i32)
        .max(rect.right - rect.left)
        .min(work.right - work.left);
    let h = ((520.0 * scale) as i32)
        .max(rect.bottom - rect.top)
        .min(work.bottom - work.top);
    let left = (rect.left + (rect.right - rect.left - w) / 2).clamp(work.left, work.right - w);
    let top = (rect.top + (rect.bottom - rect.top - h) / 2).clamp(work.top, work.bottom - h);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

pub(super) fn folder_restored_rect(rect: RECT, work: RECT) -> RECT {
    let w = (rect.right - rect.left).min(work.right - work.left);
    let h = (rect.bottom - rect.top).min(work.bottom - work.top);
    let left = rect.left.clamp(work.left, work.right - w);
    let top = rect.top.clamp(work.top, work.bottom - h);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

impl FenceViewState {
    pub(super) fn folder_mode(&self) -> bool {
        self.android_folder && self.layout == ViewLayout::Icons && self.tabs.len() <= 1
    }

    pub(super) fn folder_footer(&self) -> bool {
        self.folder_mode() && !self.rolled_up && self.roll_anim.is_none()
    }

    pub(super) fn folder_preview(&self) -> bool {
        self.folder_footer() && self.folder_restore.is_none() && self.search.is_none()
    }

    pub(super) fn visible_item_count(&self) -> usize {
        if self.folder_preview() {
            folder_direct_count(self.items.len())
        } else {
            self.items.len()
        }
    }

    pub(super) fn folder_title_top_px(&self) -> i32 {
        (self.chrome_panel.size_px().1 - self.title_h_px()).max(0)
    }

    pub(super) fn folder_more_rect(&self) -> Option<CellRect> {
        if self.native_icons {
            return None;
        }
        if !self.folder_preview() || self.items.len() <= FOLDER_CAPACITY {
            return None;
        }
        let (w, _) = self.content_size_px();
        Some(
            self.layout(w as f32 / self.scale())
                .cell(FOLDER_CAPACITY - 1),
        )
    }

    pub(super) fn folder_more_at(&self, x: i32, y: i32) -> bool {
        self.folder_more_rect().is_some_and(|r| {
            r.contains(
                (x - self.content_x) as f32 / self.scale(),
                (y - self.content_y) as f32 / self.scale(),
            )
        })
    }
}

impl FenceWindow {
    pub fn set_android_folder(&self, enabled: bool) {
        let mut v = self.view.borrow_mut();
        if v.android_folder == enabled {
            return;
        }
        v.android_folder = enabled;
        let (w, h) = v.chrome_panel.size_px();
        if let Err(error) = v.layout_panels(w, h).and_then(|_| v.redraw()) {
            tracing::warn!(%error, "large folder presentation failed");
        }
    }

    pub fn folder_resting_rect(&self) -> Option<RECT> {
        self.view.borrow().folder_restore
    }

    /// Never writes Config, changes membership, or moves any file.
    pub fn set_folder_expanded(&self, expanded: bool) -> Result<()> {
        let (rect, previous, animate_start) = {
            let mut v = self.view.borrow_mut();
            if !v.folder_footer() || expanded == v.folder_restore.is_some() {
                return Ok(());
            }
            let current = window::window_rect(v.hwnd);
            let previous = v.folder_restore;
            let rect = if expanded {
                let Some(monitor) = monitors::query(monitors::monitor_from_window(v.hwnd)) else {
                    return Ok(());
                };
                v.folder_restore = Some(current);
                folder_expanded_rect(current, monitor.work_area, v.scale())
            } else {
                let original = v.folder_restore.take().unwrap();
                let original = monitors::query(monitors::monitor_from_window(v.hwnd))
                    .map_or(original, |monitor| {
                        folder_restored_rect(original, monitor.work_area)
                    });
                v.expanded_w_px = original.right - original.left;
                v.expanded_h_px = original.bottom - original.top;
                let direct = folder_direct_count(v.items.len());
                v.selected.retain(|&i| i < direct);
                v.anchor_index = v.anchor_index.filter(|&i| i < direct);
                v.range_anchor = v.range_anchor.filter(|&i| i < direct);
                original
            };
            v.height_anim = None;
            v.scroll_anim = None;
            v.scroll_y = 0.0;
            v.folder_more_hovered = false;
            v.hover = None;
            v.invalidate_layout();
            v.snap_item_motion();
            v.cancel_pending_rename();
            v.hide_tip();
            let animate = v.motion.enabled()
                && desktop::is_visible(v.hwnd)
                && (current.left != rect.left
                    || current.top != rect.top
                    || current.right != rect.right
                    || current.bottom != rect.bottom);
            if animate {
                let now = Instant::now();
                let (dur, curve) = if expanded {
                    (FOLDER_EXPAND_MS, Curve::Expressive)
                } else {
                    (FOLDER_COLLAPSE_MS, Curve::Standard)
                };
                let (cw, ch) = (current.right - current.left, current.bottom - current.top);
                let (tw, th) = (rect.right - rect.left, rect.bottom - rect.top);
                v.folder_anim = Some(FolderAnim {
                    left: v.motion.tween(current.left as f32, rect.left as f32, dur, curve, now),
                    top: v.motion.tween(current.top as f32, rect.top as f32, dur, curve, now),
                    width: v.motion.tween(cw as f32, tw as f32, dur, curve, now),
                    height: v.motion.tween(ch as f32, th as f32, dur, curve, now),
                    expanded,
                });
                // Pre-render the destination content once and pop it in purely on DWM GPU.
                let content_w = (tw - v.content_x).max(1);
                let content_h = (th - v.title_h_px()).max(1);
                let _ = v.content_panel.resize(content_w, content_h);
                v.content_panel
                    .visual
                    .set_offset(v.content_x as f32, 0.0, 0.0);
                if expanded && !v.native_icons {
                    let visible = v.material_opacity() > 0.05;
                    v.jelly.arm_cascade(false, visible);
                } else {
                    v.jelly.reset();
                }
                let _ = v.redraw_content();
                v.motion.set_center(
                    &v.content_panel.visual,
                    content_w as f32 * 0.5,
                    content_h as f32 * 0.5,
                );
                v.motion
                    .set_scale(&v.content_panel.visual, if expanded { 0.92 } else { 1.04 });
                v.content_panel.visual.set_opacity(0.0);
                let _ = v.motion.fade_to(
                    &v.content_panel.visual,
                    1.0,
                    Duration::from_millis(140),
                    Curve::Decelerate,
                );
                let _ = v.motion.scale_to(
                    &v.content_panel.visual,
                    1.0,
                    dur,
                    if expanded {
                        Curve::FluentSpring
                    } else {
                        Curve::Standard
                    },
                );
                v.frames.request();
                (rect, previous, true)
            } else {
                v.folder_anim = None;
                (rect, previous, false)
            }
        };
        if animate_start {
            return Ok(());
        }
        // No view borrow: WM_SIZE re-enters and lays out the new surfaces.
        if let Err(error) = self.window.set_bounds(
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ) {
            self.view.borrow_mut().folder_restore = previous;
            return Err(error);
        }
        let mut v = self.view.borrow_mut();
        v.layout_panels(rect.right - rect.left, rect.bottom - rect.top)?;
        if expanded && let Some(i) = v.anchor_index {
            v.scroll_into_view(i, false);
        }
        v.redraw()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_and_default_fences_are_not_android_folders() {
        let view = pecofence_core::FenceView::default();
        assert!(!view.android_folder);
        let mut legacy = serde_json::to_value(&view).unwrap();
        legacy.as_object_mut().unwrap().remove("androidFolder");
        let restored: pecofence_core::FenceView = serde_json::from_value(legacy).unwrap();
        assert!(!restored.android_folder);
        let android = pecofence_core::FenceView {
            android_folder: true,
            ..view
        };
        let restored: pecofence_core::FenceView =
            serde_json::from_value(serde_json::to_value(android).unwrap()).unwrap();
        assert!(restored.android_folder);
        assert_eq!(restored.layout, ViewLayout::Icons);
    }

    #[test]
    fn preview_keeps_real_entries_and_reserves_more_only_for_overflow() {
        assert_eq!(
            (0..=10).map(folder_direct_count).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 8]
        );
        assert_eq!(folder_direct_count(300), 8);
    }

    #[test]
    fn expansion_stays_on_its_monitor_including_negative_coordinates() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let original = RECT {
            left: -220,
            top: 820,
            right: -20,
            bottom: 1020,
        };
        let expanded = folder_expanded_rect(original, work, 1.5);
        assert_eq!(
            (
                expanded.right - expanded.left,
                expanded.bottom - expanded.top
            ),
            (900, 780)
        );
        assert!(expanded.left >= work.left && expanded.top >= work.top);
        assert!(expanded.right <= work.right && expanded.bottom <= work.bottom);
        let tiny = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 300,
        };
        let expanded = folder_expanded_rect(tiny, tiny, 2.0);
        assert_eq!((expanded.right, expanded.bottom), (400, 300));
    }

    #[test]
    fn resting_rect_scales_with_dpi() {
        let original = RECT {
            left: 100,
            top: 200,
            right: 300,
            bottom: 480,
        };
        let scaled = super::super::scale_physical_rect(original, 1.5);
        assert_eq!(
            (scaled.left, scaled.top, scaled.right, scaled.bottom),
            (100, 200, 400, 620)
        );
    }

    #[test]
    fn dpi_scaling_does_not_scale_virtual_desktop_coordinates() {
        let original = RECT {
            left: -300,
            top: 800,
            right: -100,
            bottom: 1080,
        };
        let scaled = super::super::scale_physical_rect(original, 1.5);
        assert_eq!(
            (scaled.left, scaled.top, scaled.right, scaled.bottom),
            (-300, 800, 0, 1220)
        );
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let restored = folder_restored_rect(scaled, work);
        assert_eq!(
            (restored.left, restored.top, restored.right, restored.bottom),
            (-300, 620, 0, 1040)
        );
        let tiny = RECT {
            left: 0,
            top: 0,
            right: 200,
            bottom: 100,
        };
        let restored = folder_restored_rect(scaled, tiny);
        assert_eq!(
            (restored.left, restored.top, restored.right, restored.bottom),
            (0, 0, 200, 100)
        );
    }
}
