//! Item identity: the parsing name the ledger keys on, and the file id used to recognize a
//! rename that happened while ClearDesk was not running (plan §7.1).

use crate::bindings::*;
use crate::wide::to_wide;
use windows_core::PCWSTR;

/// Volume serial number and FILE_ID_128 of a file or folder. Opened with no access rights and
/// FILE_FLAG_BACKUP_SEMANTICS, so read-only files and directories both work and nothing is
/// locked for other programs.
pub fn file_id(path: &str) -> Option<(u64, [u8; 16])> {
    let wide = to_wide(path);
    // SAFETY: the name outlives the call; the handle is closed below.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE) as u32,
            None,
            OPEN_EXISTING as u32,
            FILE_FLAG_BACKUP_SEMANTICS as u32,
            None,
        )
    };
    if handle.0.is_null() || handle.0 as isize == -1 {
        return None;
    }
    let mut info = FILE_ID_INFO::default();
    // SAFETY: out-pointer to a correctly sized local.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .as_bool();
    // SAFETY: balances the CreateFileW above; the identity was copied out already.
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.then(|| (info.VolumeSerialNumber, info.FileId.Identifier))
}

/// True for a shell namespace item (Recycle Bin, This PC, ...): it has no file behind it, so
/// rename, location and portal commands do not apply (plan §8.6).
pub fn is_namespace(parsing: &str) -> bool {
    parsing.starts_with("::{")
}

/// The file-system path of a parsing name, when it names one.
pub fn path_of(parsing: &str) -> Option<&str> {
    (!is_namespace(parsing)).then_some(parsing)
}
