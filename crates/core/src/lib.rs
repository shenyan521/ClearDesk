//! Platform-independent core: data model, layout normalization, rule engine, persistence.
//! This crate must never depend on Windows APIs so it can be unit-tested anywhere.

pub mod brand;
pub mod config_store;
pub mod date_group;
pub mod display;
pub mod dock;
pub mod geometry;
pub mod grid;
pub mod hotkey;
pub mod i18n;
pub mod icon_store;
pub mod launcher;
pub mod model;
pub mod native_scope;
pub mod ownership;
pub mod plan;
pub mod rules;
pub mod storage;

pub use config_store::{ConfigStore, Lint, LintLevel, LoadOutcome};
pub use date_group::{CivilDate, DateBucket, date_bucket};
pub use model::*;
pub use rules::{Cond, Decision, ItemFacts, Rule, RuleSet, StrOp, Target, TypeCategory};

pub mod clipboard;
pub mod item_order;
pub mod text_match;
pub mod tools;
pub mod widgets;

pub(crate) fn default_true() -> bool {
    true
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
