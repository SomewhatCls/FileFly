//! Progress dialog for running file operations.

use crate::prelude::*;

/// Per-bar animation state stored in egui temp data so determinate progress bars glide smoothly
/// between discrete progress updates instead of jumping in steps.
#[derive(Clone, Copy)]
struct ProgressBarAnim {
    /// Currently displayed fraction in `0.0..=1.0`, or `None` when the previous frame was
    /// indeterminate (so transitioning from indeterminate to determinate glides in from `0.0`).
    displayed: Option<f32>,
    /// Current velocity (fraction/sec) for the critically damped spring.
    vel: f32,
    /// `ui.input(|i| i.time)` from the previous frame this bar was painted.
    last_time: f64,
    /// Whether the bar was actively animating on the previous frame.
    animating: bool,
}

impl ProgressBarAnim {
    /// Natural frequency (rad/s) of the critically damped spring. Blends periodic updates into
    /// continuous C1-smooth motion without overshoot while settling in ~300 ms.
    const OMEGA: f32 = 15.0;
    /// Settle threshold in fraction units (sub-pixel on a 440 px bar) and velocity.
    const POS_EPS: f32 = 0.0005;
    const VEL_EPS: f32 = 0.001;
    /// Clamp per-frame integration while animating so a UI hitch doesn't cause a sudden jump.
    const MAX_DT: f64 = 0.1;
    /// Maximum initial step when waking from an idle/settled state so a stall never skips animation.
    const IDLE_STEP_DT: f64 = 1.0 / 60.0;

    fn indeterminate(now: f64) -> Self {
        Self { displayed: None, vel: 0.0, last_time: now, animating: true }
    }

    /// Advances the displayed fraction toward `target` at timestamp `now`.
    /// Returns `(next_state, displayed_fraction, is_animating)`.
    fn advance(prev: Option<Self>, target: f32, now: f64) -> (Self, f32, bool) {
        let target = target.clamp(0.0, 1.0);
        let Some(p) = prev else {
            // First frame this bar appears: start at the actual fraction instead of sweeping from 0.
            return (
                Self { displayed: Some(target), vel: 0.0, last_time: now, animating: false },
                target,
                false,
            );
        };

        let raw_dt = (now - p.last_time).max(0.0);
        let max_dt = if p.animating { Self::MAX_DT } else { Self::IDLE_STEP_DT };
        let dt = raw_dt.min(max_dt) as f32;
        let (mut pos, mut vel) = match p.displayed {
            Some(d) => (d, p.vel),
            // Transitioning directly from indeterminate -> determinate: glide out from 0.
            None => (0.0, 0.0),
        };

        if dt > 0.0 {
            // Exact analytical step of a critically damped spring: x'' + 2*w*x' + w^2*(x - target) = 0.
            let w = Self::OMEGA;
            let x0 = pos - target;
            let e = (-w * dt).exp();
            pos = target + (x0 + (vel + w * x0) * dt) * e;
            vel = (vel - w * (vel + w * x0) * dt) * e;
            if pos < 0.0 {
                pos = 0.0;
                if vel < 0.0 {
                    vel = 0.0;
                }
            } else if pos > 1.0 {
                pos = 1.0;
                if vel > 0.0 {
                    vel = 0.0;
                }
            }
        }

        let settled = (target - pos).abs() < Self::POS_EPS && vel.abs() < Self::VEL_EPS;
        if settled {
            pos = target;
            vel = 0.0;
        }
        let animating = !settled;
        (
            Self { displayed: Some(pos), vel, last_time: now, animating },
            pos,
            animating,
        )
    }
}

/// Thin rounded progress bar; determinate values glide smoothly toward `frac`, and when the amount
/// of work isn't known, a blob of slime runs from left to right: the head shoots ahead and stretches
/// it, the tail sticks, then snaps up to the head and the blob is swallowed by the right edge, while
/// the next one oozes out of the left.
///
/// Requests a repaint on the current viewport while animating.
pub(crate) fn progress_bar(ui: &mut Ui, m: &Metrics, pal: &Palette, frac: Option<f32>, paused: bool) {
    let h = m.accessibility_scale * 6.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let anim_id = Id::unique(("progress_bar_anim", ui.ctx().viewport_id(), resp.id));
    let now = ui.input(|i| i.time);
    let r = CornerRadius::same((h * 0.5) as u8);
    let p = ui.painter_at(rect);
    p.rect_filled(rect, r, pal.divider);
    let fill = if paused { pal.accent.gamma_multiply(0.5) } else { pal.accent };
    let animating = match frac {
        Some(f) => {
            let prev = ui.ctx().data(|d| d.get_temp::<ProgressBarAnim>(anim_id));
            let (next, shown, animating) = ProgressBarAnim::advance(prev, f, now);
            ui.ctx().data_mut(|d| d.insert_temp(anim_id, next));
            let w = (rect.width() * shown).max(if shown > 0.0 { h } else { 0.0 });
            if w > 0.0 {
                p.rect_filled(Rect::from_min_size(rect.min, vec2(w, h)), r, fill);
            }
            animating
        }
        None => {
            ui.ctx().data_mut(|d| d.insert_temp(anim_id, ProgressBarAnim::indeterminate(now)));
            const PASS_SECS: f64 = 1.1;
            const STICK: f32 = 2.4; // how long the tail clings, and how hard the head pulls away
            let u = (now / PASS_SECS).fract() as f32;
            // The blob runs from just outside the left edge to just outside the right one (the
            // bar clips it, so it feeds in at the right edge and comes out of the left one again).
            let travel = rect.width() + h;
            let head = 1.0 - (1.0 - u).powf(STICK);
            let tail = u.powf(STICK);
            let (a, b) = (travel * tail - h, travel * head);
            // Stretched slime is thinner: the volume stays the same.
            let stretch = ((b - a - h) / travel).clamp(0.0, 1.0);
            let th = h * (1.0 - 0.45 * stretch);
            let seg = Rect::from_min_max(
                pos2(rect.left() + a, rect.center().y - th * 0.5),
                pos2(rect.left() + b, rect.center().y + th * 0.5),
            );
            p.rect_filled(seg, CornerRadius::same((th * 0.5).ceil() as u8), fill);
            true
        }
    };
    if animating {
        ui.ctx().request_repaint();
    }
}

const SPEED_GRAPH_SLOTS: usize = 60;

/// Bottom boundary of an inner rounded rectangle at horizontal coordinate `x`.
fn rounded_bottom_y(x: f32, inner: Rect, r: f32) -> f32 {
    if r <= 0.0 {
        return inner.bottom();
    }
    let dx = if x < inner.left() + r {
        (inner.left() + r) - x
    } else if x > inner.right() - r {
        x - (inner.right() - r)
    } else {
        0.0
    };
    if dx <= 0.0 {
        inner.bottom()
    } else {
        inner.bottom() - r + (r * r - dx * dx).max(0.0).sqrt()
    }
}

/// Binary-searches the point on `inside -> outside` where it meets the bottom rounded corner arc.
fn clip_to_rounded_bottom(inside: egui::Pos2, outside: egui::Pos2, inner: Rect, r: f32) -> egui::Pos2 {
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..10 {
        let mid = 0.5 * (lo + hi);
        let p = pos2(inside.x + (outside.x - inside.x) * mid, inside.y + (outside.y - inside.y) * mid);
        if p.y <= rounded_bottom_y(p.x, inner, r) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    pos2(inside.x + (outside.x - inside.x) * lo, inside.y + (outside.y - inside.y) * lo)
}

/// Trims polyline endpoints that fall below the left/right bottom rounded corner arcs.
fn clip_polyline_to_rounded_bottom(mut line: Vec<egui::Pos2>, inner: Rect, r: f32) -> Vec<egui::Pos2> {
    if line.len() < 2 || r <= 0.0 {
        return line;
    }
    while line.len() >= 2 {
        let last = *line.last().unwrap();
        if last.y <= rounded_bottom_y(last.x, inner, r) {
            break;
        }
        let prev = line[line.len() - 2];
        if prev.y <= rounded_bottom_y(prev.x, inner, r) {
            *line.last_mut().unwrap() = clip_to_rounded_bottom(prev, last, inner, r);
            break;
        }
        line.pop();
    }
    let mut start = 0usize;
    while line.len().saturating_sub(start) >= 2 {
        let first = line[start];
        if first.y <= rounded_bottom_y(first.x, inner, r) {
            break;
        }
        let next = line[start + 1];
        if next.y <= rounded_bottom_y(next.x, inner, r) {
            line[start] = clip_to_rounded_bottom(next, first, inner, r);
            break;
        }
        start += 1;
    }
    if start > 0 {
        line.drain(..start);
    }
    line
}

/// Clips a monotonically increasing polyline to the horizontal span `[x_min, x_max]`.
fn clip_polyline_to_x_range(raw: &[egui::Pos2], x_min: f32, x_max: f32) -> Vec<egui::Pos2> {
    let mut out: Vec<egui::Pos2> = Vec::with_capacity(raw.len());
    let mut push_unique = |p: egui::Pos2| {
        if out.last().is_none_or(|prev| (p.x - prev.x).abs() > 1e-4) {
            out.push(p);
        }
    };
    for seg in raw.windows(2) {
        let (a, b) = (seg[0], seg[1]);
        if b.x < x_min || a.x > x_max {
            continue;
        }
        let dx = b.x - a.x;
        let p0 = if a.x < x_min && dx > 1e-5 {
            pos2(x_min, a.y + (b.y - a.y) * ((x_min - a.x) / dx))
        } else {
            a
        };
        let p1 = if b.x > x_max && dx > 1e-5 {
            pos2(x_max, a.y + (b.y - a.y) * ((x_max - a.x) / dx))
        } else {
            b
        };
        push_unique(p0);
        push_unique(p1);
    }
    out
}

/// Builds the continuously scrolled polyline and the exact triangle-strip area fill underneath it,
/// clipped cleanly to `[inner.left(), inner.right()]` and the inner rounded corners.
fn build_speed_graph_geometry(
    inner: Rect,
    r_in: f32,
    history: &[f32],
    phase: f32,
    max_val: f32,
    fill_color: Color32,
) -> (Vec<egui::Pos2>, egui::Mesh) {
    let mut mesh = egui::Mesh::default();
    let shown = &history[history.len().saturating_sub(SPEED_GRAPH_SLOTS + 2)..];
    if shown.len() < 2 || inner.width() <= 0.0 || inner.height() <= 0.0 {
        return (Vec::new(), mesh);
    }
    let max = max_val.max(1.0);
    let step = inner.width() / (SPEED_GRAPH_SLOTS - 1) as f32;
    let phase = phase.clamp(0.0, 1.0);
    let line_bottom = (inner.bottom() - 0.75).max(inner.top());
    let line_top = (inner.top() + r_in.max(4.0)).min(line_bottom);
    let span_y = (line_bottom - line_top).max(0.0);

    let n = shown.len();
    let mut raw: Vec<egui::Pos2> = Vec::with_capacity(n);
    for (i, &v) in shown.iter().enumerate() {
        // Sample `n - 2` starts at `inner.right()` when `phase == 0.0` and shifts left by `step` as
        // `phase -> 1.0`, while `n - 1` glides smoothly into view from `inner.right() + step`.
        let slots_from_right = (n as f32 - 2.0 - i as f32) + phase;
        let x = inner.right() - slots_from_right * step;
        let y = (line_bottom - (v.max(0.0) / max) * span_y).clamp(line_top, line_bottom);
        raw.push(pos2(x, y));
    }
    let line = clip_polyline_to_x_range(&raw, inner.left(), inner.right());
    let line = clip_polyline_to_rounded_bottom(line, inner, r_in);
    if line.len() < 2 {
        return (line, mesh);
    }

    // Build a continuous triangle strip whose top edge matches every segment of `line` identically
    // and whose bottom edge follows `rounded_bottom_y`.
    const CORNER_STEPS: usize = 4;
    let mut corner_cuts = [0.0_f32; CORNER_STEPS * 2];
    let mut cut_count = 0usize;
    if r_in > 0.5 {
        for k in 1..=CORNER_STEPS {
            corner_cuts[cut_count] = inner.left() + r_in * (k as f32 / CORNER_STEPS as f32);
            cut_count += 1;
        }
        for k in 0..CORNER_STEPS {
            corner_cuts[cut_count] = inner.right() - r_in * ((CORNER_STEPS - k) as f32 / CORNER_STEPS as f32);
            cut_count += 1;
        }
    }
    let cuts = &corner_cuts[..cut_count];

    let mut push_col = |x: f32, top_y: f32| {
        let bot_y = rounded_bottom_y(x, inner, r_in);
        let top_y = top_y.min(bot_y);
        let top_idx = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(x, top_y), fill_color);
        mesh.colored_vertex(pos2(x, bot_y), fill_color);
        if top_idx >= 2 {
            let prev_top = top_idx - 2;
            let prev_bot = top_idx - 1;
            let bot_idx = top_idx + 1;
            mesh.add_triangle(prev_top, top_idx, bot_idx);
            mesh.add_triangle(prev_top, bot_idx, prev_bot);
        }
    };

    push_col(line[0].x, line[0].y);
    for seg in line.windows(2) {
        let (a, b) = (seg[0], seg[1]);
        let dx = b.x - a.x;
        if dx > 1e-4 {
            for &cx in cuts {
                if cx > a.x + 1e-3 && cx < b.x - 1e-3 {
                    let t = (cx - a.x) / dx;
                    push_col(cx, a.y + (b.y - a.y) * t);
                }
            }
        }
        push_col(b.x, b.y);
    }

    (line, mesh)
}

/// Throughput graph of the last samples (newest at the right), like Explorer's "More details".
fn speed_graph(ui: &mut Ui, m: &Metrics, pal: &Palette, op: &mut ActiveOp, now: Instant, paused: bool) {
    let h = m.accessibility_scale * 64.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let p = ui.painter_at(rect);
    let r = CornerRadius::same(m.radius);
    p.rect_filled(rect, r, pal.control);
    let inner = rect.shrink(1.0);
    let r_in = (m.radius as f32 - 1.0).max(0.0).min(inner.height() * 0.5).min(inner.width() * 0.5);
    let line_color = if paused { pal.accent.gamma_multiply(0.5) } else { pal.accent };
    let fill_color = line_color.gamma_multiply(0.28);

    let shown = &op.history[op.history.len().saturating_sub(SPEED_GRAPH_SLOTS + 1)..];
    let target_max = shown.iter().copied().fold(1.0_f32, f32::max) * 1.15;
    let (display_max, scale_animating) = op.smooth_graph_max(now, target_max, paused);
    let (line, mesh) = build_speed_graph_geometry(inner, r_in, &op.history, op.graph_phase, display_max, fill_color);
    if !mesh.is_empty() {
        p.add(egui::Shape::mesh(mesh));
    }
    if line.len() > 1 {
        p.add(egui::Shape::line(line, Stroke::new(1.5_f32, line_color)));
    }
    p.rect_stroke(rect, r, Stroke::new(1.0_f32, pal.divider), StrokeKind::Inside);

    // Only animate the deferred ops viewport while actively scrolling or settling vertical scale.
    if !paused && (op.history.len() >= 2 || scale_animating) {
        ui.ctx().request_repaint();
    }
}

/// "From   <path>" line; the path is cut off with an ellipsis instead of widening the dialog.
pub(crate) fn op_line(ui: &mut Ui, m: &Metrics, pal: &Palette, key: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(m.accessibility_scale * 92.0, m.font * 1.5), Layout::left_to_right(Align::Center), |ui| {
            ui.label(RichText::new(key).color(pal.text_secondary).size(m.font * 0.95));
        });
        ui.add(egui::Label::new(RichText::new(value).size(m.font * 0.95)).truncate());
    });
}

/// What the user did in one operation's panel during this frame.
#[derive(Default)]
struct OpUi {
    cancel: bool,
    hide: bool,
    pause: bool,
    more: bool,
    skip: Vec<u64>,
    /// The answer to "delete permanently?": Some(true) = delete, Some(false) = cancel.
    perm: Option<bool>,
}

/// What an operation works on, for places that have room for one short text (the status bar): the
/// name of the item, or "N items" when there are several. Empty until the first item is started.
pub(crate) fn op_target(op: &ActiveOp) -> String {
    let total = op.progress.total_items.load(AO::Relaxed);
    if total > 1 {
        format!("{total} items")
    } else {
        op.progress.current().to_string()
    }
}

/// One operation's section: headline, bar, details, buttons. Several of these are stacked
/// vertically in the single operations window, like Explorer's copy dialog.
///
/// NOTE: `FileOp` stands for whatever type `Explorer::ops` holds; rename it to match.
fn op_panel(ui: &mut Ui, m: &Metrics, pal: &Palette, op: &mut ActiveOp, width: f32, now: Instant) -> OpUi {
    let mut out = OpUi::default();
    let paused = op.progress.paused.load(AO::Relaxed);
    ui.set_width(width);

    let preparing = op.progress.preparing.load(AO::Relaxed);
    // While sizes are being calculated the amount of work isn't known: the sliding bar, not an empty one.
    let frac = if preparing { None } else { op.fraction() };
    // Set while the worker waits for "delete permanently?" (items the Recycle Bin refused).
    let question = op.progress.permanent_question();
    let headline = if op.cancelling {
        "Cancelling…".to_owned()
    } else if question.is_some() {
        "Waiting for your decision…".to_owned()
    } else if preparing {
        "Calculating…".to_owned()
    } else if let Some(f) = frac {
        format!("{}% complete{}", (f * 100.0) as u32, if paused { "  (paused)" } else { "" })
    } else {
        "Working…".to_owned()
    };
    // The operation's own title is shown per panel, since the window can hold several.
    ui.add_space(m.pad * 0.3);
    ui.label(RichText::new(headline).size(m.font * 1.05));
    ui.add_space(m.pad * 0.6);
    progress_bar(ui, m, pal, frac, paused);
    // Running total under the bar: bytes done of total, or items done of total.
    let (tb, db, ti, di) = (
        op.progress.total_bytes.load(AO::Relaxed),
        op.progress.done_bytes.load(AO::Relaxed),
        op.progress.total_items.load(AO::Relaxed),
        op.progress.done_items.load(AO::Relaxed),
    );
    let totals = if preparing {
        None
    } else if tb > 0 {
        Some(format!("{} of {}", format_size(db.min(tb)), format_size(tb)))
    } else if ti > 1 {
        Some(format!("{} of {} items", di.min(ti), ti))
    } else {
        None
    };
    ui.add_space(m.pad * 0.5);
    if let Some(t) = totals {
        ui.label(RichText::new(t).size(m.font * 0.95).color(pal.text_secondary));
    }
    ui.add_space(m.pad * 0.5);

    if !op.from.is_empty() {
        op_line(ui, m, pal, "From", &op.from);
    }
    if !op.to.is_empty() {
        op_line(ui, m, pal, "To", &op.to);
    }
    let running = op.progress.running_items();
    let many = op.cancelable && op.progress.total_items.load(AO::Relaxed) > 1;
    if many && !running.is_empty() && !op.cancelling {
        // Several items at once: each one gets its own cancel button (the others carry on).
        for (id, name) in running.iter().take(4) {
            ui.horizontal(|ui| {
                let w = (ui.available_width() - m.ctl_h * 1.3).max(m.accessibility_scale * 40.0);
                ui.allocate_ui_with_layout(vec2(w, m.ctl_h), Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(name).size(m.font * 0.95)).truncate());
                });
                if icon_button(ui, m, pal, "close", "Cancel this item only", true, false).clicked() {
                    out.skip.push(*id);
                }
            });
        }
        if running.len() > 4 {
            ui.label(
                RichText::new(format!("+{} more in progress", running.len() - 4))
                    .size(m.font * 0.9)
                    .color(pal.text_secondary),
            );
        }
    } else {
        let current = op.progress.current();
        if !current.is_empty() {
            op_line(ui, m, pal, "Name", &current);
        }
    }

    // Operations that count items but no bytes (moving to the Recycle Bin, moving within a drive) show
    // items per second, once there is more than one item; operations that report nothing at all
    // (`run_job`) have no details to show.
    let by_items = tb == 0 && ti > 1;
    let has_details = op.cancelable || tb > 0 || ti > 0;
    if op.expanded {
        ui.add_space(m.pad);
        if !preparing && (by_items || tb > 0 || op.speed > 0.0 || !op.history.is_empty()) {
            let paused_settled = op.progress.is_paused_settled();
            speed_graph(ui, m, pal, op, now, paused_settled);
            ui.add_space(m.pad * 0.6);
            let speed = if by_items {
                format!("{:.1} items/s", op.speed)
            } else {
                format!("{}/s", format_size(op.speed as u64))
            };
            op_line(ui, m, pal, "Speed", &speed);
        }
        let eta = if preparing {
            "Calculating…".to_owned()
        } else if tb > db && op.speed > 1.0 {
            format_eta((tb - db) as f64 / op.speed as f64)
        } else if by_items && ti > di && op.speed > 0.05 {
            format_eta((ti - di) as f64 / op.speed as f64)
        } else {
            "—".to_owned()
        };
        op_line(ui, m, pal, "Time left", &eta);
        if ti > 0 {
            let mut left = format!("{}", ti.saturating_sub(di));
            if tb > db {
                left.push_str(&format!("  ({})", format_size(tb - db)));
            }
            op_line(ui, m, pal, "Items left", &left);
        }
    }

    if let Some((count, example, reason)) = &question {
        ui.add_space(m.pad);
        let what = if *count == 1 {
            format!("“{example}” can't be moved to the Recycle Bin.")
        } else {
            format!("{count} items can't be moved to the Recycle Bin, among them “{example}”.")
        };
        ui.add(egui::Label::new(RichText::new(what).size(m.font * 0.95)).wrap());
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "{} Delete permanently instead? This can't be undone.",
                    if reason.is_empty() { "They may be too large for it." } else { reason.as_str() }
                ))
                    .size(m.font * 0.9)
                    .color(pal.text_secondary),
            )
            .wrap(),
        );
        ui.add_space(m.pad * 1.2);
        ui.add_space(m.pad * 1.2);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Right to left: Cancel ends up rightmost, like in a Windows dialog.
                if secondary_button(ui, m, pal, "Cancel").clicked() {
                    out.perm = Some(false);
                }
                if primary_button(ui, m, pal, "Delete permanently").clicked() {
                    out.perm = Some(true);
                }
            });
        });
        return out;
    }

    ui.add_space(m.pad * 1.2);
    ui.horizontal(|ui| {
        if has_details {
            let label = if op.expanded { "Fewer details" } else { "More details" };
            if Btn::new().label(label).show(ui, m, pal).clicked() {
                out.more = true;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if op.cancelable {
                let idle = !op.cancelling;
                if Btn::new().label("Cancel").kind(BtnKind::Standard).enabled(idle).show(ui, m, pal).clicked() {
                    out.cancel = true;
                }
                if !op.progress.unpausable.load(AO::Relaxed)
                    && Btn::new()
                        .label(if paused { "Resume" } else { "Pause" })
                        .kind(BtnKind::Standard)
                        .enabled(idle)
                        .show(ui, m, pal)
                        .clicked()
                {
                    out.pause = true;
                }
            }
            // Every operation can go to the status bar, unless it is waiting for an answer (that
            // case returned above).
            if secondary_button(ui, m, pal, "Hide").clicked() {
                out.hide = true;
            }
        });
    });
    out
}

/// Key identifying the shared file-operations progress window viewport and its temp state.
pub(crate) const OPS_WINDOW_KEY: &str = "file-ops";

/// Delay before a new operation opens the progress window, so brief operations never flash one.
pub(crate) const OPS_POPUP_DELAY: Duration = Duration::from_millis(500);

pub(crate) fn ops_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of(OPS_WINDOW_KEY)
}

/// Whether `op` currently gets a panel in the progress window: hidden ops keep running in the
/// status bar, and brand-new ops wait `OPS_POPUP_DELAY` unless they need the user's answer.
pub(crate) fn is_op_shown(op: &ActiveOp) -> bool {
    op.progress.permanent_question().is_some()
        || (!op.hidden && (op.shown || op.started.elapsed() >= OPS_POPUP_DELAY))
}

impl Explorer {
    /// Whether the deferred `file-ops` progress window should currently be open.
    pub(crate) fn wants_ops_window(&self) -> bool {
        self.core.ops.iter().any(is_op_shown)
    }

    /// Whether `host_frame` must run to declare or undeclare the deferred `file-ops` viewport.
    pub(crate) fn ops_window_needs_sync(&self) -> bool {
        self.wants_ops_window() != self.ops_builder.is_some()
    }

    /// Shortest time until a running, unhidden operation crosses `OPS_POPUP_DELAY` while the
    /// progress window is closed. Used by `Host::logic` so timer jitter never misses the popup.
    pub(crate) fn next_ops_window_wake(&self) -> Option<Duration> {
        if self.ops_builder.is_some() {
            return None;
        }
        self.core
            .ops
            .iter()
            .filter(|op| !op.hidden && !op.shown)
            .filter_map(|op| OPS_POPUP_DELAY.checked_sub(op.started.elapsed()))
            .min()
    }

    /// Computes metrics, palette, and transparency for the `file-ops` viewport from core settings
    /// and its own DPI / theme (so dragging it across monitors with different scaling works cleanly).
    fn ops_window_style(&mut self, ctx: &egui::Context) -> (Metrics, Palette, TransparencyEffect) {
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

    /// Declares or undeclares the deferred `file-ops` progress window from `host_frame`.
    /// Running it as a deferred viewport decouples its 60–240 fps progress animations from the main
    /// explorer windows (which stay idle while operations run) and keeps it open across focus changes.
    pub(crate) fn declare_ops_window(&mut self, ctx: &egui::Context, shared: &Arc<std::sync::Mutex<Explorer>>) {
        if !self.wants_ops_window() {
            if self.ops_builder.take().is_some() {
                forget_tool_window(ctx, OPS_WINDOW_KEY);
            }
            return;
        }

        if self.ops_builder.is_none() {
            let owner_idx = self.window_index(self.focus).or_else(|| (!self.windows.is_empty()).then_some(0));
            let owner_vid = owner_idx.map(|i| self.windows[i].vid);
            let (m, _, transparency) = self.ops_window_style(ctx);
            let width = m.accessibility_scale * 440.0;
            let mut shown = 0usize;
            let mut first_title = String::new();
            let mut any_cancelable = false;
            for op in self.core.ops.iter().filter(|o| is_op_shown(o)) {
                if shown == 0 {
                    first_title = op.title.clone();
                }
                shown += 1;
                any_cancelable |= op.cancelable;
            }
            let title = if shown == 1 { first_title } else { format!("{shown} operations") };
            let spec = ToolWindow {
                key: OPS_WINDOW_KEY,
                caption: &title,
                width,
                max_height: m.accessibility_scale * 640.0,
                transparency,
                custom_frame: self.core.settings.custom_frame,
                hold_open: any_cancelable,
                anchor: None,
            };
            self.ops_builder = Some(tool_window_builder(ctx, owner_vid, &m, &spec));
        }

        let Some(builder) = self.ops_builder.clone() else { return };
        let shared = Arc::clone(shared);
        ctx.show_viewport_deferred(ops_viewport_id(), builder, move |ui, _class| {
            let mut ex = shared.lock().unwrap_or_else(|e| e.into_inner());
            ex.ops_pass(ui);
        });
    }

    /// One pass of the deferred `file-ops` progress window, run independently of any main window.
    fn ops_pass(&mut self, ui: &mut Ui) {
        self.pump_core();
        let ctx = ui.ctx().clone();
        sync_fonts(&ctx);
        let (m, pal, transparency) = self.ops_window_style(&ctx);
        let now = Instant::now();
        let width = m.accessibility_scale * 440.0;

        let mut shown = 0usize;
        let mut first_title = String::new();
        let mut any_cancelable = false;
        for op in self.core.ops.iter_mut().filter(|o| is_op_shown(o)) {
            op.shown = true;
            op.sample(now);
            if shown == 0 {
                first_title = op.title.clone();
            }
            shown += 1;
            any_cancelable |= op.cancelable;
        }
        if shown == 0 {
            self.wake_host();
            return;
        }

        // Poll atomic progress counters 10x/s while settled; active progress bars request vsync
        // repaints on this viewport only.
        ctx.request_repaint_after(Duration::from_millis(100));

        let title = if shown == 1 { first_title } else { format!("{shown} operations") };
        let spec = ToolWindow {
            key: OPS_WINDOW_KEY,
            caption: &title,
            width,
            max_height: m.accessibility_scale * 640.0,
            transparency,
            custom_frame: self.core.settings.custom_frame,
            // The window's own close button / Alt+F4 cancels every cancelable operation in it (the window
            // then stays until they have really stopped); without any, it just hides them.
            hold_open: any_cancelable,
            anchor: None,
        };
        let mut results: Vec<(usize, OpUi)> = Vec::new();
        let close_requested = render_tool_window(ui, &m, &pal, &spec, |ui| {
            ui.add_space(m.pad * 0.5);
            let mut first = true;
            for (i, op) in self.core.ops.iter_mut().enumerate() {
                if !is_op_shown(op) {
                    continue;
                }
                if !first {
                    let y = ui.cursor().top() + m.pad * 0.5;
                    ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, pal.divider));
                    ui.add_space(m.pad * 1.5);
                }
                first = false;
                let r = ui.push_id(op.id, |ui| op_panel(ui, &m, &pal, op, width, now)).inner;
                results.push((i, r));
            }
        });

        let mut hid_any = false;
        for (i, r) in results {
            let op = &mut self.core.ops[i];
            if r.more {
                op.expanded = !op.expanded;
            }
            for id in r.skip {
                op.progress.skip_item(id);
            }
            if let Some(delete) = r.perm {
                op.progress.answer_permanent(delete);
            }
            if r.pause {
                let paused = op.progress.paused.load(AO::Relaxed);
                op.progress.paused.store(!paused, AO::Release);
                if paused {
                    op.on_resume(now);
                }
            }
            let (mut cancel, mut hide) = (r.cancel, r.hide);
            if close_requested {
                if op.cancelable {
                    cancel = true;
                } else {
                    hide = true;
                }
            }
            if cancel && !op.cancelling {
                op.cancelling = true;
                op.progress.cancel.store(true, AO::Relaxed);
                op.progress.paused.store(false, AO::Release);
            }
            if hide {
                op.hidden = true;
                hid_any = true;
            }
        }
        if hid_any {
            // Update the focused window's status bar immediately so the hidden operation appears there.
            self.repaint_all_windows(&ctx);
        }
        if self.ops_window_needs_sync() {
            self.wake_host();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ProgressBarAnim;

    #[test]
    fn stepped_updates_move_smoothly_without_overshoot_and_settle() {
        let mut state = ProgressBarAnim::indeterminate(0.0);
        let mut t = 0.0;
        let mut prev_val = 0.0f32;
        let mut max_frame_jump = 0.0f32;
        let step_size = 1.0 / 25.0;

        // 25 discrete 4% steps spaced 120 ms apart (matching mock updater cadence).
        for frame in 1..=240 {
            t = frame as f64 / 60.0;
            let step = ((t / 0.12).floor() as u32 + 1).min(25);
            let target = step as f32 * step_size;
            let (next, val, _anim) = ProgressBarAnim::advance(Some(state), target, t);
            assert!(val >= prev_val - 1e-6, "monotonic targets must stay monotonic");
            assert!(val <= target + 1e-6, "must not overshoot target {target}: {val}");
            max_frame_jump = max_frame_jump.max(val - prev_val);
            prev_val = val;
            state = next;
        }
        // Individual 60 fps frames must subdivide each discrete step rather than jumping in full steps.
        assert!(max_frame_jump < step_size * 0.5, "frame jump too large: {max_frame_jump}");
        assert!((prev_val - 1.0).abs() < 1e-4, "should settle at 1.0, got {prev_val}");
        let (_, final_val, final_anim) = ProgressBarAnim::advance(Some(state), 1.0, t + 1.0 / 60.0);
        assert_eq!(final_val, 1.0);
        assert!(!final_anim);
    }

    #[test]
    fn idle_stall_does_not_skip_animation_when_next_step_arrives() {
        let (settled, _, anim) = ProgressBarAnim::advance(None, 0.40, 5.0);
        assert!(!anim);
        // Simulate a 3-second stall before progress jumps to 0.50: it must animate smoothly rather
        // than snapping immediately to 0.50 due to the huge elapsed `dt`.
        let (_, shown, anim) = ProgressBarAnim::advance(Some(settled), 0.50, 8.0);
        assert!(anim);
        assert!(shown > 0.40 && shown < 0.50, "expected smooth start after stall, got {shown}");
    }

    #[test]
    fn permanent_prompt_wakes_host_waker_immediately() {
        use crate::prelude::*;
        use std::sync::atomic::AtomicUsize;

        let wakes = Arc::new(AtomicUsize::new(0));
        let w2 = Arc::clone(&wakes);
        let waker = Waker::default();
        waker.set(move |_| {
            w2.fetch_add(1, AO::SeqCst);
        });

        let mut progress = OpProgress::default();
        progress.prompt_waker = waker;
        let progress = Arc::new(progress);
        let p_worker = Arc::clone(&progress);
        let worker = std::thread::spawn(move || p_worker.ask_permanent(1, "big.iso".to_owned(), String::new()));

        let deadline = Instant::now() + Duration::from_secs(2);
        while progress.permanent_question().is_none() {
            assert!(Instant::now() < deadline, "worker did not publish permanent prompt");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(wakes.load(AO::SeqCst), 1);

        progress.answer_permanent(false);
        assert!(!worker.join().unwrap());
    }

    #[test]
    fn speed_graph_fill_matches_polyline_and_scrolls_continuously() {
        use super::{SPEED_GRAPH_SLOTS, build_speed_graph_geometry, rounded_bottom_y};
        use crate::prelude::*;

        let inner = Rect::from_min_max(pos2(1.0, 1.0), pos2(439.0, 63.0));
        let r_in = 5.0;
        let max_val = 1_150.0;

        // Jagged curve (including zero endpoints at both corners): every top vertex of the fill
        // mesh must lie directly on the polyline (never poking above or leaving gaps), and every
        // vertex must stay within the rounded inner rectangle.
        let mut history = vec![0.0_f32; SPEED_GRAPH_SLOTS + 3];
        for (i, v) in history.iter_mut().enumerate().skip(1).take(SPEED_GRAPH_SLOTS + 1) {
            *v = if i % 2 == 0 { 1_000.0 } else { 100.0 };
        }
        let (line, mesh) = build_speed_graph_geometry(inner, r_in, &history, 0.37, max_val, Color32::WHITE);
        assert!(line.len() >= 2);
        assert!(!mesh.is_empty());
        assert_eq!(mesh.vertices.len() % 2, 0);

        let eval_line_y = |x: f32| -> f32 {
            for seg in line.windows(2) {
                if x >= seg[0].x - 1e-3 && x <= seg[1].x + 1e-3 {
                    let dx = seg[1].x - seg[0].x;
                    if dx.abs() < 1e-5 {
                        return seg[0].y;
                    }
                    let t = ((x - seg[0].x) / dx).clamp(0.0, 1.0);
                    return seg[0].y + (seg[1].y - seg[0].y) * t;
                }
            }
            panic!("mesh vertex x={x} outside polyline range [{}..{}]", line[0].x, line.last().unwrap().x);
        };

        for pair in mesh.vertices.chunks_exact(2) {
            let top = pair[0].pos;
            let bot = pair[1].pos;
            assert!((top.x - bot.x).abs() < 1e-4);
            let expected_top = eval_line_y(top.x);
            let max_bot = rounded_bottom_y(bot.x, inner, r_in);
            assert!(
                (top.y - expected_top).abs() < 1e-3,
                "fill top y={} diverged from polyline y={} at x={}",
                top.y,
                expected_top,
                top.x
            );
            assert!(top.y <= bot.y + 1e-4);
            assert!(bot.y <= max_bot + 1e-3, "fill bottom y={} poked outside corner arc {} at x={}", bot.y, max_bot, bot.x);
        }

        // Sample boundary continuity: ending one sample interval (`phase = 1.0`) must produce the
        // exact same visible polyline as pushing the next sample at `phase = 0.0` (zero jump at
        // both partial and full history lengths).
        for prefix_len in [5usize, SPEED_GRAPH_SLOTS + 2] {
            let (before, _) =
                build_speed_graph_geometry(inner, r_in, &history[..prefix_len], 1.0, max_val, Color32::WHITE);
            let (after, _) =
                build_speed_graph_geometry(inner, r_in, &history[..prefix_len + 1], 0.0, max_val, Color32::WHITE);
            assert_eq!(before.len(), after.len(), "vertex count jumped at prefix_len={prefix_len}");
            for (p0, p1) in before.iter().zip(after.iter()) {
                assert!(
                    (p0.x - p1.x).abs() < 1e-3 && (p0.y - p1.y).abs() < 1e-3,
                    "scroll jumped from {p0:?} to {p1:?} at prefix_len={prefix_len}"
                );
            }
        }
    }
}
