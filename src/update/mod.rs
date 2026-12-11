//! Application update checking/installing and "What's new" release notes.
//!
//! Two mutually exclusive updater backends exist behind Cargo features:
//! - `github-updater` (default): checks GitHub Releases (filtering by platform/arch asset so
//!   staggered or skipped Linux builds never cause false prompts) and performs live in-app
//!   patching on Windows Inno Setup installs and writable Linux AppImages, falling back to
//!   browser download otherwise.
//! - `msstore-updater` (Windows packaged build): uses `Windows.Services.Store.StoreContext`
//!   with a native in-app download/install flow and Restart Manager relaunch.
//!
//! When neither feature is enabled, update checks are compiled out while "What's new" remains.

#[cfg(all(feature = "github-updater", feature = "msstore-updater"))]
compile_error!("Features `github-updater` and `msstore-updater` are mutually exclusive.");

#[cfg(feature = "github-updater")]
mod github;
#[cfg(all(windows, feature = "msstore-updater"))]
mod msstore;

#[cfg(feature = "github-updater")]
pub(crate) use github::{PreparedPatch, sweep_old_update_files};
#[cfg(not(feature = "github-updater"))]
pub(crate) fn sweep_old_update_files() {}

#[cfg(all(windows, feature = "msstore-updater"))]
pub(crate) use msstore::StorePendingUpdates;

use crate::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const REPO: &str = "SomewhatCls/FileFly";

/// Shown in the "What's new" popup when the running version has no release (or an empty description).
const NO_NOTES: &str = "This release has no release notes.";

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UpdateInfo {
    #[cfg(feature = "github-updater")]
    GitHub {
        version: String,
        /// The installer/AppImage asset if the release has one, otherwise the release page.
        url: String,
        /// Matched asset filename, when downloading a direct release asset.
        asset_name: Option<String>,
        /// Asset byte size reported by GitHub metadata.
        asset_size: u64,
        /// Expected SHA-256 hex digest from GitHub asset metadata, if available.
        sha256: Option<String>,
        /// True when this installation can self-patch in-app (Windows Inno install, writable
        /// Linux AppImage, or debug simulator); false falls back to opening `url` in the browser.
        can_patch: bool,
    },
    #[cfg(all(windows, feature = "msstore-updater"))]
    Store {
        #[allow(dead_code)]
        mandatory: bool,
    },
}

#[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdatePhase {
    /// Cancelling active file operations and persisting settings/index before hand-off.
    Preparing,
    /// Waiting for OS consent / connecting to start the download.
    Pending,
    /// Downloading the updated package or installer.
    Downloading,
    /// Applying the update (FileFly will close and restart shortly).
    Deploying,
}

#[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UpdateProgress {
    pub(crate) phase: UpdatePhase,
    /// `Some(0.0..=1.0)` when determinate, `None` for an indeterminate bar.
    pub(crate) progress: Option<f32>,
    pub(crate) downloaded_bytes: u64,
    pub(crate) total_bytes: u64,
}

#[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
impl UpdateProgress {
    pub(crate) fn preparing() -> Self {
        Self {
            phase: UpdatePhase::Preparing,
            progress: None,
            downloaded_bytes: 0,
            total_bytes: 0,
        }
    }

    pub(crate) fn pending() -> Self {
        Self {
            phase: UpdatePhase::Pending,
            progress: None,
            downloaded_bytes: 0,
            total_bytes: 0,
        }
    }
}

#[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// `Completed` is only constructed by `msstore-updater`, Linux AppImage fallback, or debug mock mode;
// `Canceled` is only constructed by `msstore-updater`.
#[allow(dead_code)]
pub(crate) enum UpdateInstallOutcome {
    Completed,
    Canceled,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum UpdateState {
    Idle,
    #[cfg_attr(
        not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))),
        allow(dead_code)
    )]
    Checking,
    UpToDate,
    Available(UpdateInfo),
    /// User clicked Update; showing the warning dialog before cancelling file ops & installing.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    ConfirmInstall(UpdateInfo),
    /// Actively preparing, downloading, or deploying the update until restart.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    Updating {
        info: UpdateInfo,
        progress: UpdateProgress,
    },
    /// The updater failed after the user confirmed; shown in a modal with Retry / Close.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    InstallFailed {
        info: UpdateInfo,
        error: String,
    },
    Failed(String),
}

/// The "What's new" popup: loading, or what GitHub says changed.
pub(crate) enum WhatsNew {
    Loading,
    Ready { version: String, notes: String },
    Failed(String),
}

#[derive(Serialize, Deserialize)]
pub(super) struct Release {
    #[allow(dead_code)]
    pub(super) tag_name: String,
    #[allow(dead_code)]
    pub(super) html_url: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) draft: bool,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) prerelease: bool,
    #[allow(dead_code)]
    pub(super) assets: Vec<Asset>,
    /// The release description (the changelog).
    pub(super) body: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Asset {
    #[allow(dead_code)]
    pub(super) name: String,
    #[allow(dead_code)]
    pub(super) browser_download_url: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) size: u64,
    /// GitHub Releases API digest (e.g. `"sha256:..."`), if present.
    #[serde(default)]
    #[allow(dead_code)]
    pub(super) digest: Option<String>,
}

/// Why a release lookup failed. Callers decide what to do from the variant, never from the message text.
#[derive(Debug)]
pub(super) enum FetchError {
    /// HTTP 404: the requested release (or tag) doesn't exist.
    NotFound,
    /// HTTP 403/429.
    RateLimited,
    /// Transport errors, timeouts, unreadable JSON and any other status.
    Other(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("release not found"),
            Self::RateLimited => f.write_str("GitHub rate limit reached, try again later"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

/// `v1.2.3` -> `1.2.3`. Strips exactly one leading `v`.
#[cfg(feature = "github-updater")]
pub(super) fn strip_v(tag: &str) -> &str {
    tag.strip_prefix('v').unwrap_or(tag)
}

/// Runs on a background thread. `which` is `latest` or `tags/<tag>`.
pub(super) fn fetch_release(which: &str) -> Result<Release, FetchError> {
    ureq::get(&format!("https://api.github.com/repos/{REPO}/releases/{which}"))
        .header("User-Agent", concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .config()
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => FetchError::NotFound,
            ureq::Error::StatusCode(403 | 429) => FetchError::RateLimited,
            other => FetchError::Other(other.to_string()),
        })?
        .body_mut()
        .read_json::<Release>()
        .map_err(|e| FetchError::Other(e.to_string()))
}

/// The release notes of the running version. Returns (version, notes).
/// A version without a published release (like a dev build) or with an empty description gets a
/// "no release notes" placeholder; any other failure (network, rate limit, ...) is reported as an error.
fn fetch_release_notes() -> Result<(String, String), String> {
    let current = env!("CARGO_PKG_VERSION");
    match fetch_release(&format!("tags/v{current}")) {
        Ok(rel) => {
            let notes = rel
                .body
                .filter(|b| !b.trim().is_empty())
                .unwrap_or_else(|| NO_NOTES.to_owned());
            Ok((current.to_owned(), notes))
        }
        Err(FetchError::NotFound) => Ok((current.to_owned(), NO_NOTES.to_owned())),
        Err(e) => Err(e.to_string()),
    }
}

impl UpdateState {
    /// True while an update confirmation, installation overlay, or install error modal is open
    /// and should block background shortcuts and stale check results.
    pub(crate) fn is_blocking(&self) -> bool {
        #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
        {
            matches!(
                self,
                UpdateState::ConfirmInstall(_)
                    | UpdateState::Updating { .. }
                    | UpdateState::InstallFailed { .. }
            )
        }
        #[cfg(not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))))]
        {
            false
        }
    }

    /// Applies a completed update-check result and returns an optional banner notice to display.
    /// Offline/network errors and up-to-date checks never produce a banner.
    pub(crate) fn apply_check_result(
        &mut self,
        announce: bool,
        result: Result<Option<UpdateInfo>, String>,
    ) -> Option<Notice> {
        // Never overwrite an active install/confirmation modal with a stale check result.
        if self.is_blocking() {
            return None;
        }
        let notice = if let (true, Ok(Some(info))) = (announce, &result) {
            #[cfg(feature = "github-updater")]
            {
                let UpdateInfo::GitHub {
                    version, can_patch, ..
                } = info;
                let button = if *can_patch { "Update" } else { "Download" };
                Some(
                    Notice::info(format!("Version {version} is available!"))
                        .with_button(button, Action::ApplyUpdate),
                )
            }
            #[cfg(all(windows, feature = "msstore-updater"))]
            {
                let UpdateInfo::Store { .. } = info;
                Some(
                    Notice::info("A newer version of FileFly is available!")
                        .with_button("Update", Action::ApplyUpdate),
                )
            }
            #[cfg(not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))))]
            {
                let _ = info;
                None
            }
        } else {
            None
        };
        *self = match result {
            Ok(None) => UpdateState::UpToDate,
            Ok(Some(info)) => UpdateState::Available(info),
            Err(e) => UpdateState::Failed(e),
        };
        notice
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn begin_confirm(&mut self) {
        if let UpdateState::Available(info) = self.clone() {
            *self = UpdateState::ConfirmInstall(info);
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn cancel_confirm(&mut self) {
        if let UpdateState::ConfirmInstall(info) = self.clone() {
            *self = UpdateState::Available(info);
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn begin_preparing(&mut self) -> bool {
        let info = match self.clone() {
            UpdateState::ConfirmInstall(info) | UpdateState::InstallFailed { info, .. } => info,
            _ => return false,
        };
        *self = UpdateState::Updating {
            info,
            progress: UpdateProgress::preparing(),
        };
        true
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn mark_pending(&mut self) -> Option<UpdateInfo> {
        match self {
            UpdateState::Updating { info, progress } => {
                *progress = UpdateProgress::pending();
                Some(info.clone())
            }
            _ => None,
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn set_progress(&mut self, next: UpdateProgress) {
        if let UpdateState::Updating { progress, .. } = self {
            *progress = next;
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn finish_install(
        &mut self,
        result: Result<UpdateInstallOutcome, String>,
    ) -> Option<Notice> {
        let info = match self {
            UpdateState::Updating { info, .. } => info.clone(),
            _ => return None,
        };
        match result {
            Ok(UpdateInstallOutcome::Completed) => {
                *self = UpdateState::UpToDate;
                Some(Notice::info(
                    "Update installed. Restart FileFly if it did not restart automatically.",
                ))
            }
            Ok(UpdateInstallOutcome::Canceled) => {
                *self = UpdateState::Available(info);
                None
            }
            Err(error) => {
                *self = UpdateState::InstallFailed { info, error };
                None
            }
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn dismiss_install_error(&mut self) {
        if let UpdateState::InstallFailed { info, .. } = self.clone() {
            *self = UpdateState::Available(info);
        }
    }
}

impl Explorer {
    /// True while an update confirmation, installation overlay, or install error modal is open
    /// and should block background shortcuts.
    pub(crate) fn is_update_blocking(&self) -> bool {
        self.core.update.is_blocking()
    }

    #[cfg(all(windows, feature = "msstore-updater"))]
    fn live_hwnd(&self) -> Option<isize> {
        self.win
            .native
            .as_ref()
            .map(NativeWindow::id)
            .filter(|&h| h != 0)
            .or_else(|| {
                self.each_window()
                    .into_iter()
                    .find_map(|w| w.native.as_ref().map(NativeWindow::id).filter(|&h| h != 0))
            })
    }

    pub(crate) fn check_for_update(&mut self, announce: bool) {
        if matches!(self.core.update, UpdateState::Checking) || self.is_update_blocking() {
            return;
        }

        #[cfg(feature = "github-updater")]
        {
            self.core.update = UpdateState::Checking;
            let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
            github::start_check(announce, tx, ui);
        }

        #[cfg(all(windows, feature = "msstore-updater"))]
        {
            let Some(hwnd) = self.live_hwnd() else {
                if !announce {
                    self.core.update = UpdateState::Failed("application window is not ready".to_owned());
                }
                return;
            };
            self.core.update = UpdateState::Checking;
            let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
            msstore::start_check(hwnd, announce, tx, ui);
        }

        #[cfg(not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))))]
        {
            let _ = announce;
        }
    }

    /// Opens the "What's new" popup and loads the release notes (only now: nothing contacts GitHub
    /// before the user asks).
    pub(crate) fn open_whats_new(&mut self) {
        // A fetch is already in flight; don't start a second one.
        if matches!(self.win.whats_new, Some(WhatsNew::Loading)) {
            return;
        }
        self.win.whats_new = Some(WhatsNew::Loading);
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        std::thread::spawn(move || {
            let _ = tx.send(AppMsg::ReleaseNotes(fetch_release_notes()));
            ui.wake();
        });
    }

    /// The popup was closed: the button has done its job.
    pub(crate) fn close_whats_new(&mut self) {
        self.win.whats_new = None;
        self.core.settings.whats_new_seen = env!("CARGO_PKG_VERSION").to_owned();
        save_settings(&self.core.settings);
    }

    pub(crate) fn update_checked(
        &mut self,
        announce: bool,
        result: Result<Option<UpdateInfo>, String>,
    ) {
        if let Some(notice) = self.core.update.apply_check_result(announce, result) {
            self.core.update_banner = Some(notice);
            self.core.waker.wake();
        } else if matches!(self.core.update, UpdateState::UpToDate) {
            self.core.update_banner = None;
            self.core.waker.wake();
        }
    }

    /// Starts the update action for whichever backend is active:
    /// opens the confirmation warning modal for live-patchable builds, or opens the GitHub
    /// download URL in the browser when in-app patching isn't available.
    pub(crate) fn apply_update(&mut self) {
        #[cfg(feature = "github-updater")]
        {
            let UpdateState::Available(UpdateInfo::GitHub { url, can_patch, .. }) =
                self.core.update.clone()
            else {
                return;
            };
            if can_patch {
                self.core.update.begin_confirm();
            } else {
                self.core.update_banner = None;
                self.core.waker.wake();
                github::open_download(self, &url);
            }
        }
        #[cfg(all(windows, feature = "msstore-updater"))]
        {
            self.core.update.begin_confirm();
        }
    }

    /// User confirmed the warning dialog (or clicked Retry after an install failure).
    /// Cancels all running file operations, waits for temporary files to clean up off the UI
    /// thread, and then hands off to `update_prepared` on the UI thread.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn confirm_update_install(&mut self) {
        if !self.core.update.begin_preparing() {
            return;
        }
        self.core.update_banner = None;
        // Repaint any other open FileFly windows immediately so their blocking overlay appears too.
        self.core.waker.wake();
        // Cancel every ongoing file operation cleanly before FileFly closes to patch itself.
        for op in &self.core.ops {
            op.progress.cancel.store(true, AO::Relaxed);
        }
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        std::thread::spawn(move || {
            wait_for_temps(Duration::from_secs(3));
            let _ = tx.send(AppMsg::UpdatePrepared);
            ui.wake();
        });
    }

    /// User dismissed or cancelled the confirmation warning dialog.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn cancel_update_confirm(&mut self) {
        self.core.update.cancel_confirm();
    }

    /// Called on the UI thread after cancelled file operations have finished cleaning up their
    /// temp items. Persists settings/index and kicks off the active updater backend.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn update_prepared(&mut self) {
        let Some(info) = self.core.update.mark_pending() else {
            return;
        };

        // Persist session, settings, and folder-size index so a sudden restart loses nothing.
        if self.owns_session() && !self.win.session_ended && !self.core.settings.session_readonly {
            self.core.settings.session = self.session_snapshot();
        }
        save_settings(&self.core.settings);
        if let Some(ix) = &self.core.indexer {
            ix.save_if_dirty(true);
        }

        #[cfg(feature = "github-updater")]
        {
            let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
            github::start_patch(info, tx, ui);
        }

        #[cfg(all(windows, feature = "msstore-updater"))]
        {
            let Some(hwnd) = self.live_hwnd() else {
                self.core.update = UpdateState::InstallFailed {
                    info,
                    error: "Application window is no longer available.".to_owned(),
                };
                return;
            };

            msstore::register_app_restart();
            let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
            msstore::start_prepare_install(hwnd, tx, ui);
        }
    }

    /// GitHub patch artifact was downloaded, verified, and staged; launch the installer or
    /// relaunch the updated AppImage and exit cleanly.
    #[cfg(feature = "github-updater")]
    pub(crate) fn github_patch_ready(&mut self, result: Result<PreparedPatch, String>) {
        if !matches!(self.core.update, UpdateState::Updating { .. }) {
            return;
        }
        match result {
            Err(error) => {
                self.update_install_finished(Err(error));
            }
            #[cfg(debug_assertions)]
            Ok(PreparedPatch::MockCompleted) => {
                self.update_install_finished(Ok(UpdateInstallOutcome::Completed));
            }
            #[cfg(target_os = "windows")]
            Ok(PreparedPatch::WindowsInstaller(path)) => {
                // Persist latest session/settings right before handing off to Inno Setup.
                if self.owns_session()
                    && !self.win.session_ended
                    && !self.core.settings.session_readonly
                {
                    self.core.settings.session = self.session_snapshot();
                }
                save_settings(&self.core.settings);

                // Spawn the silent installer BEFORE tearing down this process so if spawning
                // fails (e.g. AV block), FileFly stays alive and shows the retry dialog.
                if let Err(error) = github::launch_windows_installer(&path) {
                    self.update_install_finished(Err(error));
                    return;
                }
                for w in self.each_window() {
                    if let Some(n) = &w.native {
                        hide_window(n);
                    }
                }
                self.shutdown();
                terminate_now();
            }
            #[cfg(target_os = "linux")]
            Ok(PreparedPatch::LinuxAppImage(path)) => {
                if self.owns_session()
                    && !self.win.session_ended
                    && !self.core.settings.session_readonly
                {
                    self.core.settings.session = self.session_snapshot();
                }
                for w in self.each_window() {
                    if let Some(n) = &w.native {
                        hide_window(n);
                    }
                }
                // Release peer registration & flush everything before exec() replaces this process.
                self.shutdown();
                if let Err(_e) = github::exec_linux_appimage(&path) {
                    // The AppImage on disk is already atomically updated; inform the user if exec failed.
                    self.update_install_finished(Ok(UpdateInstallOutcome::Completed));
                }
            }
        }
    }

    /// Fresh Store update handles arrived on the UI thread; launch the native download & install.
    #[cfg(all(windows, feature = "msstore-updater"))]
    pub(crate) fn store_updates_ready(&mut self, result: Result<StorePendingUpdates, String>) {
        let info = match &self.core.update {
            UpdateState::Updating { info, .. } => info.clone(),
            _ => {
                msstore::unregister_app_restart();
                return;
            }
        };

        match result {
            Ok(pending) if pending.is_empty() => {
                msstore::unregister_app_restart();
                self.core.update = UpdateState::UpToDate;
                self.core.update_banner = Some(Notice::info("FileFly is already up to date."));
                self.core.waker.wake();
            }
            Ok(pending) => {
                let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
                msstore::start_install(pending, tx, ui);
            }
            Err(error) => {
                msstore::unregister_app_restart();
                self.core.update = UpdateState::InstallFailed { info, error };
            }
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn update_progress(&mut self, next: UpdateProgress) {
        self.core.update.set_progress(next);
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn update_install_finished(&mut self, result: Result<UpdateInstallOutcome, String>) {
        #[cfg(all(windows, feature = "msstore-updater"))]
        msstore::unregister_app_restart();
        if let Some(notice) = self.core.update.finish_install(result) {
            self.core.update_banner = Some(notice);
            self.core.waker.wake();
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn dismiss_install_error(&mut self) {
        self.core.update.dismiss_install_error();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_and_uptodate_checks_never_show_banner() {
        let mut state = UpdateState::Checking;
        let notice = state.apply_check_result(true, Err("no internet connection".to_owned()));
        assert!(notice.is_none(), "offline error on startup must not show a banner");
        assert_eq!(state, UpdateState::Failed("no internet connection".to_owned()));

        let notice = state.apply_check_result(true, Ok(None));
        assert!(notice.is_none());
        assert_eq!(state, UpdateState::UpToDate);
    }

    #[cfg(feature = "github-updater")]
    #[test]
    fn github_available_update_announces_with_matching_button_label() {
        let patchable = UpdateInfo::GitHub {
            version: "9.9.9".to_owned(),
            url: "https://github.com/SomewhatCls/FileFly/releases/download/v9.9.9/FileFlyInstaller.exe".to_owned(),
            asset_name: Some("FileFlyInstaller.exe".to_owned()),
            asset_size: 1000,
            sha256: None,
            can_patch: true,
        };
        let fallback = UpdateInfo::GitHub {
            version: "9.9.9".to_owned(),
            url: "https://github.com/SomewhatCls/FileFly/releases/download/v9.9.9/FileFlyInstaller.exe".to_owned(),
            asset_name: Some("FileFlyInstaller.exe".to_owned()),
            asset_size: 1000,
            sha256: None,
            can_patch: false,
        };

        let mut state = UpdateState::Checking;
        assert!(state.apply_check_result(false, Ok(Some(patchable.clone()))).is_none());
        assert_eq!(state, UpdateState::Available(patchable.clone()));

        let notice = state
            .apply_check_result(true, Ok(Some(patchable)))
            .expect("startup check with patchable update should show banner");
        assert_eq!(notice.kind, NoticeKind::Info);
        assert!(notice.text.contains("9.9.9"));
        assert_eq!(notice.button.expect("button").label, "Update");

        let notice = state
            .apply_check_result(true, Ok(Some(fallback)))
            .expect("startup check with fallback update should show banner");
        assert_eq!(notice.button.expect("button").label, "Download");
    }

    #[cfg(all(windows, feature = "msstore-updater"))]
    #[test]
    fn msstore_available_update_banner_is_generic() {
        let info = UpdateInfo::Store { mandatory: false };
        let mut state = UpdateState::Checking;
        let notice = state
            .apply_check_result(true, Ok(Some(info.clone())))
            .expect("startup check with update should show banner");
        assert_eq!(notice.kind, NoticeKind::Info);
        assert_eq!(notice.text, "A newer version of FileFly is available!");
        assert!(!notice.text.to_ascii_lowercase().contains("msix"));
        assert!(!notice.text.to_ascii_lowercase().contains("store"));
        let btn = notice.button.expect("banner should have Update button");
        assert_eq!(btn.label, "Update");
        assert!(matches!(btn.action, Action::ApplyUpdate));
        assert_eq!(state, UpdateState::Available(info));
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    fn sample_update_info() -> UpdateInfo {
        #[cfg(feature = "github-updater")]
        {
            UpdateInfo::GitHub {
                version: "9.9.9".to_owned(),
                url: "https://github.com/SomewhatCls/FileFly/releases/download/v9.9.9/FileFlyInstaller.exe".to_owned(),
                asset_name: Some("FileFlyInstaller.exe".to_owned()),
                asset_size: 1000,
                sha256: None,
                can_patch: true,
            }
        }
        #[cfg(all(windows, feature = "msstore-updater"))]
        {
            UpdateInfo::Store { mandatory: false }
        }
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    #[test]
    fn confirm_cancel_and_stale_check_blocking() {
        let info = sample_update_info();
        let mut state = UpdateState::Available(info.clone());
        assert!(!state.is_blocking());

        state.begin_confirm();
        assert_eq!(state, UpdateState::ConfirmInstall(info.clone()));
        assert!(state.is_blocking());

        // Stale check results arriving while blocking must be ignored completely.
        let stale = state.apply_check_result(true, Err("offline".to_owned()));
        assert!(stale.is_none());
        assert_eq!(state, UpdateState::ConfirmInstall(info.clone()));

        state.cancel_confirm();
        assert_eq!(state, UpdateState::Available(info));
        assert!(!state.is_blocking());
    }

    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    #[test]
    fn install_progress_cancel_fail_retry_and_complete() {
        let info = sample_update_info();
        let mut state = UpdateState::Available(info.clone());

        // Progress outside Updating is ignored.
        state.set_progress(UpdateProgress {
            phase: UpdatePhase::Downloading,
            progress: Some(0.5),
            downloaded_bytes: 50,
            total_bytes: 100,
        });
        assert_eq!(state, UpdateState::Available(info.clone()));

        // Confirm -> Preparing -> Pending -> Downloading -> Canceled.
        state.begin_confirm();
        assert!(state.begin_preparing());
        assert!(state.is_blocking());
        assert_eq!(
            state,
            UpdateState::Updating {
                info: info.clone(),
                progress: UpdateProgress::preparing(),
            }
        );
        assert_eq!(state.mark_pending(), Some(info.clone()));
        let dl = UpdateProgress {
            phase: UpdatePhase::Downloading,
            progress: Some(0.4),
            downloaded_bytes: 400,
            total_bytes: 1000,
        };
        state.set_progress(dl.clone());
        assert_eq!(
            state,
            UpdateState::Updating {
                info: info.clone(),
                progress: dl,
            }
        );
        assert!(state.finish_install(Ok(UpdateInstallOutcome::Canceled)).is_none());
        assert_eq!(state, UpdateState::Available(info.clone()));
        assert!(!state.is_blocking());

        // Fail -> InstallFailed -> Dismiss -> Available.
        state.begin_confirm();
        assert!(state.begin_preparing());
        assert!(state.finish_install(Err("integrity failed".to_owned())).is_none());
        assert!(state.is_blocking());
        assert_eq!(
            state,
            UpdateState::InstallFailed {
                info: info.clone(),
                error: "integrity failed".to_owned(),
            }
        );
        state.dismiss_install_error();
        assert_eq!(state, UpdateState::Available(info.clone()));

        // Fail again and retry directly from InstallFailed -> Completed.
        state.begin_confirm();
        assert!(state.begin_preparing());
        state.finish_install(Err("network dropped".to_owned()));
        assert!(state.begin_preparing());
        assert_eq!(
            state,
            UpdateState::Updating {
                info: info.clone(),
                progress: UpdateProgress::preparing(),
            }
        );

        let notice = state
            .finish_install(Ok(UpdateInstallOutcome::Completed))
            .expect("completed install should produce restart fallback notice");
        assert_eq!(notice.kind, NoticeKind::Info);
        assert_eq!(state, UpdateState::UpToDate);
        assert!(!state.is_blocking());
    }
}
