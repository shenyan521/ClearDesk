//! Dock uses the same live fence model, file transfers and settings as the desktop.
mod layout;
mod panel;
mod physics;
mod render;

use super::*;
pub(super) use panel::DesktopDock;
use pecofence_core::dock::DockSettings;

const COMMON_APP_SLOTS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Member {
    item: Option<ItemId>,
    path: PathBuf,
    title: String,
    folder: bool,
    usage: u64,
    last: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Group {
    id: FenceId,
    title: String,
    destination: Option<PathBuf>,
    common: bool,
    members: Vec<Member>,
}

fn launchable(item: &Member) -> bool {
    !item.folder
        && item.path.extension().is_some_and(|ext| {
            ["lnk", "exe", "url", "appref-ms", "bat", "cmd"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn applications(groups: &[Group]) -> Vec<Member> {
    let mut seen = HashSet::new();
    let mut apps: Vec<_> = groups
        .iter()
        .flat_map(|group| &group.members)
        .filter(|item| launchable(item) && seen.insert(path_key(&item.path)))
        .cloned()
        .collect();
    apps.sort_by_cached_key(|item| (item.title.to_lowercase(), path_key(&item.path)));
    apps
}

fn common_apps(groups: &[Group], apps: &[Member], manual: bool) -> Vec<Member> {
    let preferred: HashSet<_> = groups
        .iter()
        .filter(|g| g.common)
        .flat_map(|g| &g.members)
        .filter(|item| launchable(item))
        .map(|item| path_key(&item.path))
        .collect();
    let mut ranked = apps.to_vec();
    ranked.sort_by_cached_key(|item| {
        let preferred = preferred.contains(&path_key(&item.path));
        (
            manual && !preferred,
            std::cmp::Reverse(item.usage),
            std::cmp::Reverse(item.last),
            !preferred,
        )
    });
    ranked.truncate(COMMON_APP_SLOTS);
    ranked
}

impl App {
    pub(super) fn desktop_double_click(&mut self) {
        if !self.state.config.settings.dock.double_click_switch {
            self.toggle_all_fences();
            return;
        }
        self.end_peek_now();
        if let Some(anchor) = self.anchor.borrow_mut().as_mut()
            && anchor.fences_hidden()
        {
            anchor.toggle_fences_hidden();
        }
        let enabled = !self.state.config.settings.desktop_dock_mode;
        let settings = self.state.config.settings.dock.clone();
        if let Err(error) = self.configure_desktop_dock(enabled, &settings) {
            self.settings_error(&error);
            return;
        }
        self.state.config.settings.desktop_dock_mode = enabled;
        self.resync_windows();
        self.state.mark_dirty();
        self.schedule_save();
    }

    fn dock_groups(&self, settings: &DockSettings) -> Vec<Group> {
        let desktop = shell::user_desktop();
        let mut fences: Vec<_> = self
            .state
            .fences()
            .iter()
            .filter(|f| {
                f.kind != FenceKind::Inbox && (f.kind != FenceKind::Virtual || f.native_enabled)
            })
            .collect();
        fences.sort_by_key(|f| {
            let r = self.state.fence_px_rect(f);
            (r.top, r.left)
        });
        fences
            .into_iter()
            .map(|f| Group {
                id: f.id,
                title: f.title.clone(),
                destination: self.state.portal_path(f.id).or_else(|| desktop.clone()),
                common: settings.is_common_fence(f.id, &f.title),
                members: self
                    .state
                    .items_of(f)
                    .into_iter()
                    .filter_map(|it| {
                        Some(Member {
                            item: Some(it.id),
                            path: PathBuf::from(it.path()?),
                            title: it.display_name.clone(),
                            folder: it.is_folder,
                            usage: u64::from(it.open_count),
                            last: it.last_opened.unwrap_or(0),
                        })
                    })
                    .collect(),
            })
            .collect()
    }

    pub(super) fn configure_desktop_dock(
        &mut self,
        enabled: bool,
        settings: &DockSettings,
    ) -> std::result::Result<(), String> {
        if !enabled {
            window::kill_timer(self.control.hwnd(), TIMER_DOCK);
            if let Some(dock) = &self.resources.dock {
                dock.suspend();
            }
            window::set_timer(self.control.hwnd(), TIMER_GPU_TRIM, GPU_TRIM_IDLE_MS);
            return Ok(());
        }
        let groups = self.dock_groups(settings);
        if self
            .resources
            .dock
            .as_ref()
            .is_none_or(|dock| !dock.alive())
        {
            self.resources.dock = None;
            self.resources.dock = Some(
                DesktopDock::with_stack(self.queue.clone(), self.ctx.stack.clone())
                    .map_err(|e| format!("无法打开 Dock：{e}"))?,
            );
        }
        let dock = self.resources.dock.as_ref().unwrap();
        dock.update(settings.clone(), groups, self.theme_mode);
        dock.resume().map_err(|e| format!("无法显示 Dock：{e}"))?;
        window::set_coalescable_timer(self.control.hwnd(), TIMER_DOCK, 10_000, 2_000);
        Ok(())
    }

    pub(super) fn publish_desktop_dock(&self) {
        if self.state.config.settings.desktop_dock_mode
            && let Some(dock) = &self.resources.dock
        {
            let settings = &self.state.config.settings.dock;
            dock.update(
                settings.clone(),
                self.dock_groups(settings),
                self.theme_mode,
            );
        }
    }

    pub(super) fn dock_foreground_changed(&self) {
        if self.state.config.settings.desktop_dock_mode
            && let Some(dock) = &self.resources.dock
        {
            dock.on_foreground_changed();
        }
    }

    pub(super) fn check_desktop_dock(&mut self) {
        if self.state.config.settings.desktop_dock_mode
            && self
                .resources
                .dock
                .as_ref()
                .is_none_or(|dock| !dock.alive())
        {
            self.resources.dock = None;
            window::kill_timer(self.control.hwnd(), TIMER_DOCK);
            self.state.config.settings.desktop_dock_mode = false;
            self.resync_windows();
            self.settings_mutated();
            self.settings_error("Dock 已退出，已恢复桌面分区。");
        }
    }

    pub(super) fn dock_opened(
        &mut self,
        path: PathBuf,
        item: Option<ItemId>,
        result: std::result::Result<(), String>,
    ) {
        match result {
            Ok(()) => {
                if let Some(item) = item {
                    self.state.note_opened(item);
                    self.schedule_save();
                    self.publish_desktop_dock();
                }
            }
            Err(e) => {
                if let Some(tray) = &self.tray {
                    tray.show_info(
                        "澄桌 ClearDesk",
                        &format!("无法打开：{}\n{e}", path.display()),
                        true,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn common_apps_rank_by_usage_and_keep_every_group() {
        let item = |title: &str, path: &str, usage| Member {
            item: None,
            path: path.into(),
            title: title.into(),
            folder: false,
            usage,
            last: 0,
        };
        let group = |title: &str, common, members| Group {
            id: FenceId::nil(),
            title: title.into(),
            destination: None,
            common,
            members,
        };
        let groups = vec![
            group(
                "设计",
                false,
                vec![
                    item("工具", "D:/工具.lnk", 6),
                    item("文档", "D:/笔记.txt", 22),
                ],
            ),
            group(
                "程序",
                true,
                vec![
                    item("复制", "d:\\工具.lnk", 6),
                    item("编辑器", "D:/edit.exe", 0),
                ],
            ),
            group("空分区", false, vec![]),
        ];
        let apps = applications(&groups);
        assert_eq!(apps.len(), 2);
        assert_eq!(common_apps(&groups, &apps, false)[0].title, "工具");
        let mut apps = apps;
        apps.push(item("高频应用", "D:/other.exe", 999));
        assert_eq!(common_apps(&groups, &apps, false)[0].title, "高频应用");
        assert_eq!(common_apps(&groups, &apps, true)[2].title, "高频应用");
        assert_eq!(groups[0].members.len(), 2);
        assert!(groups[2].members.is_empty());
    }
}
