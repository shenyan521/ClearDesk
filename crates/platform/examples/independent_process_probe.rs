//! Exercises the real spawn helper inside a job that kills its children and forbids breakaway.
//! Uses only this executable's temporary fixtures, never the desktop application or its data.

use pecofence_platform::process;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this guard owns the non-null handle, with no other closing owner.
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct StopFixtures(PathBuf);
impl Drop for StopFixtures {
    fn drop(&mut self) {
        let _ = std::fs::write(self.0.join("stop"), []);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn wait_fixture(root: &Path, name: &str) -> Result<Value> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(bytes) = std::fs::read(root.join(name))
            && let Ok(value) = serde_json::from_slice(&bytes)
        {
            return Ok(value);
        }
        if Instant::now() >= until {
            return Err(format!("fixture timeout: {name}").into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn hold(root: &Path) {
    let until = Instant::now() + Duration::from_secs(30);
    while !root.join("stop").exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn open(pid: u32) -> Result<Handle> {
    // SAFETY: read/wait access to a PID produced by this probe.
    let h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    if h.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(Handle(h))
}

fn in_job(process: &Handle, job: &Handle) -> Result<bool> {
    let mut member = 0;
    // SAFETY: both handles are live and the output is a writable local.
    if unsafe { IsProcessInJob(process.0, job.0, &mut member) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(member != 0)
}

fn probe(root: &Path) -> Result<()> {
    std::fs::create_dir(root)?;
    let _stop = StopFixtures(root.to_path_buf());
    // SAFETY: creates a new unnamed job owned exclusively by this probe.
    let job = Handle(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) });
    if job.0.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // No BREAKAWAY_OK: adding CREATE_BREAKAWAY_FROM_JOB alone must not pass this test.
    // SAFETY: the job and fully initialized structure remain live for the call.
    if unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let exe = std::env::current_exe()?;
    let exe_w = wide(&exe.to_string_lossy());
    let mut cmd = wide(&format!(
        "\"{}\" --launcher \"{}\"",
        exe.display(),
        root.display()
    ));
    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: all buffers outlive the call. Suspended creation prevents a child spawning
    // before the launcher is assigned to the test's job. No existing process is assigned.
    if unsafe {
        CreateProcessW(
            exe_w.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_SUSPENDED | CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let launcher = Handle(pi.hProcess);
    let thread = Handle(pi.hThread);
    // SAFETY: only the newly created suspended fixture is assigned to our private job.
    if unsafe { AssignProcessToJobObject(job.0, launcher.0) } == 0 {
        // SAFETY: this suspended fixture belongs solely to this probe and cannot run cleanup.
        unsafe {
            TerminateProcess(launcher.0, 1);
        }
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: resumes only the owned fixture's initial thread.
    unsafe {
        ResumeThread(thread.0);
    }
    let app_data = wait_fixture(root, "app.json")?;
    let watchdog_data = wait_fixture(root, "watchdog.json")?;
    let app = open(app_data["pid"].as_u64().ok_or("missing app pid")? as u32)?;
    let watchdog = open(
        watchdog_data["pid"]
            .as_u64()
            .ok_or("missing watchdog pid")? as u32,
    )?;
    let app_in_job = in_job(&app, &job)?;
    let watchdog_in_job = in_job(&watchdog, &job)?;
    let arguments_ok = app_data["arguments"]
        == json!([
            "",
            "中文 with spaces",
            "C:\\trailing\\",
            "embedded \"quote\""
        ]);
    let expected_environment = json!(std::env::var("CLEARDESK_SPAWN_QA").ok());
    let environment_ok = app_data["environment"] == expected_environment
        && watchdog_data["environment"] == expected_environment;
    drop(job); // Real job-close termination, not a mocked flag or PID-parent assertion.
    // SAFETY: read/wait operations on fixture handles retained across job destruction.
    let (launcher_ended, app_alive, watchdog_alive) = unsafe {
        (
            WaitForSingleObject(launcher.0, 5_000) == WAIT_OBJECT_0,
            WaitForSingleObject(app.0, 300) == WAIT_TIMEOUT,
            WaitForSingleObject(watchdog.0, 300) == WAIT_TIMEOUT,
        )
    };
    let result = json!({"launcherKilledByJobClose": launcher_ended,
        "appInheritedLauncherJob": app_in_job, "watchdogInheritedLauncherJob": watchdog_in_job,
        "appSurvived": app_alive, "watchdogSurvived": watchdog_alive,
        "argumentsPreserved": arguments_ok, "environmentPreserved": environment_ok,
        "app": app_data, "watchdog": watchdog_data});
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec_pretty(&result)?,
    )?;
    std::fs::write(root.join("stop"), [])?;
    // SAFETY: give escaped fixtures time to honor their own stop file and exit cleanly.
    unsafe {
        WaitForSingleObject(app.0, 5_000);
        WaitForSingleObject(watchdog.0, 5_000);
    }
    println!("{result}");
    if !launcher_ended
        || app_in_job
        || watchdog_in_job
        || !app_alive
        || !watchdog_alive
        || !arguments_ok
        || !environment_ok
    {
        return Err("background processes did not survive launcher cleanup".into());
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--launcher") => {
            let root = Path::new(args.get(1).ok_or("missing fixture directory")?);
            let exe = std::env::current_exe()?;
            process::spawn_detached(
                &exe.to_string_lossy(),
                &[
                    "--app",
                    &root.to_string_lossy(),
                    "",
                    "中文 with spaces",
                    "C:\\trailing\\",
                    "embedded \"quote\"",
                ],
            )?;
            hold(root);
        }
        Some("--app" | "--watchdog") => {
            let root = Path::new(args.get(1).ok_or("missing fixture directory")?);
            let app = args[0] == "--app";
            if app {
                let exe = std::env::current_exe()?;
                process::spawn_detached(
                    &exe.to_string_lossy(),
                    &["--watchdog", &root.to_string_lossy()],
                )?;
            }
            let name = if app { "app.json" } else { "watchdog.json" };
            std::fs::write(
                root.join(name),
                serde_json::to_vec(&json!({"pid": std::process::id(),
                "arguments": &args[2..], "environment": std::env::var("CLEARDESK_SPAWN_QA").ok()}))?,
            )?;
            hold(root);
        }
        Some(path) => probe(Path::new(path))?,
        None => return Err("usage: independent_process_probe <new-temporary-directory>".into()),
    }
    Ok(())
}
