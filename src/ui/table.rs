//! Reusable virtualized list-table widget shared by the file list and the Recycle Bin.

use crate::prelude::*;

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

// ==============================================================================================
// Unified Table widget
// ==============================================================================================

/// Lays out a table inside `rect` with the standard `m.pad` horizontal breathing room,
/// passing the full outer `rect` as `hit` so clicks and rubber-band drags can start in the
/// blank side gutters without overlapping the sidebar resize handle.
pub(crate) fn table_pane(
    ui: &mut Ui,
    rect: Rect,
    m: &Metrics,
    tab_id: u64,
    add_contents: impl FnOnce(&mut Ui, Rect),
) {
    let gutter = m.pad;
    let inner = Rect::from_min_max(
        pos2(rect.left() + gutter, rect.top()),
        pos2(rect.right() - gutter, rect.bottom()),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .id_salt(("tab_body", tab_id))
            .max_rect(inner),
        |ui| add_contents(ui, rect),
    );
}

/// One column in a [`Table`] header.
#[derive(Clone, Copy)]
pub(crate) struct TableColumn {
    pub(crate) label: &'static str,
    pub(crate) width: f32,
    pub(crate) visible: bool,
    pub(crate) align_right: bool,
    pub(crate) sort_active: bool,
    pub(crate) sort_asc: bool,
}

/// Where a rubber-band selection drag is allowed to start.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RubberBandMode {
    /// Disabled (e.g. inline rename or single-select folder picker).
    Disabled,
    /// Only in the blank margins / extra bottom rows (file rows drag-to-copy instead).
    BlankSpaceOnly,
    /// Anywhere in the body past the sidebar resize edge and clear of the scrollbar.
    Anywhere,
}

/// Shared layout and pointer state passed into each row closure during [`TableBody::scroll_rows`].
pub(crate) struct TableRowCtx {
    pub(crate) avail: f32,
    pub(crate) row_h: f32,
    pub(crate) press_pos: Option<egui::Pos2>,
    pub(crate) sb_x: f32,
}

/// Allocates a single table row and paints its hover/selection fill and Fluent accent marker.
pub(crate) fn table_row(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    ctx: &TableRowCtx,
    selected: bool,
) -> (Rect, egui::Response) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ctx.avail, ctx.row_h), Sense::click());
    let bg = if selected {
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
    if selected {
        paint_sel_marker(ui, rect, m, pal);
    }
    (rect, resp)
}

/// Standard icon centre for the first column of a table row.
pub(crate) fn row_icon_center(rect: Rect, m: &Metrics) -> egui::Pos2 {
    pos2(rect.left() + m.pad + m.icon / 2.0, rect.center().y)
}

/// Standard left x edge for the Name text in the first column of a table row.
pub(crate) fn row_name_left(rect: Rect, m: &Metrics) -> f32 {
    rect.left() + m.pad * 1.7 + m.icon
}

/// Reusable virtualized list-table widget: notification bar, sortable column header,
/// gutter-aware body hit area, rubber-band drag selection (clear of both the sidebar resize edge
/// and the floating scrollbar), extra blank bottom rows, and keyboard scroll-to-row.
#[derive(Clone, Copy)]
pub(crate) struct Table {
    scope: &'static str,
    tab_id: u64,
    hit: Rect,
    avail: f32,
}

impl Table {
    pub(crate) fn new(scope: &'static str, tab_id: u64, hit: Rect, ui: &Ui, m: &Metrics) -> Self {
        let avail = (ui.available_width() - m.pad * 0.5).max(100.0);
        Self {
            scope,
            tab_id,
            hit,
            avail,
        }
    }

    pub(crate) fn avail(&self) -> f32 {
        self.avail
    }

    /// Renders the shared top notification / error bar spanning the table width.
    pub(crate) fn notice_bar(
        &self,
        ui: &mut Ui,
        m: &Metrics,
        pal: &Palette,
        notice: &mut Option<Notice>,
        error: &mut Option<String>,
        actions: &mut Vec<Action>,
    ) {
        notice_bar(ui, m, pal, self.tab_id, self.avail, notice, error, actions);
    }

    /// Draws the sortable column header and bottom divider line. Returns the clicked column index.
    pub(crate) fn header(
        &self,
        ui: &mut Ui,
        m: &Metrics,
        pal: &Palette,
        columns: &[TableColumn],
    ) -> Option<usize> {
        self.header_with(ui, m, pal, columns, |_, _, _| {})
    }

    /// Draws the sortable column header, invoking `on_col_edge(ui, col_idx, col_rect)` after each
    /// visible column (used by the file table for column-resize handles). Returns the clicked column.
    pub(crate) fn header_with(
        &self,
        ui: &mut Ui,
        m: &Metrics,
        pal: &Palette,
        columns: &[TableColumn],
        mut on_col_edge: impl FnMut(&mut Ui, usize, Rect),
    ) -> Option<usize> {
        let header_h = m.row_h * 0.95;
        let (hrect, _) = ui.allocate_exact_size(vec2(self.avail, header_h), Sense::hover());
        let mut x = hrect.left();
        let mut clicked = None;
        for (c, col) in columns.iter().enumerate() {
            if !col.visible {
                continue;
            }
            let crect = Rect::from_min_size(pos2(x, hrect.top()), vec2(col.width, header_h));
            x += col.width;
            let resp = ui.interact(
                crect,
                Id::unique((self.scope, "hdr", self.tab_id, c)),
                Sense::click(),
            );
            hover_fill(
                ui,
                crect.shrink2(vec2(m.accessibility_scale * 2.0, m.accessibility_scale * 2.0)),
                &resp,
                pal,
                m,
            );
            let color = if col.sort_active {
                pal.text
            } else {
                pal.text_secondary
            };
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
                col.label,
                FontId::proportional(m.font * 0.93),
                color,
                col.align_right,
            );
            if col.sort_active {
                let tw = text_width(ui, col.label, m.font * 0.93);
                let ax = if col.align_right {
                    tr.right() - tw - m.small_icon * 0.7
                } else {
                    (text_left + tw + m.small_icon * 0.7).min(crect.right() - m.small_icon * 0.5)
                };
                draw_icon(
                    ui,
                    pos2(ax, crect.center().y),
                    m.small_icon * 0.75,
                    if col.sort_asc {
                        "sort_ascending"
                    } else {
                        "sort_descending"
                    },
                    pal.text_secondary,
                );
            }
            if resp.clicked() {
                clicked = Some(c);
            }
            on_col_edge(ui, c, crect);
        }
        ui.painter().line_segment(
            [
                pos2(hrect.left(), hrect.bottom()),
                pos2(hrect.right(), hrect.bottom()),
            ],
            Stroke::new(1.0_f32, pal.divider),
        );
        clicked
    }

    /// Starts the table body below the header, setting up the gutter-spanning click/drag area.
    pub(crate) fn begin_body(self, ui: &mut Ui, m: &Metrics) -> TableBody {
        ui.add_space(m.pad * 0.3);
        let body_rect = ui.available_rect_before_wrap();
        // The click/drag area reaches into the blank side margins, so a selection drag (or a click
        // that clears the selection) can start next to the rows instead of having to hit a row.
        let band_hit = Rect::from_min_max(pos2(self.hit.left(), body_rect.top()), self.hit.max);
        let resp = ui.interact(
            band_hit,
            Id::unique((self.scope, "body", self.tab_id)),
            Sense::click(),
        );
        TableBody {
            table: self,
            body_rect,
            band_hit,
            resp,
        }
    }
}

/// Interactive table body returned by [`Table::begin_body`].
pub(crate) struct TableBody {
    table: Table,
    body_rect: Rect,
    band_hit: Rect,
    resp: egui::Response,
}

impl TableBody {
    /// True when the user clicked empty body space (including the side gutters).
    pub(crate) fn clicked(&self) -> bool {
        self.resp.clicked()
    }

    /// Attaches the empty-space context menu to the body (including the side gutters).
    pub(crate) fn context_menu(&self, add_contents: impl FnOnce(&mut Ui)) {
        scroll_context_menu(&self.resp, add_contents);
    }

    /// Paints the centred empty-state message when there are no rows to display.
    pub(crate) fn empty_message(&self, ui: &Ui, m: &Metrics, pal: &Palette, msg: &str) {
        ui.painter().text(
            pos2(self.body_rect.center().x, self.body_rect.top() + m.row_h * 2.5),
            Align2::CENTER_CENTER,
            msg,
            FontId::proportional(m.font),
            pal.text_secondary,
        );
    }

    /// Renders the virtualized scrolling row list, rubber-band selection, blank bottom rows,
    /// rubber-band overlay, and keyboard scroll-to-row handling.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scroll_rows(
        &self,
        ui: &mut Ui,
        m: &Metrics,
        pal: &Palette,
        scroll_id: impl Hash + std::fmt::Debug,
        row_count: usize,
        band_mode: RubberBandMode,
        scroll_to: &mut Option<usize>,
        scroll_center: &mut bool,
        add_contents: impl FnOnce(&mut Ui, &TableRows),
    ) {
        let row_h = m.row_h;
        let avail = self.table.avail;
        let scope = self.table.scope;
        let tab_id = self.table.tab_id;
        let body_rect = self.body_rect;
        let band_hit = self.band_hit;

        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical()
            .id_salt(scroll_id)
            .scroll_source(ScrollSource {
                drag: DragScroll::Never,
                ..Default::default()
            })
            .auto_shrink([false, false])
            // Two extra blank rows below the list: always some empty space to start a drag in.
            .show_rows(ui, row_h, row_count + 2, |ui, range| {
                let content_top = ui.max_rect().top() - range.start as f32 * row_h;
                let press_pos = ui.input(|i| {
                    if i.pointer.primary_pressed() {
                        i.pointer.interact_pos()
                    } else {
                        None
                    }
                });
                let sb_x =
                    scrollbar_left_edge(ui, body_rect.right().min(ui.clip_rect().right()));
                let rows_left = ui.max_rect().left();
                let press_on_row = press_pos.is_some_and(|p| {
                    let y = p.y - content_top;
                    p.x >= rows_left
                        && p.x < rows_left + avail
                        && p.x <= sb_x
                        && y >= 0.0
                        && ((y / row_h) as usize) < row_count
                });
                // Prevent overlap between the sidebar resize drag area and rubber-band selection.
                let sidebar_edge_margin = m.accessibility_scale * 2.5;
                let band_start_area = Rect::from_min_max(
                    pos2(band_hit.left() + sidebar_edge_margin, band_hit.top()),
                    band_hit.max,
                );
                let band_enabled = match band_mode {
                    RubberBandMode::Disabled => false,
                    RubberBandMode::BlankSpaceOnly => !press_on_row,
                    RubberBandMode::Anywhere => true,
                };
                let band = rubber_band(
                    ui,
                    m,
                    Id::unique((scope, "rubber", tab_id)),
                    content_top,
                    row_h,
                    row_count,
                    band_enabled,
                    band_start_area,
                );
                let first_vis =
                    ((ui.clip_rect().top() - content_top) / row_h).ceil().max(0.0) as usize;
                let last_vis =
                    ((ui.clip_rect().bottom() - content_top) / row_h).floor().max(0.0) as usize;
                let rows = TableRows {
                    range: range.clone(),
                    row_count,
                    visible_rows: (first_vis.min(row_count), last_vis),
                    row_ctx: TableRowCtx {
                        avail,
                        row_h,
                        press_pos,
                        sb_x,
                    },
                    band,
                    band_base_id: Id::unique((scope, "rubber_base", tab_id)),
                };
                add_contents(ui, &rows);

                if let Some(u) = &rows.band {
                    paint_band(ui, pal, u.rect);
                }

                // Keyboard navigation / type-ahead: bring the selected row into view even if it isn't
                // rendered yet. Centered jumps use a lazy window so rows already comfortably inside
                // the viewport don't cause a scroll, while rows near the top/bottom edges or off-screen
                // still scroll to center.
                if let Some(vi) = scroll_to.take() {
                    let center = std::mem::take(scroll_center);
                    let top = ui.max_rect().top() - range.start as f32 * row_h;
                    let target = Rect::from_min_size(
                        pos2(ui.max_rect().left(), top + vi as f32 * row_h),
                        vec2(avail, row_h),
                    );
                    if !center || !inside_lazy_window(ui.clip_rect(), target, row_h) {
                        ui.scroll_to_rect(target, center.then_some(Align::Center));
                    }
                }
            });
    }
}

/// Returns `true` when `target` sits comfortably inside the visible viewport `clip` (outside a
/// top/bottom edge margin of up to 2 rows, capped at 25% of the viewport height), so a lazy-window
/// jump can leave the scroll position untouched.
fn inside_lazy_window(clip: Rect, target: Rect, row_h: f32) -> bool {
    let view_h = clip.height();
    let edge = (row_h * 2.0).min((view_h - row_h).max(0.0) * 0.25);
    target.top() >= clip.top() + edge - 0.5 && target.bottom() <= clip.bottom() - edge + 0.5
}

/// Virtualized row range and active rubber-band state passed into [`TableBody::scroll_rows`].
pub(crate) struct TableRows {
    range: std::ops::Range<usize>,
    row_count: usize,
    visible_rows: (usize, usize),
    row_ctx: TableRowCtx,
    band: Option<BandUpdate>,
    band_base_id: Id,
}

impl TableRows {
    /// Visible row range `(first_visible, last_visible_excl)` within the table's scroll viewport.
    pub(crate) fn visible_rows(&self) -> (usize, usize) {
        self.visible_rows
    }
    /// Applies the active rubber-band drag to `selected`, snapshotting the pre-drag selection on
    /// the first frame of an additive drag. Returns `Some(u.end)` whenever a band update occurred
    /// so the caller can update its keyboard anchor.
    pub(crate) fn apply_band<K>(
        &self,
        ui: &mut Ui,
        selected: &mut HashSet<K>,
        mut key_of: impl FnMut(usize) -> K,
    ) -> Option<Option<usize>>
    where
        K: Eq + Hash + Clone + Send + Sync + 'static,
    {
        let u = self.band.as_ref()?;
        if u.started {
            let base: Vec<K> = if u.additive {
                selected.iter().cloned().collect()
            } else {
                Vec::new()
            };
            ui.data_mut(|d| d.insert_temp(self.band_base_id, base));
        }
        let base: Vec<K> = ui.data(|d| d.get_temp(self.band_base_id)).unwrap_or_default();
        selected.clear();
        selected.extend(base);
        if let Some((lo, hi)) = u.span {
            for vi in lo..=hi {
                selected.insert(key_of(vi));
            }
        }
        Some(u.end)
    }

    /// Iterates the visible real rows (skipping the extra blank bottom rows).
    pub(crate) fn for_each_row(
        &self,
        ui: &mut Ui,
        mut draw_row: impl FnMut(&mut Ui, usize, &TableRowCtx),
    ) {
        for vi in self.range.clone() {
            if vi >= self.row_count {
                break; // the blank rows
            }
            draw_row(ui, vi, &self.row_ctx);
        }
    }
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

    #[test]
    fn lazy_window_skips_interior_rows_and_scrolls_edges() {
        let row_h = 28.0;
        // 20-row viewport from y = 100 to y = 660; edge margin = 2 rows = 56 px.
        let clip = Rect::from_min_size(pos2(0.0, 100.0), vec2(400.0, 20.0 * row_h));
        let row = |idx: i32| {
            Rect::from_min_size(pos2(0.0, 100.0 + idx as f32 * row_h), vec2(400.0, row_h))
        };

        // Comfortably inside the viewport (rows 2..=17) -> no scroll.
        assert!(inside_lazy_window(clip, row(2), row_h));
        assert!(inside_lazy_window(clip, row(10), row_h));
        assert!(inside_lazy_window(clip, row(17), row_h));

        // Right on the top/bottom edges (rows 0, 1, 18, 19) -> should scroll.
        assert!(!inside_lazy_window(clip, row(0), row_h));
        assert!(!inside_lazy_window(clip, row(1), row_h));
        assert!(!inside_lazy_window(clip, row(18), row_h));
        assert!(!inside_lazy_window(clip, row(19), row_h));

        // Completely off-screen -> should scroll.
        assert!(!inside_lazy_window(clip, row(-3), row_h));
        assert!(!inside_lazy_window(clip, row(25), row_h));
    }
}
