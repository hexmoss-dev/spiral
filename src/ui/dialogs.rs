//! Dialogs (Preferences, Properties, Space Preview, Rename, Batch Rename, Compress,
//! Folder Chooser, Open With, Unlock, Conflict, Jobs) and context menus.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::tr;
use meridian_desktop::DesktopEntry;
use meridian_style::DIM;
use meridian_toolkit::{
    Align, Answer, Axis, Font, Insets, MenuItem, Paint, Role, Section, Spring, Steps, View, Widget,
    WidgetAccess, WidgetInput, WidgetLayout, WidgetLook, WidgetMotion, alert, button, card_list,
    color_chooser, column, combo_row, desktop_icon, dialog, empty, entry, entry_row, form_dialog,
    grid, icon, icon_button, label, level_bar, list_row, menu, menu_at, overlay, paint, parse_hex,
    password_entry, row, scrim, scroll, search_entry, section, sections, settings_dialog, spin_row,
    spinner, stack, switch_row, themed_icon, view_switcher,
};

use crate::disks::DiskDevice;
use crate::enums::{
    Alignment, Arrangement, ClickPolicy, DateFormat, Scope, SizeUnits, SortKey, StartLocation,
};
use crate::file_utils::FileEntry;
use crate::location::Location;
use crate::naming::{self, Verdict};
use crate::tags;
use crate::ui::jobs::{self, Asking};
use crate::ui::state::{
    Choosing, ContextMenu, DeviceBusyAction, DiskPage, DropChoice, Message, NamedPlace,
    ToastAction, ToastNotice, WindowDialog, WindowId, WindowKind, WindowState,
};

fn dlg_insets() -> Insets {
    Insets {
        top: 0.0,
        right: 20.0,
        bottom: 16.0,
        left: 20.0,
    }
}

/// How tall the list of apps to open files with is.
const APP_LIST_HEIGHT: f32 = 300.0;

fn verdict_info(v: Verdict) -> (bool, Option<(String, bool)>) {
    match v {
        Verdict::Ok => (true, None),
        Verdict::Warning(w) => (true, Some((w, false))),
        Verdict::Error(e) => (false, (!e.is_empty()).then_some((e, true))),
    }
}

fn verdict_note((text, is_error): (String, bool)) -> View<Message> {
    let lbl = label(text).font(Font::SMALL);
    if is_error {
        lbl.color(paint::ERROR_TEXT).into()
    } else {
        lbl.opacity(DIM).into()
    }
}

/// Build the overlay layers (context menu, modal dialog, a job's question, toast) for `win`.
pub fn overlays(
    win: &WindowState,
    asking: Option<&Asking>,
    devices: &[DiskDevice],
    trash_full: bool,
    clock_24h: bool,
) -> Vec<View<Message>> {
    let mut out = Vec::new();
    let win_id = win.id;

    if let Some(menu_state) = &win.context_menu {
        out.push(build_context_menu(win, menu_state, devices, trash_full));
    }

    // A preview waits a moment for its file before it shows.
    let waiting = matches!(&win.dialog, Some(WindowDialog::Preview(p)) if !p.revealed);
    if let Some(dlg) = win.dialog.as_ref().filter(|_| !waiting) {
        let bundles_scrim = matches!(
            dlg,
            WindowDialog::NewTag {
                custom: Some(_),
                ..
            } | WindowDialog::TagColour { .. }
        );
        if !bundles_scrim {
            out.push(scrim(Some(Message::DismissDialog(win_id))).key("dlg-scrim"));
        }
        out.push(build_dialog(win, dlg, win.window_size, clock_24h).key("dlg-sheet"));
        if let WindowDialog::Properties {
            entry,
            enclosed: Some(picked),
            ..
        } = dlg
        {
            out.push(scrim(Some(Message::DismissEnclosedAccess(win_id))).key("enclosed-scrim"));
            out.push(enclosed_access(win_id, entry, *picked).key("enclosed-sheet"));
        }
    }

    if let Some(asking) = asking {
        out.push(scrim(None).key("question-scrim"));
        out.push(jobs::question_view(asking, clock_24h).key(("question", asking.id.0)));
    }

    if let Some(notice) = &win.toast {
        out.push(toast_view(win_id, notice));
    }

    out
}

/// A standalone dialog or alert window opened from the desktop.
pub struct DesktopCard {
    pub tag: &'static str,
    pub title: String,
    pub view: View<Message>,
    pub size: (u32, u32),
    pub min_size: (u32, u32),
}

fn dialog_tag(dlg: &WindowDialog) -> &'static str {
    match dlg {
        WindowDialog::TabOverview => "tab-overview",
        WindowDialog::Preferences { .. } => "preferences",
        WindowDialog::Properties { .. } | WindowDialog::MultiProperties { .. } => "properties",
        WindowDialog::Preview(_) => "preview",
        WindowDialog::NewFolder { .. } => "new-folder",
        WindowDialog::NewFile { .. } => "new-file",
        WindowDialog::Rename { .. } | WindowDialog::RenamePlace { .. } => "rename",
        WindowDialog::BatchRename { .. } => "batch-rename",
        WindowDialog::Compress { .. } => "compress",
        WindowDialog::FolderChooser { .. } => "folder-chooser",
        WindowDialog::ConfirmDelete { .. }
        | WindowDialog::ConfirmEmptyTrash
        | WindowDialog::TrustExecutable { .. }
        | WindowDialog::RemoveTag { .. } => "confirm",
        WindowDialog::OpenWith { .. } => "open-with",
        WindowDialog::UnlockDevice { .. } => "unlock",
        WindowDialog::DeviceBusy { .. } => "device-busy",
        WindowDialog::DeviceTransfers { .. } => "device-transfers",
        WindowDialog::VisibleColumns => "visible-columns",
        WindowDialog::Captions => "captions",
        WindowDialog::SelectPattern { .. } => "select-pattern",
        WindowDialog::NewTag { .. } | WindowDialog::TagColour { .. } => "tag",
        WindowDialog::ConnectServer(_) => "connect-server",
        WindowDialog::VfsPrompt(_) => "vfs-prompt",
    }
}

fn dialog_title(dlg: &WindowDialog) -> String {
    match dlg {
        WindowDialog::TabOverview => tr!("all-tabs"),
        WindowDialog::Preferences { .. } => tr!("preferences"),
        WindowDialog::Properties { .. } | WindowDialog::MultiProperties { .. } => tr!("properties"),
        WindowDialog::Preview(preview) => preview.entry.display_name.clone(),
        WindowDialog::NewFolder { .. } => tr!("new-folder"),
        WindowDialog::NewFile { .. } => tr!("new-file"),
        WindowDialog::Rename { .. } | WindowDialog::RenamePlace { .. } => tr!("rename"),
        WindowDialog::BatchRename { .. } => tr!("batch-rename"),
        WindowDialog::Compress { .. } => tr!("compress"),
        WindowDialog::FolderChooser { purpose, .. } => match purpose {
            Choosing::CopyTo => tr!("copy-to-folder"),
            Choosing::MoveTo => tr!("move-to-folder"),
            Choosing::ExtractTo => tr!("extract-to-folder"),
        },
        WindowDialog::ConfirmDelete { .. } => tr!("delete-permanently-2"),
        WindowDialog::ConfirmEmptyTrash => tr!("empty-trash-2"),
        WindowDialog::TrustExecutable { .. } => tr!("run-program"),
        WindowDialog::OpenWith { .. } => tr!("open-with"),
        WindowDialog::UnlockDevice { .. } => tr!("unlock-drive"),
        WindowDialog::DeviceBusy { device, .. } => {
            tr!("drive-is-in-use", name = device.name.as_str())
        }
        WindowDialog::DeviceTransfers { device, .. } => {
            tr!("drive-transfers-heading", name = device.name.as_str())
        }
        WindowDialog::VisibleColumns => tr!("visible-columns"),
        WindowDialog::Captions => tr!("captions"),
        WindowDialog::SelectPattern { .. } => tr!("select-items-matching"),
        WindowDialog::NewTag {
            custom: Some(_), ..
        }
        | WindowDialog::TagColour { .. } => tr!("tag-colour"),
        WindowDialog::NewTag { custom: None, .. } => tr!("new-tag"),
        WindowDialog::RemoveTag { name, .. } => tr!("remove-tag-name", name = name.as_str()),
        WindowDialog::ConnectServer(_) => tr!("connect-to-server"),
        WindowDialog::VfsPrompt(prompt) => prompt.title(),
    }
}

/// The desktop's context menu over its icons, its toast (shown on an overlay
/// layer above windows), and its dialogs and questions, each a card shown in a
/// window of its own.
pub fn desktop_parts(
    win: &WindowState,
    asking: Option<&Asking>,
    devices: &[DiskDevice],
    trash_full: bool,
    preview_size: Option<(f32, f32)>,
    clock_24h: bool,
) -> (Vec<View<Message>>, Option<View<Message>>, Vec<DesktopCard>) {
    let win_id = win.id;
    let mut over = Vec::new();
    if let Some(menu_state) = &win.context_menu {
        over.push(build_context_menu(win, menu_state, devices, trash_full));
    }
    let toast = win.toast.as_ref().map(|notice| toast_view(win_id, notice));
    let mut cards = Vec::new();
    let waiting = matches!(&win.dialog, Some(WindowDialog::Preview(p)) if !p.revealed);
    if let Some(dlg) = win.dialog.as_ref().filter(|_| !waiting) {
        let tag = dialog_tag(dlg);
        let title = dialog_title(dlg);
        if let WindowDialog::Preview(preview) = dlg {
            let (view, size, min_size) =
                crate::ui::preview::build_standalone(win_id, preview, preview_size);
            cards.push(DesktopCard {
                tag,
                title,
                view: view.key("dlg-sheet"),
                size,
                min_size,
            });
        } else {
            cards.push(DesktopCard {
                tag,
                title,
                view: build_dialog(win, dlg, None, clock_24h).key("dlg-sheet"),
                size: (0, 0),
                min_size: (0, 0),
            });
        }
        if let WindowDialog::Properties {
            entry,
            enclosed: Some(picked),
            ..
        } = dlg
        {
            cards.push(DesktopCard {
                tag: "enclosed-permissions",
                title: tr!("change-permissions-for-enclosed-files-2"),
                view: enclosed_access(win_id, entry, *picked).key("enclosed-sheet"),
                size: (0, 0),
                min_size: (0, 0),
            });
        }
    }
    if let Some(asking) = asking {
        cards.push(DesktopCard {
            tag: "question",
            title: jobs::question_title(asking),
            view: jobs::question_view(asking, clock_24h).key(("question", asking.id.0)),
            size: (0, 0),
            min_size: (0, 0),
        });
    }
    (over, toast, cards)
}

/// How big a tile of the tab overview is, how narrow it may get, and how
/// many go in a row at most.
const TAB_TILE: (f32, f32) = (176.0, 128.0);
const TAB_TILE_MIN_WIDTH: f32 = 140.0;
const TAB_TILES_ACROSS: usize = 4;

/// The window's tabs as tiles, the one in front marked: pressing one goes to
/// it, its button closes it, and New Tab opens another on the folder in front.
fn tab_overview(win: &WindowState, window: Option<(f32, f32)>) -> View<Message> {
    let win_id = win.id;
    let room = window.map_or(f32::MAX, |(width, _)| width - 48.0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a few tiles"
    )]
    let fit = ((room + 12.0) / (TAB_TILE_MIN_WIDTH + 12.0))
        .floor()
        .max(1.0) as usize;
    let across = fit.min(TAB_TILES_ACROSS).min(win.tabs.len().max(1));
    let tiles = win.tabs.iter().enumerate().map(|(idx, tab)| {
        let location = &tab.pane().location;
        let title = location.display_name();
        let chosen = idx == win.active_tab;
        let shown = column![
            themed_icon(
                [
                    location.tile_icon_name().to_owned(),
                    location.icon_name().to_owned()
                ],
                48.0
            )
            .align(Align::Center, Align::Center),
            label(title.clone())
                .ellipsize()
                .align(Align::Center, Align::Center),
        ]
        .spacing(12.0)
        .align(Align::Center, Align::Center)
        .margin(Insets::x(12.0));
        let shown = if chosen {
            shown.foreground(paint::ACCENT_TEXT)
        } else {
            shown
        };
        let close = icon_button("window-close-symbolic", tr!("close-tab"))
            .flat()
            .small()
            .on_press(Message::CloseTab(win_id, idx))
            .align(Align::End, Align::Start)
            .margin(Insets::all(6.0));
        let tab_tile = overlay![shown, close]
            .min_size(TAB_TILE_MIN_WIDTH, TAB_TILE.1)
            .max_width(TAB_TILE.0)
            .expand_width()
            .radius(12.0)
            .background(Paint::Foreground(if chosen { 0.12 } else { 0.05 }))
            .hover_background(paint::LIST_ROW_HOVER)
            .pressed_background(paint::LIST_ROW_PRESSED)
            .on_press(Message::SelectTab(win_id, idx))
            .accessible_name(title);
        tab_tile.cell(idx % across, idx / across, 1, 1)
    });
    let new_tab = button(tr!("new-tab"))
        .on_press(Message::NewTab(win_id, None))
        .align(Align::Center, Align::Center);
    let rows = win.tabs.len().div_ceil(across) as f32;
    let tiles_height = (rows * (TAB_TILE.1 + 12.0) - 12.0).min(440.0);
    let content = column![
        scroll(Axis::Down, grid(tiles).homogeneous().spacing(12.0))
            .min_height(tiles_height)
            .max_height(tiles_height),
        new_tab,
    ]
    .spacing(16.0)
    .margin(dlg_insets());
    dialog(tr!("all-tabs"), Message::DismissDialog(win_id), content)
        .width(across as f32 * (TAB_TILE.0 + 12.0) + 28.0)
        .no_scrim()
        .into()
}

pub(crate) fn toast_key(notice: &ToastNotice) -> (&'static str, u64, &str) {
    ("toast", notice.id, notice.message.as_str())
}

fn toast_view(win_id: WindowId, notice: &ToastNotice) -> View<Message> {
    let mut t = meridian_toolkit::toast(notice.message.clone(), Message::DismissToast(win_id))
        .timeout(std::time::Duration::from_secs(5));
    match &notice.action {
        Some(ToastAction::Undo) => t = t.action(tr!("undo"), Message::Undo(win_id)),
        Some(ToastAction::Show(folder, files)) => {
            t = t.action(
                tr!("show"),
                Message::ShowFiles(win_id, folder.clone(), files.clone()),
            );
        }
        Some(ToastAction::ForceDisconnect(mount_id, name)) => {
            t = t.action(
                tr!("force-disconnect"),
                Message::ForceDisconnect(win_id, mount_id.clone(), name.clone()),
            );
        }
        None => {}
    }
    t.key(toast_key(notice)).into()
}

/// The card of `dlg`, over a window `window` large where it is shown over one.
fn build_dialog(
    win: &WindowState,
    dlg: &WindowDialog,
    window: Option<(f32, f32)>,
    clock_24h: bool,
) -> View<Message> {
    let win_id = win.id;
    match dlg {
        WindowDialog::TabOverview => tab_overview(win, window),
        WindowDialog::Preferences {
            page,
            query,
            terminals,
            displays,
        } => build_preferences(win_id, *page, query, terminals, displays),
        WindowDialog::Properties {
            entry,
            page,
            facts,
            mode,
            dir_summary,
            disk,
            ..
        } => build_properties(
            win_id,
            entry,
            *page,
            facts.as_deref(),
            *mode,
            *dir_summary,
            disk.as_ref(),
            clock_24h,
        ),
        WindowDialog::MultiProperties {
            entries, summary, ..
        } => build_multi_properties(win_id, entries, *summary),
        WindowDialog::Preview(preview) => crate::ui::preview::build(win_id, preview, window),
        WindowDialog::NewFolder { dir, name, .. } => {
            new_folder_dialog(win_id, dir, name, &win.pane().entries)
        }
        WindowDialog::NewFile { dir, name, .. } => {
            new_file_dialog(win_id, dir, name, &win.pane().entries)
        }
        WindowDialog::Rename { entry: file, name } => {
            rename_dialog(win_id, file, name, &win.pane().entries)
        }
        WindowDialog::BatchRename {
            entries,
            mode,
            find,
            replace,
            add_text,
            at_end,
            prefix,
            start,
            pad,
        } => batch_rename_dialog(
            win_id, entries, *mode, find, replace, add_text, *at_end, prefix, *start, *pad,
        ),
        WindowDialog::Compress {
            dir,
            name,
            format_idx,
            ..
        } => compress_dialog(win_id, dir, name, *format_idx),
        WindowDialog::FolderChooser {
            purpose,
            current,
            entries,
            selected,
            loading,
            ..
        } => folder_chooser_dialog(win_id, *purpose, current, entries, *selected, *loading),
        _ => build_secondary_dialog(win_id, dlg),
    }
}

fn build_secondary_dialog(win_id: WindowId, dlg: &WindowDialog) -> View<Message> {
    match dlg {
        WindowDialog::ConfirmDelete { paths } => confirm_delete_dialog(win_id, paths),
        WindowDialog::ConfirmEmptyTrash => confirm_empty_trash_dialog(win_id),
        WindowDialog::TrustExecutable { path, name, runs } => {
            trust_executable_dialog(win_id, path, name, runs.as_deref())
        }
        WindowDialog::OpenWith {
            search,
            mime,
            apps,
            fitting,
            default,
            picked,
            show_all,
            set_default,
            ..
        } => open_with_dialog(
            win_id,
            search,
            mime,
            apps,
            fitting,
            default.as_deref(),
            picked.as_deref(),
            *show_all,
            *set_default,
        ),
        WindowDialog::UnlockDevice {
            name, passphrase, ..
        } => unlock_dialog(win_id, name, passphrase),
        WindowDialog::DeviceBusy {
            device,
            holders,
            action,
        } => device_busy_dialog(win_id, device, holders, *action),
        WindowDialog::DeviceTransfers {
            device,
            action,
            jobs,
        } => device_transfers_dialog(win_id, device, *action, jobs),
        WindowDialog::VisibleColumns => visible_columns_dialog(win_id),
        WindowDialog::Captions => captions_dialog(win_id),
        WindowDialog::SelectPattern { pattern } => select_pattern_dialog(win_id, pattern),
        WindowDialog::NewTag {
            custom: Some(text),
            color,
            ..
        } => tag_colour_chooser(win_id, color, text),
        WindowDialog::TagColour { tag, text } => {
            tag_colour_chooser(win_id, &tags::color_of(tag).unwrap_or_default(), text)
        }
        WindowDialog::NewTag {
            name,
            color,
            custom: None,
        } => new_tag_dialog(win_id, name, color),
        WindowDialog::RenamePlace { place, name } => rename_place_dialog(win_id, place, name),
        WindowDialog::RemoveTag { name, carriers } => remove_tag_dialog(win_id, name, *carriers),
        WindowDialog::ConnectServer(state) => {
            let recent = crate::vfs::saved_servers();
            crate::ui::vfs_dialogs::connect_server_dialog(state, &recent, move |action| {
                Message::ConnectServerAction(win_id, action)
            })
        }
        WindowDialog::VfsPrompt(state) => {
            crate::ui::vfs_dialogs::vfs_prompt_dialog(state, move |action| {
                Message::VfsPromptAction(win_id, action)
            })
        }
        _ => unreachable!("only secondary dialog variants route here"),
    }
}

fn confirm_delete_dialog(win_id: WindowId, paths: &[PathBuf]) -> View<Message> {
    let n = paths.len() as u32;
    let body = if n == 1 {
        let name = paths[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        tr!("name-will-be-permanently-deleted-and", name = &name)
    } else {
        tr!("count-item-will-be-permanently-deleted", count = n)
    };
    alert(tr!("delete-permanently-2"))
        .body(body)
        .answer(tr!("cancel"), Answer::Plain, Message::DismissDialog(win_id))
        .answer(
            tr!("delete"),
            Answer::Destructive,
            Message::ConfirmDelete(win_id),
        )
        .no_scrim()
        .into()
}

fn confirm_empty_trash_dialog(win_id: WindowId) -> View<Message> {
    alert(tr!("empty-trash-2"))
        .body(tr!("all-items-in-the-trash-will"))
        .answer(tr!("cancel"), Answer::Plain, Message::DismissDialog(win_id))
        .answer(
            tr!("empty-trash"),
            Answer::Destructive,
            Message::ConfirmEmptyTrash(win_id),
        )
        .no_scrim()
        .into()
}

fn trust_executable_dialog(
    win_id: WindowId,
    path: &Path,
    name: &str,
    runs: Option<&str>,
) -> View<Message> {
    alert(tr!("run-program"))
        .body(match runs {
            Some(command) => format!(
                "{}\n\n{}",
                tr!("name-is-not-marked-as-executable", name = name),
                tr!("it-runs-command", command = command)
            ),
            None => tr!("name-is-not-marked-as-executable", name = name),
        })
        .answer(tr!("cancel"), Answer::Plain, Message::DismissDialog(win_id))
        .answer(
            tr!("run"),
            Answer::Suggested,
            Message::ConfirmTrustExecutable(win_id, path.to_path_buf()),
        )
        .no_scrim()
        .into()
}

fn remove_tag_dialog(win_id: WindowId, name: &str, carriers: usize) -> View<Message> {
    alert(tr!("remove-tag-name", name = name))
        .body(if carriers == 0 {
            tr!("no-file-carries-it")
        } else {
            tr!("it-will-be-taken-off-the", count = carriers)
        })
        .answer(tr!("cancel"), Answer::Plain, Message::DismissDialog(win_id))
        .answer(
            tr!("remove"),
            Answer::Destructive,
            Message::ConfirmRemoveTag(win_id),
        )
        .no_scrim()
        .into()
}

fn name_exists_in(dir: &Path, name: &str, entries: &[FileEntry]) -> bool {
    // Avoid synchronous FUSE stat calls on the UI thread while typing in remote folders.
    if crate::disks::is_local_path(dir) {
        dir.join(name).symlink_metadata().is_ok()
    } else {
        entries.iter().any(|entry| entry.name == name)
    }
}

/// Asks for the name of a folder to make in `dir`.
fn new_folder_dialog(
    win_id: WindowId,
    dir: &Path,
    name: &str,
    entries: &[FileEntry],
) -> View<Message> {
    let (valid, note) = verdict_info(naming::validate(name, None, true, naming::name_max(dir)));
    let exists = valid && name_exists_in(dir, name.trim(), entries);
    let (valid, note) = if exists {
        (false, Some((tr!("a-folder-with-this-name-already"), true)))
    } else {
        (valid, note)
    };
    let confirm = valid.then_some(Message::ConfirmNewFolder(win_id));
    let mut field = entry(name)
        .placeholder(tr!("folder-name"))
        .on_input(move |t| Message::NewFolderInput(win_id, t))
        .autofocus();
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![entry_row(tr!("name"), field), ..note.map(verdict_note)]
        .spacing(8.0)
        .margin(dlg_insets());
    form_dialog(tr!("new-folder"), content)
        .width(400.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("create"), confirm)
        .no_scrim()
        .into()
}

/// Asks for the name of a file to make in `dir`.
fn new_file_dialog(
    win_id: WindowId,
    dir: &Path,
    name: &str,
    entries: &[FileEntry],
) -> View<Message> {
    let (valid, note) = verdict_info(naming::validate(name, None, false, naming::name_max(dir)));
    let exists = valid && name_exists_in(dir, name.trim(), entries);
    let (valid, note) = if exists {
        (false, Some((tr!("a-file-with-this-name-already"), true)))
    } else {
        (valid, note)
    };
    let confirm = valid.then_some(Message::ConfirmNewFile(win_id));
    let mut field = entry(name)
        .placeholder(tr!("file-name"))
        .select_on_focus(0..naming::split_stem_ext(name, false).0.len())
        .on_input(move |t| Message::NewFileInput(win_id, t))
        .autofocus();
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![entry_row(tr!("name"), field), ..note.map(verdict_note)]
        .spacing(8.0)
        .margin(dlg_insets());
    form_dialog(tr!("new-file"), content)
        .width(400.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("create"), confirm)
        .no_scrim()
        .into()
}

/// Asks for the name `file` is to take, `name` typed so far.
fn rename_dialog(
    win_id: WindowId,
    file: &FileEntry,
    name: &str,
    entries: &[FileEntry],
) -> View<Message> {
    let parent = file
        .path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("/"));
    let (valid, note) = verdict_info(naming::validate(
        name,
        Some(&file.name),
        file.is_dir,
        naming::name_max(parent),
    ));
    let changed = name.trim() != file.name;
    let exists = valid && changed && name_exists_in(parent, name.trim(), entries);
    let (valid, note) = if exists {
        (false, Some((tr!("an-item-with-this-name-already"), true)))
    } else {
        (valid, note)
    };
    let confirm = (valid && changed).then_some(Message::ConfirmRename(win_id));
    let mut field = entry(name)
        .select_on_focus(0..naming::split_stem_ext(name, file.is_dir).0.len())
        .on_input(move |t| Message::RenameInput(win_id, t))
        .autofocus();
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![entry_row(tr!("name"), field), ..note.map(verdict_note)]
        .spacing(8.0)
        .margin(dlg_insets());
    form_dialog(tr!("rename"), content)
        .width(420.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("rename"), confirm)
        .no_scrim()
        .into()
}

#[expect(clippy::too_many_arguments, reason = "the dialog's fields")]
fn batch_rename_controls(
    win_id: WindowId,
    mode: usize,
    find: &str,
    replace: &str,
    add_text: &str,
    at_end: bool,
    prefix: &str,
    start: u32,
    pad: usize,
) -> View<Message> {
    match mode {
        0 => column![
            entry_row(
                tr!("find"),
                entry(find)
                    .on_input(move |t| Message::BatchRenameFind(win_id, t))
                    .autofocus(),
            ),
            entry_row(
                tr!("replace"),
                entry(replace).on_input(move |t| Message::BatchRenameReplace(win_id, t)),
            ),
        ]
        .spacing(6.0)
        .into(),
        1 => column![
            entry_row(
                tr!("text"),
                entry(add_text)
                    .on_input(move |t| Message::BatchRenameAdd(win_id, t))
                    .autofocus(),
            ),
            switch_row(
                tr!("append-before-extension"),
                at_end,
                Message::BatchRenameAtEnd(win_id, !at_end),
            ),
        ]
        .spacing(6.0)
        .into(),
        _ => column![
            entry_row(
                tr!("prefix"),
                entry(prefix)
                    .on_input(move |t| Message::BatchRenamePrefix(win_id, t))
                    .autofocus(),
            ),
            spin_row(
                tr!("start-at"),
                f64::from(start),
                Steps::new(0.0, 9999.0, 1.0),
                move |v| Message::BatchRenameStart(win_id, v),
            ),
            spin_row(
                tr!("digits"),
                pad as f64,
                Steps::new(1.0, 6.0, 1.0),
                move |v| Message::BatchRenamePad(win_id, v),
            ),
        ]
        .spacing(6.0)
        .into(),
    }
}

/// Renames `entries` together, one of three ways, showing what comes of it.
#[expect(clippy::too_many_arguments, reason = "the dialog's fields")]
fn batch_rename_dialog(
    win_id: WindowId,
    entries: &[FileEntry],
    mode: usize,
    find: &str,
    replace: &str,
    add_text: &str,
    at_end: bool,
    prefix: &str,
    start: u32,
    pad: usize,
) -> View<Message> {
    let modes = vec![tr!("find-replace"), tr!("add-text"), tr!("numbering")];
    let switcher = view_switcher(modes, mode, move |m| Message::BatchRenameMode(win_id, m))
        .align(Align::Center, Align::Start);
    let controls = batch_rename_controls(
        win_id, mode, find, replace, add_text, at_end, prefix, start, pad,
    );

    let preview_pairs = compute_batch_renames(
        entries, mode, find, replace, add_text, at_end, prefix, start, pad,
    );
    let any_change = preview_pairs.iter().any(|(old, new)| old != new);
    let validation_error = validate_batch_renames(entries, &preview_pairs);
    let can_confirm = any_change && validation_error.is_none();
    let preview_rows: Vec<View<Message>> = preview_pairs
        .iter()
        .take(8)
        .map(|(old, new)| {
            row![
                label(old.clone())
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .ellipsize_in_middle()
                    .align(Align::End, Align::Center)
                    .expand_width(),
                label("→")
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .align(Align::Center, Align::Center),
                label(new.clone())
                    .font(Font::SMALL)
                    .ellipsize_in_middle()
                    .align(Align::Start, Align::Center)
                    .expand_width(),
            ]
            .spacing(8.0)
            .into()
        })
        .collect();

    let note = validation_error
        .filter(|msg| !msg.is_empty())
        .map(|msg| verdict_note((msg, true)));
    let content = column![
        switcher,
        controls,
        ..note,
        label(tr!("preview")).font(Font::SMALL).opacity(DIM),
        scroll(Axis::Down, column(preview_rows).spacing(4.0)).max_content_size(160.0),
    ]
    .spacing(12.0)
    .margin(dlg_insets());
    form_dialog(tr!("batch-rename"), content)
        .width(500.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(
            tr!("rename"),
            can_confirm.then_some(Message::ConfirmBatchRename(win_id)),
        )
        .no_scrim()
        .into()
}

/// Asks for the name and format of an archive to make.
fn compress_dialog(win_id: WindowId, dir: &Path, name: &str, format_idx: usize) -> View<Message> {
    let formats = crate::ops::archive::creatable_formats();
    let names: Vec<String> = formats.iter().map(|f| f.extension.to_owned()).collect();
    let chosen = (format_idx).min(formats.len().saturating_sub(1));
    let hint = formats.get(chosen).map(|f| f.description.clone());
    let extension = formats.get(chosen).map_or("", |f| f.extension);
    let (valid, note) = verdict_info(validate_archive_name(dir, name, extension));
    let confirm = (valid && !formats.is_empty()).then_some(Message::ConfirmCompress(win_id));
    let mut field = entry(name)
        .on_input(move |t| Message::CompressName(win_id, t))
        .autofocus();
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![
        entry_row(tr!("archive-name"), field),
        ..note.map(verdict_note),
        combo_row(tr!("format"), &names, chosen, move |i| {
            Message::CompressFormat(win_id, i)
        }),
        ..hint.map(|h| label(h).font(Font::SMALL).opacity(DIM).wrap()),
    ]
    .spacing(8.0)
    .margin(dlg_insets());
    form_dialog(tr!("compress"), content)
        .width(460.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("create"), confirm)
        .no_scrim()
        .into()
}

/// Picks the folder to copy, move or extract into, browsing from `current`.
fn folder_chooser_dialog(
    win_id: WindowId,
    purpose: Choosing,
    current: &Path,
    entries: &[FileEntry],
    selected: Option<usize>,
    loading: bool,
) -> View<Message> {
    let (title, action) = match purpose {
        Choosing::CopyTo => (tr!("copy-to-folder"), tr!("copy-here")),
        Choosing::MoveTo => (tr!("move-to-folder"), tr!("move-here")),
        Choosing::ExtractTo => (tr!("extract-to-folder"), tr!("extract-here")),
    };
    let up_btn = current.parent().map(|p| {
        let p = p.to_path_buf();
        icon_button("go-up-symbolic", tr!("up"))
            .flat()
            .small()
            .on_press(Message::FolderChooserOpen(win_id, p))
    });
    let row_h = meridian_toolkit::density_metrics().table_row;
    let dir_rows: Vec<View<Message>> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_dir)
        .map(|(i, e)| {
            let is_sel = selected == Some(i);
            let p = e.path.clone();
            let row = overlay![
                row![
                    themed_icon(e.icon_names(), 20.0),
                    label(e.display_name.clone()).ellipsize().expand_width(),
                    icon_button("go-next-symbolic", tr!("open"))
                        .flat()
                        .small()
                        .on_press(Message::FolderChooserOpen(win_id, p)),
                ]
                .spacing(8.0)
                .margin(Insets::x(10.0))
            ]
            .min_size(0.0, row_h)
            .radius(8.0)
            .selected(is_sel);
            crate::ui::views::washed_tile(row, is_sel)
                .on_press(Message::FolderChooserSelect(win_id, i))
                .key(e.path.clone())
                .into()
        })
        .collect();
    let body: View<Message> = if loading {
        overlay![spinner().align(Align::Center, Align::Center)]
            .min_size(0.0, 120.0)
            .into()
    } else {
        scroll(Axis::Down, column(dir_rows).spacing(2.0))
            .max_content_size(300.0)
            .into()
    };
    let content = column![
        row![
            ..up_btn,
            label(current.display().to_string())
                .font(Font::SMALL)
                .opacity(DIM)
                .ellipsize_in_middle()
                .expand_width(),
        ]
        .spacing(6.0),
        body,
    ]
    .spacing(10.0)
    .margin(dlg_insets());
    form_dialog(title, content)
        .width(460.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(action, Some(Message::ConfirmFolderChooser(win_id)))
        .no_scrim()
        .into()
}

/// Picks the app to open files of `mime` with.
#[expect(clippy::too_many_arguments, reason = "the dialog's fields")]
fn open_with_dialog(
    win_id: WindowId,
    search: &str,
    mime: &str,
    apps: &[DesktopEntry],
    fitting: &[String],
    default: Option<&str>,
    picked: Option<&str>,
    show_all: bool,
    set_default: bool,
) -> View<Message> {
    let needle = search.trim().to_lowercase();
    let shown: Vec<&DesktopEntry> = apps
        .iter()
        .filter(|a| show_all || fitting.iter().any(|id| id == a.id()))
        .filter(|a| needle.is_empty() || a.name().to_lowercase().contains(&needle))
        .collect();
    // What is picked, or the first app while that is filtered out, so
    // that Open always opens the app marked.
    let chosen = picked
        .and_then(|id| shown.iter().find(|a| a.id() == id))
        .or(shown.first())
        .copied();
    let open = chosen.map(|app| Message::OpenWithPick(win_id, Box::new(app.clone())));
    let rows: Vec<View<Message>> = shown
        .iter()
        .map(|app| {
            let ic: View<Message> = app.icon().map_or_else(
                || themed_icon(["application-x-executable".to_owned()], 32.0).into(),
                |ic| desktop_icon(&ic, 32.0),
            );
            let is_chosen = chosen.is_some_and(|c| c.id() == app.id());
            let mut line = list_row(app.name()).prefix(ic);
            if default == Some(app.id()) {
                line = line.suffix(
                    label(tr!("default"))
                        .font(Font::SMALL)
                        .opacity(if is_chosen { 0.9 } else { DIM }),
                );
            }
            line.list_item(is_chosen)
                .on_press(Message::OpenWithChoose(win_id, app.id().to_owned()))
                .key(app.id().to_owned())
                .into()
        })
        .collect();
    // As tall whatever the filter leaves, so the dialog keeps its size.
    let list: View<Message> = if rows.is_empty() {
        label(tr!("no-applications-found"))
            .opacity(DIM)
            .align(Align::Center, Align::Center)
            .into()
    } else {
        card_list(rows)
            .animated()
            .scrolled(APP_LIST_HEIGHT)
            .align(Align::Fill, Align::Start)
            .into()
    };
    let list = overlay![list].min_size(0.0, APP_LIST_HEIGHT);
    let content = column![
        search_entry(search, tr!("filter-applications"), move |t| {
            Message::OpenWithSearch(win_id, t)
        })
        .autofocus()
        .key("open-with-search"),
        list,
        section(String::new()).rows([
            View::from(
                switch_row(
                    tr!("show-all-applications"),
                    show_all,
                    Message::OpenWithToggleAll(win_id),
                )
                .enabled(!fitting.is_empty()),
            ),
            View::from(
                switch_row(
                    tr!("always-use-for-this-file-type"),
                    set_default,
                    Message::OpenWithToggleDefault(win_id),
                )
                .enabled(!mime.is_empty()),
            ),
        ]),
    ]
    .spacing(12.0)
    .margin(dlg_insets());
    let content = match open.clone() {
        Some(open) => content.shortcut("Return", open),
        None => content,
    };
    form_dialog(tr!("open-with"), content)
        .width(440.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("open"), open)
        .no_scrim()
        .into()
}

/// Asks for the passphrase of an encrypted drive `name`.
pub(crate) fn unlock_drive_dialog<M: Clone + 'static>(
    name: &str,
    passphrase: &meridian_toolkit::Secret,
    on_input: impl Fn(meridian_toolkit::Secret) -> M + 'static,
    on_cancel: M,
    on_confirm: M,
) -> View<M> {
    let confirm = (!passphrase.is_empty()).then_some(on_confirm);
    let mut field = password_entry(passphrase)
        .revealable()
        .on_password_input(on_input)
        .autofocus();
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![
        label(tr!("enter-the-passphrase-to-unlock-name", name = name))
            .wrap()
            .opacity(DIM),
        entry_row(tr!("passphrase"), field),
    ]
    .spacing(10.0)
    .margin(dlg_insets());
    form_dialog(tr!("unlock-drive"), content)
        .width(420.0)
        .cancel(tr!("cancel"), on_cancel)
        .confirm(tr!("unlock"), confirm)
        .no_scrim()
        .into()
}

/// Asks for the passphrase of the drive `name`.
fn unlock_dialog(
    win_id: WindowId,
    name: &str,
    passphrase: &meridian_toolkit::Secret,
) -> View<Message> {
    unlock_drive_dialog(
        name,
        passphrase,
        move |s| Message::UnlockPassphrase(win_id, s),
        Message::DismissDialog(win_id),
        Message::ConfirmUnlock(win_id),
    )
}

fn device_busy_dialog(
    win_id: WindowId,
    device: &DiskDevice,
    holders: &[String],
    action: DeviceBusyAction,
) -> View<Message> {
    let body = if holders.is_empty() {
        tr!("drive-busy-generic")
    } else {
        format!("{}\n{}", tr!("drive-busy-apps"), holders.join("\n"))
    };
    let (retry_msg, force_label, force_msg) = match action {
        DeviceBusyAction::Eject => (
            Message::EjectDevice(win_id, Box::new(device.clone())),
            tr!("force-eject"),
            Message::ForceEjectDevice(win_id, Box::new(device.clone())),
        ),
        DeviceBusyAction::Lock => (
            Message::LockDevice(win_id, Box::new(device.clone())),
            tr!("force-lock"),
            Message::ForceLockDevice(win_id, Box::new(device.clone())),
        ),
    };
    alert(tr!("drive-is-in-use", name = device.name.as_str()))
        .body(body)
        .answer(tr!("cancel"), Answer::Plain, Message::DismissDialog(win_id))
        .answer(tr!("retry"), Answer::Plain, retry_msg)
        .answer(force_label, Answer::Destructive, force_msg)
        .no_scrim()
        .into()
}

fn device_transfers_dialog(
    win_id: WindowId,
    device: &DiskDevice,
    action: DeviceBusyAction,
    jobs: &[(crate::ops::JobId, String, bool)],
) -> View<Message> {
    let lines: Vec<String> = jobs
        .iter()
        .map(|(_, desc, paused)| {
            if *paused {
                format!("{desc} · {}", tr!("paused"))
            } else {
                desc.clone()
            }
        })
        .collect();
    let any_paused = jobs.iter().any(|(_, _, paused)| *paused);
    let mut body = format!("{}\n{}", tr!("drive-transfers-body"), lines.join("\n"));
    if any_paused {
        body.push_str("\n\n");
        body.push_str(&tr!("drive-transfers-paused-warning"));
    }
    let (cancel_label, queue_label) = match action {
        DeviceBusyAction::Eject => (
            tr!("cancel-transfers-and-eject"),
            tr!("eject-when-finished"),
        ),
        DeviceBusyAction::Lock => (tr!("cancel-transfers-and-lock"), tr!("lock-when-finished")),
    };
    alert(tr!("drive-transfers-heading", name = device.name.as_str()))
        .body(body)
        .answer(
            tr!("keep-copying"),
            Answer::Plain,
            Message::DismissDialog(win_id),
        )
        .answer(
            cancel_label,
            Answer::Destructive,
            Message::CancelTransfersAndDeviceAction(win_id, Box::new(device.clone()), action),
        )
        .answer(
            queue_label,
            Answer::Suggested,
            Message::QueueDeviceAction(win_id, Box::new(device.clone()), action),
        )
        .no_scrim()
        .into()
}

/// Switches the list's optional columns on and off.
fn visible_columns_dialog(win_id: WindowId) -> View<Message> {
    let shown = crate::prefs::views().visible_columns;
    let columns = crate::file_utils::optional_columns()
        .into_iter()
        .chain([("star", tr!("star"))])
        .map(|(key, title)| {
            let on = shown.iter().any(|shown| shown == key);
            View::from(switch_row(title, on, Message::ToggleColumn(key)))
        });
    dialog(
        tr!("visible-columns"),
        Message::DismissDialog(win_id),
        sections([section(String::new()).rows(columns)]).margin(dlg_insets()),
    )
    .width(360.0)
    .no_scrim()
    .into()
}

/// Picks what the lines under file names tell.
fn captions_dialog(win_id: WindowId) -> View<Message> {
    let captions = crate::prefs::views().captions;
    let kinds = crate::file_utils::caption_kinds();
    let titles: Vec<String> = kinds.iter().map(|(_, title)| title.clone()).collect();
    let keys: Vec<&'static str> = kinds.iter().map(|(key, _)| *key).collect();
    let lines = [tr!("first"), tr!("second"), tr!("third")]
        .into_iter()
        .enumerate()
        .map(|(line, title)| {
            let current = captions.get(line).map_or("none", String::as_str);
            let chosen = keys.iter().position(|key| *key == current).unwrap_or(0);
            let keys = keys.clone();
            View::from(combo_row(title, &titles, chosen, move |at| {
                Message::SetCaption(line, keys[at])
            }))
        });
    let content = column![
        label(tr!("captions-are-shown-under-file-names"))
            .wrap()
            .opacity(DIM),
        sections([section(String::new()).rows(lines)]),
    ]
    .spacing(10.0)
    .margin(dlg_insets());
    dialog(tr!("captions"), Message::DismissDialog(win_id), content)
        .width(360.0)
        .no_scrim()
        .into()
}

/// Asks for a pattern to choose the files matching it.
fn select_pattern_dialog(win_id: WindowId, pattern: &str) -> View<Message> {
    let confirm = (!pattern.trim().is_empty()).then_some(Message::ConfirmSelectPattern(win_id));
    let mut field = entry(pattern)
        .placeholder("*.png")
        .on_input(move |t| Message::SelectPatternInput(win_id, t))
        .autofocus();
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![entry_row(tr!("pattern"), field)]
        .spacing(8.0)
        .margin(dlg_insets());
    form_dialog(tr!("select-items-matching"), content)
        .width(400.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("select"), confirm)
        .no_scrim()
        .into()
}

/// Asks for the name and colour of a tag to add.
fn new_tag_dialog(win_id: WindowId, name: &str, color: &str) -> View<Message> {
    let valid = tags::valid_name(name) && !tags::exists(name.trim()) && !color.is_empty();
    let confirm = valid.then_some(Message::ConfirmNewTag(win_id));
    let mut field = entry(name)
        .on_input(move |t| Message::NewTagInput(win_id, t))
        .autofocus();
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![
        entry_row(tr!("name"), field),
        tag_colours(
            color,
            move |color| Message::NewTagColour(win_id, color),
            Message::OpenTagColour(win_id, None),
        ),
    ]
    .spacing(16.0)
    .margin(dlg_insets());
    form_dialog(tr!("new-tag"), content)
        .width(400.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("add"), confirm)
        .no_scrim()
        .into()
}

/// Asks for the name a tag or bookmark is to take.
fn rename_place_dialog(win_id: WindowId, place: &NamedPlace, name: &str) -> View<Message> {
    let (valid, folder) = match place {
        NamedPlace::Tag(old) => (
            tags::valid_name(name) && (name.trim() == old || !tags::exists(name.trim())),
            None,
        ),
        NamedPlace::Bookmark(location) => (true, Some(location.display_name())),
    };
    let confirm = valid.then_some(Message::ConfirmRenamePlace(win_id));
    let mut field = entry(name)
        .on_input(move |t| Message::RenamePlaceInput(win_id, t))
        .autofocus();
    if let Some(folder) = folder {
        field = field.placeholder(folder);
    }
    if let Some(m) = confirm.clone() {
        field = field.on_submit(m);
    }
    let content = column![entry_row(tr!("name"), field)]
        .spacing(8.0)
        .margin(dlg_insets());
    form_dialog(tr!("rename"), content)
        .width(420.0)
        .cancel(tr!("cancel"), Message::DismissDialog(win_id))
        .confirm(tr!("rename"), confirm)
        .no_scrim()
        .into()
}

/// How wide a dot picking a tag's colour is.
const TAG_DOT: f32 = 26.0;

/// The colours a tag can have as a row of dots, `chosen` ticked, then a dot for a colour of
/// the user's own, which tells `custom`.
fn tag_colours(chosen: &str, pick: impl Fn(String) -> Message, custom: Message) -> View<Message> {
    let mut dots: Vec<View<Message>> = tags::COLORS
        .iter()
        .map(|&color| {
            let fill = empty().background(tags::rgba(color));
            colour_dot(
                fill,
                color,
                chosen == color,
                tags::color_name(color),
                pick(color.to_owned()),
            )
            .key(color)
        })
        .collect();
    let fill: View<Message> = if tags::is_custom(chosen) {
        empty().background(tags::rgba(chosen))
    } else {
        let quarter = |color: u32| {
            empty()
                .background(meridian_toolkit::color_of(color))
                .expand()
        };
        column![
            row![quarter(0x00e0_1b24), quarter(0x00f6_d32d)].expand(),
            row![quarter(0x0035_84e4), quarter(0x0033_d17a)].expand(),
        ]
        .into()
    };
    dots.push(
        colour_dot(
            fill,
            chosen,
            tags::is_custom(chosen),
            tr!("custom-2"),
            custom,
        )
        .key("custom"),
    );
    row(dots)
        .spacing(6.0)
        .align(Align::Center, Align::Center)
        .into()
}

fn linear_srgb_channel(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn tag_tick_foreground(rgba: [f32; 4]) -> [f32; 4] {
    let luminance = 0.2126 * linear_srgb_channel(rgba[0])
        + 0.7152 * linear_srgb_channel(rgba[1])
        + 0.0722 * linear_srgb_channel(rgba[2]);
    if 1.05 / (luminance + 0.05) >= 3.0 {
        [1.0, 1.0, 1.0, 1.0]
    } else {
        [0.0, 0.0, 0.0, 0.8]
    }
}

/// A dot of `fill`, `color` the color it shows, ticked while `picked`.
fn colour_dot(
    fill: View<Message>,
    color: &str,
    picked: bool,
    name: String,
    pressed: Message,
) -> View<Message> {
    let tick = picked.then(|| {
        icon("object-select-symbolic", 14.0)
            .foreground(tag_tick_foreground(tags::rgba(color)))
            .align(Align::Center, Align::Center)
    });
    overlay![fill.expand(), ..tick]
        .min_size(TAG_DOT, TAG_DOT)
        .radius(meridian_style::control_radius(TAG_DOT))
        .clip()
        .border(1.0, Paint::Foreground(0.15))
        .tooltip(name.clone())
        .accessible_name(name)
        .role(Role::RadioButton)
        .toggled(picked)
        .press_scale()
        .on_press(pressed)
        .into()
}

/// The colour dialog for a tag whose colour is `current`, `text` typed in it.
fn tag_colour_chooser(win_id: WindowId, current: &str, text: &str) -> View<Message> {
    color_chooser(
        tr!("tag-colour"),
        tags::is_custom(current)
            .then(|| parse_hex(current))
            .flatten(),
        text,
        move |t| Message::TagColourInput(win_id, t),
        move |c| Message::TagColourPicked(win_id, c),
        Message::TagColourClosed(win_id),
    )
}

/// The Desktop page among the preferences' pages.
const DESKTOP_PREFERENCES: usize = 3;

fn preferences_views_sections(
    general: &crate::prefs::General,
    views: &crate::prefs::Views,
) -> [Section<Message>; 2] {
    [
        section(tr!("display")).rows([
            View::from(switch_row(
                tr!("sort-folders-before-files"),
                general.folders_first,
                Message::PrefFoldersFirst,
            )),
            View::from(switch_row(
                tr!("expandable-folders-in-list-view"),
                views.use_tree_view,
                Message::PrefTreeView,
            )),
            View::from(switch_row(
                tr!("column-view"),
                views.use_column_view,
                Message::PrefColumnView,
            )),
            View::from(switch_row(
                tr!("remember-view-per-folder"),
                views.remember_view,
                Message::PrefRememberView,
            )),
            View::from(switch_row(
                tr!("open-media-folders-in-grid-view"),
                views.guess_view,
                Message::PrefGuessView,
            )),
        ]),
        section(tr!("formatting")).rows([
            View::from(combo_row(
                tr!("file-sizes"),
                &[tr!("decimal-1000"), tr!("binary-1024")],
                usize::from(general.size_units == SizeUnits::Binary),
                |i| {
                    Message::PrefSizeUnits(if i == 1 {
                        SizeUnits::Binary
                    } else {
                        SizeUnits::Decimal
                    })
                },
            )),
            View::from(combo_row(
                tr!("dates"),
                &[tr!("relative"), tr!("full")],
                usize::from(general.date_format == DateFormat::Full),
                |i| {
                    Message::PrefDateFormat(if i == 1 {
                        DateFormat::Full
                    } else {
                        DateFormat::Relative
                    })
                },
            )),
        ]),
    ]
}

fn preferences_sidebar_sections(views: &crate::prefs::Views) -> [Section<Message>; 1] {
    [section(tr!("sidebar")).rows([
        View::from(switch_row(
            tr!("show-file-system"),
            views.show_root,
            Message::PrefShowRoot,
        )),
        View::from(switch_row(
            tr!("show-favorites"),
            views.show_favorites,
            Message::PrefShowFavorites,
        )),
        View::from(switch_row(
            tr!("show-computer-page"),
            views.show_computer,
            Message::PrefShowComputer,
        )),
        View::from(switch_row(
            tr!("computer-system-summary"),
            views.show_computer_summary,
            Message::PrefShowComputerSummary,
        )),
        View::from(combo_row(
            tr!("start-new-windows-at"),
            &[tr!("home"), tr!("computer")],
            usize::from(views.start_location == StartLocation::Computer),
            |i| {
                Message::PrefStartLocation(if i == 1 {
                    StartLocation::Computer
                } else {
                    StartLocation::Home
                })
            },
        )),
        View::from(switch_row(
            tr!("network"),
            views.use_network,
            Message::PrefUseNetwork,
        )),
        View::from(switch_row(
            tr!("colour-tags"),
            views.use_tags,
            Message::PrefUseTags,
        )),
    ])]
}

fn preferences_context_menu_section(general: &crate::prefs::General) -> Section<Message> {
    section(tr!("context-menu")).rows([
        View::from(switch_row(
            tr!("delete-permanently"),
            general.show_delete_permanently,
            Message::PrefShowDeletePerm,
        )),
        View::from(switch_row(
            tr!("create-link"),
            general.show_create_link,
            Message::PrefShowCreateLink,
        )),
        View::from(switch_row(
            tr!("open-in-new-tab"),
            general.show_open_new_tab,
            Message::PrefShowOpenNewTab,
        )),
        View::from(switch_row(
            tr!("open-in-new-window"),
            general.show_open_new_window,
            Message::PrefShowOpenNewWindow,
        )),
        View::from(switch_row(
            tr!("copy-to"),
            general.show_copy_to,
            Message::PrefShowCopyTo,
        )),
        View::from(switch_row(
            tr!("move-to"),
            general.show_move_to,
            Message::PrefShowMoveTo,
        )),
    ])
}

fn preferences_behaviour_sections(
    general: &crate::prefs::General,
    terminals: &[(String, String)],
) -> [Section<Message>; 3] {
    let scope_labels = vec![tr!("local-files-only"), tr!("always"), tr!("never")];
    let scope_idx = |s: Scope| match s {
        Scope::Local => 0,
        Scope::Always => 1,
        Scope::Never => 2,
    };
    let idx_scope = |i: usize| match i {
        1 => Scope::Always,
        2 => Scope::Never,
        _ => Scope::Local,
    };

    let mut term_labels = vec![tr!("automatic")];
    let mut term_ids = vec![String::new()];
    for (id, name) in terminals {
        term_labels.push(name.clone());
        term_ids.push(id.clone());
    }
    if !general.terminal.is_empty() && !term_ids.contains(&general.terminal) {
        term_labels.push(general.terminal.clone());
        term_ids.push(general.terminal.clone());
    }
    let selected_term = term_ids
        .iter()
        .position(|id| id == &general.terminal)
        .unwrap_or(0);

    [
        section(tr!("interaction")).rows([
            View::from(combo_row(
                tr!("open-items-with"),
                &[tr!("double-click"), tr!("single-click")],
                usize::from(general.click_policy == ClickPolicy::Single),
                |i| {
                    Message::PrefClickPolicy(if i == 1 {
                        ClickPolicy::Single
                    } else {
                        ClickPolicy::Double
                    })
                },
            )),
            View::from(switch_row(
                tr!("ask-on-drag-and-drop"),
                general.ask_on_drop,
                Message::PrefAskOnDrop,
            )),
            View::from(combo_row(
                tr!("terminal"),
                &term_labels,
                selected_term,
                move |i| {
                    let chosen = term_ids.get(i).cloned().unwrap_or_default();
                    Message::PrefTerminal(chosen)
                },
            )),
        ]),
        section(tr!("performance")).rows([
            View::from(combo_row(
                tr!("thumbnails"),
                &scope_labels,
                scope_idx(general.thumbnails),
                move |i| Message::PrefThumbnails(idx_scope(i)),
            )),
            View::from(spin_row(
                tr!("maximum-thumbnail-size-mb"),
                f64::from(general.thumbnail_limit),
                Steps::new(1.0, 500.0, 5.0),
                Message::PrefThumbnailLimit,
            )),
            View::from(combo_row(
                tr!("count-items-in-folders"),
                &scope_labels,
                scope_idx(general.item_counts),
                move |i| Message::PrefItemCounts(idx_scope(i)),
            )),
            View::from(combo_row(
                tr!("search-in-subfolders"),
                &scope_labels,
                scope_idx(general.recursive_search),
                move |i| Message::PrefRecursiveSearch(idx_scope(i)),
            )),
        ]),
        preferences_context_menu_section(general),
    ]
}

fn preferences_desktop_items_section(
    desk: &crate::prefs::DesktopPrefs,
    displays: &[String],
) -> Section<Message> {
    let mut display_labels = vec![tr!("automatic")];
    let mut display_keys = vec![String::new()];
    for key in displays {
        display_labels.push(key.clone());
        display_keys.push(key.clone());
    }
    let display_idx = display_keys
        .iter()
        .position(|k| k == &desk.main_display)
        .unwrap_or(0);

    section(tr!("items")).rows([
        View::from(switch_row(
            tr!("home-folder"),
            desk.show_home,
            Message::PrefDesktopShowHome,
        )),
        View::from(switch_row(
            tr!("trash"),
            desk.show_trash,
            Message::PrefDesktopShowTrash,
        )),
        View::from(switch_row(
            tr!("mounted-drives"),
            desk.show_drives,
            Message::PrefDesktopShowDrives,
        )),
        View::from(switch_row(
            tr!("show-on-every-display"),
            desk.every_display,
            Message::PrefDesktopEveryDisplay,
        )),
        View::from(combo_row(
            tr!("main-display"),
            &display_labels,
            display_idx,
            move |i| {
                let chosen = display_keys.get(i).cloned().unwrap_or_default();
                Message::PrefDesktopMainDisplay(chosen)
            },
        )),
    ])
}

fn preferences_desktop_sections(
    desk: &crate::prefs::DesktopPrefs,
    displays: &[String],
) -> [Section<Message>; 2] {
    let sort_idx = match desk.sort_key {
        SortKey::Size => 1,
        SortKey::Type => 2,
        SortKey::Modified => 3,
        _ => 0,
    };

    [
        section(tr!("layout")).rows([
            View::from(combo_row(
                tr!("arrangement"),
                &[tr!("align-to-grid"), tr!("free"), tr!("sorted")],
                match desk.arrangement {
                    Arrangement::Grid => 0,
                    Arrangement::Free => 1,
                    Arrangement::Auto => 2,
                },
                |i| {
                    Message::PrefDesktopArrangement(match i {
                        1 => Arrangement::Free,
                        2 => Arrangement::Auto,
                        _ => Arrangement::Grid,
                    })
                },
            )),
            View::from(combo_row(
                tr!("sort-order"),
                &[tr!("name"), tr!("size"), tr!("type"), tr!("modified")],
                sort_idx,
                |i| {
                    Message::PrefDesktopSortKey(match i {
                        1 => SortKey::Size,
                        2 => SortKey::Type,
                        3 => SortKey::Modified,
                        _ => SortKey::Name,
                    })
                },
            )),
            View::from(switch_row(
                tr!("reversed-order"),
                desk.sort_reversed,
                Message::PrefDesktopSortReversed,
            )),
            View::from(combo_row(
                tr!("alignment"),
                &[tr!("right"), tr!("left")],
                usize::from(desk.alignment == Alignment::Left),
                |i| {
                    Message::PrefDesktopAlignment(if i == 1 {
                        Alignment::Left
                    } else {
                        Alignment::Right
                    })
                },
            )),
            View::from(spin_row(
                tr!("icon-size"),
                f64::from(desk.icon_size),
                Steps::new(32.0, 128.0, 8.0),
                Message::PrefDesktopIconSize,
            )),
            View::from(spin_row(
                tr!("icon-spacing"),
                f64::from(desk.icon_spacing),
                Steps::new(0.0, 64.0, 4.0),
                Message::PrefDesktopIconSpacing,
            )),
            View::from(switch_row(
                tr!("show-captions"),
                desk.show_captions,
                Message::PrefDesktopShowCaptions,
            )),
        ]),
        preferences_desktop_items_section(desk, displays),
    ]
}

fn build_preferences(
    win_id: WindowId,
    page: usize,
    query: &str,
    terminals: &[(String, String)],
    displays: &[String],
) -> View<Message> {
    let general = crate::prefs::general();
    let views = crate::prefs::views();
    let desk = crate::prefs::desktop();

    settings_dialog(tr!("preferences"), Message::DismissDialog(win_id))
        .page(tr!("views"), preferences_views_sections(&general, &views))
        .page(tr!("sidebar"), preferences_sidebar_sections(&views))
        .page(
            tr!("behaviour"),
            preferences_behaviour_sections(&general, terminals),
        )
        .page(
            tr!("desktop"),
            preferences_desktop_sections(&desk, displays),
        )
        .shown(page, move |p| Message::SetPreferencesPage(win_id, p))
        .search(query, move |q| Message::SetPreferencesSearch(win_id, q))
        .no_scrim()
        .into()
}

fn properties_general_facts(
    win_id: WindowId,
    entry: &crate::file_utils::FileEntry,
    facts: Option<&crate::metadata::Facts>,
    dir_summary: Option<(u64, usize)>,
    clock_24h: bool,
) -> Vec<PropFact> {
    let size_text = if entry.is_dir {
        match dir_summary {
            Some((bytes, count)) => format!(
                "{} ({})",
                crate::prefs::size(bytes),
                crate::file_utils::format_item_count(count)
            ),
            None => tr!("calculating"),
        }
    } else {
        crate::prefs::size(entry.size)
    };
    let mut facts_shown: Vec<PropFact> = vec![(tr!("type"), entry.type_description(), None)];
    if !entry.is_dir {
        facts_shown.push((tr!("mime-type"), entry.mime_type.clone(), None));
    }
    facts_shown.push((tr!("size"), size_text, None));
    if let Some(parent) = entry.path.parent() {
        let reveal =
            Message::RevealFromProperties(win_id, parent.to_path_buf(), Some(entry.path.clone()));
        facts_shown.push((
            tr!("location"),
            crate::file_utils::folder_shown(parent),
            Some((tr!("open-parent-folder"), reveal)),
        ));
    }
    if let Some(target) = &entry.symlink_target {
        let resolved = if target.is_absolute() {
            target.clone()
        } else if let Some(parent) = entry.path.parent() {
            parent.join(target)
        } else {
            target.clone()
        };
        let reveal = resolved.parent().map(|dir| {
            (
                tr!("open-link-target-location"),
                Message::RevealFromProperties(win_id, dir.to_path_buf(), Some(resolved.clone())),
            )
        });
        facts_shown.push((tr!("link-target"), target.display().to_string(), reveal));
    }
    if let Some(orig) = &entry.trash_original
        && let Some(orig_dir) = orig.parent()
    {
        let reveal = (
            tr!("open-original-folder"),
            Message::RevealFromProperties(win_id, orig_dir.to_path_buf(), None),
        );
        facts_shown.push((
            tr!("original-location"),
            crate::file_utils::folder_shown(orig_dir),
            Some(reveal),
        ));
    }
    if let Some(deleted) = &entry.trash_deleted {
        facts_shown.push((
            tr!("trashed-on"),
            crate::prefs::date(deleted, clock_24h),
            None,
        ));
    }
    if let Some(m) = &entry.modified {
        facts_shown.push((tr!("modified"), crate::prefs::date(m, clock_24h), None));
    }
    if let Some(a) = &entry.accessed {
        facts_shown.push((tr!("accessed"), crate::prefs::date(a, clock_24h), None));
    }
    if let Some(c) = &entry.created {
        facts_shown.push((tr!("created"), crate::prefs::date(c, clock_24h), None));
    }
    if let Some(f) = facts {
        facts_shown.extend(f.rows(clock_24h).into_iter().map(|(k, v)| (k, v, None)));
    }
    facts_shown
}

fn properties_general_page(
    win_id: WindowId,
    entry: &crate::file_utils::FileEntry,
    facts: Option<&crate::metadata::Facts>,
    dir_summary: Option<(u64, usize)>,
    clock_24h: bool,
) -> View<Message> {
    let facts_shown = properties_general_facts(win_id, entry, facts, dir_summary, clock_24h);
    let icon: View<Message> = crate::ui::views::file_icon(entry, None, 96.0, 8.0);
    // A folder's icon is pressed to change it, as a picture.
    let icon: View<Message> = if entry.is_dir {
        overlay![icon.margin(Insets::all(6.0))]
            .radius(12.0)
            .hover_background(paint::LIST_ROW_HOVER)
            .pressed_background(paint::LIST_ROW_PRESSED)
            .on_press(Message::PickIcon(win_id, entry.path.clone()))
            .tooltip(tr!("change-icon"))
            .accessible_name(tr!("change-icon"))
            .role(Role::Button)
            .into()
    } else {
        icon
    };
    let reset = (entry.is_dir && entry.thumbnail.is_some()).then(|| -> View<Message> {
        button(tr!("reset-icon"))
            .flat()
            .on_press(Message::SetIcon(win_id, entry.path.clone(), None))
            .align(Align::Center, Align::Start)
            .into()
    });
    column![
        column![
            icon.align(Align::Center, Align::Start),
            ..reset,
            label(entry.display_name.clone())
                .font(Font::TITLE)
                .wrap()
                .centered()
                .align(Align::Center, Align::Start),
        ]
        .spacing(12.0),
        prop_grid(facts_shown),
    ]
    .spacing(20.0)
    .into()
}

fn properties_permissions_page(
    win_id: WindowId,
    entry: &crate::file_utils::FileEntry,
    mode: u32,
) -> View<Message> {
    let me = rustix::process::getuid().as_raw();
    let editable = entry.uid == me || me == 0;
    let levels: Vec<String> = if entry.is_dir {
        vec![
            tr!("none"),
            tr!("list-files-only"),
            tr!("access-files"),
            tr!("create-and-delete-files"),
        ]
    } else {
        vec![tr!("none"), tr!("read-only"), tr!("read-and-write")]
    };
    let is_dir = entry.is_dir;
    let classes = [
        (tr!("owner"), entry.owner_name(), 6),
        (tr!("group"), entry.group_name(), 3),
        (tr!("others"), String::new(), 0),
    ];
    let mut rows: Vec<View<Message>> = classes
        .into_iter()
        .map(|(title, subtitle, shift)| {
            combo_row(
                title,
                &levels,
                crate::file_utils::access_level(mode, shift, is_dir),
                move |level| Message::SetAccessLevel(win_id, shift, level),
            )
            .subtitle(subtitle)
            .enabled(editable)
            .into()
        })
        .collect();
    if !is_dir {
        rows.push(
            switch_row(
                tr!("executable"),
                mode & 0o111 != 0,
                Message::ToggleExecutableBit(win_id, entry.path.clone()),
            )
            .subtitle(tr!("allow-running-as-a-program"))
            .enabled(editable)
            .into(),
        );
    }
    let access = section(String::new())
        .description(if editable {
            String::new()
        } else {
            tr!("you-are-not-the-owner-so")
        })
        .rows(rows);
    let enclosed = (is_dir && editable).then(|| {
        section(String::new()).rows([list_row(tr!("change-permissions-for-enclosed-files"))
            .on_press(Message::OpenEnclosedAccess(win_id))])
    });
    sections([Some(access), enclosed].into_iter().flatten()).into()
}

#[expect(
    clippy::too_many_arguments,
    reason = "properties dialog presentation inputs"
)]
fn build_properties(
    win_id: WindowId,
    entry: &crate::file_utils::FileEntry,
    page: usize,
    facts: Option<&crate::metadata::Facts>,
    mode: u32,
    dir_summary: Option<(u64, usize)>,
    disk: Option<&DiskPage>,
    clock_24h: bool,
) -> View<Message> {
    let mut tabs = vec![tr!("general")];
    if disk.is_some() {
        tabs.push(tr!("disk"));
    }
    tabs.push(tr!("permissions"));
    let switcher = view_switcher(tabs, page, move |p| Message::SetPropertiesPage(win_id, p))
        .align(Align::Center, Align::Start);

    // Every tab in a stack keeps the window as large as the largest.
    let pages = stack(
        page,
        std::iter::once(properties_general_page(
            win_id,
            entry,
            facts,
            dir_summary,
            clock_24h,
        ))
        .chain(disk.map(disk_page))
        .chain(std::iter::once(properties_permissions_page(
            win_id, entry, mode,
        )))
        .enumerate()
        .map(|(at, view)| {
            scroll(Axis::Down, view.margin(Insets::all(20.0)))
                .max_content_size(440.0)
                .key(at)
        }),
    )
    .crossfade(Spring::QUICK);

    dialog(
        tr!("properties"),
        Message::DismissDialog(win_id),
        column![switcher, pages].spacing(8.0),
    )
    .width(500.0)
    .no_scrim()
    .into()
}

/// The disk a folder is on: how full it is, then what the volume and the
/// drive holding it are, with a way into the disk tool where it is installed.
fn disk_page(disk: &DiskPage) -> View<Message> {
    let facts = match disk {
        DiskPage::Reading => {
            return label(tr!("calculating"))
                .opacity(DIM)
                .align(Align::Center, Align::Start)
                .into();
        }
        DiskPage::Unknown => return empty(),
        DiskPage::Read(facts) => facts,
    };
    let size = |bytes: u64| label(crate::prefs::size(bytes)).opacity(DIM);
    #[expect(clippy::cast_precision_loss, reason = "a share of the disk")]
    let full = facts.used as f32 / facts.size.max(1) as f32;
    let usage = section(tr!("usage")).rows([
        list_row(tr!("used")).suffix(size(facts.used)),
        list_row(tr!("free")).suffix(size(facts.free)),
        list_row(tr!("capacity")).suffixes([
            View::from(
                level_bar(full, 1.0)
                    .danger_at(0.9)
                    .min_width(120.0)
                    .align(Align::End, Align::Center),
            ),
            size(facts.size).into(),
        ]),
    ]);
    let volume = (!facts.volume.is_empty())
        .then(|| section(tr!("volume")).content(fields_card(&facts.volume)));
    let drive = (!facts.drive.is_empty()).then(|| {
        let drive = section(tr!("drive")).content(fields_card(&facts.drive));
        match &facts.device {
            Some(device)
                if crate::file_utils::find_program_in_path(crate::disks::DISK_TOOL).is_some() =>
            {
                drive.suffix(
                    button(tr!("open-in-disks"))
                        .flat()
                        .on_press(Message::OpenInDisks(device.clone())),
                )
            }
            _ => drive,
        }
    });
    sections([Some(usage), volume, drive].into_iter().flatten()).into()
}

/// Short facts two to a line, each a small dim title over its value.
fn fields_card(fields: &[(String, String)]) -> View<Message> {
    let cells = fields.iter().enumerate().map(|(at, (title, value))| {
        column![
            label(title.clone())
                .font(Font::SMALL)
                .opacity(DIM)
                .align(Align::Start, Align::Start),
            label(value.clone())
                .ellipsize_in_middle()
                .tooltip(value.clone())
                .align(Align::Start, Align::Start),
        ]
        .spacing(2.0)
        .align(Align::Start, Align::Start)
        .cell(at % 2, at / 2, 1, 1)
    });
    grid(cells)
        .grid_spacing(12.0, 12.0)
        .grid_homogeneous(true, false)
        .into()
}

/// Properties dialog for several selected items together.
fn build_multi_properties(
    win_id: WindowId,
    entries: &[crate::file_utils::FileEntry],
    summary: Option<(u64, usize)>,
) -> View<Message> {
    let first_type = entries
        .first()
        .map(crate::file_utils::FileEntry::type_description);
    let kind = match first_type {
        Some(t) if entries.iter().all(|e| e.type_description() == t) => t,
        _ => tr!("mixed"),
    };
    let size_text = match summary {
        Some((bytes, count)) => format!(
            "{} ({})",
            crate::prefs::size(bytes),
            crate::file_utils::format_item_count(count)
        ),
        None => tr!("calculating"),
    };
    let common_parent = entries
        .first()
        .and_then(|e| e.path.parent())
        .filter(|p| entries.iter().all(|e| e.path.parent() == Some(*p)));
    let mut facts_shown: Vec<PropFact> =
        vec![(tr!("type"), kind, None), (tr!("size"), size_text, None)];
    match common_parent {
        Some(dir) => facts_shown.push((
            tr!("location"),
            crate::file_utils::folder_shown(dir),
            Some((
                tr!("open-parent-folder"),
                Message::RevealFromProperties(win_id, dir.to_path_buf(), None),
            )),
        )),
        None => facts_shown.push((tr!("location"), tr!("mixed"), None)),
    }
    let body = column![
        column![
            themed_icon(["text-x-generic".to_owned()], 72.0).align(Align::Center, Align::Start),
            label(tr!("count-item", count = entries.len() as u32))
                .font(Font::TITLE)
                .centered()
                .align(Align::Center, Align::Start),
        ]
        .spacing(12.0),
        prop_grid(facts_shown),
    ]
    .spacing(20.0)
    .margin(Insets::all(20.0));
    dialog(tr!("properties"), Message::DismissDialog(win_id), body)
        .width(460.0)
        .no_scrim()
        .into()
}

type PropFact = (String, String, Option<(String, Message)>);

/// What a file has, each title dim at the end of the window's left half and
/// its value at the start of the right, so the facts line up on the middle.
fn prop_grid(facts: Vec<PropFact>) -> View<Message> {
    grid(
        facts
            .into_iter()
            .enumerate()
            .flat_map(|(at, (title, value, action))| {
                let value_view: View<Message> = match action {
                    Some((tip, msg)) => row![
                        label(value)
                            .wrap()
                            .selectable()
                            .align(Align::Start, Align::Center)
                            .expand_width(),
                        icon_button("go-next-symbolic", tip)
                            .flat()
                            .small()
                            .on_press(msg),
                    ]
                    .spacing(4.0)
                    .align(Align::Fill, Align::Start)
                    .cell(1, at, 1, 1)
                    .into(),
                    None => View::from(
                        label(value)
                            .wrap()
                            .selectable()
                            .align(Align::Start, Align::Start)
                            .cell(1, at, 1, 1),
                    ),
                };
                [
                    View::from(
                        label(title)
                            .opacity(DIM)
                            .align(Align::End, Align::Start)
                            .cell(0, at, 1, 1),
                    ),
                    value_view,
                ]
            }),
    )
    .grid_spacing(12.0, 10.0)
    .grid_homogeneous(true, false)
    .into()
}

/// The levels to give everything in the folder of `entry`, files and
/// folders apart, a class left unchanged unless one is picked for it.
fn enclosed_access(
    win_id: WindowId,
    entry: &crate::file_utils::FileEntry,
    picked: [[usize; 3]; 2],
) -> View<Message> {
    let unchanged = tr!("unchanged");
    let file_levels = [
        unchanged.clone(),
        tr!("none"),
        tr!("read-only"),
        tr!("read-and-write"),
    ];
    let dir_levels = [
        unchanged,
        tr!("none"),
        tr!("list-files-only"),
        tr!("access-files"),
        tr!("create-and-delete-files"),
    ];
    let classes = [tr!("owner"), tr!("group"), tr!("others")];
    let part = |title: String, levels: &[String], folders: bool| {
        section(title).rows(classes.iter().enumerate().map(|(class, name)| {
            combo_row(
                name.clone(),
                levels,
                picked[usize::from(folders)][class],
                move |choice| Message::SetEnclosedAccess(win_id, folders, class, choice),
            )
        }))
    };
    let picked_any = picked.iter().flatten().any(|choice| *choice > 0);
    form_dialog(
        tr!("change-permissions-for-enclosed-files-2"),
        column![
            label(tr!(
                "for-name-and-everything-in-it",
                name = &entry.display_name
            ))
            .wrap()
            .opacity(DIM),
            sections([
                part(tr!("files"), &file_levels, false),
                part(tr!("folders"), &dir_levels, true),
            ]),
        ]
        .spacing(16.0),
    )
    .width(420.0)
    .cancel(tr!("cancel"), Message::DismissEnclosedAccess(win_id))
    .confirm(
        tr!("change"),
        picked_any.then_some(Message::ConfirmEnclosedAccess(win_id)),
    )
    .no_scrim()
    .into()
}

/// Whether files can be made in or taken out of `dir`.
fn writable(dir: &Path) -> bool {
    rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_ok()
}

struct ItemMenuCtx<'a> {
    win: &'a WindowState,
    paths: &'a [PathBuf],
    entries: Vec<&'a FileEntry>,
    general: crate::prefs::General,
    all_folders: bool,
    any_folder: bool,
    single_folder: bool,
    in_trash: bool,
    here: Option<&'a Path>,
    searching: bool,
    can_write: bool,
    can_delete: bool,
    in_list: bool,
}

impl<'a> ItemMenuCtx<'a> {
    fn new(win: &'a WindowState, paths: &'a [PathBuf]) -> Self {
        let pane = win.pane();
        let n = paths.len();
        let entries: Vec<&FileEntry> = paths
            .iter()
            .filter_map(|p| pane.visible_entries().iter().find(|e| &e.path == p))
            .collect();
        let all_folders = n > 0 && entries.len() == n && entries.iter().all(|e| e.is_dir);
        let any_folder = entries.iter().any(|e| e.is_dir);
        let here = pane.location.as_path();
        let searching = pane.search_results.is_some();
        let in_list = searching
            || matches!(
                pane.location,
                Location::Favorites | Location::Recent | Location::Tag(_)
            );
        Self {
            win,
            paths,
            entries,
            general: crate::prefs::general(),
            all_folders,
            any_folder,
            single_folder: n == 1 && all_folders,
            in_trash: pane.location == Location::Trash,
            here,
            searching,
            can_write: here.is_some_and(writable),
            can_delete: paths.iter().all(|p| p.parent().is_some_and(writable)),
            in_list,
        }
    }
}

fn push_folder_open_items(ctx: &ItemMenuCtx<'_>, open: &mut Vec<MenuItem<Message>>) {
    let win_id = ctx.win.id;
    if ctx.all_folders && ctx.general.show_open_new_tab && ctx.win.kind != WindowKind::Desktop {
        open.push(MenuItem::new(
            tr!("open-in-new-tab"),
            Message::OpenInNewTabs(win_id),
        ));
    }
    if ctx.all_folders && ctx.general.show_open_new_window {
        open.push(MenuItem::new(
            tr!("open-in-new-window"),
            Message::OpenInNewWindows(win_id),
        ));
    }
    if ctx.single_folder
        && ctx.entries.first().is_some_and(|e| e.target_uri.is_none())
        && crate::terminal::available()
    {
        open.push(MenuItem::new(
            tr!("open-in-terminal"),
            Message::OpenTerminal(win_id, ctx.paths.first().cloned()),
        ));
    }
}

fn item_open_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let mut open = vec![MenuItem::new(tr!("open"), Message::OpenSelected(win_id))];
    if n == 1 && !ctx.any_folder {
        open.push(MenuItem::new(tr!("preview"), Message::OpenPreview(win_id)));
    }
    push_folder_open_items(ctx, &mut open);
    if n == 1 && ctx.in_list && ctx.paths.first().is_some_and(|p| p.parent().is_some()) {
        open.push(MenuItem::new(
            tr!("open-item-location"),
            Message::OpenItemLocation(win_id, false),
        ));
        open.push(MenuItem::new(
            tr!("open-item-location-in-new-tab"),
            Message::OpenItemLocation(win_id, true),
        ));
    }
    if n > 0 && !ctx.any_folder && !ctx.in_trash {
        let mime = ctx
            .entries
            .first()
            .map(|e| e.mime_type.clone())
            .unwrap_or_default();
        open.push(MenuItem::new(
            tr!("open-with-2"),
            Message::OpenWithDialog(win_id, ctx.paths.to_vec(), mime),
        ));
    }
    if let [entry] = ctx.entries.as_slice()
        && crate::disks::is_local_path(&entry.path)
        && (entry.is_launchable_program() || (entry.is_script() && entry.is_executable))
    {
        open.push(MenuItem::new(
            tr!("run-as-a-program"),
            Message::RunSelected(win_id),
        ));
    }
    open
}

fn push_other_pane_transfer_items(ctx: &ItemMenuCtx<'_>, transfer: &mut Vec<MenuItem<Message>>) {
    let tab = ctx.win.tab();
    let other_pane = (tab.panes.len() > 1 && !ctx.win.narrow)
        .then(|| tab.panes.get(1 - tab.active_pane.min(1)))
        .flatten()
        .and_then(|p| p.location.as_path())
        .filter(|dir| writable(dir));
    let Some(other) = other_pane else {
        return;
    };
    let win_id = ctx.win.id;
    transfer.push(MenuItem::new(
        tr!("copy-to-other-pane"),
        Message::TransferToOtherPane(win_id, false),
    ));
    if ctx.can_delete && ctx.here != Some(other) {
        transfer.push(MenuItem::new(
            tr!("move-to-other-pane"),
            Message::TransferToOtherPane(win_id, true),
        ));
    }
}

fn item_transfer_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let mut transfer = vec![
        MenuItem::new(tr!("cut"), Message::CutSelected(win_id))
            .enabled(n > 0 && !ctx.in_trash && ctx.can_delete),
        MenuItem::new(tr!("copy-2"), Message::CopySelected(win_id)).enabled(n > 0),
    ];
    if n > 0 && !ctx.in_trash {
        if ctx.general.show_copy_to {
            transfer.push(MenuItem::new(
                tr!("copy-to"),
                Message::OpenFolderChooser(win_id, Choosing::CopyTo),
            ));
        }
        if ctx.can_delete && ctx.general.show_move_to {
            transfer.push(MenuItem::new(
                tr!("move-to"),
                Message::OpenFolderChooser(win_id, Choosing::MoveTo),
            ));
        }
        push_other_pane_transfer_items(ctx, &mut transfer);
    }
    if ctx.single_folder
        && !ctx.in_trash
        && let Some(folder) = ctx.paths.first().filter(|p| writable(p))
    {
        transfer.push(MenuItem::new(
            tr!("paste-into-folder"),
            Message::PasteInto(win_id, folder.clone()),
        ));
    }
    if n > 0 && ctx.can_write && ctx.general.show_create_link {
        transfer.push(MenuItem::new(
            tr!("create-link"),
            Message::CreateLink(win_id),
        ));
    }
    transfer
}

fn item_make_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let archives = n > 0
        && ctx.entries.len() == n
        && ctx
            .entries
            .iter()
            .all(|e| crate::ops::archive::is_archive(&e.mime_type));
    let mut make = Vec::new();
    if archives && ctx.can_write {
        make.push(MenuItem::new(
            tr!("extract-here"),
            Message::ExtractSelected(win_id),
        ));
    }
    if archives {
        make.push(MenuItem::new(
            tr!("extract-to"),
            Message::OpenFolderChooser(win_id, Choosing::ExtractTo),
        ));
    }
    if n > 1 && ctx.can_write && ctx.can_delete && !ctx.searching {
        make.push(MenuItem::new(
            tr!("new-folder-with-selection"),
            Message::OpenNewFolderWithSelection(win_id),
        ));
    }
    if n > 0 && ctx.can_write {
        make.push(MenuItem::new(
            tr!("compress-2"),
            Message::OpenCompress(win_id),
        ));
    }
    make
}

fn item_drop_ins_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    if ctx.in_trash {
        return Vec::new();
    }
    let mimes: Vec<String> = ctx.entries.iter().map(|e| e.mime_type.clone()).collect();
    crate::drop_ins::for_selection(&mimes)
        .into_iter()
        .map(|act| {
            MenuItem::new(
                act.name(),
                Message::RunDropIn(ctx.win.id, Box::new(act), ctx.paths.to_vec()),
            )
        })
        .collect()
}

fn item_favorites_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let starred = ctx
        .paths
        .iter()
        .filter(|p| crate::starred::is_starred(p))
        .count();
    let mut favorites = Vec::new();
    if !ctx.in_trash && starred < n {
        favorites.push(MenuItem::new(
            tr!("add-to-favorites"),
            Message::SetStarred(win_id, ctx.paths.to_vec(), true),
        ));
    }
    if starred > 0 {
        favorites.push(MenuItem::new(
            tr!("remove-from-favorites"),
            Message::SetStarred(win_id, ctx.paths.to_vec(), false),
        ));
    }
    if n > 0 && !ctx.in_trash && tags::enabled() {
        let tag_items: Vec<MenuItem<Message>> = tags::all()
            .into_iter()
            .map(|t| {
                let all =
                    !ctx.entries.is_empty() && ctx.entries.iter().all(|e| e.tags.contains(&t.name));
                MenuItem::new(
                    t.name.clone(),
                    Message::TagFiles(win_id, ctx.paths.to_vec(), t.name, !all),
                )
                .swatch(tags::rgba(&t.color))
                .checked(all)
            })
            .collect();
        favorites.push(MenuItem::submenu(tr!("tags"), vec![tag_items]));
    }
    favorites
}

fn item_remove_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let mut remove = Vec::new();
    if ctx.in_trash && n > 0 && ctx.entries.iter().all(|e| e.trash_original.is_some()) {
        remove.push(MenuItem::new(
            tr!("restore-from-trash"),
            Message::RestoreSelected(win_id),
        ));
    }
    remove.push(
        MenuItem::new(tr!("rename-2"), Message::OpenRename(win_id))
            .enabled(n > 0 && !ctx.in_trash && ctx.can_delete),
    );
    let managed_only = n > 0
        && !ctx.in_trash
        && ctx
            .paths
            .iter()
            .all(|path| crate::disks::is_managed_path(path));
    if !managed_only {
        remove.push(
            MenuItem::new(tr!("move-to-trash"), Message::TrashSelected(win_id))
                .enabled(n > 0 && !ctx.in_trash && ctx.can_delete),
        );
    }
    if n > 0
        && ctx.can_delete
        && !ctx.in_trash
        && (managed_only || ctx.general.show_delete_permanently)
    {
        remove.push(
            MenuItem::new(
                tr!("delete-permanently-3"),
                Message::AskDeleteSelected(win_id),
            )
            .destructive(),
        );
    }
    if n > 0 && ctx.can_delete && ctx.in_trash {
        remove.push(
            MenuItem::new(tr!("delete-from-trash"), Message::AskDeleteSelected(win_id))
                .destructive(),
        );
    }
    remove
}

fn unmount_action_label(device: &DiskDevice) -> String {
    if device.group == crate::disks::DeviceGroup::Network {
        tr!("disconnect")
    } else if (device.can_safely_remove() && !device.has_active_siblings)
        || (device.object_path.is_none() && device.can_eject)
    {
        tr!("eject")
    } else {
        tr!("unmount")
    }
}

fn push_lock_device_item(
    items: &mut Vec<MenuItem<Message>>,
    win_id: WindowId,
    device: &DiskDevice,
) {
    if device.can_lock() {
        items.push(MenuItem::new(
            tr!("lock"),
            Message::LockDevice(win_id, Box::new(device.clone())),
        ));
    }
}

fn item_device_section(
    win_id: WindowId,
    paths: &[PathBuf],
    devices: &[DiskDevice],
) -> Vec<MenuItem<Message>> {
    // A drive listed in the folder can be sent away from here as from the sidebar; one
    // that takes its medium back is ejected, the rest unmounted.
    let [path] = paths else {
        return Vec::new();
    };
    let Some(dev) = devices
        .iter()
        .find(|d| d.is_mounted && !d.is_system && d.mount_point.as_ref() == Some(path))
    else {
        return Vec::new();
    };
    let mut items = Vec::new();
    push_lock_device_item(&mut items, win_id, dev);
    items.push(MenuItem::new(
        unmount_action_label(dev),
        Message::EjectDevice(win_id, Box::new(dev.clone())),
    ));
    items
}

/// The menu of the items at `paths`, the selection: each entry where it can do something
/// with all of them.
pub(super) fn item_menu(
    win: &WindowState,
    paths: &[PathBuf],
    devices: &[DiskDevice],
    by_finger: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let ctx = ItemMenuCtx::new(win, paths);
    let properties = vec![MenuItem::new(
        tr!("properties"),
        Message::OpenProperties(
            win.id,
            (ctx.entries.len() == 1).then(|| Box::new(ctx.entries[0].clone())),
        ),
    )];
    let select = if by_finger
        && !paths.is_empty()
        && !win.pane().selection_mode
        && win.pane().supports_selection_mode()
        && win.kind != WindowKind::Desktop
    {
        vec![MenuItem::new(
            tr!("select"),
            Message::EnterSelectionMode(win.id),
        )]
    } else {
        Vec::new()
    };
    vec![
        item_open_section(&ctx),
        select,
        item_transfer_section(&ctx),
        item_make_section(&ctx),
        item_drop_ins_section(&ctx),
        item_favorites_section(&ctx),
        item_remove_section(&ctx),
        item_device_section(win.id, paths, devices),
        properties,
    ]
}

fn desktop_arrange_menu(win_id: WindowId) -> Vec<MenuItem<Message>> {
    let prefs = crate::prefs::desktop();
    let arrange_items: Vec<_> = [
        (tr!("in-a-grid"), Arrangement::Grid),
        (tr!("by-sort-order"), Arrangement::Auto),
        (tr!("anywhere"), Arrangement::Free),
    ]
    .into_iter()
    .map(|(label, arrangement)| {
        MenuItem::new(label, Message::SetDesktopArrangement(win_id, arrangement))
            .checked(prefs.arrangement == arrangement)
    })
    .collect();
    let sort_keys = [
        (tr!("name"), SortKey::Name),
        (tr!("size"), SortKey::Size),
        (tr!("type"), SortKey::Type),
        (tr!("modified"), SortKey::Modified),
    ]
    .into_iter()
    .map(|(label, key)| {
        MenuItem::new(label, Message::SetDesktopSort(win_id, key)).checked(prefs.sort_key == key)
    })
    .collect();
    let sort_order = vec![
        MenuItem::new(
            tr!("reversed-order"),
            Message::ToggleDesktopSortReversed(win_id),
        )
        .checked(prefs.sort_reversed),
    ];
    let mut arrange = vec![
        MenuItem::submenu(tr!("arrange-icons"), vec![arrange_items]),
        MenuItem::submenu(tr!("sort-by"), vec![sort_keys, sort_order]),
    ];
    if prefs.arrangement != Arrangement::Auto {
        arrange.push(MenuItem::new(
            tr!("sort-now"),
            Message::SortDesktopNow(win_id),
        ));
    }
    arrange
}

/// The menu of the empty desktop: what is made and pasted there, how its
/// icons are arranged and sorted, a terminal there and its settings.
fn desktop_background_menu(win: &WindowState, dir: Option<&Path>) -> Vec<Vec<MenuItem<Message>>> {
    let win_id = win.id;
    let mut groups = background_menu(win, dir);
    groups.truncate(3);
    let terminal = groups.pop().unwrap_or_default();
    groups.push(desktop_arrange_menu(win_id));
    groups.push(terminal);
    groups.push(vec![MenuItem::new(
        tr!("desktop-settings"),
        Message::OpenPreferencesAt(win_id, DESKTOP_PREFERENCES),
    )]);
    let drop_ins: Vec<MenuItem<Message>> =
        crate::drop_ins::menu_entries(crate::drop_ins::DESKTOP_MENU)
            .into_iter()
            .map(|act| {
                MenuItem::new(
                    act.name(),
                    Message::RunDropIn(win_id, Box::new(act), Vec::new()),
                )
            })
            .collect();
    if !drop_ins.is_empty() {
        groups.push(drop_ins);
    }
    groups
}

/// The menu of the folder `dir` on screen, opened where no item is.
fn background_menu(win: &WindowState, dir: Option<&Path>) -> Vec<Vec<MenuItem<Message>>> {
    let win_id = win.id;
    let pane = win.pane();
    let in_trash = pane.location == Location::Trash;
    let can_write = dir.is_some_and(writable);

    let mut new = Vec::new();
    if can_write {
        new.push(MenuItem::new(
            tr!("new-folder-2"),
            Message::OpenNewFolder(win_id),
        ));
        // A single entry while the templates folder is empty, the menu of what is in it
        // where it is not.
        let templates = crate::templates::list();
        new.push(if templates.is_empty() {
            MenuItem::new(tr!("new-document"), Message::OpenNewFile(win_id))
        } else {
            let tpl_items: Vec<MenuItem<Message>> = templates
                .into_iter()
                .map(|tpl| MenuItem::new(tpl.label, Message::CreateFromTemplate(win_id, tpl.path)))
                .collect();
            let empty = vec![MenuItem::new(
                tr!("empty-document"),
                Message::OpenNewFile(win_id),
            )];
            MenuItem::submenu(tr!("new-document-2"), vec![tpl_items, empty])
        });
    }
    let mut edit = vec![MenuItem::new(tr!("paste"), Message::Paste(win_id)).enabled(can_write)];
    if can_write {
        edit.push(MenuItem::new(
            tr!("paste-as-link"),
            Message::PasteLinks(win_id),
        ));
    }
    edit.push(MenuItem::new(tr!("select-all"), Message::SelectAll(win_id)));
    let mut folder = Vec::new();
    if let Some(dir) = dir
        && crate::terminal::available()
    {
        folder.push(MenuItem::new(
            tr!("open-in-terminal"),
            Message::OpenTerminal(win_id, Some(dir.to_path_buf())),
        ));
    }
    let mut bookmark = Vec::new();
    if dir.is_some() && !crate::bookmarks::contains(&pane.location) {
        bookmark.push(MenuItem::new(
            tr!("add-to-bookmarks"),
            Message::AddBookmark(win_id, pane.location.clone()),
        ));
    }
    let mut last = Vec::new();
    if in_trash && !pane.entries.is_empty() {
        last.push(MenuItem::new(tr!("empty-trash"), Message::AskEmptyTrash(win_id)).destructive());
    }
    if pane.location != Location::Computer {
        last.push(MenuItem::new(
            tr!("properties"),
            Message::OpenProperties(win_id, None),
        ));
    }
    vec![new, edit, folder, bookmark, last]
}

fn tag_place_menu_items(
    win_id: WindowId,
    tag: &str,
    naming: &mut Vec<MenuItem<Message>>,
    making: &mut Vec<MenuItem<Message>>,
) {
    let current = tags::color_of(tag).unwrap_or_default();
    let named: Vec<MenuItem<Message>> = tags::COLORS
        .iter()
        .map(|&color| {
            MenuItem::new(
                tags::color_name(color),
                Message::SetTagColour(win_id, tag.to_owned(), color.to_owned()),
            )
            .swatch(tags::rgba(color))
            .checked(current == color)
        })
        .collect();
    let is_custom = tags::is_custom(&current);
    let custom_item = MenuItem::new(
        tr!("custom-2"),
        Message::OpenTagColour(win_id, Some(tag.to_owned())),
    )
    .checked(is_custom);
    let custom_item = if is_custom {
        custom_item.swatch(tags::rgba(&current))
    } else {
        custom_item
    };
    naming.push(MenuItem::submenu(
        tr!("tag-colour"),
        vec![named, vec![custom_item]],
    ));
    naming.push(MenuItem::new(
        tr!("rename-2"),
        Message::OpenRenamePlace(win_id, NamedPlace::Tag(tag.to_owned())),
    ));
    naming.push(
        MenuItem::new(
            tr!("remove-2"),
            Message::AskRemoveTag(win_id, tag.to_owned()),
        )
        .destructive(),
    );
    if tags::all().len() < tags::MAX {
        making.push(MenuItem::new(tr!("new-tag-2"), Message::OpenNewTag(win_id)));
    }
}

fn sidebar_device_menu_items(
    win_id: WindowId,
    device: &DiskDevice,
    items: &mut Vec<MenuItem<Message>>,
    naming: &mut Vec<MenuItem<Message>>,
) {
    if !device.is_mounted {
        let label = if device.is_encrypted {
            tr!("unlock")
        } else if device.is_saved_server {
            tr!("connect")
        } else {
            tr!("mount")
        };
        items.push(MenuItem::new(
            label,
            Message::ActivateDevice(win_id, Box::new(device.clone())),
        ));
        push_lock_device_item(naming, win_id, device);
        if device.can_safely_remove() && !device.has_active_siblings {
            naming.push(MenuItem::new(
                tr!("eject"),
                Message::EjectDevice(win_id, Box::new(device.clone())),
            ));
        }
        if device.is_saved_server
            && let Some(uri) = &device.remote_uri
        {
            naming.push(
                MenuItem::new(
                    tr!("forget-server"),
                    Message::ForgetServer(win_id, uri.clone()),
                )
                .destructive(),
            );
        }
    } else if !device.is_system {
        push_lock_device_item(naming, win_id, device);
        naming.push(MenuItem::new(
            unmount_action_label(device),
            Message::EjectDevice(win_id, Box::new(device.clone())),
        ));
    }
}

pub(super) fn sidebar_place_menu(
    win: &WindowState,
    key: &str,
    location: Option<&Location>,
    device: Option<&DiskDevice>,
    is_bookmark: bool,
    is_hidden: bool,
    trash_full: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let win_id = win.id;
    let mut items = Vec::new();
    let mut naming = Vec::new();
    let mut making = Vec::new();
    if let Some(loc) = location {
        items.push(MenuItem::new(
            tr!("open-in-new-tab"),
            Message::NewTab(win_id, Some(loc.clone())),
        ));
        items.push(MenuItem::new(
            tr!("open-in-new-window"),
            Message::NewWindow(Some(loc.clone())),
        ));
        if is_bookmark {
            naming.push(MenuItem::new(
                tr!("rename-2"),
                Message::OpenRenamePlace(win_id, NamedPlace::Bookmark(loc.clone())),
            ));
            naming.push(MenuItem::new(
                tr!("remove-bookmark"),
                Message::RemoveBookmark(win_id, loc.clone()),
            ));
        }
        if let Location::Tag(tag) = loc {
            tag_place_menu_items(win_id, tag, &mut naming, &mut making);
        }
        if loc == &Location::Trash && trash_full {
            naming.push(
                MenuItem::new(tr!("empty-trash"), Message::AskEmptyTrash(win_id)).destructive(),
            );
        }
    }
    if let Some(device) = device {
        sidebar_device_menu_items(win_id, device, &mut items, &mut naming);
    }
    let visibility = vec![
        MenuItem::new(
            if is_hidden {
                tr!("show-in-sidebar")
            } else {
                tr!("hide-from-sidebar")
            },
            Message::HideSidebarPlace(win_id, key.to_owned(), !is_hidden),
        ),
        MenuItem::new(
            tr!("show-hidden-places"),
            Message::ToggleSidebarShowHidden(win_id),
        )
        .checked(win.sidebar_show_hidden),
    ];
    vec![items, naming, making, visibility]
}

fn crumb_menu(win_id: WindowId, location: &Location) -> Vec<Vec<MenuItem<Message>>> {
    let opening = vec![
        MenuItem::new(
            tr!("open-in-new-tab"),
            Message::NewTab(win_id, Some(location.clone())),
        ),
        MenuItem::new(
            tr!("open-in-new-window"),
            Message::NewWindow(Some(location.clone())),
        ),
    ];
    let mut keeping = Vec::new();
    if location.as_path().is_some() && !crate::bookmarks::contains(location) {
        keeping.push(MenuItem::new(
            tr!("add-to-bookmarks"),
            Message::AddBookmark(win_id, location.clone()),
        ));
    }
    keeping.push(MenuItem::new(
        tr!("copy-location"),
        Message::CopyLocation(win_id, location.clone()),
    ));
    let properties = location
        .as_path()
        .map(|path| {
            vec![MenuItem::new(
                tr!("properties"),
                Message::OpenPropertiesForPath(win_id, path.to_path_buf()),
            )]
        })
        .unwrap_or_default();
    vec![opening, keeping, properties]
}

fn tab_context_menu(win: &WindowState, index: usize) -> Vec<Vec<MenuItem<Message>>> {
    let (win_id, count) = (win.id, win.tabs.len());
    let moving = vec![
        MenuItem::new(tr!("move-tab-left"), Message::MoveTab(win_id, index, false))
            .enabled(index > 0),
        MenuItem::new(tr!("move-tab-right"), Message::MoveTab(win_id, index, true))
            .enabled(index + 1 < count),
        MenuItem::new(
            tr!("move-tab-to-new-window"),
            Message::MoveTabToNewWindow(win_id, index),
        )
        .enabled(count > 1),
    ];
    let closing = vec![
        MenuItem::new(
            tr!("close-other-tabs"),
            Message::CloseOtherTabs(win_id, index),
        )
        .enabled(count > 1),
        MenuItem::new(tr!("close-tab"), Message::CloseTab(win_id, index)),
    ];
    vec![moving, closing]
}

fn drop_context_menu(
    win_id: WindowId,
    dest: &Path,
    sources: &[PathBuf],
    movable: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let choose = |choice| Message::DropAs(win_id, dest.to_path_buf(), sources.to_vec(), choice);
    let items = [
        Some(MenuItem::new(tr!("copy-here"), choose(DropChoice::Copy))),
        movable.then(|| MenuItem::new(tr!("move-here"), choose(DropChoice::Move))),
        Some(MenuItem::new(tr!("link-here"), choose(DropChoice::Link))),
    ]
    .into_iter()
    .flatten()
    .collect();
    vec![items]
}

pub(super) fn desktop_place_menu(
    win_id: WindowId,
    special: &crate::desktop::specials::SpecialItem,
    devices: &[DiskDevice],
    trash_full: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    if let Some(device) = special
        .device_id
        .as_ref()
        .and_then(|id| devices.iter().find(|device| &device.id == id))
    {
        return desktop_drive_menu(win_id, &special.id, device);
    }
    let mut items = vec![MenuItem::new(
        tr!("open"),
        Message::DesktopOpenSpecial(win_id, special.id.clone()),
    )];
    if special.location == Some(Location::Trash) && trash_full {
        items.push(MenuItem::new(tr!("empty-trash"), Message::AskEmptyTrash(win_id)).destructive());
    }
    vec![items]
}

fn desktop_drive_menu(
    win_id: WindowId,
    special_id: &str,
    device: &DiskDevice,
) -> Vec<Vec<MenuItem<Message>>> {
    let can_eject_drive = device.can_safely_remove() && !device.has_active_siblings;
    let mut items = Vec::new();
    if device.is_mounted {
        items.push(MenuItem::new(
            tr!("open"),
            Message::DesktopOpenSpecial(win_id, special_id.to_owned()),
        ));
        push_lock_device_item(&mut items, win_id, device);
        if !device.is_system {
            items.push(MenuItem::new(
                unmount_action_label(device),
                Message::EjectDevice(win_id, Box::new(device.clone())),
            ));
        }
    } else {
        let (label, msg) = if device.is_encrypted {
            (
                tr!("unlock"),
                Message::ActivateDevice(win_id, Box::new(device.clone())),
            )
        } else if device.object_path.is_some() {
            (
                tr!("mount"),
                Message::DesktopMountDevice(win_id, Box::new(device.clone()), false),
            )
        } else {
            (
                tr!("mount"),
                Message::DesktopOpenSpecial(win_id, special_id.to_owned()),
            )
        };
        items.push(MenuItem::new(label, msg));
        push_lock_device_item(&mut items, win_id, device);
        if can_eject_drive {
            items.push(MenuItem::new(
                tr!("eject"),
                Message::EjectDevice(win_id, Box::new(device.clone())),
            ));
        }
    }
    vec![items]
}

pub(super) fn computer_tile_menu(
    win_id: WindowId,
    device: &DiskDevice,
    is_hidden: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let mut primary = vec![MenuItem::new(
        if device.is_mounted {
            tr!("open")
        } else if device.is_encrypted {
            tr!("unlock")
        } else if device.is_saved_server {
            tr!("connect")
        } else {
            tr!("mount")
        },
        Message::ActivateDevice(win_id, Box::new(device.clone())),
    )];
    if device.is_mounted
        && let Some(mp) = &device.mount_point
    {
        let loc = Location::Path(mp.clone());
        primary.push(MenuItem::new(
            tr!("open-in-new-tab"),
            Message::NewTab(win_id, Some(loc.clone())),
        ));
        primary.push(MenuItem::new(
            tr!("open-in-new-window"),
            Message::NewWindow(Some(loc)),
        ));
    }
    push_lock_device_item(&mut primary, win_id, device);
    if device.is_mounted && device.can_eject {
        primary.push(MenuItem::new(
            unmount_action_label(device),
            Message::EjectDevice(win_id, Box::new(device.clone())),
        ));
    } else if !device.is_mounted && device.can_safely_remove() && !device.has_active_siblings {
        primary.push(MenuItem::new(
            tr!("eject"),
            Message::EjectDevice(win_id, Box::new(device.clone())),
        ));
    }
    if device.is_saved_server
        && let Some(uri) = &device.remote_uri
    {
        primary.push(
            MenuItem::new(
                tr!("forget-server"),
                Message::ForgetServer(win_id, uri.clone()),
            )
            .destructive(),
        );
    }
    let visibility = vec![MenuItem::new(
        if is_hidden {
            tr!("show-on-computer-page")
        } else {
            tr!("hide-from-computer-page")
        },
        Message::HideComputerPlace(win_id, device.id.clone(), !is_hidden),
    )];
    vec![primary, visibility]
}

fn sidebar_empty_menu(win: &WindowState) -> Vec<Vec<MenuItem<Message>>> {
    vec![vec![
        MenuItem::new(
            tr!("show-hidden-places"),
            Message::ToggleSidebarShowHidden(win.id),
        )
        .checked(win.sidebar_show_hidden),
    ]]
}

fn context_menu_sections(
    win: &WindowState,
    ctx: &ContextMenu,
    devices: &[DiskDevice],
    trash_full: bool,
) -> ((f32, f32), Vec<Vec<MenuItem<Message>>>) {
    let win_id = win.id;
    match ctx {
        ContextMenu::Item {
            at,
            paths,
            by_finger,
        } => (*at, item_menu(win, paths, devices, *by_finger)),
        ContextMenu::Background { at, dir } if win.kind == WindowKind::Desktop => {
            (*at, desktop_background_menu(win, dir.as_deref()))
        }
        ContextMenu::Background { at, dir } => (*at, background_menu(win, dir.as_deref())),
        ContextMenu::SidebarPlace {
            at,
            key,
            location,
            is_bookmark,
            device_id,
            is_hidden,
            ..
        } => {
            let device = device_id
                .as_deref()
                .and_then(|id| devices.iter().find(|dev| dev.id == id));
            (
                *at,
                sidebar_place_menu(
                    win,
                    key,
                    location.as_ref(),
                    device,
                    *is_bookmark,
                    *is_hidden,
                    trash_full,
                ),
            )
        }
        ContextMenu::Crumb { at, location } => (*at, crumb_menu(win_id, location)),
        ContextMenu::Tab { at, index } => (*at, tab_context_menu(win, *index)),
        ContextMenu::Drop {
            at,
            dest,
            sources,
            movable,
            ..
        } => (*at, drop_context_menu(win_id, dest, sources, *movable)),
        ContextMenu::SidebarEmpty { at } => (*at, sidebar_empty_menu(win)),
        ContextMenu::DesktopPlace { at, special } => (
            *at,
            desktop_place_menu(win_id, special, devices, trash_full),
        ),
        ContextMenu::ComputerTile {
            at,
            device,
            is_hidden,
        } => (*at, computer_tile_menu(win_id, device, *is_hidden)),
    }
}

fn build_context_menu(
    win: &WindowState,
    ctx: &ContextMenu,
    devices: &[DiskDevice],
    trash_full: bool,
) -> View<Message> {
    let (at, sections) = context_menu_sections(win, ctx, devices, trash_full);
    menu_at(at, true, menu(sections), Message::DismissMenu(win.id))
}

/// Validate an archive stem together with its format `extension` inside `dir`.
pub(crate) fn validate_archive_name(dir: &Path, name: &str, extension: &str) -> Verdict {
    let trimmed = name.trim();
    let stem_verdict = naming::validate(trimmed, None, false, None);
    if matches!(stem_verdict, Verdict::Error(_)) {
        return stem_verdict;
    }
    let full = format!("{trimmed}{extension}");
    if let Verdict::Error(err) = naming::validate(&full, None, false, naming::name_max(dir)) {
        return Verdict::Error(err);
    }
    stem_verdict
}

/// Validate every target name in a batch rename and reject duplicate target paths.
pub(crate) fn validate_batch_renames(
    entries: &[FileEntry],
    pairs: &[(String, String)],
) -> Option<String> {
    let mut targets: HashSet<(PathBuf, &str)> = HashSet::with_capacity(entries.len());
    for (entry, (_, new_name)) in entries.iter().zip(pairs) {
        let parent = entry.path.parent().unwrap_or_else(|| Path::new("/"));
        if let Verdict::Error(msg) = naming::validate(
            new_name,
            Some(&entry.name),
            entry.is_dir,
            naming::name_max(parent),
        ) {
            return Some(msg);
        }
        if !targets.insert((parent.to_path_buf(), new_name.as_str())) {
            return Some(tr!("an-item-with-this-name-already"));
        }
    }
    None
}

/// Compute `(old_name, new_name)` pairs for Batch Rename live preview and execution.
#[expect(clippy::too_many_arguments, reason = "batch rename parameters")]
pub fn compute_batch_renames(
    entries: &[crate::file_utils::FileEntry],
    mode: usize,
    find: &str,
    replace: &str,
    add_text: &str,
    at_end: bool,
    prefix: &str,
    start: u32,
    pad: usize,
) -> Vec<(String, String)> {
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let old = e.name.clone();
            let new = match mode {
                0 => {
                    if find.is_empty() {
                        old.clone()
                    } else {
                        old.replace(find, replace)
                    }
                }
                1 => {
                    if add_text.is_empty() {
                        old.clone()
                    } else if at_end {
                        let (stem, ext) = naming::split_stem_ext(&old, e.is_dir);
                        format!("{stem}{add_text}{ext}")
                    } else {
                        format!("{add_text}{old}")
                    }
                }
                _ => {
                    let num = start.saturating_add(i as u32);
                    let formatted = format!("{num:0>pad$}");
                    let (_, ext) = naming::split_stem_ext(&old, e.is_dir);
                    format!("{prefix}{formatted}{ext}")
                }
            };
            (old, new)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_entry(dir: &Path, name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            path: dir.join(name),
            name: name.to_owned(),
            display_name: name.to_owned(),
            is_dir,
            ..Default::default()
        }
    }

    #[test]
    fn name_exists_in_detects_broken_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/nonexistent/spiral-target", dir.path().join("dangling"))
            .unwrap();
        assert!(
            name_exists_in(dir.path(), "dangling", &[]),
            "broken symlinks occupy a directory entry and must be reported as existing"
        );
    }

    #[test]
    fn validate_batch_renames_rejects_invalid_names_and_collisions_but_allows_swaps() {
        let dir = tempfile::tempdir().unwrap();
        let entries = vec![
            test_entry(dir.path(), "a.txt", false),
            test_entry(dir.path(), "b.txt", false),
        ];

        assert!(
            validate_batch_renames(
                &entries,
                &[
                    ("a.txt".into(), "b.txt".into()),
                    ("b.txt".into(), "a.txt".into()),
                ]
            )
            .is_none()
        );

        for bad in ["", ".", "..", "sub/a.txt", "bad\0name"] {
            assert!(
                validate_batch_renames(
                    &entries,
                    &[
                        ("a.txt".into(), bad.into()),
                        ("b.txt".into(), "b.txt".into()),
                    ]
                )
                .is_some(),
                "expected error for batch target {bad:?}"
            );
        }

        assert!(
            validate_batch_renames(
                &entries,
                &[
                    ("a.txt".into(), "same.txt".into()),
                    ("b.txt".into(), "same.txt".into()),
                ]
            )
            .is_some()
        );

        assert!(
            validate_batch_renames(
                &entries,
                &[
                    ("a.txt".into(), "a.txt".into()),
                    ("b.txt".into(), "a.txt".into()),
                ]
            )
            .is_some()
        );
    }

    #[test]
    fn validate_archive_name_checks_stem_and_full_length() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            validate_archive_name(dir.path(), "Backup", ".tar.zst"),
            Verdict::Ok
        );
        for bad in ["", "   ", ".", "..", "../escape", "a/b", "a\0b"] {
            assert!(
                matches!(
                    validate_archive_name(dir.path(), bad, ".zip"),
                    Verdict::Error(_)
                ),
                "expected error for archive name {bad:?}"
            );
        }
        assert!(matches!(
            validate_archive_name(dir.path(), ".hidden", ".zip"),
            Verdict::Warning(_)
        ));
        if let Some(max) = naming::name_max(dir.path()) {
            let over = "x".repeat(max);
            assert!(matches!(
                validate_archive_name(dir.path(), &over, ".tar.zst"),
                Verdict::Error(_)
            ));
        }
    }

    #[test]
    fn folder_chooser_rows_follow_density_tiers() {
        use crate::ui::views::tests::StyleProbe;
        use meridian_toolkit::Density;
        use meridian_toolkit::testing::Driver;

        let dir_path = PathBuf::from("/tmp/sub");
        let entry = FileEntry {
            path: dir_path.clone(),
            name: "sub".into(),
            display_name: "sub".into(),
            is_dir: true,
            ..FileEntry::default()
        };

        for density in Density::ALL {
            let entries = vec![entry.clone()];
            let choices = meridian_style::Choices {
                density,
                ..meridian_style::Choices::default()
            };
            let driver = Driver::with_size(520.0, 420.0, |_| {
                StyleProbe::new(choices, move || {
                    folder_chooser_dialog(
                        WindowId(1),
                        Choosing::CopyTo,
                        Path::new("/tmp"),
                        &entries,
                        Some(0),
                        false,
                    )
                })
            });
            let expected = density.metrics().table_row;
            let row = driver
                .drawn_background_of_key(&dir_path)
                .expect("selected folder chooser row drawn");
            assert!(
                (row.rect.height - expected).abs() < 0.5,
                "{density:?}: folder chooser row height {} != table_row {expected}",
                row.rect.height
            );
        }
    }

    #[test]
    fn tag_dot_tick_foreground_uses_wcag_luminance_for_bright_swatches() {
        let dark_ink = [0.0, 0.0, 0.0, 0.8];
        let white_ink = [1.0, 1.0, 1.0, 1.0];
        for bright in ["yellow", "green", "orange", "#f6d32d", "#57e389", "#ffa348"] {
            assert_eq!(
                tag_tick_foreground(tags::rgba(bright)),
                dark_ink,
                "bright swatch {bright} must use dark tick ink for WCAG contrast"
            );
        }
        for dark in ["red", "blue", "purple", "gray"] {
            assert_eq!(
                tag_tick_foreground(tags::rgba(dark)),
                white_ink,
                "dark swatch {dark} must use white tick ink"
            );
        }
    }
}
