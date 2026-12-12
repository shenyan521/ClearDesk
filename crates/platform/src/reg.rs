//! Shared `RegGetValueW` helpers for reading HKCU / HKLM registry values.

use crate::bindings::{HKEY, RegGetValueW};
use crate::wide::{from_wide, to_wide};
use windows_core::PCWSTR;

pub const RRF_RT_REG_SZ: u32 = 0x0000_0002;
pub const RRF_RT_REG_BINARY: u32 = 0x0000_0008;
pub const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

/// Reads a registry value into a caller-provided fixed buffer (returns true on exact-size match).
pub fn read_fixed<const N: usize>(
    root: HKEY,
    subkey: PCWSTR,
    value: PCWSTR,
    flags: u32,
    out: &mut [u8; N],
) -> bool {
    let mut size = N as u32;
    // SAFETY: `subkey` and `value` are NUL-terminated; `out` is `N` writable bytes.
    let status = unsafe {
        RegGetValueW(
            root,
            subkey,
            value,
            flags,
            None,
            Some(out.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    status.0 == 0 && size == N as u32
}

/// Reads a `REG_DWORD` value from `root\subkey\value`.
pub fn read_dword(root: HKEY, subkey: &str, value: &str) -> Option<u32> {
    let subkey = to_wide(subkey);
    let value = to_wide(value);
    let mut raw = [0u8; 4];
    read_fixed(
        root,
        PCWSTR(subkey.as_ptr()),
        PCWSTR(value.as_ptr()),
        RRF_RT_REG_DWORD,
        &mut raw,
    )
    .then(|| u32::from_le_bytes(raw))
}

/// Reads a `REG_SZ` (or `RRF_RT_REG_SZ`) string value from `root\subkey\value`.
pub fn read_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let subkey = to_wide(subkey);
    let value = to_wide(value);
    let mut bytes = 0u32;
    // SAFETY: size probe followed by buffer read; strings outlive both calls.
    unsafe {
        let status = RegGetValueW(
            root,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        );
        if status.0 != 0 || bytes < 2 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let status = RegGetValueW(
            root,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        );
        (status.0 == 0).then(|| from_wide(&buf))
    }
}
