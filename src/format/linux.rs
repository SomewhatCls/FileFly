//! Linux formatting backend (`udisksctl` + `pkexec mkfs.*` + `/proc/self/mounts` probes).

use super::*;
use std::process::{Command, Stdio};

/// Unescapes `/proc/self/mounts` octal escapes (e.g. `\040` -> `' '`).
fn unescape_mount_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            if let Ok(oct) = std::str::from_utf8(&bytes[i + 1..i + 4]) {
                if let Ok(val) = u8::from_str_radix(oct, 8) {
                    out.push(val as char);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Returns the filesystem type (e.g. `"vfat"`, `"exfat"`, `"ext4"`) of the mount hosting `path`.
pub(super) fn volume_fs_name(path: &Path) -> Option<String> {
    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let canonical = fs::canonicalize(probe).unwrap_or_else(|_| probe.to_path_buf());
    let text = fs::read_to_string("/proc/self/mounts").ok()?;
    let mut best: Option<(usize, String)> = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let _dev = parts.next()?;
        let mnt = PathBuf::from(unescape_mount_field(parts.next()?));
        let fstype = parts.next()?.to_owned();
        if canonical.starts_with(&mnt) {
            let len = mnt.as_os_str().len();
            if best.as_ref().is_none_or(|(b, _)| len > *b) {
                best = Some((len, fstype));
            }
        }
    }
    best.map(|(_, fs)| fs)
}

pub(super) fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let dev_of = |mut p: &Path| -> Option<u64> {
        while !p.exists() {
            p = p.parent()?;
        }
        fs::metadata(p).ok().map(|m| m.dev())
    };
    matches!((dev_of(a), dev_of(b)), (Some(da), Some(db)) if da == db)
}

/// Decodes udev `\xNN` hex escapes used in `/dev/disk/by-label/` symlink names.
fn unescape_udev_label(s: &str) -> String {
    let mut bytes = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1] == b'x' {
            if let Ok(hex) = std::str::from_utf8(&b[i + 2..i + 4]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    bytes.push(val);
                    i += 4;
                    continue;
                }
            }
        }
        bytes.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Reads the actual filesystem volume label for `canonical_dev` via `/dev/disk/by-label/`.
fn label_for_device(canonical_dev: &str) -> Option<String> {
    let target = Path::new(canonical_dev);
    for entry in fs::read_dir("/dev/disk/by-label").ok()?.flatten() {
        if fs::canonicalize(entry.path()).ok().as_deref() == Some(target) {
            return entry.file_name().to_str().map(unescape_udev_label);
        }
    }
    None
}

/// Finds `(device, fs_type)` for `mount_point` from `/proc/self/mounts`.
fn find_mount_device(mount_point: &Path) -> Option<(String, String)> {
    let target = mount_point.to_string_lossy();
    let text = fs::read_to_string("/proc/self/mounts").ok()?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let dev = unescape_mount_field(parts.next()?);
        let mnt = unescape_mount_field(parts.next()?);
        let fstype = parts.next()?.to_owned();
        if mnt == target {
            return Some((dev, fstype));
        }
    }
    None
}

/// Resolves `/dev/sdb1` -> base block device name (`sdb`) in `/sys/block`.
fn parent_block_name(dev_path: &str) -> Option<String> {
    let canonical = fs::canonicalize(dev_path).ok()?;
    let name = canonical.file_name()?.to_str()?.to_owned();
    if Path::new(&format!("/sys/block/{name}")).exists() {
        return Some(name);
    }
    for entry in fs::read_dir("/sys/block").ok()?.flatten() {
        if entry.path().join(&name).exists() {
            return entry.file_name().to_str().map(str::to_owned);
        }
    }
    None
}

fn is_device_removable(dev_path: &str) -> (bool, Option<String>) {
    let Some(base) = parent_block_name(dev_path) else {
        return (false, None);
    };
    let sys_dir = PathBuf::from(format!("/sys/block/{base}"));
    let rem = fs::read_to_string(sys_dir.join("removable"))
        .map(|s| s.trim() == "1")
        .unwrap_or(false);
    let dev_link = fs::canonicalize(&sys_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bus = if dev_link.contains("/usb") {
        Some("USB".to_owned())
    } else if dev_link.contains("/mmc") {
        Some("SD / MMC".to_owned())
    } else if rem {
        Some("Removable".to_owned())
    } else {
        None
    };
    (rem || bus.is_some(), bus)
}

fn is_device_ro(dev_path: &str) -> bool {
    let Ok(canonical) = fs::canonicalize(dev_path) else { return false };
    let Some(name) = canonical.file_name().and_then(|n| n.to_str()) else { return false };
    if let Ok(ro) = fs::read_to_string(format!("/sys/class/block/{name}/ro")) {
        if ro.trim() == "1" {
            return true;
        }
    }
    if let Some(base) = parent_block_name(dev_path) {
        if let Ok(ro) = fs::read_to_string(format!("/sys/block/{base}/ro")) {
            if ro.trim() == "1" {
                return true;
            }
        }
    }
    false
}

fn is_forbidden_mount(mount_point: &Path) -> bool {
    let s = mount_point.to_string_lossy();
    matches!(s.as_ref(), "/" | "/boot" | "/boot/efi" | "/home" | "/usr" | "/var" | "/etc" | "/tmp")
}

fn check_linux_safety(mount_point: &Path) -> Result<(String, String, Option<String>), String> {
    if is_forbidden_mount(mount_point) {
        return Err("System mount points cannot be formatted.".to_owned());
    }
    let (dev, fstype) = find_mount_device(mount_point)
        .ok_or_else(|| "Could not locate the block device for this drive.".to_owned())?;
    if !dev.starts_with("/dev/") {
        return Err("Only local removable block devices can be formatted.".to_owned());
    }
    let canonical = fs::canonicalize(&dev)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(dev);
    let (removable, bus) = is_device_removable(&canonical);
    if !removable {
        return Err("Internal system drives cannot be formatted from FileFly.".to_owned());
    }
    Ok((canonical, fstype, bus))
}

fn find_binary(name: &str) -> Option<PathBuf> {
    for dir in ["/sbin", "/usr/sbin", "/bin", "/usr/bin"] {
        let p = PathBuf::from(dir).join(name);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

pub(super) fn probe_volume(mount_point: &Path) -> Result<VolumeProbe, String> {
    let (dev, fstype, bus_label, unsafe_reason) = match check_linux_safety(mount_point) {
        Ok((d, fs, bus)) => (Some(d), Some(fs), bus, None),
        Err(e) => (None, None, None, Some(e)),
    };
    let disks = sysinfo::Disks::new_with_refreshed_list().ok();
    let disk = disks.as_ref().and_then(|ds| ds.iter().find(|d| d.mount_point() == mount_point));
    let capacity = disk.map_or(0, |d| d.total_space());
    let used = disk.map_or(0, |d| d.total_space().saturating_sub(d.available_space()));
    let current_label = dev
        .as_deref()
        .and_then(label_for_device)
        .unwrap_or_default();
    let write_protected = dev.as_deref().is_some_and(is_device_ro);

    Ok(VolumeProbe {
        current_fs: fstype,
        current_label,
        capacity,
        used,
        bus_label,
        write_protected,
        volume_id: dev,
        unsafe_reason,
    })
}

/// Finds the current mount point for a canonical block device (e.g. `/dev/sdb1`) in `/proc/self/mounts`.
fn find_device_mount(canonical_dev: &str) -> Option<PathBuf> {
    let target = Path::new(canonical_dev);
    let text = fs::read_to_string("/proc/self/mounts").ok()?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let dev = unescape_mount_field(parts.next()?);
        let mnt = unescape_mount_field(parts.next()?);
        if dev == canonical_dev || fs::canonicalize(&dev).ok().as_deref() == Some(target) {
            return Some(PathBuf::from(mnt));
        }
    }
    None
}

pub(super) fn execute_format(
    req: &FormatRequest,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(FormatProgress),
) -> Result<Option<PathBuf>, String> {
    let (dev, _, _) = check_linux_safety(&req.mount_point)?;
    if is_device_ro(&dev) {
        return Err("Drive is write-protected.".to_owned());
    }
    if let Some(expected) = &req.expected_volume_id {
        if expected != &dev {
            return Err("The target device changed before formatting started. Reopen Format and try again.".to_owned());
        }
    }

    let (mkfs_bin, pkg_hint) = match req.fs {
        FormatFs::Fat32 => ("mkfs.vfat", "dosfstools"),
        FormatFs::ExFat => ("mkfs.exfat", "exfatprogs"),
        FormatFs::Ntfs => ("mkfs.ntfs", "ntfs-3g"),
        FormatFs::Ext4 => ("mkfs.ext4", "e2fsprogs"),
    };
    let mkfs_path = find_binary(mkfs_bin)
        .ok_or_else(|| format!("{mkfs_bin} is not installed (install `{pkg_hint}`)."))?;

    on_progress(FormatProgress {
        percent: None,
        phase: "Unmounting drive…".to_owned(),
    });
    let unmounted = Command::new("udisksctl")
        .args(["unmount", "-b", &dev, "--no-user-interaction"])
        .status()
        .is_ok_and(|s| s.success());
    if !unmounted {
        let st = Command::new("pkexec")
            .args(["umount", &dev])
            .status()
            .map_err(|e| format!("Could not unmount drive: {e}"))?;
        if !st.success() {
            return Err("Could not unmount the drive. Close open files or terminals using it and try again.".to_owned());
        }
    }

    if cancel.load(AtomicOrdering::Relaxed) {
        let _ = Command::new("udisksctl").args(["mount", "-b", &dev, "--no-user-interaction"]).status();
        return Err("Format cancelled.".to_owned());
    }

    let mut args: Vec<String> = vec![mkfs_path.to_string_lossy().into_owned()];
    match req.fs {
        FormatFs::Fat32 => {
            args.extend(["-F".into(), "32".into()]);
            if req.allocation_unit >= 512 {
                let spc = (req.allocation_unit / 512).max(1);
                args.extend(["-s".into(), spc.to_string()]);
            }
            if !req.label.is_empty() {
                args.extend(["-n".into(), req.label.clone()]);
            }
        }
        FormatFs::ExFat => {
            if req.allocation_unit >= 512 {
                args.extend(["-c".into(), req.allocation_unit.to_string()]);
            }
            if !req.label.is_empty() {
                args.extend(["-L".into(), req.label.clone()]);
            }
        }
        FormatFs::Ntfs => {
            if req.quick {
                args.push("-Q".into());
            }
            if req.allocation_unit >= 512 {
                args.extend(["-c".into(), req.allocation_unit.to_string()]);
            }
            if !req.label.is_empty() {
                args.extend(["-L".into(), req.label.clone()]);
            }
            if req.ntfs_compression {
                args.push("-C".into());
            }
        }
        FormatFs::Ext4 => {
            args.push("-F".into());
            if req.allocation_unit >= 1024 {
                args.extend(["-b".into(), req.allocation_unit.to_string()]);
            }
            if !req.label.is_empty() {
                args.extend(["-L".into(), req.label.clone()]);
            }
        }
    }
    args.push(dev.clone());

    on_progress(FormatProgress {
        percent: None,
        phase: format!("Formatting as {}…", req.fs.label()),
    });

    let mut child = Command::new("pkexec")
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start pkexec: {e}"))?;

    // Drain stderr on a helper thread so verbose mkfs output can never fill the pipe and deadlock.
    let stderr_handle = child.stderr.take().map(|mut se| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = std::io::Read::read_to_string(&mut se, &mut buf);
            buf
        })
    });

    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            return Err("Format cancelled.".to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let err_text = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
                if status.success() {
                    break;
                }
                let msg = err_text.trim();
                if status.code() == Some(126) || status.code() == Some(127) {
                    return Err("Administrator authentication was cancelled.".to_owned());
                }
                return Err(if msg.is_empty() {
                    format!("{mkfs_bin} failed with status {status}.")
                } else {
                    msg.to_owned()
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(120)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err(format!("Failed while waiting for formatter: {e}"));
            }
        }
    }

    on_progress(FormatProgress {
        percent: Some(100),
        phase: "Remounting drive…".to_owned(),
    });
    let _ = Command::new("udisksctl")
        .args(["mount", "-b", &dev, "--no-user-interaction"])
        .status();
    // Resolve the new mount point (udisksctl mounts under the new volume label if changed).
    let mut new_mount = None;
    for _ in 0..10 {
        if let Some(mp) = find_device_mount(&dev) {
            new_mount = Some(mp);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(new_mount)
}

/// Lists all currently mounted `/dev/...` partitions belonging to whole-disk `base` (e.g. `sdb`).
fn mounted_partitions_of(base: &str) -> Vec<String> {
    let Ok(text) = fs::read_to_string("/proc/self/mounts") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(dev) = parts.next().map(unescape_mount_field) else { continue };
        if !dev.starts_with("/dev/") {
            continue;
        }
        let canonical = fs::canonicalize(&dev)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(dev);
        if parent_block_name(&canonical).as_deref() == Some(base) && !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    out
}

/// Safely unmounts all partitions of the removable drive hosting `mount_point` and powers it off.
/// Never force-unmounts or powers off if any partition is still busy.
pub(super) fn eject_removable(mount_point: &Path) -> Result<(), String> {
    let (dev, _, _) = check_linux_safety(mount_point)
        .map_err(|_| "This drive is not available or cannot be ejected.".to_owned())?;
    let base = parent_block_name(&dev)
        .ok_or_else(|| "Could not determine the physical device for this drive.".to_owned())?;

    let mut targets = mounted_partitions_of(&base);
    if !targets.contains(&dev) {
        targets.insert(0, dev.clone());
    }

    for part in &targets {
        let out = Command::new("udisksctl")
            .args(["unmount", "-b", part, "--no-user-interaction"])
            .output()
            .map_err(|e| format!("Could not run udisksctl: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let low = err.to_ascii_lowercase();
            if low.contains("busy") || low.contains("in use") || low.contains("target is busy") {
                return Err("Drive is in use by another program. Close open files on it and try again.".to_owned());
            }
            let trimmed = err.trim();
            return Err(if trimmed.is_empty() {
                "Could not unmount the drive. Close open files on it and try again.".to_owned()
            } else {
                trimmed.to_owned()
            });
        }
    }

    // Power off the physical device (flushes write caches & parks USB HDDs).
    // Built-in SD card readers may not support power-off once unmounted; treat that as success.
    let whole_disk = format!("/dev/{base}");
    if let Ok(out) = Command::new("udisksctl")
        .args(["power-off", "-b", &whole_disk, "--no-user-interaction"])
        .output()
    {
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            if err.contains("busy") || err.contains("in use") {
                return Err("Drive is in use by another program. Close open files on it and try again.".to_owned());
            }
        }
    }
    Ok(())
}
