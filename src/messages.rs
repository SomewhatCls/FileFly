//! Messages coming from background threads and UI actions.

use crate::prelude::*;

pub(crate) enum AppMsg {
    Listing {
        tab: u64,
        seq: u64,
        result: Result<Vec<Entry>, String>,
    },
    Drives(Vec<DriveInfo>),
    /// A background file operation (see `run_op`) finished.
    Job(u64, Result<String, String>),
    Stats(u64, FolderStats),
    /// The Properties window looked at its item on disk again (`id` is `Props::id`).
    PropsMeta { id: u64, meta: PropsMeta },
    /// A failed job could be retried as administrator; `msg` is the error text it reports.
    AdminOffer { msg: String, retry: AdminRetry },
    Trash {
        tab: u64,
        seq: u64,
        result: Result<Vec<trash_bin::TrashRow>, String>,
    },
    /// A folder path was looked at in the background (see `Explorer::navigate`): the real folder, or why not.
    /// Dropped when the tab has moved on since (`seq` is `Tab::nav_seq`).
    NavResolved {
        tab: u64,
        seq: u64,
        requested: PathBuf,
        select: Option<PathBuf>,
        result: Result<PathBuf, NavError>,
    },
    /// What `open_path` found at its path: a zip to browse like a folder (a folder is `NavResolved`).
    OpenZip { tab: u64, seq: u64, path: PathBuf },
    /// `open_path` is done with a file or an unreachable item: stops the tab's loading mark and reports `msg`
    /// (empty: nothing to report).
    OpenFailed { tab: u64, msg: String, retry: Option<AdminRetry> },
    /// A zip file was unpacked for browsing (see `fsops::mount_archive`); `target` is the path
    /// (through the zip) the tab should now open.
    ArchiveReady {
        tab: u64,
        zip: PathBuf,
        target: PathBuf,
        result: Result<(), String>,
    },
    /// Compress / Extract finished: the new items, what went wrong, whether the first new item
    /// should go straight into rename mode (a new zip file does, like in Explorer), and whether it
    /// should be opened in a new tab ("Extract to…").
    Made {
        /// The progress window entry of the job (see `Explorer::begin_op`); removed when this arrives.
        op: u64,
        tab: u64,
        created: Vec<PathBuf>,
        errors: Vec<String>,
        rename: bool,
        open: bool,
    },
    /// "Extract to…": the zips were unpacked into staging folders inside their target folders and
    /// the move of their contents into the targets was planned (see `Explorer::run_extract`).
    /// Name clashes are in `plan.todo` and get the same question dialog as a paste.
    ExtractStaged {
        /// The progress window entry of the job (see `Explorer::begin_op`).
        op: u64,
        tab: u64,
        plan: PastePlan,
        stagings: Vec<PathBuf>,
        errors: Vec<String>,
        /// Folder to show in a new tab ("Show extracted files when complete").
        open: Option<PathBuf>,
    },
    /// The "Check for updates" request finished (None = already up to date).
    #[cfg_attr(
        not(any(feature = "github-updater", all(windows, feature = "msstore-updater"))),
        allow(dead_code)
    )]
    UpdateChecked { announce: bool, result: Result<Option<UpdateInfo>, String> },
    /// Ongoing file operations have finished cleaning up; ready to hand off to the updater backend.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    UpdatePrepared,
    /// Fresh Store update handles arrived on the UI thread for `RequestDownloadAndInstallStorePackageUpdatesAsync`.
    #[cfg(all(windows, feature = "msstore-updater"))]
    StoreUpdatesReady(Result<StorePendingUpdates, String>),
    /// Downloaded and verified GitHub patch artifact ready for launch/relaunch on the UI thread.
    #[cfg(feature = "github-updater")]
    GitHubPatchReady(Result<PreparedPatch, String>),
    /// Live progress reported by the updater.
    #[cfg(any(feature = "github-updater", all(windows, feature = "msstore-updater")))]
    UpdateProgress(UpdateProgress),
    /// Update installation finished (completed, cancelled, or failed).
    #[cfg(all(windows, feature = "msstore-updater"))]
    UpdateInstallFinished(Result<UpdateInstallOutcome, String>),
    /// The release notes for the "What's new" popup arrived: (version, notes).
    ReleaseNotes(Result<(String, String), String>),
    /// A .lnk file was resolved (see `shortcut.rs`).
    ShortcutTarget { tab: u64, result: Result<PathBuf, String> },
    QuickKind { path: PathBuf, is_dir: Option<bool> },
}

#[derive(Clone)]
pub(crate) enum Action {
    Navigate(PathBuf),
    OpenPage(Page),
    NewTabAt(PathBuf),
    NewTab,
    OpenWhatsNew,
    CloseTab(usize),
    ClosePane(u64),
    NewWindow(Option<PathBuf>, Option<(f32, f32)>),
    OpenTerminal(PathBuf),
    SwitchTab(usize),
    StepTab(i32),
    Back,
    Forward,
    Up,
    Refresh,
    GoToAddress(String),
    FocusAddress,
    FocusSearch,
    /// Text typed while the file list has the focus: selects the first matching name.
    TypeAhead(String),
    Open(PathBuf),
    #[cfg(windows)]
    OpenWith(PathBuf),
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
    CopyPath(Vec<PathBuf>),
    Paste,
    /// Files dragged onto a folder / pane / sidebar entry: copy them there.
    DropCopy(Vec<PathBuf>, PathBuf),
    Rename(PathBuf),
    /// The "Try as administrator" button of the current error.
    RetryAsAdmin,
    /// "Change folder icon…": pick an .ico for the folder.
    ChangeFolderIcon(PathBuf),
    /// Back to the normal icon.
    ResetFolderIcon(PathBuf),
    /// Run a program elevated.
    RunAsAdmin(PathBuf),
    /// Open a folder in a new, elevated window.
    OpenFolderAsAdmin(PathBuf),
    CommitRename(PathBuf, String),
    CancelRename,
    Delete(Vec<PathBuf>),
    DeletePermanently(Vec<PathBuf>),
    NewFolder,
    NewFile,
    Properties(PathBuf, Option<egui::Pos2>),
    OpenContaining(PathBuf),
    PeaOpen(PathBuf),
    PeaAdd(PathBuf),
    /// "Compress to ZIP file": zip the items next to themselves.
    Compress(Vec<PathBuf>),
    /// "Extract all": unpack each zip into a new folder named after it.
    Extract(Vec<PathBuf>),
    /// "Extract to…": ask for a destination folder (see picker.rs), then unpack there.
    ExtractTo(Vec<PathBuf>),
    ToggleHidden,
    PinQuick(PathBuf),
    UnpinQuick(PathBuf),
    MoveSelection(i32),
    SelectEdge(bool),
    TrashRestoreSelected,
    TrashPurgeSelected,
    TrashEmpty,
    TrashSelectAll,
    SelectAll,
    /// Requests newest release.
    CheckForUpdate,
    /// Starts updating (opens download link on GitHub builds, or opens install confirmation on packaged builds).
    ApplyUpdate,
    /// Context menu on a .lnk file: open the folder its target lives in and select the target.
    OpenShortcutLocation(PathBuf),
    /// Play the medium in an optical drive using the system's media player / AutoPlay handler.
    PlayOptical(PathBuf),
    /// Run the `autorun.inf` program on an optical disc (installer / software disc).
    RunOptical(PathBuf),
    /// Eject the tray / medium of an optical drive.
    EjectOptical(PathBuf),
    /// Close a motorized optical drive tray.
    CloseTrayOptical(PathBuf),
    /// User clicked an optical drive whose cached state is empty: check live whether it's empty,
    /// spinning up / reading, or already ready to open.
    CheckOpticalEmpty(PathBuf),
    /// User clicked an optical drive while a newly inserted disc is still being read.
    ReadingOpticalNotice,
    /// Open the native Windows Drive Properties dialog (`SHObjectProperties`) for a drive.
    #[cfg(windows)]
    DriveProperties(PathBuf),
    /// Mount a `.iso` / `.img` disc image as a virtual optical drive.
    #[cfg(windows)]
    MountDiscImage(PathBuf),
    /// Open Windows Disc Image Burner (`isoburn.exe`) for a `.iso` / `.img` file.
    #[cfg(windows)]
    BurnDiscImage(PathBuf),
}

/// Why a folder could not be opened.
pub(crate) struct NavError {
    pub(crate) msg: String,
    /// Refused for lack of access rights: an administrator retry may work.
    pub(crate) denied: bool,
}

impl AppMsg {
    /// The tab the message is about, when it is about one: the window that owns that tab handles it.
    pub(crate) fn tab(&self) -> Option<u64> {
        match self {
            AppMsg::Listing { tab, .. }
            | AppMsg::Trash { tab, .. }
            | AppMsg::NavResolved { tab, .. }
            | AppMsg::OpenZip { tab, .. }
            | AppMsg::OpenFailed { tab, .. }
            | AppMsg::ArchiveReady { tab, .. }
            | AppMsg::Made { tab, .. }
            | AppMsg::ExtractStaged { tab, .. }
            | AppMsg::ShortcutTarget { tab, .. } => Some(*tab),
            _ => None,
        }
    }
}
