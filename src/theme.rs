//! Fluent 2 / Windows 11 look: colour tokens, accent colour, Mica backdrop, DPI-aware metrics.
use eframe::egui::{
    self, style::ScrollStyle, Color32, CornerRadius, FontId, Stroke, FontFamily, TextStyle, Theme, Visuals, FontDefinitions, FontData
};

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
use crate::prelude::TransparencyEffect;
// ----------------------------------------------------------------------------------------------
// Accent colour (Windows "Accent color" setting)

#[derive(Clone, Copy, PartialEq)]
pub struct Accent {
    pub base: Color32,
    /// Fill used in dark theme (WinUI: SystemAccentColorLight2).
    pub light: Color32,
    /// Fill used in light theme (WinUI: SystemAccentColorDark1).
    pub dark: Color32,
}

impl Accent {
    pub fn from_base(base: Color32) -> Self {
        Self { base, light: mix(base, Color32::WHITE, 0.30), dark: mix(base, Color32::BLACK, 0.15) }
    }
    pub fn fallback() -> Self {
        Self::from_base(Color32::from_rgb(0x00, 0x78, 0xD4))
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Reads the accent colour the user picked in Windows settings. None on other platforms.
#[cfg(windows)]
pub fn system_accent() -> Option<Accent> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent")
        .ok()?;
    let abgr: u32 = key.get_value("AccentColorMenu").ok()?;
    let base = Color32::from_rgb((abgr & 0xFF) as u8, ((abgr >> 8) & 0xFF) as u8, ((abgr >> 16) & 0xFF) as u8);
    let mut accent = Accent::from_base(base);
    // AccentPalette: 8 x RGBA -> Light3, Light2, Light1, Base, Dark1, Dark2, Dark3, (unused)
    if let Ok(raw) = key.get_raw_value("AccentPalette") {
        let b = raw.bytes.to_vec();
        if b.len() >= 32 {
            let at = |i: usize| Color32::from_rgb(b[i * 4], b[i * 4 + 1], b[i * 4 + 2]);
            accent.light = at(1);
            accent.dark = at(4);
        }
    }
    Some(accent)
}
#[cfg(not(windows))]
pub fn system_accent() -> Option<Accent> {
    None
}

/// Windows "Accessibility > Text size" factor (1.0 – 2.25).
#[cfg(windows)]
pub fn system_text_scale() -> f32 {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Accessibility")
        .ok()
        .and_then(|k| k.get_value::<u32, _>("TextScaleFactor").ok())
        .map(|v| (v as f32 / 100.0).clamp(1.0, 2.25))
        .unwrap_or(1.0)
}
#[cfg(not(windows))]
pub fn system_text_scale() -> f32 {
    1.0
}

/// False when Windows has transparency effects switched off ("Transparency effects" setting) or
/// Battery Saver is on. Mica is not drawn then, so the app must paint opaque backgrounds itself.
#[cfg(windows)]
pub fn system_transparency() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    #[repr(C)]
    struct PowerStatus {
        ac_line: u8,
        battery_flag: u8,
        battery_percent: u8,
        system_status_flag: u8, // 1 = Battery Saver is on
        life_time: u32,
        full_life_time: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemPowerStatus(s: *mut PowerStatus) -> i32;
    }
    let enabled = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok()
        .and_then(|k| k.get_value::<u32, _>("EnableTransparency").ok())
        .map(|v| v != 0)
        .unwrap_or(true);
    let mut st = PowerStatus {
        ac_line: 0,
        battery_flag: 0,
        battery_percent: 0,
        system_status_flag: 0,
        life_time: 0,
        full_life_time: 0,
    };
    let saver = unsafe { GetSystemPowerStatus(&mut st) } != 0 && st.system_status_flag & 1 != 0;
    enabled && !saver
}
#[cfg(not(windows))]
pub fn system_transparency() -> bool {
    false
}

/// Hides the window at once, so closing looks instant even if saving takes a moment.
#[cfg(windows)]
pub fn hide_window(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = handle.as_raw() {
            unsafe {
                ShowWindow(w.hwnd.get(), 0); // SW_HIDE
            }
        }
    }
}
#[cfg(not(windows))]
pub fn hide_window(_window: &impl raw_window_handle::HasWindowHandle) {}

/// Gives the window the application icon as its big icon, which is the one the taskbar button shows. egui
/// only sets the small icon of a window it creates, and a window without a big one gets the generic exe icon
/// in the taskbar. The icon is the one `build.rs` embeds in the exe (resource id 1), a shared handle that
/// must not be destroyed.
#[cfg(windows)]
pub fn set_taskbar_icon(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn LoadImageW(instance: isize, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> isize;
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
    }
    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = handle.as_raw() {
            unsafe {
                // IMAGE_ICON, LR_DEFAULTSIZE | LR_SHARED; WM_SETICON with ICON_BIG.
                let icon = LoadImageW(GetModuleHandleW(std::ptr::null()), 1usize as *const u16, 1, 0, 0, 0x40 | 0x8000);
                if icon != 0 {
                    SendMessageW(w.hwnd.get(), 0x80, 1, icon);
                }
            }
        }
    }
}
#[cfg(not(windows))]
pub fn set_taskbar_icon(_window: &impl raw_window_handle::HasWindowHandle) {}

/// Ends the process immediately. Normal exit runs every DLL's detach code (GPU drivers, DWM
/// helpers), which is what can stall or freeze a transparent window while it is being destroyed.
#[cfg(windows)]
pub fn terminate_now() -> ! {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn TerminateProcess(h: isize, code: u32) -> i32;
    }
    unsafe {
        TerminateProcess(GetCurrentProcess(), 0);
    }
    std::process::exit(0)
}
#[cfg(not(windows))]
pub fn terminate_now() -> ! {
    std::process::exit(0)
}

// ----------------------------------------------------------------------------------------------
// Mica

/// Applies Mica Alt (Win 11 22H2+), falling back to Mica (Win 11 21H2), or Acrylic (Win 10 1803+). Returns false if unavailable.
#[cfg(windows)]
pub fn apply_backdrop(window: &impl raw_window_handle::HasWindowHandle, dark: bool, transparency_effect: TransparencyEffect) -> bool {
    match transparency_effect {
        TransparencyEffect::Mica => {
            window_vibrancy::apply_tabbed(window, Some(dark)).is_ok()
                || window_vibrancy::apply_mica(window, Some(dark)).is_ok()
        }
        TransparencyEffect::Acrylic => {
            window_vibrancy::apply_acrylic(window, Some(window_vibrancy::Color::default())).is_ok()
        }
        TransparencyEffect::None => false,
    }
}

/// Transparency on non-Windows systems has not been implemented.
#[cfg(not(windows))]
pub fn apply_backdrop(_window: &impl raw_window_handle::HasWindowHandle, _dark: bool, _transparency_effect: TransparencyEffect) -> bool {
    false
}

/// Clears the backdrop and applies it again. Re-applying an unchanged backdrop does nothing,
/// which is why a blank window only recovered after minimise/restore.
#[cfg(windows)]
pub fn clear_window_transparency_effects(window: &impl raw_window_handle::HasWindowHandle) {
    let _ = window_vibrancy::clear_tabbed(window);
    let _ = window_vibrancy::clear_mica(window);
    let _ = window_vibrancy::clear_acrylic(window);
}

#[cfg(not(windows))]
pub fn clear_window_transparency_effects(_window: &impl raw_window_handle::HasWindowHandle) {
    // Not implemented yet.
}

/// Makes DWM recompute the window frame (the same recomposition a minimise/restore causes).
#[cfg(windows)]
pub fn nudge_frame(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    }
    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = handle.as_raw() {
            // NOMOVE | NOSIZE | NOZORDER | NOACTIVATE | FRAMECHANGED
            unsafe { SetWindowPos(w.hwnd.get(), 0, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0004 | 0x0010 | 0x0020) };
        }
    }
}
#[cfg(not(windows))]
pub fn nudge_frame(_w: &impl raw_window_handle::HasWindowHandle) {}

// ----------------------------------------------------------------------------------------------
// Palette (Fluent 2 tokens, approximated)

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub transparency: TransparencyEffect,
    pub accent: Color32,
    pub on_accent: Color32,
    pub base: Color32,       // window background (only painted when Mica is unavailable)
    pub layer: Color32,      // content card / active tab
    pub flyout: Color32,     // menus, dialogs
    pub text: Color32,
    pub text_secondary: Color32,
    pub text_disabled: Color32,
    pub subtle_hover: Color32,
    pub subtle_pressed: Color32,
    pub control: Color32,
    pub control_hover: Color32,
    pub control_stroke: Color32,
    pub divider: Color32,
    pub selected: Color32,
    pub selected_hover: Color32,
    /// Accent-tinted fill for list rows / navigation items under the pointer.
    pub hover: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
    pub success: Color32,
    pub success_bg: Color32,
    pub chrome: Color32,
}

fn grey(luminance: u8, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(luminance, luminance, luminance, (alpha * 255.0).round() as u8)
}
pub fn with_alpha(c: Color32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (alpha * 255.0).round() as u8)
}

//Claude doing funny shit
fn luminance(c: Color32) -> f32 {
    (0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32) / 255.0
}

fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

impl Palette {
    pub fn new(theme: Theme, accent: Accent, transparency:TransparencyEffect) -> Self {
        let dark = theme == Theme::Dark;
        let acc = if dark { accent.light } else { accent.dark };
        let on_accent = if luminance(acc) > 0.6 { Color32::BLACK } else { Color32::WHITE };
        if dark {
            Self {
                dark, transparency, accent: acc, on_accent,
                base: rgb(50, 50, 50),
                layer: if transparency != TransparencyEffect::None { grey(55, 0.5) } else { rgb(40, 40, 40) },
                flyout: rgb(80, 80, 80),
                text: Color32::WHITE,
                text_secondary: grey(255, 0.785),
                text_disabled: grey(255, 0.36),
                subtle_hover: grey(255, 0.10),
                subtle_pressed: grey(255, 0.065),
                control: grey(120, 0.15),
                control_hover: grey(120, 0.15),
                control_stroke: grey(160, 0.2),
                divider: grey(255, 0.15),
                selected: with_alpha(acc, 0.1),
                selected_hover: with_alpha(acc, 0.15),
                hover: with_alpha(acc, 0.075),
                danger: rgb(255, 153, 164),
                danger_bg: rgb(68, 39, 38),
                success:    rgb(108,203,95),
                success_bg: rgb(30,59,38),
                chrome: if transparency != TransparencyEffect::None {
                    grey(45, 0.22)
                } else {
                    rgb(32, 32, 32)
                },
            }
        } else {
            Self {
                dark, transparency, accent: acc, on_accent,
                base: rgb(230, 230, 230),
                layer: if transparency != TransparencyEffect::None { grey(255, 0.6) } else { rgb(250, 250, 250) },
                flyout: rgb(230, 230, 230),
                text: rgb(26, 26, 26),
                text_secondary: grey(0, 0.6),
                text_disabled: grey(0, 0.36),
                subtle_hover: grey(0, 0.075),
                subtle_pressed: grey(0, 0.05),
                control: grey(240, 0.85),
                control_hover: grey(225, 0.85),
                control_stroke: grey(0, 0.15),
                divider: grey(0, 0.15),
                selected: with_alpha(acc, 0.12),
                selected_hover: with_alpha(acc, 0.15),
                hover: with_alpha(acc, 0.10),
                danger: rgb(196, 43, 28),
                danger_bg: rgb(253, 231, 233),
                success:    rgb(15,115,15),
                success_bg: rgb(210,230,205),
                chrome: if transparency != TransparencyEffect::None {
                    grey(245, 0.3)
                } else {
                    rgb(243, 243, 243)
                },
            }
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Metrics: everything derives from the text size so icons, rows and paddings scale together.

#[derive(Clone, Copy)]
pub struct Metrics {
    pub font: f32,
    pub accessibility_scale: f32,
    pub row_h: f32,
    pub icon: f32,
    pub small_icon: f32,
    pub ctl_h: f32,
    pub tab_h: f32,
    pub titlebar_h: f32,
    pub nav_h: f32,
    pub pad: f32,
    pub radius: u8,
}

impl Metrics {
    /// Various sizing metrics, affected by whether the user activated compact mode.
    /// These metrics are updated by re-initializing them in sync_system().
    pub fn new(font: f32, ppp: f32, compact: bool) -> Self {
        let snap = |v: f32| (v * ppp).round() / ppp; // align to physical pixels so SVGs stay crisp
        // Row heights as a multiple of the font size: (regular, compact).
        let height = |regular: f32, tight: f32| snap(font * if compact { tight } else { regular });
        Self {
            font, accessibility_scale: font / 14.0,
            row_h: height(2.35, 2.0),
            icon: snap(font * 1.35),
            small_icon: snap(font * 0.95),
            ctl_h: height(2.4, 1.9),
            tab_h: height(2.6, 2.0),
            titlebar_h: height(3.0, 2.3),
            nav_h: height(2.5, 1.95),
            pad: height(0.6, 0.45),
            radius: ((font * 0.3).round() as u8).max(3),
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Fonts + style

// ----------------------------------------------------------------------------------------------
// Fonts
//
// The bundled fonts cover Latin (plus Greek/Cyrillic). Other scripts need a system font, but
// those are big (CJK fonts are 10-20 MB each and egui keeps a copy), so a font is loaded only
// once a name that needs it has actually been seen, and only the first font found per script.

pub const SC_HAN: u32 = 1; // Chinese characters, kana, CJK punctuation, full-width forms
pub const SC_HANGUL: u32 = 2;
pub const SC_ARABIC: u32 = 4;
pub const SC_HEBREW: u32 = 8;
pub const SC_THAI: u32 = 16;
pub const SC_INDIC: u32 = 32;

static SCRIPTS_SEEN: AtomicU32 = AtomicU32::new(0);
static SCRIPTS_LOADED: AtomicU32 = AtomicU32::new(0);

fn script_bit(c: char) -> u32 {
    match c as u32 {
        0..=0x58F => 0,
        0x590..=0x5FF => SC_HEBREW,
        0x600..=0x6FF | 0x750..=0x77F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => SC_ARABIC,
        0x900..=0xDFF => SC_INDIC,
        0xE00..=0xEFF => SC_THAI,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => SC_HANGUL,
        0x2E80..=0x303F
        | 0x3040..=0x30FF
        | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0xFF00..=0xFFEF
        | 0x20000..=0x2FFFF => SC_HAN,
        _ => 0,
    }
}

/// Records which scripts `text` needs. Pure ASCII (nearly all names) returns at once.
pub fn note_name(text: &str) {
    if text.is_ascii() {
        return;
    }
    let mut bits = 0;
    for c in text.chars() {
        bits |= script_bit(c);
    }
    if bits != 0 {
        SCRIPTS_SEEN.fetch_or(bits, AtomicOrdering::Relaxed);
    }
}

/// One script's candidate fonts: the first file that exists is used. `(file, face index in a .ttc)`.
struct FontGroup {
    bits: u32,
    files: &'static [(&'static str, u32)],
}

#[cfg(windows)]
const GROUPS: &[FontGroup] = &[
    // (Segoe UI, always the primary font here, already covers Arabic and Hebrew.)
    FontGroup { bits: SC_HAN, files: &[("msyh.ttc", 0), ("msjh.ttc", 0), ("YuGothR.ttc", 0), ("meiryo.ttc", 0), ("simsun.ttc", 0)] },
    FontGroup { bits: SC_HANGUL, files: &[("malgun.ttf", 0)] },
    FontGroup { bits: SC_INDIC, files: &[("Nirmala.ttf", 0), ("Nirmala.ttc", 0)] },
    FontGroup { bits: SC_THAI, files: &[("leelawui.ttf", 0)] },
];
#[cfg(target_os = "macos")]
const GROUPS: &[FontGroup] = &[
    FontGroup { bits: SC_HAN, files: &[("/System/Library/Fonts/PingFang.ttc", 0), ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0)] },
    FontGroup { bits: SC_HANGUL, files: &[("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0)] },
    FontGroup { bits: SC_ARABIC | SC_HEBREW, files: &[("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0)] },
    FontGroup { bits: SC_INDIC, files: &[("/System/Library/Fonts/Supplemental/Devanagari Sangam MN.ttc", 0)] },
    FontGroup { bits: SC_THAI, files: &[("/System/Library/Fonts/Supplemental/Thonburi.ttc", 0)] },
];
#[cfg(all(unix, not(target_os = "macos")))]
const GROUPS: &[FontGroup] = &[
    FontGroup { bits: SC_HAN | SC_HANGUL, files: &[
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 0),
        ("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc", 0),
        ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", 0),
        ("/usr/share/fonts/truetype/unifont/unifont.ttf", 0),
    ] },
    FontGroup { bits: SC_ARABIC, files: &[
        ("/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf", 0),
        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
        ("/usr/share/fonts/TTF/DejaVuSans.ttf", 0),
    ] },
    FontGroup { bits: SC_HEBREW, files: &[
        ("/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf", 0),
        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
        ("/usr/share/fonts/TTF/DejaVuSans.ttf", 0),
    ] },
    FontGroup { bits: SC_THAI, files: &[("/usr/share/fonts/truetype/noto/NotoSansThai-Regular.ttf", 0)] },
    FontGroup { bits: SC_INDIC, files: &[("/usr/share/fonts/truetype/noto/NotoSansDevanagari-Regular.ttf", 0)] },
];

/// Builds the font set: the primary font (Segoe UI on Windows) plus a fallback for each script
/// in `scripts`.
fn install_fonts_for(ctx: &egui::Context, scripts: u32) {
    #[cfg(windows)]
    let base: std::path::PathBuf = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    #[cfg(not(windows))]
    let base = std::path::PathBuf::new(); // entries are absolute; `join` keeps them as is

    let mut fonts = FontDefinitions::default();
    let mut changed = false;

    // Segoe UI stays the primary UI font on Windows, as before.
    #[cfg(windows)]
    if let Ok(bytes) = std::fs::read(base.join("segoeui.ttf")) {
        fonts.font_data.insert("segoe".to_owned(), FontData::from_owned(bytes).into());
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".to_owned());
        changed = true;
    }

    // Fallbacks go after the existing fonts, so they only supply glyphs those lack.
    let mut loaded: Vec<&str> = Vec::new(); // a file shared by two scripts is loaded once
    for g in GROUPS.iter().filter(|g| scripts & g.bits != 0) {
        for (file, face) in g.files {
            if loaded.contains(file) {
                break;
            }
            let Ok(bytes) = std::fs::read(base.join(file)) else { continue };
            let mut data = FontData::from_owned(bytes);
            data.index = *face;
            let key = format!("fallback-{file}");
            fonts.font_data.insert(key.clone(), data.into());
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push(key.clone());
            }
            loaded.push(*file);
            changed = true;
            break;
        }
    }

    if changed {
        ctx.set_fonts(fonts);
    }
}

/// Fonts for a fresh context: the primary font plus the fallbacks for every script seen so far (none at
/// first start, all of them when a window is rebuilt). More follow on demand (`sync_fonts`).
pub fn install_fonts(ctx: &egui::Context) {
    let seen = SCRIPTS_SEEN.load(AtomicOrdering::Relaxed);
    SCRIPTS_LOADED.store(seen, AtomicOrdering::Relaxed);
    install_fonts_for(ctx, seen);
}

/// Call once per frame (and at the start of every window's pass): loads the fallback font for any newly seen
/// script. True when fonts were installed: egui applies them from the next pass on, so every window needs one.
pub fn sync_fonts(ctx: &egui::Context) -> bool {
    let seen = SCRIPTS_SEEN.load(AtomicOrdering::Relaxed);
    if seen & !SCRIPTS_LOADED.load(AtomicOrdering::Relaxed) == 0 {
        return false;
    }
    SCRIPTS_LOADED.store(seen, AtomicOrdering::Relaxed);
    install_fonts_for(ctx, seen);
    true
}

pub fn apply_style(ctx: &egui::Context, m: &Metrics, accent: Accent) {
    let s = m.accessibility_scale;
    let font = m.font;
    ctx.all_styles_mut(|style| {
        let ts: BTreeMap<TextStyle, FontId> = BTreeMap::from([
            (TextStyle::Small, FontId::new(font * 0.86, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(font, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(font, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(font * 1.45, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(font * 0.95, FontFamily::Monospace)),
        ]);
        style.text_styles = ts;
        style.override_font_id = None;
        style.spacing.item_spacing = egui::vec2(8.0 * s, 6.0 * s);
        style.spacing.button_padding = egui::vec2(12.0 * s, 5.0 * s);
        style.spacing.interact_size = egui::vec2(32.0 * s, m.ctl_h);
        style.spacing.menu_margin = egui::Margin::same((4.0 * s) as i8);
        style.spacing.window_margin = egui::Margin::same((20.0 * s) as i8);
        style.spacing.scroll = ScrollStyle::floating();
        style.spacing.scroll.bar_width = 6.0 * s;
        style.spacing.scroll.floating_width = 3.0 * s;
        style.interaction.tooltip_delay = 0.5;
    });
    for theme in [Theme::Dark, Theme::Light] {
        let pal = Palette::new(theme, accent, TransparencyEffect::Mica);
        ctx.set_visuals_of(theme, visuals(&pal, m));
    }
}

/// One shadow for every popup: menus, dialogs, tooltips.
pub fn popup_shadow(dark: bool) -> egui::Shadow {
    egui::Shadow {
        offset: [0, 8],
        blur: 16,
        spread: 0,
        color: if dark {
            // Keep alpha high enough to prevent HDR artifacting over DWM effects.
            Color32::from_rgba_unmultiplied(10, 10, 12, 105)
        } else {
            Color32::from_black_alpha(28)
        },
    }
}

fn visuals(p: &Palette, m: &Metrics) -> Visuals {
    let mut v = if p.dark { Visuals::dark() } else { Visuals::light() };
    let r = CornerRadius::same(m.radius);
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = p.flyout;
    v.window_stroke = Stroke::new(1.0_f32, p.divider);
    v.window_corner_radius = CornerRadius::same(m.radius * 2);
    v.menu_corner_radius = CornerRadius::same(m.radius * 2);
    let shadow = popup_shadow(p.dark);
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.faint_bg_color = p.subtle_hover;
    v.extreme_bg_color = p.selected_hover;
    v.selection.bg_fill = with_alpha(p.accent, 0.40);
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.hyperlink_color = p.accent;
    v.override_text_color = None;
    v.slider_trailing_fill = true;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = Color32::TRANSPARENT;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.divider);
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = p.control;
    w.inactive.weak_bg_fill = p.control;
    w.inactive.bg_stroke = Stroke::new(1.0_f32, p.control_stroke);
    w.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = p.control_hover;
    w.hovered.weak_bg_fill = p.control_hover;
    w.hovered.bg_stroke = Stroke::new(1.0_f32, p.control_stroke);
    w.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = p.subtle_pressed;
    w.active.weak_bg_fill = p.subtle_pressed;
    w.active.bg_stroke = Stroke::new(1.0_f32, p.control_stroke);
    w.active.fg_stroke = Stroke::new(1.0_f32, p.text_secondary);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open = w.hovered;
    v
}

/// Undecorated windows lose the DWM shadow and rounded corners; ask DWM to restore both.
#[cfg(windows)]
pub fn style_frameless(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    #[repr(C)]
    struct Margins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmExtendFrameIntoClientArea(hwnd: isize, margins: *const Margins) -> i32;
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const core::ffi::c_void, size: u32) -> i32;
    }
    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = handle.as_raw() {
            let hwnd = w.hwnd.get();
            unsafe {
                let margins = Margins { left: 1, right: 1, top: 1, bottom: 1 };
                DwmExtendFrameIntoClientArea(hwnd, &margins);
                let round: i32 = 2; // DWMWCP_ROUND
                DwmSetWindowAttribute(hwnd, 33, &round as *const i32 as *const core::ffi::c_void, 4);
            }
        }
    }
}

/// The OS handle of one of this process's windows, for the helpers above (backdrop, hide, OS drag).
/// egui only hands out the handle of the root window, so windows are found by title (`find_window`).
/// Valid for as long as its viewport exists; never keep one past the window's life.
#[cfg(windows)]
pub(crate) struct NativeWindow(isize);
#[cfg(windows)]
impl NativeWindow {
    /// The OS handle value, to tell one OS window from another.
    pub(crate) fn id(&self) -> isize {
        self.0
    }
}
#[cfg(windows)]
impl raw_window_handle::HasWindowHandle for NativeWindow {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let h = std::num::NonZeroIsize::new(self.0).ok_or(raw_window_handle::HandleError::Unavailable)?;
        let raw = raw_window_handle::RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(h));
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

/// Other platforms have no handle lookup: the helpers there do nothing.
#[cfg(not(windows))]
pub(crate) struct NativeWindow;
#[cfg(not(windows))]
impl NativeWindow {
    pub(crate) fn id(&self) -> isize {
        0
    }
}
#[cfg(not(windows))]
impl raw_window_handle::HasWindowHandle for NativeWindow {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        Err(raw_window_handle::HandleError::Unavailable)
    }
}

/// The window of this process whose title is exactly `title` (None while it does not exist yet, so the
/// caller can try again next frame). Titles must be unique among windows for this to be meaningful.
#[cfg(windows)]
pub(crate) fn find_window(title: &str) -> Option<NativeWindow> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumThreadWindows(tid: u32, f: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowTextW(h: isize, buf: *mut u16, max: i32) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    struct Search {
        title: Vec<u16>,
        found: Option<isize>,
    }
    unsafe extern "system" fn visit(h: isize, lp: isize) -> i32 {
        let s = unsafe { &mut *(lp as *mut Search) };
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) };
        if n > 0 && buf[..n as usize] == s.title[..] {
            s.found = Some(h);
            return 0;
        }
        1
    }
    let mut s = Search { title: title.encode_utf16().take(255).collect(), found: None };
    unsafe { EnumThreadWindows(GetCurrentThreadId(), visit, &mut s as *mut Search as isize) };
    s.found.map(NativeWindow)
}
#[cfg(not(windows))]
pub(crate) fn find_window(_title: &str) -> Option<NativeWindow> {
    Some(NativeWindow)
}

/// What was applied to a tool window: which OS window (egui may destroy and recreate it, for example when
/// the window drawing it changes), and with which look (`dark`, `effect`, `custom_frame`).
type AppliedBackdrop = (isize, bool, TransparencyEffect, bool);

/// Strips `WS_CAPTION | WS_THICKFRAME | WS_BORDER` (and `WS_EX_WINDOWEDGE`) from an undecorated
/// Win32 window on legacy Intel WDDM <= 2.0 / WDDM 1.x WGL drivers. Those drivers compute the WGL
/// presentation offset from `GWL_STYLE` instead of `WM_NCCALCSIZE`, shifting the entire frame
/// downward/rightward unless these frame style bits are removed.
#[cfg(windows)]
pub fn strip_legacy_frame_styles(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    const GWL_STYLE: i32 = -16;
    const GWL_EXSTYLE: i32 = -20;
    const WS_BORDER: isize = 0x0080_0000;
    const WS_CAPTION: isize = 0x00C0_0000;
    const WS_THICKFRAME: isize = 0x0004_0000;
    const WS_EX_WINDOWEDGE: isize = 0x0000_0100;
    const SWP_FLAGS: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0010 | 0x0020; // NOSIZE|NOMOVE|NOZORDER|NOACTIVATE|FRAMECHANGED

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, index: i32, new_long: isize) -> isize;
        fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    }

    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = handle.as_raw() {
            let hwnd = w.hwnd.get();
            unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let next_style = style & !(WS_CAPTION | WS_THICKFRAME | WS_BORDER);
                if next_style != style {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, next_style);
                }
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let next_ex = ex & !WS_EX_WINDOWEDGE;
                if next_ex != ex {
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_ex);
                }
                if next_style != style || next_ex != ex {
                    SetWindowPos(hwnd, 0, 0, 0, 0, 0, SWP_FLAGS);
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn strip_legacy_frame_styles(_window: &impl raw_window_handle::HasWindowHandle) {}

/// Returns a cached 1x1 fully transparent `HICON` for hiding `ICON_SMALL` in native Win32 title
/// bars without adding `WS_EX_DLGMODALFRAME` (which adds a thick modal dialog border).
#[cfg(windows)]
fn blank_small_icon() -> isize {
    static ICON: std::sync::OnceLock<isize> = std::sync::OnceLock::new();
    *ICON.get_or_init(|| {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn CreateIcon(
                hinstance: isize,
                nwidth: i32,
                nheight: i32,
                cplanes: u8,
                cbits_pixel: u8,
                lpb_and_bits: *const u8,
                lpb_xor_bits: *const u8,
            ) -> isize;
        }
        let and_mask = [0xFFu8; 4];
        let xor_mask = [0x00u8; 4];
        // SAFETY: valid 1x1 monochrome AND/XOR masks (AND=1, XOR=0 -> fully transparent).
        unsafe { CreateIcon(0, 1, 1, 1, 1, and_mask.as_ptr(), xor_mask.as_ptr()) }
    })
}

/// Hides the redundant caption text and small icon in the native Win32 title bar when
/// `custom_frame` is off, while keeping the real window title and big icon (`ICON_BIG`) in the
/// taskbar / Alt+Tab and keeping the normal thin native frame, caption buttons, and Aero Snap.
#[cfg(windows)]
pub fn hide_native_caption_text_and_icon(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    const WTA_NONCLIENT: u32 = 1;
    const WTNCA_NODRAWCAPTION: u32 = 0x0000_0001;
    const WTNCA_NODRAWICON: u32 = 0x0000_0002;
    const MASK: u32 = WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;

    #[repr(C)]
    struct WtaOptions {
        flags: u32,
        mask: u32,
    }

    #[link(name = "uxtheme")]
    unsafe extern "system" {
        fn SetWindowThemeAttribute(
            hwnd: isize,
            attr: u32,
            pv_attribute: *const WtaOptions,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = handle.as_raw() {
            let hwnd = w.hwnd.get();
            let opts = WtaOptions { flags: MASK, mask: MASK };
            let blank = blank_small_icon();
            // SAFETY: valid Win32 calls on a live `HWND` owned by this thread.
            unsafe {
                SetWindowThemeAttribute(
                    hwnd,
                    WTA_NONCLIENT,
                    &opts,
                    std::mem::size_of::<WtaOptions>() as u32,
                );
                if blank != 0 {
                    SendMessageW(hwnd, WM_SETICON, ICON_SMALL, blank);
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn hide_native_caption_text_and_icon(_window: &impl raw_window_handle::HasWindowHandle) {}

/// Restores default Win32 non-client theme attributes when switching back to `custom_frame = true`.
#[cfg(windows)]
pub fn restore_native_caption_text_and_icon(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    const WTA_NONCLIENT: u32 = 1;
    const WTNCA_NODRAWCAPTION: u32 = 0x0000_0001;
    const WTNCA_NODRAWICON: u32 = 0x0000_0002;
    const MASK: u32 = WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON;

    #[repr(C)]
    struct WtaOptions {
        flags: u32,
        mask: u32,
    }

    #[link(name = "uxtheme")]
    unsafe extern "system" {
        fn SetWindowThemeAttribute(
            hwnd: isize,
            attr: u32,
            pv_attribute: *const WtaOptions,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }

    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(w) = handle.as_raw() {
            let hwnd = w.hwnd.get();
            let opts = WtaOptions { flags: 0, mask: MASK };
            // SAFETY: valid Win32 calls on a live `HWND` owned by this thread.
            unsafe {
                SetWindowThemeAttribute(
                    hwnd,
                    WTA_NONCLIENT,
                    &opts,
                    std::mem::size_of::<WtaOptions>() as u32,
                );
                // Clear the blank `ICON_SMALL` so taskbar hover previews use the real app icon again.
                SendMessageW(hwnd, 0x0080, 0, 0);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn restore_native_caption_text_and_icon(_window: &impl raw_window_handle::HasWindowHandle) {}

/// Gives the window of this process titled `title` the same backdrop, rounded corners and shadow as the main
/// window, unless exactly that OS window already has this look (`memo` is where the caller keeps that fact).
/// Remembering the OS handle rather than a flag matters: a recreated window starts bare, and a flag set for
/// its predecessor would keep it that way (see-through). Does nothing while the window does not exist yet,
/// so the caller can simply call it every frame.
pub(crate) fn ensure_backdrop(
    ctx: &egui::Context,
    memo: egui::Id,
    title: &str,
    dark: bool,
    effect: TransparencyEffect,
    custom_frame: bool,
) {
    let Some(w) = find_window(title) else { return };
    let want: AppliedBackdrop = (w.id(), dark, effect, custom_frame);
    if ctx.data(|d| d.get_temp::<AppliedBackdrop>(memo)) == Some(want) {
        return;
    }
    clear_window_transparency_effects(&w);
    if effect != TransparencyEffect::None {
        apply_backdrop(&w, dark, effect);
    }
    #[cfg(windows)]
    if custom_frame {
        restore_native_caption_text_and_icon(&w);
        if crate::settings::legacy_wgl_custom_frame() {
            strip_legacy_frame_styles(&w);
        } else {
            style_frameless(&w);
        }
    } else {
        hide_native_caption_text_and_icon(&w);
    }
    let _ = custom_frame;
    ctx.data_mut(|d| d.insert_temp(memo, want));
}
