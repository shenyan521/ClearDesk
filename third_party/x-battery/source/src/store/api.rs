use super::state::{Failure, InstallProgress, InstallStage};
use std::sync::{
    atomic::{AtomicU16, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use windows::core::{Interface, PCWSTR};
use windows::ApplicationModel::Package;
use windows::Services::Store::{
    StoreContext, StorePackageUpdate, StorePackageUpdateState, StorePackageUpdateStatus,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Recovery::{
    RegisterApplicationRestart, UnregisterApplicationRestart, RESTART_NO_CRASH, RESTART_NO_HANG,
    RESTART_NO_REBOOT,
};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED};
use windows::Win32::UI::Shell::IInitializeWithWindow;
use windows_collections::IIterable;
use windows_future::{AsyncOperationProgressHandler, AsyncStatus};

pub enum Completion {
    Checked {
        updates: Vec<StorePackageUpdate>,
        mandatory: bool,
    },
    Downloaded,
    Installed,
    Canceled,
}

pub enum TransferStart {
    Pending(Pending),
    SilentUnavailable,
}

pub struct Pending {
    poll: Box<dyn Fn() -> Result<Option<Completion>, Failure>>,
    cancel: Box<dyn Fn()>,
    progress: Option<Arc<AtomicU16>>,
    deadline: Option<Instant>,
}

impl Pending {
    pub fn poll(&self) -> Result<Option<Completion>, Failure> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.cancel();
            return Err(Failure::TimedOut);
        }
        (self.poll)()
    }

    pub fn progress(&self) -> Option<InstallProgress> {
        self.progress
            .as_ref()
            .and_then(|value| decode_progress(value.load(Ordering::Relaxed)))
    }

    pub fn cancel(&self) {
        (self.cancel)();
    }
}

fn progress_percent(total: f64, package: f64, downloaded: u64, total_size: u64) -> u8 {
    let ratio = if total.is_finite() && total > 0.0 {
        total
    } else if package.is_finite() && package > 0.0 {
        package
    } else if total_size > 0 {
        downloaded.min(total_size) as f64 / total_size as f64
    } else {
        0.0
    };
    (ratio.clamp(0.0, 1.0) * 100.0).round() as u8
}

fn encode_progress(
    state: StorePackageUpdateState,
    total: f64,
    package: f64,
    downloaded: u64,
    total_size: u64,
) -> Option<u16> {
    let (stage, percent) = match state {
        StorePackageUpdateState::Pending => (1u16, 0u8),
        StorePackageUpdateState::Downloading => {
            (2u16, progress_percent(total, package, downloaded, total_size))
        }
        StorePackageUpdateState::Deploying | StorePackageUpdateState::Completed => (3u16, 100u8),
        _ => return None,
    };
    Some((stage << 8) | u16::from(percent.min(100)))
}

fn decode_progress(raw: u16) -> Option<InstallProgress> {
    let stage = match raw >> 8 {
        1 => InstallStage::Pending,
        2 => InstallStage::Downloading,
        3 => InstallStage::Deploying,
        _ => return None,
    };
    Some(InstallProgress {
        stage,
        percent: ((raw & 0xFF) as u8).min(100),
    })
}

fn encode_status(status: &StorePackageUpdateStatus) -> Option<u16> {
    encode_progress(
        status.PackageUpdateState,
        status.TotalDownloadProgress,
        status.PackageDownloadProgress,
        status.PackageBytesDownloaded,
        status.PackageDownloadSizeInBytes,
    )
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

pub struct Api {
    context: StoreContext,
    _apartment: Apartment,
}

fn failure(error: windows::core::Error) -> Failure {
    Failure::Windows(error.code().0)
}

fn transfer_result(state: StorePackageUpdateState, success: Completion) -> Result<Completion, Failure> {
    match state {
        StorePackageUpdateState::Completed => Ok(success),
        StorePackageUpdateState::Canceled => Ok(Completion::Canceled),
        StorePackageUpdateState::ErrorLowBattery => Err(Failure::LowBattery),
        StorePackageUpdateState::ErrorWiFiRecommended => Err(Failure::WifiRecommended),
        StorePackageUpdateState::ErrorWiFiRequired => Err(Failure::WifiRequired),
        _ => Err(Failure::Unexpected),
    }
}

fn track_transfer(
    operation: windows_future::IAsyncOperationWithProgress<
        windows::Services::Store::StorePackageUpdateResult,
        StorePackageUpdateStatus,
    >,
    success: fn() -> Completion,
) -> Pending {
    let progress = Arc::new(AtomicU16::new(0));
    let progress_cb = Arc::clone(&progress);
    let _ = operation.SetProgress(&AsyncOperationProgressHandler::new(
        move |_, status: windows::core::Ref<'_, StorePackageUpdateStatus>| {
            if let Some(status) = status.as_ref() {
                if let Some(encoded) = encode_status(status) {
                    progress_cb.store(encoded, Ordering::Relaxed);
                }
            }
            Ok(())
        },
    ));
    let cancellation = operation.clone();
    Pending {
        poll: Box::new(move || {
            match operation.Status().map_err(failure)? {
                AsyncStatus::Started => return Ok(None),
                AsyncStatus::Canceled => return Ok(Some(Completion::Canceled)),
                _ => {}
            }
            let result = operation.GetResults().map_err(failure)?;
            transfer_result(result.OverallState().map_err(failure)?, success()).map(Some)
        }),
        cancel: Box::new(move || {
            let _ = cancellation.Cancel();
        }),
        progress: Some(progress),
        deadline: None,
    }
}

impl Api {
    pub fn new(hwnd: crate::win32::Handle) -> Result<Self, Failure> {
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(failure)?;
        let apartment = Apartment;
        let context = StoreContext::GetDefault().map_err(failure)?;
        let owner: IInitializeWithWindow = context.cast().map_err(failure)?;
        unsafe { owner.Initialize(HWND(hwnd)) }.map_err(failure)?;
        Ok(Self {
            context,
            _apartment: apartment,
        })
    }

    pub fn check(&self) -> Result<Pending, Failure> {
        let operation = self
            .context
            .GetAppAndOptionalStorePackageUpdatesAsync()
            .map_err(failure)?;
        let cancellation = operation.clone();
        Ok(Pending {
            poll: Box::new(move || {
                match operation.Status().map_err(failure)? {
                    AsyncStatus::Started => return Ok(None),
                    AsyncStatus::Canceled => return Ok(Some(Completion::Canceled)),
                    _ => {}
                }
                let results = operation.GetResults().map_err(failure)?;
                let count = results.Size().map_err(failure)?;
                let mut updates = Vec::new();
                let mut mandatory = false;
                for index in 0..count {
                    let update = results.GetAt(index).map_err(failure)?;
                    if update.Mandatory().unwrap_or(false) {
                        mandatory = true;
                    }
                    updates.push(update);
                }
                Ok(Some(Completion::Checked { updates, mandatory }))
            }),
            cancel: Box::new(move || {
                let _ = cancellation.Cancel();
            }),
            progress: None,
            deadline: Some(Instant::now() + Duration::from_secs(45)),
        })
    }

    pub fn can_silently_download(&self) -> bool {
        self.context
            .CanSilentlyDownloadStorePackageUpdates()
            .unwrap_or(false)
    }

    /// 仅下载更新包而不立即关闭安装，用于在应用运行时长不足 60 秒时提前拉取更新包。
    pub fn download(
        &self,
        updates: &[StorePackageUpdate],
        silent_only: bool,
    ) -> Result<TransferStart, Failure> {
        let packages: IIterable<StorePackageUpdate> =
            updates.iter().cloned().map(Some).collect::<Vec<_>>().into();
        let silent = self.can_silently_download();
        if silent_only && !silent {
            crate::diagnostics::event("store_mandatory_update_silent_unavailable", "download");
            return Ok(TransferStart::SilentUnavailable);
        }
        crate::diagnostics::event(
            "store_update_started",
            if silent { "silent_download" } else { "interactive_download" },
        );
        let operation = if silent {
            self.context
                .TrySilentDownloadStorePackageUpdatesAsync(&packages)
        } else {
            self.context
                .RequestDownloadStorePackageUpdatesAsync(&packages)
        }
        .map_err(failure)?;
        Ok(TransferStart::Pending(track_transfer(
            operation,
            || Completion::Downloaded,
        )))
    }

    pub fn update(
        &self,
        updates: &[StorePackageUpdate],
        silent_only: bool,
    ) -> Result<TransferStart, Failure> {
        let packages: IIterable<StorePackageUpdate> =
            updates.iter().cloned().map(Some).collect::<Vec<_>>().into();
        let silent = self.can_silently_download();
        if silent_only && !silent {
            crate::diagnostics::event("store_mandatory_update_silent_unavailable", "install");
            return Ok(TransferStart::SilentUnavailable);
        }
        crate::diagnostics::event("store_update_started", if silent { "silent" } else { "interactive" });
        let operation = if silent {
            self.context
                .TrySilentDownloadAndInstallStorePackageUpdatesAsync(&packages)
        } else {
            self.context
                .RequestDownloadAndInstallStorePackageUpdatesAsync(&packages)
        }
        .map_err(failure)?;
        Ok(TransferStart::Pending(track_transfer(
            operation,
            || Completion::Installed,
        )))
    }
}

pub fn register_restart(hidden: bool) -> Result<(), Failure> {
    let arg = if hidden {
        super::RESTART_BACKGROUND_ARG
    } else {
        super::RESTART_ARG
    };
    let arguments = crate::win32::to_wide(arg);
    unsafe {
        RegisterApplicationRestart(
            PCWSTR(arguments.as_ptr()),
            RESTART_NO_CRASH | RESTART_NO_HANG | RESTART_NO_REBOOT,
        )
    }.map_err(failure)
}

pub fn installed_version() -> Result<String, Failure> {
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(failure)?;
    let _apartment = Apartment;
    let version = Package::Current()
        .and_then(|package| package.Id())
        .and_then(|identity| identity.Version())
        .map_err(failure)?;
    Ok(format!(
        "{}.{}.{}.{}",
        version.Major, version.Minor, version.Build, version.Revision
    ))
}

pub fn unregister_restart() {
    let _ = unsafe { UnregisterApplicationRestart() };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_update_completion_means_installed() {
        assert!(matches!(
            transfer_result(StorePackageUpdateState::Completed, Completion::Installed),
            Ok(Completion::Installed)
        ));
    }

    #[test]
    fn download_only_completion_means_downloaded() {
        assert!(matches!(
            transfer_result(StorePackageUpdateState::Completed, Completion::Downloaded),
            Ok(Completion::Downloaded)
        ));
    }

    #[test]
    fn store_cancellation_is_not_reported_as_success() {
        assert!(matches!(
            transfer_result(StorePackageUpdateState::Canceled, Completion::Installed),
            Ok(Completion::Canceled)
        ));
        assert!(matches!(
            transfer_result(StorePackageUpdateState::Canceled, Completion::Downloaded),
            Ok(Completion::Canceled)
        ));
    }

    #[test]
    fn transfer_errors_are_not_reported_as_installed() {
        for state in [
            StorePackageUpdateState::OtherError,
            StorePackageUpdateState::ErrorLowBattery,
            StorePackageUpdateState::ErrorWiFiRecommended,
            StorePackageUpdateState::ErrorWiFiRequired,
            StorePackageUpdateState::Pending,
            StorePackageUpdateState::Deploying,
        ] {
            assert!(transfer_result(state, Completion::Installed).is_err());
            assert!(transfer_result(state, Completion::Downloaded).is_err());
        }
    }

    #[test]
    fn store_progress_encoding_clamps_and_maps_stages() {
        assert_eq!(decode_progress(0), None);
        let pending = encode_progress(StorePackageUpdateState::Pending, 0.0, 0.0, 0, 0).unwrap();
        assert_eq!(
            decode_progress(pending),
            Some(InstallProgress {
                stage: InstallStage::Pending,
                percent: 0
            })
        );
        let downloading =
            encode_progress(StorePackageUpdateState::Downloading, 0.426, 0.0, 0, 0).unwrap();
        assert_eq!(
            decode_progress(downloading),
            Some(InstallProgress {
                stage: InstallStage::Downloading,
                percent: 43
            })
        );
        let by_bytes =
            encode_progress(StorePackageUpdateState::Downloading, f64::NAN, 0.0, 750, 1000).unwrap();
        assert_eq!(
            decode_progress(by_bytes),
            Some(InstallProgress {
                stage: InstallStage::Downloading,
                percent: 75
            })
        );
        let deploying =
            encode_progress(StorePackageUpdateState::Deploying, 0.9, 0.9, 0, 0).unwrap();
        assert_eq!(
            decode_progress(deploying),
            Some(InstallProgress {
                stage: InstallStage::Deploying,
                percent: 100
            })
        );
        assert_eq!(
            encode_progress(StorePackageUpdateState::OtherError, 0.5, 0.5, 0, 0),
            None
        );
    }
}
