//! Cut / copy / paste.

use crate::prelude::*;

impl Explorer {
    /// Runs the decided paste items as one background job with a progress dialog.
    pub(crate) fn run_paste(&mut self, items: Vec<PasteItem>, cut: bool, merged_dirs: Vec<PathBuf>) {
        if items.is_empty() {
            if cut {
                cleanup_merged_dirs(&merged_dirs);
            }
            return;
        }
        if cut {
            self.core.clipboard = None;
        }
        let n = items.len();
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        let verb = if cut { "Moving" } else { "Copying" };
        let title = if n == 1 {
            let name = items[0].dst.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            format!("{verb} “{}”", truncate(&name, 34))
        } else {
            format!("{verb} {n} items")
        };
        let locked: Vec<PathBuf> = items.iter().flat_map(|it| [it.src.clone(), it.dst.clone()]).collect();
        let dir_of = |p: &Path| p.parent().map(|d| display_path(d).display().to_string()).unwrap_or_default();
        let spec = OpSpec {
            title,
            from: dir_of(&items[0].src),
            to: dir_of(&items[0].dst),
            cancelable: true,
        };
        // Register on the UI thread, before the job starts, so the next paste already sees these items.
        let ticket = self.core.paste_reg.enter(&items, cut);
        let op = self.run_op(spec, move |prog| {
            prog.total_items.store(n as u64, AO::Relaxed);
            // Size of every item (copies only), so a skipped item can take its share back out.
            let mut sizes: Vec<u64> = vec![0; n];
            if !cut {
                let _worker = prog.enter_worker();
                // Measure first, so the bar and the time estimate are real from the start.
                // (A move is mostly renames; its copy sizes are added only where one is needed.)
                prog.preparing.store(true, AO::Relaxed);
                let mut total = 0u64;
                for (i, it) in items.iter().enumerate() {
                    match tree_bytes(&it.src, &prog) {
                        Ok(b) => {
                            sizes[i] = b;
                            total += b;
                        }
                        Err(_) => return Ok(String::new()), // cancelled while measuring (the ticket drops with the closure)
                    }
                }
                prog.total_bytes.store(total, AO::Relaxed);
                prog.preparing.store(false, AO::Relaxed);
            }

            // Items start in order; an item waits while an earlier pending item of ANY operation overlaps
            // it (see `PasteRegistry`). Up to PASTE_WORKERS items run side by side. Cancelling one item
            // (its button in the dialog) stops only that item; cancelling the whole operation stops
            // everything that has not finished.
            // `queue` holds the indices (into `items`) that have not started yet. A failure is (item,
            // message, refused for lack of access rights).
            let items = &items;
            let tk = &ticket; // CHANGED: was a (queue, running) pair behind one mutex
            let queue: std::sync::Mutex<VecDeque<usize>> = std::sync::Mutex::new((0..n).collect());
            let cv = std::sync::Condvar::new();
            let errors: std::sync::Mutex<Vec<(usize, String, bool)>> = std::sync::Mutex::new(Vec::new());
            let sizes = &sizes;
            let prog = &*prog;
            std::thread::scope(|sc| {
                for _ in 0..PASTE_WORKERS.min(n).max(1) {
                    sc.spawn(|| {
                        let _worker = prog.enter_worker();
                        loop {
                            if prog.checkpoint().is_err() {
                                let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
                                g.clear();
                                cv.notify_all();
                                return;
                            }
                            let idx = {
                                let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
                                loop {
                                    if prog.cancelled() {
                                        g.clear();
                                        cv.notify_all();
                                        return;
                                    }
                                    if prog.paused.load(AO::Acquire) {
                                        break None;
                                    }
                                    if g.is_empty() {
                                        return;
                                    }
                                    // CHANGED: the registry decides (it also covers earlier items of this operation)
                                    let pick = (0..g.len()).find(|&k| tk.may_start(g[k], &items[g[k]]));
                                    if let Some(idx) = pick.and_then(|k| g.remove(k)) {
                                        break Some(idx);
                                    }
                                    g = cv.wait_timeout(g, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
                                }
                            };
                            let Some(idx) = idx else { continue };
                            let it = &items[idx];
                            let id = idx as u64 + 1;
                            let name = it
                                .dst
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            prog.begin_item(id, &name);
                            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| paste_one(it, cut, prog)))
                                .unwrap_or_else(|_| Pasted::Failed(format!("Could not paste “{name}”: unexpected failure")));
                            let (done_by_it, total_by_it) = prog.end_item(id);
                            let denied = matches!(outcome, Pasted::Denied(_));
                            match outcome {
                                Pasted::Done => {
                                    prog.done_items.fetch_add(1, AO::Relaxed);
                                }
                                Pasted::Failed(e) | Pasted::Denied(e) => {
                                    errors.lock().unwrap_or_else(|e| e.into_inner()).push((idx, e, denied));
                                    prog.done_items.fetch_add(1, AO::Relaxed);
                                }
                                Pasted::Stopped if prog.cancelled() => {} // the whole operation was cancelled
                                Pasted::Stopped => {
                                    // Only this item was cancelled: its partial copy is gone, so its bytes
                                    // no longer count towards the bar, and the others carry on.
                                    prog.forgo(done_by_it, sizes[idx] + total_by_it);
                                    prog.done_items.fetch_add(1, AO::Relaxed);
                                }
                            }
                            // CHANGED: leave the registry, then wake the workers of this operation. Taking the queue
                            // lock before notifying means a worker that just decided to wait cannot miss this.
                            tk.finish(idx);
                            let _q = queue.lock().unwrap_or_else(|e| e.into_inner());
                            cv.notify_all();
                        }
                    });
                }
            });
            tk.release(); // Anything cancelled or never started leaves the registry now, not at the end of the closure

            if cut {
                // Only empty folders go; ones still holding skipped or failed items stay.
                cleanup_merged_dirs(&merged_dirs);
            }

            let mut errors = errors.into_inner().unwrap_or_else(|e| e.into_inner());
            if errors.is_empty() {
                return Ok(String::new());
            }
            errors.sort_by_key(|e| e.0);
            let mut text = errors.iter().take(2).map(|e| e.1.as_str()).collect::<Vec<_>>().join("  |  ");
            if errors.len() > 2 {
                text.push_str(&format!("  (+{} more)", errors.len() - 2));
            }
            // Items refused for lack of rights can be redone as administrator.
            let denied: Vec<(PathBuf, PathBuf, bool)> = errors
                .iter()
                .filter(|e| e.2)
                .map(|e| (items[e.0].src.clone(), items[e.0].dst.clone(), items[e.0].replace))
                .collect();
            if !denied.is_empty() {
                let retry = AdminRetry::Op(AdminOp::Paste { items: denied, cut });
                let _ = tx.send(AppMsg::AdminOffer { msg: text.clone(), retry });
                ui.wake();
            }
            Err(text)
        });
        lock_op_paths(&mut self.core.ops, op, locked);
    }

    pub(crate) fn paste(&mut self) {
        // DO NOT USE THE SYSTEM CLIPBOARD ON NON-WINDOWS
        #[cfg(windows)]
        let clip = get_clipboard();
        #[cfg(not(windows))]
        let clip = self.core.clipboard.clone();

        let Some((sources, cut)) = clip else {
            return;
        };
        let dir = self.win.tabs[self.win.active].dir.clone();
        self.paste_into(dir, sources, cut);
    }

    /// Pastes (or drops) `sources` into `dir`; name clashes are asked about like in a normal paste.
    pub(crate) fn paste_into(&mut self, dir: PathBuf, sources: Vec<PathBuf>, cut: bool) {
        if self.core.conflict.is_some() {
            return; // a question is already on screen
        }
        let mut plan = PastePlan::default();
        let mut claimed: HashSet<PathBuf> = self.core.paste_reg.destinations();
        for source in sources {
            let Some(name) = source.file_name() else {
                continue;
            };
            let dest = dir.join(name);
            if paths_equal(&source, &dest) {
                if cut {
                    continue; // moving an item onto itself is a no-op
                }
                // Copying into its own folder: the copy gets the next free "name (n)" without asking.
                let copy = lowest_free_name(&dest, &claimed, source.is_dir());
                claimed.insert(copy.clone());
                plan.ready.push(PasteItem { src: source, dst: copy, replace: false });
                continue;
            }
            if source.is_dir() && dir.starts_with(&source) {
                self.win.tabs[self.win.active].error(format!(
                    "Can't {} “{}” into itself or one of its subfolders.",
                    if cut { "move" } else { "copy" },
                    name.to_string_lossy()
                ));
                continue;
            }
            let label = name.to_string_lossy().into_owned();
            // Same-named folders are merged (their children are planned one by one); only real
            // clashes (file vs file, file vs folder, same-folder copies) end up in `todo`.
            // Plan into a scratch plan so a folder that can't be read adds nothing half-done.
            let mut sub = PastePlan::default();
            match plan_item(source, dest, &mut claimed, &mut sub) {
                Ok(()) => {
                    plan.ready.extend(sub.ready);
                    plan.todo.extend(sub.todo);
                    plan.merged_dirs.extend(sub.merged_dirs);
                }
                Err(e) => {
                    self.win.tabs[self.win.active].error(format!("Can't read “{label}”: {e}"));
                }
            }
        }
        if plan.todo.is_empty() {
            self.run_paste(plan.ready, cut, plan.merged_dirs);
        } else {
            self.core.conflict = Some(PendingPaste {
                cut,
                ready: plan.ready,
                todo: plan.todo,
                apply_all: false,
                merged_dirs: plan.merged_dirs,
            });
        }
    }

    /// Checking whether pasting is possible has to be done differently
    /// for Windows and Linux because unlike Windows, Linux does not
    /// offer cheap OS clipboard calls. This is why we have to either
    /// significantly throttle clipboard performance to get an acceptable
    /// result or use our own clipboard.
    /// Since FileFly does NOT offer support for cross-app drag and drop on
    /// Linux systems, the second option is my choice.
    pub(crate) fn can_paste(&self) -> bool {
        #[cfg(windows)]
        {
            // Reading the clipboard opens it and stats every path on it, far too much to do every frame (a copied
            // folder with thousands of files froze the window). The answer is kept until the clipboard changes;
            // a path that vanished meanwhile is dealt with by the paste itself.
            let seq = clipboard_sequence();
            if let Some((s, answer)) = self.core.clip_probe.get() {
                if s == seq {
                    return answer;
                }
            }
            let answer = get_clipboard().is_some();
            self.core.clip_probe.set(Some((seq, answer)));
            answer
        }
        #[cfg(not(windows))]
        {
            self.core.clipboard.is_some()
        }
    }
}

/// The system's clipboard change counter: cheap, needs no access to the clipboard itself.
#[cfg(windows)]
fn clipboard_sequence() -> u32 {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetClipboardSequenceNumber() -> u32;
    }
    unsafe { GetClipboardSequenceNumber() }
}
