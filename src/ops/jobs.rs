//! Long-running file operations: progress bookkeeping and formatting.

use crate::prelude::*;

/// What a background operation tells the user in its progress dialog.
pub(crate) struct OpSpec {
    pub(crate) title: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) cancelable: bool,
}

/// A running background operation and the state of its progress dialog.
pub(crate) struct ActiveOp {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) cancelable: bool,
    /// What the operation reads, changes or creates. Until it is over (its entry is removed) none of
    /// this can be deleted, moved or renamed, and Recycle Bin items that came from it can't be touched.
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) progress: Arc<OpProgress>,
    pub(crate) started: Instant,
    /// "More details" (speed graph, time remaining) is open.
    pub(crate) expanded: bool,
    /// The user closed the dialog of an operation that can't be cancelled.
    pub(crate) hidden: bool,
    /// True once this operation has been displayed in the operations window (so answering an early
    /// prompt before the 500 ms threshold doesn't flicker the window closed and open again).
    pub(crate) shown: bool,
    pub(crate) cancelling: bool,
    pub(crate) last_t: Instant,
    /// The count (bytes, or items when `by_items`) at the last sample.
    pub(crate) last_bytes: u64,
    /// The operation counts items but no bytes (deleting, moving within a drive): `speed` and
    /// `history` are then items per second.
    pub(crate) by_items: bool,
    /// Smoothed bytes (or items) per second, and the raw samples the graph draws.
    pub(crate) speed: f32,
    pub(crate) history: Vec<f32>,
    /// Continuous scroll progress (`0.0..=1.0`) between consecutive samples; frozen while paused.
    pub(crate) graph_phase: f32,
    /// Scroll phase saved on resume so the first post-resume interval finishes smoothly without jumping.
    phase_base: f32,
    /// Smoothed vertical scale ceiling for the speed graph (`0.0` until first draw).
    graph_max: f32,
    graph_max_t: Instant,
}

impl ActiveOp {
    /// Time between recorded throughput samples (4 Hz).
    pub(crate) const SAMPLE_INTERVAL: f32 = 0.25;

    pub(crate) fn new(id: u64, spec: OpSpec, progress: Arc<OpProgress>) -> Self {
        let now = Instant::now();
        Self {
            id,
            title: spec.title,
            from: spec.from,
            to: spec.to,
            cancelable: spec.cancelable,
            paths: Vec::new(),
            progress,
            started: now,
            expanded: false,
            hidden: false,
            shown: false,
            cancelling: false,
            last_t: now,
            last_bytes: 0,
            by_items: false,
            speed: 0.0,
            history: Vec::new(),
            graph_phase: 0.0,
            phase_base: 0.0,
            graph_max: 0.0,
            graph_max_t: now,
        }
    }

    fn done_count(&self) -> u64 {
        if self.by_items {
            self.progress.done_items.load(AO::Relaxed)
        } else {
            self.progress.done_bytes.load(AO::Relaxed)
        }
    }

    /// Called when the user resumes a paused operation so the first post-resume sample measures
    /// only post-resume time (without discarding in-flight bytes from a quick pause/resume) and
    /// the graph resumes smoothly from its frozen scroll phase.
    pub(crate) fn on_resume(&mut self, now: Instant) {
        if self.done_count() == self.last_bytes {
            self.phase_base = self.graph_phase;
            self.last_t = now;
        }
    }

    /// Smoothly tracks the speed graph's vertical ceiling so new peaks or expiring spikes do not
    /// snap the curve vertically. Returns `(display_max, animating)`.
    pub(crate) fn smooth_graph_max(&mut self, now: Instant, target: f32, frozen: bool) -> (f32, bool) {
        let target = target.max(1.0);
        if self.graph_max <= 0.0 {
            self.graph_max = target;
            self.graph_max_t = now;
            return (target, false);
        }
        if frozen {
            self.graph_max_t = now;
            return (self.graph_max, false);
        }
        let dt = now.duration_since(self.graph_max_t).as_secs_f32().clamp(0.0, 0.1);
        self.graph_max_t = now;
        if (target - self.graph_max).abs() <= target * 0.002 {
            self.graph_max = target;
            return (target, false);
        }
        // Expand quickly to avoid clipping a sudden spike; relax gently as old peaks scroll off.
        let rate = if target > self.graph_max { 14.0 } else { 6.0 };
        let alpha = 1.0 - (-rate * dt).exp();
        self.graph_max += (target - self.graph_max) * alpha;
        (self.graph_max, true)
    }

    /// Takes a speed sample about four times a second (bytes/s, or items/s when an operation
    /// counts no bytes) and advances the continuous scroll phase between samples.
    pub(crate) fn sample(&mut self, now: Instant) {
        let tb = self.progress.total_bytes.load(AO::Relaxed);
        let ti = self.progress.total_items.load(AO::Relaxed);
        let determinate = tb > 0 || ti > 1;
        if self.progress.preparing.load(AO::Relaxed) || !determinate {
            // While calculating sizes or during indeterminate work (no byte/item progress yet),
            // don't collect samples or scroll the speed graph.
            self.speed = 0.0;
            self.history.clear();
            self.graph_phase = 0.0;
            self.phase_base = 0.0;
            self.graph_max = 0.0;
            self.last_t = now;
            self.last_bytes = self.done_count();
            return;
        }
        // Check settled pause before reading progress counters so Release-Acquire ordering on
        // `busy_workers` guarantees any bytes added before workers parked are visible in `done`.
        let paused_settled = self.progress.is_paused_settled();
        let dt = now.duration_since(self.last_t).as_secs_f32();
        if dt < Self::SAMPLE_INTERVAL {
            if !paused_settled {
                let frac = (dt / Self::SAMPLE_INTERVAL).clamp(0.0, 1.0);
                self.graph_phase = self.phase_base + (1.0 - self.phase_base) * frac;
            }
            return;
        }
        let by_items =
            self.progress.total_bytes.load(AO::Relaxed) == 0 && self.progress.total_items.load(AO::Relaxed) > 1;
        let done = if by_items {
            self.progress.done_items.load(AO::Relaxed)
        } else {
            self.progress.done_bytes.load(AO::Relaxed)
        };
        if by_items != self.by_items {
            // The unit changed (the amount of work became known): start the graph over.
            self.by_items = by_items;
            self.speed = 0.0;
            self.history.clear();
            self.graph_phase = 0.0;
            self.phase_base = 0.0;
            self.graph_max = 0.0;
            self.last_t = now;
            self.last_bytes = done;
            return;
        }
        let delta = done.saturating_sub(self.last_bytes);
        if paused_settled && delta == 0 {
            // Every worker has parked and no residual progress arrived: stand the graph still and
            // keep `last_t` fresh so resuming later doesn't divide by the paused duration.
            self.speed = 0.0;
            self.last_t = now;
            self.last_bytes = done;
            return;
        }
        let inst = delta as f32 / dt;
        self.speed = if paused_settled {
            0.0
        } else if self.speed <= 0.0 {
            inst
        } else {
            self.speed * 0.7 + inst * 0.3
        };
        self.history.push(inst);
        if self.history.len() > 120 {
            self.history.remove(0);
        }
        self.last_t = now;
        self.last_bytes = done;
        self.phase_base = 0.0;
        // If this final chunk landed right as workers finished parking, place it flush at the
        // right edge so it stays visible while paused instead of waiting off-screen.
        self.graph_phase = if paused_settled { 1.0 } else { 0.0 };
    }

    /// 0..=1, or None while the amount of work isn't known (preparing, a single item, or a job without progress).
    pub(crate) fn fraction(&self) -> Option<f32> {
        let p = &self.progress;
        if p.preparing.load(AO::Relaxed) {
            return None;
        }
        let (tb, ti) = (p.total_bytes.load(AO::Relaxed), p.total_items.load(AO::Relaxed));
        if tb > 0 {
            Some((p.done_bytes.load(AO::Relaxed) as f64 / tb as f64).clamp(0.0, 1.0) as f32)
        } else if ti > 1 {
            // (a single item has no steps to count: the sliding bar says "working")
            Some((p.done_items.load(AO::Relaxed) as f64 / ti as f64).clamp(0.0, 1.0) as f32)
        } else {
            None
        }
    }
}

/// Everything the running operations work on (`ActiveOp::paths`). The one lock every window consults:
/// call it with the shared `Core::ops`, never with a per-window copy. A path is locked until its operation's
/// entry leaves the list, i.e. until the operation really ended.
pub(crate) fn locked_paths(ops: &[ActiveOp]) -> Vec<PathBuf> {
    ops.iter().flat_map(|o| o.paths.iter().cloned()).collect()
}

/// Records what operation `id` works on, until it is over. Does nothing for an unknown id.
pub(crate) fn lock_op_paths(ops: &mut [ActiveOp], id: u64, paths: impl IntoIterator<Item = PathBuf>) {
    if let Some(op) = ops.iter_mut().find(|o| o.id == id) {
        op.paths.extend(paths);
    }
}

/// Shortens the middle of a long name for use in a title.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    let keep = max.saturating_sub(1);
    let head: String = s.chars().take(keep * 2 / 3).collect();
    let tail: String = s.chars().skip(n - (keep - keep * 2 / 3)).collect();
    format!("{head}…{tail}")
}

pub(crate) fn format_eta(secs: f64) -> String {
    let s = secs.ceil().max(0.0) as u64;
    if s < 5 {
        "A few seconds".to_owned()
    } else if s < 60 {
        format!("About {} seconds", (s + 2) / 5 * 5)
    } else if s < 3600 {
        let mn = (s + 30) / 60;
        format!("About {mn} minute{}", if mn == 1 { "" } else { "s" })
    } else {
        format!("About {} h {} min", s / 3600, (s % 3600 + 30) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(id: u64) -> ActiveOp {
        let spec = OpSpec { title: String::new(), from: String::new(), to: String::new(), cancelable: true };
        ActiveOp::new(id, spec, Arc::default())
    }

    #[test]
    fn a_lock_lasts_as_long_as_its_operation_is_listed() {
        let mut ops = vec![op(1), op(2)];
        lock_op_paths(&mut ops, 1, [PathBuf::from("C:/a/file")]);
        lock_op_paths(&mut ops, 2, [PathBuf::from("C:/b")]);
        assert!(touches_locked(&locked_paths(&ops), &[PathBuf::from("C:/a/file")]));
        // Containing and contained paths count as touching.
        assert!(touches_locked(&locked_paths(&ops), &[PathBuf::from("C:/a")]));
        assert!(touches_locked(&locked_paths(&ops), &[PathBuf::from("C:/b/sub/x")]));
        assert!(!touches_locked(&locked_paths(&ops), &[PathBuf::from("C:/c")]));
        ops.remove(0);
        assert!(!touches_locked(&locked_paths(&ops), &[PathBuf::from("C:/a/file")]));
        assert!(touches_locked(&locked_paths(&ops), &[PathBuf::from("C:/b")]));
    }

    #[test]
    fn locking_for_an_unknown_op_changes_nothing() {
        let mut ops = vec![op(1)];
        lock_op_paths(&mut ops, 9, [PathBuf::from("C:/x")]);
        assert!(locked_paths(&ops).is_empty());
    }

    #[test]
    fn speed_history_freezes_once_workers_have_paused() {
        let mut a = op(1);
        a.progress.total_bytes.store(100_000, AO::Relaxed);
        let t0 = a.last_t;

        // Spawn a worker thread that stays active while finishing an in-flight chunk, then parks in checkpoint().
        let prog = Arc::clone(&a.progress);
        let entered = Arc::new(std::sync::Barrier::new(2));
        let entered_w = Arc::clone(&entered);
        let finish_chunk = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finish_flag = Arc::clone(&finish_chunk);
        let worker = std::thread::spawn(move || {
            let _guard = prog.enter_worker();
            entered_w.wait();
            while !finish_flag.load(AO::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            prog.done_bytes.fetch_add(2_000, AO::Relaxed);
            let _ = prog.checkpoint();
        });

        // Wait until the worker has registered.
        entered.wait();

        // Active transfer: records samples.
        a.progress.done_bytes.store(4_000, AO::Relaxed);
        a.sample(t0 + Duration::from_millis(500));
        assert_eq!(a.history.len(), 1);
        assert!((a.history[0] - 8_000.0).abs() < 1.0);

        // Request pause while the worker is still mid-chunk: not settled yet, so sampling still advances.
        a.progress.paused.store(true, AO::Release);
        assert!(!a.progress.is_paused_settled());
        a.sample(t0 + Duration::from_millis(1000));
        assert_eq!(a.history.len(), 2);

        // Let the worker finish its in-flight chunk (+2_000 bytes) and park at checkpoint().
        finish_chunk.store(true, AO::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !a.progress.is_paused_settled() {
            assert!(Instant::now() < deadline, "worker did not park at checkpoint");
            std::thread::sleep(Duration::from_millis(5));
        }

        // First tick after parking captures the final +2_000 bytes, with displayed speed already 0.
        a.sample(t0 + Duration::from_millis(1500));
        assert_eq!(a.history.len(), 3);
        assert!((a.history[2] - 4_000.0).abs() < 1.0);
        assert_eq!(a.speed, 0.0);

        // Subsequent ticks while paused leave history completely frozen.
        let frozen = a.history.clone();
        for step in 4..10 {
            a.sample(t0 + Duration::from_millis(step * 500));
            assert_eq!(a.history, frozen);
            assert_eq!(a.speed, 0.0);
        }

        // Unpause so the worker exits cleanly.
        a.progress.paused.store(false, AO::Release);
        worker.join().unwrap();
    }

    #[test]
    fn resume_after_long_pause_measures_post_resume_speed() {
        let mut a = op(1);
        a.progress.total_bytes.store(1_000_000, AO::Relaxed);
        let t0 = a.last_t;

        a.progress.done_bytes.store(10_000, AO::Relaxed);
        a.sample(t0 + Duration::from_millis(500));
        assert_eq!(a.history.len(), 1);

        // Advance partway through the next sample interval (100 ms into 250 ms -> phase 0.4), then pause.
        a.sample(t0 + Duration::from_millis(600));
        let frozen_phase = a.graph_phase;
        assert!(frozen_phase > 0.0 && frozen_phase < 1.0);

        // Pause for 10 seconds with no registered busy workers (settled immediately): both history
        // and scroll phase must stay completely frozen across sub-interval and multi-second ticks.
        a.progress.paused.store(true, AO::Release);
        a.sample(t0 + Duration::from_millis(700));
        a.sample(t0 + Duration::from_millis(1_000));
        a.sample(t0 + Duration::from_millis(10_500));
        assert_eq!(a.history.len(), 1);
        assert_eq!(a.speed, 0.0);
        assert_eq!(a.graph_phase, frozen_phase);

        // Resume at t = 10.6s: scroll phase continues monotonically from `frozen_phase` (no snap back),
        // and 5_000 bytes copied over 0.5s measures 10_000 B/s rather than dividing by 10+ paused seconds.
        let resume_t = t0 + Duration::from_millis(10_600);
        a.progress.paused.store(false, AO::Release);
        a.on_resume(resume_t);
        a.sample(resume_t + Duration::from_millis(100));
        assert!(a.graph_phase > frozen_phase && a.graph_phase < 1.0);
        a.progress.done_bytes.store(15_000, AO::Relaxed);
        a.sample(resume_t + Duration::from_millis(500));
        assert_eq!(a.history.len(), 2);
        assert!((a.history[1] - 10_000.0).abs() < 1.0);
        assert!((a.speed - 10_000.0).abs() < 1.0);
    }

    #[test]
    fn quick_pause_and_resume_does_not_spike_speed() {
        let mut a = op(1);
        a.progress.total_bytes.store(1_000_000, AO::Relaxed);
        let t0 = a.last_t;

        // 2_000 bytes arrive during [0, 150ms], user quickly pauses and resumes at 200ms.
        a.progress.done_bytes.store(2_000, AO::Relaxed);
        a.on_resume(t0 + Duration::from_millis(200));

        // Another 3_000 bytes arrive by 500ms -> 5_000 bytes over full 0.5s = 10_000 B/s (not 16_666 B/s).
        a.progress.done_bytes.store(5_000, AO::Relaxed);
        a.sample(t0 + Duration::from_millis(500));
        assert_eq!(a.history.len(), 1);
        assert!((a.history[0] - 10_000.0).abs() < 1.0);
    }

    #[test]
    fn preparing_phase_collects_no_samples_and_starts_cleanly() {
        let mut a = op(1);
        a.progress.total_items.store(5, AO::Relaxed);
        a.progress.preparing.store(true, AO::Relaxed);
        let t0 = a.last_t;

        // Several ticks during calculation must leave history empty and speed at 0.
        for step in 1..=6 {
            a.sample(t0 + Duration::from_millis(step * 500));
            assert!(a.history.is_empty());
            assert_eq!(a.speed, 0.0);
        }

        // Calculation finishes at t = 3.0s; real copy starts and moves 5_000 bytes in 0.5s -> 10_000 B/s.
        a.progress.total_bytes.store(100_000, AO::Relaxed);
        a.progress.preparing.store(false, AO::Relaxed);
        a.progress.done_bytes.store(5_000, AO::Relaxed);
        a.sample(t0 + Duration::from_millis(3_500));
        assert_eq!(a.history.len(), 1);
        assert!((a.history[0] - 10_000.0).abs() < 1.0);
        assert!((a.speed - 10_000.0).abs() < 1.0);
    }
}
