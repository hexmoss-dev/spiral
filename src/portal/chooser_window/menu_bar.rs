//! Global menu bar definition for file chooser windows, published over
//! `meridian-app-menu-v1` and folded into the in-window menu when no panel
//! host is active.

use meridian_toolkit::{MenuItem, TopMenu};

use super::chrome::{chooser_can_accept, chooser_sort_items};
use super::{ChooserSession, Message, Mode};
use crate::enums::ViewMode;
use crate::location::Location;
use crate::tr;

pub(super) fn build(s: &ChooserSession, makes_folders: bool) -> Vec<TopMenu<Message>> {
    vec![
        file_menu(s, makes_folders),
        edit_menu(s),
        view_menu(s),
        go_menu(s),
    ]
}

fn file_menu(s: &ChooserSession, makes_folders: bool) -> TopMenu<Message> {
    let id = s.id;
    let mut sections = Vec::new();
    if makes_folders {
        sections.push(vec![
            MenuItem::new(tr!("new-folder-2"), Message::OpenNewFolder(id))
                .shortcut("<Control><Shift>n")
                .enabled(s.location.as_path().is_some()),
        ]);
    }
    sections.push(vec![
        MenuItem::new(s.accept_label.clone(), Message::Accept(id)).enabled(chooser_can_accept(s)),
        MenuItem::new(tr!("cancel"), Message::Cancel(id)).shortcut("Escape"),
    ]);
    TopMenu::new(tr!("file"), sections).mnemonic('f')
}

fn edit_menu(s: &ChooserSession) -> TopMenu<Message> {
    let id = s.id;
    let files = s.location != Location::Computer;
    let mut sections = Vec::new();
    if matches!(s.mode, Mode::Open { multiple: true, .. }) {
        sections.push(vec![
            MenuItem::new(tr!("select-all"), Message::SelectAll(id))
                .shortcut("<Control>a")
                .enabled(files && !s.visible_entries().is_empty()),
        ]);
    }
    sections.push(vec![
        MenuItem::new(tr!("search"), Message::ToggleSearch(id))
            .shortcut("<Control>f")
            .enabled(files),
    ]);
    TopMenu::new(tr!("edit"), sections).mnemonic('e')
}

fn view_menu(s: &ChooserSession) -> TopMenu<Message> {
    let id = s.id;
    let files = s.location != Location::Computer;
    let modes = vec![
        MenuItem::new(tr!("grid"), Message::SetViewMode(id, ViewMode::Grid))
            .radio(s.view_mode == ViewMode::Grid)
            .shortcut("<Control>1"),
        MenuItem::new(tr!("list"), Message::SetViewMode(id, ViewMode::List))
            .radio(s.view_mode != ViewMode::Grid)
            .shortcut("<Control>2"),
    ];
    let sections = vec![
        modes,
        vec![
            MenuItem::submenu(tr!("sort"), [chooser_sort_items(s)]).enabled(files),
            MenuItem::new(tr!("show-hidden-files"), Message::ToggleHidden(id))
                .checked(s.show_hidden)
                .shortcut("<Control>h"),
        ],
        vec![
            MenuItem::new(tr!("larger-icons"), Message::Zoom(id, true))
                .shortcut("<Control>plus")
                .enabled(files),
            MenuItem::new(tr!("smaller-icons"), Message::Zoom(id, false))
                .shortcut("<Control>minus")
                .enabled(files),
            MenuItem::new(tr!("normal-size"), Message::ZoomReset(id))
                .shortcut("<Control>0")
                .enabled(files),
        ],
        vec![
            MenuItem::new(tr!("quick-preview"), Message::TogglePreview(id))
                .shortcut("space")
                .enabled(files && !s.selection.is_empty()),
            MenuItem::new(tr!("reload"), Message::Reload(id)).shortcut("<Control>r"),
        ],
    ];
    TopMenu::new(tr!("view"), sections).mnemonic('v')
}

fn go_menu(s: &ChooserSession) -> TopMenu<Message> {
    let id = s.id;
    let can_back = s.history_pos > 0 || s.search_open;
    let can_forward = s.history_pos + 1 < s.history.len();
    let has_parent = s.location.parent().is_some();
    TopMenu::new(
        tr!("go"),
        [
            vec![
                MenuItem::new(tr!("back"), Message::GoBack(id))
                    .shortcut("<Alt>Left")
                    .enabled(can_back),
                MenuItem::new(tr!("forward"), Message::GoForward(id))
                    .shortcut("<Alt>Right")
                    .enabled(can_forward),
                MenuItem::new(tr!("parent-folder"), Message::GoUp(id))
                    .shortcut("<Alt>Up")
                    .enabled(has_parent),
            ],
            vec![
                MenuItem::new(tr!("home"), Message::Navigate(id, Location::home()))
                    .shortcut("<Alt>Home"),
                MenuItem::new(tr!("edit-location"), Message::StartEditLocation(id))
                    .shortcut("<Control>l"),
            ],
        ],
    )
    .mnemonic('g')
}
