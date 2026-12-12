//! Microsoft Store package startup task helper.

use crate::store_bindings::{StartupTask, StartupTaskState};
use windows_core::{HRESULT, Result};

/// Whether Windows' startup switch for the package (Settings > Apps > Startup, the manifest's
/// `ClearDeskStartup` task) is on. Waits for WinRT, so call it on a worker.
pub fn startup_task_enabled() -> Result<bool> {
    // The activation factory is cached for the process. Keep the MTA it lives in alive, or the
    // worker leaving it tears it down and the next call crashes in combase.
    static MTA: std::sync::Once = std::sync::Once::new();
    MTA.call_once(|| {
        windows_core::link!("ole32.dll" "system" fn CoIncrementMTAUsage(cookie: *mut *mut core::ffi::c_void) -> HRESULT);
        let mut cookie = core::ptr::null_mut();
        // SAFETY: out-pointer to a local; the usage is never released.
        let _ = unsafe { CoIncrementMTAUsage(&mut cookie) };
    });
    let task = StartupTask::GetAsync(&windows_core::HSTRING::from("ClearDeskStartup"))?.join()?;
    Ok(matches!(
        task.State()?,
        StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy
    ))
}
