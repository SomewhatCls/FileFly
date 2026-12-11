//! Native packaged-app updater backend (`msstore-updater` feature).
//!
//! Uses `Windows.Services.Store.StoreContext` bound to FileFly's window handle via
//! `IInitializeWithWindow`, with non-blocking WinRT async completion and progress callbacks
//! so the UI thread never stalls or deadlocks.

use super::{UpdateInfo, UpdateInstallOutcome, UpdatePhase, UpdateProgress};
use crate::prelude::*;
use std::ffi::c_void;
use windows::{
    Services::Store::{
        StoreContext, StorePackageUpdate, StorePackageUpdateState, StorePackageUpdateStatus,
    },
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, HWND},
        Storage::Packaging::Appx::GetCurrentPackageFullName,
        System::Recovery::{
            RESTART_NO_CRASH, RESTART_NO_HANG, RegisterApplicationRestart,
            UnregisterApplicationRestart,
        },
        UI::Shell::IInitializeWithWindow,
    },
    core::{Interface, PCWSTR},
};
use windows_collections::IIterable;
use windows_future::AsyncOperationProgressHandler;

/// Fresh `StoreContext` + update list returned from the Store right before installing.
/// Both `StoreContext` and `StorePackageUpdate` are agile WinRT objects (`Send`).
pub(crate) struct StorePendingUpdates {
    inner: StorePendingInner,
}

enum StorePendingInner {
    Real {
        context: StoreContext,
        updates: Vec<StorePackageUpdate>,
    },
    #[cfg(debug_assertions)]
    Mock(MockMode),
}

impl StorePendingUpdates {
    pub(super) fn is_empty(&self) -> bool {
        match &self.inner {
            StorePendingInner::Real { updates, .. } => updates.is_empty(),
            #[cfg(debug_assertions)]
            StorePendingInner::Mock(_) => false,
        }
    }
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MockMode {
    Ok,
    Cancel,
    Fail,
    Offline,
    UpToDate,
}

/// Debug-only simulator activated via `FILEFLY_MOCK_UPDATE=ok|cancel|fail|offline|uptodate`.
/// Compiled out completely in release builds.
#[cfg(debug_assertions)]
fn mock_mode() -> Option<MockMode> {
    let val = std::env::var("FILEFLY_MOCK_UPDATE").ok()?;
    parse_mock_mode(&val)
}

#[cfg(debug_assertions)]
fn parse_mock_mode(val: &str) -> Option<MockMode> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "ok" | "available" => Some(MockMode::Ok),
        "cancel" | "canceled" => Some(MockMode::Cancel),
        "fail" | "error" => Some(MockMode::Fail),
        "offline" => Some(MockMode::Offline),
        "uptodate" | "up-to-date" | "none" => Some(MockMode::UpToDate),
        _ => None,
    }
}

/// True when the process is running with MSIX package identity.
pub(super) fn is_packaged_process() -> bool {
    let mut length = 0u32;
    let err = unsafe { GetCurrentPackageFullName(&mut length, None) };
    err == ERROR_INSUFFICIENT_BUFFER
}

/// Asks Windows Restart Manager to relaunch FileFly after the package update closes it.
pub(super) fn register_app_restart() {
    #[cfg(debug_assertions)]
    if mock_mode().is_some() {
        return;
    }
    let _ = unsafe {
        RegisterApplicationRestart(PCWSTR::null(), RESTART_NO_CRASH | RESTART_NO_HANG)
    };
}

/// Clears the Restart Manager registration if an update was cancelled or failed.
pub(super) fn unregister_app_restart() {
    #[cfg(debug_assertions)]
    if mock_mode().is_some() {
        return;
    }
    let _ = unsafe { UnregisterApplicationRestart() };
}

fn store_context_for_hwnd(hwnd: isize) -> Result<StoreContext, String> {
    if hwnd == 0 {
        return Err("application window is not ready".to_owned());
    }
    let context = StoreContext::GetDefault().map_err(format_win_error)?;
    let init: IInitializeWithWindow = context.cast().map_err(format_win_error)?;
    unsafe {
        init.Initialize(HWND(hwnd as *mut c_void))
            .map_err(format_win_error)?;
    }
    Ok(context)
}

/// Starts a non-blocking check for available package updates. Must be called on the UI thread
/// with a valid owner `hwnd`.
pub(super) fn start_check(hwnd: isize, announce: bool, tx: Sender<AppMsg>, ui: Waker) {
    #[cfg(debug_assertions)]
    if let Some(mode) = mock_mode() {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            let result = match mode {
                MockMode::Ok | MockMode::Cancel | MockMode::Fail => {
                    Ok(Some(UpdateInfo::Store { mandatory: false }))
                }
                MockMode::UpToDate => Ok(None),
                MockMode::Offline => Err("no internet connection".to_owned()),
            };
            let _ = tx.send(AppMsg::UpdateChecked { announce, result });
            ui.wake();
        });
        return;
    }

    if !is_packaged_process() {
        let _ = tx.send(AppMsg::UpdateChecked {
            announce,
            result: Err("update checks are only available in installed packages".to_owned()),
        });
        ui.wake();
        return;
    }

    let op = match store_context_for_hwnd(hwnd)
        .and_then(|ctx| ctx.GetAppAndOptionalStorePackageUpdatesAsync().map_err(format_win_error))
    {
        Ok(op) => op,
        Err(e) => {
            let _ = tx.send(AppMsg::UpdateChecked {
                announce,
                result: Err(e),
            });
            ui.wake();
            return;
        }
    };

    let tx_err = tx.clone();
    let ui_err = ui.clone();
    if let Err(e) = op.when(move |res| {
        let result = match res {
            Ok(updates) => match updates.Size() {
                Ok(0) => Ok(None),
                Ok(_) => {
                    let mandatory = updates
                        .into_iter()
                        .any(|u| u.Mandatory().unwrap_or(false));
                    Ok(Some(UpdateInfo::Store { mandatory }))
                }
                Err(e) => Err(format_win_error(e)),
            },
            Err(e) => Err(format_win_error(e)),
        };
        let _ = tx.send(AppMsg::UpdateChecked { announce, result });
        ui.wake();
    }) {
        let _ = tx_err.send(AppMsg::UpdateChecked {
            announce,
            result: Err(format_win_error(e)),
        });
        ui_err.wake();
    }
}

/// Fetches a fresh update list bound to `hwnd` right before invoking the native installer.
/// Must be called on the UI thread; delivers `AppMsg::StoreUpdatesReady` back to the UI thread.
pub(super) fn start_prepare_install(hwnd: isize, tx: Sender<AppMsg>, ui: Waker) {
    #[cfg(debug_assertions)]
    if let Some(mode) = mock_mode() {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(350));
            let _ = tx.send(AppMsg::StoreUpdatesReady(Ok(StorePendingUpdates {
                inner: StorePendingInner::Mock(mode),
            })));
            ui.wake();
        });
        return;
    }

    if !is_packaged_process() {
        let _ = tx.send(AppMsg::StoreUpdatesReady(Err(
            "Updates can only be installed in an installed package.".to_owned(),
        )));
        ui.wake();
        return;
    }

    let context = match store_context_for_hwnd(hwnd) {
        Ok(ctx) => ctx,
        Err(e) => {
            let _ = tx.send(AppMsg::StoreUpdatesReady(Err(e)));
            ui.wake();
            return;
        }
    };

    let op = match context.GetAppAndOptionalStorePackageUpdatesAsync() {
        Ok(op) => op,
        Err(e) => {
            let _ = tx.send(AppMsg::StoreUpdatesReady(Err(format_win_error(e))));
            ui.wake();
            return;
        }
    };

    let tx_err = tx.clone();
    let ui_err = ui.clone();
    if let Err(e) = op.when(move |res| {
        let result = match res {
            Ok(list) => {
                let updates: Vec<StorePackageUpdate> = list.into_iter().collect();
                Ok(StorePendingUpdates {
                    inner: StorePendingInner::Real { context, updates },
                })
            }
            Err(e) => Err(format_win_error(e)),
        };
        let _ = tx.send(AppMsg::StoreUpdatesReady(result));
        ui.wake();
    }) {
        let _ = tx_err.send(AppMsg::StoreUpdatesReady(Err(format_win_error(e))));
        ui_err.wake();
    }
}

/// Invokes `RequestDownloadAndInstallStorePackageUpdatesAsync` on the UI thread, streaming
/// progress updates and completion back via `AppMsg`.
pub(super) fn start_install(pending: StorePendingUpdates, tx: Sender<AppMsg>, ui: Waker) {
    let (context, updates) = match pending.inner {
        StorePendingInner::Real { context, updates } => (context, updates),
        #[cfg(debug_assertions)]
        StorePendingInner::Mock(mode) => {
            spawn_mock_install(mode, tx, ui);
            return;
        }
    };

    let iterable: IIterable<StorePackageUpdate> = updates
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>()
        .into();

    let op = match context.RequestDownloadAndInstallStorePackageUpdatesAsync(&iterable) {
        Ok(op) => op,
        Err(e) => {
            let _ = tx.send(AppMsg::UpdateInstallFinished(Err(format_win_error(e))));
            ui.wake();
            return;
        }
    };

    let tx_prog = tx.clone();
    let ui_prog = ui.clone();
    let progress_handler = AsyncOperationProgressHandler::new(
        move |_op, status: windows::core::Ref<'_, StorePackageUpdateStatus>| {
            if let Some(s) = status.as_ref() {
                let _ = tx_prog.send(AppMsg::UpdateProgress(map_progress(s)));
                ui_prog.wake();
            }
            Ok(())
        },
    );
    // Progress reporting is best-effort: even if attaching the handler fails, proceed with completion.
    let _ = op.SetProgress(&progress_handler);

    let tx_err = tx.clone();
    let ui_err = ui.clone();
    if let Err(e) = op.when(move |res| {
        let outcome = match res {
            Ok(r) => match r.OverallState() {
                Ok(state) => map_install_state(state),
                Err(e) => Err(format_win_error(e)),
            },
            Err(e) => Err(format_win_error(e)),
        };
        let _ = tx.send(AppMsg::UpdateInstallFinished(outcome));
        ui.wake();
    }) {
        let _ = tx_err.send(AppMsg::UpdateInstallFinished(Err(format_win_error(e))));
        ui_err.wake();
    }
}

#[cfg(debug_assertions)]
fn spawn_mock_install(mode: MockMode, tx: Sender<AppMsg>, ui: Waker) {
    std::thread::spawn(move || {
        const TOTAL_BYTES: u64 = 28_400_000;
        let send_progress = |phase, progress, downloaded_bytes, total_bytes| {
            let _ = tx.send(AppMsg::UpdateProgress(UpdateProgress {
                phase,
                progress,
                downloaded_bytes,
                total_bytes,
            }));
            ui.wake();
        };

        send_progress(UpdatePhase::Pending, None, 0, TOTAL_BYTES);
        std::thread::sleep(Duration::from_millis(1200));

        if mode == MockMode::Cancel {
            let _ = tx.send(AppMsg::UpdateInstallFinished(Ok(
                UpdateInstallOutcome::Canceled,
            )));
            ui.wake();
            return;
        }

        let steps = 25u32;
        for step in 1..=steps {
            let frac = step as f32 / steps as f32;
            let bytes = ((TOTAL_BYTES as f64) * (frac as f64)) as u64;
            send_progress(UpdatePhase::Downloading, Some(frac), bytes, TOTAL_BYTES);
            std::thread::sleep(Duration::from_millis(120));

            if mode == MockMode::Fail && step == 9 {
                let _ = tx.send(AppMsg::UpdateInstallFinished(Err(
                    "Battery is too low to install the update. Connect to power and try again."
                        .to_owned(),
                )));
                ui.wake();
                return;
            }
        }

        send_progress(UpdatePhase::Deploying, None, TOTAL_BYTES, TOTAL_BYTES);
        std::thread::sleep(Duration::from_millis(1500));

        let _ = tx.send(AppMsg::UpdateInstallFinished(Ok(
            UpdateInstallOutcome::Completed,
        )));
        ui.wake();
    });
}

fn map_progress(status: &StorePackageUpdateStatus) -> UpdateProgress {
    let phase = match status.PackageUpdateState {
        StorePackageUpdateState::Pending => UpdatePhase::Pending,
        StorePackageUpdateState::Downloading => UpdatePhase::Downloading,
        StorePackageUpdateState::Deploying | StorePackageUpdateState::Completed => {
            UpdatePhase::Deploying
        }
        _ => UpdatePhase::Pending,
    };

    let progress = if phase == UpdatePhase::Downloading {
        compute_download_fraction(
            status.TotalDownloadProgress,
            status.PackageBytesDownloaded,
            status.PackageDownloadSizeInBytes,
        )
    } else {
        None
    };

    UpdateProgress {
        phase,
        progress,
        downloaded_bytes: status.PackageBytesDownloaded,
        total_bytes: status.PackageDownloadSizeInBytes,
    }
}

fn compute_download_fraction(total_progress: f64, downloaded: u64, total: u64) -> Option<f32> {
    if total_progress.is_finite() && total_progress > 0.0 {
        Some((total_progress as f32).clamp(0.0, 1.0))
    } else if total > 0 {
        Some((downloaded as f64 / total as f64).clamp(0.0, 1.0) as f32)
    } else {
        None
    }
}

fn map_install_state(state: StorePackageUpdateState) -> Result<UpdateInstallOutcome, String> {
    match state {
        StorePackageUpdateState::Completed => Ok(UpdateInstallOutcome::Completed),
        StorePackageUpdateState::Canceled => Ok(UpdateInstallOutcome::Canceled),
        StorePackageUpdateState::ErrorLowBattery => {
            Err("Battery is too low to install the update. Connect to power and try again.".to_owned())
        }
        StorePackageUpdateState::ErrorWiFiRecommended | StorePackageUpdateState::ErrorWiFiRequired => {
            Err("A Wi-Fi connection is required to download this update.".to_owned())
        }
        _ => Err("The update could not be installed. Please try again later.".to_owned()),
    }
}

fn format_win_error(err: windows::core::Error) -> String {
    let code = err.code().0 as u32;
    match code {
        // ERROR_FILE_NOT_FOUND: package identity not associated with a published listing.
        0x8007_0002 => "update service could not find this package".to_owned(),
        // ERROR_INVALID_WINDOW_HANDLE
        0x8007_0578 => "application window was unavailable for the update service".to_owned(),
        // Common offline / network HRESULTs (WININET / HTTP / WINHTTP).
        0x8007_2EE7 | 0x8007_2EFD | 0x8007_2EE2 | 0x8007_04CF => {
            "no internet connection".to_owned()
        }
        _ => {
            let msg = err.message();
            let trimmed = msg.trim().trim_end_matches('.');
            if trimmed.is_empty() {
                format!("error 0x{code:08X}")
            } else {
                trimmed.to_owned()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_fraction_prefers_finite_total_progress() {
        assert_eq!(compute_download_fraction(0.45, 0, 0), Some(0.45));
        assert_eq!(compute_download_fraction(1.5, 0, 0), Some(1.0));
        assert_eq!(compute_download_fraction(f64::NAN, 50, 100), Some(0.5));
        assert_eq!(compute_download_fraction(0.0, 25, 100), Some(0.25));
        assert_eq!(compute_download_fraction(0.0, 0, 0), None);
    }

    #[test]
    fn install_state_maps_known_outcomes() {
        assert_eq!(
            map_install_state(StorePackageUpdateState::Completed),
            Ok(UpdateInstallOutcome::Completed)
        );
        assert_eq!(
            map_install_state(StorePackageUpdateState::Canceled),
            Ok(UpdateInstallOutcome::Canceled)
        );
        assert!(map_install_state(StorePackageUpdateState::ErrorLowBattery).is_err());
        assert!(map_install_state(StorePackageUpdateState::ErrorWiFiRequired).is_err());
        assert!(map_install_state(StorePackageUpdateState::OtherError).is_err());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn parse_mock_mode_handles_known_and_unknown_values() {
        assert_eq!(parse_mock_mode("ok"), Some(MockMode::Ok));
        assert_eq!(parse_mock_mode(" 1 "), Some(MockMode::Ok));
        assert_eq!(parse_mock_mode("AVAILABLE"), Some(MockMode::Ok));
        assert_eq!(parse_mock_mode("cancel"), Some(MockMode::Cancel));
        assert_eq!(parse_mock_mode("canceled"), Some(MockMode::Cancel));
        assert_eq!(parse_mock_mode("fail"), Some(MockMode::Fail));
        assert_eq!(parse_mock_mode("error"), Some(MockMode::Fail));
        assert_eq!(parse_mock_mode("offline"), Some(MockMode::Offline));
        assert_eq!(parse_mock_mode("uptodate"), Some(MockMode::UpToDate));
        assert_eq!(parse_mock_mode("up-to-date"), Some(MockMode::UpToDate));
        assert_eq!(parse_mock_mode("none"), Some(MockMode::UpToDate));
        assert_eq!(parse_mock_mode(""), None);
        assert_eq!(parse_mock_mode("bogus"), None);
    }
}
