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
/// Requests a repaint on the current viewport while animating and returns `true` so immediate-viewport
/// hosts (like `ui_ops`) can also keep their parent viewport repainting.
pub(crate) fn progress_bar(ui: &mut Ui, m: &Metrics, pal: &Palette, frac: Option<f32>, paused: bool) -> bool {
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
    animating
}

/// Throughput graph of the last samples (newest at the right), like Explorer's "More details".
pub(crate) fn speed_graph(ui: &mut Ui, m: &Metrics, pal: &Palette, history: &[f32]) {
    const SLOTS: usize = 60;
    let h = m.accessibility_scale * 64.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let p = ui.painter_at(rect);
    let r = CornerRadius::same(m.radius);
    p.rect_filled(rect, r, pal.control);
    let shown = &history[history.len().saturating_sub(SLOTS)..];
    let max = shown.iter().copied().fold(1.0_f32, f32::max) * 1.15;
    let col = rect.width() / SLOTS as f32;
    let mut line: Vec<egui::Pos2> = Vec::with_capacity(shown.len());
    for (i, v) in shown.iter().enumerate() {
        let x1 = rect.right() - (shown.len() - i - 1) as f32 * col;
        let top = rect.bottom() - (v / max) * (h - 4.0);
        p.rect_filled(
            Rect::from_min_max(pos2((x1 - col).max(rect.left()), top), pos2(x1, rect.bottom())),
            CornerRadius::ZERO,
            pal.accent.gamma_multiply(0.28),
        );
        line.push(pos2(x1 - col * 0.5, top));
    }
    if line.len() > 1 {
        p.add(egui::Shape::line(line, Stroke::new(1.5_f32, pal.accent)));
    }
    p.rect_stroke(rect, r, Stroke::new(1.0_f32, pal.divider), StrokeKind::Inside);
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
    animating: bool,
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
fn op_panel(ui: &mut Ui, m: &Metrics, pal: &Palette, op: &mut ActiveOp, width: f32) -> OpUi {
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
    out.animating = progress_bar(ui, m, pal, frac, paused);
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
        if by_items || tb > 0 || op.speed > 0.0 {
            speed_graph(ui, m, pal, &op.history);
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

impl Explorer {
    /// One progress window for all running file operations (a separate OS window): every
    /// operation is a panel of its own, stacked top to bottom with its own bar and graph, like
    /// Explorer's copy dialog. A new operation adds a panel; a finished one removes its panel.
    pub(crate) fn ui_ops(&mut self, ctx: &egui::Context) {
        if self.core.ops.is_empty() {
            forget_tool_window(ctx, "file-ops");
            return;
        }
        self.win.ui.request_repaint_after(Duration::from_millis(100));
        let (m, pal) = (self.win.m, self.win.pal);
        let now = Instant::now();
        let ctx = ctx.clone();
        let width = m.accessibility_scale * 440.0;

        // Operations that currently get a panel (hidden ones keep running without one, and very
        // short ones never pop up at all).
        // An operation that is waiting for the user's answer always gets its panel.
        let is_shown = |op: &ActiveOp| {
            op.progress.permanent_question().is_some()
                || (!op.hidden && op.started.elapsed() >= Duration::from_millis(500))
        };
        let mut shown = 0usize;
        let mut animating = false;
        let mut first_title = String::new();
        let mut any_cancelable = false;
        for op in self.core.ops.iter_mut().filter(|o| is_shown(o)) {
            op.sample(now);
            if shown == 0 {
                first_title = op.title.clone();
            }
            shown += 1;
            any_cancelable |= op.cancelable;
            animating |= op.progress.preparing.load(AO::Relaxed) || op.fraction().is_none();
        }
        if shown == 0 {
            forget_tool_window(&ctx, "file-ops");
            return;
        }

        let title = if shown == 1 { first_title } else { format!("{shown} operations") };
        let spec = ToolWindow {
            key: "file-ops",
            caption: &title,
            width,
            max_height: m.accessibility_scale * 640.0,
            transparency: self.win.backdrop_transparency.unwrap_or(TransparencyEffect::None),
            custom_frame: self.core.settings.custom_frame,
            // The window's own close button / Alt+F4 cancels every cancelable operation in it (the window
            // then stays until they have really stopped); without any, it just hides them.
            hold_open: any_cancelable,
            anchor: None,
        };
        let mut results: Vec<(usize, OpUi)> = Vec::new();
        let close_requested = tool_window(&ctx, &m, &pal, &spec, |ui| {
            ui.add_space(m.pad * 0.5);
            let mut first = true;
            for (i, op) in self.core.ops.iter_mut().enumerate() {
                if !is_shown(op) {
                    continue;
                }
                if !first {
                    let y = ui.cursor().top() + m.pad * 0.5;
                    ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0_f32, pal.divider));
                    ui.add_space(m.pad * 1.5);
                }
                first = false;
                let r = ui.push_id(op.id, |ui| op_panel(ui, &m, &pal, op, width)).inner;
                animating |= r.animating;
                results.push((i, r));
            }
        });
        // The tool window is an immediate viewport drawn as part of the parent frame, so while any
        // bar is animating (indeterminate or smoothly interpolating), keep the parent repainting
        // every refresh instead of waiting for the 100 ms idle poll above.
        if animating {
            self.win.ui.request_repaint();
        }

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
                op.progress.paused.store(!paused, AO::Relaxed);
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
                op.progress.paused.store(false, AO::Relaxed);
            }
            if hide {
                op.hidden = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ProgressBarAnim;

    #[test]
    fn first_frame_starts_at_actual_progress() {
        let (state, shown, animating) = ProgressBarAnim::advance(None, 0.35, 10.0);
        assert!((shown - 0.35).abs() < 1e-6);
        assert!(!animating);
        assert_eq!(state.displayed, Some(0.35));
    }

    #[test]
    fn indeterminate_to_determinate_glides_from_zero() {
        let prev = ProgressBarAnim::indeterminate(1.0);
        let (mut state, shown, animating) = ProgressBarAnim::advance(Some(prev), 0.10, 1.0 + 1.0 / 60.0);
        assert!(animating);
        assert!(shown > 0.0 && shown < 0.02, "expected smooth glide from 0, got {shown}");

        // Continue stepping until settled at 0.10 without overshoot.
        let mut t = 1.0 + 1.0 / 60.0;
        let mut settled = false;
        for _ in 0..60 {
            t += 1.0 / 60.0;
            let (next, val, anim) = ProgressBarAnim::advance(Some(state), 0.10, t);
            assert!(val <= 0.10 + 1e-6, "must not overshoot target: {val}");
            state = next;
            if !anim {
                assert!((val - 0.10).abs() < 1e-6);
                settled = true;
                break;
            }
        }
        assert!(settled, "spring should converge within 1 second");
    }

    #[test]
    fn stepped_updates_move_smoothly_without_overshoot_and_settle() {
        let mut state = ProgressBarAnim::indeterminate(0.0);
        let mut t = 0.0;
        let mut prev_val = 0.0f32;
        let mut max_frame_jump = 0.0f32;

        // 25 discrete 4% steps spaced 120 ms apart (matching mock updater cadence).
        for frame in 1..=240 {
            t = frame as f64 / 60.0;
            let step = ((t / 0.12).floor() as u32 + 1).min(25);
            let target = step as f32 / 25.0;
            let (next, val, _anim) = ProgressBarAnim::advance(Some(state), target, t);
            assert!(val >= prev_val - 1e-6, "monotonic targets must stay monotonic");
            assert!(val <= target + 1e-6, "must not overshoot target {target}: {val}");
            max_frame_jump = max_frame_jump.max(val - prev_val);
            prev_val = val;
            state = next;
        }
        // Individual 60 fps frames should advance gently, well below a 4% discrete step.
        assert!(max_frame_jump < 0.015, "frame jump too large: {max_frame_jump}");
        assert!((prev_val - 1.0).abs() < 1e-4, "should settle at 1.0, got {prev_val}");
        let (_, final_val, final_anim) = ProgressBarAnim::advance(Some(state), 1.0, t + 1.0 / 60.0);
        assert_eq!(final_val, 1.0);
        assert!(!final_anim);
    }

    #[test]
    fn idle_stall_does_not_skip_animation_when_next_step_arrives() {
        let (settled, _, anim) = ProgressBarAnim::advance(None, 0.40, 5.0);
        assert!(!anim);
        // Simulate a 3-second stall before progress jumps to 0.50.
        let (_, shown, anim) = ProgressBarAnim::advance(Some(settled), 0.50, 8.0);
        assert!(anim);
        assert!(shown > 0.40 && shown < 0.42, "expected smooth start after stall, got {shown}");
    }
}
