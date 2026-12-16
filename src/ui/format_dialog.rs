//! Format removable drive popup window: a dedicated `ToolWindow` with Windows Explorer parity,
//! filesystem guidance, live label validation, two-step confirmation, and live progress.

use crate::prelude::*;

const FORMAT_WINDOW_KEY: &str = "format-drive";

pub(crate) fn format_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of(("tool_window", FORMAT_WINDOW_KEY))
}

pub(crate) enum FormatPhase {
    Idle,
    Confirming,
    Running {
        started: Instant,
        progress: FormatProgress,
        cancel: Arc<AtomicBool>,
        cancelling: bool,
    },
    Done {
        elapsed: Duration,
    },
    Cancelled,
    Failed(String),
}

pub(crate) struct FormatDialog {
    pub(crate) id: u64,
    pub(crate) mount_point: PathBuf,
    pub(crate) drive_title: String,
    pub(crate) anchor: Option<egui::Pos2>,
    pub(crate) probe: Option<VolumeProbe>,
    pub(crate) probe_error: Option<String>,
    pub(crate) disconnected: bool,
    pub(crate) fs: FormatFs,
    pub(crate) alloc: AllocationSize,
    pub(crate) label: String,
    pub(crate) quick: bool,
    pub(crate) ntfs_compression: bool,
    pub(crate) phase: FormatPhase,
}

impl FormatDialog {
    pub(crate) fn new(id: u64, drive: &DriveInfo, anchor: Option<egui::Pos2>) -> Self {
        let mount = drive.mount_point.display().to_string();
        let drive_title = if drive.name.is_empty() {
            mount
        } else {
            format!("{} ({})", drive.name, mount.trim_end_matches(['\\', '/']))
        };
        let fs = FormatFs::default_for(drive.total);
        Self {
            id,
            mount_point: drive.mount_point.clone(),
            drive_title,
            anchor,
            probe: None,
            probe_error: None,
            disconnected: false,
            fs,
            alloc: AllocationSize::Default,
            label: String::new(),
            quick: true,
            ntfs_compression: false,
            phase: FormatPhase::Idle,
        }
    }

    pub(crate) fn apply_probe(&mut self, res: Result<VolumeProbe, String>) {
        match res {
            Ok(p) => {
                self.fs = FormatFs::default_for(p.capacity);
                self.alloc = AllocationSize::Default;
                // Keep a clean initial label that fits the default filesystem.
                if validate_label(self.fs, &p.current_label).is_ok() {
                    self.label = p.current_label.clone();
                } else {
                    self.label.clear();
                }
                self.probe = Some(p);
                self.probe_error = None;
            }
            Err(e) => {
                self.probe_error = Some(e);
            }
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(self.phase, FormatPhase::Running { .. })
    }

    fn restore_defaults(&mut self) {
        let cap = self.probe.as_ref().map_or(0, |p| p.capacity);
        self.fs = FormatFs::default_for(cap);
        self.alloc = AllocationSize::Default;
        self.label.clear();
        self.quick = true;
        self.ntfs_compression = false;
    }

    fn build_request(&self) -> FormatRequest {
        let (expected_volume_id, expected_capacity) = match &self.probe {
            Some(p) => (p.volume_id.clone(), p.capacity),
            None => (None, 0),
        };
        FormatRequest {
            mount_point: self.mount_point.clone(),
            fs: self.fs,
            allocation_unit: self.alloc.as_bytes(),
            label: self.label.trim().to_owned(),
            quick: self.quick,
            ntfs_compression: self.fs == FormatFs::Ntfs && self.ntfs_compression,
            expected_volume_id,
            expected_capacity,
        }
    }
}

#[derive(Default)]
struct FormatUiOut {
    start_format: bool,
    cancel_format: bool,
    close: bool,
    open_drive: bool,
}

fn banner(ui: &mut Ui, m: &Metrics, bg: Color32, fg: Color32, text: &str) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(m.radius))
        .inner_margin(Margin::symmetric((m.pad * 1.4) as i8, (m.pad * 0.9) as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).color(fg)).wrap());
        });
    ui.add_space(m.pad * 0.8);
}

fn format_elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// Compact Fluent row tuned for narrow tool dialogs (less horizontal margin & tighter text column).
fn format_row(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    title: &str,
    description: Option<&str>,
    add_control: impl FnOnce(&mut Ui),
) {
    let scale = m.accessibility_scale;
    let row_width = ui.available_width();
    let pad_x = m.pad * 1.2;
    let pad_y = m.pad * 0.75;
    let gap = scale * 2.0;
    let min_text_w = scale * 115.0;
    let min_h = m.row_h * 1.4;

    let width_id = ui.scope_id().with(("fmt_row_ctrl_w", title));
    let known_w = ui.data(|d| d.get_temp::<f32>(width_id)).unwrap_or(0.0);
    let stacked = row_width - pad_x * 3.0 - known_w < min_text_w;
    let text_w = if stacked {
        row_width - pad_x * 2.0
    } else {
        row_width - pad_x * 3.0 - known_w
    };

    let title_galley = ui.painter().layout(title.to_owned(), FontId::proportional(m.font), pal.text, text_w);
    let desc_galley = description.map(|t| {
        ui.painter()
            .layout(t.to_owned(), FontId::proportional(m.font * 0.86), pal.text_secondary, text_w)
    });
    let title_h = title_galley.size().y;
    let text_h = match &desc_galley {
        Some(d) => title_h + gap + d.size().y,
        None => title_h,
    };
    let stack_gap = m.pad * 0.5;
    let row_h = if stacked {
        text_h + stack_gap + m.ctl_h + pad_y * 2.0
    } else {
        (text_h + pad_y * 2.0).max(min_h)
    };
    let (row_rect, _) = ui.allocate_exact_size(vec2(row_width, row_h), Sense::hover());

    let text_top = if stacked {
        row_rect.top() + pad_y
    } else {
        row_rect.center().y - text_h / 2.0
    };
    let text_left = row_rect.left() + pad_x;
    ui.painter().galley(pos2(text_left, text_top), title_galley, pal.text);
    if let Some(d) = desc_galley {
        ui.painter()
            .galley(pos2(text_left, text_top + title_h + gap), d, pal.text_secondary);
    }

    let ctrl_rect = Rect::from_min_max(
        pos2(text_left, if stacked { row_rect.bottom() - pad_y - m.ctl_h } else { row_rect.top() }),
        pos2(row_rect.right() - pad_x, if stacked { row_rect.bottom() - pad_y } else { row_rect.bottom() }),
    );
    let mut ctrl_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(ctrl_rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    add_control(&mut ctrl_ui);
    let ctrl_w = ctrl_ui.min_rect().width();
    if (ctrl_w - known_w).abs() > 1.0 {
        ui.data_mut(|d| d.insert_temp(width_id, ctrl_w));
        ui.ctx().request_repaint();
    }
}

fn format_content(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    dlg: &mut FormatDialog,
    busy_ops: bool,
) -> FormatUiOut {
    let mut out = FormatUiOut::default();

    // Header: drive icon + title + summary line
    let icon_size = m.icon * 2.2;
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(icon_size, icon_size), Sense::hover());
        draw_path_icon(
            ui,
            r.center(),
            icon_size,
            &make_icon_key(true, None, &dlg.mount_point),
            &dlg.mount_point,
            "drive",
            pal.text,
        );
        ui.vertical(|ui| {
            ui.add(
                egui::Label::new(RichText::new(&dlg.drive_title).size(m.font * 1.35).strong())
                    .selectable(true)
                    .wrap(),
            );
            let sub = match &dlg.probe {
                Some(p) => {
                    let mut parts = Vec::new();
                    if p.capacity > 0 {
                        parts.push(format_size(p.capacity));
                    }
                    if p.used > 0 {
                        parts.push(format!("{} used", format_size(p.used)));
                    }
                    if let Some(fs) = &p.current_fs {
                        parts.push(fs.clone());
                    }
                    if let Some(bus) = &p.bus_label {
                        parts.push(bus.clone());
                    }
                    if parts.is_empty() {
                        dlg.mount_point.display().to_string()
                    } else {
                        parts.join("  ·  ")
                    }
                }
                None if dlg.probe_error.is_some() => dlg.mount_point.display().to_string(),
                None => "Inspecting drive…".to_owned(),
            };
            ui.label(RichText::new(sub).color(pal.text_secondary));
        });
    });
    ui.add_space(m.pad);

    // Safety & state banners
    if dlg.disconnected {
        banner(ui, m, pal.danger_bg, pal.danger, "Drive disconnected.");
    }
    if let Some(err) = &dlg.probe_error {
        banner(ui, m, pal.danger_bg, pal.danger, err);
    }
    if let Some(p) = &dlg.probe {
        if let Some(reason) = &p.unsafe_reason {
            banner(ui, m, pal.danger_bg, pal.danger, reason);
        } else if p.write_protected {
            banner(ui, m, pal.danger_bg, pal.danger, "Drive is write-protected.");
        }
    }
    if busy_ops && !dlg.is_running() {
        banner(ui, m, pal.danger_bg, pal.danger, "A file operation is using this drive.");
    }

    let capacity = dlg.probe.as_ref().map_or(0, |p| p.capacity);
    let used = dlg.probe.as_ref().map_or(0, |p| p.used);
    let label_validation = validate_label(dlg.fs, dlg.label.trim());
    let editable = matches!(dlg.phase, FormatPhase::Idle) && !dlg.disconnected;
    let can_start = dlg.probe.as_ref().is_some_and(|p| p.unsafe_reason.is_none() && !p.write_protected)
        && !dlg.disconnected
        && !busy_ops
        && label_validation.is_ok();

    // Main options card
    let available_fs = FormatFs::available_for(capacity);
    if !available_fs.contains(&dlg.fs) {
        dlg.fs = FormatFs::default_for(capacity);
    }
    let alloc_sizes = dlg.fs.allocation_sizes(capacity);
    if !alloc_sizes.contains(&dlg.alloc) {
        dlg.alloc = AllocationSize::Default;
    }

    fl_card(ui, m, pal, |ui| {
        ui.add_enabled_ui(editable, |ui| {
            let ctrl_w = m.accessibility_scale * 165.0;
            // Capacity
            format_row(ui, m, pal, "Capacity", None, |ui| {
                let cap_text = if capacity > 0 {
                    format_size(capacity)
                } else if dlg.probe.is_none() && dlg.probe_error.is_none() {
                    "Checking…".to_owned()
                } else {
                    "Unknown".to_owned()
                };
                ui.label(RichText::new(cap_text).color(pal.text_secondary));
            });

            fl_divider(ui, m, pal);

            // File system
            let prev_fs = dlg.fs;
            format_row(ui, m, pal, "File system", Some(dlg.fs.hint()), |ui| {
                egui::ComboBox::from_id_salt(("format_fs", dlg.id))
                    .width(ctrl_w)
                    .selected_text(dlg.fs.label())
                    .show_ui(ui, |ui| {
                        for fs_opt in &available_fs {
                            ui.selectable_value(&mut dlg.fs, *fs_opt, fs_opt.label());
                        }
                    });
            });
            if dlg.fs != prev_fs {
                dlg.alloc = AllocationSize::Default;
                if dlg.fs != FormatFs::Ntfs {
                    dlg.ntfs_compression = false;
                }
            }

            fl_divider(ui, m, pal);

            // Allocation unit size
            format_row(ui, m, pal, "Allocation unit size", None, |ui| {
                egui::ComboBox::from_id_salt(("format_alloc", dlg.id))
                    .width(ctrl_w)
                    .selected_text(dlg.alloc.label())
                    .show_ui(ui, |ui| {
                        for sz in &alloc_sizes {
                            ui.selectable_value(&mut dlg.alloc, *sz, sz.label());
                        }
                    });
            });

            fl_divider(ui, m, pal);

            // Volume label + live character counter
            let max_len = dlg.fs.max_label_len();
            let cur_len = dlg.label.trim().chars().count();
            let desc = match &label_validation {
                Ok(()) => format!("{cur_len} / {max_len}"),
                Err(e) => e.clone(),
            };
            format_row(ui, m, pal, "Volume label", Some(&desc), |ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut dlg.label)
                        .desired_width(ctrl_w)
                        .background_color(pal.control)
                        .hint_text("No label"),
                );
                if label_validation.is_err() {
                    ui.painter().rect_stroke(
                        r.rect,
                        CornerRadius::same(m.radius),
                        Stroke::new(1.0, pal.danger),
                        StrokeKind::Inside,
                    );
                }
            });

            fl_divider(ui, m, pal);

            // Quick format
            format_row(ui, m, pal, "Quick Format", Some("Skip full sector wipe"), |ui| {
                fl_switch(ui, m, pal, &mut dlg.quick);
            });

            // NTFS compression (only when NTFS is selected; Windows requires <= 4096 B clusters)
            if dlg.fs == FormatFs::Ntfs {
                let cluster_ok = matches!(dlg.alloc, AllocationSize::Default)
                    || dlg.alloc.as_bytes() <= 4096;
                if !cluster_ok {
                    dlg.ntfs_compression = false;
                }
                fl_divider(ui, m, pal);
                let hint = (!cluster_ok).then_some("Requires ≤ 4 KB cluster size");
                format_row(ui, m, pal, "Enable compression", hint, |ui| {
                    ui.add_enabled_ui(cluster_ok, |ui| {
                        fl_switch(ui, m, pal, &mut dlg.ntfs_compression);
                    });
                });
            }
        });
    });

    ui.add_space(m.pad * 1.2);

    // Phase-specific footer / confirmation / progress
    match &mut dlg.phase {
        FormatPhase::Idle => {
            ui.horizontal(|ui| {
                if Btn::new()
                    .label("Restore defaults")
                    .kind(BtnKind::Standard)
                    .enabled(editable && dlg.probe.is_some())
                    .show(ui, m, pal)
                    .clicked()
                {
                    dlg.restore_defaults();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Btn::new()
                        .label("Format")
                        .kind(BtnKind::Danger)
                        .enabled(can_start)
                        .show(ui, m, pal)
                        .clicked()
                    {
                        dlg.phase = FormatPhase::Confirming;
                    }
                    ui.add_space(m.pad * 0.4);
                    if secondary_button(ui, m, pal, "Close").clicked() {
                        out.close = true;
                    }
                });
            });
        }
        FormatPhase::Confirming => {
            egui::Frame::new()
                .fill(pal.danger_bg)
                .stroke(Stroke::new(1.0, pal.danger.gamma_multiply(0.5)))
                .corner_radius(CornerRadius::same(m.radius + 2))
                .inner_margin(Margin::symmetric((m.pad * 1.4) as i8, (m.pad * 1.1) as i8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("Erase {}?", dlg.drive_title))
                            .strong()
                            .color(pal.danger),
                    );
                    ui.add_space(m.pad * 0.4);
                    let mode_str = if dlg.quick { "Quick" } else { "Full" };
                    let summary = if used > 0 {
                        format!(
                            "{} will be permanently erased ({} · {}).",
                            format_size(used),
                            dlg.fs.label(),
                            mode_str
                        )
                    } else {
                        format!("All data will be permanently erased ({} · {}).", dlg.fs.label(), mode_str)
                    };
                    ui.add(egui::Label::new(RichText::new(summary).color(pal.text)).wrap());
                    ui.add_space(m.pad);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if Btn::new()
                            .label("Erase & Format")
                            .kind(BtnKind::Danger)
                            .enabled(can_start)
                            .show(ui, m, pal)
                            .clicked()
                        {
                            out.start_format = true;
                        }
                        ui.add_space(m.pad * 0.4);
                        if secondary_button(ui, m, pal, "Back").clicked() {
                            dlg.phase = FormatPhase::Idle;
                        }
                    });
                });
        }
        FormatPhase::Running { started, progress, cancelling, .. } => {
            let frac = progress.percent.map(|p| (p as f32 / 100.0).clamp(0.0, 1.0));
            let phase_text = if *cancelling {
                "Cancelling…".to_owned()
            } else {
                progress.phase.clone()
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(&phase_text).color(pal.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let right = match progress.percent {
                        Some(p) => format!("{p}%  ·  {}", format_elapsed(started.elapsed())),
                        None => format_elapsed(started.elapsed()),
                    };
                    ui.label(RichText::new(right).color(pal.text_secondary));
                });
            });
            ui.add_space(m.pad * 0.5);
            progress_bar(ui, m, pal, frac, *cancelling);
            ui.add_space(m.pad);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if Btn::new()
                    .label(if *cancelling { "Cancelling…" } else { "Cancel" })
                    .kind(BtnKind::Standard)
                    .enabled(!*cancelling)
                    .show(ui, m, pal)
                    .clicked()
                {
                    *cancelling = true;
                    out.cancel_format = true;
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        FormatPhase::Done { elapsed } => {
            let msg = format!("Format complete ({}).", format_elapsed(*elapsed));
            banner(ui, m, pal.success_bg, pal.success, &msg);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if primary_button(ui, m, pal, "Open drive").clicked() {
                    out.open_drive = true;
                    out.close = true;
                }
                ui.add_space(m.pad * 0.4);
                if secondary_button(ui, m, pal, "Close").clicked() {
                    out.close = true;
                }
            });
        }
        FormatPhase::Cancelled => {
            banner(ui, m, pal.danger_bg, pal.danger, "Format cancelled.");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if secondary_button(ui, m, pal, "Close").clicked() {
                    out.close = true;
                }
                ui.add_space(m.pad * 0.4);
                if Btn::new()
                    .label("Format again")
                    .kind(BtnKind::Standard)
                    .enabled(!dlg.disconnected)
                    .show(ui, m, pal)
                    .clicked()
                {
                    dlg.phase = FormatPhase::Idle;
                }
            });
        }
        FormatPhase::Failed(err) => {
            let err_text = err.clone();
            banner(ui, m, pal.danger_bg, pal.danger, &err_text);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if secondary_button(ui, m, pal, "Close").clicked() {
                    out.close = true;
                }
                ui.add_space(m.pad * 0.4);
                if Btn::new()
                    .label("Try again")
                    .kind(BtnKind::Standard)
                    .enabled(!dlg.disconnected)
                    .show(ui, m, pal)
                    .clicked()
                {
                    dlg.phase = FormatPhase::Idle;
                }
            });
        }
    }

    out
}

impl Explorer {
    /// Whether `host_frame` must run to declare or undeclare the deferred `format-drive` viewport.
    pub(crate) fn format_window_needs_sync(&self) -> bool {
        self.core.format.is_some() != self.format_builder.is_some()
    }

    fn format_window_style(&mut self, ctx: &egui::Context) -> (Metrics, Palette, TransparencyEffect) {
        let text_scale = self
            .window_index(self.focus)
            .or_else(|| (!self.windows.is_empty()).then_some(0))
            .map(|i| self.windows[i].text_scale)
            .unwrap_or(1.0);
        let font = self.core.settings.effective_font_size(text_scale);
        let m = Metrics::new(font, ctx.pixels_per_point(), self.core.settings.compact);
        let transparency = (self.core.transparency
            && self.core.settings.transparency_effect.or_supported() != TransparencyEffect::None)
            .then(|| self.core.settings.transparency_effect.or_supported())
            .unwrap_or(TransparencyEffect::None);
        let pal = Palette::new(ctx.theme(), self.get_accent(), transparency);
        (m, pal, transparency)
    }

    /// Opens the Format popup window for `mount_point` (only for removable drives).
    pub(crate) fn open_format_dialog(&mut self, mount_point: PathBuf, anchor: Option<egui::Pos2>) {
        // Don't replace an actively running format window.
        if self.core.format.as_ref().is_some_and(|d| d.is_running()) {
            self.win.tabs[self.win.active].error("A drive format is already in progress.".to_owned());
            return;
        }
        let Some(drive) = self
            .core
            .drives
            .iter()
            .find(|d| d.kind == DriveKind::Removable && same_path(&d.mount_point, &mount_point))
            .cloned()
        else {
            self.win.tabs[self.win.active].error("Only removable drives can be formatted.".to_owned());
            return;
        };

        let id = self.core.format_gen.fetch_add(1, AO::SeqCst) + 1;
        let dlg = FormatDialog::new(id, &drive, anchor);
        self.core.format = Some(dlg);
        if self.format_builder.is_some() {
            let vid = format_viewport_id();
            self.ctx.send_viewport_cmd_to(vid, egui::ViewportCommand::Minimized(false));
            self.ctx.send_viewport_cmd_to(vid, egui::ViewportCommand::Focus);
            self.ctx.request_repaint_of(vid);
        } else {
            self.wake_host();
        }

        // Probe volume details off the UI thread (IOCTLs / volume queries can briefly block on USB).
        let (tx, waker) = (self.core.msg_tx.clone(), self.core.waker.clone());
        let mp = drive.mount_point;
        std::thread::spawn(move || {
            let result = probe_volume(&mp);
            let _ = tx.send(AppMsg::FormatProbed { id, result });
            waker.wake();
        });
    }

    /// True if any active background file operation is touching `mount_point`.
    pub(crate) fn ops_touch_drive(&self, mount_point: &Path) -> bool {
        self.core
            .ops
            .iter()
            .any(|op| op.paths.iter().any(|p| path_on_drive(p, mount_point)))
    }

    /// Moves any FileFly tabs currently viewing `mount_point` back to Home and detaches `DirWatcher`
    /// so FileFly itself never blocks Windows/Linux from locking or unmounting the drive.
    pub(crate) fn release_handles_on_drive(&mut self, mount_point: &Path) {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        for wi in 0..self.windows.len() {
            let has_match = self.windows[wi]
                .tabs
                .iter()
                .any(|t| !t.special() && path_on_drive(&t.dir, mount_point));
            if has_match {
                self.with_window(wi, |ex| {
                    for ti in 0..ex.win.tabs.len() {
                        if !ex.win.tabs[ti].special() && path_on_drive(&ex.win.tabs[ti].dir, mount_point) {
                            ex.open_place(ti, Place::from_path(home.clone()));
                        }
                    }
                });
            }
        }
        if let Some(w) = &self.core.watcher {
            w.unwatch_under(mount_point.to_path_buf());
        }
        self.core.reindex_wanted = true;
    }

    pub(crate) fn format_probe_arrived(&mut self, id: u64, result: Result<VolumeProbe, String>) {
        if let Some(d) = self.core.format.as_mut().filter(|d| d.id == id) {
            d.apply_probe(result);
            if self.format_builder.is_some() {
                self.ctx.request_repaint_of(format_viewport_id());
            }
        }
    }

    pub(crate) fn format_update_arrived(&mut self, id: u64, update: FormatUpdate) {
        let mut finished = false;
        if let Some(d) = self.core.format.as_mut().filter(|d| d.id == id) {
            match &update {
                FormatUpdate::Progress(p) => {
                    if let FormatPhase::Running { progress, .. } = &mut d.phase {
                        *progress = p.clone();
                    }
                }
                FormatUpdate::Done(new_mount) => {
                    let elapsed = match &d.phase {
                        FormatPhase::Running { started, .. } => started.elapsed(),
                        _ => Duration::ZERO,
                    };
                    d.phase = FormatPhase::Done { elapsed };
                    if let Some(mp) = new_mount {
                        d.mount_point = mp.clone();
                    }
                    let mp = d.mount_point.display().to_string();
                    let trimmed = d.label.trim();
                    d.drive_title = if trimmed.is_empty() {
                        mp
                    } else {
                        format!("{trimmed} ({})", mp.trim_end_matches(['\\', '/']))
                    };
                    finished = true;
                }
                FormatUpdate::Cancelled => {
                    d.phase = FormatPhase::Cancelled;
                    finished = true;
                }
                FormatUpdate::Failed(msg) => {
                    d.phase = FormatPhase::Failed(msg.clone());
                    finished = true;
                }
            }
            if self.format_builder.is_some() {
                self.ctx.request_repaint_of(format_viewport_id());
            }
        }
        if finished {
            self.core.drive_ctl.poke();
        }
    }

    /// Signals cancellation on any running drive format during app shutdown.
    pub(crate) fn cancel_format_for_exit(&mut self) {
        if let Some(d) = self.core.format.as_mut() {
            if let FormatPhase::Running { cancel, cancelling, .. } = &mut d.phase {
                cancel.store(true, AtomicOrdering::Relaxed);
                *cancelling = true;
            }
        }
    }

    /// Declares or undeclares the deferred `format-drive` viewport from `host_frame`.
    pub(crate) fn declare_format_window(&mut self, ctx: &egui::Context, shared: &Arc<std::sync::Mutex<Explorer>>) {
        let Some(dlg) = self.core.format.as_ref() else {
            if self.format_builder.take().is_some() {
                forget_tool_window(ctx, FORMAT_WINDOW_KEY);
            }
            return;
        };

        if self.format_builder.is_none() {
            let caption = format!("Format {}", truncate(&dlg.drive_title, 36));
            let hold_open = dlg.is_running();
            let anchor = dlg.anchor;
            let owner_idx = self.window_index(self.focus).or_else(|| (!self.windows.is_empty()).then_some(0));
            let owner_vid = owner_idx.map(|i| self.windows[i].vid);
            let (m, _, transparency) = self.format_window_style(ctx);
            let spec = ToolWindow {
                key: FORMAT_WINDOW_KEY,
                caption: &caption,
                width: m.accessibility_scale * 370.0,
                max_height: m.accessibility_scale * 760.0,
                transparency,
                custom_frame: self.core.settings.custom_frame,
                hold_open,
                anchor,
            };
            self.format_builder = Some(tool_window_builder(ctx, owner_vid, &m, &spec));
        }

        let Some(builder) = self.format_builder.clone() else { return };
        let shared = Arc::clone(shared);
        ctx.show_viewport_deferred(format_viewport_id(), builder, move |ui, _class| {
            let mut ex = shared.lock().unwrap_or_else(|e| e.into_inner());
            ex.format_pass(ui);
        });
    }

    /// One pass of the deferred `format-drive` window, run independently of the main windows.
    fn format_pass(&mut self, ui: &mut Ui) {
        self.pump_core();
        let ctx = ui.ctx().clone();
        sync_fonts(&ctx);

        let Some(mut dlg) = self.core.format.take() else {
            self.wake_host();
            return;
        };

        // Track live disconnect if the drive disappears from `core.drives` (while not mid-format,
        // since Linux unmounts the drive during formatting).
        if !dlg.is_running() && !matches!(dlg.phase, FormatPhase::Done { .. }) {
            let present = self
                .core
                .drives
                .iter()
                .any(|d| d.kind == DriveKind::Removable && same_path(&d.mount_point, &dlg.mount_point));
            dlg.disconnected = !present;
        }

        let busy_ops = self.ops_touch_drive(&dlg.mount_point);
        let (m, pal, transparency) = self.format_window_style(&ctx);
        let caption = format!("Format {}", truncate(&dlg.drive_title, 36));
        let spec = ToolWindow {
            key: FORMAT_WINDOW_KEY,
            caption: &caption,
            width: m.accessibility_scale * 370.0,
            max_height: m.accessibility_scale * 760.0,
            transparency,
            custom_frame: self.core.settings.custom_frame,
            hold_open: dlg.is_running(),
            anchor: dlg.anchor,
        };
        let mut out = FormatUiOut::default();
        let close_requested = render_tool_window(ui, &m, &pal, &spec, |ui| {
            ui.add_space(m.pad * 0.5);
            out = format_content(ui, &m, &pal, &mut dlg, busy_ops);
        });

        if out.start_format {
            let req = dlg.build_request();
            let mp = dlg.mount_point.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            dlg.phase = FormatPhase::Running {
                started: Instant::now(),
                progress: FormatProgress {
                    percent: None,
                    phase: "Preparing volume…".to_owned(),
                },
                cancel: Arc::clone(&cancel),
                cancelling: false,
            };
            self.release_handles_on_drive(&mp);
            spawn_format(
                dlg.id,
                req,
                cancel,
                self.core.msg_tx.clone(),
                self.core.waker.clone(),
            );
        }

        if out.cancel_format || (close_requested && dlg.is_running()) {
            if let FormatPhase::Running { cancel, cancelling, .. } = &mut dlg.phase {
                cancel.store(true, AtomicOrdering::Relaxed);
                *cancelling = true;
            }
        }

        if out.open_drive {
            let mp = dlg.mount_point.clone();
            if let Some(focus) = self.window_index(self.focus).or_else(|| (!self.windows.is_empty()).then_some(0)) {
                self.with_window(focus, |ex| {
                    let ti = ex.win.active;
                    ex.open_place(ti, Place::from_path(mp));
                });
            }
        }

        if (close_requested && !dlg.is_running()) || out.close {
            self.wake_host();
        } else {
            self.core.format = Some(dlg);
        }
    }
}
