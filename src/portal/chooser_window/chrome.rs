//! Chooser toolbar, sidebar, overlays, footer, and modal dialogs.

use super::ChooserSession;
use super::Message;
use super::Mode;
use super::SIDEBAR_SECTIONS;
use super::SIDEBAR_SPACING;
use super::views::chooser_list_area;
use crate::disks::DiskDevice;
use crate::enums::SortKey;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::naming::Verdict;
use crate::tr;
use meridian_style::DIM;
use meridian_style::DISABLED;
use meridian_toolkit::Align;
use meridian_toolkit::Answer;
use meridian_toolkit::Body;
use meridian_toolkit::Crumb;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Keystroke;
use meridian_toolkit::Keysym;
use meridian_toolkit::MenuItem;
use meridian_toolkit::Modifiers;
use meridian_toolkit::Page;
use meridian_toolkit::Paint;
use meridian_toolkit::Spring;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::WidgetMotion;
use meridian_toolkit::alert;
use meridian_toolkit::button;
use meridian_toolkit::capsule;
use meridian_toolkit::column;
use meridian_toolkit::combo_row;
use meridian_toolkit::dropdown;
use meridian_toolkit::empty;
use meridian_toolkit::entry;
use meridian_toolkit::entry_row;
use meridian_toolkit::form_dialog;
use meridian_toolkit::icon_button;
use meridian_toolkit::label;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::path_bar;
use meridian_toolkit::row;
use meridian_toolkit::sidebar;
use meridian_toolkit::sidebar_item;
use meridian_toolkit::sidebar_title;
use meridian_toolkit::switch_row;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

fn chooser_toolbar_middle(s: &ChooserSession) -> View<Message> {
    let id = s.id;
    if s.search_open {
        return crate::ui::toolbar::search_pill(
            &s.search_text,
            tr!("search-folder"),
            move |t| Message::SearchInput(id, t),
            Message::SearchInput(id, String::new()),
            Message::ToggleSearch(id),
            ("search-bar", id),
        );
    }
    if let Some(typed) = &s.location_input {
        return crate::ui::toolbar::location_edit_row(
            typed,
            s.location_completion.as_deref(),
            move |t| Message::EditLocationInput(id, t),
            Message::SubmitLocation(id),
            Message::CancelEditLocation(id),
            ("location-bar", id),
        );
    }
    let crumbs: Vec<Crumb<Message>> = s
        .location
        .crumbs()
        .into_iter()
        .map(|(ic, name, target)| {
            let crumb = Crumb::new(name, Message::Navigate(id, target));
            match ic {
                Some(ic) => crumb.icon(ic),
                None => crumb,
            }
        })
        .collect();
    let edit = icon_button("document-edit-symbolic", tr!("edit-location"))
        .active(false)
        .on_press(Message::StartEditLocation(id));
    row![
        path_bar(crumbs).key("path-bar"),
        capsule([edit]).overflow_priority(u32::MAX - 1),
    ]
    .spacing(8.0)
    .max_width(460.0)
    .align(Align::Center, Align::Center)
    .on_overflow(move |left| Message::EditLeftOut(id, !left.is_empty()))
    .key("path-bar-row")
    .into()
}

pub(super) fn chooser_sidebar_places(
    id: u64,
    active_location: &Location,
    is_hidden: &impl Fn(&str) -> bool,
) -> (Vec<View<Message>>, Vec<View<Message>>) {
    let place_row = |icon: &str, name: String, location: Location| {
        let key = location.to_uri();
        sidebar_item(
            icon,
            name,
            *active_location == location,
            Message::Navigate(id, location),
        )
        .key(key)
    };
    let places: Vec<View<Message>> = if is_hidden("section:places") {
        Vec::new()
    } else {
        crate::ui::sidebar::places(false)
            .into_iter()
            .filter(|(_, _, location)| {
                *location != Location::Trash && !is_hidden(&location.to_uri())
            })
            .map(|(icon, name, location)| place_row(icon, name, location))
            .collect()
    };
    let marked: Vec<View<Message>> = if is_hidden("section:bookmarks") {
        Vec::new()
    } else {
        crate::ui::sidebar::bookmarked()
            .into_iter()
            .filter(|(_, _, location, _)| !is_hidden(&location.to_uri()))
            .map(|(icon, name, location, _)| place_row(icon, name, location))
            .collect()
    };
    (places, marked)
}

pub(super) fn chooser_sidebar_devices(
    id: u64,
    active_location: &Location,
    devices: &[DiskDevice],
    is_hidden: &impl Fn(&str) -> bool,
) -> Vec<View<Message>> {
    if is_hidden("section:devices") {
        return Vec::new();
    }
    let use_network = crate::prefs::use_network();
    let mut seen_keys = HashMap::new();
    devices
        .iter()
        .filter(|dev| {
            !dev.is_system
                && !dev.is_saved_server
                && (dev.group != crate::disks::DeviceGroup::Network || use_network)
                && !is_hidden(&dev.id)
        })
        .map(|dev| {
            let chosen = dev
                .mount_point
                .as_ref()
                .is_some_and(|mp| *active_location == Location::Path(mp.clone()));
            let row_key = crate::disks::unique_device_key(&dev.id, &mut seen_keys);
            let row = sidebar_item(
                crate::ui::sidebar::device_symbol(dev),
                dev.name.clone(),
                chosen,
                Message::ActivateDevice(id, Box::new(dev.clone())),
            )
            .tooltip(dev.tooltip())
            .key(("dev", row_key));
            if dev.is_mounted {
                row
            } else {
                row.opacity(DISABLED)
            }
        })
        .collect()
}

fn chooser_sidebar_tags(
    id: u64,
    active_location: &Location,
    opening: bool,
    sidebar_row: f32,
    is_hidden: &impl Fn(&str) -> bool,
) -> Vec<View<Message>> {
    if !(opening && crate::prefs::views().use_tags && !is_hidden("section:tags")) {
        return Vec::new();
    }
    crate::tags::all()
        .into_iter()
        .filter(|tag| !is_hidden(&Location::Tag(tag.name.clone()).to_uri()))
        .map(|tag| {
            let location = Location::Tag(tag.name.clone());
            let chosen = *active_location == location;
            let content = crate::ui::sidebar::tag_content(&tag);
            let item = overlay![if chosen {
                content.foreground(paint::ACCENT_TEXT)
            } else {
                content
            }]
            .min_size(0.0, sidebar_row)
            .radius(8.0)
            .hover_background(paint::LIST_ROW_HOVER)
            .pressed_background(paint::LIST_ROW_PRESSED)
            .on_press(Message::Navigate(id, location))
            .accessible_name(tag.name.clone())
            .key(("tag", tag.name));
            if chosen {
                item.background(Paint::Foreground(0.1)).into()
            } else {
                item.into()
            }
        })
        .collect()
}

struct ChooserSidebarKey {
    id: u64,
    location: Location,
    opening: bool,
    devices: Rc<Vec<DiskDevice>>,
    prefs_gen: u64,
    bookmarks_gen: u64,
    user_dirs_gen: u64,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserSidebarKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.location == other.location
            && self.opening == other.opening
            && Rc::ptr_eq(&self.devices, &other.devices)
            && self.prefs_gen == other.prefs_gen
            && self.bookmarks_gen == other.bookmarks_gen
            && self.user_dirs_gen == other.user_dirs_gen
            && self.density == other.density
    }
}

fn render_chooser_sidebar(key: &ChooserSidebarKey) -> View<Message> {
    let hidden = crate::prefs::hidden_places();
    let is_hidden = |k: &str| hidden.iter().any(|h| h == k);
    let (places, marked) = chooser_sidebar_places(key.id, &key.location, &is_hidden);
    let disks = chooser_sidebar_devices(key.id, &key.location, key.devices.as_slice(), &is_hidden);
    let tagged = chooser_sidebar_tags(
        key.id,
        &key.location,
        key.opening,
        key.density.metrics().sidebar_row,
        &is_hidden,
    );
    let mut sections: Vec<View<Message>> = Vec::new();
    for (sec_key, title, rows) in [
        ("sec-places", tr!("places"), places),
        ("sec-bookmarks", tr!("bookmarks"), marked),
        ("sec-devices", tr!("devices"), disks),
        ("sec-tags", tr!("tags"), tagged),
    ] {
        if !rows.is_empty() {
            sections.push(
                column([sidebar_title(title)].into_iter().chain(rows))
                    .spacing(SIDEBAR_SPACING)
                    .animate(Spring::SWIFT)
                    .key(sec_key)
                    .into(),
            );
        }
    }
    column(sections).spacing(SIDEBAR_SECTIONS).into()
}

pub(super) fn chooser_sidebar(s: &ChooserSession, devices: &Rc<Vec<DiskDevice>>) -> View<Message> {
    let key = ChooserSidebarKey {
        id: s.id,
        location: s.location.clone(),
        opening: matches!(s.mode, Mode::Open { .. }),
        devices: Rc::clone(devices),
        prefs_gen: crate::prefs::generation(),
        bookmarks_gen: crate::bookmarks::generation(),
        user_dirs_gen: crate::entry::user_dirs_generation(),
        density: meridian_toolkit::density(),
    };
    let content = memo(key, render_chooser_sidebar);
    sidebar(std::iter::once((content, Vec::new())))
        .expand()
        .into()
}

fn chooser_sort_items(s: &ChooserSession) -> Vec<MenuItem<Message>> {
    let id = s.id;
    [
        (tr!("a-z"), SortKey::Name, false),
        (tr!("z-a"), SortKey::Name, true),
        (tr!("last-modified"), SortKey::Modified, true),
        (tr!("first-modified"), SortKey::Modified, false),
        (tr!("size"), SortKey::Size, true),
        (tr!("type"), SortKey::Type, false),
    ]
    .into_iter()
    .map(|(label, key, reversed)| {
        let on = s.sort_key == key
            && (s.sort_reversed == reversed || !matches!(key, SortKey::Name | SortKey::Modified));
        MenuItem::new(label, Message::SetSort(id, key, reversed)).checked(on)
    })
    .collect()
}

fn chooser_menu(s: &ChooserSession, has_parent: bool, can_forward: bool) -> Vec<MenuItem<Message>> {
    let id = s.id;
    let computer = s.location == Location::Computer;
    let edit_in_menu = s.edit_left_out && s.location_input.is_none() && !s.search_open;
    let mut menu = Vec::new();
    if s.narrow {
        let mut nav = vec![
            MenuItem::new(tr!("parent-folder"), Message::GoUp(id)).enabled(has_parent),
            MenuItem::new(tr!("forward"), Message::GoForward(id)).enabled(can_forward),
        ];
        if edit_in_menu {
            nav.push(MenuItem::new(
                tr!("edit-location"),
                Message::StartEditLocation(id),
            ));
        }
        menu.push(MenuItem::submenu(tr!("navigation"), vec![nav]));
    } else if edit_in_menu {
        menu.push(MenuItem::new(
            tr!("edit-location"),
            Message::StartEditLocation(id),
        ));
    }
    let modes = vec![
        MenuItem::new(tr!("grid"), Message::SetViewMode(id, ViewMode::Grid))
            .checked(s.view_mode == ViewMode::Grid),
        MenuItem::new(tr!("list"), Message::SetViewMode(id, ViewMode::List))
            .checked(s.view_mode != ViewMode::Grid),
    ];
    let mut view_sections = vec![modes];
    if !computer {
        view_sections.push(vec![
            MenuItem::new(tr!("larger-icons"), Message::Zoom(id, true)),
            MenuItem::new(tr!("smaller-icons"), Message::Zoom(id, false)),
            MenuItem::new(tr!("normal-size"), Message::ZoomReset(id)),
        ]);
    }
    menu.push(MenuItem::submenu(tr!("view"), view_sections));
    if !computer {
        menu.push(MenuItem::submenu(tr!("sort"), vec![chooser_sort_items(s)]));
    }
    menu.push(
        MenuItem::new(tr!("show-hidden-files"), Message::ToggleHidden(id)).checked(s.show_hidden),
    );
    menu
}

fn chooser_overlays(s: &ChooserSession) -> Vec<View<Message>> {
    let id = s.id;
    let mut overlays = Vec::new();
    if let Some(preview) = &s.preview {
        overlays.push(crate::ui::preview::quick_card(
            &preview.entry,
            &preview.shown,
            preview.text_editor.as_ref(),
            preview.generation,
            preview.loading,
            s.window_size,
            Message::DismissPreview(id),
        ));
    }
    if let Some(name) = &s.new_folder {
        overlays.push(new_folder_dialog(s, name));
    }
    if let Some(replacing) = &s.replacing {
        overlays.push(replace_dialog(s, replacing));
    }
    if let Some(connect) = &s.connect_server {
        let recent = crate::vfs::saved_servers();
        overlays.push(crate::ui::vfs_dialogs::connect_server_dialog(
            connect,
            &recent,
            move |action| Message::ConnectServerAction(id, action),
        ));
    }
    if let Some(prompt) = &s.vfs_prompt {
        overlays.push(crate::ui::vfs_dialogs::vfs_prompt_dialog(
            prompt,
            move |action| Message::VfsPromptAction(id, action),
        ));
    }
    if let Some(unlock) = &s.unlock {
        overlays.push(crate::ui::dialogs::secondary::unlock_drive_dialog(
            &unlock.name,
            &unlock.passphrase,
            move |secret| Message::UnlockPassphrase(id, secret),
            Message::DismissUnlock(id),
            Message::ConfirmUnlock(id),
        ));
    }
    overlays
}

fn chooser_shortcuts(s: &ChooserSession, makes_folders: bool) -> Vec<(&'static str, Message)> {
    let id = s.id;
    let mut shortcuts = vec![
        ("Escape", Message::EscapePressed(id)),
        ("<Control>h", Message::ToggleHidden(id)),
        ("<Control>f", Message::ToggleSearch(id)),
        ("<Control>l", Message::StartEditLocation(id)),
        ("<Alt>Left", Message::GoBack(id)),
        ("<Alt>Right", Message::GoForward(id)),
        ("<Alt>Up", Message::GoUp(id)),
        ("F5", Message::Reload(id)),
        ("<Control>r", Message::Reload(id)),
        ("<Control>plus", Message::Zoom(id, true)),
        ("<Control>equal", Message::Zoom(id, true)),
        ("<Control>minus", Message::Zoom(id, false)),
        ("<Control>0", Message::ZoomReset(id)),
        ("<Control>KP_0", Message::ZoomReset(id)),
    ];
    if matches!(s.mode, Mode::Open { multiple: true, .. }) {
        shortcuts.push(("<Control>a", Message::SelectAll(id)));
    }
    if makes_folders {
        shortcuts.push(("<Control><Shift>n", Message::OpenNewFolder(id)));
    }
    shortcuts
}

fn chooser_page(s: &ChooserSession, content: View<Message>, makes_folders: bool) -> Page<Message> {
    let id = s.id;
    let can_back = s.history_pos > 0 || s.search_open;
    let can_forward = s.history_pos + 1 < s.history.len();
    let has_parent = s.location.parent().is_some();
    let computer = s.location == Location::Computer;
    let back = icon_button("go-previous-symbolic", tr!("back"))
        .enabled(can_back)
        .on_press_maybe(can_back.then_some(Message::GoBack(id)));
    let mut page = Page::new(content)
        .under_toolbar()
        .key("chooser")
        .leading(back);
    if !s.narrow {
        let forward = icon_button("go-next-symbolic", tr!("forward"))
            .enabled(can_forward)
            .on_press_maybe(can_forward.then_some(Message::GoForward(id)));
        let up = icon_button("go-up-symbolic", tr!("parent-folder"))
            .enabled(has_parent)
            .on_press_maybe(has_parent.then_some(Message::GoUp(id)));
        page = page.leading(forward).up(up);
    }
    page = page.middle(chooser_toolbar_middle(s));
    if !computer {
        let search = icon_button("system-search-symbolic", tr!("search"))
            .active(s.search_open)
            .on_press(Message::ToggleSearch(id));
        page = page.action(search);
    }
    if makes_folders {
        page = page.action(
            icon_button("folder-new-symbolic", tr!("new-folder"))
                .on_press(Message::OpenNewFolder(id)),
        );
    }
    if !s.narrow {
        let other_view = match s.view_mode {
            ViewMode::Grid => ViewMode::List,
            _ => ViewMode::Grid,
        };
        page = page.action(
            icon_button(other_view.icon(), other_view.label()).on_press(Message::ToggleView(id)),
        );
    }
    page.menu(chooser_menu(s, has_parent, can_forward))
}

pub(super) fn chooser_body(
    s: &ChooserSession,
    devices: &Rc<Vec<DiskDevice>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    clock_24h: bool,
    corner_scale: f32,
) -> Body<Message> {
    let id = s.id;
    let makes_folders = matches!(
        s.mode,
        Mode::Save
            | Mode::SaveFiles(_)
            | Mode::Open {
                directory: true,
                ..
            }
    );
    let top_clearance = meridian_toolkit::toolbar_height(corner_scale);
    let title_bar = (!s.title.is_empty()).then(|| {
        label(s.title.clone())
            .font(Font::HEADING)
            .ellipsize()
            .align(Align::Start, Align::Center)
            .margin(Insets {
                top: top_clearance + 2.0,
                right: 16.0,
                bottom: 6.0,
                left: 16.0,
            })
            .key("chooser-title")
    });
    let network_bar = (s.location == Location::Network).then(|| {
        row![
            empty().expand_width(),
            button(tr!("connect-to-server-ellipsis"))
                .on_press(Message::OpenConnectServer(id))
                .key("chooser-connect-to-server"),
        ]
        .margin(Insets {
            top: if title_bar.is_some() {
                4.0
            } else {
                top_clearance + 4.0
            },
            right: 16.0,
            bottom: 8.0,
            left: 16.0,
        })
    });
    let has_static_top = title_bar.is_some() || network_bar.is_some();
    let body_top = if has_static_top { 0.0 } else { top_clearance };
    let multiple = matches!(s.mode, Mode::Open { multiple: true, .. });
    let sel_mode = multiple && s.selection_mode;
    let list_area = chooser_list_area(
        s, devices, thumbnails, clock_24h, multiple, sel_mode, body_top,
    );
    let content: View<Message> = column![
        ..title_bar,
        ..network_bar,
        list_area.expand(),
        empty()
            .min_size(0.0, 1.0)
            .background(Paint::Foreground(meridian_style::LINE))
            .expand_width(),
        chooser_footer(s, sel_mode),
    ]
    .into();
    let mut page = chooser_page(s, content, makes_folders);
    if has_static_top {
        page = page.scrolled_past_top(false);
    }
    let mut body = Body::sidebar(chooser_sidebar(s, devices), page);
    let overlays = chooser_overlays(s);
    if !overlays.is_empty() {
        body = body.over(overlays);
    }
    chooser_shortcuts(s, makes_folders)
        .into_iter()
        .fold(body, |body, (accelerator, told)| {
            body.shortcut(accelerator, told)
        })
}

pub(super) fn chooser_footer_action_row(s: &ChooserSession, sel_mode: bool) -> View<Message> {
    let id = s.id;
    let height = meridian_toolkit::density_metrics().regular_button;
    let stacked = s.footer_stacked();
    let save_input = matches!(s.mode, Mode::Save).then(|| {
        overlay![
            entry(&s.save_name)
                .placeholder(tr!("file-name"))
                .on_input(move |t| Message::SaveNameInput(id, t))
                .on_submit(Message::Accept(id))
                .margin(Insets::x(12.0))
                .align(Align::Fill, Align::Center)
        ]
        .min_size(if stacked { 0.0 } else { 140.0 }, height)
        .radius(meridian_style::control_radius(height))
        .background(Paint::Foreground(0.08))
        .focus_within()
        .align(Align::Fill, Align::Center)
        .expand_width()
        .key("chooser-save-name")
    });
    let filter_picker = (!s.filters.is_empty()).then(|| {
        let names: Vec<String> = s.filters.iter().map(|f| f.label().to_owned()).collect();
        let picker = dropdown(&names, s.active_filter, move |idx| {
            Message::SelectFilter(id, idx)
        })
        .tooltip(tr!("filter"))
        .accessible_name(tr!("filter"));
        if stacked {
            picker
                .align(Align::Fill, Align::Center)
                .expand_width()
                .key("chooser-filter-picker")
        } else {
            picker
                .max_width(180.0)
                .align(Align::Start, Align::Center)
                .key("chooser-filter-picker")
        }
    });
    let exit_select = sel_mode.then(|| {
        button(tr!("done"))
            .flat()
            .on_press(Message::ExitSelectionMode(id))
            .align(Align::Start, Align::Center)
    });
    let can_accept = !matches!(
        s.location,
        Location::Computer | Location::Network | Location::RemoteHost(_) | Location::Remote(_)
    ) && match &s.mode {
        Mode::Open {
            directory: false, ..
        } => !s.selection.is_empty(),
        Mode::Open {
            directory: true, ..
        } => s.location.as_path().is_some() || !s.selection.is_empty(),
        Mode::Save => !s.save_name.trim().is_empty() && s.location.as_path().is_some(),
        Mode::SaveFiles(names) => s.location.as_path().is_some() && !names.is_empty(),
    };
    let cancel_btn = button(tr!("cancel"))
        .on_press(Message::Cancel(id))
        .align(Align::Start, Align::Center)
        .key("chooser-cancel");
    let accept_btn = button(s.accept_label.clone())
        .suggested()
        .enabled(can_accept)
        .on_press_maybe(can_accept.then_some(Message::Accept(id)))
        .align(Align::Start, Align::Center)
        .key("chooser-accept");
    if stacked && (save_input.is_some() || filter_picker.is_some()) {
        return column![
            ..save_input,
            ..filter_picker,
            row![
                ..exit_select,
                empty().expand_width(),
                cancel_btn,
                accept_btn
            ]
            .spacing(8.0)
            .align(Align::Fill, Align::Center),
        ]
        .spacing(8.0)
        .align(Align::Fill, Align::Center)
        .into();
    }
    row![
        ..exit_select,
        ..filter_picker,
        ..save_input,
        empty().expand_width(),
        cancel_btn,
        accept_btn,
    ]
    .spacing(8.0)
    .align(Align::Fill, Align::Center)
    .into()
}

fn chooser_footer(s: &ChooserSession, sel_mode: bool) -> View<Message> {
    let id = s.id;
    let choice_controls: Vec<View<Message>> = s
        .choices
        .iter()
        .map(|c| {
            let cid = c.id().to_owned();
            let cur = s.choice_values.get(&cid).cloned().unwrap_or_default();
            if c.pairs().is_empty() {
                let on = cur == "true";
                let next = if on { "false" } else { "true" }.to_owned();
                switch_row(c.label().to_owned(), on, Message::SetChoice(id, cid, next)).into()
            } else {
                let labels: Vec<String> =
                    c.pairs().iter().map(|(_, lbl)| (*lbl).to_owned()).collect();
                let keys: Vec<String> = c.pairs().iter().map(|(k, _)| (*k).to_owned()).collect();
                let idx = keys.iter().position(|k| k == &cur).unwrap_or(0);
                combo_row(c.label().to_owned(), &labels, idx, move |i| {
                    let v = keys.get(i).cloned().unwrap_or_default();
                    Message::SetChoice(id, cid.clone(), v)
                })
                .into()
            }
        })
        .collect();

    column![
        ..s.error
            .as_ref()
            .map(|e| label(e.clone()).font(Font::SMALL).color(paint::ERROR_TEXT)),
        ..(!choice_controls.is_empty()).then(|| column(choice_controls).spacing(4.0)),
        chooser_footer_action_row(s, sel_mode),
    ]
    .spacing(8.0)
    .margin(Insets {
        top: 12.0,
        right: 16.0,
        bottom: 12.0,
        left: 16.0,
    })
    .into()
}

pub(super) fn chooser_files_key(id: u64, keystroke: &Keystroke) -> Option<Message> {
    if !keystroke.pressed || keystroke.modifiers != Modifiers::default() {
        return None;
    }
    match keystroke.keysym {
        Keysym::space if !keystroke.repeat => Some(Message::TogglePreview(id)),
        Keysym::Return | Keysym::KP_Enter => Some(Message::ActivateSelection(id)),
        Keysym::BackSpace => Some(Message::GoUp(id)),
        _ => None,
    }
}

/// Asks whether saving is to replace `replacing`, files that are there already.
fn replace_dialog(s: &ChooserSession, replacing: &[PathBuf]) -> View<Message> {
    let id = s.id;
    let name = |path: &PathBuf| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let folder = replacing
        .first()
        .and_then(|path| path.parent())
        .map(|folder| folder.display().to_string())
        .unwrap_or_default();
    let (heading, body) = match replacing {
        [only] => (
            tr!("replace-file-name", name = name(only)),
            tr!("a-file-named-name-exists-in-folder", folder = folder),
        ),
        _ => (
            tr!("replace-count-files", count = replacing.len()),
            tr!("files-with-these-names-exist-in-folder", folder = folder),
        ),
    };
    alert(heading)
        .body(body)
        .answer(tr!("cancel"), Answer::Plain, Message::DismissReplace(id))
        .answer(
            tr!("replace"),
            Answer::Destructive,
            Message::ConfirmReplace(id),
        )
        .into()
}

/// Asks the name of a folder to make where `s` is, `name` typed so far.
fn new_folder_dialog(s: &ChooserSession, name: &str) -> View<Message> {
    let id = s.id;
    let dir = s.location.as_path();
    let (valid, note) = match crate::naming::validate(
        name.trim(),
        None,
        true,
        dir.and_then(crate::naming::name_max),
    ) {
        Verdict::Ok => (true, None),
        Verdict::Warning(warning) => (true, Some((warning, false))),
        Verdict::Error(error) => (false, (!error.is_empty()).then_some((error, true))),
    };
    let (valid, note) = if valid
        && dir.is_some_and(|dir| std::fs::symlink_metadata(dir.join(name.trim())).is_ok())
    {
        (false, Some((tr!("a-folder-with-this-name-already"), true)))
    } else {
        (valid, note)
    };
    let confirm = valid.then_some(Message::ConfirmNewFolder(id));
    let mut field = entry(name)
        .placeholder(tr!("folder-name"))
        .on_input(move |t| Message::NewFolderInput(id, t))
        .autofocus();
    if let Some(confirmed) = confirm.clone() {
        field = field.on_submit(confirmed);
    }
    let content = column![
        entry_row(tr!("name"), field),
        ..note.map(|(note, is_error)| {
            let lbl = label(note).font(Font::SMALL);
            if is_error {
                lbl.color(paint::ERROR_TEXT)
            } else {
                lbl.opacity(DIM)
            }
        }),
    ]
    .spacing(8.0)
    .margin(Insets {
        top: 0.0,
        right: 20.0,
        bottom: 16.0,
        left: 20.0,
    });
    form_dialog(tr!("new-folder"), content)
        .width(400.0)
        .cancel(tr!("cancel"), Message::DismissNewFolder(id))
        .confirm(tr!("create"), confirm)
        .into()
}
