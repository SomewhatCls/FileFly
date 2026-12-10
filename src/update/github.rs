//! GitHub Releases updater backend (`github-updater` feature).

use super::{FetchError, UpdateInfo, fetch_release, strip_v};
use crate::prelude::*;
use semver::Version;

/// Runs on a background thread. `Ok(None)` = newest release is already installed.
pub(super) fn fetch_latest() -> Result<Option<UpdateInfo>, String> {
    let rel = fetch_release("latest").map_err(|e| match e {
        FetchError::NotFound => "no releases have been published yet".to_owned(),
        other => other.to_string(),
    })?;
    let latest = Version::parse(strip_v(&rel.tag_name))
        .map_err(|e| format!("unreadable version tag '{}': {e}", rel.tag_name))?;
    let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    if latest <= current {
        return Ok(None);
    }

    #[cfg(target_os = "windows")]
    let file = rel.assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.ends_with(".msi") || (n.ends_with(".exe") && (n.contains("setup") || n.contains("install")))
    });
    #[cfg(target_os = "linux")]
    let file = rel.assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.ends_with(".appimage")
    });
    // Other targets have no installer to offer: fall back to the release page.
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let file: Option<&super::Asset> = None;

    let url = file.map(|a| a.browser_download_url.clone()).unwrap_or(rel.html_url);
    Ok(Some(UpdateInfo::GitHub {
        version: latest.to_string(),
        url,
    }))
}

pub(super) fn start_check(announce: bool, tx: Sender<AppMsg>, ui: Waker) {
    std::thread::spawn(move || {
        let _ = tx.send(AppMsg::UpdateChecked {
            announce,
            result: fetch_latest(),
        });
        ui.wake();
    });
}

pub(super) fn open_download(explorer: &mut Explorer, url: &str) {
    // Only hand GitHub links to the browser.
    if url.starts_with("https://github.com/") {
        explorer.win.ui.open_url(egui::OpenUrl::new_tab(url));
    } else {
        explorer.win.tabs[explorer.win.active]
            .error("Refusing to open a download link that isn't on github.com.");
    }
}
