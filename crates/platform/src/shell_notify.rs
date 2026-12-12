//! Shell change notifications (`SHChangeNotifyRegister`): the channel Explorer's own views use
//! to learn that the Recycle Bin filled up or emptied, or that a desktop namespace item was
//! added or removed. Folder watchers see neither.

use crate::bindings::*;
use crate::wide::to_wide;
use windows_core::{Error, HRESULT, PCWSTR, Result};

const E_FAIL: HRESULT = HRESULT(0x8000_4005_u32 as i32);

/// A live registration; dropping it deregisters.
pub struct ShellChangeWatch {
    id: u32,
}

impl ShellChangeWatch {
    /// Makes the shell post `message` to `hwnd` for changes under the Recycle Bin (files
    /// recycled from anywhere, the bin emptied), the desktop namespace root, and the user/public
    /// desktop folders (so installer `SHChangeNotify` calls targeting a concrete desktop path are
    /// never missed). `wparam`/`lparam` of each message must be handed to [`ShellChangeWatch::release`].
    pub fn register_desktop(hwnd: HWND, message: u32) -> Result<Self> {
        let bin_pidl = parse_pidl(&format!("::{}", crate::shell::RECYCLE_BIN_CLSID))?;
        let mut owned_pidls: Vec<LPITEMIDLIST> = vec![bin_pidl];
        // The desktop root is the empty id list (a single zero `cb`).
        let root: [u16; 1] = [0];
        let mut entries = vec![
            SHChangeNotifyEntry {
                pidl: bin_pidl as LPCITEMIDLIST,
                fRecursive: true.into(),
            },
            SHChangeNotifyEntry {
                pidl: root.as_ptr().cast(),
                fRecursive: false.into(),
            },
        ];
        for dir in [crate::shell::user_desktop(), crate::shell::public_desktop()]
            .into_iter()
            .flatten()
        {
            if let Ok(pidl) = parse_pidl(&dir.to_string_lossy()) {
                owned_pidls.push(pidl);
                entries.push(SHChangeNotifyEntry {
                    pidl: pidl as LPCITEMIDLIST,
                    fRecursive: false.into(),
                });
            }
        }
        let events = SHCNE_UPDATEDIR
            | SHCNE_UPDATEITEM
            | SHCNE_UPDATEIMAGE
            | SHCNE_CREATE
            | SHCNE_DELETE
            | SHCNE_MKDIR
            | SHCNE_RMDIR
            | SHCNE_RENAMEITEM
            | SHCNE_RENAMEFOLDER
            | SHCNE_ATTRIBUTES
            | SHCNE_ASSOCCHANGED;
        // SAFETY: `entries` and the id lists they point to outlive the call (the shell copies
        // them); `hwnd` is a live window on this thread.
        let id = unsafe {
            SHChangeNotifyRegister(
                hwnd,
                SHCNRF_ShellLevel | SHCNRF_NewDelivery,
                events,
                message,
                entries.len() as i32,
                entries.as_ptr(),
            )
        };
        for pidl in owned_pidls {
            // SAFETY: every id list came from SHParseDisplayName.
            unsafe { ILFree(Some(pidl)) };
        }
        if id == 0 {
            return Err(Error::from_hresult(E_FAIL));
        }
        Ok(Self { id })
    }

    /// Frees the shared memory behind one delivered message (`SHCNRF_NewDelivery`) and returns
    /// its `SHCNE_*` event mask (0 when unavailable).
    pub fn release(wparam: usize, lparam: isize) -> u32 {
        let handle = HANDLE(wparam as *mut core::ffi::c_void);
        let mut pidls: *mut LPITEMIDLIST = std::ptr::null_mut();
        let mut event: i32 = 0;
        // SAFETY: `wparam`/`lparam` are the handle and process id the shell posted; the lock
        // is released right away.
        unsafe {
            let lock = SHChangeNotification_Lock(handle, lparam as u32, &mut pidls, Some(&mut event));
            if !lock.0.is_null() {
                let _ = SHChangeNotification_Unlock(lock);
                return event as u32;
            }
        }
        0
    }

    /// True when the shell notice indicates a desktop directory/view refresh, file-association
    /// rebuild, or shell image-list refresh, all of which can cause Explorer to re-layout and
    /// expose parked icons immediately.
    pub fn is_view_refresh_event(event: u32) -> bool {
        event & (SHCNE_UPDATEDIR | SHCNE_ASSOCCHANGED | SHCNE_UPDATEIMAGE) as u32 != 0
    }

    /// True when the shell notice reports an item/folder creation, deletion, or rename under the
    /// desktop namespace (for example a software installer adding a `.lnk` shortcut).
    pub fn is_desktop_mutation_event(event: u32) -> bool {
        event
            & (SHCNE_CREATE
                | SHCNE_MKDIR
                | SHCNE_DELETE
                | SHCNE_RMDIR
                | SHCNE_RENAMEITEM
                | SHCNE_RENAMEFOLDER) as u32
            != 0
    }
}

fn parse_pidl(display: &str) -> Result<LPITEMIDLIST> {
    let wide = to_wide(display);
    let mut pidl: LPITEMIDLIST = std::ptr::null_mut();
    // SAFETY: `wide` outlives the call; caller frees `pidl` with `ILFree`.
    let hr = unsafe {
        SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, SFGAOF(0), None)
    };
    if hr.is_err() {
        return Err(Error::from_hresult(hr));
    }
    if pidl.is_null() {
        return Err(Error::from_hresult(E_FAIL));
    }
    Ok(pidl)
}

impl Drop for ShellChangeWatch {
    fn drop(&mut self) {
        // SAFETY: `id` came from SHChangeNotifyRegister and is deregistered once.
        unsafe {
            let _ = SHChangeNotifyDeregister(self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_shell_refresh_and_mutation_events() {
        assert!(ShellChangeWatch::is_view_refresh_event(SHCNE_UPDATEDIR as u32));
        assert!(ShellChangeWatch::is_view_refresh_event(SHCNE_ASSOCCHANGED as u32));
        assert!(ShellChangeWatch::is_view_refresh_event(SHCNE_UPDATEIMAGE as u32));
        assert!(!ShellChangeWatch::is_view_refresh_event(SHCNE_CREATE as u32));
        assert!(!ShellChangeWatch::is_view_refresh_event(SHCNE_UPDATEITEM as u32));
        assert!(!ShellChangeWatch::is_view_refresh_event(0));

        for ev in [
            SHCNE_CREATE,
            SHCNE_MKDIR,
            SHCNE_DELETE,
            SHCNE_RMDIR,
            SHCNE_RENAMEITEM,
            SHCNE_RENAMEFOLDER,
        ] {
            assert!(ShellChangeWatch::is_desktop_mutation_event(ev as u32));
        }
        assert!(!ShellChangeWatch::is_desktop_mutation_event(SHCNE_UPDATEDIR as u32));
        assert!(!ShellChangeWatch::is_desktop_mutation_event(SHCNE_UPDATEITEM as u32));
        assert!(!ShellChangeWatch::is_desktop_mutation_event(SHCNE_ATTRIBUTES as u32));
        assert!(!ShellChangeWatch::is_desktop_mutation_event(0));
    }
}
