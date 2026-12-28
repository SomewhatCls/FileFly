//! Several windows over one core: swapping a window into `Explorer::win`, creating and closing windows,
//! and the host frame that shows them all.
//!
//! `windows[0]` IS the root OS window (`ViewportId::ROOT`), and every additional window (`windows[1..]`)
//! is a deferred viewport of it (`show_viewport_deferred`), so there is never a hidden root window (which
//! shows up as a ghost frame on Linux/Wayland) and never two roots. If `windows[0]` is closed while other
//! windows remain open, `close_window` cancels the OS close on `ROOT` and promotes `windows[1]` into `ROOT`
//! in memory (keeping `Core` and all running file operations untouched). Closing the last window runs the
//! clean quit sequence (`Explorer::quit`).
//!
//! Which repaint request reaches whom (`Context::request_repaint` called while a window is being drawn only
//! repaints that window):
//!  * what changes the list of windows, queued cross-window work, incoming peer handovers (`host_waker`), and
//!    settings that rebuild windows need a host frame on `ROOT`: `wake_host`;
//!  * background threads whose results only show in open windows wake every window directly (`wake_windows`),
//!    and each window pass applies what they reported (`pump_core`);
//!  * a window that changes what other windows show asks for them itself (`repaint_other_windows`).

use crate::prelude::*;

/// The viewports of all windows, for wake-ups from background threads (see `Explorer::wake_windows`).
static WINDOW_IDS: std::sync::Mutex<Vec<egui::ViewportId>> = std::sync::Mutex::new(Vec::new());
use std::cell::Cell as StdCell;

thread_local! {
    /// Serial of the window being drawn (set by `with_window`, 0 outside of one).
    static DRAWING: StdCell<u64> = const { StdCell::new(0) };
    /// True while `show_viewport` runs: a failed window creation is expected and handled there.
    static VIEWPORT_MAY_FAIL: StdCell<bool> = const { StdCell::new(false) };
}

/// What egui panics with when eframe could not run a viewport's callback (see `show_viewport`).
const NO_CALLBACK: &str = "the user callback was never called";

/// Whether the panic described by `message` is the failed window creation that `show_viewport` handles itself.
/// The panic hook uses it to stay quiet about that one (and only that one: it would otherwise fill `crash.log`).
pub(crate) fn is_handled_viewport_failure(message: &str) -> bool {
    message.contains(NO_CALLBACK) && VIEWPORT_MAY_FAIL.with(|f| f.get())
}

/// `Context::show_viewport_immediate` that survives a frame in which the OS window cannot be created. eframe
/// creates windows only while it holds the event loop, and a frame painted for the invisible host window does not
/// always (a timer woke the loop instead of an event): egui then panics ("the user callback was never called").
/// Here that frame shows nothing, a repaint is requested (it arrives as an event, with the event loop), and the
/// window is created in the frame after. None when that happened. Any other panic goes on as it was.
pub(crate) fn show_viewport<T>(
    ctx: &egui::Context,
    id: egui::ViewportId,
    builder: egui::ViewportBuilder,
    callback: impl FnMut(&mut Ui, egui::ViewportClass) -> T,
) -> Option<T> {
    let outer = VIEWPORT_MAY_FAIL.with(|f| f.replace(true)); // dialogs nest inside windows: restore, don't clear
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.show_viewport_immediate(id, builder, callback)));
    VIEWPORT_MAY_FAIL.with(|f| f.set(outer));
    match result {
        Ok(value) => Some(value),
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or_default();
            if !message.contains(NO_CALLBACK) {
                std::panic::resume_unwind(payload);
            }
            ctx.request_repaint();
            None
        }
    }
}

/// Serial of the window currently being drawn (`0` outside `with_window`).
pub(crate) fn current_window_serial() -> u64 {
    DRAWING.with(|d| d.get())
}

/// An egui id for temp data of the window being drawn. egui's data store is shared by all windows, so a key that
/// is not namespaced by window would be clobbered by the next window drawn. Only valid inside `with_window`.
pub(crate) fn win_id(key: impl Hash + std::fmt::Debug) -> Id {
    Id::unique((current_window_serial(), key))
}

/// The start title of window `serial`: unique, so its OS window can be found (`find_window`) and given the
/// backdrop and OS drag. Replaced by the real title as soon as the handle is known.
pub(crate) fn window_token(serial: u64) -> String {
    format!("FileFly #{serial}")
}

/// What the OS window of a new window is created with. `pos` overrides the saved position; only the first
/// window (the session owner) restores its saved position and maximized state.
pub(crate) fn window_builder(
    saved: &Settings,
    pos: Option<[f32; 2]>,
    icon: Arc<egui::IconData>,
    first: bool,
    serial: u64,
) -> egui::ViewportBuilder {
    let size = saved
        .window_size
        .filter(|s| s[0] >= 520.0 && s[1] >= 340.0 && s[0] <= 10000.0 && s[1] <= 10000.0)
        .unwrap_or([1180.0, 760.0]);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(window_token(serial))
        .with_inner_size(size)
        .with_min_inner_size([520.0, 340.0])
        .with_resizable(true)
        .with_decorations(!saved.custom_frame)
        .with_transparent(TransparencyEffect::use_transparent_viewport()) // required for Mica/Acrylic and Linux rounded corners
        .with_icon(icon);
    if let Some(p) = pos {
        viewport = viewport.with_position(p);
    } else if first {
        if let Some(p) = saved.window_pos.filter(|p| window_pos_is_sane(*p)) {
            viewport = viewport.with_position(p);
        }
        if saved.maximized {
            viewport = viewport.with_maximized(true);
        }
    }
    viewport
}

/// Every window, the swapped-in one (`cur`) included. A free function so callers can keep borrowing
/// `Explorer::core` at the same time.
pub(crate) fn windows_mut<'a>(cur: Option<usize>, win: &'a mut Window, windows: &'a mut [Window]) -> Vec<&'a mut Window> {
    let mut current = Some(win);
    windows
        .iter_mut()
        .enumerate()
        .map(|(i, w)| if Some(i) == cur { current.take().expect("one swapped-in window") } else { w })
        .collect()
}

impl Explorer {
    /// Swaps window `i` into `self.win`. Not nestable: pair with `end_window`.
    pub(crate) fn begin_window(&mut self, i: usize) {
        debug_assert!(self.cur.is_none(), "windows cannot be nested");
        std::mem::swap(&mut self.win, &mut self.windows[i]);
        self.cur = Some(i);
        DRAWING.with(|d| d.set(self.win.serial));
    }

    /// Puts the window back into `windows` and leaves the placeholder in `win`.
    pub(crate) fn end_window(&mut self) {
        if let Some(i) = self.cur.take() {
            std::mem::swap(&mut self.win, &mut self.windows[i]);
        }
        DRAWING.with(|d| d.set(0));
    }

    /// Runs `f` with window `i` as `self.win`. Nothing in `f` may call `with_window` again: work that
    /// involves another window goes through `Explorer::pending`.
    pub(crate) fn with_window<R>(&mut self, i: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        self.begin_window(i);
        let r = f(self);
        self.end_window();
        r
    }

    /// Every window, the swapped-in one included.
    pub(crate) fn each_window(&self) -> Vec<&Window> {
        let cur = self.cur;
        self.windows.iter().enumerate().map(|(i, w)| if Some(i) == cur { &self.win } else { w }).collect()
    }

    /// Every window, the swapped-in one included.
    pub(crate) fn each_window_mut(&mut self) -> Vec<&mut Window> {
        windows_mut(self.cur, &mut self.win, &mut self.windows)
    }

    pub(crate) fn window_index(&self, serial: u64) -> Option<usize> {
        self.each_window().iter().position(|w| w.serial == serial)
    }

    /// Index of the window that owns tab `id` (tab ids are unique across windows: `Core::next_tab_id`).
    pub(crate) fn tab_owner(&self, id: u64) -> Option<usize> {
        self.each_window().iter().position(|w| w.tabs.iter().any(|t| t.id == id))
    }

    /// Whether the window being drawn is the one that last had the focus (see `Explorer::focus`).
    pub(crate) fn is_focus_window(&self) -> bool {
        self.win.serial == self.focus
    }

    /// The first window owns the saved session and window geometry. When it closes the next one takes over.
    pub(crate) fn owns_session(&self) -> bool {
        self.cur == Some(0)
    }

    /// Opens a new window showing `dir`, at `at` (screen points) when given. Takes the focus.
    pub(crate) fn open_window(&mut self, dir: PathBuf, at: Option<(f32, f32)>) {
        let serial = self.next_window;
        self.next_window += 1;
        let id = self.core.next_tab_id;
        self.core.next_tab_id += 1;
        self.push_window(serial, Tab::new(id, dir), at);
    }

    /// Adds window `serial` holding `tab`. Safe to call from inside a window frame.
    fn push_window(&mut self, serial: u64, tab: Tab, at: Option<(f32, f32)>) {
        let icon = self.icon.clone().unwrap_or_default();
        let builder = window_builder(&self.core.settings, at.map(|(x, y)| [x, y]), icon, false, serial);
        let w = Window::new(serial, tab, &self.core.settings, self.ctx.clone(), builder);
        self.windows.push(w);
        self.sync_window_ids();
        self.focus = serial;
        // Its first frame loads the tab and registers its folder (`fresh`, see `window_frame`). The host frame
        // declares the new window.
        self.wake_host();
    }

    /// Removes window `serial`. Operations are not touched: they belong to the core. Runs the quit
    /// sequence when it was the last window. When `windows[0]` (`ViewportId::ROOT`) is closed while
    /// other windows remain open, `windows[1]` is promoted into `ROOT` so there is never a hidden root
    /// window and never two roots.
    pub(crate) fn close_window(&mut self, serial: u64) {
        debug_assert!(self.cur.is_none(), "close_window must be called outside with_window");
        let Some(i) = self.window_index(serial) else { return };
        if self.windows.len() == 1 {
            self.quit();
        }
        let removed = self.windows.remove(i);
        for tab in removed.tabs {
            if let Some(op_id) = tab.archive_open_op {
                if let Some(op) = self.core.ops.iter_mut().find(|o| o.id == op_id) {
                    op.cancelling = true;
                    op.progress.cancel.store(true, AO::Relaxed);
                }
            }
        }
        icons_drop_window(serial);

        #[cfg(not(windows))]
        if i == 0 {
            // Linux/macOS: promote the next window into `ViewportId::ROOT`, reusing `ROOT`'s OS
            // window handle and GL context while hiding the promoted window's old deferred window.
            let promoted = &mut self.windows[0];
            let old_vid = promoted.vid;
            let old_native = promoted.native.take();
            if let Some(n) = &old_native {
                hide_window(n);
            }
            let info = self
                .ctx
                .input(|inp| inp.raw.viewports.get(&old_vid).cloned())
                .unwrap_or_else(|| self.ctx.input_for(old_vid, |inp| inp.viewport().clone()));
            promoted.vid = egui::ViewportId::ROOT;
            promoted.declared = true;
            promoted.native = removed.native;
            promoted.backdrop_transparency = removed.backdrop_transparency;
            promoted.backdrop_start = removed.backdrop_start;
            promoted.backdrop_retries = removed.backdrop_retries;
            promoted.last_title.clear();
            promoted.own_info = None;

            let mini = info.minimized.unwrap_or(false);
            let maxi = info.maximized.unwrap_or(false);
            self.ctx
                .send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Minimized(mini));
            self.ctx
                .send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Maximized(maxi));
            if !mini && !maxi {
                if let Some(r) = info.inner_rect {
                    self.ctx.send_viewport_cmd_to(
                        egui::ViewportId::ROOT,
                        egui::ViewportCommand::InnerSize(r.size()),
                    );
                }
                if let Some(r) = info.outer_rect {
                    self.ctx.send_viewport_cmd_to(
                        egui::ViewportId::ROOT,
                        egui::ViewportCommand::OuterPosition(r.min),
                    );
                }
            }
            if !mini {
                self.ctx
                    .send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
            }
        } else if let Some(n) = &removed.native {
            hide_window(n);
        }
        #[cfg(windows)]
        if let Some(n) = &removed.native {
            hide_window(n);
        }

        self.host_sync_pending = true;
        self.sync_window_ids();
        if self.focus == serial {
            self.focus = self.windows[0].serial;
        }
        // The union of watched and scanned folders changed. The host frame stops declaring the closed window.
        self.start_indexing(false);
        self.wake_host();
    }

    /// The clean quit: vanish first, then save and stop everything, then end the process. The same sequence
    /// whatever route ends the app (last window closed, last tab closed). Never returns.
    pub(crate) fn quit(&mut self) -> ! {
        for w in self.each_window() {
            if let Some(n) = &w.native {
                hide_window(n);
            }
        }
        self.shutdown();
        terminate_now();
    }

    /// Starts every window's own state over around the same core (for settings that are only read when a window
    /// is set up). Nothing is stopped: operations keep running and keep their locks. Safe to call from inside a
    /// window frame: the work is done at the start of the next host frame.
    pub(crate) fn refresh_windows(&mut self) {
        self.core.settings.session = self.session_snapshot();
        save_settings(&self.core.settings);
        self.refresh_pending = true;
        self.wake_host();
    }

    /// Work queued by windows that involves other windows (tab moves, merges).
    fn run_pending(&mut self) {
        for cmd in std::mem::take(&mut self.pending) {
            match cmd {
                WinCmd::MoveTab { from, tab, to, at } => self.transfer_tab(from, tab, to, at),
                WinCmd::MergeWindow { from, to } => {
                    let Some(fi) = self.window_index(from) else { continue };
                    let ids: Vec<u64> = self.windows[fi].tabs.iter().map(|t| t.id).collect();
                    for id in ids {
                        self.transfer_tab(from, id, Some(to), None);
                    }
                    self.close_window(from);
                }
            }
        }
    }

    /// Moves a tab, with all its state, between windows (or into a new one). Does nothing for a special tab
    /// (Settings, Recycle Bin: they belong to their window) or when either window is gone.
    fn transfer_tab(&mut self, from: u64, tab: u64, to: Option<u64>, at: Option<(f32, f32)>) {
        let Some(fi) = self.window_index(from) else { return };
        let target = match to {
            Some(s) => match self.window_index(s) {
                Some(i) => Some(i),
                None => return,
            },
            None => None,
        };
        if target == Some(fi) {
            return;
        }
        let Some(ti) = self.windows[fi].tabs.iter().position(|t| t.id == tab) else { return };
        if self.windows[fi].tabs[ti].special() {
            return;
        }
        let only = self.windows[fi].tabs.len() == 1;
        if only && target.is_none() {
            return; // the only tab already is a window of its own
        }
        // Take the tab out; the source keeps at least one tab (a merge closes it right after).
        let moved_active = ti == self.windows[fi].active;
        let moved = {
            let w = &mut self.windows[fi];
            let t = w.tabs.remove(ti);
            if let Some(tiles) = w.tiles.take() {
                w.tiles = remove_leaf(tiles, t.id);
            }
            if w.tabs.is_empty() {
                w.tabs.push(Tab::new(0, t.dir.clone())); // placeholder: the window is closed by the caller
                w.active = 0;
            } else {
                w.active = w.active.min(w.tabs.len() - 1);
                if ti < w.active {
                    w.active -= 1;
                }
            }
            t
        };
        if !only {
            self.with_window(fi, |ex| {
                let switched_in_tiles = ex.fix_tiles();
                if !switched_in_tiles {
                    ex.on_active_changed();
                    if moved_active {
                        ex.refresh_tab(ex.win.active, None);
                    }
                }
            });
        }
        match target {
            Some(i) => {
                let serial = self.windows[i].serial;
                self.windows[i].tabs.push(moved);
                self.windows[i].active = self.windows[i].tabs.len() - 1;
                self.focus = serial;
                self.with_window(i, |ex| {
                    let switched_in_tiles = ex.fix_tiles();
                    if !switched_in_tiles {
                        ex.on_active_changed();
                        ex.refresh_tab(ex.win.active, None);
                    }
                    ex.win.ui.send_viewport_cmd_to(ex.win.vid, egui::ViewportCommand::Focus);
                });
            }
            None => {
                let already_loaded = moved.load_gen > 0;
                let serial = self.next_window;
                self.next_window += 1;
                self.push_window(serial, moved, at);
                if already_loaded {
                    let new_i = self.windows.len() - 1;
                    self.with_window(new_i, |ex| ex.refresh_tab(0, None));
                }
            }
        }
    }

    /// Wakes the host frame, which declares the windows. (`Context::request_repaint` would only repaint the window
    /// being drawn when it is called from inside one.)
    pub(crate) fn wake_host(&self) {
        self.ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    /// Repaints every window, from any thread, after `delay`. This is how background results reach the screen:
    /// each window pass applies them first (`window_pass`), so they never wait for the host frame, which the
    /// hidden root window gets only a few times a second. Before the first host frame there is no list of
    /// windows yet; the host is woken instead.
    pub(crate) fn wake_windows(ctx: &egui::Context, delay: Duration) {
        let ids = WINDOW_IDS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if ids.is_empty() {
            ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT);
        }
        for id in ids {
            repaint_window(ctx, id, delay);
        }
    }

    /// Publishes the current windows for `wake_windows`.
    fn sync_window_ids(&self) {
        *WINDOW_IDS.lock().unwrap_or_else(|e| e.into_inner()) = self.windows.iter().map(|w| w.vid).collect();
    }

    /// Repaints every window (the one being drawn included), each on its own.
    pub(crate) fn repaint_all_windows(&self, ctx: &egui::Context) {
        for w in &self.windows {
            repaint_window(ctx, w.vid, Duration::ZERO);
        }
        if self.ops_builder.is_some() {
            repaint_window(ctx, ops_viewport_id(), Duration::ZERO);
        }
        if self.format_builder.is_some() {
            repaint_window(ctx, format_viewport_id(), Duration::ZERO);
        }
    }

    /// Repaints every window but `serial`.
    fn repaint_other_windows(&self, ctx: &egui::Context, serial: u64) {
        for w in self.windows.iter().filter(|w| w.serial != serial) {
            ctx.request_repaint_of(w.vid);
        }
    }

    /// Whether viewport `vid` has a pending OS close request (`ViewportEvent::Close`) in the
    /// root context's latest `RawInput::viewports` snapshot. eframe skips deferred callbacks for
    /// minimized windows, so checking here catches taskbar closes without waiting for restore.
    pub(crate) fn viewport_close_requested(ctx: &egui::Context, vid: egui::ViewportId) -> bool {
        ctx.input(|i| i.raw.viewports.get(&vid).is_some_and(|v| v.close_requested()))
    }

    /// Whether `ViewportId::ROOT` needs a full `ui` pass even when it and every window are occluded or
    /// minimized: an incoming peer handover, queued cross-window work, a pending refresh, a child window
    /// not yet declared to eframe, a minimized window whose OS close was requested (e.g. from the taskbar),
    /// or a deferred tool window needing to open or close.
    pub(crate) fn needs_host_frame(&self, ctx: &egui::Context) -> bool {
        #[cfg(windows)]
        let deferred_start = 0;
        #[cfg(not(windows))]
        let deferred_start = 1;
        self.core.peers.has_inbox()
            || !self.pending.is_empty()
            || self.refresh_pending
            || self.root_close_pending
            || self.host_sync_pending
            || self.windows.iter().skip(deferred_start).any(|w| !w.declared)
            || self.windows.iter().any(|w| Self::viewport_close_requested(ctx, w.vid))
            || self.ops_window_needs_sync()
            || self.format_window_needs_sync()
    }

    /// One host frame on `ViewportId::ROOT`: shared bookkeeping, drawing `windows[0]` directly on
    /// Linux/macOS, and declaring deferred Explorer windows and tool windows.
    pub(crate) fn host_frame(&mut self, ui: &mut Ui, shared: &Arc<std::sync::Mutex<Explorer>>) {
        let ctx = ui.ctx().clone();
        self.ctx = ctx.clone();
        self.host_sync_pending = false;

        let had_pending = !self.pending.is_empty();
        self.run_pending();
        self.pump_core();
        let fonts_changed = sync_fonts(&ctx);

        let refreshed = std::mem::take(&mut self.refresh_pending);
        if refreshed {
            for w in &mut self.windows {
                w.refresh_shell(&self.core.settings);
            }
            #[cfg(not(windows))]
            {
                // `ROOT` is not updated via `show_viewport_deferred`'s builder, so patch its decorations directly.
                ctx.send_viewport_cmd_to(
                    egui::ViewportId::ROOT,
                    egui::ViewportCommand::Decorations(!self.core.settings.custom_frame),
                );
            }
            if let Some(builder) = self.ops_builder.take() {
                self.ops_builder = Some(builder.with_decorations(!self.core.settings.custom_frame));
            }
            if let Some(builder) = self.format_builder.take() {
                self.format_builder = Some(builder.with_decorations(!self.core.settings.custom_frame));
            }
            self.apply_render_settings();
        }

        #[cfg(not(windows))]
        {
            // Handle OS close requests for `ROOT` (`windows[0]`). When other windows remain open, cancel
            // the OS close on `ROOT` and promote `windows[1]` into `ROOT` before drawing this frame.
            let root_close = std::mem::take(&mut self.root_close_pending)
                || Self::viewport_close_requested(&ctx, egui::ViewportId::ROOT);
            if root_close {
                if self.windows.len() > 1 {
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::CancelClose);
                }
                let root_serial = self.windows[0].serial;
                self.close_window(root_serial);
            }
        }

        #[cfg(windows)]
        let deferred_start = 0;
        #[cfg(not(windows))]
        let deferred_start = 1;
        // Minimized deferred viewports do not run their own UI callback in eframe, so a taskbar
        // close request (`ViewportEvent::Close`) would otherwise wait until the window is restored.
        let closing_children: Vec<u64> = self
            .windows
            .iter()
            .skip(deferred_start)
            .filter(|w| Self::viewport_close_requested(&ctx, w.vid))
            .map(|w| w.serial)
            .collect();
        for serial in closing_children {
            self.close_window(serial);
        }

        #[cfg(not(windows))]
        {
            // Draw `windows[0]` (`ViewportId::ROOT`) directly in this pass.
            let root_serial = self.windows[0].serial;
            icons_begin_window(&ctx, root_serial);
            if ui.input(|inp| inp.focused) && self.focus != root_serial {
                self.focus = root_serial;
                self.repaint_other_windows(&ctx, root_serial);
            }
            let _ = self.with_window(0, |ex| ex.window_frame(ui));
        }

        let had_new_pending = !self.pending.is_empty();
        if had_new_pending {
            self.run_pending();
        }

        self.sync_window_ids();
        // Declares all deferred Explorer windows (a window that is no longer declared is closed).
        for w in self.windows.iter_mut().skip(deferred_start) {
            w.declared = true;
            let (serial, vid, builder) = (w.serial, w.vid, w.builder.clone());
            let shared = Arc::clone(shared);
            ctx.show_viewport_deferred(vid, builder, move |ui, _class| {
                let mut ex = shared.lock().unwrap_or_else(|e| e.into_inner());
                ex.window_pass(serial, ui);
            });
        }
        self.declare_ops_window(&ctx, shared);
        self.declare_format_window(&ctx, shared);

        // Only wake secondary windows when something global changed (not on normal `ROOT` input/resize frames).
        if refreshed || fonts_changed || had_pending || had_new_pending {
            self.repaint_all_windows(&ctx);
        }
    }

    /// One pass of window `serial`, run by egui when that window (and no other) has something to do.
    fn window_pass(&mut self, serial: u64, ui: &mut Ui) {
        // What background threads reported (folder listings, sizes, file changes) and the icons they loaded are
        // applied here, by whichever window runs first. Waiting for the host frame would delay them: the hidden
        // root window is repainted only a few times a second.
        self.pump_core();
        let Some(i) = self.window_index(serial) else { return }; // closed since it was declared
        let ctx = ui.ctx().clone();
        icons_begin_window(&ctx, serial);
        // Font fallbacks are global; they apply from the next pass on, in every window.
        if sync_fonts(&ctx) {
            self.repaint_all_windows(&ctx);
        }
        // The host frame used to decide this for all windows before drawing any (see `Explorer::focus`).
        if ui.input(|inp| inp.focused) && self.focus != serial {
            self.focus = serial;
            self.repaint_other_windows(&ctx, serial); // the shared dialogs move to the focused window
        }
        let close = self.with_window(i, |ex| ex.window_frame(ui));
        if close {
            self.close_window(serial);
        }
        if !self.pending.is_empty() || self.ops_window_needs_sync() || self.format_window_needs_sync() {
            self.wake_host(); // tab moves, merges, and deferred tool windows open/close run in the host frame
        }
    }

    /// Looks the OS window up by its start title, once it exists, and applies the real title.
    fn track_native(&mut self) {
        if self.win.native.is_some() {
            return;
        }
        if let Some(n) = find_window(&window_token(self.win.serial)) {
            set_taskbar_icon(&n);
            if self.win.use_custom_window_frame {
                if legacy_wgl_custom_frame() {
                    strip_legacy_frame_styles(&n);
                }
            } else {
                hide_native_caption_text_and_icon(&n);
            }
            self.win.native = Some(n);
            self.win.last_title.clear(); // makes the title code set the real title
            #[cfg(all(windows, feature = "msstore-updater"))]
            if std::mem::take(&mut self.core.pending_startup_update_check) {
                self.check_for_update(true);
            }
        } else {
            self.win.ui.request_repaint();
        }
    }

    /// After a live frame change (`Window::refresh_shell`) the OS window's client area changes without any resize
    /// event reaching eframe, so its GL surface keeps the old size and the desktop compositor stretches the
    /// picture (and the pointer no longer matches what is drawn). A real size change makes eframe resize the
    /// surface: once the frame change has landed, grow the window by one point and put it back.
    fn settle_surface(&mut self, ctx: &egui::Context) {
        let Some(state) = self.win.reshape.take() else { return };
        if let Some(n) = &self.win.native {
            if self.win.use_custom_window_frame {
                restore_native_caption_text_and_icon(n);
                if legacy_wgl_custom_frame() {
                    strip_legacy_frame_styles(n);
                }
            } else {
                hide_native_caption_text_and_icon(n);
            }
        }
        let (size, maximized) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect.map(|r| r.size()), v.maximized.unwrap_or(false) || v.fullscreen.unwrap_or(false))
        });
        self.win.reshape = match state {
            // `host_frame` applies the updated `builder.with_decorations(...)` before `window_pass`
            // runs, so `inner_rect` has often already changed before `window_pass` sees it. Wait 2
            // frames for `set_decorations` to settle, then force a surface/frame resync.
            Reshape::Wait { frames } if frames < 2 => {
                ctx.request_repaint();
                Some(Reshape::Wait { frames: frames + 1 })
            }
            Reshape::Wait { .. } => {
                if maximized {
                    if let Some(n) = &self.win.native {
                        nudge_frame(n);
                    }
                    None
                } else if let Some(size) = size {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size + egui::vec2(1.0, 1.0)));
                    ctx.request_repaint();
                    Some(Reshape::Restore(size))
                } else {
                    None
                }
            }
            Reshape::Restore(original) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(original));
                None
            }
        };
    }

    /// One frame of the window that is swapped in, inside its viewport. Returns whether the user closed it.
    fn window_frame(&mut self, ui: &mut Ui) -> bool {
        let ctx = ui.ctx().clone();
        self.track_native();
        self.settle_surface(&ctx);
        if std::mem::take(&mut self.win.fresh) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.on_active_changed();
        }
        // The OS resize loop swallows the button release: forget the pointer state instead (see `chrome.rs`).
        if ctx.data_mut(|d| d.remove_temp::<bool>(win_id("pointer_reset"))).unwrap_or(false) {
            ctx.input_mut(|i| i.pointer = Default::default());
        }

        let native = self.win.native.take();
        self.sync_system(&ctx, native.as_ref());
        self.win.native = native;
        self.track_window(&ctx);
        let (focused, bounced) = ctx.input(|i| {
            let mut lost = false;
            let mut regained = false;
            for e in &i.events {
                match e {
                    egui::Event::WindowFocused(false) => lost = true,
                    egui::Event::WindowFocused(true) if lost => regained = true,
                    _ => {}
                }
            }
            (i.focused, regained)
        });
        let focus_regained = (self.win.was_focused == Some(false) && focused)
            || (self.win.was_focused.is_some() && bounced);
        if focused || self.win.was_focused.is_some() {
            self.win.was_focused = Some(focused);
        }

        let resize_cursor = if self.win.use_custom_window_frame {
            handle_resize(&ctx, &self.win.m)
        } else {
            None
        };
        if self.win.vid != egui::ViewportId::ROOT && ctx.input(|i| i.viewport().close_requested()) {
            // This frame draws nothing, and eframe presents it before it applies any viewport command (so
            // `Visible(false)` would be one frame late): hide the OS window right now, or an empty backdrop shows.
            if let Some(n) = &self.win.native {
                hide_window(n);
            }
            return true;
        }

        // Load a fallback font the first time a script that needs one is on screen
        // (names are noted as listings arrive; typed text is checked here).
        {
            let tab = &self.win.tabs[self.win.active];
            note_name(&tab.address);
            note_name(&tab.search);
            if let Some(r) = &tab.rename {
                note_name(&r.text);
            }
        }

        // Load tabs that are on screen but have never been read (restored session), or refresh
        // every visible tab (including Recycle Bin and all tiled panes) when regaining OS focus.
        for ti in self.visible_tabs() {
            if focus_regained {
                self.refresh_tab(ti, Some(Duration::from_secs(1)));
            } else if self.win.tabs[ti].load_gen == 0 {
                self.load_tab(ti);
            }
        }

        // Collect actions triggered by the UI and shortcuts.
        let mut actions: Vec<Action> = Vec::new();
        if !self.is_update_blocking() {
            self.collect_shortcuts(ui, &mut actions);
        }

        if self.win.tab_drag.is_some() {
            self.draw_backdrop_blur(ui);
        } else if let Some(b) = self.blur.as_mut() {
            b.release(); // frees the textures when no drag is active
        }
        self.draw_interface(ui, &mut actions);
        self.drive_item_drag(ui, &mut actions);
        self.handle_dropped_files(ui);
        if let Some(cursor) = resize_cursor {
            ctx.set_cursor_icon(cursor);
        }

        self.ui_props(ui);
        self.ui_confirm(ui);
        self.ui_picker(ui);
        self.ui_whats_new(ui);
        self.ui_update(ui);
        // Immediate dialogs that belong to no window (paste and restore questions): shown by the focused
        // window only, as its child windows, so a question never appears twice. (File operations live
        // in their own deferred viewport declared in `host_frame`.)
        if self.is_focus_window() {
            self.ui_conflict(&ctx);
            self.ui_restore_conflict(&ctx);
        }

        for action in actions {
            self.apply(action);
        }

        self.save_session_if_owner(ui);

        // Save column widths as soon as a resize drag ends, not only on a clean exit.
        {
            let id = win_id("saved_col_widths");
            let cols = self.core.settings.col_widths;
            match ui.data(|d| d.get_temp::<[f32; 3]>(id)) {
                None => {
                    ui.data_mut(|d| d.insert_temp(id, cols));
                }
                Some(prev) if prev != cols && !ui.input(|i| i.pointer.any_down()) => {
                    save_settings(&self.core.settings);
                    ui.data_mut(|d| d.insert_temp(id, cols));
                }
                _ => {}
            }
        }

        // Update the title after applying actions, so tab changes can update the title in the same UI pass.
        // Until the OS window is found the start title stays (it is how the window is found).
        if self.win.native.is_some() {
            let title = format!(
                "{} – FileFly{}",
                self.win.tabs[self.win.active].title(),
                if is_elevated() { " (Administrator)" } else { "" }
            );
            if title != self.win.last_title {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
                self.win.last_title = title;
            }
        }
        false
    }

    /// Keeps the session current, and writes it to disk a second after the last change (the clean-exit save
    /// also includes it). Only the first window does: a session is one list of tabs.
    fn save_session_if_owner(&mut self, ui: &Ui) {
        if self.win.session_ended || self.core.settings.session_readonly || !self.owns_session() {
            return;
        }
        const CHECK_INTERVAL: Duration = Duration::from_millis(250);
        let id = win_id("saved_session");
        let now = Instant::now();
        let existing = ui.data(|d| d.get_temp::<(Session, Instant, Session, Instant)>(id));
        if let Some((_, _, _, last_check)) = &existing {
            let elapsed = now.duration_since(*last_check);
            if elapsed < CHECK_INTERVAL {
                ui.ctx().request_repaint_after(CHECK_INTERVAL - elapsed);
                return;
            }
        }
        let snap = self.session_snapshot();
        let (mut seen, mut at, mut saved, _) = existing
            .unwrap_or_else(|| (snap.clone(), now, snap.clone(), now));
        if snap != seen {
            seen = snap.clone();
            at = now;
        }
        self.core.settings.session = snap;
        if seen != saved {
            if at.elapsed() >= Duration::from_secs(1) {
                save_settings(&self.core.settings);
                saved = seen.clone();
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(1100));
            }
        }
        ui.data_mut(|d| {
            d.insert_temp(id, (seen, at, saved, now));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(serial: u64) -> Window {
        let s = Settings::default();
        Window::new(serial, Tab::new(serial, PathBuf::from("C:/")), &s, egui::Context::default(), egui::ViewportBuilder::default())
    }

    #[test]
    fn the_swapped_in_window_is_listed_in_its_own_slot() {
        let mut current = window(2);
        let mut rest = vec![window(1), window(0), window(3)]; // slot 1 holds the placeholder of `current`
        let serials: Vec<u64> = windows_mut(Some(1), &mut current, &mut rest).iter().map(|w| w.serial).collect();
        assert_eq!(serials, [1, 2, 3]);
    }

    #[test]
    fn without_a_swapped_in_window_every_slot_is_real() {
        let mut placeholder = window(0);
        let mut all = vec![window(1), window(2)];
        let serials: Vec<u64> = windows_mut(None, &mut placeholder, &mut all).iter().map(|w| w.serial).collect();
        assert_eq!(serials, [1, 2]);
    }

    /// Runs `show_viewport` for one viewport inside a real egui pass (egui has no fonts outside of one).
    fn viewport(ctx: &egui::Context) -> Option<()> {
        ctx.set_embed_viewports(false); // as under eframe: viewports are real windows made by the backend
        let mut shown = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |_ui| {
            shown = show_viewport(ctx, egui::ViewportId::from_hash_of("t"), egui::ViewportBuilder::default(), |_ui, _class| ());
        });
        out.textures_delta.clear();
        shown
    }

    #[test]
    fn a_window_that_could_not_be_created_this_frame_is_skipped_not_fatal() {
        let ctx = egui::Context::default();
        // eframe without the event loop: the viewport's callback is never run.
        egui::Context::set_immediate_viewport_renderer(|_ctx, _viewport| {});
        assert!(viewport(&ctx).is_none());
        assert!(!is_handled_viewport_failure("the user callback was never called"), "outside show_viewport nothing is handled");
        assert!(viewport(&ctx).is_none(), "and it can be tried again");
    }

    #[test]
    #[should_panic(expected = "boom")]
    fn any_other_panic_still_goes_on() {
        let ctx = egui::Context::default();
        egui::Context::set_immediate_viewport_renderer(|_ctx, _viewport| panic!("boom"));
        let _ = viewport(&ctx);
    }

    #[test]
    fn window_ids_are_namespaced_by_the_window_being_drawn() {
        DRAWING.with(|d| d.set(1));
        let a = win_id("saved_session");
        DRAWING.with(|d| d.set(2));
        let b = win_id("saved_session");
        DRAWING.with(|d| d.set(0));
        assert_ne!(a, b);
        assert_eq!(a, { DRAWING.with(|d| d.set(1)); let x = win_id("saved_session"); DRAWING.with(|d| d.set(0)); x });
    }

    #[test]
    fn minimized_child_close_request_is_visible_from_root_logic_pass() {
        let ctx = egui::Context::default();
        let child = egui::ViewportId::from_hash_of(("window", 42u64));
        let mut raw = egui::RawInput::default();
        raw.viewports.insert(
            child,
            egui::ViewportInfo {
                minimized: Some(true),
                events: vec![egui::ViewportEvent::Close],
                ..Default::default()
            },
        );
        let mut seen = false;
        let _ = ctx.run_logic(&raw, |ctx| {
            seen = Explorer::viewport_close_requested(ctx, child);
        });
        assert!(seen, "root logic pass must see ViewportEvent::Close on a minimized child viewport");
    }

    #[test]
    fn closing_first_window_preserves_root_invariant() {
        let mut ex = Explorer::new(Some(PathBuf::from(".")), None, Arc::new(egui::IconData::default()));
        let first_serial = ex.windows[0].serial;
        #[cfg(windows)]
        {
            assert_ne!(ex.windows[0].vid, egui::ViewportId::ROOT);
            assert!(!ex.windows[0].declared);
        }
        #[cfg(not(windows))]
        {
            assert_eq!(ex.windows[0].vid, egui::ViewportId::ROOT);
            assert!(ex.windows[0].declared);
        }

        ex.open_window(PathBuf::from("."), None);
        assert_eq!(ex.windows.len(), 2);
        let second_serial = ex.windows[1].serial;
        let second_vid = ex.windows[1].vid;
        assert_ne!(second_vid, egui::ViewportId::ROOT);

        ex.close_window(first_serial);
        assert_eq!(ex.windows.len(), 1);
        assert_eq!(ex.windows[0].serial, second_serial);
        #[cfg(windows)]
        {
            // Windows: every visible window keeps its own deferred viewport (no HWND swap).
            assert_eq!(ex.windows[0].vid, second_vid);
            assert!(ex.host_sync_pending);
        }
        #[cfg(not(windows))]
        {
            // Linux/macOS: the surviving window is promoted into the single ROOT.
            assert_eq!(ex.windows[0].vid, egui::ViewportId::ROOT);
            assert!(ex.windows[0].declared);
            let root_count = ex.windows.iter().filter(|w| w.vid == egui::ViewportId::ROOT).count();
            assert_eq!(root_count, 1, "there must always be exactly one ROOT window");
        }

        ex.core.peers.shutdown();
    }
}

/// Repaints window `vid` after `d`. A window that is neither focused nor the last focused one is held to
/// one frame a second: `pump_core` still applies every result to its tabs, so it shows current values
/// whenever it is redrawn (and at once on regaining focus, which egui repaints for by itself).
pub(crate) fn repaint_window(ctx: &egui::Context, vid: egui::ViewportId, d: Duration) {
    let d = if window_is_live(ctx, vid) { d } else { d.max(Duration::from_secs(1)) };
    ctx.request_repaint_after_for(d, vid);
}
