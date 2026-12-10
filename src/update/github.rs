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

fn fetch_recent_releases() -> Result<Vec<Release>, FetchError> {
    ureq::get(&format!(
        "https://api.github.com/repos/{REPO}/releases?per_page=15"
    ))
    .header(
        "User-Agent",
        concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")),
    )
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
    .read_json::<Vec<Release>>()
    .map_err(|e| FetchError::Other(e.to_string()))
}

/// True on Windows when the running `FileFly.exe` sits beside an Inno Setup uninstaller
/// (`unins000.exe`), meaning it was installed with the GitHub installer and can be live-patched.
#[cfg(target_os = "windows")]
fn has_inno_uninstaller() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("unins000.exe").is_file()))
        .unwrap_or(false)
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
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(30)))
        .build()
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;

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
        Command::new(path)
            .args([
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/CLOSEAPPLICATIONS",
            ])
            .spawn()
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
}
