//! Manual, priority-0 standby cache reclamation. No process enumeration or working-set trim.
//! The elevated helper takes one fixed action and exits before normal application startup.

use core::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID, SetLastError};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};

pub const HELPER_ARG: &str = "--clean-low-priority-memory-cache";
const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 80;
// PHNT SYSTEM_MEMORY_LIST_COMMAND: only priority 0. Never use purge-all or empty-working-sets.
const MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST: u32 = 5;
const NO_CACHE: u32 = 10;
const PRIVILEGE_FAILED: u32 = 11;
const PURGE_FAILED: u32 = 12;

#[repr(C)]
#[derive(Default)]
struct MemoryListInformation {
    zero_page_count: usize,
    free_page_count: usize,
    modified_page_count: usize,
    modified_no_write_page_count: usize,
    bad_page_count: usize,
    page_count_by_priority: [usize; 8],
    repurposed_pages_by_priority: [usize; 8],
    modified_page_count_page_file: usize,
}

windows_core::link!("ntdll.dll" "system" fn NtQuerySystemInformation(class: u32, data: *mut c_void, len: u32, returned: *mut u32) -> i32);
windows_core::link!("ntdll.dll" "system" fn NtSetSystemInformation(class: u32, data: *const c_void, len: u32) -> i32);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemorySnapshot {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_percent: u32,
    pub low_priority_cache_bytes: Option<u64>,
}

impl MemorySnapshot {
    pub fn read() -> Self {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: initialized output structure, with its documented size.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return Self::default();
        }
        Self {
            total_bytes: status.ullTotalPhys,
            available_bytes: status.ullAvailPhys,
            used_percent: status.dwMemoryLoad,
            low_priority_cache_bytes: low_priority_cache_bytes(),
        }
    }
}

fn low_priority_cache_bytes() -> Option<u64> {
    let mut list = MemoryListInformation::default();
    // SAFETY: PHNT's pointer-sized SYSTEM_MEMORY_LIST_INFORMATION layout and exact buffer size.
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            (&mut list as *mut MemoryListInformation).cast(),
            size_of::<MemoryListInformation>() as u32,
            core::ptr::null_mut(),
        )
    };
    if status < 0 {
        return None;
    }
    let mut system = SYSTEM_INFO::default();
    // SAFETY: writable SYSTEM_INFO output.
    unsafe { GetSystemInfo(&mut system) };
    Some((list.page_count_by_priority[0] as u64).saturating_mul(u64::from(system.dwPageSize)))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CleanupState {
    #[default]
    Idle,
    Busy,
    Completed,
    NoCache,
    Cancelled,
    Failed(String),
}

impl CleanupState {
    pub fn label(&self) -> &str {
        match self {
            Self::Idle => "点击后需管理员授权",
            Self::Busy => "等待授权或正在清理…",
            Self::Completed => "已清理低优先级待机缓存",
            Self::NoCache => "暂无低优先级缓存可清理",
            Self::Cancelled => "已取消，本次未执行清理",
            Self::Failed(message) => message,
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: exclusively owned successful token/process handle.
        unsafe { CloseHandle(self.0) };
    }
}

fn enable_profile_privilege() -> bool {
    let mut token = core::ptr::null_mut();
    // SAFETY: current process pseudo-handle, valid output pointer.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    } == 0
    {
        return false;
    }
    let token = OwnedHandle(token);
    let name: Vec<u16> = "SeProfileSingleProcessPrivilege\0".encode_utf16().collect();
    let mut luid = LUID::default();
    // SAFETY: terminated privilege name and initialized output.
    if unsafe { LookupPrivilegeValueW(core::ptr::null(), name.as_ptr(), &mut luid) } == 0 {
        return false;
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: owned token and a single initialized privilege. ERROR_NOT_ALL_ASSIGNED is failure.
    unsafe {
        SetLastError(0);
        AdjustTokenPrivileges(
            token.0,
            0,
            &privileges,
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ) != 0
            && GetLastError() == 0
    }
}

/// Called only by the explicit helper CLI entry, before mutex, logging, config, UI or watchdog.
/// No file access, process trimming, modified-page flushing or fallback operation occurs here.
pub fn run_helper() -> u32 {
    clean_low_priority_cache(
        enable_profile_privilege,
        low_priority_cache_bytes,
        |command| {
            // SAFETY: one fixed native command with its required ULONG buffer. Helper exits immediately.
            unsafe {
                NtSetSystemInformation(
                    SYSTEM_MEMORY_LIST_INFORMATION,
                    (&command as *const u32).cast(),
                    size_of::<u32>() as u32,
                ) >= 0
            }
        },
    )
}

fn clean_low_priority_cache(
    enable_privilege: impl FnOnce() -> bool,
    query_cache: impl FnOnce() -> Option<u64>,
    purge: impl FnOnce(u32) -> bool,
) -> u32 {
    if !enable_privilege() {
        return PRIVILEGE_FAILED;
    }
    match query_cache() {
        Some(0) => return NO_CACHE,
        None => return PURGE_FAILED,
        Some(_) => {}
    }
    if purge(MEMORY_PURGE_LOW_PRIORITY_STANDBY_LIST) {
        0
    } else {
        PURGE_FAILED
    }
}

fn helper_result(code: u32) -> CleanupState {
    match code {
        0 => CleanupState::Completed,
        NO_CACHE => CleanupState::NoCache,
        PRIVILEGE_FAILED => CleanupState::Failed("未获得所需权限，未执行清理".into()),
        PURGE_FAILED => CleanupState::Failed("系统未完成缓存清理".into()),
        _ => CleanupState::Failed("清理进程异常结束".into()),
    }
}

/// Must run on a one-shot background thread, and only after the user presses Clean Cache.
pub fn request_elevated_cleanup() -> CleanupState {
    let Ok(exe) = std::env::current_exe() else {
        return CleanupState::Failed("无法定位清理程序".into());
    };
    let Ok(_ole) = crate::com::OleGuard::init() else {
        return CleanupState::Failed("无法初始化授权请求".into());
    };
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let verb: Vec<u16> = "runas\0".encode_utf16().collect();
    let args: Vec<u16> = HELPER_ARG.encode_utf16().chain(Some(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: path.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: 0,
        ..Default::default()
    };
    // SAFETY: all strings remain alive until synchronous ShellExecuteEx returns.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return if unsafe { GetLastError() } == 1223 {
            CleanupState::Cancelled
        } else {
            CleanupState::Failed("无法启动清理授权".into())
        };
    }
    if info.hProcess.is_null() {
        return CleanupState::Failed("未获得清理进程结果".into());
    }
    let process = OwnedHandle(info.hProcess);
    let mut code = 0;
    // SAFETY: owned process handle; wait is confined to this one-shot background thread.
    if unsafe { WaitForSingleObject(process.0, u32::MAX) } != 0
        || unsafe { GetExitCodeProcess(process.0, &mut code) } == 0
    {
        return CleanupState::Failed("无法读取清理结果".into());
    }
    helper_result(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_outcomes_do_not_report_failures_as_success() {
        assert_eq!(helper_result(0), CleanupState::Completed);
        assert_eq!(helper_result(NO_CACHE), CleanupState::NoCache);
        for code in [PRIVILEGE_FAILED, PURGE_FAILED, 259, 0xc0000005] {
            assert!(matches!(helper_result(code), CleanupState::Failed(_)));
        }
        assert_eq!(size_of::<MemoryListInformation>(), 22 * size_of::<usize>());
    }

    #[test]
    fn only_priority_zero_is_purged_and_missing_inputs_stop_cleanup() {
        assert_eq!(
            clean_low_priority_cache(
                || true,
                || Some(4096),
                |command| {
                    assert_eq!(command, 5);
                    true
                }
            ),
            0
        );
        assert_eq!(
            clean_low_priority_cache(|| true, || Some(4096), |_| false),
            PURGE_FAILED
        );
        for value in [Some(0), None] {
            let result = clean_low_priority_cache(|| true, || value, |_| panic!("must not purge"));
            assert_eq!(
                result,
                if value.is_none() {
                    PURGE_FAILED
                } else {
                    NO_CACHE
                }
            );
        }
        assert_eq!(
            clean_low_priority_cache(
                || false,
                || panic!("must not query"),
                |_| panic!("must not purge")
            ),
            PRIVILEGE_FAILED
        );
    }
}
