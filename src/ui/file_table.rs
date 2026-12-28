//! The file list: rows, rubber-band selection, context menus.

use crate::prelude::*;

pub(crate) fn select_range(ui: &mut Ui, id: Id, a: usize, b: usize) {
    let mut state = egui::TextEdit::load_state(ui, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(a),
            egui::text::CCursor::new(b),
        )));
    state.store(ui, id);
}

/// Logic for pinning and unpinning items to the quick access list.
fn pin_menu_item(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    target: &Path,
    actions: &mut Vec<Action>,
) {
    let pinned = ui
        .data(|d| d.get_temp::<Arc<HashSet<PathBuf>>>(win_id("pinned_paths")))
        .is_some_and(|s| s.contains(target));

    if pinned {
        if menu_item(ui, m, pal, Some("close"), "Remove from Quick access", None, true) {
            actions.push(Action::UnpinQuick(target.to_path_buf()));
        }
    } else if menu_item(ui, m, pal, Some("plus"), "Pin to Quick access", None, true) {
        actions.push(Action::PinQuick(target.to_path_buf()));
    }
}

/// Where a table is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableMode {
    /// An explorer pane: everything.
    Explorer,
    /// The folder picker: same look and columns (minus Size), but browsing only.
    /// `can_make`: whether "New folder" is offered in the empty-space menu.
    Picker { can_make: bool },
}

/// System double-click window (and never shorter than egui's own double-click delay), used so
/// a fast second click on an item that just entered click-to-rename still opens it instead.
fn double_click_delay(ui: &Ui) -> Duration {
    #[cfg(windows)]
    let sys_ms = {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetDoubleClickTime() -> u32;
        }
        // SAFETY: takes no arguments and returns the system double-click time in milliseconds.
        unsafe { GetDoubleClickTime() }.clamp(300, 1000) as u64
    };
    #[cfg(not(windows))]
    let sys_ms = 500u64;

    let egui_secs = ui.ctx().options(|o| o.input_options.max_double_click_delay);
    Duration::from_millis(sys_ms).max(Duration::from_secs_f64(egui_secs.max(0.0)))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn table_ui(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    tab: &mut Tab,
    cols: &mut [f32; 3],
    cut: Option<&HashSet<PathBuf>>,
    can_paste: bool,
    has_peazip: bool,
    hit: Rect,
    mode: TableMode,
    actions: &mut Vec<Action>,
    has_scanner: bool,
    locked: &[PathBuf],
) {
    let Tab {
        id: tab_id,
        dir,
        entries,
        search_results,
        search_job,
        view,
        selected,
        anchor,
        typeahead_kind,
        typeahead_reset,
        rename,
        rename_click_at,
        visible_rows,
        pinned_new,
        scroll_to,
        scroll_center,
        sort_col,
        sort_asc,
        view_dirty,
        notice,
        git_error,
        loading,
        search,
        current_search_scope,
        ..
    } = tab;
    let tab_id = *tab_id;
    let current_search_scope = *current_search_scope;
    let picker = matches!(mode, TableMode::Picker { .. });
    // `view` holds indices into whichever list is on screen.
    let searching_now = !search.trim().is_empty();
    let entries: &Vec<Entry> = if searching_now {
        &*search_results
    } else {
        &*entries
    };
    let table = Table::new("file", tab_id, hit, ui, m);
    let avail = table.avail();

    // ---- Notification bar (errors in red, everything else in green)
    table.notice_bar(ui, m, pal, notice, git_error, actions);

    // ---- column geometry: Name flexes; Type, then Date, then Size are dropped when space runs out
    // Each pane keeps its own widths. Whether a column fits depends on the pane's width, so
    // one shared set made a column vanish in a narrower pane when another pane was resized.
    // A pane starts from the shared widths; the most recent resize anywhere becomes the
    // shared default (used for new panes and saved to settings).
    let cols_id = Id::unique(("tab_cols", tab_id));
    let base_cols = ui.data(|d| d.get_temp::<[f32; 3]>(cols_id)).unwrap_or(*cols);
    // No column is ever hidden. When the pane is too narrow for the stored widths, the data
    // columns are squeezed (never below `col_floor`) so Name keeps its preferred width; a wider
    // pane gets the stored widths back. (Hiding columns with a `>` test also flickered: a drag
    // that exactly filled the pane flipped it on rounding error.)
    let name_min = m.accessibility_scale * 220.0;
    let col_floor = m.accessibility_scale * 50.0;
    // The folder picker has no Size column (nothing is measured there): it takes no room.
    let show = [true, true, !picker];
    // The Size column never gets narrower than its widest regular value ("999.9 MB") plus the busy
    // spinner, whatever width is stored in the settings; the other columns keep `col_floor`.
    let floor_px = [col_floor, col_floor, size_col_min_width(ui, &m).max(col_floor)];
    let want = [0, 1, 2].map(|i| if show[i] { (base_cols[i] * m.accessibility_scale).max(floor_px[i]) } else { 0.0 });
    let room = (avail - name_min).max(0.0);
    let sum_want: f32 = want.iter().sum();
    let eff_px: [f32; 3] = if sum_want <= room {
        want
    } else {
        let floors: f32 = (0..3).filter(|&i| show[i]).map(|i| floor_px[i]).sum();
        let excess = (sum_want - floors).max(f32::EPSILON);
        let k = ((room.max(floors) - floors) / excess).clamp(0.0, 1.0);
        [0, 1, 2].map(|i| if show[i] { floor_px[i] + (want[i] - floor_px[i]).max(0.0) * k } else { 0.0 })
    };
    // The widths actually on screen, in stored units: drags start from these.
    let eff_cols = [eff_px[0] / m.accessibility_scale, eff_px[1] / m.accessibility_scale, eff_px[2] / m.accessibility_scale];
    let w = |i: usize| eff_px[i];
    let name_w = (avail - eff_px.iter().sum::<f32>()).max(0.0);
    let last_shown = Some(if picker { 1usize } else { 2usize });
    let first_shown = Some(0usize);
    let mut new_cols = base_cols;

    // ---- header
    let labels = ["Name", "Date modified", "Type", "Size"];
    let sorts = [
        SortColumn::Name,
        SortColumn::Modified,
        SortColumn::Type,
        SortColumn::Size,
    ];
    let columns = [0usize, 1, 2, 3].map(|c| TableColumn {
        label: labels[c],
        width: if c == 0 { name_w } else { w(c - 1) },
        visible: c == 0 || show[c - 1],
        align_right: c == 3,
        sort_active: *sort_col == sorts[c],
        sort_asc: *sort_asc,
    });
    let clicked_col = table.header_with(ui, m, pal, &columns, |ui, c, crect| {
        // Resize handle on this column's right edge.
        //  * Name | first column: the first column changes, Name absorbs the difference.
        //  * Between two data columns: the two trade width, so every other boundary stays put
        //    and the dragged boundary follows the pointer.
        // The last column's right edge is the table edge and has no handle.
        let boundary = if c == 0 {
            first_shown.map(|k| (k, None))
        } else if Some(c - 1) != last_shown {
            (c..3).find(|&j| show[j]).map(|k2| (c - 1, Some(k2)))
        } else {
            None
        };
        if let Some((k, next)) = boundary {
            let header_h = crect.height();
            let hr = Rect::from_center_size(
                pos2(crect.right(), crect.center().y),
                vec2(m.accessibility_scale * 8.0, header_h),
            );
            let hid = Id::unique(("resize", tab_id, c));
            let h = ui.interact(hr, hid, Sense::drag());
            let hot = h.hovered() || h.dragged();
            if hot {
                ui.set_cursor_icon(egui::CursorIcon::ResizeColumn);
            }
            if h.drag_started() {
                ui.data_mut(|d| d.insert_temp(hid, eff_cols));
            }
            if h.dragged() {
                // Work from the widths at drag start and the total pointer movement, so
                // clamping never lets the boundary drift away from the pointer.
                let start = ui.data(|d| d.get_temp::<[f32; 3]>(hid));
                if let (Some(start), Some(total_drag)) = (start, h.total_drag_delta()) {
                    // Per-column minimum in stored units (the Size column's keeps its spinner visible).
                    let min_of = |i: usize| floor_px[i] / m.accessibility_scale;
                    const MAX_W: f32 = 600.0;
                    let dx = total_drag.x / m.accessibility_scale;
                    let mut nc = start;
                    match next {
                        None => {
                            let shown_sum: f32 = (0..3).filter(|&i| show[i]).map(|i| start[i]).sum();
                            // Name must keep its minimum width, or other columns would vanish.
                            let room = (avail / m.accessibility_scale - name_min / m.accessibility_scale - shown_sum).max(0.0);
                            let hi = (start[k] + room).min(MAX_W).max(start[k]);
                            let lo = min_of(k).min(start[k]);
                            nc[k] = (start[k] - dx).clamp(lo, hi);
                        }
                        Some(k2) => {
                            let pair = start[k] + start[k2];
                            let lo = min_of(k).max(pair - MAX_W);
                            let hi = MAX_W.min(pair - min_of(k2));
                            if lo <= hi {
                                nc[k] = (start[k] + dx).clamp(lo, hi);
                                nc[k2] = pair - nc[k];
                            }
                        }
                    }
                    new_cols = nc;
                }
            }
            let ly = header_h * if hot { 0.15 } else { 0.28 };
            ui.painter().line_segment(
                [
                    pos2(crect.right(), crect.top() + ly),
                    pos2(crect.right(), crect.bottom() - ly),
                ],
                Stroke::new(1.0_f32, if hot { pal.text_secondary } else { pal.divider }),
            );
        }
    });
    if let Some(c) = clicked_col {
        if *sort_col == sorts[c] {
            *sort_asc = !*sort_asc;
        } else {
            *sort_col = sorts[c];
            *sort_asc = true;
        }
        *pinned_new = None;
        *view_dirty = true;
    }
    if new_cols != base_cols {
        COLS_TOUCHED.store(true, AtomicOrdering::Relaxed);
        *cols = new_cols;
    }
    ui.data_mut(|d| {
        d.insert_temp(cols_id, new_cols);
    });

    // ---- body
    let body = table.begin_body(ui, m);
    if body.clicked() {
        selected.clear();
        *anchor = None;
        *typeahead_kind = None;
        *typeahead_reset = true;
    }
    if let TableMode::Picker { can_make } = mode {
        // The folder picker only offers "New folder" on empty space.
        body.context_menu(|ui| {
            if menu_item(ui, m, pal, Some("new_folder"), "New folder", None, can_make) {
                actions.push(Action::NewFolder);
            }
        });
    } else {
        body.context_menu(|ui| {
            let ro = archive_of(dir).is_some(); // inside an opened zip: nothing can be added
            if menu_item(ui, m, pal, Some("new_folder"), "New folder", Some("Ctrl+Shift+N"), !ro, ) {
                actions.push(Action::NewFolder);
            }
            if menu_item(ui, m, pal, Some("new_file"), "New file", Some("Ctrl+Shift+F"), !ro, ) {
                actions.push(Action::NewFile);
            }
            if menu_item(
                ui, m, pal, Some("paste"), "Paste", Some("Ctrl+V"), can_paste && !ro, ) {
                actions.push(Action::Paste);
            }
            if menu_item(ui, m, pal, Some("code"), "Open in Terminal", None, true) {
                actions.push(Action::OpenTerminal(dir.clone()));
            }
            #[cfg(windows)]
            if menu_item(ui, m, pal, Some("app"), "Open with…", None, !ro) {
                actions.push(Action::OpenWith(dir.clone()));
            }
            if menu_item(ui, m, pal, Some("app"), "Open folder as administrator", None, !ro) {
                actions.push(Action::OpenFolderAsAdmin(dir.clone()));
            }
            if let Some(zip) = archive_of(dir) {
                if menu_item(ui, m, pal, Some("archive"), "Extract all", None, true) {
                    actions.push(Action::Extract(vec![zip.clone()]));
                }
                if menu_item(ui, m, pal, Some("browse"), "Extract to…", None, true) {
                    actions.push(Action::ExtractTo(vec![zip]));
                }
            }
            pin_menu_item(ui, m, pal, dir, actions);
            ui.separator();
            if menu_item(ui, m, pal, Some("refresh"), "Refresh", Some("F5"), true) {
                actions.push(Action::Refresh);
            }
            if menu_item(ui, m, pal, Some("info"), "Properties", None, true) {
                actions.push(Action::Properties(dir.clone(), context_menu_pos(ui)));
            }
        });
    }

    if view.is_empty() {
        *visible_rows = (0, 0);
        let msg = if *loading {
            "Loading…"
        } else if !search.trim().is_empty() {
            if search_job.as_ref().is_some_and(|j| !j.done) {
                "Searching…"
            } else {
                "No items match your search"
            }
        } else {
            "This folder is empty"
        };
        body.empty_message(ui, m, pal, msg);
        return;
    }

    let dragging = item_drag_paths(ui);
    // A press on a row starts dragging that row (drag to copy); only a press in the blank
    // space around/below the rows starts the selection rectangle.
    let band_mode = if rename.is_none() && !picker {
        RubberBandMode::BlankSpaceOnly
    } else {
        RubberBandMode::Disabled
    };
    body.scroll_rows(
        ui,
        m,
        pal,
        ("rows", tab_id, dir.clone()),
        view.len(),
        band_mode,
        scroll_to,
        scroll_center,
        |ui, list| {
            *visible_rows = list.visible_rows();
            if let Some(end) =
                list.apply_band(ui, selected, |vi| entries[view[vi]].path.clone())
            {
                if let Some(end) = end {
                    *anchor = Some(entries[view[end]].path.clone());
                }
                if selected.is_empty() {
                    *typeahead_kind = None;
                }
                *typeahead_reset = true;
            }
            list.for_each_row(ui, |ui, vi, row_ctx| {
                let e = &entries[view[vi]];
                let is_sel = selected.contains(&e.path);
                let (rect, resp) = table_row(ui, m, pal, row_ctx, is_sel);
                // Drag to copy: remember a press on this row; highlight folders as drop targets.
                if let Some(pp) = row_ctx.press_pos.filter(|_| !picker) {
                    let covered = ui.layer_id_at(pp).is_some_and(|l| l != ui.layer_id());
                    if pp.x <= row_ctx.sb_x
                        && !covered
                        && ui.ctx().dragged_id().is_none()
                        && rename.is_none()
                        && rect.contains(pp)
                        && ui.rect_contains_pointer(rect)
                    {
                        ui.data_mut(|d| {
                            d.insert_temp(
                                item_drag_id(),
                                ItemDrag {
                                    tab: tab_id,
                                    row: e.path.clone(),
                                    press: pp,
                                    active: false,
                                    paths: Arc::new(Vec::new()),
                                    target: None,
                                },
                            )
                        });
                    }
                }
                if e.is_dir {
                    if let Some(paths) = &dragging {
                        drag_drop_zone(
                            ui,
                            pal,
                            m,
                            rect.shrink2(vec2(m.accessibility_scale * 2.0, m.accessibility_scale)),
                            &e.path,
                            paths,
                        );
                    }
                }
                let dim = cut.is_some_and(|c| c.contains(&e.path));
                let tint = if dim {
                    Color32::from_white_alpha(110)
                } else {
                    Color32::WHITE
                };
                let text_col = if dim { pal.text_disabled } else { pal.text };
                let sec_col = if dim {
                    pal.text_disabled
                } else {
                    pal.text_secondary
                };
                draw_system_icon(ui, row_icon_center(rect, m), m.icon, e, tint);

                let name_rect = Rect::from_min_max(
                    pos2(row_name_left(rect, m), rect.top()),
                    pos2(rect.left() + name_w - m.pad * 0.5, rect.bottom()),
                );
                let renaming_here = rename.as_ref().is_some_and(|r| r.path == e.path);
                if renaming_here {
                    let rs = rename.as_mut().unwrap();
                    let id = Id::unique(("rename_edit", tab_id));
                    let er = name_rect.shrink2(vec2(0.0, m.accessibility_scale * 2.0));
                    let te = egui::TextEdit::singleline(&mut rs.text)
                        .id(id)
                        .font(FontId::proportional(m.font))
                        .margin(Margin::symmetric(4, 0))
                        .desired_width(er.width())
                        .align(Align2::LEFT_CENTER);
                    // Use `new_child` (not `scope_builder` / `put`) so rendering the TextEdit
                    // never calls `advance_cursor_after_rect` on the parent ScrollArea, which
                    // would expand or contract the table rows.
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(er));
                    child.spacing_mut().interact_size.y = 0.0;
                    let tr = child.add_sized(er.size(), te);
                    let fast_reclick_to_open = rs.click_started.is_some_and(|t| {
                        t.elapsed() <= double_click_delay(ui)
                            && rs.text == e.name
                            && ui.input(|i| {
                                i.pointer.primary_clicked()
                                    && i.pointer.interact_pos().is_some_and(|p| rect.contains(p))
                            })
                    });
                    if fast_reclick_to_open {
                        actions.push(Action::CancelRename);
                        actions.push(Action::Open(rs.path.clone()));
                    } else if rs.focus_pending {
                        tr.request_focus();
                        let total_chars = rs.text.chars().count();
                        let stem = if rs.is_dir {
                            total_chars
                        } else {
                            match rs.text.rfind('.') {
                                Some(i) if i > 0 => rs.text[..i].chars().count(),
                                _ => total_chars,
                            }
                        };
                        select_range(ui, id, 0, stem);
                        rs.focus_pending = false;
                        ui.request_repaint();
                    } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        actions.push(Action::CancelRename);
                    } else if tr.lost_focus() {
                        actions.push(Action::CommitRename(rs.path.clone(), rs.text.clone()));
                    }
                } else {
                    // In search results, show where the item lives relative to the searched folder.
                    let label;
                    let name_text: &str = if searching_now {
                        let scope = current_search_scope == SearchScope::System;
                        label = match e.path.parent().and_then(|p| if scope { Some(p) } else { p.strip_prefix(&*dir).ok() }) {
                            Some(rel) if !rel.as_os_str().is_empty() =>
                                format!("{}   \u{2192}   {}", e.name, rel.display()),
                            _ => e.name.clone(),
                        };
                        &label
                    } else {
                        &e.name
                    };
                    paint_text(
                        ui,
                        name_rect,
                        name_text,
                        FontId::proportional(m.font),
                        text_col,
                        false,
                    );
                }

                // A folder whose size is still being summed: show a spinner next to the running total.
                let scanning = has_scanner && e.is_dir && !e.is_link && !searching_now
                    && (e.dir_size.is_none() || e.dir_partial);
                let size_text = if e.is_dir {
                    match (e.dir_size, e.is_link) {
                        (Some(s), _) => format_size(s),
                        (None, true) => "-".to_owned(),
                        (None, false) if searching_now => "-".to_owned(),
                        (None, false) => "".to_owned(),
                    }
                } else {
                    format_size(e.size)
                };
                let mut cx = rect.left() + name_w;
                for ci in 0..3 {
                    if !show[ci] {
                        continue;
                    }
                    let cw = w(ci);
                    let cell = Rect::from_min_size(pos2(cx, rect.top()), vec2(cw, row_ctx.row_h))
                        .shrink2(vec2(m.pad * 0.6, 0.0));
                    let (text, color) = match ci {
                        0 => (e.date_text.as_str(), sec_col),
                        1 => (e.type_text.as_str(), sec_col),
                        _ => (
                            size_text.as_str(),
                            if e.is_dir && e.dir_size.is_none() {
                                pal.text_disabled
                            } else {
                                sec_col
                            },
                        ),
                    };
                    let text_rect = if ci == 2 && scanning {
                        size_cell_spinner(ui, &m, &pal, cell, text)
                    } else {
                        cell
                    };
                    paint_text(ui, text_rect, text, FontId::proportional(m.font), color, ci == 2);
                    cx += cw;
                }

                if (resp.clicked() || resp.secondary_clicked()) && !renaming_here && !picker {
                    let was_sole_selected = is_sel && selected.len() == 1;
                    let mods = ui.input(|i| i.modifiers);
                    *typeahead_reset = true;
                    if resp.clicked() && mods.command {
                        // Ctrl-click toggles one item.
                        if !selected.remove(&e.path) {
                            selected.insert(e.path.clone());
                        }
                        *anchor = Some(e.path.clone());
                    } else if resp.clicked() && mods.shift && anchor.is_some() {
                        // Shift-click selects the range from the anchor to this row.
                        let from = anchor
                            .as_ref()
                            .and_then(|a| view.iter().position(|&v| &entries[v].path == a))
                            .unwrap_or(vi);
                        let (lo, hi) = (from.min(vi), from.max(vi));
                        selected.clear();
                        for pos in lo..=hi {
                            selected.insert(entries[view[pos]].path.clone());
                        }
                    } else if !(resp.secondary_clicked() && is_sel) {
                        // Right-clicking inside the selection keeps it, so the menu acts on all of it.
                        selected.clear();
                        selected.insert(e.path.clone());
                        *anchor = Some(e.path.clone());
                    }
                    if resp.clicked() {
                        *typeahead_kind = if selected.contains(&e.path) {
                            Some(e.is_dir)
                        } else {
                            None
                        };
                        let plain_click = !mods.command
                            && !mods.shift
                            && !resp.double_clicked()
                            && !resp.triple_clicked();
                        let on_name = resp
                            .interact_pointer_pos()
                            .is_some_and(|p| name_rect.contains(p));
                        let can_rename = archive_of(&e.path).is_none()
                            && !touches_locked(locked, std::slice::from_ref(&e.path));
                        if plain_click && was_sole_selected && on_name && can_rename {
                            *rename_click_at = Some(Instant::now());
                            actions.push(Action::Rename(e.path.clone()));
                        }
                    } else if resp.secondary_clicked() && !is_sel {
                        *typeahead_kind = None;
                    }
                }
                if picker && resp.clicked() && !resp.double_clicked() && !renaming_here {
                    // The picker takes one item at a time; clicking the selected row again
                    // deselects it, so the open folder is the target again.
                    selected.clear();
                    *anchor = None;
                    if !is_sel {
                        selected.insert(e.path.clone());
                        *anchor = Some(e.path.clone());
                    }
                }
                if picker && resp.secondary_clicked() && !is_sel && !renaming_here {
                    // Right-clicking a row selects it, so the menu (and the Del / F2 keys) act on it.
                    selected.clear();
                    selected.insert(e.path.clone());
                    *anchor = Some(e.path.clone());
                }
                if resp.double_clicked() && !renaming_here {
                    actions.push(Action::Open(e.path.clone()));
                }
                if resp.middle_clicked() && (e.is_dir || has_archive_ext(&e.path)) {
                    actions.push(Action::NewTabAt(e.path.clone()));
                }

                if picker {
                    // The picker's row menu: just the folder operations it can do itself.
                    scroll_context_menu(&resp, |ui| {
                        let in_archive = archive_of(&e.path).is_some();
                        if e.is_dir && menu_item(ui, m, pal, Some("external"), "Open", Some("Enter"), true) {
                            actions.push(Action::Open(e.path.clone()));
                        }
                        if e.is_dir && menu_item(ui, m, pal, Some("rename"), "Rename", Some("F2"), !in_archive) {
                            actions.push(Action::Rename(e.path.clone()));
                        }
                        if menu_item(ui, m, pal, Some("delete"), "Delete", Some("Del"), !in_archive) {
                            actions.push(Action::Delete(vec![e.path.clone()]));
                        }
                    });
                }
                if !picker {
                scroll_context_menu(&resp, |ui| {
                    let p = &e.path;
                    // Menu actions apply to the whole selection when the clicked row is part of it.
                    let targets: Vec<PathBuf> = if selected.contains(&e.path) {
                        view.iter()
                            .map(|&i| &entries[i].path)
                            .filter(|q| selected.contains(*q))
                            .cloned()
                            .collect()
                    } else {
                        vec![e.path.clone()]
                    };
                    if menu_item(ui, m, pal, Some("external"), "Open", Some("Enter"), true) {
                        actions.push(Action::Open(p.clone()));
                        
                    }
                    #[cfg(windows)]
                    if menu_item(ui, m, pal, Some("app"), "Open with…", None, true) {
                        actions.push(Action::OpenWith(p.clone()));
                    }
                    // Elevated variants: programs run as administrator, folders open in a new elevated window.
                    let runnable = !e.is_dir
                        && e.path
                            .extension()
                            .and_then(|x| x.to_str())
                            .is_some_and(|x| ["exe", "bat", "cmd", "msi", "com", "lnk", "ps1"].contains(&x.to_lowercase().as_str()));
                    if runnable && menu_item(ui, m, pal, Some("app"), "Run as administrator", None, true) {
                        actions.push(Action::RunAsAdmin(p.clone()));
                    }
                    if e.is_dir && menu_item(ui, m, pal, Some("app"), "Open as administrator", None, true) {
                        actions.push(Action::OpenFolderAsAdmin(p.clone()));
                    }
                    if e.is_dir && archive_of(p).is_none() {
                        if menu_item(ui, m, pal, Some("image"), "Change folder icon…", None, true) {
                            actions.push(Action::ChangeFolderIcon(p.clone()));
                        }
                        if custom_icon_of(p).is_some()
                            && menu_item(ui, m, pal, Some("refresh"), "Reset folder icon", None, true)
                        {
                            actions.push(Action::ResetFolderIcon(p.clone()));
                        }
                    }
                    // An opened zip is read-only (it is shown from a temporary unpacked copy).
                    let in_archive = archive_of(p).is_some();
                    // Being restored into place right now: can't be moved, renamed or deleted.
                    let restoring = touches_locked(locked, &targets);
                    if (e.is_dir || has_archive_ext(&e.path))
                        && menu_item(ui, m, pal, Some("new_tab"), "Open in new tab", None, true)
                    {
                        actions.push(Action::NewTabAt(p.clone()));
                        
                    }
                    if searching_now {
                        open_containing_menu_item(ui, m, pal, p, actions);
                    }
                    pin_menu_item(ui, m, pal, p, actions);
                    ui.separator();
                    if menu_item(ui, m, pal, Some("cut"), "Cut", Some("Ctrl+X"), !in_archive && !restoring) {
                        actions.push(Action::Cut(targets.clone()));
                        
                    }
                    if menu_item(ui, m, pal, Some("copy"), "Copy", Some("Ctrl+C"), true) {
                        actions.push(Action::Copy(targets.clone()));
                        
                    }
                    if menu_item(ui, m, pal, Some("paste"), "Paste", Some("Ctrl+V"), !in_archive) {
                        actions.push(Action::Paste);
                        
                    }
                    if menu_item(ui, m, pal, Some("link"), "Copy path", None, true) {
                        actions.push(Action::CopyPath(targets.clone()));
                        
                    }
                    if menu_item(
                        ui,
                        m,
                        pal,
                        Some("rename"),
                        "Rename",
                        Some("F2"),
                        targets.len() == 1 && !in_archive && !restoring,
                    ) {
                        actions.push(Action::Rename(p.clone()));
                        
                    }
                    if menu_item(ui, m, pal, Some("delete"), "Delete", Some("Del"), !in_archive && !restoring) {
                        actions.push(Action::Delete(targets.clone()));
                        
                    }
                    if menu_item(ui, m, pal, Some("delete"), "Delete permanently", Some("Shift+Del"), !in_archive && !restoring) {
                        actions.push(Action::DeletePermanently(targets.clone()));

                    }
                    ui.separator();
                    // Native zip support: unzipped items can be compressed, zip files extracted.
                    let zips: Vec<PathBuf> =
                        targets.iter().filter(|t| has_archive_ext(t)).cloned().collect();
                    if !zips.is_empty() {
                        if menu_item(ui, m, pal, Some("archive"), "Extract all", None, true) {
                            actions.push(Action::Extract(zips.clone()));
                        }
                        if menu_item(ui, m, pal, Some("browse"), "Extract to…", None, true) {
                            actions.push(Action::ExtractTo(zips));
                        }
                    }
                    if menu_item(
                        ui,
                        m,
                        pal,
                        Some("archive"),
                        "Compress to ZIP file",
                        None,
                        !in_archive,
                    ) {
                        actions.push(Action::Compress(targets.clone()));
                    }
                    if has_peazip {
                        ui.separator();
                        if menu_item(ui, m, pal, Some("archive"), "Open with PeaZip", None, true) {
                            actions.push(Action::PeaOpen(p.clone()));
                            
                        }
                        if menu_item(
                            ui,
                            m,
                            pal,
                            Some("archive"),
                            "Add to archive with PeaZip…",
                            None,
                            true,
                        ) {
                            actions.push(Action::PeaAdd(p.clone()));
                            
                        }
                    }
                    ui.separator();
                    if lnk_resolver::is_lnk(p)
                        && menu_item(ui, m, pal, Some("folder"), "Open shortcut location", None, true)
                    {
                        actions.push(Action::OpenShortcutLocation(p.clone()));
                    }
                    if menu_item(
                        ui,
                        m,
                        pal,
                        Some("info"),
                        "Properties",
                        Some("Alt+Enter"),
                        true,
                    ) {
                        actions.push(Action::Properties(p.clone(), context_menu_pos(ui)));
                    }
                });
                }
            });
        },
    );
}
