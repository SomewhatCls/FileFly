//! Popup dialogue Windows.

use crate::prelude::*;

impl Explorer {
    pub(crate) fn ui_confirm(&mut self, ui: &mut Ui) {
        let Some(c) = self.win.confirm.take() else { return };
        let (m, pal) = (self.win.m, self.win.pal);
        let mut choice = 0;
        let closed = dialog_shell_with_footer(
            ui,
            &m,
            &pal,
            "confirm",
            "Delete permanently?",
            true,
            window_corner_radius(ui.ctx(), self.win.use_custom_window_frame),
            m.accessibility_scale * 420.0,
            |ui| {
                ui.label(&c.text);
            },
            Some(Box::new(|ui| {
                // Right to left: Cancel ends up rightmost, like in a Windows dialog.
                if secondary_button(ui, &m, &pal, "Cancel").clicked() {
                    choice = 2;
                }
                if danger_button(ui, &m, &pal, "Delete").clicked() {
                    choice = 1;
                }
            })),
        );
        match (choice, closed) {
            (1, _) => {
                let ConfirmPurge { items, guard, .. } = c;
                self.run_job("Deleting permanently…", move || {
                    let _busy = guard; // stays busy until the purge has finished
                    trash_bin::purge(items).map(|_| String::new())
                });
            }
            // Cancel or X: `c` is dropped here, which releases the lock with it.
            (2, _) | (_, true) => {}
            _ => self.win.confirm = Some(c),
        }
    }

    /// "What's new": the release notes of this version from GitHub.
    pub(crate) fn ui_whats_new(&mut self, ui: &mut Ui) {
        let Some(state) = &self.win.whats_new else { return };
        let (m, pal) = (self.win.m, self.win.pal);
        let height = (ui.content_rect().height() * 0.6).clamp(m.accessibility_scale * 160.0, m.accessibility_scale * 520.0);
        let (mut retry, mut close) = (false, false);
        let failed = matches!(state, WhatsNew::Failed(_));
        let mut closed = dialog_shell_with_footer(
            ui,
            &m,
            &pal,
            "whats_new",
            "What's new",
            true,
            window_corner_radius(ui.ctx(), self.win.use_custom_window_frame),
            (ui.content_rect().width() * 0.9).clamp(m.accessibility_scale * 300.0, m.accessibility_scale * 560.0),
            |ui| match state {
                WhatsNew::Loading => {
                    ui.horizontal(|ui| {
                        spinner(ui, m.font, pal.text_secondary);
                        ui.label(RichText::new("Loading the release notes…").color(pal.text_secondary));
                    });
                }
                WhatsNew::Failed(e) => {
                    ui.label(RichText::new(format!("The release notes could not be loaded: {e}.")).color(pal.text_secondary));
                }
                WhatsNew::Ready { version, notes } => {
                    ui.label(RichText::new(format!("Version {version}")).color(pal.text_secondary));
                    ui.add_space(m.pad * 0.3);
                    egui::ScrollArea::vertical().max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                        changelog_text(ui, &m, &pal, notes);
                    });
                }
            },
            Some(Box::new(|ui| {
                if primary_button(ui, &m, &pal, "Close").clicked() {
                    close = true;
                }
                if failed && secondary_button(ui, &m, &pal, "Try again").clicked() {
                    retry = true;
                }
            })),
        );
        closed |= close;
        if retry {
            self.open_whats_new();
        } else if closed {
            self.close_whats_new();
        }
    }

    /// Confirmation warning, blocking progress overlay, and error modal for in-app updates.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    pub(crate) fn ui_update(&mut self, ui: &mut Ui) {
        let (m, pal) = (self.win.m, self.win.pal);
        let scrim_radius = window_corner_radius(ui.ctx(), self.win.use_custom_window_frame);
        let width = (ui.content_rect().width() * 0.85)
            .clamp(m.accessibility_scale * 300.0, m.accessibility_scale * 440.0);

        match self.core.update.clone() {
            UpdateState::ConfirmInstall(_) => {
                if !self.is_focus_window() {
                    return;
                }
                let active_ops = self.core.ops.len();
                let mut choice = 0u8;
                let closed = dialog_shell_with_footer(
                    ui,
                    &m,
                    &pal,
                    "update_confirm",
                    "Update FileFly?",
                    true,
                    scrim_radius,
                    width,
                    |ui| {
                        ui.label(
                            "Installing this update will close and restart FileFly, and will terminate all ongoing file operations.",
                        );
                        if active_ops > 0 {
                            ui.add_space(m.pad * 0.4);
                            let msg = if active_ops == 1 {
                                "There is currently 1 ongoing file operation that will be terminated.".to_owned()
                            } else {
                                format!("There are currently {active_ops} ongoing file operations that will be terminated.")
                            };
                            ui.label(RichText::new(msg).color(pal.danger));
                        }
                    },
                    Some(Box::new(|ui| {
                        // Right to left: Cancel sits rightmost, matching Windows dialog conventions.
                        if secondary_button(ui, &m, &pal, "Cancel").clicked() {
                            choice = 2;
                        }
                        let proceed = if active_ops > 0 {
                            danger_button(ui, &m, &pal, "Update anyway")
                        } else {
                            primary_button(ui, &m, &pal, "Update")
                        };
                        if proceed.clicked() {
                            choice = 1;
                        }
                    })),
                );
                match (choice, closed) {
                    (1, _) => self.confirm_update_install(),
                    (2, _) | (_, true) => self.cancel_update_confirm(),
                    _ => {}
                }
            }
            UpdateState::Updating { progress, .. } => {
                let headline = match progress.phase {
                    UpdatePhase::Preparing => "Preparing update…",
                    UpdatePhase::Pending => "Waiting for update to start…",
                    UpdatePhase::Downloading => "Downloading update…",
                    UpdatePhase::Deploying => "Installing update…",
                };
                let detail = match progress.phase {
                    UpdatePhase::Preparing => {
                        "Stopping ongoing operations and saving your session…".to_owned()
                    }
                    UpdatePhase::Pending => {
                        #[cfg(all(windows, feature = "msstore-updater"))]
                        {
                            "Approve the system prompt if asked. FileFly will restart automatically once complete."
                                .to_owned()
                        }
                        #[cfg(not(all(windows, feature = "msstore-updater")))]
                        {
                            "Connecting to download the latest version…".to_owned()
                        }
                    }
                    UpdatePhase::Downloading => {
                        if progress.total_bytes > 0 {
                            if let Some(frac) = progress.progress {
                                format!(
                                    "{} / {} ({:.0}%)",
                                    format_size(progress.downloaded_bytes),
                                    format_size(progress.total_bytes),
                                    frac * 100.0
                                )
                            } else {
                                format!(
                                    "{} / {}",
                                    format_size(progress.downloaded_bytes),
                                    format_size(progress.total_bytes)
                                )
                            }
                        } else if let Some(frac) = progress.progress {
                            format!("{:.0}%", frac * 100.0)
                        } else {
                            "Downloading the latest version…".to_owned()
                        }
                    }
                    UpdatePhase::Deploying => {
                        "FileFly will close and restart automatically once the update finishes."
                            .to_owned()
                    }
                };

                dialog_shell_blocking(
                    ui,
                    &m,
                    &pal,
                    "update_progress",
                    "Updating FileFly",
                    scrim_radius,
                    width,
                    |ui| {
                        ui.label(RichText::new(headline).color(pal.text));
                        ui.add_space(m.pad * 0.4);
                        crate::ui::ops_dialog::progress_bar(ui, &m, &pal, progress.progress, false);
                        ui.add_space(m.pad * 0.4);
                        ui.label(RichText::new(detail).size(m.font * 0.92).color(pal.text_secondary));
                    },
                );
                // Keep the indeterminate progress bar animating smoothly until completion or restart.
                if progress.progress.is_none() {
                    ui.ctx().request_repaint();
                }
            }
            UpdateState::InstallFailed { error, .. } => {
                if !self.is_focus_window() {
                    return;
                }
                let (mut retry, mut close) = (false, false);
                let closed = dialog_shell_with_footer(
                    ui,
                    &m,
                    &pal,
                    "update_failed",
                    "Update failed",
                    true,
                    scrim_radius,
                    width,
                    |ui| {
                        ui.label(RichText::new(error).color(pal.text_secondary));
                    },
                    Some(Box::new(|ui| {
                        if primary_button(ui, &m, &pal, "Close").clicked() {
                            close = true;
                        }
                        if secondary_button(ui, &m, &pal, "Try again").clicked() {
                            retry = true;
                        }
                    })),
                );
                if retry {
                    self.confirm_update_install();
                } else if close || closed {
                    self.dismiss_install_error();
                }
            }
            _ => {}
        }
    }

    #[cfg(not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))))]
    pub(crate) fn ui_update(&mut self, _ui: &mut Ui) {}

    /// Asks, one clashing item at a time (like Explorer), whether to replace it, keep both with a
    /// "(n)" suffix, or skip it. "Do this for all" answers the remaining ones the same way.
    pub(crate) fn ui_conflict(&mut self, ctx: &egui::Context) {
        let Some(mut c) = self.core.conflict.take() else {
            forget_tool_window(ctx, "conflict-paste");
            return;
        };
        let Some((src, dst)) = c.todo.front().cloned() else {
            self.run_paste(c.ready, c.cut, c.merged_dirs);
            return;
        };
        let same = src == dst; // pasting a copy into the folder it came from
        let name = dst
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let taken: HashSet<PathBuf> = c
            .ready
            .iter()
            .map(|r| r.dst.clone())
            .chain(c.todo.iter().map(|(_, d)| d.clone()))
            .collect();
        let keep_name = lowest_free_name(&dst, &taken, src.is_dir())
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let remaining = c.todo.len() - 1;
        let message = if same {
            format!("“{name}” is already in this folder.")
        } else {
            format!("A file or folder named “{name}” already exists here.")
        };
        let mut all = c.apply_all;
        let (choice, closed) = self.conflict_window(
            ctx,
            "conflict-paste",
            ConflictAsk { message, keep_name, remaining, replaceable: !same },
            &mut all,
        );
        match (choice, closed) {
            (4, _) | (_, true) => {} // cancel the whole paste
            (0, false) => {
                c.apply_all = all;
                self.core.conflict = Some(c);
            }
            (ch, _) => {
                let n = if all { c.todo.len() } else { 1 };
                for _ in 0..n {
                    let Some((src, dst)) = c.todo.pop_front() else {
                        break;
                    };
                    match ch {
                        1 if src != dst => c.ready.push(PasteItem {
                            src,
                            dst,
                            replace: true,
                        }),
                        1 | 2 => {
                            let taken: HashSet<PathBuf> = c
                                .ready
                                .iter()
                                .map(|r| r.dst.clone())
                                .chain(c.todo.iter().map(|(_, d)| d.clone()))
                                .collect();
                            let new = lowest_free_name(&dst, &taken, src.is_dir());
                            c.ready.push(PasteItem {
                                src,
                                dst: new,
                                replace: false,
                            });
                        }
                        _ => {} // skip this one
                    }
                }
                if c.todo.is_empty() {
                    self.run_paste(c.ready, c.cut, c.merged_dirs);
                } else {
                    c.apply_all = all;
                    self.core.conflict = Some(c);
                }
            }
        }
    }
    /// The "Item already exists" question in a window of its own. Returns the pressed button
    /// (0: none, 1: Replace, 2: Keep both, 3: Skip, 4: Cancel) and whether the window was closed.
    fn conflict_window(&self, ctx: &egui::Context, key: &str, ask: ConflictAsk, all: &mut bool) -> (u8, bool) {
        let (m, pal) = (self.win.m, self.win.pal);
        let spec = ToolWindow {
            key,
            caption: "Item already exists",
            width: m.accessibility_scale * 440.0,
            max_height: m.accessibility_scale * 420.0,
            transparency: self.win.backdrop_transparency.unwrap_or(TransparencyEffect::None),
            custom_frame: self.core.settings.custom_frame,
            hold_open: false,
            anchor: None,
        };
        let mut choice = 0;
        let closed = tool_window(ctx, &m, &pal, &spec, |ui| {
            ui.label(&ask.message);
            ui.add_space(m.pad * 0.5);
            ui.label(RichText::new(format!("Keep both saves the new item as “{}”.", ask.keep_name)).color(pal.text_secondary));
            if ask.remaining > 0 {
                ui.add_space(m.pad * 0.5);
                ui.checkbox(
                    all,
                    format!(
                        "Do this for the {} remaining conflict{}",
                        ask.remaining,
                        if ask.remaining == 1 { "" } else { "s" }
                    ),
                );
            }
            ui.add_space(m.pad * 1.5);
            ui.horizontal(|ui| {
                if ask.replaceable && primary_button(ui, &m, &pal, "Replace").clicked() {
                    choice = 1;
                }
                let keep = if ask.replaceable { secondary_button(ui, &m, &pal, "Keep both") } else { primary_button(ui, &m, &pal, "Keep both") };
                if keep.clicked() {
                    choice = 2;
                }
                if secondary_button(ui, &m, &pal, "Skip").clicked() {
                    choice = 3;
                }
                if secondary_button(ui, &m, &pal, "Cancel").clicked() {
                    choice = 4;
                }
            });
        });
        (choice, closed)
    }

    /// Like `ui_conflict`, for Recycle Bin items whose original place is taken.
    pub(crate) fn ui_restore_conflict(&mut self, ctx: &egui::Context) {
        let Some(mut c) = self.core.restore_conflict.take() else {
            forget_tool_window(ctx, "conflict-restore");
            return;
        };
        let Some((item, is_dir)) = c.todo.front().cloned() else {
            let PendingRestore { ready, guard, .. } = c;
            self.run_restore(ready, guard);
            return;
        };
        let dst = trash_bin::original(&item);
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let taken = |c: &PendingRestore| -> HashSet<PathBuf> {
            c.ready
                .iter()
                .map(|(i, k)| match k {
                    trash_bin::Clash::KeepBoth(p) => p.clone(),
                    _ => trash_bin::original(i),
                })
                .chain(c.todo.iter().map(|(i, _)| trash_bin::original(i)))
                .collect()
        };
        let keep_name = lowest_free_name(&dst, &taken(&c), is_dir)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let place = dst.parent().map(|p| p.display().to_string()).unwrap_or_default();
        let ask = ConflictAsk {
            message: format!("A file or folder named “{name}” already exists in {place}."),
            keep_name,
            remaining: c.todo.len() - 1,
            // Not when only another item of this same restore is in the way: it isn't on disk yet.
            replaceable: occupied(&dst),
        };
        let mut all = c.apply_all;
        let (choice, closed) = self.conflict_window(ctx, "conflict-restore", ask, &mut all);
        match (choice, closed) {
            (4, _) | (_, true) => {} // cancel the whole restore: `c` is dropped, which frees the items
            (0, false) => {
                c.apply_all = all;
                self.core.restore_conflict = Some(c);
            }
            (ch, _) => {
                let n = if all { c.todo.len() } else { 1 };
                for _ in 0..n {
                    let Some((item, is_dir)) = c.todo.pop_front() else { break };
                    let dst = trash_bin::original(&item);
                    match ch {
                        1 if occupied(&dst) => c.ready.push((item, trash_bin::Clash::Replace)),
                        1 | 2 => {
                            let new = lowest_free_name(&dst, &taken(&c), is_dir);
                            c.ready.push((item, trash_bin::Clash::KeepBoth(new)));
                        }
                        _ => {} // skip this one
                    }
                }
                if c.todo.is_empty() {
                    let PendingRestore { ready, guard, .. } = c;
                    self.run_restore(ready, guard);
                } else {
                    c.apply_all = all;
                    self.core.restore_conflict = Some(c);
                }
            }
        }
    }
}

/// What the "Item already exists" window shows.
struct ConflictAsk {
    message: String,
    keep_name: String,
    /// Further conflicts after this one ("Do this for all").
    remaining: usize,
    /// Replace is offered (not when an item is pasted over itself).
    replaceable: bool,
}

/// Draws GitHub release notes (Markdown) as plain text: headings, bullets and paragraphs. Emphasis marks
/// and inline code ticks are dropped.
fn changelog_text(ui: &mut Ui, m: &Metrics, pal: &Palette, notes: &str) {
    if notes.trim().is_empty() {
        ui.label(RichText::new("This release has no description.").color(pal.text_secondary));
        return;
    }
    for line in notes.lines() {
        let line = line.trim_end();
        let plain = |t: &str| t.replace("**", "").replace('`', "");
        if line.trim().is_empty() {
            ui.add_space(m.pad * 0.5);
        } else if let Some(h) = line.trim_start().strip_prefix('#') {
            ui.add_space(m.pad * 0.4);
            ui.label(RichText::new(plain(h.trim_start_matches('#').trim())).size(m.font * 1.1).color(pal.text));
        } else if let Some(item) = line.trim_start().strip_prefix("- ").or_else(|| line.trim_start().strip_prefix("* ")) {
            // A bullet with a hanging indent: wrapped lines stay under the text, not under the dot.
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = m.pad * 0.6;
                ui.label(RichText::new("•").color(pal.text_secondary));
                ui.add(egui::Label::new(plain(item)).wrap());
            });
        } else if line.trim_start().starts_with("Full Changelog") || line.trim_start().starts_with("http") {
            ui.add(egui::Label::new(RichText::new(plain(line)).size(m.font * 0.9).color(pal.text_secondary)).wrap());
        } else {
            ui.add(egui::Label::new(plain(line)).wrap());
        }
    }
}
