//! Single-item and multi-item Properties dialog pages.

use crate::tr;
use crate::ui::state::DiskPage;
use crate::ui::state::Message;
use crate::ui::state::WindowId;
use meridian_style::DIM;
use meridian_toolkit::Align;
use meridian_toolkit::Axis;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Role;
use meridian_toolkit::Spring;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::button;
use meridian_toolkit::column;
use meridian_toolkit::combo_row;
use meridian_toolkit::dialog;
use meridian_toolkit::empty;
use meridian_toolkit::form_dialog;
use meridian_toolkit::grid;
use meridian_toolkit::icon_button;
use meridian_toolkit::label;
use meridian_toolkit::level_bar;
use meridian_toolkit::list_row;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::row;
use meridian_toolkit::scroll;
use meridian_toolkit::section;
use meridian_toolkit::sections;
use meridian_toolkit::stack;
use meridian_toolkit::switch_row;
use meridian_toolkit::themed_icon;
use meridian_toolkit::view_switcher;

fn properties_general_facts(
    win_id: WindowId,
    entry: &crate::entry::FileEntry,
    facts: Option<&crate::metadata::Facts>,
    dir_summary: Option<(u64, usize)>,
    clock_24h: bool,
) -> Vec<PropFact> {
    let size_text = if entry.is_dir {
        match dir_summary {
            Some((bytes, count)) => format!(
                "{} ({})",
                crate::prefs::size(bytes),
                crate::format::format_item_count(count)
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
            crate::format::folder_shown(parent),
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
            crate::format::folder_shown(orig_dir),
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
    entry: &crate::entry::FileEntry,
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
    entry: &crate::entry::FileEntry,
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
                crate::format::access_level(mode, shift, is_dir),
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
pub(super) fn build_properties(
    win_id: WindowId,
    entry: &crate::entry::FileEntry,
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
                if crate::launch::find_program_in_path(crate::disks::DISK_TOOL).is_some() =>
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
pub(super) fn build_multi_properties(
    win_id: WindowId,
    entries: &[crate::entry::FileEntry],
    summary: Option<(u64, usize)>,
) -> View<Message> {
    let first_type = entries
        .first()
        .map(crate::entry::FileEntry::type_description);
    let kind = match first_type {
        Some(t) if entries.iter().all(|e| e.type_description() == t) => t,
        _ => tr!("mixed"),
    };
    let size_text = match summary {
        Some((bytes, count)) => format!(
            "{} ({})",
            crate::prefs::size(bytes),
            crate::format::format_item_count(count)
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
            crate::format::folder_shown(dir),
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
pub(super) fn enclosed_access(
    win_id: WindowId,
    entry: &crate::entry::FileEntry,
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
