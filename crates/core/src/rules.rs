//! Auto-sorting rule engine (plan §8). Pure functions over `ItemFacts`.

use crate::model::{FenceId, Origin, RuleId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Target {
    Inbox,
    Fence(FenceId),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RuleSet {
    pub default_target: Target,
    pub keep_updated: bool,
    /// Where applying the rules puts an item already in a fence that no rule matches.
    #[serde(default)]
    pub unmatched: Unmatched,
    /// Ordered; the first matching rule wins (after class ordering).
    pub list: Vec<Rule>,
}

impl Default for RuleSet {
    fn default() -> Self {
        Self {
            default_target: Target::Inbox,
            keep_updated: true,
            unmatched: Unmatched::DefaultTarget,
            list: Vec::new(),
        }
    }
}

/// What applying the rules does with an item no rule matches. A new item, in no fence yet,
/// always goes to the default target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Unmatched {
    /// Back to the default target (the 「桌面」 fence).
    #[default]
    DefaultTarget,
    /// It stays in the fence it is in.
    Stay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Class {
    /// Shortcut-target rules always evaluate first (Stardock 4.07 behaviour).
    Target,
    Type,
    Name,
    Time,
    Custom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: RuleId,
    pub name: String,
    pub enabled: bool,
    pub target: Target,
    /// All conditions must hold (AND).
    pub all_of: Vec<Cond>,
    pub priority_class: Class,
    /// The "快速添加" template this rule came from (see [`Template::key`]), so the template
    /// is offered once even after the user renames the rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

impl Rule {
    pub fn new(name: &str, target: Target, all_of: Vec<Cond>) -> Self {
        let priority_class = if all_of
            .iter()
            .any(|c| matches!(c, Cond::ShortcutTarget { .. }))
        {
            Class::Target
        } else if all_of
            .iter()
            .any(|c| matches!(c, Cond::Type(_) | Cond::Ext(_)))
        {
            Class::Type
        } else if all_of
            .iter()
            .any(|c| matches!(c, Cond::Name { .. } | Cond::Glob(_) | Cond::ExactName(_)))
        {
            Class::Name
        } else if all_of.iter().any(|c| {
            matches!(
                c,
                Cond::CreatedTime { .. } | Cond::CreatedWeekday(_) | Cond::IdleDays { .. }
            )
        }) {
            Class::Time
        } else {
            Class::Custom
        };
        Self {
            id: Uuid::new_v4(),
            name: name.to_string(),
            enabled: true,
            target,
            all_of,
            priority_class,
            template: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum TypeCategory {
    Programs,
    Folders,
    Documents,
    Images,
    Music,
    Video,
    Archives,
    Shortcuts,
    /// Setup packages: `.msi`/`.msix`/`.appx` families and `.exe` files whose name says
    /// setup/install. Listed after `Programs` in the enum but matched first when a rule using
    /// it precedes the Programs rule (first match wins).
    Installers,
}

impl TypeCategory {
    pub const ALL: &'static [(&'static str, Self)] = &[
        ("programs", Self::Programs),
        ("folders", Self::Folders),
        ("documents", Self::Documents),
        ("images", Self::Images),
        ("music", Self::Music),
        ("video", Self::Video),
        ("archives", Self::Archives),
        ("shortcuts", Self::Shortcuts),
        ("installers", Self::Installers),
    ];

    /// The camelCase wire name of a category (`programs`, `folders`, ...).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Programs => "programs",
            Self::Folders => "folders",
            Self::Documents => "documents",
            Self::Images => "images",
            Self::Music => "music",
            Self::Video => "video",
            Self::Archives => "archives",
            Self::Shortcuts => "shortcuts",
            Self::Installers => "installers",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(s, _)| s.eq_ignore_ascii_case(name))
            .map(|(_, c)| *c)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum StrOp {
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
    Is,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", tag = "cond", content = "value")]
pub enum Cond {
    Type(Vec<TypeCategory>),
    Ext(Vec<String>),
    ExactName(Vec<String>),
    Name {
        op: StrOp,
        value: String,
    },
    Glob(#[serde(deserialize_with = "deserialize_glob")] String),
    ShortcutTarget {
        op: StrOp,
        value: String,
    },
    FoldersOnly,
    FilesOnly,
    /// A file that is not a program, a shortcut or a shell namespace item (This PC, Recycle
    /// Bin): last in the list, it takes every file the earlier rules left. `config.json` saves
    /// it as `{"cond":"filesOnly","plain":true}`, which versions without it read as `filesOnly`.
    PlainFiles,
    SizeMb {
        min: Option<f64>,
        max: Option<f64>,
    },
    /// Minutes since midnight, local time; wraps past midnight when `from > to`.
    CreatedTime {
        from_min: u16,
        to_min: u16,
    },
    /// 0 = Monday … 6 = Sunday.
    CreatedWeekday(Vec<u8>),
    Origin(Origin),
    /// Days since the item was last written or last opened from a fence, whichever is later,
    /// is at least `min`. Never matches when the age is unknown.
    IdleDays {
        min: u32,
    },
}

/// Everything the engine may look at for one item.
#[derive(Clone, Debug, Default)]
pub struct ItemFacts {
    /// File name including extension (`Report.docx`, `Steam.lnk`).
    pub file_name: String,
    pub is_folder: bool,
    pub size_bytes: u64,
    /// Resolved shortcut target path / URL, if the item is a shortcut.
    pub shortcut_target: Option<String>,
    /// Extension of the shortcut target (e.g. `.exe`), lower-case with dot.
    pub shortcut_target_ext: Option<String>,
    pub created_minutes_local: Option<u16>,
    pub created_weekday: Option<u8>,
    pub origin: Origin,
    pub is_hidden: bool,
    pub is_system: bool,
    /// Whole days since the later of last write and last open; `None` when unknown.
    pub idle_days: Option<u32>,
    /// Seconds since the later of creation and last write; `None` when unknown.
    pub age_secs: Option<u64>,
}

/// Extensions that are never routed (downloads in flight).
const TEMPORARY_EXTS: &[&str] = &[
    ".crdownload",
    ".part",
    ".partial",
    ".download",
    ".!ut",
    ".opdownload",
];

pub fn ext_of(file_name: &str) -> String {
    let base = file_name.rsplit(['\\', '/']).next().unwrap_or(file_name);
    match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_lowercase(),
        _ => String::new(),
    }
}

/// How long a `.tmp` file must have lasted before the rules route it: an Office "safe save"
/// writes one and renames it over the document in the same moment.
pub const TMP_SETTLE_SECS: u64 = 60;

/// Is this a temporary/in-flight file that rules must skip? Office lock files and downloads in
/// flight always; a `.tmp` until it has lasted [`TMP_SETTLE_SECS`] (`age_secs` unknown: not yet).
pub fn is_temporary(file_name: &str, age_secs: Option<u64>) -> bool {
    let lower = file_name.to_lowercase();
    lower.starts_with("~$")
        || TEMPORARY_EXTS.iter().any(|e| lower.ends_with(e))
        || (lower.ends_with(".tmp") && !age_secs.is_some_and(|s| s >= TMP_SETTLE_SECS))
}

/// The categories in the order [`classify`] reports them. A `.lnk` to a program counts as a
/// program (as the rules do); a plain `setup.exe` is a program before it is an installer.
pub const CLASSIFY_ORDER: &[TypeCategory] = &[
    TypeCategory::Folders,
    TypeCategory::Programs,
    TypeCategory::Installers,
    TypeCategory::Shortcuts,
    TypeCategory::Documents,
    TypeCategory::Images,
    TypeCategory::Music,
    TypeCategory::Video,
    TypeCategory::Archives,
];

/// The first category of [`CLASSIFY_ORDER`] the item falls in, using exactly the tests the
/// `type` rule condition uses; `None` for anything the rules have no name for.
pub fn classify(facts: &ItemFacts) -> Option<TypeCategory> {
    CLASSIFY_ORDER
        .iter()
        .copied()
        .find(|cat| category_matches(*cat, facts))
}

fn category_matches(cat: TypeCategory, facts: &ItemFacts) -> bool {
    let ext = ext_of(&facts.file_name);
    let target_ext = facts.shortcut_target_ext.as_deref().unwrap_or("");
    match cat {
        TypeCategory::Folders => facts.is_folder,
        TypeCategory::Programs => {
            !facts.is_folder
                && (matches!(
                    ext.as_str(),
                    ".exe" | ".msi" | ".bat" | ".cmd" | ".appref-ms"
                ) || (ext == ".lnk"
                    && matches!(target_ext, ".exe" | ".msi" | ".bat" | ".cmd" | "")))
        }
        TypeCategory::Shortcuts => {
            !facts.is_folder && matches!(ext.as_str(), ".lnk" | ".url" | ".website")
        }
        TypeCategory::Documents => {
            !facts.is_folder
                && matches!(
                    ext.as_str(),
                    ".doc"
                        | ".docx"
                        | ".xls"
                        | ".xlsx"
                        | ".ppt"
                        | ".pptx"
                        | ".pdf"
                        | ".txt"
                        | ".md"
                        | ".rtf"
                        | ".odt"
                        | ".ods"
                        | ".odp"
                        | ".csv"
                        | ".tsv"
                        | ".one"
                        | ".epub"
                        | ".json"
                        | ".xml"
                )
        }
        TypeCategory::Images => {
            !facts.is_folder
                && matches!(
                    ext.as_str(),
                    ".png"
                        | ".jpg"
                        | ".jpeg"
                        | ".gif"
                        | ".bmp"
                        | ".webp"
                        | ".heic"
                        | ".svg"
                        | ".tif"
                        | ".tiff"
                        | ".ico"
                        | ".psd"
                        | ".raw"
                        | ".avif"
                )
        }
        TypeCategory::Music => {
            !facts.is_folder
                && matches!(
                    ext.as_str(),
                    ".mp3" | ".flac" | ".wav" | ".m4a" | ".aac" | ".ogg" | ".wma" | ".opus"
                )
        }
        TypeCategory::Video => {
            !facts.is_folder
                && matches!(
                    ext.as_str(),
                    ".mp4" | ".mkv" | ".avi" | ".mov" | ".wmv" | ".webm" | ".m4v" | ".ts"
                )
        }
        TypeCategory::Archives => {
            !facts.is_folder
                && matches!(
                    ext.as_str(),
                    ".zip" | ".7z" | ".rar" | ".tar" | ".gz" | ".bz2" | ".xz" | ".iso" | ".cab"
                )
        }
        TypeCategory::Installers => {
            if facts.is_folder {
                return false;
            }
            match ext.as_str() {
                ".msi" | ".msix" | ".msixbundle" | ".appx" | ".appxbundle" | ".appinstaller" => {
                    true
                }
                ".exe" => {
                    let name = facts.file_name.to_lowercase();
                    name.contains("setup") || name.contains("install")
                }
                _ => false,
            }
        }
    }
}

fn str_op(op: StrOp, haystack: &str, needle: &str) -> bool {
    let h = haystack.to_lowercase();
    let n = needle.to_lowercase();
    match op {
        StrOp::Contains => h.contains(&n),
        StrOp::NotContains => !h.contains(&n),
        StrOp::StartsWith => h.starts_with(&n),
        StrOp::EndsWith => h.ends_with(&n),
        StrOp::Is => h == n,
    }
}

fn deserialize_glob<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let pattern = String::deserialize(d)?;
    if pattern.chars().count() > 256 || pattern.matches('*').count() > 32 {
        return Err(serde::de::Error::custom("glob permits at most 256 characters and 32 asterisks"));
    }
    Ok(pattern)
}

/// Minimal glob: `*` and `?`, case-insensitive.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pattern_index, mut text_index) = (0, 0);
    let mut last_star = None;
    let mut star_end = 0;

    while text_index < text.len() {
        match pattern.get(pattern_index) {
            Some('*') => {
                last_star = Some(pattern_index);
                star_end = text_index;
                pattern_index += 1;
            }
            Some(ch) if *ch == '?' || ch.to_lowercase().eq(text[text_index].to_lowercase()) => {
                pattern_index += 1;
                text_index += 1;
            }
            _ => {
                let Some(star) = last_star else { return false };
                star_end += 1;
                text_index = star_end;
                pattern_index = star + 1;
            }
        }
    }
    pattern[pattern_index..].iter().all(|&ch| ch == '*')
}

fn cond_matches(cond: &Cond, facts: &ItemFacts) -> bool {
    match cond {
        Cond::Type(cats) => cats.iter().any(|c| category_matches(*c, facts)),
        Cond::Ext(exts) => {
            // A suffix match, so `tar.gz` and dot files such as `.gitignore` match too.
            let name = facts.file_name.to_lowercase();
            exts.iter().any(|e| {
                let e = e.to_lowercase();
                let e = if e.starts_with('.') {
                    e
                } else {
                    format!(".{e}")
                };
                name.ends_with(&e)
            })
        }
        Cond::ExactName(names) => names
            .iter()
            .any(|n| n.eq_ignore_ascii_case(&facts.file_name)),
        Cond::Name { op, value } => str_op(*op, &facts.file_name, value),
        Cond::Glob(g) => glob_match(g, &facts.file_name),
        Cond::ShortcutTarget { op, value } => facts
            .shortcut_target
            .as_deref()
            .map(|t| str_op(*op, t, value))
            .unwrap_or(false),
        Cond::FoldersOnly => facts.is_folder,
        Cond::FilesOnly => !facts.is_folder,
        Cond::PlainFiles => {
            !facts.is_folder
                && facts.origin != Origin::Namespace
                && !category_matches(TypeCategory::Programs, facts)
                && !category_matches(TypeCategory::Shortcuts, facts)
        }
        Cond::SizeMb { min, max } => {
            let mb = facts.size_bytes as f64 / (1024.0 * 1024.0);
            min.is_none_or(|m| mb >= m) && max.is_none_or(|m| mb <= m)
        }
        Cond::CreatedTime { from_min, to_min } => match facts.created_minutes_local {
            Some(m) => {
                if from_min <= to_min {
                    m >= *from_min && m <= *to_min
                } else {
                    m >= *from_min || m <= *to_min
                }
            }
            None => false,
        },
        Cond::CreatedWeekday(days) => facts
            .created_weekday
            .map(|d| days.contains(&d))
            .unwrap_or(false),
        Cond::Origin(o) => facts.origin == *o,
        Cond::IdleDays { min } => facts.idle_days.is_some_and(|d| d >= *min),
    }
}

/// Outcome of evaluating the rule set for one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Temporary/system item: leave it alone for now.
    Skip,
    /// Matched `rule`, go to its target.
    Route { target: Target, rule: RuleId },
    /// No rule matched: default target.
    Default(Target),
}

impl RuleSet {
    pub fn evaluate(&self, facts: &ItemFacts) -> Decision {
        if is_temporary(&facts.file_name, facts.age_secs)
            || facts.is_system
            || facts.file_name.eq_ignore_ascii_case("desktop.ini")
        {
            return Decision::Skip;
        }
        let mut ordered: Vec<&Rule> = self.list.iter().filter(|r| r.enabled).collect();
        // Stable sort: Target-class first, everything else keeps user order.
        ordered.sort_by_key(|r| {
            if r.priority_class == Class::Target {
                0
            } else {
                1
            }
        });
        for rule in ordered {
            if !rule.all_of.is_empty() && rule.all_of.iter().all(|c| cond_matches(c, facts)) {
                return Decision::Route {
                    target: rule.target,
                    rule: rule.id,
                };
            }
        }
        Decision::Default(self.default_target)
    }

    /// Whether any enabled rule depends on the clock (idle days), so it must be re-run
    /// periodically rather than only when the desktop changes.
    pub fn has_idle_rules(&self) -> bool {
        self.list
            .iter()
            .any(|r| r.enabled && r.all_of.iter().any(|c| matches!(c, Cond::IdleDays { .. })))
    }
}

/// Serde adapter for `Config.rules` on disk. The `PlainFiles` condition is stored as
/// `{"cond":"filesOnly","plain":true}` so older versions (0.2.1 and earlier) still load the file
/// as 「仅文件」, while current versions read both that form and `{"cond":"plainFiles"}` as
/// [`Cond::PlainFiles`].
pub mod saved {
    use super::RuleSet;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_json::{Value, json};

    fn conds(rules: &mut Value) -> impl Iterator<Item = &mut Value> {
        rules
            .get_mut("list")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(|rule| rule.get_mut("allOf").and_then(Value::as_array_mut))
            .flatten()
    }

    pub fn serialize<S: Serializer>(rules: &RuleSet, s: S) -> Result<S::Ok, S::Error> {
        let mut v = serde_json::to_value(rules).map_err(serde::ser::Error::custom)?;
        for c in conds(&mut v).filter(|c| c["cond"] == "plainFiles") {
            *c = json!({ "cond": "filesOnly", "plain": true });
        }
        v.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<RuleSet, D::Error> {
        let mut v = Value::deserialize(d)?;
        for c in conds(&mut v).filter(|c| c["cond"] == "filesOnly" && c["plain"] == true) {
            *c = json!({ "cond": "plainFiles" });
        }
        RuleSet::deserialize(v).map_err(serde::de::Error::custom)
    }
}

/// Idle threshold of the "待清理" template: installers and archives untouched this long are
/// gathered (never deleted) so the user can decide about them.
pub const CLEANUP_IDLE_DAYS: u32 = 30;

/// "快速添加" presets: one click creates a fence and the rule that fills it. Titles are
/// localized when the template is applied and stored as plain data, like the first-run fences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    Images,
    Music,
    Video,
    Archives,
    Installers,
    /// Installers and archives idle for [`CLEANUP_IDLE_DAYS`]: gathered, not deleted.
    Cleanup,
}

impl Template {
    pub const ALL: [Template; 6] = [
        Template::Images,
        Template::Music,
        Template::Video,
        Template::Archives,
        Template::Installers,
        Template::Cleanup,
    ];

    /// Stable identifier used by the settings page and stored in [`Rule::template`].
    pub fn key(self) -> &'static str {
        match self {
            Template::Images => "images",
            Template::Music => "music",
            Template::Video => "video",
            Template::Archives => "archives",
            Template::Installers => "installers",
            Template::Cleanup => "cleanup",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.key() == key)
    }

    /// Fence title and rule name in the current UI language.
    pub fn title(self) -> String {
        crate::i18n::text(match self {
            Template::Images => "图片",
            Template::Music => "音乐",
            Template::Video => "视频",
            Template::Archives => "压缩包",
            Template::Installers => "安装包",
            Template::Cleanup => "待清理",
        })
        .to_string()
    }

    /// The rule that fills `fence`, tagged with this template's key.
    pub fn rule(self, fence: FenceId) -> Rule {
        let conds = match self {
            Template::Images => vec![Cond::Type(vec![TypeCategory::Images])],
            Template::Music => vec![Cond::Type(vec![TypeCategory::Music])],
            Template::Video => vec![Cond::Type(vec![TypeCategory::Video])],
            Template::Archives => vec![Cond::Type(vec![TypeCategory::Archives])],
            Template::Installers => vec![Cond::Type(vec![TypeCategory::Installers])],
            Template::Cleanup => vec![
                Cond::Type(vec![TypeCategory::Installers, TypeCategory::Archives]),
                Cond::IdleDays {
                    min: CLEANUP_IDLE_DAYS,
                },
            ],
        };
        let mut rule = Rule::new(&self.title(), Target::Fence(fence), conds);
        rule.template = Some(self.key().to_string());
        rule
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(name: &str) -> ItemFacts {
        ItemFacts {
            file_name: name.into(),
            origin: Origin::UserDesktop,
            ..Default::default()
        }
    }

    #[test]
    fn classify_names_the_first_matching_category() {
        let kind = |name: &str| classify(&facts(name)).map(TypeCategory::as_str);
        assert_eq!(kind("report.PDF"), Some("documents"));
        assert_eq!(kind("table.tsv"), Some("documents"));
        assert_eq!(kind("photo.jpeg"), Some("images"));
        assert_eq!(kind("song.mp3"), Some("music"));
        assert_eq!(kind("clip.mkv"), Some("video"));
        assert_eq!(kind("bundle.7z"), Some("archives"));
        assert_eq!(kind("tool.exe"), Some("programs"));
        // setup.exe is a program first, an installer second; .msi is a program too.
        assert_eq!(kind("setup.exe"), Some("programs"));
        assert_eq!(kind("thing.msix"), Some("installers"));
        assert_eq!(kind("page.url"), Some("shortcuts"));
        assert_eq!(kind("readme"), None);
        assert_eq!(kind("data.xyz"), None);
        assert_eq!(ext_of(r"C:\v1.0\README"), "");
        assert_eq!(ext_of(r"C:\v1.0\Note.TXT"), ".txt");
        let mut folder = facts("Projects");
        folder.is_folder = true;
        assert_eq!(classify(&folder).map(TypeCategory::as_str), Some("folders"));
        // A .lnk to a program is a program; to a document, a shortcut.
        let mut lnk = facts("Steam.lnk");
        lnk.shortcut_target_ext = Some(".exe".into());
        assert_eq!(classify(&lnk).map(TypeCategory::as_str), Some("programs"));
        lnk.shortcut_target_ext = Some(".docx".into());
        assert_eq!(classify(&lnk).map(TypeCategory::as_str), Some("shortcuts"));
        // Every category has a name and the names are the serde spellings.
        for cat in CLASSIFY_ORDER {
            let json = serde_json::to_value(cat).unwrap();
            assert_eq!(json.as_str().unwrap(), cat.as_str());
            assert_eq!(TypeCategory::parse(cat.as_str()), Some(*cat));
        }
        assert_eq!(CLASSIFY_ORDER.len(), 9);
    }

    #[test]
    fn temp_files_are_skipped() {
        let rs = RuleSet::default();
        assert_eq!(rs.evaluate(&facts("setup.exe.crdownload")), Decision::Skip);
        assert_eq!(rs.evaluate(&facts("~$report.docx")), Decision::Skip);
        assert_eq!(rs.evaluate(&facts("desktop.ini")), Decision::Skip);
    }

    /// A `.bak` is a file like any other; a `.tmp` too once it has lasted a while (Word's
    /// `~WRD0000.tmp` is renamed over the document in the same moment).
    #[test]
    fn tmp_files_are_skipped_only_while_fresh_and_bak_files_are_routed() {
        let rs = RuleSet::default();
        assert_eq!(
            rs.evaluate(&facts("notes.bak")),
            Decision::Default(Target::Inbox)
        );
        let mut tmp = facts("~WRD0000.tmp");
        assert_eq!(rs.evaluate(&tmp), Decision::Skip);
        tmp.age_secs = Some(TMP_SETTLE_SECS - 1);
        assert_eq!(rs.evaluate(&tmp), Decision::Skip);
        tmp.age_secs = Some(TMP_SETTLE_SECS);
        assert_eq!(rs.evaluate(&tmp), Decision::Default(Target::Inbox));
        // Age makes no difference to the other temporary names.
        let mut lock = facts("~$report.docx");
        lock.age_secs = Some(3600);
        assert_eq!(rs.evaluate(&lock), Decision::Skip);
        assert!(is_temporary("Report.TMP", None));
        assert!(!is_temporary("Report.TMP", Some(TMP_SETTLE_SECS)));
    }

    #[test]
    fn plain_files_leave_out_folders_programs_shortcuts_and_namespace_items() {
        let plain = |f: &ItemFacts| cond_matches(&Cond::PlainFiles, f);
        for name in [
            "page.html",
            "query.sql",
            "data.xml",
            "notes.txt",
            "a.zip",
            "README",
        ] {
            assert!(plain(&facts(name)), "{name}");
        }
        for name in [
            "tool.exe",
            "run.bat",
            "setup.msi",
            "app.appref-ms",
            "site.url",
        ] {
            assert!(!plain(&facts(name)), "{name}");
        }
        // A .lnk is a shortcut whatever it points to.
        let mut lnk = facts("Report.lnk");
        lnk.shortcut_target_ext = Some(".docx".into());
        assert!(!plain(&lnk));
        let mut folder = facts("Projects");
        folder.is_folder = true;
        assert!(!plain(&folder));
        let mut bin = facts("Recycle Bin");
        bin.origin = Origin::Namespace;
        assert!(!plain(&bin));
    }

    /// #70 / #71: type rules first, a 「普通文件」 rule last takes the files they leave.
    #[test]
    fn a_final_plain_files_rule_takes_what_the_type_rules_leave() {
        let [archives, folders, docs, images, other] = [(); 5].map(|_| Uuid::new_v4());
        let type_rule = |cat, to| Rule::new("t", Target::Fence(to), vec![Cond::Type(vec![cat])]);
        let mut rs = RuleSet {
            list: vec![
                type_rule(TypeCategory::Archives, archives),
                type_rule(TypeCategory::Folders, folders),
                type_rule(TypeCategory::Documents, docs),
                type_rule(TypeCategory::Images, images),
                Rule::new("other", Target::Fence(other), vec![Cond::PlainFiles]),
            ],
            ..Default::default()
        };
        let to = |rs: &RuleSet, f: &ItemFacts| match rs.evaluate(f) {
            Decision::Route {
                target: Target::Fence(id),
                ..
            } => Some(id),
            _ => None,
        };
        assert_eq!(to(&rs, &facts("backup.7z")), Some(archives));
        assert_eq!(to(&rs, &facts("report.docx")), Some(docs));
        assert_eq!(to(&rs, &facts("table.tsv")), Some(docs));
        assert_eq!(to(&rs, &facts("photo.png")), Some(images));
        for n in ["query.sql", "page.html", "data.qwe", "LICENSE"] {
            assert_eq!(to(&rs, &facts(n)), Some(other), "{n}");
        }
        let mut folder = facts("Projects");
        folder.is_folder = true;
        assert_eq!(to(&rs, &folder), Some(folders));
        for n in ["tool.exe", "Steam.lnk", "site.url"] {
            assert_eq!(
                rs.evaluate(&facts(n)),
                Decision::Default(Target::Inbox),
                "{n}"
            );
        }
        // .xml is a document type: a documents rule by extension list leaves it to 「普通文件」.
        assert_eq!(to(&rs, &facts("data.xml")), Some(docs));
        rs.list[2] = Rule::new(
            "docs",
            Target::Fence(docs),
            vec![Cond::Ext(vec!["docx".into(), "pdf".into()])],
        );
        assert_eq!(to(&rs, &facts("data.xml")), Some(other));
    }

    #[test]
    fn unmatched_defaults_to_the_default_target_and_old_rule_sets_load() {
        let rs: RuleSet =
            serde_json::from_str(r#"{"defaultTarget":"inbox","keepUpdated":true,"list":[]}"#)
                .unwrap();
        assert_eq!(rs.unmatched, Unmatched::DefaultTarget);
        let json = serde_json::to_value(RuleSet {
            unmatched: Unmatched::Stay,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(json["unmatched"], "stay");
        let cond: Cond = serde_json::from_str(r#"{"cond":"plainFiles","value":null}"#).unwrap();
        assert_eq!(cond, Cond::PlainFiles);
    }

    #[test]
    fn saved_rules_preserve_plain_files_compatibility() {
        use crate::model::Config;
        let target = Uuid::new_v4();
        let mut cfg = Config::default();
        cfg.rules.list.push(Rule::new(
            "plain",
            Target::Fence(target),
            vec![Cond::PlainFiles],
        ));
        cfg.rules.list.push(Rule::new(
            "all-files",
            Target::Inbox,
            vec![Cond::FilesOnly],
        ));

        let mut json = serde_json::to_value(&cfg).unwrap();
        assert_eq!(
            json["rules"]["list"][0]["allOf"][0],
            serde_json::json!({ "cond": "filesOnly", "plain": true })
        );
        assert_eq!(
            json["rules"]["list"][1]["allOf"][0],
            serde_json::json!({ "cond": "filesOnly" })
        );

        let loaded: Config = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(loaded.rules.list[0].all_of, vec![Cond::PlainFiles]);
        assert_eq!(loaded.rules.list[1].all_of, vec![Cond::FilesOnly]);
        assert!(!cond_matches(&loaded.rules.list[0].all_of[0], &facts("program.exe")));
        assert!(cond_matches(&loaded.rules.list[0].all_of[0], &facts("notes.txt")));
        assert!(cond_matches(&loaded.rules.list[1].all_of[0], &facts("program.exe")));

        // Modern explicit plainFiles encoding also loads cleanly.
        json["rules"]["list"][0]["allOf"][0] = serde_json::json!({ "cond": "plainFiles" });
        let loaded_modern: Config = serde_json::from_value(json).unwrap();
        assert_eq!(loaded_modern.rules.list[0].all_of, vec![Cond::PlainFiles]);
    }

    #[test]
    fn target_class_rules_win_regardless_of_order() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let rs = RuleSet {
            default_target: Target::Inbox,
            keep_updated: true,
            unmatched: Unmatched::DefaultTarget,
            list: vec![
                Rule::new(
                    "all lnk",
                    Target::Fence(a),
                    vec![Cond::Ext(vec!["lnk".into()])],
                ),
                Rule::new(
                    "games",
                    Target::Fence(b),
                    vec![Cond::ShortcutTarget {
                        op: StrOp::Contains,
                        value: "steam".into(),
                    }],
                ),
            ],
        };
        let mut f = facts("Dota.lnk");
        f.shortcut_target = Some("C:\\Program Files\\Steam\\steam.exe".into());
        assert!(
            matches!(rs.evaluate(&f), Decision::Route { target: Target::Fence(t), .. } if t == b)
        );
    }

    #[test]
    fn installers_are_setup_packages_and_setup_named_exes() {
        let is = |name: &str| category_matches(TypeCategory::Installers, &facts(name));
        assert!(is("vlc-3.0.21-win64.msi"));
        assert!(is("App.msixbundle"));
        assert!(is("Steam-Setup.exe"));
        assert!(is("node-v22-x64-installer.exe"));
        assert!(!is("notepad.exe"));
        assert!(!is("setup.txt"));
        let mut folder = facts("Setup");
        folder.is_folder = true;
        assert!(!category_matches(TypeCategory::Installers, &folder));
    }

    #[test]
    fn ext_conditions_match_multi_part_extensions_and_dot_files() {
        let ext = |e: &str, name: &str| cond_matches(&Cond::Ext(vec![e.into()]), &facts(name));
        assert!(ext("pdf", "Report.PDF"));
        assert!(ext(".pdf", "report.pdf"));
        assert!(!ext("pdf", "report.pdf.txt"));
        assert!(ext("tar.gz", "archive.tar.gz"));
        assert!(ext("gz", "archive.tar.gz"));
        assert!(!ext("tar.gz", "archive.gz"));
        assert!(ext("gitignore", ".gitignore"));
        assert!(!ext("pdf", "pdf"));
    }

    #[test]
    fn idle_days_needs_a_known_age() {
        let c = Cond::IdleDays { min: 30 };
        let mut f = facts("old-setup.exe");
        assert!(!cond_matches(&c, &f), "unknown age never matches");
        f.idle_days = Some(29);
        assert!(!cond_matches(&c, &f));
        f.idle_days = Some(30);
        assert!(cond_matches(&c, &f));
    }

    #[test]
    fn cleanup_template_gathers_only_idle_installers_and_archives() {
        let fence = Uuid::new_v4();
        let rule = Template::Cleanup.rule(fence);
        assert_eq!(rule.template.as_deref(), Some("cleanup"));
        assert_eq!(rule.priority_class, Class::Type);
        let rs = RuleSet {
            list: vec![rule],
            ..Default::default()
        };
        let mut old_zip = facts("backup.zip");
        old_zip.idle_days = Some(45);
        assert!(
            matches!(rs.evaluate(&old_zip), Decision::Route { target: Target::Fence(t), .. } if t == fence)
        );
        let mut fresh_zip = facts("backup.zip");
        fresh_zip.idle_days = Some(2);
        assert_eq!(fresh_zip.file_name, "backup.zip");
        assert_eq!(rs.evaluate(&fresh_zip), Decision::Default(Target::Inbox));
        let mut old_doc = facts("thesis.docx");
        old_doc.idle_days = Some(400);
        assert_eq!(rs.evaluate(&old_doc), Decision::Default(Target::Inbox));
        assert!(rs.has_idle_rules());
        assert!(!RuleSet::default().has_idle_rules());
        assert_eq!(Template::parse("cleanup"), Some(Template::Cleanup));
        assert_eq!(Template::parse("nope"), None);
    }

    #[test]
    fn glob_handles_repeated_stars_without_recursive_backtracking() {
        let text = "a".repeat(10_000);
        let start = std::time::Instant::now();
        assert!(!glob_match("*a*a*a*a*a*b", &text));
        assert!(start.elapsed() < std::time::Duration::from_millis(100));
        assert!(glob_match("*É?**", "café年"));
        for pattern in ["a".repeat(257), "*".repeat(33)] {
            let value = serde_json::json!({"cond": "glob", "value": pattern});
            assert!(serde_json::from_value::<Cond>(value).is_err());
        }
    }

    #[test]
    fn glob_and_time_conditions() {
        assert!(glob_match("*.PNG", "shot.png"));
        assert!(glob_match("report-??.docx", "report-01.docx"));
        assert!(!glob_match("*.png", "shot.jpg"));
        let c = Cond::CreatedTime {
            from_min: 22 * 60,
            to_min: 6 * 60,
        };
        let mut f = facts("x");
        f.created_minutes_local = Some(23 * 60);
        assert!(cond_matches(&c, &f));
        f.created_minutes_local = Some(12 * 60);
        assert!(!cond_matches(&c, &f));
    }
}
