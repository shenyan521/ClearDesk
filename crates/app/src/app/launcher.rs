//! Quick search has its own session. It never floats fences or changes tabs.
use super::*;
use crate::peek_search::{self, SearchResult};
use pecofence_core::launcher::{self, Hit, LauncherSettings, Priority};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};

pub(super) const KEY: i32 = 120;
pub(super) const TAP: i32 = 121;
pub(super) const TIMER: usize = 75;
#[derive(Default)]
pub(super) struct Launcher {
    registered: Option<Hotkey>,
    pub(super) session: Option<Search>,
}
struct Response {
    query: String,
    kind: usize,
    hits: Vec<Hit>,
    done: bool,
    capped: bool,
}
pub(super) struct Search {
    stop: Arc<AtomicBool>,
    input: mpsc::Sender<(String, usize)>,
    output: mpsc::Receiver<Response>,
    query: String,
    kind: usize,
    hits: Vec<Hit>,
    selected: usize,
    user_selected: bool,
}
impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
fn roots(settings: &LauncherSettings) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let desktops: Vec<_> = [shell::user_desktop(), shell::public_desktop()]
        .into_iter()
        .flatten()
        .collect();
    let mut menus = Vec::new();
    for key in ["APPDATA", "ProgramData"] {
        if let Some(base) = std::env::var_os(key) {
            menus.push(PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs"));
        }
    }
    let preferred = match settings.priority {
        Priority::Desktop => desktops.clone(),
        Priority::StartMenu => menus.clone(),
        _ => vec![],
    };
    let mut paths = desktops;
    paths.extend(menus);
    if !settings.folder.is_empty() {
        paths.push(PathBuf::from(&settings.folder));
    }
    if settings.common_folders {
        paths.extend(
            [
                shell::user_documents(),
                shell::user_downloads(),
                shell::user_pictures(),
            ]
            .into_iter()
            .flatten(),
        );
    }
    (paths, preferred)
}
impl Search {
    fn start(settings: &LauncherSettings) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (batch_tx, batches) = mpsc::sync_channel(4);
        let (input, queries) = mpsc::channel::<(String, usize)>();
        let (results, output) = mpsc::channel();
        let (paths, preferred) = roots(settings);
        let priority = settings.priority;
        let flag = stop.clone();
        std::thread::Builder::new()
            .name("launcher-files".into())
            .spawn(move || {
                let capped =
                    launcher::scan(paths, &flag, |batch| batch_tx.send((batch, false)).is_ok());
                let _ = batch_tx.send((Vec::new(), capped));
            })?;
        let flag = stop.clone();
        std::thread::Builder::new()
            .name("launcher-match".into())
            .spawn(move || {
                let mut index = Vec::new();
                let mut query = String::new();
                let mut kind = 0;
                let mut done = false;
                let mut capped = false;
                let mut last = Instant::now();
                let mut dirty = false;
                while !flag.load(Ordering::Relaxed) {
                    if done {
                        let Ok(next) = queries.recv() else { break };
                        (query, kind) = next;
                        dirty = true;
                    } else {
                        match batches.recv_timeout(Duration::from_millis(24)) {
                            Ok((batch, limit)) => {
                                done = batch.is_empty();
                                capped = limit;
                                index.extend(batch);
                                dirty = true;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                done = true;
                                dirty = true;
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                        }
                    }
                    let mut changed = false;
                    while let Ok(next) = queries.try_recv() {
                        (query, kind) = next;
                        changed = true;
                        dirty = true;
                    }
                    if dirty && (done || changed || last.elapsed() >= Duration::from_millis(160)) {
                        let hits =
                            launcher::find_ranked(&index, &query, kind, priority, &preferred);
                        if results
                            .send(Response {
                                query: query.clone(),
                                kind,
                                hits,
                                done,
                                capped,
                            })
                            .is_err()
                        {
                            break;
                        }
                        dirty = false;
                        last = Instant::now();
                    }
                }
            })?;
        Ok(Self {
            stop,
            input,
            output,
            query: String::new(),
            kind: 0,
            hits: vec![],
            selected: 0,
            user_selected: false,
        })
    }
    fn render(&self) {
        let rows = self
            .hits
            .iter()
            .map(|h| SearchResult {
                name: h.label().to_owned(),
                icon_path: Some(h.path.clone()),
                detail: format!(
                    "{}  ·  {}",
                    launcher::TYPES.get(h.kind).unwrap_or(&"文件"),
                    h.path.display()
                ),
            })
            .collect();
        peek_search::set_results(rows, self.selected, !self.query.is_empty());
    }
    pub(super) fn update(&mut self, kind: Option<usize>) {
        let query = peek_search::query()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let kind = kind.map_or(self.kind, |n| {
            if n == usize::MAX {
                (self.kind + 1) % launcher::TYPES.len()
            } else {
                n
            }
        });
        if self.query == query && self.kind == kind {
            return;
        }
        self.query = query;
        self.kind = kind;
        self.hits.clear();
        self.selected = 0;
        self.user_selected = false;
        peek_search::set_scope(self.kind, "正在搜索…");
        self.render();
        let _ = self.input.send((self.query.clone(), self.kind));
    }
    pub(super) fn poll(&mut self) {
        let Some(r) = self
            .output
            .try_iter()
            .filter(|r| r.query == self.query && r.kind == self.kind)
            .last()
        else {
            return;
        };
        // A later scan batch may have a better first hit. Only pin explicit navigation.
        self.selected = if self.user_selected {
            self.hits
                .get(self.selected)
                .and_then(|prev| r.hits.iter().position(|h| h.path == prev.path))
                .unwrap_or(0)
        } else {
            0
        };
        self.hits = r.hits;
        let status = if !r.done {
            "搜索中…"
        } else if r.capped {
            "已达索引上限"
        } else if self.query.is_empty() {
            "输入名称或拼音"
        } else if self.hits.is_empty() {
            "未找到匹配项"
        } else {
            ""
        };
        peek_search::set_scope(self.kind, status);
        self.render();
    }
    pub(super) fn step(&mut self, step: i32) {
        if !self.hits.is_empty() {
            self.user_selected = true;
            self.selected =
                (self.selected as i32 + step).rem_euclid(self.hits.len() as i32) as usize;
            self.render();
        }
    }
}
impl App {
    pub(super) fn configure_launcher(
        &mut self,
        config: &LauncherSettings,
    ) -> std::result::Result<(), String> {
        let key = config.shortcut().map_err(str::to_owned)?;
        let hwnd = self.control.hwnd();
        let old = self.launcher.registered;
        if key != old {
            if old.is_some() {
                hotkey::unregister(hwnd, KEY);
            }
            if let Some(h) = key
                && !hotkey::register_priority(hwnd, KEY, h.mods | hotkey::mods::NOREPEAT, h.vk)
            {
                self.launcher.registered = old.filter(|k| {
                    hotkey::register_priority(hwnd, KEY, k.mods | hotkey::mods::NOREPEAT, k.vk)
                });
                return Err("搜索快捷键与其他功能冲突，请更换组合键".into());
            }
            self.launcher.registered = key;
        }
        if !hotkey::double_ctrl(
            (config.enabled && config.double_ctrl).then_some((hwnd.0 as usize, TAP)),
        ) {
            self.settings_error("双击 Ctrl 无法启用，请使用组合快捷键");
        }
        Ok(())
    }
    pub(super) fn release_launcher(&mut self) {
        if self.launcher.registered.take().is_some() {
            hotkey::unregister(self.control.hwnd(), KEY);
        }
        hotkey::double_ctrl(None);
    }
    pub(super) fn sync_launcher(&mut self) {
        let config = self.state.config.settings.launcher.clone();
        if let Err(e) = self.configure_launcher(&config) {
            self.settings_error(&e);
            if let Some(t) = &self.tray {
                t.show_info("快捷搜索", &e, true);
            }
            hotkey::double_ctrl(
                (config.enabled && config.double_ctrl)
                    .then_some((self.control.hwnd().0 as usize, TAP)),
            );
        }
    }
    pub(super) fn close_launcher(&mut self) {
        if self.launcher.session.take().is_some() {
            window::kill_timer(self.control.hwnd(), TIMER);
            peek_search::close();
        }
    }
    pub(super) fn toggle_launcher(&mut self) {
        if self.launcher.session.is_some() {
            self.close_launcher();
            return;
        }
        if !self.state.config.settings.launcher.enabled {
            return;
        }
        self.end_peek_now();
        let config = &self.state.config.settings.launcher;
        let Ok(search) = Search::start(config) else {
            if let Some(t) = &self.tray {
                t.show_info("快捷搜索", "无法启动搜索线程", true);
            }
            return;
        };
        let dark = match config.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => self.theme_mode == ThemeMode::Dark,
        };
        peek_search::open_launcher(self.queue.clone(), dark, config.width, config.rows);
        if peek_search::is_open() {
            self.launcher.session = Some(search);
            window::set_timer(self.control.hwnd(), TIMER, 40);
        }
    }
    pub(super) fn launch_result(&mut self, location: bool) {
        let Some(session) = &self.launcher.session else {
            return;
        };
        let Some(hit) = session.hits.get(session.selected) else {
            return;
        };
        if peek_search::query()
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            != session.query
        {
            return;
        }
        let target = if location {
            hit.path.parent().unwrap_or(&hit.path)
        } else {
            &hit.path
        };
        if shell::shell_execute(target, None, Some(self.control.hwnd())).is_err() {
            if let Some(t) = &self.tray {
                t.show_info(
                    "快捷搜索",
                    "无法打开该项目，请检查文件是否已移动或删除",
                    true,
                );
            }
        } else {
            self.close_launcher();
        }
    }
}
