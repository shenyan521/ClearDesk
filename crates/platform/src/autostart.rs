//! Run-at-logon via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use crate::bindings::*;
use crate::wide::{from_wide, to_wide};
use windows_core::{Error, PCWSTR, PWSTR, Result};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_RUN_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

#[derive(Debug, Default, PartialEq)]
struct StartupActions {
    register_current: bool,
    remove_current: bool,
    remove_legacy: bool,
}

/// `current_is_this_exe`: `None` when nothing is registered, `Some(true)` when the entry
/// already launches this executable, `Some(false)` when it launches another copy (an older
/// release in a different folder, or a deleted one).
fn startup_actions(
    wanted: bool,
    development: bool,
    current_is_this_exe: Option<bool>,
    legacy: bool,
) -> StartupActions {
    if development {
        return StartupActions::default();
    }
    StartupActions {
        register_current: wanted && current_is_this_exe != Some(true),
        remove_current: !wanted && current_is_this_exe.is_some(),
        remove_legacy: legacy,
    }
}

/// The release that is running owns login startup: an entry pointing at another copy (an
/// older version left in Downloads, a moved folder) is re-pointed here, so upgrading by
/// unzipping a new build and launching it is enough. Also adopts the previous product
/// name's entry and removes it only after the new one is written.
pub fn reconcile_product(wanted: bool, development: bool) -> Result<()> {
    use pecofence_core::brand::NAME;
    if crate::process::is_packaged() {
        return Ok(());
    }
    let current = registered_path(NAME);
    let actions = startup_actions(
        wanted,
        development,
        current
            .as_deref()
            .map(|path| same_executable(path, &exe_path())),
        false, // ClearDesk does not adopt another product's Run entry.
    );
    if actions.register_current {
        write_run_entry(NAME, true)?;
    }
    if actions.remove_current {
        write_run_entry(NAME, false)?;
    }
    // No legacy product startup entries are read or removed.
    Ok(())
}

/// Explicit settings changes address both names, avoiding duplicate login launches.
/// Store (MSIX) installs leave the registry alone: the package startup task owns autostart.
pub fn set_product_enabled(enabled: bool) -> Result<()> {
    use pecofence_core::brand::NAME;
    if crate::process::is_packaged() {
        return Ok(());
    }
    set_enabled(NAME, enabled)?;
    Ok(())
}

fn same_executable(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.eq_ignore_ascii_case(b),
    }
}

/// Full path of the running executable.
pub fn exe_path() -> String {
    let mut buf = [0u16; 1024];
    // SAFETY: buffer length passed.
    let n = unsafe { GetModuleFileNameW(None, PWSTR(buf.as_mut_ptr()), buf.len() as u32) };
    from_wide(&buf[..n as usize])
}

fn open_hkcu_key(subkey: &str, access: u32) -> Result<HKEY> {
    let key = to_wide(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: out-pointer to a local; the key is closed by the caller.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            None,
            PCWSTR::null(),
            0,
            ACCESS_MASK(access),
            None,
            &mut hkey,
            None,
        )
    };
    if status.0 != 0 {
        return Err(win32_error(status.0 as u32));
    }
    Ok(hkey)
}

fn open_run_key() -> Result<HKEY> {
    open_hkcu_key(RUN_KEY, (KEY_SET_VALUE | KEY_QUERY_VALUE) as u32)
}

fn is_approved_marker(buf: &[u8; 12]) -> bool {
    (buf[0] & 1) == 0
}

/// Checks Windows' `StartupApproved\Run` override (Task Manager / Settings → Startup Apps).
/// A 12-byte binary value whose first byte has bit 0 set (`0x03`, `0x05`, ...) means Windows
/// will silently block the `Run` entry at logon even though it exists in `Run`.
fn is_startup_approved(value_name: &str) -> bool {
    let subkey = to_wide(STARTUP_APPROVED_RUN_KEY);
    let name = to_wide(value_name);
    let mut buf = [0u8; 12];
    if !crate::reg::read_fixed(
        HKEY_CURRENT_USER,
        PCWSTR(subkey.as_ptr()),
        PCWSTR(name.as_ptr()),
        crate::reg::RRF_RT_REG_BINARY,
        &mut buf,
    ) {
        return true;
    }
    is_approved_marker(&buf)
}

fn approve_startup(value_name: &str) {
    const REG_BINARY_TYPE: u32 = 3;
    let Ok(hkey) = open_hkcu_key(STARTUP_APPROVED_RUN_KEY, KEY_SET_VALUE as u32) else {
        return;
    };
    let name = to_wide(value_name);
    // Standard Windows enabled marker (0x02 followed by 11 zero bytes).
    let approved = [0x02u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    // SAFETY: valid HKEY and stack buffer; closed immediately.
    unsafe {
        let _ = RegSetValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            REG_BINARY_TYPE,
            Some(&approved),
        );
        let _ = RegCloseKey(hkey);
    }
}

fn write_run_entry(value_name: &str, enabled: bool) -> Result<()> {
    let hkey = open_run_key()?;
    let name = to_wide(value_name);
    // SAFETY: buffers outlive the calls; key closed afterwards.
    let status = unsafe {
        let s = if enabled {
            let cmd = to_wide(&format!("\"{}\"", exe_path()));
            let bytes: Vec<u8> = cmd.iter().flat_map(|c| c.to_le_bytes()).collect();
            RegSetValueExW(hkey, PCWSTR(name.as_ptr()), None, REG_SZ, Some(&bytes))
        } else {
            let s = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            // ERROR_FILE_NOT_FOUND is fine when already disabled.
            if s.0 == 2 { LSTATUS(0) } else { s }
        };
        let _ = RegCloseKey(hkey);
        s
    };
    if status.0 != 0 {
        return Err(win32_error(status.0 as u32));
    }
    Ok(())
}

/// Updates the `Run` entry and, when explicitly enabling, clears any Task Manager disable
/// override in `StartupApproved\Run`.
pub fn set_enabled(value_name: &str, enabled: bool) -> Result<()> {
    write_run_entry(value_name, enabled)?;
    if enabled {
        approve_startup(value_name);
    }
    Ok(())
}

/// The executable path currently registered for `value_name` (quotes stripped), if any.
pub fn registered_path(value_name: &str) -> Option<String> {
    registered_command(value_name).map(|command| command_path(&command).to_string())
}

/// The command line registered for `value_name`, if any.
fn registered_command(value_name: &str) -> Option<String> {
    crate::reg::read_string(HKEY_CURRENT_USER, RUN_KEY, value_name)
        .map(|s| s.trim_end_matches('\0').trim().to_string())
}

/// The program of a Run entry's command line: the quoted part, or the whole line unquoted.
fn command_path(command: &str) -> &str {
    match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(rest),
        None => command,
    }
}

pub fn is_enabled(value_name: &str) -> bool {
    crate::reg::read_string(HKEY_CURRENT_USER, RUN_KEY, value_name)
        .is_some_and(|s| !s.is_empty())
        && is_startup_approved(value_name)
}

fn win32_error(code: u32) -> Error {
    // HRESULT_FROM_WIN32
    let hr = if code == 0 {
        0
    } else {
        (code & 0xffff) | 0x8007_0000
    };
    Error::from_hresult(windows_core::HRESULT(hr as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_follows_the_running_release_and_removes_duplicates() {
        assert_eq!(
            startup_actions(true, false, None, true),
            StartupActions {
                register_current: true,
                remove_legacy: true,
                ..Default::default()
            }
        );
        assert_eq!(
            startup_actions(true, false, Some(true), true),
            StartupActions {
                remove_legacy: true,
                ..Default::default()
            }
        );
        // Registered to another copy (older version elsewhere, or deleted): take over.
        assert!(startup_actions(true, false, Some(false), false).register_current);
    }

    #[test]
    fn same_executable_ignores_case_and_tolerates_missing_files() {
        let exe = std::env::current_exe().unwrap();
        let text = exe.to_string_lossy().to_string();
        assert!(same_executable(&text, &text.to_uppercase()));
        assert!(!same_executable(&text, r"C:\nowhere\pecofence.exe"));
        assert!(same_executable(
            r"C:\nowhere\PecoFence.exe",
            r"c:\NOWHERE\pecofence.exe"
        ));
    }

    #[test]
    fn disabled_and_development_startup_do_not_enable_the_application() {
        assert_eq!(
            startup_actions(false, false, Some(true), true),
            StartupActions {
                remove_current: true,
                remove_legacy: true,
                ..Default::default()
            }
        );
        for wanted in [true, false] {
            assert_eq!(
                startup_actions(wanted, true, Some(false), true),
                StartupActions::default()
            );
        }
    }

}
