use std::path::PathBuf;
use std::rc::Rc;

use meridian_desktop::exec::uri_of_path;
use meridian_style::{DIM, Tier};
use meridian_toolkit::canvas::Filter;
use meridian_toolkit::surface::{Surface, WidgetMaterial, WindowOptions, window};
use meridian_toolkit::{
    Align, DIALOG_RADIUS, DragPreview, Font, Insets, Keystroke, Keysym, View, Widget, WidgetAccess,
    WidgetInput, WidgetLayout, WidgetLook, accelerator, column, empty, icon, label, overlay, paint,
    spinner, themed_icon,
};

use crate::config::DESKTOP_APP_ID;
use crate::desktop::placement::Point;
use crate::desktop::positions::Place;
use crate::desktop::specials::{ENCRYPTED_HARDDISK_ICON, ENCRYPTED_REMOVABLE_ICON, SpecialItem};
use crate::entry::FileEntry;
use crate::location::Location;
use crate::ui::dialogs::DesktopCard;
use crate::ui::drag::{self, PileFellow};
use crate::ui::state::{Message, WindowId};
use crate::ui::views::grid::{TileBacking, grid_tile_min_width, tile_frame};
use crate::ui::views::{
    DRAGGING, drop_highlight, file_icon, grid_tile_padding, may_truncate, takes_files,
    wallpaper_ink, wallpaper_tile,
};

use super::layout::PlaceFacts;

const DIMMED_OPACITY: f32 = 0.55;
const DIMMED_FILTER: Filter = Filter {
    blur: 0.0,
    brightness: 1.0,
    saturation: 0.0,
};

/// What a drag of the desktop's places carries, to the desktop alone: the
/// places chosen go where it is let go, on whichever display.
pub(super) const PLACES_CARRIED: &str = "spiral-desktop-places";

/// The band a drag over the empty desktop draws from `from` to `to`.
pub(super) fn band_view(from: (f32, f32), to: (f32, f32)) -> View<Message> {
    let (left, top) = (from.0.min(to.0), from.1.min(to.1));
    let (width, height) = ((from.0 - to.0).abs(), (from.1 - to.1).abs());
    empty()
        .min_size(width, height)
        .max_width(width)
        .max_height(height)
        .background(paint::ACCENT.opacity(0.2))
        .border(1.0, paint::ACCENT)
        .radius(6.0)
        .align(Align::Start, Align::Start)
        .margin(Insets {
            left,
            top,
            ..Insets::default()
        })
        .key("band")
}

/// What a key struck on the desktop does: the arrows step between icons
/// by where they stand, typing jumps to a name, and the window's keys for
/// files act on those chosen here.
pub(super) fn desktop_key(win_id: WindowId, keystroke: &Keystroke) -> Option<Message> {
    if !keystroke.pressed {
        return None;
    }
    let keys = keystroke.modifiers;
    let plain = !keys.control && !keys.alt && !keys.logo;
    let step = match keystroke.keysym {
        Keysym::Left | Keysym::KP_Left => Some((-1.0, 0.0)),
        Keysym::Right | Keysym::KP_Right => Some((1.0, 0.0)),
        Keysym::Up | Keysym::KP_Up => Some((0.0, -1.0)),
        Keysym::Down | Keysym::KP_Down => Some((0.0, 1.0)),
        _ => None,
    };
    if let Some(step) = step.filter(|_| plain) {
        return Some(Message::DesktopStep(win_id, step, keys.shift));
    }
    if keystroke.keysym == Keysym::space && plain && !keys.shift {
        return (!keystroke.repeat).then_some(Message::OpenPreview(win_id));
    }
    let struck = accelerator::of(keystroke)?;
    let shortcut = [
        ("Return", Message::OpenSelected(win_id)),
        ("KP_Enter", Message::OpenSelected(win_id)),
        ("Escape", Message::ClearSelection(win_id)),
        ("F2", Message::OpenRename(win_id)),
        ("<Control><Shift>n", Message::OpenNewFolder(win_id)),
        ("<Control>c", Message::CopySelected(win_id)),
        ("<Control>x", Message::CutSelected(win_id)),
        ("<Control>v", Message::Paste(win_id)),
        ("<Control>a", Message::SelectAll(win_id)),
        ("<Control>z", Message::Undo(win_id)),
        ("<Control><Shift>z", Message::Redo(win_id)),
        ("<Alt>Return", Message::OpenProperties(win_id, None)),
        ("Menu", Message::DesktopContextMenuKey(win_id)),
        ("<Shift>F10", Message::DesktopContextMenuKey(win_id)),
        ("Delete", Message::TrashSelected(win_id)),
        ("<Shift>Delete", Message::AskDeleteSelected(win_id)),
    ]
    .into_iter()
    .find(|(accel, _)| accelerator::same(&struck, accel));
    if let Some((_, message)) = shortcut {
        return Some(message);
    }
    let typed =
        plain && !keystroke.text.trim().is_empty() && !keystroke.text.chars().any(char::is_control);
    typed.then(|| Message::DesktopType(win_id, keystroke.text.clone()))
}

pub(super) struct DesktopPile {
    pub(super) gathered: usize,
    pub(super) entries: Rc<Vec<FileEntry>>,
    pub(super) thumbnails: crate::thumbnails::ThumbnailStore,
    pub(super) items: Vec<(Place, Point, DesktopPileIcon)>,
}

pub(super) enum DesktopPileIcon {
    File(usize),
    Special(Vec<String>),
}

impl DesktopPile {
    fn icon_view(&self, kind: &DesktopPileIcon) -> View<Message> {
        match kind {
            DesktopPileIcon::File(idx) => self.entries.get(*idx).map_or_else(empty, |entry| {
                let thumb = self.thumbnails.thumbnail_for(entry);
                file_icon(
                    entry,
                    thumb.as_deref(),
                    drag::CARD_ICON_SIDE,
                    drag::CARD_ICON_RADIUS,
                )
            }),
            DesktopPileIcon::Special(names) => {
                themed_icon(names.clone(), drag::CARD_ICON_SIDE).into()
            }
        }
    }

    pub(super) fn view(
        &self,
        lead: &Place,
        lead_icon: &DesktopPileIcon,
        preview: &DragPreview,
    ) -> View<Message> {
        let lead_at = self
            .items
            .iter()
            .find(|(place, _, _)| place == lead)
            .map_or(Point::new(0.0, 0.0), |(_, at, _)| *at);
        let candidates: Vec<(usize, (f32, f32))> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, (place, _, _))| place != lead)
            .map(|(key, (_, at, _))| (key, ((at.x - lead_at.x) as f32, (at.y - lead_at.y) as f32)))
            .collect();
        let fellows = drag::pick_nearest_candidates(candidates)
            .into_iter()
            .map(|(key, offset)| PileFellow {
                icon: self.icon_view(&self.items[key].2),
                offset,
                key,
            })
            .collect();
        drag::build_pile(self.icon_view(lead_icon), fellows, preview, self.gathered)
    }
}

fn theme_has_encrypted_drive_icon(removable: bool) -> bool {
    thread_local! {
        static CACHE: std::cell::Cell<Option<(u64, bool, bool)>> = const { std::cell::Cell::new(None) };
    }
    let icon_gen = crate::custom_icon::generation();
    let (has_removable, has_harddisk) = CACHE.with(|slot| {
        if let Some((cached_gen, rem, hd)) = slot.get()
            && cached_gen == icon_gen
        {
            return (rem, hd);
        }
        let theme = meridian_icons::IconTheme::cached(&crate::custom_icon::active_theme());
        let hd = theme.find(ENCRYPTED_HARDDISK_ICON, 48, 1).is_some();
        let rem = hd || theme.find(ENCRYPTED_REMOVABLE_ICON, 48, 1).is_some();
        slot.set(Some((icon_gen, rem, hd)));
        (rem, hd)
    });
    if removable {
        has_removable
    } else {
        has_harddisk
    }
}

fn special_glyph(special: &SpecialItem, names: Vec<String>, zoom: f32) -> View<Message> {
    let base: View<Message> = if !special.spinning
        && special.locked
        && !theme_has_encrypted_drive_icon(special.removable)
    {
        let badge =
            icon("changes-prevent-symbolic", (zoom * 0.4).round()).align(Align::End, Align::End);
        overlay![themed_icon(names, zoom), badge]
            .min_size(zoom, zoom)
            .into()
    } else {
        themed_icon(names, zoom).into()
    };
    let base = if special.dimmed {
        base.filter(DIMMED_FILTER).opacity(DIMMED_OPACITY)
    } else {
        base
    };
    if special.spinning {
        overlay![base, desktop_spinner_badge(zoom)]
            .min_size(zoom, zoom)
            .into()
    } else {
        base
    }
}

pub(super) fn desktop_spinner_badge(zoom: f32) -> View<Message> {
    let badge_size = (zoom * 0.42).round().max(18.0);
    let ring = (badge_size * 0.65).round().max(12.0);
    overlay![
        spinner()
            .min_size(ring, ring)
            .align(Align::Center, Align::Center)
    ]
    .min_size(badge_size, badge_size)
    .radius(meridian_style::control_radius(badge_size))
    .part(Tier::Bar)
    .align(Align::End, Align::End)
    .into()
}

fn special_caption_views(
    captions: &[String],
    facts: Option<&PlaceFacts>,
    clock_24h: bool,
    text_width: f32,
    overflowing: bool,
    wp_ink: [f32; 4],
    wp_shadow: meridian_canvas::DropShadow,
) -> Vec<View<Message>> {
    facts
        .map(|facts| {
            (captions.iter())
                .filter_map(|kind| facts.caption(kind, clock_24h))
                .map(|text| {
                    let caption = label(text)
                        .font(Font::SMALL)
                        .opacity(DIM)
                        .ellipsize()
                        .max_text_width(text_width);
                    let caption = if overflowing {
                        caption
                    } else {
                        caption.color(wp_ink).drop_shadow(wp_shadow)
                    };
                    caption.align(Align::Center, Align::Start).into()
                })
                .collect()
        })
        .unwrap_or_default()
}

#[expect(
    clippy::too_many_arguments,
    reason = "desktop special tile presentation inputs"
)]
pub(super) fn special_tile(
    win_id: WindowId,
    special: &SpecialItem,
    (chosen, alone, dragged): (bool, bool, bool),
    wallpaper_light: bool,
    zoom: f32,
    (width, height): (f32, f32),
    (captions, facts): (&[String], Option<&PlaceFacts>),
    clock_24h: bool,
    pile: Option<&Rc<DesktopPile>>,
) -> View<Message> {
    let (wp_ink, wp_shadow) = wallpaper_ink(wallpaper_light);
    let tile_pad = grid_tile_padding();
    let text_width = width - 2.0 * tile_pad;
    let truncates = may_truncate(&special.label, text_width);
    let overflowing = alone && truncates;
    let caption_views = special_caption_views(
        captions,
        facts,
        clock_24h,
        text_width,
        overflowing,
        wp_ink,
        wp_shadow,
    );
    let id = special.id.clone();
    let menu_id = special.id.clone();
    let finger_menu_id = special.id.clone();
    let drag_id = special.id.clone();
    let names = special.icon_names();
    let drag_names = names.clone();
    let drag_pile = (chosen).then(|| pile.cloned()).flatten();
    let lead_place = Place::Special(special.id.clone());
    let icon = special_glyph(special, names, zoom).align(Align::Center, Align::Start);
    let name = label(special.label.clone());
    let name = if alone {
        name.wrap()
    } else {
        name.ellipsize_in_middle().max_lines(2)
    }
    .centered()
    .max_text_width(text_width);
    let name = if overflowing {
        name
    } else {
        name.color(wp_ink).drop_shadow(wp_shadow)
    }
    .align(Align::Center, Align::Start);
    let base = overlay![
        column![icon, name, ..caption_views]
            .spacing(4.0)
            .margin(Insets::all(tile_pad))
    ]
    .min_size(grid_tile_min_width(zoom), 0.0)
    .radius(12.0)
    .selected(chosen);
    let mut tile = wallpaper_tile(base, chosen, wallpaper_light);
    if truncates {
        tile = tile.tooltip(special.label.clone());
    }
    let tile = tile
        .on_press_with(move |keys| Message::DesktopSpecialClick(win_id, id.clone(), keys))
        .on_secondary_press(move |x, y| {
            Message::DesktopSpecialMenu(win_id, menu_id.clone(), (x, y))
        })
        .on_finger_menu(move |x, y| {
            Message::DesktopSpecialMenu(win_id, finger_menu_id.clone(), (x, y))
        })
        .on_drag(move |drag| Message::DesktopPlaceDrag(win_id, drag_id.clone(), drag.into()))
        .draggable_internal(PLACES_CARRIED, move |preview| {
            if let Some(pile) = &drag_pile {
                pile.view(
                    &lead_place,
                    &DesktopPileIcon::Special(drag_names.clone()),
                    preview,
                )
            } else {
                drag::single_card(
                    themed_icon(drag_names.clone(), drag::CARD_ICON_SIDE).into(),
                    preview,
                )
            }
        })
        .accessible_name(special.label.clone());
    let tile: View<Message> = if let Some(dest) = special.location.clone() {
        drop_highlight(takes_files(tile, win_id, dest, None)).into()
    } else {
        tile.into()
    };
    let backing = if chosen && overflowing {
        TileBacking::WallpaperCard
    } else if chosen {
        TileBacking::WallpaperLift {
            light: wallpaper_light,
        }
    } else {
        TileBacking::None
    };
    let tile = tile_frame(
        tile.key(("special", special.id.clone())),
        alone.then_some(height),
        backing,
    );
    let tile = if dragged {
        tile.opacity(DRAGGING)
    } else {
        tile
    };
    tile.align(Align::Center, Align::Start)
        .key(("special-frame", special.id.clone()))
}

pub(super) fn card_window_options(card: &DesktopCard) -> (bool, WindowOptions) {
    let resizable = card.min_size != (0, 0);
    let options = WindowOptions::new()
        .title(card.title.clone())
        .app_id(DESKTOP_APP_ID)
        .tag(card.tag)
        .size(card.size.0, card.size.1)
        .min_size(card.min_size.0, card.min_size.1)
        .resizable(resizable)
        .modal(!resizable)
        .corners(DIALOG_RADIUS as u32);
    (resizable, options)
}

/// A dialog or question of the desktop's, the card as a window of its own.
pub(crate) fn card_window(win: WindowId, at: usize, card: DesktopCard) -> Surface<Message> {
    let (resizable, options) = card_window_options(&card);
    window(
        ("desktop-card", resizable, at),
        options,
        card.view
            .margin(Insets::default())
            .window_handle()
            .whole_window(),
    )
    .on_close(Message::DismissDialog(win))
}

/// Opens `location` in a window of the file manager, which a running one
/// takes.
pub(crate) fn open_in_files(location: &Location) {
    let arg = match location {
        Location::Path(path) => uri_of_path(path),
        other => other.to_uri(),
    };
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("spiral")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("spiral"));
    if let Err(e) = std::process::Command::new(&program)
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        tracing::warn!("cannot start {}: {e}", program.display());
    }
}
