//! File-system helpers and formatting that don't touch the UI.
//!
//! # Where temporary files live (and how a crash is cleaned up)
//!
//! | What                                   | Where                                                    | Name                                  |
//! |----------------------------------------|----------------------------------------------------------|---------------------------------------|
//! | Copy, or Cut across drives (`copy_item_with`) | next to the destination                                  | `.<name>.part-<pid>-<n>`              |
//! | Extract a zip (`extract_zip`)          | next to the destination                                  | `.<name>.part-<pid>-<n>`              |
//! | Compress to zip (`compress_items`)     | next to the destination                                  | `.<name>.part-<pid>-<n>.zip`          |
//! | "Replace" parks the old item           | next to the destination                                  | `.<name>.replaced-<pid>-<n>`          |
//! | Browsing a zip like a folder           | `<temp dir>/FileFly-archives-<pid>/`                     | (`.in-use` lock file inside)          |
//! | Journal of the temp items above        | `<temp dir>/FileFly-journal-<pid>-<stamp>.log`           | one `+`/`-` line per temp item        |
//!
//! A Cut on the same drive is a plain rename and creates no temp file at all.
//!
//! The temp items sit next to their destination (anywhere on any drive), so they can't be found by
//! scanning a folder. Instead every one is written to the journal *before* it is created and struck
//! out again once it is gone. At startup `sweep_leftover_temps` reads the journals of dead runs
//! (a journal whose lock can be taken belongs to a process that no longer exists; a running second
//! window holds its lock) and, for each entry that is still pending:
//!   * `part`: deletes the half-written copy / archive,
//!   * `replaced`: puts the original back if the destination is missing, otherwise deletes it
//!     (the replacement was finished, because it only ever appears by an atomic rename).
//!
//! Only paths named in a journal are touched, and only if their name still has exactly the shape
//! listed above and carries the pid of the run that wrote the journal. Cut sources, the user's own
//! files and anything else are never looked at.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs, io,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AO},
    },
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DateFormat {
    #[default]
    European, // 31.12.2025 14:05
    Iso,      // 2025-12-31 14:05
    American, // 12/31/2025 2:05 PM
}

impl DateFormat {
    pub fn label(self) -> &'static str {
        match self {
            DateFormat::European => "31.12.2025 14:05",
            DateFormat::Iso => "2025-12-31 14:05",
            DateFormat::American => "12/31/2025 2:05 PM",
        }
    }
    fn pattern(self, seconds: bool) -> &'static str {
        match (self, seconds) {
            (DateFormat::European, false) => "%d.%m.%Y %H:%M",
            (DateFormat::European, true) => "%d.%m.%Y %H:%M:%S",
            (DateFormat::Iso, false) => "%Y-%m-%d %H:%M",
            (DateFormat::Iso, true) => "%Y-%m-%d %H:%M:%S",
            (DateFormat::American, false) => "%m/%d/%Y %-I:%M %p",
            (DateFormat::American, true) => "%m/%d/%Y %-I:%M:%S %p",
        }
    }
}

pub fn format_date(time: Option<SystemTime>, fmt: DateFormat, seconds: bool) -> String {
    match time {
        Some(t) => DateTime::<Local>::from(t).format(fmt.pattern(seconds)).to_string(),
        None => "—".to_owned(),
    }
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{size:.1} {}", UNITS[unit]) }
}

pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "report10" sorts after "report2".
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.peek().copied().filter(char::is_ascii_digit) {
                    na.push(c);
                    ai.next();
                }
                let mut nb = String::new();
                while let Some(c) = bi.peek().copied().filter(char::is_ascii_digit) {
                    nb.push(c);
                    bi.next();
                }
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                ai.next();
                bi.next();
            }
        }
    }
}

#[cfg(windows)]
pub fn attributes(md: &fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes()
}
#[cfg(not(windows))]
pub fn attributes(_md: &fs::Metadata) -> u32 {
    0
}

/// An attribute the Properties window can change.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Attribute {
    ReadOnly,
    Hidden,
}

/// Turns `attribute` of `path` on or off, leaving the other attributes as they are.
#[cfg(windows)]
pub fn set_attribute(path: &Path, attribute: Attribute, on: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileAttributesW(path: *const u16) -> u32;
        fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
    }
    const INVALID: u32 = 0xFFFF_FFFF;
    let bit = match attribute {
        Attribute::ReadOnly => 0x1,
        Attribute::Hidden => 0x2,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives both calls.
    unsafe {
        let current = GetFileAttributesW(wide.as_ptr());
        if current == INVALID {
            return Err(io::Error::last_os_error());
        }
        let wanted = if on { current | bit } else { current & !bit };
        if wanted != current && SetFileAttributesW(wide.as_ptr(), wanted) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Turns `attribute` of `path` on or off. Only "read-only" exists here (a file's mode); hiding is a
/// Windows attribute.
#[cfg(not(windows))]
pub fn set_attribute(path: &Path, attribute: Attribute, on: bool) -> io::Result<()> {
    match attribute {
        Attribute::ReadOnly => {
            let mut permissions = fs::metadata(path)?.permissions();
            permissions.set_readonly(on);
            fs::set_permissions(path, permissions)
        }
        Attribute::Hidden => Err(io::Error::new(io::ErrorKind::Unsupported, "hiding is not supported here")),
    }
}

/// Uses the attributes already delivered by `read_dir` (no extra syscall per entry, and correct for
/// junctions such as "Application Data", which `fs::metadata` can't follow).
pub fn is_hidden_entry(name: &str, md: &fs::Metadata) -> bool {
    attributes(md) & (0x2 | 0x4) != 0 || name.starts_with('.')
}

/// Locks `m`. A poisoned lock (a worker panicked) is still usable: what these hold are names and counters.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Telling errors apart: always by kind or OS code, never by message text (the system translates
// that, and it contains file names).
// ---------------------------------------------------------------------------------------------

/// Platform error codes that mean "no access rights", i.e. what administrator rights could fix.
pub fn is_denied_os_code(code: i32) -> bool {
    #[cfg(windows)]
    {
        // A Win32 error, or the same error wrapped as an HRESULT (0x8007xxxx, e.g. E_ACCESSDENIED).
        let c = code as u32;
        let win32 = if (c >> 16) == 0x8007 { c & 0xFFFF } else { c };
        matches!(win32, 5 | 1314) // ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD
    }
    #[cfg(not(windows))]
    {
        matches!(code, 1 | 13) // EPERM, EACCES (note that 5 is EIO here, not "denied")
    }
}

pub fn is_denied_io(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error().is_some_and(is_denied_os_code)
}

/// A file that another program holds for a moment (antivirus, indexer, sync client): Windows only.
pub fn is_sharing_violation(e: &io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
}

/// A rename across drives, which has to become a copy.
pub fn is_cross_device(e: &io::Error) -> bool {
    // ERROR_NOT_SAME_DEVICE on Windows, EXDEV elsewhere
    e.kind() == io::ErrorKind::CrossesDevices || e.raw_os_error() == Some(if cfg!(windows) { 17 } else { 18 })
}

// ---------------------------------------------------------------------------------------------
// Deleting. These are the only places that delete anything for good.
// ---------------------------------------------------------------------------------------------

/// A symlink or junction: deleted as a link, never followed into what it points to.
fn is_link(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        md.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

/// Sums file sizes below `p` without following links, but stops early once `limit` is exceeded or
/// `cancelled` fires (so the result is only exact when it is at most `limit`).
pub fn size_up_to(p: &Path, limit: u64, cancelled: &dyn Fn() -> bool) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![p.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if total > limit || cancelled() {
            break;
        }
        let Ok(md) = fs::symlink_metadata(&cur) else { continue };
        if is_link(&md) {
            continue;
        }
        if md.is_dir() {
            if let Ok(rd) = fs::read_dir(&cur) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            total += md.len();
        }
    }
    total
}

/// Runs `op`; when Windows refuses it (a read-only flag is in the way), clears the flag and runs it once more.
/// (On Unix the file's own mode has no say in deleting it.)
fn retry_clearing_readonly(path: &Path, op: impl Fn() -> io::Result<()>) -> io::Result<()> {
    match op() {
        Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied => {
            if let Ok(m) = fs::symlink_metadata(path) {
                let mut perm = m.permissions();
                perm.set_readonly(false);
                let _ = fs::set_permissions(path, perm);
            }
            op()
        }
        r => r,
    }
}

/// Removes one file or link (a link to a folder needs `remove_dir`).
fn remove_file_or_link(path: &Path, md: &fs::Metadata) -> io::Result<()> {
    retry_clearing_readonly(path, || {
        if is_link(md) { fs::remove_file(path).or_else(|_| fs::remove_dir(path)) } else { fs::remove_file(path) }
    })
}

fn remove_empty_dir(path: &Path) -> io::Result<()> {
    retry_clearing_readonly(path, || fs::remove_dir(path))
}

/// Removes a file, a link or a whole folder, without following links.
pub fn remove_existing(path: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    if md.is_dir() && !is_link(&md) {
        match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            // On Windows, a single read-only file inside a folder makes `remove_dir_all` fail with
            // PermissionDenied; `delete_for_good` clears the flag per entry without following links.
            Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied => {
                delete_for_good(path, &|| false, &|_, _| {}).map(|_| ())
            }
            Err(e) => Err(e),
        }
    } else {
        remove_file_or_link(path, &md)
    }
}

/// Deletes a file or folder for good (no Recycle Bin), file by file, so that `cancelled` can stop it in the
/// middle of a big folder. Every file is removed whole: what a cancel leaves is a smaller folder, never a
/// broken file. Folders that have become empty are removed as well.
/// `Ok(true)` = everything is gone, `Ok(false)` = cancelled part-way. `on_file` gets each file about to go and its size.
pub fn delete_for_good(path: &Path, cancelled: &dyn Fn() -> bool, on_file: &dyn Fn(&Path, u64)) -> io::Result<bool> {
    let md = fs::symlink_metadata(path)?;
    if !md.is_dir() || is_link(&md) {
        on_file(path, md.len());
        remove_file_or_link(path, &md)?;
        return Ok(true);
    }
    // Pass 1: files and links, depth first. `dirs` lists the folders, parents before their children.
    // A failure (a locked file, an unreadable folder) does not abort the walk: the first error is kept and
    // reported at the end, so everything that can be deleted still is and no emptied folders are left behind.
    let mut dirs = vec![path.to_path_buf()];
    let mut stack = vec![path.to_path_buf()];
    let mut completed = true;
    let mut first_err: Option<io::Error> = None;
    'walk: while let Some(dir) = stack.pop() {
        // Collected first: deleting while the listing is still being read is asking for trouble.
        let entries = match fs::read_dir(&dir).and_then(|rd| rd.collect::<Result<Vec<_>, _>>()) {
            Ok(v) => v,
            Err(e) => {
                first_err.get_or_insert(e);
                continue;
            }
        };
        for entry in entries {
            if cancelled() {
                completed = false;
                break 'walk;
            }
            let p = entry.path();
            let md = match entry.metadata() {
                // metadata of the entry itself, links not followed
                Ok(m) => m,
                Err(e) => {
                    first_err.get_or_insert(e);
                    continue;
                }
            };
            if md.is_dir() && !is_link(&md) {
                dirs.push(p.clone());
                stack.push(p);
            } else {
                on_file(&p, md.len());
                if let Err(e) = remove_file_or_link(&p, &md) {
                    first_err.get_or_insert(e);
                }
            }
        }
    }
    // Pass 2: folders, children before parents. After a cancel or an earlier failure only the folders that
    // are empty now go (the others fail harmlessly); no empty shell of folders is left behind.
    for d in dirs.iter().rev() {
        if let Err(e) = remove_empty_dir(d) {
            if completed && first_err.is_none() {
                first_err = Some(e);
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(completed),
    }
}

/// Removes the half-written temp item of a failed or cancelled operation, and makes sure its disk
/// space comes back even when the name can't be deleted right away. A just-closed file is often held
/// for a moment by antivirus, the search indexer or a sync client (OneDrive, Dropbox); a plain
/// delete then fails, and because the temp name starts with a dot the leftover is invisible in
/// listings while its bytes stay allocated. So: empty the file first (frees the space even if the
/// delete is refused), retry the delete a few times, and if it is still locked keep retrying in the
/// background (the journal covers the case that the app is closed before that succeeds).
fn remove_temp(path: &Path) {
    if let Ok(md) = fs::symlink_metadata(path) {
        if md.is_file() {
            if let Ok(f) = fs::OpenOptions::new().write(true).open(path) {
                let _ = f.set_len(0);
            }
        }
    }
    for attempt in 0..6u64 {
        match remove_existing(path) {
            Ok(()) => return,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(Duration::from_millis(100 * (attempt + 1))),
        }
    }
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        for _ in 0..60 {
            std::thread::sleep(Duration::from_secs(2));
            if remove_existing(&p).is_ok() || fs::symlink_metadata(&p).is_err() {
                journal_settle(&p);
                return;
            }
        }
    });
}

/// True if something (even a broken link) is at `p`.
pub fn occupied(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// "name (n).ext" (a folder: "name (n)") with the lowest n >= 1 for which `free` holds.
fn numbered_name(dest: &Path, is_dir: bool, free: impl Fn(&Path) -> bool) -> PathBuf {
    let parent = dest.parent().map(Path::to_path_buf).unwrap_or_default();
    // OsStrings throughout, so a name that is not valid Unicode is kept byte for byte.
    let name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    let (stem, ext) = if is_dir {
        (name.clone(), None)
    } else {
        let p = Path::new(&name);
        (
            p.file_stem().map(|s| s.to_os_string()).unwrap_or_else(|| name.clone()),
            p.extension().map(|e| e.to_os_string()),
        )
    };
    for n in 1u64.. {
        let mut file = stem.clone();
        file.push(format!(" ({n})"));
        if let Some(e) = &ext {
            file.push(".");
            file.push(e);
        }
        let cand = parent.join(file);
        if free(&cand) {
            return cand;
        }
    }
    unreachable!()
}

/// `dest` itself when it is free, otherwise the free "name (n).ext" next to it.
pub fn unique_copy_name(dest: &Path) -> PathBuf {
    if occupied(dest) { numbered_name(dest, false, |p| !occupied(p)) } else { dest.to_path_buf() }
}

/// `unique_copy_name` for a folder: a dot in its name is not an extension.
pub fn unique_folder_name(dest: &Path) -> PathBuf {
    if occupied(dest) { numbered_name(dest, true, |p| !occupied(p)) } else { dest.to_path_buf() }
}

/// "name (n).ext" with the lowest n that is free on disk and not claimed (`taken`) by this paste. Always
/// numbered, even when `dest` itself is free.
pub fn lowest_free_name(dest: &Path, taken: &HashSet<PathBuf>, is_dir: bool) -> PathBuf {
    numbered_name(dest, is_dir, |p| !occupied(p) && !taken.contains(p))
}

/// A free name next to `path` for something that is only temporary: the leading dot hides it from
/// listings, the pid keeps two running instances apart, the counter avoids clobbering a leftover.
fn free_sibling(path: &Path, tag: &str) -> PathBuf {
    let name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    for n in 0u32.. {
        let mut file = OsString::from(".");
        file.push(&name);
        file.push(format!(".{tag}-{}-{n}", std::process::id()));
        let candidate = path.with_file_name(file);
        if !occupied(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

/// Where "Replace" parks the existing item until the new one is safely in place. If the app dies
/// in between, the original is still sitting next to the destination under this name.
pub fn backup_name(path: &Path) -> PathBuf {
    let aside = free_sibling(path, "replaced");
    journal_add("replaced", &aside, path);
    aside
}

/// Where an item is parked for a moment while something else takes its name. Not journaled: if the
/// app dies in between, the item simply stays there under this hidden name (never deleted by a sweep).
pub fn park_name(path: &Path) -> PathBuf {
    free_sibling(path, "kept")
}

/// Call once the parked original is gone again (deleted after a successful paste, or renamed back
/// after a failed one, or the parking rename itself failed). Does nothing while it still exists, so
/// the next start can still deal with it.
pub fn backup_settled(aside: &Path) {
    journal_settle(aside);
}

/// Atomically renames `from` to `to`, refusing to overwrite an existing `to` (even if another
/// program created it after our earlier check).
#[cfg(windows)]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: both buffers are NUL-terminated UTF-16 strings that outlive the call.
    if unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), 0) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    if occupied(to) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the destination already exists"));
    }
    fs::rename(from, to)
}

/// Final rename of a finished temp item. Antivirus/indexers sometimes hold a just-written file or
/// folder for a moment, which shows up as "access denied"; a few short retries ride that out.
fn rename_retry(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt = 0u64;
    loop {
        match rename_no_replace(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 5 && (e.kind() == io::ErrorKind::PermissionDenied || is_sharing_violation(&e)) => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(60 * attempt));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Live state of a long file operation, shared between the worker thread (which updates it) and the
/// progress dialog (which reads it). Plain atomics, so neither side ever waits for the other.
#[derive(Default)]
pub struct OpProgress {
    /// Bytes to copy in total / copied so far. Moves on one drive are renames and add no bytes.
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    /// Top-level items to handle / finished so far.
    pub total_items: AtomicU64,
    pub done_items: AtomicU64,
    /// The worker is still measuring what there is to do.
    pub preparing: AtomicBool,
    /// Set by the dialog; the worker stops at the next chunk and cleans up its temp item.
    pub cancel: AtomicBool,
    /// Set by the dialog; the worker waits (at chunk boundaries) until it is cleared.
    pub paused: AtomicBool,
    /// Registered worker threads currently running unpaused work (decremented while parked in `checkpoint`).
    busy_workers: AtomicUsize,
    /// The worker cannot pause (it runs an external ZIP tool): the dialog then has no Pause button.
    pub unpausable: AtomicBool,
    current: Mutex<String>,
    /// Items being worked on right now (id, name). The dialog lists them, each with its own cancel button.
    running: Mutex<Vec<(u64, String)>>,
    /// Running items the user cancelled one by one: only they stop, the rest of the operation carries on.
    skipped: Mutex<std::collections::HashSet<u64>>,
    any_skipped: AtomicBool,
    /// "Delete permanently?" question of a delete the Recycle Bin can't fully take; the dialog answers it.
    perm: Mutex<PermPrompt>,
    /// Wakes the UI host immediately when a prompt needs the operations window to appear.
    pub prompt_waker: crate::waker::Waker,
}

#[derive(Default)]
enum PermPrompt {
    #[default]
    Idle,
    Asking { count: usize, example: String, reason: String },
    Delete,
    Keep,
}

thread_local! {
    /// The item the current worker thread is busy with (0: none), and what that item has added to the
    /// shared byte counters so far, so a cancelled item can take its share back out again.
    static ITEM_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ITEM_DONE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ITEM_TOTAL: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Pointer to the `OpProgress` this worker thread is currently registered with (null if none).
    static WORKER_PROG: std::cell::Cell<*const OpProgress> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// Keeps a worker thread counted as actively working on an `OpProgress` until dropped (or parked in
/// `OpProgress::checkpoint`).
pub struct WorkerGuard<'a> {
    prog: &'a OpProgress,
    prev: *const OpProgress,
    counted: bool,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        WORKER_PROG.with(|c| c.set(self.prev));
        if self.counted {
            self.prog.busy_workers.fetch_sub(1, AO::AcqRel);
        }
    }
}

struct ParkGuard<'a> {
    prog: &'a OpProgress,
    parked: bool,
}

impl Drop for ParkGuard<'_> {
    fn drop(&mut self) {
        if self.parked {
            self.prog.busy_workers.fetch_add(1, AO::AcqRel);
        }
    }
}

/// What a cancelled operation stops with. A type of its own, so that it is recognized by what it is
/// and not by comparing message text.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, Cancelled)
}

/// True for the error a cancelled operation stops with (not something to show the user).
pub fn is_cancelled(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Cancelled>())
}

impl OpProgress {
    pub fn set_current(&self, name: &str) {
        *lock(&self.current) = name.to_owned();
    }

    pub fn current(&self) -> String {
        lock(&self.current).clone()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(AO::Relaxed)
    }

    /// Worker thread: shows the question "delete these items permanently?" in the operation's panel and
    /// blocks until the user answers or the operation is cancelled. `true` = delete permanently,
    /// `false` = leave the items alone. `reason` may be empty (the dialog then words it generically).
    pub fn ask_permanent(&self, count: usize, example: String, reason: String) -> bool {
        *lock(&self.perm) = PermPrompt::Asking { count, example, reason };
        self.prompt_waker.wake();
        loop {
            {
                let mut p = lock(&self.perm);
                if self.cancelled() {
                    *p = PermPrompt::Idle;
                    return false;
                }
                match *p {
                    PermPrompt::Delete => {
                        *p = PermPrompt::Idle;
                        return true;
                    }
                    PermPrompt::Keep => {
                        *p = PermPrompt::Idle;
                        return false;
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Dialog: the pending question, if any, as (item count, example name, reason).
    pub fn permanent_question(&self) -> Option<(usize, String, String)> {
        match &*lock(&self.perm) {
            PermPrompt::Asking { count, example, reason } => Some((*count, example.clone(), reason.clone())),
            _ => None,
        }
    }

    /// Dialog: the user's answer (`true` = delete permanently).
    pub fn answer_permanent(&self, delete: bool) {
        let mut p = lock(&self.perm);
        if matches!(*p, PermPrompt::Asking { .. }) {
            *p = if delete { PermPrompt::Delete } else { PermPrompt::Keep };
        }
    }

    /// Worker thread: starts item `id` (ids are unique within one operation, never 0).
    pub fn begin_item(&self, id: u64, name: &str) {
        ITEM_ID.with(|c| c.set(id));
        ITEM_DONE.with(|c| c.set(0));
        ITEM_TOTAL.with(|c| c.set(0));
        lock(&self.running).push((id, name.to_owned()));
    }

    /// Worker thread: ends the item started with `begin_item`; returns the bytes it had added to
    /// (done, total) while it ran.
    pub fn end_item(&self, id: u64) -> (u64, u64) {
        lock(&self.running).retain(|r| r.0 != id);
        lock(&self.skipped).remove(&id);
        ITEM_ID.with(|c| c.set(0));
        (ITEM_DONE.with(|c| c.replace(0)), ITEM_TOTAL.with(|c| c.replace(0)))
    }

    /// The items being worked on right now, in the order they started.
    pub fn running_items(&self) -> Vec<(u64, String)> {
        lock(&self.running).clone()
    }

    /// Dialog: stop just this item (its partial result is removed); everything else carries on.
    pub fn skip_item(&self, id: u64) {
        lock(&self.skipped).insert(id);
        self.any_skipped.store(true, AO::Relaxed);
    }

    fn this_item_skipped(&self) -> bool {
        let id = ITEM_ID.with(|c| c.get());
        id != 0
            && self.any_skipped.load(AO::Relaxed)
            && lock(&self.skipped).contains(&id)
    }

    /// Takes back bytes a cancelled item had contributed (`done`) or announced (`total`).
    pub fn forgo(&self, done: u64, total: u64) {
        let _ = self.done_bytes.try_update(AO::Relaxed, AO::Relaxed, |v| Some(v.saturating_sub(done)));
        let _ = self.total_bytes.try_update(AO::Relaxed, AO::Relaxed, |v| Some(v.saturating_sub(total)));
    }

    fn add_done(&self, n: u64) {
        self.done_bytes.fetch_add(n, AO::Relaxed);
        ITEM_DONE.with(|c| c.set(c.get() + n));
    }

    fn add_total(&self, n: u64) {
        self.total_bytes.fetch_add(n, AO::Relaxed);
        ITEM_TOTAL.with(|c| c.set(c.get() + n));
    }

    /// Registers the current thread as an active worker for this operation until the returned guard
    /// drops (or while it is parked inside `checkpoint`).
    pub fn enter_worker(&self) -> WorkerGuard<'_> {
        let me = self as *const OpProgress;
        let prev = WORKER_PROG.with(|c| c.replace(me));
        let counted = prev != me;
        if counted {
            self.busy_workers.fetch_add(1, AO::AcqRel);
        }
        WorkerGuard { prog: self, prev, counted }
    }

    fn park_worker(&self) -> ParkGuard<'_> {
        let parked = WORKER_PROG.with(|c| c.get() == (self as *const OpProgress));
        if parked {
            self.busy_workers.fetch_sub(1, AO::AcqRel);
        }
        ParkGuard { prog: self, parked }
    }

    /// True once pause was requested and every registered worker has parked at a checkpoint.
    pub fn is_paused_settled(&self) -> bool {
        self.paused.load(AO::Acquire) && self.busy_workers.load(AO::Acquire) == 0
    }

    /// Called between chunks / items: waits while paused, fails once the operation (or just this
    /// item) is cancelled.
    pub fn checkpoint(&self) -> io::Result<()> {
        if self.paused.load(AO::Acquire) && !self.cancelled() && !self.this_item_skipped() {
            let _parked = self.park_worker();
            while self.paused.load(AO::Acquire) && !self.cancelled() && !self.this_item_skipped() {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        if self.cancelled() || self.this_item_skipped() {
            return Err(cancelled_error());
        }
        Ok(())
    }
}

fn file_label(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Bytes in `path` (a file or a whole folder tree), walked the same way `copy_tree` walks it.
/// Unreadable parts count as 0 (the copy itself will report them); only a cancel is an error.
pub fn tree_bytes(path: &Path, prog: &OpProgress) -> io::Result<u64> {
    fn walk(path: &Path, depth: usize, prog: &OpProgress) -> io::Result<u64> {
        prog.checkpoint()?;
        let Ok(md) = fs::metadata(path) else { return Ok(0) };
        if !md.is_dir() {
            return Ok(md.len());
        }
        if depth > 128 {
            return Ok(0);
        }
        let Ok(rd) = fs::read_dir(path) else { return Ok(0) };
        let mut sum = 0u64;
        for item in rd.flatten() {
            sum += walk(&item.path(), depth + 1, prog)?;
        }
        Ok(sum)
    }
    walk(path, 0, prog)
}

/// Files up to this size go through `fs::copy` (the OS copy routine: keeps every attribute and is
/// fastest); bigger ones are copied in chunks so the progress dialog can follow them and a
/// pause/cancel takes effect within a moment.
const FAST_COPY_LIMIT: u64 = 8 * 1024 * 1024;
const COPY_CHUNK: usize = 4 * 1024 * 1024;

fn copy_file(from: &Path, to: &Path, prog: &OpProgress) -> io::Result<()> {
    prog.checkpoint()?;
    let md = fs::metadata(from)?;
    if md.len() <= FAST_COPY_LIMIT {
        fs::copy(from, to)?;
        prog.add_done(md.len());
        return Ok(());
    }
    let mut src = fs::File::open(from)?;
    let mut dst = fs::File::create(to)?;
    let mut buf = vec![0u8; COPY_CHUNK.min(md.len() as usize).max(64 * 1024)];
    loop {
        prog.checkpoint()?;
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        dst.write_all(&buf[..n])?;
        prog.add_done(n as u64);
    }
    if let Ok(t) = md.modified() {
        let _ = dst.set_modified(t);
    }
    drop(dst);
    let _ = fs::set_permissions(to, md.permissions());
    Ok(())
}

/// Recursive copy into `destination` (always a temp folder, so partial results are never visible).
/// The depth limit turns a junction/symlink loop into an error instead of endless recursion.
fn copy_tree(source: &Path, destination: &Path, depth: usize, prog: &OpProgress) -> io::Result<()> {
    prog.checkpoint()?;
    if depth > 128 {
        return Err(io::Error::other("folders are nested too deeply (possible link loop)"));
    }
    fs::create_dir_all(destination)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        let (from, to) = (item.path(), destination.join(item.file_name()));
        if from.is_dir() {
            copy_tree(&from, &to, depth + 1, prog)?;
        } else {
            prog.set_current(&item.file_name().to_string_lossy());
            copy_file(&from, &to, prog)?;
        }
    }
    Ok(())
}

/// Copies to a temporary name next to the destination and renames it into place only when the
/// whole copy has succeeded, so the real name never points at a half-written file or folder.
/// Never overwrites: an existing destination is an error (callers move it aside first).
///
/// Reports to (and obeys pause/cancel of) `prog`.
pub fn copy_item_with(source: &Path, destination: &Path, prog: &OpProgress) -> io::Result<()> {
    prog.checkpoint()?;
    if fs::symlink_metadata(destination).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the destination already exists"));
    }
    let is_dir = source.is_dir();
    if is_dir && destination.starts_with(source) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "cannot copy a folder into itself"));
    }
    prog.set_current(&file_label(source));
    let tmp = free_sibling(destination, "part");
    journal_add("part", &tmp, destination);
    let copied = if is_dir {
        copy_tree(source, &tmp, 0, prog)
    } else {
        copy_file(source, &tmp, prog)
    };
    let result = copied.and_then(|_| rename_retry(&tmp, destination));
    if result.is_err() {
        remove_temp(&tmp); // don't leave the partial copy behind
    }
    journal_settle(&tmp);
    result
}

// ---------------------------------------------------------------------------------------------
// System clipboard: Copy/Cut publish the selection as a file list, Paste reads it back, so it
// works with Explorer/Finder/file managers and other apps. Same shape as the app's own
// `clipboard: Option<(Vec<PathBuf>, bool)>` (paths, is_cut).
// ---------------------------------------------------------------------------------------------

/// Windows marks a cut with this format (DROPEFFECT_MOVE = 2); no format means copy.
#[cfg(windows)]
const WIN_DROP_EFFECT: &str = "Preferred DropEffect";

/// `canonicalize` yields `\\?\C:\...` on Windows, which many apps can't paste; drop the prefix.
#[cfg(windows)]
fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p.to_path_buf(),
    }
}

/// Publishes the items on the system clipboard (with the "cut" marker if `cut`). Nothing is copied
/// or moved here; whichever app pastes does that. macOS has no native file cut, so there a cut
/// is published as a plain copy (the source stays in place, nothing can be lost).
#[cfg(windows)]
pub fn set_clipboard(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    use clipboard_rs::{Clipboard, ClipboardContent, ClipboardContext};
    let files = paths
        .iter()
        .map(|p| fs::canonicalize(p).map(|c| strip_verbatim(&c).to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<String>>>()?;
    // The text copy exists so egui sees a non-empty clipboard and emits Event::Paste on Ctrl+V;
    // file managers ignore it and use the file list.
    let mut content = vec![ClipboardContent::Files(files.clone()), ClipboardContent::Text(files.join("\n"))];
    if cut {
        #[cfg(windows)]
        content.push(ClipboardContent::Other(WIN_DROP_EFFECT.into(), 2u32.to_le_bytes().to_vec()));
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let mut list = String::from("cut");
            for f in &files {
                if let Ok(u) = url::Url::from_file_path(f) {
                    list.push('\n');
                    list.push_str(u.as_str());
                }
            }
            content.push(ClipboardContent::Other(GNOME_FILES.into(), list.into_bytes()));
            content.push(ClipboardContent::Other(KDE_CUT.into(), b"1".to_vec()));
        }
    }
    let ctx = ClipboardContext::new().map_err(|e| io::Error::other(e.to_string()))?;
    ctx.set(content).map_err(|e| io::Error::other(e.to_string()))
}

/// The files on the system clipboard (from this app or any other) and whether they were cut.
/// `None` if the clipboard holds something else, or only items that no longer exist (which also
/// covers a finished cut-and-paste, since the sources are gone by then).
#[cfg(windows)]
pub fn get_clipboard() -> Option<(Vec<PathBuf>, bool)> {
    use clipboard_rs::{Clipboard, ClipboardContext};
    let ctx = ClipboardContext::new().ok()?;
    let paths: Vec<PathBuf> = ctx
        .get_files()
        .ok()?
        .into_iter()
        .filter_map(|s| {
            if s.starts_with("file://") {
                url::Url::parse(&s).ok()?.to_file_path().ok()
            } else {
                Some(PathBuf::from(s))
            }
        })
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .collect();
    if paths.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let cut = match ctx.get_buffer(WIN_DROP_EFFECT) {
        Ok(b) if b.len() >= 4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & 2 != 0,
        _ => false,
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let cut = ctx.get_buffer(GNOME_FILES).map(|b| b.starts_with(b"cut")).unwrap_or(false)
        || ctx.get_buffer(KDE_CUT).map(|b| b.starts_with(b"1")).unwrap_or(false);
    #[cfg(target_os = "macos")]
    let cut = false;
    Some((paths, cut))
}

/// Rename when possible (atomic on one drive); copy + delete only when the rename failed because
/// the destination is on another drive. Any other failure (item in use, access denied, ...) is
/// reported as is, without half-moving anything. Never replaces an existing destination.
///
/// Reports to (and obeys pause/cancel of) `prog`. A rename adds no bytes; when the move has to become
/// a copy, its size is added to the total only then.
///
/// `Ok(Some(e))`: the item is complete at the destination, but the source could not be removed
/// afterwards (`e`). The caller must keep the destination: it is the only complete copy.
pub fn move_item_with(source: &Path, destination: &Path, prog: &OpProgress) -> io::Result<Option<io::Error>> {
    if fs::symlink_metadata(destination).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the destination already exists"));
    }
    prog.checkpoint()?;
    prog.set_current(&file_label(source));
    match rename_no_replace(source, destination) {
        Ok(()) => Ok(None),
        Err(e) if is_cross_device(&e) => {
            let bytes = tree_bytes(source, prog)?;
            prog.add_total(bytes);
            copy_item_with(source, destination, prog)?; // source stays untouched until this fully succeeded
            Ok(remove_existing(source).err())
        }
        Err(e) => Err(e),
    }
}

/// Opens a terminal window in `dir` (Windows Terminal if installed, else the classic console).
pub fn open_terminal(dir: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if Command::new("wt.exe").arg("-d").arg(dir).spawn().is_ok() {
            return Ok(());
        }
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        return Command::new("cmd.exe")
            .current_dir(dir)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for term in ["kgx", "gnome-terminal", "konsole", "xfce4-terminal", "alacritty", "xterm"] {
            if Command::new(term).current_dir(dir).spawn().is_ok() {
                return Ok(());
            }
        }
        return Err(io::Error::new(io::ErrorKind::NotFound, "no terminal emulator found"));
    }
}

/// Shows the Windows "How do you want to open this?" dialog for `path`.
#[cfg(windows)]
pub(crate) fn open_with_app(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    std::process::Command::new("rundll32.exe")
        .arg("shell32.dll,OpenAs_RunDLL")
        .arg(dunce::simplified(path)) // strip a \\?\ prefix, which the dialog doesn't like
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
}

pub fn find_peazip() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(p) = std::env::var_os(var) {
                let c = PathBuf::from(p).join("PeaZip").join("peazip.exe");
                if c.is_file() {
                    return Some(c);
                }
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("PATH")
            .and_then(|paths| std::env::split_paths(&paths).map(|d| d.join("peazip")).find(|c| c.is_file()))
    }
}

pub fn open_with_peazip(exe: &Path, path: &Path) -> io::Result<()> {
    let mut c = Command::new(exe);
    c.arg(if path.is_dir() { "-ext2browsepath" } else { "-ext2browse" });
    c.arg(path).spawn().map(|_| ())
}

pub fn add_to_peazip(exe: &Path, path: &Path) -> io::Result<()> {
    Command::new(exe).arg("-add2archive").arg(path).spawn().map(|_| ())
}

#[derive(Default, Clone)]
pub struct FolderStats {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
}

/// Iterative walk (no recursion depth issues); `cancelled` lets the Properties dialog abort it.
pub fn folder_stats(root: &Path, cancelled: &dyn Fn() -> bool) -> FolderStats {
    let mut stats = FolderStats::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancelled() {
            break;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for item in rd.flatten() {
            let Ok(ft) = item.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stats.folders += 1;
                stack.push(item.path());
            } else {
                stats.files += 1;
                stats.bytes += item.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    stats
}

// ---------------------------------------------------------------------------------------------
// ZIP archives: compress / extract with the tools the operating system ships (no zip library),
// and "open a .zip like a folder" by unpacking it into a private cache that the UI presents
// under the zip's own path (C:\data\photos.zip\2024\...).
//
//   Windows  tar.exe (bsdtar, part of Windows 10+), PowerShell Compress-Archive/Expand-Archive
//   macOS    ditto (the engine behind Finder's "Compress" and double-click extraction)
//   Linux    zip / unzip, then bsdtar, then 7z, whichever is installed
// ---------------------------------------------------------------------------------------------

const OK0: &[i32] = &[0];
/// unzip exits with 1 for "finished, with warnings".
#[cfg(all(unix, not(target_os = "macos")))]
const OK01: &[i32] = &[0, 1];

const NO_ZIP_TOOL: &str = if cfg!(windows) {
    "no archive tool found (tar.exe or PowerShell is required)"
} else if cfg!(target_os = "macos") {
    "the system tool \"ditto\" was not found"
} else {
    "no archive tool found; install \"zip\" and \"unzip\" (or bsdtar / 7-Zip)"
};

/// The endings of the archives that can be opened like a folder and extracted, longest first so that
/// ".tar.gz" wins over ".gz". `Compress` still only makes zips.
const ARCHIVE_ENDINGS: [&str; 13] = [
    ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tgz", ".tbz2", ".tbz", ".txz", ".tzst", ".tar", ".zip", ".7z", ".rar",
];

/// The archive ending of `p`'s name (".tar.gz", ".zip", ...), if it has one.
fn archive_ending(p: &Path) -> Option<&'static str> {
    let name = p.file_name()?.to_str()?.to_ascii_lowercase();
    ARCHIVE_ENDINGS.iter().copied().find(|e| name.len() > e.len() && name.ends_with(e))
}

/// An archive we can unpack: zip, tar (also gzip / bzip2 / xz / zstd compressed), 7z or rar.
pub fn has_archive_ext(p: &Path) -> bool {
    archive_ending(p).is_some()
}

/// The archive's name without its ending ("photos.tar.gz" -> "photos"): what its extracted folder is called.
pub fn archive_stem(p: &Path) -> OsString {
    let name = p.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    match (name.to_str(), archive_ending(p)) {
        (Some(n), Some(e)) => OsString::from(&n[..n.len() - e.len()]),
        _ => p.file_stem().map(|s| s.to_os_string()).unwrap_or(name),
    }
}

fn archive_kind(p: &Path) -> ArchiveKind {
    match archive_ending(p) {
        Some(".zip") => ArchiveKind::Zip,
        Some(".7z") | Some(".rar") => ArchiveKind::Other,
        _ => ArchiveKind::Tar,
    }
}

/// Which tools can unpack an archive.
#[derive(PartialEq)]
enum ArchiveKind {
    Zip,
    /// A tar, possibly compressed: any tar program handles it.
    Tar,
    /// 7z or rar: only bsdtar (libarchive) and 7-Zip.
    Other,
}

fn tool(program: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console window flashing up
    }
    c
}

/// Runs a tool to completion. `ErrorKind::NotFound` means the program is not installed (the caller
/// then tries the next candidate); any other error carries the tool's own message.
/// Reads the total uncompressed byte size from a ZIP archive's Central Directory (ZIP32 & ZIP64).
/// Reads only the directory trailer at the end of the file, so even multi-GB archives take < 1 ms.
fn zip_uncompressed_total(zip: &Path) -> Option<u64> {
    use std::io::{Seek, SeekFrom};
    const EOCD_SIG: u32 = 0x0605_4b50;
    const ZIP64_LOC_SIG: u32 = 0x0706_4b50;
    const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
    const CD_HEADER_SIG: u32 = 0x0201_4b50;
    const MAX_CD_BYTES: u64 = 64 * 1024 * 1024;

    let mut f = fs::File::open(zip).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 22 {
        return None;
    }

    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - tail_len as u64;
    f.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail).ok()?;

    let u16_le = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_le = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
    let u64_le = |b: &[u8], o: usize| {
        u64::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7]])
    };

    // Scan backwards for EOCD whose comment length lands right at EOF.
    let mut eocd_rel = None;
    for i in (0..=tail_len - 22).rev() {
        if u32_le(&tail, i) == EOCD_SIG {
            let comment_len = u16_le(&tail, i + 20) as usize;
            if i + 22 + comment_len == tail_len {
                eocd_rel = Some(i);
                break;
            }
        }
    }
    let eocd_rel = eocd_rel?;
    let eocd_abs = tail_start + eocd_rel as u64;
    let mut cd_size = u32_le(&tail, eocd_rel + 12) as u64;
    let mut cd_offset = u32_le(&tail, eocd_rel + 16) as u64;

    // ZIP64 End of Central Directory Locator sits 20 bytes before EOCD.
    if (cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF) && eocd_abs >= 20 {
        f.seek(SeekFrom::Start(eocd_abs - 20)).ok()?;
        let mut loc = [0u8; 20];
        f.read_exact(&mut loc).ok()?;
        if u32_le(&loc, 0) == ZIP64_LOC_SIG {
            let z64_off = u64_le(&loc, 8);
            if z64_off + 56 <= file_len {
                f.seek(SeekFrom::Start(z64_off)).ok()?;
                let mut z64 = [0u8; 56];
                f.read_exact(&mut z64).ok()?;
                if u32_le(&z64, 0) == ZIP64_EOCD_SIG {
                    cd_size = u64_le(&z64, 40);
                    cd_offset = u64_le(&z64, 48);
                }
            }
        }
    }

    if cd_size == 0 || cd_size > MAX_CD_BYTES || cd_offset.checked_add(cd_size)? > file_len {
        return None;
    }

    f.seek(SeekFrom::Start(cd_offset)).ok()?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).ok()?;

    let mut pos = 0usize;
    let mut total = 0u64;
    while pos + 46 <= cd.len() {
        if u32_le(&cd, pos) != CD_HEADER_SIG {
            break;
        }
        let mut uncomp = u32_le(&cd, pos + 24) as u64;
        let name_len = u16_le(&cd, pos + 28) as usize;
        let extra_len = u16_le(&cd, pos + 30) as usize;
        let comment_len = u16_le(&cd, pos + 32) as usize;
        let extra_start = pos + 46 + name_len;
        let next = extra_start.checked_add(extra_len)?.checked_add(comment_len)?;
        if next > cd.len() {
            break;
        }
        if uncomp == 0xFFFF_FFFF {
            let mut ep = extra_start;
            let extra_end = extra_start + extra_len;
            while ep + 4 <= extra_end {
                let hid = u16_le(&cd, ep);
                let hsz = u16_le(&cd, ep + 2) as usize;
                let data = ep + 4;
                if data + hsz > extra_end {
                    break;
                }
                if hid == 0x0001 && hsz >= 8 {
                    uncomp = u64_le(&cd, data);
                    break;
                }
                ep = data + hsz;
            }
        }
        total = total.saturating_add(uncomp);
        pos = next;
    }
    (total > 0).then_some(total)
}

/// Parses total uncompressed bytes from `bsdtar -tvf` / GNU `tar -tvf` listing output.
fn parse_tar_list_bytes(stdout: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(stdout);
    let mut total = 0u64;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('d') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let _mode = parts.next()?;
        let col1 = parts.next()?;
        // GNU tar: `-rw-r--r-- user/group 12345 ...` (size at col 2)
        // bsdtar:  `-rw-rw-r-- 0 user group 12345 ...` (size at col 4)
        let size_str = if col1.contains('/') {
            parts.next()
        } else {
            let _owner = parts.next();
            let _group = parts.next();
            parts.next()
        };
        if let Some(sz) = size_str.and_then(|s| s.parse::<u64>().ok()) {
            total = total.saturating_add(sz);
        }
    }
    (total > 0).then_some(total)
}

/// Measures total uncompressed bytes of any supported archive (`.zip`, `.7z`, `.rar`, `.tar.*`).
/// Uses the fast pure-Rust ZIP Central Directory reader for `.zip`, and falls back to `bsdtar -tvf`
/// / `tar -tvf` for other formats (cancellable via `prog`).
fn archive_uncompressed_total(archive: &Path, prog: &OpProgress) -> io::Result<Option<u64>> {
    if archive_kind(archive) == ArchiveKind::Zip {
        if let Some(total) = zip_uncompressed_total(archive) {
            return Ok(Some(total));
        }
    }
    let mut candidates: Vec<Command> = Vec::new();
    #[cfg(windows)]
    {
        let mut c = tool(system_tar());
        c.arg("-tvf").arg(archive);
        candidates.push(c);
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = tool("tar");
        c.arg("-tvf").arg(archive);
        candidates.push(c);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut c = tool("bsdtar");
        c.arg("-tvf").arg(archive);
        candidates.push(c);
        if archive_kind(archive) == ArchiveKind::Tar {
            let mut c = tool("tar");
            c.arg("-tvf").arg(archive);
            candidates.push(c);
        }
    }
    for mut cmd in candidates {
        match output_cancellable(&mut cmd, prog, None) {
            Ok(out) if out.status.success() => return Ok(parse_tar_list_bytes(&out.stdout)),
            Err(e) if is_cancelled(&e) => return Err(e),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return Ok(None),
        }
    }
    Ok(None)
}
/// Sums the bytes written so far under `dir`, stopping early if `budget` elapses so polling never
/// slows down extraction on archives with tens of thousands of tiny files.
fn extracted_bytes_so_far(dir: &Path, budget: Duration) -> Option<u64> {
    let start = Instant::now();
    let mut sum = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0u32;
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for entry in rd.flatten() {
            seen += 1;
            if seen.is_multiple_of(128) && start.elapsed() >= budget {
                return None;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                if let Ok(md) = entry.metadata() {
                    sum = sum.saturating_add(md.len());
                }
            }
        }
    }
    Some(sum)
}

fn run_tool(
    mut cmd: Command,
    ok_codes: &[i32],
    prog: Option<&OpProgress>,
    watch_dir: Option<(&Path, u64, u64)>,
) -> io::Result<()> {
    let out = match prog {
        None => cmd.output()?,
        Some(p) => output_cancellable(&mut cmd, p, watch_dir)?,
    };
    if out.status.success() || out.status.code().is_some_and(|c| ok_codes.contains(&c)) {
        return Ok(());
    }
    let raw = if out.stderr.iter().any(|b| !b.is_ascii_whitespace()) { &out.stderr } else { &out.stdout };
    let text = String::from_utf8_lossy(raw).into_owned();
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).take(3).collect();
    Err(io::Error::other(if lines.is_empty() {
        format!("the ZIP tool failed ({})", out.status)
    } else {
        lines.join(" ")
    }))
}

/// `Command::output` that stops early: when the operation is cancelled the tool is killed and the
/// error that follows is the "cancelled" one (see `is_cancelled`).
/// When `watch_dir` is `Some((dir, base_done, expected_bytes))`, periodically updates
/// `prog.done_bytes` with the bytes written under `dir` so the ops dialog shows live percentage progress.
fn output_cancellable(
    cmd: &mut Command,
    prog: &OpProgress,
    watch_dir: Option<(&Path, u64, u64)>,
) -> io::Result<std::process::Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    // A tool may print a line per file: its pipes are emptied while we wait, or it would block.
    fn drain(r: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        })
    }
    let (out, err) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let mut last_poll = Instant::now();
    let mut poll_too_slow = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if prog.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(cancelled_error());
        }
        if !poll_too_slow {
            if let Some((dir, base_done, expected)) = watch_dir {
                if last_poll.elapsed() >= Duration::from_millis(150) {
                    last_poll = Instant::now();
                    match extracted_bytes_so_far(dir, Duration::from_millis(25)) {
                        Some(written) => {
                            let capped = written.min(expected);
                            prog.done_bytes
                                .store(base_done.saturating_add(capped), std::sync::atomic::Ordering::Relaxed);
                        }
                        None => poll_too_slow = true,
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Ok(std::process::Output { status, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}

fn run_first_available(
    tools: Vec<(Command, &'static [i32])>,
    prog: Option<&OpProgress>,
    watch_dir: Option<(&Path, u64, u64)>,
) -> io::Result<()> {
    for (cmd, ok) in tools {
        match run_tool(cmd, ok, prog, watch_dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            done => return done,
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, NO_ZIP_TOOL))
}

/// A name that is safe to hand to a command line tool (a leading "-" would be read as an option).
fn arg_safe(name: &OsStr) -> OsString {
    if name.to_string_lossy().starts_with('-') {
        let mut s = OsString::from("./");
        s.push(name);
        s
    } else {
        name.to_os_string()
    }
}

#[cfg(windows)]
fn system_tar() -> PathBuf {
    // Full path on purpose: a "tar" from Git/MSYS earlier in PATH cannot write zip files.
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("tar.exe")
}

#[cfg(windows)]
fn ps_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "''"))
}

#[allow(unused_variables, unused_mut)]
fn compress_tools(parent: &Path, items: &[PathBuf], names: &[OsString], out: &Path) -> Vec<(Command, &'static [i32])> {
    let mut tools: Vec<(Command, &'static [i32])> = Vec::new();
    #[cfg(windows)]
    {
        let mut c = tool(system_tar());
        c.arg("-a").arg("-c").arg("-f").arg(out).arg("-C").arg(parent).args(names);
        tools.push((c, OK0));
        let list = items.iter().map(|p| ps_quote(p)).collect::<Vec<_>>().join(",");
        let mut c = tool("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"]).arg(format!(
            "$ErrorActionPreference='Stop'; Compress-Archive -LiteralPath {list} -DestinationPath {}",
            ps_quote(out)
        ));
        tools.push((c, OK0));
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = tool("ditto");
        c.args(["-c", "-k", "--sequesterRsrc", "--keepParent"]).args(items).arg(out);
        tools.push((c, OK0));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut c = tool("zip");
        c.current_dir(parent).args(["-r", "-q", "-y"]).arg(out).args(names);
        tools.push((c, OK0));
        let mut c = tool("bsdtar");
        c.arg("-a").arg("-c").arg("-f").arg(out).arg("-C").arg(parent).args(names);
        tools.push((c, OK0));
        for sevenzip in ["7z", "7zz"] {
            let mut c = tool(sevenzip);
            c.current_dir(parent).args(["a", "-tzip", "-bd", "-y"]).arg(out).args(names);
            tools.push((c, OK0));
        }
    }
    tools
}

#[allow(unused_variables, unused_mut)]
fn extract_tools(archive: &Path, dest: &Path) -> Vec<(Command, &'static [i32])> {
    let mut tools: Vec<(Command, &'static [i32])> = Vec::new();
    let kind = archive_kind(archive);
    #[cfg(windows)]
    {
        // bsdtar reads all of them (zip, tar.*, 7z, rar).
        let mut c = tool(system_tar());
        c.arg("-x").arg("-f").arg(archive).arg("-C").arg(dest);
        tools.push((c, OK0));
        if kind == ArchiveKind::Zip {
            let mut c = tool("powershell.exe");
            c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command"]).arg(format!(
                "$ErrorActionPreference='Stop'; Expand-Archive -LiteralPath {} -DestinationPath {}",
                ps_quote(archive),
                ps_quote(dest)
            ));
            tools.push((c, OK0));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if kind == ArchiveKind::Zip {
            let mut c = tool("ditto");
            c.arg("-x").arg("-k").arg(archive).arg(dest);
            tools.push((c, OK0));
        } else {
            // macOS's own tar is bsdtar.
            let mut c = tool("tar");
            c.arg("-x").arg("-f").arg(archive).arg("-C").arg(dest);
            tools.push((c, OK0));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // A tool that can't read the format fails with an error of its own, which ends the search:
        // so only tools that can read this kind are listed.
        if kind == ArchiveKind::Zip {
            let mut c = tool("unzip");
            c.arg("-q").arg(archive).arg("-d").arg(dest);
            tools.push((c, OK01));
        }
        let mut c = tool("bsdtar");
        c.arg("-x").arg("-f").arg(archive).arg("-C").arg(dest);
        tools.push((c, OK0));
        if kind == ArchiveKind::Tar {
            let mut c = tool("tar"); // GNU tar picks the compression itself
            c.arg("-x").arg("-f").arg(archive).arg("-C").arg(dest);
            tools.push((c, OK0));
        }
        for sevenzip in ["7z", "7zz"] {
            let mut o = OsString::from("-o");
            o.push(dest);
            let mut c = tool(sevenzip);
            c.args(["x", "-y", "-bd"]).arg(o).arg(archive);
            tools.push((c, OK0));
        }
    }
    tools
}

/// Hidden temporary name next to `dest` that still ends in ".zip" (the tools pick the format and
/// refuse to write from the extension).
fn zip_temp(dest: &Path) -> PathBuf {
    let mut s = free_sibling(dest, "part").into_os_string();
    s.push(".zip");
    PathBuf::from(s)
}

/// Zips `items` (all in one folder) into the new file `dest`. The archive is built under a temporary
/// name and renamed into place when finished, so `dest` never holds a half-written zip.
/// Never overwrites: an existing `dest` is an error.
pub fn compress_items(items: &[PathBuf], dest: &Path, prog: Option<&OpProgress>) -> io::Result<()> {
    let invalid = |m: &str| io::Error::new(io::ErrorKind::InvalidInput, m.to_owned());
    let parent = items.first().and_then(|p| p.parent()).ok_or_else(|| invalid("nothing to compress"))?;
    let mut names = Vec::with_capacity(items.len());
    for p in items {
        if p.parent() != Some(parent) {
            return Err(invalid("the items are not all in the same folder"));
        }
        names.push(arg_safe(p.file_name().ok_or_else(|| invalid("an item has no name"))?));
    }
    if fs::symlink_metadata(dest).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the destination already exists"));
    }
    let tmp = zip_temp(dest);
    journal_add("part", &tmp, dest);
    let result = run_first_available(compress_tools(parent, items, &names, &tmp), prog, None).and_then(|_| {
        if tmp.is_file() {
            rename_retry(&tmp, dest)
        } else {
            Err(io::Error::other("the ZIP tool did not create an archive"))
        }
    });
    if result.is_err() {
        remove_temp(&tmp); // don't leave the partial archive behind
    }
    journal_settle(&tmp);
    result
}

/// Unpacks `zip` into the new folder `dest` (same temp-then-rename safety as `compress_items`).
/// Never merges into or overwrites an existing `dest`.
pub fn extract_zip(zip: &Path, dest: &Path, prog: Option<&OpProgress>) -> io::Result<()> {
    if fs::symlink_metadata(dest).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the destination already exists"));
    }
    let tmp = free_sibling(dest, "part");
    journal_add("part", &tmp, dest);
    if let Err(e) = fs::create_dir(&tmp) {
        journal_settle(&tmp);
        return Err(e);
    }
    let watch = if let Some(p) = prog {
        let already_known = p.total_bytes.load(AO::Relaxed) > 0;
        let expected = if already_known {
            None
        } else {
            p.preparing.store(true, AO::Relaxed);
            let measured = archive_uncompressed_total(zip, p);
            p.preparing.store(false, AO::Relaxed);
            match measured {
                Ok(v) => v,
                Err(e) => {
                    remove_temp(&tmp);
                    journal_settle(&tmp);
                    return Err(e);
                }
            }
        };
        expected.map(|exp| {
            let base_done = p.done_bytes.load(AO::Relaxed);
            p.total_bytes.store(exp, AO::Relaxed);
            (tmp.as_path(), base_done, exp)
        })
    } else {
        None
    };
    let result = run_first_available(extract_tools(zip, &tmp), prog, watch).and_then(|_| {
        if let (Some(p), Some((_, base_done, expected))) = (prog, watch) {
            p.done_bytes
                .store(base_done.saturating_add(expected), std::sync::atomic::Ordering::Relaxed);
        }
        rename_retry(&tmp, dest)
    });
    if result.is_err() {
        remove_temp(&tmp);
    }
    journal_settle(&tmp);
    result
}

/// Unpacks `zip` into a hidden staging folder inside `target` and returns its path.
/// The caller moves the contents out (asking about clashes) and then calls `discard_staging`.
/// Crash safety is the same as `extract_zip`: the folder is journaled as a `part` temp.
pub fn extract_zip_staged(zip: &Path, target: &Path, prog: Option<&OpProgress>) -> io::Result<PathBuf> {
    let stem = archive_stem(zip);
    let dest = target.join(stem); // never created; only gives the temp its `.<name>.part-<pid>-<n>` shape
    let tmp = free_sibling(&dest, "part");
    journal_add("part", &tmp, &dest);
    if let Err(e) = fs::create_dir(&tmp) {
        journal_settle(&tmp);
        return Err(e);
    }
    let watch = if let Some(p) = prog {
        let already_known = p.total_bytes.load(AO::Relaxed) > 0;
        let expected = if already_known {
            None
        } else {
            p.preparing.store(true, AO::Relaxed);
            let measured = archive_uncompressed_total(zip, p);
            p.preparing.store(false, AO::Relaxed);
            match measured {
                Ok(v) => v,
                Err(e) => {
                    remove_temp(&tmp);
                    journal_settle(&tmp);
                    return Err(e);
                }
            }
        };
        expected.map(|exp| {
            let base_done = p.done_bytes.load(AO::Relaxed);
            p.total_bytes.store(exp, AO::Relaxed);
            (tmp.as_path(), base_done, exp)
        })
    } else {
        None
    };
    if let Err(e) = run_first_available(extract_tools(zip, &tmp), prog, watch) {
        remove_temp(&tmp);
        journal_settle(&tmp);
        return Err(e);
    }
    if let (Some(p), Some((_, base_done, expected))) = (prog, watch) {
        p.done_bytes
            .store(base_done.saturating_add(expected), std::sync::atomic::Ordering::Relaxed);
    }
    Ok(tmp)
}

/// Removes a staging folder (whatever is left in it) and strikes it from the journal.
pub fn discard_staging(tmp: &Path) {
    remove_temp(tmp);
    journal_settle(tmp);
}

// ---------------------------------------------------------------------------------------------
// Journal of temporary items, so that a crash or kill can be cleaned up on the next start (see the
// table at the top of this file).
// ---------------------------------------------------------------------------------------------

const JOURNAL_PREFIX: &str = "FileFly-journal-";

struct Journal {
    /// Opened lazily on the first temp item; the exclusive lock on it lives exactly as long as this
    /// process, which is how a later start can tell a dead run from a running one.
    file: Option<fs::File>,
    path: Option<PathBuf>,
    /// Temp items that exist (or may exist) right now.
    pending: Vec<PathBuf>,
}

static JOURNAL: Mutex<Journal> = Mutex::new(Journal { file: None, path: None, pending: Vec::new() });

fn journal() -> MutexGuard<'static, Journal> {
    lock(&JOURNAL)
}

fn line_safe(p: &Path) -> Option<&str> {
    p.to_str().filter(|s| !s.contains(['\t', '\n', '\r']))
}

/// Records `tmp` (about to be created) and the final path it is meant for. Best effort: when the
/// journal can't be written the operation itself still runs, it just isn't crash-cleaned.
fn journal_add(tag: &str, tmp: &Path, dest: &Path) {
    let (Some(t), Some(d)) = (line_safe(tmp), line_safe(dest)) else { return };
    let mut j = journal();
    if j.file.is_none() {
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("{JOURNAL_PREFIX}{}-{stamp}.log", std::process::id()));
        let Ok(f) = fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path) else { return };
        if f.try_lock().is_err() {
            let _ = fs::remove_file(&path);
            return;
        }
        j.file = Some(f);
        j.path = Some(path);
    }
    let Some(f) = j.file.as_mut() else { return };
    if f.write_all(format!("+\t{tag}\t{t}\t{d}\n").as_bytes()).is_ok() {
        j.pending.push(tmp.to_path_buf());
    }
}

/// Strikes `tmp` out of the journal, but only when it is really gone from the disk.
fn journal_settle(tmp: &Path) {
    if fs::symlink_metadata(tmp).is_ok() {
        return;
    }
    let mut j = journal();
    let Some(i) = j.pending.iter().position(|p| p == tmp) else { return };
    j.pending.swap_remove(i);
    if let (Some(t), Some(f)) = (line_safe(tmp), j.file.as_mut()) {
        let _ = f.write_all(format!("-\t{t}\n").as_bytes());
    }
}

/// Waits (at most `limit`) until every temp item is gone again: cancelled operations remove theirs
/// as they stop. Whatever is left is cleaned up by the next start, through the journal.
pub fn wait_for_temps(limit: Duration) {
    let end = std::time::Instant::now() + limit;
    while !journal().pending.is_empty() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Called on a clean exit: the journal is deleted when nothing is pending. If the window is closed
/// in the middle of a copy, it stays so that the next start removes the half-written item.
pub fn finish_journal() {
    let mut j = journal();
    if !j.pending.is_empty() {
        return;
    }
    drop(j.file.take()); // (release the handle before deleting the file)
    if let Some(path) = j.path.take() {
        let _ = fs::remove_file(path);
    }
}

/// Splits a hidden temp name `.<name>.<tag>-<pid>-<n>[.zip]` (the shape `free_sibling` makes) into (tag, pid).
fn temp_shape(name: &str) -> Option<(&str, u32)> {
    let name = name.strip_prefix('.')?;
    let name = name.strip_suffix(".zip").unwrap_or(name);
    let (_, tail) = name.rsplit_once('.')?;
    let (tag, rest) = tail.split_once('-')?;
    let (pid, n) = rest.split_once('-')?;
    if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((tag, pid.parse().ok()?))
}

fn is_our_temp(path: &Path, tag: &str, pid: u32) -> bool {
    path.file_name().and_then(|n| n.to_str()).and_then(temp_shape).is_some_and(|(t, p)| t == tag && p == pid)
}

/// A half-written copy/extract/compress of any run. Indexer and watcher ignore these: the finished
/// item arrives through its final rename.
pub fn is_part_name(name: &OsStr) -> bool {
    name.to_str().and_then(temp_shape).is_some_and(|(tag, _)| tag == "part")
}

/// True if `p` is a part item or lies inside one.
pub fn is_in_part_item(p: &Path) -> bool {
    p.components().any(|c| is_part_name(c.as_os_str()))
}

/// Returns true when the entry is dealt with (cleaned, or nothing there, or not ours to touch).
fn clean_leftover(tag: &str, tmp: &Path, dest: &Path, pid: u32) -> bool {
    if !is_our_temp(tmp, tag, pid) || fs::symlink_metadata(tmp).is_err() {
        return true;
    }
    match tag {
        "part" => remove_existing(tmp).is_ok(),
        "replaced" => {
            if fs::symlink_metadata(dest).is_err() {
                rename_no_replace(tmp, dest).is_ok() // the paste never completed: the original goes back
            } else {
                remove_existing(tmp).is_ok() // the replacement is in place: the old one is garbage
            }
        }
        _ => true,
    }
}

/// Cleans up what crashed or killed runs left behind. Blocking (can take a while for big copies):
/// call it from a worker thread at startup.
pub fn sweep_leftover_temps() {
    use std::io::Seek;
    let Ok(rd) = fs::read_dir(std::env::temp_dir()) else { return };
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(JOURNAL_PREFIX).and_then(|r| r.strip_suffix(".log")) else { continue };
        let Some(pid) = rest.split('-').next().and_then(|p| p.parse::<u32>().ok()) else { continue };
        let path = item.path();
        let Ok(mut f) = fs::OpenOptions::new().read(true).write(true).open(&path) else { continue };
        if f.try_lock().is_err() {
            continue; // locked: that run is still alive (our own journal lands here too)
        }
        let mut text = String::new();
        if f.read_to_string(&mut text).is_err() {
            continue;
        }

        let mut open: Vec<(String, String, String)> = Vec::new();
        for line in text.lines() {
            let mut c = line.split('\t');
            match (c.next(), c.next(), c.next(), c.next()) {
                (Some("+"), Some(tag), Some(tmp), Some(dest)) => open.push((tag.into(), tmp.into(), dest.into())),
                (Some("-"), Some(tmp), None, None) => open.retain(|e| e.1 != tmp),
                _ => {}
            }
        }
        let failed: Vec<_> = open
            .into_iter()
            .filter(|(tag, tmp, dest)| !clean_leftover(tag, Path::new(tmp), Path::new(dest), pid))
            .collect();
        if failed.is_empty() {
            drop(f); // release the handle before deleting on Windows
            let _ = fs::remove_file(&path);
        } else {
            // (e.g. the item is still locked by antivirus) keep just those for the next start
            let keep: String = failed.iter().map(|(a, b, c)| format!("+\t{a}\t{b}\t{c}\n")).collect();
            if f.seek(io::SeekFrom::Start(0)).is_ok() && f.set_len(0).is_ok() {
                let _ = f.write_all(keep.as_bytes());
            }
            drop(f);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Browsing a zip like a folder. The archive is unpacked once into a per-process cache folder; tabs
// navigate in that real folder, while everything the user sees (address bar, breadcrumbs, tab
// title, "Up") is translated back to "<zip path>\inner\folder" by `display_path`.
// ---------------------------------------------------------------------------------------------

struct Mount {
    /// The zip file (canonical path; may itself live inside another mount's cache folder).
    zip: PathBuf,
    /// Where it was unpacked.
    root: PathBuf,
    /// Size and modification time of the zip when it was unpacked; a changed zip is unpacked anew.
    len: u64,
    modified: Option<SystemTime>,
}

static MOUNTS: Mutex<Vec<Mount>> = Mutex::new(Vec::new());
static MOUNT_SEQ: AtomicU64 = AtomicU64::new(0);
const CACHE_PREFIX: &str = "FileFly-archives-";

fn mounts() -> MutexGuard<'static, Vec<Mount>> {
    lock(&MOUNTS)
}

/// Held (exclusively locked) for as long as this process lives; see `sweep_old_archive_caches`.
static CACHE_LOCK: Mutex<Option<fs::File>> = Mutex::new(None);
const CACHE_LOCK_NAME: &str = ".in-use";

fn hold_cache_lock() {
    let mut g = lock(&CACHE_LOCK);
    if g.is_none() {
        if let Ok(f) = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(cache_root().join(CACHE_LOCK_NAME)) {
            if f.try_lock().is_ok() {
                *g = Some(f);
            }
        }
    }
}

fn cache_root() -> PathBuf {
    std::env::temp_dir().join(format!("{CACHE_PREFIX}{}", std::process::id()))
}

fn join_rel(base: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() { base.to_path_buf() } else { base.join(rel) }
}

/// The unpacked folder of `zip` if it was unpacked before and the zip has not changed since.
fn fresh_mount_root(zip: &Path) -> Option<PathBuf> {
    let md = fs::metadata(zip).ok()?;
    let modified = md.modified().ok();
    let ms = mounts();
    let found = ms
        .iter()
        .rev()
        .find(|m| m.zip == zip && m.len == md.len() && m.modified == modified && m.root.is_dir())
        .map(|m| m.root.clone());
    found
}

pub enum ArchivePath {
    /// A normal path (possibly translated into an already unpacked archive).
    Real(PathBuf),
    /// The path points into (or at) a zip that still has to be unpacked with `mount_archive`;
    /// `rel` is the part inside the zip.
    Extract { zip: PathBuf, rel: PathBuf },
}

/// The first zip *file* on the way down `path` and the remainder of the path after it.
fn find_zip_in(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let comps: Vec<_> = path.components().collect();
    let mut prefix = PathBuf::new();
    for (i, c) in comps.iter().enumerate() {
        prefix.push(c.as_os_str());
        if has_archive_ext(&prefix) && prefix.is_file() {
            let rel: PathBuf = comps[i + 1..].iter().collect();
            return Some((prefix, rel));
        }
    }
    None
}

/// Turns a path that may run through zip files ("C:\a\b.zip\docs") into a real one. Archives that
/// are not unpacked yet are reported instead of being unpacked here (unpacking takes a while).
pub fn resolve_archive_path(path: &Path) -> ArchivePath {
    let mut path = path.to_path_buf();
    for _ in 0..8 {
        // (zips inside zips: after one translation the new path may run through another zip)
        let Some((prefix, rel)) = find_zip_in(&path) else {
            return ArchivePath::Real(path);
        };
        let zip = dunce::canonicalize(&prefix).unwrap_or(prefix);
        match fresh_mount_root(&zip) {
            Some(root) => path = join_rel(&root, &rel),
            None => return ArchivePath::Extract { zip, rel },
        }
    }
    ArchivePath::Real(path)
}

/// True if `path` lies inside the temporary unpacked copy of a zip.
pub fn is_archive_path(path: &Path) -> bool {
    archive_of(path).is_some()
}

/// Unpacks `zip` (or reuses the unpacking from earlier) and returns the folder it was unpacked to.
/// Blocking: call it from a worker thread. Passes `prog` through so unpacking can report percentage
/// progress and be cancelled cleanly.
pub fn mount_archive(zip: &Path, prog: Option<&OpProgress>) -> io::Result<PathBuf> {
    if let Some(root) = fresh_mount_root(zip) {
        return Ok(root);
    }
    let md = fs::metadata(zip)?;
    let base = cache_root().join(MOUNT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_string());
    fs::create_dir_all(&base)?;
    hold_cache_lock();
    // Canonical, so it compares equal to what the folder tabs get from `canonicalize` (8.3 names on
    // Windows, /var -> /private/var on macOS).
    let base = dunce::canonicalize(&base)?;
    let stem = archive_stem(zip);
    let root = base.join(stem);
    if let Err(e) = extract_zip(zip, &root, prog) {
        let _ = remove_existing(&base);
        return Err(e);
    }
    mounts().push(Mount { zip: zip.to_path_buf(), root: root.clone(), len: md.len(), modified: md.modified().ok() });
    Ok(root)
}

/// The path the user should see for `real`: inside an unpacked archive that is
/// "<zip path>\<inner path>", anywhere else the path itself.
pub fn display_path(real: &Path) -> PathBuf {
    let ms = mounts();
    if ms.is_empty() {
        return real.to_path_buf();
    }
    let mut p = real.to_path_buf();
    for _ in 0..8 {
        let Some(m) = ms.iter().filter(|m| p.starts_with(&m.root)).max_by_key(|m| m.root.as_os_str().len()) else {
            break;
        };
        let rel = p.strip_prefix(&m.root).map(Path::to_path_buf).unwrap_or_default();
        p = join_rel(&m.zip, &rel);
    }
    p
}

/// The zip file whose unpacked contents `path` is part of, if any.
pub fn archive_of(path: &Path) -> Option<PathBuf> {
    let ms = mounts();
    let found = ms
        .iter()
        .filter(|m| path.starts_with(&m.root))
        .max_by_key(|m| m.root.as_os_str().len())
        .map(|m| m.zip.clone());
    found
}

/// A real folder next to the outermost zip that `real` is inside of (`real` itself when it is not
/// inside an archive). Used for what has to be written to disk: sessions, "Extract all".
pub fn folder_outside(real: &Path) -> PathBuf {
    if archive_of(real).is_none() {
        return real.to_path_buf();
    }
    let mut p = display_path(real);
    while !p.is_dir() {
        match p.parent() {
            Some(q) => p = q.to_path_buf(),
            None => break,
        }
    }
    p
}

/// Deletes everything unpacked by this process (called on exit).
pub fn remove_archive_cache() {
    drop(lock(&CACHE_LOCK).take());
    let _ = remove_existing(&cache_root());
}

/// Only matches `FileFly-archives-<pid>` where `<pid>` is a plain base-10 process id.
fn archive_cache_pid(name: &OsStr) -> Option<u32> {
    let rest = name.to_str()?.strip_prefix(CACHE_PREFIX)?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn sweep_archive_caches_in(root: &Path, ours: &Path) {
    let Ok(rd) = fs::read_dir(root) else { return };
    for item in rd.flatten() {
        if archive_cache_pid(&item.file_name()).is_none() || item.path() == ours {
            continue;
        }
        let dir = item.path();
        let Ok(md) = fs::symlink_metadata(&dir) else { continue };
        if !md.is_dir() || is_link(&md) {
            continue;
        }
        let stale = match fs::OpenOptions::new().read(true).write(true).open(dir.join(CACHE_LOCK_NAME)) {
            Ok(lock) => lock.try_lock().is_ok(), // (dropped at the end of this arm's scope: before the delete below)
            Err(_) => md
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(7 * 24 * 3600)),
        };
        if stale {
            let _ = remove_existing(&dir);
        }
    }
}

/// Removes caches that a crashed or killed instance left in the temp folder. A cache whose `.in-use`
/// lock can be taken belongs to a dead run and goes right away; one that is still locked belongs to
/// another running FileFly window and is left alone. Caches without a lock file (from older
/// versions) are only removed once they are a week old.
pub fn sweep_old_archive_caches() {
    sweep_archive_caches_in(&std::env::temp_dir(), &cache_root());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fileflytest-fsops-{name}-{}", std::process::id()));
        let _ = remove_existing(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn remove_existing_deletes_dir_with_readonly_file() {
        let base = test_dir("ro");
        let sub = base.join("folder");
        fs::create_dir_all(&sub).unwrap();
        let file = sub.join("locked.txt");
        fs::write(&file, b"hello").unwrap();
        let mut perm = fs::metadata(&file).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&file, perm).unwrap();

        remove_existing(&sub).unwrap();
        assert!(!occupied(&sub));
        let _ = remove_existing(&base);
    }

    #[test]
    fn rename_no_replace_refuses_existing_destination() {
        let base = test_dir("noreplace");
        let src = base.join("src.txt");
        let dst = base.join("dst.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&dst, b"existing").unwrap();

        let err = rename_no_replace(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dst).unwrap(), b"existing");
        assert_eq!(fs::read(&src).unwrap(), b"new");

        let dst2 = base.join("free.txt");
        rename_no_replace(&src, &dst2).unwrap();
        assert_eq!(fs::read(&dst2).unwrap(), b"new");
        let _ = remove_existing(&base);
    }

    #[test]
    fn sweep_archive_caches_ignores_non_pid_names_and_locked_caches() {
        let base = test_dir("cache");
        let dead = base.join(format!("{CACHE_PREFIX}424242"));
        let alive = base.join(format!("{CACHE_PREFIX}434343"));
        let ours = base.join(format!("{CACHE_PREFIX}444444"));
        let similar = base.join(format!("{CACHE_PREFIX}backup"));
        for d in [&dead, &alive, &ours, &similar] {
            fs::create_dir_all(d).unwrap();
        }
        // Dead cache: unlocked .in-use file -> swept.
        fs::write(dead.join(CACHE_LOCK_NAME), b"").unwrap();
        // Alive cache: exclusively locked .in-use file -> kept.
        let alive_lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(alive.join(CACHE_LOCK_NAME))
            .unwrap();
        alive_lock.try_lock().unwrap();
        // Similar non-PID folder (even with an unlocked .in-use file!) -> never touched.
        fs::write(similar.join(CACHE_LOCK_NAME), b"").unwrap();
        // Current process cache -> never touched.
        fs::write(ours.join(CACHE_LOCK_NAME), b"").unwrap();

        sweep_archive_caches_in(&base, &ours);

        assert!(!occupied(&dead));
        assert!(occupied(&alive));
        assert!(occupied(&ours));
        assert!(occupied(&similar));

        drop(alive_lock);
        let _ = remove_existing(&base);
    }

    #[test]
    fn temp_shape_and_is_our_temp_require_exact_tag_and_pid() {
        assert!(is_our_temp(Path::new(".report.pdf.part-1234-0"), "part", 1234));
        assert!(is_our_temp(Path::new(".archive.zip.part-1234-2.zip"), "part", 1234));
        assert!(is_our_temp(Path::new(".notes.replaced-1234-0"), "replaced", 1234));
        assert!(!is_our_temp(Path::new(".report.pdf.part-9999-0"), "part", 1234));
        assert!(!is_our_temp(Path::new(".report.pdf.kept-1234-0"), "part", 1234));
        assert!(!is_our_temp(Path::new("report.pdf.part-1234-0"), "part", 1234));
        assert!(!is_our_temp(Path::new(".report.pdf.part-1234-abc"), "part", 1234));
    }

    #[test]
    fn zip_uncompressed_total_reads_central_directory_sum() {
        let base = test_dir("zip-cd");
        let zip_path = base.join("sample.zip");
        // Build a minimal valid ZIP Central Directory + EOCD for two entries (1000 + 2500 bytes).
        let mut buf: Vec<u8> = Vec::new();
        let cd_offset = buf.len() as u32;
        for (name, size) in [(b"a.txt".as_slice(), 1000u32), (b"dir/b.bin".as_slice(), 2500u32)] {
            buf.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // CD signature
            buf.extend_from_slice(&[0u8; 20]); // versions/flags/method/time/crc/comp_size
            buf.extend_from_slice(&size.to_le_bytes()); // uncompressed size at +24
            buf.extend_from_slice(&(name.len() as u16).to_le_bytes()); // name_len at +28
            buf.extend_from_slice(&0u16.to_le_bytes()); // extra_len at +30
            buf.extend_from_slice(&0u16.to_le_bytes()); // comment_len at +32
            buf.extend_from_slice(&[0u8; 12]); // disk/attrs/local_header_off
            buf.extend_from_slice(name);
        }
        let cd_size = buf.len() as u32 - cd_offset;
        buf.extend_from_slice(&0x0605_4b50u32.to_le_bytes()); // EOCD signature
        buf.extend_from_slice(&[0u8; 8]); // disks + entry counts
        buf.extend_from_slice(&cd_size.to_le_bytes()); // cd_size at +12
        buf.extend_from_slice(&cd_offset.to_le_bytes()); // cd_offset at +16
        buf.extend_from_slice(&0u16.to_le_bytes()); // comment_len at +20
        fs::write(&zip_path, &buf).unwrap();

        assert_eq!(zip_uncompressed_total(&zip_path), Some(3500));

        // Truncated/corrupt file returns None safely.
        let bad_path = base.join("bad.zip");
        fs::write(&bad_path, b"not a zip").unwrap();
        assert_eq!(zip_uncompressed_total(&bad_path), None);

        let _ = remove_existing(&base);
    }
}
