//! The real desktop folder view (plan §1.3, §13 P1–P4).
//!
//! Identity, persistent placement and reads use the shell's COM view — IShellWindows → IServiceProvider →
//! IShellBrowser → IShellView → IFolderView(2) — so POINTs are marshalled by COM and the
//! icon-management code accepts the result. Transient list moves use LVM_SETITEMPOSITION with
//! integer-packed coordinates; LVM_SETITEMPOSITION32 would require cross-process pointer marshalling.
//!
//! Positions are in the desktop list view's client coordinates, in physical pixels; convert with
//! [DesktopView::client_to_screen] / [DesktopView::screen_to_client], never by assuming the origin
//! is (0, 0) (a monitor left of or above the primary one makes it negative).

use crate::bindings::*;
use crate::{desktop, monitors};
use std::collections::HashMap;
use windows_core::{Error, GUID, Interface, Result};

/// CLSID_ShellWindows. Bound by value rather than through the coclass so the generated bindings
/// stay a list of names the code actually calls.
const CLSID_SHELL_WINDOWS: GUID = GUID::from_u128(0x9ba05972_f6a8_11cf_a442_00a0c90a8f39);
/// SID_STopLevelBrowser: the service that hands out the browser hosting a view.
const SID_STOP_LEVEL_BROWSER: GUID = GUID::from_u128(0x4c96be40_915c_11cf_99d3_00aa004ae837);
/// ShellWindowTypeConstants::SWC_DESKTOP.
const SWC_DESKTOP: i32 = 8;
/// ShellWindowFindWindowOptions::SWFO_NEEDDISPATCH.
const SWFO_NEEDDISPATCH: i32 = 1;
/// CSIDL_DESKTOP.
const CSIDL_DESKTOP: i32 = 0;

/// The view's own item count flags (see SVGIO); SVGIO_ALLVIEW is the list the user sees.
const ALL_VIEW: u32 = SVGIO_ALLVIEW as u32;

/// One child id list of the desktop folder, owned by this process. Explorer finds an item by
/// the content of its id list (IShellFolder::CompareIDs), not by its index: a list read in one
/// census still names the same icon after Explorer reorders its items, and an icon that was
/// deleted or renamed matches nothing instead of a neighbour. IFolderView::Item hands over a
/// copy; it is freed with the last clone.
#[derive(Clone)]
pub struct ChildPidl(std::sync::Arc<OwnedPidl>);

struct OwnedPidl(LPITEMIDLIST);

// SAFETY: a CoTaskMem allocation without thread affinity. It is only read through `as_ptr`
// and freed exactly once, by the last owner.
unsafe impl Send for OwnedPidl {}
unsafe impl Sync for OwnedPidl {}

impl Drop for OwnedPidl {
    fn drop(&mut self) {
        // SAFETY: the shell allocated this list for us; this is its only release.
        unsafe { CoTaskMemFree(self.0.cast()) };
    }
}

impl ChildPidl {
    /// Takes over a list returned by IFolderView::Item.
    fn adopt(pidl: LPITEMIDLIST) -> Option<Self> {
        (!pidl.is_null()).then(|| Self(std::sync::Arc::new(OwnedPidl(pidl))))
    }

    fn as_ptr(&self) -> LPCITEMIDLIST {
        self.0.0 as LPCITEMIDLIST
    }

    /// The list's bytes without its terminator. Equal bytes name the same item; a renamed or
    /// replaced item gets a new list.
    fn bytes(&self) -> &[u8] {
        // SAFETY: the shell hands out terminated lists; this one lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.0.0 as *const u8, id_list_len(self.0.0 as *const u8)) }
    }
}

/// Length of an id list without its terminator: the SHITEMID sizes up to the first zero size.
/// SAFETY: `list` points at a valid, terminated id list.
unsafe fn id_list_len(list: *const u8) -> usize {
    let mut len = 0usize;
    loop {
        // SAFETY: every size field lies inside the terminated list.
        let size = unsafe { std::ptr::read_unaligned(list.add(len) as *const u16) } as usize;
        if size == 0 {
            return len;
        }
        len += size;
    }
}

/// MAKELPARAM(x, y) of a list-view point: both coordinates must fit in 16 signed bits.
fn pack_point(point: POINT) -> Option<isize> {
    let x = i16::try_from(point.x).ok()?;
    let y = i16::try_from(point.y).ok()?;
    Some((u32::from(x as u16) | (u32::from(y as u16) << 16)) as isize)
}

/// Posts integer-only moves without a COM interface. The caller must have checked the indices
/// and must stop using them when the list, item inventory or placement frame changes.
pub fn post_list_positions(list: HWND, targets: &[(i32, POINT)]) -> bool {
    const LVM_SETITEMPOSITION: u32 = 0x100F;
    let Some(packed) = targets.iter().map(|(_, point)| pack_point(*point)).collect::<Option<Vec<_>>>() else {
        return false;
    };
    targets.iter().zip(packed).all(|((index, _), lparam)| {
        // SAFETY: a posted message that carries integers only, without process-local pointers.
        unsafe { PostMessageW(Some(list), LVM_SETITEMPOSITION, WPARAM(*index as usize), LPARAM(lparam)) }.as_bool()
    })
}

/// Bounded, COM-free count check. A sent message is not a fence for earlier posted moves.
pub fn list_count_within(list: HWND, wait_ms: u32) -> Option<i32> {
    const LVM_GETITEMCOUNT: u32 = 0x1004;
    send_within(list, LVM_GETITEMCOUNT, 0, wait_ms).map(|count| count as i32)
}

const LVM_SETHOVERTIME: u32 = 0x1047;
const LVM_GETHOVERTIME: u32 = 0x1048;

/// The list's hover time, COM-free. A sent message is answered before Explorer's queued posts,
/// so the value shows how far Explorer has worked through what was posted before it.
pub fn list_hover_time_within(list: HWND, wait_ms: u32) -> Option<u32> {
    send_within(list, LVM_GETHOVERTIME, 0, wait_ms).map(|time| time as u32)
}

/// Sets the hover time and returns the one it replaced.
pub fn set_list_hover_time_within(list: HWND, time: u32, wait_ms: u32) -> Option<u32> {
    send_within(list, LVM_SETHOVERTIME, time as isize, wait_ms).map(|old| old as u32)
}

/// Queues a hover time behind the moves posted before it: Explorer sets it once it has
/// handled them. Integers only.
pub fn post_list_hover_time(list: HWND, time: u32) -> bool {
    // SAFETY: a posted message that carries an integer only.
    unsafe { PostMessageW(Some(list), LVM_SETHOVERTIME, WPARAM(0), LPARAM(time as isize)) }.as_bool()
}

fn send_within(list: HWND, message: u32, lparam: isize, wait_ms: u32) -> Option<usize> {
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    const SMTO_ERRORONEXIT: u32 = 0x0020;
    let mut result = 0usize;
    // SAFETY: no pointers cross the process boundary; Explorer has a different input queue.
    let answered = unsafe {
        SendMessageTimeoutW(list, message, WPARAM(0), LPARAM(lparam),
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT, wait_ms.max(1), Some(&mut result))
    };
    (answered.0 != 0).then_some(result)
}

impl std::fmt::Debug for ChildPidl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChildPidl")
    }
}

/// One item of the desktop list, as the snapshot saw it.
#[derive(Clone, Debug)]
pub struct DesktopItem {
    /// SIGDN_DESKTOPABSOLUTEPARSING: a full path for files, ::{GUID} for namespace items.
    pub parsing: String,
    /// Current position in list-view client coordinates (physical pixels).
    pub position: POINT,
    /// Index in the view at snapshot time (stable only until the view changes).
    pub index: i32,
    /// The id list this snapshot read the identity and position from. The scroll path writes
    /// positions with it instead of resolving the identity again on every frame.
    pub pidl: Option<ChildPidl>,
}

impl DesktopItem {
    /// The key ClearDesk compares by: the parsing name without a \\?\ prefix, case-folded.
    pub fn key(&self) -> String {
        fold_key(&self.parsing)
    }
}

/// Normalizes a parsing name for comparison: Windows paths are case-insensitive, and the shell
/// hands some paths out with the \\?\ prefix.
pub fn fold_key(parsing: &str) -> String {
    parsing
        .strip_prefix(r"\\?\")
        .unwrap_or(parsing)
        .replace('/', "\\")
        .to_lowercase()
}

/// The result of one SelectAndPositionItems batch.
#[derive(Clone, Debug, Default)]
pub struct PlaceReport {
    /// Items this batch was asked to move and the view could resolve.
    pub requested: usize,
    /// Items that are no longer in the view (deleted, renamed, moved off the desktop).
    pub missing: Vec<String>,
    /// What the view reports after the write: true when the read-back equals the request.
    pub applied: Vec<(String, POINT, bool)>,
    /// A COM call failed, including read-back after a successful positional write.
    pub error: Option<String>,
    /// Preserve the COM status so callers can distinguish a lost connection from a busy view.
    pub hresult: Option<i32>,
}

/// Only terminal connection failures invalidate a proxy whose HWND still exists.
pub fn connection_lost(hresult: i32) -> bool {
    matches!(hresult as u32,
        0x8001_0006 | // RPC_E_CONNECTION_TERMINATED
        0x8001_0007 | // RPC_E_SERVER_DIED
        0x8001_0012 | // RPC_E_SERVER_DIED_DNE
        0x8001_0108 | // RPC_E_DISCONNECTED
        0x8007_06ba   // HRESULT_FROM_WIN32(RPC_S_SERVER_UNAVAILABLE)
    )
}

impl PlaceReport {
    pub fn all_applied(&self) -> bool {
        self.error.is_none() && self.applied.iter().all(|(_, _, ok)| *ok)
    }
}

/// A live handle on the desktop folder view.
pub struct DesktopView {
    fv: IFolderView,
    fv2: IFolderView2,
    lv: HWND,
    /// When this proxy was taken. A proxy kept for a long time can keep answering with the
    /// positions it last saw, while a new `FindWindowSW` sees the icons Explorer just clamped.
    acquired_at: std::time::Instant,
}

impl DesktopView {
    /// Finds the desktop's shell window and its folder view. Requires an initialized STA; every
    /// call is synchronous cross-process COM, so callers keep this off the UI thread (plan §5.1).
    pub fn acquire() -> Result<Self> {
        // SAFETY: all pointers reference locals for the duration of the calls; COM owns the
        // interfaces and drops them when this value is dropped.
        unsafe {
            let shell_windows: IShellWindows =
                CoCreateInstance(&CLSID_SHELL_WINDOWS, None, CLSCTX_LOCAL_SERVER as u32)?;
            let location = variant_i4(CSIDL_DESKTOP);
            let root = VARIANT::default(); // VT_EMPTY
            let mut hwnd: i32 = 0;
            let dispatch: IDispatch = shell_windows.FindWindowSW(
                &location,
                &root,
                SWC_DESKTOP,
                &mut hwnd,
                SWFO_NEEDDISPATCH,
            )?;
            let provider: IServiceProvider = dispatch.cast()?;
            let browser: IShellBrowser = provider.QueryService(&SID_STOP_LEVEL_BROWSER)?;
            let view: IShellView = browser.QueryActiveShellView()?;
            let fv2: IFolderView2 = view.cast()?;
            let fv: IFolderView = view.cast()?;
            // The list that belongs to this shell view. Walking Progman/WorkerW separately can
            // land on a different DefView than the one FindWindowSW just returned, so redraw
            // suppression and position writes would hit different windows.
            let def = view.GetWindow()?;
            let lv = find_list_view(def).ok_or_else(|| Error::from_hresult(E_FAIL))?;
            Ok(Self {
                fv,
                fv2,
                lv,
                acquired_at: std::time::Instant::now(),
            })
        }
    }

    pub fn age(&self) -> std::time::Duration {
        self.acquired_at.elapsed()
    }

    /// The SysListView32 that paints the icons.
    pub fn list_view(&self) -> HWND {
        self.lv
    }

    pub fn focused_index(&self) -> Option<i32> {
        // SAFETY: the view owns the focused index; -1 means there is no focused item.
        unsafe { self.fv.GetFocusedItem() }
            .ok()
            .filter(|index| *index >= 0)
    }
    pub fn selected_names(&self) -> Result<Vec<String>> {
        // SAFETY: the shell owns the array and items; each returned CoTaskMem string is
        // copied and freed in this apartment. An empty selection is a zero-length array.
        unsafe {
            let selection = self.fv2.GetSelection(false)?;
            let mut names = Vec::new();
            for index in 0..selection.GetCount()? {
                let item = selection.GetItemAt(index)?;
                let name = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?;
                let text = name.to_string();
                CoTaskMemFree(name.0.cast());
                names.push(text?);
            }
            Ok(names)
        }
    }

    pub fn show_list(&self, visible: bool) { IconLayer(self.lv).show_list(visible); }

    /// Veil or hide the desktop icon layer without changing its inventory or positions.
    pub fn hide_icons(&self) -> bool { hide_list_icons(self.lv) }

    /// Lift ClearDesk's veil or show a hidden list; also used by crash recovery.
    pub fn show_icons(&self) { show_list_icons(self.lv); }

    pub fn icons_veiled(&self) -> bool { list_icons_veiled(self.lv) }

    pub fn icons_restored(&self) -> bool {
        let layer = IconLayer(self.lv);
        layer.list_shown() && !layer.list_disabled()
            && layer.def_view_alpha().is_none_or(|alpha| alpha > VEIL_ALPHA)
    }

    pub fn icons_exposed(&self) -> bool { IconLayer(self.lv).icons_exposed() }

    pub fn repaint_now(&self) {
        if !crate::listview_redraw::repaint_now(self.lv) {
            tracing::debug!("desktop paint queued; synchronous paint timed out");
        }
    }

    pub fn repaint_region(&self, screen: pecofence_core::grid::GridRect) {
        let origin = self.client_to_screen(POINT::default());
        let region = RECT { left: screen.left - origin.x, top: screen.top - origin.y,
            right: screen.right - origin.x, bottom: screen.bottom - origin.y };
        let _ = crate::listview_redraw::repaint_region(self.lv, Some(&region));
    }

    pub fn begin_rename(&self, parsing: &str) -> Result<()> {
        self.deselect_all();
        if !self.set_selected(parsing, true) {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        // SAFETY: supported shell-view verb on the selected native desktop item.
        unsafe { self.fv2.DoRename().ok() }
    }

    /// Number of items in the view the user sees.
    pub fn item_count(&self) -> Result<i32> {
        // SAFETY: plain COM call on a live interface.
        unsafe { self.fv.ItemCount(ALL_VIEW) }
    }

    /// Window identity is independent of COM availability. A busy/rejected COM call during
    /// OLE drag does not mean Explorer or its view has been destroyed. The list is the one
    /// that belonged to the shell view at acquire time, which is not always the DefView found
    /// by walking Progman.
    pub fn is_alive(&self) -> bool {
        !self.lv.0.is_null() && desktop::is_window(self.lv)
    }

    /// Enumerates every item with its position. Each PIDL is fetched, used and freed here: the
    /// id lists are never copied or held, so a view that changes underneath cannot leave us with
    /// a dangling pointer.
    pub fn items(&self) -> Result<Vec<DesktopItem>> {
        self.items_while(|| true)?
            .ok_or_else(|| Error::from_hresult(E_FAIL))
    }

    /// Like [items], but stops and returns `Ok(None)` when `proceed` is false. A tab switch that
    /// arrives during a census does not wait for the rest of the desktop.
    pub fn items_while(&self, mut proceed: impl FnMut() -> bool) -> Result<Option<Vec<DesktopItem>>> {
        let count = self.item_count()?.max(0);
        let mut out = Vec::with_capacity(count as usize);
        // Resolve identities from the same child PIDLs used for positions, not a second index lookup.
        let folder: IShellFolder = unsafe { self.fv.GetFolder() }?;
        for index in 0..count {
            if !proceed() {
                return Ok(None);
            }
            // SAFETY: COM call; the returned PIDL is allocated by the shell and owned below.
            let raw = unsafe { self.fv.Item(index) }?;
            // Item hands over the allocation; ChildPidl frees it exactly once.
            let pidl = ChildPidl::adopt(raw).ok_or_else(|| Error::from_hresult(E_FAIL))?;
            // SAFETY: pidl points at a live child id list owned by us.
            let position = unsafe { self.fv.GetItemPosition(pidl.as_ptr()) };
            // SAFETY: same list; the name call borrows it only for the duration.
            let parsing = unsafe { pidl_name(&folder, pidl.as_ptr()) };
            out.push(DesktopItem {
                parsing: parsing?,
                position: position?,
                index,
                pidl: Some(pidl),
            });
        }
        if self.item_count()?.max(0) != count || out.iter().map(DesktopItem::key).collect::<std::collections::HashSet<_>>().len() != out.len() {
            return Err(Error::from_hresult(E_FAIL));
        }
        Ok(Some(out))
    }

    /// Refresh a small set of positions without enumerating the entire desktop on each drag frame.
    /// A changed count or item identity replaces the snapshot before any positional write.
    pub fn refresh_positions(
        &self,
        items: &mut Vec<DesktopItem>,
        keys: &std::collections::HashSet<String>,
    ) -> Result<()> {
        if !self.refresh_cached_positions(items, keys)? {
            let fresh = self.items()?;
            if !fresh.is_empty() || items.is_empty() { *items = fresh; }
        }
        Ok(())
    }

    /// A bounded parking check must yield to the caller's census, not start another full
    /// enumeration when Explorer rebuilds or reorders its items. False requires a new census.
    pub fn refresh_cached_positions(
        &self,
        items: &mut [DesktopItem],
        keys: &std::collections::HashSet<String>,
    ) -> Result<bool> {
        let count = self.item_count()?.max(0) as usize;
        if count == 0 || count != items.len() { return Ok(false); }
        let folder: IShellFolder = unsafe { self.fv.GetFolder() }?;
        for item in items.iter_mut() {
            if !keys.contains(&item.key()) {
                continue;
            }
            // The census list is the identity: the index must still hold the same list (a
            // reorder needs a new census), and its position is read by that list. This skips
            // the name resolution the 120 ms parking check used to pay for every member.
            if let Some(pidl) = &item.pidl {
                // SAFETY: COM call; the returned list is owned and freed by the ChildPidl.
                let raw = unsafe { self.fv.Item(item.index) }?;
                let current = ChildPidl::adopt(raw).ok_or_else(|| Error::from_hresult(E_FAIL))?;
                if current.bytes() != pidl.bytes() { return Ok(false); }
                // SAFETY: the list is alive for the call.
                item.position = unsafe { self.fv.GetItemPosition(pidl.as_ptr()) }?;
                continue;
            }
            // Identity and position must come from the same PIDL, even during a reorder.
            let raw = unsafe { self.fv.Item(item.index) }?;
            let pidl = ChildPidl::adopt(raw).ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let name = unsafe { pidl_name(&folder, pidl.as_ptr()) };
            let position = unsafe { self.fv.GetItemPosition(pidl.as_ptr()) };
            if fold_key(&name?) != item.key() { return Ok(false); }
            item.position = position?;
            item.pidl = Some(pidl);
        }
        Ok(self.item_count()?.max(0) as usize == count)
    }

    /// Parsing name → position of every item, keyed by [fold_key].
    pub fn positions(&self) -> Result<HashMap<String, POINT>> {
        Ok(self
            .items()?
            .into_iter()
            .map(|item| (item.key(), item.position))
            .collect())
    }

    /// Parsing name → index and position of every item, keyed by [fold_key].
    pub fn indexed_positions(&self) -> Result<HashMap<String, (i32, POINT)>> {
        Ok(self
            .items()?
            .into_iter()
            .map(|item| (item.key(), (item.index, item.position)))
            .collect())
    }

    /// Icon spacing of the desktop grid, when the view reports it.
    pub fn spacing(&self) -> Option<POINT> {
        let mut point = POINT::default();
        // SAFETY: out-pointer to a local.
        let hr = unsafe { self.fv.GetSpacing(&mut point) };
        (hr.is_ok() && point.x > 0 && point.y > 0).then_some(point)
    }

    /// The spacing Explorer would use with no custom spacing set.
    pub fn default_spacing(&self) -> Option<POINT> {
        // SAFETY: plain COM call.
        unsafe { self.fv.GetDefaultSpacing() }.ok()
    }

    /// GetItemPosition is the image anchor; labels extend left into the rest of its cell.
    pub fn grid(&self) -> Result<pecofence_core::grid::Grid> {
        use pecofence_core::grid::{Grid, GridPoint};
        let spacing = self.spacing().ok_or_else(|| Error::from_hresult(E_FAIL))?;
        let mut mode = FVM_ICON;
        let mut size = 0;
        // SAFETY: both out-pointers reference locals for this synchronous COM call.
        unsafe {
            self.fv2.GetViewModeAndIconSize(&mut mode, &mut size).ok()?;
        }
        Ok(Grid::new(spacing.x, spacing.y)
            .with_item_offset(GridPoint::new((spacing.x - size).max(0) / 2, 0)))
    }

    /// True when Explorer's auto-arrange flag is on (GetAutoArrange reports S_OK vs S_FALSE).
    pub fn auto_arrange(&self) -> bool {
        // SAFETY: plain COM call.
        unsafe { self.fv.GetAutoArrange() == S_OK }
    }

    /// FOLDERFLAGS of the desktop folder (FWF_AUTOARRANGE, FWF_SNAPTOGRID, ...).
    pub fn folder_flags(&self) -> Option<u32> {
        // SAFETY: plain COM call.
        unsafe { self.fv2.GetCurrentFolderFlags() }.ok()
    }

    /// Writes folder flags; mask selects which bits change.
    pub fn set_folder_flags(&self, mask: u32, flags: u32) -> Result<()> {
        // SAFETY: plain COM call.
        unsafe { self.fv2.SetCurrentFolderFlags(mask, flags) }.ok()
    }

    /// Sends one batch of positions. Items in targets that are no longer in the view are reported
    /// in [PlaceReport::missing]; every written item is read back.
    pub fn place(&self, targets: &[(String, POINT)]) -> PlaceReport {
        if targets.is_empty() {
            return PlaceReport::default();
        }
        let items = match self.items() {
            Ok(items) => items,
            Err(error) => {
                return PlaceReport {
                    error: Some(error.to_string()),
                    hresult: Some(error.code().0),
                    ..Default::default()
                };
            }
        };
        self.place_from_items(targets, &items)
    }

    /// Reuses the enumeration used to plan this batch; PIDLs are still fetched and freed per write.
    pub fn place_from_items(
        &self,
        targets: &[(String, POINT)],
        items: &[DesktopItem],
    ) -> PlaceReport {
        self.place_from_items_with(targets, items, true, &|| true)
    }

    /// Recheck the planning context after resolving PIDLs, immediately before the native write.
    pub fn place_from_items_checked(
        &self,
        targets: &[(String, POINT)],
        items: &[DesktopItem],
        still_current: &dyn Fn() -> bool,
    ) -> PlaceReport {
        self.place_from_items_with(targets, items, true, still_current)
    }

    /// Same write without the per-item read-back. The drag path uses this to return to the
    /// parked point in one round trip; the next position refresh detects and repairs a refusal.
    pub fn place_from_items_fast(
        &self,
        targets: &[(String, POINT)],
        items: &[DesktopItem],
    ) -> PlaceReport {
        self.place_from_items_with(targets, items, false, &|| true)
    }

    /// Fast placement with the same last context check, still without per-item read-back.
    pub fn place_from_items_fast_checked(
        &self,
        targets: &[(String, POINT)],
        items: &[DesktopItem],
        still_current: &dyn Fn() -> bool,
    ) -> PlaceReport {
        self.place_from_items_with(targets, items, false, still_current)
    }

    fn place_from_items_with(
        &self,
        targets: &[(String, POINT)],
        items: &[DesktopItem],
        verify: bool,
        still_current: &dyn Fn() -> bool,
    ) -> PlaceReport {
        if targets.is_empty() {
            return PlaceReport::default();
        }
        let mut report = PlaceReport::default();
        let by_key: HashMap<String, (i32, String)> = items
            .iter()
            .map(|item| (item.key(), (item.index, item.parsing.clone())))
            .collect();
        let mut wanted: Vec<(i32, String, POINT)> = Vec::new();
        for (name, point) in targets {
            match by_key.get(&fold_key(name)) {
                Some((index, parsing)) => wanted.push((*index, parsing.clone(), *point)),
                None => report.missing.push(name.clone()),
            }
        }
        if wanted.is_empty() {
            return report;
        }
        // The child id lists are fetched, used for this one batch and freed again: holding them
        // across a view change would be a dangling pointer.
        let mut pidls: Vec<LPITEMIDLIST> = Vec::with_capacity(wanted.len());
        let mut points: Vec<POINT> = Vec::with_capacity(wanted.len());
        let mut written: Vec<(String, POINT)> = Vec::with_capacity(wanted.len());
        let folder: IShellFolder = match unsafe { self.fv.GetFolder() } {
            Ok(folder) => folder,
            Err(error) => { report.error = Some(error.to_string()); report.hresult = Some(error.code().0); return report; }
        };
        for (index, parsing, point) in wanted {
            // SAFETY: COM call; the allocation is freed at the end of this function.
            let Ok(pidl) = (unsafe { self.fv.Item(index) }) else {
                report.missing.push(parsing);
                continue;
            };
            if pidl.is_null() {
                report.missing.push(parsing);
                continue;
            }
            // A cached index may now belong to an unrelated icon, even at the same item count.
            let identity = unsafe { pidl_name(&folder, pidl) };
            if !identity.as_ref().is_ok_and(|name| fold_key(name) == fold_key(&parsing)) {
                unsafe { CoTaskMemFree(pidl.cast()) };
                report.error = Some("desktop item identity changed; a fresh census is required".into());
                break;
            }
            pidls.push(pidl);
            points.push(point);
            written.push((parsing, point));
        }
        report.requested = pidls.len();
        if report.error.is_none() && !pidls.is_empty() && !still_current() {
            report.error = Some("desktop coordinate frame changed; a fresh census is required".into());
        }
        if report.error.is_some() || pidls.is_empty() {
            for pidl in pidls { unsafe { CoTaskMemFree(pidl.cast()) }; }
            return report;
        }
        let refs: Vec<LPCITEMIDLIST> = pidls.iter().map(|pidl| *pidl as LPCITEMIDLIST).collect();
        // SAFETY: the PIDLs and points outlive the call; the view copies what it needs.
        let hr = unsafe {
            self.fv.SelectAndPositionItems(
                refs.len() as u32,
                refs.as_ptr(),
                points.as_ptr(),
                // SVSI_NOSTATECHANGE is a Win32 macro (not part of the generated SVSIF enum).
                SVSI_POSITIONITEM as u32 | SVSI_NOTAKEFOCUS as u32 | 0x8000_0000,
            )
        };
        if hr.is_err() {
            report.error = Some(format!("SelectAndPositionItems: {:#x}", hr.0 as u32));
            report.hresult = Some(hr.0);
        } else if verify {
            for ((parsing, wanted), pidl) in written.iter().zip(pidls.iter()) {
                // SAFETY: the PIDL is still the one this batch just wrote.
                match unsafe { self.fv.GetItemPosition(*pidl) } {
                    Ok(read_back) => report.applied.push((parsing.clone(), read_back, read_back == *wanted)),
                    Err(error) => {
                        report.error = Some(format!("GetItemPosition after write: {:#x}: {error}", error.code().0 as u32));
                        report.hresult = Some(error.code().0);
                        break;
                    }
                }
            }
        } else {
            report
                .applied
                .extend(written.iter().map(|(parsing, point)| (parsing.clone(), *point, true)));
        }
        for pidl in pidls {
            // SAFETY: each id list came from Item exactly once.
            unsafe { CoTaskMemFree(pidl.cast()) };
        }
        report
    }

    /// Gives every item named by `keys` the id list it is written with. A census already carries
    /// them; any other item is read by its index and accepted only when that list still names
    /// it, the same identity check a per-batch write makes. Returns how many were read here.
    pub fn resolve_pidls(
        &self,
        items: &mut [DesktopItem],
        keys: &std::collections::HashSet<String>,
    ) -> Result<usize> {
        let missing: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.pidl.is_none() && keys.contains(&item.key()))
            .map(|(at, _)| at)
            .collect();
        if missing.is_empty() {
            return Ok(0);
        }
        // SAFETY: plain COM call on a live interface.
        let folder: IShellFolder = unsafe { self.fv.GetFolder() }?;
        for &at in &missing {
            let item = &mut items[at];
            // SAFETY: COM call; the returned list is owned by the ChildPidl below.
            let raw = unsafe { self.fv.Item(item.index) }?;
            let pidl = ChildPidl::adopt(raw).ok_or_else(|| Error::from_hresult(E_FAIL))?;
            // SAFETY: the list is alive for the duration of the call.
            let name = unsafe { pidl_name(&folder, pidl.as_ptr()) }?;
            if fold_key(&name) != item.key() {
                return Err(Error::new(E_FAIL, "desktop item identity changed; a fresh census is required"));
            }
            item.pidl = Some(pidl);
        }
        Ok(missing.len())
    }

    /// One positional write for lists that already carry their identity: no index lookup,
    /// no name resolution, a single cross-process call. Selection and focus are unchanged.
    pub fn position_pidls(&self, targets: &[(&ChildPidl, POINT)]) -> Result<()> {
        // SVSI_NOSTATECHANGE is a Win32 macro (not part of the generated SVSIF enum).
        self.position_pidls_flags(targets, SVSI_POSITIONITEM as u32 | SVSI_NOTAKEFOCUS as u32 | 0x8000_0000)
    }

    /// [position_pidls] with explicit SVSI flags (diagnostics compare Explorer's paths).
    pub fn position_pidls_flags(&self, targets: &[(&ChildPidl, POINT)], flags: u32) -> Result<()> {
        if targets.is_empty() {
            return Ok(());
        }
        let refs: Vec<LPCITEMIDLIST> = targets.iter().map(|(pidl, _)| pidl.as_ptr()).collect();
        let points: Vec<POINT> = targets.iter().map(|(_, point)| *point).collect();
        // SAFETY: the lists and points outlive the call; the view copies what it needs.
        unsafe { self.fv.SelectAndPositionItems(refs.len() as u32, refs.as_ptr(), points.as_ptr(), flags) }.ok()
    }

    /// Whether every list-view index still holds the item its id list names. List moves address
    /// items by index, and Explorer can reorder its items (a sort) without any file change, so a
    /// burst of list moves is checked against the census first.
    pub fn list_indices_match(&self, items: &[(i32, &ChildPidl)]) -> Result<bool> {
        for (index, pidl) in items {
            // SAFETY: COM call; the returned list is owned and freed by the ChildPidl.
            let raw = unsafe { self.fv.Item(*index) }?;
            let Some(current) = ChildPidl::adopt(raw) else { return Ok(false) };
            if current.bytes() != pidl.bytes() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Moves icons through the list view itself: posted LVM_SETITEMPOSITION, the point packed
    /// in lParam so nothing is marshalled. Explorer shows a list move on its next paint, while
    /// an IFolderView write stays off screen until ~250 ms after the last write (measured on
    /// Windows 11 build 26340), so scroll frames use this and commit through IFolderView once
    /// the motion is over. False when a point does not fit in 16 bits or a post failed.
    pub fn post_list_positions(&self, targets: &[(i32, POINT)]) -> bool {
        post_list_positions(self.lv, targets)
    }

    /// Bounded wait for the list view to paint what is invalid now: after posted list moves,
    /// the paint of that frame.
    pub fn paint_within(&self, wait_ms: u32) -> bool {
        crate::listview_redraw::paint_within(self.lv, wait_ms)
    }

    /// IFolderView::SelectItem by view index (diagnostics; the index must come from a census).
    pub fn select_index(&self, index: i32, flags: u32) -> Result<()> {
        // SAFETY: plain COM call.
        unsafe { self.fv.SelectItem(index, flags) }.ok()
    }

    /// Where Explorer has each listed icon now. A list that names no current icon fails, so
    /// this also proves that the id lists used for a burst of writes still found their icons.
    pub fn pidl_positions(&self, pidls: &[&ChildPidl]) -> Result<Vec<POINT>> {
        pidls
            .iter()
            // SAFETY: the list is alive for the duration of the call.
            .map(|pidl| unsafe { self.fv.GetItemPosition(pidl.as_ptr()) })
            .collect()
    }

    /// Bounded paint of several fence rectangles at once, for animation frames: one WM_PAINT
    /// covers every invalidated rectangle, and a busy Explorer costs at most `wait_ms`.
    pub fn repaint_regions_within(&self, screens: &[pecofence_core::grid::GridRect], wait_ms: u32) -> bool {
        let origin = self.client_to_screen(POINT::default());
        let regions: Vec<RECT> = screens
            .iter()
            .map(|screen| RECT {
                left: screen.left - origin.x,
                top: screen.top - origin.y,
                right: screen.right - origin.x,
                bottom: screen.bottom - origin.y,
            })
            .collect();
        crate::listview_redraw::repaint_regions_within(self.lv, &regions, wait_ms)
    }

    /// Only deselect selected parking targets, using the pass's existing item indices.
    pub fn deselect_items(&self, items: &[DesktopItem], keys: &std::collections::HashSet<String>) {
        if keys.is_empty() {
            return;
        }
        let selected: std::collections::HashSet<_> = self
            .selected_names()
            .unwrap_or_default()
            .iter()
            .map(|name| fold_key(name))
            .collect();
        for item in items {
            let key = item.key();
            if keys.contains(&key) && selected.contains(&key) {
                // SAFETY: this index comes from the same short-lived placement snapshot.
                let _ = unsafe {
                    self.fv
                        .SelectItem(item.index, SVSI_DESELECT as u32 | SVSI_NOTAKEFOCUS as u32)
                };
            }
        }
        // A deselected item can still be the focus/Shift-selection anchor. Move that anchor
        // before parking it, or Explorer may scroll it back into view on the next desktop click.
        if self
            .focused_index()
            .and_then(|index| items.iter().find(|i| i.index == index))
            .is_some_and(|item| keys.contains(&item.key()))
        {
            let screen = virtual_screen();
            let visible: Vec<_> = items
                .iter()
                .filter(|item| {
                    let point = self.client_to_screen(item.position);
                    !keys.contains(&item.key())
                        && point.x >= screen.left
                        && point.x < screen.right
                        && point.y >= screen.top
                        && point.y < screen.bottom
                })
                .collect();
            if let Some(item) = visible
                .iter()
                .find(|item| selected.contains(&item.key()))
                .or_else(|| visible.first())
            {
                let flags = SVSI_FOCUSED as u32
                    | SVSI_NOTAKEFOCUS as u32
                    | if selected.contains(&item.key()) {
                        SVSI_SELECT as u32
                    } else {
                        SVSI_DESELECT as u32
                    };
                // SAFETY: focus a visible item without activating Explorer or changing its selection.
                let _ = unsafe { self.fv.SelectItem(item.index, flags) };
            }
        }
    }

    /// Selects or deselects one item by parsing name. Returns false when it is not in the view.
    pub fn set_selected(&self, parsing: &str, selected: bool) -> bool {
        let Ok(items) = self.items() else {
            return false;
        };
        let key = fold_key(parsing);
        let Some(item) = items.iter().find(|item| item.key() == key) else {
            return false;
        };
        let flags = if selected { SVSI_SELECT } else { SVSI_DESELECT };
        // SAFETY: plain COM call with an index the snapshot just returned.
        unsafe { self.fv.SelectItem(item.index, flags as u32) }.is_ok()
    }

    /// Clears the selection (plan §9.4: a parked item must not stay selected).
    pub fn deselect_all(&self) {
        let Ok(items) = self.items() else {
            return;
        };
        for item in items {
            // SAFETY: plain COM call per snapshot index; a stale index is harmless.
            let _ = unsafe { self.fv.SelectItem(item.index, SVSI_DESELECT as u32) };
        }
    }

    /// List-view client point → virtual-screen point.
    pub fn client_to_screen(&self, mut point: POINT) -> POINT {
        // SAFETY: out-pointer to a local; cross-process window geometry queries are allowed.
        unsafe {
            let _ = ClientToScreen(self.lv, &mut point);
        }
        point
    }

    /// Virtual-screen point → list-view client point.
    pub fn screen_to_client(&self, mut point: POINT) -> POINT {
        // SAFETY: out-pointer to a local.
        unsafe {
            let _ = ScreenToClient(self.lv, &mut point);
        }
        point
    }

    /// Repaints the entire desktop list-view surface so ghost icons left anywhere across the
    /// desktop after clamping/parking repairs are erased immediately.
    pub fn invalidate_all(&self) {
        // SAFETY: InvalidateRect on Explorer's list view; null rect invalidates the full client area.
        unsafe {
            let _ = InvalidateRect(Some(self.lv), None, true);
        }
    }

    /// Repaint the band where Explorer clamps off-screen icons: the rightmost three cells,
    /// full height. Call after a park write so a frame that already drew them is discarded.
    pub fn invalidate_clamp_band(&self) {
        let spacing = self.spacing().unwrap_or(POINT { x: 104, y: 109 });
        let list = self.list_rect();
        let width = (list.right - list.left).max(0);
        let height = (list.bottom - list.top).max(0);
        let band = spacing.x.saturating_mul(3).clamp(64, width.max(64));
        let rect = RECT {
            left: width.saturating_sub(band),
            top: 0,
            right: width,
            bottom: height,
        };
        // SAFETY: InvalidateRect on Explorer's list view. The rectangle is in client coordinates.
        unsafe {
            let _ = InvalidateRect(Some(self.lv), Some(&rect), true);
        }
    }

    /// The list view's rectangle in virtual-screen coordinates.
    pub fn list_rect(&self) -> RECT {
        let mut rect = RECT::default();
        // SAFETY: out-pointer to a local.
        unsafe {
            let _ = GetWindowRect(self.lv, &mut rect);
        }
        rect
    }

    /// Every parsing name in view order (diagnostics and probes).
    pub fn names(&self) -> Vec<String> {
        self.item_names().unwrap_or_default()
    }

    /// The monitor containing a screen point, for parking-slot bookkeeping.
    pub fn monitor_at(&self, point: POINT) -> Option<monitors::MonitorInfo> {
        let handle = monitors::monitor_from_point(point.x, point.y);
        (!handle.0.is_null())
            .then(|| monitors::query(handle))
            .flatten()
    }

    fn item_names(&self) -> Result<Vec<String>> {
        let count = self.item_count()?.max(0);
        let mut names = Vec::with_capacity(count as usize);
        for index in 0..count {
            // SAFETY: plain COM call.
            names.push(unsafe { self.item_name(index) }.unwrap_or_default());
        }
        Ok(names)
    }

    unsafe fn item_name(&self, index: i32) -> Result<String> {
        // SAFETY: the caller keeps the view alive across the call.
        let item: IShellItem = unsafe { self.fv2.GetItem(index) }?;
        // SAFETY: GetDisplayName returns a CoTaskMem string, released right after the copy.
        unsafe {
            let name = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?;
            let text = name.to_string();
            CoTaskMemFree(name.0.cast());
            Ok(text?)
        }
    }
}

/// HWND-only icon presentation, shared by the COM view and the UI's refresh guard.
/// These functions do not acquire a shell apartment or wait for a desktop census.
pub fn hide_list_icons(list: HWND) -> bool { IconLayer(list).hide_icons() }

pub fn show_list_icons(list: HWND) { IconLayer(list).show_icons(); }

pub fn list_icons_veiled(list: HWND) -> bool { IconLayer(list).icons_veiled() }

struct IconLayer(HWND);

impl IconLayer {
    pub fn show_list(&self, visible: bool) {
        // SAFETY: ShowWindow on Explorer's list HWND; this does not change SSF_HIDEICONS.
        unsafe {
            let _ = ShowWindow(self.0, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    /// Quick hide. On a layered DefView (Windows 11) the icons are veiled rather than hidden:
    /// DefView's alpha drops to `VEIL_ALPHA` and the list gets WS_DISABLED, so a click reaches
    /// DefView exactly as while the list is hidden. The list stays shown and keeps painting, so
    /// showing it again is one composition frame (measured 7-12 ms) instead of the ~285 ms
    /// Explorer takes to present a list that was hidden. Elsewhere, or when a change does not
    /// stick, the list is hidden as before. Returns true when veiled.
    pub fn hide_icons(&self) -> bool {
        // Disabled before it turns invisible: an invisible icon is never clickable.
        if self.def_view_alpha().is_some() && self.set_list_disabled(true) && self.set_def_view_alpha(VEIL_ALPHA) {
            return true;
        }
        self.show_list(false);
        self.set_list_disabled(false);
        false
    }

    /// Undoes either form of quick hide; idempotent, so recovery can call it after a crash left
    /// the veil on. The alpha goes back to 255 only while it is still the veil's.
    pub fn show_icons(&self) {
        // Visible before it is enabled, for the same reason as in `hide_icons`.
        if self.def_view_alpha().is_some_and(|alpha| alpha <= VEIL_ALPHA) {
            self.set_def_view_alpha(255);
        }
        self.set_list_disabled(false);
        if !self.list_shown() && !crate::shell_icons::desktop_icons_hidden() {
            self.show_list(true);
        }
    }

    /// The icons are veiled by `hide_icons`.
    pub fn icons_veiled(&self) -> bool {
        self.list_disabled() && self.def_view_alpha().is_some_and(|alpha| alpha <= VEIL_ALPHA)
    }

    /// While quick hide is on: Explorer took the veil off (reset DefView's alpha, enabled the
    /// list), so the icons can be seen or clicked again. Always false where nothing can veil
    /// them; there quick hide keeps the list hidden, as before.
    pub fn icons_exposed(&self) -> bool {
        let Some(alpha) = self.def_view_alpha() else { return false };
        // SAFETY: plain window query.
        let visible = unsafe { IsWindowVisible(self.0).as_bool() };
        visible && !(self.list_disabled() && alpha <= VEIL_ALPHA)
    }

    fn def_view(&self) -> HWND {
        // SAFETY: plain window query.
        unsafe { GetParent(self.0) }
    }

    /// DefView's constant alpha when it can veil the icons (see `veil_alpha`).
    fn def_view_alpha(&self) -> Option<u8> {
        let def = self.def_view();
        if def.0.is_null() {
            return None;
        }
        let (mut key, mut alpha, mut flags) = (0u32, 0u8, 0u32);
        // SAFETY: plain window queries; the out-pointers reference locals for the call.
        let (ex_style, read) = unsafe {
            (
                GetWindowLongPtrW(def, GWL_EXSTYLE),
                windows_sys::Win32::UI::WindowsAndMessaging::GetLayeredWindowAttributes(def.0, &mut key, &mut alpha, &mut flags) != 0,
            )
        };
        veil_alpha(ex_style, read.then_some((alpha, flags)))
    }

    fn set_def_view_alpha(&self, alpha: u8) -> bool {
        // SAFETY: sets the constant alpha of Explorer's layered DefView; no pointer is passed.
        unsafe { SetLayeredWindowAttributes(self.def_view(), COLORREF(0), alpha, LWA_ALPHA as u32).as_bool() }
    }

    fn list_style(&self) -> isize {
        // SAFETY: plain window query.
        unsafe { GetWindowLongPtrW(self.0, GWL_STYLE) }
    }

    fn list_shown(&self) -> bool {
        self.list_style() & WS_VISIBLE as isize != 0
    }

    fn list_disabled(&self) -> bool {
        self.list_style() & LIST_DISABLED != 0
    }

    /// Sets or clears the WS_DISABLED style bit alone, which makes hit-testing skip the list.
    /// EnableWindow would also send WM_ENABLE, on which the list paints its background grey
    /// (measured over the whole desktop) and needs a paint to take it back.
    fn set_list_disabled(&self, disabled: bool) -> bool {
        let style = self.list_style();
        let wanted = if disabled { style | LIST_DISABLED } else { style & !LIST_DISABLED };
        if wanted != style {
            // SAFETY: changes one style bit of Explorer's list window; no pointer is passed.
            unsafe { SetWindowLongPtrW(self.0, GWL_STYLE, wanted) };
        }
        self.list_disabled() == disabled
    }

}

/// The parsing identity of this exact child PIDL in the desktop folder.
unsafe fn pidl_name(folder: &IShellFolder, pidl: LPCITEMIDLIST) -> Result<String> {
    let item: IShellItem = unsafe { SHCreateItemWithParent(None, folder, pidl) }?;
    let name = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }?;
    let text = unsafe { name.to_string() };
    unsafe { CoTaskMemFree(name.0.cast()) };
    Ok(text?)
}

/// The virtual screen rectangle, in virtual-screen pixels.
pub fn virtual_screen() -> RECT {
    // SAFETY: plain FFI calls.
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        RECT {
            left: x,
            top: y,
            right: x.saturating_add(w),
            bottom: y.saturating_add(h),
        }
    }
}

/// A `VT_I4` VARIANT, built field by field: the generated VARIANT nests a `ManuallyDrop`, so a
/// plain assignment through the union does not compile.
fn variant_i4(value: i32) -> VARIANT {
    let inner = VARIANT_0_0 {
        vt: VARTYPE(3), // VT_I4
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 { lVal: value },
    };
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: core::mem::ManuallyDrop::new(inner),
        },
    }
}

/// DefView's constant alpha while quick hide veils the icons. Not 0: a layered window at alpha 0
/// is skipped by hit-testing, so clicks would reach Progman instead of DefView, which owns the
/// desktop's background menu and drop target. Nothing of the icons shows at 1/255.
const VEIL_ALPHA: u8 = 1;

const LIST_DISABLED: isize = windows_sys::Win32::UI::WindowsAndMessaging::WS_DISABLED as isize;

/// The alpha a quick-hide veil can work with: DefView is layered and blends with a plain
/// constant alpha (no colour key, no per-pixel surface). `attributes` is what
/// GetLayeredWindowAttributes read (alpha, flags), None when it failed.
fn veil_alpha(ex_style: isize, attributes: Option<(u8, u32)>) -> Option<u8> {
    if ex_style & WS_EX_LAYERED as isize == 0 {
        return None;
    }
    attributes.filter(|&(_, flags)| flags == LWA_ALPHA as u32).map(|(alpha, _)| alpha)
}

/// The live desktop icon list, found without a COM view. Used by the redraw guard and by the
/// watchdog, which must be able to re-enable painting without opening an apartment.
pub fn desktop_list_view() -> Option<HWND> {
    desktop::resolve_icon_host(desktop::detect_generation())
        .and_then(|host| find_list_view(host.def_view))
}

/// Asks Explorer to open the desktop's own background menu at a screen point.
pub fn show_background_context_menu(x: i32, y: i32) {
    let Some(host) = desktop::resolve_icon_host(desktop::detect_generation()) else {
        return;
    };
    let (Some(list), Some(point)) = (find_list_view(host.def_view), pack_point(POINT { x, y }))
    else {
        return;
    };
    // Post instead of sending so Explorer owns the menu loop and Dock stays responsive.
    crate::window::post_message(host.def_view, WM_CONTEXTMENU as u32, list.0 as usize, point);
}

fn find_list_view(def_view: HWND) -> Option<HWND> {
    if def_view.0.is_null() {
        return None;
    }
    let class = crate::wide::to_wide("SysListView32");
    // SAFETY: the class name outlives the call.
    let list = unsafe {
        FindWindowExW(
            Some(def_view),
            None,
            windows_core::PCWSTR(class.as_ptr()),
            windows_core::PCWSTR::null(),
        )
    };
    (!list.0.is_null()).then_some(list)
}

#[cfg(test)]
mod list_tests {
    use super::*;

    #[test]
    fn list_points_pack_like_makelparam_and_reject_what_does_not_fit() {
        let unpack = |l: isize| ((l as u32 & 0xFFFF) as u16 as i16, ((l as u32) >> 16) as u16 as i16);
        for (x, y) in [(0, 0), (2290, 380), (-1900, 109), (5000, -300), (32767, -32768)] {
            assert_eq!(unpack(pack_point(POINT { x, y }).unwrap()), (x as i16, y as i16));
        }
        assert!(pack_point(POINT { x: 40000, y: 0 }).is_none());
        assert!(pack_point(POINT { x: 0, y: -40000 }).is_none());
    }

    #[test]
    fn an_id_list_ends_at_its_first_zero_size() {
        // Two SHITEMIDs (sizes 5 and 4) and the two-byte terminator.
        let list: [u8; 11] = [5, 0, 1, 2, 3, 4, 0, 9, 9, 0, 0];
        assert_eq!(unsafe { id_list_len(list.as_ptr()) }, 9);
        assert_eq!(unsafe { id_list_len([0u8, 0].as_ptr()) }, 0);
    }

    #[test]
    fn only_a_layered_def_view_with_a_plain_constant_alpha_can_veil_the_icons() {
        let layered = WS_EX_LAYERED as isize | 0x0800_0000;
        assert_eq!(veil_alpha(layered, Some((255, LWA_ALPHA as u32))), Some(255));
        assert_eq!(veil_alpha(layered, Some((VEIL_ALPHA, LWA_ALPHA as u32))), Some(VEIL_ALPHA));
        // Not layered (older builds), a colour key, or an UpdateLayeredWindow surface.
        assert_eq!(veil_alpha(0x0800_0000, Some((255, LWA_ALPHA as u32))), None);
        assert_eq!(veil_alpha(layered, Some((255, (LWA_ALPHA | LWA_COLORKEY) as u32))), None);
        assert_eq!(veil_alpha(layered, None), None);
    }
}

#[cfg(test)]
mod connection_tests {
    use super::connection_lost;

    #[test]
    fn ole_busy_and_rejected_calls_do_not_invalidate_the_desktop_connection() {
        for code in [0x8001_0001u32, 0x8001_0109, 0x8001_010a, 0x8001_010b, 0x8001_010d, 0x8000_4005] {
            assert!(!connection_lost(code as i32));
        }
        for code in [0x8001_0006u32, 0x8001_0007, 0x8001_0012, 0x8001_0108, 0x8007_06ba] {
            assert!(connection_lost(code as i32));
        }
    }
}
