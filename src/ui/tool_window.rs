//! Separate native windows for tools (file operation progress, Properties): the same look as the main
//! window, with its own caption buttons, the backdrop effect, and a height that fits the content.

use crate::prelude::*;

pub(crate) struct ToolWindow<'a> {
    /// Identifies the window (and what is remembered about it).
    pub(crate) key: &'a str,
    /// The caption drawn in the title bar.
    pub(crate) caption: &'a str,
    pub(crate) width: f32,
    /// Taller content than this scrolls.
    pub(crate) max_height: f32,
    pub(crate) transparency: TransparencyEffect,
    pub(crate) custom_frame: bool,
    /// The window's own close button / Alt+F4 only reports a request; the owner decides what it means.
    /// Set to hold the window open while the owner works on it (for example, to wait for a cancel).
    pub(crate) hold_open: bool,
    /// Optional window-local point (e.g. where a context menu was right-clicked) to place an outer
    /// corner of the newly spawned window at. When `None`, spawns near the current pointer instead.
    pub(crate) anchor: Option<egui::Pos2>,
}

/// Keys of the state remembered about a window: the backdrop that was applied to it (and to which OS window),
/// and the height it was last sized to.
fn state_keys(key: &str) -> (Id, Id) {
    (Id::unique((key, "backdrop")), Id::unique((key, "height")))
}

/// Where the window opened (screen position, points). Decided once, when the window is created: a window
/// that already exists keeps its place, and moving it again every frame would fight the user's dragging.
fn position_id(key: &str) -> Id {
    Id::unique((key, "position"))
}

/// Last OS window title sent for this tool window (deferred viewports update their title via
/// `ViewportCommand::Title` rather than mutating the cached `ViewportBuilder`).
fn title_id(key: &str) -> Id {
    Id::unique((key, "title"))
}

/// Initial screen position for a newly created tool window (None: the system decides).
/// With `anchor`, places an outer corner right at that window-local point; without it, offsets slightly
/// from the current pointer. When `owner_vid` is `Some`, reads the owner window's geometry/pointer
/// instead of the current viewport (needed when building a deferred viewport from the hidden root).
fn initial_position(
    ctx: &egui::Context,
    owner_vid: Option<egui::ViewportId>,
    m: &Metrics,
    window_width: f32,
    anchor: Option<egui::Pos2>,
) -> Option<egui::Pos2> {
    let read = |i: &egui::InputState| (i.viewport().inner_rect, i.pointer.latest_pos(), i.viewport().monitor_size);
    let (inner, pointer, monitor) = match owner_vid {
        Some(vid) => ctx.input_for(vid, read),
        None => ctx.input(read),
    };
    let mut at = match anchor {
        Some(pos) => inner?.min + pos.to_vec2(),
        None => inner?.min + pointer?.to_vec2() + egui::Vec2::splat(m.pad * 1.5),
    };
    // Keep it on screen: only judged on the monitor at the origin, where the monitor size says enough.
    if let Some(monitor) = monitor.filter(|mon| at.x >= 0.0 && at.y >= 0.0 && at.x < mon.x && at.y < mon.y) {
        if anchor.is_some() {
            // Keep the anchor as an outer corner: flip left if it would extend past the right edge.
            if at.x + window_width > monitor.x {
                at.x = (at.x - window_width).max(0.0);
            }
            let min_visible_h = (m.accessibility_scale * 360.0).min(monitor.y);
            if at.y + min_visible_h > monitor.y {
                at.y = (monitor.y - min_visible_h).max(0.0);
            }
        } else {
            at.x = at.x.min(monitor.x - window_width).max(0.0);
            at.y = at.y.min(monitor.y * 0.5).max(0.0);
        }
    }
    Some(at)
}

/// A native window is destroyed by egui as soon as a frame passes without `show_viewport` for it.
/// The next one gets a brand new window without the fitted size, so what was remembered about the old one must
/// go (the backdrop needs no care here: it is remembered per OS window, see `ensure_backdrop`).
pub(crate) fn forget_tool_window(ctx: &egui::Context, key: &str) {
    let (backdrop_key, height_key) = state_keys(key);
    ctx.data_mut(|d| {
        d.remove_temp::<(bool, TransparencyEffect)>(backdrop_key);
        d.remove_temp::<f32>(height_key);
        d.remove_temp::<egui::Pos2>(position_id(key));
        d.remove_temp::<String>(title_id(key));
    });
}

/// The native window title for a caption (also how the window is found to apply the backdrop).
pub(crate) fn tool_window_title(caption: &str) -> String {
    format!("{caption} – FileFly")
}

/// Builds the `ViewportBuilder` for a tool window. For deferred viewports, call this once when the
/// window opens (and only patch `decorations` if `custom_frame` toggles) so subsequent host frames
/// don't overwrite the user's dragged position or auto-fitted size.
pub(crate) fn tool_window_builder(
    ctx: &egui::Context,
    owner_vid: Option<egui::ViewportId>,
    m: &Metrics,
    spec: &ToolWindow,
) -> egui::ViewportBuilder {
    let win_w = spec.width + m.pad * 3.0;
    let win_title = tool_window_title(spec.caption);
    // Same look as the main window: no native frame, transparent so the backdrop shows, with our own
    // caption buttons.
    let mut builder = egui::ViewportBuilder::default()
        .with_title(win_title.clone())
        .with_inner_size([win_w, m.accessibility_scale * 220.0])
        .with_resizable(false)
        .with_maximize_button(false)
        .with_decorations(!spec.custom_frame)
        .with_transparent(TransparencyEffect::use_transparent_viewport());
    let position = ctx.data(|d| d.get_temp::<egui::Pos2>(position_id(spec.key))).or_else(|| {
        let at = initial_position(ctx, owner_vid, m, win_w, spec.anchor)?;
        ctx.data_mut(|d| d.insert_temp(position_id(spec.key), at));
        Some(at)
    });
    if let Some(at) = position {
        builder = builder.with_position(at);
    }
    ctx.data_mut(|d| {
        if d.get_temp::<String>(title_id(spec.key)).is_none() {
            d.insert_temp(title_id(spec.key), win_title);
        }
    });
    builder
}

/// Renders the tool window chrome, backdrop, content, and auto-fit sizing inside its viewport callback.
/// Returns whether the user asked to close the window.
pub(crate) fn render_tool_window(
    ui: &mut Ui,
    m: &Metrics,
    pal: &Palette,
    spec: &ToolWindow,
    content: impl FnOnce(&mut Ui),
) -> bool {
    let (backdrop_key, height_key) = state_keys(spec.key);
    let win_w = spec.width + m.pad * 3.0;
    let bar_h = (m.accessibility_scale * 32.0).round();
    let win_title = tool_window_title(spec.caption);
    let pad = (m.pad * 1.5).round() as i8;
    let frame = egui::Frame::new().fill(Color32::TRANSPARENT).inner_margin(Margin {
        left: pad,
        right: pad,
        top: (bar_h + m.pad) as i8,
        bottom: pad,
    });
    let max_content_h = (spec.max_height - bar_h - m.pad * 2.5).max(m.accessibility_scale * 120.0);

    // Keep the native title in sync when the caption changes (e.g. "Copying" -> "2 operations").
    let title_key = title_id(spec.key);
    let last_title = ui.ctx().data(|d| d.get_temp::<String>(title_key));
    if last_title.as_deref() != Some(win_title.as_str()) {
        ui.ctx().data_mut(|d| d.insert_temp(title_key, win_title.clone()));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(win_title.clone()));
    }

    // Backdrop over the whole window. The native window only exists once it has been shown and can be
    // replaced by a new one later, so this is checked every frame against the actual OS window.
    ensure_backdrop(ui.ctx(), backdrop_key, &win_title, pal.dark, spec.transparency);
    let full = ui.max_rect();
    let r_win = window_corner_radius(ui.ctx(), spec.custom_frame);
    ui.layer_painter(egui::LayerId::background())
        .rect_filled(full, CornerRadius::same(r_win), pal.layer);

    // Custom title bar: caption text, drag area, minimize / close.
    let caption = Rect::from_min_size(
        pos2(full.right() - m.accessibility_scale * 46.0 * 2.0, full.top()),
        vec2(m.accessibility_scale * 46.0 * 2.0, bar_h),
    );
    let drag = ui.interact(
        Rect::from_min_max(full.min, pos2(caption.left(), full.top() + bar_h)),
        Id::unique((spec.key, "drag")),
        Sense::click_and_drag(),
    );
    if drag.drag_started_by(egui::PointerButton::Primary) {
        ui.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    ui.painter().text(
        pos2(full.left() + m.pad * 2.0, full.top() + bar_h * 0.5),
        Align2::LEFT_CENTER,
        spec.caption,
        FontId::proportional(m.font * 0.95),
        pal.text,
    );
    if spec.custom_frame {
        caption_buttons(ui, m, pal, false, false);
    }

    let close_requested = ui.ctx().input(|i| i.viewport().close_requested());
    if close_requested && spec.hold_open {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
    }

    let chrome = (bar_h + m.pad) as i8 as f32 + pad as f32;
    let last = ui.ctx().data(|d| d.get_temp::<f32>(height_key)).unwrap_or(0.0);
    let needs_scroll = last >= spec.max_height - 0.5;

    let mut content = Some(content);
    let panel = egui::CentralPanel::default().frame(frame).show(ui, |ui| {
        ui.set_width(spec.width);
        // `CentralPanel` stretches to fill the window, so the content height comes from the scroll
        // area (otherwise the window could only ever grow). Hide the scrollbar unless content
        // actually exceeds `max_height` so sub-pixel rounding never shows a dead scrollbar.
        let scroll = egui::ScrollArea::vertical()
            .max_height(max_content_h)
            .auto_shrink([false, true])
            .scroll_bar_visibility(if needs_scroll {
                egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
            } else {
                egui::scroll_area::ScrollBarVisibility::AlwaysHidden
            })
            .show(ui, |ui| {
                ui.set_width(spec.width);
                if let Some(content) = content.take() {
                    content(ui);
                }
            });
        scroll.content_size.y
    });
    // Fit the window to its content (ceil so sub-pixel rounding never clips the bottom edge).
    let need = (panel.inner + chrome).ceil().min(spec.max_height);
    // A minimized window ignores resize commands, so wait: remembering the height as applied
    // now would mean it is never sent once the window is restored.
    let minimized = ui.ctx().input(|i| i.viewport().minimized).unwrap_or(false);
    let actual = ui.ctx().input(|i| i.viewport().inner_rect).map(|r| r.size());
    let drifted = actual.is_some_and(|s| (s.y - need).abs() > 1.5 || (s.x - win_w).abs() > 1.5);
    if !minimized && ((need - last).abs() > 1.0 || drifted) {
        ui.ctx().data_mut(|d| d.insert_temp(height_key, need));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(win_w, need)));
    }
    close_requested
}

/// Shows an immediate tool window and fills it with `content`. Returns whether the user asked to close it.
pub(crate) fn tool_window(
    ctx: &egui::Context,
    m: &Metrics,
    pal: &Palette,
    spec: &ToolWindow,
    content: impl FnOnce(&mut Ui),
) -> bool {
    let builder = tool_window_builder(ctx, None, m, spec);
    let vid = egui::ViewportId::from_hash_of(spec.key);
    let mut close_requested = false;
    let mut content = Some(content);
    show_viewport(ctx, vid, builder, |ui, _class| {
        if let Some(content) = content.take() {
            close_requested = render_tool_window(ui, m, pal, spec, content);
        }
    });
    close_requested
}
