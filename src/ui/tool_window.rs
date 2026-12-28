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

/// Usable work area (in egui logical points, excluding taskbar/dock) of the monitor containing
/// `point`. On Windows, queries `MonitorFromPoint` + `GetMonitorInfoW` so multi-monitor setups
/// (including negative coordinates) and taskbars on any edge are handled accurately. Elsewhere,
/// falls back to `monitor_size` when `point` lies on the origin monitor.
pub(crate) fn monitor_work_area(
    ctx: &egui::Context,
    point: egui::Pos2,
    monitor_size: Option<egui::Vec2>,
) -> Option<Rect> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct Point {
            x: i32,
            y: i32,
        }
        #[repr(C)]
        struct WinRect {
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
        }
        #[repr(C)]
        struct MonitorInfo {
            cb_size: u32,
            rc_monitor: WinRect,
            rc_work: WinRect,
            dw_flags: u32,
        }
        const MONITOR_DEFAULTTONEAREST: u32 = 2;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MonitorFromPoint(pt: Point, dw_flags: u32) -> isize;
            fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfo) -> i32;
        }
        let ppp = ctx.pixels_per_point().max(0.5);
        let pt = Point {
            x: (point.x * ppp).round() as i32,
            y: (point.y * ppp).round() as i32,
        };
        // SAFETY: plain Win32 monitor query with a properly sized `MonitorInfo` struct.
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        if hmon != 0 {
            let mut info = MonitorInfo {
                cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                rc_monitor: WinRect { left: 0, top: 0, right: 0, bottom: 0 },
                rc_work: WinRect { left: 0, top: 0, right: 0, bottom: 0 },
                dw_flags: 0,
            };
            if unsafe { GetMonitorInfoW(hmon, &mut info) } != 0 {
                let w = info.rc_work;
                if w.right > w.left && w.bottom > w.top {
                    return Some(Rect::from_min_max(
                        pos2(w.left as f32 / ppp, w.top as f32 / ppp),
                        pos2(w.right as f32 / ppp, w.bottom as f32 / ppp),
                    ));
                }
            }
        }
    }
    let _ = ctx;
    monitor_size
        .filter(|mon| point.x >= 0.0 && point.y >= 0.0 && point.x < mon.x && point.y < mon.y)
        .map(|mon| Rect::from_min_size(egui::Pos2::ZERO, mon))
}

/// Clamps a window's top-left corner `pos` (with outer size `size`) so the window stays as fully
/// inside `work` as possible. If the window is larger than `work` on an axis, aligns with
/// `work.min` so the title bar remains reachable.
pub(crate) fn clamp_window_pos(pos: egui::Pos2, size: egui::Vec2, work: Rect) -> egui::Pos2 {
    let max_x = (work.right() - size.x).max(work.left());
    let max_y = (work.bottom() - size.y).max(work.top());
    pos2(pos.x.clamp(work.left(), max_x), pos.y.clamp(work.top(), max_y))
}

/// Initial screen position for a newly created tool window (None: the system decides).
/// With `anchor`, places an outer corner right at that window-local point; without it, offsets slightly
/// from the current pointer. When `owner_vid` is `Some`, reads the owner window's geometry/pointer
/// instead of the current viewport (needed when building a deferred viewport from the host).
fn initial_position(
    ctx: &egui::Context,
    owner_vid: Option<egui::ViewportId>,
    m: &Metrics,
    window_width: f32,
    est_height: f32,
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
    if let Some(work) = monitor_work_area(ctx, at, monitor) {
        if anchor.is_some() && at.x + window_width > work.right() {
            // Keep the anchor as an outer corner: flip left if it would extend past the right edge.
            at.x -= window_width;
        }
        at = clamp_window_pos(at, vec2(window_width, est_height), work);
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
        let est_h = spec.max_height.min(m.accessibility_scale * 480.0);
        let at = initial_position(ctx, owner_vid, m, win_w, est_h, spec.anchor)?;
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
    let (cur_outer, cur_inner, cur_monitor) = ui.ctx().input(|i| {
        (
            i.viewport().outer_rect,
            i.viewport().inner_rect,
            i.viewport().monitor_size,
        )
    });
    let work = cur_outer
        .or(cur_inner)
        .and_then(|r| monitor_work_area(ui.ctx(), r.min, cur_monitor));
    let effective_max_h = match work {
        Some(w) => spec
            .max_height
            .min((w.height() - m.pad * 2.0).max(m.accessibility_scale * 220.0)),
        None => spec.max_height,
    };
    let max_content_h = (effective_max_h - bar_h - m.pad * 2.5).max(m.accessibility_scale * 120.0);

    // Keep the native title in sync when the caption changes (e.g. "Copying" -> "2 operations").
    let title_key = title_id(spec.key);
    let last_title = ui.ctx().data(|d| d.get_temp::<String>(title_key));
    if last_title.as_deref() != Some(win_title.as_str()) {
        ui.ctx().data_mut(|d| d.insert_temp(title_key, win_title.clone()));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(win_title.clone()));
    }

    // Backdrop over the whole window. The native window only exists once it has been shown and can be
    // replaced by a new one later, so this is checked every frame against the actual OS window.
    ensure_backdrop(ui.ctx(), backdrop_key, &win_title, pal.dark, spec.transparency, spec.custom_frame);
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
    let needs_scroll = last >= effective_max_h - 0.5;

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
    let need = (panel.inner + chrome).ceil().min(effective_max_h);
    // A minimized window ignores resize commands, so wait: remembering the height as applied
    // now would mean it is never sent once the window is restored.
    let minimized = ui.ctx().input(|i| i.viewport().minimized).unwrap_or(false);
    let actual = cur_inner.map(|r| r.size());
    let drifted = actual.is_some_and(|s| (s.y - need).abs() > 1.5 || (s.x - win_w).abs() > 1.5);
    if !minimized && ((need - last).abs() > 1.0 || drifted) {
        ui.ctx().data_mut(|d| d.insert_temp(height_key, need));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(win_w, need)));
        // If auto-fitting grew the window past the monitor's work area, pull it back on screen
        // so it stays fully visible without fighting later manual dragging.
        if let Some(work) = work {
            if let Some(pos) = cur_outer.or(cur_inner).map(|r| r.min) {
                let frame_extra = match (cur_outer, cur_inner) {
                    (Some(o), Some(i)) => (o.size() - i.size()).max(egui::Vec2::ZERO),
                    _ => egui::Vec2::ZERO,
                };
                let clamped = clamp_window_pos(pos, vec2(win_w, need) + frame_extra, work);
                if (clamped - pos).length_sq() > 1.0 {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::OuterPosition(clamped));
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_window_pos_keeps_window_inside_work_area() {
        // Primary monitor with a 40px bottom taskbar.
        let work = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1040.0));
        let size = vec2(390.0, 580.0);

        // Spawned too low & too far right -> pulled fully inside work area.
        assert_eq!(clamp_window_pos(pos2(1700.0, 900.0), size, work), pos2(1530.0, 460.0));
        // Already inside -> untouched.
        assert_eq!(clamp_window_pos(pos2(200.0, 150.0), size, work), pos2(200.0, 150.0));

        // Secondary monitor to the left (negative X coordinates).
        let left_work = Rect::from_min_max(pos2(-1920.0, 0.0), pos2(0.0, 1040.0));
        assert_eq!(
            clamp_window_pos(pos2(-100.0, 800.0), size, left_work),
            pos2(-390.0, 460.0)
        );

        // Window taller than the monitor -> top edge stays at work.top() so title bar is reachable.
        let small = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 500.0));
        assert_eq!(clamp_window_pos(pos2(100.0, 200.0), size, small), pos2(100.0, 0.0));
    }
}
