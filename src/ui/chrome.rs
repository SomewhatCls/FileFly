//! Custom title bar parts: caption buttons, resize handles, tab wings.

use crate::prelude::*;
use egui::emath::GuiRounding as _;

/// Number of chord segments used for quarter-circle tab fillets and corners.
const FILLET_STEPS: usize = 10;

/// Fills the region between a right-angle corner at `apex` and a quarter circle whose centre lies at
/// `apex + (sx, sy) * r`. Used for concave "inner corner" rounding (tab wings, sidebar/file-view junction).
pub(crate) fn corner_fillet(
    painter: &egui::Painter,
    apex: egui::Pos2,
    r: f32,
    sx: f32,
    sy: f32,
    color: Color32,
) {
    if r < 0.5 {
        return;
    }
    // Snap `apex` with the same `round_to_pixels` epaint uses for square-cornered panels so both
    // straight edges meet neighbouring panels bit-for-bit without an overlap strip (which would
    // double-blend under semi-transparent fills).
    let apex = apex.round_to_pixels(painter.pixels_per_point());
    let c = pos2(apex.x + sx * r, apex.y + sy * r);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(apex, color);
    for i in 0..=FILLET_STEPS {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / FILLET_STEPS as f32;
        mesh.colored_vertex(pos2(c.x - sx * r * a.cos(), c.y - sy * r * a.sin()), color);
    }
    for i in 0..FILLET_STEPS {
        mesh.add_triangle(0, 1 + i as u32, 2 + i as u32);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Concave fillet at the bottom corner of a tab.
pub(crate) fn tab_wing(ui: &Ui, corner: egui::Pos2, r: f32, left: bool, color: Color32) {
    corner_fillet(
        ui.painter(),
        corner,
        r,
        if left { -1.0 } else { 1.0 },
        -1.0,
        color,
    );
}

/// Adjacent tab edge that an inactive hovered tab must stop at instead of drawing behind.
#[derive(Clone, Copy)]
pub(crate) struct TabNeighbor {
    pub edge_x: f32,
    pub wing_r: f32,
}

/// Point `i` (`0..=FILLET_STEPS`) on the concave wing arc emitted by [`corner_fillet`] with `sy = -1`.
fn wing_arc_point(apex_x: f32, bottom: f32, r: f32, sx: f32, i: usize) -> egui::Pos2 {
    let a = std::f32::consts::FRAC_PI_2 * i as f32 / FILLET_STEPS as f32;
    let c = pos2(apex_x + sx * r, bottom - r);
    pos2(c.x - sx * r * a.cos(), c.y + r * a.sin())
}

/// Interpolates `x` along a `y`-monotone [`FILLET_STEPS`]-segment polyline at `y`.
fn interp_arc_x(y: f32, point: impl Fn(usize) -> (f32, f32)) -> f32 {
    let mut prev = point(0);
    for i in 1..=FILLET_STEPS {
        let next = point(i);
        if y <= next.1 || i == FILLET_STEPS {
            let dy = next.1 - prev.1;
            let t = if dy > 1e-6 { ((y - prev.1) / dy).clamp(0.0, 1.0) } else { 0.0 };
            return prev.0 + (next.0 - prev.0) * t;
        }
        prev = next;
    }
    prev.0
}

/// Horizontal coordinate along the [`FILLET_STEPS`]-segment wing polyline at `y`.
fn wing_x_at_y(apex_x: f32, bottom: f32, r: f32, sx: f32, y: f32) -> f32 {
    if r < 0.5 || y <= bottom - r {
        return apex_x;
    }
    if y >= bottom {
        return apex_x + sx * r;
    }
    interp_arc_x(y, |i| {
        let p = wing_arc_point(apex_x, bottom, r, sx, i);
        (p.x, p.y)
    })
}

/// Horizontal inset from a tab's side edge along a top rounded corner of radius `r` at `y`.
fn top_corner_dx_at_y(top: f32, r: f32, y: f32) -> f32 {
    if r < 0.5 || y >= top + r {
        return 0.0;
    }
    if y <= top {
        return r;
    }
    interp_arc_x(y, |i| {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / FILLET_STEPS as f32;
        (r * (1.0 - a.sin()), top + r * (1.0 - a.cos()))
    })
}

/// Builds a single non-overlapping triangle mesh for a tab (rounded top corners of radius `r_top`
/// and concave bottom wings of radii `left_wing` / `right_wing`), optionally truncated along a
/// neighbouring tab's edge and wing curve or scroll-strip `clip_x` bounds so semi-transparent
/// fills never overlap and double-blend.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tab_mesh(
    rect: Rect,
    r_top: f32,
    left_wing: f32,
    right_wing: f32,
    left_blocker: Option<TabNeighbor>,
    right_blocker: Option<TabNeighbor>,
    clip_x: (f32, f32),
    color: Color32,
) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    if rect.width() <= 0.0 || rect.height() <= 0.0 || color == Color32::TRANSPARENT {
        return mesh;
    }
    let top = rect.top();
    let bottom = rect.bottom();
    let r_top = r_top.max(0.0).min(rect.width() * 0.5).min(rect.height() * 0.5);
    let max_wing = (rect.height() - r_top).max(0.0);
    let left_wing = if left_wing >= 0.5 { left_wing.min(max_wing) } else { 0.0 };
    let right_wing = if right_wing >= 0.5 { right_wing.min(max_wing) } else { 0.0 };

    let raw_left = |y: f32| {
        if y < top + r_top {
            rect.left() + top_corner_dx_at_y(top, r_top, y)
        } else if left_wing > 0.0 && y > bottom - left_wing {
            wing_x_at_y(rect.left(), bottom, left_wing, -1.0, y)
        } else {
            rect.left()
        }
    };
    let raw_right = |y: f32| {
        if y < top + r_top {
            rect.right() - top_corner_dx_at_y(top, r_top, y)
        } else if right_wing > 0.0 && y > bottom - right_wing {
            wing_x_at_y(rect.right(), bottom, right_wing, 1.0, y)
        } else {
            rect.right()
        }
    };
    let block_left = |y: f32| match left_blocker {
        Some(lb) => wing_x_at_y(lb.edge_x, bottom, lb.wing_r, 1.0, y),
        None => f32::NEG_INFINITY,
    };
    let block_right = |y: f32| match right_blocker {
        Some(rb) => wing_x_at_y(rb.edge_x, bottom, rb.wing_r, -1.0, y),
        None => f32::INFINITY,
    };

    // Collect every y breakpoint from the top corners, own wings, and neighbouring blocker wings
    // so every boundary is piecewise-linear between consecutive entries.
    let mut ys = Vec::with_capacity(64);
    ys.push(top);
    ys.push(bottom);
    if r_top >= 0.5 {
        for i in 0..=FILLET_STEPS {
            let a = std::f32::consts::FRAC_PI_2 * i as f32 / FILLET_STEPS as f32;
            ys.push(top + r_top * (1.0 - a.cos()));
        }
    }
    let push_wing_ys = |ys: &mut Vec<f32>, r: f32| {
        if r >= 0.5 {
            for i in 0..=FILLET_STEPS {
                ys.push(wing_arc_point(0.0, bottom, r, 1.0, i).y.clamp(top, bottom));
            }
        }
    };
    push_wing_ys(&mut ys, left_wing);
    push_wing_ys(&mut ys, right_wing);
    if let Some(lb) = left_blocker {
        push_wing_ys(&mut ys, lb.wing_r);
    }
    if let Some(rb) = right_blocker {
        push_wing_ys(&mut ys, rb.wing_r);
    }

    let sort_dedup = |ys: &mut Vec<f32>| {
        ys.sort_by(|a, b| a.total_cmp(b));
        ys.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
    };
    sort_dedup(&mut ys);

    // Insert exact linear crossings wherever a blocker or clip bound overtakes an edge.
    let mut extra = Vec::new();
    let add_crossings = |ys: &[f32], extra: &mut Vec<f32>, f: &dyn Fn(f32) -> f32, g: &dyn Fn(f32) -> f32| {
        for pair in ys.windows(2) {
            let (y0, y1) = (pair[0], pair[1]);
            let d0 = f(y0) - g(y0);
            let d1 = f(y1) - g(y1);
            if d0.is_finite() && d1.is_finite() && d0 * d1 < 0.0 {
                let t = d0 / (d0 - d1);
                extra.push(y0 + (y1 - y0) * t);
            }
        }
    };
    if left_blocker.is_some() {
        add_crossings(&ys, &mut extra, &raw_left, &block_left);
    }
    if clip_x.0.is_finite() {
        add_crossings(&ys, &mut extra, &raw_left, &|_| clip_x.0);
        if left_blocker.is_some() {
            add_crossings(&ys, &mut extra, &block_left, &|_| clip_x.0);
        }
    }
    if right_blocker.is_some() {
        add_crossings(&ys, &mut extra, &raw_right, &block_right);
    }
    if clip_x.1.is_finite() {
        add_crossings(&ys, &mut extra, &raw_right, &|_| clip_x.1);
        if right_blocker.is_some() {
            add_crossings(&ys, &mut extra, &block_right, &|_| clip_x.1);
        }
    }
    ys.extend(extra);
    sort_dedup(&mut ys);

    let x_left = |y: f32| raw_left(y).max(block_left(y)).max(clip_x.0);
    let x_right = |y: f32| raw_right(y).min(block_right(y)).min(clip_x.1);

    // Also capture any point where left and right edges meet (e.g. a clipped corner).
    let mut lr_extra = Vec::new();
    add_crossings(&ys, &mut lr_extra, &x_left, &x_right);
    if !lr_extra.is_empty() {
        ys.extend(lr_extra);
        sort_dedup(&mut ys);
    }

    // Triangulate the y-monotone region as non-overlapping horizontal trapezoid strips.
    let mut prev_row: Option<(u32, u32, f32, f32)> = None;
    for y in ys {
        let l = x_left(y);
        let r = x_right(y);
        if l > r + 1e-4 {
            prev_row = None;
            continue;
        }
        let l = l.min(r);
        let vl = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(l, y), color);
        let vr = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(r, y), color);
        if let Some((pl, pr, prev_l, prev_r)) = prev_row {
            if (prev_r - prev_l) > 1e-4 || (r - l) > 1e-4 {
                mesh.add_triangle(pl, pr, vr);
                mesh.add_triangle(pl, vr, vl);
            }
        }
        prev_row = Some((vl, vr, l, r));
    }
    mesh
}

/// Unfeathered rectangle mesh with only its top-left corner rounded by `r_nw`, so its straight
/// top, bottom, and right edges tile seamlessly against adjacent pixel-snapped `pal.layer` shapes.
fn rounded_nw_rect_mesh(rect: Rect, r_nw: f32, color: Color32) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    if rect.width() <= 0.0 || rect.height() <= 0.0 || color == Color32::TRANSPARENT {
        return mesh;
    }
    let r = r_nw.max(0.0).min(rect.width()).min(rect.height());
    if r < 0.5 {
        mesh.colored_vertex(rect.left_top(), color);
        mesh.colored_vertex(rect.right_top(), color);
        mesh.colored_vertex(rect.right_bottom(), color);
        mesh.colored_vertex(rect.left_bottom(), color);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        return mesh;
    }
    let mut prev_row: Option<(u32, u32)> = None;
    let mut push_row = |l: f32, y: f32| {
        let vl = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(l, y), color);
        let vr = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(rect.right(), y), color);
        if let Some((pl, pr)) = prev_row {
            mesh.add_triangle(pl, pr, vr);
            mesh.add_triangle(pl, vr, vl);
        }
        prev_row = Some((vl, vr));
    };
    for i in 0..=FILLET_STEPS {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / FILLET_STEPS as f32;
        let l = rect.left() + r * (1.0 - a.sin());
        let y = rect.top() + r * (1.0 - a.cos());
        push_row(l, y);
    }
    if rect.bottom() > rect.top() + r + 1e-4 {
        push_row(rect.left(), rect.bottom());
    }
    mesh
}

/// Top panel behind the nav row: paints an unfeathered pixel-snapped `pal.layer` background with
/// only its top-left corner rounded by `nw_r` (when transparency is active), so its straight top
/// and bottom edges tile seamlessly against adjacent `pal.layer` panels and the active tab.
#[allow(clippy::too_many_arguments)]
pub(crate) fn nw_band_panel(
    ui: &mut Ui,
    id: &str,
    pal: &Palette,
    nw_r: f32,
    l: f32,
    r: f32,
    t: f32,
    b: f32,
    add_contents: impl FnOnce(&mut Ui),
) {
    let nw_r = if pal.transparency != TransparencyEffect::None { nw_r } else { 0.0 };
    let mut bg_slot: Option<(egui::layers::ShapeIdx, egui::Painter)> = None;
    let panel = egui::Panel::top(id)
        .show_separator_line(false)
        .frame(egui::Frame::new().inner_margin(Margin {
            left: l as i8,
            right: r as i8,
            top: t as i8,
            bottom: b as i8,
        }))
        .show(ui, |ui| {
            let p = ui.painter().with_clip_rect(ui.ctx().content_rect());
            bg_slot = Some((p.add(egui::Shape::Noop), p));
            add_contents(ui);
        });
    if let Some((idx, painter)) = bg_slot {
        let rect = panel.response.rect.round_to_pixels(painter.pixels_per_point());
        painter.set(idx, egui::Shape::mesh(rounded_nw_rect_mesh(rect, nw_r, pal.layer)));
    }
}

/// Minimize / maximize-restore / close, drawn with the painter so they stay crisp at any scale.
pub(crate) fn caption_buttons(ui: &mut Ui, m: &Metrics, pal: &Palette, maximized: bool, show_max: bool) {
    let desktop = get_desktop();
    if desktop.is_empty() {
        caption_buttons_windows(ui, m, pal, maximized, show_max);
    } else if desktop.contains("KDE") {
        caption_buttons_kde(ui, m, pal, maximized, show_max);
    } else {
        caption_buttons_gnome(ui, m, pal, maximized, show_max);
    }
}

pub fn get_desktop() -> &'static str {
    #[cfg(windows)]
    {
        ""
    }
    #[cfg(not(windows))]
    {
        static DESKTOP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        DESKTOP.get_or_init(|| std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default())
    }
}

/// Outer window corner radius (in points) for a desktop environment when using client-side
/// decorations (`custom_frame` enabled and not maximized/fullscreen).
fn desktop_corner_radius(desktop: &str) -> u8 {
    if desktop.is_empty() {
        0 // Windows: DWM handles window corner rounding natively.
    } else if desktop.contains("KDE") {
        5 // KDE Plasma 6 Breeze default (Frame_FrameRadius = 2.5 * smallSpacing).
    } else {
        15 // GNOME (GTK4 / libadwaita) and other Linux desktops.
    }
}

/// Outer window corner radius (in points) for client-drawn rounding when using the custom window
/// frame. Returns `0` when native decorations are active, when maximized/fullscreen, or on Windows.
pub(crate) fn window_corner_radius(ctx: &egui::Context, custom_frame: bool) -> u8 {
    if !custom_frame || !can_resize(ctx) {
        return 0;
    }
    desktop_corner_radius(get_desktop())
}

/// Draws KDE-style caption buttons (minimize, maximize, close, restore).
pub(crate) fn caption_buttons_kde(ui: &mut Ui, m: &Metrics, pal: &Palette, maximized: bool, show_max: bool) {
    let kinds: &[usize] = if show_max { &[0, 1, 2] } else { &[0, 2] };
    let ppp = ui.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;

    let diameter = snap(22.0 * m.accessibility_scale); // hover circle
    let pitch = snap(26.0 * m.accessibility_scale);    // center-to-center distance
    let margin = snap(6.0 * m.accessibility_scale);    // gap to the window's right edge

    // KDE icon size approximation
    let icon_size = snap(24.0 * m.accessibility_scale);

    let rect = ui.ctx().content_rect();
    let origin = rect.right_top();
    let n = kinds.len();

    for (slot, &k) in kinds.iter().enumerate() {
        let right = origin.x - margin - pitch * (n - 1 - slot) as f32;
        let c = pos2(snap(right - diameter / 2.0), snap(origin.y + m.titlebar_h / 2.0));
        let r = Rect::from_center_size(c, vec2(diameter, diameter));

        let resp = ui.interact(r, Id::unique(("caption", k)), Sense::click());
        let close = k == 2;

        // Breeze: no resting background, a circle on hover/press,
        // red for close.
        let bg = if resp.is_pointer_button_down_on() {
            if close {
                Color32::from_rgb(0xB0, 0x34, 0x40)
            } else {
                pal.subtle_pressed
            }
        } else if resp.hovered() {
            if close {
                Color32::from_rgb(0xDA, 0x44, 0x53)
            } else {
                pal.subtle_hover
            }
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().circle_filled(c, diameter / 2.0, bg);
        }

        let fg = if close && (resp.hovered() || resp.is_pointer_button_down_on()) {
            Color32::WHITE
        } else {
            pal.text
        };

        let name = match k {
            0 => "kde_minimize",
            1 if maximized => "kde_restore",
            1 => "kde_maximize",
            _ => "kde_close",
        };
        draw_icon(ui, c, icon_size, name, fg);

        if resp.clicked() {
            ui.send_viewport_cmd(match k {
                0 => egui::ViewportCommand::Minimized(true),
                1 => egui::ViewportCommand::Maximized(!maximized),
                _ => egui::ViewportCommand::Close,
            });
        }
    }
}

/// Draws GNOME-style caption buttons (minimize, maximize, close, restore).
pub(crate) fn caption_buttons_gnome(ui: &mut Ui, m: &Metrics, pal: &Palette, maximized: bool, show_max: bool) {
    let kinds: &[usize] = if show_max { &[0, 1, 2] } else { &[0, 2] };
    let ppp = ui.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let diameter = snap(24.0 * m.accessibility_scale); // circle
    let pitch = snap(37.0 * m.accessibility_scale);    // center-to-center distance
    let margin = snap(6.0 * m.accessibility_scale);    // gap to the window's right edge

    let rect = ui.ctx().content_rect();
    let origin = rect.right_top();
    let n = kinds.len();

    // GNOME Icon size approximation
    let icon_size = snap(24.0 * m.accessibility_scale);

    for (slot, &k) in kinds.iter().enumerate() {
        let right = origin.x - margin - pitch * (n - 1 - slot) as f32;
        let c = pos2(snap(right - diameter / 2.0), snap(origin.y + m.titlebar_h / 2.0));
        let r = Rect::from_center_size(c, vec2(diameter, diameter));

        let resp = ui.interact(r, Id::unique(("caption", k)), Sense::click());
        let alpha = if resp.is_pointer_button_down_on() {
            0.30
        } else if resp.hovered() {
            0.15
        } else {
            0.10
        };
        ui.painter()
            .circle_filled(c, diameter / 2.0, pal.text.gamma_multiply(alpha));

        let name = match k {
            0 => "gnome_minimize",
            1 if maximized => "gnome_restore",
            1 => "gnome_maximize",
            _ => "gnome_close",
        };
        draw_icon(ui, c, snap(icon_size), name, pal.text);

        if resp.clicked() {
            ui.send_viewport_cmd(match k {
                0 => egui::ViewportCommand::Minimized(true),
                1 => egui::ViewportCommand::Maximized(!maximized),
                _ => egui::ViewportCommand::Close,
            });
        }
    }
}


/// Draws Windows-style caption buttons (minimize, maximize, close, restore).
pub(crate) fn caption_buttons_windows(ui: &mut Ui, m: &Metrics, pal: &Palette, maximized: bool, show_max: bool) {
    let kinds: &[usize] = if show_max { &[0, 1, 2] } else { &[0, 2] };
    let ppp = ui.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let (bw, bh) = (snap(46.0 * m.accessibility_scale), snap(28.0 * m.accessibility_scale));
    let origin = ui.ctx().content_rect().right_top(); // flush top-right, like #controls in the CSS
    let left = origin.x - bw * kinds.len() as f32;

    // Windows Icon size approximation
    let icon_size = snap(13.33 * m.accessibility_scale);

    // The press that began a window resize also hit the button underneath it, and the release
    // injected after the OS resize loop would complete that click, so ignore it.
    let resize_started = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(win_id("resize_started")))
        .unwrap_or(false);

    for (slot, &k) in kinds.iter().enumerate() {
        let r = Rect::from_min_size(pos2(left + bw * slot as f32, origin.y), vec2(bw, bh));
        let resp = ui.interact(r, Id::unique(("caption", k)), Sense::click());
        let close = k == 2;

        let bg = if resp.is_pointer_button_down_on() && !resize_started {
            if close {
                Color32::from_rgb(0xB3, 0x28, 0x1A)
            } else {
                pal.subtle_pressed
            }
        } else if resp.hovered() {
            if close {
                Color32::from_rgb(0xC4, 0x2B, 0x1C)
            } else {
                pal.subtle_hover
            }
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(r, CornerRadius::ZERO, bg);
        }

        let fg = if close && resp.hovered() {
            Color32::WHITE
        } else {
            pal.text
        };

        let name = match k {
            0 => "window_minimize",
            1 if maximized => "window_restore",
            1 => "window_maximize",
            _ => "window_close",
        };
        draw_icon(ui, r.center(), icon_size, name, fg);

        if resp.clicked() && !resize_started {
            ui.send_viewport_cmd(match k {
                0 => egui::ViewportCommand::Minimized(true),
                1 => egui::ViewportCommand::Maximized(!maximized),
                _ => egui::ViewportCommand::Close,
            });
        }
    }
}

/// Which resize edge / corner of the undecorated window `pos` is on, with its cursor.
fn resize_edge(r: Rect, pos: egui::Pos2, m: &Metrics) -> Option<(egui::viewport::ResizeDirection, egui::CursorIcon)> {
    use egui::viewport::ResizeDirection as D;
    let (b, c) = (m.accessibility_scale * 5.0, m.accessibility_scale * 12.0);
    let (el, er, et, eb) = (pos.x - r.left(), r.right() - pos.x, pos.y - r.top(), r.bottom() - pos.y);
    let left = el < b || (el < c && (et < b || eb < b));
    let right = er < b || (er < c && (et < b || eb < b));
    let top = et < b || (et < c && (el < b || er < b));
    let bottom = eb < b || (eb < c && (el < b || er < b));
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => (D::NorthWest, egui::CursorIcon::ResizeNorthWest),
        (_, true, true, _) => (D::NorthEast, egui::CursorIcon::ResizeNorthEast),
        (true, _, _, true) => (D::SouthWest, egui::CursorIcon::ResizeSouthWest),
        (_, true, _, true) => (D::SouthEast, egui::CursorIcon::ResizeSouthEast),
        (true, ..) => (D::West, egui::CursorIcon::ResizeWest),
        (_, true, ..) => (D::East, egui::CursorIcon::ResizeEast),
        (_, _, true, _) => {
            if pos.x > r.right() - m.accessibility_scale * 46.0 * 3.0 {
                return None; // don't steal clicks from the caption buttons
            }
            (D::North, egui::CursorIcon::ResizeNorth)
        }
        (_, _, _, true) => (D::South, egui::CursorIcon::ResizeSouth),
        _ => return None,
    })
}

fn can_resize(ctx: &egui::Context) -> bool {
    !ctx.input(|i| i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false))
}

/// Whether the primary mouse button is physically held down at the OS level.
/// During an OS modal resize loop (`BeginResize`), winit stops delivering pointer events to egui
/// while still repainting on `WM_SIZE`; checking the OS button state tells us the resize is still
/// active so we keep the resize cursor instead of resetting to `CursorIcon::Default`.
#[cfg(windows)]
fn primary_mouse_down() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
        fn GetSystemMetrics(index: i32) -> i32;
    }
    const SM_SWAPBUTTON: i32 = 23;
    const VK_LBUTTON: i32 = 0x01;
    const VK_RBUTTON: i32 = 0x02;
    // SAFETY: plain queries with constant arguments.
    unsafe {
        let vk = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
        GetAsyncKeyState(vk) < 0
    }
}

/// Undecorated windows have no native resize border, so handle the edges ourselves: shows the resize
/// cursor, starts the OS resize on press, and keeps the resize cursor active across repaints while
/// the OS resize loop is running. Returns the cursor icon to enforce after widgets are drawn.
pub(crate) fn handle_resize(ctx: &egui::Context, m: &Metrics) -> Option<egui::CursorIcon> {
    let active_key = Id::unique(("resize_cursor", ctx.viewport_id()));
    // A new press starts afresh; set below when a resize begins (see `caption_buttons_windows`).
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.data_mut(|d| d.remove_temp::<bool>(win_id("resize_started")));
    }
    if !can_resize(ctx) {
        ctx.data_mut(|d| d.remove_temp::<egui::CursorIcon>(active_key));
        return None;
    }

    // While an OS resize drag is running, pointer events stop arriving (and `pointer_reset` clears
    // `hover_pos`), which would otherwise make egui reset the cursor back to a normal pointer on
    // the first `WM_SIZE` repaint. Keep reporting the resize cursor until the drag ends.
    if let Some(cursor) = ctx.data(|d| d.get_temp::<egui::CursorIcon>(active_key)) {
        #[cfg(windows)]
        let still_resizing = primary_mouse_down();
        #[cfg(not(windows))]
        let still_resizing = !ctx.input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. }))
        });
        if still_resizing {
            ctx.set_cursor_icon(cursor);
            #[cfg(windows)]
            ctx.request_repaint_after(Duration::from_millis(50));
            return Some(cursor);
        }
        ctx.data_mut(|d| d.remove_temp::<egui::CursorIcon>(active_key));
    }

    let pos = ctx.input(|i| i.pointer.hover_pos())?;
    let (dir, cursor) = resize_edge(ctx.content_rect(), pos, m)?;
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        ctx.data_mut(|d| d.insert_temp(active_key, cursor));
        ctx.data_mut(|d| d.insert_temp(win_id("resize_started"), true));
        // The OS resize loop swallows the button/touch release (see `Explorer::window_frame`).
        ctx.data_mut(|d| d.insert_temp(win_id("pointer_reset"), true));
        ctx.request_repaint();
    }
    Some(cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_mesh_never_overlaps_neighbour_or_inverts() {
        let rect = Rect::from_min_max(pos2(100.0, 6.0), pos2(220.0, 42.0));
        for gap in [0.0, 2.0, 6.0] {
            for own_wing in [0.0, 6.0] {
                for active_wing in [0.0, 4.0, 6.0, 10.0] {
                    // Neighbour on the left.
                    let left_edge = rect.left() - gap;
                    let left_mesh = tab_mesh(
                        rect,
                        6.0,
                        own_wing,
                        own_wing,
                        Some(TabNeighbor { edge_x: left_edge, wing_r: active_wing }),
                        None,
                        (f32::NEG_INFINITY, f32::INFINITY),
                        Color32::WHITE,
                    );
                    for pair in left_mesh.vertices.chunks_exact(2) {
                        let (l, r) = (pair[0].pos, pair[1].pos);
                        let boundary = wing_x_at_y(left_edge, rect.bottom(), active_wing, 1.0, l.y);
                        assert!(l.x >= boundary - 1e-4);
                        assert!(l.x <= r.x + 1e-4);
                    }

                    // Neighbour on the right.
                    let right_edge = rect.right() + gap;
                    let right_mesh = tab_mesh(
                        rect,
                        6.0,
                        own_wing,
                        own_wing,
                        None,
                        Some(TabNeighbor { edge_x: right_edge, wing_r: active_wing }),
                        (f32::NEG_INFINITY, f32::INFINITY),
                        Color32::WHITE,
                    );
                    for pair in right_mesh.vertices.chunks_exact(2) {
                        let (l, r) = (pair[0].pos, pair[1].pos);
                        let boundary = wing_x_at_y(right_edge, rect.bottom(), active_wing, -1.0, r.y);
                        assert!(r.x <= boundary + 1e-4);
                        assert!(l.x <= r.x + 1e-4);
                    }
                }
            }
        }
    }
}


