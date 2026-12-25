//! Right info sidebar (Details panel, toggled with F8).

use crate::tr;
use meridian_style::DIM;
use meridian_toolkit::{
    Align, Axis, Font, Insets, Paint, Role, Spring, View, Widget, WidgetAccess, WidgetInput,
    WidgetLayout, WidgetLook, WidgetMotion, button, column, empty, fitted_picture, icon_button,
    label, overlay, row, scroll, swatch, themed_icon, wrap_box,
};

use crate::file_utils::FileEntry;
use crate::tags;
use crate::ui::state::{Message, WindowId, WindowState};

/// How large the folder's or file's icon, or its picture, is; the icon of
/// several files is half that.
const ICON: f32 = 128.0;

pub fn build(
    win: &WindowState,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    clock_24h: bool,
) -> View<Message> {
    let win_id = win.id;
    let pane = win.pane();
    let selected = pane.selected_entries();

    let content: View<Message> = match selected.as_slice() {
        [] => folder_summary(pane),
        [entry] => single_entry(
            win_id,
            entry,
            thumbnails,
            win.details_facts.as_deref(),
            clock_24h,
        ),
        many => multi_summary(many),
    };

    let has_props = !selected.is_empty() || pane.location.as_path().is_some();
    let props_footer = has_props.then(|| {
        column![
            divider(),
            button(tr!("properties"))
                .on_press(Message::OpenProperties(win_id, None))
                .expand_width()
                .margin(Insets::all(12.0)),
        ]
    });

    column![
        scroll(Axis::Down, content.margin(Insets::all(16.0))).expand(),
        ..props_footer,
    ]
    .expand()
    .into()
}

fn folder_summary(pane: &crate::ui::state::PaneState) -> View<Message> {
    // The Computer page lists drives, not files: its name is all there is
    // to say of it.
    let counted = pane.location != crate::location::Location::Computer;
    let entries = pane.visible_entries();
    let count = entries.len() as u32;
    let count_text = tr!("count-item", count = count);
    let total_size: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();

    column![
        themed_icon(
            [pane.location.icon_name().to_owned(), "folder".to_owned()],
            ICON
        )
        .align(Align::Center, Align::Start),
        label(pane.location.display_name())
            .font(Font::TITLE)
            .wrap()
            .centered()
            .align(Align::Center, Align::Start),
        ..counted.then(|| label(count_text)
            .opacity(DIM)
            .align(Align::Center, Align::Start)),
        ..if total_size > 0 {
            Some(
                label(crate::prefs::size(total_size))
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .align(Align::Center, Align::Start),
            )
        } else {
            None
        },
    ]
    .spacing(8.0)
    .into()
}

fn multi_summary(entries: &[&FileEntry]) -> View<Message> {
    let count = entries.len() as u32;
    let title = tr!("count-item-selected", count = count);
    let total_size: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();
    let folders = entries.iter().filter(|e| e.is_dir).count();
    let files = entries.len() - folders;
    let mut rows = Vec::new();
    if files > 0 {
        rows.push(detail_row(tr!("size"), crate::prefs::size(total_size)));
    }
    if folders > 0 {
        rows.push(detail_row(tr!("folders"), folders.to_string()));
    }
    if files > 0 {
        rows.push(detail_row(tr!("files"), files.to_string()));
    }
    column![
        themed_icon(
            ["document-multiple".to_owned(), "text-x-generic".to_owned()],
            ICON / 2.0,
        )
        .align(Align::Center, Align::Start),
        label(title)
            .font(Font::TITLE)
            .centered()
            .align(Align::Center, Align::Start),
        divider(),
        column(rows).spacing(10.0),
    ]
    .spacing(12.0)
    .into()
}

fn single_entry(
    win_id: WindowId,
    entry: &FileEntry,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    facts: Option<&crate::metadata::Facts>,
    clock_24h: bool,
) -> View<Message> {
    let preview: View<Message> = if entry.is_dir && entry.thumbnail.is_some() {
        crate::ui::views::file_icon(entry, None, ICON, 12.0).align(Align::Center, Align::Start)
    } else if let Some(pictured) = thumbnails.thumbnail_for(entry).or_else(|| {
        (entry.mime_type.starts_with("image/") && entry.size <= crate::prefs::thumbnail_limit())
            .then(|| entry.path.clone())
    }) {
        fitted_picture(pictured)
            .min_size(ICON, ICON)
            .radius(12.0)
            .align(Align::Center, Align::Start)
    } else {
        themed_icon(entry.icon_names(), ICON)
            .align(Align::Center, Align::Start)
            .into()
    };

    let star_btn = icon_button(
        if entry.is_starred {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        },
        if entry.is_starred {
            tr!("remove-from-favorites")
        } else {
            tr!("add-to-favorites")
        },
    )
    .flat()
    .small()
    .on_press(Message::ToggleStar(win_id, entry.path.clone()));

    let mut rows = vec![
        detail_row(tr!("type"), entry.type_description()),
        detail_row(
            tr!("size"),
            if entry.is_dir {
                entry
                    .item_count
                    .map_or_else(|| tr!("folder"), crate::file_utils::format_item_count)
            } else {
                crate::prefs::size(entry.size)
            },
        ),
    ];
    if let Some(modified) = &entry.modified {
        rows.push(detail_row(
            tr!("modified"),
            crate::prefs::date(modified, clock_24h),
        ));
    }
    if let Some(created) = &entry.created {
        rows.push(detail_row(
            tr!("created"),
            crate::prefs::date(created, clock_24h),
        ));
    }
    if let Some(target) = &entry.symlink_target {
        rows.push(detail_row(tr!("link-target"), target.display().to_string()));
    }
    if let Some(orig) = &entry.trash_original {
        rows.push(detail_row(
            tr!("original-location"),
            crate::file_utils::folder_shown(orig),
        ));
    }
    rows.push(detail_row(tr!("permissions"), entry.permissions_string()));

    let meta_rows: Vec<View<Message>> = facts
        .map(|f| {
            f.rows(clock_24h)
                .into_iter()
                .map(|(k, v)| detail_row(k, v))
                .collect()
        })
        .unwrap_or_default();
    let tag_section = entry_tag_section(win_id, entry);

    column![
        preview,
        row![
            label(entry.display_name.clone())
                .font(Font::HEADING)
                .wrap()
                .expand_width()
                .align(Align::Start, Align::Center),
            star_btn,
        ]
        .spacing(6.0),
        divider(),
        column(rows).spacing(10.0),
        ..if meta_rows.is_empty() {
            None
        } else {
            Some(column![divider(), column(meta_rows).spacing(10.0)].spacing(12.0))
        },
        ..tag_section.map(|t| column![divider(), t].spacing(12.0)),
    ]
    .spacing(12.0)
    .into()
}

fn entry_tag_section(win_id: WindowId, entry: &FileEntry) -> Option<View<Message>> {
    tags::enabled().then(|| {
        let pills: Vec<View<Message>> = tags::all()
            .into_iter()
            .map(|tag| {
                let active = entry.tags.iter().any(|t| t == &tag.name);
                let dot = swatch(tags::rgba(&tag.color))
                    .min_size(10.0, 10.0)
                    .max_width(10.0)
                    .max_height(10.0)
                    .center()
                    .radius(meridian_style::control_radius(10.0));
                let item = overlay![dot]
                    .min_size(24.0, 24.0)
                    .radius(meridian_style::control_radius(24.0))
                    .border(
                        if active { 2.0 } else { 1.0 },
                        if active {
                            meridian_toolkit::paint::ACCENT
                        } else {
                            Paint::Foreground(0.15)
                        },
                    )
                    .color_transition(Spring::QUICK)
                    .press_scale()
                    .tooltip(tag.name.clone())
                    .accessible_name(tag.name.clone())
                    .role(Role::Button)
                    .toggled(active)
                    .on_press(Message::TagFiles(
                        win_id,
                        vec![entry.path.clone()],
                        tag.name.clone(),
                        !active,
                    ));
                item.key(("dt", tag.name)).into()
            })
            .collect();
        column![
            label(tr!("tags")).font(Font::SMALL).opacity(DIM),
            wrap_box(pills).spacing(6.0),
        ]
        .spacing(6.0)
        .into()
    })
}

fn detail_row(title: String, value: String) -> View<Message> {
    column![
        label(title).font(Font::SMALL).opacity(DIM),
        label(value).wrap().selectable(),
    ]
    .spacing(2.0)
    .into()
}

fn divider() -> View<Message> {
    empty()
        .min_size(0.0, 1.0)
        .background(Paint::Foreground(meridian_style::LINE))
        .expand_width()
}
