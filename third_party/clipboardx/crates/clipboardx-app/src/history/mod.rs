pub mod favorites_explorer;
pub mod preview;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clipboardx_core::inspector::parse_data_image_uri;
use clipboardx_model::{
    ClipItem, ClipItemId, ClipKind, ClipSummary, ClipboardPayload, FilterTab, Group, GroupId,
    LayoutSpec, PlatformBridge, SmartSubtype, format_group_path,
};
use clipboardx_platform::{open_external_url, reveal_file_in_os};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Image, ImageFormat,
    ImageSource, KeyDownEvent, ListAlignment, ListState, MouseButton, ObjectFit, Pixels, Point,
    Render, ScrollHandle, SharedString, StyledText, Subscription, Task, Window, div, img, list, px,
};
use rust_i18n::t;

use crate::history::favorites_explorer::{
    ExplorerDragPayload, ExplorerInlineEdit, ExplorerViewMode, FavoritesExplorerCallbacks,
    FavoritesExplorerProps, build_folder_view_nodes, build_tree_nodes, flatten_groups_hierarchy,
    render_favorites_explorer, render_folder_overview_card,
};

use crate::history::preview::{
    PreparedPreview, PreviewCallbacks, PreviewRenderProps, build_query_highlights,
    decode_base64_bytes, format_relative_time, render_preview_card,
};
use crate::icons::{
    AppIcon, app_icon, input_shield, is_blind_dragging, kit_icon, reset_blind_drag_click_guard,
    was_blind_drag_consumed,
};
use crate::shell::hover_preview_popup::HoverPreviewContent;
use crate::state::AppRuntime;
use crate::theme::{
    ThemePalette, extract_color_swatch_hsla, mono_font_family, sync_component_theme,
    ui_font_family, ui_weight_bold,
};
type RowIndexCb = Rc<dyn Fn(usize, &mut App)>;
type RowHoverCb = Rc<dyn Fn(usize, bool, &mut App)>;
type RowContextMenuCb = Rc<dyn Fn(usize, Point<Pixels>, &mut App)>;

const WARM_THUMB_BATCH: usize = 2;
const SLIM_LIST_TOP_LOGICAL_Y: f32 = 70.0;
const INITIAL_FETCH_LIMIT: usize = 120;
const MAX_FETCH_LIMIT: usize = 2400;

#[inline]
fn spx(ui_scale: f32, base: f32) -> f32 {
    ((base * ui_scale) * 2.0).round() / 2.0
}

/// Extracts the lower-case main trigger key token from a shortcut string (e.g. `"Alt+V"` -> `"v"`).
pub(crate) fn extract_hotkey_main_key_lower(spec: &str) -> Option<String> {
    let mut main_tok: Option<String> = None;
    for part in spec.split('+') {
        let trimmed = part.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed.as_str() {
            "alt" | "option" | "ctrl" | "control" | "shift" | "win" | "super" | "cmd" | "meta" => {}
            _ => main_tok = Some(trimmed),
        }
    }
    main_tok
}

/// Target item kind for the slim-mode external hover preview popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoverPreviewTarget {
    Clip(ClipItemId),
}

/// Request payload emitted when hovering or keyboard-navigating rows in slim mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverPreviewRequest {
    pub target: HoverPreviewTarget,
    /// Logical vertical center of the row inside the main panel's visual shell.
    pub row_visual_center_y: f32,
    /// Whether triggered by keyboard navigation (`Up` / `Down`) for zero-debounce display.
    pub immediate: bool,
}

/// Window action requested by the panel view to the shell controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PanelRequest {
    HideWindow,
    AfterPaste,
    OpenSettings,
    OpenSettingsAbout,
    ToggleCompact,
    ToggleWindowPin,
    PinToScreen(ClipItemId),
    HoverPreview(Option<HoverPreviewRequest>),
}

#[derive(Debug, Clone)]
enum RowEntry {
    Clip(ClipSummary),
}

#[derive(Debug, Clone)]
struct ContextMenuState {
    row_index: usize,
    position: Point<Pixels>,
}

/// Computes the next `(active_index, pointer_hovered_index)` on row hover enter/leave:
/// - Hovering into a row updates both `active_index` and `pointer_hovered_index`.
/// - Leaving a row clears only `pointer_hovered_index` (when it matches `idx`) while keeping
///   `active_index` pinned on the last hovered row so the single `bg_hover` highlight & preview stay put.
pub(crate) fn next_hover_state(
    active_index: Option<usize>,
    pointer_hovered_index: Option<usize>,
    idx: usize,
    entered: bool,
) -> (Option<usize>, Option<usize>) {
    if entered {
        (Some(idx), Some(idx))
    } else if pointer_hovered_index == Some(idx) {
        (active_index, None)
    } else {
        (active_index, pointer_hovered_index)
    }
}

/// Primary clipboard panel rendering both the 680x420 dual-pane layout
/// and the 328x420 slim single-column mode with 180ms VSync-driven smooth collapse animation,
/// unified single hover-sticky highlight, click-to-switch tabs, instant image preview, and context menus.
pub struct HistoryPanel {
    runtime: Rc<AppRuntime>,
    on_request: Rc<dyn Fn(PanelRequest)>,
    focus_handle: FocusHandle,
    search_input: Entity<InputState>,
    alias_input: Entity<InputState>,
    alias_editing_id: Option<ClipItemId>,
    group_input: Entity<InputState>,
    group_editing_id: Option<ClipItemId>,
    content_input: Entity<TextareaState>,
    content_editing_id: Option<ClipItemId>,
    group_popover_open: bool,
    image_actual_size: bool,
    _subscriptions: Vec<Subscription>,
    list_state: ListState,

    palette: ThemePalette,
    is_slim: bool,
    window_pinned: bool,

    active_tab: FilterTab,
    active_group: Option<GroupId>,
    groups: Vec<Group>,
    search_query: String,
    fetch_limit: usize,
    rows: Rc<[RowEntry]>,
    total_count: u64,
    active_index: Option<usize>,
    pointer_hovered_index: Option<usize>,
    context_menu: Option<ContextMenuState>,
    selected_item: Option<ClipItem>,
    prepared_preview: Option<PreparedPreview>,
    item_cache: HashMap<ClipItemId, (ClipItem, PreparedPreview)>,
    cached_image: Option<(ClipItemId, Arc<Image>)>,
    copied_feedback: Option<(String, Instant)>,
    copied_clear_task: Option<Task<()>>,
    /// Main key of the global hotkey currently held down during launch (e.g. `"v"` for `Alt+V`).
    /// While armed, search focus is deferred and repeat keystrokes for this key are swallowed so
    /// releasing `Alt` slightly before `V` never floods `vvvvvv` into the search box.
    hotkey_release_guard: Option<String>,
    /// Favorites Explorer state (VS Code Tree View + Windows Explorer Folder View).
    fav_view_mode: ExplorerViewMode,
    fav_expanded_folders: HashSet<GroupId>,
    fav_auto_expanded_once: bool,
    fav_current_folder: Option<GroupId>,
    fav_selected_folder: Option<GroupId>,
    fav_show_folder_overview: bool,
    fav_inline_edit: Option<ExplorerInlineEdit>,
    fav_folder_input: Entity<InputState>,
    fav_folder_error: Option<String>,
    fav_folder_context_menu: Option<(Option<GroupId>, Point<Pixels>)>,
    fav_scroll_handle: ScrollHandle,
    group_editor_favorite_mode: bool,
    modal_prompt_open: bool,
}

impl Focusable for HistoryPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl HistoryPanel {
    /// Constructs a new panel bound to shared runtime state and window controls.
    pub fn new(
        runtime: Rc<AppRuntime>,
        on_request: Rc<dyn Fn(PanelRequest)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        sync_component_theme(&palette, Some(window), cx);

        let is_slim = cfg.is_compact_mode;

        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if is_slim {
                t!("search.placeholder_slim").to_string()
            } else {
                t!("search.placeholder").to_string()
            })
        });
        let alias_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("preview.alias_placeholder").to_string())
        });
        let group_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("输入新分组名称，回车新建并归类..."));
        let fav_folder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("favorites_explorer.folder_name_placeholder").to_string())
        });
        let content_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("编辑剪贴板文本内容..."));

        let search_sub = cx.subscribe_in(&search_input, window, |this, state, ev, _window, cx| {
            if matches!(ev, InputEvent::Change) {
                let text = state.read(cx).value().to_string();
                if text != this.search_query {
                    this.search_query = text;
                    this.fetch_limit = INITIAL_FETCH_LIMIT;
                    this.active_index = None;
                    this.pointer_hovered_index = None;
                    this.refresh_items_with_scroll(cx, true);
                }
            }
        });

        let alias_sub = cx.subscribe_in(&alias_input, window, |this, _state, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.commit_alias_edit(window, cx);
            }
        });

        let group_sub = cx.subscribe_in(&group_input, window, |this, _state, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.commit_group_create(window, cx);
            }
        });

        let fav_folder_sub =
            cx.subscribe_in(&fav_folder_input, window, |this, _state, ev, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.commit_fav_inline_edit(window, cx);
                }
            });

        let search_focus = search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);

        let mut panel = Self {
            runtime,
            on_request,
            focus_handle,
            search_input,
            alias_input,
            alias_editing_id: None,
            group_input,
            group_editing_id: None,
            content_input,
            content_editing_id: None,
            group_popover_open: false,
            image_actual_size: false,
            _subscriptions: vec![search_sub, alias_sub, group_sub, fav_folder_sub],
            list_state: ListState::new(0, ListAlignment::Top, px(240.0))
                .with_uniform_item_height(px(cfg.scaled_list_row_stride())),
            palette,
            is_slim,
            window_pinned: false,
            active_tab: FilterTab::All,
            active_group: None,
            groups: Vec::new(),
            search_query: String::new(),
            fetch_limit: INITIAL_FETCH_LIMIT,
            rows: Rc::from([]),
            total_count: 0,
            active_index: None,
            pointer_hovered_index: None,
            context_menu: None,
            selected_item: None,
            prepared_preview: None,
            item_cache: HashMap::new(),
            cached_image: None,
            copied_feedback: None,
            copied_clear_task: None,
            hotkey_release_guard: None,
            fav_view_mode: ExplorerViewMode::Tree,
            fav_expanded_folders: HashSet::new(),
            fav_auto_expanded_once: false,
            fav_current_folder: None,
            fav_selected_folder: None,
            fav_show_folder_overview: false,
            fav_inline_edit: None,
            fav_folder_input,
            fav_folder_error: None,
            fav_folder_context_menu: None,
            fav_scroll_handle: ScrollHandle::new(),
            group_editor_favorite_mode: false,
            modal_prompt_open: false,
        };
        panel.refresh_items(cx);
        panel
    }

    pub fn is_slim(&self) -> bool {
        self.is_slim
    }

    pub fn set_window_pinned(&mut self, pinned: bool, cx: &mut Context<'_, Self>) {
        if self.window_pinned != pinned {
            self.window_pinned = pinned;
            cx.notify();
        }
    }

    pub fn is_editing_inline(&self) -> bool {
        self.is_editing_inline_form()
            || self.group_popover_open
            || self.context_menu.is_some()
            || self.fav_folder_context_menu.is_some()
    }

    pub fn is_editing_inline_form(&self) -> bool {
        self.alias_editing_id.is_some()
            || self.group_editing_id.is_some()
            || self.content_editing_id.is_some()
            || self.fav_inline_edit.is_some()
            || self.modal_prompt_open
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        let focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// Defers search-input focus while the toggle hotkey's main trigger key is physically held,
    /// swallowing any OS auto-repeat events (e.g. `vvvvvv`) until the key is released.
    pub fn arm_hotkey_repeat_guard(
        &mut self,
        hotkey_spec: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.hotkey_release_guard = extract_hotkey_main_key_lower(hotkey_spec);
        window.focus(&self.focus_handle, cx);
    }

    pub fn has_hotkey_repeat_guard(&self) -> bool {
        self.hotkey_release_guard.is_some()
    }

    pub fn release_hotkey_repeat_guard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.hotkey_release_guard.take().is_some() && !self.is_subform_focused() {
            self.focus_search(window, cx);
        }
    }

    /// Reloads history items, groups, and image thumbnails,
    /// preserving the current virtualized scroll offset unless a filter/query reset occurred.
    pub fn refresh_items(&mut self, cx: &mut Context<'_, Self>) {
        self.refresh_items_with_scroll(cx, false);
    }

    fn refresh_items_with_scroll(&mut self, cx: &mut Context<'_, Self>, reset_scroll: bool) {
        let prev_scroll = self.list_state.logical_scroll_top();
        let cfg = self.runtime.snapshot_config();
        let tab = self.active_tab;
        let query = self.search_query.clone();
        let group = self.active_group;

        self.groups = self.runtime.service.list_groups().unwrap_or_default();
        let valid_group_ids: HashSet<GroupId> = self.groups.iter().map(|g| g.id).collect();
        self.fav_expanded_folders
            .retain(|gid| valid_group_ids.contains(gid));
        if self
            .fav_current_folder
            .is_some_and(|gid| !valid_group_ids.contains(&gid))
        {
            self.fav_current_folder = None;
        }
        if self
            .fav_selected_folder
            .is_some_and(|gid| !valid_group_ids.contains(&gid))
        {
            self.fav_selected_folder = None;
            self.fav_show_folder_overview = false;
        }
        if !self.fav_auto_expanded_once && !self.groups.is_empty() {
            for g in &self.groups {
                if g.parent_id.is_none() {
                    self.fav_expanded_folders.insert(g.id);
                }
            }
            self.fav_auto_expanded_once = true;
        }
        self.pointer_hovered_index = None;

        let mut combined = Vec::new();
        let (query_group, query_limit) = if tab == FilterTab::Favorites {
            // The folder/tree view filters this shared summary list locally.
            (None, i32::MAX as usize)
        } else {
            (group, self.fetch_limit)
        };
        let clip_hits = self
            .runtime
            .service
            .query_summaries(
                tab,
                query_group,
                &query,
                cfg.hide_favorites_in_all,
                query_limit,
            )
            .unwrap_or_default();
        for clip in clip_hits {
            combined.push(RowEntry::Clip(clip));
        }
        self.total_count = if tab == FilterTab::Favorites {
            combined.len() as u64
        } else {
            self.runtime
                .service
                .total_count()
                .unwrap_or(combined.len() as u64)
        };

        self.rows = Rc::from(combined);
        self.selected_item = None;
        self.prepared_preview = None;
        self.list_state
            .reset_with_uniform_height(self.rows.len(), px(cfg.scaled_list_row_stride()));
        if !reset_scroll
            && !self.rows.is_empty()
            && (prev_scroll.item_ix > 0 || f32::from(prev_scroll.offset_in_item) > 0.5)
        {
            let mut clamped_scroll = prev_scroll;
            clamped_scroll.item_ix = clamped_scroll.item_ix.min(self.rows.len() - 1);
            self.list_state.scroll_to(clamped_scroll);
        }
        self.warm_visible_thumbnails();

        if self.rows.is_empty() {
            self.active_index = None;
            self.pointer_hovered_index = None;
            self.context_menu = None;
            self.selected_item = None;
            self.prepared_preview = None;
            self.cached_image = None;
            if self.is_slim {
                (self.on_request)(PanelRequest::HoverPreview(None));
            }
        } else {
            if let Some(menu) = &self.context_menu
                && menu.row_index >= self.rows.len()
            {
                self.context_menu = None;
            }
            match self.active_index {
                None => {
                    self.active_index = Some(0);
                }
                Some(idx) if idx >= self.rows.len() => {
                    self.active_index = Some(self.rows.len() - 1);
                }
                _ => {}
            }
            self.load_preview_entry();
        }
        cx.notify();
    }

    fn maybe_load_more(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if self.rows.len() >= self.fetch_limit
            && (self.rows.len() as u64) < self.total_count
            && self.fetch_limit < MAX_FETCH_LIMIT
        {
            self.fetch_limit = (self.fetch_limit + INITIAL_FETCH_LIMIT).min(MAX_FETCH_LIMIT);
            self.refresh_items_with_scroll(cx, false);
            true
        } else {
            false
        }
    }

    /// Loads encrypted image thumbnails into the shared runtime cache and precomputes the first
    /// visible `PreparedPreview` entries so rapid pointer sweeps across list rows hit 100% in-memory cache.
    fn warm_visible_thumbnails(&mut self) {
        let mut loaded_thumbs = 0usize;
        let mut loaded_previews = 0usize;
        for row in self.rows.iter() {
            if loaded_thumbs >= WARM_THUMB_BATCH && loaded_previews >= 2 {
                break;
            }
            let RowEntry::Clip(summary) = row;
            if summary.kind == ClipKind::Image && loaded_thumbs < WARM_THUMB_BATCH {
                loaded_thumbs += 1;
                let _ = self.runtime.warm_image_thumb_from_summary(summary);
            }
            if loaded_previews < 2 {
                loaded_previews += 1;
                let valid_cached = self.item_cache.get(&summary.id).is_some_and(|(it, _)| {
                    it.summary.updated_at_ms == summary.updated_at_ms
                        && it.summary.is_pinned == summary.is_pinned
                        && it.summary.group_id == summary.group_id
                        && it.summary.alias == summary.alias
                        && it.summary.ocr_text == summary.ocr_text
                });
                if !valid_cached && let Ok(item) = self.runtime.service.get_item(summary.id) {
                    let prep = PreparedPreview::from_item(&item);
                    if self.item_cache.len() >= 16 {
                        self.item_cache.clear();
                    }
                    self.item_cache.insert(summary.id, (item, prep));
                }
            }
        }
    }

    /// Updates the rendered theme palette smoothly during the 280ms theme cross-fade.
    pub fn set_animated_palette(&mut self, palette: ThemePalette, cx: &mut Context<'_, Self>) {
        self.palette = palette;
        cx.notify();
    }

    /// Releases cached preview items and decoded image handles while resting in capsule/tray standby.
    pub fn reclaim_idle_caches(&mut self) -> Option<Arc<Image>> {
        self.item_cache.clear();
        self.item_cache.shrink_to_fit();
        self.prepared_preview = None;
        self.selected_item = None;
        self.cached_image.take().map(|(_, img)| img)
    }

    /// Updates localized input placeholders after settings/locale changes without disrupting theme fades.
    pub fn refresh_locale_placeholders(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let placeholder = if self.is_slim {
            t!("search.placeholder_slim").to_string()
        } else {
            t!("search.placeholder").to_string()
        };
        self.search_input
            .update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        self.alias_input.update(cx, |s, cx| {
            s.set_placeholder(t!("preview.alias_placeholder").to_string(), window, cx)
        });
        self.fav_folder_input.update(cx, |s, cx| {
            s.set_placeholder(
                t!("favorites_explorer.folder_name_placeholder").to_string(),
                window,
                cx,
            )
        });
        cx.notify();
    }

    /// Applies the visual slim/dual state driven by the shell's zero-reflow morph animation.
    pub fn apply_slim_mode(
        &mut self,
        target_slim: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.is_slim = target_slim;
        self.context_menu = None;
        self.runtime.set_compact_mode(target_slim);

        if target_slim && !FilterTab::ALL_SLIM.contains(&self.active_tab) {
            self.active_tab = FilterTab::All;
            self.refresh_items(cx);
        } else if !target_slim {
            self.load_preview_entry();
        }

        let placeholder = if target_slim {
            t!("search.placeholder_slim").to_string()
        } else {
            t!("search.placeholder").to_string()
        };
        self.search_input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
        });
        cx.notify();
    }

    /// Requests the shell controller to perform a smooth `328 <-> 680` drawer toggle.
    pub fn toggle_compact(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) {
        self.context_menu = None;
        (self.on_request)(PanelRequest::HoverPreview(None));
        (self.on_request)(PanelRequest::ToggleCompact);
    }

    fn active_preview_index(&self) -> Option<usize> {
        self.active_index
    }

    fn switch_filter_tab(&mut self, tab: FilterTab, cx: &mut Context<'_, Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.fetch_limit = INITIAL_FETCH_LIMIT;
        self.alias_editing_id = None;
        self.group_editing_id = None;
        self.group_editor_favorite_mode = false;
        self.context_menu = None;
        self.fav_folder_context_menu = None;
        self.fav_inline_edit = None;
        self.fav_folder_error = None;
        self.fav_show_folder_overview = false;
        self.active_index = None;
        self.pointer_hovered_index = None;
        (self.on_request)(PanelRequest::HoverPreview(None));
        self.refresh_items_with_scroll(cx, true);
    }

    /// Computes the logical vertical center coordinate of list row `ix` inside the visual shell.
    pub(crate) fn row_visual_center_y(&self, ix: usize) -> f32 {
        let cfg = self.runtime.snapshot_config();
        if self.active_tab == FilterTab::Favorites {
            return (cfg.scaled_window_height() * 0.46)
                .clamp(110.0, cfg.scaled_window_height() - 60.0);
        }
        let stride = cfg.scaled_list_row_stride();
        let top = self.list_state.logical_scroll_top();
        let delta_rows = (ix as isize - top.item_ix as isize) as f32;
        let rel_y = delta_rows * stride - f32::from(top.offset_in_item);
        let half = stride * 0.5;
        let top_y = (SLIM_LIST_TOP_LOGICAL_Y * cfg.ui_scale_factor()).round();
        let center = top_y + rel_y + half;
        center.clamp(top_y + half, cfg.scaled_window_height() - 33.0)
    }

    pub(crate) fn hover_preview_request_for_index(
        &self,
        ix: usize,
        immediate: bool,
    ) -> Option<HoverPreviewRequest> {
        let target = match self.rows.get(ix)? {
            RowEntry::Clip(summary) => HoverPreviewTarget::Clip(summary.id),
        };
        Some(HoverPreviewRequest {
            target,
            row_visual_center_y: self.row_visual_center_y(ix),
            immediate,
        })
    }

    /// Resolves full preview data for the external slim-mode hover popup, reusing `item_cache`
    /// and warmed GPU thumbnail handles so adjacent row scrubs incur zero SQLite or decode overhead.
    pub fn resolve_hover_preview_content(
        &mut self,
        target: HoverPreviewTarget,
    ) -> Option<HoverPreviewContent> {
        match target {
            HoverPreviewTarget::Clip(id) => {
                let summary_hint = self.rows.iter().find_map(|r| match r {
                    RowEntry::Clip(s) if s.id == id => Some(s),
                    _ => None,
                });
                let (item, prepared) = if let Some(cached) =
                    self.item_cache.get(&id).filter(|(it, _)| {
                        summary_hint.is_none_or(|s| {
                            it.summary.updated_at_ms == s.updated_at_ms
                                && it.summary.is_pinned == s.is_pinned
                                && it.summary.group_id == s.group_id
                                && it.summary.alias == s.alias
                                && it.summary.ocr_text == s.ocr_text
                        })
                    }) {
                    cached.clone()
                } else {
                    let fetched = self.runtime.service.get_item(id).ok()?;
                    let prep = PreparedPreview::from_item(&fetched);
                    if self.item_cache.len() >= 16 {
                        self.item_cache.clear();
                    }
                    self.item_cache.insert(id, (fetched.clone(), prep.clone()));
                    (fetched, prep)
                };

                let (image, image_orig_dims) = if item.summary.kind == ClipKind::Image {
                    if let Some(cached) = self.runtime.get_or_load_image_thumb(id) {
                        (Some(cached.image), (cached.orig_w, cached.orig_h))
                    } else {
                        (
                            None,
                            (prepared.image_dims.0 as u32, prepared.image_dims.1 as u32),
                        )
                    }
                } else if item.summary.subtype == SmartSubtype::Base64 {
                    (load_data_uri_image(item.full_text.trim()), (0, 0))
                } else {
                    (None, (0, 0))
                };

                Some(HoverPreviewContent::Clip {
                    item: Rc::new(item),
                    prepared: Rc::new(prepared),
                    image,
                    image_orig_dims,
                })
            }
        }
    }

    fn load_preview_entry(&mut self) {
        let target = self
            .active_preview_index()
            .and_then(|idx| self.rows.get(idx));
        match target {
            Some(RowEntry::Clip(summary)) => {
                let id = summary.id;
                if self
                    .selected_item
                    .as_ref()
                    .is_some_and(|it| it.summary.id == id)
                    && self
                        .prepared_preview
                        .as_ref()
                        .is_some_and(|p| p.item_id == id)
                {
                    return;
                }
                let resolved = if let Some(cached) = self.item_cache.get(&id).filter(|(it, _)| {
                    it.summary.updated_at_ms == summary.updated_at_ms
                        && it.summary.is_pinned == summary.is_pinned
                        && it.summary.group_id == summary.group_id
                        && it.summary.alias == summary.alias
                        && it.summary.ocr_text == summary.ocr_text
                }) {
                    Some(cached.clone())
                } else {
                    self.runtime.service.get_item(id).ok().map(|item| {
                        let prep = PreparedPreview::from_item(&item);
                        if self.item_cache.len() >= 16 {
                            self.item_cache.clear();
                        }
                        self.item_cache.insert(id, (item.clone(), prep.clone()));
                        (item, prep)
                    })
                };
                match resolved {
                    Some((item, prep)) => {
                        let same_cached = self
                            .cached_image
                            .as_ref()
                            .is_some_and(|(cached_id, _)| *cached_id == id);
                        if !same_cached {
                            self.cached_image = if item.summary.kind == ClipKind::Image {
                                self.runtime
                                    .get_or_load_image_thumb(id)
                                    .map(|entry| (id, entry.image))
                            } else if item.summary.subtype == SmartSubtype::Base64 {
                                load_data_uri_image(item.full_text.trim())
                                    .map(|decoded| (id, decoded))
                            } else {
                                None
                            };
                        }
                        self.selected_item = Some(item);
                        self.prepared_preview = Some(prep);
                    }
                    None => {
                        self.selected_item = None;
                        self.prepared_preview = None;
                        self.cached_image = None;
                    }
                }
            }
            None => {
                self.selected_item = None;
                self.prepared_preview = None;
                self.cached_image = None;
            }
        }
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if self.rows.is_empty() {
            return;
        }
        let clamped = index.min(self.rows.len() - 1);
        if self.active_index != Some(clamped) || self.selected_item.is_none() {
            self.active_index = Some(clamped);
            self.alias_editing_id = None;
            self.context_menu = None;
            self.list_state.scroll_to_reveal_item(clamped);
            if self.is_slim {
                let req = self.hover_preview_request_for_index(clamped, true);
                (self.on_request)(PanelRequest::HoverPreview(req));
            } else {
                self.load_preview_entry();
            }
            cx.notify();
        }
    }

    fn activate_selected(&mut self, shift: bool) {
        let Some(idx) = self.active_index else {
            return;
        };
        let Some(row) = self.rows.get(idx).cloned() else {
            return;
        };
        self.activate_row_entry(row, shift);
    }

    fn activate_row_entry(&self, row: RowEntry, shift: bool) {
        match row {
            RowEntry::Clip(summary) => {
                if shift && summary.kind == ClipKind::Image && !summary.ocr_text.trim().is_empty() {
                    self.runtime
                        .execute_raw_text_paste(summary.ocr_text.trim().to_owned());
                    (self.on_request)(PanelRequest::AfterPaste);
                    return;
                }
                if let Err(err) = self.runtime.execute_paste(summary.id, shift, false) {
                    tracing::warn!(error = %err, "paste execution failed");
                }
                (self.on_request)(PanelRequest::AfterPaste);
            }
        }
    }

    fn activate_slot(&mut self, one_based_slot: usize) {
        let Some(idx) = one_based_slot.checked_sub(1) else {
            return;
        };
        let Some(row) = self.rows.get(idx).cloned() else {
            return;
        };
        self.activate_row_entry(row, false);
    }

    fn begin_alias_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.group_editor_favorite_mode = false;
        self.open_note_and_group_editor(true, window, cx);
    }

    fn begin_group_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.group_editor_favorite_mode = self.active_tab == FilterTab::Favorites;
        self.open_note_and_group_editor(false, window, cx);
    }

    fn begin_favorite_to_folder(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.group_editor_favorite_mode = true;
        self.open_note_and_group_editor(false, window, cx);
    }

    /// Opens the unified note and group editor for the currently selected clip item.
    fn open_note_and_group_editor(
        &mut self,
        focus_alias: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.is_slim {
            self.toggle_compact(window, cx);
        }
        let Some(item) = &self.selected_item else {
            return;
        };
        self.group_popover_open = false;
        self.fav_folder_context_menu = None;
        self.fav_inline_edit = None;
        self.content_editing_id = None;
        self.alias_editing_id = Some(item.summary.id);
        self.group_editing_id = Some(item.summary.id);
        self.alias_input.update(cx, |s, cx| {
            s.set_value(item.summary.alias.clone(), window, cx)
        });
        self.group_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let focus = if focus_alias {
            self.alias_input.read(cx).focus_handle(cx)
        } else {
            self.group_input.read(cx).focus_handle(cx)
        };
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close_note_and_group_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.alias_editing_id = None;
        self.group_editing_id = None;
        self.group_editor_favorite_mode = false;
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        cx.notify();
    }

    fn commit_alias_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(id) = self.alias_editing_id.or(self.group_editing_id) else {
            return;
        };
        let text = self.alias_input.read(cx).value().to_string();
        if let Err(err) = self.runtime.service.update_alias(id, &text) {
            tracing::warn!(error = %err, "update alias failed");
        }
        let pending_group = self.group_input.read(cx).value().trim().to_owned();
        if !pending_group.is_empty() {
            let parent_id = self
                .selected_item
                .as_ref()
                .and_then(|it| it.summary.group_id);
            if let Ok(gid) = self
                .runtime
                .service
                .create_group_in(&pending_group, parent_id)
            {
                if self.group_editor_favorite_mode {
                    let _ = self.runtime.service.set_pin_and_group(id, true, Some(gid));
                } else {
                    let _ = self.runtime.service.assign_group(id, Some(gid));
                }
                self.fav_expanded_folders.insert(gid);
                if let Some(pid) = parent_id {
                    self.fav_expanded_folders.insert(pid);
                }
            }
        }
        self.alias_editing_id = None;
        self.group_editing_id = None;
        self.group_editor_favorite_mode = false;
        self.item_cache.remove(&id);
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        self.refresh_items(cx);
    }

    /// Opens the inline multi-line editor for editable text clip items.
    fn begin_content_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.is_slim {
            self.toggle_compact(window, cx);
        }
        let Some(item) = &self.selected_item else {
            return;
        };
        if !matches!(item.summary.kind, ClipKind::Text | ClipKind::RichText) {
            self.open_note_and_group_editor(true, window, cx);
            return;
        }
        self.group_popover_open = false;
        self.alias_editing_id = None;
        self.group_editing_id = None;
        self.content_editing_id = Some(item.summary.id);
        let initial = item.full_text.clone();
        self.content_input
            .update(cx, |s, cx| s.set_value(initial, window, cx));
        let focus = self.content_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn format_content_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let raw = self.content_input.read(cx).value().to_string();
        let next = serde_json::from_str::<serde_json::Value>(raw.trim())
            .and_then(|v| serde_json::to_string_pretty(&v))
            .unwrap_or_else(|_| raw.replace("\r\n", "\n"));
        self.content_input
            .update(cx, |s, cx| s.set_value(next, window, cx));
        cx.notify();
    }

    fn trim_content_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let trimmed = self.content_input.read(cx).value().trim().to_owned();
        self.content_input
            .update(cx, |s, cx| s.set_value(trimmed, window, cx));
        cx.notify();
    }

    /// Saves the edited text content either in place or as a new entry, optionally pasting immediately.
    fn save_content_edit(
        &mut self,
        as_new: bool,
        paste_after: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(source_id) = self.content_editing_id.take() else {
            return;
        };
        let next_text = self.content_input.read(cx).value().to_string();
        if next_text.trim().is_empty() {
            self.close_content_editor(window, cx);
            return;
        }

        let target_id = if as_new {
            let (alias, gid) = self
                .selected_item
                .as_ref()
                .map(|it| (it.summary.alias.clone(), it.summary.group_id))
                .unwrap_or_default();
            self.runtime
                .service
                .create_text_item(&next_text, &alias, gid)
        } else {
            self.runtime.service.update_item_text(source_id, &next_text)
        };

        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        self.item_cache.clear();
        self.refresh_items(cx);

        if let Ok(saved_id) = target_id
            && paste_after
        {
            let _ = self.runtime.execute_paste(saved_id, false, false);
            (self.on_request)(PanelRequest::AfterPaste);
        }
    }

    fn close_content_editor(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.content_editing_id = None;
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        cx.notify();
    }

    fn toggle_pin_selected(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(idx) = self.active_index
            && let Some(RowEntry::Clip(summary)) = self.rows.get(idx)
        {
            if let Err(err) = self.runtime.service.toggle_pin(summary.id) {
                tracing::warn!(error = %err, "toggle pin failed");
            } else {
                self.refresh_items(cx);
            }
        }
    }

    fn delete_selected(&mut self, cx: &mut Context<'_, Self>) {
        let Some(idx) = self.active_index else {
            return;
        };
        match self.rows.get(idx) {
            Some(RowEntry::Clip(summary))
                if self.runtime.service.delete_item(summary.id).is_ok() =>
            {
                self.refresh_items(cx);
            }
            _ => {}
        }
    }

    fn assign_item_group(
        &mut self,
        item_id: ClipItemId,
        group_id: Option<GroupId>,
        cx: &mut Context<'_, Self>,
    ) {
        let res = if self.group_editor_favorite_mode || self.active_tab == FilterTab::Favorites {
            self.runtime
                .service
                .set_pin_and_group(item_id, true, group_id)
        } else {
            self.runtime.service.assign_group(item_id, group_id)
        };
        if let Err(err) = res {
            tracing::warn!(error = %err, "assign group failed");
        } else if let Some(gid) = group_id {
            self.fav_expanded_folders.insert(gid);
        }
        self.item_cache.remove(&item_id);
        self.refresh_items(cx);
    }

    fn commit_group_create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(item_id) = self.group_editing_id.or(self.alias_editing_id) else {
            return;
        };
        let name = self.group_input.read(cx).value().trim().to_owned();
        let parent_id = self
            .selected_item
            .as_ref()
            .and_then(|it| it.summary.group_id);
        if !name.is_empty()
            && let Ok(gid) = self.runtime.service.create_group_in(&name, parent_id)
        {
            self.group_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            if let Some(pid) = parent_id {
                self.fav_expanded_folders.insert(pid);
            }
            self.assign_item_group(item_id, Some(gid), cx);
        }
    }

    fn delete_custom_group(&mut self, gid: GroupId, cx: &mut Context<'_, Self>) {
        self.delete_fav_folder(gid, cx);
    }

    fn favorites_clip_rows(&self) -> Vec<(usize, ClipSummary)> {
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| match row {
                RowEntry::Clip(summary) => Some((ix, summary.clone())),
            })
            .collect()
    }

    fn expand_folder_ancestors(&mut self, id: GroupId) {
        let mut cursor = self
            .groups
            .iter()
            .find(|g| g.id == id)
            .and_then(|g| g.parent_id);
        let mut guard = 0usize;
        while let Some(pid) = cursor {
            if guard >= 32 {
                break;
            }
            self.fav_expanded_folders.insert(pid);
            cursor = self
                .groups
                .iter()
                .find(|g| g.id == pid)
                .and_then(|g| g.parent_id);
            guard += 1;
        }
    }

    fn start_fav_create_folder(
        &mut self,
        parent_id: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.context_menu = None;
        self.fav_folder_context_menu = None;
        self.group_popover_open = false;
        self.fav_folder_error = None;
        if let Some(pid) = parent_id {
            self.expand_folder_ancestors(pid);
            self.fav_expanded_folders.insert(pid);
        }
        if self.fav_view_mode == ExplorerViewMode::Folder {
            self.fav_current_folder = parent_id;
        }
        self.fav_inline_edit = Some(ExplorerInlineEdit::CreateFolder { parent_id });
        self.fav_folder_input.update(cx, |s, cx| {
            s.set_placeholder(
                t!("favorites_explorer.folder_name_placeholder").to_string(),
                window,
                cx,
            );
            s.set_value("", window, cx);
        });
        let focus = self.fav_folder_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn start_fav_rename_folder(
        &mut self,
        id: GroupId,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(folder) = self.groups.iter().find(|g| g.id == id).cloned() else {
            return;
        };
        self.context_menu = None;
        self.fav_folder_context_menu = None;
        self.group_popover_open = false;
        self.fav_folder_error = None;
        self.expand_folder_ancestors(id);
        if self.fav_view_mode == ExplorerViewMode::Folder {
            self.fav_current_folder = folder.parent_id;
        }
        self.fav_inline_edit = Some(ExplorerInlineEdit::RenameFolder { id });
        self.fav_folder_input.update(cx, |s, cx| {
            s.set_value(folder.name, window, cx);
        });
        let focus = self.fav_folder_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_fav_inline_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(edit) = self.fav_inline_edit.clone() else {
            return;
        };
        let name = self.fav_folder_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.cancel_fav_inline_edit(window, cx);
            return;
        }
        let outcome = match edit {
            ExplorerInlineEdit::CreateFolder { parent_id } => self
                .runtime
                .service
                .create_group_in(&name, parent_id)
                .map(|gid| (gid, parent_id)),
            ExplorerInlineEdit::RenameFolder { id } => self
                .runtime
                .service
                .rename_group(id, &name)
                .map(|()| (id, None)),
        };
        match outcome {
            Ok((target_id, created_parent)) => {
                self.fav_inline_edit = None;
                self.fav_folder_error = None;
                self.fav_selected_folder = Some(target_id);
                self.fav_show_folder_overview = true;
                if let Some(pid) = created_parent {
                    self.fav_expanded_folders.insert(pid);
                }
                self.fav_expanded_folders.insert(target_id);
                let search_focus = self.search_input.read(cx).focus_handle(cx);
                window.focus(&search_focus, cx);
                self.refresh_items(cx);
            }
            Err(err) => {
                self.fav_folder_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    fn cancel_fav_inline_edit(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.fav_inline_edit = None;
        self.fav_folder_error = None;
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        window.focus(&search_focus, cx);
        cx.notify();
    }

    fn handle_fav_drop(
        &mut self,
        payload: ExplorerDragPayload,
        target_folder: Option<GroupId>,
        cx: &mut Context<'_, Self>,
    ) {
        self.fav_folder_error = None;
        match payload {
            ExplorerDragPayload::Clip { id, .. } => {
                match self
                    .runtime
                    .service
                    .set_pin_and_group(id, true, target_folder)
                {
                    Ok(()) => {
                        if let Some(gid) = target_folder {
                            self.fav_expanded_folders.insert(gid);
                        }
                        self.item_cache.remove(&id);
                        self.refresh_items(cx);
                    }
                    Err(err) => {
                        self.fav_folder_error = Some(err.to_string());
                        cx.notify();
                    }
                }
            }
            ExplorerDragPayload::Folder { id, .. } => {
                match self.runtime.service.move_group(id, target_folder) {
                    Ok(()) => {
                        if let Some(gid) = target_folder {
                            self.fav_expanded_folders.insert(gid);
                        }
                        self.fav_selected_folder = Some(id);
                        self.item_cache.clear();
                        self.refresh_items(cx);
                    }
                    Err(err) => {
                        self.fav_folder_error = Some(err.to_string());
                        cx.notify();
                    }
                }
            }
        }
    }

    fn delete_fav_folder(&mut self, gid: GroupId, cx: &mut Context<'_, Self>) {
        let parent_id = self
            .groups
            .iter()
            .find(|g| g.id == gid)
            .and_then(|g| g.parent_id);
        if let Err(error) = self.runtime.service.delete_group(gid) {
            self.fav_folder_error = Some(error.to_string());
            cx.notify();
        } else {
            if self.active_group == Some(gid) {
                self.active_group = None;
            }
            if self.fav_current_folder == Some(gid) {
                self.fav_current_folder = parent_id;
            }
            if self.fav_selected_folder == Some(gid) {
                self.fav_selected_folder = parent_id;
                self.fav_show_folder_overview = parent_id.is_some();
            }
            self.fav_expanded_folders.remove(&gid);
            self.fav_folder_context_menu = None;
            self.fav_folder_error = None;
            self.item_cache.clear();
            self.refresh_items(cx);
        }
    }

    fn build_favorites_explorer_callbacks(
        &self,
        cx: &mut Context<'_, Self>,
    ) -> FavoritesExplorerCallbacks {
        let w_mode = cx.weak_entity();
        let w_collapse = cx.weak_entity();
        let w_create = cx.weak_entity();
        let w_rename = cx.weak_entity();
        let w_commit = cx.weak_entity();
        let w_cancel = cx.weak_entity();
        let w_select = cx.weak_entity();
        let w_nav = cx.weak_entity();
        let w_del = cx.weak_entity();
        let w_fctx = cx.weak_entity();
        let w_drop = cx.weak_entity();
        let w_act = cx.weak_entity();
        let w_hov = cx.weak_entity();
        let w_cctx = cx.weak_entity();

        FavoritesExplorerCallbacks {
            on_toggle_view_mode: Rc::new(move |cx| {
                let _ = w_mode.update(cx, |panel, cx| {
                    panel.fav_folder_context_menu = None;
                    panel.fav_folder_error = None;
                    panel.fav_view_mode = match panel.fav_view_mode {
                        ExplorerViewMode::Tree => ExplorerViewMode::Folder,
                        ExplorerViewMode::Folder => ExplorerViewMode::Tree,
                    };
                    cx.notify();
                });
            }),
            on_toggle_collapse_all: Rc::new(move |cx| {
                let _ = w_collapse.update(cx, |panel, cx| {
                    if !panel.fav_expanded_folders.is_empty() {
                        panel.fav_expanded_folders.clear();
                    } else {
                        for g in &panel.groups {
                            panel.fav_expanded_folders.insert(g.id);
                        }
                    }
                    cx.notify();
                });
            }),
            on_start_create_folder: Rc::new(move |parent_id, win, cx| {
                let _ = w_create.update(cx, |panel, cx| {
                    panel.start_fav_create_folder(parent_id, win, cx);
                });
            }),
            on_start_rename_folder: Rc::new(move |gid, win, cx| {
                let _ = w_rename.update(cx, |panel, cx| {
                    panel.start_fav_rename_folder(gid, win, cx);
                });
            }),
            on_commit_inline_edit: Rc::new(move |win, cx| {
                let _ = w_commit.update(cx, |panel, cx| {
                    panel.commit_fav_inline_edit(win, cx);
                });
            }),
            on_cancel_inline_edit: Rc::new(move |win, cx| {
                let _ = w_cancel.update(cx, |panel, cx| {
                    panel.cancel_fav_inline_edit(win, cx);
                });
            }),
            on_select_or_toggle_folder: Rc::new(move |gid, double_click, cx| {
                let _ = w_select.update(cx, |panel, cx| {
                    panel.context_menu = None;
                    panel.fav_folder_context_menu = None;
                    panel.fav_folder_error = None;
                    panel.fav_selected_folder = Some(gid);
                    panel.fav_show_folder_overview = true;
                    match panel.fav_view_mode {
                        ExplorerViewMode::Tree => {
                            if double_click {
                                panel.fav_view_mode = ExplorerViewMode::Folder;
                                panel.fav_current_folder = Some(gid);
                            } else if !panel.fav_expanded_folders.remove(&gid) {
                                panel.fav_expanded_folders.insert(gid);
                            }
                        }
                        ExplorerViewMode::Folder => {
                            panel.fav_current_folder = Some(gid);
                        }
                    }
                    cx.notify();
                });
            }),
            on_navigate_folder: Rc::new(move |target_opt, cx| {
                let _ = w_nav.update(cx, |panel, cx| {
                    panel.fav_folder_context_menu = None;
                    panel.fav_folder_error = None;
                    panel.fav_view_mode = ExplorerViewMode::Folder;
                    panel.fav_current_folder = target_opt;
                    panel.fav_selected_folder = target_opt;
                    panel.fav_show_folder_overview = target_opt.is_some();
                    cx.notify();
                });
            }),
            on_delete_folder: Rc::new(move |gid, cx| {
                let _ = w_del.update(cx, |panel, cx| {
                    panel.delete_fav_folder(gid, cx);
                });
            }),
            on_folder_context_menu: Rc::new(move |target_opt, pos, cx| {
                let _ = w_fctx.update(cx, |panel, cx| {
                    (panel.on_request)(PanelRequest::HoverPreview(None));
                    panel.context_menu = None;
                    panel.group_popover_open = false;
                    if let Some(gid) = target_opt {
                        panel.fav_selected_folder = Some(gid);
                    }
                    panel.fav_folder_context_menu = Some((target_opt, pos));
                    cx.notify();
                });
            }),
            on_drop_into_folder: Rc::new(move |payload, target_opt, cx| {
                let _ = w_drop.update(cx, |panel, cx| {
                    panel.handle_fav_drop(payload, target_opt, cx);
                });
            }),
            on_activate_clip: Rc::new(move |row_idx, cx| {
                let _ = w_act.update(cx, |panel, cx| {
                    panel.fav_show_folder_overview = false;
                    panel.select_index(row_idx, cx);
                    panel.activate_selected(false);
                });
            }),
            on_hover_clip: Rc::new(move |row_idx, entered, cx| {
                let _ = w_hov.update(cx, |panel, cx| {
                    if panel.context_menu.is_some() || panel.fav_folder_context_menu.is_some() {
                        return;
                    }
                    let (next_active, next_pointer) = next_hover_state(
                        panel.active_index,
                        panel.pointer_hovered_index,
                        row_idx,
                        entered,
                    );
                    let overview_was_shown = entered && panel.fav_show_folder_overview;
                    let active_changed = panel.active_index != next_active;
                    let pointer_changed = panel.pointer_hovered_index != next_pointer;
                    if !active_changed && !pointer_changed && !overview_was_shown {
                        return;
                    }
                    if entered {
                        panel.fav_show_folder_overview = false;
                    }
                    panel.active_index = next_active;
                    panel.pointer_hovered_index = next_pointer;

                    if !panel.is_slim && !panel.is_editing_inline() {
                        if active_changed || overview_was_shown {
                            panel.load_preview_entry();
                        }
                    } else if panel.is_slim {
                        let hover_req = next_pointer
                            .and_then(|ix| panel.hover_preview_request_for_index(ix, false));
                        (panel.on_request)(PanelRequest::HoverPreview(hover_req));
                    }
                    cx.notify();
                });
            }),
            on_clip_context_menu: Rc::new(move |row_idx, pos, cx| {
                let _ = w_cctx.update(cx, |panel, cx| {
                    (panel.on_request)(PanelRequest::HoverPreview(None));
                    panel.fav_folder_context_menu = None;
                    panel.fav_show_folder_overview = false;
                    panel.select_index(row_idx, cx);
                    panel.pointer_hovered_index = None;
                    panel.context_menu = Some(ContextMenuState {
                        row_index: row_idx,
                        position: pos,
                    });
                    cx.notify();
                });
            }),
        }
    }

    fn is_subform_focused(&self) -> bool {
        self.is_editing_inline_form()
    }

    fn has_active_ime_composition(&self, window: &mut Window, cx: &mut App) -> bool {
        for input in [
            &self.search_input,
            &self.alias_input,
            &self.group_input,
            &self.fav_folder_input,
        ] {
            if input.update(cx, |s, cx| {
                gpui_kit::EntityInputHandler::marked_text_range(s, window, cx).is_some()
            }) {
                return true;
            }
        }
        if self.content_editing_id.is_some()
            && self.content_input.update(cx, |s, cx| {
                gpui_kit::EntityInputHandler::marked_text_range(s, window, cx).is_some()
            })
        {
            return true;
        }
        false
    }

    fn handle_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.has_active_ime_composition(window, cx) {
            return;
        }

        let key = ev.keystroke.key.as_str();
        let mods = ev.keystroke.modifiers;
        let secondary = mods.secondary(cx);

        if let Some(guarded) = self.hotkey_release_guard.as_deref() {
            if key.eq_ignore_ascii_case(guarded) {
                cx.stop_propagation();
                return;
            }
            self.release_hotkey_repeat_guard(window, cx);
        }

        if key == "escape" {
            if self.group_popover_open {
                self.group_popover_open = false;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.context_menu.is_some() {
                self.context_menu = None;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.fav_folder_context_menu.is_some() {
                self.fav_folder_context_menu = None;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.fav_inline_edit.is_some() {
                self.cancel_fav_inline_edit(window, cx);
                cx.stop_propagation();
                return;
            }
            if self.content_editing_id.is_some() {
                self.close_content_editor(window, cx);
                cx.stop_propagation();
                return;
            }
            if self.alias_editing_id.is_some() || self.group_editing_id.is_some() {
                self.close_note_and_group_editor(window, cx);
                cx.stop_propagation();
                return;
            }
        }

        if key == "enter" && secondary && self.content_editing_id.is_some() {
            self.save_content_edit(false, true, window, cx);
            cx.stop_propagation();
            return;
        }

        if self.is_subform_focused() {
            return;
        }

        match key {
            "up" => {
                if !self.rows.is_empty() {
                    let next = match self.active_index {
                        Some(cur) => cur.saturating_sub(1),
                        None => self.rows.len() - 1,
                    };
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "down" => {
                if !self.rows.is_empty() {
                    if self
                        .active_index
                        .is_some_and(|cur| cur + 4 >= self.rows.len())
                    {
                        let _ = self.maybe_load_more(cx);
                    }
                    let next = match self.active_index {
                        Some(cur) => (cur + 1).min(self.rows.len() - 1),
                        None => 0,
                    };
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "pageup" => {
                if !self.rows.is_empty() {
                    let next = self.active_index.unwrap_or(0).saturating_sub(7);
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "pagedown" => {
                if !self.rows.is_empty() {
                    if self
                        .active_index
                        .is_some_and(|cur| cur + 10 >= self.rows.len())
                    {
                        let _ = self.maybe_load_more(cx);
                    }
                    let next = (self.active_index.unwrap_or(0) + 7).min(self.rows.len() - 1);
                    self.select_index(next, cx);
                }
                cx.stop_propagation();
            }
            "home" if self.search_query.is_empty() && !secondary => {
                if !self.rows.is_empty() {
                    self.select_index(0, cx);
                }
                cx.stop_propagation();
            }
            "end" if self.search_query.is_empty() && !secondary => {
                if !self.rows.is_empty() {
                    let _ = self.maybe_load_more(cx);
                    self.select_index(self.rows.len() - 1, cx);
                }
                cx.stop_propagation();
            }
            "enter" => {
                if self.active_tab == FilterTab::Favorites
                    && self.fav_show_folder_overview
                    && let Some(gid) = self.fav_selected_folder
                {
                    match self.fav_view_mode {
                        ExplorerViewMode::Tree => {
                            if !self.fav_expanded_folders.remove(&gid) {
                                self.fav_expanded_folders.insert(gid);
                            }
                        }
                        ExplorerViewMode::Folder => {
                            self.fav_current_folder = Some(gid);
                        }
                    }
                    cx.notify();
                } else {
                    self.activate_selected(mods.shift);
                }
                cx.stop_propagation();
            }
            "backspace"
                if !secondary
                    && !mods.alt
                    && self.active_tab == FilterTab::Favorites
                    && self.fav_view_mode == ExplorerViewMode::Folder
                    && self.search_query.is_empty()
                    && self.fav_current_folder.is_some() =>
            {
                let parent = self.fav_current_folder.and_then(|gid| {
                    self.groups
                        .iter()
                        .find(|g| g.id == gid)
                        .and_then(|g| g.parent_id)
                });
                self.fav_current_folder = parent;
                self.fav_selected_folder = parent;
                self.fav_show_folder_overview = parent.is_some();
                cx.notify();
                cx.stop_propagation();
            }
            "right"
                if !secondary
                    && !mods.alt
                    && self.active_tab == FilterTab::Favorites
                    && self.search_query.is_empty()
                    && self.fav_show_folder_overview
                    && self.fav_selected_folder.is_some() =>
            {
                if let Some(gid) = self.fav_selected_folder {
                    match self.fav_view_mode {
                        ExplorerViewMode::Tree => {
                            self.fav_expanded_folders.insert(gid);
                        }
                        ExplorerViewMode::Folder => {
                            self.fav_current_folder = Some(gid);
                        }
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
            }
            "left"
                if !secondary
                    && !mods.alt
                    && self.active_tab == FilterTab::Favorites
                    && self.search_query.is_empty()
                    && self.fav_show_folder_overview
                    && self.fav_selected_folder.is_some() =>
            {
                if let Some(gid) = self.fav_selected_folder {
                    match self.fav_view_mode {
                        ExplorerViewMode::Tree => {
                            if !self.fav_expanded_folders.remove(&gid) {
                                let parent = self
                                    .groups
                                    .iter()
                                    .find(|g| g.id == gid)
                                    .and_then(|g| g.parent_id);
                                self.fav_selected_folder = parent;
                                self.fav_show_folder_overview = parent.is_some();
                            }
                        }
                        ExplorerViewMode::Folder => {
                            let parent = self
                                .groups
                                .iter()
                                .find(|g| g.id == gid)
                                .and_then(|g| g.parent_id);
                            self.fav_current_folder = parent;
                            self.fav_selected_folder = parent;
                            self.fav_show_folder_overview = parent.is_some();
                        }
                    }
                    cx.notify();
                    cx.stop_propagation();
                }
            }
            "escape" => {
                if self.active_group.is_some() {
                    self.active_group = None;
                    self.fetch_limit = INITIAL_FETCH_LIMIT;
                    self.refresh_items_with_scroll(cx, true);
                } else if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.fetch_limit = INITIAL_FETCH_LIMIT;
                    self.search_input
                        .update(cx, |state, cx| state.set_value("", window, cx));
                    self.refresh_items_with_scroll(cx, true);
                } else {
                    (self.on_request)(PanelRequest::HideWindow);
                }
                cx.stop_propagation();
            }
            "\\" if secondary => {
                self.toggle_compact(window, cx);
                cx.stop_propagation();
            }
            "p" if secondary => {
                self.toggle_pin_selected(cx);
                cx.stop_propagation();
            }
            "t" if secondary => {
                if let Some(idx) = self.active_index
                    && let Some(RowEntry::Clip(summary)) = self.rows.get(idx)
                {
                    (self.on_request)(PanelRequest::PinToScreen(summary.id));
                }
                cx.stop_propagation();
            }
            "e" if secondary => {
                self.begin_content_edit(window, cx);
                cx.stop_propagation();
            }
            "f2" if !secondary && !mods.alt => {
                if self.active_tab == FilterTab::Favorites
                    && self.fav_show_folder_overview
                    && let Some(gid) = self.fav_selected_folder
                {
                    self.start_fav_rename_folder(gid, window, cx);
                } else {
                    self.begin_alias_edit(window, cx);
                }
                cx.stop_propagation();
            }
            "m" if secondary => {
                self.begin_alias_edit(window, cx);
                cx.stop_propagation();
            }
            "g" if secondary => {
                self.begin_group_edit(window, cx);
                cx.stop_propagation();
            }
            "delete" | "backspace" if secondary || mods.alt => {
                self.delete_selected(cx);
                cx.stop_propagation();
            }
            "f" if secondary => {
                let focus = self.search_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                cx.stop_propagation();
            }
            _ if secondary && key.len() == 1 => {
                if let Some(digit) = key.chars().next().and_then(|c| c.to_digit(10))
                    && (1..=9).contains(&digit)
                {
                    self.activate_slot(digit as usize);
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    fn current_copied_label(&mut self) -> Option<String> {
        if let Some((label, at)) = &self.copied_feedback {
            if at.elapsed() < Duration::from_millis(1500) {
                return Some(label.clone());
            }
            self.copied_feedback = None;
        }
        None
    }

    fn record_copied_feedback(&mut self, key: String, cx: &mut Context<'_, Self>) {
        self.copied_feedback = Some((key, Instant::now()));
        cx.notify();
        self.copied_clear_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1550))
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel
                    .copied_feedback
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= Duration::from_millis(1500))
                {
                    panel.copied_feedback = None;
                    cx.notify();
                }
            });
        }));
    }

    fn save_image_to_disk(&mut self, id: ClipItemId, cx: &mut Context<'_, Self>) {
        let Ok(ClipboardPayload::Image { png_bytes, .. }) =
            self.runtime.service.load_payload_for_paste(id, false)
        else {
            return;
        };
        let default_dir = self.runtime.backup_dir();
        let suggested = format!("clipboardx-{}.png", id.0);
        self.modal_prompt_open = true;
        let rx = cx.prompt_for_new_path(&default_dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let chosen = rx.await;
            let _ = this.update(cx, |panel, _| {
                panel.modal_prompt_open = false;
            });
            if let Ok(Ok(Some(path))) = chosen {
                if let Err(err) = std::fs::write(&path, &png_bytes) {
                    tracing::warn!(error = %err, "save PNG image failed");
                    return;
                }
                let _ = this.update(cx, |panel, cx| {
                    panel.record_copied_feedback("top-img-save-chip".to_owned(), cx);
                });
            }
        })
        .detach();
    }
}

impl Render for HistoryPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let cfg = self.runtime.snapshot_config();
        let slim_visual = self.is_slim;
        let is_favorites = self.active_tab == FilterTab::Favorites;

        let copied_badge = self.current_copied_label();
        let is_paused = self.runtime.is_paused();
        let tabs = if slim_visual {
            FilterTab::ALL_SLIM
        } else {
            FilterTab::ALL_FULL
        };

        let show_right = !self.is_slim;
        let body_gap = if show_right { 10.0 } else { 0.0 };

        let count_text = t!("search.count_items", count = self.total_count).to_string();

        let cached_image = self.selected_item.as_ref().and_then(|item| {
            self.cached_image
                .as_ref()
                .filter(|(cached_id, _)| *cached_id == item.summary.id)
                .map(|(_, img)| Arc::clone(img))
        });

        let active_index = self.active_index;
        let pointer_hovered_index = self.pointer_hovered_index;
        let rows_snapshot = Rc::clone(&self.rows);
        let runtime_for_list = Rc::clone(&self.runtime);
        let groups_for_list = self.groups.clone();
        let search_query_for_list = self.search_query.clone();
        let ui_scale = cfg.ui_scale_factor();
        let left_list_width = cfg.scaled_left_list_width();
        let list_palette = palette.clone();
        let list_weak = cx.weak_entity();
        let window_pinned = self.window_pinned;
        let update_state = self.runtime.update_status();
        let has_update_badge = update_state.has_actionable_update();
        let update_banner_info = if self.runtime.is_update_banner_dismissed() {
            None
        } else {
            update_state.release_info().cloned()
        };
        let update_is_ready = matches!(
            update_state,
            crate::state::UpdateStatus::ReadyToRestart { .. }
        );
        let update_is_downloading =
            matches!(update_state, crate::state::UpdateStatus::Downloading(_));

        let right_pane = if show_right {
            Some(self.build_right_pane(cached_image, copied_badge.as_deref(), &palette, cx))
        } else {
            None
        };

        let context_overlay = self.render_context_menu_overlay(slim_visual, &palette, cx);
        let folder_context_overlay =
            self.render_folder_context_menu_overlay(slim_visual, &palette, cx);
        let group_popover_overlay = self.render_group_popover_overlay(slim_visual, &palette, cx);

        let mut favorites_explorer_el = if is_favorites {
            let clips = self.favorites_clip_rows();
            let nodes = match self.fav_view_mode {
                ExplorerViewMode::Tree => build_tree_nodes(
                    &self.groups,
                    &clips,
                    &self.fav_expanded_folders,
                    &self.search_query,
                    self.fav_inline_edit.as_ref(),
                ),
                ExplorerViewMode::Folder => build_folder_view_nodes(
                    &self.groups,
                    &clips,
                    self.fav_current_folder,
                    &self.search_query,
                    self.fav_inline_edit.as_ref(),
                ),
            };
            let callbacks = self.build_favorites_explorer_callbacks(cx);
            Some(render_favorites_explorer(
                FavoritesExplorerProps {
                    view_mode: self.fav_view_mode,
                    groups: &self.groups,
                    clips: &clips,
                    nodes: &nodes,
                    current_folder: self.fav_current_folder,
                    selected_folder: self.fav_selected_folder,
                    active_row_index: if self.fav_show_folder_overview {
                        None
                    } else {
                        self.active_index
                    },
                    pointer_hovered_row_index: self.pointer_hovered_index,
                    any_expanded: !self.fav_expanded_folders.is_empty(),
                    folder_input: &self.fav_folder_input,
                    folder_error: self.fav_folder_error.as_deref(),
                    scroll_handle: &self.fav_scroll_handle,
                    search_query: &self.search_query,
                    slim_visual,
                    ui_scale,
                    runtime: &self.runtime,
                },
                &palette,
                &callbacks,
            ))
        } else {
            None
        };

        let footer_hint = if is_favorites {
            t!("favorites_explorer.footer_hint").to_string()
        } else if self.active_group.is_some() {
            t!("groups.filter_active_hint").to_string()
        } else if slim_visual {
            t!("footer.slim_hint").to_string()
        } else {
            t!("footer.dual_hint").to_string()
        };

        let status_dot_color = if is_paused {
            palette.accent_amber
        } else {
            palette.accent_green
        };
        let status_label = if is_paused {
            t!("footer.paused").to_string()
        } else if slim_visual {
            t!("footer.docked_right").to_string()
        } else {
            t!("footer.encrypted_local").to_string()
        };

        div()
            .id("clipboardx-history-root")
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::handle_capture_key_down))
            .relative()
            .size_full()
            .font_family(ui_font_family())
            .text_color(palette.text_primary)
            .flex()
            .flex_col()
            .overflow_hidden()
            // 1. Topbar (full-width search input + borderless icon actions)
            .child(
                div()
                    .w_full()
                    .pt(px(10.0))
                    .pb(px(6.0))
                    .pl(px(if slim_visual { 10.0 } else { 14.0 }))
                    .pr(px(if slim_visual { 10.0 } else { 12.0 }))
                    .flex()
                    .items_center()
                    .gap(px(if slim_visual { 6.0 } else { 8.0 }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(spx(ui_scale, 26.0)))
                            .rounded(px(8.0))
                            .bg(palette.bg_input)
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(app_icon(
                                AppIcon::Search,
                                spx(ui_scale, if slim_visual { 12.0 } else { 13.0 }),
                                palette.text_muted,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(spx(ui_scale, 11.5)))
                                    .line_height(px(spx(ui_scale, 15.0)))
                                    .child(input_shield(
                                        "history-search-shield",
                                        Input::new(&self.search_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .focus_bordered(false)
                                            .cleanable(true)
                                            .text_size(px(spx(ui_scale, 11.5)))
                                            .into_any_element(),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(if slim_visual { 2.0 } else { 4.0 }))
                            .flex_shrink_0()
                            .child(pin_window_topbar_btn(
                                "btn-pin-window",
                                window_pinned,
                                &palette,
                                slim_visual,
                                cx.listener(|this, _, _, _| {
                                    (this.on_request)(PanelRequest::ToggleWindowPin);
                                }),
                            ))
                            .child(clean_topbar_icon_btn(
                                "btn-compact",
                                if self.is_slim {
                                    AppIcon::ExpandSidebar
                                } else {
                                    AppIcon::CollapseSidebar
                                },
                                palette.text_secondary,
                                None,
                                &palette,
                                slim_visual,
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_compact(window, cx);
                                }),
                            ))
                            .child(settings_topbar_icon_btn(
                                "btn-settings",
                                has_update_badge,
                                &palette,
                                slim_visual,
                                cx.listener(|this, _, _, _| {
                                    if this.runtime.update_status().has_actionable_update() {
                                        (this.on_request)(PanelRequest::OpenSettingsAbout);
                                    } else {
                                        (this.on_request)(PanelRequest::OpenSettings);
                                    }
                                }),
                            ))
                            .child(clean_topbar_icon_btn(
                                "btn-close",
                                AppIcon::Close,
                                palette.text_secondary,
                                None,
                                &palette,
                                slim_visual,
                                cx.listener(|this, _, _, _| {
                                    (this.on_request)(PanelRequest::HideWindow);
                                }),
                            )),
                    ),
            )
            // 2. 6-Tab Filter Strip
            .child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .pb(px(if slim_visual { 6.0 } else { 8.0 }))
                    .px(px(if slim_visual { 10.0 } else { 14.0 }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(if slim_visual { 2.0 } else { 4.0 }))
                            .children(tabs.iter().copied().map(|tab| {
                                let active = self.active_tab == tab;
                                let label = t!(tab.i18n_key()).to_string();

                                div()
                                    .id(SharedString::from(format!("tab-{}", tab.i18n_key())))
                                    .cursor_pointer()
                                    .px(px(if slim_visual { 8.0 } else { 9.0 }))
                                    .py(px(3.0))
                                    .rounded(px(7.0))
                                    .bg(if active {
                                        palette.bg_selected
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                                    .flex()
                                    .items_center()
                                    .text_size(px(spx(ui_scale, 11.0)))
                                    .line_height(px(spx(ui_scale, 14.0)))
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active {
                                        palette.accent_blue
                                    } else {
                                        palette.text_muted
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, _| {
                                        reset_blind_drag_click_guard();
                                    })
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if !is_blind_dragging() && !was_blind_drag_consumed() {
                                                this.switch_filter_tab(tab, cx);
                                            }
                                        }),
                                    )
                                    .child(label)
                            })),
                    )
                    .child(div().id("filter-drag-spacer").flex_1().h_full())
                    .when(!slim_visual, |el| {
                        let active_group_name = self
                            .active_group
                            .and_then(|gid| format_group_path(&self.groups, gid));
                        let group_btn_label = match &active_group_name {
                            Some(name) => t!("groups.filter_active", name = name).to_string(),
                            None => t!("groups.filter_btn").to_string(),
                        };
                        let group_active = active_group_name.is_some() || self.group_popover_open;

                        el.child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .when(!is_favorites, |row| {
                                    row.child(
                                        div()
                                            .id("filter-group-dropdown-btn")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(2.5))
                                            .rounded(px(6.0))
                                            .bg(if group_active {
                                                palette.accent_blue_soft
                                            } else {
                                                gpui_kit::transparent_black()
                                            })
                                            .hover(|s| {
                                                if group_active {
                                                    s
                                                } else {
                                                    s.bg(palette.bg_hover)
                                                }
                                            })
                                            .text_size(px(10.0))
                                            .line_height(px(13.0))
                                            .font_weight(if group_active {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if group_active {
                                                palette.accent_blue
                                            } else {
                                                palette.text_muted
                                            })
                                            .on_mouse_down(MouseButton::Left, |_, _, _| {
                                                reset_blind_drag_click_guard();
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if !was_blind_drag_consumed() {
                                                    this.context_menu = None;
                                                    this.group_popover_open =
                                                        !this.group_popover_open;
                                                    cx.notify();
                                                }
                                            }))
                                            .child(group_btn_label),
                                    )
                                })
                                .child(
                                    div()
                                        .id("filter-count-drag")
                                        .text_size(px(10.0))
                                        .line_height(px(13.0))
                                        .text_color(palette.text_muted)
                                        .child(count_text),
                                ),
                        )
                    }),
            )
            // 2.5 In-App Update Notification Banner (dismissible per session)
            .when_some(update_banner_info, |el, info| {
                let banner_bg = if update_is_ready {
                    palette.accent_blue_soft
                } else {
                    palette.accent_green_soft
                };
                let accent_fg = if update_is_ready {
                    palette.accent_blue
                } else {
                    palette.accent_green
                };
                let title_str = if update_is_ready {
                    t!("settings.about.banner_ready", version = info.version).to_string()
                } else if update_is_downloading {
                    t!("settings.about.banner_downloading", version = info.version).to_string()
                } else {
                    t!("settings.about.banner_available", version = info.version).to_string()
                };
                let summary_opt = if slim_visual || update_is_ready || update_is_downloading {
                    None
                } else {
                    info.headline_note()
                };
                let cta_label = if update_is_ready {
                    t!("settings.about.banner_restart_btn").to_string()
                } else {
                    t!("settings.about.banner_view_btn").to_string()
                };
                let rt_dismiss = Rc::clone(&self.runtime);
                let rt_apply = Rc::clone(&self.runtime);
                let on_req_banner = Rc::clone(&self.on_request);
                let on_req_cta = Rc::clone(&self.on_request);

                el.child(
                    div()
                        .w_full()
                        .px(px(if slim_visual { 8.0 } else { 12.0 }))
                        .pb(px(6.0))
                        .child(
                            div()
                                .id("main-update-banner")
                                .w_full()
                                .h(px(28.0))
                                .pl(px(10.0))
                                .pr(px(6.0))
                                .rounded(px(7.0))
                                .bg(banner_bg)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .on_mouse_down(MouseButton::Left, |_, _, _| {
                                    reset_blind_drag_click_guard();
                                })
                                .on_click(move |_, _, _| {
                                    if !was_blind_drag_consumed() {
                                        (on_req_banner)(PanelRequest::OpenSettingsAbout);
                                    }
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(app_icon(AppIcon::NewVer, 12.0, accent_fg))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.5))
                                                .line_height(px(14.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(accent_fg)
                                                .child(title_str),
                                        )
                                        .when_some(summary_opt, |row, summary| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(10.5))
                                                    .line_height(px(14.0))
                                                    .text_color(palette.text_muted)
                                                    .child("·"),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(10.5))
                                                    .line_height(px(14.0))
                                                    .text_color(palette.text_secondary)
                                                    .child(summary),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .id("main-update-banner-cta")
                                                .cursor_pointer()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(5.0))
                                                .bg(accent_fg)
                                                .text_size(px(9.5))
                                                .line_height(px(13.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(palette.accent_on_primary)
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    reset_blind_drag_click_guard();
                                                    cx.stop_propagation();
                                                })
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    if !was_blind_drag_consumed() {
                                                        if update_is_ready {
                                                            if let Ok(true) =
                                                                rt_apply.apply_staged_update()
                                                            {
                                                                cx.quit();
                                                            }
                                                        } else {
                                                            (on_req_cta)(
                                                                PanelRequest::OpenSettingsAbout,
                                                            );
                                                        }
                                                    }
                                                })
                                                .child(cta_label),
                                        )
                                        .child(
                                            div()
                                                .id("main-update-banner-dismiss")
                                                .cursor_pointer()
                                                .size(px(18.0))
                                                .rounded(px(4.0))
                                                .hover(|s| s.bg(palette.bg_hover))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    reset_blind_drag_click_guard();
                                                    cx.stop_propagation();
                                                })
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    if !was_blind_drag_consumed() {
                                                        rt_dismiss.dismiss_update_banner();
                                                    }
                                                })
                                                .child(app_icon(
                                                    AppIcon::Close,
                                                    9.0,
                                                    palette.text_muted,
                                                )),
                                        ),
                                ),
                        ),
                )
            })
            // 3. History List + Right Preview Pane
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pb(px(6.0))
                    .px(px(if slim_visual { 8.0 } else { 10.0 }))
                    .flex()
                    .gap(px(body_gap))
                    .child(
                        div()
                            .when(show_right, |el| el.w(px(left_list_width)).flex_shrink_0())
                            .when(!show_right, |el| el.flex_1().min_w_0())
                            .h_full()
                            .overflow_hidden()
                            .child(if let Some(explorer) = favorites_explorer_el.take() {
                                explorer
                            } else if slim_visual && rows_snapshot.is_empty() {
                                render_slim_empty_state(&palette)
                            } else {
                                let total_count_for_list = self.total_count;
                                let fetch_limit_for_list = self.fetch_limit;
                                list(self.list_state.clone(), move |ix, _window, cx| {
                                    let Some(entry) = rows_snapshot.get(ix) else {
                                        return div().into_any_element();
                                    };
                                    if ix + 15 >= rows_snapshot.len()
                                        && rows_snapshot.len() >= fetch_limit_for_list
                                        && (rows_snapshot.len() as u64) < total_count_for_list
                                        && fetch_limit_for_list < MAX_FETCH_LIMIT
                                    {
                                        let weak_more = list_weak.clone();
                                        cx.defer(move |cx| {
                                            let _ = weak_more.update(cx, |panel, cx| {
                                                let _ = panel.maybe_load_more(cx);
                                            });
                                        });
                                    }
                                    let is_active = active_index == Some(ix);
                                    let is_pointer_hovered = pointer_hovered_index == Some(ix);

                                    let weak_act = list_weak.clone();
                                    let on_activate: RowIndexCb =
                                        Rc::new(move |idx, cx: &mut App| {
                                            let _ = weak_act.update(cx, |panel, cx| {
                                                panel.select_index(idx, cx);
                                                panel.activate_selected(false);
                                            });
                                        });

                                    let weak_hov = list_weak.clone();
                                    let on_hover: RowHoverCb =
                                        Rc::new(move |idx, entered, cx: &mut App| {
                                            let _ = weak_hov.update(cx, |panel, cx| {
                                                if panel.context_menu.is_some() {
                                                    return;
                                                }
                                                let (next_active, next_pointer) = next_hover_state(
                                                    panel.active_index,
                                                    panel.pointer_hovered_index,
                                                    idx,
                                                    entered,
                                                );
                                                let active_changed =
                                                    panel.active_index != next_active;
                                                let pointer_changed =
                                                    panel.pointer_hovered_index != next_pointer;
                                                if !active_changed && !pointer_changed {
                                                    return;
                                                }
                                                panel.active_index = next_active;
                                                panel.pointer_hovered_index = next_pointer;

                                                if !panel.is_slim && !panel.is_editing_inline() {
                                                    if active_changed {
                                                        panel.load_preview_entry();
                                                    }
                                                } else if panel.is_slim {
                                                    let hover_req = next_pointer.and_then(|ix| {
                                                        panel.hover_preview_request_for_index(
                                                            ix, false,
                                                        )
                                                    });
                                                    (panel.on_request)(PanelRequest::HoverPreview(
                                                        hover_req,
                                                    ));
                                                }
                                                cx.notify();
                                            });
                                        });

                                    let weak_ctx = list_weak.clone();
                                    let on_context_menu: RowContextMenuCb =
                                        Rc::new(move |idx, pos, cx: &mut App| {
                                            let _ = weak_ctx.update(cx, |panel, cx| {
                                                (panel.on_request)(PanelRequest::HoverPreview(
                                                    None,
                                                ));
                                                panel.select_index(idx, cx);
                                                panel.pointer_hovered_index = None;
                                                panel.context_menu = Some(ContextMenuState {
                                                    row_index: idx,
                                                    position: pos,
                                                });
                                                cx.notify();
                                            });
                                        });

                                    match entry {
                                        RowEntry::Clip(summary) => {
                                            let thumb = if summary.kind == ClipKind::Image {
                                                runtime_for_list
                                                    .cached_image_thumb(summary.id)
                                                    .map(|cached| cached.image)
                                            } else {
                                                None
                                            };
                                            let group_label_owned =
                                                summary.group_id.and_then(|gid| {
                                                    format_group_path(&groups_for_list, gid)
                                                });
                                            let actions = ClipRowActions {
                                                on_activate,
                                                on_hover,
                                                on_context_menu,
                                            };
                                            render_clip_row(
                                                ClipRowProps {
                                                    ix,
                                                    summary,
                                                    thumb,
                                                    group_label: group_label_owned.as_deref(),
                                                    search_query: &search_query_for_list,
                                                    is_active,
                                                    is_pointer_hovered,
                                                    slim_visual,
                                                    ui_scale,
                                                },
                                                &list_palette,
                                                actions,
                                            )
                                        }
                                    }
                                })
                                .size_full()
                                .into_any_element()
                            }),
                    )
                    .when(show_right, |el| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .overflow_hidden()
                                .when_some(right_pane, |d, pane| d.child(pane)),
                        )
                    }),
            )
            // 4. Compact Status Footer
            .child(
                div()
                    .id("history-footer-drag")
                    .w_full()
                    .pt(px(2.0))
                    .pb(px(8.0))
                    .px(px(if slim_visual { 12.0 } else { 14.0 }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(footer_hint),
                    )
                    .child(
                        div()
                            .id("footer-status-pill")
                            .when(is_paused, |el| el.cursor_pointer())
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_paused && !was_blind_drag_consumed() {
                                    let _ = this.runtime.toggle_pause();
                                    cx.notify();
                                }
                            }))
                            .child(div().size(px(6.0)).rounded(px(999.0)).bg(status_dot_color))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .child(status_label),
                            ),
                    ),
            )
            .when_some(group_popover_overlay, |el, overlay| el.child(overlay))
            .when_some(folder_context_overlay, |el, overlay| el.child(overlay))
            .when_some(context_overlay, |el, overlay| el.child(overlay))
    }
}

impl HistoryPanel {
    /// Renders the floating group filter popover anchored under the filter strip.
    fn render_group_popover_overlay(
        &self,
        slim_visual: bool,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if !self.group_popover_open || slim_visual || self.active_tab == FilterTab::Favorites {
            return None;
        }

        let flat_groups = flatten_groups_hierarchy(&self.groups);

        let mut card = div()
            .id("group-popover-card")
            .occlude()
            .absolute()
            .right(px(28.0))
            .top(px(68.0))
            .w(px(192.0))
            .rounded(px(10.0))
            .bg(palette.bg_surface)
            .shadow(palette.window_shadows())
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child({
                let active = self.active_group.is_none();
                div()
                    .id("group-pop-all")
                    .cursor_pointer()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(if active {
                        palette.accent_blue_soft
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                    .px(px(8.0))
                    .py(px(5.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.active_group = None;
                        this.group_popover_open = false;
                        this.refresh_items(cx);
                    }))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                palette.accent_blue
                            } else {
                                palette.text_primary
                            })
                            .child(t!("groups.all").to_string()),
                    )
            });

        let mut scroll_list = div()
            .id("group-popover-scroll")
            .max_h(px(208.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0));

        for opt in &flat_groups {
            let gid = opt.id;
            let active = self.active_group == Some(gid);
            let indent_pl = 8.0 + (opt.depth.min(5) as f32) * 12.0;
            scroll_list = scroll_list.child(
                div()
                    .id(SharedString::from(format!("group-pop-{}", gid.0)))
                    .cursor_pointer()
                    .w_full()
                    .flex_shrink_0()
                    .rounded(px(7.0))
                    .bg(if active {
                        palette.accent_blue_soft
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                    .pl(px(indent_pl))
                    .pr(px(8.0))
                    .py(px(5.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_group = Some(gid);
                        this.group_popover_open = false;
                        this.refresh_items(cx);
                    }))
                    .child(kit_icon(
                        IconName::Folder,
                        11.5,
                        if active {
                            palette.accent_blue
                        } else {
                            palette.accent_amber
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                palette.accent_blue
                            } else {
                                palette.text_primary
                            })
                            .truncate()
                            .child(opt.name.clone()),
                    ),
            );
        }

        if flat_groups.is_empty() {
            scroll_list = scroll_list.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_size(px(10.0))
                    .text_color(palette.text_muted)
                    .child(t!("groups.empty").to_string()),
            );
        }

        card = card.child(scroll_list);

        card = card.child(
            div()
                .id("group-pop-new")
                .cursor_pointer()
                .mt(px(3.0))
                .w_full()
                .rounded(px(7.0))
                .bg(palette.bg_elevated)
                .hover(|s| s.bg(palette.bg_hover))
                .px(px(8.0))
                .py(px(5.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.0))
                .line_height(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.accent_blue)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.group_popover_open = false;
                    this.open_note_and_group_editor(false, window, cx);
                }))
                .child(t!("groups.new_btn").to_string()),
        );

        Some(
            div()
                .id("group-popover-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.group_popover_open = false;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.group_popover_open = false;
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    /// Renders the right-click context menu for folders or empty space inside Favorites Explorer.
    fn render_folder_context_menu_overlay(
        &self,
        slim_visual: bool,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let (target_opt, pos) = self.fav_folder_context_menu?;
        let folder = target_opt.and_then(|gid| self.groups.iter().find(|g| g.id == gid).cloned());

        let cfg = self.runtime.snapshot_config();
        let win_w = if slim_visual {
            cfg.scaled_slim_width()
        } else {
            cfg.scaled_dual_width()
        };
        let win_h = cfg.scaled_window_height();
        let menu_w = 160.0_f32;
        let item_count = match &folder {
            Some(f) if f.parent_id.is_some() => 5,
            Some(_) => 4,
            None => 1,
        };
        let menu_h = context_menu_height(item_count);

        let shadow_margin = crate::shell::WINDOW_SHADOW_MARGIN;
        let raw_x: f32 = f32::from(pos.x) - shadow_margin;
        let raw_y: f32 = f32::from(pos.y) - shadow_margin;
        let (left, top) = clamp_context_menu_origin(raw_x, raw_y, win_w, win_h, menu_w, menu_h);

        let mut card = div()
            .id("fav-folder-context-menu-card")
            .occlude()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_w))
            .rounded(px(9.0))
            .bg(palette.bg_surface)
            .shadow(palette.window_shadows())
            .p(px(CONTEXT_MENU_PAD_Y))
            .flex()
            .flex_col()
            .gap(px(CONTEXT_MENU_ITEM_GAP))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });

        if let Some(f) = folder {
            let gid = f.id;
            let fname = f.name.clone();
            let has_parent = f.parent_id.is_some();
            card = card
                .child(ctx_menu_item(
                    "fctx-open",
                    IconName::FolderOpen,
                    &t!("favorites_explorer.open_folder"),
                    palette.text_primary,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.fav_folder_context_menu = None;
                        this.fav_view_mode = ExplorerViewMode::Folder;
                        this.fav_current_folder = Some(gid);
                        this.fav_selected_folder = Some(gid);
                        this.fav_show_folder_overview = true;
                        cx.notify();
                    }),
                ))
                .child(ctx_menu_item(
                    "fctx-new-sub",
                    IconName::FolderPlus,
                    &t!("favorites_explorer.new_subfolder"),
                    palette.accent_blue,
                    palette,
                    cx.listener(move |this, _, win, cx| {
                        this.start_fav_create_folder(Some(gid), win, cx);
                    }),
                ))
                .child(ctx_menu_item(
                    "fctx-rename",
                    IconName::Pencil,
                    &t!("favorites_explorer.rename_folder"),
                    palette.text_primary,
                    palette,
                    cx.listener(move |this, _, win, cx| {
                        this.start_fav_rename_folder(gid, win, cx);
                    }),
                ))
                .when(has_parent, |el| {
                    let fname_move = fname.clone();
                    el.child(ctx_menu_item(
                        "fctx-move-root",
                        IconName::CornerUpLeft,
                        &t!("favorites_explorer.move_to_root"),
                        palette.text_primary,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.fav_folder_context_menu = None;
                            this.handle_fav_drop(
                                ExplorerDragPayload::Folder {
                                    id: gid,
                                    name: fname_move.clone(),
                                },
                                None,
                                cx,
                            );
                        }),
                    ))
                })
                .child(ctx_menu_item(
                    "fctx-delete",
                    IconName::Trash,
                    &t!("favorites_explorer.delete_folder"),
                    palette.accent_red,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        this.delete_fav_folder(gid, cx);
                    }),
                ));
        } else {
            let parent_for_new = if self.fav_view_mode == ExplorerViewMode::Folder {
                self.fav_current_folder
            } else {
                None
            };
            card = card.child(ctx_menu_item(
                "fctx-new-root",
                IconName::FolderPlus,
                &t!("favorites_explorer.new_folder"),
                palette.accent_blue,
                palette,
                cx.listener(move |this, _, win, cx| {
                    this.start_fav_create_folder(parent_for_new, win, cx);
                }),
            ));
        }

        Some(
            div()
                .id("fav-folder-context-menu-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.fav_folder_context_menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.fav_folder_context_menu = None;
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    /// Renders a borderless elevated context menu on right-click with automatic viewport clamping.
    fn render_context_menu_overlay(
        &self,
        slim_visual: bool,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let menu_state = self.context_menu.as_ref()?;
        let row = self.rows.get(menu_state.row_index)?.clone();

        let cfg = self.runtime.snapshot_config();
        let win_w = if slim_visual {
            cfg.scaled_slim_width()
        } else {
            cfg.scaled_dual_width()
        };
        let win_h = cfg.scaled_window_height();
        let menu_w = 168.0_f32;
        let item_count = match &row {
            RowEntry::Clip(s) => {
                // Base 8 items: paste, paste_plain, copy_only, pin_to_screen, favorite, alias, group, delete.
                let mut count = 8usize;
                if !s.ocr_text.trim().is_empty() {
                    count += 1;
                }
                if matches!(s.kind, ClipKind::Text | ClipKind::RichText) {
                    count += 1;
                }
                count
            }
        };
        let menu_h = context_menu_height(item_count);

        // Convert window-space click coordinates into the visual shell coordinate space
        // by subtracting the outer transparent shadow margin so the menu aligns under the cursor.
        let shadow_margin = crate::shell::WINDOW_SHADOW_MARGIN;
        let raw_x: f32 = f32::from(menu_state.position.x) - shadow_margin;
        let raw_y: f32 = f32::from(menu_state.position.y) - shadow_margin;
        let (left, top) = clamp_context_menu_origin(raw_x, raw_y, win_w, win_h, menu_w, menu_h);

        let mut card = div()
            .id("context-menu-card")
            .occlude()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_w))
            .rounded(px(9.0))
            .bg(palette.bg_surface)
            .shadow(palette.window_shadows())
            .p(px(CONTEXT_MENU_PAD_Y))
            .flex()
            .flex_col()
            .gap(px(CONTEXT_MENU_ITEM_GAP))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });

        match row {
            RowEntry::Clip(summary) => {
                let id = summary.id;
                let is_pinned = summary.is_pinned;
                let ocr_text = summary.ocr_text.trim().to_owned();
                card = card
                    .child(ctx_menu_item(
                        "ctx-paste",
                        IconName::CornerDownLeft,
                        &t!("context_menu.paste"),
                        palette.text_primary,
                        palette,
                        cx.listener(move |this, _, _, _| {
                            this.context_menu = None;
                            let _ = this.runtime.execute_paste(id, false, false);
                            (this.on_request)(PanelRequest::AfterPaste);
                        }),
                    ))
                    .child(ctx_menu_item(
                        "ctx-paste-plain",
                        IconName::FileText,
                        &t!("context_menu.paste_plain"),
                        palette.text_primary,
                        palette,
                        cx.listener(move |this, _, _, _| {
                            this.context_menu = None;
                            let _ = this.runtime.execute_paste(id, true, false);
                            (this.on_request)(PanelRequest::AfterPaste);
                        }),
                    ))
                    .child(ctx_menu_item(
                        "ctx-copy-only",
                        IconName::Copy,
                        &t!("context_menu.copy_only"),
                        palette.text_primary,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let _ = this.runtime.execute_paste(id, false, true);
                            cx.notify();
                        }),
                    ))
                    .child(ctx_menu_item(
                        "ctx-pin-screen",
                        IconName::Pin,
                        &t!("context_menu.pin_to_screen"),
                        palette.accent_blue,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            (this.on_request)(PanelRequest::PinToScreen(id));
                            cx.notify();
                        }),
                    ))
                    .when(!ocr_text.is_empty(), |el| {
                        let ocr_copy = ocr_text.clone();
                        el.child(ctx_menu_item(
                            "ctx-copy-ocr",
                            IconName::ScanText,
                            &t!("context_menu.copy_ocr"),
                            palette.accent_purple,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                this.context_menu = None;
                                let payload = clipboardx_model::ClipboardPayload::Text {
                                    plain: ocr_copy.clone(),
                                };
                                let _ = PlatformBridge::write_clipboard(
                                    this.runtime.platform.as_ref(),
                                    &payload,
                                );
                                cx.notify();
                            }),
                        ))
                    })
                    .child(ctx_menu_item(
                        "ctx-favorite",
                        if is_pinned {
                            IconName::StarOff
                        } else {
                            IconName::Star
                        },
                        &if is_pinned {
                            t!("context_menu.unfavorite")
                        } else {
                            t!("context_menu.favorite")
                        },
                        palette.text_primary,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let _ = this.runtime.service.toggle_pin(id);
                            this.refresh_items(cx);
                        }),
                    ))
                    .child(ctx_menu_item(
                        "ctx-alias",
                        IconName::Pencil,
                        &t!("context_menu.edit_alias"),
                        palette.text_primary,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.context_menu = None;
                            this.begin_alias_edit(win, cx);
                        }),
                    ))
                    .child(ctx_menu_item(
                        "ctx-group",
                        IconName::FolderInput,
                        &if is_pinned {
                            t!("favorites_explorer.move_to_folder")
                        } else {
                            t!("favorites_explorer.favorite_to_folder")
                        },
                        palette.accent_amber,
                        palette,
                        cx.listener(|this, _, win, cx| {
                            this.context_menu = None;
                            this.begin_favorite_to_folder(win, cx);
                        }),
                    ))
                    .when(
                        matches!(summary.kind, ClipKind::Text | ClipKind::RichText),
                        |el| {
                            el.child(ctx_menu_item(
                                "ctx-edit-content",
                                IconName::FileCode,
                                "编辑内容",
                                palette.text_primary,
                                palette,
                                cx.listener(|this, _, win, cx| {
                                    this.context_menu = None;
                                    this.begin_content_edit(win, cx);
                                }),
                            ))
                        },
                    )
                    .child(ctx_menu_item(
                        "ctx-del",
                        IconName::Trash,
                        &t!("context_menu.delete"),
                        palette.accent_red,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.context_menu = None;
                            let _ = this.runtime.service.delete_item(id);
                            this.refresh_items(cx);
                        }),
                    ));
            }
        }

        Some(
            div()
                .id("context-menu-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        cx.notify();
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }

    fn build_right_pane(
        &self,
        cached_image: Option<Arc<Image>>,
        copied_badge: Option<&str>,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        // Inline multi-line content editor for text/code clip items.
        if self.content_editing_id.is_some() {
            return self.render_content_editor_card(palette, cx);
        }

        // Unified note (alias) and group assignment card.
        if let Some(target_item_id) = self.alias_editing_id.or(self.group_editing_id) {
            return self.render_note_and_group_card(target_item_id, palette, cx);
        }

        // Folder overview card when browsing a selected folder in Favorites Explorer.
        if self.active_tab == FilterTab::Favorites
            && self.fav_show_folder_overview
            && let Some(folder) = self
                .fav_selected_folder
                .and_then(|gid| self.groups.iter().find(|g| g.id == gid))
        {
            let clips = self.favorites_clip_rows();
            let callbacks = self.build_favorites_explorer_callbacks(cx);
            return render_folder_overview_card(folder, &self.groups, &clips, palette, &callbacks);
        }

        let runtime_copy = Rc::clone(&self.runtime);
        let on_req_copy = Rc::clone(&self.on_request);
        let runtime_snippet = Rc::clone(&self.runtime);
        let runtime_ocr = Rc::clone(&self.runtime);
        let runtime_pin = Rc::clone(&self.runtime);
        let runtime_del = Rc::clone(&self.runtime);
        let weak_snippet = cx.weak_entity();
        let weak_save_img = cx.weak_entity();
        let weak_alias = cx.weak_entity();
        let weak_group = cx.weak_entity();
        let weak_scale = cx.weak_entity();

        let group_name_owned = self.selected_item.as_ref().and_then(|item| {
            item.summary
                .group_id
                .and_then(|gid| format_group_path(&self.groups, gid))
        });
        let group_name = group_name_owned.as_deref();

        let callbacks = PreviewCallbacks {
            on_copy: Rc::new(move |id, plain| {
                if was_blind_drag_consumed() {
                    return;
                }
                if let Err(err) = runtime_copy.execute_paste(id, plain, false) {
                    tracing::warn!(error = %err, "preview paste action failed");
                }
                (on_req_copy)(PanelRequest::AfterPaste);
            }),
            on_copy_snippet: Rc::new(move |key, text, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let payload = ClipboardPayload::Text { plain: text };
                let _ =
                    PlatformBridge::write_clipboard(runtime_snippet.platform.as_ref(), &payload);
                let _ = weak_snippet.update(cx, |panel, cx| {
                    panel.record_copied_feedback(key.to_string(), cx);
                });
            }),
            on_open_url: Rc::new(|url| {
                if was_blind_drag_consumed() {
                    return;
                }
                if let Err(err) = open_external_url(&url) {
                    tracing::warn!(error = %err, "open external URL failed");
                }
            }),
            on_reveal_file: Rc::new(|path| {
                if was_blind_drag_consumed() {
                    return;
                }
                if let Err(err) = reveal_file_in_os(&path) {
                    tracing::warn!(error = %err, "reveal file in OS failed");
                }
            }),
            on_save_image: Rc::new(move |id, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_save_img.update(cx, |panel, cx| {
                    panel.save_image_to_disk(id, cx);
                });
            }),
            on_toggle_image_scale: Rc::new(move |cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_scale.update(cx, |p, cx| {
                    p.image_actual_size = !p.image_actual_size;
                    cx.notify();
                });
            }),
            on_run_ocr: Rc::new(move |id| {
                if was_blind_drag_consumed() {
                    return;
                }
                runtime_ocr.trigger_ocr_now(id);
            }),
            on_toggle_pin: Rc::new(move |id| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = runtime_pin.service.toggle_pin(id);
                runtime_pin.notify_ui(crate::state::UiEvent::HistoryUpdated);
            }),
            on_pin_to_screen: Rc::new({
                let on_req_pin_screen = Rc::clone(&self.on_request);
                move |id| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    (on_req_pin_screen)(PanelRequest::PinToScreen(id));
                }
            }),
            on_edit_alias: Rc::new(move |window, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_alias.update(cx, |p, cx| {
                    p.begin_alias_edit(window, cx);
                });
            }),
            on_edit_group: Rc::new(move |window, cx| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = weak_group.update(cx, |p, cx| {
                    p.begin_group_edit(window, cx);
                });
            }),
            on_edit_content: Rc::new({
                let weak_content = cx.weak_entity();
                move |window, cx| {
                    if was_blind_drag_consumed() {
                        return;
                    }
                    let _ = weak_content.update(cx, |p, cx| {
                        p.begin_content_edit(window, cx);
                    });
                }
            }),
            on_delete: Rc::new(move |id| {
                if was_blind_drag_consumed() {
                    return;
                }
                let _ = runtime_del.service.delete_item(id);
                runtime_del.notify_ui(crate::state::UiEvent::HistoryUpdated);
            }),
        };

        let active_ocr_tag = self.runtime.active_ocr_short_name();
        let ocr_running = self
            .selected_item
            .as_ref()
            .is_some_and(|it| self.runtime.is_ocr_running(it.summary.id));

        render_preview_card(
            PreviewRenderProps {
                item: self.selected_item.as_ref(),
                prepared: self.prepared_preview.as_ref(),
                has_items: !self.rows.is_empty(),
                image_preview: cached_image,
                image_actual_size: self.image_actual_size,
                group_name,
                copied_badge,
                native_ocr_tag: &active_ocr_tag,
                ocr_running,
                search_query: &self.search_query,
                ui_scale: self.runtime.snapshot_config().ui_scale_factor(),
            },
            palette,
            &callbacks,
        )
    }

    /// Renders the unified note (alias) and group management card in the right pane.
    fn render_note_and_group_card(
        &self,
        target_item_id: ClipItemId,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let current_gid = self
            .selected_item
            .as_ref()
            .and_then(|it| it.summary.group_id);
        let (ctx_tag, ctx_bg, ctx_fg, ctx_preview) = self
            .selected_item
            .as_ref()
            .map(|it| {
                let (tag, bg, fg) = match it.summary.kind {
                    ClipKind::Image => ("IMG", palette.accent_purple_soft, palette.accent_purple),
                    ClipKind::Files => ("FILE", palette.bg_elevated, palette.text_secondary),
                    ClipKind::Text | ClipKind::RichText => match it.summary.subtype {
                        SmartSubtype::Json => {
                            ("JSON", palette.accent_green_soft, palette.accent_green)
                        }
                        SmartSubtype::Code => {
                            ("CODE", palette.accent_purple_soft, palette.accent_purple)
                        }
                        SmartSubtype::Url => ("URL", palette.accent_blue_soft, palette.accent_blue),
                        SmartSubtype::Jwt => {
                            ("JWT", palette.accent_amber_soft, palette.accent_amber)
                        }
                        SmartSubtype::Color => {
                            ("CLR", palette.accent_blue_soft, palette.accent_blue)
                        }
                        _ => ("TXT", palette.bg_elevated, palette.text_secondary),
                    },
                };
                (tag, bg, fg, it.summary.preview_text.clone())
            })
            .unwrap_or((
                "TXT",
                palette.bg_elevated,
                palette.text_secondary,
                String::new(),
            ));

        let alias_len = self.alias_input.read(cx).value().chars().count();
        let flat_groups = flatten_groups_hierarchy(&self.groups);
        let group_count = flat_groups.len();
        let current_folder_label = current_gid.and_then(|gid| format_group_path(&self.groups, gid));
        let card_title = if self.group_editor_favorite_mode {
            t!("favorites_explorer.card_title_favorite").to_string()
        } else {
            "备注与分类目录".to_owned()
        };

        let mut group_tree = div().w_full().flex().flex_col().gap(px(2.0)).child({
            let active = current_gid.is_none();
            div()
                .id("group-chip-none")
                .cursor_pointer()
                .w_full()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .bg(if active {
                    palette.accent_blue_soft
                } else {
                    palette.bg_code
                })
                .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !was_blind_drag_consumed() {
                        this.assign_item_group(target_item_id, None, cx);
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(kit_icon(
                            IconName::Star,
                            11.5,
                            if active {
                                palette.accent_blue
                            } else {
                                palette.text_muted
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .line_height(px(14.0))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if active {
                                    palette.accent_blue
                                } else {
                                    palette.text_secondary
                                })
                                .child(t!("favorites_explorer.root_folder_option").to_string()),
                        ),
                )
                .when(active, |el| {
                    el.child(kit_icon(IconName::Check, 11.0, palette.accent_blue))
                })
        });

        for opt in &flat_groups {
            let gid = opt.id;
            let active = current_gid == Some(gid);
            let indent_pl = 8.0 + (opt.depth.min(6) as f32) * 14.0;
            group_tree = group_tree.child(
                div()
                    .id(SharedString::from(format!("group-chip-{}", gid.0)))
                    .cursor_pointer()
                    .w_full()
                    .pl(px(indent_pl))
                    .pr(px(8.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .bg(if active {
                        palette.accent_blue_soft
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !was_blind_drag_consumed() {
                            this.assign_item_group(target_item_id, Some(gid), cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.delete_custom_group(gid, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(kit_icon(
                                if active {
                                    IconName::FolderOpen
                                } else {
                                    IconName::Folder
                                },
                                12.0,
                                if active {
                                    palette.accent_blue
                                } else {
                                    palette.accent_amber
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.0))
                                    .line_height(px(14.0))
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active {
                                        palette.accent_blue
                                    } else {
                                        palette.text_primary
                                    })
                                    .child(opt.name.clone()),
                            ),
                    )
                    .when(active, |el| {
                        el.child(kit_icon(IconName::Check, 11.0, palette.accent_blue))
                    }),
            );
        }

        div()
            .size_full()
            .rounded(px(12.0))
            .bg(palette.bg_surface)
            .pt(px(14.0))
            .px(px(16.0))
            .pb(px(12.0))
            .flex()
            .flex_col()
            .gap(px(9.0))
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().size(px(7.0)).rounded(px(999.0)).bg(
                                if self.group_editor_favorite_mode {
                                    palette.accent_amber
                                } else {
                                    palette.accent_blue
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .line_height(px(17.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .child(card_title),
                            ),
                    )
                    .child(
                        div()
                            .id("note-group-esc-btn")
                            .cursor_pointer()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .hover(|s| s.text_color(palette.text_primary))
                            .on_click(cx.listener(|this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.close_note_and_group_editor(win, cx);
                                }
                            }))
                            .child("Esc 返回预览"),
                    ),
            )
            // Target clip context preview strip
            .child(
                div()
                    .w_full()
                    .rounded(px(8.0))
                    .bg(palette.bg_code)
                    .px(px(10.0))
                    .py(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(ctx_bg)
                            .font_family(crate::theme::mono_font_family())
                            .text_size(px(9.0))
                            .line_height(px(12.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(ctx_fg)
                            .child(ctx_tag),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(palette.text_secondary)
                            .truncate()
                            .child(ctx_preview),
                    ),
            )
            // Section 1: Alias input
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child("自定义备注 / 别名（优先显示于列表首行）"),
                            )
                            .child(
                                div()
                                    .id("alias-clear-btn")
                                    .cursor_pointer()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .hover(|s| s.text_color(palette.text_primary))
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        this.alias_input
                                            .update(cx, |s, cx| s.set_value("", win, cx));
                                        cx.notify();
                                    }))
                                    .child("清空"),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(32.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div().flex_1().min_w_0().child(input_shield(
                                    "alias-input-shield",
                                    Input::new(&self.alias_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .focus_bordered(false)
                                        .into_any_element(),
                                )),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(crate::theme::mono_font_family())
                                    .text_size(px(9.0))
                                    .text_color(palette.text_muted)
                                    .child(format!("{alias_len}/40")),
                            ),
                    ),
            )
            // Section 2: Hierarchical Folder Tree + inline create (under root or selected folder)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .child(
                                        t!("favorites_explorer.card_section_folders").to_string(),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .child(format!("{group_count}")),
                            ),
                    )
                    .child(
                        div()
                            .id("group-chips-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(group_tree),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(30.0))
                            .rounded(px(8.0))
                            .bg(palette.bg_code)
                            .pl(px(8.0))
                            .pr(px(5.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when_some(current_folder_label, |el, folder_lbl| {
                                el.child(
                                    div()
                                        .flex_shrink_0()
                                        .max_w(px(90.0))
                                        .truncate()
                                        .px(px(5.0))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(palette.accent_amber_soft)
                                        .text_size(px(9.0))
                                        .line_height(px(12.0))
                                        .text_color(palette.accent_amber)
                                        .child(format!("{folder_lbl} /")),
                                )
                            })
                            .child(
                                div().flex_1().min_w_0().child(input_shield(
                                    "group-input-shield",
                                    Input::new(&self.group_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .focus_bordered(false)
                                        .into_any_element(),
                                )),
                            )
                            .child(
                                div()
                                    .id("group-create-btn")
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.commit_group_create(win, cx);
                                        }
                                    }))
                                    .child("+ 新建"),
                            ),
                    ),
            )
            // Footer actions
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .child(t!("favorites_explorer.card_footer_tip").to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("alias-cancel-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.close_note_and_group_editor(win, cx);
                                        }
                                    }))
                                    .child(t!("actions.cancel").to_string()),
                            )
                            .child(
                                div()
                                    .id("alias-save-btn")
                                    .cursor_pointer()
                                    .px(px(13.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.accent_blue)
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent_on_primary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.commit_alias_edit(win, cx);
                                        }
                                    }))
                                    .child("保存更改"),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Renders the inline multi-line text/code content editor in the right pane.
    fn render_content_editor_card(
        &self,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let current_val = self.content_input.read(cx).value();
        let line_count = current_val.lines().count().max(1);
        let char_count = current_val.chars().count();
        let (kind_badge, badge_bg, badge_fg) = self
            .selected_item
            .as_ref()
            .map(|it| match it.summary.subtype {
                SmartSubtype::Json => ("JSON", palette.accent_green_soft, palette.accent_green),
                SmartSubtype::Code => ("CODE", palette.accent_purple_soft, palette.accent_purple),
                SmartSubtype::Url => ("URL", palette.accent_blue_soft, palette.accent_blue),
                _ => ("TEXT", palette.bg_elevated, palette.text_secondary),
            })
            .unwrap_or(("TEXT", palette.bg_elevated, palette.text_secondary));

        div()
            .size_full()
            .rounded(px(12.0))
            .bg(palette.bg_surface)
            .pt(px(14.0))
            .px(px(16.0))
            .pb(px(12.0))
            .flex()
            .flex_col()
            .gap(px(9.0))
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded(px(999.0))
                                    .bg(palette.accent_green),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .line_height(px(17.0))
                                    .font_weight(ui_weight_bold())
                                    .text_color(palette.text_primary)
                                    .child("编辑内容"),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(badge_bg)
                                    .font_family(crate::theme::mono_font_family())
                                    .text_size(px(9.0))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(badge_fg)
                                    .child(kind_badge),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .id("content-edit-format-btn")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(9.0))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.format_content_editor(win, cx);
                                        }
                                    }))
                                    .child("格式化"),
                            )
                            .child(
                                div()
                                    .id("content-edit-trim-btn")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(9.0))
                                    .line_height(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.trim_content_editor(win, cx);
                                        }
                                    }))
                                    .child("去首尾空格"),
                            ),
                    ),
            )
            // Sunken multi-line editor well with top accent focus strip
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded(px(10.0))
                    .bg(palette.bg_code)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(div().w_full().h(px(2.0)).bg(palette.accent_blue))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .font_family(crate::theme::mono_font_family())
                            .text_size(px(11.0))
                            .child(input_shield(
                                "content-editor-shield",
                                Textarea::new(&self.content_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .h_full()
                                    .into_any_element(),
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .px(px(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.accent_blue)
                            .child(format!("编辑中 · {line_count} 行 · {char_count} 字符")),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .line_height(px(13.0))
                            .text_color(palette.text_muted)
                            .child("Esc 放弃 · Ctrl+Enter 保存"),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .id("content-edit-cancel")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.close_content_editor(win, cx);
                                        }
                                    }))
                                    .child(t!("actions.cancel").to_string()),
                            )
                            .child(
                                div()
                                    .id("content-edit-save-new")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(palette.bg_elevated)
                                    .hover(|s| s.bg(palette.bg_hover))
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .text_color(palette.text_secondary)
                                    .on_click(cx.listener(|this, _, win, cx| {
                                        if !was_blind_drag_consumed() {
                                            this.save_content_edit(true, false, win, cx);
                                        }
                                    }))
                                    .child(t!("preview.save_as_new").to_string()),
                            ),
                    )
                    .child(
                        div()
                            .id("content-edit-save-paste")
                            .cursor_pointer()
                            .px(px(13.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(palette.accent_blue)
                            .text_size(px(11.0))
                            .line_height(px(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent_on_primary)
                            .on_click(cx.listener(|this, _, win, cx| {
                                if !was_blind_drag_consumed() {
                                    this.save_content_edit(false, true, win, cx);
                                }
                            }))
                            .child(t!("preview.save_and_paste").to_string()),
                    ),
            )
            .into_any_element()
    }
}

struct ClipRowActions {
    on_activate: RowIndexCb,
    on_hover: RowHoverCb,
    on_context_menu: RowContextMenuCb,
}

/// Renders a `44px` history list row:
/// aligned `22x22` left slot (color dot / micro-thumb / monochrome hairline icon),
/// unified single `bg_hover` highlight resting on the last hovered row,
/// crisp title + subtle source line, and quiet right-aligned timestamp (or `Paste` in slim mode).
struct ClipRowProps<'a> {
    ix: usize,
    summary: &'a ClipSummary,
    thumb: Option<Arc<Image>>,
    group_label: Option<&'a str>,
    search_query: &'a str,
    is_active: bool,
    is_pointer_hovered: bool,
    slim_visual: bool,
    ui_scale: f32,
}

/// Renders a single clipboard history row inside the virtualized list.
fn render_clip_row(
    props: ClipRowProps<'_>,
    palette: &ThemePalette,
    actions: ClipRowActions,
) -> AnyElement {
    let ClipRowProps {
        ix,
        summary,
        thumb,
        group_label,
        search_query,
        is_active,
        is_pointer_hovered,
        slim_visual,
        ui_scale,
    } = props;
    let row_stride =
        (LayoutSpec::LIST_ROW_HEIGHT * ui_scale).round() + (4.0 * ui_scale).round().max(3.0);
    let row_bg = if is_active {
        palette.bg_selected
    } else if is_pointer_hovered {
        palette.bg_hover
    } else {
        gpui_kit::transparent_black()
    };

    let alias_trimmed = summary.alias.trim();
    let has_alias = !alias_trimmed.is_empty();
    let is_color = summary.subtype == SmartSubtype::Color;
    let is_mono_title = !has_alias
        && (is_color
            || matches!(
                summary.subtype,
                SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt
            ));
    let source = summary.source_app_name.as_deref().unwrap_or("System");
    let rel_time = format_relative_time(summary.updated_at_ms);

    let subtitle = if let Some(snippet) = summary.match_snippet.as_deref() {
        format!("{source} · {snippet}")
    } else if let Some(gname) = group_label {
        format!("{source} · {gname}")
    } else if summary.kind == ClipKind::Image && !summary.ocr_text.trim().is_empty() {
        format!("{source} · {}", t!("preview.ocr_done_tag"))
    } else {
        source.to_owned()
    };
    let display_title = if has_alias {
        alias_trimmed.to_owned()
    } else {
        summary.preview_text.clone()
    };
    let title_highlights = build_query_highlights(&display_title, search_query, palette);
    let subtitle_highlights = if summary.match_snippet.is_some() {
        build_query_highlights(&subtitle, search_query, palette)
    } else {
        Vec::new()
    };

    let show_paste_action = is_active && slim_visual;
    let right_tag = if show_paste_action {
        t!("footer.paste").to_string()
    } else {
        rel_time
    };

    let left_slot: AnyElement = if is_color {
        let swatch = extract_color_swatch_hsla(&summary.preview_text, &summary.meta_json)
            .unwrap_or(palette.accent_blue);
        div()
            .size(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(16.0)).rounded(px(5.0)).bg(swatch))
            .into_any_element()
    } else if summary.kind == ClipKind::Image {
        div()
            .size(px(22.0))
            .rounded(px(5.0))
            .bg(palette.bg_elevated)
            .overflow_hidden()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(if let Some(decoded) = thumb {
                img(ImageSource::Image(decoded))
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element()
            } else {
                kit_icon(IconName::Image, 12.0, palette.text_muted)
            })
            .into_any_element()
    } else {
        let ic = match summary.kind {
            ClipKind::Files => AppIcon::File,
            _ => match summary.subtype {
                SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt => AppIcon::Code,
                SmartSubtype::Url => AppIcon::Link,
                _ => AppIcon::Text,
            },
        };
        let fg = if is_active {
            palette.text_primary
        } else {
            palette.text_muted
        };
        div()
            .size(px(22.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(app_icon(ic, 14.0, fg))
            .into_any_element()
    };

    let id = summary.id;
    let is_pinned = summary.is_pinned;
    let on_activate = Rc::clone(&actions.on_activate);
    let on_hover = Rc::clone(&actions.on_hover);
    let on_ctx = Rc::clone(&actions.on_context_menu);

    let title_div = div()
        .flex_1()
        .min_w_0()
        .when(is_mono_title, |el| {
            el.font_family(crate::theme::mono_font_family())
        })
        .text_size(px(spx(ui_scale, 12.0)))
        .line_height(px(spx(ui_scale, 15.5)))
        .font_weight(if is_active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(palette.text_primary)
        .truncate()
        .child(if title_highlights.is_empty() {
            StyledText::new(display_title).into_any_element()
        } else {
            StyledText::new(display_title)
                .with_highlights(title_highlights)
                .into_any_element()
        });

    let subtitle_div = div()
        .text_size(px(spx(ui_scale, 10.0)))
        .line_height(px(spx(ui_scale, 13.0)))
        .text_color(palette.text_muted)
        .truncate()
        .child(if subtitle_highlights.is_empty() {
            StyledText::new(subtitle).into_any_element()
        } else {
            StyledText::new(subtitle)
                .with_highlights(subtitle_highlights)
                .into_any_element()
        });

    div()
        .id(SharedString::from(format!("clip-row-{}", id.0)))
        .w_full()
        .h(px(row_stride))
        .pb(px(2.0))
        .on_hover(move |hovered, _, cx| {
            if !is_blind_dragging() {
                on_hover(ix, *hovered, cx);
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            if !is_blind_dragging() && !was_blind_drag_consumed() {
                on_activate(ix, cx);
            }
        })
        .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
            cx.stop_propagation();
            on_ctx(ix, ev.position, cx);
        })
        .child(
            div()
                .size_full()
                .rounded(px(9.0))
                .bg(row_bg)
                .px(px(10.0))
                .py(px(6.0))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(left_slot)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .min_w_0()
                                .when(is_pinned, |el| {
                                    el.child(kit_icon(
                                        IconName::StarFill,
                                        9.5,
                                        palette.accent_amber,
                                    ))
                                })
                                .child(title_div),
                        )
                        .child(subtitle_div),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .line_height(px(13.0))
                                .font_weight(if show_paste_action {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if show_paste_action {
                                    palette.accent_blue
                                } else {
                                    palette.text_muted
                                })
                                .child(right_tag),
                        )
                        .when(!show_paste_action && ix < 9, |el| {
                            el.child(
                                div()
                                    .px(px(3.5))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(palette.bg_elevated)
                                    .font_family(mono_font_family())
                                    .text_size(px(8.5))
                                    .line_height(px(11.0))
                                    .text_color(palette.text_muted)
                                    .child(format!("^{}", ix + 1)),
                            )
                        }),
                ),
        )
        .into_any_element()
}

fn pin_window_topbar_btn(
    id: &'static str,
    pinned: bool,
    palette: &ThemePalette,
    slim: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let box_sz = if slim { 24.0 } else { 26.0 };
    let ic_sz = if slim { 12.0 } else { 13.0 };
    let fg = if pinned {
        palette.accent_blue
    } else {
        palette.text_secondary
    };
    let bg = if pinned {
        palette.accent_blue_soft
    } else {
        gpui_kit::transparent_black()
    };
    div()
        .id(id)
        .cursor_pointer()
        .size(px(box_sz))
        .flex_shrink_0()
        .rounded(px(7.0))
        .bg(bg)
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(kit_icon(IconName::Pin, ic_sz, fg))
        .into_any_element()
}

fn settings_topbar_icon_btn(
    id: &'static str,
    show_update_dot: bool,
    palette: &ThemePalette,
    slim: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let box_sz = if slim { 24.0 } else { 26.0 };
    let ic_sz = if slim { 12.0 } else { 13.0 };
    div()
        .id(id)
        .relative()
        .cursor_pointer()
        .size(px(box_sz))
        .flex_shrink_0()
        .rounded(px(7.0))
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(app_icon(AppIcon::Settings, ic_sz, palette.text_secondary))
        .when(show_update_dot, |el| {
            el.child(
                div()
                    .absolute()
                    .top(px(3.0))
                    .right(px(3.0))
                    .size(px(6.0))
                    .rounded(px(999.0))
                    .bg(palette.accent_green),
            )
        })
        .into_any_element()
}

fn clean_topbar_icon_btn(
    id: &'static str,
    icon: AppIcon,
    fg: gpui_kit::Hsla,
    bg_opt: Option<gpui_kit::Hsla>,
    palette: &ThemePalette,
    slim: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let box_sz = if slim { 24.0 } else { 26.0 };
    let ic_sz = if slim { 12.0 } else { 13.0 };
    div()
        .id(id)
        .cursor_pointer()
        .size(px(box_sz))
        .flex_shrink_0()
        .rounded(px(7.0))
        .bg(bg_opt.unwrap_or_else(gpui_kit::transparent_black))
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, _| {
            reset_blind_drag_click_guard();
        })
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(app_icon(icon, ic_sz, fg))
        .into_any_element()
}

const CONTEXT_MENU_PAD_Y: f32 = 4.0;
const CONTEXT_MENU_ITEM_H: f32 = 24.0;
const CONTEXT_MENU_ITEM_GAP: f32 = 2.0;

fn context_menu_height(item_count: usize) -> f32 {
    if item_count == 0 {
        return CONTEXT_MENU_PAD_Y * 2.0;
    }
    CONTEXT_MENU_PAD_Y * 2.0
        + item_count as f32 * CONTEXT_MENU_ITEM_H
        + item_count.saturating_sub(1) as f32 * CONTEXT_MENU_ITEM_GAP
}

fn clamp_context_menu_origin(
    raw_x: f32,
    raw_y: f32,
    win_w: f32,
    win_h: f32,
    menu_w: f32,
    menu_h: f32,
) -> (f32, f32) {
    const MARGIN: f32 = 8.0;
    let max_left = (win_w - menu_w - MARGIN).max(MARGIN);
    let max_top = (win_h - menu_h - MARGIN).max(MARGIN);
    let left = raw_x.clamp(MARGIN, max_left);
    let preferred_top = if raw_y + menu_h + MARGIN > win_h {
        raw_y - menu_h
    } else {
        raw_y
    };
    let top = preferred_top.clamp(MARGIN, max_top);
    (left, top)
}

fn ctx_menu_item(
    id: &'static str,
    icon: IconName,
    label: &str,
    fg: gpui_kit::Hsla,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .h(px(CONTEXT_MENU_ITEM_H))
        .px(px(8.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .gap(px(7.0))
        .text_size(px(11.0))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .on_click(on_click)
        .child(kit_icon(icon, 11.0, fg))
        .child(label.to_owned())
        .into_any_element()
}

fn render_slim_empty_state(palette: &ThemePalette) -> AnyElement {
    let (badge, badge_bg, badge_fg, title, hint) = (
        "CX",
        palette.bg_elevated,
        palette.accent_blue,
        t!("search.empty_title").to_string(),
        t!("search.empty_hint").to_string(),
    );

    div()
        .size_full()
        .rounded(px(10.0))
        .bg(palette.bg_surface)
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .child(
            div()
                .size(px(34.0))
                .rounded(px(10.0))
                .bg(badge_bg)
                .flex()
                .items_center()
                .justify_center()
                .font_family(mono_font_family())
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .text_color(badge_fg)
                .child(badge),
        )
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(ui_weight_bold())
                .text_color(palette.text_primary)
                .child(title),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(15.0))
                .text_color(palette.text_muted)
                .text_center()
                .child(hint),
        )
        .into_any_element()
}

pub(crate) fn load_data_uri_image(raw: &str) -> Option<Arc<Image>> {
    let (mime_sub, b64) = parse_data_image_uri(raw)?;
    let bytes = decode_base64_bytes(b64)?;
    let fmt = match mime_sub {
        "png" => ImageFormat::Png,
        "jpeg" | "jpg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(fmt, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_state_stays_pinned_on_last_hovered_row_when_pointer_leaves() {
        // Initially idle
        let (active, ptr) = (None, None);
        // Enter row 2
        let (active, ptr) = next_hover_state(active, ptr, 2, true);
        assert_eq!((active, ptr), (Some(2), Some(2)));
        // Leave row 2 (e.g. moving pointer to right preview pane): active stays on 2, pointer clears
        let (active, ptr) = next_hover_state(active, ptr, 2, false);
        assert_eq!((active, ptr), (Some(2), None));
        // Enter row 4
        let (active, ptr) = next_hover_state(active, ptr, 4, true);
        assert_eq!((active, ptr), (Some(4), Some(4)));
        // Out-of-order stale leave from row 2 must NOT disturb row 4
        let (active, ptr) = next_hover_state(active, ptr, 2, false);
        assert_eq!((active, ptr), (Some(4), Some(4)));
        // Leave row 4: active remains pinned on 4
        let (active, ptr) = next_hover_state(active, ptr, 4, false);
        assert_eq!((active, ptr), (Some(4), None));
    }

    #[test]
    fn context_menu_bottom_click_flips_upward_without_clipping_delete_item() {
        // Text/RichText clip menu has 8 items => exact height = 8 + 8*24 + 7*2 = 214px.
        let h8 = context_menu_height(8);
        assert_eq!(h8, 214.0);

        // Right-clicking the bottom-most row in slim 328x420 panel (y = 370) must flip upward
        // so the bottom-most "Delete" item stays completely inside the viewport with >= 8px margin.
        let (left, top) = clamp_context_menu_origin(
            180.0,
            370.0,
            LayoutSpec::WINDOW_SLIM_WIDTH,
            LayoutSpec::WINDOW_HEIGHT,
            156.0,
            h8,
        );
        assert!(left >= 8.0 && left + 156.0 <= LayoutSpec::WINDOW_SLIM_WIDTH - 8.0);
        assert!(top >= 8.0 && top + h8 <= LayoutSpec::WINDOW_HEIGHT - 8.0);
        assert_eq!(top, 370.0 - h8);

        // Clicking near the top opens downward as expected.
        let (_, top_upper) = clamp_context_menu_origin(
            80.0,
            90.0,
            LayoutSpec::WINDOW_SLIM_WIDTH,
            LayoutSpec::WINDOW_HEIGHT,
            156.0,
            h8,
        );
        assert_eq!(top_upper, 90.0);
    }
}
