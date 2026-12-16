//! Windows formatting backend (`fmifs.dll` `FormatEx` + Win32 volume/safety probes).

use super::*;
use std::cell::RefCell;
use std::ffi::c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetDiskFreeSpaceExW(dir: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetVolumeInformationW(
        root: *const u16,
        name: *mut u16,
        name_len: u32,
        serial: *mut u32,
        max_component: *mut u32,
        flags: *mut u32,
        fs_name: *mut u16,
        fs_len: u32,
    ) -> i32;
    fn GetVolumeNameForVolumeMountPointW(mount: *const u16, name: *mut u16, len: u32) -> i32;
    fn GetVolumePathNameW(file_name: *const u16, volume_path: *mut u16, buf_len: u32) -> i32;
    fn GetSystemWindowsDirectoryW(buf: *mut u16, size: u32) -> u32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: isize,
    ) -> isize;
    fn DeviceIoControl(
        h: isize,
        code: u32,
        in_buf: *const c_void,
        in_len: u32,
        out_buf: *mut c_void,
        out_len: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn GetLastError() -> u32;
    fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
    fn GetProcAddress(module: isize, proc_name: *const u8) -> *const c_void;
    fn FreeLibrary(module: isize) -> i32;
}

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_DISK_IS_WRITABLE: u32 = 0x0007_0024;
const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
const FSCTL_SET_COMPRESSION: u32 = 0x0009_C040;
const ERROR_WRITE_PROTECT: u32 = 19;

const FMIFS_REMOVABLE: u32 = 0x0B;
const FMIFS_HARDDISK: u32 = 0x0C;

// fmifs CALLBACKCOMMAND values
const CB_PROGRESS: u32 = 0;
const CB_INCOMPATIBLE_MEDIA: u32 = 4;
const CB_ACCESS_DENIED: u32 = 5;
const CB_MEDIA_WRITE_PROTECTED: u32 = 6;
const CB_VOLUME_IN_USE: u32 = 7;
const CB_CANT_QUICK_FORMAT: u32 = 8;
const CB_DONE: u32 = 11;
const CB_BAD_LABEL: u32 = 12;
const CB_CLUSTER_SIZE_TOO_SMALL: u32 = 16;
const CB_CLUSTER_SIZE_TOO_BIG: u32 = 17;
const CB_VOLUME_TOO_SMALL: u32 = 18;
const CB_VOLUME_TOO_BIG: u32 = 19;
const CB_NO_FILE_SYSTEM: u32 = 20;
const CB_CANT_LOCK: u32 = 21;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Resolves the volume mount path (`C:\`, `E:\`, etc.) for an existing ancestor of `path`.
fn volume_mount_path(path: &Path) -> Option<String> {
    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let w = wide(&probe.to_string_lossy());
    let mut vol_root = [0u16; 260];
    if unsafe { GetVolumePathNameW(w.as_ptr(), vol_root.as_mut_ptr(), vol_root.len() as u32) } == 0 {
        return None;
    }
    let s = from_wide(&vol_root);
    (!s.is_empty()).then_some(s)
}

/// Returns the filesystem name (e.g. `"FAT32"`, `"NTFS"`, `"exFAT"`) of the volume hosting `path`.
pub(super) fn volume_fs_name(path: &Path) -> Option<String> {
    let vol_root = wide(&volume_mount_path(path)?);
    let mut fs_buf = [0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(
            vol_root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    (ok != 0).then(|| from_wide(&fs_buf)).filter(|s| !s.is_empty())
}

pub(super) fn same_volume(a: &Path, b: &Path) -> bool {
    match (volume_mount_path(a), volume_mount_path(b)) {
        (Some(va), Some(vb)) => va.eq_ignore_ascii_case(&vb),
        _ => false,
    }
}

/// Fallback partition byte length via `IOCTL_DISK_GET_LENGTH_INFO` (works on RAW/unformatted volumes).
fn raw_partition_length(letter: char) -> Option<u64> {
    let path = wide(&format!("\\\\.\\{letter}:"));
    unsafe {
        let h = CreateFileW(path.as_ptr(), 0, 3, std::ptr::null_mut(), 3, 0, 0);
        if h == -1 || h == 0 {
            return None;
        }
        let mut len: i64 = 0;
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_DISK_GET_LENGTH_INFO,
            std::ptr::null(),
            0,
            &mut len as *mut i64 as *mut c_void,
            size_of::<i64>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        );
        CloseHandle(h);
        (ok != 0 && len > 0).then_some(len as u64)
    }
}

/// Extracts the uppercase drive letter only if `path` is a plain drive root (`X:` or `X:\`).
fn drive_root_letter(path: &Path) -> Option<char> {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if (bytes.len() == 2 || (bytes.len() == 3 && bytes[2] == b'\\'))
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
    {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

fn system_drive_letter() -> Option<char> {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
    if n >= 2 {
        let s = from_wide(&buf[..n as usize]);
        return s.chars().next().filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase());
    }
    std::env::var("SystemDrive")
        .ok()
        .and_then(|s| s.chars().next())
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_uppercase())
}

/// Queries `(removable_media, bus_type)` via `IOCTL_STORAGE_QUERY_PROPERTY`.
fn query_storage_bus(letter: char) -> Option<(bool, u32)> {
    #[repr(C)]
    struct Query {
        property_id: u32,
        query_type: u32,
        extra: [u8; 4],
    }
    let path = wide(&format!("\\\\.\\{letter}:"));
    unsafe {
        let h = CreateFileW(path.as_ptr(), 0, 3, std::ptr::null_mut(), 3, 0, 0);
        if h == -1 || h == 0 {
            return None;
        }
        let q = Query { property_id: 0, query_type: 0, extra: [0; 4] };
        let mut buf = [0u8; 512];
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &q as *const Query as *const c_void,
            size_of::<Query>() as u32,
            buf.as_mut_ptr() as *mut c_void,
            buf.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        );
        CloseHandle(h);
        if ok == 0 || returned < 32 {
            return None;
        }
        let removable_media = buf[10] != 0;
        let bus = u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]]);
        Some((removable_media, bus))
    }
}

fn bus_name(bus: u32) -> Option<&'static str> {
    match bus {
        4 => Some("FireWire"),
        7 => Some("USB"),
        12 => Some("SD"),
        13 => Some("MMC"),
        _ => None,
    }
}

fn is_external_bus_id(bus: u32) -> bool {
    matches!(bus, 4 | 7 | 12 | 13)
}

fn is_write_protected(letter: char) -> bool {
    let path = wide(&format!("\\\\.\\{letter}:"));
    unsafe {
        let h = CreateFileW(path.as_ptr(), 0, 3, std::ptr::null_mut(), 3, 0, 0);
        if h == -1 || h == 0 {
            return false;
        }
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_DISK_IS_WRITABLE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        );
        let err = if ok == 0 { GetLastError() } else { 0 };
        CloseHandle(h);
        ok == 0 && err == ERROR_WRITE_PROTECT
    }
}

fn volume_guid(root: &str) -> Option<String> {
    let w = wide(root);
    let mut buf = [0u16; 128];
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    (ok != 0).then(|| from_wide(&buf)).filter(|s| !s.is_empty())
}

/// Checks whether `letter` is a safe removable target. Returns `Ok((drive_type, bus_label))`.
fn check_removable_safety(letter: char) -> Result<(u32, Option<String>), String> {
    if system_drive_letter() == Some(letter) {
        return Err("The Windows system drive cannot be formatted.".to_owned());
    }
    let root = format!("{letter}:\\");
    let root_w = wide(&root);
    let dtype = unsafe { GetDriveTypeW(root_w.as_ptr()) };
    match dtype {
        DRIVE_REMOVABLE => {
            let bus = query_storage_bus(letter)
                .and_then(|(_, b)| bus_name(b))
                .unwrap_or("Removable");
            Ok((dtype, Some(bus.to_owned())))
        }
        DRIVE_FIXED => {
            let Some((rem, bus)) = query_storage_bus(letter) else {
                return Err("Could not verify that this drive is removable.".to_owned());
            };
            if !rem && !is_external_bus_id(bus) {
                return Err("Internal system drives cannot be formatted from FileFly.".to_owned());
            }
            if Path::new(&format!("{letter}:\\Windows\\System32\\ntoskrnl.exe")).exists()
                || Path::new(&format!("{letter}:\\pagefile.sys")).exists()
            {
                return Err("This drive contains Windows system files and cannot be formatted.".to_owned());
            }
            let label = bus_name(bus).unwrap_or("External");
            Ok((dtype, Some(label.to_owned())))
        }
        DRIVE_REMOTE => Err("Network drives cannot be formatted.".to_owned()),
        DRIVE_CDROM => Err("Optical drives cannot be formatted here.".to_owned()),
        DRIVE_RAMDISK => Err("RAM disks cannot be formatted here.".to_owned()),
        _ => Err("This drive is not available or cannot be formatted.".to_owned()),
    }
}

pub(super) fn probe_volume(mount_point: &Path) -> Result<VolumeProbe, String> {
    let letter = drive_root_letter(mount_point)
        .ok_or_else(|| "Only a drive root (e.g. E:\\) can be formatted.".to_owned())?;
    let root = format!("{letter}:\\");
    let root_w = wide(&root);

    let (unsafe_reason, bus_label) = match check_removable_safety(letter) {
        Ok((_, bus)) => (None, bus),
        Err(reason) => (Some(reason), None),
    };

    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let (capacity, used) = if unsafe { GetDiskFreeSpaceExW(root_w.as_ptr(), &mut avail, &mut total, &mut free) } != 0 {
        (total, total.saturating_sub(avail))
    } else {
        (raw_partition_length(letter).unwrap_or(0), 0)
    };

    let mut label_buf = [0u16; 261];
    let mut fs_buf = [0u16; 64];
    let (current_label, current_fs) = if unsafe {
        GetVolumeInformationW(
            root_w.as_ptr(),
            label_buf.as_mut_ptr(),
            label_buf.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    } != 0
    {
        let fs = from_wide(&fs_buf);
        (from_wide(&label_buf), (!fs.is_empty()).then_some(fs))
    } else {
        (String::new(), None)
    };

    Ok(VolumeProbe {
        current_fs,
        current_label,
        capacity,
        used,
        bus_label,
        write_protected: is_write_protected(letter),
        volume_id: volume_guid(&root),
        unsafe_reason,
    })
}

struct CallbackCtx<'a> {
    cancel: &'a AtomicBool,
    on_progress: &'a mut dyn FnMut(FormatProgress),
    fs_name: &'static str,
    done_ok: Option<bool>,
    error: Option<String>,
}

thread_local! {
    static ACTIVE_CTX: RefCell<*mut c_void> = const { RefCell::new(std::ptr::null_mut()) };
}

unsafe extern "system" fn fmifs_callback(command: u32, _sub_action: u32, action_info: *const c_void) -> u8 {
    // Never allow a Rust panic to unwind across the extern "system" FFI boundary into fmifs.dll.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ACTIVE_CTX.with(|cell| {
            let ptr = *cell.borrow();
            if ptr.is_null() {
                return 0;
            }
            let ctx = unsafe { &mut *(ptr as *mut CallbackCtx<'_>) };
            match command {
                CB_PROGRESS => {
                    if !action_info.is_null() {
                        let pct = unsafe { *(action_info as *const u32) }.min(100) as u8;
                        (ctx.on_progress)(FormatProgress {
                            percent: Some(pct),
                            phase: format!("Formatting as {}…", ctx.fs_name),
                        });
                    }
                    u8::from(!ctx.cancel.load(AtomicOrdering::Relaxed))
                }
                CB_DONE => {
                    let ok = !action_info.is_null() && unsafe { *(action_info as *const u8) } != 0;
                    ctx.done_ok = Some(ok);
                    1
                }
                CB_MEDIA_WRITE_PROTECTED => {
                    ctx.error = Some("Drive is write-protected.".to_owned());
                    1
                }
                CB_VOLUME_IN_USE | CB_CANT_LOCK => {
                    ctx.error = Some("Drive is in use by another program. Close open files on it and try again.".to_owned());
                    1
                }
                CB_ACCESS_DENIED => {
                    ctx.error = Some("Administrator permission is required to format this drive.".to_owned());
                    1
                }
                CB_INCOMPATIBLE_MEDIA => {
                    ctx.error = Some("The media is incompatible with the selected format options.".to_owned());
                    1
                }
                CB_CANT_QUICK_FORMAT => {
                    ctx.error = Some("Quick format is not supported for this volume. Turn off Quick Format and try again.".to_owned());
                    1
                }
                CB_BAD_LABEL => {
                    ctx.error = Some("Invalid volume label for the selected file system.".to_owned());
                    1
                }
                CB_CLUSTER_SIZE_TOO_SMALL => {
                    ctx.error = Some("Allocation unit size is too small for this drive.".to_owned());
                    1
                }
                CB_CLUSTER_SIZE_TOO_BIG => {
                    ctx.error = Some("Allocation unit size is too large for this drive.".to_owned());
                    1
                }
                CB_VOLUME_TOO_SMALL => {
                    ctx.error = Some("Drive is too small for the selected file system.".to_owned());
                    1
                }
                CB_VOLUME_TOO_BIG => {
                    ctx.error = Some("Drive is too large for the selected file system (try exFAT or NTFS).".to_owned());
                    1
                }
                CB_NO_FILE_SYSTEM => {
                    ctx.error = Some("The selected file system is not supported on this system.".to_owned());
                    1
                }
                _ => u8::from(!ctx.cancel.load(AtomicOrdering::Relaxed)),
            }
        })
    }))
    .unwrap_or(0)
}

fn enable_ntfs_compression(root: &str) -> Result<(), String> {
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_RW: u32 = 0x0000_0003;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const COMPRESSION_FORMAT_DEFAULT: u16 = 1;

    let w = wide(root);
    unsafe {
        let h = CreateFileW(
            w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_RW,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            0,
        );
        if h == -1 || h == 0 {
            return Err("Formatted, but could not enable NTFS compression.".to_owned());
        }
        let fmt = COMPRESSION_FORMAT_DEFAULT;
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            h,
            FSCTL_SET_COMPRESSION,
            &fmt as *const u16 as *const c_void,
            size_of::<u16>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        );
        CloseHandle(h);
        if ok == 0 {
            return Err("Formatted, but could not enable NTFS compression.".to_owned());
        }
    }
    Ok(())
}

pub(super) fn execute_format(
    req: &FormatRequest,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(FormatProgress),
) -> Result<Option<PathBuf>, String> {
    let letter = drive_root_letter(&req.mount_point)
        .ok_or_else(|| "Only a drive root (e.g. E:\\) can be formatted.".to_owned())?;
    let (dtype, _) = check_removable_safety(letter)?;

    if is_write_protected(letter) {
        return Err("Drive is write-protected.".to_owned());
    }
    if req.fs == FormatFs::Ntfs && req.ntfs_compression && req.allocation_unit > 4096 {
        return Err("NTFS compression requires an allocation unit size of 4096 bytes or smaller.".to_owned());
    }

    let root = format!("{letter}:\\");
    if let Some(expected_id) = &req.expected_volume_id {
        if volume_guid(&root).as_deref() != Some(expected_id.as_str()) {
            return Err("The drive changed before formatting started. Reopen Format and try again.".to_owned());
        }
    }
    if req.expected_capacity > 0 {
        let root_w = wide(&root);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let current_cap = if unsafe { GetDiskFreeSpaceExW(root_w.as_ptr(), &mut avail, &mut total, &mut free) } != 0 {
            Some(total)
        } else {
            raw_partition_length(letter)
        };
        if let Some(cap) = current_cap {
            if cap != req.expected_capacity {
                return Err("Drive capacity changed before formatting started. Reopen Format and try again.".to_owned());
            }
        }
    }

    on_progress(FormatProgress {
        percent: Some(0),
        phase: "Locking volume…".to_owned(),
    });

    type FormatExFn = unsafe extern "system" fn(
        drive_root: *const u16,
        media_flag: u32,
        format: *const u16,
        label: *const u16,
        quick_format: i32,
        cluster_size: u32,
        callback: unsafe extern "system" fn(u32, u32, *const c_void) -> u8,
    );

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    let dll_name = wide("fmifs.dll");
    let hmod = unsafe { LoadLibraryExW(dll_name.as_ptr(), 0, LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if hmod == 0 {
        return Err("Could not load Windows formatting library (fmifs.dll).".to_owned());
    }
    let proc = unsafe { GetProcAddress(hmod, b"FormatEx\0".as_ptr()) };
    if proc.is_null() {
        unsafe { FreeLibrary(hmod) };
        return Err("Windows FormatEx entry point was not found.".to_owned());
    }
    let format_ex: FormatExFn = unsafe { std::mem::transmute(proc) };

    let media_flag = if dtype == DRIVE_REMOVABLE { FMIFS_REMOVABLE } else { FMIFS_HARDDISK };
    let fs_api_name = match req.fs {
        FormatFs::Fat32 => "FAT32",
        FormatFs::ExFat => "EXFAT",
        FormatFs::Ntfs => "NTFS",
    };
    let root_w = wide(&root);
    let fs_w = wide(fs_api_name);
    let label_w = wide(&req.label);

    let mut ctx = CallbackCtx {
        cancel,
        on_progress,
        fs_name: req.fs.label(),
        done_ok: None,
        error: None,
    };
    struct CtxGuard(isize);
    impl Drop for CtxGuard {
        fn drop(&mut self) {
            ACTIVE_CTX.with(|cell| *cell.borrow_mut() = std::ptr::null_mut());
            unsafe { FreeLibrary(self.0) };
        }
    }
    ACTIVE_CTX.with(|cell| *cell.borrow_mut() = (&mut ctx as *mut CallbackCtx<'_>) as *mut c_void);
    {
        let _guard = CtxGuard(hmod);
        unsafe {
            format_ex(
                root_w.as_ptr(),
                media_flag,
                fs_w.as_ptr(),
                label_w.as_ptr(),
                i32::from(req.quick),
                req.allocation_unit,
                fmifs_callback,
            );
        }
    }

    if cancel.load(AtomicOrdering::Relaxed) {
        return Err("Format cancelled.".to_owned());
    }
    if ctx.done_ok == Some(true) {
        if req.fs == FormatFs::Ntfs && req.ntfs_compression {
            enable_ntfs_compression(&root)?;
        }
        return Ok(None);
    }
    Err(ctx
        .error
        .unwrap_or_else(|| "Windows could not complete the format.".to_owned()))
}
