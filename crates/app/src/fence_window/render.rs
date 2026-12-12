//! Everything that rasterises a surface: chrome panel, content grid, rows, backdrop crop, icon / label fitting and per-item fade sampling.

use super::*;

pub(super) fn header_column(c: DetailColumn) -> HeaderColumn {
    match c {
        DetailColumn::Name => HeaderColumn::Name,
        DetailColumn::Date => HeaderColumn::Date,
        DetailColumn::Type => HeaderColumn::Type,
        DetailColumn::Size => HeaderColumn::Size,
    }
}

pub(super) fn sort_column(sort: SortMode) -> Option<HeaderColumn> {
    match sort {
        SortMode::Name => Some(HeaderColumn::Name),
        SortMode::Date => Some(HeaderColumn::Date),
        SortMode::Type => Some(HeaderColumn::Type),
        SortMode::Size => Some(HeaderColumn::Size),
        _ => None,
    }
}

pub(super) fn column_sort(c: DetailColumn) -> SortMode {
    match c {
        DetailColumn::Name => SortMode::Name,
        DetailColumn::Date => SortMode::Date,
        DetailColumn::Type => SortMode::Type,
        DetailColumn::Size => SortMode::Size,
    }
}

/// Title-row things whose state alpha fades (keys of the chrome [`Fades`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ChromeKey {
    /// Title-row reveal (title-on-hover).
    Title,
    /// Title row hovered: row pill + chevron reveal.
    Hover,
    Up,
    Chevron,
    /// Rolled item count.
    Count,
    Tab(usize),
    /// A tab head with files dragged over it (drop-target look).
    TabDrop(usize),
    /// A tab that just joined the strip (merge, re-attach): 1 → 0 is its fade-in remainder,
    /// so the pill draws at alpha `1 - value` (Fluent Fade In, 83 ms linear).
    TabNew(FenceId),
}

/// The selected anchor's unfolded label: `text` is the full name fitted to `MAX_UNFOLD_LINES`
/// at `cell_w`, `lines` how many lines it takes (measured once, when the cache fills).
pub(super) struct UnfoldCache {
    pub(super) id: ItemId,
    pub(super) cell_w: f32,
    pub(super) name: String,
    pub(super) text: String,
    pub(super) lines: u32,
}

/// Applies (or removes) the DWM system backdrop for the chosen material.
pub(super) fn apply_system_backdrop(hwnd: HWND, dark: bool) {
    let _ = dwm::set_system_backdrop(hwnd, dwm::SystemBackdrop::None);
    let _ = dwm::set_immersive_dark_mode(hwnd, dark);
}

pub(super) fn apply_window_shape(hwnd: HWND) {
    let _ = dwm::set_nonclient_rendering(hwnd, false);
    let _ = dwm::set_corner_preference(hwnd, dwm::CornerPreference::DoNotRound);
}

impl FenceViewState {
    /// Alpha applies only to the background, never to the root visual or content.
    pub(super) fn material_opacity(&self) -> f32 {
        self.opacity.clamp(0.0, 1.0)
    }

    pub(super) fn material_foreground(&self) -> Theme {
        if self.is_clear() {
            Theme {
                text_halo: true,
                ..self.theme
            }
        } else {
            self.theme
        }
    }

    /// Drops the per-item fades: the view now shows a different list (tab switch, layout
    /// change), so nothing should cross-fade from the old one.
    pub(super) fn reset_item_fades(&mut self) {
        self.item_hover.clear();
        self.item_sel.clear();
        self.drop_fades.clear();
        self.search_dim.clear();
        self.jelly.reset();
    }

    /// Syncs the per-item hover / selection / drop-target / search-dim fades from the logical
    /// state and samples them: one `(hover, selection, drop_target, item alpha)` per item.
    /// During a Peek search the matches show a lighter selection, the current match the full
    /// one, and the rest fade to `SEARCH_DIM_ALPHA`. Called at the top of every content draw.
    pub(super) fn item_alphas(&mut self, now: Instant) -> Vec<(f32, f32, f32, f32)> {
        let animate = self.motion.enabled();
        let dragging = self.ole_drag;
        for (i, it) in self.items.iter().enumerate() {
            let mut hover = (self.hover == Some(i) && !dragging) as u8 as f32;
            let mut sel = self.selected.contains(&i) as u8 as f32;
            let mut dim = 0.0;
            if let Some(m) = &self.search {
                let hit = m.matches.contains(&it.id);
                sel = if m.current == Some(it.id) {
                    1.0
                } else if hit {
                    SEARCH_MATCH_SELECTION
                } else {
                    0.0
                };
                if hit {
                    hover = 0.0;
                }
                dim = (!hit) as u8 as f32;
            }
            self.item_hover.set(animate, it.id, hover, now);
            self.item_sel.set(animate, it.id, sel, now);
            let drop = (self.drop_item == Some(i)) as u8 as f32;
            self.drop_fades.set(animate, it.id, drop, now);
            self.search_dim.set(animate, it.id, dim, now);
        }
        let out = self
            .items
            .iter()
            .map(|it| {
                let dim = self.search_dim.value(&it.id, now);
                (
                    self.item_hover.value(&it.id, now),
                    self.item_sel.value(&it.id, now),
                    self.drop_fades.value(&it.id, now),
                    1.0 - dim * (1.0 - SEARCH_DIM_ALPHA),
                )
            })
            .collect();
        // Fades that settled at 0 go; ids that left the list were dropped in `replace_items`
        // (no per-draw id set: this runs every frame of a glide).
        self.item_hover.prune(now, |_| true);
        self.item_sel.prune(now, |_| true);
        self.drop_fades.prune(now, |_| true);
        self.search_dim.prune(now, |_| true);
        out
    }

    /// Drops finished layout / icon motion before a content draw (a finished tween sits at its
    /// end value, so nothing changes visually) and folds the caret away once it has faded out.
    pub(super) fn prune_content_motion(&mut self, now: Instant) {
        self.item_motion.retain(|_, m| !m.done(now));
        self.leaving.retain(|l| !l.alpha.is_done(now));
        for item in &mut self.items {
            if item.icon_fade.is_some_and(|t| t.is_done(now)) {
                item.icon_fade = None;
            }
        }
        if self.drop_insert.is_none() && self.caret_alpha.is_done(now) {
            self.caret_shown = None;
        }
    }

    /// Notes whether a content fade / motion is still running after a draw and keeps the frame
    /// clock ticking while it is.
    pub(super) fn note_content_fades(&mut self, now: Instant) {
        self.content_busy = self.item_hover.busy(now)
            || self.item_sel.busy(now)
            || self.header_fades.busy(now)
            || self.drop_fades.busy(now)
            || self.search_dim.busy(now)
            || !self.selection_inactive.is_done(now)
            || !self.drop_inactive.is_done(now)
            || !self.drop_wash.is_done(now)
            || !self.caret_alpha.is_done(now)
            || self.item_motion.values().any(|m| !m.done(now))
            || self.leaving.iter().any(|l| !l.alpha.is_done(now))
            || self.jelly.is_busy()
            || self
                .items
                .iter()
                .any(|i| i.icon_fade.is_some_and(|t| !t.is_done(now)));
        if self.content_busy {
            self.frames.request();
        }
    }

    /// The item drawn with the keyboard focus ring: the Peek search's current match while a
    /// search runs, else the cursor item after keyboard navigation.
    pub(super) fn focus_index(&self) -> Option<usize> {
        match &self.search {
            Some(m) => m
                .current
                .and_then(|id| self.items.iter().position(|it| it.id == id)),
            None => self.focus_visible.then_some(self.anchor_index).flatten(),
        }
    }

    /// Selection colour blend for this draw: the activation cross-fade, pushed towards neutral
    /// grey (1) while a drag from elsewhere hovers the fence (`drop_inactive`, 83 ms) —
    /// Explorer's view is inactive then and only the drop target reads accent.
    pub(super) fn selection_inactive_now(&self, now: Instant) -> f32 {
        // The Peek search's current match reads accent although the search box has the focus.
        if self.search.is_some() {
            return 0.0;
        }
        let base = self.selection_inactive.value_at(now);
        let foreign = self.drop_inactive.value_at(now).clamp(0.0, 1.0);
        base + (1.0 - base) * foreign
    }

    /// Empty-state caption for the fence being shown.
    pub(super) fn empty_text(&self) -> &'static str {
        if self.is_inbox {
            pecofence_core::i18n::text("没有未归类的项目")
        } else if self.drop_hover {
            pecofence_core::i18n::text("松开即可放入")
        } else if self.is_portal && self.portal_missing {
            pecofence_core::i18n::text("找不到此文件夹。")
        } else if self.is_portal {
            pecofence_core::i18n::text("此文件夹为空。")
        } else {
            pecofence_core::i18n::text("将项目拖到此处")
        }
    }

    /// Syncs the title-row fades from the logical state and samples them for this draw.
    pub(super) fn title_state(&mut self, now: Instant) -> TitleState {
        let animate = self.motion.enabled();
        let title_visible = self.title_visible_target();
        let rolled = self.roll_target();
        // Title on hover folds the title row away (the plate starts at the content) and the
        // plate's top edge glides back up with the reveal; 全透明 fades the plate itself.
        let reveal = title_visible as u8 as f32;
        if (self.title_reveal.target() - reveal).abs() > f32::EPSILON {
            let dur = self.anim_dur(motion::FAST);
            self.title_reveal
                .retarget(reveal, dur, Curve::Decelerate, now);
        }
        let plate = self.plate_visible_target() as u8 as f32;
        if (self.plate_reveal.target() - plate).abs() > f32::EPSILON {
            let dur = self.anim_dur(motion::FAST);
            self.plate_reveal.retarget(plate, dur, Curve::Linear, now);
        }
        let plate_top =
            self.theme.title_height * (1.0 - self.title_reveal.value_at(now).clamp(0.0, 1.0));
        let plate_clear = 1.0 - self.plate_reveal.value_at(now).clamp(0.0, 1.0);
        let f = &mut self.chrome_fades;
        f.set(animate, ChromeKey::Title, title_visible as u8 as f32, now);
        f.set(
            animate,
            ChromeKey::Hover,
            self.title_hover as u8 as f32,
            now,
        );
        f.set(animate, ChromeKey::Up, self.up_hovered as u8 as f32, now);
        f.set(
            animate,
            ChromeKey::Chevron,
            self.chevron_hovered as u8 as f32,
            now,
        );
        f.set(animate, ChromeKey::Count, rolled as u8 as f32, now);
        let ntabs = if self.tabs.len() > 1 {
            self.tabs.len()
        } else {
            0
        };
        for i in 0..ntabs {
            f.set(
                animate,
                ChromeKey::Tab(i),
                (self.tab_hover == Some(i)) as u8 as f32,
                now,
            );
            f.set(
                animate,
                ChromeKey::TabDrop(i),
                (self.drop_tab == Some(i)) as u8 as f32,
                now,
            );
        }
        let inside = self.press_inside;
        TitleState {
            title: f.value(&ChromeKey::Title, now),
            outline: (self.mouse_inside
                || self.drop_hover
                || self.merge_hint
                || self.title_renaming
                || self.drop_item.is_some()
                || self.drop_insert.is_some()) as u8 as f32,
            hover: f.value(&ChromeKey::Hover, now),
            up_hover: f.value(&ChromeKey::Up, now),
            up_pressed: self.pressed == Some(PressTarget::Up) && inside,
            chevron_hover: f.value(&ChromeKey::Chevron, now),
            chevron_pressed: self.pressed == Some(PressTarget::Chevron) && inside,
            count: f.value(&ChromeKey::Count, now),
            merge_hint: self.merge_t.value_at(now),
            plate_top,
            plate_clear,
            strip_clip: self.tab_strip_clip(),
        }
    }

    /// Places the title-row fades at their rest values (first draw: nothing fades in).
    pub(super) fn snap_chrome_fades(&mut self) {
        let now = Instant::now();
        let title = self.title_visible_target() as u8 as f32;
        self.chrome_fades.snap(ChromeKey::Title, title, now);
        self.title_reveal = Tween::at(title, now);
        self.plate_reveal = Tween::at(self.plate_visible_target() as u8 as f32, now);
        self.chrome_fades
            .snap(ChromeKey::Count, self.roll_target() as u8 as f32, now);
    }

    /// Draws the chrome (backdrop, tabs or title, rim, chevron).
    pub(super) fn draw_chrome_panel(&mut self) -> Result<()> {
        let now = Instant::now();
        let state = self.title_state(now);
        if self.folder_footer() {
            let chrome = self.chrome.clone();
            let theme = self.material_foreground();
            let scale = self.scale();
            let folder = FolderDraw {
                title: &self.title,
                expanded: self.folder_restore.is_some(),
                opacity: self.material_opacity(),
                state,
                style: self.style,
                up_button: self.deco.up_button,
            };
            let ok = self.chrome_panel.draw(self.dpi, |session, w, h| {
                chrome.draw_folder(session, &theme, scale, w, h, &folder)
            })?;
            self.note_draw_result(ok);
            return Ok(());
        }
        let title = self.title.clone();
        let rolled = self.roll_target();
        // A roll set / cancelled without the animation (reduced motion, retire, external
        // geometry) leaves the progress tween behind: rest it at the settled state.
        if self.roll_anim.is_none()
            && (self.roll_t.target() - self.rolled_up as u8 as f32).abs() > f32::EPSILON
        {
            self.roll_t = Tween::at(self.rolled_up as u8 as f32, now);
        }
        let roll_t = self.roll_t.value_at(now);
        // The count is drawn while it fades out after expanding, not only while rolled.
        let count = (rolled || state.count > 0.0)
            .then(|| pecofence_core::i18n::format("{0} 项", &[format!("{}", self.items.len())]));
        let opacity = self.material_opacity();
        let theme = self.material_foreground();
        let scale = self.scale();
        let chrome = self.chrome.clone();
        let rects = self.tab_rects();
        let xs = self.tab_draw_xs(now);
        let active = self.active_index();
        // A pressed tab counts as dragged only past the drag threshold; a plain click keeps the
        // pressed caption and the SwitchTab pill glide.
        let dragging = self.tab_drag.as_ref().filter(|d| d.moved).map(|d| d.index);
        // A dragged tab carries the active fill itself: no pill glide underneath it.
        if dragging.is_some() {
            self.pill_anim = None;
        }
        // Active pill mid-glide: drawn at the tweened place instead of on the active tab. The
        // glide's end was the tab's rect when it started; once it is done the active tab draws
        // its own fill, so a strip that changed width meanwhile (Peek badges) is not left with
        // the pill at the old place.
        if self
            .pill_anim
            .is_some_and(|(x, w)| x.is_done(now) && w.is_done(now))
        {
            self.pill_anim = None;
        }
        let pill = self
            .pill_anim
            .map(|(x, w)| (x.value_at(now), w.value_at(now)));
        let deco = self.deco;
        let style = FenceStyle {
            title_align: self.behavior.title_align.get(),
            tab_rail: self.rail_w(),
            hide_count_and_chevron: self.behavior.hide_count_and_chevron.get(),
            native_frame: self.native_icons,
            ..self.style
        };
        let pressed_tab = match self.pressed {
            Some(PressTarget::Tab(t)) if self.press_inside => Some(t),
            _ => None,
        };
        let badges: Vec<Option<String>> = self.tabs.iter().map(|t| self.tab_badge(t.id)).collect();
        let tabs: Vec<TabDraw<'_>> = self
            .tabs
            .iter()
            .zip(rects.iter())
            .enumerate()
            .map(|(i, (t, (x, w)))| TabDraw {
                key: t.id.as_u128(),
                x: xs.get(i).copied().unwrap_or(*x),
                w: *w,
                title: &t.title,
                title_size: t.title_size,
                title_color: t.title_color,
                folder_icon: t.folder_icon,
                active: i == active,
                hover: self.chrome_fades.value(&ChromeKey::Tab(i), now),
                pressed: pressed_tab == Some(i),
                color: t.color.map(|c| ColorF::from_rgba8(c[0], c[1], c[2], 0xFF)),
                drop_target: self.chrome_fades.value(&ChromeKey::TabDrop(i), now),
                dragging: dragging == Some(i),
                alpha: (1.0 - self.chrome_fades.value(&ChromeKey::TabNew(t.id), now))
                    * self.tab_search_alpha(t.id),
                badge: badges[i].as_deref(),
            })
            .collect();
        let ok = self.chrome_panel.draw(self.dpi, |session, wd, hd| {
            chrome.draw(
                session,
                &theme,
                scale,
                wd,
                hd,
                &title,
                count.as_deref(),
                rolled,
                roll_t,
                opacity,
                &tabs,
                pill,
                deco,
                state,
                style,
            )
        })?;
        self.note_draw_result(ok);
        let inset = (state.plate_top * scale).round() as i32;
        self.sync_plate_shape(inset, 1.0 - state.plate_clear);
        let ntabs = self.tabs.len();
        self.chrome_fades.prune(now, |k| match k {
            ChromeKey::Tab(i) | ChromeKey::TabDrop(i) => *i < ntabs,
            ChromeKey::TabNew(id) => self.tabs.iter().any(|t| t.id == *id),
            _ => true,
        });
        self.tab_slide.retain(|(_, t)| !t.is_done(now));
        if self.tab_settle.is_some_and(|(_, t)| t.is_done(now)) {
            self.tab_settle = None;
        }
        self.chrome_busy = self.chrome_fades.busy(now)
            || !self.title_reveal.is_done(now)
            || !self.plate_reveal.is_done(now)
            || self.pill_anim.is_some()
            || !self.merge_t.is_done(now)
            || !self.tab_slide.is_empty()
            || self.tab_settle.is_some();
        if self.chrome_busy {
            self.frames.request();
        }
        Ok(())
    }

    /// Lays out the content panel below the title bar (and beside a left tab column) and
    /// resizes both surfaces.
    pub(super) fn layout_panels(&mut self, w: i32, h: i32) -> Result<()> {
        // A content swap still moving would be laid out at the wrong size: settle it first.
        self.finish_content_swap_now();
        // Entrance / exit scales pivot on the window centre (visual units are physical px).
        self.motion
            .set_center(&self.root, w as f32 / 2.0, h as f32 / 2.0);
        self.update_shape_clip(w, h)?;
        self.chrome_panel.resize(w, h)?;
        // A fence collapsed (or collapsing) to its left tab column keeps the width it returns
        // to; the column's width follows the expanded fence.
        if self.folder_restore.is_none()
            && !self.column_collapsed
            && self.roll_anim.as_ref().is_none_or(|a| a.width.is_none())
        {
            self.expanded_w_px = w;
        }
        self.rail_dip = self.measure_rail_w();
        self.content_x = self.rail_px();
        let footer = if self.folder_footer() {
            self.title_h_px()
        } else {
            0
        };
        self.content_y = if footer > 0 { 0 } else { self.head_px() };
        let content_h = (h - self.content_y - footer - self.content_bottom_inset_px()).max(1);
        self.content_panel
            .resize((w - self.content_x).max(1), content_h)?;
        self.content_panel
            .visual
            .set_offset(self.content_x as f32, self.content_y as f32, 0.0);
        self.content_panel
            .visual
            .set_visible(!self.rolled_up || self.peeking || self.roll_anim.is_some());
        Ok(())
    }

    /// The clip must follow every height-animation frame even while content stays frozen. It
    /// starts at the plate top: a title row folded away by title on hover is cut off too (a
    /// Fluent window is otherwise rounded by DWM alone).
    pub(super) fn update_shape_clip(&self, w: i32, h: i32) -> Result<()> {
        window::post_message(self.hwnd, WM_APP_NATIVE_SHAPE, 0, 0);
        let inset = self.plate_inset_px.clamp(0, (h - 1).max(0));
        if !self.native_icons {
            self.motion.clip_rounded_at(
                &self.root,
                inset as f32,
                w as f32,
                (h - inset) as f32,
                self.theme.corner_radius * self.scale(),
            )?;
        } else if inset > 0 {
            self.motion.clip_rounded_at(
                &self.root,
                inset as f32,
                w as f32,
                (h - inset) as f32,
                0.0,
            )?;
        } else {
            self.motion.clear_clip(&self.root)?;
        }
        Ok(())
    }

    /// `label_w` is the width the label must fit: the cell width for icons, the name column's
    /// text width for rows. Changing it drops every fitted label. Icons are asked for the items
    /// `near` the viewport only; the others get theirs when they scroll in (a crowded fence
    /// would otherwise extract every thumbnail at startup).
    pub(super) fn ensure_icons_and_labels(&mut self, label_w: f32, near: impl Fn(usize) -> bool) {
        let icon_px = (self.icon_dip() * self.scale()).round() as u32;
        if (self.label_w - label_w).abs() > 0.5 {
            self.label_w = label_w;
            for item in &mut self.items {
                item.label = None;
            }
            self.unfold_cache = None;
        }
        let details = self.layout == ViewLayout::Details;
        // Explorer's list and details rows show folders without the preview of their contents.
        let rows = self.layout != ViewLayout::Icons;
        let now = Instant::now();
        let mut started = false;
        let mut pending = false;
        let mut icons = self.icons.borrow_mut();
        for (i, item) in self.items.iter_mut().enumerate() {
            if near(i) && item.draw_key.is_empty() {
                let px = if item.icon.is_some() {
                    item.icon_px
                } else {
                    icon_px
                };
                item.draw_key = icons.draw_key(&item.icon_key, px);
            }
            if item.wants_icon(icon_px) && near(i) {
                let icon_only = item.icon_only || (rows && item.is_folder);
                match icons.get(&item.icon_key, &item.path, icon_px, self.dpi, icon_only) {
                    Lookup::Ready(Some(img)) => {
                        item.draw_key = icons.draw_key(&item.icon_key, icon_px);
                        item.icon = Some(img);
                        item.icon_px = icon_px;
                        item.icon_failed = false; // ClearDesk: a successful retry clears failure state.
                        if item.icon_waited {
                            // Delivered by the worker: cross-fade over the loading tile (167 ms
                            // linear); a synchronous cache hit shows at once.
                            item.icon_waited = false;
                            item.icon_fade =
                                Some(
                                    self.motion
                                        .tween(0.0, 1.0, motion::FAST, Curve::Linear, now),
                                );
                            started = true;
                        }
                    }
                    Lookup::Ready(None) => {
                        item.icon_failed = item.icon.is_none();
                    }
                    // Another size's bitmap is the same picture: it stays up, and the sharper
                    // one replaces it without the fade.
                    Lookup::Pending => {
                        item.icon_waited = item.icon.is_none();
                        pending = true;
                    }
                }
            }
            if item.label.is_none() && near(i) {
                item.label = Some(match self.layout {
                    ViewLayout::Icons => pecofence_render::text::fit_lines(
                        &item.name,
                        &self.chrome.label_format(),
                        (label_w - pecofence_render::fence_chrome::ICON_LABEL_SIDE_INSET * 2.0)
                            .max(1.0),
                        self.label_lines as u32,
                    ),
                    _ => pecofence_render::text::fit_width(
                        &item.name,
                        self.chrome.row_format(),
                        label_w,
                    ),
                });
            }
            if details {
                if item.date_label.is_none() {
                    item.date_label = Some(item.date_text());
                }
                if item.type_label.is_none() {
                    item.type_label =
                        Some(fileinfo::type_name(&item.path, item.is_folder).unwrap_or_default());
                }
                if item.size_label.is_none() {
                    item.size_label = Some(item.size_text());
                }
            }
        }
        drop(icons);
        self.icons_pending = pending;
        if started {
            self.frames.request();
        }
    }

    /// True when an item near the viewport is still waiting for its icon (as of the last
    /// content draw).
    pub fn has_pending_icons(&self) -> bool {
        self.icons_pending
    }

    /// Redraws the chrome surface only (backdrop/title); the content surface is untouched.
    pub fn redraw_chrome_only(&mut self) -> Result<()> {
        self.draw_chrome_panel()
    }

    /// `Ok(false)` from a surface draw means the GPU device is gone: ask the app to rebuild the
    /// stack once, then recreate our surfaces (`recreate_surfaces`).
    pub(super) fn note_draw_result(&mut self, ok: bool) {
        if !ok && !self.device_lost {
            self.device_lost = true;
            tracing::warn!(fence = %self.fence_id, "composition surface lost its device");
            self.queue.push(Command::DeviceLost);
        }
    }

    pub fn redraw(&mut self) -> Result<()> {
        self.draw_chrome_panel()?;
        if self.rolled_up && self.roll_anim.is_none() {
            return Ok(());
        }
        self.redraw_content()
    }

    pub(super) fn columns_for(&self, width_dip: f32) -> DetailColumns {
        match self.layout {
            ViewLayout::Details => {
                DetailColumns::for_width_with(width_dip, self.column_widths, self.columns_visible)
            }
            _ => DetailColumns {
                name_x: 8.0,
                name_w: (width_dip - 16.0).max(40.0),
                date: None,
                type_: None,
                size: None,
            },
        }
    }

    /// Fills `unfold_cache` for item `i` at `cell_w` unless it already holds that entry: one
    /// DirectWrite layout pass per anchor / width / name change instead of one per redraw.
    pub(super) fn refresh_unfold_cache(&mut self, i: usize, cell_w: f32) {
        let it = &self.items[i];
        let fresh = self
            .unfold_cache
            .as_ref()
            .is_some_and(|c| c.id == it.id && c.cell_w == cell_w && c.name == it.name);
        if fresh {
            return;
        }
        let (text, lines) = pecofence_render::text::fit_lines_counted(
            &it.name,
            &self.chrome.label_format(),
            (cell_w - pecofence_render::fence_chrome::ICON_LABEL_SIDE_INSET * 2.0).max(1.0),
            MAX_UNFOLD_LINES,
        );
        self.unfold_cache = Some(UnfoldCache {
            id: it.id,
            cell_w,
            name: it.name.clone(),
            text,
            lines,
        });
    }

    pub(super) fn redraw_content(&mut self) -> Result<()> {
        if self.native_icons {
            self.content_busy = false;
            self.content_panel
                .visual
                .set_visible(!self.rolled_up || self.peeking);
            let content = ContentDraw {
                items: &[],
                group_headers: &[],
                icon_size: 0.0,
                label_lines: 1,
                line_h: 1.0,
                icon_top: 0.0,
                label_gap: 0.0,
                scrollbar: self.scrollbar_draw(),
                empty_text: None,
                drop_highlight: 0.0,
                marquee: None,
                insert_caret: None,
                insert_caret_alpha: 0.0,
                selection_inactive: 0.0,
                items_bottom: self.content_size_px().1 as f32 / self.scale(),
                ripples: &[],
                sheen: None,
                frameless_hover: false,
            };
            let chrome = self.chrome.clone();
            let bitmaps = self.bitmaps.clone();
            let theme = self.material_foreground();
            let scale = self.scale();
            let ok = self
                .content_panel
                .draw_ex(self.dpi, |session, clip, w, h| {
                    chrome.draw_content(
                        session,
                        Some(clip),
                        &theme,
                        scale,
                        &mut bitmaps.borrow_mut(),
                        w,
                        h,
                        &content,
                    )
                })?;
            self.note_draw_result(ok);
            return Ok(());
        }
        if self.row_metrics().is_some() {
            return self.redraw_rows();
        }
        let (cw, _) = self.content_size_px();
        let scale = self.scale();
        let width_dip = cw as f32 / scale;
        let layout = self.layout(width_dip);
        let ItemLayout::Grid(grid) = &layout else {
            return Ok(());
        };
        let view_h = self.scroll_view_h(&layout);
        self.scroll_y = self.scroll_y.clamp(0.0, grid.max_scroll(view_h));
        let scroll = self.scroll_y;
        // The rows in view plus one viewport above and below, and the same around where a
        // running glide ends (End, PageDown, a thumb drag, a Peek reveal).
        let target = self.scroll_target();
        let near = |y: f32, h: f32, at: f32| y + h > at - view_h && y < at + 2.0 * view_h;
        let preview = self.folder_preview();
        let visible_count = self.visible_item_count();
        self.ensure_icons_and_labels(grid.metrics.cell_w, |i| {
            if preview {
                return i < visible_count + 4;
            }
            let c = grid.cell(i);
            near(c.y, c.h, scroll) || near(c.y, c.h, target)
        });

        let now = Instant::now();
        self.prune_content_motion(now);
        self.sync_scrollbar_alpha();
        if self.jelly.has_armed_cascade() {
            let cols = grid.columns.max(1);
            let visible_cells: Vec<(ItemId, usize, usize)> = self
                .items
                .iter()
                .enumerate()
                .take(visible_count)
                .filter_map(|(i, it)| {
                    let c = grid.cell(i);
                    let y = c.y - scroll;
                    (y + c.h > 0.0 && y < view_h).then_some((it.id, i / cols, i % cols))
                })
                .collect();
            self.jelly
                .consume_cascade(&visible_cells, self.motion.enabled(), now);
        }
        let scroll_visual = scroll - self.jelly.scroll_bounce_dip();
        let alphas = self.item_alphas(now);
        let dragging = self.ole_drag;
        let cut = self.cut.clone();
        let pressed = match self.pressed {
            Some(PressTarget::Item(i)) if self.press_inside => Some(i),
            _ => None,
        };
        let focused = self.focus_index();
        // The selected anchor item shows its full name (Windows desktop): only when the fitted
        // label had to be shortened, and never under an open rename edit.
        let unfold = self.anchor_index.filter(|&a| {
            !preview
                && a < self.items.len()
                && self.selected.contains(&a)
                && !dragging
                && self.renaming != Some(self.items[a].id)
        });
        let shortened = unfold.filter(|&i| {
            let it = &self.items[i];
            it.label.as_deref().unwrap_or(&it.name) != it.name
        });
        if let Some(i) = shortened {
            self.refresh_unfold_cache(i, grid.metrics.cell_w);
        }
        let full: Option<(&str, u32)> = shortened.and_then(|i| {
            let id = self.items[i].id;
            self.unfold_cache
                .as_ref()
                .filter(|c| c.id == id)
                .map(|c| (c.text.as_str(), c.lines))
        });
        // Removed items fade out beneath everything else (painted first).
        let mut cells: Vec<ItemCell<'_>> = self
            .leaving
            .iter()
            .filter(|_| !preview)
            .map(|l| ItemCell {
                x: l.x,
                y: l.y - scroll_visual,
                w: l.w,
                h: l.h,
                icon_key: &l.icon_key,
                icon: l.icon.as_deref(),
                label: &l.label,
                hover: 0.0,
                selection: 0.0,
                pressed: false,
                focused: false,
                dimmed: false,
                failed: l.failed,
                drop_target: 0.0,
                alpha: l.alpha.value_at(now),
                icon_alpha: 1.0,
                full_label: None,
                jelly: ItemJellyPose::default(),
            })
            .collect();
        cells.extend(
            self.items
                .iter()
                .enumerate()
                .take(visible_count)
                .filter_map(|(i, item)| {
                    let c = grid.cell(i);
                    let (x, y, alpha) = match self.item_motion.get(&item.id) {
                        Some(m) => (m.x.value_at(now), m.y.value_at(now), m.alpha.value_at(now)),
                        None => (c.x, c.y, 1.0),
                    };
                    let y = y - scroll_visual;
                    if !(CellRect { x, y, ..c }).intersects(CellRect {
                        x: 0.0,
                        y: -16.0,
                        w: width_dip,
                        h: view_h + 32.0,
                    }) {
                        return None;
                    }
                    let is_pressed = pressed == Some(i) && !dragging;
                    Some(ItemCell {
                        x,
                        y,
                        w: c.w,
                        h: c.h,
                        icon_key: &item.draw_key,
                        icon: item.icon.as_deref(),
                        label: if preview {
                            ""
                        } else {
                            item.label.as_deref().unwrap_or(&item.name)
                        },
                        hover: alphas[i].0,
                        selection: alphas[i].1,
                        pressed: is_pressed,
                        focused: focused == Some(i),
                        dimmed: cut.contains(&item.id),
                        failed: item.icon_failed,
                        drop_target: alphas[i].2,
                        alpha: alpha * alphas[i].3,
                        icon_alpha: item.icon_fade.map_or(1.0, |t| t.value_at(now)),
                        full_label: if unfold == Some(i) { full } else { None },
                        jelly: self.jelly.pose_for(item.id, grid.metrics.icon, is_pressed),
                    })
                }),
        );
        let group_headers = group_header_draws(&layout, scroll_visual, 0.0);
        let scrollbar = self.scrollbar_draw();
        let ripples = self.jelly.active_ripples(scroll_visual, 0.0);
        let content = ContentDraw {
            items: &cells,
            group_headers: &group_headers,
            icon_size: grid.metrics.icon,
            label_lines: grid.metrics.label_lines,
            line_h: grid.metrics.line_h,
            icon_top: grid.metrics.icon_top,
            label_gap: grid.metrics.label_gap,
            scrollbar,
            // `cells` holds the viewport only; the hint is for a fence without items.
            empty_text: self.items.is_empty().then(|| self.empty_text()),
            drop_highlight: self.drop_wash.value_at(now),
            marquee: self.marquee_rect_dip(),
            insert_caret: self.insert_caret_dip(0.0),
            insert_caret_alpha: self.caret_alpha.value_at(now),
            selection_inactive: self.selection_inactive_now(now),
            items_bottom: view_h,
            ripples: &ripples,
            sheen: self.jelly.sheen_progress(),
            frameless_hover: self.motion.enabled() && !dragging && self.search.is_none(),
        };
        let theme = self
            .material_foreground()
            .with_label_color(self.behavior.label_color.get());
        let chrome = self.chrome.clone();
        let bitmaps = self.bitmaps.clone();
        let more_rect = self.folder_more_rect();
        let more_icons: Vec<(&str, Option<&Image>)> = self
            .items
            .iter()
            .skip(8)
            .take(if more_rect.is_some() { 4 } else { 0 })
            .map(|item| (item.draw_key.as_str(), item.icon.as_deref()))
            .collect();
        let more = more_rect.map(|r| FolderMoreDraw {
            rect: Rect::from_xywh(r.x, r.y, r.w, r.h),
            icons: &more_icons,
            remaining: self.items.len().saturating_sub(8),
            hovered: self.folder_more_hovered,
            pressed: self.pressed == Some(PressTarget::FolderMore) && self.press_inside,
        });
        let ok = self
            .content_panel
            .draw_ex(self.dpi, |session, clip, wd, hd| {
                chrome.draw_content(
                    session,
                    Some(clip),
                    &theme,
                    scale,
                    &mut bitmaps.borrow_mut(),
                    wd,
                    hd,
                    &content,
                )?;
                if let Some(more) = &more {
                    chrome.draw_folder_more(session, &theme, &mut bitmaps.borrow_mut(), more)?;
                }
                Ok(())
            })?;
        self.note_draw_result(ok);
        self.note_content_fades(now);
        Ok(())
    }

    /// List / Details: rows below an optional fixed header.
    pub(super) fn redraw_rows(&mut self) -> Result<()> {
        let Some(metrics) = self.row_metrics() else {
            return Ok(());
        };
        let (cw, _) = self.content_size_px();
        let scale = self.scale();
        let width_dip = cw as f32 / scale;
        let layout = self.layout(width_dip);
        let view_h = self.scroll_view_h(&layout);
        self.scroll_y = self.scroll_y.clamp(0.0, layout.max_scroll(view_h));
        let cols = self.columns_for(width_dip);
        let text_w = (cols.name_w - metrics.icon - 8.0 - 4.0).max(20.0);
        let scroll = self.scroll_y;
        // The rows in view plus one viewport above and below, and the same around where a
        // running glide ends (as in `redraw_content`).
        let target = self.scroll_target();
        let near = |y: f32, h: f32, at: f32| y + h > at - view_h && y < at + 2.0 * view_h;
        self.ensure_icons_and_labels(text_w, |i| {
            let c = layout.cell(i);
            near(c.y, c.h, scroll) || near(c.y, c.h, target)
        });

        let now = Instant::now();
        self.prune_content_motion(now);
        self.sync_scrollbar_alpha();
        if self.jelly.has_armed_cascade() {
            let visible_rows: Vec<(ItemId, usize, usize)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, it)| {
                    let c = layout.cell(i);
                    let y = c.y - scroll;
                    (y + c.h > 0.0 && y < view_h).then_some((it.id, i, 0))
                })
                .collect();
            self.jelly
                .consume_cascade(&visible_rows, self.motion.enabled(), now);
        }
        let scroll_visual = scroll - self.jelly.scroll_bounce_dip();
        let alphas = self.item_alphas(now);
        let dragging = self.ole_drag;
        let cut = self.cut.clone();
        let pressed_item = match self.pressed {
            Some(PressTarget::Item(i)) if self.press_inside => Some(i),
            _ => None,
        };
        let header_pressed = match self.pressed {
            Some(PressTarget::Header(c)) if self.press_inside => Some(header_column(c)),
            _ => None,
        };
        let focused = self.focus_index();
        // Header cell hover fades (Details only).
        let header_alphas: Vec<(HeaderColumn, f32)> = if metrics.header_h > 0.0 {
            let animate = self.motion.enabled();
            let hovered = self.header_hover.map(header_column);
            let shown = [
                Some(HeaderColumn::Name),
                cols.date.map(|_| HeaderColumn::Date),
                cols.type_.map(|_| HeaderColumn::Type),
                cols.size.map(|_| HeaderColumn::Size),
            ];
            for c in shown.into_iter().flatten() {
                self.header_fades
                    .set(animate, c, (hovered == Some(c)) as u8 as f32, now);
            }
            let out = shown
                .into_iter()
                .flatten()
                .map(|c| (c, self.header_fades.value(&c, now)))
                .collect();
            self.header_fades.prune(now, |_| true);
            out
        } else {
            self.header_fades.clear();
            Vec::new()
        };
        // Removed rows fade out beneath everything else (painted first).
        let mut rows: Vec<RowCell<'_>> = self
            .leaving
            .iter()
            .map(|l| RowCell {
                y: l.y - scroll_visual + metrics.header_h,
                h: l.h,
                icon_key: &l.icon_key,
                icon: l.icon.as_deref(),
                name: &l.label,
                date: &l.date,
                type_name: &l.type_,
                size: &l.size,
                hover: 0.0,
                selection: 0.0,
                pressed: false,
                focused: false,
                dimmed: false,
                failed: l.failed,
                drop_target: 0.0,
                alpha: l.alpha.value_at(now),
                icon_alpha: 1.0,
                jelly: ItemJellyPose::default(),
            })
            .collect();
        rows.extend(self.items.iter().enumerate().filter_map(|(i, item)| {
            let c = layout.cell(i);
            let (y, alpha) = match self.item_motion.get(&item.id) {
                Some(m) => (m.y.value_at(now), m.alpha.value_at(now)),
                None => (c.y, 1.0),
            };
            let y = y - scroll_visual + metrics.header_h;
            if y + c.h <= metrics.header_h || y > metrics.header_h + view_h {
                return None;
            }
            let is_pressed = pressed_item == Some(i) && !dragging;
            Some(RowCell {
                y,
                h: c.h,
                icon_key: &item.draw_key,
                icon: item.icon.as_deref(),
                name: item.label.as_deref().unwrap_or(&item.name),
                date: item.date_label.as_deref().unwrap_or(""),
                type_name: item.type_label.as_deref().unwrap_or(""),
                size: item.size_label.as_deref().unwrap_or(""),
                hover: alphas[i].0,
                selection: alphas[i].1,
                pressed: is_pressed,
                focused: focused == Some(i),
                dimmed: cut.contains(&item.id),
                failed: item.icon_failed,
                drop_target: alphas[i].2,
                alpha: alpha * alphas[i].3,
                icon_alpha: item.icon_fade.map_or(1.0, |t| t.value_at(now)),
                jelly: self.jelly.pose_for(item.id, metrics.icon, is_pressed),
            })
        }));
        let group_headers = group_header_draws(&layout, scroll_visual, metrics.header_h);
        let scrollbar = self.scrollbar_draw();
        let ripples = self.jelly.active_ripples(scroll_visual, metrics.header_h);
        // `rows` holds the viewport only; the hint is for a fence without items.
        let empty_text = self.items.is_empty().then(|| self.empty_text());
        let marquee = self.marquee_rect_dip().map(|m| Rect {
            left: m.left,
            top: m.top + metrics.header_h,
            right: m.right,
            bottom: m.bottom + metrics.header_h,
        });
        let draw = RowsDraw {
            rows: &rows,
            group_headers: &group_headers,
            columns: RowColumns {
                name_x: cols.name_x,
                name_w: cols.name_w,
                date: cols.date,
                type_: cols.type_,
                size: cols.size,
            },
            icon_size: metrics.icon,
            header_h: metrics.header_h,
            sort_column: sort_column(self.sort),
            sort_descending: self.sort_reverse,
            header_hover: &header_alphas,
            header_pressed,
            scrollbar,
            empty_text,
            drop_highlight: self.drop_wash.value_at(now),
            marquee,
            insert_caret: self.insert_caret_dip(metrics.header_h),
            insert_caret_alpha: self.caret_alpha.value_at(now),
            selection_inactive: self.selection_inactive_now(now),
            origin_x: self.content_x as f32 / self.scale(),
            origin_y: self.content_y as f32 / self.scale(),
            rows_bottom: metrics.header_h + view_h,
            ripples: &ripples,
        };
        let label_color = self.behavior.label_color.get();
        let theme = self.material_foreground().with_label_color(label_color);
        let chrome = self.chrome.clone();
        let bitmaps = self.bitmaps.clone();
        let ok = self
            .content_panel
            .draw_ex(self.dpi, |session, clip, wd, hd| {
                chrome.draw_rows(
                    session,
                    Some(clip),
                    &theme,
                    scale,
                    &mut bitmaps.borrow_mut(),
                    wd,
                    hd,
                    &draw,
                )
            })?;
        self.note_draw_result(ok);
        self.note_content_fades(now);
        Ok(())
    }
}

/// Localised caption of a "按时间分组" section (literal keys keep `check-locales.py` honest).
pub(super) fn bucket_caption(bucket: DateBucket) -> &'static str {
    match bucket {
        DateBucket::Today => pecofence_core::i18n::text("今天"),
        DateBucket::Yesterday => pecofence_core::i18n::text("昨天"),
        DateBucket::ThisWeek => pecofence_core::i18n::text("本周"),
        DateBucket::ThisMonth => pecofence_core::i18n::text("本月"),
        DateBucket::Earlier => pecofence_core::i18n::text("更早"),
    }
}

/// Section headers of `layout` in surface DIPs: scrolled by `scroll` and, for rows, pushed
/// below the fixed column header by `header_h` (the same offset the row cells get). Headers
/// are static: item motion glides the items, the bands stay where the new layout puts them.
pub(super) fn group_header_draws(
    layout: &ItemLayout,
    scroll: f32,
    header_h: f32,
) -> Vec<GroupHeaderDraw<'static>> {
    layout
        .headers()
        .into_iter()
        .map(|h| GroupHeaderDraw {
            y: h.rect.y - scroll + header_h,
            h: h.rect.h,
            text: bucket_caption(h.bucket),
        })
        .collect()
}
