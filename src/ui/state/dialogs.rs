use std::path::PathBuf;
use std::sync::Arc;

use meridian_desktop::DesktopEntry;
use meridian_toolkit::Secret;

use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::location::Location;
use crate::metadata::Facts;
use crate::ops::{ErrorChoice, JobId, Resolution};

use super::WindowId;

#[derive(Debug, Clone)]
pub enum ContextMenu {
    Item {
        at: (f32, f32),
        paths: Vec<PathBuf>,
        /// A finger held long opened it, which offers selection mode.
        by_finger: bool,
    },
    Background {
        at: (f32, f32),
        /// The folder on screen; none in a list of files from all over.
        dir: Option<PathBuf>,
    },
    SidebarPlace {
        at: (f32, f32),
        key: String,
        location: Option<Location>,
        section: &'static str,
        is_bookmark: bool,
        device_id: Option<String>,
        is_hidden: bool,
    },
    SidebarEmpty {
        at: (f32, f32),
    },
    Tab {
        at: (f32, f32),
        index: usize,
    },
    Crumb {
        at: (f32, f32),
        location: Location,
    },
    ComputerTile {
        at: (f32, f32),
        device: DiskDevice,
        is_hidden: bool,
    },
    /// Home, the trash or a drive on the desktop, chosen alone.
    DesktopPlace {
        at: (f32, f32),
        special: Box<crate::desktop::specials::SpecialItem>,
    },
    /// What to do with `sources` dropped on `dest`.
    Drop {
        at: (f32, f32),
        dest: PathBuf,
        sources: Vec<PathBuf>,
        movable: bool,
        check_gen: u64,
    },
}

/// Files let go of over a view that takes them into `dest`, as `action`
/// says, at `at` on the window.
#[derive(Debug, Clone)]
pub struct Dropped {
    pub win: WindowId,
    pub dest: Location,
    pub uris: Vec<String>,
    pub action: meridian_toolkit::DropAction,
    pub at: (f32, f32),
}

/// What a drop that asked was answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropChoice {
    Copy,
    Move,
    Link,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceBusyAction {
    Eject,
    Lock,
}

#[derive(Debug, Clone)]
pub enum WindowDialog {
    Preferences {
        page: usize,
        query: String,
        terminals: Vec<(String, String)>,
        displays: Vec<String>,
        item_drop_ins: Vec<DesktopEntry>,
    },
    Properties {
        entry: FileEntry,
        page: usize,
        facts: Option<Arc<Facts>>,
        mode: u32,
        dir_summary: Option<(u64, usize)>,
        /// The levels picked for what a folder holds, files then folders,
        /// each class's 0 leaving it unchanged, while they are being picked.
        enclosed: Option<[[usize; 3]; 2]>,
        /// A folder's Disk page; a file has none.
        disk: Option<DiskPage>,
        summary_gen: u64,
    },
    MultiProperties {
        entries: Vec<FileEntry>,
        summary: Option<(u64, usize)>,
        summary_gen: u64,
    },
    Preview(crate::ui::preview::Preview),
    /// Every tab of the window, to go to, close or open another.
    TabOverview,
    /// A folder to make in `dir`, holding `files` when they are given.
    NewFolder {
        dir: PathBuf,
        name: String,
        files: Vec<PathBuf>,
    },
    /// A document to make in `dir`, a copy of `template` or else empty.
    NewFile {
        dir: PathBuf,
        name: String,
        template: Option<PathBuf>,
    },
    Rename {
        entry: FileEntry,
        name: String,
    },
    BatchRename {
        entries: Vec<FileEntry>,
        mode: usize,
        find: String,
        replace: String,
        add_text: String,
        at_end: bool,
        prefix: String,
        start: u32,
        pad: usize,
    },
    Compress {
        sources: Vec<PathBuf>,
        dir: PathBuf,
        name: String,
        format_idx: usize,
    },
    FolderChooser {
        purpose: Choosing,
        sources: Vec<PathBuf>,
        current: PathBuf,
        entries: Vec<FileEntry>,
        error: Option<String>,
        selected: Option<usize>,
        loading: bool,
        generation: u64,
    },
    ConfirmDelete {
        paths: Vec<PathBuf>,
    },
    ConfirmEmptyTrash,
    TrustExecutable {
        path: PathBuf,
        name: String,
        /// The command line a launcher starts, shown before it is trusted.
        runs: Option<String>,
    },
    AppImageOpen {
        path: PathBuf,
        name: String,
    },
    AppImageSettings(Box<crate::ui::dialogs::appimage_settings::AppImageSettingsState>),
    ConfirmUninstallAppImage {
        path: PathBuf,
        name: String,
    },
    OpenWith {
        paths: Vec<PathBuf>,
        mime: String,
        search: String,
        apps: Vec<DesktopEntry>,
        /// The apps that open the files' type, by id.
        fitting: Vec<String>,
        /// The app that opens the type now, by id.
        default: Option<String>,
        picked: Option<String>,
        show_all: bool,
        set_default: bool,
    },
    UnlockDevice {
        object_path: String,
        name: String,
        passphrase: Secret,
    },
    DeviceBusy {
        device: Box<DiskDevice>,
        holders: Vec<String>,
        action: DeviceBusyAction,
    },
    DeviceTransfers {
        device: Box<DiskDevice>,
        action: DeviceBusyAction,
        jobs: Vec<(JobId, String, bool)>,
    },
    /// Which columns the list shows beside the names.
    VisibleColumns,
    /// What the grid shows under the names.
    Captions,
    SelectPattern {
        pattern: String,
    },
    /// A tag to make: its name and colour, and while a colour of the user's own is being
    /// picked, what is typed for it.
    NewTag {
        name: String,
        color: String,
        custom: Option<String>,
    },
    /// A colour of the user's own for `tag`, what is typed for it.
    TagColour {
        tag: String,
        text: String,
    },
    RenamePlace {
        place: NamedPlace,
        name: String,
    },
    /// A tag to remove, and how many files it would be taken off.
    RemoveTag {
        name: String,
        carriers: usize,
    },
    ConnectServer(crate::ui::vfs_dialogs::ConnectServerState),
    VfsPrompt(crate::ui::vfs_dialogs::VfsPromptState),
}

/// What a folder's Disk page shows: nothing yet, the disk it is on, or
/// nothing at all where the filesystem cannot say how big it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskPage {
    Reading,
    Read(Arc<crate::disks::DiskFacts>),
    Unknown,
}

/// A sidebar row the user names: a tag, or a bookmark, whose name is a label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamedPlace {
    Tag(String),
    Bookmark(Location),
}

#[derive(Debug, Clone)]
pub struct ToastNotice {
    pub id: u64,
    pub message: String,
    pub action: Option<ToastAction>,
}

/// What a folder is chosen for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choosing {
    CopyTo,
    MoveTo,
    ExtractTo,
}

/// What the files on the clipboard are pasted as, and where.
#[derive(Debug, Clone)]
pub enum Pasting {
    /// Copied or moved, as they were taken, into the folder on screen.
    Here,
    /// The same, into a folder in it.
    Into(PathBuf),
    /// Links to them, in the folder on screen.
    Links,
}

/// What a toast's button does.
#[derive(Debug, Clone)]
pub enum ToastAction {
    Undo,
    /// Goes to the folder and selects the files there.
    Show(PathBuf, Vec<PathBuf>),
    /// Forces unmount of a managed VFS mount `(mount_id, display_name)`.
    ForceDisconnect(String, String),
}

/// An answer to the question a file operation asks.
#[derive(Debug, Clone)]
pub enum Reply {
    Conflict(Resolution),
    Error(ErrorChoice),
    Delete(bool),
    Understood,
    /// Whether the password typed is given, or the asking given up.
    Password(bool),
}

#[derive(Debug, Clone)]
pub struct SidebarMenuTarget {
    pub win: WindowId,
    pub at: (f32, f32),
    pub key: String,
    pub location: Option<Location>,
    pub section: &'static str,
    pub is_bookmark: bool,
    pub device_id: Option<String>,
    pub is_hidden: bool,
}

#[derive(Debug, Clone)]
pub struct StripMenuTarget {
    pub win: WindowId,
    pub pane: usize,
    pub dir: PathBuf,
    pub item: Option<PathBuf>,
    pub at: (f32, f32),
    pub by_finger: bool,
}
