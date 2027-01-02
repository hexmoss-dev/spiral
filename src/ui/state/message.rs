use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use meridian_desktop::DesktopEntry;
use meridian_toolkit::video::VideoEvent;
use meridian_toolkit::{DragPhase, Modifiers, Secret};

use crate::dbus::connect::{ConnectDevice, SendFilesError};
use crate::dbus::file_manager1::FileManager1Request;
use crate::dbus::transfers::TransferEvent;
use crate::disks::{DiskDevice, UnmountError, UnmountOutcome};
use crate::entry::FileEntry;
use crate::enums::{
    Alignment, Arrangement, ClickPolicy, DateFormat, Scope, SizeUnits, SortKey, StartLocation,
    ViewMode,
};
use crate::location::Location;
use crate::metadata::Facts;
use crate::ops::{JobEvent, JobId};
use crate::search::{SearchDate, SearchKind, SearchMatch};

use super::{
    BandPick, Choosing, DesktopOutput, DeviceBusyAction, DragStep, DropChoice, Dropped, NamedPlace,
    Pasting, Reply, SidebarMenuTarget, SidebarSection, StripMenuTarget, WindowId,
};

#[derive(Debug, Clone)]
pub enum Message {
    // Window chrome and lifecycle
    WindowChanged {
        win: WindowId,
        width: f32,
        height: f32,
        maximized: bool,
        active: bool,
    },
    ClockFormatChanged(bool),
    CornerScaleChanged(f32),
    ActionPillClearanceChanged(WindowId, f32),
    ToggleDetails(WindowId),
    CloseWindow(WindowId),
    Quit,
    ForceQuit,
    ShowOperations,
    NewWindow(Option<Location>),
    OpenArguments(Vec<String>),
    OpenTargets(Vec<meridian_toolkit::OpenTarget>),

    // Tabs and panes
    NewTab(WindowId, Option<Location>),
    SelectTab(WindowId, usize),
    OpenTabOverview(WindowId),
    CloseTab(WindowId, usize),
    CloseActiveTab(WindowId),
    OpenTabMenu(WindowId, usize, (f32, f32)),
    OpenCrumbMenu(WindowId, Location, (f32, f32)),
    CopyLocation(WindowId, Location),
    MoveTab(WindowId, usize, bool),
    MoveTabToNewWindow(WindowId, usize),
    /// The drag of the tab at an index of a window's bar, on its way.
    DragTab(WindowId, usize, DragPhase),
    /// The tab dragged is over a window's bar, before the tab at an index.
    TabOver(WindowId, usize),
    /// The tab dragged left every window, for one of its own.
    DetachTab,
    CloseOtherTabs(WindowId, usize),
    RestoreClosedTab(WindowId),
    ToggleSplitPane(WindowId),
    FocusPane(WindowId, usize),
    InPane(WindowId, usize, Box<Message>),
    PaneScrolled(WindowId, usize, f32),
    StripScrolled(WindowId, usize, f32),
    StripColumnScrolled(WindowId, usize, PathBuf, f32),
    SplitSized(WindowId, f32),
    DragSplit(WindowId, DragStep),

    // Navigation and toolbar
    Navigate(WindowId, usize, Location),
    GoBack(WindowId),
    GoForward(WindowId),
    GoUp(WindowId),
    Reload(WindowId),
    StartEditLocation(WindowId),
    EditLocationInput(WindowId, String),
    /// What completes the location typed, the text it completes first.
    LocationCompleted(WindowId, String, String),
    SubmitLocation(WindowId),
    CancelEditLocation(WindowId),
    ToggleSearch(WindowId),
    SearchInput(WindowId, String),
    SearchKindChanged(WindowId, SearchKind),
    SearchDateChanged(WindowId, SearchDate),
    SearchMatchChanged(WindowId, SearchMatch),
    SearchFiltersSized(WindowId, usize, f32),
    ClearSearch(WindowId),
    FocusSearchResults(WindowId),
    /// Back to the search the folder was opened from, else up to its parent.
    BackOrUp(WindowId),

    // Async loading results
    /// What a folder read handed over since it last did, and whether it
    /// has ended.
    FolderLoaded {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        entries: Vec<FileEntry>,
        error: Option<String>,
        finished: bool,
    },
    /// What a search found since it last told, and whether it has ended.
    SearchLoaded {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        entries: Vec<FileEntry>,
        finished: bool,
    },
    /// Files among a pane's search results found gone.
    SearchGone {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        gone: Vec<PathBuf>,
    },
    /// Stop the folder or the search coming in, keeping what has.
    Stop(WindowId),
    /// Thumbnails ready since the last batch: `(path, modified_seconds, thumb)`.
    ThumbnailsReady(Vec<(PathBuf, u64, PathBuf)>),
    DetailsFactsReady {
        win: WindowId,
        path: PathBuf,
        facts: Option<Arc<Facts>>,
    },
    DevicesChanged,
    DevicesRefreshed(u64, Vec<DiskDevice>),
    TrashFullRefreshed(bool),
    DirWatchedChanged(PathBuf),

    // View mode, sorting, zoom
    CycleViewMode(WindowId),
    SetViewMode(WindowId, ViewMode),
    SetSort(WindowId, SortKey, bool),
    ToggleSortColumn(WindowId, SortKey),
    ToggleHidden(WindowId),
    ZoomIn(WindowId),
    ZoomOut(WindowId),
    /// The wheel turned with Ctrl held over a pane, by whole notches
    /// toward zooming in.
    ZoomPane(WindowId, usize, i32),
    ZoomReset(WindowId),
    ToggleTreeDir(WindowId, usize, PathBuf),
    /// The folder at the list's cursor unfolded, or folded; folded already,
    /// the cursor goes to the folder holding it.
    UnfoldAtCursor(WindowId, usize, bool),
    OpenVisibleColumns(WindowId),
    /// Shows the list's column keyed so, or hides it when it shows.
    ToggleColumn(&'static str),
    OpenCaptions(WindowId),
    /// Puts the caption keyed so in the line at the index under the grid's names.
    SetCaption(usize, &'static str),
    /// What an unfolded folder holds, read off the main thread.
    TreeDirLoaded(WindowId, usize, PathBuf, Vec<FileEntry>),
    /// Goes to a folder and chooses the item at the path in it once read.
    NavigateChoosing(WindowId, usize, Location, PathBuf),
    /// What a folder of the Columns view holds, read off the main thread.
    StripLoaded {
        win: WindowId,
        dir: PathBuf,
        entries: Vec<FileEntry>,
    },
    /// A folder chosen in the Columns view stayed chosen long enough to be
    /// read.
    StripNextDue(WindowId, PathBuf),

    // Selection and activation
    ItemClick(WindowId, usize, usize, Modifiers),
    BandSelect(WindowId, usize, BandPick),
    /// The edge of the list's column with this key dragged, the width it
    /// was drawn at, the delta width, and whether the drag ended.
    ColumnResize(WindowId, usize, &'static str, f32, f32, bool),
    Step(WindowId, usize, usize, Modifiers),
    /// Ctrl+Space: the file the keys came to chosen or let go of.
    ToggleCursor(WindowId),
    TypeToSearch(WindowId, String),
    /// Another program's copy took the place of the files cut.
    ClipboardFilesLost,
    ItemActivate(WindowId, usize, usize),
    SelectAll(WindowId),
    InvertSelection(WindowId),
    ClearSelection(WindowId),
    EnterSelectionMode(WindowId),
    ExitSelectionMode(WindowId),
    ToggleSelectionMode(WindowId),
    OpenSelected(WindowId),

    // Context menus
    /// A file's menu at a place, opened by a finger held long or not.
    OpenItemMenu(WindowId, usize, usize, (f32, f32), bool),
    OpenBgMenu(WindowId, usize, (f32, f32)),
    OpenStripMenu(Box<StripMenuTarget>),
    OpenSidebarPlaceMenu(Box<SidebarMenuTarget>),
    OpenSidebarEmptyMenu(WindowId, (f32, f32)),
    OpenComputerTileMenu(WindowId, Box<DiskDevice>, bool, (f32, f32)),
    EditLeftOut(WindowId, bool),
    DismissMenu(WindowId),

    // File actions
    CopySelected(WindowId),
    CutSelected(WindowId),
    Paste(WindowId),
    PasteInto(WindowId, PathBuf),
    PasteLinks(WindowId),
    ClipboardFilesReady(WindowId, Pasting, Option<meridian_toolkit::ClipboardFiles>),
    PropertiesDiskReady(WindowId, PathBuf, Option<crate::disks::DiskFacts>),
    /// The disk tool, opened on a block device.
    OpenInDisks(String),
    /// The picture on the clipboard, read to be saved into the folder.
    ClipboardImageReady(WindowId, PathBuf, Option<meridian_toolkit::ClipboardImage>),
    TransferToOtherPane(WindowId, bool),
    OpenItemLocation(WindowId, bool),
    OpenInNewTabs(WindowId),
    OpenInNewWindows(WindowId),
    RunSelected(WindowId),
    SetStarred(WindowId, Vec<PathBuf>, bool),
    OpenNewFolderWithSelection(WindowId),
    TrashSelected(WindowId),
    RestoreSelected(WindowId),
    AskDeleteSelected(WindowId),
    ConfirmDelete(WindowId),
    AskEmptyTrash(WindowId),
    ConfirmEmptyTrash(WindowId),
    CreateLink(WindowId),
    OpenTerminal(WindowId, Option<PathBuf>),
    ToggleStar(WindowId, PathBuf),
    /// The tag put on the files, or taken off them.
    TagFiles(WindowId, Vec<PathBuf>, String, bool),
    Tagged(WindowId, Box<crate::tags::Tagging>),
    SetTagColour(WindowId, String, String),
    /// A colour of the user's own picked for a tag, or for the one being made.
    OpenTagColour(WindowId, Option<String>),
    TagColourInput(WindowId, String),
    TagColourPicked(WindowId, u32),
    TagColourClosed(WindowId),
    OpenNewTag(WindowId),
    NewTagInput(WindowId, String),
    NewTagColour(WindowId, String),
    ConfirmNewTag(WindowId),
    AskRemoveTag(WindowId, String),
    ConfirmRemoveTag(WindowId),
    /// A tag's files rewritten: renamed to the second, or removed for none.
    Retagged(String, Option<String>),
    OpenRenamePlace(WindowId, NamedPlace),
    RenamePlaceInput(WindowId, String),
    ConfirmRenamePlace(WindowId),
    AddBookmark(WindowId, Location),
    RemoveBookmark(WindowId, Location),
    /// A bookmark dragged before or after another.
    MoveBookmark(Location, Location, bool),
    /// A tag dragged before or after another.
    MoveTag(String, String, bool),
    /// A sidebar bookmark or tag row lifted, moved, dropped, or refused during drag.
    DragSidebarItem(WindowId, SidebarSection, String, usize, DragPhase),
    /// A dragged sidebar row carried over a slot index in its section.
    SidebarItemOver(WindowId, SidebarSection, usize),
    /// A dragged sidebar row dropped onto a slot (or onto its own recessed slot for `None`),
    /// with an optional direct-move fallback when no live drag session was active.
    DropSidebarItem(
        WindowId,
        SidebarSection,
        Option<usize>,
        Option<Box<Message>>,
    ),
    /// Files dropped on the sidebar's room beside its rows: its folders
    /// are bookmarked.
    BookmarkFolders(WindowId, Vec<PathBuf>),
    /// The displays the desktop may be shown on.
    DesktopOutputs(Vec<DesktopOutput>),
    /// Asks the file chooser for a picture to set as a folder's icon.
    PickIcon(WindowId, PathBuf),
    /// Sets a picture as a folder's icon, or with none gives it back the
    /// icon of its type.
    SetIcon(WindowId, PathBuf, Option<PathBuf>),
    /// A folder's icon was set, or could not be.
    IconSet(WindowId, PathBuf, bool),
    /// Captions read off-thread for the desktop's special items.
    DesktopPlaceFacts(HashMap<String, crate::ui::desktop::PlaceFacts>),
    /// What the desktop's surface on this display told.
    DesktopOn(String, Box<Message>),
    /// Home, the trash or a drive opened from the desktop, by its id.
    DesktopOpenSpecial(WindowId, String),
    /// Mount a drive from the desktop (`open`: whether to open it once mounted).
    DesktopMountDevice(WindowId, Box<DiskDevice>, bool),
    /// Home, the trash or a drive on the desktop pressed, by its id.
    DesktopSpecialClick(WindowId, String, Modifiers),
    DesktopSpecialMenu(WindowId, String, (f32, f32)),
    /// Files' icons taken up by a drag, from where it came down on the
    /// surface, with the URIs carried; the menu goes and source items dim.
    DragBegan(WindowId, (f32, f32), Rc<[String]>),
    /// A file drag ended or was refused (`true` on cancel); source dimming clears.
    DragEnded(WindowId, bool),
    /// The pointer dragged over the empty desktop, drawing a band.
    DesktopBand(WindowId, DragStep),
    /// Home, the trash or a drive on the desktop dragged by the pointer.
    DesktopPlaceDrag(WindowId, String, DragStep),
    /// The desktop's places chosen, and its files with them, let go at a
    /// point of the display it was let go on.
    DesktopPlacesDropped(WindowId, (f32, f32)),
    /// An arrow struck on the desktop, as a step on the screen, Shift held
    /// to add the icon it comes to.
    DesktopStep(WindowId, (f64, f64), bool),
    /// The desktop's standalone Space Preview window was resized.
    DesktopPreviewSized(WindowId, (f32, f32)),
    /// Menu or Shift+F10 struck on the desktop.
    DesktopContextMenuKey(WindowId),
    /// Luminance of the wallpaper behind a desktop layer surface, 0..=1.
    DesktopBehind(String, f32),
    /// Configured logical size of a desktop layer surface on this output.
    DesktopSurfaceSized(String, f32, f32),
    /// Letters typed on the desktop, to jump to the name they start.
    DesktopType(WindowId, String),
    SetDesktopArrangement(WindowId, crate::enums::Arrangement),
    SetDesktopSort(WindowId, SortKey),
    ToggleDesktopSortReversed(WindowId),
    /// The desktop's icons lined up once in its sort order, to stay there.
    SortDesktopNow(WindowId),
    ExtractSelected(WindowId),
    RunDropIn(WindowId, Box<DesktopEntry>, Vec<PathBuf>),
    CreateFromTemplate(WindowId, PathBuf),
    DropFiles(Box<Dropped>),
    /// The files a drop asked about, copied, moved or linked into the folder.
    DropAs(WindowId, PathBuf, Vec<PathBuf>, DropChoice),
    Undo(WindowId),

    // Sidebar / Computer actions
    HideSidebarPlace(WindowId, String, bool),
    ToggleSidebarShowHidden(WindowId),
    HideComputerPlace(WindowId, String, bool),
    ToggleComputerShowHidden(WindowId),
    ActivateDevice(WindowId, Box<DiskDevice>),
    EjectDevice(WindowId, Box<DiskDevice>),
    ForceEjectDevice(WindowId, Box<DiskDevice>),
    LockDevice(WindowId, Box<DiskDevice>),
    ForceLockDevice(WindowId, Box<DiskDevice>),
    QueueDeviceAction(WindowId, Box<DiskDevice>, DeviceBusyAction),
    CancelTransfersAndDeviceAction(WindowId, Box<DiskDevice>, DeviceBusyAction),
    DeviceOpSlow(WindowId, String, u64, String),
    DeviceMounted(WindowId, String, Result<PathBuf, crate::disks::MountError>),
    DesktopDeviceMounted(
        WindowId,
        String,
        bool,
        Result<PathBuf, crate::disks::MountError>,
    ),
    DeviceLocked(
        WindowId,
        Box<DiskDevice>,
        bool,
        Result<(), crate::disks::UnmountError>,
    ),
    DeviceUnmounted(
        WindowId,
        Option<String>,
        Option<(String, String)>,
        Option<Box<DiskDevice>>,
        Result<UnmountOutcome, UnmountError>,
    ),
    ForceDisconnect(WindowId, String, String),
    ForgetServer(WindowId, String),
    OpenConnectServer(WindowId),
    ConnectServerAction(WindowId, crate::ui::vfs_dialogs::ConnectAction),
    VfsPromptRequested(
        WindowId,
        Box<spiral_vfs_common::PromptRequest>,
        Arc<
            std::sync::Mutex<
                Option<futures_channel::oneshot::Sender<spiral_vfs_common::PromptReply>>,
            >,
        >,
    ),
    VfsPromptAction(WindowId, crate::ui::vfs_dialogs::PromptAction),
    VfsMounted {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        target: spiral_vfs_common::RemoteUri,
        from_connect: bool,
        outcome: Result<spiral_vfs_common::MountInfo, crate::vfs::VfsError>,
    },
    VfsDiscoveredRefreshed(Vec<spiral_vfs_common::DiscoveredEntry>),
    VfsEventReceived(crate::vfs::VfsEvent),

    // Dialogs
    OpenPreferences(WindowId),
    SetPreferencesPage(WindowId, usize),
    SetPreferencesSearch(WindowId, String),
    /// The preferences opened at the page of this index.
    OpenPreferencesAt(WindowId, usize),
    OpenProperties(WindowId, Option<Box<FileEntry>>),
    OpenPropertiesForPath(WindowId, PathBuf),
    PropertiesTargetLoaded(WindowId, u64, Option<Box<FileEntry>>),
    DropMovableChecked(WindowId, u64, bool),
    ModeApplied(WindowId, PathBuf, u32, bool),
    FolderModeRefreshed(PathBuf, u32),
    ConflictFilesLoaded(JobId, Option<Box<(FileEntry, FileEntry)>>),
    ShowToast(WindowId, String),
    SetPropertiesPage(WindowId, usize),
    PropertiesSummaryReady(WindowId, u64, u64, usize),
    ToggleExecutableBit(WindowId, PathBuf),
    /// The access level of a class of the file in Properties, by its shift.
    SetAccessLevel(WindowId, u32, usize),
    OpenEnclosedAccess(WindowId),
    /// For folders or files, a class, and the level picked for it.
    SetEnclosedAccess(WindowId, bool, usize, usize),
    ConfirmEnclosedAccess(WindowId),
    DismissEnclosedAccess(WindowId),
    OpenPreview(WindowId),
    /// What the preview of the window's `generation`th file shows, once loaded.
    PreviewLoaded {
        win: WindowId,
        generation: u64,
        shown: crate::ui::preview::Shown,
    },
    /// The file before (-1) or after (1) the one previewed, folders passed over.
    PreviewStep(WindowId, isize),
    /// Load the `generation`th file previewed, once it has stayed chosen for a moment.
    PreviewSettled(WindowId, u64),
    /// Show the `generation`th file's preview, whatever has come of loading it.
    PreviewReveal(WindowId, u64),
    /// The picture at the path, which the preview of its `generation`th file shows, is
    /// read and ready to draw.
    PreviewPictureRead {
        win: WindowId,
        generation: u64,
        path: PathBuf,
    },
    PreviewOpen(WindowId),
    PreviewPage(WindowId, isize),
    /// A page of the PDF previewed drawn, for its `generation`th file.
    PreviewPageDrawn {
        win: WindowId,
        generation: u64,
        page: usize,
        drawn: Option<crate::ui::preview::RenderedPage>,
    },
    /// Zoom the picture previewed by a factor, or back to the fit with 0.
    PreviewZoom(WindowId, f32),
    PreviewZoomToggle(WindowId),
    PreviewPinch(WindowId, meridian_toolkit::Pinch),
    PreviewScroll(WindowId, meridian_toolkit::ScrollDelta),
    PreviewPan(WindowId, DragStep),
    PreviewVideo(WindowId, VideoEvent),
    PreviewVideoTick(WindowId, u64),
    OpenNewFolder(WindowId),
    NewFolderInput(WindowId, String),
    ConfirmNewFolder(WindowId),
    OpenNewFile(WindowId),
    NewFileInput(WindowId, String),
    ConfirmNewFile(WindowId),
    OpenRename(WindowId),
    RenameInput(WindowId, String),
    ConfirmRename(WindowId),
    BatchRenameMode(WindowId, usize),
    BatchRenameFind(WindowId, String),
    BatchRenameReplace(WindowId, String),
    BatchRenameAdd(WindowId, String),
    BatchRenameAtEnd(WindowId, bool),
    BatchRenamePrefix(WindowId, String),
    BatchRenameStart(WindowId, f64),
    BatchRenamePad(WindowId, f64),
    ConfirmBatchRename(WindowId),
    OpenCompress(WindowId),
    CompressName(WindowId, String),
    CompressFormat(WindowId, usize),
    ConfirmCompress(WindowId),
    OpenFolderChooser(WindowId, Choosing),
    FolderChooserOpen(WindowId, PathBuf),
    FolderChooserLoaded {
        win: WindowId,
        generation: u64,
        dir: PathBuf,
        entries: Vec<FileEntry>,
        error: Option<String>,
    },
    FolderChooserSelect(WindowId, usize),
    ConfirmFolderChooser(WindowId),
    OpenWithDialog(WindowId, Vec<PathBuf>, String),
    OpenWithSearch(WindowId, String),
    OpenWithToggleDefault(WindowId),
    OpenWithToggleAll(WindowId),
    /// An app picked in Open With, by id.
    OpenWithChoose(WindowId, String),
    OpenWithPick(WindowId, Box<DesktopEntry>),
    ConfirmTrustExecutable(WindowId, PathBuf),
    InstallAppImage(WindowId, PathBuf, bool),
    AppImageInstalled {
        win: WindowId,
        source_dir: Option<PathBuf>,
        apps_dir: PathBuf,
        result: Result<PathBuf, crate::appimage::AppImageActionError>,
        run_after: bool,
    },
    RunAppImageOnce(WindowId, PathBuf),
    AppImageRunOnceDone(WindowId, Result<(), crate::appimage::AppImageActionError>),
    AskUninstallAppImage(WindowId, PathBuf, String),
    ConfirmUninstallAppImage(WindowId),
    AppImageUninstalled {
        win: WindowId,
        apps_dir: PathBuf,
        name: String,
        result: Result<PathBuf, crate::appimage::AppImageActionError>,
    },
    OpenAppImageSettings(WindowId, PathBuf),
    AppImageSettingsLoaded {
        win: WindowId,
        path: PathBuf,
        file_name: String,
        display_name: String,
        config: crate::appimage::AppImageConfig,
        embedded_url: Option<String>,
    },
    AppImageSettingsUpdateUrl(WindowId, String),
    AppImageSettingsAssetPattern(WindowId, String),
    AppImageSettingsToggleAutoUpdate(WindowId),
    AppImageSettingsLaunchArgs(WindowId, String),
    AppImageSettingsEnvVars(WindowId, String),
    CheckAppImageUpdate(WindowId),
    AppImageUpdateChecked {
        win: WindowId,
        generation: u64,
        result: Result<crate::appimage::UpdateCheckOutcome, crate::appimage::UpdateError>,
    },
    ApplyAppImageUpdate(WindowId),
    AppImageUpdateApplied {
        win: WindowId,
        generation: u64,
        apps_dir: PathBuf,
        version: String,
        result: Result<crate::appimage::UpdateApplyOutcome, crate::appimage::UpdateError>,
    },
    SaveAppImageSettings(WindowId),
    AppImageSettingsSaved(WindowId, Result<(), crate::appimage::AppImageActionError>),
    AppImageAutoUpdated(String, String),
    UnlockPassphrase(WindowId, Secret),
    ConfirmUnlock(WindowId),
    OpenSelectPattern(WindowId),
    SelectPatternInput(WindowId, String),
    ConfirmSelectPattern(WindowId),
    PauseJob(JobId),
    ResumeJob(JobId),
    CancelJob(JobId),
    DismissDialog(WindowId),
    DismissToast(WindowId),

    // Preferences changes
    PrefSizeUnits(SizeUnits),
    PrefClickPolicy(ClickPolicy),
    PrefDateFormat(DateFormat),
    PrefFoldersFirst,
    PrefTreeView,
    PrefColumnView,
    PrefRememberView,
    PrefGuessView,
    PrefShowRoot,
    PrefShowFavorites,
    PrefShowComputer,
    PrefShowComputerSummary,
    PrefUseNetwork,
    PrefStartLocation(StartLocation),
    PrefUseTags,
    PrefThumbnails(Scope),
    PrefRecursiveSearch(Scope),
    PrefItemCounts(Scope),
    PrefThumbnailLimit(f64),
    PrefAskOnDrop,
    PrefManageAppImages,
    PrefShowDeletePerm,
    PrefShowCreateLink,
    PrefShowOpenNewTab,
    PrefShowOpenNewWindow,
    PrefShowCopyTo,
    PrefShowMoveTo,
    PrefItemMenuDropIn {
        id: String,
        enabled: bool,
        default_disabled: bool,
    },
    PrefTerminal(String),
    PrefDesktopArrangement(Arrangement),
    PrefDesktopSortKey(SortKey),
    PrefDesktopSortReversed,
    PrefDesktopAlignment(Alignment),
    PrefDesktopIconSize(f64),
    PrefDesktopIconSpacing(f64),
    PrefDesktopShowHome,
    PrefDesktopShowTrash,
    PrefDesktopShowDrives,
    PrefDesktopEveryDisplay,
    PrefDesktopMainDisplay(String),
    PrefDesktopShowCaptions,
    RevealFromProperties(WindowId, PathBuf, Option<PathBuf>),
    SettingsReloaded,

    // The question a file operation asks
    QuestionName(Option<String>),
    QuestionApplyAll,
    QuestionPassword(Secret),
    Answer(Reply),
    ForgetFinishedJobs,
    Redo(WindowId),
    ShowFiles(WindowId, PathBuf, Vec<PathBuf>),

    // Background job and D-Bus streams
    JobEventReceived(Arc<std::sync::Mutex<Option<JobEvent>>>),
    TransferEvent(TransferEvent),
    TransfersFlushed,
    ConnectDevicesChanged(Vec<ConnectDevice>),
    SendToDevice {
        win: WindowId,
        device_id: String,
        device_name: String,
        paths: Vec<PathBuf>,
    },
    ConnectSendFinished {
        win: WindowId,
        device_name: String,
        result: Result<String, SendFilesError>,
    },
    NotificationAction(meridian_toolkit::notifications::NotificationAction),
    BackgroundNotifyDone,
    FileManager1(FileManager1Request),
    FileManager1PropertiesLoaded {
        entries: Vec<FileEntry>,
    },
    /// Request a UI redraw when an off-thread icon raster or theme change completes.
    Redraw,
    Noop,
}
