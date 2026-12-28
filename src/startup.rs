//! Process start-up: command line and the host app around `eframe::run_native`.

use crate::peers::{join_or_lead, Joined};
use crate::prelude::*;

/// True if the physical-pixel rectangle touches any connected monitor.
#[cfg(windows)]
pub(crate) fn rect_touches_a_monitor(left: i32, top: i32, right: i32, bottom: i32) -> bool {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromRect(rc: *const Rect, flags: u32) -> isize;
    }
    const MONITOR_DEFAULTTONULL: u32 = 0;
    let rc = Rect { left, top, right, bottom };
    unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONULL) != 0 }
}

/// Other platforms: no monitor query is available, so assume the window is visible.
#[cfg(not(windows))]
pub(crate) fn rect_touches_a_monitor(_: i32, _: i32, _: i32, _: i32) -> bool {
    true
}

/// Rejects positions that are obviously not a real on-screen location (e.g. the -32000
/// the OS reports for a minimised window) before they are saved or restored.
pub(crate) fn window_pos_is_sane(p: [f32; 2]) -> bool {
    p.iter().all(|v| v.is_finite() && *v > -10_000.0 && *v < 20_000.0)
}

/// Path argument from the command line. Windows passes a drive root as `"D:\"`, which the argument
/// parser reads as an escaped quote and hands over as `D:"`; this restores the real path.
pub(crate) fn clean_path_arg(a: &std::ffi::OsStr) -> PathBuf {
    match a.to_str() {
        Some(s) if s.ends_with('"') => {
            let t = s.trim_end_matches('"');
            if t.len() == 2 && t.ends_with(':') {
                PathBuf::from(format!("{t}\\"))
            } else {
                PathBuf::from(t)
            }
        }
        _ => PathBuf::from(a),
    }
}

pub(crate) fn run() -> eframe::Result<()> {
    // The elevated helper (see elevate.rs) performs one file action and exits; it never shows a window.
    {
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        if args.first().and_then(|a| a.to_str()) == Some("--admin-op") {
            std::process::exit(run_helper(&args[1..]));
        }
    }
    // The release build has no console, so a panic would otherwise vanish without a trace.
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write;
        if is_handled_viewport_failure(&info.to_string()) {
            return; // `show_viewport` retries the window next frame
        }
        let dir = app_dir();
        let _ = fs::create_dir_all(&dir);
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("crash.log"))
        {
            let _ = writeln!(
                f,
                "---- panic ----\n{info}\n{}\n",
                std::backtrace::Backtrace::force_capture()
            );
        }
    }));

    // Command line (used when a tab is dragged out into a window of its own).
    // `args_os`: `args()` panics on a non-Unicode folder name, and `--open` is a path.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut pos: Option<[f32; 2]> = None;
    let mut open_dir: Option<PathBuf> = None;
    let mut k = 0;
    while k < args.len() {
        match args[k].to_str().unwrap_or_default() {
            "--open" if k + 1 < args.len() => {
                open_dir = Some(clean_path_arg(&args[k + 1]));
                k += 1;
            }
            "--pos" if k + 1 < args.len() => {
                if let Some((x, y)) = args[k + 1].to_str().and_then(|a| a.split_once(',')) {
                    if let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>()) {
                        pos = Some([x, y]);
                    }
                }
                k += 1;
            }
            _ => {}
        }
        k += 1;
    }

    // Every start, with a folder (`--open`) or without (exe, Start menu, Store tile), joins a FileFly that already runs
    // with the same elevation: it opens a window there and this process ends. One process, one set of operations and
    // locks. Normal and elevated starts never join each other (see `peers`). Only when there is no such instance does
    // this process go on, as the instance; the lock it then holds makes the later starts hand over to it, so it must
    // live as long as the process (`_instance` is dropped when `run` returns).
    let _instance = match join_or_lead(&app_dir(), open_dir.as_deref(), is_elevated(), Duration::from_secs(3)) {
        Joined::Forwarded => return Ok(()),
        Joined::Lead(lock) => lock,
    };

    // Assumes main.rs is in src/ and logo.ico is in assets/.
    let rgba = image::load_from_memory(include_bytes!("../assets/logo.ico"))
        .expect("Could not load assets/logo.ico")
        .into_rgba8();
    let (width, height) = rgba.dimensions();
    let icon = Arc::new(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    });

    let explorer = Explorer::new(open_dir, pos, icon.clone());
    let host = host_options(&explorer.core.settings, pos, icon);
    eframe::run_native(
        "FileFly",
        host,
        Box::new(move |cc| {
            let mut ex = explorer;
            ex.attach(cc);
            Ok(Box::new(Host { ex: Arc::new(std::sync::Mutex::new(ex)) }))
        }),
    )
}

/// Options for the root OS window.
/// On Windows, `ViewportId::ROOT` is an invisible host viewport (never shown in the taskbar or
/// Alt+Tab) so every visible Explorer window is a symmetric deferred viewport that closes natively
/// with zero promotion/teleporting artifacts. On Linux/macOS, `windows[0]` IS `ViewportId::ROOT`
/// so KDE/GNOME never show a ghost taskbar frame.
#[cfg(windows)]
fn host_options(_saved: &Settings, _pos: Option<[f32; 2]>, _icon: Arc<egui::IconData>) -> eframe::NativeOptions {
    let viewport = egui::ViewportBuilder::default()
        .with_visible(false)
        .with_inner_size([1.0, 1.0])
        .with_decorations(false)
        .with_taskbar(false)
        .with_transparent(TransparencyEffect::use_transparent_viewport());
    eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: false, // Used for testing vsync impact on frame delivery.
            ..Default::default()
        },
        ..Default::default()
    }
}

#[cfg(not(windows))]
fn host_options(saved: &Settings, pos: Option<[f32; 2]>, icon: Arc<egui::IconData>) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: window_builder(saved, pos, icon, true, 1),
        renderer: eframe::Renderer::Glow,
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: false, // Used for testing vsync impact on frame delivery.
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The `eframe::App` of the root OS window (`windows[0]`): it owns the shared `Explorer`, draws
/// `windows[0]` directly, and declares secondary windows (`windows[1..]`) and tool windows as
/// deferred viewports so each window only paints when it has events or requests a repaint.
struct Host {
    ex: Arc<std::sync::Mutex<Explorer>>,
}

impl eframe::App for Host {
    /// Runs when eframe skips `ui` because `ROOT` and every child window are occluded or minimized:
    /// handle a taskbar close on `ROOT`, or ask for one paint pass when the host has pending work.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg_attr(windows, allow(unused_mut))]
        let mut ex = self.ex.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(not(windows))]
        if Explorer::viewport_close_requested(ctx, egui::ViewportId::ROOT) {
            if ex.windows.len() > 1 {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::CancelClose);
                ex.root_close_pending = true;
            } else {
                ex.quit();
            }
        }
        if ex.needs_host_frame(ctx) {
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        } else if let Some(delay) = ex.next_ops_window_wake() {
            ctx.request_repaint_after_for(delay + Duration::from_millis(10), egui::ViewportId::ROOT);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.ex.lock().unwrap_or_else(|e| e.into_inner()).host_frame(ui, &self.ex);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    /// The host ended without the last window going through `Explorer::quit` (for example the OS is
    /// shutting down): run the same clean-quit sequence, so operations and the journal are treated exactly
    /// like on a normal quit.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.ex.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
    }
}
