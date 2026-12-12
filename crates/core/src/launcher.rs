//! On-demand local launcher. The caller owns the lifetime of the index.
use crate::{hotkey::Hotkey, text_match::QueryMatcher};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Priority {
    #[default]
    Desktop,
    StartMenu,
    Apps,
    Name,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, rename_all = "camelCase")]
pub struct LauncherSettings {
    pub enabled: bool,
    pub hotkey: String,
    pub double_ctrl: bool,
    pub width: u32,
    pub rows: u32,
    pub theme: String,
    pub priority: Priority,
    pub common_folders: bool,
    pub folder: String,
}
impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: "Alt+Space".into(),
            double_ctrl: true,
            width: 680,
            rows: 6,
            theme: "auto".into(),
            priority: Priority::Desktop,
            common_folders: true,
            folder: String::new(),
        }
    }
}
impl LauncherSettings {
    pub fn shortcut(&self) -> Result<Option<Hotkey>, &'static str> {
        if !self.enabled || self.hotkey.is_empty() {
            return Ok(None);
        }
        let h = Hotkey::parse(&self.hotkey).map_err(|_| "无法识别搜索快捷键")?;
        if h != Hotkey::new(1, 0x20) && h.check().is_err() {
            return Err("请使用有效的组合键，避开系统和编辑快捷键");
        }
        Ok(Some(h))
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    pub kind: usize,
}
pub const TYPES: [&str; 5] = ["全部", "应用", "文件夹", "文档", "图片"];
impl Hit {
    pub fn label(&self) -> &str {
        if self.kind == 1
            && self
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            self.name
                .rsplit_once('.')
                .map_or(&self.name, |(stem, _)| stem)
        } else {
            &self.name
        }
    }
}
fn classify(path: &Path, dir: bool) -> usize {
    if dir {
        return 2;
    }
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "lnk" | "exe" | "appref-ms" => 1,
        "doc" | "docx" | "xlsx" | "xls" | "pptx" | "ppt" | "pdf" | "txt" | "md" | "rtf" | "csv"
        | "odt" | "wps" => 3,
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "heic" | "bmp" | "svg" | "tiff" => 4,
        _ => 5,
    }
}
#[cfg(windows)]
fn skip(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // Hidden, system and reparse entries (including junction cycles).
    meta.file_attributes() & (2 | 4 | 0x400) != 0
}
#[cfg(not(windows))]
fn skip(meta: &std::fs::Metadata) -> bool {
    meta.is_symlink()
}

/// Breadth first, returning partial batches so a large folder never blocks typing.
pub fn scan(
    roots: Vec<PathBuf>,
    stop: &AtomicBool,
    mut emit: impl FnMut(Vec<Hit>) -> bool,
) -> bool {
    let mut todo = VecDeque::from(roots);
    let mut visited = HashSet::new();
    let mut batch = Vec::new();
    let mut total = 0;
    while let Some(folder) = todo.pop_front() {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        if !visited.insert(folder.to_string_lossy().to_lowercase()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if skip(&meta) {
                continue;
            }
            let path = entry.path();
            let kind = classify(&path, meta.is_dir());
            if meta.is_dir() {
                todo.push_back(path.clone())
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            batch.push(Hit { path, name, kind });
            total += 1;
            if (batch.len() == 512 || total == 64) && !emit(std::mem::take(&mut batch)) {
                return false;
            }
            if total >= 100_000 {
                if !batch.is_empty() {
                    emit(batch);
                }
                return true;
            }
        }
    }
    if !batch.is_empty() {
        emit(batch);
    }
    false
}

pub fn find(index: &[Hit], query: &str, kind: usize) -> Vec<Hit> {
    find_ranked(index, query, kind, Priority::Apps, &[])
}

/// `preferred` contains known folders resolved by the platform, including redirected desktops.
pub fn find_ranked(
    index: &[Hit],
    query: &str,
    kind: usize,
    priority: Priority,
    preferred: &[PathBuf],
) -> Vec<Hit> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let matcher = QueryMatcher::new(&q);
    let mut scratch = String::new();
    let mut hits = Vec::new();
    for h in index {
        if kind != 0 && kind != h.kind {
            continue;
        }
        if !matcher.matches_with_scratch(&h.name, &mut scratch) {
            continue;
        }
        let name = h.label().to_lowercase();
        let rank = if name == q || h.name.eq_ignore_ascii_case(&q) {
            0
        } else if name.starts_with(&q) {
            1
        } else {
            matcher.phonetic_rank(&name)
        };
        let favored = match priority {
            Priority::Desktop => preferred
                .iter()
                .any(|root| h.path.parent() == Some(root.as_path())),
            Priority::StartMenu => preferred.iter().any(|root| h.path.starts_with(root)),
            Priority::Apps => h.kind == 1,
            Priority::Name => false,
        };
        let app_first = priority != Priority::Name && h.kind == 1;
        hits.push(((rank, !favored, !app_first, name.chars().count(), name), h));
    }
    hits.sort_unstable_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.path.cmp(&y.path)));
    hits.into_iter().take(100).map(|(_, h)| h.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scan_and_filter_real_files_without_duplicate_roots() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(root.join("报告")).unwrap();
        for name in ["报告/Report.docx", "report.PNG", "report.lnk", "微信.lnk"] {
            std::fs::write(root.join(name), b"").unwrap();
        }
        let mut data = vec![];
        let stop = AtomicBool::new(false);
        scan(
            vec![root.clone(), root.clone(), root.join("报告")],
            &stop,
            |b| {
                data.extend(b);
                true
            },
        );
        assert_eq!(find(&data, "report", 0).len(), 3);
        assert_eq!(find(&data, "report", 0)[0].kind, 1);
        assert_eq!(find(&data, "report", 3)[0].name, "Report.docx");
        assert_eq!(find(&data, "report", 4).len(), 1);
        assert_eq!(find(&data, "baogao", 2).len(), 1);
        assert_eq!(find(&data, "wx", 1).len(), 1);
        stop.store(true, Ordering::Relaxed);
        scan(vec![root.clone()], &stop, |_| panic!("cancelled"));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn wechat_priority_applies_to_full_names_pinyin_and_initials() {
        let desktop = PathBuf::from("redirected/桌面");
        let menu = PathBuf::from("Programs");
        let app = desktop.join("微信.LNK");
        let link = menu.join("微信/微信.lnk");
        let index = [
            (menu.join("微信"), 2),
            (link.clone(), 1),
            (desktop.join("卸载微信.lnk"), 1),
            (desktop.join("微信助手.lnk"), 1),
            (app.clone(), 1),
            (desktop.join("文档/微信.lnk"), 1),
        ]
        .into_iter()
        .map(|(path, kind)| Hit {
            name: path.file_name().unwrap().to_str().unwrap().into(),
            path,
            kind,
        })
        .collect::<Vec<_>>();
        for q in ["微信", "weixin", "WX", "wei x"] {
            let hits = find_ranked(
                &index,
                q,
                0,
                Priority::Desktop,
                std::slice::from_ref(&desktop),
            );
            assert_eq!(hits[0].path, app, "{q}");
            assert_eq!(hits[0].label(), "微信");
            assert_eq!(
                find_ranked(
                    &index,
                    q,
                    0,
                    Priority::StartMenu,
                    std::slice::from_ref(&menu)
                )[0]
                .path,
                link
            );
            assert_eq!(find(&index, q, 2)[0].path, menu.join("微信"));
        }
        assert_eq!(find_ranked(&index, "wx", 0, Priority::Name, &[])[0].kind, 2);
        assert_eq!(find(&index, "wx", 0)[0].kind, 1);
    }

    #[test]
    fn defaults_and_custom_bindings() {
        let mut config: LauncherSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(config.priority, Priority::Desktop);
        config.priority = Priority::StartMenu;
        assert_eq!(config.shortcut(), Ok(Some(Hotkey::new(1, 32))));
        assert!(config.double_ctrl);
        config.hotkey = "Ctrl+C".into();
        assert!(config.shortcut().is_err());
        config.hotkey = "Ctrl+Shift+K".into();
        config.rows = 8;
        let restored: LauncherSettings =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored, config);
        assert_eq!(restored.shortcut().unwrap().unwrap().vk, 75);
    }
}
