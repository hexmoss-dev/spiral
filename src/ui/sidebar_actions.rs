//! Tagging, bookmarks, and sidebar ordering for [`SpiralApp`].

use super::SpiralApp;
use super::reorder_target;
use super::sidebar;
use crate::location::Location;
use crate::tr;
use crate::ui::state::Message;
use crate::ui::state::NamedPlace;
use crate::ui::state::SidebarDrag;
use crate::ui::state::SidebarSection;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;
use meridian_toolkit::DragPhase;
use std::path::Path;
use std::path::PathBuf;

impl SpiralApp {
    /// Commits a finished sidebar row drag to the bookmarks or tags list at
    /// `drag.at` among the section's currently visible movable rows.
    fn commit_sidebar_drop(drag: &SidebarDrag, show_hidden: bool) {
        let hidden = crate::prefs::with_views(|v| v.hidden_places.clone());
        let is_hidden = |k: &str| hidden.iter().any(|h| h == k);
        match drag.section {
            SidebarSection::Bookmarks => {
                let Some(moved) = Location::from_uri(&drag.item) else {
                    return;
                };
                let sec_hidden = is_hidden("section:bookmarks");
                let visible: Vec<Location> = sidebar::bookmarked()
                    .into_iter()
                    .filter(|(_, _, loc, is_bookmark)| {
                        *is_bookmark && (show_hidden || !(sec_hidden || is_hidden(&loc.to_uri())))
                    })
                    .map(|(_, _, loc, _)| loc)
                    .collect();
                if let Some((anchor, after)) = reorder_target(&visible, &moved, drag.at) {
                    crate::bookmarks::move_to(&moved, Some((anchor, after)));
                }
            }
            SidebarSection::Tags => {
                let sec_hidden = is_hidden("section:tags");
                let visible: Vec<String> = crate::tags::all()
                    .into_iter()
                    .filter(|tag| {
                        let uri = Location::Tag(tag.name.clone()).to_uri();
                        show_hidden || !(sec_hidden || is_hidden(&uri))
                    })
                    .map(|tag| tag.name)
                    .collect();
                if let Some((anchor, after)) = reorder_target(&visible, &drag.item, drag.at) {
                    crate::tags::move_to(&drag.item, Some((anchor.as_str(), after)));
                }
            }
        }
    }

    /// Tags made, coloured, renamed and removed, and put on files or taken off them.
    pub(super) fn tags_message(&mut self, message: Message) {
        if let Some(message) = self.tags_color_message(message) {
            self.tags_manage_message(message);
        }
    }

    fn on_tag_files(&mut self, wid: WindowId, paths: Vec<PathBuf>, name: String, on: bool) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        let offered: Vec<String> = crate::tags::all().into_iter().map(|t| t.name).collect();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let tagging =
                blocking::unblock(move || crate::tags::write_tag(&paths, &name, on, &offered))
                    .await;
            sender.send(Message::Tagged(wid, Box::new(tagging)));
        })
        .detach();
    }

    fn on_tagged(&mut self, wid: WindowId, tagging: &crate::tags::Tagging) {
        crate::tags::note_tagging(tagging);
        if let Some(failed) = &tagging.failed {
            let name = failed
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.toast(wid, tr!("could-not-tag-name", name = name), None);
        }
        let dirs: Vec<PathBuf> = tagging
            .done
            .iter()
            .filter_map(|(p, ..)| p.parent().map(Path::to_path_buf))
            .collect();
        self.reload_panes_in(&dirs);
    }

    fn tags_color_message(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::TagFiles(wid, paths, name, on) => self.on_tag_files(wid, paths, name, on),
            Message::Tagged(wid, tagging) => self.on_tagged(wid, &tagging),
            Message::SetTagColour(wid, tag, color) => {
                crate::tags::set_color(&tag, &color);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                self.reload_panes_in(&[]);
            }
            Message::OpenTagColour(wid, tag) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    match (tag, &mut w.dialog) {
                        (Some(tag), _) => {
                            let text = crate::tags::color_of(&tag)
                                .filter(|c| crate::tags::is_custom(c))
                                .unwrap_or_default();
                            w.dialog = Some(WindowDialog::TagColour { tag, text });
                        }
                        (None, Some(WindowDialog::NewTag { color, custom, .. })) => {
                            let text = if crate::tags::is_custom(color) {
                                color.clone()
                            } else {
                                String::new()
                            };
                            *custom = Some(text);
                        }
                        (None, _) => {}
                    }
                }
            }
            Message::TagColourInput(wid, typed) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(
                        WindowDialog::TagColour { text, .. }
                        | WindowDialog::NewTag {
                            custom: Some(text), ..
                        },
                    ) = &mut w.dialog
                {
                    *text = typed;
                }
            }
            Message::TagColourPicked(wid, picked) => {
                let picked = meridian_toolkit::hex(picked);
                let w = self.win_mut(wid)?;
                match &mut w.dialog {
                    Some(WindowDialog::NewTag { color, custom, .. }) => {
                        *color = picked;
                        *custom = None;
                    }
                    Some(WindowDialog::TagColour { tag, .. }) => {
                        let tag = tag.clone();
                        w.dialog = None;
                        crate::tags::set_color(&tag, &picked);
                        self.reload_panes_in(&[]);
                    }
                    _ => {}
                }
            }
            Message::TagColourClosed(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    match &mut w.dialog {
                        Some(WindowDialog::NewTag { custom, .. }) => *custom = None,
                        _ => w.dialog = None,
                    }
                }
            }
            other => return Some(other),
        }
        None
    }

    fn on_retagged(&mut self, old: String, new: Option<String>) {
        crate::tags::retagged(&old, new.as_deref());
        if let Some(new) = new {
            let (old, new) = (Location::Tag(old), Location::Tag(new));
            for pane in self
                .windows
                .iter_mut()
                .flat_map(|w| &mut w.tabs)
                .flat_map(|t| &mut t.panes)
            {
                for location in std::iter::once(&mut pane.location).chain(&mut pane.history) {
                    if *location == old {
                        location.clone_from(&new);
                    }
                }
            }
        }
        self.reload_panes_in(&[]);
    }

    fn on_confirm_rename_place(&mut self, wid: WindowId) {
        let Some(w) = self.win_mut(wid) else { return };
        let Some(WindowDialog::RenamePlace { place, name }) = w.dialog.take() else {
            return;
        };
        let name = name.trim().to_owned();
        match place {
            NamedPlace::Bookmark(location) => {
                crate::bookmarks::set_label(&location, (!name.is_empty()).then_some(name));
            }
            NamedPlace::Tag(old) => {
                if name != old && crate::tags::valid_name(&name) && !crate::tags::exists(&name) {
                    self.retag(old, Some(name));
                }
            }
        }
    }

    fn tags_manage_message(&mut self, message: Message) {
        match message {
            Message::OpenNewTag(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::NewTag {
                        name: String::new(),
                        color: String::new(),
                        custom: None,
                    });
                }
            }
            Message::NewTagInput(wid, typed) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::NewTag { name, .. }) = &mut w.dialog
                {
                    *name = typed;
                }
            }
            Message::NewTagColour(wid, picked) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::NewTag { color, .. }) = &mut w.dialog
                {
                    *color = picked;
                }
            }
            Message::ConfirmNewTag(wid) => {
                let Some(w) = self.win_mut(wid) else { return };
                if let Some(WindowDialog::NewTag { name, color, .. }) = &w.dialog {
                    let name = name.trim();
                    if crate::tags::valid_name(name)
                        && !crate::tags::exists(name)
                        && !color.is_empty()
                    {
                        crate::tags::add(crate::tags::Tag {
                            name: name.to_owned(),
                            color: color.clone(),
                        });
                        w.dialog = None;
                    }
                }
            }
            Message::AskRemoveTag(wid, name) => {
                let (files, trashed) = crate::tags::carriers(&name);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::RemoveTag {
                        name,
                        carriers: files.len() + trashed.len(),
                    });
                }
            }
            Message::ConfirmRemoveTag(wid) => {
                let Some(w) = self.win_mut(wid) else { return };
                let Some(WindowDialog::RemoveTag { name, .. }) = w.dialog.take() else {
                    return;
                };
                self.retag(name, None);
            }
            Message::Retagged(old, new) => self.on_retagged(old, new),
            Message::OpenRenamePlace(wid, place) => {
                let name = match &place {
                    NamedPlace::Tag(tag) => tag.clone(),
                    NamedPlace::Bookmark(location) => crate::bookmarks::load()
                        .into_iter()
                        .find(|(loc, _)| loc == location)
                        .and_then(|(_, label)| label)
                        .unwrap_or_default(),
                };
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::RenamePlace { place, name });
                }
            }
            Message::RenamePlaceInput(wid, typed) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::RenamePlace { name, .. }) = &mut w.dialog
                {
                    *name = typed;
                }
            }
            Message::ConfirmRenamePlace(wid) => self.on_confirm_rename_place(wid),
            _ => {}
        }
    }

    /// Rewrite the files carrying `old` off the main thread, as renamed to `new` or with
    /// it taken off, then let the tag follow.
    fn retag(&self, old: String, new: Option<String>) {
        let (files, trashed) = crate::tags::carriers(&old);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (old, new) = blocking::unblock(move || {
                crate::tags::rewrite_files(&files, &trashed, &old, new.as_deref());
                (old, new)
            })
            .await;
            sender.send(Message::Retagged(old, new));
        })
        .detach();
    }

    pub(super) fn on_add_bookmark(&mut self, wid: WindowId, loc: &Location) {
        crate::bookmarks::add(loc);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }

    pub(super) fn on_drag_sidebar_item(
        &mut self,
        wid: WindowId,
        section: SidebarSection,
        item: String,
        index: usize,
        phase: DragPhase,
    ) {
        match phase {
            DragPhase::Began => {
                self.close_menu(wid);
                self.sidebar_drag = Some(SidebarDrag {
                    win: wid,
                    section,
                    item,
                    at: index,
                });
            }
            DragPhase::Moved => {}
            DragPhase::Ended | DragPhase::Refused => {
                self.sidebar_drag = None;
            }
        }
    }

    pub(super) fn on_sidebar_item_over(
        &mut self,
        wid: WindowId,
        section: SidebarSection,
        before: usize,
    ) -> bool {
        if let Some(drag) = self
            .sidebar_drag
            .as_mut()
            .filter(|d| d.win == wid && d.section == section)
        {
            let to = if before > drag.at { before - 1 } else { before };
            if to != drag.at {
                drag.at = to;
                return true;
            }
        }
        false
    }

    pub(super) fn on_drop_sidebar_item(
        &mut self,
        wid: WindowId,
        section: SidebarSection,
        slot: Option<usize>,
        fallback: Option<Box<Message>>,
    ) {
        let Some(mut drag) = self
            .sidebar_drag
            .take()
            .filter(|d| d.win == wid && d.section == section)
        else {
            if let Some(msg) = fallback {
                self.handle(*msg);
            }
            return;
        };
        if let Some(before) = slot {
            drag.at = if before > drag.at { before - 1 } else { before };
        }
        let show_hidden = self.win(wid).is_some_and(|w| w.sidebar_show_hidden);
        Self::commit_sidebar_drop(&drag, show_hidden);
    }

    pub(super) fn on_bookmark_folders(&mut self, wid: WindowId, paths: Vec<PathBuf>) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            // A share that stopped answering would hold the window up.
            let folders = blocking::unblock(move || {
                paths
                    .into_iter()
                    .filter(|path| path.is_dir())
                    .collect::<Vec<_>>()
            })
            .await;
            for folder in folders {
                sender.send(Message::AddBookmark(wid, Location::Path(folder)));
            }
        })
        .detach();
    }

    pub(super) fn on_remove_bookmark(&mut self, wid: WindowId, loc: &Location) {
        crate::bookmarks::remove(loc);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }

    pub(super) fn on_hide_sidebar_place(&mut self, wid: WindowId, key: &str, hide: bool) {
        crate::prefs::set_place_hidden(key, hide);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }

    pub(super) fn on_toggle_sidebar_show_hidden(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.sidebar_show_hidden = !w.sidebar_show_hidden;
            w.context_menu = None;
        }
    }

    pub(super) fn on_hide_computer_place(&mut self, wid: WindowId, key: &str, hide: bool) {
        crate::prefs::set_hidden_on_computer(key, hide);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }
}
