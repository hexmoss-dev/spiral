//! Preferences dialog pages and sections.

use crate::enums::Alignment;
use crate::enums::Arrangement;
use crate::enums::ClickPolicy;
use crate::enums::DateFormat;
use crate::enums::Scope;
use crate::enums::SizeUnits;
use crate::enums::SortKey;
use crate::enums::StartLocation;
use crate::tr;
use crate::ui::state::Message;
use crate::ui::state::WindowId;
use meridian_desktop::DesktopEntry;
use meridian_toolkit::Section;
use meridian_toolkit::Steps;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::combo_row;
use meridian_toolkit::section;
use meridian_toolkit::settings_dialog;
use meridian_toolkit::spin_row;
use meridian_toolkit::switch_row;

/// The Desktop page among the preferences' pages.
pub(super) const DESKTOP_PREFERENCES: usize = 3;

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

fn application_actions_section(
    general: &crate::prefs::General,
    item_drop_ins: &[DesktopEntry],
) -> Section<Message> {
    let rows = item_drop_ins.iter().map(|entry| {
        let default_disabled = crate::drop_ins::is_default_disabled(entry);
        let enabled = crate::prefs::item_menu_drop_in_enabled(
            &general.item_menu_drop_ins,
            entry.id(),
            default_disabled,
        );
        let localized = entry.name();
        let base_title = if localized.trim().is_empty() {
            entry.id().to_owned()
        } else {
            localized
        };
        let title = match crate::drop_ins::submenu(entry) {
            Some((_, submenu_label)) => format!("{submenu_label}: {base_title}"),
            None => base_title,
        };
        let mut row = switch_row(
            title,
            enabled,
            Message::PrefItemMenuDropIn {
                id: entry.id().to_owned(),
                enabled: !enabled,
                default_disabled,
            },
        );
        if let Some(comment) = entry.comment().filter(|text| !text.trim().is_empty()) {
            row = row.subtitle(comment);
        }
        View::from(row).key(entry.id().to_owned())
    });

    section(tr!("application-actions"))
        .description(tr!("application-actions-description"))
        .rows(rows)
}

fn preferences_behaviour_sections(
    general: &crate::prefs::General,
    terminals: &[(String, String)],
    item_drop_ins: &[DesktopEntry],
) -> Vec<Section<Message>> {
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

    let mut groups = vec![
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
            View::from(
                switch_row(
                    tr!("appimage-management"),
                    general.manage_appimages,
                    Message::PrefManageAppImages,
                )
                .subtitle(tr!("appimage-management-description")),
            ),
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
    ];
    if !item_drop_ins.is_empty() {
        groups.push(application_actions_section(general, item_drop_ins));
    }
    groups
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

pub(super) fn build_preferences(
    win_id: WindowId,
    page: usize,
    query: &str,
    terminals: &[(String, String)],
    displays: &[String],
    item_drop_ins: &[DesktopEntry],
) -> View<Message> {
    let general = crate::prefs::general();
    let views = crate::prefs::views();
    let desk = crate::prefs::desktop();

    settings_dialog(tr!("preferences"), Message::DismissDialog(win_id))
        .page(tr!("views"), preferences_views_sections(&general, &views))
        .page(tr!("sidebar"), preferences_sidebar_sections(&views))
        .page(
            tr!("behaviour"),
            preferences_behaviour_sections(&general, terminals, item_drop_ins),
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

#[cfg(test)]
mod tests;
