//! Persistent settings and the saved session (settings.json).

use crate::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub(crate) enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub(crate) enum TransparencyEffect {
    Acrylic,
    Mica,
    /// Last, so that `serde(other)` can sit here: an unknown name in settings.json becomes None.
    #[default]
    #[serde(other)]
    None,
}

impl TransparencyEffect {
    /// The effects this system supports, in the order the Settings page lists them.
    /// Mica needs Windows 11 (build 22000+), Acrylic needs Windows 10 1809+ (build 17763+);
    /// elsewhere there are none.
    pub(crate) fn available() -> &'static [TransparencyEffect] {
        static LIST: std::sync::OnceLock<&'static [TransparencyEffect]> = std::sync::OnceLock::new();
        LIST.get_or_init(|| -> &'static [TransparencyEffect] {
            if !cfg!(windows) {
                return &[TransparencyEffect::None];
            }
            let build = System::kernel_version().ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
            if build < 17763 {
                return &[TransparencyEffect::None];
            }
            if build >= 22000 {
                &[TransparencyEffect::Mica, TransparencyEffect::Acrylic, TransparencyEffect::None]
            } else {
                &[TransparencyEffect::Acrylic, TransparencyEffect::None]
            }
        })
    }

    /// True if this system supports at least one backdrop transparency effect.
    pub(crate) fn is_supported() -> bool {
        Self::available().iter().any(|&t| t != TransparencyEffect::None)
    }

    /// Whether OS windows should be created with `with_transparent(true)`.
    /// Enabled on Windows when backdrop transparency is supported, and on Linux/macOS for
    /// client-drawn rounded corners.
    pub(crate) fn use_transparent_viewport() -> bool {
        if cfg!(windows) {
            Self::is_supported()
        } else {
            true
        }
    }

    /// Mica on Windows 11, otherwise None.
    pub(crate) fn system_default() -> TransparencyEffect {
        if Self::available().contains(&TransparencyEffect::Mica) { TransparencyEffect::Mica } else { TransparencyEffect::None }
    }

    /// This effect if the system supports it, else the system default.
    pub(crate) fn or_supported(self) -> TransparencyEffect {
        if Self::available().contains(&self) { self } else { Self::system_default() }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            TransparencyEffect::Mica => "Mica",
            TransparencyEffect::Acrylic => "Acrylic",
            TransparencyEffect::None => "None",
        }
    }
}

/// A split layout in a form that can be stored: leaves are indices into `Session::tabs`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum SavedTile {
    Leaf(usize),
    Split {
        side_by_side: bool,
        ratio: f32,
        a: Box<SavedTile>,
        b: Box<SavedTile>,
    },
}

impl SavedTile {
    /// Panes whose tab can't be found are dropped; their sibling takes over.
    pub(crate) fn from_tile(t: &Tile, tabs: &[&Tab]) -> Option<SavedTile> {
        match t {
            Tile::Leaf(id) => tabs.iter().position(|x| x.id == *id).map(SavedTile::Leaf),
            Tile::Split { side_by_side, ratio, a, b } => {
                match (Self::from_tile(a, tabs), Self::from_tile(b, tabs)) {
                    (Some(a), Some(b)) => Some(SavedTile::Split {
                        side_by_side: *side_by_side,
                        ratio: *ratio,
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    (x, None) => x,
                    (None, y) => y,
                }
            }
        }
    }

    /// `ids[i]` is the id of the restored tab `i`, or `None` if that folder is gone.
    pub(crate) fn to_tile(&self, ids: &[Option<u64>]) -> Option<Tile> {
        match self {
            SavedTile::Leaf(i) => ids.get(*i).copied().flatten().map(Tile::Leaf),
            SavedTile::Split { side_by_side, ratio, a, b } => {
                match (a.to_tile(ids), b.to_tile(ids)) {
                    (Some(a), Some(b)) => Some(Tile::Split {
                        side_by_side: *side_by_side,
                        ratio: if ratio.is_finite() { ratio.clamp(0.1, 0.9) } else { 0.5 },
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    (x, None) => x,
                    (None, y) => y,
                }
            }
        }
    }
}

/// Which folders were open, in which tabs, and how they were arranged.
/// Folders are stored as text: a path that is not valid Unicode would otherwise make
/// serialising (and so saving *all* settings) fail.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Session {
    pub(crate) tabs: Vec<String>,
    pub(crate) active: usize,
    /// `None` when not split.
    pub(crate) tiles: Option<SavedTile>,
    pub sidebar_width: Option<f32>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub(crate) font_size: f32,
    pub(crate) transparency_effect: TransparencyEffect,
    pub(crate) follow_text_scale: bool,
    pub(crate) use_system_accent: bool,
    pub(crate) custom_accent: [u8; 3],
    pub(crate) theme: ThemeChoice,
    pub(crate) show_hidden: bool,
    /// Determines whether window will have a drag space
    pub(crate) left_drag_space: bool,
    /// List mapped network drives / network mounts in the sidebar.
    pub(crate) network_drives: bool,
    /// Folders pinned to Quick access. `None`: the default list (Home, Desktop, Downloads, ...).
    pub(crate) quick_access: Option<Vec<String>>,
    pub(crate) date_format: DateFormat,
    pub(crate) search_threads: usize,
    pub(crate) max_search_results: usize,
    pub(crate) calculate_folder_sizes: bool,
    pub(crate) index_dir: Option<PathBuf>,
    pub(crate) git_activated: bool,
    /// Widths (at 14 pt text) of Date modified, Type, Size.
    pub(crate) col_widths: [f32; 3],
    /// Inner size of the window when it was last closed (points), and whether it was maximised.
    pub(crate) window_size: Option<[f32; 2]>,
    /// Top-left of the window (points, screen coordinates) when it was last not maximised.
    pub(crate) window_pos: Option<[f32; 2]>,
    pub(crate) maximized: bool,
    pub(crate) custom_frame: bool,
    pub(crate) blur_paning: bool,
    pub(crate) compact: bool,
    /// Folders with a custom icon chosen by the user: folder path -> `.ico` file.
    pub(crate) folder_icons: HashMap<String, String>,
    /// Open tabs and split layout from the last session.
    pub(crate) session: Session,
    /// Set for a process started with `--open` (an elevated window, a folder opened from the shell): it neither
    /// restores nor saves the session, as it would overwrite the main process's tabs with its single one.
    /// Inside one process only the first window saves the session. Never written to disk.
    #[serde(skip)]
    pub(crate) session_readonly: bool,
    pub(crate) startup_update_check: bool,
    /// Separate from `startup_update_check` so existing packaged installs (whose settings.json
    /// already wrote `startup_update_check: false`) default to on.
    pub(crate) store_update_check: bool,
    /// Reopen the tabs of the previous session on start.
    pub(crate) restore_tabs: bool,
    /// Show the "What's new" button until the release notes of the running version were read.
    pub(crate) show_whats_new: bool,
    /// The version whose release notes the user has already seen.
    pub(crate) whats_new_seen: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            follow_text_scale: if cfg!(windows) {true} else {false},
            use_system_accent: if cfg!(windows) {true} else {false},
            custom_accent: [0x00, 0x78, 0xD4],
            theme: ThemeChoice::System,
            show_hidden: false,
            network_drives: true,
            quick_access: None,
            date_format: DateFormat::default(),
            search_threads: 4_usize,
            max_search_results: 100_000_usize,
            calculate_folder_sizes: true,
            index_dir: None,
            git_activated: false,
            col_widths: [150.0, 110.0, 120.0],
            left_drag_space: true,
            window_size: None,
            window_pos: None,
            custom_frame: !legacy_wgl_custom_frame(),
            compact: false,
            blur_paning: true,
            session: Session::default(),
            session_readonly: false,
            maximized: false,
            folder_icons: HashMap::new(),
            transparency_effect: TransparencyEffect::system_default(),
            startup_update_check: false,
            store_update_check: true,
            restore_tabs: true,
            show_whats_new: true,
            whats_new_seen: String::new(),
        }
    }
}

/// Generates `copy_page_fields_from` / `page_fields_eq` for the fields the Settings page edits
/// (window geometry, columns, the session and pins belong to the app and are left alone).
macro_rules! page_fields {
    ($($f:ident),* $(,)?) => {
        /// Copies the Settings-page fields from `o`.
        pub(crate) fn copy_page_fields_from(&mut self, o: &Settings) {
            $(self.$f = o.$f;)*
            #[cfg(not(windows))]
            { self.follow_text_scale = false; }
        }
        /// Whether all Settings-page fields equal those of `o`.
        pub(crate) fn page_fields_eq(&self, o: &Settings) -> bool {
            true $(&& self.$f == o.$f)*
        }
    };
}

///Implements the Settings functions.
impl Settings {
    page_fields!(
        theme, font_size, follow_text_scale, left_drag_space, custom_frame, use_system_accent,
        custom_accent, transparency_effect, show_hidden, date_format, network_drives,
        max_search_results, search_threads, calculate_folder_sizes,
        git_activated, compact, startup_update_check, store_update_check, restore_tabs,
        show_whats_new, blur_paning,
    );

    /// Whether the active updater backend should check for updates on launch.
    pub(crate) fn startup_update_check_enabled(&self) -> bool {
        #[cfg(feature = "github-updater")]
        {
            self.startup_update_check
        }
        #[cfg(all(windows, feature = "msstore-updater"))]
        {
            self.store_update_check
        }
        #[cfg(not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))))]
        {
            false
        }
    }

    /// Mutable access to the active updater backend's launch-check toggle.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn startup_update_check_mut(&mut self) -> &mut bool {
        #[cfg(feature = "github-updater")]
        {
            &mut self.startup_update_check
        }
        #[cfg(all(windows, feature = "msstore-updater"))]
        {
            &mut self.store_update_check
        }
    }

    /// Size the UI actually uses. Following the system replaces the custom size.
    pub(crate) fn effective_font_size(&mut self, system_scale: f32) -> f32 {
        #[cfg(windows)]
        let scale = self.follow_text_scale;
        #[cfg(not(windows))]
        let scale = false;
        self.follow_text_scale = scale;
        if scale{
            14.0 * system_scale
        } else {
            self.font_size
        }
    }
}

pub(crate) fn app_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("FileFly")
}

/// Set once this process has resized a column. Other FileFly processes (elevated windows, `--open`) also
/// write settings.json when they close; a process that never touched the column widths must not
/// overwrite what another one saved.
pub(crate) static COLS_TOUCHED: AtomicBool = AtomicBool::new(false);

pub(crate) fn load_settings() -> Settings {
    let mut s: Settings = fs::read_to_string(app_dir().join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    // A setting saved on another system (or hand-edited) may name an unsupported effect.
    s.transparency_effect = s.transparency_effect.or_supported();
    // A hand-edited or damaged file must not hide columns or make them unusable.
    let def = Settings::default().col_widths;
    for (w, d) in s.col_widths.iter_mut().zip(def) {
        *w = if w.is_finite() { w.clamp(50.0, 600.0) } else { d };
    }
    s
}

pub(crate) fn save_settings(s: &Settings) {
    let mut s = s.clone();
    if !COLS_TOUCHED.load(AtomicOrdering::Relaxed) {
        s.col_widths = load_settings().col_widths;
    }
    if s.session_readonly {
        s.session = load_settings().session;
    }
    let s = &s;
    let dir = app_dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(t) = serde_json::to_string_pretty(s) {
        let _ = fs::write(dir.join("settings.json"), t);
    }
}

/// Queries `(wddm_version, is_intel)` of the primary attached display adapter via
/// `EnumDisplayDevicesW` + `D3DKMTQueryAdapterInfo(KMTQAITYPE_DRIVERVERSION)`.
/// WDDM values look like `1200` (1.2), `1300` (1.3), `2000` (2.0), `3100` (3.1).
#[cfg(windows)]
fn primary_adapter_info() -> Option<(u32, bool)> {
    use core::ffi::c_void;

    const DISPLAY_DEVICE_ATTACHED_TO_DESKTOP: u32 = 0x0000_0001;
    const DISPLAY_DEVICE_PRIMARY_DEVICE: u32 = 0x0000_0004;
    const KMTQAITYPE_DRIVERVERSION: u32 = 13;

    #[repr(C)]
    struct DisplayDeviceW {
        cb: u32,
        device_name: [u16; 32],
        device_string: [u16; 128],
        state_flags: u32,
        device_id: [u16; 128],
        device_key: [u16; 128],
    }

    #[repr(C)]
    struct Luid {
        low_part: u32,
        high_part: i32,
    }

    #[repr(C)]
    struct OpenAdapterFromGdiDisplayName {
        device_name: [u16; 32],
        adapter: u32,
        adapter_luid: Luid,
        vid_pn_source_id: u32,
    }

    #[repr(C)]
    struct QueryAdapterInfo {
        adapter: u32,
        query_type: u32,
        private_driver_data: *mut c_void,
        private_driver_data_size: u32,
    }

    #[repr(C)]
    struct CloseAdapter {
        adapter: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumDisplayDevicesW(
            device: *const u16,
            dev_num: u32,
            display_device: *mut DisplayDeviceW,
            flags: u32,
        ) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn D3DKMTOpenAdapterFromGdiDisplayName(data: *mut OpenAdapterFromGdiDisplayName) -> i32;
        fn D3DKMTQueryAdapterInfo(data: *mut QueryAdapterInfo) -> i32;
        fn D3DKMTCloseAdapter(data: *const CloseAdapter) -> i32;
    }

    let mut primary: Option<([u16; 32], bool)> = None;
    let mut fallback: Option<([u16; 32], bool)> = None;
    for i in 0..64 {
        let mut dd = DisplayDeviceW {
            cb: std::mem::size_of::<DisplayDeviceW>() as u32,
            device_name: [0; 32],
            device_string: [0; 128],
            state_flags: 0,
            device_id: [0; 128],
            device_key: [0; 128],
        };
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), i, &mut dd, 0) } == 0 {
            break;
        }
        if dd.state_flags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let id_len = dd.device_id.iter().position(|&c| c == 0).unwrap_or(dd.device_id.len());
        let name_len = dd.device_string.iter().position(|&c| c == 0).unwrap_or(dd.device_string.len());
        let id_str = String::from_utf16_lossy(&dd.device_id[..id_len]).to_ascii_uppercase();
        let name_str = String::from_utf16_lossy(&dd.device_string[..name_len]).to_ascii_lowercase();
        let is_intel = id_str.contains("VEN_8086") || name_str.contains("intel");
        if dd.state_flags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
            primary = Some((dd.device_name, is_intel));
            break;
        }
        if fallback.is_none() {
            fallback = Some((dd.device_name, is_intel));
        }
    }

    let (device_name, is_intel) = primary.or(fallback)?;
    let mut open = OpenAdapterFromGdiDisplayName {
        device_name,
        adapter: 0,
        adapter_luid: Luid { low_part: 0, high_part: 0 },
        vid_pn_source_id: 0,
    };
    if unsafe { D3DKMTOpenAdapterFromGdiDisplayName(&mut open) } < 0 || open.adapter == 0 {
        return None;
    }

    let mut driver_version: u32 = 0;
    let mut query = QueryAdapterInfo {
        adapter: open.adapter,
        query_type: KMTQAITYPE_DRIVERVERSION,
        private_driver_data: &mut driver_version as *mut u32 as *mut c_void,
        private_driver_data_size: std::mem::size_of::<u32>() as u32,
    };
    let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
    let close = CloseAdapter { adapter: open.adapter };
    unsafe {
        D3DKMTCloseAdapter(&close);
    }

    (status >= 0 && driver_version > 0).then_some((driver_version, is_intel))
}

/// True when the primary display adapter is a legacy Intel WDDM <= 2.0 GPU (e.g. Haswell HD 4600 /
/// Broadwell on the discontinued 15.40 driver branch) or any WDDM 1.x adapter whose WGL ICD offsets
/// undecorated windows that keep `WS_CAPTION | WS_SIZEBOX` via `WM_NCCALCSIZE`.
pub(crate) fn legacy_wgl_custom_frame() -> bool {
    static LEGACY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LEGACY.get_or_init(|| {
        #[cfg(windows)]
        {
            const KMT_DRIVERVERSION_WDDM_2_0: u32 = 2000;
            const KMT_DRIVERVERSION_WDDM_2_1: u32 = 2100;
            primary_adapter_info().is_some_and(|(v, is_intel)| {
                v < KMT_DRIVERVERSION_WDDM_2_0 || (is_intel && v < KMT_DRIVERVERSION_WDDM_2_1)
            })
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_json_keeps_store_update_check_default_on() {
        let s: Settings = serde_json::from_str(r#"{"startup_update_check": false}"#).unwrap();
        assert!(!s.startup_update_check);
        assert!(s.store_update_check);

        let turned_off: Settings =
            serde_json::from_str(r#"{"store_update_check": false}"#).unwrap();
        assert!(!turned_off.store_update_check);
    }

    #[cfg(windows)]
    #[test]
    fn primary_wddm_version_returns_valid_driver_model() {
        let (v, _) = primary_adapter_info().expect("primary display adapter should report WDDM version");
        assert!(v >= 1000, "unexpected WDDM version: {v}");
    }
}
