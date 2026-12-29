//! Dialogs (Preferences, Properties, Space Preview, Rename, Batch Rename, Compress,
//! Folder Chooser, Open With, Unlock, Conflict, Jobs) and context menus.

pub mod appimage_settings;
pub(super) mod context_menus;
pub mod file_forms;
pub(super) mod item_menu;
mod preferences;
mod properties;
pub(crate) mod secondary;

use crate::dbus::connect::ConnectDevice;
use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::naming::Verdict;
use crate::tr;
use crate::ui::jobs;
use crate::ui::jobs::Asking;
use crate::ui::state::Choosing;
use crate::ui::state::Message;
use crate::ui::state::ToastAction;
use crate::ui::state::ToastNotice;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;
use crate::ui::state::WindowState;
use context_menus::build_context_menu;
use file_forms::batch_rename_dialog;
use file_forms::compress_dialog;
use file_forms::folder_chooser_dialog;
use file_forms::new_file_dialog;
use file_forms::new_folder_dialog;
use file_forms::rename_dialog;
use meridian_style::DIM;
use meridian_toolkit::Align;
use meridian_toolkit::Axis;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Paint;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::button;
use meridian_toolkit::column;
use meridian_toolkit::dialog;
use meridian_toolkit::grid;
use meridian_toolkit::icon_button;
use meridian_toolkit::label;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::scrim;
use meridian_toolkit::scroll;
use meridian_toolkit::themed_icon;
use preferences::build_preferences;
use properties::build_multi_properties;
use properties::build_properties;
use properties::enclosed_access;
use secondary::build_secondary_dialog;
use std::path::Path;

fn dlg_insets() -> Insets {
    Insets {
        top: 0.0,
        right: 20.0,
        bottom: 16.0,
        left: 20.0,
    }
}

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
    connect_devices: &[ConnectDevice],
    trash_full: bool,
    clock_24h: bool,
) -> Vec<View<Message>> {
    let mut out = Vec::new();
    let win_id = win.id;

    if let Some(menu_state) = &win.context_menu {
        out.push(build_context_menu(
            win,
            menu_state,
            devices,
            connect_devices,
            trash_full,
        ));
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
        | WindowDialog::AppImageOpen { .. }
        | WindowDialog::ConfirmUninstallAppImage { .. }
        | WindowDialog::RemoveTag { .. } => "confirm",
        WindowDialog::AppImageSettings(_) => "appimage-settings",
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
        WindowDialog::AppImageOpen { name, .. } => tr!("open-appimage-title", name = name.as_str()),
        WindowDialog::AppImageSettings(state) => {
            tr!(
                "appimage-settings-title",
                name = state.display_name.as_str()
            )
        }
        WindowDialog::ConfirmUninstallAppImage { name, .. } => {
            tr!("uninstall-appimage-title", name = name.as_str())
        }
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
    connect_devices: &[ConnectDevice],
    trash_full: bool,
    preview_size: Option<(f32, f32)>,
    clock_24h: bool,
) -> (Vec<View<Message>>, Option<View<Message>>, Vec<DesktopCard>) {
    let win_id = win.id;
    let mut over = Vec::new();
    if let Some(menu_state) = &win.context_menu {
        over.push(build_context_menu(
            win,
            menu_state,
            devices,
            connect_devices,
            trash_full,
        ));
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
            item_drop_ins,
        } => build_preferences(win_id, *page, query, terminals, displays, item_drop_ins),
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
            error,
            selected,
            loading,
            ..
        } => folder_chooser_dialog(
            win_id,
            *purpose,
            current,
            entries,
            error.as_deref(),
            *selected,
            *loading,
        ),
        _ => build_secondary_dialog(win_id, dlg),
    }
}

fn name_exists_in(dir: &Path, name: &str, entries: &[FileEntry]) -> bool {
    // Avoid synchronous FUSE stat calls on the UI thread while typing in remote folders.
    if crate::disks::is_local_path(dir) {
        dir.join(name).symlink_metadata().is_ok()
    } else {
        entries.iter().any(|entry| entry.name == name)
    }
}

#[cfg(test)]
mod tests;
