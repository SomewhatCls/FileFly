//! The Recycle Bin table.

use crate::prelude::*;

/// The Recycle Bin list: multi-select (Ctrl / Shift), sortable columns, virtualized rows.
#[allow(clippy::too_many_arguments)]
pub(crate) fn trash_table_ui(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    tr: &mut TrashState,
    tab_id: u64,
    notice: &mut Option<Notice>,
    searching: bool,
    hit: Rect,
    // Ids of items a running operation is working on: dimmed, and can't be restored or deleted again.
    busy: &HashSet<std::ffi::OsString>,
    actions: &mut Vec<Action>,
) {
    let TrashState {
        rows,
        view,
        selected,
        anchor,
        typeahead_kind,
        scroll_to,
        scroll_center,
        sort_col,
        sort_asc,
        needs_sort,
        error,
        loading,
        ..
    } = tr;
    let table = Table::new("trash", tab_id, hit, ui, m);
    let avail = table.avail();

    // Same notification bar as the file view: the tab's notice, or the Recycle Bin's own error text.
    table.notice_bar(ui, m, pal, notice, error, actions);

    // Columns after Name: Original location, Date deleted, Size. Dropped in that order when narrow.
    // The Size column always has room for the widest regular value ("999.9 MB") plus the spinner.
    let size_w = size_col_min_width(ui, m).max(m.accessibility_scale * 90.0);
    let widths = [m.accessibility_scale * 230.0, m.accessibility_scale * 150.0, size_w];
    let mut show = [true; 3];
    let name_min = m.accessibility_scale * 220.0;
    let total = |show: &[bool; 3]| (0..3).filter(|&i| show[i]).map(|i| widths[i]).sum::<f32>();
    for d in [0usize, 1, 2] {
        if name_min + total(&show) > avail {
            show[d] = false;
        }
    }
    let name_w = (avail - total(&show)).max(0.0);

    let labels = ["Name", "Original location", "Date deleted", "Size"];
    let sorts = [
        TrashSort::Name,
        TrashSort::Location,
        TrashSort::Deleted,
        TrashSort::Size,
    ];
    let columns = [0usize, 1, 2, 3].map(|c| TableColumn {
        label: labels[c],
        width: if c == 0 { name_w } else { widths[c - 1] },
        visible: c == 0 || show[c - 1],
        align_right: c == 3,
        sort_active: *sort_col == sorts[c],
        sort_asc: *sort_asc,
    });
    if let Some(c) = table.header(ui, m, pal, &columns) {
        if *sort_col == sorts[c] {
            *sort_asc = !*sort_asc;
        } else {
            *sort_col = sorts[c];
            *sort_asc = c != 2;
        }
        *needs_sort = true;
        ui.request_repaint();
    }

    let body = table.begin_body(ui, m);
    if body.clicked() {
        selected.clear();
        *anchor = None;
        *typeahead_kind = None;
    }
    // Emptying the bin would also take the items an operation is working on.
    let any_rows = !rows.is_empty() && busy.is_empty();
    body.context_menu(|ui| {
        if menu_item_tip(
            ui,
            m,
            pal,
            Some("empty_bin"),
            "Empty Recycle Bin",
            None,
            any_rows,
            // Greyed out because of a running operation (an empty bin has nothing to explain).
            (!rows.is_empty() && !busy.is_empty()).then_some("Not available while items are being restored or deleted"),
        ) {
            actions.push(Action::TrashEmpty);
        }
        if menu_item(ui, m, pal, Some("refresh"), "Refresh", Some("F5"), true) {
            actions.push(Action::Refresh);
        }
    });

    if view.is_empty() {
        let msg = if *loading {
            "Loading…"
        } else if searching {
            "No items match your search"
        } else {
            "The Recycle Bin is empty"
        };
        body.empty_message(ui, m, pal, msg);
        return;
    }

    body.scroll_rows(
        ui,
        m,
        pal,
        ("trash_rows", tab_id),
        view.len(),
        RubberBandMode::Anywhere,
        scroll_to,
        scroll_center,
        |ui, list| {
            if let Some(end) = list.apply_band(ui, selected, |vi| view[vi]) {
                if let Some(end) = end {
                    *anchor = Some(end);
                }
                if selected.is_empty() {
                    *typeahead_kind = None;
                }
            }
            list.for_each_row(ui, |ui, vi, row_ctx| {
                let ri = view[vi];
                let row = &rows[ri];
                let is_busy = busy.contains(&row.item.id);
                let is_sel = selected.contains(&ri);
                let (rect, resp) = table_row(ui, m, pal, row_ctx, is_sel);

                let icon_center = row_icon_center(rect, m);
                if row.is_dir {
                    draw_path_icon(ui, icon_center, m.icon, &row.icon_key, Path::new(""), row.icon, pal.text);
                } else if let Some(p) = row.icon_path.as_deref() {
                    draw_path_icon(ui, icon_center, m.icon, &row.icon_key, p, row.icon, pal.text);
                } else {
                    draw_icon(ui, icon_center, m.icon, row.icon, pal.text);
                }
                // When the Size column has been dropped (narrow window), a row whose size is still being
                // summed keeps its spinner at the row's right edge, and the name makes room for it.
                let edge_spinner = row.size_pending && !show[2];
                let spinner_d = size_spinner_diameter(m);
                let name_left = row_name_left(rect, m);
                let name_right = (rect.left() + name_w - m.pad * 0.5
                    - if edge_spinner { spinner_d + m.pad } else { 0.0 })
                .max(name_left);
                let name_rect = Rect::from_min_max(pos2(name_left, rect.top()), pos2(name_right, rect.bottom()));
                paint_text(
                    ui,
                    name_rect,
                    &row.name,
                    FontId::proportional(m.font),
                    if is_busy { pal.text_secondary } else { pal.text },
                    false,
                );
                let mut cx = rect.left() + name_w;
                for ci in 0..3 {
                    if !show[ci] {
                        continue;
                    }
                    let cell = Rect::from_min_size(pos2(cx, rect.top()), vec2(widths[ci], row_ctx.row_h))
                        .shrink2(vec2(m.pad * 0.6, 0.0));
                    let text = match ci {
                        0 => row.location.as_str(),
                        1 => row.date_text.as_str(),
                        _ => row.size_text.as_str(),
                    };
                    // A folder whose size is still being summed: spinner next to the number.
                    let text_rect = if ci == 2 && row.size_pending {
                        size_cell_spinner(ui, m, pal, cell, text)
                    } else {
                        cell
                    };
                    paint_text(
                        ui,
                        text_rect,
                        text,
                        FontId::proportional(m.font),
                        pal.text_secondary,
                        ci == 2,
                    );
                    cx += widths[ci];
                }
                if edge_spinner {
                    paint_spinner(
                        ui,
                        pos2(rect.right() - m.pad - spinner_d / 2.0, rect.center().y),
                        spinner_d,
                        pal.accent,
                    );
                }

                if resp.clicked() || resp.secondary_clicked() {
                    let mods = ui.input(|i| i.modifiers);
                    if resp.clicked() && mods.command {
                        if !selected.remove(&ri) {
                            selected.insert(ri);
                        }
                        *anchor = Some(vi);
                    } else if resp.clicked() && mods.shift && anchor.is_some() {
                        let a = anchor.unwrap_or(vi);
                        let (lo, hi) = (a.min(vi), a.max(vi));
                        selected.clear();
                        for pos in lo..=hi {
                            if let Some(&idx) = view.get(pos) {
                                selected.insert(idx);
                            }
                        }
                    } else if !(resp.secondary_clicked() && is_sel) {
                        selected.clear();
                        selected.insert(ri);
                        *anchor = Some(vi);
                    }
                    if resp.clicked() {
                        *typeahead_kind = if selected.contains(&ri) {
                            Some(row.is_dir)
                        } else {
                            None
                        };
                    } else if resp.secondary_clicked() && !is_sel {
                        *typeahead_kind = None;
                    }
                }
                scroll_context_menu(&resp, |ui| {
                    if menu_item_tip(ui, m, pal, Some("restore"), "Restore", None, !is_busy, Some("Being restored or deleted right now")) {
                        actions.push(Action::TrashRestoreSelected);
                    }
                    if menu_item_tip(
                        ui,
                        m,
                        pal,
                        Some("delete"),
                        "Delete permanently",
                        Some("Del"),
                        !is_busy,
                        Some("Being restored or deleted right now"),
                    ) {
                        actions.push(Action::TrashPurgeSelected);
                    }
                });
            });
        },
    );
}

#[cfg(test)]
mod tests {
    //! Headless checks of the Recycle Bin's error reporting: a job error must show up in the notification
    //! bar, a tab notice beats the bin's own error text (as `git_error` does in the file view), and the
    //! close button clears both. Each test drives `trash_table_ui` through a real egui context.
    use super::*;

    const WIDTH: f32 = 800.0;

    fn look() -> (Metrics, Palette) {
        (
            Metrics::new(14.0, 1.0, false),
            Palette::new(egui::Theme::Dark, Accent::fallback(), TransparencyEffect::None),
        )
    }

    /// Everything painted as text during a frame (the bar paints with the painter, not as a label).
    fn painted_text(out: &egui::FullOutput) -> Vec<String> {
        fn walk(shape: &egui::Shape, into: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => into.push(t.galley.text().to_owned()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, into)),
                _ => {}
            }
        }
        let mut text = Vec::new();
        for clipped in &out.shapes {
            walk(&clipped.shape, &mut text);
        }
        text
    }

    struct Frame {
        text: Vec<String>,
        /// Where the table's top-left is, and how wide the space for it is.
        origin: egui::Pos2,
        width: f32,
    }

    /// Runs one frame of the table in `ctx` with the given input events. If egui has no `run_ui`
    /// in your version, this is the only function to adapt.
    fn frame(ctx: &egui::Context, events: Vec<egui::Event>, tr: &mut TrashState, notice: &mut Option<Notice>) -> Frame {
        let (m, pal) = look();
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(WIDTH, 600.0)));
        raw.events = events;
        let (mut origin, mut width) = (egui::Pos2::ZERO, 0.0);
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(raw, |ui| {
            origin = ui.cursor().min;
            width = ui.available_width();
            let hit = ui.max_rect();
            trash_table_ui(ui, &m, &pal, tr, 1, notice, false, hit, &HashSet::new(), &mut actions);
        });
        out.textures_delta.clear(); // there is no renderer to upload them; egui panics when a frame's deltas are dropped
        Frame { text: painted_text(&out), origin, width }
    }

    fn shows(f: &Frame, needle: &str) -> bool {
        f.text.iter().any(|t| t.contains(needle))
    }

    /// Clicks the bar's close button (position derived from `notice_bar`'s layout).
    fn click_close(ctx: &egui::Context, f: &Frame, tr: &mut TrashState, notice: &mut Option<Notice>) {
        let (m, _) = look();
        let bar_w = (f.width - m.pad * 0.5).max(100.0);
        let at = egui::pos2(
            f.origin.x + bar_w - m.pad - m.small_icon / 2.0,
            f.origin.y + m.row_h * 1.1 / 2.0,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for event in [egui::Event::PointerMoved(at), button(true), button(false)] {
            frame(ctx, vec![event], tr, notice);
        }
    }

    fn bin() -> TrashState {
        let mut tr = TrashState::new();
        tr.loading = false;
        tr
    }

    fn bin_with_rows(count: usize) -> TrashState {
        let mut tr = bin();
        for i in 0..count {
            let name = format!("file_{i}.txt");
            tr.rows.push(trash_bin::TrashRow {
                item: trash_bin::Item {
                    id: std::ffi::OsString::from(format!("id_{i}")),
                    name: std::ffi::OsString::from(&name),
                    original_parent: PathBuf::from("C:\\tmp"),
                    time_deleted: 0,
                },
                name_lc: name.to_lowercase(),
                name,
                location: "C:\\tmp".to_owned(),
                location_lc: "c:\\tmp".to_owned(),
                is_dir: false,
                deleted: None,
                date_text: String::new(),
                size: Some(128),
                size_text: "128 B".to_owned(),
                icon: "file",
                icon_key: String::new(),
                icon_path: None,
                dir_path: None,
                size_pending: false,
            });
            tr.view.push(i);
        }
        tr
    }

    /// Runs one frame with a resizable left sidebar (`resize_grab_radius_side = 2.0`, matching
    /// `ui_sidebar`) next to a CentralPanel laying out `trash_table_ui` with `gutter = m.pad`.
    fn frame_with_sidebar(
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
        tr: &mut TrashState,
    ) -> (Rect, Rect, egui::CursorIcon) {
        let (m, pal) = look();
        let raw = egui::RawInput {
            time: Some(time),
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDTH, 600.0))),
            events,
            ..Default::default()
        };
        let mut sidebar_rect = Rect::NOTHING;
        let mut pane_rect = Rect::NOTHING;
        let mut notice = None;
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(raw, |ui| {
            let old_grab = ui.style().interaction.resize_grab_radius_side;
            ui.style_mut().interaction.resize_grab_radius_side = 2.0;
            let panel = egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(m.accessibility_scale * 200.0)
                .size_range(m.accessibility_scale * 150.0..=m.accessibility_scale * 400.0)
                .show_separator_line(false)
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    ui.allocate_space(ui.available_size());
                });
            ui.style_mut().interaction.resize_grab_radius_side = old_grab;
            sidebar_rect = panel.response.rect;

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let rect = ui.max_rect();
                    pane_rect = rect;
                    table_pane(ui, rect, &m, 1, |ui, hit| {
                        trash_table_ui(
                            ui,
                            &m,
                            &pal,
                            tr,
                            1,
                            &mut notice,
                            false,
                            hit,
                            &HashSet::new(),
                            &mut actions,
                        );
                    });
                });
        });
        let cursor = out.platform_output.cursor_icon;
        out.textures_delta.clear();
        (sidebar_rect, pane_rect, cursor)
    }

    #[test]
    fn nothing_is_shown_without_an_error() {
        let (ctx, mut tr, mut notice) = (egui::Context::default(), bin(), None);
        let f = frame(&ctx, vec![], &mut tr, &mut notice);
        // The empty-bin message proves the table itself was drawn, so the checks below mean something.
        assert!(shows(&f, "The Recycle Bin is empty"), "{:?}", f.text);
        assert!(!shows(&f, "Restore failed"), "{:?}", f.text);
    }

    #[test]
    fn a_job_error_in_the_bin_is_shown() {
        let (ctx, mut tr, mut notice) = (egui::Context::default(), bin(), None);
        tr.error = Some("Restore failed: the item already exists".to_owned());
        let f = frame(&ctx, vec![], &mut tr, &mut notice);
        assert!(shows(&f, "Restore failed"), "{:?}", f.text);
    }

    #[test]
    fn a_tab_notice_is_shown_in_the_bin() {
        let (ctx, mut tr) = (egui::Context::default(), bin());
        let mut notice = Some(Notice::error("Restore failed: access denied".to_owned()));
        let f = frame(&ctx, vec![], &mut tr, &mut notice);
        assert!(shows(&f, "access denied"), "{:?}", f.text);
    }

    #[test]
    fn the_tab_notice_wins_over_the_bins_own_error() {
        let (ctx, mut tr) = (egui::Context::default(), bin());
        tr.error = Some("old load error".to_owned());
        let mut notice = Some(Notice::error("fresh job error".to_owned()));
        let f = frame(&ctx, vec![], &mut tr, &mut notice);
        assert!(shows(&f, "fresh job error"), "{:?}", f.text);
        assert!(!shows(&f, "old load error"), "{:?}", f.text);
    }

    #[test]
    fn closing_the_bar_clears_both_and_hides_it() {
        let (ctx, mut tr) = (egui::Context::default(), bin());
        tr.error = Some("load error".to_owned());
        let mut notice = Some(Notice::error("job error".to_owned()));
        let first = frame(&ctx, vec![], &mut tr, &mut notice);
        assert!(shows(&first, "job error"), "{:?}", first.text);

        click_close(&ctx, &first, &mut tr, &mut notice);

        assert!(notice.is_none() && tr.error.is_none(), "the close button did not clear the error");
        let after = frame(&ctx, vec![], &mut tr, &mut notice);
        assert!(!shows(&after, "job error") && !shows(&after, "load error"), "{:?}", after.text);
    }

    #[test]
    fn sidebar_resize_edge_does_not_start_trash_rubber_band() {
        let ctx = egui::Context::default();
        let (m, _) = look();
        let mut tr = bin_with_rows(5);
        let (sb0, pane, _) = frame_with_sidebar(&ctx, 0.0, vec![], &mut tr);
        let y0 = pane.top() + m.row_h * 1.5;
        let press = pos2(pane.left() + 1.0, y0);
        let drag = pos2(pane.left() + 40.0, y0 + m.row_h * 2.0);

        let (_, _, hover_cursor) =
            frame_with_sidebar(&ctx, 0.1, vec![egui::Event::PointerMoved(press)], &mut tr);
        assert_eq!(
            hover_cursor,
            egui::CursorIcon::ResizeHorizontal,
            "sidebar edge should still offer horizontal resize"
        );
        frame_with_sidebar(
            &ctx,
            0.2,
            vec![egui::Event::PointerButton {
                pos: press,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }],
            &mut tr,
        );
        let (sb1, _, _) =
            frame_with_sidebar(&ctx, 0.3, vec![egui::Event::PointerMoved(drag)], &mut tr);
        assert!(
            tr.selected.is_empty(),
            "dragging the sidebar resize edge must not rubber-band select trash rows: {:?}",
            tr.selected
        );
        assert!(
            sb1.width() > sb0.width(),
            "sidebar should have resized (before={}, after={})",
            sb0.width(),
            sb1.width()
        );
    }

    #[test]
    fn left_gutter_drag_selects_trash_rows_without_resizing_sidebar() {
        let ctx = egui::Context::default();
        let (m, _) = look();
        let mut tr = bin_with_rows(5);
        let (sb0, pane, _) = frame_with_sidebar(&ctx, 0.0, vec![], &mut tr);
        // Inside the left m.pad gutter, right past sidebar_edge_margin (2.5 * scale), before rows start (m.pad).
        let y0 = pane.top() + m.row_h * 1.5;
        let press = pos2(pane.left() + m.accessibility_scale * 3.0, y0);
        let drag = pos2(pane.left() + 80.0, y0 + m.row_h * 2.0);

        let (_, _, hover_cursor) =
            frame_with_sidebar(&ctx, 0.1, vec![egui::Event::PointerMoved(press)], &mut tr);
        assert_ne!(
            hover_cursor,
            egui::CursorIcon::ResizeHorizontal,
            "left gutter past sidebar_edge_margin must not show sidebar resize cursor"
        );
        frame_with_sidebar(
            &ctx,
            0.2,
            vec![egui::Event::PointerButton {
                pos: press,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }],
            &mut tr,
        );
        let (sb1, _, _) =
            frame_with_sidebar(&ctx, 0.3, vec![egui::Event::PointerMoved(drag)], &mut tr);
        assert!(
            !tr.selected.is_empty(),
            "dragging from the left gutter ({}..{}) must rubber-band select trash rows",
            pane.left(),
            pane.left() + m.pad
        );
        assert_eq!(
            sb1.width(),
            sb0.width(),
            "left-gutter rubber-band drag must not resize the sidebar"
        );
    }
}
