//! Desktop drops, special items, sorting, and `FileManager1` handlers for [`SpiralApp`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use meridian_desktop::exec::path_of_uri;
use meridian_toolkit::{DropAction, Modifiers};

use crate::dbus::file_manager1::FileManager1Request;
use crate::desktop::positions::Place;
use crate::entry::{self, FileEntry};
use crate::location::Location;
use crate::ui::desktop::{self, Desktop};
use crate::ui::state::{ContextMenu, DragStep, DropChoice, Dropped, Message, WindowId};
use crate::ui::{DOUBLE_CLICK_MS, SpiralApp, ctrl_held};

impl SpiralApp {
    fn drop_files_on_desktop(
        &mut self,
        wid: WindowId,
        dest: &Location,
        uris: &[String],
        at: (f32, f32),
    ) {
        if !self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.win == wid)
        {
            return;
        }
        let Location::Path(dir) = dest else {
            return;
        };
        if self.win(wid).and_then(|w| w.pane().location.as_path()) != Some(dir.as_path()) {
            return;
        }
        let own: Vec<String> = uris
            .iter()
            .filter_map(|uri| path_of_uri(uri))
            .filter(|path| path.parent() == Some(dir.as_path()))
            .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        if !own.is_empty() {
            let dragged_selected = self.win(wid).is_some_and(|w| {
                let selected = w.pane().selected_entries();
                own.iter()
                    .any(|name| selected.iter().any(|entry| entry.name == *name))
            });
            self.move_desktop_icons(own, at, dragged_selected);
        }
        let coming: Vec<String> = uris
            .iter()
            .filter_map(|uri| path_of_uri(uri))
            .filter(|path| path.parent() != Some(dir.as_path()) && path != dir)
            .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        if let Some(desktop) = &mut self.desktop
            && let Some(on) = desktop.on.clone()
            && !coming.is_empty()
        {
            desktop.expect(coming, on, at);
        }
    }

    pub(super) fn apply_drop_files(&mut self, dropped: Dropped) {
        let Dropped {
            win: wid,
            dest,
            uris,
            action,
            at,
        } = dropped;
        self.drop_files_on_desktop(wid, &dest, &uris, at);
        let files = uris.iter().filter_map(|u| path_of_uri(u));
        match dest {
            // Trashed whichever way they were dragged.
            Location::Trash => {
                self.trash_or_confirm_delete(wid, files.collect());
            }
            Location::Path(dest) => {
                let sources: Vec<PathBuf> = files
                    .filter(|p| p != &dest && p.parent() != Some(dest.as_path()))
                    .collect();
                if sources.is_empty() {
                    return;
                }
                match action {
                    DropAction::Copy => self.drop_as(wid, dest, sources, DropChoice::Copy),
                    DropAction::Move => self.drop_as(wid, dest, sources, DropChoice::Move),
                    DropAction::Ask => {
                        self.drop_check_gen += 1;
                        let check_gen = self.drop_check_gen;
                        let to_check = sources.clone();
                        if let Some(w) = self.win_mut(wid) {
                            w.context_menu = Some(ContextMenu::Drop {
                                at,
                                dest,
                                sources,
                                movable: false,
                                check_gen,
                            });
                        }
                        let sender = self.sender.clone();
                        meridian_loop::Task::start(async move {
                            let movable = blocking::unblock(move || {
                                to_check.iter().all(|source| {
                                    source.parent().is_some_and(|parent| {
                                        rustix::fs::access(parent, rustix::fs::Access::WRITE_OK)
                                            .is_ok()
                                    })
                                })
                            })
                            .await;
                            sender.send(Message::DropMovableChecked(wid, check_gen, movable));
                        })
                        .detach();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn apply_desktop_output_message(
        desktop: &mut Desktop,
        entries: &[FileEntry],
        output: &str,
        message: &Message,
        pressed_unchosen: bool,
        dragging_chosen_files: bool,
    ) -> (Vec<String>, Option<Vec<usize>>) {
        let mut places_opened = Vec::new();
        let mut all_shown = None;
        desktop.on = Some(output.to_owned());
        match message {
            Message::ItemClick(_, _, idx, keys) => {
                desktop.cursor = entries
                    .get(*idx)
                    .map(|entry| Place::File(entry.name.clone()));
                if !keys.control && !keys.shift {
                    desktop.chosen.clear();
                }
            }
            Message::ClearSelection(_) => desktop.chosen.clear(),
            Message::OpenItemMenu(..) if pressed_unchosen => desktop.chosen.clear(),
            Message::DragBegan(_, at, _) => {
                desktop.grabbed = Some((output.to_owned(), *at));
                if dragging_chosen_files {
                    desktop.dragging_specials = desktop.chosen.clone();
                }
            }
            Message::OpenSelected(_) => {
                places_opened = desktop
                    .specials
                    .iter()
                    .filter(|special| desktop.chosen.contains(&special.id))
                    .map(|special| special.id.clone())
                    .collect();
            }
            Message::SelectAll(_) => {
                let (files, places) = desktop.shown_on(entries, output);
                desktop.chosen = places.into_iter().collect();
                all_shown = Some(files);
            }
            _ => {}
        }
        (places_opened, all_shown)
    }

    pub(super) fn dispatch_desktop_on(&mut self, output: &str, message: Message) {
        let Some(mut desktop) = self.desktop.take() else {
            return self.handle(message);
        };
        let wid = desktop.win;
        let entries = self
            .win(wid)
            .map_or(&[][..], |w| w.pane().visible_entries());
        let pressed_unchosen = match &message {
            Message::OpenItemMenu(_, _, idx, ..) => self
                .win(wid)
                .is_some_and(|w| !w.pane().selection.is_chosen(*idx)),
            _ => false,
        };
        let dragging_chosen_files = match &message {
            Message::DragBegan(_, _, uris) => self.win(wid).is_some_and(|w| {
                let pane = w.pane();
                pane.selection.chosen().any(|idx| {
                    entries
                        .get(idx)
                        .is_some_and(|e| uris.iter().any(|u| u == &e.uri()))
                })
            }),
            _ => false,
        };
        let (places_opened, all_shown) = Self::apply_desktop_output_message(
            &mut desktop,
            entries,
            output,
            &message,
            pressed_unchosen,
            dragging_chosen_files,
        );
        self.desktop = Some(desktop);
        if let Some(files) = all_shown {
            if let Some(w) = self.win_mut(wid) {
                w.context_menu = None;
                let selection = w.pane_mut().selection_mut();
                selection.clear();
                for idx in files {
                    selection.press(idx, ctrl_held());
                }
            }
            self.refresh_details_metadata(wid);
            return;
        }
        for id in places_opened {
            self.activate_desktop_special(wid, &id);
        }
        self.handle(message);
    }

    fn resolve_desktop_context_menu(
        desktop: &Desktop,
        at: (f32, f32),
        paths: Vec<PathBuf>,
        dir: Option<PathBuf>,
    ) -> ContextMenu {
        if !paths.is_empty() {
            return ContextMenu::Item {
                at,
                paths,
                by_finger: false,
            };
        }
        if !desktop.chosen.is_empty() {
            let picked = desktop
                .cursor
                .as_ref()
                .and_then(|place| match place {
                    Place::Special(id) if desktop.chosen.contains(id) => Some(id.as_str()),
                    _ => None,
                })
                .or_else(|| desktop.chosen.iter().next().map(String::as_str));
            if let Some(special) = picked.and_then(|id| {
                desktop
                    .specials
                    .iter()
                    .find(|special| special.id == id)
                    .cloned()
            }) {
                return ContextMenu::DesktopPlace {
                    at,
                    special: Box::new(special),
                };
            }
        }
        ContextMenu::Background { at, dir }
    }

    pub(super) fn open_desktop_context_menu_from_key(&mut self, wid: WindowId) {
        let Some((entries, paths, dir)) = self.win(wid).map(|w| {
            let pane = w.pane();
            (
                pane.visible_entries().to_vec(),
                pane.selected_paths(),
                pane.location.as_path().map(Path::to_path_buf),
            )
        }) else {
            return;
        };
        let Some(desktop) = &self.desktop else {
            return;
        };
        let has_selection = !paths.is_empty() || !desktop.chosen.is_empty();
        let Some(at) = desktop.menu_anchor(&entries, has_selection) else {
            return;
        };
        let menu = Self::resolve_desktop_context_menu(desktop, at, paths, dir);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = Some(menu);
        }
    }

    pub(super) fn on_desktop_place_facts(
        &mut self,
        facts: HashMap<String, crate::ui::desktop::PlaceFacts>,
    ) -> bool {
        let Some(desktop) = &mut self.desktop else {
            return false;
        };
        if desktop.facts == facts {
            return false;
        }
        desktop.facts = facts;
        true
    }

    pub(super) fn on_desktop_surface_sized(
        &mut self,
        output: String,
        width: f32,
        height: f32,
    ) -> bool {
        self.desktop
            .as_mut()
            .is_some_and(|desktop| desktop.set_surface_size(output, width, height))
    }

    pub(super) fn on_desktop_places_dropped(&mut self, wid: WindowId, at: (f32, f32)) {
        let names: Vec<String> = self
            .win(wid)
            .map(|w| {
                let pane = w.pane();
                pane.selection
                    .chosen()
                    .filter_map(|idx| pane.visible_entries().get(idx))
                    .map(|entry| entry.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        self.move_desktop_icons(names, at, true);
    }

    pub(super) fn on_desktop_step(&mut self, wid: WindowId, step: (f64, f64), extend: bool) {
        let next = self
            .desktop
            .as_ref()
            .zip(self.win(wid))
            .and_then(|(desktop, w)| desktop.neighbour(w.pane().visible_entries(), step));
        if let Some(place) = next {
            self.desktop_go_to(wid, place, extend);
        }
    }

    pub(super) fn on_desktop_type(&mut self, wid: WindowId, text: &str) {
        let Some(mut desktop) = self.desktop.take() else {
            return;
        };
        let found = self.win(wid).and_then(|w| {
            let entries = w.pane().visible_entries();
            let idx = desktop.typed_ahead(entries, text)?;
            Some(entries[idx].name.clone())
        });
        self.desktop = Some(desktop);
        if let Some(name) = found {
            self.desktop_go_to(wid, Place::File(name), false);
        }
    }

    pub(super) fn on_desktop_special_click(&mut self, wid: WindowId, id: String, keys: Modifiers) {
        self.close_menu(wid);
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        desktop.cursor = Some(Place::Special(id.clone()));
        let mut open = None;
        if keys.control {
            if !desktop.chosen.remove(&id) {
                desktop.chosen.insert(id);
            }
        } else if keys.shift {
            desktop.chosen.insert(id);
        } else {
            let now = Instant::now();
            let is_double = desktop.last_click.as_ref().is_some_and(|(last, at)| {
                *last == id && now.duration_since(*at).as_millis() <= DOUBLE_CLICK_MS
            });
            desktop.last_click = Some((id.clone(), now));
            if crate::prefs::single_click() || is_double {
                desktop.last_click = None;
                open = Some(id.clone());
            }
            desktop.chosen = HashSet::from([id]);
            if let Some(w) = self.win_mut(wid) {
                w.pane_mut().clear_selection();
            }
        }
        if let Some(special_id) = open {
            self.activate_desktop_special(wid, &special_id);
        }
    }

    pub(super) fn on_desktop_special_menu(&mut self, wid: WindowId, id: String, at: (f32, f32)) {
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        let special = desktop
            .specials
            .iter()
            .find(|special| special.id == id)
            .cloned();
        let is_drive = special
            .as_ref()
            .is_some_and(|item| item.device_id.is_some());
        let alone = is_drive || !desktop.chosen.contains(&id);
        if alone {
            desktop.chosen = HashSet::from([id]);
        }
        if let Some(w) = self.win_mut(wid) {
            if alone {
                w.pane_mut().clear_selection();
            }
            let paths = w.pane().selected_paths();
            w.context_menu = if is_drive || paths.is_empty() {
                special.map(|special| ContextMenu::DesktopPlace {
                    at,
                    special: Box::new(special),
                })
            } else {
                Some(ContextMenu::Item {
                    at,
                    paths,
                    by_finger: false,
                })
            };
        }
    }

    pub(super) fn on_toggle_desktop_sort_reversed(&mut self, wid: WindowId) {
        self.close_menu(wid);
        crate::prefs::change_desktop(|desktop| desktop.sort_reversed = !desktop.sort_reversed);
        self.handle(Message::SettingsReloaded);
    }

    pub(super) fn on_sort_desktop_now(&mut self, wid: WindowId) {
        self.close_menu(wid);
        let entries = self
            .win(wid)
            .map(|w| w.pane().visible_entries().to_vec())
            .unwrap_or_default();
        if let Some(desktop) = &mut self.desktop {
            desktop.sort_now(&entries);
        }
    }

    pub(super) fn on_desktop_preview_sized(&mut self, wid: WindowId, size: (f32, f32)) {
        if let Some(desktop) = &mut self.desktop
            && desktop.win == wid
            && size.0 > 0.0
            && size.1 > 0.0
        {
            let changed = desktop.preview_size.is_none_or(|prev| {
                (prev.0 - size.0).abs() >= 1.0 || (prev.1 - size.1).abs() >= 1.0
            });
            if changed {
                desktop.preview_size = Some(size);
            }
        }
    }

    pub(super) fn on_show_files(&mut self, wid: WindowId, folder: PathBuf, files: Vec<PathBuf>) {
        let pane_idx = self.win(wid).map_or(0, |w| w.tab().active_pane);
        if let Some(w) = self.win_mut(wid) {
            w.toast = None;
        }
        self.reveal_in_pane(wid, pane_idx, folder, files);
    }

    pub(super) fn on_file_manager1(&mut self, req: FileManager1Request) {
        match req {
            FileManager1Request::Folders(locs) => {
                for loc in locs {
                    self.open_window(loc);
                }
            }
            FileManager1Request::Items(paths) => {
                self.open_selected_paths_by_parent(paths);
            }
            FileManager1Request::ItemProperties(paths) => {
                if paths.is_empty() {
                    return;
                }
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    let entries = blocking::unblock(move || {
                        paths
                            .iter()
                            .filter_map(|p| entry::inspect_path(p, false))
                            .collect::<Vec<_>>()
                    })
                    .await;
                    if !entries.is_empty() {
                        sender.send(Message::FileManager1PropertiesLoaded { entries });
                    }
                })
                .detach();
            }
        }
    }

    pub(super) fn on_file_manager1_properties_loaded(&mut self, entries: Vec<FileEntry>) {
        let mut iter = entries.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        let wid = self
            .preferred_window()
            .unwrap_or_else(|| self.open_window(Self::default_start_location()));
        if let Some(second) = iter.next() {
            let mut all = vec![first, second];
            all.extend(iter);
            self.open_multi_properties(wid, all);
        } else {
            self.open_properties(wid, Some(Box::new(first)));
        }
    }

    /// Moves the desktop's icons of the files named `names`, and optionally
    /// the places chosen beside them, to where a drag let them go, `at`.
    fn move_desktop_icons(&mut self, names: Vec<String>, at: (f32, f32), include_specials: bool) {
        let Some(mut desktop) = self.desktop.take() else {
            return;
        };
        let grabbed = desktop.grabbed.take();
        if let Some(w) = self.win(desktop.win)
            && let Some((from, grab)) = grabbed
            && let Some(to) = desktop.on.clone()
        {
            let mut moved: Vec<Place> = names.into_iter().map(Place::File).collect();
            if include_specials {
                moved.extend(
                    (desktop.specials.iter())
                        .filter(|special| desktop.chosen.contains(&special.id))
                        .map(|special| Place::Special(special.id.clone())),
                );
            }
            desktop.move_places(w.pane().visible_entries(), &moved, (&from, grab), (&to, at));
        }
        self.desktop = Some(desktop);
    }

    /// A drag over the empty desktop: the icons its band touches are
    /// chosen, and nothing else, until it is let go.
    pub(super) fn band_desktop(&mut self, wid: WindowId, drag: DragStep) {
        use meridian_toolkit::DragPhase;
        let Some(mut desktop) = self.desktop.take() else {
            return;
        };
        let at = (drag.x, drag.y);
        match drag.phase {
            DragPhase::Began => {
                let adds = drag.keys.control || drag.keys.shift;
                let kept = match self.win(wid) {
                    Some(w) if adds => (
                        w.pane().selection.chosen().collect(),
                        desktop.chosen.clone(),
                    ),
                    _ => (Vec::new(), HashSet::new()),
                };
                desktop.band = desktop.on.clone().map(|output| desktop::Band {
                    output,
                    from: (drag.x - drag.dx, drag.y - drag.dy),
                    to: at,
                    kept,
                });
            }
            DragPhase::Moved => {
                if let Some(band) = &mut desktop.band {
                    band.to = at;
                }
            }
            DragPhase::Ended | DragPhase::Refused => desktop.band = None,
        }
        let banded = desktop.band.as_ref().zip(self.win(wid)).map(|(band, w)| {
            let (mut files, places) =
                desktop.banded(w.pane().visible_entries(), &band.output, band.from, band.to);
            files.extend(&band.kept.0);
            let places: HashSet<String> = places.into_iter().chain(band.kept.1.clone()).collect();
            (files, places)
        });
        if let Some((files, places)) = banded {
            desktop.chosen = places;
            if let Some(w) = self.win_mut(wid) {
                w.context_menu = None;
                let selection = w.pane_mut().selection_mut();
                selection.clear();
                for idx in files {
                    selection.press(idx, ctrl_held());
                }
            }
        }
        self.desktop = Some(desktop);
        self.refresh_details_metadata(wid);
    }

    /// Home, the trash or a drive dragged on the desktop: chosen as it is
    /// taken up, unless it was, and moved with what is chosen beside it
    /// as it is let go.
    pub(super) fn drag_desktop_place(&mut self, wid: WindowId, id: String, drag: DragStep) {
        use meridian_toolkit::DragPhase;
        match drag.phase {
            DragPhase::Began => {
                self.close_menu(wid);
                let mut dim_selected_files = false;
                if let Some(desktop) = &mut self.desktop {
                    let alone = !desktop.chosen.contains(&id);
                    if alone {
                        desktop.chosen = HashSet::from([id]);
                    } else {
                        dim_selected_files = true;
                    }
                    desktop.dragging_specials = desktop.chosen.clone();
                    desktop.grabbed =
                        (desktop.on.clone()).map(|on| (on, (drag.x - drag.dx, drag.y - drag.dy)));
                    if alone && let Some(w) = self.win_mut(wid) {
                        w.pane_mut().clear_selection();
                    }
                }
                if dim_selected_files && let Some(w) = self.win(wid) {
                    let pane = w.pane();
                    let entries = pane.visible_entries();
                    let dragged: HashSet<String> = pane
                        .selection
                        .chosen()
                        .filter_map(|i| entries.get(i))
                        .map(FileEntry::uri)
                        .collect();
                    self.dragging_win = Some(wid);
                    self.dragging = Rc::new(dragged);
                }
            }
            DragPhase::Moved => {}
            DragPhase::Ended => self.clear_drag_marks(false),
            DragPhase::Refused => self.clear_drag_marks(true),
        }
    }

    /// Moves the desktop's cursor to `place`, choosing it alone, or with
    /// those chosen already when `extend`.
    fn desktop_go_to(&mut self, wid: WindowId, place: Place, extend: bool) {
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        if !extend {
            desktop.chosen.clear();
        }
        if let Place::Special(id) = &place {
            desktop.chosen.insert(id.clone());
        }
        let file = match &place {
            Place::File(name) => Some(name.clone()),
            Place::Special(_) => None,
        };
        desktop.cursor = Some(place);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let pane = w.pane_mut();
            if !extend {
                pane.clear_selection();
            }
            let at = file.and_then(|name| {
                let entries = pane.visible_entries();
                let idx = entries.iter().position(|entry| entry.name == name)?;
                Some((idx, entries[idx].path.clone()))
            });
            if let Some((idx, path)) = at {
                if !pane.selection.is_chosen(idx) {
                    pane.selection_mut().press(idx, ctrl_held());
                }
                pane.cursor = Some(path);
            }
        }
        self.refresh_details_metadata(wid);
    }

    /// Keeps where the desktop's icons stand, once its files are read.
    pub(super) fn keep_desktop_places(&mut self) {
        let Some(id) = self.desktop.as_ref().map(|desktop| desktop.win) else {
            return;
        };
        let entries = match self.win(id) {
            Some(w) if !w.pane().loading => w.pane().visible_entries().to_vec(),
            _ => return,
        };
        if let Some(desktop) = &mut self.desktop {
            desktop.keep_places(&entries);
        }
    }
}
