//! GitHub Releases updater backend (`github-updater` feature).
//!
//! Checks recent GitHub Releases and selects the newest release that actually provides a
//! matching installer/AppImage for the current OS and CPU architecture (so staggered or
//! skipped Linux builds never produce false update prompts).
//!
//! When running from a supported installation (Windows Inno Setup install or writable Linux
//! AppImage), supports live in-app downloading with progress, SHA-256 verification, and
//! automatic patching/relaunch. Otherwise falls back to opening the download URL in the browser.

use super::{
    Asset, FetchError, REPO, Release, UpdateInfo, UpdatePhase, UpdateProgress, strip_v,
};
use crate::prelude::*;
use ring::digest::{Context as DigestContext, SHA256};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::process::Command;
use std::time::{Duration, Instant};

/// Patch artifact verified and staged on disk, ready for the UI thread to shut down cleanly
/// and hand off to the installer or relaunched binary.
pub(crate) enum PreparedPatch {
    #[cfg(target_os = "windows")]
    WindowsInstaller(PathBuf),
    #[cfg(target_os = "linux")]
    LinuxAppImage(PathBuf),
    #[cfg(debug_assertions)]
    MockCompleted,
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MockMode {
    Ok,
    Fail,
    DownloadOnly,
    Offline,
    UpToDate,
}

#[cfg(debug_assertions)]
fn mock_mode() -> Option<MockMode> {
    let val = std::env::var("FILEFLY_MOCK_UPDATE").ok()?;
    parse_mock_mode(&val)
}

#[cfg(debug_assertions)]
fn parse_mock_mode(val: &str) -> Option<MockMode> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "ok" | "available" => Some(MockMode::Ok),
        "fail" | "error" => Some(MockMode::Fail),
        "download" | "fallback" => Some(MockMode::DownloadOnly),
        "offline" => Some(MockMode::Offline),
        "uptodate" | "up-to-date" | "none" => Some(MockMode::UpToDate),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetOs {
    Windows,
    Linux,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetArch {
    X86_64,
    Aarch64,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TargetPlatform {
    os: TargetOs,
    arch: TargetArch,
}

impl TargetPlatform {
    fn current() -> Self {
        let os = if cfg!(target_os = "windows") {
            TargetOs::Windows
        } else if cfg!(target_os = "linux") {
            TargetOs::Linux
        } else {
            TargetOs::Other
        };
        let arch = if cfg!(target_arch = "x86_64") {
            TargetArch::X86_64
        } else if cfg!(target_arch = "aarch64") {
            TargetArch::Aarch64
        } else {
            TargetArch::Other
        };
        Self { os, arch }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectedRelease {
    version: String,
    url: String,
    asset_name: Option<String>,
    asset_size: u64,
    sha256: Option<String>,
}

/// Parses GitHub's `"sha256:<64 hex chars>"` asset digest into normalized lowercase hex.
fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Checks whether a filename's architecture hint (if any) is compatible with `target`.
/// Arch-neutral names (like `FileFlyInstaller.exe`) match `x86_64`, and on Windows also `aarch64`
/// because Windows 11 ARM64 runs x64compatible installers.
fn arch_matches(lower_name: &str, target: TargetPlatform) -> bool {
    let mentions_arm = lower_name.contains("arm64") || lower_name.contains("aarch64");
    let mentions_x64 = lower_name.contains("x86_64")
        || lower_name.contains("amd64")
        || lower_name.contains("x64")
        || lower_name.contains("win64");
    let mentions_x86 = (lower_name.contains("x86") && !lower_name.contains("x86_64"))
        || lower_name.contains("i686")
        || lower_name.contains("win32");

    match target.arch {
        TargetArch::X86_64 => !mentions_arm && !mentions_x86,
        TargetArch::Aarch64 => {
            if mentions_arm {
                true
            } else if mentions_x64 || mentions_x86 {
                false
            } else {
                // Arch-neutral names are compatible on Windows (`x64compatible`), but on Linux
                // an unmarked AppImage is almost always x86_64 and won't run natively on arm64.
                target.os == TargetOs::Windows
            }
        }
        TargetArch::Other => !mentions_arm && !mentions_x64 && !mentions_x86,
    }
}

fn find_platform_asset(assets: &[Asset], target: TargetPlatform) -> Option<&Asset> {
    match target.os {
        TargetOs::Windows => {
            // Prefer Inno Setup `.exe` installer over `.msi` when both are present.
            let exe = assets.iter().find(|a| {
                let n = a.name.to_ascii_lowercase();
                n.ends_with(".exe")
                    && (n.contains("setup") || n.contains("install"))
                    && arch_matches(&n, target)
            });
            exe.or_else(|| {
                assets.iter().find(|a| {
                    let n = a.name.to_ascii_lowercase();
                    n.ends_with(".msi") && arch_matches(&n, target)
                })
            })
        }
        TargetOs::Linux => assets.iter().find(|a| {
            let n = a.name.to_ascii_lowercase();
            n.ends_with(".appimage") && arch_matches(&n, target)
        }),
        TargetOs::Other => None,
    }
}

/// Selects the highest stable release newer than `current` that has a downloadable build for
/// `target`. On Windows and Linux, releases without a matching platform asset are skipped so
/// staggered or Windows-only releases never produce false update banners on Linux.
fn select_latest_release(
    releases: &[Release],
    current: &Version,
    target: TargetPlatform,
) -> Option<SelectedRelease> {
    let mut best: Option<(Version, SelectedRelease)> = None;

    for rel in releases {
        if rel.draft || rel.prerelease {
            continue;
        }
        let Ok(ver) = Version::parse(strip_v(&rel.tag_name)) else {
            continue;
        };
        if ver <= *current {
            continue;
        }

        let candidate = match target.os {
            TargetOs::Windows | TargetOs::Linux => {
                let Some(asset) = find_platform_asset(&rel.assets, target) else {
                    continue;
                };
                SelectedRelease {
                    version: ver.to_string(),
                    url: asset.browser_download_url.clone(),
                    asset_name: Some(asset.name.clone()),
                    asset_size: asset.size,
                    sha256: parse_sha256_digest(asset.digest.as_deref()),
                }
            }
            TargetOs::Other => SelectedRelease {
                version: ver.to_string(),
                url: rel.html_url.clone(),
                asset_name: None,
                asset_size: 0,
                sha256: None,
            },
        };

        if best.as_ref().is_none_or(|(best_ver, _)| ver > *best_ver) {
            best = Some((ver, candidate));
        }
    }

    best.map(|(_, sel)| sel)
}

#[derive(Deserialize)]
struct ReleasesCache {
    etag: String,
    releases: Vec<Release>,
}

#[derive(Serialize)]
struct ReleasesCacheRef<'a> {
    etag: &'a str,
    releases: &'a [Release],
}

/// Stored directly in `app_dir()` (outside `app_dir()/updates`, which `sweep_old_update_files` clears).
fn releases_cache_path() -> PathBuf {
    app_dir().join("update-cache.json")
}

fn load_releases_cache(path: &Path) -> Option<ReleasesCache> {
    let bytes = fs::read(path).ok()?;
    let cache: ReleasesCache = serde_json::from_slice(&bytes).ok()?;
    if cache.etag.trim().is_empty() {
        return None;
    }
    Some(cache)
}

fn save_releases_cache(path: &Path, etag: &str, releases: &[Release]) {
    let Ok(bytes) = serde_json::to_vec(&ReleasesCacheRef { etag, releases }) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    if fs::write(&tmp, &bytes).is_ok() && fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn fetch_recent_releases() -> Result<Vec<Release>, FetchError> {
    let cache_path = releases_cache_path();
    let cache = load_releases_cache(&cache_path);

    let mut req = ureq::get(&format!(
        "https://api.github.com/repos/{REPO}/releases?per_page=15"
    ))
    .header(
        "User-Agent",
        concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")),
    )
    .header("Accept", "application/vnd.github+json")
    .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(cached) = &cache {
        req = req.header("If-None-Match", &cached.etag);
    }

    let mut response = req
        .config()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .call()
        .map_err(|e| FetchError::Other(e.to_string()))?;

    match response.status().as_u16() {
        304 => match cache {
            Some(cached) => Ok(cached.releases),
            None => Err(FetchError::Other("unexpected 304 Not Modified".to_owned())),
        },
        200 => {
            let etag = response
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let releases = response
                .body_mut()
                .read_json::<Vec<Release>>()
                .map_err(|e| FetchError::Other(e.to_string()))?;
            if let Some(etag) = etag {
                save_releases_cache(&cache_path, &etag, &releases);
            }
            Ok(releases)
        }
        404 => Err(FetchError::NotFound),
        403 | 429 => Err(FetchError::RateLimited),
        status => Err(FetchError::Other(format!("http status: {status}"))),
    }
}

/// Matches Inno Setup uninstaller executable names (`unins000.exe`, `unins001.exe`, …).
#[cfg(any(target_os = "windows", test))]
fn is_inno_uninstaller_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(digits) = lower
        .strip_prefix("unins")
        .and_then(|rest| rest.strip_suffix(".exe"))
    else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// True on Windows when the running `FileFly.exe` sits beside an Inno Setup uninstaller
/// (`unins000.exe`, `unins001.exe`, …), meaning it was installed with the GitHub installer
/// and can be live-patched.
#[cfg(target_os = "windows")]
fn has_inno_uninstaller() -> bool {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return false;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(is_inno_uninstaller_name)
            && entry.path().is_file()
    })
}

/// Returns the writable `.AppImage` path on Linux when running from an AppImage whose parent
/// directory allows creating and atomically renaming a sibling temp file.
#[cfg(target_os = "linux")]
fn writable_appimage_path() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("APPIMAGE")?);
    if !path.is_file() {
        return None;
    }
    let dir = path.parent()?;
    // Probe write permission safely without modifying the AppImage itself.
    let probe = dir.join(format!(".FileFly-probe-{}.tmp", std::process::id()));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .ok()?;
    drop(file);
    let _ = fs::remove_file(&probe);
    Some(path)
}

fn can_self_patch_asset(asset_name: Option<&str>) -> bool {
    let Some(name) = asset_name else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    #[cfg(target_os = "windows")]
    {
        (lower.ends_with(".exe") || lower.ends_with(".msi")) && has_inno_uninstaller()
    }
    #[cfg(target_os = "linux")]
    {
        lower.ends_with(".appimage") && writable_appimage_path().is_some()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = lower;
        false
    }
}

/// Runs on a background thread. `Ok(None)` = newest release for this platform is already installed.
pub(super) fn fetch_latest() -> Result<Option<UpdateInfo>, String> {
    let releases = match fetch_recent_releases() {
        Ok(list) => list,
        Err(FetchError::NotFound) => return Ok(None),
        Err(other) => return Err(other.to_string()),
    };
    let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    let Some(sel) = select_latest_release(&releases, &current, TargetPlatform::current()) else {
        return Ok(None);
    };
    let can_patch = can_self_patch_asset(sel.asset_name.as_deref());
    Ok(Some(UpdateInfo::GitHub {
        version: sel.version,
        url: sel.url,
        asset_name: sel.asset_name,
        asset_size: sel.asset_size,
        sha256: sel.sha256,
        can_patch,
    }))
}

pub(super) fn start_check(announce: bool, tx: Sender<AppMsg>, ui: Waker) {
    #[cfg(debug_assertions)]
    if let Some(mode) = mock_mode() {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            let result = match mode {
                MockMode::Ok | MockMode::Fail => Ok(Some(UpdateInfo::GitHub {
                    version: "9999.0.0".to_owned(),
                    url: format!("https://github.com/{REPO}/releases/latest"),
                    asset_name: Some("FileFlyInstaller.exe".to_owned()),
                    asset_size: 28_400_000,
                    sha256: None,
                    can_patch: true,
                })),
                MockMode::DownloadOnly => Ok(Some(UpdateInfo::GitHub {
                    version: "9999.0.0".to_owned(),
                    url: format!("https://github.com/{REPO}/releases/latest"),
                    asset_name: Some("FileFlyInstaller.exe".to_owned()),
                    asset_size: 28_400_000,
                    sha256: None,
                    can_patch: false,
                })),
                MockMode::UpToDate => Ok(None),
                MockMode::Offline => Err("no internet connection".to_owned()),
            };
            let _ = tx.send(AppMsg::UpdateChecked { announce, result });
            ui.wake();
        });
        return;
    }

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

/// Downloads, verifies, and stages the GitHub release asset on a background thread, streaming
/// progress via `AppMsg::UpdateProgress` and delivering `AppMsg::GitHubPatchReady` when ready.
pub(super) fn start_patch(info: UpdateInfo, tx: Sender<AppMsg>, ui: Waker) {
    #[cfg(debug_assertions)]
    if let Some(mode) = mock_mode() {
        spawn_mock_patch(mode, tx, ui);
        return;
    }

    let UpdateInfo::GitHub {
        version,
        url,
        asset_name,
        asset_size,
        sha256,
        ..
    } = info;

    std::thread::spawn(move || {
        let result = download_and_stage_patch(
            &version,
            &url,
            asset_name.as_deref(),
            asset_size,
            sha256.as_deref(),
            &tx,
            &ui,
        );
        let _ = tx.send(AppMsg::GitHubPatchReady(result));
        ui.wake();
    });
}

#[cfg(debug_assertions)]
fn spawn_mock_patch(mode: MockMode, tx: Sender<AppMsg>, ui: Waker) {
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
        std::thread::sleep(Duration::from_millis(800));

        let steps = 25u32;
        for step in 1..=steps {
            let frac = step as f32 / steps as f32;
            let bytes = ((TOTAL_BYTES as f64) * (frac as f64)) as u64;
            send_progress(UpdatePhase::Downloading, Some(frac), bytes, TOTAL_BYTES);
            std::thread::sleep(Duration::from_millis(120));

            if mode == MockMode::Fail && step == 9 {
                let _ = tx.send(AppMsg::GitHubPatchReady(Err(
                    "Downloaded update failed integrity verification.".to_owned(),
                )));
                ui.wake();
                return;
            }
        }

        send_progress(UpdatePhase::Deploying, None, TOTAL_BYTES, TOTAL_BYTES);
        std::thread::sleep(Duration::from_millis(1200));

        let _ = tx.send(AppMsg::GitHubPatchReady(Ok(PreparedPatch::MockCompleted)));
        ui.wake();
    });
}

#[cfg(target_os = "windows")]
fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("FileFlyUpdate");
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() || clean.starts_with('.') {
        "FileFlyUpdate".to_owned()
    } else {
        clean
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_rate_limited(status: u16, headers: &ureq::http::HeaderMap) -> bool {
    if status == 429 {
        return true;
    }
    if status != 403 {
        return false;
    }
    if headers.contains_key("retry-after") {
        return true;
    }
    headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        == Some("0")
}

fn format_retry_after(headers: &ureq::http::HeaderMap) -> Option<String> {
    let secs = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .and_then(|s| s.parse::<u64>().ok())?;
    if !(1..=3600).contains(&secs) {
        return None;
    }
    if secs < 60 {
        let unit = if secs == 1 { "second" } else { "seconds" };
        Some(format!("in about {secs} {unit}"))
    } else {
        let mins = secs.div_ceil(60);
        let unit = if mins == 1 { "minute" } else { "minutes" };
        Some(format!("in about {mins} {unit}"))
    }
}

fn download_status_error(status: u16, headers: &ureq::http::HeaderMap) -> String {
    if is_rate_limited(status, headers) {
        if let Some(wait) = format_retry_after(headers) {
            return format!("GitHub rate limit reached. Try again {wait}.");
        }
        return "GitHub rate limit reached. Please try again later.".to_owned();
    }
    match status {
        403 => "Download was blocked (HTTP 403).".to_owned(),
        404 => "Update file not found on GitHub (HTTP 404).".to_owned(),
        _ => format!("Download failed (HTTP {status})."),
    }
}

fn stream_download_and_verify(
    url: &str,
    dest_part: &Path,
    expected_size: u64,
    expected_sha256: Option<&str>,
    tx: &Sender<AppMsg>,
    ui: &Waker,
) -> Result<(), String> {
    if !url.starts_with("https://github.com/") {
        return Err("Refusing to download an update from outside github.com.".to_owned());
    }

    let response = ureq::get(url)
        .header(
            "User-Agent",
            concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")),
        )
        .config()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(30)))
        .build()
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(download_status_error(status, response.headers()));
    }

    let content_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(expected_size);

    let mut file = File::create(dest_part)
        .map_err(|e| format!("Could not create temporary update file: {e}"))?;
    let mut reader = response.into_body().into_reader();
    let mut hasher = DigestContext::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    let mut downloaded = 0u64;
    let mut last_report = Instant::now() - Duration::from_secs(1);

    let send_dl = |downloaded: u64| {
        let progress = (content_len > 0)
            .then(|| (downloaded as f64 / content_len as f64).clamp(0.0, 1.0) as f32);
        let _ = tx.send(AppMsg::UpdateProgress(UpdateProgress {
            phase: UpdatePhase::Downloading,
            progress,
            downloaded_bytes: downloaded,
            total_bytes: content_len,
        }));
        ui.wake();
    };

    send_dl(0);
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Download interrupted: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("Could not write update file: {e}"))?;
        hasher.update(&buf[..n]);
        downloaded += n as u64;

        if last_report.elapsed() >= Duration::from_millis(50) {
            send_dl(downloaded);
            last_report = Instant::now();
        }
    }

    file.flush()
        .map_err(|e| format!("Could not flush update file: {e}"))?;
    let _ = file.sync_all();
    drop(file);

    if downloaded == 0 {
        return Err("Downloaded update file was empty.".to_owned());
    }
    send_dl(downloaded);

    if let Some(expected) = expected_sha256 {
        let actual = hex_encode(hasher.finish().as_ref());
        if !actual.eq_ignore_ascii_case(expected) {
            return Err("Downloaded update failed integrity verification.".to_owned());
        }
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn download_and_stage_patch(
    version: &str,
    url: &str,
    asset_name: Option<&str>,
    asset_size: u64,
    expected_sha256: Option<&str>,
    tx: &Sender<AppMsg>,
    ui: &Waker,
) -> Result<PreparedPatch, String> {
    let dir = app_dir().join("updates");
    fs::create_dir_all(&dir).map_err(|e| format!("Could not prepare update folder: {e}"))?;

    let raw_name = asset_name.unwrap_or("FileFlyInstaller.exe");
    let safe_name = sanitize_filename(raw_name);
    let final_name = format!("{}-{safe_name}", sanitize_filename(version));
    let final_path = dir.join(final_name);
    let part_path = dir.join(format!(
        "{safe_name}.{}.part",
        std::process::id()
    ));

    if let Err(e) =
        stream_download_and_verify(url, &part_path, asset_size, expected_sha256, tx, ui)
    {
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }

    let _ = tx.send(AppMsg::UpdateProgress(UpdateProgress {
        phase: UpdatePhase::Deploying,
        progress: None,
        downloaded_bytes: asset_size,
        total_bytes: asset_size,
    }));
    ui.wake();

    let _ = fs::remove_file(&final_path);
    if let Err(e) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        return Err(format!("Could not finalize downloaded installer: {e}"));
    }

    Ok(PreparedPatch::WindowsInstaller(final_path))
}

#[cfg(target_os = "linux")]
fn download_and_stage_patch(
    _version: &str,
    url: &str,
    _asset_name: Option<&str>,
    asset_size: u64,
    expected_sha256: Option<&str>,
    tx: &Sender<AppMsg>,
    ui: &Waker,
) -> Result<PreparedPatch, String> {
    use std::os::unix::fs::PermissionsExt;

    let appimage_path = writable_appimage_path().ok_or_else(|| {
        "This installation cannot be updated in place. Please download the update manually."
            .to_owned()
    })?;
    let dir = appimage_path
        .parent()
        .ok_or_else(|| "Could not locate AppImage folder.".to_owned())?;
    let tmp_path = dir.join(format!(".FileFly-update-{}.tmp", std::process::id()));

    if let Err(e) = stream_download_and_verify(url, &tmp_path, asset_size, expected_sha256, tx, ui)
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    let _ = tx.send(AppMsg::UpdateProgress(UpdateProgress {
        phase: UpdatePhase::Deploying,
        progress: None,
        downloaded_bytes: asset_size,
        total_bytes: asset_size,
    }));
    ui.wake();

    // Preserve executable bit (or apply 0o755) before swapping over the live AppImage.
    let mode = fs::metadata(&appimage_path)
        .map(|m| m.permissions().mode() | 0o111)
        .unwrap_or(0o755);
    if let Err(e) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Could not mark updated AppImage as executable: {e}"));
    }

    if let Err(e) = fs::rename(&tmp_path, &appimage_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Could not replace the AppImage: {e}"));
    }

    Ok(PreparedPatch::LinuxAppImage(appimage_path))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn download_and_stage_patch(
    _version: &str,
    _url: &str,
    _asset_name: Option<&str>,
    _asset_size: u64,
    _expected_sha256: Option<&str>,
    _tx: &Sender<AppMsg>,
    _ui: &Waker,
) -> Result<PreparedPatch, String> {
    Err("In-app updates are not supported on this platform.".to_owned())
}

/// Inno Setup uninstall subkey matching `AppId={{AF4C805D-3D3B-4FB3-B6A9-7FD8E872575C}` in
/// `InstallerScript.iss`.
#[cfg(target_os = "windows")]
const INNO_UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{AF4C805D-3D3B-4FB3-B6A9-7FD8E872575C}_is1";

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallScope {
    AllUsers,
    CurrentUser,
}

#[cfg(any(target_os = "windows", test))]
impl InstallScope {
    fn inno_arg(self) -> &'static str {
        match self {
            Self::AllUsers => "/ALLUSERS",
            Self::CurrentUser => "/CURRENTUSER",
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn normalize_windows_dir(path: &Path) -> String {
    let simplified = dunce::simplified(path).to_string_lossy();
    let trimmed = simplified.trim().trim_end_matches(['\\', '/']);
    trimmed.replace('/', "\\").to_ascii_lowercase()
}

/// Decides which Inno Setup scope owns the running executable's directory so silent upgrades
/// patch that exact installation instead of switching scopes or creating a side-by-side `unins001`.
#[cfg(any(target_os = "windows", test))]
fn resolve_install_scope(
    exe_dir: &Path,
    hklm_dir: Option<&Path>,
    hkcu_dir: Option<&Path>,
    program_files_dirs: &[PathBuf],
) -> Option<InstallScope> {
    let exe = normalize_windows_dir(exe_dir);
    if exe.is_empty() {
        return None;
    }
    let matches_hklm = hklm_dir.is_some_and(|d| normalize_windows_dir(d) == exe);
    let matches_hkcu = hkcu_dir.is_some_and(|d| normalize_windows_dir(d) == exe);
    let in_program_files = program_files_dirs.iter().any(|pf| {
        let pf = normalize_windows_dir(pf);
        !pf.is_empty() && (exe == pf || exe.starts_with(&format!("{pf}\\")))
    });

    match (matches_hklm, matches_hkcu) {
        (true, false) => Some(InstallScope::AllUsers),
        (false, true) => Some(InstallScope::CurrentUser),
        (true, true) => Some(if in_program_files {
            InstallScope::AllUsers
        } else {
            InstallScope::CurrentUser
        }),
        (false, false) => in_program_files.then_some(InstallScope::AllUsers),
    }
}

#[cfg(target_os = "windows")]
fn read_inno_install_dir(hive: winreg::HKEY) -> Option<PathBuf> {
    use winreg::{RegKey, enums::KEY_READ};
    let key = RegKey::predef(hive)
        .open_subkey_with_flags(INNO_UNINSTALL_KEY, KEY_READ)
        .ok()?;
    let raw: String = key
        .get_value("InstallLocation")
        .or_else(|_| key.get_value("Inno Setup: App Path"))
        .ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

#[cfg(target_os = "windows")]
fn detect_install_scope() -> Option<InstallScope> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))?;
    let hklm_dir = read_inno_install_dir(HKEY_LOCAL_MACHINE);
    let hkcu_dir = read_inno_install_dir(HKEY_CURRENT_USER);
    let program_files: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    resolve_install_scope(
        &exe_dir,
        hklm_dir.as_deref(),
        hkcu_dir.as_deref(),
        &program_files,
    )
}

/// Launches the downloaded Windows installer silently. Call right before shutting down and
/// exiting FileFly so the installer can replace `FileFly.exe` cleanly and relaunch it.
#[cfg(target_os = "windows")]
pub(super) fn launch_windows_installer(path: &Path) -> Result<(), String> {
    let is_msi = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("msi"));

    let res = if is_msi {
        Command::new("msiexec")
            .arg("/i")
            .arg(path)
            .args(["/qb", "/norestart"])
            .spawn()
    } else {
        let mut cmd = Command::new(path);
        cmd.args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
        ]);
        if let Some(scope) = detect_install_scope() {
            cmd.arg(scope.inno_arg());
        }
        cmd.spawn()
    };

    res.map(|_| ())
        .map_err(|e| format!("Could not start the installer: {e}"))
}

/// Replaces the current Linux process image with the freshly swapped AppImage.
/// Only returns on failure (in which case the updated AppImage is already on disk).
#[cfg(target_os = "linux")]
pub(super) fn exec_linux_appimage(path: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let err = Command::new(path).exec();
    Err(format!("Could not relaunch FileFly: {err}"))
}

/// Cleans up leftover downloaded installers or interrupted update temp files from previous runs.
pub(crate) fn sweep_old_update_files() {
    let updates_dir = app_dir().join("updates");
    if let Ok(rd) = fs::read_dir(&updates_dir) {
        for entry in rd.flatten() {
            let _ = fs::remove_file(entry.path());
        }
        let _ = fs::remove_dir(&updates_dir);
    }

    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
        if let Some(dir) = appimage.parent() {
            if let Ok(rd) = fs::read_dir(dir) {
                for entry in rd.flatten() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with(".FileFly-update-") && name.ends_with(".tmp") {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str, digest: Option<&str>) -> Asset {
        Asset {
            name: name.to_owned(),
            browser_download_url: format!(
                "https://github.com/{REPO}/releases/download/v/{name}"
            ),
            size: 12_345,
            digest: digest.map(str::to_owned),
        }
    }

    fn release(tag: &str, draft: bool, prerelease: bool, assets: Vec<Asset>) -> Release {
        Release {
            tag_name: tag.to_owned(),
            html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
            draft,
            prerelease,
            assets,
            body: None,
        }
    }

    const LINUX_X64: TargetPlatform = TargetPlatform {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
    };
    const LINUX_ARM64: TargetPlatform = TargetPlatform {
        os: TargetOs::Linux,
        arch: TargetArch::Aarch64,
    };
    const WIN_X64: TargetPlatform = TargetPlatform {
        os: TargetOs::Windows,
        arch: TargetArch::X86_64,
    };
    const WIN_ARM64: TargetPlatform = TargetPlatform {
        os: TargetOs::Windows,
        arch: TargetArch::Aarch64,
    };

    #[test]
    fn linux_skips_windows_only_releases_and_picks_newest_appimage() {
        let current = Version::parse("2026.12.2").unwrap();
        let digest = format!("sha256:{}", "a".repeat(64));
        let releases = vec![
            // Newer release that has only Windows installer so far (Linux delayed or skipped).
            release("v2026.12.5", false, false, vec![asset("FileFlyInstaller.exe", None)]),
            // Draft and prerelease with AppImage must be ignored.
            release("v2026.12.6", true, false, vec![asset("FileFly-x86_64.AppImage", None)]),
            release("v2026.12.7-rc.1", false, true, vec![asset("FileFly-x86_64.AppImage", None)]),
            // Slightly older release that DOES have a Linux AppImage.
            release(
                "v2026.12.4",
                false,
                false,
                vec![
                    asset("FileFlyInstaller.exe", None),
                    asset("FileFly-2026.12.4-x86_64.AppImage", Some(&digest)),
                ],
            ),
            release(
                "v2026.12.3",
                false,
                false,
                vec![asset("FileFly-2026.12.3-x86_64.AppImage", None)],
            ),
        ];

        let picked = select_latest_release(&releases, &current, LINUX_X64)
            .expect("should pick v2026.12.4 for Linux");
        assert_eq!(picked.version, "2026.12.4");
        assert_eq!(
            picked.asset_name.as_deref(),
            Some("FileFly-2026.12.4-x86_64.AppImage")
        );
        assert_eq!(picked.sha256, Some("a".repeat(64)));

        // Once Linux is already on 2026.12.4, Windows-only 2026.12.5 produces no update.
        let already_latest = Version::parse("2026.12.4").unwrap();
        assert_eq!(select_latest_release(&releases, &already_latest, LINUX_X64), None);

        // Windows x64 picks v2026.12.5 immediately.
        let win_picked = select_latest_release(&releases, &already_latest, WIN_X64)
            .expect("Windows should pick v2026.12.5");
        assert_eq!(win_picked.version, "2026.12.5");
        assert_eq!(win_picked.asset_name.as_deref(), Some("FileFlyInstaller.exe"));

        // Windows ARM64 also accepts arch-neutral x64compatible FileFlyInstaller.exe.
        let win_arm_picked = select_latest_release(&releases, &already_latest, WIN_ARM64)
            .expect("Windows ARM64 should accept arch-neutral installer");
        assert_eq!(win_arm_picked.version, "2026.12.5");
    }

    #[test]
    fn linux_arm64_does_not_pick_x86_64_appimage() {
        let current = Version::parse("2026.12.1").unwrap();
        let releases = vec![release(
            "v2026.12.2",
            false,
            false,
            vec![asset("FileFly-x86_64.AppImage", None)],
        )];
        assert_eq!(select_latest_release(&releases, &current, LINUX_ARM64), None);

        let with_arm = vec![release(
            "v2026.12.2",
            false,
            false,
            vec![
                asset("FileFly-x86_64.AppImage", None),
                asset("FileFly-aarch64.AppImage", None),
            ],
        )];
        let picked = select_latest_release(&with_arm, &current, LINUX_ARM64).unwrap();
        assert_eq!(picked.asset_name.as_deref(), Some("FileFly-aarch64.AppImage"));
    }

    #[test]
    fn sha256_digest_parsing_and_hex_encoding() {
        let valid = format!("sha256:{}", "AbCd0123".repeat(8));
        assert_eq!(
            parse_sha256_digest(Some(&valid)),
            Some("abcd0123".repeat(8))
        );
        assert_eq!(parse_sha256_digest(Some("sha256:short")), None);
        assert_eq!(parse_sha256_digest(Some("md5:1234")), None);
        assert_eq!(parse_sha256_digest(None), None);
        assert_eq!(hex_encode(&[0x00, 0x0a, 0xff]), "000aff");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn parse_mock_mode_handles_known_and_unknown_values() {
        assert_eq!(parse_mock_mode("ok"), Some(MockMode::Ok));
        assert_eq!(parse_mock_mode(" 1 "), Some(MockMode::Ok));
        assert_eq!(parse_mock_mode("fail"), Some(MockMode::Fail));
        assert_eq!(parse_mock_mode("download"), Some(MockMode::DownloadOnly));
        assert_eq!(parse_mock_mode("fallback"), Some(MockMode::DownloadOnly));
        assert_eq!(parse_mock_mode("offline"), Some(MockMode::Offline));
        assert_eq!(parse_mock_mode("uptodate"), Some(MockMode::UpToDate));
        assert_eq!(parse_mock_mode("unknown"), None);
    }

    fn header_map(pairs: &[(&'static str, &'static str)]) -> ureq::http::HeaderMap {
        let mut map = ureq::http::HeaderMap::new();
        for &(k, v) in pairs {
            map.insert(
                ureq::http::header::HeaderName::from_static(k),
                ureq::http::header::HeaderValue::from_static(v),
            );
        }
        map
    }

    #[test]
    fn download_status_error_classifies_rate_limits_and_http_errors() {
        let empty = header_map(&[]);
        assert_eq!(
            download_status_error(429, &empty),
            "GitHub rate limit reached. Please try again later."
        );

        let retry_secs = header_map(&[("retry-after", "45")]);
        assert_eq!(
            download_status_error(429, &retry_secs),
            "GitHub rate limit reached. Try again in about 45 seconds."
        );

        let retry_mins = header_map(&[("retry-after", "90")]);
        assert_eq!(
            download_status_error(429, &retry_mins),
            "GitHub rate limit reached. Try again in about 2 minutes."
        );

        // 403 with exhausted rate-limit header is treated as rate-limited.
        let rl_403 = header_map(&[("x-ratelimit-remaining", "0")]);
        assert!(download_status_error(403, &rl_403).contains("rate limit"));

        // 403 without rate-limit headers (e.g. proxy/firewall block) is not misreported as rate limit.
        let blocked_403 = header_map(&[("x-ratelimit-remaining", "55")]);
        assert_eq!(
            download_status_error(403, &blocked_403),
            "Download was blocked (HTTP 403)."
        );

        assert_eq!(
            download_status_error(404, &empty),
            "Update file not found on GitHub (HTTP 404)."
        );
        assert_eq!(
            download_status_error(502, &empty),
            "Download failed (HTTP 502)."
        );
    }

    #[test]
    fn releases_cache_round_trips_and_ignores_invalid_files() {
        let dir = std::env::temp_dir().join(format!(
            "filefly-etag-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cache_path = dir.join("update-cache.json");

        assert!(load_releases_cache(&cache_path).is_none());

        let releases = vec![release(
            "v2026.12.9",
            false,
            false,
            vec![asset("FileFlyInstaller.exe", Some("sha256:abc"))],
        )];
        save_releases_cache(&cache_path, "W/\"etag-123\"", &releases);

        let loaded = load_releases_cache(&cache_path).expect("saved cache should load");
        assert_eq!(loaded.etag, "W/\"etag-123\"");
        assert_eq!(loaded.releases.len(), 1);
        assert_eq!(loaded.releases[0].tag_name, "v2026.12.9");
        assert_eq!(loaded.releases[0].assets[0].name, "FileFlyInstaller.exe");

        // Corrupt JSON is ignored cleanly.
        fs::write(&cache_path, b"{not valid json").unwrap();
        assert!(load_releases_cache(&cache_path).is_none());

        // Empty ETag is rejected so we never send an empty If-None-Match header.
        save_releases_cache(&cache_path, "   ", &releases);
        assert!(load_releases_cache(&cache_path).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inno_uninstaller_name_matches_any_numbered_exe() {
        assert!(is_inno_uninstaller_name("unins000.exe"));
        assert!(is_inno_uninstaller_name("unins001.exe"));
        assert!(is_inno_uninstaller_name("UNINS012.EXE"));
        assert!(!is_inno_uninstaller_name("unins000.dat"));
        assert!(!is_inno_uninstaller_name("unins.exe"));
        assert!(!is_inno_uninstaller_name("unins000.exe.bak"));
        assert!(!is_inno_uninstaller_name("uninstall.exe"));
    }

    #[test]
    fn resolve_install_scope_matches_running_installation_hive() {
        let pf = vec![
            PathBuf::from(r"C:\Program Files"),
            PathBuf::from(r"C:\Program Files (x86)"),
        ];
        let hklm = Path::new(r"C:\Program Files\FileFly\");
        let hkcu = Path::new(r"C:\Users\alice\AppData\Local\Programs\FileFly\");

        // Running from All-Users install while a per-user install also exists.
        assert_eq!(
            resolve_install_scope(
                Path::new(r"c:\program files\filefly"),
                Some(hklm),
                Some(hkcu),
                &pf,
            ),
            Some(InstallScope::AllUsers)
        );
        // Running from per-user install while an All-Users install also exists.
        assert_eq!(
            resolve_install_scope(
                Path::new(r"C:\Users\alice\AppData\Local\Programs\FileFly"),
                Some(hklm),
                Some(hkcu),
                &pf,
            ),
            Some(InstallScope::CurrentUser)
        );
        // Custom directory registered only in HKLM.
        assert_eq!(
            resolve_install_scope(
                Path::new(r"D:\Apps\FileFly"),
                Some(Path::new(r"D:\Apps\FileFly\")),
                None,
                &pf,
            ),
            Some(InstallScope::AllUsers)
        );
        // Tie-break if both hives somehow point to the same folder.
        assert_eq!(
            resolve_install_scope(Path::new(r"C:\Program Files\FileFly"), Some(hklm), Some(hklm), &pf),
            Some(InstallScope::AllUsers)
        );
        assert_eq!(
            resolve_install_scope(Path::new(r"D:\Apps\FileFly"), Some(Path::new(r"D:\Apps\FileFly")), Some(Path::new(r"D:\Apps\FileFly")), &pf),
            Some(InstallScope::CurrentUser)
        );
        // Missing registry keys: Program Files falls back to AllUsers, elsewhere lets Inno decide.
        assert_eq!(
            resolve_install_scope(Path::new(r"C:\Program Files\FileFly"), None, None, &pf),
            Some(InstallScope::AllUsers)
        );
        assert_eq!(
            resolve_install_scope(Path::new(r"D:\Apps\FileFly"), None, None, &pf),
            None
        );
        assert_eq!(InstallScope::AllUsers.inno_arg(), "/ALLUSERS");
        assert_eq!(InstallScope::CurrentUser.inno_arg(), "/CURRENTUSER");
    }
}
