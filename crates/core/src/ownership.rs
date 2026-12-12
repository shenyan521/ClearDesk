//! The ownership ledger (plan §7): what ClearDesk believes about every desktop item, plus the
//! state machine that changes that belief.
//!
//! Two rules shape this module:
//! * The ledger is the only record of positions ClearDesk wrote. Explorer's own layout store is
//!   not readable since Windows 10 1809.
//! * Any write that can make an item invisible (parking, restoring) is journalled to disk first,
//!   so a crash at any moment leaves a record of what might be off screen (write-ahead rule,
//!   plan §7.3). The service calls save at that point; the states here make the moment explicit.

use crate::display::{DesktopPosition, DisplayStamp};
use crate::grid::GridPoint;
use crate::model::FenceId;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Bumped for incompatible changes; additive optional fields load through serde defaults.
pub const LEDGER_SCHEMA: u32 = 1;

/// An item's identity: its shell parsing name, case-folded the way Windows compares paths.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ItemKey(String);

impl ItemKey {
    /// Builds the key of a parsing name (SIGDN_DESKTOPABSOLUTEPARSING).
    pub fn from_parsing(parsing: &str) -> Self {
        let folded = parsing
            .strip_prefix(r"\\?\")
            .unwrap_or(parsing)
            .replace('/', "\\")
            .to_lowercase();
        Self(folded)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// True for a shell namespace item (Recycle Bin, This PC, ...): no file behind it.
    pub fn is_namespace(&self) -> bool {
        self.0.starts_with("::{")
    }
}

/// Who owns an item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Owner {
    /// The bare desktop (the inbox): Explorer owns the position.
    Desktop,
    Fence(FenceId),
}

impl Owner {
    pub fn fence(&self) -> Option<FenceId> {
        match self {
            Owner::Desktop => None,
            Owner::Fence(id) => Some(*id),
        }
    }
}

/// Why an item was taken off the visible desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParkReason {
    /// The fence has more members than visible rows.
    Overflow,
    /// The fence is rolled up.
    Collapsed,
    /// Quick hide (double-click on the bare desktop).
    QuickHide,
}

/// Where a restore should put an item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RestoreTarget {
    /// Back into a fence cell.
    FenceSlot { fence: FenceId, slot: u32 },
    /// A recorded desktop point (dropped outside, or the original spot).
    Point(GridPoint),
    /// The nearest free cell, when the recorded point is taken.
    NearestFreeCell(GridPoint),
}

/// Where an item is, as far as ClearDesk knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemState {
    /// Explorer manages the icon; ClearDesk records no coordinates.
    OnDesktop,
    /// A fence cell was written; the position is not confirmed yet.
    Placing {
        fence: FenceId,
        slot: u32,
    },
    /// Visible, sitting on a fence cell.
    InFence {
        fence: FenceId,
        slot: u32,
    },
    /// Journal: the item is about to be written off screen.
    Parking {
        reason: ParkReason,
        point: GridPoint,
    },
    /// Off screen, at the recorded point.
    Parked {
        reason: ParkReason,
        point: GridPoint,
    },
    /// A visible position is being written back.
    Restoring {
        target: RestoreTarget,
    },
    /// The file left the desktop (deleted or moved elsewhere).
    Gone,
}

impl ItemState {
    pub fn is_parked(&self) -> bool {
        matches!(self, ItemState::Parked { .. } | ItemState::Parking { .. })
    }

    pub fn needs_restore(&self) -> bool {
        matches!(self, ItemState::Restoring { .. })
    }

    pub fn fence(&self) -> Option<FenceId> {
        match self {
            ItemState::Placing { fence, .. } | ItemState::InFence { fence, .. } => Some(*fence),
            _ => None,
        }
    }
}

/// An icon's logical offset from its fence content origin, before scrolling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FencePosition {
    pub fence: FenceId,
    pub offset: GridPoint,
}

/// One item's record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub key: ItemKey,
    /// The parsing name as the shell spelled it (case preserved, for logs and debugging).
    pub parsing: String,
    pub display_name: String,
    /// Volume serial number and FILE_ID_128, to recognise a rename done while ClearDesk was off.
    #[serde(default)]
    pub file_id: Option<(u64, [u8; 16])>,
    pub owner: Owner,
    pub state: ItemState,
    /// Where the item was before ClearDesk first took it over (plan §8.8 "exit restore").
    #[serde(default)]
    pub original: Option<GridPoint>,
    /// A trusted desktop baseline with provenance; legacy client points are kept unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_location: Option<DesktopPosition>,
    /// Provenance of an outstanding visible write, cleared when that intent ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_location: Option<DesktopPosition>,
    #[serde(default)]
    pub fence_position: Option<FencePosition>,
    /// Manual order inside the fence.
    #[serde(default)]
    pub order: u32,
    /// Monotonic sequence number; a watchdog compares it to tell newer records from older ones.
    pub updated: u64,
}

/// Which process wrote the ledger, and whether it exited cleanly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub pid: u32,
    /// Unix seconds.
    pub started: i64,
    pub clean_shutdown: bool,
}

/// The user's folder flags before ClearDesk took them over (plan §9.6). Both matter: parking
/// needs auto-arrange AND snap-to-grid off (P4 on build 26340).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFolderFlags {
    pub auto_arrange: bool,
    pub snap_to_grid: bool,
}

/// The whole ledger: ownership plus the runtime facts a watchdog needs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ledger {
    pub schema: u32,
    pub session: SessionInfo,
    #[serde(default)]
    pub display: Option<DisplayStamp>,
    #[serde(default)]
    pub user_flags: Option<SavedFolderFlags>,
    /// True while quick hide is in effect (the desktop list view was hidden).
    #[serde(default)]
    pub quick_hidden: bool,
    #[serde(default)]
    pub entries: Vec<LedgerEntry>,
    #[serde(skip)]
    next_updated: u64,
}

impl Ledger {
    /// A fresh ledger for a starting process.
    pub fn new(pid: u32) -> Self {
        Self {
            schema: LEDGER_SCHEMA,
            session: SessionInfo {
                pid,
                started: crate::now_unix(),
                clean_shutdown: false,
            },
            display: None,
            user_flags: None,
            quick_hidden: false,
            entries: Vec::new(),
            next_updated: 1,
        }
    }

    pub fn entry(&self, key: &ItemKey) -> Option<&LedgerEntry> {
        self.entries.iter().find(|entry| &entry.key == key)
    }

    pub fn entry_mut(&mut self, key: &ItemKey) -> Option<&mut LedgerEntry> {
        self.entries.iter_mut().find(|entry| &entry.key == key)
    }

    fn tick(&mut self) -> u64 {
        let next = self.next_updated;
        self.next_updated += 1;
        next
    }

    /// Records an item seen on the desktop: an existing entry keeps its ownership and state.
    pub fn observe(&mut self, parsing: &str, display_name: &str) -> &mut LedgerEntry {
        let key = ItemKey::from_parsing(parsing);
        let updated = self.tick();
        if let Some(index) = self.entries.iter().position(|entry| entry.key == key) {
            let entry = &mut self.entries[index];
            entry.display_name = display_name.to_string();
            entry.updated = updated;
            return entry;
        }
        self.entries.push(LedgerEntry {
            key,
            parsing: parsing.to_string(),
            display_name: display_name.to_string(),
            file_id: None,
            owner: Owner::Desktop,
            state: ItemState::OnDesktop,
            original: None,
            original_location: None,
            restore_location: None,
            fence_position: None,
            order: 0,
            updated,
        });
        self.entries.last_mut().expect("just pushed")
    }

    /// Renames an entry's key (plan §8.5): ownership and state stay exactly as they were.
    pub fn rename(&mut self, old: &ItemKey, new_parsing: &str) -> Option<&mut LedgerEntry> {
        let index = self.entries.iter().position(|entry| &entry.key == old)?;
        let updated = self.tick();
        let entry = &mut self.entries[index];
        entry.key = ItemKey::from_parsing(new_parsing);
        entry.parsing = new_parsing.to_string();
        entry.updated = updated;
        Some(entry)
    }

    /// Entries that may be off screen right now: parking is journalled before it happens, so
    /// Parking, Parked and Restoring all count.
    pub fn possibly_hidden(&self) -> Vec<&LedgerEntry> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.state.is_parked()
                    || matches!(entry.state, ItemState::Restoring { .. })
                    || matches!(entry.state, ItemState::Placing { .. })
            })
            .collect()
    }

    pub fn mark_clean_shutdown(&mut self) {
        self.session.clean_shutdown = true;
    }

    /// Writes the ledger atomically: temporary file, sync, rename over the old one (plan §7.3).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        let temporary = path.with_extension("json.tmp");
        {
            let mut file = std::fs::File::create(&temporary)?;
            use std::io::Write;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        if let Err(err) = std::fs::rename(&temporary, path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(err);
        }
        Ok(())
    }

    /// Reads a ledger; a missing file is a fresh ledger for this session, not an error.
    pub fn load_or_new(path: &Path, pid: u32) -> std::io::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut ledger: Ledger = serde_json::from_str(&text)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                ledger.next_updated = ledger
                    .entries
                    .iter()
                    .map(|entry| entry.updated)
                    .max()
                    .unwrap_or(0)
                    + 1;
                Ok(ledger)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::new(pid)),
            Err(error) => Err(error),
        }
    }
}

/// What the service asks the ledger to record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The item belongs in a fence cell (drag in, rule hit, menu command).
    Assign { fence: FenceId, slot: u32 },
    /// The cell write was read back and matches.
    Placed,
    /// The item is about to be written off screen; the ledger must be saved before the write.
    Park { reason: ParkReason, point: GridPoint },
    /// The off-screen write was read back.
    ParkConfirmed,
    /// A visible position is about to be written back.
    Restore(RestoreTarget),
    /// The restore write was read back.
    Restored,
    /// The item left the desktop.
    Gone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerError {
    /// The event makes no sense in the current state.
    InvalidTransition(&'static str),
    /// The item is gone; nothing can happen to it any more.
    Gone,
}

impl std::fmt::Display for LedgerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LedgerError::InvalidTransition(what) => {
                write!(formatter, "invalid ledger transition: {what}")
            }
            LedgerError::Gone => write!(formatter, "the item has left the desktop"),
        }
    }
}

impl std::error::Error for LedgerError {}

/// Applies one event to one entry. Pure: the caller persists the result.
pub fn apply(entry: &mut LedgerEntry, event: Event, updated: u64) -> Result<(), LedgerError> {
    if matches!(entry.state, ItemState::Gone) && !matches!(event, Event::Gone) {
        return Err(LedgerError::Gone);
    }
    let next = match (entry.state.clone(), event) {
        (_, Event::Gone) => ItemState::Gone,
        (_, Event::Assign { fence, slot }) => {
            entry.owner = Owner::Fence(fence);
            ItemState::Placing { fence, slot }
        }
        (ItemState::Placing { fence, slot }, Event::Placed) => ItemState::InFence { fence, slot },
        (_, Event::Placed) => {
            return Err(LedgerError::InvalidTransition("Placed without Placing"));
        }
        (_, Event::Park { reason, point }) => ItemState::Parking { reason, point },
        (ItemState::Parking { reason, point }, Event::ParkConfirmed) => {
            ItemState::Parked { reason, point }
        }
        (_, Event::ParkConfirmed) => {
            return Err(LedgerError::InvalidTransition("ParkConfirmed without Parking"));
        }
        (_, Event::Restore(target)) => ItemState::Restoring { target },
        (ItemState::Restoring { target }, Event::Restored) => match target {
            RestoreTarget::FenceSlot { fence, slot } => {
                entry.owner = Owner::Fence(fence);
                ItemState::InFence { fence, slot }
            }
            RestoreTarget::Point(_) | RestoreTarget::NearestFreeCell(_) => {
                entry.owner = Owner::Desktop;
                ItemState::OnDesktop
            }
        },
        (_, Event::Restored) => {
            return Err(LedgerError::InvalidTransition("Restored without Restoring"));
        }
    };
    entry.state = next;
    // A state transition ends the previous write intent. A caller attaching a new intent
    // records its provenance together with that new state before the write-ahead save.
    entry.restore_location = None;
    entry.updated = updated;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence() -> FenceId {
        uuid::Uuid::from_u128(7)
    }

    fn entry() -> LedgerEntry {
        LedgerEntry {
            key: ItemKey::from_parsing(r"C:\Users\Sy\Desktop\a.txt"),
            parsing: r"C:\Users\sy\Desktop\a.txt".into(),
            display_name: "a.txt".into(),
            file_id: None,
            owner: Owner::Desktop,
            state: ItemState::OnDesktop,
            original: None,
            original_location: None,
            restore_location: None,
            fence_position: None,
            order: 0,
            updated: 1,
        }
    }

    #[test]
    fn keys_fold_case_and_prefixes() {
        assert_eq!(
            ItemKey::from_parsing(r"\\?\C:\Users\Sy\Desktop\A.TXT"),
            ItemKey::from_parsing(r"c:\users\sy\desktop\a.txt")
        );
        assert!(ItemKey::from_parsing("::{645FF040-5081-101B-9F08-00AA002F954E}").is_namespace());
    }

    #[test]
    fn completing_or_replacing_a_restore_clears_only_its_pending_location() {
        use crate::display::MonitorStamp;
        let mut record = entry();
        let position = DesktopPosition { screen: GridPoint::new(100, 100),
            model_unique: false,
            monitor: MonitorStamp { device: "monitor".into(), rect: [0, 0, 1920, 1080],
                work: [0, 0, 1920, 1040], dpi: 96, primary: true } };
        record.original_location = Some(position.clone());
        record.restore_location = Some(position.clone());
        record.state = ItemState::Restoring { target: RestoreTarget::Point(GridPoint::new(100, 100)) };
        apply(&mut record, Event::Restored, 2).unwrap();
        assert!(record.restore_location.is_none());
        assert_eq!(record.original_location, Some(position.clone()));
        assert_eq!(record.state, ItemState::OnDesktop);
        record.restore_location = Some(position);
        apply(&mut record, Event::Restore(RestoreTarget::Point(GridPoint::new(500, 500))), 3).unwrap();
        assert!(record.restore_location.is_none());
    }

    #[test]
    fn parking_journals_before_the_write() {
        let mut item = entry();
        apply(&mut item, Event::Assign { fence: fence(), slot: 0 }, 2).unwrap();
        apply(&mut item, Event::Placed, 3).unwrap();
        let point = GridPoint::new(3000, 100);
        apply(
            &mut item,
            Event::Park {
                reason: ParkReason::Overflow,
                point,
            },
            4,
        )
        .unwrap();
        assert_eq!(
            item.state,
            ItemState::Parking {
                reason: ParkReason::Overflow,
                point
            }
        );
        assert!(item.state.is_parked());
        apply(&mut item, Event::ParkConfirmed, 5).unwrap();
        assert_eq!(
            item.state,
            ItemState::Parked {
                reason: ParkReason::Overflow,
                point
            }
        );
    }

    #[test]
    fn restore_to_a_fence_slot_keeps_the_fence() {
        let mut item = entry();
        apply(&mut item, Event::Assign { fence: fence(), slot: 1 }, 2).unwrap();
        apply(&mut item, Event::Placed, 3).unwrap();
        apply(
            &mut item,
            Event::Park {
                reason: ParkReason::Collapsed,
                point: GridPoint::new(3000, 0),
            },
            4,
        )
        .unwrap();
        apply(&mut item, Event::ParkConfirmed, 5).unwrap();
        apply(
            &mut item,
            Event::Restore(RestoreTarget::FenceSlot {
                fence: fence(),
                slot: 1,
            }),
            6,
        )
        .unwrap();
        assert_eq!(
            item.state,
            ItemState::Restoring {
                target: RestoreTarget::FenceSlot {
                    fence: fence(),
                    slot: 1
                }
            }
        );
        apply(&mut item, Event::Restored, 7).unwrap();
        assert_eq!(item.state, ItemState::InFence { fence: fence(), slot: 1 });
        assert_eq!(item.owner, Owner::Fence(fence()));
    }

    #[test]
    fn restore_to_a_point_returns_the_item_to_the_desktop() {
        let mut item = entry();
        apply(&mut item, Event::Assign { fence: fence(), slot: 1 }, 2).unwrap();
        apply(&mut item, Event::Placed, 3).unwrap();
        apply(
            &mut item,
            Event::Restore(RestoreTarget::Point(GridPoint::new(10, 20))),
            4,
        )
        .unwrap();
        apply(&mut item, Event::Restored, 5).unwrap();
        assert_eq!(item.owner, Owner::Desktop);
        assert_eq!(item.state, ItemState::OnDesktop);
    }

    #[test]
    fn observing_twice_keeps_ownership() {
        let mut ledger = Ledger::new(1);
        let key = {
            let entry = ledger.observe(r"C:\Users\sy\Desktop\a.txt", "a.txt");
            entry.owner = Owner::Fence(fence());
            entry.state = ItemState::InFence {
                fence: fence(),
                slot: 0,
            };
            entry.key.clone()
        };
        ledger.observe(r"C:\Users\sy\Desktop\a.txt", "a.txt");
        assert_eq!(ledger.entries.len(), 1);
        assert_eq!(ledger.entry(&key).unwrap().owner, Owner::Fence(fence()));
    }

    #[test]
    fn rename_keeps_state_and_owner() {
        let mut ledger = Ledger::new(1);
        let old = {
            let entry = ledger.observe(r"C:\Users\sy\Desktop\a.txt", "a.txt");
            entry.owner = Owner::Fence(fence());
            entry.state = ItemState::InFence {
                fence: fence(),
                slot: 2,
            };
            entry.key.clone()
        };
        let renamed = ledger
            .rename(&old, r"C:\Users\sy\Desktop\b.txt")
            .expect("renamed");
        assert_eq!(renamed.owner, Owner::Fence(fence()));
        assert_eq!(renamed.state, ItemState::InFence { fence: fence(), slot: 2 });
        assert!(ledger.entry(&old).is_none());
    }

    #[test]
    fn saving_and_loading_keeps_every_field() {
        let directory = std::env::temp_dir().join(format!("cleardesk-ledger-{}", std::process::id()));
        let path = directory.join("ownership.json");
        let mut ledger = Ledger::new(42);
        ledger.observe(r"C:\Users\sy\Desktop\a.txt", "a.txt").file_id = Some((99, [1; 16]));
        ledger.display = Some(DisplayStamp::default());
        ledger.user_flags = Some(SavedFolderFlags {
            auto_arrange: false,
            snap_to_grid: true,
        });
        ledger.quick_hidden = true;
        ledger.save(&path).expect("save");
        let loaded = Ledger::load_or_new(&path, 43).expect("load");
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].file_id, Some((99, [1; 16])));
        assert!(loaded.quick_hidden);
        assert_eq!(
            loaded.user_flags,
            Some(SavedFolderFlags {
                auto_arrange: false,
                snap_to_grid: true
            })
        );
        assert!(!loaded.session.clean_shutdown);
        assert_eq!(loaded.session.pid, 42);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
