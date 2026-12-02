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

/// Fill for a selected row. Deliberately stronger than the generic accent wash used elsewhere.
pub(crate) fn sel_fill(pal: &Palette, hovered: bool) -> Color32 {
    let base = if hovered {
        pal.selected_hover
    } else {
        pal.selected
    };
    base.gamma_multiply(1.55)
}

/// Fluent-style accent indicator on the left edge of a selected row.
pub(crate) fn paint_sel_marker(ui: &Ui, rect: Rect, m: &Metrics, pal: &Palette) {
    let marker = Rect::from_center_size(
        pos2(rect.left() + m.accessibility_scale * 4.0, rect.center().y),
        vec2(m.accessibility_scale * 3.0, rect.height() * 0.5),
    );
    ui.painter()
        .rect_filled(marker, CornerRadius::same(2), pal.accent);
}

#[derive(Clone, Default)]
pub(crate) struct Rubber {
    /// Where the button went down (screen space) - used for the drag threshold.
    pub(crate) press: egui::Pos2,
    /// x in screen space, y in *content* space, so the band stays anchored while the list scrolls.
    pub(crate) origin: egui::Pos2,
    pub(crate) active: bool,
    pub(crate) additive: bool,
}

pub(crate) struct BandUpdate {
    /// First frame of this drag: the caller should snapshot the selection it wants to keep.
    pub(crate) started: bool,
    /// Ctrl/Shift was held on press: keep the old selection and add to it.
    pub(crate) additive: bool,
    /// Inclusive range of list rows touched by the band.
    pub(crate) span: Option<(usize, usize)>,
    /// Row under the pointer (becomes the keyboard anchor).
    pub(crate) end: Option<usize>,
    /// Band rectangle in screen space, clipped to the list viewport.
    pub(crate) rect: Rect,
}

/// Left-most x coordinate (in points) where the vertical scrollbar can grab a drag.
///
/// Accounts for `ScrollStyle::bar_outer_margin`, `bar_width`, and egui's hit-test expansion
/// (`interaction.interact_radius`) plus a small safety pad so drags aimed at the floating
/// scrollbar never arm row drags or rubber-band selection.
pub(crate) fn scrollbar_left_edge(ui: &Ui, outer_right: f32) -> f32 {
    let scroll = &ui.spacing().scroll;
    outer_right
        - scroll.bar_outer_margin
        - scroll.bar_width
        - ui.style().interaction.interact_radius
        - 2.0
}

/// Drag-to-select for a virtualised, fixed-row-height list. Call it from inside the `show_rows`
/// closure (before drawing the rows) with the y of the first row of the whole list.
pub(crate) fn rubber_band(
    ui: &mut Ui,
    _m: &Metrics,
    id: Id,
    content_top: f32,
    row_h: f32,
    rows: usize,
    enabled: bool,
    hit: Rect,
) -> Option<BandUpdate> {
    let viewport = ui.clip_rect();
    let (pressed, down, pos, latest, dt, mods) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.interact_pos(),
            i.pointer.latest_pos(),
            i.stable_dt,
            i.modifiers,
        )
    });
    let mut state: Option<Rubber> = ui.data_mut(|d| d.get_temp(id));

    if pressed && enabled && state.is_none() {
        if let Some(press_position) = pos {
            // In a vertical-only `ScrollArea`, `ui.clip_rect().right()` extends out to the parent
            // panel's clip rect (past `m.pad`), whereas `ui.max_rect().right()` is the scroll
            // area's actual inner/outer right edge where egui anchors the floating scrollbar.
            let outer_right = ui.max_rect().right().min(viewport.right());
            let on_scrollbar = press_position.x > scrollbar_left_edge(ui, outer_right);
            // layer_id_at() is None over plain panels and Some(..) over dialogs/menus/popups.
            let covered = ui.layer_id_at(press_position).is_some_and(|l| l != ui.layer_id());
            // Another widget already owns this drag.
            let other_drag = ui.ctx().dragged_id().is_some();
            // `hit` is the viewport plus the blank margins around it: a drag may start there too.
            // If another widget already owns this drag interaction, do not draw the rubber band selection.
            if hit.contains(press_position) && !on_scrollbar && !covered && !other_drag {
                state = Some(Rubber {
                    press: press_position,
                    origin: pos2(press_position.x, press_position.y - content_top),
                    active: false,
                    additive: mods.command || mods.shift,
                });
            }
        }
    }
    let mut r = state?;
    // `ScrollArea::end()` claims the scrollbar drag after `show_rows` finishes on the press frame,
    // so abort here as soon as any egui widget owns the drag.
    if !down || ui.ctx().dragged_id().is_some() {
        ui.data_mut(|d| d.remove_temp::<Rubber>(id));
        return None;
    }
    let Some(p) = latest else {
        ui.data_mut(|d| d.insert_temp(id, r));
        return None;
    };

    // Stay clear of egui's own click threshold (6 px) so a drag never also counts as a click.
    let mut started = false;
    if !r.active && (p - r.press).length() > 7.0 {
        r.active = true;
        started = true;
    }
    let mut out = None;
    if r.active {
        ui.request_repaint();

        // Auto-scroll while the pointer is above/below the list.
        let dy = if p.y > viewport.bottom() {
            p.y - viewport.bottom()
        } else if p.y < viewport.top() {
            p.y - viewport.top()
        } else {
            0.0
        };
        if dy != 0.0 {
            ui.scroll_with_delta(vec2(0.0, -dy.clamp(-80.0, 80.0) * 10.0 * dt));
        }

        let cur_y = p.y - content_top;
        let (y0, y1) = (r.origin.y.min(cur_y), r.origin.y.max(cur_y));
        let span = if rows == 0 || y1 < 0.0 || y0 >= rows as f32 * row_h {
            None
        } else {
            let lo = (y0.max(0.0) / row_h).floor() as usize;
            let hi = ((y1 / row_h).floor() as usize).min(rows - 1);
            Some((lo.min(rows - 1), hi))
        };
        let end = if rows == 0 {
            None
        } else {
            Some(((cur_y / row_h).floor().max(0.0) as usize).min(rows - 1))
        };
        let origin_screen = pos2(r.origin.x, r.origin.y + content_top);
        out = Some(BandUpdate {
            started,
            additive: r.additive,
            span,
            end,
            rect: Rect::from_two_pos(origin_screen, p).intersect(viewport),
        });
    }
    ui.data_mut(|d| d.insert_temp(id, r));
    out
}

pub(crate) fn paint_band(ui: &Ui, pal: &Palette, rect: Rect) {
    ui.painter()
        .rect_filled(rect, CornerRadius::same(2), pal.accent.gamma_multiply(0.18));
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(2),
        Stroke::new(1.0_f32, pal.accent),
        StrokeKind::Inside,
    );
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
        rename,
        scroll_to,
        scroll_center,
        sort_col,
        sort_asc,
        view_dirty,
        notice,
        git_error,
        loading,
        search,
        ..
    } = tab;
    let tab_id = *tab_id;
    let picker = matches!(mode, TableMode::Picker { .. });
    // `view` holds indices into whichever list is on screen.
    let searching_now = !search.trim().is_empty();
    let entries: &Vec<Entry> = if searching_now {
        &*search_results
    } else {
        &*entries
    };
    let avail = (ui.available_width() - m.pad * 0.5).max(100.0);

    // ---- Notification bar (errors in red, everything else in green)
    notice_bar(ui, m, pal, tab_id, avail, notice, git_error, actions);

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
    let header_h = m.row_h * 0.95;
    let (hrect, _) = ui.allocate_exact_size(vec2(avail, header_h), Sense::hover());
    let labels = ["Name", "Date modified", "Type", "Size"];
    let sorts = [
        SortColumn::Name,
        SortColumn::Modified,
        SortColumn::Type,
        SortColumn::Size,
    ];
    let mut x = hrect.left();
    for c in 0..4 {
        if c > 0 && !show[c - 1] {
            continue;
        }
        let cw = if c == 0 { name_w } else { w(c - 1) };
        let crect = Rect::from_min_size(pos2(x, hrect.top()), vec2(cw, header_h));
        x += cw;
        let resp = ui.interact(crect, Id::unique(("hdr", tab_id, c)), Sense::click());
        hover_fill(ui, crect.shrink2(vec2(m.accessibility_scale * 2.0, m.accessibility_scale * 2.0)), &resp, pal, m);
        let active = *sort_col == sorts[c];
        let color = if active { pal.text } else { pal.text_secondary };
        let right = c == 3;
        let text_left = if c == 0 {
            crect.left() + m.pad * 1.7 + m.icon
        } else {
            crect.left() + m.pad * 0.6
        };
        let tr = Rect::from_min_max(
            pos2(text_left, crect.top()),
            pos2(crect.right() - m.pad * 0.6, crect.bottom()),
        );
        paint_text(
            ui,
            tr,
            labels[c],
            FontId::proportional(m.font * 0.93),
            color,
            right,
        );
        if active {
            let tw = text_width(ui, labels[c], m.font * 0.93);
            let ax = if right {
                tr.right() - tw - m.small_icon * 0.7
            } else {
                (text_left + tw + m.small_icon * 0.7).min(crect.right() - m.small_icon * 0.5)
            };
            draw_icon(
                ui,
                pos2(ax, crect.center().y),
                m.small_icon * 0.75,
                if *sort_asc {
                    "sort_ascending"
                } else {
                    "sort_descending"
                },
                pal.text_secondary,
            );
        }
        if resp.clicked() {
            if active {
                *sort_asc = !*sort_asc;
            } else {
                *sort_col = sorts[c];
                *sort_asc = true;
            }
            *view_dirty = true;
        }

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
    }
    if new_cols != base_cols {
        COLS_TOUCHED.store(true, AtomicOrdering::Relaxed);
        *cols = new_cols;
    }
    ui.data_mut(|d| {
        d.insert_temp(cols_id, new_cols);
    });
    ui.painter().line_segment(
        [
            pos2(hrect.left(), hrect.bottom()),
            pos2(hrect.right(), hrect.bottom()),
        ],
        Stroke::new(1.0_f32, pal.divider),
    );

    // ---- body
    ui.add_space(m.pad * 0.3);
    let body_rect = ui.available_rect_before_wrap();
    // The click/drag area reaches into the blank side margins, so a selection drag (or a click that
    // clears the selection) can start next to the rows instead of having to hit a row exactly.
    let band_hit = Rect::from_min_max(pos2(hit.left(), body_rect.top()), hit.max);
    let body_resp = ui.interact(band_hit, Id::unique(("body", tab_id)), Sense::click());
    if body_resp.clicked() {
        selected.clear();
        *anchor = None;
    }
    if let TableMode::Picker { can_make } = mode {
        // The folder picker only offers "New folder" on empty space.
        scroll_context_menu(&body_resp, |ui| {
            if menu_item(ui, m, pal, Some("new_folder"), "New folder", None, can_make) {
                actions.push(Action::NewFolder);
            }
        });
    }
    if !picker {
        scroll_context_menu(&body_resp, |ui| {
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
                actions.push(Action::Properties(dir.clone()));

            }
        });
    }

    if view.is_empty() {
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
        ui.painter().text(
            pos2(body_rect.center().x, body_rect.top() + m.row_h * 2.5),
            Align2::CENTER_CENTER,
            msg,
            FontId::proportional(m.font),
            pal.text_secondary,
        );
        return;
    }

    let row_h = m.row_h;
    let dragging = item_drag_paths(ui);
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::vertical()
        .id_salt(("rows", tab_id, dir.clone()))
        .scroll_source(ScrollSource {
            drag: DragScroll::Never,
            ..Default::default()
        })
        .auto_shrink([false, false])
        // two extra blank rows below the list: always some empty space to start a drag in
        .show_rows(ui, row_h, view.len() + 2, |ui, range| {
            let content_top = ui.max_rect().top() - range.start as f32 * row_h;
            // A press on a row starts dragging that row (drag to copy); only a press in the blank
            // space around/below the rows starts the selection rectangle.
            let press_pos = ui.input(|i| {
                if i.pointer.primary_pressed() {
                    i.pointer.interact_pos()
                } else {
                    None
                }
            });
            let sb_x = scrollbar_left_edge(ui, body_rect.right().min(ui.clip_rect().right())); // keep the scrollbar clear
            let rows_left = ui.max_rect().left();
            let press_on_row = press_pos.is_some_and(|p| {
                let y = p.y - content_top;
                p.x >= rows_left
                    && p.x < rows_left + avail
                    && p.x <= sb_x
                    && y >= 0.0
                    && ((y / row_h) as usize) < view.len()
            });
            // Prevent overlap between the sidebar drag area and the rubber_band drag area.
            let sidebar_edge_margin = m.accessibility_scale * 2.5;
            let band_start_area = Rect::from_min_max(
                pos2(band_hit.left() + sidebar_edge_margin, band_hit.top()),
                band_hit.max,
            );
            let band = rubber_band(
                ui,
                m,
                Id::unique(("rubber", tab_id)),
                content_top,
                row_h,
                view.len(),
                rename.is_none() && !press_on_row && !picker,
                band_start_area,
            );
            if let Some(u) = &band {
                let base_id = Id::unique(("rubber_base", tab_id));
                if u.started {
                    let base: Vec<PathBuf> = if u.additive {
                        selected.iter().cloned().collect()
                    } else {
                        Vec::new()
                    };
                    ui.data_mut(|d| d.insert_temp(base_id, base));
                }
                let base: Vec<PathBuf> = ui.data(|d| d.get_temp(base_id)).unwrap_or_default();
                selected.clear();
                selected.extend(base);
                if let Some((lo, hi)) = u.span {
                    for vi in lo..=hi {
                        selected.insert(entries[view[vi]].path.clone());
                    }
                }
                if let Some(end) = u.end {
                    *anchor = Some(entries[view[end]].path.clone());
                }
            }
            for vi in range.clone() {
                if vi >= view.len() {
                    break; // the blank rows
                }
                let e = &entries[view[vi]];
                let (rect, resp) = ui.allocate_exact_size(vec2(avail, row_h), Sense::click());
                let is_sel = selected.contains(&e.path);
                let bg = if is_sel {
                    sel_fill(pal, resp.hovered())
                } else if resp.hovered() {
                    pal.hover
                } else {
                    Color32::TRANSPARENT
                };
                if bg != Color32::TRANSPARENT {
                    ui.painter().rect_filled(
                        rect.shrink2(vec2(m.accessibility_scale * 2.0, m.accessibility_scale)),
                        CornerRadius::same(m.radius),
                        bg,
                    );
                }
                if is_sel {
                    paint_sel_marker(ui, rect, m, pal);
                }
                // Drag to copy: remember a press on this row; highlight folders as drop targets.
                if let Some(pp) = press_pos.filter(|_| !picker) {
                    let covered = ui.layer_id_at(pp).is_some_and(|l| l != ui.layer_id());
                    if pp.x <= sb_x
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
                draw_system_icon(
                    ui,
                    pos2(rect.left() + m.pad + m.icon / 2.0, rect.center().y),
                    m.icon,
                    e,
                    tint,
                );

                let name_rect = Rect::from_min_max(
                    pos2(rect.left() + m.pad * 1.7 + m.icon, rect.top()),
                    pos2(rect.left() + name_w - m.pad * 0.5, rect.bottom()),
                );
                let renaming_here = rename.as_ref().is_some_and(|r| r.path == e.path);
                if renaming_here {
                    let rs = rename.as_mut().unwrap();
                    let id = Id::unique(("rename_edit", tab_id));
                    let er = name_rect.shrink2(vec2(0.0, m.accessibility_scale * 2.0));
                    let te = egui::TextEdit::singleline(&mut rs.text)
                        .id(id)
                        .margin(Margin::symmetric(4, 0))
                        .desired_width(er.width())
                        .align(Align2::LEFT_CENTER);
                    let tr = ui.put(er, te);
                    if rs.focus_pending {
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
                        let scope = tab.current_search_scope == SearchScope::System;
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
                    let cell = Rect::from_min_size(pos2(cx, rect.top()), vec2(cw, row_h))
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
                    let mods = ui.input(|i| i.modifiers);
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
                        actions.push(Action::Properties(p.clone()));
                        
                    }
                });
                }
            }

            if let Some(u) = &band {
                paint_band(ui, pal, u.rect);
            }

            // Keyboard navigation: bring the selected row into view even if it isn't rendered yet.
            if let Some(vi) = scroll_to.take() {
                let top = ui.max_rect().top() - range.start as f32 * row_h;
                let target = Rect::from_min_size(
                    pos2(ui.max_rect().left(), top + vi as f32 * row_h),
                    vec2(avail, row_h),
                );
                ui.scroll_to_rect(target, std::mem::take(scroll_center).then_some(Align::Center));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floating_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|s| {
            let mut scroll = egui::style::ScrollStyle::floating();
            scroll.bar_width = 6.0;
            scroll.bar_outer_margin = 2.0;
            s.spacing.scroll = scroll;
            s.interaction.interact_radius = 5.0;
        });
        ctx
    }

    fn pointer_input(time: f64, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            time: Some(time),
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0))),
            events,
            ..Default::default()
        }
    }

    #[test]
    fn scrollbar_drag_does_not_start_rubber_band_or_overlap_row_drag_zone() {
        let ctx = floating_ctx();
        let m = Metrics::new(14.0, 1.0, false);
        let pad = m.pad;
        let mut outer_right = 0.0_f32;
        let mut sb_x = 0.0_f32;

        let mut clip_right = 0.0_f32;
        // Prime layout so ScrollArea knows its content height and scrollbar geometry.
        let run_frame = |ctx: &egui::Context,
                         input: egui::RawInput,
                         outer_right: &mut f32,
                         clip_right: &mut f32,
                         sb_x: &mut f32|
         -> Option<BandUpdate> {
            let mut band_out = None;
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        let full = ui.max_rect();
                        let inner = Rect::from_min_max(
                            pos2(full.left() + pad, full.top()),
                            pos2(full.right() - pad, full.bottom()),
                        );
                        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                            let body_rect = ui.available_rect_before_wrap();
                            *outer_right = body_rect.right();
                            let band_hit = Rect::from_min_max(
                                pos2(full.left(), body_rect.top()),
                                full.max,
                            );
                            egui::ScrollArea::vertical()
                                .id_salt("test_scroll")
                                .scroll_source(ScrollSource {
                                    drag: DragScroll::Never,
                                    ..Default::default()
                                })
                                .auto_shrink([false, false])
                                .show_rows(ui, 24.0, 100, |ui, range| {
                                    let content_top = ui.max_rect().top() - range.start as f32 * 24.0;
                                    *clip_right = ui.clip_rect().right();
                                    *sb_x = scrollbar_left_edge(
                                        ui,
                                        body_rect.right().min(ui.clip_rect().right()),
                                    );
                                    band_out = rubber_band(
                                        ui,
                                        &m,
                                        Id::unique("test_rubber"),
                                        content_top,
                                        24.0,
                                        100,
                                        true,
                                        band_hit,
                                    );
                                    for _ in range {
                                        ui.allocate_exact_size(vec2(body_rect.width(), 24.0), Sense::click());
                                    }
                                });
                        });
                    });
            });
            out.textures_delta.clear();
            band_out
        };

        // Frame 1 measures content height; frame 2 animates and registers the scrollbar widget
        // while the pointer hovers the scrollbar (just like a user moving to grab it).
        run_frame(&ctx, pointer_input(0.0, vec![]), &mut outer_right, &mut clip_right, &mut sb_x);
        // The floating scrollbar sits at `[outer_right - 8, outer_right - 2]`, and its left grab
        // edge including `interact_radius` is `outer_right - 13`.
        let egui_grab_left = outer_right - 2.0 - 6.0 - 5.0;
        assert!(
            sb_x < egui_grab_left,
            "sb_x ({sb_x}) must sit strictly left of egui's scrollbar grab edge ({egui_grab_left})"
        );

        // Grab the left edge of the visible floating scrollbar thumb (`outer_right - 7.0`, inside
        // `[outer_right - 8, outer_right - 2]`). Previously `ui.clip_rect().right()` extended past
        // the `m.pad` gutter (`+8.0`), so `clip_right - 14.0` landed at `outer_right - 6.0` — right
        // inside the scrollbar thumb — and armed `ItemDrag` on the row below.
        let grab_pos = pos2(outer_right - 7.0, 40.0);
        let drag_pos = pos2(outer_right - 7.0, 110.0);
        assert!(
            grab_pos.x <= clip_right - 14.0,
            "regression check: old clip_rect heuristic overlapped the scrollbar thumb (grab={}, old_sb_x={})",
            grab_pos.x,
            clip_right - 14.0
        );
        run_frame(
            &ctx,
            pointer_input(0.2, vec![egui::Event::PointerMoved(grab_pos)]),
            &mut outer_right,
            &mut clip_right,
            &mut sb_x,
        );
        let b1 = run_frame(
            &ctx,
            pointer_input(
                0.4,
                vec![egui::Event::PointerButton {
                    pos: grab_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }],
            ),
            &mut outer_right,
            &mut clip_right,
            &mut sb_x,
        );
        let b2 = run_frame(
            &ctx,
            pointer_input(0.6, vec![egui::Event::PointerMoved(drag_pos)]),
            &mut outer_right,
            &mut clip_right,
            &mut sb_x,
        );
        assert!(b1.is_none() && b2.is_none(), "dragging the scrollbar must never start rubber_band");
        assert!(
            ctx.dragged_id().is_some(),
            "egui's scrollbar should own the drag when grabbing the scrollbar thumb"
        );
        assert!(
            grab_pos.x > sb_x,
            "grab position ({}) must be excluded from row ItemDrag (sb_x = {sb_x})",
            grab_pos.x
        );
    }
}
