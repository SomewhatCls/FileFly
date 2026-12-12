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
const EVICT_BATCH: usize = 64;
const UPLOADS_PER_FRAME: usize = 32;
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
    /// Shared generic folder icon (`"<dir>"`).
    GenericFolder { fallback_path: PathBuf },
    /// Shared generic file icon (`"<file>"`).
    GenericFile { fallback_path: PathBuf },
    /// Shared per-extension icon (`".txt"`, `".png"`, ...), resolved by extension on Windows/Linux
    /// so an inaccessible or deleted search-result path cannot poison the shared key.
    Extension { ext: String, fallback_path: PathBuf },
}

impl Source {
    fn is_fast(&self) -> bool {
        !matches!(self, Source::Path(_))
    }
}

struct Job {
    key: String,
    src: Source,
    /// Window serials that asked for this key in their latest pass (`0` outside a window).
    owners: Vec<u64>,
}

struct Done {
    key: String,
    img: Option<egui::ColorImage>,
    /// Path attempted when the load ran (only used to avoid poisoning a shared key from one bad path).
    tried_path: Option<PathBuf>,
}

/// `closed` lives inside the mutex: set outside it, the flag could flip between a worker's check
/// and its `wait`, and the wake-up would be lost.
struct QueueState {
    /// Fast/shared jobs (`<dir>`, `<file>`, `.ext`, Recycle Bin): served by a dedicated fast worker
    /// so slow per-file lookups (`.exe`, `.lnk`, ...) can never starve them.
    fast: VecDeque<Job>,
    /// Per-path jobs (`.exe`, `.lnk`, `.ico`, special folders, drives).
    slow: VecDeque<Job>,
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
    failed_path: Option<PathBuf>,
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
        Source::GenericFolder { .. } => win_bin::stock_icon(win_bin::SIID_FOLDER),
        #[cfg(target_os = "linux")]
        Source::GenericFolder { .. } => linux::load_named(&["inode-directory".into(), "folder".into()]),
        #[cfg(not(any(windows, target_os = "linux")))]
        Source::GenericFolder { fallback_path } => {
            (!fallback_path.as_os_str().is_empty()).then(|| load_icon(fallback_path)).flatten()
        }
        #[cfg(windows)]
        Source::GenericFile { .. } => win_bin::ext_icon("file")
            .or_else(|| win_bin::stock_icon(win_bin::SIID_DOCNOASSOC)),
        #[cfg(target_os = "linux")]
        Source::GenericFile { .. } => linux::load_named(&["application-x-generic".into(), "text-x-generic".into()]),
        #[cfg(not(any(windows, target_os = "linux")))]
        Source::GenericFile { fallback_path } => load_icon(fallback_path),
        #[cfg(windows)]
        Source::Extension { ext, .. } => win_bin::ext_icon(&format!("file{ext}"))
            .or_else(|| win_bin::stock_icon(win_bin::SIID_DOCNOASSOC)),
        #[cfg(target_os = "linux")]
        Source::Extension { ext, .. } => linux::load(Path::new(&format!("file{ext}"))),
        #[cfg(not(any(windows, target_os = "linux")))]
        Source::Extension { fallback_path, .. } => load_icon(fallback_path),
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

    pub const SIID_DOCNOASSOC: i32 = 0;
    pub const SIID_FOLDER: i32 = 3;
    const SIID_RECYCLER: i32 = 31;
    const SIID_RECYCLERFULL: i32 = 32;
    const SHGSI_ICON: u32 = 0x100;
    const SHGSI_LARGEICON: u32 = 0x0;
    const SHGFI_ICON: u32 = 0x100;
    const SHGFI_LARGEICON: u32 = 0x0;
    const SHGFI_USEFILEATTRIBUTES: u32 = 0x10;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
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

    #[repr(C)]
    struct ShFileInfoW {
        h_icon: Handle,
        i_icon: i32,
        dw_attributes: u32,
        display_name: [u16; MAX_PATH],
        type_name: [u16; 80],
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

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetStockIconInfo(siid: i32, flags: u32, info: *mut StockIconInfo) -> i32;
        fn SHGetFileInfoW(
            path: *const u16,
            file_attributes: u32,
            info: *mut c_void,
            cb_file_info: u32,
            flags: u32,
        ) -> usize;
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

    /// Initializes STA COM on a worker thread for shell icon calls (`SHGetFileInfoW` / `SHGetStockIconInfo`).
    pub struct ComGuard(bool);

    impl ComGuard {
        pub fn init() -> Self {
            let hr = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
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

    /// The shell's registered file-type icon for a synthetic filename (e.g. `"file.txt"` or `"file"`),
    /// queried purely by extension without touching the filesystem.
    pub fn ext_icon(fake_name: &str) -> Option<egui::ColorImage> {
        let mut wide: Vec<u16> = fake_name.encode_utf16().filter(|&c| c != 0).collect();
        wide.push(0);
        let mut sfi = ShFileInfoW {
            h_icon: null_mut(),
            i_icon: 0,
            dw_attributes: 0,
            display_name: [0; MAX_PATH],
            type_name: [0; 80],
        };
        unsafe {
            let ok = SHGetFileInfoW(
                wide.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut sfi as *mut ShFileInfoW as *mut c_void,
                size_of::<ShFileInfoW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
            );
            if ok == 0 || sfi.h_icon.is_null() {
                return None;
            }
            let img = hicon_to_image(sfi.h_icon);
            DestroyIcon(sfi.h_icon);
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
            let img = bitmap_to_image(ii.hbm_color, ii.hbm_mask);
            for bmp in [ii.hbm_color, ii.hbm_mask] {
                if !bmp.is_null() {
                    DeleteObject(bmp);
                }
            }
            img
        }
    }

    /// Reads an icon's colour bitmap (32-bit RGBA), falling back to its AND-mask when a legacy
    /// icon carries no alpha channel in `hbm_color`.
    fn bitmap_to_image(hbm: Handle, hbm_mask: Handle) -> Option<egui::ColorImage> {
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
            let make_bmi = || BitmapInfo {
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
            let mut bmi = make_bmi();
            let mut px = vec![0u8; w as usize * h as usize * 4];
            let hdc = GetDC(null_mut());
            let lines = GetDIBits(hdc, hbm, 0, h as u32, px.as_mut_ptr().cast(), &mut bmi, DIB_RGB_COLORS);
            if lines == 0 {
                ReleaseDC(null_mut(), hdc);
                return None;
            }
            for p in px.chunks_exact_mut(4) {
                p.swap(0, 2); // BGRA -> RGBA
            }
            if px.chunks_exact(4).all(|p| p[3] == 0) {
                if hbm_mask.is_null() {
                    ReleaseDC(null_mut(), hdc);
                    return None;
                }
                let mut mask_bmi = make_bmi();
                let mut mask_px = vec![0u8; w as usize * h as usize * 4];
                let mlines = GetDIBits(hdc, hbm_mask, 0, h as u32, mask_px.as_mut_ptr().cast(), &mut mask_bmi, DIB_RGB_COLORS);
                ReleaseDC(null_mut(), hdc);
                if mlines == 0 {
                    return None;
                }
                for (p, m) in px.chunks_exact_mut(4).zip(mask_px.chunks_exact(4)) {
                    if m[0] == 0 {
                        p[3] = 255;
                    } else {
                        p.copy_from_slice(&[0, 0, 0, 0]);
                    }
                }
                if px.chunks_exact(4).all(|p| p[3] == 0) {
                    return None;
                }
            } else {
                ReleaseDC(null_mut(), hdc);
            }
            Some(egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px))
        }
    }
}

fn is_pinned_key(key: &str) -> bool {
    matches!(key, "<dir>" | "<file>" | BIN_EMPTY | BIN_FULL)
}

fn is_ext_key(key: &str) -> bool {
    key.starts_with('.') && !key.contains(['/', '\\'])
}

fn is_shared_key(key: &str) -> bool {
    is_pinned_key(key) || is_ext_key(key)
}

fn prune_owner(jobs: &mut VecDeque<Job>, pending: &mut HashSet<String>, owner: u64) {
    jobs.retain_mut(|j| {
        j.owners.retain(|&o| o != owner);
        if j.owners.is_empty() {
            pending.remove(&j.key);
            false
        } else {
            true
        }
    });
}

fn attach_owner(jobs: &mut VecDeque<Job>, key: &str, owner: u64) -> bool {
    for j in jobs.iter_mut() {
        if j.key == key {
            if !j.owners.contains(&owner) {
                j.owners.push(owner);
            }
            return true;
        }
    }
    false
}

impl IconCache {
    pub fn new(ctx: &egui::Context) -> Self {
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState {
                fast: VecDeque::new(),
                slow: VecDeque::new(),
                closed: false,
            }),
            cv: Condvar::new(),
        });
        let (tx, rx) = mpsc::channel();

        for i in 0..THREADS {
            let (q, tx, ctx) = (queue.clone(), tx.clone(), ctx.clone());
            // Worker 0 is reserved for fast/shared icons (`<dir>`, `<file>`, `.ext`, Recycle Bin)
            // so slow per-file lookups (`.exe`, `.lnk`, ...) during a search can never starve them.
            let fast_only = i == 0;
            std::thread::Builder::new()
                .name(format!("icon-worker-{i}"))
                .spawn(move || {
                    #[cfg(windows)]
                    let _com = win_bin::ComGuard::init();

                    loop {
                        let job = {
                            let mut g = q.state.lock().unwrap();
                            loop {
                                if g.closed {
                                    return;
                                }
                                if let Some(j) = g.fast.pop_front() {
                                    break j;
                                }
                                if !fast_only {
                                    if let Some(j) = g.slow.pop_front() {
                                        break j;
                                    }
                                }
                                g = q.cv.wait(g).unwrap();
                            }
                        };
                        let tried_path = match &job.src {
                            Source::Path(p) => Some(p.clone()),
                            Source::GenericFolder { fallback_path }
                            | Source::GenericFile { fallback_path }
                            | Source::Extension { fallback_path, .. } => Some(fallback_path.clone()),
                            Source::RecycleBin { .. } => None,
                        };
                        // A panicking shell extension must neither kill the worker nor leave the key pending forever.
                        let img = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load_job(&job.src))) {
                            Ok(img) => img,
                            Err(_) => {
                                eprintln!("icon load panicked for {}", job.key);
                                None
                            }
                        };
                        if tx.send(Done { key: job.key, img, tried_path }).is_err() {
                            return;
                        }
                        // Every window repaints and turns finished icons into textures (`icons_pump`). By id: from a
                        // worker thread a bare `request_repaint` would reach whichever window is mid-pass.
                        crate::app::Explorer::wake_windows(&ctx, std::time::Duration::ZERO);
                    }
                })
                .expect("spawn icon worker");
        }

        refresh_recycle_bin_state(ctx);
        Self { ctx: ctx.clone(), queue, rx, slots: HashMap::new(), pending: HashSet::new(), frame: 0 }
    }

    /// Drops unstarted jobs that were queued only by `owner` on its previous frame (whatever is
    /// still visible re-queues itself this pass), then uploads finished icons.
    pub fn begin_window(&mut self, owner: u64) {
        self.drop_window(owner);
        self.pump();
    }

    /// Drops unstarted jobs owned solely by a window that just closed.
    pub fn drop_window(&mut self, owner: u64) {
        let mut st = self.queue.state.lock().unwrap();
        prune_owner(&mut st.fast, &mut self.pending, owner);
        prune_owner(&mut st.slow, &mut self.pending, owner);
    }

    /// Turns finished icons into textures, a few at a time. Cheap when nothing is waiting: every window pass
    /// calls it (see `icons_begin_window` / `icons_pump`), so an icon shows as soon as its worker is done.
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
            if d.img.is_none() {
                if let Some(existing) = self.slots.get_mut(&d.key) {
                    if existing.tex.is_some() {
                        // Never overwrite a valid cached texture with a transient failure.
                        existing.last_used = self.frame;
                        continue;
                    }
                }
            }
            let prev = self.slots.get(&d.key).map_or(0, |s| s.failed);
            let (tex, failed, failed_path) = match d.img {
                Some(img) => (
                    Some(self.ctx.load_texture(format!("icon:{}", d.key), img, egui::TextureOptions::LINEAR)),
                    0,
                    None,
                ),
                None => {
                    let f = prev.saturating_add(1);
                    if f < MAX_RETRIES {
                        retry_due = true;
                    }
                    (None, f, d.tried_path)
                }
            };
            self.slots.insert(
                d.key,
                Slot { tex, last_used: self.frame, failed, retry_at: Instant::now() + RETRY_DELAY, failed_path },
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
        if self.slots.len() <= MAX_SLOTS {
            return;
        }
        // Shed a bounded LRU batch instead of dropping everything older than a short frame window,
        // so scrolling through thousands of per-file icons (.exe/.lnk/...) during search never wipes
        // out `<dir>`, `<file>`, Recycle Bin, or previously cached extension icons.
        let need = (self.slots.len() - MAX_SLOTS) + EVICT_BATCH;
        let mut candidates: Vec<(bool, u64, String)> = self
            .slots
            .iter()
            .filter(|(k, s)| !is_pinned_key(k) && s.last_used < self.frame)
            .map(|(k, s)| (is_ext_key(k), s.last_used, k.clone()))
            .collect();
        // Evict per-file/path keys (`false`) before shared extension keys (`true`), oldest first.
        candidates.sort_unstable_by_key(|(is_ext, last_used, _)| (*is_ext, *last_used));
        for (_, _, key) in candidates.into_iter().take(need) {
            self.slots.remove(&key);
        }
    }

    /// The cached texture for `key`, or `None` while it is still being loaded on a worker (it is
    /// queued here) or if the platform has no icon for it.
    pub fn get(&mut self, key: &str, path: &Path, owner: u64) -> Option<egui::TextureHandle> {
        if let Some(slot) = self.slots.get_mut(key) {
            slot.last_used = self.frame;
            if slot.tex.is_some() {
                return slot.tex.clone();
            }
            if slot.failed >= MAX_RETRIES {
                // On platforms where a shared key falls back to a concrete path, don't let one
                // broken/inaccessible search path permanently poison that key for healthy files.
                let retry_other_path = is_shared_key(key)
                    && !path.as_os_str().is_empty()
                    && slot.failed_path.as_deref() != Some(path);
                if !retry_other_path {
                    return None;
                }
                slot.failed = 0;
            } else if Instant::now() < slot.retry_at {
                return None;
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
                Source::GenericFolder { fallback_path: path.to_owned() }
            } else if key == "<file>" {
                Source::GenericFile { fallback_path: path.to_owned() }
            } else if is_ext_key(key) {
                Source::Extension { ext: key.to_owned(), fallback_path: path.to_owned() }
            } else {
                Source::Path(path.to_owned())
            };
            let fast = src.is_fast();
            let job = Job { key: key.to_owned(), src, owners: vec![owner] };
            let mut st = self.queue.state.lock().unwrap();
            if fast {
                st.fast.push_back(job);
            } else {
                st.slow.push_back(job);
            }
            self.queue.cv.notify_all();
        } else {
            // Already queued (possibly by another window): record this window as an owner so the
            // other window pruning its unstarted jobs won't cancel an icon we still need.
            let mut st = self.queue.state.lock().unwrap();
            if !attach_owner(&mut st.fast, key, owner) {
                attach_owner(&mut st.slow, key, owner);
            }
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

/// Starts a window's icon pass: prunes unstarted jobs that were queued only by `serial` in its
/// previous frame (preventing search scrolling from flooding the queue with off-screen jobs) and
/// uploads finished icons into textures.
pub fn icons_begin_window(ctx: &egui::Context, serial: u64) {
    // Something may have been trashed or restored outside the app while it was in the background.
    if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true)))) {
        refresh_recycle_bin_state(ctx);
    }
    ICON_CACHE.with(|c| c.borrow_mut().get_or_insert_with(|| IconCache::new(ctx)).begin_window(serial));
}

/// Removes unstarted icon jobs belonging solely to a closed window.
pub fn icons_drop_window(serial: u64) {
    ICON_CACHE.with(|c| {
        if let Some(cache) = c.borrow_mut().as_mut() {
            cache.drop_window(serial);
        }
    });
}

/// Turns finished icons into textures without pruning any window's queued jobs (called by the host frame).
pub fn icons_pump(ctx: &egui::Context) {
    ICON_CACHE.with(|c| c.borrow_mut().get_or_insert_with(|| IconCache::new(ctx)).pump());
}

/// Draws the platform icon of `path` (cached under `key`); until it is ready, or if the platform has
/// none, the built-in SVG called `fallback` is drawn instead.
#[allow(clippy::too_many_arguments)]
pub fn draw_path_icon(ui: &Ui, center: Pos2, size: f32, key: &str, path: &Path, fallback: &str, tint: Color32) {
    let ctx = ui.ctx().clone();
    let owner = crate::app::current_window_serial();
    let tex = ICON_CACHE.with(|c| c.borrow_mut().get_or_insert_with(|| IconCache::new(&ctx)).get(key, path, owner));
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
        "disc" => egui::include_image!("../assets/disc.svg"),
        "disc_play" => egui::include_image!("../assets/disc_play.svg"),
        "document" => egui::include_image!("../assets/document.svg"),
        "documents" => egui::include_image!("../assets/documents.svg"),
        "downloads" => egui::include_image!("../assets/downloads.svg"),
        "drive" => egui::include_image!("../assets/drive.svg"),
        "eject" => egui::include_image!("../assets/eject.svg"),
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
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" => "archive",
        "iso" | "img" => "disc",
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "go" | "html" | "css"
        | "json" | "toml" | "yaml" | "yml" | "xml" | "sh" | "ps1" | "bat" | "cmd" | "sql" | "lua" | "kt" | "php" => "code",
        "txt" | "md" | "pdf" | "doc" | "docx" | "odt" | "rtf" | "xls" | "xlsx" | "ods" | "csv" | "ppt" | "pptx" | "log" => "document",
        "exe" | "msi" | "dll" | "appx" | "lnk" | "com" | "scr" => "app",
        _ => "file",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cache() -> (IconCache, mpsc::Sender<Done>) {
        let ctx = egui::Context::default();
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState {
                fast: VecDeque::new(),
                slow: VecDeque::new(),
                closed: false,
            }),
            cv: Condvar::new(),
        });
        let (tx, rx) = mpsc::channel();
        let cache = IconCache {
            ctx,
            queue,
            rx,
            slots: HashMap::new(),
            pending: HashSet::new(),
            frame: 0,
        };
        (cache, tx)
    }

    fn dummy_tex(ctx: &egui::Context, name: &str) -> egui::TextureHandle {
        let img = egui::ColorImage::filled([2, 2], Color32::WHITE);
        ctx.load_texture(name, img, egui::TextureOptions::LINEAR)
    }

    #[test]
    fn eviction_preserves_pinned_and_shared_extension_keys() {
        let (mut cache, _tx) = test_cache();
        let make_slot = |ctx: &egui::Context, name: &str, last_used: u64| Slot {
            tex: Some(dummy_tex(ctx, name)),
            last_used,
            failed: 0,
            retry_at: Instant::now(),
            failed_path: None,
        };

        for pinned in ["<dir>", "<file>", BIN_EMPTY, BIN_FULL] {
            let s = make_slot(&cache.ctx, pinned, 1);
            cache.slots.insert(pinned.to_owned(), s);
        }
        for ext in [".txt", ".png", ".rs"] {
            let s = make_slot(&cache.ctx, ext, 1);
            cache.slots.insert(ext.to_owned(), s);
        }
        // Flood with more than MAX_SLOTS unique per-file path keys (as during a large search).
        let total_paths = MAX_SLOTS + 200;
        for i in 0..total_paths {
            let key = format!(r"C:\search\app_{i}.exe");
            let s = make_slot(&cache.ctx, &key, 10 + i as u64);
            cache.slots.insert(key, s);
        }

        // Advance well past the old 120-frame window and evict.
        cache.frame = 5000;
        cache.evict();

        assert!(cache.slots.len() <= MAX_SLOTS);
        for pinned in ["<dir>", "<file>", BIN_EMPTY, BIN_FULL] {
            assert!(cache.slots.contains_key(pinned), "pinned key {pinned} must survive eviction");
        }
        for ext in [".txt", ".png", ".rs"] {
            assert!(cache.slots.contains_key(ext), "shared ext key {ext} must outlive per-file keys");
        }
        assert!(
            !cache.slots.contains_key(r"C:\search\app_0.exe"),
            "oldest per-file key should be evicted first"
        );
        assert!(
            cache.slots.contains_key(&format!(r"C:\search\app_{}.exe", total_paths - 1)),
            "newest per-file key should remain cached"
        );
    }

    #[test]
    fn per_window_pruning_drops_only_unshared_jobs() {
        let (mut cache, _tx) = test_cache();
        assert!(cache.get(r"C:\a.exe", Path::new(r"C:\a.exe"), 1).is_none());
        assert!(cache.get(r"C:\b.exe", Path::new(r"C:\b.exe"), 2).is_none());
        assert!(cache.get(".txt", Path::new(r"C:\a.txt"), 1).is_none());
        assert!(cache.get(".txt", Path::new(r"C:\b.txt"), 2).is_none());

        cache.begin_window(1);
        assert!(!cache.pending.contains(r"C:\a.exe"), "window-1-only job should be pruned");
        assert!(cache.pending.contains(r"C:\b.exe"), "window-2-only job must stay");
        assert!(cache.pending.contains(".txt"), "shared job still needed by window 2 must stay");

        cache.drop_window(2);
        assert!(!cache.pending.contains(r"C:\b.exe"));
        assert!(!cache.pending.contains(".txt"));
        let st = cache.queue.state.lock().unwrap();
        assert!(st.fast.is_empty());
        assert!(st.slow.is_empty());
    }

    #[test]
    fn shared_key_is_not_poisoned_by_single_failed_path_and_valid_tex_is_kept() {
        let (mut cache, tx) = test_cache();
        cache.frame = 10;
        cache.slots.insert(
            ".txt".to_owned(),
            Slot {
                tex: None,
                last_used: 10,
                failed: MAX_RETRIES,
                retry_at: Instant::now() + Duration::from_secs(60),
                failed_path: Some(PathBuf::from(r"C:\broken\gone.txt")),
            },
        );

        // Same broken path stays suppressed after MAX_RETRIES.
        assert!(cache.get(".txt", Path::new(r"C:\broken\gone.txt"), 1).is_none());
        assert!(!cache.pending.contains(".txt"));

        // A different healthy path re-queues the shared key instead of staying stuck on fallback.
        assert!(cache.get(".txt", Path::new(r"C:\healthy\readme.txt"), 1).is_none());
        assert!(cache.pending.contains(".txt"));

        // Once a valid texture is cached, a later `None` result must not overwrite it.
        let valid = dummy_tex(&cache.ctx, "valid_txt");
        cache.slots.insert(
            ".txt".to_owned(),
            Slot {
                tex: Some(valid),
                last_used: 10,
                failed: 0,
                retry_at: Instant::now(),
                failed_path: None,
            },
        );
        tx.send(Done { key: ".txt".to_owned(), img: None, tried_path: None }).unwrap();
        cache.pump();
        assert!(cache.slots.get(".txt").and_then(|s| s.tex.as_ref()).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_folder_and_extension_icons_load_without_filesystem() {
        let _com = win_bin::ComGuard::init();
        for (label, img) in [
            ("folder", win_bin::stock_icon(win_bin::SIID_FOLDER)),
            ("file.txt", win_bin::ext_icon("file.txt")),
            ("generic file", win_bin::ext_icon("file")),
            ("unknown ext", win_bin::ext_icon("file.nonexistent_xyz_ext_12345")),
        ] {
            let img = img.unwrap_or_else(|| panic!("expected Windows shell icon for {label}"));
            assert!(img.width() > 0 && img.height() > 0, "empty dimensions for {label}");
            assert!(
                img.pixels.iter().any(|c| c.a() > 0),
                "icon for {label} should have visible pixels"
            );
        }
    }
}