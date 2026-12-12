//! Lightweight fixed-drive storage reader using native Win32 APIs (`GetLogicalDrives`,
//! `GetDriveTypeW`, `GetDiskFreeSpaceExW`, `GetVolumeInformationW`). Zero subprocesses.

use crate::wide::{from_wide, to_wide};

const DRIVE_FIXED: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveSpace {
    pub letter: char,
    pub label: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_percent: u8,
}

/// Computes used bytes and rounded `0..=100` usage percentage safely without overflow.
pub fn compute_usage(total_bytes: u64, free_bytes: u64) -> (u64, u8) {
    if total_bytes == 0 {
        return (0, 0);
    }
    let free = free_bytes.min(total_bytes);
    let used = total_bytes - free;
    let pct = ((used as f64 / total_bytes as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;
    (used, pct)
}

/// Formats byte counts concisely for desktop widget cards (`128 GB`, `1.8 TB`, `640 MB`).
pub fn format_capacity(bytes: u64) -> String {
    const MIB: f64 = (1u64 << 20) as f64;
    const GIB: f64 = (1u64 << 30) as f64;
    const TIB: f64 = (1u64 << 40) as f64;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.1} TB", b / TIB)
    } else if b >= 100.0 * GIB {
        format!("{:.0} GB", b / GIB)
    } else if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else {
        format!("{:.0} MB", (b / MIB).max(0.0))
    }
}

/// Enumerates present fixed local drives (`C:`, `D:`, ...). Never touches optical, network,
/// or removable drives so querying never stalls on sleeping media or disconnected shares.
pub fn read_fixed_drives() -> Vec<DriveSpace> {
    windows_core::link!("kernel32.dll" "system" fn GetLogicalDrives() -> u32);
    windows_core::link!("kernel32.dll" "system" fn GetDriveTypeW(root: *const u16) -> u32);
    windows_core::link!("kernel32.dll" "system" fn GetDiskFreeSpaceExW(
        dir: *const u16,
        free_avail: *mut u64,
        total: *mut u64,
        total_free: *mut u64,
    ) -> i32);
    windows_core::link!("kernel32.dll" "system" fn GetVolumeInformationW(
        root: *const u16,
        vol_name: *mut u16,
        vol_name_len: u32,
        serial: *mut u32,
        max_comp: *mut u32,
        flags: *mut u32,
        fs_name: *mut u16,
        fs_name_len: u32,
    ) -> i32);

    // SAFETY: pure Win32 bitmask query with no pointers.
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root = to_wide(&format!("{letter}:\\"));
        // SAFETY: NUL-terminated UTF-16 drive root string.
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
            continue;
        }
        let mut avail = 0u64;
        let mut total = 0u64;
        let mut free = 0u64;
        // SAFETY: valid NUL-terminated root path and writable stack out-pointers.
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free) } == 0
            || total == 0
        {
            continue;
        }
        let mut label_buf = [0u16; 64];
        // SAFETY: bounded writable UTF-16 buffer; optional out-pointers may be null.
        let label = if unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                label_buf.as_mut_ptr(),
                label_buf.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            from_wide(&label_buf).trim().to_string()
        } else {
            String::new()
        };
        let (used_bytes, used_percent) = compute_usage(total, avail);
        drives.push(DriveSpace {
            letter,
            label,
            used_bytes,
            total_bytes: total,
            free_bytes: avail,
            used_percent,
        });
    }
    drives
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_and_capacity_formatting_handles_edges() {
        assert_eq!(compute_usage(0, 0), (0, 0));
        assert_eq!(compute_usage(1000, 1500), (0, 0));
        assert_eq!(compute_usage(1000, 250), (750, 75));
        assert_eq!(format_capacity(512 * (1 << 20)), "512 MB");
        assert_eq!(format_capacity(42 * (1 << 30)), "42.0 GB");
        assert_eq!(format_capacity(512 * (1 << 30)), "512 GB");
        assert_eq!(format_capacity(2 * (1 << 40)), "2.0 TB");
    }

    #[test]
    fn reads_at_least_one_fixed_drive_on_windows() {
        let drives = read_fixed_drives();
        assert!(!drives.is_empty(), "expected at least one fixed local drive");
        assert!(drives.iter().all(|d| d.total_bytes > 0 && d.used_percent <= 100));
    }
}
