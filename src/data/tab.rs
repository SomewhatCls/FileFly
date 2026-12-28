//! Per-tab state (current folder, listing, selection, history, search).

use crate::prelude::*;

pub(crate) struct RenameState {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) focus_pending: bool,
    pub(crate) is_dir: bool,
    /// Set when rename was opened immediately by clicking an already-selected row's Name cell,
    /// so a second click within the double-click window still cancels rename and opens the item.
    pub(crate) click_started: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NoticeKind {
    Error,
    Info,
}

#[derive(Clone)]
pub(crate) struct NoticeButton {
    pub(crate) label: String,
    pub(crate) action: Action,
}

#[derive(Clone)]
pub(crate) struct Notice {
    pub(crate) kind: NoticeKind,
    pub(crate) text: String,
    pub(crate) button: Option<NoticeButton>,
}

impl Notice {
    pub(crate) fn error(text: impl Into<String>) -> Self {
        Self { kind: NoticeKind::Error, text: text.into(), button: None }
    }
    #[cfg_attr(
        not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))),
        allow(dead_code)
    )]
    pub(crate) fn info(text: impl Into<String>) -> Self {
        Self { kind: NoticeKind::Info, text: text.into(), button: None }
    }
    #[cfg_attr(
        not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))),
        allow(dead_code)
    )]
    pub(crate) fn with_button(mut self, label: impl Into<String>, action: Action) -> Self {
        self.button = Some(NoticeButton { label: label.into(), action });
        self
    }
}

/// A tab view that is not a folder listing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Settings,
    Licenses,
    RecycleBin,
}

impl Page {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Page::Settings => "Settings",
            Page::Licenses => "Licenses",
            Page::RecycleBin => "Recycle Bin",
        }
    }
    pub(crate) fn icon(self) -> &'static str {
        match self {
            Page::Settings => "settings",
            Page::Licenses => "info",
            Page::RecycleBin => "recycle_bin",
        }
    }
}

/// Anything a tab can show, and therefore a history entry.
#[derive(Clone, PartialEq)]
pub(crate) enum Place {
    Folder(PathBuf),
    Page(Page),
}

impl Place {
    /// The only place that knows the raw Recycle Bin folder means the Recycle Bin page.
    pub(crate) fn from_path(p: PathBuf) -> Self {
        if trash_bin::SUPPORTED && Explorer::is_recycle_bin_dir(&p) {
            Place::Page(Page::RecycleBin)
        } else {
            Place::Folder(p)
        }
    }
}

pub(crate) struct Tab {
    pub(crate) id: u64,
    pub(crate) dir: PathBuf,
    pub(crate) back: Vec<Place>,
    pub(crate) fwd: Vec<Place>,
    pub(crate) entries: Vec<Entry>,
    pub(crate) lookup: HashMap<PathBuf, usize>,
    pub(crate) view: Vec<usize>,
    pub(crate) view_dirty: bool,
    pub(crate) search: String,
    pub(crate) selected: HashSet<PathBuf>,
    /// Last clicked row; start of shift-ranges and origin of keyboard navigation.
    pub(crate) anchor: Option<PathBuf>,
    /// Manual (left-click) item kind (`Some(true)` = folder, `Some(false)` = file) used to scope
    /// type-ahead jumps; `None` when nothing was manually clicked (including type-ahead selections).
    pub(crate) typeahead_kind: Option<bool>,
    /// Set by table click handlers to immediately clear any active type-ahead query/badge.
    pub(crate) typeahead_reset: bool,
    pub(crate) notice: Option<Notice>,
    pub(crate) git_error: Option<String>,
    pub(crate) loading: bool,
    pub(crate) load_gen: u64,
    /// Counts navigation requests whose target is still being looked at in the background; an answer
    /// for an older number is dropped.
    pub(crate) nav_seq: u64,
    /// Active `file-ops` id when this tab is unpacking an archive to browse it (cancelled if the tab
    /// navigates elsewhere or closes).
    pub(crate) archive_open_op: Option<u64>,
    pub(crate) sort_col: SortColumn,
    pub(crate) sort_asc: bool,
    pub(crate) address: String,
    pub(crate) editing_addr: bool,
    pub(crate) addr_focus: bool,
    pub(crate) scroll_to: Option<usize>,
    /// Centre the row of `scroll_to` in the view instead of only bringing it into sight.
    pub(crate) scroll_center: bool,
    pub(crate) rename: Option<RenameState>,
    /// Timestamp carried from a click-triggered `Action::Rename` into `RenameState::click_started`.
    pub(crate) rename_click_at: Option<Instant>,
    pub(crate) pending_rename: Option<PathBuf>,
    /// Visible row range `(first_visible, last_visible_excl)` from the last rendered frame,
    /// used to spawn newly created items inside the user's current viewport.
    pub(crate) visible_rows: (usize, usize),
    /// Newly created item temporarily pinned at a display index in `view` until its initial
    /// inline rename finishes or is cancelled, so it stays in the user's viewport instead of
    /// jumping to where "New folder" / "New File" sorts alphabetically.
    pub(crate) pinned_new: Option<(PathBuf, usize)>,
    /// Path to select and scroll into view once the next directory listing arrives.
    pub(crate) pending_scroll: Option<PathBuf>,
    pub(crate) trash: Option<TrashState>,
    /// Set: this tab shows that page instead of a folder.
    pub(crate) page: Option<Page>,
    pub(crate) search_job: Option<SearchJob>,
    pub(crate) search_results: Vec<Entry>,
    /// hash of a path -> index into `search_results`. Keeps only 8 bytes per hit instead of a second copy of
    /// every path (up to 100,000 hits); `search_index` double-checks the hit, so a collision is just a miss.
    pub(crate) search_lookup: HashMap<u64, usize>,
    /// Normalized query the current search job was started for (see `Explorer::pump_search`).
    pub(crate) search_query: String,
    pub(crate) chosen_search_scope: SearchScope,
    pub(crate) current_search_scope: SearchScope,
    /// Debounce of live listing refreshes caused by file changes in this tab's folder.
    pub(crate) list_debounce: Debounce,
    /// When this tab's listing (folder or Recycle Bin) was last kicked off.
    pub(crate) last_loaded: Option<Instant>,
}

/// Stable 64-bit key of a path for `Tab::search_lookup`.
pub(crate) fn path_key(p: &Path) -> u64 {
    let mut h = DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}

impl Tab {
    /// Where the tab is right now, as a history entry.
    pub(crate) fn place(&self) -> Place {
        self.page.map_or_else(|| Place::Folder(self.dir.clone()), Place::Page)
    }

    pub(crate) fn new(id: u64, dir: PathBuf) -> Self {
        // Restored sessions / dragged-out tabs may still carry a \\?\ verbatim path.
        let dir = clean_path(&dir);
        Self {
            id,
            address: dir.display().to_string(),
            dir,
            back: Vec::new(),
            fwd: Vec::new(),
            entries: Vec::new(),
            lookup: HashMap::new(),
            view: Vec::new(),
            view_dirty: true,
            search: String::new(),
            selected: HashSet::new(),
            anchor: None,
            typeahead_kind: None,
            typeahead_reset: false,
            notice: None,
            git_error: None,
            loading: false,
            load_gen: 0,
            nav_seq: 0,
            archive_open_op: None,
            sort_col: SortColumn::Name,
            sort_asc: true,
            editing_addr: false,
            addr_focus: false,
            scroll_to: None,
            scroll_center: false,
            rename: None,
            rename_click_at: None,
            pending_rename: None,
            visible_rows: (0, 0),
            pinned_new: None,
            pending_scroll: None,
            trash: None,
            page: None,
            search_job: None,
            search_results: Vec::new(),
            search_lookup: HashMap::new(),
            search_query: String::new(),
            chosen_search_scope: SearchScope::CurrentDir,
            current_search_scope: SearchScope::CurrentDir,
            list_debounce: Debounce::default(),
            last_loaded: None,
        }
    }

    /// Declares the notification this tab should show.
    /// This function is only public for my update button call.
    /// which necessarily needs to pass a Notice.with_button().
    /// A more elegant way to handle this would be by rewriting info
    /// and properly demanding Actions for all buttons in the notification bar.
    pub(crate) fn notify(&mut self, n: Notice) {
        let has_error = matches!(&self.notice, Some(c) if c.kind == NoticeKind::Error);
        if has_error && n.kind == NoticeKind::Info {
            return;
        }
        self.notice = Some(n);
    }

    /// Turns the given string into an error notification.
    pub(crate) fn error(&mut self, text: impl Into<String>) {
        self.notify(Notice::error(text));
    }

    /// The folder as the user should see it: inside an opened zip that is "<zip>\\inner\\path"
    /// (`dir` itself is the real, unpacked folder behind it).
    pub(crate) fn shown_dir(&self) -> PathBuf {
        display_path(&self.dir)
    }

    pub(crate) fn select_only(&mut self, p: PathBuf) {
        self.selected.clear();
        self.selected.insert(p.clone());
        self.anchor = Some(p);
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.typeahead_kind = None;
        self.rename_click_at = None;
    }

    /// Display index where a newly created item should spawn so it appears in the user's current
    /// viewport: at the bottom of the list when the bottom is visible, otherwise at the bottom
    /// visible slot of the viewport.
    pub(crate) fn new_item_spawn_index(&self) -> usize {
        let len = self.view.len();
        let (first, last) = self.visible_rows;
        if len == 0 || last >= len {
            len
        } else {
            last.saturating_sub(1).max(first).min(len)
        }
    }

    /// Selected items that are currently visible, in on-screen order.
    pub(crate) fn selected_paths(&self) -> Vec<PathBuf> {
        // `get`, not indexing: right after a listing refresh `view` may briefly be stale.
        self.view
            .iter()
            .filter_map(|&i| self.source().get(i))
            .map(|e| &e.path)
            .filter(|p| self.selected.contains(*p))
            .cloned()
            .collect()
    }

    pub(crate) fn title(&self) -> String {
        if let Some(page) = self.page { return page.title().to_owned(); }
        let dir = self.shown_dir();
        dir.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string())
    }
    pub(crate) fn searching(&self) -> bool {
        !self.search.trim().is_empty()
    }
    pub(crate) fn special(&self) -> bool { self.page.is_some() }
    /// Everything that indexes into `view` (the table, selection, context menu) must read from this instead of `self.entries`.
    pub(crate) fn source(&self) -> &[Entry] {
        if self.search.trim().is_empty() { &self.entries } else { &self.search_results }
    }

    /// Index of `p` in whichever list `view` currently points into.
    pub(crate) fn search_index(&self, p: &Path) -> Option<usize> {
        let i = *self.search_lookup.get(&path_key(p))?;
        (self.search_results.get(i)?.path == p).then_some(i)
    }

    pub(crate) fn index_of(&self, p: &Path) -> Option<usize> {
        if self.searching() {
            self.search_index(p)
        } else {
            self.lookup.get(p).copied()
        }
    }

    pub(crate) fn find(&self, p: &Path) -> Option<&Entry> {
        if self.search.trim().is_empty() {
            self.lookup.get(p).map(|&i| &self.entries[i])
        } else {
            self.search_index(p).map(|i| &self.search_results[i])
        }
    }
}
