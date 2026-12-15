//! Drive enumeration: system, removable and network drives, polled live.
//!
//! * Windows talks to the Win32 API directly (`GetDriveTypeW`, `WNetGetConnectionW`, a bus-type query for
//!   USB / SD storage that Windows reports as "fixed"), so mapped network drives are found too.
//! * Everywhere else it uses `sysinfo` and recognises network file systems.
//!
//! `spawn_watcher` starts a background thread that re-checks the drives about once a second and calls back
//! whenever something changed (a drive appeared / vanished, a volume label arrived, free space moved).
//! Probing a disconnected network drive can block for tens of seconds, so network volumes are probed on
//! helper threads: a slow share never stalls the watcher, and shows as "unavailable" while it does not answer.
//!
//! WSL path are mapped to their proper counterpart.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DriveKind {
    System,
    Removable,
    Optical,
    Network,
}

/// Primary media action available for an inserted optical disc.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OpticalAction {
    /// Audio CD, DVD-Video, or Blu-ray (`VIDEO_TS.IFO`, `BDMV/index.bdmv`, `.cda`).
    Play,
    /// Software / installer disc with a valid `autorun.inf` (`open=` or `shellexecute=`),
    /// optionally carrying its custom `action=` label (e.g. `"Install Foo"`).
    Run(Option<String>),
}

/// Readiness state of an optical drive when the user attempts to open it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpticalReadiness {
    /// No disc is present in the tray.
    Empty,
    /// A disc is inserted and the drive is still spinning up or mounting its filesystem.
    Reading,
    /// The disc's filesystem is mounted and ready to browse.
    Ready,
}

#[derive(Clone, PartialEq)]
pub struct DriveInfo {
    pub mount_point: PathBuf,
    pub name: String,
    pub total: u64,
    pub available: u64,
    pub kind: DriveKind,
    /// False for an optical drive whose tray is currently empty (no disc inserted).
    pub has_media: bool,
    /// True for an optical drive that is currently spinning up / reading a newly inserted disc.
    pub media_reading: bool,
    /// Primary launch action for an optical disc (`Play` for media discs, `Run` for `autorun.inf` discs).
    pub optical_action: Option<OpticalAction>,
    /// Windows: the drive letter root (`Z:\`) behind a `mount_point` that is a UNC path (a drive mapped to a
    /// WSL share), so entries pinned under the letter still match this drive.
    pub letter_root: Option<PathBuf>,
}

/// Handle to the watcher thread started by `spawn_watcher`.
pub struct DriveWatchCtl {
    network: AtomicBool,
    focused: AtomicBool,
    thread: Mutex<Option<Thread>>,
}

impl DriveWatchCtl {
    /// Whether network drives are listed (and therefore probed).
    pub fn set_network(&self, on: bool) {
        self.network.store(on, Ordering::Relaxed);
    }

    /// The watcher polls less often while the window is in the background.
    pub fn set_focused(&self, on: bool) {
        let was = self.focused.swap(on, Ordering::Relaxed);
        if on && !was {
            self.poke(); // back in the foreground: catch up immediately
        }
    }

    /// Polls again right now instead of waiting for the next tick.
    pub fn poke(&self) {
        let t = self.thread.lock().ok().and_then(|g| g.clone());
        if let Some(t) = t {
            t.unpark();
        }
    }
}

/// Starts the watcher. `on_change` receives the full, sorted drive list the first time and after every change;
/// returning `false` from it stops the thread.
pub fn spawn_watcher(
    include_network: bool,
    on_change: impl Fn(Vec<DriveInfo>) -> bool + Send + 'static,
) -> Arc<DriveWatchCtl> {
    let ctl = Arc::new(DriveWatchCtl {
        network: AtomicBool::new(include_network),
        focused: AtomicBool::new(true),
        thread: Mutex::new(None),
    });
    let c = ctl.clone();
    let spawned = thread::Builder::new().name("drive-watcher".into()).spawn(move || {
        let mut state = imp::State::default();
        let mut last: Option<Vec<DriveInfo>> = None;
        loop {
            let (mut list, pending) = imp::poll(&mut state, c.network.load(Ordering::Relaxed));
            #[cfg(debug_assertions)]
            mock_optical::inject(&mut list);
            list.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
            if last.as_ref() != Some(&list) {
                last = Some(list.clone());
                if !on_change(list) {
                    return;
                }
            }
            let wait = if pending {
                Duration::from_millis(250)
            } else if c.focused.load(Ordering::Relaxed) {
                Duration::from_secs(1)
            } else {
                Duration::from_secs(3)
            };
            thread::park_timeout(wait);
        }
    });
    if let Ok(handle) = spawned {
        if let Ok(mut g) = ctl.thread.lock() {
            *g = Some(handle.thread().clone());
        }
    }
    ctl
}

/// One-shot listing of all drives, sorted by mount point (blocks for up to ~3 s while network drives answer).
/// Network drives are only probed when `include_network` is set.
pub fn load_drives(include_network: bool) -> Vec<DriveInfo> {
    let mut state = imp::State::default();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (mut drives, pending) = imp::poll(&mut state, include_network);
        if !pending || Instant::now() >= deadline {
            drives.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
            return drives;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// True if `path` lives on a network share (UNC path, mapped drive, or a known network mount).
/// Used to avoid expensive recursive work (folder-size scans, recursive watching) over the network.
pub fn is_network_path(path: &Path) -> bool {
    imp::is_network_path(path)
}

/// True if `path` lives on an optical drive (`DRIVE_CDROM` on Windows, `iso9660`/`udf`/`/dev/sr*`
/// on Linux). Used to avoid holding directory-watch handles that can block tray eject / ISO unmount.
pub fn is_optical_path(path: &Path) -> bool {
    imp::is_optical_path(path)
}

/// Cleans up a path for display and for handing to other programs. `std::fs::canonicalize` returns Windows paths
/// in verbatim form, which many tools (cargo build scripts, cmd, resource compilers) can't use:
/// `\\?\C:\x` becomes `C:\x`, `\\?\UNC\server\share` becomes `\\server\share`, and the legacy WSL form
/// `\\wsl$\distro` becomes `\\wsl.localhost\distro`. Other platforms: unchanged.
pub fn clean_path(path: &Path) -> PathBuf {
    imp::clean_path(path)
}

/// False if `path` sits on a removable / network drive that is currently not in `drives` (unplugged USB stick,
/// disconnected share, stopped WSL distro). Used to hide Quick access entries of absent drives.
/// Paths on ordinary drives are always available, and so is everything on network drives while they are
/// switched off (`include_network == false`), since those are not probed at all.
pub fn path_available(path: &Path, drives: &[DriveInfo], include_network: bool) -> bool {
    imp::path_available(path, drives, include_network)
}

/// Checks whether an optical drive is empty, still spinning up / reading a disc, or ready to open.
/// Blocking (up to ~250 ms while a disc spins up): call from a background thread.
pub fn probe_optical_readiness(mount_point: &Path) -> OpticalReadiness {
    #[cfg(debug_assertions)]
    if let Some(res) = mock_optical::try_probe_readiness(mount_point) {
        return res;
    }
    imp::probe_optical_readiness(mount_point)
}

/// Ejects the optical drive at `mount_point` (e.g. `D:\` on Windows, `/media/...` on Linux).
/// Blocking: call from a background thread.
pub fn eject_optical(mount_point: &Path) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if let Some(res) = mock_optical::try_eject(mount_point) {
        return res;
    }
    imp::eject_optical(mount_point)
}

/// Plays the medium in the optical drive at `mount_point` using the system's default player /
/// AutoPlay `"play"` handler (Audio CD, DVD-Video, Blu-ray, etc.).
/// Blocking: call from a background thread.
pub fn play_optical(mount_point: &Path) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if let Some(res) = mock_optical::try_launch(mount_point) {
        return res;
    }
    imp::play_optical(mount_point)
}

/// Runs the `autorun.inf` program on an optical disc (e.g. a software/game installer).
/// Blocking: call from a background thread.
pub fn run_optical(mount_point: &Path) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if let Some(res) = mock_optical::try_launch(mount_point) {
        return res;
    }
    imp::run_optical(mount_point)
}

/// Closes a motorized optical drive tray (`IOCTL_STORAGE_LOAD_MEDIA` on Windows, `eject -t` on Linux).
/// Blocking: call from a background thread.
pub fn close_tray_optical(mount_point: &Path) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if let Some(res) = mock_optical::try_close_tray(mount_point) {
        return res;
    }
    imp::close_tray_optical(mount_point)
}

/// Mounts a disc image (`.iso` / `.img`) as a virtual optical drive.
/// Blocking: call from a background thread.
#[cfg(windows)]
pub fn mount_disc_image(path: &Path) -> Result<(), String> {
    imp::mount_disc_image(path)
}

/// Opens the Windows Disc Image Burner (`isoburn.exe`) for a `.iso` / `.img` file.
/// Blocking: call from a background thread.
#[cfg(windows)]
pub fn burn_disc_image(path: &Path) -> Result<(), String> {
    imp::burn_disc_image(path)
}

/// Opens the native Windows Drive Properties sheet (`SHObjectProperties`) for `mount_point`.
/// Must be called on the UI thread (STA COM + message pump); returns immediately.
#[cfg(windows)]
pub fn open_drive_properties(hwnd: isize, mount_point: &Path) -> Result<(), String> {
    imp::open_drive_properties(hwnd, mount_point)
}

/// True if `path` equals `mount` or lies underneath it (case-insensitive on Windows).
pub fn path_under_mount(path: &Path, mount: &Path) -> bool {
    let p = path.to_string_lossy();
    let m = mount.to_string_lossy();
    let m = m.trim_end_matches(['\\', '/']);
    if m.is_empty() {
        return false;
    }
    let starts = if cfg!(windows) {
        p.get(..m.len()).is_some_and(|head| head.eq_ignore_ascii_case(m))
    } else {
        p.starts_with(m)
    };
    starts && (p.len() == m.len() || matches!(p.as_bytes().get(m.len()), Some(b'\\' | b'/')))
}

// ------------------------------------------------------------------------------------------------
#[cfg(windows)]
mod imp {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalDrives() -> u32;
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
        fn SetErrorMode(mode: u32) -> u32;
    }
    #[link(name = "mpr")]
    unsafe extern "system" {
        fn WNetGetConnectionW(local: *const u16, remote: *mut u16, len: *mut u32) -> u32;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
        fn ShellExecuteExW(exec_info: *mut ShellExecuteInfoW) -> i32;
        fn SHGetFileInfoW(
            psz_path: *const u16,
            dw_file_attributes: u32,
            psfi: *mut c_void,
            cb_file_info: u32,
            u_flags: u32,
        ) -> usize;
        fn SHObjectProperties(
            hwnd: isize,
            shop_object_type: u32,
            psz_object_name: *const u16,
            psz_property_page: *const u16,
        ) -> i32;
    }

    #[repr(C)]
    struct ShellExecuteInfoW {
        cb_size: u32,
        f_mask: u32,
        hwnd: isize,
        lp_verb: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show: i32,
        h_inst_app: isize,
        lp_id_list: *mut c_void,
        lp_class: *const u16,
        hkey_class: isize,
        dw_hot_key: u32,
        h_icon_or_monitor: isize,
        h_process: isize,
    }

    /// Initializes STA COM for shell execution on a worker thread and uninitializes it on drop.
    struct ComGuard(bool);
    impl ComGuard {
        fn init_sta() -> Self {
            const COINIT_APARTMENTTHREADED: u32 = 0x2;
            const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
            let hr = unsafe {
                CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            };
            // S_OK (0) or S_FALSE (1): COM was initialized on this thread and must be balanced.
            Self(hr >= 0)
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Invokes a Windows Shell verb on `file`, optionally targeting an explicit registry class
    /// (e.g. `"DVD"` -> `HKCR\DVD\shell\play`, `"AudioCD"` -> `HKCR\AudioCD\shell\play`).
    fn shell_execute_class(class: Option<&str>, verb: Option<&str>, file: &str) -> bool {
        const SEE_MASK_CLASSNAME: u32 = 0x0000_0001;
        const SEE_MASK_FLAG_NO_UI: u32 = 0x0000_0400;
        const SW_SHOWNORMAL: i32 = 1;
        let class_w = class.map(wide);
        let verb_w = verb.map(wide);
        let file_w = wide(file);
        let mut info = ShellExecuteInfoW {
            cb_size: size_of::<ShellExecuteInfoW>() as u32,
            f_mask: SEE_MASK_FLAG_NO_UI | if class_w.is_some() { SEE_MASK_CLASSNAME } else { 0 },
            hwnd: 0,
            lp_verb: verb_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
            lp_file: file_w.as_ptr(),
            lp_parameters: std::ptr::null(),
            lp_directory: std::ptr::null(),
            n_show: SW_SHOWNORMAL,
            h_inst_app: 0,
            lp_id_list: std::ptr::null_mut(),
            lp_class: class_w.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            hkey_class: 0,
            dw_hot_key: 0,
            h_icon_or_monitor: 0,
            h_process: 0,
        };
        unsafe { ShellExecuteExW(&mut info) != 0 }
    }

    #[repr(C)]
    struct ShFileInfoW {
        hicon: isize,
        iicon: i32,
        dw_attributes: u32,
        sz_display_name: [u16; 260],
        sz_type_name: [u16; 80],
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(key: isize, sub: *const u16, options: u32, sam: u32, out: *mut isize) -> i32;
        fn RegEnumKeyExW(
            key: isize,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            class_len: *mut u32,
            last_write: *mut u64,
        ) -> i32;
        fn RegQueryValueExW(
            key: isize,
            value: *const u16,
            reserved: *mut u32,
            ty: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegEnumValueW(
            key: isize,
            index: u32,
            value_name: *mut u16,
            value_name_len: *mut u32,
            reserved: *mut u32,
            ty: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }

    const HKCU: isize = 0x8000_0001u32 as i32 as isize;
    const HKLM: isize = 0x8000_0002u32 as i32 as isize;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    /// Reads a string (`REG_SZ` / `REG_EXPAND_SZ`) value from `hive\subkey`.
    /// Passing `value = None` reads the key's `(Default)` value.
    fn reg_read_string(hive: isize, subkey: &str, value: Option<&str>) -> Option<String> {
        let sub_w = wide(subkey);
        let val_w = value.map(wide);
        unsafe {
            let mut key = 0isize;
            if RegOpenKeyExW(hive, sub_w.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return None;
            }
            let mut buf = [0u16; 512];
            let mut bytes = (buf.len() * 2) as u32;
            let mut ty = 0u32;
            let rc = RegQueryValueExW(
                key,
                val_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut bytes,
            );
            RegCloseKey(key);
            if rc != 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
                return None;
            }
            let units = (bytes as usize / 2).min(buf.len());
            let s = from_wide(&buf[..units]).trim().to_owned();
            (!s.is_empty()).then_some(s)
        }
    }

    /// Resolves a Windows AutoPlay handler name (e.g. `"VLCPlayDVDMovieOnArrival"`) to its
    /// `(InvokeProgID, InvokeVerb)` pair from `HKCU` or `HKLM`.
    fn autoplay_handler_command(handler: &str) -> Option<(String, Option<String>)> {
        if handler.is_empty()
            || handler.eq_ignore_ascii_case("MSPromptEachTime")
            || handler.eq_ignore_ascii_case("MSTakeNoAction")
            || handler.eq_ignore_ascii_case("MSOpenFolder")
        {
            return None;
        }
        let sub = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\AutoPlayHandlers\\Handlers\\{handler}");
        for hive in [HKCU, HKLM] {
            if let Some(prog_id) = reg_read_string(hive, &sub, Some("InvokeProgID")) {
                let verb = reg_read_string(hive, &sub, Some("InvokeVerb"));
                return Some((prog_id, verb));
            }
        }
        None
    }

    /// Invokes the user's chosen Windows AutoPlay handler for `event` (e.g. `PlayDVDMovieOnArrival`),
    /// matching Windows Settings -> AutoPlay (`VLC.DVDMovie` / `Open` -> `dvd:///E:\`).
    fn try_user_autoplay_handler(event: &str, root: &str) -> bool {
        let sub = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\AutoPlayHandlers\\UserChosenExecuteHandlers\\{event}"
        );
        let Some(handler) = reg_read_string(HKCU, &sub, None) else {
            return false;
        };
        let Some((prog_id, verb)) = autoplay_handler_command(&handler) else {
            return false;
        };
        shell_execute_class(Some(&prog_id), verb.as_deref(), root)
    }

    /// Invokes any registered AutoPlay handler for `event` that exposes an `InvokeProgID`, used
    /// only when no user-chosen handler and no `HKCR\DVD` / `AudioCD` shell verb succeeded.
    fn try_registered_autoplay_handler(event: &str, root: &str) -> bool {
        let sub = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\AutoPlayHandlers\\EventHandlers\\{event}"
        );
        let sub_w = wide(&sub);
        for hive in [HKCU, HKLM] {
            let mut handlers = Vec::new();
            unsafe {
                let mut key = 0isize;
                if RegOpenKeyExW(hive, sub_w.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                    continue;
                }
                let mut i = 0u32;
                loop {
                    let mut name = [0u16; 256];
                    let mut len = name.len() as u32;
                    let rc = RegEnumValueW(
                        key,
                        i,
                        name.as_mut_ptr(),
                        &mut len,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                    if rc != 0 {
                        break;
                    }
                    i += 1;
                    let s = from_wide(&name[..(len as usize).min(name.len())]);
                    if !s.is_empty() {
                        handlers.push(s);
                    }
                }
                RegCloseKey(key);
            }
            for h in handlers {
                if let Some((prog_id, verb)) = autoplay_handler_command(&h) {
                    if shell_execute_class(Some(&prog_id), verb.as_deref(), root) {
                        return true;
                    }
                }
            }
        }
        false
    }

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;

    /// How often the (slow) probes of network volumes are repeated.
    const NET_REPROBE: Duration = Duration::from_secs(15);
    /// How often the list of running WSL distributions is re-read.
    const WSL_RELIST: Duration = Duration::from_secs(5);
    /// A network volume that has not answered within this long is shown as unavailable.
    const NET_GIVE_UP: Duration = Duration::from_millis(2500);
    /// A freshly inserted volume may not report its label immediately: wait this long for it, then show the
    /// drive anyway (it is updated as soon as the label arrives).
    const LABEL_WAIT: Duration = Duration::from_secs(8);
    /// An empty optical drive answers `ERROR_NOT_READY` in a few milliseconds; if a probe takes
    /// longer than this while no filesystem is mounted yet, the drive is spinning up a disc.
    const OPTICAL_SPINUP_HINT: Duration = Duration::from_millis(350);
    /// After `IOCTL_STORAGE_CHECK_VERIFY2` sees a disc, wait up to this long for its filesystem to
    /// mount before treating it as a blank/unformatted disc.
    const OPTICAL_MOUNT_WAIT: Duration = Duration::from_secs(6);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn from_wide(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// (total, available) bytes of the volume, or None if it can't be read (no media, offline).
    fn space(root: &str) -> Option<(u64, u64)> {
        let w = wide(root);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
        (ok != 0).then_some((total, avail))
    }

    /// The volume label (empty if it has none), or None if the volume can't be queried (not ready yet).
    fn volume_label(root: &str) -> Option<String> {
        let w = wide(root);
        let mut name = [0u16; 261];
        let ok = unsafe {
            GetVolumeInformationW(
                w.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        (ok != 0).then(|| from_wide(&name))
    }

    /// "\\server\share" behind a mapped drive letter like "N:".
    fn remote_name(letter: char) -> Option<String> {
        let local = wide(&format!("{letter}:"));
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let rc = unsafe { WNetGetConnectionW(local.as_ptr(), buf.as_mut_ptr(), &mut len) };
        (rc == 0).then(|| from_wide(&buf)).filter(|s| !s.is_empty())
    }

    /// USB / FireWire / SD / MMC storage is reported as "fixed" by Windows; ask the storage stack.
    /// None: the query itself failed (device not ready yet), so the answer must not be remembered.
    fn is_external_bus(letter: char) -> Option<bool> {
        #[repr(C)]
        struct Query {
            property_id: u32, // StorageDeviceProperty
            query_type: u32,  // PropertyStandardQuery
            extra: [u8; 4],
        }
        let path = wide(&format!("\\\\.\\{letter}:"));
        unsafe {
            // Access 0: enough to ask for properties, needs no administrator rights.
            let h = CreateFileW(path.as_ptr(), 0, 3, std::ptr::null_mut(), 3, 0, 0);
            if h == -1 || h == 0 {
                return None;
            }
            let q = Query { property_id: 0, query_type: 0, extra: [0; 4] };
            let mut buf = [0u8; 512];
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                h,
                0x002D_1400, // IOCTL_STORAGE_QUERY_PROPERTY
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
            // STORAGE_DEVICE_DESCRIPTOR: RemovableMedia at byte 10, BusType at byte 28.
            let removable_media = buf[10] != 0;
            let bus = u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]]);
            Some(removable_media || matches!(bus, 4 | 7 | 12 | 13)) // 1394, USB, SD, MMC
        }
    }

    /// Queries Windows Shell's display name for a drive root (e.g. `"DVD RW Drive (D:)"` ->
    /// `"DVD RW Drive"`), so empty optical drives show their actual hardware type like Explorer.
    fn shell_drive_name(letter: char) -> Option<String> {
        const SHGFI_DISPLAYNAME: u32 = 0x0000_0200;
        let root = wide(&format!("{letter}:\\"));
        let mut info = ShFileInfoW {
            hicon: 0,
            iicon: 0,
            dw_attributes: 0,
            sz_display_name: [0; 260],
            sz_type_name: [0; 80],
        };
        let ok = unsafe {
            SHGetFileInfoW(
                root.as_ptr(),
                0,
                &mut info as *mut ShFileInfoW as *mut c_void,
                size_of::<ShFileInfoW>() as u32,
                SHGFI_DISPLAYNAME,
            )
        };
        if ok == 0 {
            return None;
        }
        let raw = from_wide(&info.sz_display_name);
        let cleaned = super::strip_drive_letter_suffix(&raw, letter);
        (!cleaned.is_empty()).then_some(cleaned)
    }

    /// True when the optical drive at `letter` currently has any disc in the tray (including
    /// blank/unformatted media that has no mounted filesystem yet).
    fn has_optical_media(letter: char) -> bool {
        let path = wide(&format!("\\\\.\\{letter}:"));
        unsafe {
            // Access 0: enough for IOCTL_STORAGE_CHECK_VERIFY2, needs no administrator rights.
            let h = CreateFileW(path.as_ptr(), 0, 3, std::ptr::null_mut(), 3, 0, 0);
            if h == -1 || h == 0 {
                return false;
            }
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                h,
                0x002D_0800, // IOCTL_STORAGE_CHECK_VERIFY2
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            CloseHandle(h);
            ok != 0
        }
    }

    /// Extracts the ASCII drive letter from a path like `D:\` or `D:`.
    fn path_drive_letter(path: &Path) -> Option<char> {
        let s = path.to_string_lossy();
        let b = s.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            Some((b[0] as char).to_ascii_uppercase())
        } else {
            None
        }
    }

    pub fn eject_optical(mount_point: &Path) -> Result<(), String> {
        let letter = path_drive_letter(mount_point)
            .ok_or_else(|| "Invalid optical drive path.".to_owned())?;
        let device = wide(&format!("\\\\.\\{letter}:"));
        unsafe {
            const GENERIC_READ: u32 = 0x8000_0000;
            const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
            const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
            const IOCTL_STORAGE_MEDIA_REMOVAL: u32 = 0x002D_4804;
            const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;

            let h = CreateFileW(device.as_ptr(), GENERIC_READ, 3, std::ptr::null_mut(), 3, 0, 0);
            if h == -1 || h == 0 {
                return Err(format!(
                    "Could not open drive {letter}: ({})",
                    std::io::Error::last_os_error()
                ));
            }
            let mut returned = 0u32;
            // Best-effort lock & dismount so Windows flushes any cached filesystem metadata first.
            let _ = DeviceIoControl(h, FSCTL_LOCK_VOLUME, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut());
            let _ = DeviceIoControl(h, FSCTL_DISMOUNT_VOLUME, std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut returned, std::ptr::null_mut());
            // Unlock the tray if software-locked.
            let allow_removal: u8 = 0;
            let _ = DeviceIoControl(
                h,
                IOCTL_STORAGE_MEDIA_REMOVAL,
                &allow_removal as *const u8 as *const c_void,
                1,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_EJECT_MEDIA,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            let err = if ok == 0 { Some(std::io::Error::last_os_error()) } else { None };
            CloseHandle(h);
            match err {
                None => Ok(()),
                Some(e) => Err(format!("Could not eject drive {letter}: ({e})")),
            }
        }
    }

    pub fn probe_optical_readiness(mount_point: &Path) -> OpticalReadiness {
        let Some(letter) = path_drive_letter(mount_point) else {
            return OpticalReadiness::Empty;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = thread::Builder::new()
            .name("optical-ready-check".into())
            .spawn(move || {
                let root = format!("{letter}:\\");
                let sp = space(&root);
                let lbl = volume_label(&root);
                let ready = if sp.is_some() || lbl.is_some() {
                    OpticalReadiness::Ready
                } else if has_optical_media(letter) {
                    OpticalReadiness::Reading
                } else {
                    OpticalReadiness::Empty
                };
                let _ = tx.send(ready);
            });
        if spawned.is_err() {
            return OpticalReadiness::Empty;
        }
        // Empty optical drives fail immediately (< 10 ms); blocking past 250 ms means the drive is
        // actively spinning up / reading a newly inserted disc.
        rx.recv_timeout(Duration::from_millis(250))
            .unwrap_or(OpticalReadiness::Reading)
    }

    pub fn play_optical(mount_point: &Path) -> Result<(), String> {
        let letter = path_drive_letter(mount_point)
            .ok_or_else(|| "Invalid optical drive path.".to_owned())?;
        if !has_optical_media(letter) && space(&format!("{letter}:\\")).is_none() {
            return Err("No disc inserted.".to_owned());
        }
        let _com = ComGuard::init_sta();
        let root_str = format!("{letter}:\\");
        let media = super::find_playable_media(Path::new(&root_str));

        // Match Windows Explorer's AutoPlay / shell lookup order:
        // 1. User's chosen AutoPlay handler (`HKCU\...\UserChosenExecuteHandlers\<Event>` ->
        //    `InvokeProgID` / `InvokeVerb`, e.g. `VLC.DVDMovie` / `Open` -> `dvd:///E:\`).
        // 2. Disc-type shell class (`HKCR\DVD\shell\play` / default, `HKCR\AudioCD\shell\play`).
        // 3. Generic drive `"play"` verb.
        // 4. Any registered AutoPlay handler for the event (`EventHandlers\<Event>`).
        // 5. Last resort: open the entry file directly (`VIDEO_TS.IFO`, `index.bdmv`, `.cda`).
        let (event, class) = match &media {
            Some(super::PlayableMedia::Dvd(_)) => (Some("PlayDVDMovieOnArrival"), Some("DVD")),
            Some(super::PlayableMedia::AudioCd(_)) => (Some("PlayCDAudioOnArrival"), Some("AudioCD")),
            Some(super::PlayableMedia::BluRay(_)) => (Some("PlayBluRayOnArrival"), Some("BluRay")),
            None => (None, None),
        };
        if let Some(ev) = event {
            if try_user_autoplay_handler(ev, &root_str) {
                return Ok(());
            }
        }
        if let Some(cls) = class {
            if shell_execute_class(Some(cls), Some("play"), &root_str)
                || shell_execute_class(Some(cls), None, &root_str)
            {
                return Ok(());
            }
        }
        if shell_execute_class(None, Some("play"), &root_str) {
            return Ok(());
        }
        if let Some(ev) = event {
            if try_registered_autoplay_handler(ev, &root_str) {
                return Ok(());
            }
        }
        if let Some(media) = media {
            return open::that(media.target())
                .map_err(|e| format!("Could not play disc in {letter}: ({e})"));
        }
        Err(format!("No media player is registered to play the disc in {letter}:."))
    }

    pub fn run_optical(mount_point: &Path) -> Result<(), String> {
        let letter = path_drive_letter(mount_point)
            .ok_or_else(|| "Invalid optical drive path.".to_owned())?;
        let root_str = format!("{letter}:\\");
        let root = Path::new(&root_str);
        let (target, args, _) = super::find_autorun_target(root)
            .ok_or_else(|| format!("No runnable program was found in {letter}:\\autorun.inf."))?;
        let _com = ComGuard::init_sta();
        let verb = wide("open");
        let file = wide(&target.to_string_lossy());
        let params = args.as_deref().map(wide);
        let dir = wide(&root_str);
        const SW_SHOWNORMAL: i32 = 1;
        let rc = unsafe {
            ShellExecuteW(
                0,
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
                dir.as_ptr(),
                SW_SHOWNORMAL,
            )
        };
        if rc > 32 {
            Ok(())
        } else {
            Err(format!("Could not run {} (Windows shell error {rc}).", target.display()))
        }
    }

    pub fn close_tray_optical(mount_point: &Path) -> Result<(), String> {
        let letter = path_drive_letter(mount_point)
            .ok_or_else(|| "Invalid optical drive path.".to_owned())?;
        let device = wide(&format!("\\\\.\\{letter}:"));
        unsafe {
            const GENERIC_READ: u32 = 0x8000_0000;
            const IOCTL_STORAGE_LOAD_MEDIA: u32 = 0x002D_480C;
            let h = CreateFileW(device.as_ptr(), GENERIC_READ, 3, std::ptr::null_mut(), 3, 0, 0);
            if h == -1 || h == 0 {
                return Err(format!(
                    "Could not open drive {letter}: ({})",
                    std::io::Error::last_os_error()
                ));
            }
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_LOAD_MEDIA,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            let err = if ok == 0 { Some(std::io::Error::last_os_error()) } else { None };
            CloseHandle(h);
            match err {
                None => Ok(()),
                Some(e) => Err(format!("Could not close tray on drive {letter}: ({e})")),
            }
        }
    }

    pub fn mount_disc_image(path: &Path) -> Result<(), String> {
        let _com = ComGuard::init_sta();
        let verb = wide("mount");
        let file = wide(&path.to_string_lossy());
        const SW_SHOWNORMAL: i32 = 1;
        let rc = unsafe {
            ShellExecuteW(
                0,
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if rc > 32 {
            Ok(())
        } else {
            Err(format!("Could not mount disc image (Windows shell error {rc})."))
        }
    }

    pub fn burn_disc_image(path: &Path) -> Result<(), String> {
        std::process::Command::new("isoburn.exe")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not start Windows Disc Image Burner: {e}"))
    }

    pub fn open_drive_properties(hwnd: isize, mount_point: &Path) -> Result<(), String> {
        const SHOP_FILEPATH: u32 = 0x0000_0002;
        let path = wide(&mount_point.to_string_lossy());
        let ok = unsafe { SHObjectProperties(hwnd, SHOP_FILEPATH, path.as_ptr(), std::ptr::null()) };
        if ok != 0 {
            Ok(())
        } else {
            Err(format!("Could not open properties for {}.", mount_point.display()))
        }
    }

    // ---- background probes of network volumes ------------------------------------------------

    #[derive(Clone)]
    struct ProbeResult {
        /// Mapped drives: the remote name. WSL list: the distribution names, one per line.
        text: String,
        space: Option<(u64, u64)>,
        /// Local volumes: the volume label (None: the volume could not be queried yet).
        label: Option<String>,
        /// Local fixed volumes: Some(true) for USB / SD storage.
        bus: Option<bool>,
        /// Optical drives: true when a disc is present in the tray (even if blank/unformatted).
        media: bool,
        /// Optical drives: primary launch action (`Play` for media discs, `Run` for `autorun.inf` discs).
        optical_action: Option<OpticalAction>,
        /// Optical drives: hardware display name from Windows Shell (e.g. `"DVD RW Drive"`).
        hw_name: Option<String>,
    }

    /// A slow query (network share, WSL) that runs on its own thread, is repeated now and then, and never
    /// blocks the watcher. A second run is not started while the previous one is still stuck.
    struct Probe {
        key: String,
        job: fn(&str) -> ProbeResult,
        started: Instant,
        last: Option<Instant>,
        slot: Arc<Mutex<Option<ProbeResult>>>,
        busy: Arc<AtomicBool>,
        data: Option<ProbeResult>,
    }

    impl Probe {
        fn new(key: String, job: fn(&str) -> ProbeResult) -> Self {
            Probe {
                key,
                job,
                started: Instant::now(),
                last: None,
                slot: Arc::new(Mutex::new(None)),
                busy: Arc::new(AtomicBool::new(false)),
                data: None,
            }
        }

        /// Takes in a finished run, starts the next one when due, and returns the latest result.
        fn tick(&mut self, every: Duration) -> Option<&ProbeResult> {
            if let Some(r) = self.slot.lock().ok().and_then(|mut g| g.take()) {
                self.data = Some(r);
            }
            let due = self.last.map_or(true, |t| t.elapsed() >= every);
            if due && !self.busy.load(Ordering::Relaxed) {
                self.busy.store(true, Ordering::Relaxed);
                self.last = Some(Instant::now());
                let (slot, busy, key, job) = (self.slot.clone(), self.busy.clone(), self.key.clone(), self.job);
                thread::spawn(move || {
                    let r = job(&key);
                    if let Ok(mut g) = slot.lock() {
                        *g = Some(r);
                    }
                    busy.store(false, Ordering::Relaxed);
                });
            }
            self.data.as_ref()
        }

        /// No answer yet, and not yet worth giving up on.
        fn waiting(&self) -> bool {
            self.data.is_none() && self.started.elapsed() < NET_GIVE_UP
        }

        /// The current run has been stuck for a while: the volume is not answering.
        fn stale(&self) -> bool {
            self.busy.load(Ordering::Relaxed) && self.last.is_some_and(|t| t.elapsed() > NET_GIVE_UP)
        }
    }

    fn probe_mapped(key: &str) -> ProbeResult {
        let letter = key.chars().next().unwrap_or('C');
        ProbeResult {
            text: remote_name(letter).unwrap_or_default(),
            space: space(&format!("{letter}:\\")),
            label: None,
            bus: None,
            media: true,
            optical_action: None,
            hw_name: None,
        }
    }

    fn probe_space(root: &str) -> ProbeResult {
        ProbeResult {
            text: String::new(),
            space: space(root),
            label: None,
            bus: None,
            media: true,
            optical_action: None,
            hw_name: None,
        }
    }

    /// The slow per-volume queries of a local drive. Any of them can stall for seconds while Windows is still
    /// mounting a freshly plugged-in volume, so they run on their own thread and never hold up the watcher.
    fn probe_local(key: &str) -> ProbeResult {
        let letter = key.chars().next().unwrap_or('C');
        let root = format!("{letter}:\\");
        let rootw = wide(&root);
        let ty = unsafe { GetDriveTypeW(rootw.as_ptr()) };
        let sp = space(&root);
        let lbl = volume_label(&root);
        let media = if ty == DRIVE_CDROM {
            sp.is_some() || lbl.is_some() || has_optical_media(letter)
        } else {
            true
        };
        let optical_action = if ty == DRIVE_CDROM && (sp.is_some() || lbl.is_some()) {
            super::detect_optical_action(Path::new(&root))
        } else {
            None
        };
        let hw_name = if ty == DRIVE_CDROM && lbl.as_deref().map_or(true, str::is_empty) {
            shell_drive_name(letter)
        } else {
            None
        };
        ProbeResult {
            text: String::new(),
            space: sp,
            label: lbl,
            bus: if ty == DRIVE_FIXED { is_external_bus(letter) } else { None },
            media,
            optical_action,
            hw_name,
        }
    }

    /// Names of the installed WSL distributions (HKCU\\...\\Lxss). Reading the registry starts nothing.
    fn registered_wsl_distros() -> Vec<String> {
        let mut out = Vec::new();
        let sub = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss");
        let value = wide("DistributionName");
        unsafe {
            let mut root = 0isize;
            if RegOpenKeyExW(HKCU, sub.as_ptr(), 0, KEY_READ, &mut root) != 0 {
                return out;
            }
            let mut i = 0u32;
            loop {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                let rc = RegEnumKeyExW(
                    root,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                if rc != 0 {
                    break; // ERROR_NO_MORE_ITEMS
                }
                i += 1;
                let mut sk = 0isize;
                if RegOpenKeyExW(root, name.as_ptr(), 0, KEY_READ, &mut sk) != 0 {
                    continue;
                }
                let mut buf = [0u16; 256];
                let mut bytes = (buf.len() * 2) as u32;
                let mut ty = 0u32;
                let rc = RegQueryValueExW(
                    sk,
                    value.as_ptr(),
                    std::ptr::null_mut(),
                    &mut ty,
                    buf.as_mut_ptr() as *mut u8,
                    &mut bytes,
                );
                RegCloseKey(sk);
                if rc == 0 && ty == REG_SZ {
                    out.push(from_wide(&buf));
                }
            }
            RegCloseKey(root);
        }
        out
    }

    /// Names of the running WSL distributions, as `wsl.exe --list --running` reports them (UTF-16 text). Asking
    /// starts nothing. (The `\\\\wsl.localhost\\` root can't be listed with the file APIs, so that is no way to
    /// tell.) Only names that are registered count, which also drops the "no running distributions" message,
    /// whatever language it is in.
    fn running_wsl_distros(registered: &[String]) -> Vec<String> {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("wsl.exe")
            .args(["--list", "--running", "--quiet"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output();
        let Ok(out) = out else { return Vec::new() };
        let units: Vec<u16> = out.stdout.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
            .lines()
            .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}').to_owned())
            .filter(|l| registered.iter().any(|n| n.eq_ignore_ascii_case(l)))
            .collect()
    }

    /// Installed WSL distributions as lines "<1 if running, else 0>\t<name>": the installed ones come from the
    /// registry, the running ones from `running_wsl_distros`.
    fn probe_wsl_list(_: &str) -> ProbeResult {
        let names = registered_wsl_distros();
        let running = running_wsl_distros(&names);
        let lines: Vec<String> = names
            .iter()
            .filter(|n| !n.is_empty() && !n.starts_with("docker-desktop"))
            .map(|n| format!("{}\t{n}", u8::from(running.iter().any(|r| r.eq_ignore_ascii_case(n)))))
            .collect();
        ProbeResult { text: lines.join("\n"), space: None, label: None, bus: None, media: true, optical_action: None, hw_name: None }
    }

    // ---- WSL paths ----------------------------------------------------------------------------

    /// `\\wsl$\Ubuntu\home` / `\\wsl.localhost\Ubuntu\home` -> `\\wsl.localhost\Ubuntu\home`; None for other paths.
    fn wsl_normalize(path: &str) -> Option<String> {
        let rest = path.strip_prefix("\\\\")?;
        let (host, tail) = match rest.find('\\') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };
        if host.eq_ignore_ascii_case("wsl$") || host.eq_ignore_ascii_case("wsl.localhost") {
            Some(format!("\\\\wsl.localhost\\{tail}"))
        } else {
            None
        }
    }

    /// Mount point and display name of a mapped network drive.
    fn describe_remote(remote: &str, root: &str) -> (PathBuf, String, Option<PathBuf>) {
        if let Some(unc) = wsl_normalize(remote) {
            let unc = unc.trim_end_matches('\\').to_owned();
            let distro = unc.trim_start_matches("\\\\wsl.localhost").trim_start_matches('\\');
            let distro = distro.split('\\').next().unwrap_or("");
            let name = if distro.is_empty() { "WSL".to_owned() } else { distro.to_owned() };
            return (PathBuf::from(format!("{unc}\\")), name, Some(PathBuf::from(root)));
        }
        let share = remote.rsplit('\\').next().unwrap_or("").to_owned();
        let server = remote.trim_start_matches('\\').split('\\').next().unwrap_or("").to_owned();
        let label = match (share.is_empty(), server.is_empty()) {
            (false, false) => format!("{share} (\\\\{server})"),
            (false, true) => share,
            _ => "Network Drive".to_owned(),
        };
        (PathBuf::from(root), label, None)
    }

    // ---- polling --------------------------------------------------------------------------------

    #[derive(Default)]
    pub struct State {
        /// Drive letter -> "is USB / SD storage" (last definite answer).
        bus: HashMap<char, bool>,
        /// Local drives: the slow volume queries, on their own threads.
        local: HashMap<char, Probe>,
        /// Removable drives: when media was first seen in the letter.
        media_since: HashMap<char, Instant>,
        /// Mapped network drives.
        net: HashMap<char, Probe>,
        /// Running WSL distributions: the list, and one space probe per distribution.
        wsl_list: Option<Probe>,
        wsl: HashMap<String, Probe>,
    }

    /// Reads all drives once. The flag says that some volume is still being waited for, so the caller should
    /// poll again soon.
    pub fn poll(st: &mut State, include_network: bool) -> (Vec<DriveInfo>, bool) {
        unsafe {
            SetErrorMode(1); // SEM_FAILCRITICALERRORS: no "insert a disk" pop-ups for empty readers
        }
        let mask = unsafe { GetLogicalDrives() };
        let mut out = Vec::new();
        let mut pending = false;
        let mut seen_net: HashSet<char> = HashSet::new();

        // Forget what was learned about letters that are gone, so a new device on the same letter starts fresh.
        let present = |l: &char| mask & (1u32 << (*l as u8 - b'A')) != 0;
        st.bus.retain(|l, _| present(l));
        st.local.retain(|l, _| present(l));
        st.media_since.retain(|l, _| present(l));

        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let rootw = wide(&root);
            let ty = unsafe { GetDriveTypeW(rootw.as_ptr()) };

            if ty == DRIVE_REMOTE {
                if !include_network {
                    continue;
                }
                seen_net.insert(letter);
                let probe = st.net.entry(letter).or_insert_with(|| Probe::new(letter.to_string(), probe_mapped));
                let data = probe.tick(NET_REPROBE).cloned();
                if data.is_none() && probe.waiting() {
                    pending = true; // first answer is on its way: don't flash an "unavailable" entry
                    continue;
                }
                let res = data.unwrap_or(ProbeResult { text: String::new(), space: None, label: None, bus: None, media: true, optical_action: None, hw_name: None });
                let (total, available) = if probe.stale() { (0, 0) } else { res.space.unwrap_or((0, 0)) };
                let (mount_point, name, letter_root) = describe_remote(&res.text, &root);
                out.push(DriveInfo {
                    mount_point,
                    name,
                    total,
                    available,
                    kind: DriveKind::Network,
                    has_media: true,
                    media_reading: false,
                    optical_action: None,
                    letter_root,
                });
                continue;
            }

            let hint = match ty {
                DRIVE_REMOVABLE => DriveKind::Removable,
                DRIVE_CDROM => DriveKind::Optical,
                DRIVE_FIXED | DRIVE_RAMDISK => DriveKind::System, // a fixed one may turn out to be USB / SD below
                _ => {
                    st.local.remove(&letter);
                    continue;
                }
            };
            let probe = st.local.entry(letter).or_insert_with(|| Probe::new(letter.to_string(), probe_local));
            // Re-check quickly while the volume is still settling, calmly afterwards.
            let settling = probe.data.as_ref().map_or(true, |r| {
                if hint == DriveKind::Optical {
                    r.media && (r.space.is_none() || r.label.is_none())
                } else {
                    r.space.is_none() || r.label.is_none()
                }
            });
            let res = probe.tick(if settling { Duration::from_millis(400) } else { Duration::from_secs(1) }).cloned();
            let Some(res) = res else {
                pending = true; // first answer of this volume is still on its way
                continue;
            };
            if let Some(b) = res.bus {
                st.bus.insert(letter, b);
            }
            let external = ty == DRIVE_FIXED && st.bus.get(&letter).copied().unwrap_or(false);
            let kind = if external { DriveKind::Removable } else { hint };
            let has_media = if kind == DriveKind::Optical { res.media } else { true };
            let (total, available) = match res.space {
                Some(sp) => sp,
                // An empty card reader has no media: nothing to show. Optical drives stay listed so
                // the user can see them and eject/open the tray.
                None if kind == DriveKind::Removable => {
                    st.media_since.remove(&letter);
                    continue;
                }
                None => (0, 0),
            };
            // An empty optical drive answers ERROR_NOT_READY in a few ms. If a probe is still
            // running past OPTICAL_SPINUP_HINT while no filesystem is mounted yet, a newly
            // inserted disc is spinning up / reading its TOC.
            let optical_spinning_up = kind == DriveKind::Optical
                && res.space.is_none()
                && res.label.is_none()
                && probe.busy.load(Ordering::Relaxed)
                && probe.last.is_some_and(|t| t.elapsed() >= OPTICAL_SPINUP_HINT);
            let mut media_reading = optical_spinning_up;
            if kind == DriveKind::Optical && !has_media {
                st.media_since.remove(&letter);
            } else {
                let since = *st.media_since.entry(letter).or_insert_with(Instant::now);
                match kind {
                    DriveKind::Removable => {
                        if res.label.is_none() && since.elapsed() < LABEL_WAIT {
                            // The volume is there but not ready to report its label (typical right after inserting).
                            pending = true;
                            continue;
                        }
                    }
                    DriveKind::Optical => {
                        // Never hide an optical drive while its disc mounts or its label arrives:
                        // keep it visible and mark it as still reading instead.
                        let mounting_fs = res.space.is_none()
                            && res.label.is_none()
                            && since.elapsed() < OPTICAL_MOUNT_WAIT;
                        let settling_label = res.space.is_some()
                            && res.label.is_none()
                            && since.elapsed() < LABEL_WAIT;
                        if mounting_fs || settling_label {
                            media_reading = true;
                        }
                    }
                    _ => {}
                }
            }
            if media_reading {
                pending = true;
            }
            let name = match res.label.filter(|l| !l.is_empty()) {
                Some(l) => l,
                None if kind == DriveKind::Optical => res.hw_name.unwrap_or_else(|| "Optical Drive".to_owned()),
                None if kind == DriveKind::Removable => "Removable Disk".to_owned(),
                None => "Local Disk".to_owned(),
            };
            out.push(DriveInfo {
                mount_point: PathBuf::from(root),
                name,
                total,
                available,
                kind,
                has_media,
                media_reading,
                optical_action: if kind == DriveKind::Optical && !media_reading { res.optical_action } else { None },
                letter_root: None,
            });
        }
        st.net.retain(|l, _| seen_net.contains(l));

        // WSL distributions, with their \\wsl.localhost\<distro>\ path. All installed ones are listed; free space is
        // only probed for running ones, since touching the share of a stopped distribution would start it.
        if include_network {
            let list = st.wsl_list.get_or_insert_with(|| Probe::new(String::new(), probe_wsl_list));
            let entries: Vec<(String, bool)> = list
                .tick(WSL_RELIST)
                .map(|r| {
                    r.text
                        .lines()
                        .filter_map(|l| {
                            let (run, name) = l.split_once('\t')?;
                            (!name.is_empty()).then(|| (name.to_owned(), run == "1"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            st.wsl.retain(|n, _| entries.iter().any(|(e, run)| *run && e == n));
            for (n, running) in entries {
                let unc = format!("\\\\wsl.localhost\\{n}\\");
                // Already listed through a drive letter mapped to the same share.
                if out.iter().any(|d| d.mount_point.to_string_lossy().eq_ignore_ascii_case(&unc)) {
                    continue;
                }
                let (total, available) = if running {
                    let probe = st.wsl.entry(n.clone()).or_insert_with(|| Probe::new(unc.clone(), probe_space));
                    let data = probe.tick(NET_REPROBE).cloned();
                    if data.is_none() && probe.waiting() {
                        pending = true;
                        continue;
                    }
                    if probe.stale() { (0, 0) } else { data.and_then(|r| r.space).unwrap_or((0, 0)) }
                } else {
                    (0, 0)
                };
                out.push(DriveInfo {
                    mount_point: PathBuf::from(unc),
                    name: n,
                    total,
                    available,
                    kind: DriveKind::Network,
                    has_media: true,
                    media_reading: false,
                    optical_action: None,
                    letter_root: None,
                });
            }
        } else {
            st.wsl_list = None;
            st.wsl.clear();
        }
        (out, pending)
    }

    pub fn is_network_path(path: &Path) -> bool {
        let s = path.to_string_lossy();
        if s.starts_with("\\\\?\\UNC\\") {
            return true;
        }
        if s.starts_with("\\\\?\\") || s.starts_with("\\\\.\\") {
            return false;
        }
        if s.starts_with("\\\\") {
            return true;
        }
        let b = s.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            let root = wide(&format!("{}:\\", b[0] as char));
            return unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE;
        }
        false
    }

    pub fn is_optical_path(path: &Path) -> bool {
        let Some(letter) = path_drive_letter(path) else {
            return false;
        };
        let root = wide(&format!("{letter}:\\"));
        unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_CDROM }
    }

    pub fn clean_path(path: &Path) -> PathBuf {
        let s = path.to_string_lossy();
        let unc_prefix = "\\\\?\\UNC\\";
        let plain: String = if s.get(..unc_prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(unc_prefix)) {
            format!("\\\\{}", &s[unc_prefix.len()..])
        } else if let Some(rest) = s.strip_prefix("\\\\?\\") {
            let b = rest.as_bytes();
            if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
                rest.to_owned()
            } else {
                return path.to_path_buf(); // \\?\Volume{...}\ and friends: no plain equivalent
            }
        } else {
            s.into_owned()
        };
        PathBuf::from(wsl_normalize(&plain).unwrap_or(plain))
    }

    /// `path` equals `root` or lies below it (case-insensitive, whole path components).
    fn under(path: &str, root: &str) -> bool {
        let root = root.trim_end_matches('\\');
        path.get(..root.len()).is_some_and(|p| p.eq_ignore_ascii_case(root))
            && (path.len() == root.len() || path.as_bytes()[root.len()] == b'\\')
    }

    pub fn path_available(path: &Path, drives: &[DriveInfo], include_network: bool) -> bool {
        let s = path.to_string_lossy();
        let b = s.as_bytes();
        let letter_path = b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic();
        if letter_path {
            // Mapped drives are not probed while network drives are off: assume they are there.
            if !include_network && is_network_path(path) {
                return true;
            }
            let prefix = &s[..2];
            return drives.iter().any(|d| {
                if !d.has_media {
                    return false;
                }
                let root = d.letter_root.as_ref().unwrap_or(&d.mount_point).to_string_lossy();
                root.get(..2).is_some_and(|r| r.eq_ignore_ascii_case(prefix))
            });
        }
        if let Some(unc) = wsl_normalize(&s) {
            if !include_network {
                return true;
            }
            return drives.iter().any(|d| under(&unc, &d.mount_point.to_string_lossy()));
        }
        true
    }
}

// ------------------------------------------------------------------------------------------------
#[cfg(not(windows))]
mod imp {
    use super::*;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::sync::RwLock;
    use sysinfo::Disks;

    /// Mount points of network file systems seen by the last `load`.
    static NETWORK_ROOTS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());
    /// Mount points of optical file systems seen by the last `load`.
    static OPTICAL_ROOTS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

    fn is_network_fs(fs: &str) -> bool {
        let fs = fs.to_lowercase();
        matches!(
            fs.as_str(),
            "nfs" | "nfs4" | "cifs" | "smb" | "smbfs" | "smb3" | "afpfs" | "afs" | "ncpfs" | "9p" | "davfs" | "webdav"
                | "ceph" | "glusterfs" | "lustre" | "beegfs"
        ) || fs.starts_with("fuse.sshfs")
            || fs.starts_with("fuse.rclone")
            || fs.starts_with("fuse.gvfs")
            || fs.starts_with("fuse.smb")
            || fs.starts_with("fuse.davfs")
            || fs.starts_with("fuse.nfs")
    }

    fn load(include_network: bool) -> Option<Vec<DriveInfo>> {
        let disks = Disks::new_with_refreshed_list().ok()?;
        let mut out = Vec::new();
        let mut net_roots = Vec::new();
        let mut optical_roots = Vec::new();
        for d in &disks {
            let mount = d.mount_point().to_path_buf();
            let fs = d.file_system().to_string_lossy().into_owned();
            let dev = d.name().to_string_lossy().into_owned();
            let is_optical = matches!(fs.to_ascii_lowercase().as_str(), "iso9660" | "udf")
                || dev.starts_with("/dev/sr")
                || dev.starts_with("/dev/cdrom");
            let kind = if is_network_fs(&fs) {
                DriveKind::Network
            } else if is_optical {
                optical_roots.push(mount.clone());
                DriveKind::Optical
            } else if d.is_removable() || mount.starts_with("/media") || mount.starts_with("/run/media") {
                DriveKind::Removable
            } else {
                DriveKind::System
            };
            if kind == DriveKind::Network {
                net_roots.push(mount.clone());
                if !include_network {
                    continue;
                }
            }
            let optical_action = if kind == DriveKind::Optical {
                super::detect_optical_action(&mount)
            } else {
                None
            };
            out.push(DriveInfo {
                name: dev,
                mount_point: mount,
                total: d.total_space(),
                available: d.available_space(),
                kind,
                has_media: true,
                media_reading: false,
                optical_action,
                letter_root: None,
            });
        }
        if let Ok(mut g) = NETWORK_ROOTS.write() {
            *g = net_roots;
        }
        if let Ok(mut g) = OPTICAL_ROOTS.write() {
            *g = optical_roots;
        }
        Some(out)
    }

    #[derive(Default)]
    pub struct State {
        sig: Option<u64>,
        last_full: Option<Instant>,
        net_flag: bool,
        cache: Vec<DriveInfo>,
    }

    /// The mount table changes the moment a drive is mounted or unmounted, so a cheap hash of it tells when
    /// a full (statvfs-heavy) reload is needed; otherwise the free space is refreshed every 10 s.
    fn mounts_signature() -> Option<u64> {
        let text = std::fs::read_to_string("/proc/self/mounts").ok()?;
        let mut h = DefaultHasher::new();
        text.hash(&mut h);
        Some(h.finish())
    }

    pub fn poll(st: &mut State, include_network: bool) -> (Vec<DriveInfo>, bool) {
        let sig = mounts_signature();
        let window = Duration::from_secs(if sig.is_some() { 10 } else { 2 });
        let fresh = st.net_flag == include_network
            && st.last_full.is_some_and(|t| t.elapsed() < window)
            && sig == st.sig;
        if !fresh {
            // On a failed refresh keep the last good list, so the watcher doesn't
            // report every drive as vanished.
            if let Some(list) = load(include_network) {
                st.cache = list;
            }
            st.sig = sig;
            st.last_full = Some(Instant::now());
            st.net_flag = include_network;
        }
        (st.cache.clone(), false)
    }

    pub fn clean_path(path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    pub fn is_network_path(path: &Path) -> bool {
        NETWORK_ROOTS.read().map(|r| r.iter().any(|root| path.starts_with(root))).unwrap_or(false)
    }

    pub fn is_optical_path(path: &Path) -> bool {
        OPTICAL_ROOTS.read().map(|r| r.iter().any(|root| path.starts_with(root))).unwrap_or(false)
    }

    pub fn path_available(path: &Path, drives: &[DriveInfo], include_network: bool) -> bool {
        let removable_prefix = ["/media", "/run/media", "/mnt", "/Volumes"].iter().any(|p| path.starts_with(p));
        if !removable_prefix {
            return true;
        }
        if !include_network && is_network_path(path) {
            return true;
        }
        // Any listed mount below "/" that contains the path (the root mount has no parent and is skipped).
        drives.iter().any(|d| d.has_media && d.mount_point.parent().is_some() && path.starts_with(&d.mount_point))
    }

    pub fn probe_optical_readiness(mount_point: &Path) -> OpticalReadiness {
        if mount_point.exists() {
            OpticalReadiness::Ready
        } else {
            OpticalReadiness::Empty
        }
    }

    pub fn eject_optical(mount_point: &Path) -> Result<(), String> {
        let status = std::process::Command::new("eject")
            .arg(mount_point)
            .status()
            .map_err(|e| format!("Could not run `eject`: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("Could not eject {} (exit status {status}).", mount_point.display()))
        }
    }

    pub fn play_optical(mount_point: &Path) -> Result<(), String> {
        let target = super::find_playable_media(mount_point)
            .map(|m| m.into_target())
            .unwrap_or_else(|| mount_point.to_path_buf());
        open::that(&target).map_err(|e| format!("Could not play disc: {e}"))
    }

    pub fn run_optical(mount_point: &Path) -> Result<(), String> {
        let (target, _, _) = super::find_autorun_target(mount_point)
            .ok_or_else(|| "No runnable program was found on this disc.".to_owned())?;
        open::that(&target).map_err(|e| format!("Could not run {}: {e}", target.display()))
    }

    pub fn close_tray_optical(mount_point: &Path) -> Result<(), String> {
        let status = std::process::Command::new("eject")
            .arg("-t")
            .arg(mount_point)
            .status()
            .map_err(|e| format!("Could not run `eject -t`: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("Could not close tray on {} (exit status {status}).", mount_point.display()))
        }
    }
}

/// Playable audio/video disc kind and its fallback entry file.
#[derive(Clone, PartialEq, Eq, Debug)]
enum PlayableMedia {
    Dvd(PathBuf),
    BluRay(PathBuf),
    AudioCd(PathBuf),
}

impl PlayableMedia {
    #[cfg(windows)]
    fn target(&self) -> &Path {
        match self {
            PlayableMedia::Dvd(p) | PlayableMedia::BluRay(p) | PlayableMedia::AudioCd(p) => p,
        }
    }

    #[cfg(not(windows))]
    fn into_target(self) -> PathBuf {
        match self {
            PlayableMedia::Dvd(p) | PlayableMedia::BluRay(p) | PlayableMedia::AudioCd(p) => p,
        }
    }
}

/// Finds a playable audio/video entry point on an optical disc (DVD-Video, Blu-ray, or Audio CD).
/// Returns `None` for pure data discs, installer ISOs, blank discs, or empty trays.
fn find_playable_media(root: &Path) -> Option<PlayableMedia> {
    let dvd = root.join("VIDEO_TS").join("VIDEO_TS.IFO");
    if dvd.is_file() {
        return Some(PlayableMedia::Dvd(dvd));
    }
    let bd = root.join("BDMV").join("index.bdmv");
    if bd.is_file() {
        return Some(PlayableMedia::BluRay(bd));
    }
    // Audio CD: tracks appear as `.cda` files in the root directory.
    if let Ok(rd) = std::fs::read_dir(root) {
        let mut tracks: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("cda"))
            })
            .collect();
        tracks.sort();
        if let Some(first) = tracks.into_iter().next() {
            return Some(PlayableMedia::AudioCd(first));
        }
    }
    None
}

/// Determines whether an optical disc should offer `Play` (media disc), `Run` (`autorun.inf`),
/// or neither (plain data disc).
fn detect_optical_action(root: &Path) -> Option<OpticalAction> {
    if find_playable_media(root).is_some() {
        Some(OpticalAction::Play)
    } else if let Some((_, _, label)) = find_autorun_target(root) {
        Some(OpticalAction::Run(label))
    } else {
        None
    }
}

/// Reads an `autorun.inf` file (capped at 64 KB; UTF-8 / ASCII or UTF-16LE with BOM) and returns
/// the resolved target file inside `root`, optional arguments from `open=` or `shellexecute=`, and
/// an optional custom `action=` label (e.g. `"Install Foo"`).
fn find_autorun_target(root: &Path) -> Option<(PathBuf, Option<String>, Option<String>)> {
    use std::io::Read;
    const MAX_AUTORUN_BYTES: u64 = 64 * 1024;
    let file = std::fs::File::open(root.join("autorun.inf"))
        .or_else(|_| std::fs::File::open(root.join("AUTORUN.INF")))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_AUTORUN_BYTES).read_to_end(&mut bytes).ok()?;
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };

    let mut section = String::new();
    let mut amd64_cmd: Option<String> = None;
    let mut default_cmd: Option<String> = None;
    let mut amd64_action: Option<String> = None;
    let mut default_action: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = sec.trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, val)) = line.split_once('=') else { continue };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        if val.is_empty() {
            continue;
        }
        let is_amd64 = section == "autorun.amd64" && cfg!(target_arch = "x86_64");
        let is_default = section == "autorun";
        match key.as_str() {
            "open" | "shellexecute" => {
                if is_amd64 && amd64_cmd.is_none() {
                    amd64_cmd = Some(val.to_owned());
                } else if is_default && default_cmd.is_none() {
                    default_cmd = Some(val.to_owned());
                }
            }
            "action" => {
                // Keep custom menu labels concise and single-line (map tabs to spaces, drop other controls).
                let label: String = val
                    .chars()
                    .filter_map(|c| {
                        if c == '\t' {
                            Some(' ')
                        } else if c.is_control() {
                            None
                        } else {
                            Some(c)
                        }
                    })
                    .take(64)
                    .collect();
                let label = label.trim().to_owned();
                if !label.is_empty() {
                    if is_amd64 && amd64_action.is_none() {
                        amd64_action = Some(label);
                    } else if is_default && default_action.is_none() {
                        default_action = Some(label);
                    }
                }
            }
            _ => {}
        }
    }

    let cmd = amd64_cmd.or(default_cmd)?;
    let action_label = amd64_action.or(default_action);
    let (full, args) = resolve_autorun_command(root, &cmd)?;
    Some((full, args, action_label))
}

/// Resolves an `autorun.inf` command against `root`, supporting quoted paths, unquoted paths with
/// spaces (e.g. `My Setup\setup.exe`), and `exe args`, while rejecting any path escaping `root`.
fn resolve_autorun_command(root: &Path, cmd: &str) -> Option<(PathBuf, Option<String>)> {
    let safe_join = |rel_str: &str| -> Option<PathBuf> {
        let rel_str = rel_str.trim().trim_start_matches(['\\', '/']);
        if rel_str.is_empty() {
            return None;
        }
        let rel = Path::new(rel_str);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::Prefix(_)))
        {
            return None;
        }
        let full = root.join(rel);
        full.is_file().then_some(full)
    };

    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Unquoted path containing spaces (e.g. `My Setup\setup.exe`) with no arguments.
    if !trimmed.starts_with('"') {
        if let Some(full) = safe_join(trimmed) {
            return Some((full, None));
        }
    }
    let (exe_rel, args) = split_autorun_command(trimmed)?;
    let full = safe_join(&exe_rel)?;
    Some((full, args))
}

/// Splits `"setup.exe" /quiet` or `setup.exe /quiet` into `(exe, Some("/quiet"))`.
fn split_autorun_command(cmd: &str) -> Option<(String, Option<String>)> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    let (exe, rest) = if let Some(after_quote) = cmd.strip_prefix('"') {
        let end = after_quote.find('"')?;
        (&after_quote[..end], &after_quote[end + 1..])
    } else {
        match cmd.find(char::is_whitespace) {
            Some(i) => (&cmd[..i], &cmd[i..]),
            None => (cmd, ""),
        }
    };
    let exe = exe.trim().trim_start_matches(['\\', '/']);
    if exe.is_empty() {
        return None;
    }
    let rest = rest.trim();
    let args = (!rest.is_empty()).then(|| rest.to_owned());
    Some((exe.to_owned(), args))
}

/// Strips a trailing `" (D:)"` drive-letter suffix from a Windows Shell display name.
#[cfg(any(windows, test))]
fn strip_drive_letter_suffix(raw: &str, letter: char) -> String {
    let trimmed = raw.trim();
    let suffix_upper = format!(" ({}:)", letter.to_ascii_uppercase());
    let suffix_lower = format!(" ({}:)", letter.to_ascii_lowercase());
    trimmed
        .strip_suffix(&suffix_upper)
        .or_else(|| trimmed.strip_suffix(&suffix_lower))
        .unwrap_or(trimmed)
        .trim()
        .to_owned()
}

/// Debug-only optical drive simulator activated via `FILEFLY_MOCK_OPTICAL=empty|disc|blank|dvd`.
/// Lets you test optical drive UI, context menu, Play, Eject, and Close tray without hardware.
#[cfg(debug_assertions)]
mod mock_optical {
    use super::*;
    use std::sync::OnceLock;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Mode {
        Empty,
        Reading,
        Disc,
        Installer,
        Data,
        Blank,
    }

    pub(super) fn parse_mode(val: &str) -> Option<Mode> {
        match val.trim().to_ascii_lowercase().as_str() {
            "empty" => Some(Mode::Empty),
            "reading" | "loading" | "spinup" => Some(Mode::Reading),
            "1" | "disc" | "dvd" | "cd" | "media" => Some(Mode::Disc),
            "installer" | "run" | "autorun" => Some(Mode::Installer),
            "data" | "iso" => Some(Mode::Data),
            "blank" => Some(Mode::Blank),
            _ => None,
        }
    }

    fn mount_path() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from("O:\\")
        } else {
            PathBuf::from("/media/FileFlyMockOptical")
        }
    }

    fn state() -> Option<&'static Mutex<Mode>> {
        static STATE: OnceLock<Option<Mutex<Mode>>> = OnceLock::new();
        STATE
            .get_or_init(|| {
                let raw = std::env::var("FILEFLY_MOCK_OPTICAL").ok()?;
                Some(Mutex::new(parse_mode(&raw)?))
            })
            .as_ref()
    }

    fn is_mock_path(path: &Path) -> bool {
        let m = mount_path();
        if cfg!(windows) {
            path.to_string_lossy().eq_ignore_ascii_case(&m.to_string_lossy())
        } else {
            path == m
        }
    }

    pub(super) fn inject(drives: &mut Vec<DriveInfo>) {
        let Some(lock) = state() else { return };
        let Ok(mode) = lock.lock() else { return };
        let mount = mount_path();
        if drives.iter().any(|d| is_mock_path(&d.mount_point)) {
            return;
        }
        let info = match *mode {
            Mode::Empty => DriveInfo {
                mount_point: mount,
                name: "DVD RW Drive".to_owned(),
                total: 0,
                available: 0,
                kind: DriveKind::Optical,
                has_media: false,
                media_reading: false,
                optical_action: None,
                letter_root: None,
            },
            Mode::Reading => DriveInfo {
                mount_point: mount,
                name: "DVD RW Drive".to_owned(),
                total: 0,
                available: 0,
                kind: DriveKind::Optical,
                has_media: false,
                media_reading: true,
                optical_action: None,
                letter_root: None,
            },
            Mode::Disc => DriveInfo {
                mount_point: mount,
                name: "SAMPLE_DVD".to_owned(),
                total: 4_700_000_000,
                available: 0,
                kind: DriveKind::Optical,
                has_media: true,
                media_reading: false,
                optical_action: Some(OpticalAction::Play),
                letter_root: None,
            },
            Mode::Installer => DriveInfo {
                mount_point: mount,
                name: "APP_INSTALLER".to_owned(),
                total: 650_000_000,
                available: 0,
                kind: DriveKind::Optical,
                has_media: true,
                media_reading: false,
                optical_action: Some(OpticalAction::Run(Some("Install".to_owned()))),
                letter_root: None,
            },
            Mode::Data => DriveInfo {
                mount_point: mount,
                name: "BACKUP_DATA".to_owned(),
                total: 4_700_000_000,
                available: 1_200_000_000,
                kind: DriveKind::Optical,
                has_media: true,
                media_reading: false,
                optical_action: None,
                letter_root: None,
            },
            Mode::Blank => DriveInfo {
                mount_point: mount,
                name: "DVD RW Drive".to_owned(),
                total: 0,
                available: 0,
                kind: DriveKind::Optical,
                has_media: true,
                media_reading: false,
                optical_action: None,
                letter_root: None,
            },
        };
        drives.push(info);
    }

    pub(super) fn try_probe_readiness(path: &Path) -> Option<OpticalReadiness> {
        let lock = state()?;
        if !is_mock_path(path) {
            return None;
        }
        let mode = lock.lock().ok().map(|m| *m).unwrap_or(Mode::Empty);
        Some(match mode {
            Mode::Empty => OpticalReadiness::Empty,
            Mode::Reading => OpticalReadiness::Reading,
            Mode::Disc | Mode::Installer | Mode::Data | Mode::Blank => OpticalReadiness::Ready,
        })
    }

    pub(super) fn try_eject(path: &Path) -> Option<Result<(), String>> {
        let lock = state()?;
        if !is_mock_path(path) {
            return None;
        }
        if let Ok(mut mode) = lock.lock() {
            *mode = Mode::Empty;
        }
        Some(Ok(()))
    }

    pub(super) fn try_close_tray(path: &Path) -> Option<Result<(), String>> {
        let lock = state()?;
        if !is_mock_path(path) {
            return None;
        }
        if let Ok(mut mode) = lock.lock() {
            *mode = Mode::Disc;
        }
        Some(Ok(()))
    }

    pub(super) fn try_launch(path: &Path) -> Option<Result<(), String>> {
        let lock = state()?;
        if !is_mock_path(path) {
            return None;
        }
        let mode = lock.lock().ok().map(|m| *m).unwrap_or(Mode::Empty);
        Some(match mode {
            Mode::Empty => Err("No disc inserted.".to_owned()),
            Mode::Reading => Err("Disc is still being read. Please wait a moment.".to_owned()),
            Mode::Blank => Err("Mock optical drive contains a blank disc.".to_owned()),
            Mode::Data => Err("Mock optical drive contains a data disc.".to_owned()),
            Mode::Disc => Err("Mock optical drive: Play triggered for SAMPLE_DVD (O:).".to_owned()),
            Mode::Installer => Err("Mock optical drive: Run triggered for APP_INSTALLER (O:).".to_owned()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_optical_action_distinguishes_play_run_and_data_discs() {
        let base = std::env::temp_dir().join(format!("filefly-optical-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // Plain data disc: readable, neither Play nor Run.
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("readme.txt"), b"hello").unwrap();
        assert_eq!(detect_optical_action(&data), None);

        // Installer disc with autorun.inf (including custom action= label): Run.
        let inst = base.join("installer");
        std::fs::create_dir_all(&inst).unwrap();
        let setup = inst.join("setup.exe");
        std::fs::write(&setup, b"mz").unwrap();
        std::fs::write(
            inst.join("autorun.inf"),
            b"[autorun]\r\nopen=setup.exe /quiet\r\naction=Install MyApp\r\n",
        )
        .unwrap();
        assert_eq!(
            detect_optical_action(&inst),
            Some(OpticalAction::Run(Some("Install MyApp".to_owned())))
        );
        assert_eq!(
            find_autorun_target(&inst),
            Some((setup, Some("/quiet".to_owned()), Some("Install MyApp".to_owned())))
        );

        // Unquoted autorun path with spaces + control characters in action= label.
        let spaced = base.join("spaced");
        std::fs::create_dir_all(spaced.join("My Setup")).unwrap();
        let spaced_exe = spaced.join("My Setup").join("setup.exe");
        std::fs::write(&spaced_exe, b"mz").unwrap();
        std::fs::write(
            spaced.join("autorun.inf"),
            b"[autorun]\r\nopen=My Setup\\setup.exe\r\naction=Install\tApp\x07\r\n",
        )
        .unwrap();
        assert_eq!(
            find_autorun_target(&spaced),
            Some((spaced_exe, None, Some("Install App".to_owned())))
        );

        // autorun.inf pointing outside the disc is rejected.
        let bad = base.join("bad_autorun");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("autorun.inf"), b"[autorun]\r\nopen=..\\evil.exe\r\n").unwrap();
        assert_eq!(detect_optical_action(&bad), None);

        // DVD-Video disc: Play via DVD class (fallback VIDEO_TS.IFO).
        let dvd = base.join("dvd");
        std::fs::create_dir_all(dvd.join("VIDEO_TS")).unwrap();
        let ifo = dvd.join("VIDEO_TS").join("VIDEO_TS.IFO");
        std::fs::write(&ifo, b"dvd").unwrap();
        assert_eq!(detect_optical_action(&dvd), Some(OpticalAction::Play));
        assert_eq!(find_playable_media(&dvd), Some(PlayableMedia::Dvd(ifo)));

        // Blu-ray disc: Play via BluRay class (fallback BDMV/index.bdmv).
        let bd = base.join("bd");
        std::fs::create_dir_all(bd.join("BDMV")).unwrap();
        let idx = bd.join("BDMV").join("index.bdmv");
        std::fs::write(&idx, b"bd").unwrap();
        assert_eq!(detect_optical_action(&bd), Some(OpticalAction::Play));
        assert_eq!(find_playable_media(&bd), Some(PlayableMedia::BluRay(idx)));

        // Audio CD: Play via AudioCD class (fallback first .cda track).
        let cd = base.join("cd");
        std::fs::create_dir_all(&cd).unwrap();
        let t2 = cd.join("Track02.cda");
        let t1 = cd.join("Track01.cda");
        std::fs::write(&t2, b"2").unwrap();
        std::fs::write(&t1, b"1").unwrap();
        assert_eq!(detect_optical_action(&cd), Some(OpticalAction::Play));
        assert_eq!(find_playable_media(&cd), Some(PlayableMedia::AudioCd(t1)));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn path_under_mount_matches_root_and_subfolders_only() {
        assert!(path_under_mount(Path::new(r"D:\"), Path::new(r"D:\")));
        assert!(path_under_mount(Path::new(r"d:\VIDEO_TS\VTS_01.VOB"), Path::new(r"D:\")));
        assert!(!path_under_mount(Path::new(r"E:\VIDEO_TS"), Path::new(r"D:\")));
        assert!(!path_under_mount(Path::new("/media/cd2/file"), Path::new("/media/cd")));
        assert!(!path_under_mount(Path::new(r"D:\"), Path::new("")));
    }
}
