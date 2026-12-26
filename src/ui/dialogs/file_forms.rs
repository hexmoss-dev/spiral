//! File creation, rename, batch rename, archive, and folder chooser dialogs.

use super::dlg_insets;
use super::name_exists_in;
use super::verdict_info;
use super::verdict_note;
use crate::entry::FileEntry;
use crate::naming;
use crate::naming::Verdict;
use crate::tr;
use crate::ui::state::Choosing;
use crate::ui::state::Message;
use crate::ui::state::WindowId;
use meridian_style::DIM;
use meridian_toolkit::Align;
use meridian_toolkit::Answer;
use meridian_toolkit::Axis;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Steps;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::alert;
use meridian_toolkit::button;
use meridian_toolkit::column;
use meridian_toolkit::combo_row;
use meridian_toolkit::entry;
use meridian_toolkit::entry_row;
use meridian_toolkit::form_dialog;
use meridian_toolkit::icon_button;
use meridian_toolkit::label;
use meridian_toolkit::overlay;
use meridian_toolkit::row;
use meridian_toolkit::scroll;
use meridian_toolkit::spin_row;
use meridian_toolkit::spinner;
use meridian_toolkit::switch_row;
use meridian_toolkit::themed_icon;
use meridian_toolkit::view_switcher;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

pub(super) fn confirm_delete_dialog(win_id: WindowId, paths: &[PathBuf]) -> View<Message> {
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

pub(super) fn confirm_empty_trash_dialog(win_id: WindowId) -> View<Message> {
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

pub(super) fn trust_executable_dialog(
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

pub(super) fn appimage_open_dialog(win_id: WindowId, path: &Path, name: &str) -> View<Message> {
    let folder = tr!("applications");
    let actions = column![
        button(tr!("install-and-run"))
            .large()
            .suggested()
            .expand_width()
            .on_press(Message::InstallAppImage(win_id, path.to_path_buf(), true))
            .key("appimage-install-and-run"),
        button(tr!("run-once"))
            .large()
            .expand_width()
            .on_press(Message::RunAppImageOnce(win_id, path.to_path_buf()))
            .key("appimage-run-once"),
    ]
    .spacing(10.0);
    alert(tr!("open-appimage-title", name = name))
        .body(tr!("open-appimage-body", name = name, folder = &folder))
        .content(actions)
        .answer(tr!("cancel"), Answer::Plain, Message::DismissDialog(win_id))
        .no_scrim()
        .into()
}

pub(super) fn confirm_uninstall_appimage_dialog(win_id: WindowId, name: &str) -> View<Message> {
    alert(tr!("uninstall-appimage-title", name = name))
        .body(tr!("uninstall-appimage-body", name = name))
        .answer(tr!("cancel"), Answer::Plain, Message::DismissDialog(win_id))
        .answer(
            tr!("uninstall-appimage"),
            Answer::Destructive,
            Message::ConfirmUninstallAppImage(win_id),
        )
        .no_scrim()
        .into()
}

pub(super) fn remove_tag_dialog(win_id: WindowId, name: &str, carriers: usize) -> View<Message> {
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

/// Asks for the name of a folder to make in `dir`.
pub(super) fn new_folder_dialog(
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
pub(super) fn new_file_dialog(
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
pub(super) fn rename_dialog(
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
pub(super) fn batch_rename_dialog(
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
pub(super) fn compress_dialog(
    win_id: WindowId,
    dir: &Path,
    name: &str,
    format_idx: usize,
) -> View<Message> {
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
pub(super) fn folder_chooser_dialog(
    win_id: WindowId,
    purpose: Choosing,
    current: &Path,
    entries: &[FileEntry],
    error: Option<&str>,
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
    } else if let Some(err) = error {
        overlay![
            column![
                label(tr!("could-not-open-folder")).font(Font::HEADING),
                label(err.to_owned()).font(Font::SMALL).opacity(DIM).wrap(),
            ]
            .spacing(4.0)
            .align(Align::Center, Align::Center)
        ]
        .min_size(0.0, 120.0)
        .into()
    } else if dir_rows.is_empty() {
        overlay![
            label(tr!("folder-is-empty"))
                .opacity(DIM)
                .align(Align::Center, Align::Center)
        ]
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
    entries: &[crate::entry::FileEntry],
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
