//! Config persistence: atomic writes, `.bak` rotation, daily backups, load fallbacks (plan §7.5).

use crate::geometry::MAX_DIP;
use crate::model::{Config, NormGeometry, SCHEMA_VERSION};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Fences per layout. Enforced where fences are created (`AppState::new_fence`, the IPC create
/// paths) as well as here, so a save can never be refused for it.
pub const MAX_FENCES: usize = 64;
pub const DAILY_BACKUPS_KEPT: usize = 7;
/// Unreadable primaries moved aside by [`ConfigStore::load_reporting`]; the oldest go first.
pub const UNREADABLE_KEPT: usize = 5;
const UNREADABLE_PREFIX: &str = "config.unreadable-";

#[derive(Debug)]
pub enum LoadOutcome {
    /// Loaded from the primary file.
    Primary(Config),
    /// Primary missing/corrupt; loaded from `.bak` or a daily backup (path given).
    Recovered(Config, PathBuf),
    /// Nothing usable: fresh default (first run or total loss).
    Fresh(Config),
}

/// A failed [`ConfigStore::save`]: the step that failed (a fixed name, safe to log) and why.
#[derive(Debug)]
pub struct SaveError {
    pub step: &'static str,
    pub error: io::Error,
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.step, self.error)
    }
}

impl std::error::Error for SaveError {}

#[derive(Clone)]
pub struct ConfigStore {
    dir: PathBuf,
}

impl ConfigStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn primary_path(&self) -> PathBuf {
        self.dir.join("config.json")
    }
    fn bak_path(&self) -> PathBuf {
        self.dir.join("config.bak")
    }
    pub fn tmp_path(&self) -> PathBuf {
        self.dir.join("config.json.tmp")
    }
    fn backups_dir(&self) -> PathBuf {
        self.dir.join("backups")
    }

    fn parse(path: &Path) -> Option<Config> {
        Self::parse_file(path).ok()
    }

    /// Reads and validates any config file (import / backup restore), with the reason on error.
    pub fn parse_file(path: &Path) -> Result<Config, String> {
        let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::parse_text(&text)
    }

    fn parse_text(text: &str) -> Result<Config, String> {
        // Windows PowerShell 5.1 `Set-Content -Encoding utf8` and Notepad can add a BOM.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut cfg: Config = serde_json::from_str(text).map_err(|e| e.to_string())?;
        // Migrate legacy `settings.tools.takeWinV` -> `settings.clipboard.takeWinV` when the
        // new field was absent in older configs (moved in 0.3.0).
        if !cfg.settings.clipboard.take_win_v && text.contains("\"takeWinV\"") {
            if let Ok(raw) = serde_json::from_str::<serde_json::Value>(text) {
                let settings = raw.get("settings");
                let has_new = settings
                    .and_then(|s| s.get("clipboard"))
                    .and_then(|c| c.get("takeWinV"))
                    .is_some();
                let legacy = settings
                    .and_then(|s| s.get("tools"))
                    .and_then(|t| t.get("takeWinV"))
                    .and_then(|v| v.as_bool());
                if !has_new && legacy == Some(true) {
                    cfg.settings.clipboard.take_win_v = true;
                }
            }
        }
        // 0.2.1 stripped the long-path prefix from network portals as `UNC\server\share`.
        // Repair saved layouts and snapshots before a portal is listed or restored.
        for fence in cfg
            .layouts
            .iter_mut()
            .chain(
                cfg.snapshots
                    .iter_mut()
                    .flat_map(|snapshot| &mut snapshot.layouts),
            )
            .flat_map(|layout| &mut layout.fences)
        {
            if let crate::model::ItemSourceSpec::Folder { path, .. } = &mut fence.source
                && let Some(rest) = path.strip_prefix(r"UNC\")
            {
                *path = format!(r"\\{rest}");
            }
        }
        validate(&cfg)?;
        if cfg.schema_version < SCHEMA_VERSION {
            cfg.schema_version = SCHEMA_VERSION;
        }
        Ok(cfg)
    }

    /// Writes the config as pretty JSON to an arbitrary path (export).
    pub fn export_to(cfg: &Config, path: &Path) -> io::Result<()> {
        fs::write(path, Self::to_json(cfg)?)
    }

    /// The file text: pretty JSON with the `$schema` field pointing at the published schema
    /// (serde_json sorts keys, and `$` sorts first, so it is the first line after the brace).
    fn to_json(cfg: &Config) -> io::Result<String> {
        if cfg.schema.as_deref() == Some(crate::model::CONFIG_SCHEMA_URL) {
            // A loaded config already carries it: no copy of the whole config per save.
            return serde_json::to_string_pretty(cfg).map_err(io::Error::other);
        }
        let mut cfg = cfg.clone();
        cfg.schema = Some(crate::model::CONFIG_SCHEMA_URL.to_string());
        serde_json::to_string_pretty(&cfg).map_err(io::Error::other)
    }

    /// Loads with fallbacks: primary -> .bak -> newest daily backup -> default, plus where an
    /// unreadable primary was moved. A `config.json` that exists
    /// but does not parse or validate (written by a newer version, or hand-edited) is renamed
    /// to `config.unreadable-<date>-<secs>.json` first: the `.bak` rotation in [`Self::save`]
    /// would otherwise turn it into `config.bak` and delete it on the next save.
    /// Sharing/lock violations are never quarantined: the file is still good.
    pub fn load_reporting(&self) -> (LoadOutcome, Option<PathBuf>) {
        let primary = self.primary_path();
        // Only successfully read, invalid content is quarantined. Any I/O failure leaves the
        // primary untouched, including a sharing violation that starts after an earlier read.
        for attempt in 1..=8 {
            match fs::read(&primary) {
                Ok(bytes) => {
                    let parsed = std::str::from_utf8(&bytes)
                        .map_err(|e| e.to_string())
                        .and_then(Self::parse_text);
                    return match parsed {
                        Ok(c) => (LoadOutcome::Primary(c), None),
                        Err(_) => (self.load_fallbacks(), self.quarantine(&primary)),
                    };
                }
                Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) && attempt < 8 => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                Err(_) => return (self.load_fallbacks(), None),
            }
        }
        (self.load_fallbacks(), None)
    }

    fn quarantine(&self, primary: &Path) -> Option<PathBuf> {
        let secs = crate::now_unix();
        let to = self.dir.join(format!(
            "{UNREADABLE_PREFIX}{}-{secs}.json",
            today_yyyy_mm_dd()
        ));
        // A copy still protects it when the rename is refused (the save then rotates the
        // original into .bak as before, but this copy is never touched).
        if fs::rename(primary, &to).is_err() && fs::copy(primary, &to).is_err() {
            return None;
        }
        let mut kept: Vec<PathBuf> = fs::read_dir(&self.dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with(UNREADABLE_PREFIX))
                    })
                    .collect()
            })
            .unwrap_or_default();
        kept.sort();
        while kept.len() > UNREADABLE_KEPT {
            let _ = fs::remove_file(kept.remove(0));
        }
        Some(to)
    }

    fn load_fallbacks(&self) -> LoadOutcome {
        if let Some(c) = Self::parse(&self.bak_path()) {
            return LoadOutcome::Recovered(c, self.bak_path());
        }
        let mut backups = self.list_backups();
        backups.sort();
        for p in backups.into_iter().rev() {
            if let Some(c) = Self::parse(&p) {
                return LoadOutcome::Recovered(c, p);
            }
        }
        LoadOutcome::Fresh(Config::default())
    }

    /// A complete recovery point, independent of daily backup rotation.
    pub fn save_recovery(&self, cfg: &Config) -> io::Result<PathBuf> {
        let dir = self.backups_dir();
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}-before-{}-{}.json", today_yyyy_mm_dd(), crate::now_unix(), uuid::Uuid::new_v4()));
        let tmp = path.with_extension("tmp");
        let mut file = fs::File::create_new(&tmp)?;
        io::Write::write_all(&mut file, Self::to_json(cfg)?.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, &path)?;
        Ok(path)
    }

    pub fn list_backups(&self) -> Vec<PathBuf> {
        fs::read_dir(self.backups_dir())
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|e| e == "json"))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Atomically writes the config: tmp → fsync → rotate old to .bak → rename tmp over primary.
    pub fn save(&self, cfg: &Config) -> Result<(), SaveError> {
        let at = |step: &'static str| move |error: io::Error| SaveError { step, error };
        validate(cfg)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            .map_err(at("validate"))?;
        fs::create_dir_all(&self.dir).map_err(at("create folder"))?;
        let json = Self::to_json(cfg).map_err(at("serialize"))?;
        {
            let mut f = fs::File::create(self.tmp_path()).map_err(at("create temp file"))?;
            io::Write::write_all(&mut f, json.as_bytes()).map_err(at("write temp file"))?;
            f.sync_all().map_err(at("flush temp file"))?;
        }
        let primary = self.primary_path();
        // Preserve the previous good backup if the primary could not be quarantined.
        let rotate_primary = Self::parse(&primary).is_some();
        let mut rotated = false;
        if rotate_primary {
            // Best effort: keep the previous good file as .bak.
            let _ = fs::remove_file(self.bak_path());
            rotated = fs::rename(&primary, self.bak_path()).is_ok();
        }
        match fs::rename(self.tmp_path(), &primary) {
            Ok(()) => {}
            // The Store edition sees %APPDATA% merged with its package's copy, and Windows
            // refuses renames in it when %APPDATA% was moved to another drive (the .bak
            // rotation above fails too). Write the file in place, keeping the old one as .bak.
            // Without that copy a torn write would leave nothing readable, so it must succeed;
            // the new file is flushed like the temp file before the temp file goes.
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                if rotate_primary && primary.exists() {
                    fs::copy(&primary, self.bak_path()).map_err(at("keep config.bak"))?;
                }
                let mut f = fs::File::create(&primary).map_err(at("write config.json"))?;
                io::Write::write_all(&mut f, json.as_bytes()).map_err(at("write config.json"))?;
                f.sync_all().map_err(at("flush config.json"))?;
                let _ = fs::remove_file(self.tmp_path());
            }
            Err(e) => {
                // Put the previous file back: a load never looks at the temp file.
                if rotated {
                    let _ = fs::rename(self.bak_path(), &primary);
                }
                return Err(at("replace config.json")(e));
            }
        }
        self.daily_backup(&json).map_err(at("daily backup"))?;
        Ok(())
    }

    /// Writes at most one backup per day and prunes to `DAILY_BACKUPS_KEPT`.
    fn daily_backup(&self, json: &str) -> io::Result<()> {
        let dir = self.backups_dir();
        fs::create_dir_all(&dir)?;
        let today = today_yyyy_mm_dd();
        let path = dir.join(format!("{today}.json"));
        if !path.exists() {
            fs::write(&path, json)?;
        }
        let mut backups = self.list_backups();
        backups.retain(|p| p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
            s.len() == 10 && s.bytes().enumerate().all(|(i, c)| match i {
                4 | 7 => c == b'-',
                _ => c.is_ascii_digit(),
            })
        }));
        backups.sort();
        while backups.len() > DAILY_BACKUPS_KEPT {
            let oldest = backups.remove(0);
            let _ = fs::remove_file(oldest);
        }
        Ok(())
    }
}

/// Range checks from plan §7.5.
pub fn validate(cfg: &Config) -> Result<(), String> {
    if cfg.schema_version == 0 || cfg.schema_version > SCHEMA_VERSION {
        return Err(format!("unsupported schemaVersion {}", cfg.schema_version));
    }
    for layout in &cfg.layouts {
        if layout.fences.len() > MAX_FENCES {
            return Err(format!("too many fences: {}", layout.fences.len()));
        }
        let inboxes = layout
            .fences
            .iter()
            .filter(|f| f.kind == crate::model::FenceKind::Inbox)
            .count();
        if inboxes > 1 {
            return Err(format!("layout has {inboxes} inbox fences"));
        }
        for f in &layout.fences {
            let g = &f.geometry;
            if !(g.w.is_finite() && g.h.is_finite() && g.x.is_finite() && g.y.is_finite()) {
                return Err(format!("fence {} has non-finite geometry", f.title));
            }
        }
    }
    Ok(())
}

/// `g`'s size clamped to 1 to 8192 DIP each way.
fn size_in_range(g: &NormGeometry) -> (f32, f32) {
    (g.w.clamp(1.0, MAX_DIP), g.h.clamp(1.0, MAX_DIP))
}

/// Brings fence sizes outside 1 to 8192 DIP (a hand-edited file) into that range, for the app
/// to load or import the file with just those sizes changed. True when one changed.
pub fn clamp_sizes(cfg: &mut Config) -> bool {
    let mut changed = false;
    for f in cfg.layouts.iter_mut().flat_map(|l| &mut l.fences) {
        let (w, h) = size_in_range(&f.geometry);
        if (w, h) != (f.geometry.w, f.geometry.h) {
            (f.geometry.w, f.geometry.h) = (w, h);
            changed = true;
        }
    }
    changed
}

/// Severity of a [`lint`] finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LintLevel {
    /// The app would refuse or silently drop this.
    Error,
    /// Loads, but something will not behave as the file suggests.
    Warning,
}

/// One finding of [`lint`].
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lint {
    pub level: LintLevel,
    pub message: String,
    /// What the finding is about (`rule:<name>`, `fence:<title>`, `layout:<n>`, `file`).
    pub subject: String,
}

fn lint_at(out: &mut Vec<Lint>, level: LintLevel, subject: impl Into<String>, message: String) {
    out.push(Lint {
        level,
        message,
        subject: subject.into(),
    });
}

/// Cross-checks a configuration that already passed [`validate`] for things that load but will
/// not work as written: rules whose target fence exists in no layout, portals whose folder is
/// gone, tabs hosted by a missing fence, duplicate fence ids, fence sizes the app clamps,
/// memberships of unknown items, more snapshots than the app keeps, a missing or foreign
/// `$schema`. Pure apart from the folder existence checks; safe to run on an exported file
/// without the app.
pub fn lint(cfg: &Config) -> Vec<Lint> {
    use crate::model::FenceKind;
    use crate::rules::Target;
    let mut out = Vec::new();
    match cfg.schema.as_deref() {
        None => lint_at(
            &mut out,
            LintLevel::Warning,
            "file",
            format!(
                "no \"$schema\" field; add {:?} for editor validation",
                crate::model::CONFIG_SCHEMA_URL
            ),
        ),
        Some(url) if url != crate::model::CONFIG_SCHEMA_URL => lint_at(
            &mut out,
            LintLevel::Warning,
            "file",
            format!(
                "\"$schema\" is {url:?}; ClearDesk uses the offline identifier {:?}",
                crate::model::CONFIG_SCHEMA_URL
            ),
        ),
        Some(_) => {}
    }
    if cfg.layouts.is_empty() {
        lint_at(
            &mut out,
            LintLevel::Warning,
            "file",
            "no layouts: the app will create a default one on load".into(),
        );
    }
    let mut all_fences: Vec<(&crate::model::Fence, usize)> = Vec::new();
    for (li, layout) in cfg.layouts.iter().enumerate() {
        let subject = format!("layout:{li}");
        if layout.fences.iter().all(|f| f.kind != FenceKind::Inbox) {
            lint_at(
                &mut out,
                LintLevel::Warning,
                &subject,
                "no inbox fence; the app adds one on load".into(),
            );
        }
        let mut seen = std::collections::HashSet::new();
        for f in &layout.fences {
            if !seen.insert(f.id) {
                lint_at(
                    &mut out,
                    LintLevel::Error,
                    format!("fence:{}", f.title),
                    format!("fence id {} appears twice in layout {li}", f.id),
                );
            }
            all_fences.push((f, li));
        }
        for f in &layout.fences {
            let subject = format!("fence:{}", f.title);
            if let Some(host) = f.tab_host {
                match layout.fences.iter().find(|h| h.id == host) {
                    None => lint_at(
                        &mut out,
                        LintLevel::Warning,
                        &subject,
                        format!(
                            "hosted by tab host {host}, which is not in layout {li}; shown as its own window"
                        ),
                    ),
                    Some(h) if h.tab_host.is_some() => lint_at(
                        &mut out,
                        LintLevel::Warning,
                        &subject,
                        format!("tab host {:?} is itself a tab", h.title),
                    ),
                    Some(_) => {}
                }
            }
            if let crate::model::ItemSourceSpec::Folder { path, .. } = &f.source
                && !Path::new(path).is_dir()
            {
                lint_at(
                    &mut out,
                    LintLevel::Warning,
                    &subject,
                    format!(
                        "portal folder {path:?} does not exist (or is not reachable from here)"
                    ),
                );
            }
            let g = &f.geometry;
            let (w, h) = size_in_range(g);
            if (w, h) != (g.w, g.h) {
                lint_at(
                    &mut out,
                    LintLevel::Warning,
                    &subject,
                    format!(
                        "size {}x{} is out of range; the app changes it to {w}x{h}",
                        g.w, g.h
                    ),
                );
            }
            if f.kind == FenceKind::FolderPortal
                && !matches!(f.source, crate::model::ItemSourceSpec::Folder { .. })
            {
                lint_at(
                    &mut out,
                    LintLevel::Error,
                    &subject,
                    "portal fence without a folder source".into(),
                );
            }
            let unknown = f
                .items
                .iter()
                .filter(|r| !cfg.items.contains_key(&r.item_id))
                .count();
            if unknown > 0 {
                lint_at(
                    &mut out,
                    LintLevel::Warning,
                    &subject,
                    format!(
                        "{unknown} membership entr{} refer to items missing from \"items\"; they are ignored",
                        if unknown == 1 { "y" } else { "ies" }
                    ),
                );
            }
        }
    }
    for rule in &cfg.rules.list {
        if let Target::Fence(id) = rule.target {
            match all_fences.iter().find(|(f, _)| f.id == id) {
                None => lint_at(
                    &mut out,
                    LintLevel::Warning,
                    format!("rule:{}", rule.name),
                    format!(
                        "target fence {id} exists in no layout; matches fall back to the inbox"
                    ),
                ),
                Some((f, _)) if f.kind == FenceKind::FolderPortal => lint_at(
                    &mut out,
                    LintLevel::Error,
                    format!("rule:{}", rule.name),
                    format!(
                        "target {:?} is a folder portal; rules can only target virtual fences or the inbox",
                        f.title
                    ),
                ),
                Some(_) => {}
            }
        }
        if rule.all_of.is_empty() {
            lint_at(
                &mut out,
                LintLevel::Warning,
                format!("rule:{}", rule.name),
                "no conditions: the rule never matches".into(),
            );
        }
    }
    if let Target::Fence(id) = cfg.rules.default_target
        && !all_fences.iter().any(|(f, _)| f.id == id)
    {
        lint_at(
            &mut out,
            LintLevel::Warning,
            "rules",
            format!(
                "defaultTarget fence {id} exists in no layout; unmatched items go to the inbox"
            ),
        );
    }
    if let Some(text) = &cfg.settings.peek.custom_hotkey
        && !text.is_empty()
        && let Err(problem) = crate::hotkey::Hotkey::parse(text).and_then(|h| h.check())
    {
        lint_at(
            &mut out,
            LintLevel::Warning,
            "settings",
            format!("peek.customHotkey {text:?} is not used ({problem}); Peek uses peek.hotkey"),
        );
    }
    if cfg.snapshots.len() > crate::model::MAX_SNAPSHOTS {
        lint_at(
            &mut out,
            LintLevel::Warning,
            "snapshots",
            format!(
                "{} snapshots; the app keeps at most {}",
                cfg.snapshots.len(),
                crate::model::MAX_SNAPSHOTS
            ),
        );
    }
    out
}

/// UTC date string for backup file names.
pub fn today_yyyy_mm_dd() -> String {
    let d = crate::date_group::CivilDate::from_days(crate::now_unix().div_euclid(86_400));
    format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pecofence-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn sample() -> Config {
        let mut c = Config::default();
        c.layouts.push(Layout {
            shown: 0,
            fingerprint: vec![],
            fences: vec![Fence::new(
                "A",
                FenceKind::Inbox,
                NormGeometry {
                    monitor: "m".into(),
                    x: 1.0,
                    y: 2.0,
                    w: 300.0,
                    h: 200.0,
                    work_w: 1920.0,
                    work_h: 1000.0,
                    anchor: Anchor::LeftTop,
                },
            )],
        });
        c
    }

    #[test]
    fn recovery_contains_settings_and_survives_a_later_save() {
        let store = ConfigStore::new(tmpdir("recovery"));
        let mut cfg = Config::default();
        cfg.settings.clipboard.paused = true;
        let recovery = store.save_recovery(&cfg).unwrap();
        cfg.settings.clipboard.paused = false;
        for _ in 0..DAILY_BACKUPS_KEPT {
            store.save_recovery(&cfg).unwrap();
        }
        store.save(&cfg).unwrap();
        assert_eq!(store.list_backups().len(), DAILY_BACKUPS_KEPT + 2);
        assert!(store.list_backups().contains(&recovery));
        assert!(ConfigStore::parse_file(&recovery).unwrap().settings.clipboard.paused);
    }

    #[test]
    fn save_then_load_primary() {
        let store = ConfigStore::new(tmpdir("primary"));
        store.save(&sample()).unwrap();
        assert!(matches!(store.load_reporting().0, LoadOutcome::Primary(_)));
        assert!(store.primary_path().exists());
        assert!(!store.tmp_path().exists());
        assert_eq!(store.list_backups().len(), 1);
    }

    #[test]
    fn corrupt_primary_falls_back_to_bak() {
        let store = ConfigStore::new(tmpdir("bak"));
        store.save(&sample()).unwrap();
        store.save(&sample()).unwrap(); // creates .bak
        fs::write(store.primary_path(), "{ not json").unwrap();
        match store.load_reporting().0 {
            LoadOutcome::Recovered(c, from) => {
                assert_eq!(c.layouts[0].fences[0].title, "A");
                assert_eq!(from, store.bak_path());
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn unreadable_primary_survives_later_saves() {
        // A config written by a newer version: this build cannot read it, falls back to the
        // defaults and saves twice. The original text must still be on disk afterwards.
        let store = ConfigStore::new(tmpdir("unreadable"));
        fs::create_dir_all(store.dir()).unwrap();
        let text = r#"{ "schemaVersion": 99, "marker": "users-layout" }"#;
        fs::write(store.primary_path(), text).unwrap();
        let (outcome, moved) = store.load_reporting();
        assert!(matches!(outcome, LoadOutcome::Fresh(_)));
        let moved = moved.expect("unreadable primary moved aside");
        store.save(&sample()).unwrap();
        store.save(&sample()).unwrap();
        assert_eq!(fs::read_to_string(&moved).unwrap(), text);
        assert!(matches!(store.load_reporting().0, LoadOutcome::Primary(_)));
    }

    #[test]
    fn primary_with_a_utf8_bom_loads() {
        let store = ConfigStore::new(tmpdir("bom"));
        store.save(&sample()).unwrap();
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend(fs::read(store.primary_path()).unwrap());
        fs::write(store.primary_path(), bytes).unwrap();
        assert!(ConfigStore::parse_file(&store.primary_path()).is_ok());
        assert!(matches!(store.load_reporting().0, LoadOutcome::Primary(_)));
    }

    #[cfg(windows)]
    #[test]
    fn primary_still_locked_is_not_quarantined() {
        use std::os::windows::fs::OpenOptionsExt;
        let store = ConfigStore::new(tmpdir("locked-stay"));
        store.save(&sample()).unwrap();
        let original = fs::read(store.primary_path()).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(store.primary_path())
            .unwrap();
        let (outcome, moved) = store.load_reporting();
        assert_eq!(moved, None, "a locked primary must not be renamed");
        drop(lock);
        assert_eq!(fs::read(store.primary_path()).unwrap(), original);
        assert!(!matches!(outcome, LoadOutcome::Primary(_)));
    }

    #[cfg(windows)]
    #[test]
    fn primary_locked_for_a_moment_still_loads() {
        use std::os::windows::fs::OpenOptionsExt;
        let store = ConfigStore::new(tmpdir("locked"));
        store.save(&sample()).unwrap();
        // Held without sharing, as a scanner does: opens fail with ERROR_SHARING_VIOLATION.
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(store.primary_path())
            .unwrap();
        let unlock = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            drop(lock);
        });
        let (outcome, moved) = store.load_reporting();
        unlock.join().unwrap();
        assert!(matches!(outcome, LoadOutcome::Primary(_)), "{outcome:?}");
        assert_eq!(moved, None);
    }

    #[test]
    fn primary_io_failure_is_not_quarantined() {
        let store = ConfigStore::new(tmpdir("primary-io-error"));
        fs::create_dir_all(store.primary_path()).unwrap();
        let (outcome, moved) = store.load_reporting();
        assert!(matches!(outcome, LoadOutcome::Fresh(_)));
        assert_eq!(moved, None);
        assert!(store.primary_path().is_dir());
    }

    #[test]
    fn invalid_utf8_is_quarantined_instead_of_replacing_characters() {
        let store = ConfigStore::new(tmpdir("invalid-utf8"));
        store.save(&sample()).unwrap();
        let bytes = fs::read(store.primary_path()).unwrap();
        let mut text = String::from_utf8(bytes).unwrap();
        text = text.replace("\"A\"", "\"INVALID_BYTE\"");
        let mut bytes = text.into_bytes();
        let at = bytes
            .windows(12)
            .position(|s| s == b"INVALID_BYTE")
            .unwrap();
        bytes[at] = 0xff;
        fs::write(store.primary_path(), &bytes).unwrap();
        let (_, moved) = store.load_reporting();
        assert_eq!(fs::read(moved.unwrap()).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn primary_without_read_access_is_not_waited_for() {
        use std::os::unix::fs::PermissionsExt;
        let store = ConfigStore::new(tmpdir("denied"));
        store.save(&sample()).unwrap();
        fs::set_permissions(store.primary_path(), fs::Permissions::from_mode(0o000)).unwrap();
        let started = std::time::Instant::now();
        let _ = store.load_reporting();
        assert!(started.elapsed() < std::time::Duration::from_millis(1000));
    }

    #[test]
    fn nothing_usable_gives_fresh() {
        let store = ConfigStore::new(tmpdir("fresh"));
        assert!(matches!(store.load_reporting().0, LoadOutcome::Fresh(_)));
    }

    #[test]
    fn oversized_legacy_merge_preserves_both_valid_layouts() {
        let mut cfg = sample();
        let template = cfg.layouts[0].fences[0].clone();
        for _ in 0..32 {
            cfg.layouts[0].fences.push(Fence {
                id: uuid::Uuid::new_v4(), kind: FenceKind::Virtual, ..template.clone()
            });
        }
        let mut second = cfg.layouts[0].clone();
        for fence in &mut second.fences {
            fence.id = uuid::Uuid::new_v4();
        }
        cfg.layouts.push(second);
        let before = serde_json::to_value(&cfg).unwrap();
        assert!(!cfg.merge_layout_fences(0));
        assert_eq!(serde_json::to_value(&cfg).unwrap(), before);
        assert!(validate(&cfg).is_ok());
        cfg.layouts[1].fences.pop();
        assert!(cfg.merge_layout_fences(0));
        assert_eq!(cfg.layouts[0].fences.len(), MAX_FENCES);
        assert!(validate(&cfg).is_ok());
    }

    #[test]
    fn invalid_save_preserves_primary_and_backup() {
        let store = ConfigStore::new(tmpdir("invalid-save"));
        let mut cfg = sample();
        store.save(&cfg).unwrap();
        cfg.layouts[0].fences[0].title = "Latest".into();
        store.save(&cfg).unwrap();
        let primary = fs::read(store.primary_path()).unwrap();
        let backup = fs::read(store.bak_path()).unwrap();
        let duplicate = Fence {
            id: uuid::Uuid::new_v4(),
            ..cfg.layouts[0].fences[0].clone()
        };
        cfg.layouts[0].fences.push(duplicate);

        let error = store.save(&cfg).unwrap_err();
        assert_eq!(error.step, "validate");
        assert_eq!(error.error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(store.primary_path()).unwrap(), primary);
        assert_eq!(fs::read(store.bak_path()).unwrap(), backup);
        assert!(!store.tmp_path().exists());
    }

    #[test]
    fn legacy_unc_portals_are_repaired_in_layouts_and_snapshots() {
        let mut cfg = sample();
        let mut portal = cfg.layouts[0].fences[0].clone();
        portal.id = uuid::Uuid::new_v4();
        portal.kind = FenceKind::FolderPortal;
        portal.source = ItemSourceSpec::Folder {
            path: r"UNC\nas\share\docs".into(),
            recursive: false,
            filter: None,
        };
        cfg.layouts[0].fences.push(portal.clone());
        let mut local = portal.clone();
        local.id = uuid::Uuid::new_v4();
        local.source = ItemSourceSpec::Folder {
            path: r"C:\Users\Me\Documents".into(),
            recursive: false,
            filter: None,
        };
        cfg.layouts[0].fences.push(local);
        cfg.snapshots.push(Snapshot {
            automatic: false,
            id: uuid::Uuid::new_v4(),
            name: "Before".into(),
            ts: 1,
            layouts: vec![Layout {
                shown: 0,
                fingerprint: vec![],
                fences: vec![portal],
            }],
        });

        let parsed = ConfigStore::parse_text(&serde_json::to_string(&cfg).unwrap()).unwrap();
        let path_of = |f: &Fence| match &f.source {
            ItemSourceSpec::Folder { path, .. } => path.clone(),
            ItemSourceSpec::Desktop => panic!("expected a folder portal"),
        };
        assert_eq!(path_of(&parsed.layouts[0].fences[1]), r"\\nas\share\docs");
        assert_eq!(
            path_of(&parsed.layouts[0].fences[2]),
            r"C:\Users\Me\Documents"
        );
        assert_eq!(
            path_of(&parsed.snapshots[0].layouts[0].fences[0]),
            r"\\nas\share\docs"
        );
        let reloaded = ConfigStore::parse_text(&serde_json::to_string(&parsed).unwrap()).unwrap();
        assert_eq!(path_of(&reloaded.layouts[0].fences[1]), r"\\nas\share\docs");
    }

    #[test]
    fn validation_rejects_two_inboxes() {
        let mut c = sample();
        let f = c.layouts[0].fences[0].clone();
        c.layouts[0].fences.push(Fence {
            id: uuid::Uuid::new_v4(),
            ..f
        });
        assert!(validate(&c).is_err());
    }

    #[test]
    fn an_out_of_range_size_costs_only_that_size() {
        // A hand edit: one fence 1e9 wide and -500 tall, another 0 tall. The file still loads
        // as it is, `config check` warns, and the sizes come into range.
        let store = ConfigStore::new(tmpdir("sizes"));
        let mut c = sample();
        let mut b = Fence::new(
            "B",
            FenceKind::Virtual,
            c.layouts[0].fences[0].geometry.clone(),
        );
        b.geometry.h = 0.0;
        c.layouts[0].fences[0].geometry.w = 1e9;
        c.layouts[0].fences[0].geometry.h = -500.0;
        c.layouts[0].fences.push(b);
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(store.primary_path(), serde_json::to_string(&c).unwrap()).unwrap();
        let (outcome, moved) = store.load_reporting();
        let LoadOutcome::Primary(mut loaded) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(moved, None);
        let lints = lint(&loaded);
        let sizes: Vec<&Lint> = lints
            .iter()
            .filter(|l| l.message.starts_with("size "))
            .collect();
        assert_eq!(sizes.len(), 2, "{lints:?}");
        assert_eq!(sizes[0].subject, "fence:A");
        assert_eq!(sizes[1].subject, "fence:B");
        assert!(sizes.iter().all(|l| l.level == LintLevel::Warning));
        assert!(clamp_sizes(&mut loaded));
        let g = &loaded.layouts[0].fences[0].geometry;
        assert_eq!((g.w, g.h), (8192.0, 1.0));
        assert_eq!(loaded.layouts[0].fences[1].geometry.h, 1.0);
        assert!(!clamp_sizes(&mut loaded));
        assert!(
            lint(&loaded)
                .iter()
                .all(|l| !l.message.starts_with("size "))
        );
    }

    #[test]
    fn saved_file_starts_with_the_schema_field_and_loads_back() {
        let store = ConfigStore::new(tmpdir("schema"));
        store.save(&sample()).unwrap();
        let text = fs::read_to_string(store.primary_path()).unwrap();
        let second_line = text.lines().nth(1).unwrap_or_default();
        assert!(second_line.contains("\"$schema\""), "{second_line}");
        assert!(text.contains(crate::model::CONFIG_SCHEMA_URL));
        let cfg = ConfigStore::parse_file(&store.primary_path()).unwrap();
        assert_eq!(cfg.schema.as_deref(), Some(crate::model::CONFIG_SCHEMA_URL));
        // A file without the field (older versions) still loads.
        let stripped = text.replacen(
            &format!("\"$schema\": \"{}\",", crate::model::CONFIG_SCHEMA_URL),
            "",
            1,
        );
        assert!(!stripped.contains("$schema"));
        let cfg: Config = serde_json::from_str(&stripped).unwrap();
        assert_eq!(cfg.schema, None);
    }

    #[test]
    fn migrates_legacy_tools_take_win_v_to_clipboard() {
        let cfg = sample();
        let mut val = serde_json::to_value(&cfg).unwrap();
        val["settings"]["tools"]["takeWinV"] = serde_json::json!(true);
        val["settings"]["clipboard"]
            .as_object_mut()
            .unwrap()
            .remove("takeWinV");
        let parsed = ConfigStore::parse_text(&val.to_string()).unwrap();
        assert!(parsed.settings.clipboard.take_win_v);

        // Explicit clipboard.takeWinV=false is never overridden by legacy tools.takeWinV=true.
        val["settings"]["clipboard"]["takeWinV"] = serde_json::json!(false);
        let parsed = ConfigStore::parse_text(&val.to_string()).unwrap();
        assert!(!parsed.settings.clipboard.take_win_v);
    }

    #[test]
    fn legacy_peek_hotkeys_load_without_quarantine_and_keep_custom_hotkey() {
        for legacy in ["winSpace", "winShiftSpace"] {
            let mut val = serde_json::to_value(sample()).unwrap();
            val["settings"]["peek"]["hotkey"] = serde_json::json!(legacy);
            val["settings"]["peek"]["customHotkey"] = serde_json::Value::Null;
            let parsed = ConfigStore::parse_text(&val.to_string()).unwrap();
            assert_eq!(parsed.layouts[0].fences[0].title, "A");
            assert_eq!(parsed.settings.peek.hotkey, PeekHotkey::CtrlAltSpace);
            assert_eq!(
                parsed.settings.peek.chosen_hotkey(),
                crate::hotkey::CTRL_ALT_SPACE
            );
            let resaved = serde_json::to_value(&parsed).unwrap();
            assert_eq!(resaved["settings"]["peek"]["hotkey"], "ctrlAltSpace");

            // A usable customHotkey stays in effect.
            val["settings"]["peek"]["customHotkey"] = serde_json::json!("Ctrl+Shift+F");
            let parsed = ConfigStore::parse_text(&val.to_string()).unwrap();
            assert_eq!(parsed.settings.peek.hotkey, PeekHotkey::CtrlAltSpace);
            assert_eq!(
                parsed.settings.peek.chosen_hotkey().to_string(),
                "Ctrl+Shift+F"
            );

            // An explicit empty customHotkey remains disabled.
            val["settings"]["peek"]["customHotkey"] = serde_json::json!("");
            let parsed = ConfigStore::parse_text(&val.to_string()).unwrap();
            assert_eq!(parsed.settings.peek.configured_hotkey(), None);
        }
    }

    #[test]
    fn legacy_plain_files_rule_in_config_does_not_match_programs() {
        use crate::rules::{Cond, Decision, ItemFacts, Rule, Target};
        let target = uuid::Uuid::new_v4();
        let mut cfg = sample();
        cfg.rules.list.push(Rule::new(
            "Files",
            Target::Fence(target),
            vec![Cond::PlainFiles],
        ));
        let mut val = serde_json::to_value(&cfg).unwrap();
        val["rules"]["list"][0]["allOf"][0] =
            serde_json::json!({ "cond": "filesOnly", "plain": true });
        let parsed = ConfigStore::parse_text(&val.to_string()).unwrap();
        assert_eq!(parsed.rules.list[0].all_of, vec![Cond::PlainFiles]);
        let exe = ItemFacts {
            file_name: "program.exe".into(),
            origin: Origin::UserDesktop,
            ..Default::default()
        };
        assert_eq!(
            parsed.rules.evaluate(&exe),
            Decision::Default(Target::Inbox)
        );
        let doc = ItemFacts {
            file_name: "notes.txt".into(),
            origin: Origin::UserDesktop,
            ..Default::default()
        };
        assert!(matches!(
            parsed.rules.evaluate(&doc),
            Decision::Route {
                target: Target::Fence(id),
                ..
            } if id == target
        ));
    }

    #[test]
    fn lint_finds_dangling_targets_and_folders() {
        use crate::rules::{Cond, Rule, Target, TypeCategory};
        let mut c = sample();
        let inbox = c.layouts[0].fences[0].id;
        // Valid rule to the inbox, a rule to a fence that exists nowhere, a rule without
        // conditions, a portal whose folder is gone, a tab hosted by a missing fence.
        c.rules.list.push(Rule::new(
            "ok",
            Target::Fence(inbox),
            vec![Cond::Type(vec![TypeCategory::Images])],
        ));
        let ghost = uuid::Uuid::new_v4();
        c.rules.list.push(Rule::new(
            "ghost",
            Target::Fence(ghost),
            vec![Cond::Type(vec![TypeCategory::Video])],
        ));
        c.rules.list.push(Rule::new("empty", Target::Inbox, vec![]));
        let geometry = c.layouts[0].fences[0].geometry.clone();
        let mut portal = Fence::new("Gone", FenceKind::FolderPortal, geometry.clone());
        portal.source = ItemSourceSpec::Folder {
            path: "Z:\\definitely\\missing\\folder".into(),
            recursive: false,
            filter: None,
        };
        let portal_id = portal.id;
        c.layouts[0].fences.push(portal);
        let mut tab = Fence::new("Tab", FenceKind::Virtual, geometry);
        tab.tab_host = Some(ghost);
        c.layouts[0].fences.push(tab);
        c.rules.list.push(Rule::new(
            "to-portal",
            Target::Fence(portal_id),
            vec![Cond::FoldersOnly],
        ));
        assert!(validate(&c).is_ok(), "lint covers what validate does not");

        let lints = lint(&c);
        let subjects: Vec<&str> = lints.iter().map(|l| l.subject.as_str()).collect();
        assert!(subjects.contains(&"file"), "$schema missing: {lints:?}");
        assert!(subjects.contains(&"rule:ghost"), "{lints:?}");
        assert!(subjects.contains(&"rule:empty"), "{lints:?}");
        assert!(subjects.contains(&"fence:Gone"), "{lints:?}");
        assert!(subjects.contains(&"fence:Tab"), "{lints:?}");
        assert!(!subjects.contains(&"rule:ok"), "{lints:?}");
        let errors: Vec<&Lint> = lints
            .iter()
            .filter(|l| l.level == LintLevel::Error)
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].subject, "rule:to-portal");

        // A clean, saved-and-reloaded config lints without findings.
        let store = ConfigStore::new(tmpdir("lint-clean"));
        let mut clean = sample();
        let clean_inbox = clean.layouts[0].fences[0].id;
        clean.rules.list.push(Rule::new(
            "ok",
            Target::Fence(clean_inbox),
            vec![Cond::Type(vec![TypeCategory::Images])],
        ));
        store.save(&clean).unwrap();
        let reloaded = ConfigStore::parse_file(&store.primary_path()).unwrap();
        assert_eq!(lint(&reloaded), Vec::<Lint>::new());
    }
}
