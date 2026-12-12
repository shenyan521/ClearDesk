//! Process helpers: spawn a detached helper, wait for a process to exit.

use crate::bindings::*;
use crate::wide::to_wide;
use windows_core::{Error, PCWSTR, PWSTR, Result};

const SYNCHRONIZE: u32 = 0x0010_0000;

/// Blocks until the process exits and returns its exit code, if it could be observed.
pub fn wait_for_process_exit(pid: u32) -> Option<u32> {
    // SAFETY: plain FFI calls; the handle is closed afterwards.
    unsafe {
        let h = OpenProcess(SYNCHRONIZE | 0x1000, false, pid);
        if h.0.is_null() {
            return None;
        }
        let waited = WaitForSingleObject(h, INFINITE);
        let mut code = 0;
        let read = waited == WAIT_OBJECT_0 as u32 && GetExitCodeProcess(h, &mut code).as_bool();
        let _ = CloseHandle(h);
        read.then_some(code)
    }
}

/// Waits briefly for a GUI companion to enter its message loop.
pub fn wait_for_input_idle(child: &std::process::Child, timeout_ms: u32) -> bool {
    use std::os::windows::io::AsRawHandle;
    windows_core::link!("user32.dll" "system" fn WaitForInputIdle(process: HANDLE, timeout_ms: u32) -> u32);
    // SAFETY: the borrowed Child owns this handle throughout the wait.
    unsafe { WaitForInputIdle(HANDLE(child.as_raw_handle()), timeout_ms) == 0 }
}

/// Disables Windows EcoQoS/timer throttling on `handle` and prefers performance cores on hybrid CPUs.
fn performance_cpu_sets() -> &'static [u32] {
    static CACHE: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        windows_core::link!("kernel32.dll" "system" fn GetSystemCpuSetInformation(
            info: *mut u8,
            buffer_len: u32,
            returned_len: *mut u32,
            process: HANDLE,
            flags: u32
        ) -> windows_core::BOOL);
        // SAFETY: querying the host topology with two-step buffer sizing follows the Win32 API contract.
        unsafe {
            let mut needed: u32 = 0;
            let _ = GetSystemCpuSetInformation(
                core::ptr::null_mut(),
                0,
                &mut needed,
                HANDLE::default(),
                0,
            );
            if needed < 20 {
                return Vec::new();
            }
            let mut buf = vec![0u8; needed as usize];
            if !GetSystemCpuSetInformation(
                buf.as_mut_ptr(),
                needed,
                &mut needed,
                HANDLE::default(),
                0,
            )
            .as_bool()
            {
                return Vec::new();
            }
            let len = (needed as usize).min(buf.len());
            let mut offset = 0usize;
            let mut sets: Vec<(u32, u8)> = Vec::new();
            let mut min_eff = u8::MAX;
            let mut max_eff = 0u8;
            while offset + 20 <= len {
                let size = u32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap()) as usize;
                if size < 20 || offset + size > len {
                    break;
                }
                let typ = u32::from_le_bytes(buf[offset + 4..offset + 8].try_into().unwrap());
                if typ == 0 {
                    let id = u32::from_le_bytes(buf[offset + 8..offset + 12].try_into().unwrap());
                    let eff = buf[offset + 18];
                    sets.push((id, eff));
                    min_eff = min_eff.min(eff);
                    max_eff = max_eff.max(eff);
                }
                offset += size;
            }
            if max_eff > min_eff {
                sets.into_iter()
                    .filter_map(|(id, eff)| (eff == max_eff).then_some(id))
                    .collect()
            } else {
                Vec::new()
            }
        }
    })
}

/// Applies multi-core responsiveness tuning to a target process handle:
/// ensures at least Normal priority, clears Windows EcoQoS/power-throttling
/// execution speed limits, and binds default CPU sets to P-cores on hybrid
/// CPUs so startup and frame work do not get pinned to slow E-cores.
pub fn optimize_process_multicore(handle: HANDLE) {
    if handle.0.is_null() {
        return;
    }
    const PROCESS_POWER_THROTTLING: i32 = 4;
    const POWER_THROTTLING_PROCESS_EXECUTION_SPEED: u32 = 0x1;
    const POWER_THROTTLING_PROCESS_IGNORE_TIMER_RESOLUTION: u32 = 0x4;
    const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
    const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

    #[repr(C)]
    struct PowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }

    windows_core::link!("kernel32.dll" "system" fn GetPriorityClass(process: HANDLE) -> u32);
    windows_core::link!("kernel32.dll" "system" fn SetPriorityClass(process: HANDLE, priority_class: u32) -> windows_core::BOOL);
    windows_core::link!("kernel32.dll" "system" fn SetProcessInformation(
        process: HANDLE,
        info_class: i32,
        info: *const core::ffi::c_void,
        info_size: u32
    ) -> windows_core::BOOL);
    windows_core::link!("kernel32.dll" "system" fn SetProcessDefaultCpuSets(
        process: HANDLE,
        cpu_set_ids: *const u32,
        cpu_set_id_count: u32
    ) -> windows_core::BOOL);

    // SAFETY: valid process handle checked non-null above; buffers match Win32 layout.
    unsafe {
        let priority = GetPriorityClass(handle);
        if priority == IDLE_PRIORITY_CLASS || priority == BELOW_NORMAL_PRIORITY_CLASS {
            let _ = SetPriorityClass(handle, NORMAL_PRIORITY_CLASS);
        }

        let mut state = PowerThrottlingState {
            version: 1,
            control_mask: POWER_THROTTLING_PROCESS_EXECUTION_SPEED
                | POWER_THROTTLING_PROCESS_IGNORE_TIMER_RESOLUTION,
            state_mask: 0,
        };
        if !SetProcessInformation(
            handle,
            PROCESS_POWER_THROTTLING,
            core::ptr::from_ref(&state).cast(),
            size_of::<PowerThrottlingState>() as u32,
        )
        .as_bool()
        {
            state.control_mask = POWER_THROTTLING_PROCESS_EXECUTION_SPEED;
            let _ = SetProcessInformation(
                handle,
                PROCESS_POWER_THROTTLING,
                core::ptr::from_ref(&state).cast(),
                size_of::<PowerThrottlingState>() as u32,
            );
        }

        let p_cores = performance_cpu_sets();
        if !p_cores.is_empty() {
            let _ = SetProcessDefaultCpuSets(handle, p_cores.as_ptr(), p_cores.len() as u32);
        }
    }
}

/// Applies multi-core responsiveness tuning (no EcoQoS, P-core preference) to the current process.
pub fn optimize_current_process_multicore() {
    windows_core::link!("kernel32.dll" "system" fn GetCurrentProcess() -> HANDLE);
    // SAFETY: GetCurrentProcess returns the pseudo-handle for this process.
    let current = unsafe { GetCurrentProcess() };
    optimize_process_multicore(current);
}

/// Applies multi-core responsiveness tuning to a freshly spawned child process.
pub fn optimize_child_multicore(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    optimize_process_multicore(HANDLE(child.as_raw_handle()));
}

pub fn current_pid() -> u32 {
    // SAFETY: plain FFI call.
    unsafe { GetCurrentProcessId() }
}

/// Lets any process take the foreground window from this one, e.g. the running instance that
/// a second launch asks to show its settings. Only works while this process may set it.
pub fn allow_foreground_handoff() {
    // SAFETY: plain FFI call; fails harmlessly without the foreground right.
    let _ =
        unsafe { crate::store_bindings::AllowSetForegroundWindow(crate::store_bindings::ASFW_ANY) };
}

/// How long ago the process at the server end of `pipe` (a connected client handle) started.
pub fn pipe_server_age(pipe: &std::fs::File) -> Option<std::time::Duration> {
    use std::os::windows::io::AsRawHandle;
    windows_core::link!("kernel32.dll" "system" fn GetNamedPipeServerProcessId(pipe: HANDLE, pid: *mut u32) -> windows_core::BOOL);
    windows_core::link!("kernel32.dll" "system" fn GetProcessTimes(process: HANDLE, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> windows_core::BOOL);
    windows_core::link!("kernel32.dll" "system" fn GetSystemTimeAsFileTime(now: *mut u64));
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let (mut pid, mut created, mut now, mut unused) = (0u32, 0u64, 0u64, 0u64);
    // SAFETY: plain FFI calls on a live pipe handle; FILETIMEs are written as u64 (same layout);
    // the process handle is closed before returning.
    unsafe {
        GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid)
            .ok()
            .ok()?;
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        if process.0.is_null() {
            return None;
        }
        let ok = GetProcessTimes(process, &mut created, &mut unused, &mut unused, &mut unused);
        let _ = CloseHandle(process);
        ok.ok().ok()?;
        GetSystemTimeAsFileTime(&mut now);
    }
    // FILETIME counts 100 ns intervals.
    Some(std::time::Duration::from_nanos(
        now.saturating_sub(created) * 100,
    ))
}

/// Whether process `pid` runs elevated (as administrator). `None` when its token cannot be
/// read, which for another user's or an elevated process is the usual answer.
pub fn is_elevated(pid: u32) -> Option<bool> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    // TOKEN_INFORMATION_CLASS::TokenElevation; the answer is a TOKEN_ELEVATION (one u32).
    const TOKEN_ELEVATION_CLASS: TOKEN_INFORMATION_CLASS = 20;
    // SAFETY: plain FFI calls; the process (unless it is the pseudo handle) and token handles
    // are closed before returning.
    unsafe {
        let own = pid == GetCurrentProcessId();
        let process = if own {
            GetCurrentProcess()
        } else {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
        };
        if process.0.is_null() {
            return None;
        }
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY as u32, &mut token).as_bool();
        if !own {
            let _ = CloseHandle(process);
        }
        if !opened {
            return None;
        }
        let (mut elevated, mut len) = (0u32, 0u32);
        let ok = GetTokenInformation(
            token,
            TOKEN_ELEVATION_CLASS,
            Some((&mut elevated as *mut u32).cast()),
            4,
            &mut len,
        )
        .as_bool();
        let _ = CloseHandle(token);
        ok.then_some(elevated != 0)
    }
}

/// Seconds from the start of process `pid` to the start of this one (negative when `pid`
/// started later), e.g. how long after Explorer a launch at sign-in came.
pub fn seconds_after_start_of(pid: u32) -> Option<f64> {
    windows_core::link!("kernel32.dll" "system" fn GetProcessTimes(process: HANDLE, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> windows_core::BOOL);
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    // SAFETY: FILETIMEs are written as u64 (same layout) into locals.
    let created = |process: HANDLE| unsafe {
        let (mut created, mut unused) = (0u64, 0u64);
        GetProcessTimes(process, &mut created, &mut unused, &mut unused, &mut unused)
            .as_bool()
            .then_some(created)
    };
    // SAFETY: plain FFI calls; the opened process handle is closed before returning.
    let theirs = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        if process.0.is_null() {
            return None;
        }
        let at = created(process);
        let _ = CloseHandle(process);
        at?
    };
    // SAFETY: GetCurrentProcess is a pseudo handle that needs no closing.
    let ours = created(unsafe { GetCurrentProcess() })?;
    // FILETIME counts 100 ns intervals.
    Some((ours as f64 - theirs as f64) / 10_000_000.0)
}

/// True when running from an MSIX package (Microsoft Store install). Packaged processes
/// get virtualized HKCU writes, so the Run-key autostart is replaced by the manifest's
/// `windows.startupTask`, which users control under Settings > Apps > Startup.
pub fn is_packaged() -> bool {
    const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;
    windows_core::link!("kernel32.dll" "system" fn GetCurrentPackageFullName(length: *mut u32, name: windows_core::PWSTR) -> i32);
    let mut len = 0u32;
    // SAFETY: querying the required length only; a null buffer is documented as valid.
    let status = unsafe { GetCurrentPackageFullName(&mut len, PWSTR::null()) };
    status != APPMODEL_ERROR_NO_PACKAGE
}

/// Asks Windows to start this program again (without arguments) after it closed for an update:
/// a Store package update or an installer using Restart Manager. Not after a crash, a hang or
/// a reboot, where the watchdog and the startup entry take care of it.
pub fn register_restart_after_update() -> Result<()> {
    const RESTART_NO_CRASH: u32 = 1;
    const RESTART_NO_HANG: u32 = 2;
    const RESTART_NO_REBOOT: u32 = 8;
    windows_core::link!("kernel32.dll" "system" fn RegisterApplicationRestart(pwzcommandline: PCWSTR, dwflags: u32) -> windows_core::HRESULT);
    // SAFETY: a null command line is documented as valid (restart without arguments).
    unsafe {
        RegisterApplicationRestart(
            PCWSTR::null(),
            RESTART_NO_CRASH | RESTART_NO_HANG | RESTART_NO_REBOOT,
        )
    }
    .ok()
}

/// Starts a background process under the desktop shell's lifetime, not the launcher's job.
/// A hidden console alone does not detach a child from an installer's or agent's kill job.
/// Returns the new pid; a missing shell uses explicit job breakaway, never silent inheritance.
pub fn spawn_detached(exe: &str, args: &[&str]) -> Result<u32> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading as threads;

    let mut cmd = String::new();
    quote_process_arg(&mut cmd, exe);
    for a in args {
        cmd.push(' ');
        quote_process_arg(&mut cmd, a);
    }
    let mut cmd_w = to_wide(&cmd);
    let exe_w = to_wide(exe);
    let shell_pid = crate::desktop::window_pid(crate::desktop::shell_window());
    let parent = if shell_pid == 0 {
        None
    } else {
        // SAFETY: query the current desktop shell with only the documented parent right.
        let h = unsafe { threads::OpenProcess(threads::PROCESS_CREATE_PROCESS, 0, shell_pid) };
        if h.is_null() {
            return Err(Error::from_thread());
        }
        // SAFETY: OpenProcess transferred ownership of this valid handle to us.
        Some(unsafe { OwnedHandle::from_raw_handle(h) })
    };
    let parent_handle = parent
        .as_ref()
        .map_or(std::ptr::null_mut(), AsRawHandle::as_raw_handle);
    let mut si = threads::STARTUPINFOEXW::default();
    let mut flags = threads::CREATE_NO_WINDOW;
    // usize storage keeps the opaque attribute list correctly aligned throughout creation.
    let mut attributes = Vec::<usize>::new();
    if parent.is_some() {
        let mut bytes = 0;
        // SAFETY: the first call queries the required size; no list is initialized yet.
        unsafe {
            threads::InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut bytes);
        }
        if bytes == 0 {
            return Err(Error::from_thread());
        }
        attributes.resize(bytes.div_ceil(size_of::<usize>()), 0);
        si.lpAttributeList = attributes.as_mut_ptr().cast();
        // SAFETY: the aligned allocation has the size requested by the preceding call.
        if unsafe {
            threads::InitializeProcThreadAttributeList(si.lpAttributeList, 1, 0, &mut bytes)
        } == 0
        {
            return Err(Error::from_thread());
        }
        // SAFETY: the parent handle, its value and the list remain live until after creation.
        if unsafe {
            threads::UpdateProcThreadAttribute(
                si.lpAttributeList,
                0,
                threads::PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                std::ptr::from_ref(&parent_handle).cast(),
                size_of_val(&parent_handle),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        } == 0
        {
            let error = Error::from_thread();
            // SAFETY: exactly one successful initialization is being released.
            unsafe {
                threads::DeleteProcThreadAttributeList(si.lpAttributeList);
            }
            return Err(error);
        }
        si.StartupInfo.cb = size_of::<threads::STARTUPINFOEXW>() as u32;
        flags |= threads::EXTENDED_STARTUPINFO_PRESENT;
    } else {
        // Explorer can be restarting. If the caller's job forbids breakaway, report the
        // failure instead of claiming an inherited child is independent.
        si.StartupInfo.cb = size_of::<threads::STARTUPINFOW>() as u32;
        flags |= threads::CREATE_BREAKAWAY_FROM_JOB;
    }
    let mut pi = threads::PROCESS_INFORMATION::default();
    // SAFETY: the writable command line and optional attribute list outlive this call.
    // Environment and working directory still inherit from the caller (including named QA
    // instances); job membership and lifetime inherit from the explicit desktop parent.
    let created = unsafe {
        threads::CreateProcessW(
            exe_w.as_ptr(),
            cmd_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            flags,
            std::ptr::null(),
            std::ptr::null(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    let error = (created == 0).then(Error::from_thread);
    if !attributes.is_empty() {
        // SAFETY: the initialized list is released before its backing storage or parent.
        unsafe {
            threads::DeleteProcThreadAttributeList(si.lpAttributeList);
        }
    }
    if let Some(error) = error {
        return Err(error);
    }
    optimize_process_multicore(HANDLE(pi.hProcess));
    // SAFETY: creation succeeded; neither returned handle has another owner.
    unsafe {
        let _ = CloseHandle(HANDLE(pi.hThread));
        let _ = CloseHandle(HANDLE(pi.hProcess));
    }
    Ok(pi.dwProcessId)
}

/// CRT command-line quoting, including embedded quotes and trailing backslashes.
fn quote_process_arg(cmd: &mut String, arg: &str) {
    cmd.push('"');
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else {
            cmd.extend(std::iter::repeat_n(
                '\\',
                slashes * if ch == '"' { 2 } else { 1 },
            ));
            if ch == '"' {
                cmd.push('\\');
            }
            cmd.push(ch);
            slashes = 0;
        }
    }
    cmd.extend(std::iter::repeat_n('\\', slashes * 2));
    cmd.push('"');
}
