//! Secondary modal dialogs: Open With, Unlock, device notices, view options, and tags.

use super::dlg_insets;
use super::file_forms::appimage_open_dialog;
use super::file_forms::confirm_delete_dialog;
use super::file_forms::confirm_empty_trash_dialog;
use super::file_forms::confirm_uninstall_appimage_dialog;
use super::file_forms::remove_tag_dialog;
use super::file_forms::trust_executable_dialog;
use crate::disks::DiskDevice;
use crate::tags;
use crate::tr;
use crate::ui::state::DeviceBusyAction;
use crate::ui::state::Message;
use crate::ui::state::NamedPlace;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;
use meridian_desktop::DesktopEntry;
use meridian_style::DIM;
use meridian_toolkit::Align;
use meridian_toolkit::Answer;
use meridian_toolkit::Font;
use meridian_toolkit::Paint;
use meridian_toolkit::Role;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::WidgetMotion;
use meridian_toolkit::alert;
use meridian_toolkit::card_list;
use meridian_toolkit::color_chooser;
use meridian_toolkit::column;
use meridian_toolkit::combo_row;
use meridian_toolkit::desktop_icon;
use meridian_toolkit::dialog;
use meridian_toolkit::empty;
use meridian_toolkit::entry;
use meridian_toolkit::entry_row;
use meridian_toolkit::form_dialog;
use meridian_toolkit::icon;
use meridian_toolkit::label;
use meridian_toolkit::list_row;
use meridian_toolkit::overlay;
use meridian_toolkit::parse_hex;
use meridian_toolkit::password_entry;
use meridian_toolkit::row;
use meridian_toolkit::search_entry;
use meridian_toolkit::section;
use meridian_toolkit::sections;
use meridian_toolkit::switch_row;
use meridian_toolkit::themed_icon;

/// How tall the list of apps to open files with is.
const APP_LIST_HEIGHT: f32 = 300.0;

pub(super) fn build_secondary_dialog(win_id: WindowId, dlg: &WindowDialog) -> View<Message> {
    match dlg {
        WindowDialog::ConfirmDelete { paths } => confirm_delete_dialog(win_id, paths),
        WindowDialog::ConfirmEmptyTrash => confirm_empty_trash_dialog(win_id),
        WindowDialog::TrustExecutable { path, name, runs } => {
            trust_executable_dialog(win_id, path, name, runs.as_deref())
        }
        WindowDialog::AppImageOpen { path, name } => appimage_open_dialog(win_id, path, name),
        WindowDialog::AppImageSettings(state) => {
            super::appimage_settings::appimage_settings_dialog(win_id, state)
        }
        WindowDialog::ConfirmUninstallAppImage { name, .. } => {
            confirm_uninstall_appimage_dialog(win_id, name)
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
    let columns = crate::format::optional_columns()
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
    let kinds = crate::format::caption_kinds();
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

pub(super) fn tag_tick_foreground(rgba: [f32; 4]) -> [f32; 4] {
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
