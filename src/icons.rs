use eframe::egui::{self, vec2, Color32, Pos2, Rect, Ui};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
#[cfg(not(target_os = "linux"))]
use file_icon_provider::get_file_icon;
use crate::data::Entry;

//Consts for Worker thread metrics and icon size
const ICON_SIZE: u16 = 32;
const THREADS: usize = 4;
const MAX_SLOTS: usize = 1024;
const UPLOADS_PER_FRAME: usize = 32;
const KEEP_FRAMES: u64 = 120;
const MAX_RETRIES: u8 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(500);

/// Extensions whose icon depends on the individual file, not just the type.
#[cfg(windows)]
const PER_FILE_EXTS: &[&str] = &["exe", "lnk", "ico", "url", "msi", "scr", "cur"];
#[cfg(not(windows))]
const PER_FILE_EXTS: &[&str] = &["desktop", "appimage", "ico"];

/// Folders that get their own platform icon instead of the shared generic folder icon:
/// the well-known user folders (Documents, Downloads, ...), folders pinned to Quick access
/// and drive roots / mount points.
#[derive(Default)]
struct Special {
    folders: HashSet<PathBuf>,
    drives: HashSet<PathBuf>,
    /// Folders the user gave an `.ico` of their own (normalised folder path -> icon file).
    custom: HashMap<PathBuf, PathBuf>,
}

fn special() -> &'static RwLock<Special> {
    static S: OnceLock<RwLock<Special>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(Special::default()))
}

/// Windows paths are case-insensitive; compare them lower-cased there.
fn norm(p: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.to_string_lossy().to_lowercase())
    } else {
        p.to_path_buf()
    }
}

/// Replaces the set of well-known / pinned folders that show their own system icon.
#[cfg(windows)]
pub fn set_special_folders<I: IntoIterator<Item = PathBuf>>(paths: I) {
    if let Ok(mut s) = special().write() {
        s.folders = paths.into_iter().map(|p| norm(&p)).collect();
    }
}

/// Replaces the set of drive roots / mount points that show their own system icon.
#[cfg(windows)]
pub fn set_special_drives<I: IntoIterator<Item = PathBuf>>(paths: I) {
    if let Ok(mut s) = special().write() {
        s.drives = paths.into_iter().map(|p| norm(&p)).collect();
    }
}

/// Replaces the folders that show an icon chosen by the user (folder -> `.ico` file).
pub fn set_custom_folder_icons<I: IntoIterator<Item = (PathBuf, PathBuf)>>(map: I) {
    if let Ok(mut s) = special().write() {
        s.custom = map.into_iter().map(|(k, v)| (norm(&k), v)).collect();
    }
}

/// The `.ico` the user chose for this folder, if any.
pub fn custom_icon_of(path: &Path) -> Option<PathBuf> {
    let s = special().read().ok()?;
    if s.custom.is_empty() {
        return None;
    }
    s.custom.get(&norm(path)).cloned()
}

fn is_special_dir(path: &Path) -> bool {
    if path.parent().is_none() {
        return true; // drive root (C:\, \\server\share\, /)
    }
    match special().read() {
        Ok(s) => {
            if s.folders.is_empty() && s.drives.is_empty() {
                return false;
            }
            let k = norm(path);
            s.folders.contains(&k) || s.drives.contains(&k)
        }
        Err(_) => false,
    }
}

/// Cache key for a platform icon: one per extension, one per path for per-file icons like .exe on
/// Windows, and one per path for special folders (Documents, drives, pinned folders).
pub fn make_icon_key(is_dir: bool, ext: Option<&str>, path: &Path) -> String {
    if is_dir {
        // A user-chosen icon wins; the key names the .ico itself, so folders sharing one share a texture.
        if let Some(ico) = custom_icon_of(path) {
            return format!("ico:{}", ico.to_string_lossy());
        }
        return if is_special_dir(path) { path.to_string_lossy().into_owned() } else { "<dir>".into() };
    }
    match ext {
        Some(e) if PER_FILE_EXTS.contains(&e) => path.to_string_lossy().into_owned(),
        Some(e) => format!(".{e}"),
        None => "<file>".into(),
    }
}

/// What a worker loads an icon from.
enum Source {
    Path(PathBuf),
    /// The system Recycle Bin / trash can, empty or full.
    RecycleBin { full: bool },
    GenericFolder,
}

struct Job {
    key: String,
    src: Source,
}

struct Done {
    key: String,
    img: Option<egui::ColorImage>,
}

/// `closed` lives inside the mutex: set outside it, the flag could flip between a worker's check
/// and its `wait`, and the wake-up would be lost.
struct QueueState {
    jobs: VecDeque<Job>,
    closed: bool,
}

struct Queue {
    state: Mutex<QueueState>,
    cv: Condvar,
}

struct Slot {
    tex: Option<egui::TextureHandle>, // None = platform has no icon, use built-in
    last_used: u64,
    failed: u8,
    retry_at: Instant,
}

pub struct IconCache {
    ctx: egui::Context,
    queue: Arc<Queue>,
    rx: mpsc::Receiver<Done>,
    slots: HashMap<String, Slot>,
    pending: HashSet<String>, // queued or in flight
    frame: u64,
}

/// Decodes an `.ico` file directly (largest image, scaled to the icon size).
fn load_ico_file(path: &Path) -> Option<egui::ColorImage> {
    let img = image::open(path).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let s = ICON_SIZE as u32;
    let img = if w != s || h != s {
        image::imageops::resize(&img, s, s, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    Some(egui::ColorImage::from_rgba_unmultiplied([s as usize, s as usize], img.as_raw()))
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    fn theme() -> &'static str {
        static T: OnceLock<String> = OnceLock::new();
        T.get_or_init(|| freedesktop_icons::default_theme_gtk().unwrap_or_else(|| "hicolor".into()))
    }

    fn find(names: &[String]) -> Option<PathBuf> {
        for t in [theme(), "Adwaita", "hicolor"] {
            for n in names {
                if let Some(p) = freedesktop_icons::lookup(n)
                    .with_size(ICON_SIZE)
                    .with_theme(t)
                    .with_cache()
                    .find()
                {
                    return Some(p);
                }
            }
        }
        None
    }

    fn rasterize_svg(path: &Path) -> Option<egui::ColorImage> {
        use resvg::{tiny_skia, usvg};
        let data = std::fs::read(path).ok()?;
        let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).ok()?;
        let s = ICON_SIZE as u32;
        let mut pm = tiny_skia::Pixmap::new(s, s)?;
        let sz = tree.size();
        let t = tiny_skia::Transform::from_scale(s as f32 / sz.width(), s as f32 / sz.height());
        resvg::render(&tree, t, &mut pm.as_mut());
        Some(egui::ColorImage::from_rgba_premultiplied([s as usize; 2], pm.data()))
    }

    fn load_image_file(p: &Path) -> Option<egui::ColorImage> {
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
            rasterize_svg(p)
        } else {
            load_ico_file(p) // image::open + resize works for png too
        }
    }

    pub fn load(path: &Path) -> Option<egui::ColorImage> {
        let names: Vec<String> = if path.is_dir() {
            vec!["inode-directory".into(), "folder".into()]
        } else {
            let mime = mime_guess::from_path(path).first()?;
            let full = format!("{}-{}", mime.type_(), mime.subtype()); // text/plain -> text-plain
            let generic = format!("{}-x-generic", mime.type_());       // text-x-generic
            vec![full, generic, "application-x-generic".into(), "text-x-generic".into()]
        };
        load_image_file(&find(&names)?)
    }

    /// Icon by theme name(s), e.g. `user-trash`.
    pub fn load_named(names: &[String]) -> Option<egui::ColorImage> {
        load_image_file(&find(names)?)
    }
}

fn load_icon(path: &Path) -> Option<egui::ColorImage> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ico")) {
        if let Some(img) = load_ico_file(path) {
            return Some(img);
        }
    }

    #[cfg(target_os = "linux")]
    {
        return linux::load(path);
    }

    #[cfg(not(target_os = "linux"))]
    {
        let icon = match get_file_icon(path, ICON_SIZE) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("icon load failed for {}: {e:?}", path.display());
                return None;
            }
        };
        if icon.width == 0 || icon.height == 0 {
            return None;
        }
        Some(egui::ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.pixels,
        ))
    }
}

// ---------------------------------------------------------------------------------------------
// Recycle Bin / trash can
// ---------------------------------------------------------------------------------------------

const BIN_EMPTY: &str = "<bin:empty>";
const BIN_FULL: &str = "<bin:full>";

/// Whether the bin holds anything, which decides the icon. Written by `refresh_recycle_bin_state`
/// on a background thread; the UI thread only ever reads this flag.
static BIN_IS_FULL: AtomicBool = AtomicBool::new(false);

/// Re-reads on a background thread whether the bin is empty. Called at startup and whenever the
/// window gains focus (see `icons_begin_frame`); call it as well after the app trashes, restores,
/// purges or empties something.
pub fn refresh_recycle_bin_state(ctx: &egui::Context) {
    // Queries run one after another, so the last one to start also stores the last answer.
    static SERIAL: Mutex<()> = Mutex::new(());
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(full) = bin_is_full() {
            if BIN_IS_FULL.swap(full, Ordering::Relaxed) != full {
                crate::app::Explorer::wake_windows(&ctx, std::time::Duration::ZERO);
            }
        }
    });
}

#[cfg(windows)]
fn bin_is_full() -> Option<bool> {
    win_bin::is_full()
}

/// Only the home trash; the per-volume trash folders are ignored.
#[cfg(target_os = "linux")]
fn bin_is_full() -> Option<bool> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(std::fs::read_dir(base.join("Trash/files")).ok()?.next().is_some())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn bin_is_full() -> Option<bool> {
    None
}

fn load_bin_icon(full: bool) -> Option<egui::ColorImage> {
    #[cfg(windows)]
    {
        return win_bin::icon(full);
    }
    #[cfg(target_os = "linux")]
    {
        let names: Vec<String> = if full {
            vec!["user-trash-full".into(), "user-trash".into()]
        } else {
            vec!["user-trash".into()]
        };
        return linux::load_named(&names);
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = full;
        None
    }
}

fn load_job(src: &Source) -> Option<egui::ColorImage> {
    match src {
        Source::Path(p) => load_icon(p),
        Source::RecycleBin { full } => load_bin_icon(*full),
        #[cfg(windows)]
        Source::GenericFolder => win_bin::stock_icon(win_bin::SIID_FOLDER),
        #[cfg(target_os = "linux")]
        Source::GenericFolder => linux::load_named(&["inode-directory".into(), "folder".into()]),
        #[cfg(not(any(windows, target_os = "linux")))]
        Source::GenericFolder => None,
    }
}

#[cfg(windows)]
mod win_bin {
    //! Raw Win32 declarations
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::null_mut;

    type Handle = *mut c_void;

    pub const SIID_FOLDER: i32 = 3;
    const SIID_RECYCLER: i32 = 31;
    const SIID_RECYCLERFULL: i32 = 32;
    const SHGSI_ICON: u32 = 0x100;
    const SHGSI_LARGEICON: u32 = 0x0;
    const MAX_PATH: usize = 260;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;

    #[repr(C)]
    struct StockIconInfo {
        cb_size: u32,
        h_icon: Handle,
        sys_image_index: i32,
        icon: i32,
        path: [u16; MAX_PATH],
    }

    /// `SHQUERYRBINFO` is declared with 1-byte packing in shellapi.h.
    #[repr(C, packed(1))]
    struct QueryRbInfo {
        cb_size: u32,
        size: i64,
        num_items: i64,
    }

    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: Handle,
        hbm_color: Handle,
    }

    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bit_count: u16,
        compression: u32,
        size_image: u32,
        x_pels_per_meter: i32,
        y_pels_per_meter: i32,
        clr_used: u32,
        clr_important: u32,
    }

    #[repr(C)]
    struct BitmapInfo {
        header: BitmapInfoHeader,
        colors: [u32; 1],
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetStockIconInfo(siid: i32, flags: u32, info: *mut StockIconInfo) -> i32;
        fn SHQueryRecycleBinW(root: *const u16, info: *mut QueryRbInfo) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetIconInfo(icon: Handle, info: *mut IconInfo) -> i32;
        fn DestroyIcon(icon: Handle) -> i32;
        fn GetDC(hwnd: Handle) -> Handle;
        fn ReleaseDC(hwnd: Handle, hdc: Handle) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetObjectW(obj: Handle, len: i32, out: *mut c_void) -> i32;
        fn GetDIBits(
            hdc: Handle,
            bitmap: Handle,
            start: u32,
            lines: u32,
            bits: *mut c_void,
            info: *mut BitmapInfo,
            usage: u32,
        ) -> i32;
        fn DeleteObject(obj: Handle) -> i32;
    }

    /// Item count of all bins together (can touch every drive, hence never on the UI thread).
    pub fn is_full() -> Option<bool> {
        let mut info = QueryRbInfo { cb_size: size_of::<QueryRbInfo>() as u32, size: 0, num_items: 0 };
        let hr = unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) };
        if hr < 0 {
            return None;
        }
        let n = info.num_items; // copied out: the struct is packed
        Some(n > 0)
    }

    /// A shell stock icon by `SHSTOCKICONID`, in the system's large icon size.
    pub fn stock_icon(id: i32) -> Option<egui::ColorImage> {
        let mut sii = StockIconInfo {
            cb_size: size_of::<StockIconInfo>() as u32,
            h_icon: null_mut(),
            sys_image_index: 0,
            icon: 0,
            path: [0; MAX_PATH],
        };
        unsafe {
            if SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_LARGEICON, &mut sii) < 0 || sii.h_icon.is_null() {
                return None;
            }
            let img = hicon_to_image(sii.h_icon);
            DestroyIcon(sii.h_icon);
            img
        }
    }

    /// The shell's stock Recycle Bin icon, in the system's large icon size.
    pub fn icon(full: bool) -> Option<egui::ColorImage> {
        stock_icon(if full { SIID_RECYCLERFULL } else { SIID_RECYCLER })
    }

    fn hicon_to_image(hicon: Handle) -> Option<egui::ColorImage> {
        unsafe {
            let mut ii = IconInfo { f_icon: 0, x_hotspot: 0, y_hotspot: 0, hbm_mask: null_mut(), hbm_color: null_mut() };
            if GetIconInfo(hicon, &mut ii) == 0 {
                return None;
            }
            let img = bitmap_to_image(ii.hbm_color);
            for bmp in [ii.hbm_color, ii.hbm_mask] {
                if !bmp.is_null() {
                    DeleteObject(bmp);
                }
            }
            img
        }
    }

    /// Reads a 32-bit colour bitmap with an alpha channel. Anything without alpha gives `None`
    /// (the caller then shows the built-in icon).
    fn bitmap_to_image(hbm: Handle) -> Option<egui::ColorImage> {
        if hbm.is_null() {
            return None;
        }
        unsafe {
            let mut bm = Bitmap {
                bm_type: 0,
                bm_width: 0,
                bm_height: 0,
                bm_width_bytes: 0,
                bm_planes: 0,
                bm_bits_pixel: 0,
                bm_bits: null_mut(),
            };
            if GetObjectW(hbm, size_of::<Bitmap>() as i32, &mut bm as *mut Bitmap as *mut c_void) == 0
                || bm.bm_width <= 0
                || bm.bm_height <= 0
            {
                return None;
            }
            let (w, h) = (bm.bm_width, bm.bm_height);
            let mut bmi = BitmapInfo {
                header: BitmapInfoHeader {
                    size: size_of::<BitmapInfoHeader>() as u32,
                    width: w,
                    height: -h, // top-down
                    planes: 1,
                    bit_count: 32,
                    compression: BI_RGB,
                    size_image: 0,
                    x_pels_per_meter: 0,
                    y_pels_per_meter: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
            let mut px = vec![0u8; w as usize * h as usize * 4];
            let hdc = GetDC(null_mut());
            let lines = GetDIBits(hdc, hbm, 0, h as u32, px.as_mut_ptr().cast(), &mut bmi, DIB_RGB_COLORS);
            ReleaseDC(null_mut(), hdc);
            if lines == 0 {
                return None;
            }
            for p in px.chunks_exact_mut(4) {
                p.swap(0, 2); // BGRA -> RGBA
            }
            if px.chunks_exact(4).all(|p| p[3] == 0) {
                return None;
            }
            Some(egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px))
        }
    }
}

impl IconCache {
    pub fn new(ctx: &egui::Context) -> Self {
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState { jobs: VecDeque::new(), closed: false }),
            cv: Condvar::new(),
        });
        let (tx, rx) = mpsc::channel();

        for i in 0..THREADS {
            let (q, tx, ctx) = (queue.clone(), tx.clone(), ctx.clone());
            std::thread::Builder::new()
                .name(format!("icon-worker-{i}"))
                .spawn(move || loop {
                    let job = {
                        let mut g = q.state.lock().unwrap();
                        loop {
                            if g.closed {
                                return;
                            }
                            if let Some(j) = g.jobs.pop_front() {
                                break j;
                            }
                            g = q.cv.wait(g).unwrap();
                        }
                    };
                    // A panicking shell extension must neither kill the worker nor leave the key pending forever.
                    let img = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load_job(&job.src))) {
                        Ok(img) => img,
                        Err(_) => {
                            eprintln!("icon load panicked for {}", job.key);
                            None
                        }
                    };
                    if tx.send(Done { key: job.key, img }).is_err() {
                        return;
                    }
                    // Every window repaints and turns finished icons into textures (`icons_pump`). By id: from a
                    // worker thread a bare `request_repaint` would reach whichever window is mid-pass.
                    crate::app::Explorer::wake_windows(&ctx, std::time::Duration::ZERO);
                })
                .expect("spawn icon worker");
        }

        refresh_recycle_bin_state(ctx);
        Self { ctx: ctx.clone(), queue, rx, slots: HashMap::new(), pending: HashSet::new(), frame: 0 }
    }

    /// Call once at the top of every host frame.
    pub fn begin_frame(&mut self) {
        // Drop jobs that haven't started: whatever is still visible re-queues itself this frame.
        {
            let mut st = self.queue.state.lock().unwrap();
            for j in st.jobs.drain(..) {
                self.pending.remove(&j.key);
            }
        }

        self.pump();
    }

    /// Turns finished icons into textures, a few at a time. Cheap when nothing is waiting: every window pass
    /// calls it (see `icons_pump`), so an icon shows as soon as its worker is done.
    pub fn pump(&mut self) {
        self.frame += 1;
        let mut retry_due = false;
        let mut drained = false;
        for _ in 0..UPLOADS_PER_FRAME {
            let Ok(d) = self.rx.try_recv() else {
                drained = true;
                break;
            };
            self.pending.remove(&d.key);
            let prev = self.slots.get(&d.key).map_or(0, |s| s.failed);
            let (tex, failed) = match d.img {
                Some(img) => (Some(self.ctx.load_texture(format!("icon:{}", d.key), img, egui::TextureOptions::LINEAR)), 0),
                None => {
                    let f = prev.saturating_add(1);
                    if f < MAX_RETRIES {
                        retry_due = true;
                    }
                    (None, f)
                }
            };
            self.slots.insert(
                d.key,
                Slot { tex, last_used: self.frame, failed, retry_at: Instant::now() + RETRY_DELAY },
            );
        }
        if !drained {
            crate::app::Explorer::wake_windows(&self.ctx, Duration::ZERO); // more results may be waiting
        } else if retry_due {
            crate::app::Explorer::wake_windows(&self.ctx, RETRY_DELAY);
        }
        self.evict();
    }

    fn evict(&mut self) {
        if self.slots.len() > MAX_SLOTS {
            let cutoff = self.frame.saturating_sub(KEEP_FRAMES);
            self.slots.retain(|_, s| s.last_used >= cutoff); // dropping the handle frees the texture
        }
    }

    /// The cached texture for `key`, or `None` while it is still being loaded on a worker (it is
    /// queued here) or if the platform has no icon for it.
    pub fn get(&mut self, key: &str, path: &Path) -> Option<egui::TextureHandle> {
        if let Some(slot) = self.slots.get_mut(key) {
            slot.last_used = self.frame;
            if slot.tex.is_some() || slot.failed >= MAX_RETRIES || Instant::now() < slot.retry_at {
                return slot.tex.clone();
            }
            // failed earlier and a retry is due: fall through and queue it again (slot stays, so the counter survives)
        }
        if self.pending.insert(key.to_owned()) {
            let src = if let Some(ico) = key.strip_prefix("ico:") {
                // custom folder icons load the .ico instead of the folder itself
                Source::Path(PathBuf::from(ico))
            } else if key == BIN_EMPTY || key == BIN_FULL {
                Source::RecycleBin { full: key == BIN_FULL }
            } else if key == "<dir>" {
                Source::GenericFolder
            } else {
                Source::Path(path.to_owned())
            };
            self.queue.state.lock().unwrap().jobs.push_back(Job { key: key.to_owned(), src });
            self.queue.cv.notify_one();
        }
        None
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        self.queue.state.lock().unwrap().closed = true;
        self.queue.cv.notify_all();
    }
}

thread_local! {
    static ICON_CACHE: RefCell<Option<IconCache>> = const { RefCell::new(None) };
}

/// Drops the icon cache (textures and worker threads belong to one egui context): called when a window ends
/// and when a new one starts.
pub fn icons_reset() {
    ICON_CACHE.with(|c| *c.borrow_mut() = None);
}

pub fn icons_begin_frame(ctx: &egui::Context) {
    ICON_CACHE.with(|c| c.borrow_mut().get_or_insert_with(|| IconCache::new(ctx)).begin_frame());
}

/// Turns finished icons into textures. Called by every window pass; `icons_begin_frame` (once per host frame)
/// also drops jobs that have not started.
pub fn icons_pump(ctx: &egui::Context) {
    // Something may have been trashed or restored outside the app while it was in the background.
    if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true)))) {
        refresh_recycle_bin_state(ctx);
    }
    ICON_CACHE.with(|c| c.borrow_mut().get_or_insert_with(|| IconCache::new(ctx)).pump());
}

/// Draws the platform icon of `path` (cached under `key`); until it is ready, or if the platform has
/// none, the built-in SVG called `fallback` is drawn instead.
#[allow(clippy::too_many_arguments)]
pub fn draw_path_icon(ui: &Ui, center: Pos2, size: f32, key: &str, path: &Path, fallback: &str, tint: Color32) {
    let ctx = ui.ctx().clone();
    let tex = ICON_CACHE.with(|c| c.borrow_mut().get_or_insert_with(|| IconCache::new(&ctx)).get(key, path));
    match tex {
        Some(tex) => {
            let sized = egui::load::SizedTexture::new(tex.id(), vec2(size, size));
            egui::Image::new(sized)
                .tint(Color32::from_white_alpha(tint.a()))
                .paint_at(ui, Rect::from_center_size(center, vec2(size, size)));
        }
        None => draw_builtin_icon(ui, center, size, fallback, tint),
    }
}

/// Draws the system's Recycle Bin icon (empty or full). The built-in `recycle_bin` SVG stands in
/// until it has loaded, and on platforms without one.
pub fn draw_recycle_bin_icon(ui: &Ui, center: Pos2, size: f32, tint: Color32) {
    let key = if BIN_IS_FULL.load(Ordering::Relaxed) { BIN_FULL } else { BIN_EMPTY };
    draw_path_icon(ui, center, size, key, Path::new(""), "recycle_bin", tint);
}

/// Name of the built-in icon that stands in for an entry until its platform icon has loaded.
pub fn fallback_icon_name(e: &Entry) -> &'static str {
    if e.is_dir {
        "folder"
    } else {
        icon_for_extension(&e.path.extension().and_then(|x| x.to_str()).unwrap_or("").to_lowercase())
    }
}

pub fn draw_system_icon(ui: &Ui, center: Pos2, size: f32, e: &Entry, tint: Color32) {
    draw_path_icon(ui, center, size, &e.icon_key, &e.path, fallback_icon_name(e), tint);
}

/// Built-in SVG icon
pub fn draw_icon(ui: &Ui, center: Pos2, size: f32, name: &str, tint: Color32) {
    // The Recycle Bin has the system's own icon (which changes with the bin's fill state), wherever it is drawn.
    if name == "recycle_bin" {
        draw_recycle_bin_icon(ui, center, size, tint);
    } else {
        draw_builtin_icon(ui, center, size, name, tint);
    }
}

/// An embedded SVG icon, never a system one.
fn draw_builtin_icon(ui: &Ui, center: Pos2, size: f32, name: &str, tint: Color32) {
    egui::Image::new(icon_source(name))
        .tint(tint)
        .paint_at(ui, Rect::from_center_size(center, vec2(size, size)));
}

/// Looks up an embedded SVG by name. Unknown names fall back to the generic file icon.
pub fn icon_source(name: &str) -> egui::ImageSource<'static> {
    match name {
        "window_minimize" => egui::include_image!("../assets/window_minimize.svg"),
        "window_maximize" => egui::include_image!("../assets/window_maximize.svg"),
        "window_restore"  => egui::include_image!("../assets/window_restore.svg"),
        "window_close"    => egui::include_image!("../assets/window_close.svg"),
        "kde_minimize" => egui::include_image!("../assets/kde_minimize.svg"),
        "kde_maximize" => egui::include_image!("../assets/kde_maximize.svg"),
        "kde_restore"  => egui::include_image!("../assets/kde_restore.svg"),
        "kde_close"    => egui::include_image!("../assets/kde_close.svg"),
        "gnome_minimize" => egui::include_image!("../assets/gnome_minimize.svg"),
        "gnome_maximize" => egui::include_image!("../assets/gnome_maximize.svg"),
        "gnome_restore"  => egui::include_image!("../assets/gnome_restore.svg"),
        "gnome_close"    => egui::include_image!("../assets/gnome_close.svg"),
        "app" => egui::include_image!("../assets/app.svg"),
        "archive" => egui::include_image!("../assets/archive.svg"),
        "audio" => egui::include_image!("../assets/audio.svg"),
        "back" => egui::include_image!("../assets/back.svg"),
        "browse" => egui::include_image!("../assets/browse.svg"),
        "check" => egui::include_image!("../assets/check.svg"),
        "chevron_down" => egui::include_image!("../assets/chevron_down.svg"),
        "chevron_right" => egui::include_image!("../assets/chevron_right.svg"),
        "close" => egui::include_image!("../assets/close.svg"),
        "code" => egui::include_image!("../assets/code.svg"),
        "copy" => egui::include_image!("../assets/copy.svg"),
        "cut" => egui::include_image!("../assets/cut.svg"),
        "delete" => egui::include_image!("../assets/delete.svg"),
        "desktop" => egui::include_image!("../assets/desktop.svg"),
        "document" => egui::include_image!("../assets/document.svg"),
        "documents" => egui::include_image!("../assets/documents.svg"),
        "downloads" => egui::include_image!("../assets/downloads.svg"),
        "drive" => egui::include_image!("../assets/drive.svg"),
        "external" => egui::include_image!("../assets/external.svg"),
        "eye" => egui::include_image!("../assets/eye.svg"),
        "file" => egui::include_image!("../assets/file.svg"),
        "folder" => egui::include_image!("../assets/folder.svg"),
        "forward" => egui::include_image!("../assets/forward.svg"),
        "home" => egui::include_image!("../assets/home.svg"),
        "image" => egui::include_image!("../assets/image.svg"),
        "info" => egui::include_image!("../assets/info.svg"),
        "link" => egui::include_image!("../assets/link.svg"),
        "music" => egui::include_image!("../assets/music.svg"),
        "new_folder" => egui::include_image!("../assets/new_folder.svg"),
        "new_tab" => egui::include_image!("../assets/new_tab.svg"),
        "paste" => egui::include_image!("../assets/paste.svg"),
        "pictures" => egui::include_image!("../assets/pictures.svg"),
        "plus" => egui::include_image!("../assets/plus.svg"),
        "recycle_bin" => egui::include_image!("../assets/recycle_bin.svg"),
        "refresh" => egui::include_image!("../assets/refresh.svg"),
        "rename" => egui::include_image!("../assets/rename.svg"),
        "search" => egui::include_image!("../assets/search.svg"),
        "settings" => egui::include_image!("../assets/settings.svg"),
        "sort_ascending" => egui::include_image!("../assets/sort_ascending.svg"),
        "sort_descending" => egui::include_image!("../assets/sort_descending.svg"),
        "up" => egui::include_image!("../assets/up.svg"),
        "whats_new" => egui::include_image!("../assets/whats_new.svg"),
        "video" => egui::include_image!("../assets/video.svg"),
        "videos" => egui::include_image!("../assets/videos.svg"),
        "restore" => egui::include_image!("../assets/restore.svg"),
        "empty_bin" => egui::include_image!("../assets/empty_bin.svg"),
        "git_branch" => egui::include_image!("../assets/git_branch.svg"),
        _ => egui::include_image!("../assets/file.svg"),
    }
}

/// Picks a file-type icon from a lower-case extension.
pub fn icon_for_extension(ext: &str) -> &'static str {
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "ico" | "tif" | "tiff" | "heic" | "avif" => "image",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" | "wma" => "audio",
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv" | "m4v" => "video",
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" => "archive",
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "go" | "html" | "css"
        | "json" | "toml" | "yaml" | "yml" | "xml" | "sh" | "ps1" | "bat" | "cmd" | "sql" | "lua" | "kt" | "php" => "code",
        "txt" | "md" | "pdf" | "doc" | "docx" | "odt" | "rtf" | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "log" => "document",
        "exe" | "msi" | "dll" | "appx" | "lnk" | "com" | "scr" => "app",
        _ => "file",
    }
}