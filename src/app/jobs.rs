//! Background jobs: archives and generic file operations.

use crate::prelude::*;
use std::io;

impl Explorer {
    /// Cancels an in-progress archive-open operation belonging to tab `ti` (e.g. when the user
    /// switches directories or closes the tab).
    pub(crate) fn cancel_tab_archive_open(&mut self, ti: usize) {
        let Some(op_id) = self.win.tabs.get_mut(ti).and_then(|t| t.archive_open_op.take()) else {
            return;
        };
        if let Some(op) = self.core.ops.iter_mut().find(|o| o.id == op_id) {
            op.cancelling = true;
            op.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Unpacks `zip` in the background as a cancellable file-ops job with percentage progress;
    /// when done, tab `ti` opens `zip\rel` if it has not navigated elsewhere (`AppMsg::ArchiveReady`).
    pub(crate) fn open_archive(&mut self, ti: usize, zip: PathBuf, rel: PathBuf) {
        if !self.core.extracting.insert(zip.clone()) {
            return; // already being opened (double click on a big archive)
        }
        self.cancel_tab_archive_open(ti);
        let zip_name = file_name_lossy(&zip);
        let spec = OpSpec {
            title: format!("Opening “{}”", truncate(&zip_name, 34)),
            from: zip.display().to_string(),
            to: "Temporary folder".to_owned(),
            cancelable: true,
        };
        let (op, progress) = self.begin_op(spec);
        progress.unpausable.store(true, std::sync::atomic::Ordering::Relaxed);
        progress.total_items.store(1, std::sync::atomic::Ordering::Relaxed);
        progress.set_current(&zip_name);
        lock_op_paths(&mut self.core.ops, op, [zip.clone()]);

        let tab_state = &mut self.win.tabs[ti];
        tab_state.nav_seq += 1;
        tab_state.archive_open_op = Some(op);
        let (tab, seq) = (tab_state.id, tab_state.nav_seq);
        let target = if rel.as_os_str().is_empty() { zip.clone() } else { zip.join(&rel) };
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        let zip_for_err = zip.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("open-archive".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    mount_archive(&zip, Some(&*progress))
                }))
                .unwrap_or_else(|_| Err(io::Error::other("unexpected failure.")));
                let result = match result {
                    Ok(_) => {
                        progress.done_items.store(1, std::sync::atomic::Ordering::Relaxed);
                        Ok(())
                    }
                    Err(e) if crate::fsops::is_cancelled(&e) => Err(None),
                    Err(e) => Err(Some(format!("Could not open the archive: {e}"))),
                };
                let _ = tx.send(AppMsg::ArchiveReady { op, tab, seq, zip, target, result });
                ui.wake();
            })
        {
            self.core.ops.retain(|o| o.id != op);
            self.core.extracting.remove(&zip_for_err);
            self.win.tabs[ti].archive_open_op = None;
            self.win.tabs[ti].loading = false;
            self.win.tabs[ti].error(format!("Could not open the archive: {e}"));
        }
    }

    /// "Compress to ZIP file": one zip next to the items, named after the item (or the folder when
    /// several are selected), built by the operating system's own tools.
    pub(crate) fn compress(&mut self, ti: usize, items: Vec<PathBuf>) {
        let Some(parent) = items.first().and_then(|p| p.parent()).map(Path::to_path_buf) else {
            return;
        };
        let base: Option<std::ffi::OsString> = if items.len() == 1 {
            items[0].file_stem().map(|s| s.to_os_string())
        } else {
            parent.file_name().map(|s| s.to_os_string())
        };
        let mut name = base.unwrap_or_else(|| "Archive".into());
        name.push(".zip");
        let dest = unique_copy_name(&parent.join(name));
        let tab = self.win.tabs[ti].id;
        let spec = OpSpec {
            title: "Compressing".to_owned(),
            from: parent.display().to_string(),
            to: dest.display().to_string(),
            cancelable: true,
        };
        let (op, progress) = self.begin_op(spec);
        lock_op_paths(&mut self.core.ops, op, items.iter().cloned().chain([dest.clone()]));
        progress.unpausable.store(true, std::sync::atomic::Ordering::Relaxed);
        progress.set_current(&file_name_lossy(&dest));
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compress_items(&items, &dest, Some(&*progress))))
                .unwrap_or_else(|_| Err(io::Error::other("unexpected failure")));
            let msg = match r {
                Ok(()) => AppMsg::Made { op, tab, created: vec![dest], errors: Vec::new(), rename: true, open: false },
                // cancelled by the user: nothing to report
                Err(e) if crate::fsops::is_cancelled(&e) => {
                    AppMsg::Made { op, tab, created: Vec::new(), errors: Vec::new(), rename: false, open: false }
                }
                Err(e) => AppMsg::Made {
                    op,
                    tab,
                    created: Vec::new(),
                    errors: vec![format!("Could not create the ZIP file: {e}")],
                    rename: false,
                    open: false,
                },
            };
            let _ = tx.send(msg);
            ui.wake();
        });
    }

    /// "Extract all": every zip goes into a new folder (never an existing one) next to it.
    pub(crate) fn extract(&mut self, ti: usize, zips: Vec<PathBuf>) {
        let mut jobs: Vec<(PathBuf, PathBuf)> = Vec::new();
        for zip in zips.into_iter().filter(|z| z.is_file()) {
            let Some(parent) = zip.parent() else {
                continue;
            };
            let dest = unique_folder_name(&folder_outside(parent).join(archive_stem(&zip)));
            jobs.push((zip, dest));
        }
        self.run_extract_new_folder(ti, jobs);
    }

    /// Unpacks each `(zip, new folder)` pair in the background. The folder never exists beforehand
    /// (see `extract`), so nothing can clash and no question is needed.
    fn run_extract_new_folder(&mut self, ti: usize, jobs: Vec<(PathBuf, PathBuf)>) {
        if jobs.is_empty() {
            return;
        }
        let tab = self.win.tabs[ti].id;
        let (op, progress) = self.begin_extract_op(&jobs);
        lock_op_paths(&mut self.core.ops, op, jobs.iter().flat_map(|(zip, dest)| [zip.clone(), dest.clone()]));
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        std::thread::spawn(move || {
            let mut created = Vec::new();
            let mut errors = Vec::new();
            for (zip, dest) in jobs {
                if progress.cancelled() {
                    break;
                }
                progress.set_current(&file_name_lossy(&zip));
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract_zip(&zip, &dest, Some(&*progress))))
                    .unwrap_or_else(|_| Err(io::Error::other("unexpected failure")));
                progress.done_items.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                match r {
                    Ok(()) => created.push(dest),
                    Err(e) if crate::fsops::is_cancelled(&e) => {}
                    Err(e) => errors.push(format!("Could not extract “{}”: {e}", file_name_lossy(&zip))),
                }
            }
            let _ = tx.send(AppMsg::Made { op, tab, created, errors, rename: false, open: false });
            ui.wake();
        });
    }

    /// "Extract to…": unpacks each `(zip, target folder)` into the (possibly non-empty) target.
    /// The zip is unpacked into a hidden staging folder inside the target first; its contents are
    /// then planned and moved in exactly like a paste, so clashes raise the same question dialog.
    /// `open`: show the (first) target in a new tab ("Show extracted files when complete"). That
    /// tab opens as soon as the contents are staged and refreshes when the move has finished.
    pub(crate) fn run_extract(&mut self, ti: usize, jobs: Vec<(PathBuf, PathBuf)>, open: bool) {
        if jobs.is_empty() {
            return;
        }
        let open: Option<PathBuf> = if open { jobs.first().map(|(_, t)| t.clone()) } else { None };
        let tab = self.win.tabs[ti].id;
        let (op, progress) = self.begin_extract_op(&jobs);
        // Only the archives: the target folder may be a big shared one, and what lands in it is not known yet.
        lock_op_paths(&mut self.core.ops, op, jobs.iter().map(|(zip, _)| zip.clone()));
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        std::thread::spawn(move || {
            let mut plan = PastePlan::default();
            let mut claimed: HashSet<PathBuf> = HashSet::new();
            let mut stagings: Vec<PathBuf> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            for (zip, target) in jobs {
                if progress.cancelled() {
                    break;
                }
                progress.set_current(&file_name_lossy(&zip));
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    stage_zip(&zip, &target, &mut plan, &mut claimed, &mut stagings, Some(&*progress))
                }))
                .unwrap_or_else(|_| Err(io::Error::other("unexpected failure")));
                progress.done_items.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Err(e) = r {
                    if !crate::fsops::is_cancelled(&e) {
                        errors.push(format!("Could not extract “{}”: {e}", file_name_lossy(&zip)));
                    }
                }
            }
            let msg = if stagings.is_empty() {
                // Nothing was unpacked: report like any other failed job.
                AppMsg::Made { op, tab, created: Vec::new(), errors, rename: false, open: false }
            } else {
                AppMsg::ExtractStaged { op, tab, plan, stagings, errors, open }
            };
            let _ = tx.send(msg);
            ui.wake();
        });
    }

    /// Handles `AppMsg::ExtractStaged` on the UI thread: asks about clashes (same dialog as a
    /// paste), or moves everything straight in when nothing clashes.
    pub(crate) fn extract_staged(
        &mut self,
        op: u64,
        tab: u64,
        plan: PastePlan,
        stagings: Vec<PathBuf>,
        errors: Vec<String>,
        open: Option<PathBuf>,
    ) {
        self.core.ops.retain(|o| o.id != op);
        self.core.extract_staging.extend(stagings);
        if !errors.is_empty() {
            if let Some(t) = self.win.tabs.iter_mut().find(|t| t.id == tab) {
                t.error(errors.join("\n"));
            }
        }
        if let Some(dir) = open {
            self.new_tab(Place::from_path(dir));
        }
        if self.core.conflict.is_some() {
            self.core.deferred_extracts.push(plan); // a question is already on screen: ask afterwards
        } else {
            self.start_staged_paste(plan);
        }
    }

    /// cut = true: items are moved out of staging, which sits on the same drive as the target.
    fn start_staged_paste(&mut self, plan: PastePlan) {
        if plan.todo.is_empty() {
            self.run_paste(plan.ready, true, plan.merged_dirs);
        } else {
            self.core.conflict = Some(PendingPaste {
                cut: true,
                ready: plan.ready,
                todo: plan.todo,
                apply_all: false,
                merged_dirs: plan.merged_dirs,
            });
        }
    }

    /// Called once per frame (from `pump_messages`): starts an extraction that had to wait for
    /// another question, and deletes finished staging folders. The latter waits until no question is
    /// open and no operation is running, so it can never pull files out from under a paste.
    pub(crate) fn pump_staging(&mut self) {
        if self.core.conflict.is_none() && !self.core.deferred_extracts.is_empty() {
            let plan = self.core.deferred_extracts.remove(0);
            self.start_staged_paste(plan);
        }
        if self.core.extract_staging.is_empty()
            || self.core.conflict.is_some()
            || !self.core.ops.is_empty()
            || !self.core.deferred_extracts.is_empty()
        {
            return;
        }
        let dirs = std::mem::take(&mut self.core.extract_staging);
        std::thread::spawn(move || dirs.iter().for_each(|d| discard_staging(d)));
    }

    // ------------------------------------------------------------------ background work

    /// Registers a progress window entry for a job that reports back with a message of its own
    /// (`Made`, `ExtractStaged`: they carry the returned id, and the handler removes the entry).
    /// The worker updates the returned `OpProgress`.
    fn begin_op(&mut self, spec: OpSpec) -> (u64, Arc<OpProgress>) {
        let id = self.core.next_op;
        self.core.next_op += 1;
        let mut progress = OpProgress::default();
        progress.prompt_waker = self.core.host_waker.clone();
        let progress = Arc::new(progress);
        self.core.ops.push(ActiveOp::new(id, spec, progress.clone()));
        self.core.host_waker.wake_after(OPS_POPUP_DELAY + Duration::from_millis(10));
        (id, progress)
    }

    /// The progress entry of an extraction of `jobs` ((zip, destination) pairs). The ZIP tool runs
    /// as a separate program, so there is no byte count, only the archive being worked on and a
    /// Cancel button (which stops the tool); it cannot be paused.
    fn begin_extract_op(&mut self, jobs: &[(PathBuf, PathBuf)]) -> (u64, Arc<OpProgress>) {
        let (from, to) = match jobs {
            [(zip, dest)] => (zip.display().to_string(), dest.display().to_string()),
            _ => (format!("{} archives", jobs.len()), String::new()),
        };
        let (op, progress) = self.begin_op(OpSpec { title: "Extracting".to_owned(), from, to, cancelable: true });
        progress.unpausable.store(true, std::sync::atomic::Ordering::Relaxed);
        progress.total_items.store(jobs.len() as u64, std::sync::atomic::Ordering::Relaxed);
        (op, progress)
    }

    /// Runs `f` on a worker thread. It shows up in a progress dialog (after half a second, so quick
    /// operations never flash one) and reports through the `OpProgress` it is handed.
    pub(crate) fn run_op(
        &mut self,
        spec: OpSpec,
        f: impl FnOnce(Arc<OpProgress>) -> Result<String, String> + Send + 'static,
    ) -> u64 {
        let (id, progress) = self.begin_op(spec);
        let (tx, ui) = (self.core.msg_tx.clone(), self.core.waker.clone());
        std::thread::spawn(move || {
            // A panic in the job must still report back, otherwise the dialog stays forever.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(progress))).unwrap_or_else(|_| {
                Err("The operation failed unexpectedly (details in crash.log).".to_owned())
            });
            let _ = tx.send(AppMsg::Job(id, r));
            ui.wake();
        });
        id
    }

    /// Before the process ends: cancels the running operations and gives them a moment to remove
    /// their half-written temp items (a crash or a slow cleanup is covered by the journal).
    pub(crate) fn stop_ops_for_exit(&self) {
        for op in &self.core.ops {
            op.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        wait_for_temps(Duration::from_secs(3));
    }

    /// `run_op` for jobs that can't report progress: the dialog shows just the title and a moving bar.
    pub(crate) fn run_job(
        &mut self,
        label: &str,
        f: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) {
        let spec = OpSpec {
            title: label.trim_end_matches('…').to_owned(),
            from: String::new(),
            to: String::new(),
            cancelable: false,
        };
        self.run_op(spec, move |_| f());
    }
}

/// Unpacks `zip` into a staging folder inside `target` and plans the move of its contents into
/// `target`, exactly like `paste_into` plans a paste (same-named folders are merged, only real
/// clashes end up in `plan.todo`).
fn stage_zip(
    zip: &Path,
    target: &Path,
    plan: &mut PastePlan,
    claimed: &mut HashSet<PathBuf>,
    stagings: &mut Vec<PathBuf>,
    prog: Option<&OpProgress>,
) -> io::Result<()> {
    let staging = extract_zip_staged(zip, target, prog)?;
    stagings.push(staging.clone()); // registered first, so it is cleaned up even if planning fails
    let mut sub = PastePlan::default(); // scratch plan: an unreadable folder adds nothing half-done
    for entry in fs::read_dir(&staging)? {
        let entry = entry?;
        plan_item(entry.path(), target.join(entry.file_name()), claimed, &mut sub)?;
    }
    plan.ready.extend(sub.ready);
    plan.todo.extend(sub.todo);
    plan.merged_dirs.extend(sub.merged_dirs);
    Ok(())
}

fn file_name_lossy(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}
