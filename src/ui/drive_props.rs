//! Drive Properties window: mirrors Windows Explorer's Drive Properties (General, Tools,
//! Hardware) using native Win32 APIs so changes made here or in Windows Explorer stay in sync,
//! with a Linux mount/statvfs equivalent elsewhere.

use crate::prelude::*;

/// Active tab inside the Drive Properties window.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DrivePropsTab {
    #[default]
    General,
    Tools,
    Hardware,
}

/// Snapshot of a drive/volume read from the OS.
#[derive(Clone, PartialEq, Default)]
pub(crate) struct DrivePropsMeta {
    pub(crate) exists: bool,
    pub(crate) label: String,
    pub(crate) drive_type: String,
    pub(crate) fs_name: String,
    pub(crate) serial: Option<String>,
    pub(crate) total: u64,
    pub(crate) free: u64,
    pub(crate) used: u64,
    /// Mapped UNC share for Windows network drives (e.g. `\\server\share`).
    pub(crate) network_target: Option<String>,
    /// Physical device model (Windows) or block device path (Linux, e.g. `/dev/nvme0n1p2`).
    pub(crate) device_name: Option<String>,
    /// Storage bus type (e.g. `NVMe`, `SATA`, `USB`), Windows only.
    pub(crate) bus_type: Option<String>,
    /// Volume GUID path (`\\?\Volume{...}\`) on Windows.
    pub(crate) volume_guid: Option<String>,
    pub(crate) read_only_volume: bool,
    /// Whether the filesystem supports per-file/volume compression (NTFS).
    pub(crate) supports_compression: bool,
    /// Whether `FILE_ATTRIBUTE_COMPRESSED` is set on the volume root.
    pub(crate) compressed: bool,
    /// Whether Windows Search content indexing is enabled (`!FILE_ATTRIBUTE_NOT_CONTENT_INDEXED`).
    pub(crate) content_indexed: bool,
    /// Raw Win32 `lpFileSystemFlags` bitmask (Windows) for capability display.
    pub(crate) fs_flags: u32,
    /// Mount options string from `/proc/mounts` (Linux).
    pub(crate) mount_options: Option<String>,
    /// Inode counts from `statvfs` (Linux).
    pub(crate) inodes_total: Option<u64>,
    pub(crate) inodes_free: Option<u64>,
}

/// Live state for an open Drive Properties window.
pub(crate) struct DriveProps {
    pub(crate) mount_point: PathBuf,
    pub(crate) kind: DriveKind,
    pub(crate) meta: DrivePropsMeta,
    /// Editable volume label buffer; synced from `meta.label` while `!label_dirty`.
    pub(crate) label_edit: String,
    pub(crate) label_dirty: bool,
    pub(crate) tab: DrivePropsTab,
    pub(crate) id: u64,
    pub(crate) error: Option<String>,
    pub(crate) info: Option<String>,
    pub(crate) refreshed: Instant,
    pub(crate) refreshing: bool,
    pub(crate) anchor: Option<egui::Pos2>,
}

/// Actions requested by the Drive Properties UI during one frame.
#[derive(Default)]
pub(crate) struct DrivePropsUi {
    pub(crate) open: bool,
    pub(crate) copy_path: bool,
    pub(crate) format: bool,
    pub(crate) eject: bool,
    pub(crate) apply_label: Option<String>,
    pub(crate) set_compressed: Option<bool>,
    pub(crate) set_indexed: Option<bool>,
    pub(crate) disk_cleanup: bool,
    pub(crate) optimize_drives: bool,
    pub(crate) error_checking: bool,
    pub(crate) native_properties: bool,
    pub(crate) open_terminal: bool,
}

/// Validates a volume label against the filesystem's Windows rules.
pub(crate) fn validate_drive_label(label: &str, fs_name: &str) -> Result<(), String> {
    let fs_upper = fs_name.to_ascii_uppercase();
    let max_len = if fs_upper.starts_with("FAT") || fs_upper == "EXFAT" {
        11
    } else if fs_upper == "NTFS" || fs_upper == "REFS" {
        32
    } else {
        32
    };
    if label.chars().count() > max_len {
        return Err(format!(
            "Volume labels on {} can be at most {} characters.",
            if fs_name.is_empty() { "this drive" } else { fs_name },
            max_len
        ));
    }
    if fs_upper.starts_with("FAT") || fs_upper == "EXFAT" {
        const BAD: &[char] = &['*', '?', '.', ',', ';', ':', '/', '\\', '|', '+', '=', '<', '>', '[', ']', '"', '\t'];
        if label.chars().any(|c| BAD.contains(&c) || c.is_control()) {
            return Err("Label contains characters not allowed on FAT/exFAT volumes.".to_owned());
        }
    } else if label.chars().any(|c| c.is_control()) {
        return Err("Label cannot contain control characters.".to_owned());
    }
    Ok(())
}

/// Formats a Windows volume serial number as `XXXX-XXXX` (matching `vol` / Explorer).
pub(crate) fn format_volume_serial(serial: u32) -> String {
    format!("{:04X}-{:04X}", serial >> 16, serial & 0xFFFF)
}

/// Human-readable filesystem capabilities derived from Win32 `lpFileSystemFlags`.
pub(crate) fn fs_capability_names(flags: u32) -> Vec<&'static str> {
    const CAPS: &[(u32, &str)] = &[
        (0x0000_0002, "Case-preserving names"),
        (0x0000_0004, "Unicode filenames"),
        (0x0000_0008, "Access control lists (ACLs)"),
        (0x0000_0010, "File-based compression"),
        (0x0000_0020, "Disk quotas"),
        (0x0000_0040, "Sparse files"),
        (0x0000_0080, "Reparse points / symlinks"),
        (0x0002_0000, "File encryption (EFS)"),
        (0x0008_0000, "Read-only volume"),
    ];
    CAPS.iter()
        .filter(|&&(bit, _)| flags & bit != 0)
        .map(|&(_, name)| name)
        .collect()
}

// ==============================================================================================
// Platform backend: Windows
// ==============================================================================================

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    const FILE_FILE_COMPRESSION: u32 = 0x0000_0010;
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
    const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x0000_0800;
    const FILE_ATTRIBUTE_NOT_CONTENT_INDEXED: u32 = 0x0000_2000;
    const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const FILE_SHARE_DELETE: u32 = 4;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const INVALID_HANDLE_VALUE: isize = -1;

    const FSCTL_SET_COMPRESSION: u32 = 0x0009_C040;
    const COMPRESSION_FORMAT_NONE: u16 = 0;
    const COMPRESSION_FORMAT_DEFAULT: u16 = 1;
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;

    #[repr(C)]
    struct StoragePropertyQuery {
        property_id: u32,
        query_type: u32,
        additional_parameters: [u8; 1],
    }

    #[repr(C)]
    struct StorageDeviceDescriptor {
        version: u32,
        size: u32,
        device_type: u8,
        device_type_modifier: u8,
        removable_media: u8,
        command_queueing: u8,
        vendor_id_offset: u32,
        product_id_offset: u32,
        product_revision_offset: u32,
        serial_number_offset: u32,
        bus_type: u32,
        raw_properties_length: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetDiskFreeSpaceExW(
            dir: *const u16,
            avail: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
        fn GetVolumeInformationW(
            root: *const u16,
            vol_name: *mut u16,
            vol_name_len: u32,
            serial: *mut u32,
            max_comp_len: *mut u32,
            fs_flags: *mut u32,
            fs_name: *mut u16,
            fs_name_len: u32,
        ) -> i32;
        fn SetVolumeLabelW(root: *const u16, label: *const u16) -> i32;
        fn GetVolumeNameForVolumeMountPointW(
            mount_point: *const u16,
            vol_name: *mut u16,
            buf_len: u32,
        ) -> i32;
        fn GetFileAttributesW(path: *const u16) -> u32;
        fn SetFileAttributesW(path: *const u16, attrs: u32) -> i32;
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sec: *mut c_void,
            disp: u32,
            flags: u32,
            template: isize,
        ) -> isize;
        fn DeviceIoControl(
            device: isize,
            code: u32,
            in_buf: *const c_void,
            in_len: u32,
            out_buf: *mut c_void,
            out_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(h: isize) -> i32;
    }

    #[link(name = "mpr")]
    unsafe extern "system" {
        fn WNetGetConnectionW(local: *const u16, remote: *mut u16, len: *mut u32) -> u32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHObjectProperties(
            hwnd: isize,
            shop_object_type: u32,
            object_name: *const u16,
            property_page: *const u16,
        ) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn wide_path(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn from_wide(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn drive_letter(p: &Path) -> Option<char> {
        let s = p.to_string_lossy();
        let bytes = s.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            Some((bytes[0] as char).to_ascii_uppercase())
        } else {
            None
        }
    }

    fn normalized_root(p: &Path) -> String {
        if let Some(letter) = drive_letter(p) {
            format!("{letter}:\\")
        } else {
            let mut s = p.to_string_lossy().into_owned();
            if !s.ends_with('\\') {
                s.push('\\');
            }
            s
        }
    }

    fn bus_type_name(bus: u32) -> Option<&'static str> {
        match bus {
            1 => Some("SCSI"),
            2 => Some("ATAPI"),
            3 => Some("ATA"),
            4 => Some("IEEE 1394"),
            6 => Some("Fibre Channel"),
            7 => Some("USB"),
            8 => Some("RAID"),
            9 => Some("iSCSI"),
            10 => Some("SAS"),
            11 => Some("SATA"),
            12 => Some("SD"),
            13 => Some("MMC"),
            14 => Some("Virtual"),
            15 => Some("File-Backed Virtual"),
            16 => Some("Storage Spaces"),
            17 => Some("NVMe"),
            _ => None,
        }
    }

    fn cstr_at(buf: &[u8], offset: u32) -> Option<String> {
        let off = offset as usize;
        if off == 0 || off >= buf.len() {
            return None;
        }
        let slice = &buf[off..];
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        let s = String::from_utf8_lossy(&slice[..end]).trim().to_owned();
        (!s.is_empty()).then_some(s)
    }

    fn query_storage_device(letter: char) -> (Option<String>, Option<String>) {
        let dev = wide(&format!("\\\\.\\{letter}:"));
        // SAFETY: read-only metadata query on the volume device handle.
        let h = unsafe {
            CreateFileW(
                dev.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                0,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return (None, None);
        }
        let query = StoragePropertyQuery {
            property_id: 0, // StorageDeviceProperty
            query_type: 0,  // PropertyStandardQuery
            additional_parameters: [0],
        };
        let mut buf = [0u8; 1024];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &query as *const _ as *const c_void,
                std::mem::size_of::<StoragePropertyQuery>() as u32,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        unsafe { CloseHandle(h) };
        if ok == 0 || (returned as usize) < std::mem::size_of::<StorageDeviceDescriptor>() {
            return (None, None);
        }
        // SAFETY: `buf` is at least `size_of::<StorageDeviceDescriptor>()` bytes and read via unaligned copy.
        let desc = unsafe { (buf.as_ptr() as *const StorageDeviceDescriptor).read_unaligned() };
        let vendor = cstr_at(&buf[..returned as usize], desc.vendor_id_offset);
        let product = cstr_at(&buf[..returned as usize], desc.product_id_offset);
        let model = match (vendor, product) {
            (Some(v), Some(p)) if !p.to_ascii_lowercase().starts_with(&v.to_ascii_lowercase()) => {
                Some(format!("{v} {p}"))
            }
            (_, Some(p)) => Some(p),
            (Some(v), None) => Some(v),
            (None, None) => None,
        };
        let bus = bus_type_name(desc.bus_type).map(str::to_owned);
        (model, bus)
    }

    pub(super) fn read_drive_props_meta(mount_point: &Path, kind: DriveKind) -> DrivePropsMeta {
        let root = normalized_root(mount_point);
        let root_w = wide(&root);

        let dtype = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        let mut avail = 0u64;
        let mut total = 0u64;
        let mut free = 0u64;
        let space_ok = unsafe { GetDiskFreeSpaceExW(root_w.as_ptr(), &mut avail, &mut total, &mut free) } != 0;

        let mut label_buf = [0u16; 261];
        let mut fs_buf = [0u16; 64];
        let mut serial_num = 0u32;
        let mut fs_flags = 0u32;
        let vol_ok = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                label_buf.as_mut_ptr(),
                label_buf.len() as u32,
                &mut serial_num,
                std::ptr::null_mut(),
                &mut fs_flags,
                fs_buf.as_mut_ptr(),
                fs_buf.len() as u32,
            )
        } != 0;

        let exists = space_ok || vol_ok || mount_point.exists();
        let label = if vol_ok { from_wide(&label_buf) } else { String::new() };
        let fs_name = if vol_ok { from_wide(&fs_buf) } else { String::new() };
        let serial = (vol_ok && serial_num != 0).then(|| format_volume_serial(serial_num));

        let drive_type = match (kind, dtype) {
            (DriveKind::Network, _) | (_, DRIVE_REMOTE) => "Network Drive",
            (DriveKind::Removable, _) | (_, DRIVE_REMOVABLE) => "Removable Disk",
            (_, DRIVE_CDROM) => "Optical Drive",
            (_, DRIVE_RAMDISK) => "RAM Disk",
            (_, DRIVE_FIXED) | (DriveKind::System, _) => "Local Disk",
        }
        .to_owned();

        let attrs = unsafe { GetFileAttributesW(root_w.as_ptr()) };
        let (compressed, content_indexed) = if attrs != INVALID_FILE_ATTRIBUTES {
            (
                attrs & FILE_ATTRIBUTE_COMPRESSED != 0,
                attrs & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED == 0,
            )
        } else {
            (false, true)
        };

        let mut guid_buf = [0u16; 64];
        let volume_guid = if unsafe {
            GetVolumeNameForVolumeMountPointW(root_w.as_ptr(), guid_buf.as_mut_ptr(), guid_buf.len() as u32)
        } != 0
        {
            let g = from_wide(&guid_buf);
            (!g.is_empty()).then_some(g)
        } else {
            None
        };

        let network_target = if let Some(letter) = drive_letter(mount_point) {
            let local = wide(&format!("{letter}:"));
            let mut remote = [0u16; 512];
            let mut len = remote.len() as u32;
            if unsafe { WNetGetConnectionW(local.as_ptr(), remote.as_mut_ptr(), &mut len) } == 0 {
                let r = from_wide(&remote);
                (!r.is_empty()).then_some(r)
            } else {
                None
            }
        } else if is_network_path(mount_point) {
            Some(mount_point.display().to_string())
        } else {
            None
        };

        let (device_name, bus_type) = match drive_letter(mount_point) {
            Some(letter) if kind != DriveKind::Network && dtype != DRIVE_REMOTE => {
                query_storage_device(letter)
            }
            _ => (None, None),
        };

        DrivePropsMeta {
            exists,
            label,
            drive_type,
            fs_name,
            serial,
            total,
            free: avail,
            used: total.saturating_sub(avail),
            network_target,
            device_name,
            bus_type,
            volume_guid,
            read_only_volume: vol_ok && (fs_flags & FILE_READ_ONLY_VOLUME != 0),
            supports_compression: vol_ok && (fs_flags & FILE_FILE_COMPRESSION != 0),
            compressed,
            content_indexed,
            fs_flags,
            mount_options: None,
            inodes_total: None,
            inodes_free: None,
        }
    }

    pub(crate) fn set_volume_label(root: &Path, label: &str) -> io::Result<()> {
        let root_w = wide(&normalized_root(root));
        let label_w = wide(label);
        let ptr = if label.is_empty() {
            std::ptr::null()
        } else {
            label_w.as_ptr()
        };
        // SAFETY: `root_w` and `label_w` are NUL-terminated UTF-16 buffers.
        if unsafe { SetVolumeLabelW(root_w.as_ptr(), ptr) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(crate) fn set_drive_compression(root: &Path, on: bool) -> io::Result<()> {
        let root_w = wide(&normalized_root(root));
        // SAFETY: opens the volume root directory handle with backup semantics to issue FSCTL_SET_COMPRESSION.
        let h = unsafe {
            CreateFileW(
                root_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                0,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let fmt: u16 = if on {
            COMPRESSION_FORMAT_DEFAULT
        } else {
            COMPRESSION_FORMAT_NONE
        };
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_SET_COMPRESSION,
                &fmt as *const u16 as *const c_void,
                std::mem::size_of::<u16>() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let err = io::Error::last_os_error();
        unsafe { CloseHandle(h) };
        if ok != 0 { Ok(()) } else { Err(err) }
    }

    pub(crate) fn set_drive_indexed(root: &Path, on: bool) -> io::Result<()> {
        let root_w = wide(&normalized_root(root));
        let attrs = unsafe { GetFileAttributesW(root_w.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return Err(io::Error::last_os_error());
        }
        let next = if on {
            attrs & !FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
        } else {
            attrs | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
        };
        if unsafe { SetFileAttributesW(root_w.as_ptr(), next) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn launch_disk_cleanup(root: &Path) -> Result<(), String> {
        let Some(letter) = drive_letter(root) else {
            return Err("Disk Cleanup requires a drive letter.".to_owned());
        };
        std::process::Command::new("cleanmgr.exe")
            .args(["/d", &letter.to_string()])
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not start Disk Cleanup: {e}"))
    }

    pub(super) fn launch_optimize_drives() -> Result<(), String> {
        std::process::Command::new("dfrgui.exe")
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not start Optimize Drives: {e}"))
    }

    pub(super) fn launch_windows_properties(root: &Path, page: Option<&str>) {
        const SHOP_FILEPATH: u32 = 0x2;
        let obj = wide_path(root);
        let page_w = page.map(wide);
        // Run on a short-lived thread so the modal/COM shell property sheet never blocks egui.
        std::thread::spawn(move || {
            let page_ptr = page_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
            // SAFETY: NUL-terminated UTF-16 strings passed to shell32!SHObjectProperties.
            unsafe { SHObjectProperties(0, SHOP_FILEPATH, obj.as_ptr(), page_ptr) };
        });
    }
}

// ==============================================================================================
// Platform backend: Linux / Unix
// ==============================================================================================

#[cfg(not(windows))]
mod platform {
    use super::*;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    fn read_mount_entry(mount_point: &Path) -> Option<(String, String, String)> {
        let target = mount_point.to_string_lossy();
        let text = fs::read_to_string("/proc/mounts").ok()?;
        let mut best: Option<(String, String, String)> = None;
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(dev), Some(mp), Some(fstype), Some(opts)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let decoded = mp.replace("\\040", " ");
            if decoded == target.as_ref() {
                best = Some((dev.to_owned(), fstype.to_owned(), opts.to_owned()));
            }
        }
        best
    }

    fn label_for_device(dev: &str) -> Option<String> {
        let canonical = fs::canonicalize(dev).ok()?;
        for entry in fs::read_dir("/dev/disk/by-label").ok()?.flatten() {
            if fs::canonicalize(entry.path()).ok().as_ref() == Some(&canonical) {
                let raw = entry.file_name().to_string_lossy().into_owned();
                return Some(raw.replace("\\x20", " "));
            }
        }
        None
    }

    pub(super) fn read_drive_props_meta(mount_point: &Path, kind: DriveKind) -> DrivePropsMeta {
        let exists = mount_point.exists();
        let (device_name, fs_name, mount_options) = match read_mount_entry(mount_point) {
            Some((d, f, o)) => (Some(d), f, Some(o)),
            None => (None, String::new(), None),
        };
        let label = device_name
            .as_deref()
            .and_then(label_for_device)
            .unwrap_or_default();
        let read_only_volume = mount_options
            .as_deref()
            .is_some_and(|o| o.split(',').any(|tok| tok == "ro"));

        let mut total = 0u64;
        let mut free = 0u64;
        let mut inodes_total = None;
        let mut inodes_free = None;
        if let Ok(cpath) = CString::new(mount_point.as_os_str().as_bytes()) {
            let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statvfs(cpath.as_ptr(), &mut st) } == 0 {
                let frsize = st.f_frsize as u64;
                total = (st.f_blocks as u64).saturating_mul(frsize);
                free = (st.f_bavail as u64).saturating_mul(frsize);
                if st.f_files > 0 {
                    inodes_total = Some(st.f_files as u64);
                    inodes_free = Some(st.f_favail as u64);
                }
            }
        }

        let drive_type = match kind {
            DriveKind::System => "Local Volume",
            DriveKind::Removable => "Removable Drive",
            DriveKind::Network => "Network Share",
        }
        .to_owned();

        DrivePropsMeta {
            exists,
            label,
            drive_type,
            fs_name,
            serial: None,
            total,
            free,
            used: total.saturating_sub(free),
            network_target: (kind == DriveKind::Network).then(|| mount_point.display().to_string()),
            device_name,
            bus_type: None,
            volume_guid: None,
            read_only_volume,
            supports_compression: false,
            compressed: false,
            content_indexed: false,
            fs_flags: 0,
            mount_options,
            inodes_total,
            inodes_free,
        }
    }
}

#[cfg(windows)]
pub(crate) use platform::{set_drive_compression, set_drive_indexed, set_volume_label};

pub(crate) fn read_drive_props_meta(mount_point: &Path, kind: DriveKind) -> DrivePropsMeta {
    platform::read_drive_props_meta(mount_point, kind)
}

// ==============================================================================================
// Fluent UI
// ==============================================================================================

fn info_row(ui: &mut Ui, m: &Metrics, pal: &Palette, key: &str, add_value: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .inner_margin(Margin::symmetric((m.pad * 1.2) as i8, (m.pad * 0.7) as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(m.accessibility_scale * 92.0, m.font * 1.3),
                    Layout::left_to_right(Align::Min),
                    |ui| {
                        ui.label(RichText::new(key).color(pal.text_secondary));
                    },
                );
                add_value(ui);
            });
        });
}

fn value_text(ui: &mut Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(text.into()).selectable(true).wrap());
}

fn banner(ui: &mut Ui, m: &Metrics, bg: Color32, fg: Color32, text: &str) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(m.radius))
        .inner_margin(Margin::symmetric((m.pad * 1.4) as i8, (m.pad * 0.85) as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).color(fg)).wrap());
        });
    ui.add_space(m.pad * 0.7);
}

/// Draws a clean Fluent storage ring (donut chart) mirroring Windows Explorer's used/free chart.
fn paint_storage_ring(ui: &mut Ui, m: &Metrics, pal: &Palette, used: u64, total: u64) {
    let size = m.accessibility_scale * 74.0;
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let center = rect.center();
    let thick = (m.accessibility_scale * 8.5).max(5.0);
    let radius = (size - thick) * 0.5 - 1.0;
    let frac = if total > 0 {
        (used as f32 / total as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let used_color = if frac >= 0.90 { pal.danger } else { pal.accent };
    let track_color = pal.subtle_hover;

    let painter = ui.painter();
    painter.circle_stroke(center, radius, Stroke::new(thick, track_color));

    if frac > 0.002 {
        let steps = ((frac * 64.0).ceil() as usize).max(4);
        let start = -std::f32::consts::FRAC_PI_2;
        let sweep = frac * std::f32::consts::TAU;
        let pts: Vec<egui::Pos2> = (0..=steps)
            .map(|i| {
                let a = start + sweep * (i as f32 / steps as f32);
                pos2(center.x + radius * a.cos(), center.y + radius * a.sin())
            })
            .collect();
        painter.add(egui::Shape::line(pts, Stroke::new(thick, used_color)));
    }

    let pct_text = if total > 0 {
        format!("{}%", (frac * 100.0).round() as u32)
    } else {
        "—".to_owned()
    };
    painter.text(
        center,
        Align2::CENTER_CENTER,
        pct_text,
        FontId::proportional(m.font * 1.05),
        pal.text,
    );
}

fn color_swatch(ui: &mut Ui, m: &Metrics, color: Color32) {
    let sz = m.accessibility_scale * 10.0;
    let (r, _) = ui.allocate_exact_size(vec2(sz, sz), Sense::hover());
    ui.painter()
        .rect_filled(r, CornerRadius::same(2), color);
}

fn tab_bar(ui: &mut Ui, m: &Metrics, pal: &Palette, active: &mut DrivePropsTab) {
    egui::Frame::new()
        .fill(pal.control)
        .corner_radius(CornerRadius::same(m.radius))
        .stroke(Stroke::new(1.0, pal.control_stroke))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let tabs = [
                (DrivePropsTab::General, "General"),
                (DrivePropsTab::Tools, "Tools"),
                (DrivePropsTab::Hardware, "Hardware"),
            ];
            let each_w = ((ui.available_width() - 6.0) / tabs.len() as f32).max(60.0);
            let h = m.accessibility_scale * 26.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for (tab, label) in tabs {
                    let selected = *active == tab;
                    let (rect, resp) = ui.allocate_exact_size(vec2(each_w, h), Sense::click());
                    let bg = if selected {
                        pal.layer
                    } else if resp.hovered() {
                        pal.hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    if bg != Color32::TRANSPARENT {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(m.radius.saturating_sub(1)), bg);
                    }
                    if selected {
                        ui.painter().rect_stroke(
                            rect,
                            CornerRadius::same(m.radius.saturating_sub(1)),
                            Stroke::new(1.0, pal.control_stroke),
                            StrokeKind::Inside,
                        );
                    }
                    let col = if selected { pal.text } else { pal.text_secondary };
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        label,
                        FontId::proportional(m.font),
                        col,
                    );
                    if resp.clicked() {
                        *active = tab;
                    }
                }
            });
        });
}

pub(crate) fn drive_props_title(p: &DriveProps) -> String {
    let mp = p.mount_point.display().to_string();
    let short = mp.trim_end_matches(['\\', '/']);
    if p.meta.label.is_empty() {
        format!("{} ({short}) – Properties", p.meta.drive_type)
    } else {
        format!("{} ({short}) – Properties", truncate(&p.meta.label, 30))
    }
}

pub(crate) fn drive_props_content(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    p: &mut DriveProps,
) -> DrivePropsUi {
    let mut out = DrivePropsUi::default();
    let meta = &p.meta;

    // Header: drive icon + editable volume label (Windows) or title (Linux).
    let icon_size = m.icon * 2.4;
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(icon_size, icon_size), Sense::hover());
        let icon = match p.kind {
            DriveKind::Removable => "usb",
            DriveKind::Network => "network",
            DriveKind::System => "drive",
        };
        draw_path_icon(
            ui,
            r.center(),
            icon_size,
            &make_icon_key(true, None, &p.mount_point),
            &p.mount_point,
            icon,
            pal.text,
        );

        ui.vertical(|ui| {
            let can_edit_label = cfg!(windows)
                && meta.exists
                && !meta.read_only_volume
                && p.kind != DriveKind::Network;
            if can_edit_label {
                let changed = p.label_edit.trim() != meta.label.trim();
                ui.horizontal(|ui| {
                    let btn_w = if changed { m.accessibility_scale * 64.0 } else { 0.0 };
                    let field_w = (ui.available_width() - btn_w - m.pad * 0.6).max(120.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut p.label_edit)
                            .desired_width(field_w)
                            .hint_text("Volume label")
                            .font(FontId::proportional(m.font)),
                    );
                    if resp.changed() {
                        p.label_dirty = true;
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (changed && primary_button(ui, m, pal, "Apply").clicked())
                        || (changed && enter)
                    {
                        out.apply_label = Some(p.label_edit.trim().to_owned());
                    }
                });
            } else {
                let heading = if meta.label.is_empty() {
                    meta.drive_type.clone()
                } else {
                    meta.label.clone()
                };
                ui.add(
                    egui::Label::new(RichText::new(heading).size(m.font * 1.35))
                        .selectable(true)
                        .wrap(),
                );
            }
            let mp_text = p.mount_point.display().to_string();
            let sub = if meta.fs_name.is_empty() {
                format!("{}  ·  {}", meta.drive_type, mp_text)
            } else {
                format!("{}  ·  {}  ·  {}", meta.drive_type, meta.fs_name, mp_text)
            };
            ui.label(RichText::new(sub).color(pal.text_secondary));
        });
    });

    ui.add_space(m.pad * 0.8);
    tab_bar(ui, m, pal, &mut p.tab);
    ui.add_space(m.pad * 0.9);

    if !meta.exists {
        banner(
            ui,
            m,
            pal.danger_bg,
            pal.danger,
            "This drive is no longer available or has been disconnected.",
        );
    }
    if meta.read_only_volume {
        banner(
            ui,
            m,
            pal.control,
            pal.text_secondary,
            "This volume is read-only. Label and attribute changes are disabled.",
        );
    }
    if let Some(e) = &p.error {
        banner(ui, m, pal.danger_bg, pal.danger, e);
    }
    if let Some(msg) = &p.info {
        banner(ui, m, pal.success_bg, pal.success, msg);
    }

    match p.tab {
        DrivePropsTab::General => {
            // Details card
            fl_card(ui, m, pal, |ui| {
                info_row(ui, m, pal, "Type", |ui| value_text(ui, &meta.drive_type));
                fl_divider(ui, m, pal);
                info_row(ui, m, pal, "File system", |ui| {
                    value_text(
                        ui,
                        if meta.fs_name.is_empty() { "Unknown" } else { &meta.fs_name },
                    );
                });
                if let Some(net) = &meta.network_target {
                    fl_divider(ui, m, pal);
                    info_row(ui, m, pal, "Network path", |ui| value_text(ui, net));
                }
                if let Some(serial) = &meta.serial {
                    fl_divider(ui, m, pal);
                    info_row(ui, m, pal, "Volume serial", |ui| value_text(ui, serial));
                } else if let Some(dev) = &meta.device_name {
                    fl_divider(ui, m, pal);
                    info_row(ui, m, pal, "Device", |ui| value_text(ui, dev));
                }
            });

            // Capacity & storage chart
            fl_section(ui, m, pal, "Storage");
            fl_card(ui, m, pal, |ui| {
                egui::Frame::new()
                    .inner_margin(Margin::symmetric((m.pad * 1.2) as i8, (m.pad * 0.9) as i8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            paint_storage_ring(ui, m, pal, meta.used, meta.total);
                            ui.add_space(m.pad * 0.8);
                            ui.vertical(|ui| {
                                let used_col = if meta.total > 0
                                    && (meta.used as f64 / meta.total as f64) >= 0.90
                                {
                                    pal.danger
                                } else {
                                    pal.accent
                                };
                                ui.horizontal(|ui| {
                                    color_swatch(ui, m, used_col);
                                    ui.label(RichText::new("Used:").color(pal.text_secondary));
                                    value_text(ui, format_size(meta.used));
                                });
                                ui.label(
                                    RichText::new(format!("{} bytes", group_digits(meta.used)))
                                        .size(m.font * 0.85)
                                        .color(pal.text_secondary),
                                );
                                ui.add_space(m.pad * 0.3);
                                ui.horizontal(|ui| {
                                    color_swatch(ui, m, pal.subtle_hover);
                                    ui.label(RichText::new("Free:").color(pal.text_secondary));
                                    value_text(ui, format_size(meta.free));
                                });
                                ui.label(
                                    RichText::new(format!("{} bytes", group_digits(meta.free)))
                                        .size(m.font * 0.85)
                                        .color(pal.text_secondary),
                                );
                            });
                        });
                    });
                fl_divider(ui, m, pal);
                info_row(ui, m, pal, "Capacity", |ui| {
                    value_text(
                        ui,
                        format!(
                            "{} ({} bytes)",
                            format_size(meta.total),
                            group_digits(meta.total)
                        ),
                    );
                });
                if cfg!(windows) && meta.exists && p.kind != DriveKind::Network && !meta.read_only_volume {
                    fl_divider(ui, m, pal);
                    fl_row(
                        ui,
                        m,
                        pal,
                        "Disk Cleanup",
                        Some("Free up space by removing temporary and system files."),
                        |ui| {
                            if secondary_button(ui, m, pal, "Clean up").clicked() {
                                out.disk_cleanup = true;
                            }
                        },
                    );
                }
            });

            // Windows NTFS/volume attributes (mirrors Explorer's checkboxes directly)
            if cfg!(windows) && meta.exists && p.kind != DriveKind::Network && !meta.read_only_volume {
                fl_section(ui, m, pal, "Attributes");
                fl_card(ui, m, pal, |ui| {
                    if meta.supports_compression {
                        fl_row(
                            ui,
                            m,
                            pal,
                            "Compress this drive",
                            Some("Save disk space using NTFS compression on new items."),
                            |ui| {
                                let mut on = meta.compressed;
                                fl_switch(ui, m, pal, &mut on);
                                if on != meta.compressed {
                                    out.set_compressed = Some(on);
                                }
                            },
                        );
                        fl_divider(ui, m, pal);
                    }
                    fl_row(
                        ui,
                        m,
                        pal,
                        "Allow content indexing",
                        Some("Index file contents on this drive in addition to file properties."),
                        |ui| {
                            let mut on = meta.content_indexed;
                            fl_switch(ui, m, pal, &mut on);
                            if on != meta.content_indexed {
                                out.set_indexed = Some(on);
                            }
                        },
                    );
                });
            }
        }
        DrivePropsTab::Tools => {
            if cfg!(windows) {
                fl_card(ui, m, pal, |ui| {
                    fl_row(
                        ui,
                        m,
                        pal,
                        "Error checking",
                        Some("Check the drive for file system errors."),
                        |ui| {
                            if secondary_button(ui, m, pal, "Check").clicked() {
                                out.error_checking = true;
                            }
                        },
                    );
                    fl_divider(ui, m, pal);
                    fl_row(
                        ui,
                        m,
                        pal,
                        "Optimize and defragment",
                        Some("Optimize or trim the drive to help it run more efficiently."),
                        |ui| {
                            if secondary_button(ui, m, pal, "Optimize").clicked() {
                                out.optimize_drives = true;
                            }
                        },
                    );
                    if p.kind != DriveKind::Network && !meta.read_only_volume {
                        fl_divider(ui, m, pal);
                        fl_row(
                            ui,
                            m,
                            pal,
                            "Disk Cleanup",
                            Some("Remove temporary files, thumbnails, and system caches."),
                            |ui| {
                                if secondary_button(ui, m, pal, "Clean up").clicked() {
                                    out.disk_cleanup = true;
                                }
                            },
                        );
                    }
                    if p.kind == DriveKind::Removable {
                        fl_divider(ui, m, pal);
                        fl_row(
                            ui,
                            m,
                            pal,
                            "Format drive",
                            Some("Erase and reformat this removable volume."),
                            |ui| {
                                if secondary_button(ui, m, pal, "Format…").clicked() {
                                    out.format = true;
                                }
                            },
                        );
                    }
                });
            } else {
                fl_card(ui, m, pal, |ui| {
                    info_row(ui, m, pal, "Mount point", |ui| {
                        value_text(ui, p.mount_point.display().to_string());
                    });
                    if let Some(opts) = &meta.mount_options {
                        fl_divider(ui, m, pal);
                        info_row(ui, m, pal, "Mount options", |ui| value_text(ui, opts));
                    }
                    fl_divider(ui, m, pal);
                    fl_row(
                        ui,
                        m,
                        pal,
                        "Terminal",
                        Some("Open a terminal at this volume's mount point."),
                        |ui| {
                            if secondary_button(ui, m, pal, "Open").clicked() {
                                out.open_terminal = true;
                            }
                        },
                    );
                    if p.kind == DriveKind::Removable {
                        fl_divider(ui, m, pal);
                        fl_row(
                            ui,
                            m,
                            pal,
                            "Format drive",
                            Some("Erase and reformat this removable volume."),
                            |ui| {
                                if secondary_button(ui, m, pal, "Format…").clicked() {
                                    out.format = true;
                                }
                            },
                        );
                    }
                });
            }
        }
        DrivePropsTab::Hardware => {
            fl_card(ui, m, pal, |ui| {
                if let Some(dev) = &meta.device_name {
                    info_row(
                        ui,
                        m,
                        pal,
                        if cfg!(windows) { "Disk drive" } else { "Device" },
                        |ui| value_text(ui, dev),
                    );
                    fl_divider(ui, m, pal);
                }
                if let Some(bus) = &meta.bus_type {
                    info_row(ui, m, pal, "Bus type", |ui| value_text(ui, bus));
                    fl_divider(ui, m, pal);
                }
                info_row(ui, m, pal, "Mount point", |ui| {
                    value_text(ui, p.mount_point.display().to_string());
                });
                if let Some(guid) = &meta.volume_guid {
                    fl_divider(ui, m, pal);
                    info_row(ui, m, pal, "Volume GUID", |ui| value_text(ui, guid));
                }
                if let (Some(tot), Some(free)) = (meta.inodes_total, meta.inodes_free) {
                    fl_divider(ui, m, pal);
                    info_row(ui, m, pal, "Inodes", |ui| {
                        value_text(
                            ui,
                            format!("{} free of {}", group_digits(free), group_digits(tot)),
                        );
                    });
                }
            });

            if cfg!(windows) {
                let caps = fs_capability_names(meta.fs_flags);
                if !caps.is_empty() {
                    fl_section(ui, m, pal, "Volume capabilities");
                    fl_card(ui, m, pal, |ui| {
                        egui::Frame::new()
                            .inner_margin(Margin::symmetric((m.pad * 1.2) as i8, (m.pad * 0.8) as i8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(caps.join("  ·  ")).color(pal.text_secondary),
                                    )
                                    .wrap(),
                                );
                            });
                    });
                }
            }
        }
    }

    ui.add_space(m.pad * 1.1);
    ui.horizontal_wrapped(|ui| {
        if meta.exists && secondary_button(ui, m, pal, "Open").clicked() {
            out.open = true;
        }
        if p.kind == DriveKind::Removable && meta.exists {
            if secondary_button(ui, m, pal, "Format…").clicked() {
                out.format = true;
            }
            if secondary_button(ui, m, pal, "Eject").clicked() {
                out.eject = true;
            }
        }
        if secondary_button(ui, m, pal, "Copy path").clicked() {
            out.copy_path = true;
        }
        if cfg!(windows) && meta.exists && secondary_button(ui, m, pal, "Windows Properties…").clicked() {
            out.native_properties = true;
        }
    });
    ui.add_space(m.pad * 0.4);
    out
}

impl Explorer {
    /// Applies a Drive Properties UI action (including Win32 API calls + UAC elevation fallback).
    pub(crate) fn apply_drive_props_ui(&mut self, p: &mut DriveProps, asked: DrivePropsUi) {
        if let Some(new_label) = asked.apply_label {
            if let Err(why) = validate_drive_label(&new_label, &p.meta.fs_name) {
                p.error = Some(why);
                p.info = None;
            } else {
                #[cfg(windows)]
                match set_volume_label(&p.mount_point, &new_label) {
                    Ok(()) => {
                        p.error = None;
                        p.info = Some("Volume label updated.".to_owned());
                        p.label_dirty = false;
                        p.meta = read_drive_props_meta(&p.mount_point, p.kind);
                        p.label_edit = p.meta.label.clone();
                        self.core.drive_ctl.poke();
                    }
                    Err(e) if is_denied_io(&e) && !is_elevated() => {
                        p.error = None;
                        p.info = Some("Waiting for administrator approval…".to_owned());
                        p.label_dirty = false;
                        let op = AdminOp::SetVolumeLabel {
                            root: p.mount_point.clone(),
                            label: new_label,
                        };
                        let ctl = self.core.drive_ctl.clone();
                        self.run_job("Updating volume label…", move || {
                            let res = run_elevated(&op);
                            ctl.poke();
                            res
                        });
                    }
                    Err(e) => {
                        p.error = Some(format!("Could not change volume label: {e}"));
                        p.info = None;
                    }
                }
            }
        }

        if let Some(on) = asked.set_compressed {
            #[cfg(windows)]
            match set_drive_compression(&p.mount_point, on) {
                Ok(()) => {
                    p.error = None;
                    p.info = Some(if on {
                        "Drive compression enabled for new items.".to_owned()
                    } else {
                        "Drive compression disabled for new items.".to_owned()
                    });
                    p.meta = read_drive_props_meta(&p.mount_point, p.kind);
                }
                Err(e) if is_denied_io(&e) && !is_elevated() => {
                    p.error = None;
                    p.info = Some("Waiting for administrator approval…".to_owned());
                    let op = AdminOp::SetDriveCompression {
                        root: p.mount_point.clone(),
                        on,
                    };
                    self.run_job("Updating drive compression…", move || run_elevated(&op));
                }
                Err(e) => {
                    p.error = Some(format!("Could not change drive compression: {e}"));
                    p.info = None;
                }
            }
        }

        if let Some(on) = asked.set_indexed {
            #[cfg(windows)]
            match set_drive_indexed(&p.mount_point, on) {
                Ok(()) => {
                    p.error = None;
                    p.info = Some(if on {
                        "Content indexing enabled.".to_owned()
                    } else {
                        "Content indexing disabled.".to_owned()
                    });
                    p.meta = read_drive_props_meta(&p.mount_point, p.kind);
                }
                Err(e) if is_denied_io(&e) && !is_elevated() => {
                    p.error = None;
                    p.info = Some("Waiting for administrator approval…".to_owned());
                    let op = AdminOp::SetDriveIndexed {
                        root: p.mount_point.clone(),
                        on,
                    };
                    self.run_job("Updating indexing attribute…", move || run_elevated(&op));
                }
                Err(e) => {
                    p.error = Some(format!("Could not change indexing attribute: {e}"));
                    p.info = None;
                }
            }
        }

        #[cfg(windows)]
        {
            if asked.disk_cleanup {
                if let Err(e) = platform::launch_disk_cleanup(&p.mount_point) {
                    p.error = Some(e);
                }
            }
            if asked.optimize_drives {
                if let Err(e) = platform::launch_optimize_drives() {
                    p.error = Some(e);
                }
            }
            if asked.error_checking {
                platform::launch_windows_properties(&p.mount_point, Some("Tools"));
            }
            if asked.native_properties {
                platform::launch_windows_properties(&p.mount_point, None);
            }
        }

        if asked.open {
            self.navigate(self.win.active, p.mount_point.clone());
        }
        if asked.copy_path {
            self.win.ui.copy_text(p.mount_point.display().to_string());
        }
        if asked.format {
            self.open_format_dialog(p.mount_point.clone(), p.anchor);
        }
        if asked.eject {
            self.apply(Action::EjectRemovable(p.mount_point.clone()));
        }
        if asked.open_terminal {
            self.apply(Action::OpenTerminal(p.mount_point.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_validation_matches_windows_filesystem_limits() {
        assert!(validate_drive_label("DATA", "FAT32").is_ok());
        assert!(validate_drive_label("12345678901", "FAT32").is_ok());
        assert!(validate_drive_label("123456789012", "FAT32").is_err());
        assert!(validate_drive_label("BAD.LABEL", "FAT32").is_err());

        assert!(validate_drive_label("Local Disk With Long Name", "NTFS").is_ok());
        assert!(validate_drive_label(&"A".repeat(33), "NTFS").is_err());
        assert!(validate_drive_label("", "NTFS").is_ok());
    }

    #[test]
    fn serial_and_capability_helpers_format_cleanly() {
        assert_eq!(format_volume_serial(0x1A2B_3C4D), "1A2B-3C4D");
        let caps = fs_capability_names(0x0000_0010 | 0x0002_0000);
        assert!(caps.contains(&"File-based compression"));
        assert!(caps.contains(&"File encryption (EFS)"));
    }
}
