//! Quick preview lifecycle, navigation, zoom, pan, and video handlers for [`SpiralApp`].

use std::path::PathBuf;

use meridian_toolkit::App;
use meridian_toolkit::video::VideoEvent;

use crate::ui::SpiralApp;
use crate::ui::preview;
use crate::ui::state::{DragStep, Message, WindowDialog, WindowId};

impl SpiralApp {
    fn read_preview_picture(&mut self, wid: WindowId) {
        let display = self.display.clone();
        let sender = self.sender.clone();
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(preview)) = &mut w.dialog else {
            return;
        };
        let (Some(path), Some(display)) = (preview.to_read(), display) else {
            preview.picture_read = true;
            preview.revealed = true;
            return;
        };
        preview.picture_read = false;
        let generation = preview.generation;
        let read = path.clone();
        let kept = display.read_picture(&path, move |_| {
            sender.send(Message::PreviewPictureRead {
                win: wid,
                generation,
                path: read,
            });
        });
        preview.reading = Some(preview::Reading::new(kept));
    }

    pub(super) fn on_open_preview(&mut self, wid: WindowId) {
        self.close_menu(wid);
        if self
            .win(wid)
            .is_some_and(|w| matches!(w.dialog, Some(WindowDialog::Preview(_))))
        {
            if let Some(w) = self.win_mut(wid) {
                w.dialog = None;
            }
            if let Some(desktop) = &mut self.desktop
                && desktop.win == wid
            {
                desktop.preview_size = None;
            }
            return;
        }
        let Some(mut entry) = self
            .win(wid)
            .and_then(|w| w.pane().selected_entries().first().copied().cloned())
        else {
            return;
        };
        if entry.is_dir {
            return;
        }
        self.thumbnails.attach_to(&mut entry);
        self.preview_generation += 1;
        let generation = self.preview_generation;
        if let Some(w) = self.win_mut(wid) {
            w.dialog = Some(WindowDialog::Preview(preview::Preview::of(
                entry, generation,
            )));
        }
        App::update(self, Message::PreviewSettled(wid, generation));
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            meridian_loop::sleep(preview::REVEAL_DELAY).await;
            sender.send(Message::PreviewReveal(wid, generation));
        })
        .detach();
    }

    pub(super) fn on_preview_step(&mut self, wid: WindowId, delta: isize) {
        self.preview_generation += 1;
        let generation = self.preview_generation;
        let thumbs = self.thumbnails.clone();
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(shown)) = &w.dialog else {
            return;
        };
        let pane = w.pane();
        let Some(mut next) =
            preview::stepped(pane.visible_entries(), &shown.entry.path, delta).cloned()
        else {
            return;
        };
        thumbs.attach_to(&mut next);
        let path = next.path.clone();
        w.dialog = Some(WindowDialog::Preview(shown.stepped_to(next, generation)));
        let pane = w.pane_mut();
        pane.select_paths(std::slice::from_ref(&path));
        pane.cursor = Some(path);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            meridian_loop::sleep(preview::LOAD_DELAY).await;
            sender.send(Message::PreviewSettled(wid, generation));
        })
        .detach();
    }

    pub(super) fn on_preview_settled(&mut self, wid: WindowId, generation: u64) {
        let Some(entry) = self.win(wid).and_then(|w| match &w.dialog {
            Some(WindowDialog::Preview(shown)) if shown.generation == generation => {
                Some(shown.entry.clone())
            }
            _ => None,
        }) else {
            return;
        };
        if preview::is_mp4_video(&entry.mime_type)
            && let Some(display) = &self.display
        {
            let notify = self.sender.clone();
            if let Some(video) = preview::Video::open(&entry.path, display, move || {
                notify.send(Message::PreviewVideoTick(wid, generation));
            }) {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
                    && preview.generation == generation
                {
                    preview.video = Some(video);
                    preview.loading = false;
                    preview.revealed = true;
                }
                return;
            }
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let shown = blocking::unblock(move || preview::load(&entry)).await;
            sender.send(Message::PreviewLoaded {
                win: wid,
                generation,
                shown,
            });
        })
        .detach();
    }

    pub(super) fn on_preview_loaded(
        &mut self,
        win: WindowId,
        generation: u64,
        shown: crate::ui::preview::Shown,
    ) {
        if let Some(w) = self.win_mut(win)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
        {
            preview.apply_loaded(shown);
            self.read_preview_picture(win);
        }
    }

    pub(super) fn on_preview_reveal(&mut self, wid: WindowId, generation: u64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
        {
            preview.revealed = true;
        }
    }

    pub(super) fn on_preview_picture_read(
        &mut self,
        win: WindowId,
        generation: u64,
        path: PathBuf,
    ) {
        if let Some(w) = self.win_mut(win)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
            && preview.to_read().as_ref() == Some(&path)
        {
            preview.picture_read = true;
            preview.revealed = true;
        }
    }

    pub(super) fn on_preview_open(&mut self, wid: WindowId) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(preview)) = w.dialog.take() else {
            return;
        };
        let pane_idx = w.tab().active_pane;
        if let Some(desktop) = &mut self.desktop
            && desktop.win == wid
        {
            desktop.preview_size = None;
        }
        self.activate_entry(wid, pane_idx, preview.entry);
    }

    pub(super) fn on_preview_page(&mut self, wid: WindowId, delta: isize) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(preview)) = &mut w.dialog else {
            return;
        };
        let preview::Shown::Pages { pages, .. } = &preview.shown else {
            return;
        };
        let last = pages.len().saturating_sub(1);
        let page = preview.page.saturating_add_signed(delta).min(last);
        if page == preview.page {
            return;
        }
        let drawn = pages[page].is_some();
        preview.page = page;
        preview.zoom = None;
        preview.pan = (0.0, 0.0);
        if drawn {
            self.read_preview_picture(wid);
            return;
        }
        let (pdf, generation) = (preview.entry.path.clone(), preview.generation);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let drawn = blocking::unblock(move || preview::draw_page(&pdf, page)).await;
            sender.send(Message::PreviewPageDrawn {
                win: wid,
                generation,
                page,
                drawn,
            });
        })
        .detach();
    }

    pub(super) fn on_preview_page_drawn(
        &mut self,
        win: WindowId,
        generation: u64,
        page: usize,
        drawn: Option<preview::RenderedPage>,
    ) {
        if let Some(w) = self.win_mut(win)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
            && let preview::Shown::Pages { pages, .. } = &mut preview.shown
            && let Some(slot) = pages.get_mut(page)
        {
            *slot = drawn;
            if preview.page == page {
                self.read_preview_picture(win);
            }
        }
    }

    pub(super) fn on_preview_zoom(&mut self, wid: WindowId, step: f32) {
        if let Some(w) = self.win_mut(wid) {
            let room = preview::room(w.window_size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                let shape = preview.shape(room);
                let before = preview.zoom;
                preview.zoom = preview.zoomed(step, shape);
                // Zoomed around the middle: what was there stays there.
                preview.pan = match (before, preview.zoom) {
                    (Some(from), Some(to)) => {
                        let ratio = to / from;
                        (preview.pan.0 * ratio, preview.pan.1 * ratio)
                    }
                    _ => (0.0, 0.0),
                };
            }
        }
    }

    pub(super) fn on_preview_zoom_toggle(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let room = preview::room(w.window_size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                preview.zoom = preview.toggled(preview.shape(room));
                preview.pan = (0.0, 0.0);
            }
        }
    }

    pub(super) fn on_preview_pinch(&mut self, wid: WindowId, pinch: meridian_toolkit::Pinch) {
        if let Some(w) = self.win_mut(wid) {
            let size = w.window_size;
            let room = preview::room(size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                let shape = preview.shape(room);
                preview.pinch(pinch, shape, size);
            }
        }
    }

    pub(super) fn on_preview_scroll(
        &mut self,
        wid: WindowId,
        delta: meridian_toolkit::ScrollDelta,
    ) {
        if let Some(w) = self.win_mut(wid) {
            let room = preview::room(w.window_size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                let shape = preview.shape(room);
                preview.scroll(delta, shape);
            }
        }
    }

    pub(super) fn on_preview_pan(&mut self, wid: WindowId, drag: DragStep) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
        {
            preview::panned(preview, drag);
        }
    }

    pub(super) fn on_preview_video(&mut self, wid: WindowId, event: VideoEvent) {
        if let Some(w) = self.win(wid)
            && let Some(WindowDialog::Preview(preview)) = &w.dialog
            && let Some(video) = &preview.video
        {
            video.apply(event);
        }
    }

    pub(super) fn on_preview_video_tick(&mut self, wid: WindowId, generation: u64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
        {
            preview.video_tick = preview.video_tick.wrapping_add(1);
        }
    }
}
