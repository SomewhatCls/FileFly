//! Removable drive formatting backend, safety guards, validation, and filesystem size limits.
//!
//! * Windows ([`windows`]): uses `fmifs.dll` (`FormatEx`) directly via FFI (structured progress +
//!   typed error codes, no shell/command-line string building). Runs inside the elevated helper
//!   (`src/elevate.rs`) when FileFly is not already running as administrator.
//! * Linux ([`linux`]): unmounts via `udisksctl` / `umount`, runs `mkfs.vfat` / `mkfs.exfat` /
//!   `mkfs.ntfs` / `mkfs.ext4` via `pkexec` with direct argv (no shell), and remounts via `udisksctl`.
//! * Debug simulator ([`mock`]): `FILEFLY_MOCK_REMOVABLE=ok|large|readonly|fail`.

#[cfg(not(windows))]
mod linux;
#[cfg(debug_assertions)]
pub(crate) mod mock;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
use linux as imp;
#[cfg(windows)]
use windows as imp;

use crate::prelude::*;

pub(crate) const GIB: u64 = 1024 * 1024 * 1024;
/// Windows' native formatter caps FAT32 volumes at 32 GiB.
const WINDOWS_FAT32_MAX: u64 = 32 * GIB;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) enum FormatFs {
    Fat32,
    ExFat,
    Ntfs,
    #[cfg(not(windows))]
    Ext4,
}

impl FormatFs {
    pub(crate) fn label(self) -> &'static str {
        match self {
            FormatFs::Fat32 => "FAT32",
            FormatFs::ExFat => "exFAT",
            FormatFs::Ntfs => "NTFS",
            #[cfg(not(windows))]
            FormatFs::Ext4 => "ext4",
        }
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            FormatFs::Fat32 => "4 GB max file size",
            FormatFs::ExFat => "Cross-platform, no 4 GB limit",
            FormatFs::Ntfs => "Windows only",
            #[cfg(not(windows))]
            FormatFs::Ext4 => "Linux only",
        }
    }

    pub(crate) fn max_label_len(self) -> usize {
        match self {
            FormatFs::Fat32 | FormatFs::ExFat => 11,
            FormatFs::Ntfs => 32,
            #[cfg(not(windows))]
            FormatFs::Ext4 => 16,
        }
    }

    /// Filesystems selectable for a drive of `capacity` bytes.
    pub(crate) fn available_for(capacity: u64) -> Vec<FormatFs> {
        let mut out = Vec::new();
        #[cfg(windows)]
        {
            if capacity == 0 || capacity <= WINDOWS_FAT32_MAX {
                out.push(FormatFs::Fat32);
            }
            out.push(FormatFs::ExFat);
            out.push(FormatFs::Ntfs);
        }
        #[cfg(not(windows))]
        {
            let _ = capacity;
            out.push(FormatFs::Fat32);
            out.push(FormatFs::ExFat);
            out.push(FormatFs::Ntfs);
            out.push(FormatFs::Ext4);
        }
        out
    }

    /// Sensible default filesystem for a removable drive of `capacity` bytes (matches Windows Explorer).
    pub(crate) fn default_for(capacity: u64) -> FormatFs {
        if capacity > WINDOWS_FAT32_MAX {
            FormatFs::ExFat
        } else {
            FormatFs::Fat32
        }
    }

    /// Valid allocation unit sizes for this filesystem and capacity. Always begins with `Default`.
    pub(crate) fn allocation_sizes(self, capacity: u64) -> Vec<AllocationSize> {
        let mut out = vec![AllocationSize::Default];
        let candidates: &[u32] = match self {
            FormatFs::Fat32 => &[512, 1024, 2048, 4096, 8192, 16_384, 32_768, 65_536],
            FormatFs::ExFat => &[
                4096, 8192, 16_384, 32_768, 65_536, 131_072, 262_144, 524_288,
                1_048_576, 2_097_152, 4_194_304, 8_388_608, 16_777_216, 33_554_432,
            ],
            FormatFs::Ntfs => &[512, 1024, 2048, 4096, 8192, 16_384, 32_768, 65_536],
            #[cfg(not(windows))]
            FormatFs::Ext4 => &[1024, 2048, 4096],
        };
        for &sz in candidates {
            if self == FormatFs::Fat32 && capacity > 0 {
                // FAT32 requires at least 65,525 clusters and fewer than ~268,435,445 clusters.
                let clusters = capacity / sz as u64;
                if clusters < 65_525 || clusters > 268_435_445 {
                    continue;
                }
            }
            if self == FormatFs::ExFat && capacity > 0 && (sz as u64) * 64 > capacity {
                continue;
            }
            out.push(AllocationSize::Bytes(sz));
        }
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) enum AllocationSize {
    Default,
    Bytes(u32),
}

impl AllocationSize {
    pub(crate) fn as_bytes(self) -> u32 {
        match self {
            AllocationSize::Default => 0,
            AllocationSize::Bytes(b) => b,
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            AllocationSize::Default => "Default allocation size".to_owned(),
            AllocationSize::Bytes(b) if b >= 1024 * 1024 => format!("{} megabytes", b / (1024 * 1024)),
            AllocationSize::Bytes(b) if b >= 16_384 => format!("{} kilobytes", b / 1024),
            AllocationSize::Bytes(b) => format!("{b} bytes"),
        }
    }
}

/// Validates a volume label for `fs`. Empty labels are always valid (clears the label).
pub(crate) fn validate_label(fs: FormatFs, label: &str) -> Result<(), String> {
    if label.is_empty() {
        return Ok(());
    }
    if label.chars().any(|c| c.is_control()) {
        return Err("Invalid character".to_owned());
    }
    match fs {
        FormatFs::Fat32 => {
            if !label.is_ascii() {
                return Err("ASCII characters only".to_owned());
            }
            if label.len() > 11 {
                return Err("Max 11 characters".to_owned());
            }
            const BAD: &[char] = &['*', '?', '/', '\\', '|', ',', '.', ';', ':', '+', '=', '[', ']', '<', '>', '"'];
            if label.chars().any(|c| BAD.contains(&c)) {
                return Err("Contains invalid character".to_owned());
            }
        }
        FormatFs::ExFat => {
            if label.chars().count() > 11 {
                return Err("Max 11 characters".to_owned());
            }
            const BAD: &[char] = &['*', '?', '/', '\\', '|', '<', '>', '"', ':'];
            if label.chars().any(|c| BAD.contains(&c)) {
                return Err("Contains invalid character".to_owned());
            }
        }
        FormatFs::Ntfs => {
            if label.chars().count() > 32 {
                return Err("Max 32 characters".to_owned());
            }
        }
        #[cfg(not(windows))]
        FormatFs::Ext4 => {
            if label.len() > 16 {
                return Err("Max 16 bytes".to_owned());
            }
        }
    }
    Ok(())
}

/// Pre-flight snapshot of a removable volume, collected off the UI thread.
#[derive(Clone, Debug)]
pub(crate) struct VolumeProbe {
    pub(crate) current_fs: Option<String>,
    pub(crate) current_label: String,
    pub(crate) capacity: u64,
    pub(crate) used: u64,
    pub(crate) bus_label: Option<String>,
    pub(crate) write_protected: bool,
    /// Platform-specific volume identity pinned at dialog open (Windows `\\?\Volume{GUID}\`,
    /// Linux canonical `/dev/...` block device) to guard against media swaps.
    pub(crate) volume_id: Option<String>,
    /// If `Some`, the volume must not be formatted for this reason.
    pub(crate) unsafe_reason: Option<String>,
}

/// Serialized request sent to the format backend (and elevated helper when needed).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct FormatRequest {
    pub(crate) mount_point: PathBuf,
    pub(crate) fs: FormatFs,
    /// `0` means default allocation size.
    pub(crate) allocation_unit: u32,
    pub(crate) label: String,
    pub(crate) quick: bool,
    pub(crate) ntfs_compression: bool,
    pub(crate) expected_volume_id: Option<String>,
    pub(crate) expected_capacity: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct FormatProgress {
    pub(crate) percent: Option<u8>,
    pub(crate) phase: String,
}

#[derive(Clone, Debug)]
pub(crate) enum FormatUpdate {
    Progress(FormatProgress),
    /// Completed successfully; carries the updated mount point if it changed (e.g. Linux remount with new label).
    Done(Option<PathBuf>),
    Cancelled,
    Failed(String),
}

/// Returns true if `path` is on or inside `mount_point`.
pub(crate) fn path_on_drive(path: &Path, mount_point: &Path) -> bool {
    #[cfg(windows)]
    {
        let p = path.to_string_lossy();
        let m = mount_point.to_string_lossy();
        let m_trim = m.trim_end_matches('\\');
        p.len() >= m_trim.len()
            && p[..m_trim.len()].eq_ignore_ascii_case(m_trim)
            && (p.len() == m_trim.len() || p.as_bytes()[m_trim.len()] == b'\\')
    }
    #[cfg(not(windows))]
    {
        path.starts_with(mount_point)
    }
}

/// Maximum single-file size supported by a filesystem name, if practically bounded (e.g. FAT32 = 4 GiB - 1).
pub(crate) fn fs_max_file_size(fs_name: &str) -> Option<(&'static str, u64)> {
    match fs_name.trim().to_ascii_lowercase().as_str() {
        "fat32" | "vfat" => Some(("FAT32", u32::MAX as u64)),
        "fat" | "fat16" | "msdos" => Some(("FAT16", (2 * GIB) - 1)),
        _ => None,
    }
}

/// Returns `(fs_display_name, max_file_size_bytes)` if the volume hosting `path` has a practical
/// per-file size limit (such as FAT32's 4 GB limit).
pub(crate) fn max_file_size_for_path(path: &Path) -> Option<(&'static str, u64)> {
    let fs_name = imp::volume_fs_name(path)?;
    fs_max_file_size(&fs_name)
}

/// True if `a` and `b` reside on the same filesystem volume (used to keep same-volume moves O(1)).
pub(crate) fn same_volume(a: &Path, b: &Path) -> bool {
    imp::same_volume(a, b)
}

/// Probes `mount_point` for format dialog display & safety checks.
pub(crate) fn probe_volume(mount_point: &Path) -> Result<VolumeProbe, String> {
    #[cfg(debug_assertions)]
    if let Some(p) = mock::probe_mock(mount_point) {
        return Ok(p);
    }
    imp::probe_volume(mount_point)
}

/// Safely ejects a removable drive (`CM_Request_Device_EjectW` / locked volume eject on Windows,
/// `udisksctl unmount` + `power-off` on Linux). Never force-dismounts when another app holds files.
/// Blocking: call from a background thread.
pub(crate) fn eject_removable(mount_point: &Path) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if let Some(res) = mock::eject_mock(mount_point) {
        return res;
    }
    imp::eject_removable(mount_point)
}

/// Executes a format synchronously on the current thread (used directly when already elevated,
/// inside the elevated helper on Windows, or via `pkexec` on Linux).
pub(crate) fn execute_format_direct(
    req: &FormatRequest,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(FormatProgress),
) -> Result<Option<PathBuf>, String> {
    validate_label(req.fs, &req.label)?;
    #[cfg(debug_assertions)]
    if mock::is_mock_mount(&req.mount_point) {
        return mock::run_mock_format(req, cancel, on_progress).map(|()| None);
    }
    imp::execute_format(req, cancel, on_progress)
}

/// Spawns a background thread that runs `req` (elevating via UAC on Windows if needed) and streams
/// `AppMsg::FormatUpdate` back to the UI.
pub(crate) fn spawn_format(
    id: u64,
    req: FormatRequest,
    cancel: Arc<AtomicBool>,
    tx: Sender<AppMsg>,
    waker: Waker,
) {
    let tx_err = tx.clone();
    let waker_err = waker.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("format-drive".into())
        .spawn(move || {
            let send = |update: FormatUpdate| {
                let _ = tx.send(AppMsg::FormatUpdate { id, update });
                waker.wake();
            };

            #[cfg(debug_assertions)]
            if mock::is_mock_mount(&req.mount_point) {
                let res = mock::run_mock_format(&req, &cancel, &mut |p| {
                    send(FormatUpdate::Progress(p));
                });
                match res {
                    Ok(()) => send(FormatUpdate::Done(None)),
                    Err(_) if cancel.load(AtomicOrdering::Relaxed) => send(FormatUpdate::Cancelled),
                    Err(e) => send(FormatUpdate::Failed(e)),
                }
                return;
            }

            #[cfg(windows)]
            {
                if is_elevated() {
                    let res = execute_format_direct(&req, &cancel, &mut |p| {
                        send(FormatUpdate::Progress(p));
                    });
                    match res {
                        Ok(mp) => send(FormatUpdate::Done(mp)),
                        Err(_) if cancel.load(AtomicOrdering::Relaxed) => send(FormatUpdate::Cancelled),
                        Err(e) => send(FormatUpdate::Failed(e)),
                    }
                } else {
                    send(FormatUpdate::Progress(FormatProgress {
                        percent: None,
                        phase: "Waiting for administrator permission…".to_owned(),
                    }));
                    let res = run_format_elevated(&req, &cancel, |p| {
                        send(FormatUpdate::Progress(p));
                    });
                    match res {
                        Ok(()) => send(FormatUpdate::Done(None)),
                        Err(_) if cancel.load(AtomicOrdering::Relaxed) => send(FormatUpdate::Cancelled),
                        Err(e) => send(FormatUpdate::Failed(e)),
                    }
                }
            }

            #[cfg(not(windows))]
            {
                let res = execute_format_direct(&req, &cancel, &mut |p| {
                    send(FormatUpdate::Progress(p));
                });
                match res {
                    Ok(mp) => send(FormatUpdate::Done(mp)),
                    Err(_) if cancel.load(AtomicOrdering::Relaxed) => send(FormatUpdate::Cancelled),
                    Err(e) => send(FormatUpdate::Failed(e)),
                }
            }
        })
    {
        let _ = tx_err.send(AppMsg::FormatUpdate {
            id,
            update: FormatUpdate::Failed(format!("Could not start format thread: {e}")),
        });
        waker_err.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_validation_enforces_filesystem_rules() {
        assert!(validate_label(FormatFs::Fat32, "").is_ok());
        assert!(validate_label(FormatFs::Fat32, "MY_USB_1234").is_ok());
        assert!(validate_label(FormatFs::Fat32, "TOO_LONG_123").is_err());
        assert!(validate_label(FormatFs::Fat32, "BAD:NAME").is_err());
        assert!(validate_label(FormatFs::Fat32, "CAFÉ").is_err());

        assert!(validate_label(FormatFs::ExFat, "CAFÉ_USB").is_ok());
        assert!(validate_label(FormatFs::ExFat, "BAD/NAME").is_err());
        assert!(validate_label(FormatFs::ExFat, "123456789012").is_err());

        assert!(validate_label(FormatFs::Ntfs, "My Backup Drive (2026) - Photos!").is_ok());
        assert!(validate_label(FormatFs::Ntfs, &"A".repeat(33)).is_err());
        assert!(validate_label(FormatFs::Ntfs, "Line\nBreak").is_err());
    }

    #[test]
    fn fat32_cluster_sizes_and_32gib_cap_filter_invalid_options() {
        let small = 16 * GIB;
        let large = 64 * GIB;
        #[cfg(windows)]
        {
            assert!(FormatFs::available_for(small).contains(&FormatFs::Fat32));
            assert!(!FormatFs::available_for(large).contains(&FormatFs::Fat32));
        }

        // Tiny 16 MiB volume cannot reach FAT32's 65,525 minimum clusters with 4096 B clusters.
        let tiny = 16 * 1024 * 1024;
        let tiny_sizes = FormatFs::Fat32.allocation_sizes(tiny);
        assert_eq!(tiny_sizes.first(), Some(&AllocationSize::Default));
        assert!(!tiny_sizes.contains(&AllocationSize::Bytes(4096)));

        let sizes = FormatFs::Fat32.allocation_sizes(small);
        assert_eq!(sizes.first(), Some(&AllocationSize::Default));
        assert!(sizes.contains(&AllocationSize::Bytes(4096)));
    }

    #[test]
    fn path_on_drive_matches_root_and_children_only() {
        #[cfg(windows)]
        {
            assert!(path_on_drive(Path::new("E:\\"), Path::new("E:\\")));
            assert!(path_on_drive(Path::new("e:\\Photos\\a.jpg"), Path::new("E:\\")));
            assert!(!path_on_drive(Path::new("F:\\Photos"), Path::new("E:\\")));
        }
        #[cfg(not(windows))]
        {
            assert!(path_on_drive(Path::new("/media/usb/a"), Path::new("/media/usb")));
            assert!(!path_on_drive(Path::new("/media/usb2/a"), Path::new("/media/usb")));
        }
    }
}
