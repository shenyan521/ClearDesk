use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use clipboardx_model::{
    ClipItemId, ClipKind, ClipSummary, Group, GroupId, SmartSubtype, format_group_path,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, ImageSource, MouseButton, ObjectFit,
    Pixels, Point, Render, ScrollHandle, SharedString, StyledText, Window, div, img, px,
};
use rust_i18n::t;

use crate::history::preview::{build_query_highlights, format_relative_time};
use crate::icons::{AppIcon, app_icon, input_shield, kit_icon, shield_blind_drag};
use crate::state::AppRuntime;
use crate::theme::{ThemePalette, extract_color_swatch_hsla, mono_font_family, ui_weight_bold};

#[inline]
fn spx(ui_scale: f32, base: f32) -> f32 {
    ((base * ui_scale) * 2.0).round() / 2.0
}

/// Favorites Explorer presentation mode:
/// - `Tree`: VS Code Explorer collapsible nested folder tree with indent guides
/// - `Folder`: Windows File Explorer breadcrumb drill-down directory view
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExplorerViewMode {
    #[default]
    Tree,
    Folder,
}

/// Active inline folder creation or rename input embedded directly inside the explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplorerInlineEdit {
    CreateFolder { parent_id: Option<GroupId> },
    RenameFolder { id: GroupId },
}

/// Payload carried during GPUI drag-and-drop inside the Favorites Explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplorerDragPayload {
    Clip { id: ClipItemId, label: String },
    Folder { id: GroupId, name: String },
}

/// Lightweight floating ghost pill rendered under the cursor during drag-and-drop.
struct DragGhostView {
    label: String,
    is_folder: bool,
    palette: ThemePalette,
}

impl Render for DragGhostView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<'_, Self>) -> impl IntoElement {
        let icon = if self.is_folder {
            kit_icon(IconName::Folder, 12.0, self.palette.accent_amber)
        } else {
            kit_icon(IconName::StarFill, 10.5, self.palette.accent_amber)
        };
        div()
            .max_w(px(196.0))
            .px(px(9.0))
            .py(px(5.0))
            .rounded(px(8.0))
            .bg(self.palette.bg_surface)
            .border_1()
            .border_color(self.palette.accent_blue)
            .shadow(self.palette.window_shadows())
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.0))
                    .line_height(px(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.palette.text_primary)
                    .child(self.label.clone()),
            )
    }
}

/// Flattened folder option preserving hierarchy depth and display path for dropdowns and pickers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatGroupOption {
    pub id: GroupId,
    pub name: String,
    pub parent_id: Option<GroupId>,
    pub depth: usize,
    pub path: String,
}

/// Single visible row inside the Favorites Explorer (Tree or Folder mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplorerNode {
    Folder {
        id: GroupId,
        name: String,
        parent_id: Option<GroupId>,
        depth: usize,
        expanded: bool,
        has_children: bool,
        total_items: usize,
        direct_items: usize,
    },
    InlineInput {
        parent_id: Option<GroupId>,
        depth: usize,
        is_rename: bool,
        target_id: Option<GroupId>,
    },
    RootSectionHeader {
        count: usize,
    },
    Clip {
        summary: ClipSummary,
        row_index: usize,
        depth: usize,
        folder_path: Option<String>,
    },
}

/// Returns whether `candidate` equals `ancestor` or sits inside `ancestor`'s nested folder subtree.
pub fn is_folder_or_descendant(groups: &[Group], ancestor: GroupId, candidate: GroupId) -> bool {
    let mut cursor = Some(candidate);
    let mut guard = 0usize;
    while let Some(cur) = cursor {
        if cur == ancestor {
            return true;
        }
        if guard >= 64 {
            break;
        }
        cursor = groups.iter().find(|g| g.id == cur).and_then(|g| g.parent_id);
        guard += 1;
    }
    false
}

/// Returns whether `payload` can legally be dropped into `target_folder` (`None` = root).
pub fn can_drop_payload(
    groups: &[Group],
    clips: &[(usize, ClipSummary)],
    payload: &ExplorerDragPayload,
    target_folder: Option<GroupId>,
) -> bool {
    match payload {
        ExplorerDragPayload::Clip { id, .. } => {
            let cur_group = clips
                .iter()
                .find(|(_, c)| c.id == *id)
                .and_then(|(_, c)| c.group_id);
            cur_group != target_folder
        }
        ExplorerDragPayload::Folder { id, .. } => {
            if let Some(target) = target_folder
                && is_folder_or_descendant(groups, *id, target)
            {
                return false;
            }
            let cur_parent = groups.iter().find(|g| g.id == *id).and_then(|g| g.parent_id);
            cur_parent != target_folder
        }
    }
}

/// Flattens all folders into DFS pre-order with indentation depth and full display path.
pub fn flatten_groups_hierarchy(groups: &[Group]) -> Vec<FlatGroupOption> {
    let valid_ids: HashSet<GroupId> = groups.iter().map(|g| g.id).collect();
    let mut by_parent: HashMap<Option<GroupId>, Vec<&Group>> = HashMap::new();
    for g in groups {
        let normalized_parent = g.parent_id.filter(|pid| valid_ids.contains(pid) && *pid != g.id);
        by_parent.entry(normalized_parent).or_default().push(g);
    }
    for list in by_parent.values_mut() {
        list.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.0.cmp(&b.id.0))
        });
    }

    let mut out = Vec::with_capacity(groups.len());
    let mut visited = HashSet::new();
    fn visit(
        parent: Option<GroupId>,
        depth: usize,
        by_parent: &HashMap<Option<GroupId>, Vec<&Group>>,
        all: &[Group],
        visited: &mut HashSet<GroupId>,
        out: &mut Vec<FlatGroupOption>,
    ) {
        if depth >= 32 {
            return;
        }
        let Some(children) = by_parent.get(&parent) else {
            return;
        };
        for g in children {
            if !visited.insert(g.id) {
                continue;
            }
            let path = format_group_path(all, g.id).unwrap_or_else(|| g.name.clone());
            out.push(FlatGroupOption {
                id: g.id,
                name: g.name.clone(),
                parent_id: g.parent_id,
                depth,
                path,
            });
            visit(Some(g.id), depth + 1, by_parent, all, visited, out);
        }
    }
    visit(None, 0, &by_parent, groups, &mut visited, &mut out);
    out
}

/// Returns breadcrumb segments from root `(None, root_label)` down to `current`.
pub fn folder_breadcrumbs(
    groups: &[Group],
    current: Option<GroupId>,
    root_label: &str,
) -> Vec<(Option<GroupId>, String)> {
    let mut chain = Vec::new();
    let mut cursor = current;
    let mut guard = 0usize;
    while let Some(gid) = cursor {
        if guard >= 32 {
            break;
        }
        let Some(g) = groups.iter().find(|g| g.id == gid) else {
            break;
        };
        chain.push((Some(g.id), g.name.clone()));
        cursor = g.parent_id;
        guard += 1;
    }
    chain.reverse();
    let mut out = Vec::with_capacity(chain.len() + 1);
    out.push((None, root_label.to_owned()));
    out.extend(chain);
    out
}

/// Computes `(direct_item_count, recursive_subtree_item_count)` for every folder.
pub fn compute_folder_counts(
    groups: &[Group],
    clips: &[(usize, ClipSummary)],
) -> HashMap<GroupId, (usize, usize)> {
    let valid_ids: HashSet<GroupId> = groups.iter().map(|g| g.id).collect();
    let mut direct: HashMap<GroupId, usize> = HashMap::new();
    let mut children_map: HashMap<Option<GroupId>, Vec<GroupId>> = HashMap::new();
    for g in groups {
        let pid = g.parent_id.filter(|p| valid_ids.contains(p) && *p != g.id);
        children_map.entry(pid).or_default().push(g.id);
    }
    for (_, clip) in clips {
        if let Some(gid) = clip.group_id.filter(|id| valid_ids.contains(id)) {
            *direct.entry(gid).or_insert(0) += 1;
        }
    }

    let mut result = HashMap::with_capacity(groups.len());
    fn calc(
        gid: GroupId,
        depth: usize,
        direct: &HashMap<GroupId, usize>,
        children_map: &HashMap<Option<GroupId>, Vec<GroupId>>,
        result: &mut HashMap<GroupId, (usize, usize)>,
    ) -> usize {
        if let Some(&(_, cached)) = result.get(&gid) {
            return cached;
        }
        if depth >= 32 {
            return direct.get(&gid).copied().unwrap_or(0);
        }
        let d = direct.get(&gid).copied().unwrap_or(0);
        let mut total = d;
        if let Some(kids) = children_map.get(&Some(gid)) {
            for &kid in kids {
                total += calc(kid, depth + 1, direct, children_map, result);
            }
        }
        result.insert(gid, (d, total));
        total
    }
    for g in groups {
        let _ = calc(g.id, 0, &direct, &children_map, &mut result);
    }
    result
}

/// Builds the flattened row list for the VS Code Explorer collapsible folder tree.
pub fn build_tree_nodes(
    groups: &[Group],
    clips: &[(usize, ClipSummary)],
    expanded: &HashSet<GroupId>,
    search_query: &str,
    inline_edit: Option<&ExplorerInlineEdit>,
) -> Vec<ExplorerNode> {
    let valid_ids: HashSet<GroupId> = groups.iter().map(|g| g.id).collect();
    let mut child_folders: HashMap<Option<GroupId>, Vec<&Group>> = HashMap::new();
    for g in groups {
        let pid = g.parent_id.filter(|p| valid_ids.contains(p) && *p != g.id);
        child_folders.entry(pid).or_default().push(g);
    }
    for list in child_folders.values_mut() {
        list.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.0.cmp(&b.id.0))
        });
    }

    let mut folder_clips: HashMap<Option<GroupId>, Vec<(usize, ClipSummary)>> = HashMap::new();
    for (row_idx, clip) in clips {
        let gid = clip.group_id.filter(|id| valid_ids.contains(id));
        folder_clips
            .entry(gid)
            .or_default()
            .push((*row_idx, clip.clone()));
    }

    let counts = compute_folder_counts(groups, clips);
    let trimmed_q = search_query.trim().to_lowercase();
    let is_searching = !trimmed_q.is_empty();

    // When searching, compute which folders match by name or contain matching descendants.
    let mut visible_in_search: HashSet<GroupId> = HashSet::new();
    if is_searching {
        for g in groups {
            let name_hit = g.name.to_lowercase().contains(&trimmed_q);
            let item_hit = counts.get(&g.id).is_some_and(|(_, tot)| *tot > 0);
            if name_hit || item_hit {
                let mut cur = Some(g.id);
                let mut depth = 0usize;
                while let Some(id) = cur {
                    if depth >= 32 || !visible_in_search.insert(id) {
                        break;
                    }
                    cur = groups.iter().find(|x| x.id == id).and_then(|x| x.parent_id);
                    depth += 1;
                }
            }
        }
    }

    let mut out = Vec::new();
    if matches!(
        inline_edit,
        Some(ExplorerInlineEdit::CreateFolder { parent_id: None })
    ) {
        out.push(ExplorerNode::InlineInput {
            parent_id: None,
            depth: 0,
            is_rename: false,
            target_id: None,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn push_folder_subtree(
        parent_id: Option<GroupId>,
        depth: usize,
        all_groups: &[Group],
        child_folders: &HashMap<Option<GroupId>, Vec<&Group>>,
        folder_clips: &HashMap<Option<GroupId>, Vec<(usize, ClipSummary)>>,
        counts: &HashMap<GroupId, (usize, usize)>,
        expanded: &HashSet<GroupId>,
        is_searching: bool,
        visible_in_search: &HashSet<GroupId>,
        inline_edit: Option<&ExplorerInlineEdit>,
        visited: &mut HashSet<GroupId>,
        out: &mut Vec<ExplorerNode>,
    ) {
        if depth >= 16 {
            return;
        }
        let Some(folders) = child_folders.get(&parent_id) else {
            return;
        };
        for g in folders {
            if !visited.insert(g.id) {
                continue;
            }
            if is_searching && !visible_in_search.contains(&g.id) {
                continue;
            }
            let (direct_items, total_items) = counts.get(&g.id).copied().unwrap_or((0, 0));
            let has_subfolders = child_folders
                .get(&Some(g.id))
                .is_some_and(|v| !v.is_empty());
            let has_children = has_subfolders || direct_items > 0;
            let creating_inside = matches!(
                inline_edit,
                Some(ExplorerInlineEdit::CreateFolder { parent_id: Some(pid) }) if *pid == g.id
            );
            let is_expanded = is_searching || expanded.contains(&g.id) || creating_inside;

            if matches!(inline_edit, Some(ExplorerInlineEdit::RenameFolder { id }) if *id == g.id) {
                out.push(ExplorerNode::InlineInput {
                    parent_id: g.parent_id,
                    depth,
                    is_rename: true,
                    target_id: Some(g.id),
                });
            } else {
                out.push(ExplorerNode::Folder {
                    id: g.id,
                    name: g.name.clone(),
                    parent_id: g.parent_id,
                    depth,
                    expanded: is_expanded,
                    has_children,
                    total_items,
                    direct_items,
                });
            }

            if is_expanded {
                if creating_inside {
                    out.push(ExplorerNode::InlineInput {
                        parent_id: Some(g.id),
                        depth: depth + 1,
                        is_rename: false,
                        target_id: None,
                    });
                }
                push_folder_subtree(
                    Some(g.id),
                    depth + 1,
                    all_groups,
                    child_folders,
                    folder_clips,
                    counts,
                    expanded,
                    is_searching,
                    visible_in_search,
                    inline_edit,
                    visited,
                    out,
                );
                if let Some(items) = folder_clips.get(&Some(g.id)) {
                    let path = format_group_path(all_groups, g.id);
                    for (row_index, summary) in items {
                        out.push(ExplorerNode::Clip {
                            summary: summary.clone(),
                            row_index: *row_index,
                            depth: depth + 1,
                            folder_path: path.clone(),
                        });
                    }
                }
            }
        }
    }

    let mut visited = HashSet::new();
    push_folder_subtree(
        None,
        0,
        groups,
        &child_folders,
        &folder_clips,
        &counts,
        expanded,
        is_searching,
        &visible_in_search,
        inline_edit,
        &mut visited,
        &mut out,
    );

    let has_any_folders_above = !out.is_empty();
    if let Some(root_items) = folder_clips.get(&None)
        && !root_items.is_empty()
    {
        if has_any_folders_above {
            out.push(ExplorerNode::RootSectionHeader {
                count: root_items.len(),
            });
        }
        for (row_index, summary) in root_items {
            out.push(ExplorerNode::Clip {
                summary: summary.clone(),
                row_index: *row_index,
                depth: 0,
                folder_path: None,
            });
        }
    }

    out
}

/// Builds the row list for Windows File Explorer drill-down directory view inside `current_folder`.
pub fn build_folder_view_nodes(
    groups: &[Group],
    clips: &[(usize, ClipSummary)],
    current_folder: Option<GroupId>,
    search_query: &str,
    inline_edit: Option<&ExplorerInlineEdit>,
) -> Vec<ExplorerNode> {
    let valid_ids: HashSet<GroupId> = groups.iter().map(|g| g.id).collect();
    let active_dir = current_folder.filter(|id| valid_ids.contains(id));
    let counts = compute_folder_counts(groups, clips);
    let trimmed_q = search_query.trim().to_lowercase();
    let is_searching = !trimmed_q.is_empty();

    let mut out = Vec::new();
    if let Some(ExplorerInlineEdit::CreateFolder { parent_id }) = inline_edit
        && *parent_id == active_dir
    {
        out.push(ExplorerNode::InlineInput {
            parent_id: active_dir,
            depth: 0,
            is_rename: false,
            target_id: None,
        });
    }

    let mut direct_folders: Vec<&Group> = groups
        .iter()
        .filter(|g| {
            let pid = g.parent_id.filter(|p| valid_ids.contains(p) && *p != g.id);
            if is_searching {
                let in_scope = active_dir.is_none_or(|dir| is_folder_or_descendant(groups, dir, g.id) && g.id != dir);
                in_scope && g.name.to_lowercase().contains(&trimmed_q)
            } else {
                pid == active_dir
            }
        })
        .collect();
    direct_folders.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.0.cmp(&b.id.0))
    });

    for g in direct_folders {
        if matches!(inline_edit, Some(ExplorerInlineEdit::RenameFolder { id }) if *id == g.id) {
            out.push(ExplorerNode::InlineInput {
                parent_id: g.parent_id,
                depth: 0,
                is_rename: true,
                target_id: Some(g.id),
            });
            continue;
        }
        let (direct_items, total_items) = counts.get(&g.id).copied().unwrap_or((0, 0));
        let has_subfolders = groups.iter().any(|child| child.parent_id == Some(g.id));
        out.push(ExplorerNode::Folder {
            id: g.id,
            name: g.name.clone(),
            parent_id: g.parent_id,
            depth: 0,
            expanded: false,
            has_children: has_subfolders || direct_items > 0,
            total_items,
            direct_items,
        });
    }

    for (row_index, summary) in clips {
        let clip_gid = summary.group_id.filter(|id| valid_ids.contains(id));
        let included = if is_searching {
            match active_dir {
                None => true,
                Some(dir) => clip_gid.is_some_and(|cg| is_folder_or_descendant(groups, dir, cg)),
            }
        } else {
            clip_gid == active_dir
        };
        if included {
            let folder_path = if is_searching {
                clip_gid.and_then(|gid| format_group_path(groups, gid))
            } else {
                None
            };
            out.push(ExplorerNode::Clip {
                summary: summary.clone(),
                row_index: *row_index,
                depth: 0,
                folder_path,
            });
        }
    }

    out
}

/// Callback bundle connecting the Favorites Explorer UI back to `HistoryPanel`.
#[derive(Clone)]
pub struct FavoritesExplorerCallbacks {
    pub on_toggle_view_mode: Rc<dyn Fn(&mut App)>,
    pub on_toggle_collapse_all: Rc<dyn Fn(&mut App)>,
    pub on_start_create_folder: Rc<dyn Fn(Option<GroupId>, &mut Window, &mut App)>,
    pub on_start_rename_folder: Rc<dyn Fn(GroupId, &mut Window, &mut App)>,
    pub on_commit_inline_edit: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_cancel_inline_edit: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_select_or_toggle_folder: Rc<dyn Fn(GroupId, bool, &mut App)>,
    pub on_navigate_folder: Rc<dyn Fn(Option<GroupId>, &mut App)>,
    pub on_delete_folder: Rc<dyn Fn(GroupId, &mut App)>,
    pub on_folder_context_menu: Rc<dyn Fn(Option<GroupId>, Point<Pixels>, &mut App)>,
    pub on_drop_into_folder: Rc<dyn Fn(ExplorerDragPayload, Option<GroupId>, &mut App)>,
    pub on_activate_clip: Rc<dyn Fn(usize, &mut App)>,
    pub on_hover_clip: Rc<dyn Fn(usize, bool, &mut App)>,
    pub on_clip_context_menu: Rc<dyn Fn(usize, Point<Pixels>, &mut App)>,
}

/// Render inputs for the Favorites Explorer pane.
pub struct FavoritesExplorerProps<'a> {
    pub view_mode: ExplorerViewMode,
    pub groups: &'a [Group],
    pub clips: &'a [(usize, ClipSummary)],
    pub nodes: &'a [ExplorerNode],
    pub current_folder: Option<GroupId>,
    pub selected_folder: Option<GroupId>,
    pub active_row_index: Option<usize>,
    pub pointer_hovered_row_index: Option<usize>,
    pub any_expanded: bool,
    pub folder_input: &'a Entity<InputState>,
    pub folder_error: Option<&'a str>,
    pub scroll_handle: &'a ScrollHandle,
    pub search_query: &'a str,
    pub slim_visual: bool,
    pub ui_scale: f32,
    pub runtime: &'a Rc<AppRuntime>,
}

/// Renders the Favorites Explorer left pane (VS Code Tree View + Windows Explorer Folder View).
pub fn render_favorites_explorer(
    props: FavoritesExplorerProps<'_>,
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let header = match props.view_mode {
        ExplorerViewMode::Tree => render_tree_header(&props, palette, callbacks),
        ExplorerViewMode::Folder => render_folder_breadcrumbs_header(&props, palette, callbacks),
    };

    let groups_for_drop = Arc::new(props.groups.to_vec());
    let clips_for_drop = Arc::new(props.clips.to_vec());

    let mut list_col = div()
        .id("favorites-explorer-scroll")
        .track_scroll(props.scroll_handle)
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(2.0));

    if props.nodes.is_empty() {
        let on_new_root = Rc::clone(&callbacks.on_start_create_folder);
        let target_parent = match props.view_mode {
            ExplorerViewMode::Tree => None,
            ExplorerViewMode::Folder => props.current_folder,
        };
        let empty_title = if props.view_mode == ExplorerViewMode::Folder
            && props.current_folder.is_some()
        {
            t!("favorites_explorer.empty_folder_title").to_string()
        } else {
            t!("favorites_explorer.empty_title").to_string()
        };
        let empty_hint = if props.view_mode == ExplorerViewMode::Folder
            && props.current_folder.is_some()
        {
            t!("favorites_explorer.empty_folder_hint").to_string()
        } else {
            t!("favorites_explorer.empty_hint").to_string()
        };
        list_col = list_col.child(
            div()
                .flex_1()
                .w_full()
                .min_h(px(180.0))
                .rounded(px(9.0))
                .bg(palette.bg_surface)
                .px(px(16.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(7.0))
                .child(
                    div()
                        .size(px(32.0))
                        .rounded(px(9.0))
                        .bg(palette.accent_amber_soft)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(kit_icon(IconName::FolderOpen, 15.0, palette.accent_amber)),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(ui_weight_bold())
                        .text_color(palette.text_primary)
                        .child(empty_title),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(14.0))
                        .text_color(palette.text_muted)
                        .text_center()
                        .child(empty_hint),
                )
                .child(
                    div()
                        .id("fav-empty-new-folder-btn")
                        .cursor_pointer()
                        .mt(px(2.0))
                        .px(px(10.0))
                        .py(px(4.5))
                        .rounded(px(7.0))
                        .bg(palette.accent_blue_soft)
                        .hover(|s| s.bg(palette.bg_hover))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_blue)
                        .on_click(move |_, win, cx| {
                            on_new_root(target_parent, win, cx);
                        })
                        .child(kit_icon(IconName::FolderPlus, 12.0, palette.accent_blue))
                        .child(t!("favorites_explorer.new_folder").to_string()),
                ),
        );
    } else {
        for (node_ix, node) in props.nodes.iter().enumerate() {
            let row_el = match node {
                ExplorerNode::Folder {
                    id,
                    name,
                    depth,
                    expanded,
                    total_items,
                    ..
                } => render_folder_row(
                    node_ix,
                    *id,
                    name,
                    *depth,
                    *expanded,
                    *total_items,
                    props.view_mode,
                    props.selected_folder == Some(*id),
                    props.ui_scale,
                    &groups_for_drop,
                    &clips_for_drop,
                    palette,
                    callbacks,
                ),
                ExplorerNode::InlineInput {
                    depth, is_rename, ..
                } => render_inline_folder_input_row(
                    *depth,
                    *is_rename,
                    props.folder_input,
                    props.ui_scale,
                    palette,
                    callbacks,
                ),
                ExplorerNode::RootSectionHeader { count } => {
                    render_root_section_divider(*count, &groups_for_drop, &clips_for_drop, palette, callbacks)
                }
                ExplorerNode::Clip {
                    summary,
                    row_index,
                    depth,
                    folder_path,
                } => render_explorer_clip_row(
                    summary,
                    *row_index,
                    *depth,
                    folder_path.as_deref(),
                    props.active_row_index == Some(*row_index),
                    props.pointer_hovered_row_index == Some(*row_index),
                    props.slim_visual,
                    props.search_query,
                    props.ui_scale,
                    props.runtime,
                    palette,
                    callbacks,
                ),
            };
            list_col = list_col.child(row_el);
        }

        // Bottom trailing drop zone: drop onto empty space to move items/subfolders to root/current folder,
        // or right-click empty space to create a new folder (like Windows Explorer & VS Code!).
        let trailing_target = match props.view_mode {
            ExplorerViewMode::Tree => None,
            ExplorerViewMode::Folder => props.current_folder,
        };
        let groups_trail = Arc::clone(&groups_for_drop);
        let clips_trail = Arc::clone(&clips_for_drop);
        let on_drop_trail = Rc::clone(&callbacks.on_drop_into_folder);
        let on_ctx_trail = Rc::clone(&callbacks.on_folder_context_menu);
        let drop_bg = palette.accent_blue_soft;
        let drop_border = palette.accent_blue;
        list_col = list_col.child(
            div()
                .id("fav-explorer-empty-drop-tail")
                .flex_1()
                .min_h(px(28.0))
                .w_full()
                .rounded(px(7.0))
                .can_drop(move |val, _, _| {
                    val.downcast_ref::<ExplorerDragPayload>()
                        .is_some_and(|p| can_drop_payload(&groups_trail, &clips_trail, p, trailing_target))
                })
                .drag_over::<ExplorerDragPayload>(move |style, _, _, _| {
                    style.bg(drop_bg).border_1().border_color(drop_border)
                })
                .on_drop::<ExplorerDragPayload>(move |payload, _, cx| {
                    on_drop_trail(payload.clone(), trailing_target, cx);
                })
                .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                    cx.stop_propagation();
                    on_ctx_trail(trailing_target, ev.position, cx);
                }),
        );
    }

    div()
        .id("favorites-explorer-pane")
        .size_full()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .overflow_hidden()
        // Intercept bubbling left-presses from draggable tree items so dragging inside the
        // explorer invokes GPUI drag-and-drop instead of moving the entire borderless window.
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            shield_blind_drag();
            cx.stop_propagation();
        })
        .child(header)
        .when_some(props.folder_error, |el, err| {
            el.child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(3.5))
                    .rounded(px(6.0))
                    .bg(palette.accent_amber_soft)
                    .text_size(px(9.5))
                    .line_height(px(13.0))
                    .text_color(palette.accent_red)
                    .truncate()
                    .child(err.to_owned()),
            )
        })
        .child(list_col)
        .into_any_element()
}

fn render_tree_header(
    props: &FavoritesExplorerProps<'_>,
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let on_new = Rc::clone(&callbacks.on_start_create_folder);
    let on_collapse = Rc::clone(&callbacks.on_toggle_collapse_all);
    let on_mode = Rc::clone(&callbacks.on_toggle_view_mode);
    let on_drop_root = Rc::clone(&callbacks.on_drop_into_folder);
    let groups_drop = Arc::new(props.groups.to_vec());
    let clips_drop = Arc::new(props.clips.to_vec());
    let selected_parent = props.selected_folder;
    let drop_bg = palette.accent_blue_soft;
    let drop_border = palette.accent_blue;

    let title = props
        .selected_folder
        .and_then(|gid| format_group_path(props.groups, gid))
        .unwrap_or_else(|| t!("favorites_explorer.title").to_string());

    div()
        .id("fav-explorer-tree-header")
        .w_full()
        .h(px(spx(props.ui_scale, 26.0)))
        .px(px(7.0))
        .rounded(px(7.0))
        .bg(palette.bg_surface)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .can_drop(move |val, _, _| {
            val.downcast_ref::<ExplorerDragPayload>()
                .is_some_and(|p| can_drop_payload(&groups_drop, &clips_drop, p, None))
        })
        .drag_over::<ExplorerDragPayload>(move |style, _, _, _| {
            style.bg(drop_bg).border_1().border_color(drop_border)
        })
        .on_drop::<ExplorerDragPayload>(move |payload, _, cx| {
            on_drop_root(payload.clone(), None, cx);
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(kit_icon(IconName::FolderTree, 11.5, palette.accent_amber))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(spx(props.ui_scale, 10.5)))
                        .line_height(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(title),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(explorer_toolbar_btn(
                    "fav-btn-new-folder",
                    IconName::FolderPlus,
                    palette.accent_blue,
                    palette,
                    move |win, cx| on_new(selected_parent, win, cx),
                ))
                .when(!props.groups.is_empty(), |el| {
                    el.child(explorer_toolbar_btn(
                        "fav-btn-collapse-all",
                        if props.any_expanded {
                            IconName::ChevronsDownUp
                        } else {
                            IconName::ChevronsUpDown
                        },
                        palette.text_muted,
                        palette,
                        move |_, cx| on_collapse(cx),
                    ))
                })
                .child(explorer_toolbar_btn(
                    "fav-btn-switch-folder-view",
                    IconName::FolderOpen,
                    palette.text_muted,
                    palette,
                    move |_, cx| on_mode(cx),
                )),
        )
        .into_any_element()
}

fn render_folder_breadcrumbs_header(
    props: &FavoritesExplorerProps<'_>,
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let root_label = t!("favorites_explorer.root_label").to_string();
    let crumbs = folder_breadcrumbs(props.groups, props.current_folder, &root_label);
    let parent_dir = props.current_folder.and_then(|gid| {
        props
            .groups
            .iter()
            .find(|g| g.id == gid)
            .and_then(|g| g.parent_id)
    });
    let at_root = props.current_folder.is_none();

    let on_up = Rc::clone(&callbacks.on_navigate_folder);
    let on_new = Rc::clone(&callbacks.on_start_create_folder);
    let on_mode = Rc::clone(&callbacks.on_toggle_view_mode);
    let cur_folder = props.current_folder;
    let groups_arc = Arc::new(props.groups.to_vec());
    let clips_arc = Arc::new(props.clips.to_vec());

    let mut crumb_row = div()
        .id("fav-breadcrumb-trail")
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(2.0))
        .overflow_hidden();

    let crumb_len = crumbs.len();
    for (idx, (gid, label)) in crumbs.into_iter().enumerate() {
        let is_last = idx + 1 == crumb_len;
        if idx > 0 {
            crumb_row = crumb_row.child(kit_icon(IconName::ChevronRight, 9.5, palette.text_muted));
        }
        let on_nav = Rc::clone(&callbacks.on_navigate_folder);
        let on_drop = Rc::clone(&callbacks.on_drop_into_folder);
        let g_drop = Arc::clone(&groups_arc);
        let c_drop = Arc::clone(&clips_arc);
        let drop_bg = palette.accent_blue_soft;
        let drop_border = palette.accent_blue;

        crumb_row = crumb_row.child(
            div()
                .id(SharedString::from(format!("fav-crumb-{idx}")))
                .cursor_pointer()
                .px(px(4.0))
                .py(px(1.5))
                .rounded(px(5.0))
                .hover(|s| s.bg(palette.bg_hover))
                .text_size(px(spx(props.ui_scale, 10.0)))
                .line_height(px(13.0))
                .font_weight(if is_last {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if is_last {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .truncate()
                .on_click(move |_, _, cx| {
                    on_nav(gid, cx);
                })
                .can_drop(move |val, _, _| {
                    val.downcast_ref::<ExplorerDragPayload>()
                        .is_some_and(|p| can_drop_payload(&g_drop, &c_drop, p, gid))
                })
                .drag_over::<ExplorerDragPayload>(move |style, _, _, _| {
                    style.bg(drop_bg).border_1().border_color(drop_border)
                })
                .on_drop::<ExplorerDragPayload>(move |payload, _, cx| {
                    on_drop(payload.clone(), gid, cx);
                })
                .child(label),
        );
    }

    div()
        .id("fav-explorer-folder-header")
        .w_full()
        .h(px(spx(props.ui_scale, 26.0)))
        .px(px(5.0))
        .rounded(px(7.0))
        .bg(palette.bg_surface)
        .flex()
        .items_center()
        .gap(px(3.0))
        .child(
            div()
                .id("fav-btn-up-dir")
                .when(!at_root, |el| el.cursor_pointer().hover(|s| s.bg(palette.bg_hover)))
                .size(px(20.0))
                .flex_shrink_0()
                .rounded(px(5.0))
                .flex()
                .items_center()
                .justify_center()
                .opacity(if at_root { 0.35 } else { 1.0 })
                .on_click(move |_, _, cx| {
                    if !at_root {
                        on_up(parent_dir, cx);
                    }
                })
                .child(kit_icon(IconName::CornerUpLeft, 11.0, palette.text_secondary)),
        )
        .child(crumb_row)
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(explorer_toolbar_btn(
                    "fav-btn-new-folder-dir",
                    IconName::FolderPlus,
                    palette.accent_blue,
                    palette,
                    move |win, cx| on_new(cur_folder, win, cx),
                ))
                .child(explorer_toolbar_btn(
                    "fav-btn-switch-tree-view",
                    IconName::ListTree,
                    palette.text_muted,
                    palette,
                    move |_, cx| on_mode(cx),
                )),
        )
        .into_any_element()
}

fn explorer_toolbar_btn(
    id: &'static str,
    icon: IconName,
    fg: gpui_kit::Hsla,
    palette: &ThemePalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .size(px(20.0))
        .flex_shrink_0()
        .rounded(px(5.0))
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .justify_center()
        .on_click(move |_, win, cx| {
            on_click(win, cx);
        })
        .child(kit_icon(icon, 11.5, fg))
        .into_any_element()
}

fn render_indent_guides(depth: usize, palette: &ThemePalette) -> AnyElement {
    let mut guides = div().flex().items_stretch().h_full().flex_shrink_0();
    let mut guide_color = palette.text_muted;
    guide_color.a = if palette.is_dark { 0.16 } else { 0.20 };
    for _ in 0..depth {
        guides = guides.child(
            div()
                .w(px(14.0))
                .h_full()
                .flex()
                .items_stretch()
                .pl(px(6.0))
                .child(div().w(px(1.0)).h_full().bg(guide_color)),
        );
    }
    guides.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_folder_row(
    node_ix: usize,
    folder_id: GroupId,
    name: &str,
    depth: usize,
    expanded: bool,
    total_items: usize,
    view_mode: ExplorerViewMode,
    is_selected: bool,
    ui_scale: f32,
    groups_arc: &Arc<Vec<Group>>,
    clips_arc: &Arc<Vec<(usize, ClipSummary)>>,
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let row_h = spx(ui_scale, 30.0);
    let on_select = Rc::clone(&callbacks.on_select_or_toggle_folder);
    let on_ctx = Rc::clone(&callbacks.on_folder_context_menu);
    let on_drop = Rc::clone(&callbacks.on_drop_into_folder);
    let on_new_child = Rc::clone(&callbacks.on_start_create_folder);
    let on_rename = Rc::clone(&callbacks.on_start_rename_folder);
    let on_delete = Rc::clone(&callbacks.on_delete_folder);

    let g_drop = Arc::clone(groups_arc);
    let c_drop = Arc::clone(clips_arc);
    let drop_bg = palette.accent_blue_soft;
    let drop_border = palette.accent_blue;
    let drag_palette = palette.clone();
    let drag_payload = ExplorerDragPayload::Folder {
        id: folder_id,
        name: name.to_owned(),
    };

    let folder_icon_name = if expanded {
        IconName::FolderOpen
    } else {
        IconName::Folder
    };
    let folder_icon_color = if is_selected {
        palette.accent_blue
    } else {
        palette.accent_amber
    };
    let row_bg = if is_selected {
        palette.bg_selected
    } else {
        gpui_kit::transparent_black()
    };

    let mut row = div()
        .id(SharedString::from(format!("fav-folder-{}-{}", folder_id.0, node_ix)))
        .group(SharedString::from(format!("fav-folder-grp-{}", folder_id.0)))
        .cursor_pointer()
        .w_full()
        .h(px(row_h))
        .rounded(px(7.0))
        .bg(row_bg)
        .hover(|s| if is_selected { s } else { s.bg(palette.bg_hover) })
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .on_drag(drag_payload, move |payload, _, _, cx| {
            let label = match payload {
                ExplorerDragPayload::Folder { name, .. } => name.clone(),
                ExplorerDragPayload::Clip { label, .. } => label.clone(),
            };
            let pal = drag_palette.clone();
            cx.new(|_| DragGhostView {
                label,
                is_folder: true,
                palette: pal,
            })
        })
        .can_drop(move |val, _, _| {
            val.downcast_ref::<ExplorerDragPayload>()
                .is_some_and(|p| can_drop_payload(&g_drop, &c_drop, p, Some(folder_id)))
        })
        .drag_over::<ExplorerDragPayload>(move |style, _, _, _| {
            style.bg(drop_bg).border_1().border_color(drop_border)
        })
        .on_drop::<ExplorerDragPayload>(move |payload, _, cx| {
            on_drop(payload.clone(), Some(folder_id), cx);
        })
        .on_click(move |ev, _, cx| {
            let double_click = ev.click_count() >= 2;
            on_select(folder_id, double_click, cx);
        })
        .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
            cx.stop_propagation();
            on_ctx(Some(folder_id), ev.position, cx);
        });

    if view_mode == ExplorerViewMode::Tree && depth > 0 {
        row = row.child(render_indent_guides(depth, palette));
    }

    if view_mode == ExplorerViewMode::Tree {
        row = row.child(
            div()
                .size(px(14.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(kit_icon(
                    if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    11.0,
                    palette.text_muted,
                )),
        );
    }

    let grp_name = SharedString::from(format!("fav-folder-grp-{}", folder_id.0));
    row = row
        .child(kit_icon(folder_icon_name, 13.5, folder_icon_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(spx(ui_scale, 11.5)))
                .line_height(px(15.0))
                .font_weight(if is_selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if is_selected {
                    palette.accent_blue
                } else {
                    palette.text_primary
                })
                .child(name.to_owned()),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(2.0))
                // Hover quick actions (VS Code Explorer style)
                .child(
                    div()
                        .hidden()
                        .group_hover(grp_name, |s| s.flex())
                        .items_center()
                        .gap(px(1.5))
                        .child(folder_micro_action(
                            SharedString::from(format!("fav-f-add-{}", folder_id.0)),
                            IconName::FolderPlus,
                            palette.text_secondary,
                            palette,
                            move |win, cx| on_new_child(Some(folder_id), win, cx),
                        ))
                        .child(folder_micro_action(
                            SharedString::from(format!("fav-f-ren-{}", folder_id.0)),
                            IconName::Pencil,
                            palette.text_secondary,
                            palette,
                            move |win, cx| on_rename(folder_id, win, cx),
                        ))
                        .child(folder_micro_action(
                            SharedString::from(format!("fav-f-del-{}", folder_id.0)),
                            IconName::Trash,
                            palette.accent_red,
                            palette,
                            move |_, cx| on_delete(folder_id, cx),
                        )),
                )
                .when(total_items > 0, |el| {
                    el.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .bg(palette.bg_elevated)
                            .font_family(mono_font_family())
                            .text_size(px(9.0))
                            .line_height(px(12.0))
                            .text_color(palette.text_muted)
                            .child(total_items.to_string()),
                    )
                })
                .when(view_mode == ExplorerViewMode::Folder, |el| {
                    el.child(kit_icon(IconName::ChevronRight, 11.0, palette.text_muted))
                }),
        );

    row.into_any_element()
}

fn folder_micro_action(
    id: SharedString,
    icon: IconName,
    fg: gpui_kit::Hsla,
    palette: &ThemePalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .size(px(18.0))
        .rounded(px(4.0))
        .hover(|s| s.bg(palette.bg_elevated))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            shield_blind_drag();
            cx.stop_propagation();
        })
        .on_click(move |_, win, cx| {
            cx.stop_propagation();
            on_click(win, cx);
        })
        .child(kit_icon(icon, 10.5, fg))
        .into_any_element()
}

fn render_inline_folder_input_row(
    depth: usize,
    is_rename: bool,
    folder_input: &Entity<InputState>,
    ui_scale: f32,
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let on_commit = Rc::clone(&callbacks.on_commit_inline_edit);
    let on_cancel = Rc::clone(&callbacks.on_cancel_inline_edit);
    let row_h = spx(ui_scale, 30.0);

    let mut row = div()
        .id("fav-inline-folder-edit-row")
        .w_full()
        .h(px(row_h))
        .rounded(px(7.0))
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.accent_blue)
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(5.0));

    if depth > 0 {
        row = row.child(render_indent_guides(depth, palette));
    }

    row.child(kit_icon(
        if is_rename {
            IconName::FolderPen
        } else {
            IconName::FolderPlus
        },
        12.5,
        palette.accent_blue,
    ))
    .child(
        div()
            .flex_1()
            .min_w_0()
            .text_size(px(11.0))
            .line_height(px(14.0))
            .child(input_shield(
                "fav-inline-folder-input-shield",
                Input::new(folder_input)
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .text_size(px(11.0))
                    .into_any_element(),
            )),
    )
    .child(
        div()
            .id("fav-inline-commit-btn")
            .cursor_pointer()
            .size(px(18.0))
            .rounded(px(4.0))
            .bg(palette.accent_blue_soft)
            .hover(|s| s.bg(palette.bg_hover))
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, win, cx| {
                cx.stop_propagation();
                on_commit(win, cx);
            })
            .child(kit_icon(IconName::Check, 10.5, palette.accent_blue)),
    )
    .child(
        div()
            .id("fav-inline-cancel-btn")
            .cursor_pointer()
            .size(px(18.0))
            .rounded(px(4.0))
            .hover(|s| s.bg(palette.bg_hover))
            .flex()
            .items_center()
            .justify_center()
            .on_click(move |_, win, cx| {
                cx.stop_propagation();
                on_cancel(win, cx);
            })
            .child(kit_icon(IconName::X, 10.5, palette.text_muted)),
    )
    .into_any_element()
}

fn render_root_section_divider(
    count: usize,
    groups_arc: &Arc<Vec<Group>>,
    clips_arc: &Arc<Vec<(usize, ClipSummary)>>,
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let g_drop = Arc::clone(groups_arc);
    let c_drop = Arc::clone(clips_arc);
    let on_drop = Rc::clone(&callbacks.on_drop_into_folder);
    let drop_bg = palette.accent_blue_soft;
    let drop_border = palette.accent_blue;

    div()
        .id("fav-root-uncategorized-divider")
        .w_full()
        .mt(px(3.0))
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_between()
        .can_drop(move |val, _, _| {
            val.downcast_ref::<ExplorerDragPayload>()
                .is_some_and(|p| can_drop_payload(&g_drop, &c_drop, p, None))
        })
        .drag_over::<ExplorerDragPayload>(move |style, _, _, _| {
            style.bg(drop_bg).border_1().border_color(drop_border)
        })
        .on_drop::<ExplorerDragPayload>(move |payload, _, cx| {
            on_drop(payload.clone(), None, cx);
        })
        .child(
            div()
                .text_size(px(9.5))
                .line_height(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_muted)
                .child(t!("favorites_explorer.uncategorized_section").to_string()),
        )
        .child(
            div()
                .font_family(mono_font_family())
                .text_size(px(9.0))
                .line_height(px(12.0))
                .text_color(palette.text_muted)
                .child(count.to_string()),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_explorer_clip_row(
    summary: &ClipSummary,
    row_index: usize,
    depth: usize,
    folder_path: Option<&str>,
    is_active: bool,
    is_pointer_hovered: bool,
    slim_visual: bool,
    search_query: &str,
    ui_scale: f32,
    runtime: &Rc<AppRuntime>,
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let row_h = spx(ui_scale, 38.0);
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
    let display_title = if has_alias {
        alias_trimmed.to_owned()
    } else {
        summary.preview_text.clone()
    };
    let source = summary.source_app_name.as_deref().unwrap_or("System");
    let rel_time = format_relative_time(summary.updated_at_ms);
    let subtitle = if let Some(snippet) = summary.match_snippet.as_deref() {
        format!("{source} · {snippet}")
    } else if let Some(path) = folder_path {
        format!("{path} · {rel_time}")
    } else {
        format!("{source} · {rel_time}")
    };

    let title_highlights = build_query_highlights(&display_title, search_query, palette);
    let thumb = if summary.kind == ClipKind::Image {
        runtime
            .cached_image_thumb(summary.id)
            .map(|cached| cached.image)
    } else {
        None
    };

    let left_slot: AnyElement = if is_color {
        let swatch = extract_color_swatch_hsla(&summary.preview_text, &summary.meta_json)
            .unwrap_or(palette.accent_blue);
        div()
            .size(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(14.0)).rounded(px(4.5)).bg(swatch))
            .into_any_element()
    } else if summary.kind == ClipKind::Image {
        div()
            .size(px(20.0))
            .rounded(px(4.5))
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
                kit_icon(IconName::Image, 11.0, palette.text_muted)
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
            .size(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(app_icon(ic, 13.0, fg))
            .into_any_element()
    };

    let on_activate = Rc::clone(&callbacks.on_activate_clip);
    let on_hover = Rc::clone(&callbacks.on_hover_clip);
    let on_ctx = Rc::clone(&callbacks.on_clip_context_menu);
    let drag_palette = palette.clone();
    let drag_payload = ExplorerDragPayload::Clip {
        id: summary.id,
        label: display_title.clone(),
    };

    let mut row = div()
        .id(SharedString::from(format!("fav-clip-row-{}", summary.id.0)))
        .cursor_pointer()
        .w_full()
        .h(px(row_h))
        .rounded(px(8.0))
        .bg(row_bg)
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .on_hover(move |hovered, _, cx| {
            on_hover(row_index, *hovered, cx);
        })
        .on_drag(drag_payload, move |payload, _, _, cx| {
            let label = match payload {
                ExplorerDragPayload::Clip { label, .. } => label.clone(),
                ExplorerDragPayload::Folder { name, .. } => name.clone(),
            };
            let pal = drag_palette.clone();
            cx.new(|_| DragGhostView {
                label,
                is_folder: false,
                palette: pal,
            })
        })
        .on_click(move |_, _, cx| {
            on_activate(row_index, cx);
        })
        .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
            cx.stop_propagation();
            on_ctx(row_index, ev.position, cx);
        });

    if depth > 0 {
        row = row.child(render_indent_guides(depth, palette));
    }

    row.child(left_slot)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(1.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .min_w_0()
                        .child(kit_icon(IconName::StarFill, 8.5, palette.accent_amber))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .when(is_mono_title, |el| el.font_family(mono_font_family()))
                                .text_size(px(spx(ui_scale, 11.5)))
                                .line_height(px(spx(ui_scale, 14.5)))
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
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(px(spx(ui_scale, 9.5)))
                        .line_height(px(spx(ui_scale, 12.5)))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(subtitle),
                ),
        )
        .when(is_active && slim_visual, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_blue)
                    .child(t!("footer.paste").to_string()),
            )
        })
        .into_any_element()
}

/// Renders the right-pane Folder Overview card when a folder is selected in Favorites Explorer.
pub fn render_folder_overview_card(
    folder: &Group,
    groups: &[Group],
    clips: &[(usize, ClipSummary)],
    palette: &ThemePalette,
    callbacks: &FavoritesExplorerCallbacks,
) -> AnyElement {
    let folder_id = folder.id;
    let full_path = format_group_path(groups, folder_id).unwrap_or_else(|| folder.name.clone());
    let counts = compute_folder_counts(groups, clips);
    let (direct_items, total_items) = counts.get(&folder_id).copied().unwrap_or((0, 0));

    let mut direct_subfolders: Vec<&Group> = groups
        .iter()
        .filter(|g| g.parent_id == Some(folder_id))
        .collect();
    direct_subfolders.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let direct_clips: Vec<(usize, &ClipSummary)> = clips
        .iter()
        .filter(|(_, c)| c.group_id == Some(folder_id))
        .map(|(ix, c)| (*ix, c))
        .collect();

    let on_new_sub = Rc::clone(&callbacks.on_start_create_folder);
    let on_rename = Rc::clone(&callbacks.on_start_rename_folder);
    let on_open_dir = Rc::clone(&callbacks.on_navigate_folder);
    let on_delete = Rc::clone(&callbacks.on_delete_folder);

    let mut contents_scroll = div()
        .id("fav-folder-overview-scroll")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(4.0));

    if direct_subfolders.is_empty() && direct_clips.is_empty() {
        contents_scroll = contents_scroll.child(
            div()
                .flex_1()
                .w_full()
                .min_h(px(140.0))
                .rounded(px(9.0))
                .bg(palette.bg_code)
                .px(px(18.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.0))
                .child(kit_icon(IconName::FolderOpen, 20.0, palette.text_muted))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(t!("favorites_explorer.empty_folder_title").to_string()),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(palette.text_muted)
                        .text_center()
                        .child(t!("favorites_explorer.empty_folder_hint").to_string()),
                ),
        );
    } else {
        for sub in &direct_subfolders {
            let sub_id = sub.id;
            let (_, sub_total) = counts.get(&sub_id).copied().unwrap_or((0, 0));
            let on_open = Rc::clone(&callbacks.on_select_or_toggle_folder);
            contents_scroll = contents_scroll.child(
                div()
                    .id(SharedString::from(format!("fav-ov-sub-{}", sub_id.0)))
                    .cursor_pointer()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(palette.bg_code)
                    .hover(|s| s.bg(palette.bg_hover))
                    .px(px(10.0))
                    .py(px(7.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(move |_, _, cx| on_open(sub_id, true, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(kit_icon(IconName::Folder, 13.5, palette.accent_amber))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(sub.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(10.0))
                            .text_color(palette.text_muted)
                            .child(t!("favorites_explorer.items_count", count = sub_total).to_string())
                            .child(kit_icon(IconName::ChevronRight, 11.0, palette.text_muted)),
                    ),
            );
        }

        for (row_idx, clip) in direct_clips {
            let on_act = Rc::clone(&callbacks.on_activate_clip);
            let on_ctx = Rc::clone(&callbacks.on_clip_context_menu);
            let title = if !clip.alias.trim().is_empty() {
                clip.alias.trim().to_owned()
            } else {
                clip.preview_text.clone()
            };
            contents_scroll = contents_scroll.child(
                div()
                    .id(SharedString::from(format!("fav-ov-clip-{}", clip.id.0)))
                    .cursor_pointer()
                    .w_full()
                    .rounded(px(7.0))
                    .bg(palette.bg_code)
                    .hover(|s| s.bg(palette.bg_hover))
                    .px(px(10.0))
                    .py(px(7.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(move |_, _, cx| on_act(row_idx, cx))
                    .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                        cx.stop_propagation();
                        on_ctx(row_idx, ev.position, cx);
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(kit_icon(IconName::StarFill, 9.5, palette.accent_amber))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(palette.text_primary)
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.0))
                            .text_color(palette.text_muted)
                            .child(format_relative_time(clip.updated_at_ms)),
                    ),
            );
        }
    }

    div()
        .size_full()
        .rounded(px(clipboardx_model::LayoutSpec::RIGHT_SURFACE_RADIUS))
        .bg(palette.bg_surface)
        .pt(px(14.0))
        .px(px(16.0))
        .pb(px(12.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .overflow_hidden()
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .child(
                            div()
                                .size(px(30.0))
                                .rounded(px(8.0))
                                .bg(palette.accent_amber_soft)
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(kit_icon(IconName::FolderOpen, 15.0, palette.accent_amber)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .line_height(px(17.0))
                                        .font_weight(ui_weight_bold())
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(folder.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .line_height(px(13.0))
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(format!(
                                            "{full_path} · {}",
                                            t!(
                                                "favorites_explorer.folder_stats",
                                                folders = direct_subfolders.len(),
                                                direct = direct_items,
                                                total = total_items
                                            )
                                        )),
                                ),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(overview_action_pill(
                    "fav-ov-new-sub",
                    IconName::FolderPlus,
                    &t!("favorites_explorer.new_subfolder"),
                    palette.accent_blue,
                    palette.accent_blue_soft,
                    palette,
                    move |win, cx| on_new_sub(Some(folder_id), win, cx),
                ))
                .child(overview_action_pill(
                    "fav-ov-open-dir",
                    IconName::FolderOpen,
                    &t!("favorites_explorer.open_folder"),
                    palette.text_primary,
                    palette.bg_elevated,
                    palette,
                    move |_, cx| on_open_dir(Some(folder_id), cx),
                ))
                .child(overview_action_pill(
                    "fav-ov-rename",
                    IconName::Pencil,
                    &t!("favorites_explorer.rename_folder"),
                    palette.text_secondary,
                    palette.bg_elevated,
                    palette,
                    move |win, cx| on_rename(folder_id, win, cx),
                ))
                .child(overview_action_pill(
                    "fav-ov-delete",
                    IconName::Trash,
                    &t!("favorites_explorer.delete_folder"),
                    palette.accent_red,
                    palette.bg_elevated,
                    palette,
                    move |_, cx| on_delete(folder_id, cx),
                )),
        )
        .child(contents_scroll)
        .into_any_element()
}

fn overview_action_pill(
    id: &'static str,
    icon: IconName,
    label: &str,
    fg: gpui_kit::Hsla,
    bg: gpui_kit::Hsla,
    palette: &ThemePalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(bg)
        .hover(|s| s.bg(palette.bg_hover))
        .flex()
        .items_center()
        .gap(px(4.5))
        .text_size(px(10.5))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .on_click(move |_, win, cx| on_click(win, cx))
        .child(kit_icon(icon, 11.0, fg))
        .child(label.to_owned())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_group(id: i64, name: &str, parent_id: Option<i64>) -> Group {
        Group {
            id: GroupId(id),
            name: name.to_owned(),
            parent_id: parent_id.map(GroupId),
            color: None,
            sort_order: 0,
            created_at_ms: id,
        }
    }

    fn mk_clip(id: i64, title: &str, group_id: Option<i64>) -> ClipSummary {
        ClipSummary {
            id: ClipItemId(id),
            content_hash: format!("h{id}"),
            kind: ClipKind::Text,
            subtype: SmartSubtype::Plain,
            detected_lang: None,
            preview_text: title.to_owned(),
            alias: String::new(),
            ocr_text: String::new(),
            thumb_ref: None,
            source_app_name: Some("Editor".to_owned()),
            is_pinned: true,
            group_id: group_id.map(GroupId),
            use_count: 1,
            byte_size: title.len() as u64,
            meta_json: "{}".to_owned(),
            created_at_ms: id,
            updated_at_ms: id,
            match_snippet: None,
        }
    }

    #[test]
    fn tree_counts_flattening_breadcrumbs_and_cycle_guards_work() {
        let groups = vec![
            mk_group(1, "Work", None),
            mk_group(2, "Code", Some(1)),
            mk_group(3, "Personal", None),
        ];
        let clips = vec![
            (0, mk_clip(10, "docker up", Some(2))),
            (1, mk_clip(11, "meeting note", Some(1))),
            (2, mk_clip(12, "loose fav", None)),
        ];

        // Recursive counts: Work has 1 direct + 1 in Code = 2 total.
        let counts = compute_folder_counts(&groups, &clips);
        assert_eq!(counts.get(&GroupId(1)), Some(&(1, 2)));
        assert_eq!(counts.get(&GroupId(2)), Some(&(1, 1)));
        assert_eq!(counts.get(&GroupId(3)), Some(&(0, 0)));

        // Breadcrumbs from root -> Work -> Code.
        let crumbs = folder_breadcrumbs(&groups, Some(GroupId(2)), "Favorites");
        assert_eq!(
            crumbs,
            vec![
                (None, "Favorites".to_owned()),
                (Some(GroupId(1)), "Work".to_owned()),
                (Some(GroupId(2)), "Code".to_owned()),
            ]
        );

        // Cycle prevention rejects dropping Work onto itself or onto child Code.
        let drag_work = ExplorerDragPayload::Folder {
            id: GroupId(1),
            name: "Work".to_owned(),
        };
        assert!(!can_drop_payload(&groups, &clips, &drag_work, Some(GroupId(1))));
        assert!(!can_drop_payload(&groups, &clips, &drag_work, Some(GroupId(2))));
        assert!(can_drop_payload(&groups, &clips, &drag_work, Some(GroupId(3))));
        // Already at root -> cannot drop onto root.
        assert!(!can_drop_payload(&groups, &clips, &drag_work, None));

        // Tree view with Work expanded, Code collapsed -> Personal, Work, Code(collapsed), meeting note, divider, loose fav.
        let mut expanded = HashSet::new();
        expanded.insert(GroupId(1));
        let nodes = build_tree_nodes(&groups, &clips, &expanded, "", None);
        assert!(matches!(nodes[0], ExplorerNode::Folder { id: GroupId(3), depth: 0, .. }));
        assert!(matches!(nodes[1], ExplorerNode::Folder { id: GroupId(1), depth: 0, expanded: true, .. }));
        assert!(matches!(nodes[2], ExplorerNode::Folder { id: GroupId(2), depth: 1, expanded: false, .. }));
        assert!(matches!(nodes[3], ExplorerNode::Clip { row_index: 1, depth: 1, .. }));
        assert!(matches!(nodes[4], ExplorerNode::RootSectionHeader { count: 1 }));
        assert!(matches!(nodes[5], ExplorerNode::Clip { row_index: 2, depth: 0, .. }));

        // Search auto-expands matching branches and hides non-matching folders.
        let matching_only = vec![(0, mk_clip(10, "docker up", Some(2)))];
        let search_nodes = build_tree_nodes(&groups, &matching_only, &HashSet::new(), "docker", None);
        assert_eq!(search_nodes.len(), 3);
        assert!(matches!(search_nodes[0], ExplorerNode::Folder { id: GroupId(1), expanded: true, .. }));
        assert!(matches!(search_nodes[1], ExplorerNode::Folder { id: GroupId(2), expanded: true, .. }));
        assert!(matches!(search_nodes[2], ExplorerNode::Clip { row_index: 0, depth: 2, .. }));

        // Folder drill-down view inside Work shows subfolder Code and direct item meeting note.
        let dir_nodes = build_folder_view_nodes(&groups, &clips, Some(GroupId(1)), "", None);
        assert_eq!(dir_nodes.len(), 2);
        assert!(matches!(dir_nodes[0], ExplorerNode::Folder { id: GroupId(2), depth: 0, .. }));
        assert!(matches!(dir_nodes[1], ExplorerNode::Clip { row_index: 1, depth: 0, .. }));
    }
}
