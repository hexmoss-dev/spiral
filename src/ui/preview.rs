//! The Space preview: a file shown without opening an application, in a card the shape of
//! what it holds and as large as the window it opens over allows.

mod loader;
mod render;

#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use meridian_toolkit::video::{VideoEvent, VideoPlayer};
use meridian_toolkit::{
    CodeEditorHandle, Display, DragPhase, KeptPicture, Phase, Pinch, ScrollDelta, Transform,
};

use crate::entry::FileEntry;
use crate::ui::state::DragStep;
use crate::ui::syntax::SyntectHighlighter;

#[cfg(test)]
use loader::{IMAGE_LIMIT, TempDirGuard};

pub use loader::RenderedPage;
pub(crate) use loader::{draw_page, load};
pub(crate) use render::{build, build_standalone, quick_card};

/// How much of a text file is read; a log of any size still opens at once.
const TEXT_LIMIT: usize = 256 * 1024;
/// How long a file has to stay chosen before it is loaded, so that running through a
/// folder with the arrows does not start a decoder for every file passed over.
pub(crate) const LOAD_DELAY: Duration = Duration::from_millis(120);
/// How long a preview waits before it shows, for its file's shape and picture: one that
/// comes sooner opens the card at its own size, with nothing in its place before.
pub(crate) const REVEAL_DELAY: Duration = Duration::from_millis(150);
/// How much of the window the preview may take, and the room it has while the window has
/// not been laid out.
const WINDOW_SHARE: f32 = 0.82;
const ROOM_UNKNOWN: (f32, f32) = (900.0, 620.0);
const MIN_SIDE: f32 = 180.0;
/// The area a picture smaller than this opens with, in its own proportions and enlarged to
/// fill it: a card the size of a stamp has no room for its name or the zoom buttons.
const FLOOR_AREA: f32 = 560.0 * 420.0;
/// Shapes for what has no proportions of its own: text to read, a picture whose header
/// says nothing, and the icon for everything else.
const TEXT_SHAPE: (f32, f32) = (760.0, 514.0);
const IMAGE_SHAPE: (f32, f32) = (720.0, 494.0);
const INFO_SHAPE: (f32, f32) = (340.0, 214.0);
/// A4 upright in points, what most PDFs turn out to be.
const PAGE_POINTS: (f32, f32) = (595.28, 841.89);
/// Zoom: one step of the buttons, the keys or the wheel, and how far it goes either way;
/// in, that is past the fit or the picture's own size, whichever is larger.
const ZOOM_STEP: f32 = 1.25;
const ZOOM_MIN: f32 = 0.05;
const ZOOM_MAX: f32 = 8.0;
/// Dialog header height from the toolkit HIG, used to locate the picture
/// frame's center inside a centered dialog.
const DIALOG_HEADER: f32 = 47.0;

/// What a preview shows of its file, once loaded.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Shown {
    #[default]
    Nothing,
    Text(TextPreview),
    /// A picture, and its own size upright where its header says it.
    Picture(PathBuf, Option<(f32, f32)>),
    /// The pages of a PDF, each drawn once it is turned to, and the size of the first.
    Pages {
        pages: Vec<Option<RenderedPage>>,
        size: Option<(f32, f32)>,
    },
    /// A video's upright aspect shape, held while stepping to another file.
    VideoShape((f32, f32)),
}

struct VideoInner {
    player: VideoPlayer,
    size: (f32, f32),
    _tick_task: meridian_loop::Task,
}

/// Active MP4 video playback held on the UI thread.
#[derive(Clone)]
pub struct Video(Rc<VideoInner>);

impl Video {
    pub(crate) fn open(
        path: &Path,
        display: &Display,
        on_tick: impl Fn() + 'static,
    ) -> Option<Self> {
        let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
        let player = VideoPlayer::open_notifying(path, display.frame_sink(), move || {
            let _ = wake_tx.try_send(());
        })
        .ok()?;
        let state = player.state();
        let size = upright_video(state.coded_size, state.transform);
        player.play();
        let tick_task = meridian_loop::Task::start(async move {
            while wake_rx.recv().await.is_ok() {
                on_tick();
            }
        });
        Some(Self(Rc::new(VideoInner {
            player,
            size,
            _tick_task: tick_task,
        })))
    }

    pub(crate) fn apply(&self, event: VideoEvent) {
        self.0.player.apply(event);
    }

    pub(crate) fn size(&self) -> (f32, f32) {
        self.0.size
    }
}

impl PartialEq for Video {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Video {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Video")
    }
}

/// Whether `mime` is an MP4 container that `meridian-toolkit`'s video player can open.
pub(crate) fn is_mp4_video(mime: &str) -> bool {
    matches!(mime, "video/mp4" | "video/quicktime" | "video/x-m4v")
}

fn upright_video((w, h): (u32, u32), transform: Transform) -> (f32, f32) {
    let (w, h) = (w as f32, h as f32);
    match transform {
        Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270 => (h, w),
        _ => (w, h),
    }
}

/// Loaded text content for a preview, bounded to [`TEXT_LIMIT`] bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPreview {
    pub text: Arc<str>,
    pub truncated: bool,
}

impl TextPreview {
    #[cfg(test)]
    pub(crate) fn full(text: &str) -> Self {
        Self {
            text: Arc::from(text),
            truncated: false,
        }
    }

    fn from_limited_bytes(mut bytes: Vec<u8>) -> Self {
        let truncated = bytes.len() > TEXT_LIMIT;
        if truncated {
            bytes.truncate(TEXT_LIMIT);
            trim_incomplete_utf8_tail(&mut bytes);
        }
        let text = String::from_utf8_lossy(&bytes);
        Self {
            text: Arc::from(text.as_ref()),
            truncated,
        }
    }
}

fn trim_incomplete_utf8_tail(bytes: &mut Vec<u8>) {
    let Some(mut start) = bytes.len().checked_sub(1) else {
        return;
    };
    let floor = bytes.len().saturating_sub(4);
    while start > floor && (bytes[start] & 0b1100_0000) == 0b1000_0000 {
        start -= 1;
    }
    if let Err(err) = std::str::from_utf8(&bytes[start..])
        && err.error_len().is_none()
    {
        bytes.truncate(start + err.valid_up_to());
    }
}

/// Read-only code editor handle and syntax highlighter held on the UI thread.
#[derive(Clone)]
pub struct TextEditor {
    pub(crate) handle: CodeEditorHandle,
    pub(crate) highlighter: Rc<SyntectHighlighter>,
    pub(crate) truncated: bool,
}

impl TextEditor {
    pub(crate) fn new(path: &Path, preview: &TextPreview) -> Self {
        let handle = CodeEditorHandle::from_str(&preview.text);
        let first_line = preview.text.lines().next();
        let highlighter = Rc::new(SyntectHighlighter::for_document(Some(path), first_line));
        Self {
            handle,
            highlighter,
            truncated: preview.truncated,
        }
    }
}

impl PartialEq for TextEditor {
    fn eq(&self, other: &Self) -> bool {
        self.handle == other.handle
            && Rc::ptr_eq(&self.highlighter, &other.highlighter)
            && self.truncated == other.truncated
    }
}

impl std::fmt::Debug for TextEditor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TextEditor")
            .field("handle", &self.handle)
            .field("truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

/// The picture a preview has read ahead of showing it, kept read while the preview
/// holds it.
#[derive(Clone)]
pub struct Reading(Rc<KeptPicture>);

impl Reading {
    pub(crate) fn new(kept: KeptPicture) -> Self {
        Self(Rc::new(kept))
    }
}

impl PartialEq for Reading {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Reading {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Reading")
    }
}

/// Zoom, pan, and midpoint at the start of an active pinch gesture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinchStart {
    pub zoom: f32,
    pub pan: (f32, f32),
    pub focal: (f32, f32),
}

/// A preview over a window.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub entry: FileEntry,
    pub shown: Shown,
    pub page: usize,
    /// None while it fits; else how many logical pixels a pixel of the picture takes.
    pub zoom: Option<f32>,
    /// How far the zoomed picture is moved from the middle, and where it was as a drag
    /// began.
    pub pan: (f32, f32),
    pub panned_from: (f32, f32),
    /// Zoom, pan, and focal point at the start of an active pinch gesture.
    pub pinch_start: Option<PinchStart>,
    pub loading: bool,
    /// Counts the files shown, so that what was loaded for one passed over is dropped.
    pub generation: u64,
    /// What the file previewed before showed, whose shape the card keeps while this one
    /// loads, so that stepping through files does not open each at a size of its own
    /// before its own.
    pub held: Option<Shown>,
    /// Whether the card shows: once the file's shape and picture are known, or once it
    /// has waited [`REVEAL_DELAY`] for them.
    pub revealed: bool,
    /// The picture shown read and ready to draw; until then its thumbnail stands in, in
    /// its place and shape.
    pub picture_read: bool,
    pub reading: Option<Reading>,
    pub text_editor: Option<TextEditor>,
    pub video: Option<Video>,
    /// Bumped when the video worker reports position or state changes so controls redraw.
    pub video_tick: u64,
}

impl Preview {
    pub(crate) fn of(entry: FileEntry, generation: u64) -> Self {
        Self {
            entry,
            shown: Shown::Nothing,
            page: 0,
            zoom: None,
            pan: (0.0, 0.0),
            panned_from: (0.0, 0.0),
            pinch_start: None,
            loading: true,
            generation,
            held: None,
            revealed: false,
            picture_read: false,
            reading: None,
            text_editor: None,
            video: None,
            video_tick: 0,
        }
    }

    pub(crate) fn apply_loaded(&mut self, shown: Shown) {
        self.text_editor = match &shown {
            Shown::Text(text) => Some(TextEditor::new(&self.entry.path, text)),
            _ => None,
        };
        self.shown = shown;
        self.loading = false;
    }

    /// The preview of `entry`, stepped to from this one: shown at once, in this one's
    /// shape until it is loaded.
    pub(crate) fn stepped_to(&self, entry: FileEntry, generation: u64) -> Self {
        let held = if let Some(video) = &self.video {
            Shown::VideoShape(video.size())
        } else {
            match (&self.shown, &self.held) {
                (Shown::Nothing, Some(held)) => held.clone(),
                (shown, _) => shown.clone(),
            }
        };
        Self {
            held: Some(held),
            revealed: true,
            ..Self::of(entry, generation)
        }
    }

    /// What the card is shaped by: what is shown, or while the file loads what was
    /// shown before it.
    fn shaped_by(&self) -> &Shown {
        match (&self.shown, &self.held) {
            (Shown::Nothing, Some(held)) if self.loading => held,
            (shown, _) => shown,
        }
    }

    /// The file of the picture to read before it is drawn, while it is not.
    pub(crate) fn to_read(&self) -> Option<PathBuf> {
        self.picture().map(|(path, _)| path.to_path_buf())
    }

    /// What stands in for the picture while it is read: the file's thumbnail, a drawing
    /// of its first page for a PDF.
    fn stand_in(&self) -> Option<&Path> {
        match &self.shown {
            Shown::Picture(..) => self.entry.thumbnail.as_deref(),
            Shown::Pages { .. } if self.page == 0 => self.entry.thumbnail.as_deref(),
            _ => None,
        }
    }

    /// The picture shown, and its own size, where there is one to zoom.
    fn picture(&self) -> Option<(&Path, (f32, f32))> {
        match &self.shown {
            Shown::Picture(path, size) => Some((path, size.unwrap_or(IMAGE_SHAPE))),
            Shown::Pages { pages, size } => pages
                .get(self.page)?
                .as_ref()
                .map(|page| (page.path.as_path(), size.unwrap_or(PAGE_POINTS))),
            _ => None,
        }
    }

    /// The shape of what it holds, within `room`.
    pub(crate) fn shape(&self, room: (f32, f32)) -> (f32, f32) {
        if let Some(video) = &self.video {
            let (width, height) = video.size();
            return filled(width, height, room);
        }
        match self.shaped_by() {
            Shown::Text(_) => (TEXT_SHAPE.0.min(room.0), TEXT_SHAPE.1.min(room.1)),
            Shown::Picture(_, Some((width, height))) => fitted(*width, *height, room),
            Shown::Picture(_, None) => (IMAGE_SHAPE.0.min(room.0), IMAGE_SHAPE.1.min(room.1)),
            Shown::Pages { size, .. } => {
                let (width, height) = size.unwrap_or(PAGE_POINTS);
                filled(width, height, room)
            }
            Shown::VideoShape((width, height)) => filled(*width, *height, room),
            Shown::Nothing => match &self.entry.thumbnail {
                Some(_) if self.loading => IMAGE_SHAPE,
                _ => INFO_SHAPE,
            },
        }
    }

    /// The zoom after a step of `step` (0 to fit) in a card `shape` large.
    pub(crate) fn zoomed(&self, step: f32, shape: (f32, f32)) -> Option<f32> {
        let (_, size) = self.picture()?;
        let fit = fit_scale(size, shape);
        if step <= 0.0 {
            return None;
        }
        let before = self.zoom.unwrap_or(fit);
        let wanted = (before * step).clamp(ZOOM_MIN, ZOOM_MAX * fit.max(1.0));
        // Zooming out stops at the fit instead of counting below it, where the picture
        // cannot follow the number any further.
        (wanted > fit).then_some(wanted)
    }

    /// What a double tap makes of the zoom: from the fit to the picture's own size, or
    /// twice the fit for one smaller than the card, and back.
    pub(crate) fn toggled(&self, shape: (f32, f32)) -> Option<f32> {
        if self.zoom.is_some() {
            return None;
        }
        let (_, size) = self.picture()?;
        let fit = fit_scale(size, shape);
        Some(if fit >= 1.0 { 2.0 * fit } else { 1.0 })
    }

    /// Updates zoom continuously during a touchpad or touchscreen pinch gesture,
    /// anchoring the picture under the pinch midpoint.
    pub(crate) fn pinch(&mut self, pinch: Pinch, shape: (f32, f32), window: Option<(f32, f32)>) {
        self.pinch_step(pinch.phase, pinch.scale, (pinch.x, pinch.y), shape, window);
    }

    fn pinch_step(
        &mut self,
        phase: Phase,
        scale: f32,
        focal: (f32, f32),
        shape: (f32, f32),
        window: Option<(f32, f32)>,
    ) {
        let Some((_, size)) = self.picture() else {
            self.pinch_start = None;
            return;
        };
        let fit = fit_scale(size, shape);
        let center = window.map_or((shape.0 / 2.0, shape.1 / 2.0), |(w, h)| {
            (w / 2.0, f32::midpoint(h, DIALOG_HEADER))
        });
        match phase {
            Phase::Down => {
                self.pinch_start = Some(PinchStart {
                    zoom: self.zoom.unwrap_or(fit),
                    pan: self.pan,
                    focal,
                });
            }
            Phase::Moved => {
                let start = *self.pinch_start.get_or_insert(PinchStart {
                    zoom: self.zoom.unwrap_or(fit),
                    pan: self.pan,
                    focal,
                });
                let wanted = (start.zoom * scale).clamp(ZOOM_MIN, ZOOM_MAX * fit.max(1.0));
                self.zoom = (wanted > fit).then_some(wanted);
                self.pan = match self.zoom {
                    Some(to) if start.zoom > 0.0 => {
                        let ratio = to / start.zoom;
                        let drawn = (size.0 * to, size.1 * to);
                        let f0 = (start.focal.0 - center.0, start.focal.1 - center.1);
                        let f1 = (focal.0 - center.0, focal.1 - center.1);
                        let pan = (
                            start.pan.0 * ratio + f1.0 - f0.0 * ratio,
                            start.pan.1 * ratio + f1.1 - f0.1 * ratio,
                        );
                        placed(drawn, shape, pan)
                    }
                    _ => (0.0, 0.0),
                };
            }
            Phase::Up | Phase::Canceled => {
                self.pinch_start = None;
            }
        }
    }

    /// Zooms on Ctrl+scroll (wheel notches or smooth touchpad pixels) or pans while zoomed.
    pub(crate) fn scroll(&mut self, delta: ScrollDelta, shape: (f32, f32)) {
        self.scroll_step(delta.dx, delta.dy, delta.notches, delta.keys.control, shape);
    }

    fn scroll_step(&mut self, dx: f32, dy: f32, notches: bool, control: bool, shape: (f32, f32)) {
        let Some((_, size)) = self.picture() else {
            return;
        };
        if control {
            let factor = if notches {
                ZOOM_STEP.powf(-dy)
            } else {
                1.005_f32.powf(-dy)
            };
            let before = self.zoom;
            self.zoom = self.zoomed(factor, shape);
            self.pan = match (before, self.zoom) {
                (Some(from), Some(to)) => {
                    let ratio = to / from;
                    let drawn = (size.0 * to, size.1 * to);
                    placed(drawn, shape, (self.pan.0 * ratio, self.pan.1 * ratio))
                }
                _ => (0.0, 0.0),
            };
        } else if let Some(zoom) = self.zoom {
            let drawn = (size.0 * zoom, size.1 * zoom);
            self.pan = placed(drawn, shape, (self.pan.0 - dx, self.pan.1 - dy));
        }
    }
}

/// The room a preview has over a window `size` large.
pub(crate) fn room(size: Option<(f32, f32)>) -> (f32, f32) {
    match size {
        Some((width, height)) if width > 0.0 && height > 0.0 => (
            (width * WINDOW_SHARE).max(MIN_SIDE),
            (height * WINDOW_SHARE).max(MIN_SIDE),
        ),
        _ => ROOM_UNKNOWN,
    }
}

/// `width` by `height` scaled to fill `room`, up or down: a page or a video.
fn filled(width: f32, height: f32, room: (f32, f32)) -> (f32, f32) {
    if width <= 0.0 || height <= 0.0 {
        return INFO_SHAPE;
    }
    let scale = (room.0 / width).min(room.1 / height);
    ((width * scale).round(), (height * scale).round())
}

/// `width` by `height` as it is, enlarged to `FLOOR_AREA` when it is smaller, and reduced
/// to fit `room` when it is larger than that.
fn fitted(width: f32, height: f32, room: (f32, f32)) -> (f32, f32) {
    if width <= 0.0 || height <= 0.0 {
        return INFO_SHAPE;
    }
    let floor = (FLOOR_AREA / (width * height)).sqrt().max(1.0);
    let scale = (room.0 / width).min(room.1 / height).min(floor);
    ((width * scale).round(), (height * scale).round())
}

/// How many logical pixels a pixel of a picture `size` large takes, fitted into `shape`.
fn fit_scale(size: (f32, f32), shape: (f32, f32)) -> f32 {
    (shape.0 / size.0).min(shape.1 / size.1)
}

/// How far from the middle of a frame `frame` large a picture drawn `drawn` large is
/// moved by `pan`: never so far that it leaves room on a side it covers.
fn placed(drawn: (f32, f32), frame: (f32, f32), pan: (f32, f32)) -> (f32, f32) {
    let along = |drawn: f32, frame: f32, pan: f32| {
        let spare = ((drawn - frame) / 2.0).max(0.0);
        pan.clamp(-spare, spare)
    };
    (
        along(drawn.0, frame.0, pan.0),
        along(drawn.1, frame.1, pan.1),
    )
}

/// The file chosen `delta` files before or after `from` in `entries`, folders passed over.
pub(crate) fn stepped<'a>(
    entries: &'a [FileEntry],
    from: &Path,
    delta: isize,
) -> Option<&'a FileEntry> {
    let at = entries.iter().position(|entry| entry.path == from)?;
    let files = |i: &usize| !entries[*i].is_dir;
    if delta < 0 {
        (0..at).rev().find(files)
    } else {
        (at + 1..entries.len()).find(files)
    }
    .map(|i| &entries[i])
}

/// Where a drag of the zoomed picture leaves it.
pub(crate) fn panned(preview: &mut Preview, drag: DragStep) {
    if drag.phase == DragPhase::Began {
        preview.panned_from = preview.pan;
    }
    preview.pan = (
        preview.panned_from.0 + drag.dx,
        preview.panned_from.1 + drag.dy,
    );
}

#[cfg(test)]
mod tests;
