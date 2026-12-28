//! "Do as administrator" for individual file actions, opening protected folders and running
//! programs elevated.
//!
//! A running process can't raise its own rights, so elevation always starts another process through
//! the shell's `runas` verb (which shows the UAC prompt):
//!   * file actions   -> `FileFly.exe --admin-op <hex json> "<result file>"`, a headless helper that
//!                       performs exactly one `AdminOp` and exits (see `run_helper`);
//!   * protected folders -> a new, elevated FileFly window (`--open <folder>`);
//!   * programs       -> `runas` on the program itself.
//! The operation travels on the helper's command line (not through a file another process could
//! swap before it runs).

use crate::prelude::*;

/// One file action the elevated helper can perform.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum AdminOp {
    Rename { from: PathBuf, to: PathBuf },
    /// Move to the Recycle Bin.
    Delete { paths: Vec<PathBuf> },
    /// Both kinds at once, in one elevation: `bin` to the Recycle Bin, `permanent` for good (already
    /// confirmed by the user before the elevation prompt).
    DeleteMixed { bin: Vec<PathBuf>, permanent: Vec<PathBuf> },
    NewFolder { path: PathBuf },
    NewFile { path: PathBuf },
    /// `(source, destination, replace an existing destination)`
    Paste { items: Vec<(PathBuf, PathBuf, bool)>, cut: bool },
    /// Format a removable drive (Windows elevated helper with live progress/cancel IPC).
    #[cfg(windows)]
    FormatDrive {
        req: FormatRequest,
        progress_file: PathBuf,
        cancel_file: PathBuf,
    },
    /// Change a volume's label (Windows `SetVolumeLabelW`).
    #[cfg(windows)]
    SetVolumeLabel { root: PathBuf, label: String },
    /// Toggle NTFS volume root compression (`FSCTL_SET_COMPRESSION`).
    #[cfg(windows)]
    SetDriveCompression { root: PathBuf, on: bool },
    /// Toggle Windows Search content indexing on a volume root (`FILE_ATTRIBUTE_NOT_CONTENT_INDEXED`).
    #[cfg(windows)]
    SetDriveIndexed { root: PathBuf, on: bool },
}

/// What the "Try as administrator" button of an error does.
#[derive(Clone)]
pub(crate) enum AdminRetry {
    Op(AdminOp),
    /// Open the folder in a new, elevated window.
    OpenFolder(PathBuf),
    /// Run the program elevated.
    RunFile(PathBuf),
}

/// Whether the Recycle Bin refused for lack of access rights. Decided from the error's OS code and
/// the `io::Error` it wraps, never from its message (that is localized and contains the file name).
pub(crate) fn is_denied_trash(e: &trash::Error) -> bool {
    if let trash::Error::Os { code, .. } = e {
        if is_denied_os_code(*code) {
            return true;
        }
    }
    // `FileSystem { source, .. }` and any other variant that carries an `io::Error` as its cause.
    let mut cause = std::error::Error::source(e);
    while let Some(c) = cause {
        if let Some(io_err) = c.downcast_ref::<io::Error>() {
            if is_denied_io(io_err) {
                return true;
            }
        }
        cause = c.source();
    }
    false
}

/// A program that Windows refused to start because it needs elevation (error 740).
pub(crate) fn needs_elevation(e: &io::Error) -> bool {
    e.raw_os_error() == Some(740)
}

// ---------------------------------------------------------------- helper process

fn execute(op: AdminOp) -> Result<(), String> {
    match op {
        AdminOp::Rename { from, to } => {
            fs::rename(&from, &to).map_err(|e| format!("Could not rename item: {e}"))
        }
        AdminOp::Delete { paths } => trash::delete_all(&paths)
            .map_err(|e| format!("Could not move item to the Recycle Bin: {e}")),
        AdminOp::DeleteMixed { bin, permanent } => {
            // Both parts always run; the first error is the one reported.
            let mut first_err: Option<String> = None;
            if !bin.is_empty() {
                if let Err(e) = trash::delete_all(&bin) {
                    first_err = Some(format!("Could not move item to the Recycle Bin: {e}"));
                }
            }
            for p in permanent {
                if let Err(e) = delete_for_good(&p, &|| false, &|_, _| {}) {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    first_err.get_or_insert(format!("Could not delete “{name}”: {e}"));
                }
            }
            first_err.map_or(Ok(()), Err)
        }
        AdminOp::NewFolder { path } => {
            fs::create_dir(&path).map_err(|e| format!("Could not create folder: {e}"))
        }
        AdminOp::NewFile { path } => {
            File::create_new(&path).map(|_| ()).map_err(|e| format!("Could not create file: {e}"))
        }
        AdminOp::Paste { items, cut } => {
            let prog = OpProgress::default();
            for (src, dst, replace) in items {
                match paste_one(&PasteItem { src, dst, replace }, cut, &prog) {
                    Pasted::Done | Pasted::Stopped => {}
                    Pasted::Failed(e) | Pasted::Denied(e) => return Err(e),
                }
            }
            Ok(())
        }
        #[cfg(windows)]
        AdminOp::FormatDrive { req, progress_file, cancel_file } => {
            let cancel = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            let (c2, d2, cf2) = (Arc::clone(&cancel), Arc::clone(&done), cancel_file.clone());
            let watcher = std::thread::spawn(move || {
                while !d2.load(AtomicOrdering::Relaxed) {
                    if cf2.exists() {
                        c2.store(true, AtomicOrdering::Relaxed);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let res = execute_format_direct(&req, &cancel, &mut |p| {
                if cancel_file.exists() {
                    cancel.store(true, AtomicOrdering::Relaxed);
                }
                if let Ok(json) = serde_json::to_string(&p) {
                    let _ = fs::write(&progress_file, json);
                }
            });
            done.store(true, AtomicOrdering::Relaxed);
            let _ = watcher.join();
            res.map(|_| ())
        }
        #[cfg(windows)]
        AdminOp::SetVolumeLabel { root, label } => {
            set_volume_label(&root, &label)
                .map_err(|e| format!("Could not change volume label: {e}"))
        }
        #[cfg(windows)]
        AdminOp::SetDriveCompression { root, on } => {
            set_drive_compression(&root, on)
                .map_err(|e| format!("Could not change drive compression: {e}"))
        }
        #[cfg(windows)]
        AdminOp::SetDriveIndexed { root, on } => {
            set_drive_indexed(&root, on)
                .map_err(|e| format!("Could not change indexing attribute: {e}"))
        }
    }
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Entry point of the elevated helper process: `args` are what follows `--admin-op`.
/// Returns the process exit code (0 = done). The outcome text goes to the result file.
pub(crate) fn run_helper(args: &[std::ffi::OsString]) -> i32 {
    let result_file = args.get(1).map(PathBuf::from);
    let outcome = (|| -> Result<(), String> {
        let hex = args.first().and_then(|a| a.to_str()).ok_or("Missing operation.")?;
        let bytes = from_hex(hex).ok_or("Corrupt operation.")?;
        let op: AdminOp = serde_json::from_slice(&bytes).map_err(|e| format!("Corrupt operation: {e}"))?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(op)))
            .unwrap_or_else(|_| Err("The operation failed unexpectedly.".to_owned()))
    })();
    let (code, text) = match &outcome {
        Ok(()) => (0, "OK".to_owned()),
        Err(e) => (1, format!("ERR:{e}")),
    };
    if let Some(f) = result_file {
        let _ = fs::write(f, text);
    }
    finish_journal();
    code
}

// ---------------------------------------------------------------- launching (parent side)

/// Runs `op` elevated and waits for it (call from a worker thread: the UAC prompt blocks).
pub(crate) fn run_elevated(op: &AdminOp) -> Result<String, String> {
    let json = serde_json::to_string(op)
        .map_err(|_| "These items can't be handled as administrator (unsupported file names).".to_owned())?;
    let hex: String = json.bytes().map(|b| format!("{b:02x}")).collect();
    if hex.len() > 30_000 {
        return Err("Too many items for one administrator operation. Select fewer items.".to_owned());
    }
    let exe = self_exe()?;
    let result = std::env::temp_dir().join(format!("filefly-admin-{}-{}.txt", std::process::id(), now_ms()));
    let params = format!("--admin-op {hex} \"{}\"", result.display());
    let code = imp::shell_runas(&exe, &params, None, true)?;
    let text = fs::read_to_string(&result).unwrap_or_default();
    let _ = fs::remove_file(&result);
    match code {
        Some(0) => Ok(String::new()),
        _ => Err(text
            .strip_prefix("ERR:")
            .map(str::to_owned)
            .unwrap_or_else(|| "The administrator operation did not complete.".to_owned())),
    }
}

/// Runs a removable-drive format in the elevated helper while streaming live progress and forwarding
/// cancellation requests. Call from a worker thread (the UAC prompt and format block).
#[cfg(windows)]
pub(crate) fn run_format_elevated(
    req: &FormatRequest,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(FormatProgress),
) -> Result<(), String> {
    let stamp = format!("{}-{}", std::process::id(), now_ms());
    let temp = std::env::temp_dir();
    let result_file = temp.join(format!("filefly-fmt-res-{stamp}.txt"));
    let progress_file = temp.join(format!("filefly-fmt-prog-{stamp}.json"));
    let cancel_file = temp.join(format!("filefly-fmt-cancel-{stamp}.flag"));

    let op = AdminOp::FormatDrive {
        req: req.clone(),
        progress_file: progress_file.clone(),
        cancel_file: cancel_file.clone(),
    };
    let json = serde_json::to_string(&op).map_err(|e| format!("Could not prepare format request: {e}"))?;
    let hex: String = json.bytes().map(|b| format!("{b:02x}")).collect();
    let exe = self_exe()?;
    let params = format!("--admin-op {hex} \"{}\"", result_file.display());

    let mut last_raw = String::new();
    let mut cancel_sent = false;
    let code = imp::shell_runas_polling(&exe, &params, None, || {
        if !cancel_sent && cancel.load(AtomicOrdering::Relaxed) {
            let _ = fs::write(&cancel_file, b"1");
            cancel_sent = true;
        }
        if let Ok(raw) = fs::read_to_string(&progress_file) {
            if !raw.is_empty() && raw != last_raw {
                if let Ok(p) = serde_json::from_str::<FormatProgress>(&raw) {
                    last_raw = raw;
                    on_progress(p);
                }
            }
        }
    });

    let text = fs::read_to_string(&result_file).unwrap_or_default();
    let _ = fs::remove_file(&result_file);
    let _ = fs::remove_file(&progress_file);
    let _ = fs::remove_file(&cancel_file);

    match code? {
        0 => Ok(()),
        _ => Err(text
            .strip_prefix("ERR:")
            .map(str::to_owned)
            .unwrap_or_else(|| "The format operation did not complete.".to_owned())),
    }
}

/// The program that starts another FileFly process. Normally this very exe. In the Microsoft Store (MSIX) build
/// `current_exe()` lies in the package folder, and started from there by path the new process may run without
/// package identity: it would see the real AppData instead of the package's (other settings, another index cache)
/// and could not find the package's instances. The package's execution alias (`%LOCALAPPDATA%\Microsoft\WindowsApps\
/// <exe name>`, declared in the manifest) starts it with identity. Only a real alias counts (a reparse point): a plain
/// file of that name in that user-writable folder must never be the one that gets elevated.
fn self_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if imp::is_packaged() {
        if let (Some(name), Some(local)) = (exe.file_name(), dirs::data_local_dir()) {
            let alias = local.join("Microsoft").join("WindowsApps").join(name);
            if imp::is_reparse_point(&alias) {
                return Ok(alias);
            }
        }
    }
    Ok(exe)
}

/// Whether this process runs with administrator rights (cached; it can't change while running).
pub(crate) fn is_elevated() -> bool {
    static ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ELEVATED.get_or_init(imp::is_elevated)
}

/// Opens `dir` in a new FileFly window that runs as administrator.
pub(crate) fn open_folder_elevated(dir: &Path) -> Result<(), String> {
    let exe = self_exe()?;
    let mut d = dir.display().to_string();
    if d.ends_with('\\') {
        d.push('\\'); // a trailing backslash would escape the closing quote
    }
    imp::shell_runas(&exe, &format!("--open \"{d}\""), None, false).map(|_| ())
}

/// Runs a program (or script, installer) as administrator.
pub(crate) fn run_file_elevated(file: &Path) -> Result<(), String> {
    imp::shell_runas(file, "", file.parent(), false).map(|_| ())
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[repr(C)]
    struct ShellExecuteInfo {
        cb_size: u32,
        mask: u32,
        hwnd: isize,
        verb: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
        inst_app: isize,
        id_list: *mut c_void,
        class: *const u16,
        hkey_class: isize,
        hot_key: u32,
        icon_or_monitor: isize,
        process: isize,
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteExW(info: *mut ShellExecuteInfo) -> i32;
    }

    /// Initializes STA COM for `ShellExecuteExW` on worker threads and balances it on drop.
    struct ComGuard(bool);
    impl ComGuard {
        fn init_sta() -> Self {
            const COINIT_APARTMENTTHREADED: u32 = 0x2;
            const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
            let hr = unsafe {
                CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            };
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
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitForSingleObject(h: isize, ms: u32) -> u32;
        fn GetExitCodeProcess(h: isize, code: *mut u32) -> i32;
        fn CloseHandle(h: isize) -> i32;
        fn GetLastError() -> u32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
        fn GetTokenInformation(token: isize, class: i32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetCurrentPackageFullName(len: *mut u32, name: *mut u16) -> i32;
    }

    /// True when the process has package identity (the MSIX / Microsoft Store build).
    pub fn is_packaged() -> bool {
        const ERROR_SUCCESS: i32 = 0;
        const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
        let mut len = 0u32;
        matches!(
            unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) },
            ERROR_SUCCESS | ERROR_INSUFFICIENT_BUFFER
        )
    }

    /// True for a reparse point, which is what an app execution alias is. A missing file is not one.
    pub fn is_reparse_point(p: &Path) -> bool {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }

    /// True when the process token is elevated (UAC "run as administrator").
    pub fn is_elevated() -> bool {
        const TOKEN_QUERY: u32 = 0x0008;
        const TOKEN_ELEVATION: i32 = 20;
        let mut token = 0isize;
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return false;
        }
        let mut elevation = 0u32;
        let mut ret = 0u32;
        let ok = unsafe {
            GetTokenInformation(token, TOKEN_ELEVATION, &mut elevation as *mut u32 as *mut c_void, 4, &mut ret)
        };
        unsafe { CloseHandle(token) };
        ok != 0 && elevation != 0
    }

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
    }

    /// `ShellExecuteEx` with the `runas` verb. With `wait`, returns the exit code of the process.
    pub fn shell_runas(file: &Path, params: &str, dir: Option<&Path>, wait: bool) -> Result<Option<u32>, String> {
        let _com = ComGuard::init_sta();
        const SEE_MASK_NOCLOSEPROCESS: u32 = 0x40;
        const SW_HIDE: i32 = 0;
        const SW_SHOWNORMAL: i32 = 1;
        let verb = wide("runas");
        let file_w = wide(file);
        let params_w = wide(params);
        let dir_w = dir.map(wide);
        let mut info = ShellExecuteInfo {
            cb_size: size_of::<ShellExecuteInfo>() as u32,
            mask: if wait { SEE_MASK_NOCLOSEPROCESS } else { 0 },
            hwnd: 0,
            verb: verb.as_ptr(),
            file: file_w.as_ptr(),
            params: if params.is_empty() { std::ptr::null() } else { params_w.as_ptr() },
            dir: dir_w.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            show: if wait { SW_HIDE } else { SW_SHOWNORMAL },
            inst_app: 0,
            id_list: std::ptr::null_mut(),
            class: std::ptr::null(),
            hkey_class: 0,
            hot_key: 0,
            icon_or_monitor: 0,
            process: 0,
        };
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            return Err(match unsafe { GetLastError() } {
                1223 => "Administrator permission was not granted.".to_owned(),
                c => format!("Could not start as administrator (error {c})."),
            });
        }
        if !wait || info.process == 0 {
            return Ok(None);
        }
        let mut code = 1u32;
        unsafe {
            WaitForSingleObject(info.process, u32::MAX);
            GetExitCodeProcess(info.process, &mut code);
            CloseHandle(info.process);
        }
        Ok(Some(code))
    }

    /// Like `shell_runas(..., true)`, but wakes every 120 ms to run `on_tick` while waiting.
    pub fn shell_runas_polling(
        file: &Path,
        params: &str,
        dir: Option<&Path>,
        mut on_tick: impl FnMut(),
    ) -> Result<u32, String> {
        let _com = ComGuard::init_sta();
        const SEE_MASK_NOCLOSEPROCESS: u32 = 0x40;
        const SW_HIDE: i32 = 0;
        const WAIT_TIMEOUT: u32 = 0x0000_0102;
        let verb = wide("runas");
        let file_w = wide(file);
        let params_w = wide(params);
        let dir_w = dir.map(wide);
        let mut info = ShellExecuteInfo {
            cb_size: size_of::<ShellExecuteInfo>() as u32,
            mask: SEE_MASK_NOCLOSEPROCESS,
            hwnd: 0,
            verb: verb.as_ptr(),
            file: file_w.as_ptr(),
            params: if params.is_empty() { std::ptr::null() } else { params_w.as_ptr() },
            dir: dir_w.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            show: SW_HIDE,
            inst_app: 0,
            id_list: std::ptr::null_mut(),
            class: std::ptr::null(),
            hkey_class: 0,
            hot_key: 0,
            icon_or_monitor: 0,
            process: 0,
        };
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            return Err(match unsafe { GetLastError() } {
                1223 => "Administrator permission was not granted.".to_owned(),
                c => format!("Could not start as administrator (error {c})."),
            });
        }
        if info.process == 0 {
            return Err("Could not monitor the elevated format process.".to_owned());
        }
        let mut code = 1u32;
        unsafe {
            while WaitForSingleObject(info.process, 120) == WAIT_TIMEOUT {
                on_tick();
            }
            on_tick();
            GetExitCodeProcess(info.process, &mut code);
            CloseHandle(info.process);
        }
        Ok(code)
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;
    pub fn is_elevated() -> bool {
        false
    }
    pub fn is_packaged() -> bool {
        false
    }
    pub fn is_reparse_point(_: &Path) -> bool {
        false
    }
    pub fn shell_runas(_: &Path, _: &str, _: Option<&Path>, _: bool) -> Result<Option<u32>, String> {
        Err("Running as administrator is only available on Windows.".to_owned())
    }
}
