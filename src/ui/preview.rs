//! The Space preview: a file shown without opening an application, in a card the shape of
//! what it holds and as large as the window it opens over allows.

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use meridian_style::DIM;
use meridian_toolkit::video::{VideoEvent, VideoPlayer};
use meridian_toolkit::{
    Align, CodeEditorHandle, Display, Drag, DragPhase, Font, Insets, KeptPicture, Keystroke,
    Keysym, Phase, Pinch, ScrollDelta, SyntaxHighlighter, Transform, View, Widget, WidgetAccess,
    WidgetInput, WidgetLayout, WidgetLook, capsule, code_editor, column, dialog, fitted_picture,
    icon_button, label, overlay, spinner, themed_icon,
};

use crate::file_utils::{self, FileEntry};
use crate::tr;
use crate::ui::state::{DragStep, Message, WindowId};
use crate::ui::syntax::SyntectHighlighter;

/// How much of a text file is read; a log of any size still opens at once.
const TEXT_LIMIT: usize = 256 * 1024;
/// Images past this size on disk, or past this many pixels, are shown by their thumbnail
/// rather than decoded whole: a panorama decodes to four bytes a pixel.
const IMAGE_LIMIT: u64 = 128 * 1024 * 1024;
const IMAGE_PIXELS: u64 = 80_000_000;
/// Resolution PDF pages are drawn at.
const PDF_DPI: u32 = 150;
/// How long a file has to stay chosen before it is loaded, so that running through a
/// folder with the arrows does not start a decoder for every file passed over.
pub(crate) const LOAD_DELAY: Duration = Duration::from_millis(120);
/// How long a preview waits before it shows, for its file's shape and picture: one that
/// comes sooner opens the card at its own size, with nothing in its place before.
pub(crate) const REVEAL_DELAY: Duration = Duration::from_millis(150);
/// How many characters wide a tab is drawn.
const TAB_WIDTH: usize = 4;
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
/// How long the PDF tool may take over one page before it is killed.
const TOOL_TIMEOUT: Duration = Duration::from_secs(20);

/// A rendered PDF page PNG and its private temporary directory, removed when dropped.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    pub path: PathBuf,
    _dir: Arc<TempDirGuard>,
}

impl PartialEq for RenderedPage {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

#[derive(Debug)]
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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
            .finish()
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
            (w / 2.0, (h + DIALOG_HEADER) / 2.0)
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

fn thumbnail_or_nothing(entry: &FileEntry) -> Shown {
    match &entry.thumbnail {
        Some(thumb) => Shown::Picture(thumb.clone(), size_of(thumb)),
        None => Shown::Nothing,
    }
}

/// Runs on a worker thread: what the preview of `entry` shows.
pub(crate) fn load(entry: &FileEntry) -> Shown {
    let mime = entry.mime_type.as_str();
    if mime.starts_with("image/") {
        if entry.size > IMAGE_LIMIT {
            return thumbnail_or_nothing(entry);
        }
        return match image::image_dimensions(&entry.path) {
            Ok((width, height)) if u64::from(width) * u64::from(height) > IMAGE_PIXELS => {
                thumbnail_or_nothing(entry)
            }
            Ok((width, height)) => Shown::Picture(
                entry.path.clone(),
                Some(upright(&entry.path, (width as f32, height as f32))),
            ),
            Err(_) => Shown::Picture(entry.path.clone(), None),
        };
    }
    if mime == "application/pdf" {
        return match draw_page(&entry.path, 0) {
            Some(first) => {
                let pages = crate::metadata::pdf_pages(&entry.path).unwrap_or(1).max(1);
                let size = size_of(&first.path);
                let mut drawn = vec![None; pages as usize];
                drawn[0] = Some(first);
                Shown::Pages { pages: drawn, size }
            }
            None => Shown::Nothing,
        };
    }
    let db = file_utils::mime_db();
    if db.is_a(mime, "text/plain")
        && let Ok(file) = fs::File::open(&entry.path)
    {
        let cap = (TEXT_LIMIT + 1).min(entry.size.saturating_add(1) as usize);
        let mut bytes = Vec::with_capacity(cap);
        if std::io::Read::read_to_end(
            &mut std::io::Read::take(file, (TEXT_LIMIT + 1) as u64),
            &mut bytes,
        )
        .is_ok()
        {
            crate::ui::syntax::prime();
            return Shown::Text(TextPreview::from_limited_bytes(bytes));
        }
    }
    match &entry.thumbnail {
        Some(thumb) => Shown::Picture(thumb.clone(), size_of(thumb)),
        None => Shown::Nothing,
    }
}

/// `size` as the picture at `path` is shown, turned upright as its EXIF tag says.
fn upright(path: &Path, (width, height): (f32, f32)) -> (f32, f32) {
    if (5..=8).contains(&crate::thumbnails::read_exif_orientation(path)) {
        (height, width)
    } else {
        (width, height)
    }
}

/// The size of the PNG at `path`, from its header.
fn size_of(path: &Path) -> Option<(f32, f32)> {
    image::image_dimensions(path)
        .ok()
        .map(|(width, height)| (width as f32, height as f32))
}

/// Runs on a worker thread: page `page` (from 0) of the PDF at `pdf`, drawn in the
/// sandbox by `pdftoppm` or `mutool`.
pub(crate) fn draw_page(pdf: &Path, page: usize) -> Option<RenderedPage> {
    let tool = file_utils::find_program_in_path("pdftoppm")
        .or_else(|| file_utils::find_program_in_path("mutool"))?;
    let work = crate::sandbox::private_dir("spiral-pdf")?;
    let guard = Arc::new(TempDirGuard(work.clone()));
    let sandbox = crate::sandbox::command(&tool.to_string_lossy())?;
    let number = (page + 1).to_string();
    let dpi = PDF_DPI.to_string();
    let mut cmd = std::process::Command::new(&sandbox.argv[0]);
    cmd.args(&sandbox.argv[1..]);
    cmd.arg("--ro-bind").arg(pdf).arg("/tmp/in.pdf");
    cmd.arg("--bind").arg(&work).arg("/tmp/out");
    cmd.arg("--").arg(&tool);
    if tool
        .file_name()
        .is_some_and(|n| n.to_string_lossy().contains("mutool"))
    {
        cmd.args([
            "draw",
            "-r",
            &dpi,
            "-o",
            "/tmp/out/page.png",
            "/tmp/in.pdf",
            &number,
        ]);
    } else {
        cmd.args([
            "-png",
            "-r",
            &dpi,
            "-f",
            &number,
            "-l",
            &number,
            "-singlefile",
            "/tmp/in.pdf",
            "/tmp/out/page",
        ]);
    }
    let ran = crate::sandbox::run_bounded(&mut cmd, sandbox.seccomp, TOOL_TIMEOUT);
    let drawn = work.join("page.png");
    let kept = ran.is_ok_and(|ran| ran.ok) && drawn.is_file();
    kept.then_some(RenderedPage {
        path: drawn,
        _dir: guard,
    })
}

/// The preview card over the window `win_id`, whose size is `window`.
pub(crate) fn build(
    win_id: WindowId,
    preview: &Preview,
    window: Option<(f32, f32)>,
) -> View<Message> {
    let shape = preview.shape(room(window));
    build_card(win_id, preview, shape)
}

/// Standalone resizable preview card for `spiral-desktop`, returning the view,
/// initial window size, and minimum window size.
pub(crate) fn build_standalone(
    win_id: WindowId,
    preview: &Preview,
    sized: Option<(f32, f32)>,
) -> (View<Message>, (u32, u32), (u32, u32)) {
    let initial = preview.shape(room(None));
    let body_shape = sized.map_or(initial, |(w, h)| {
        (w.max(MIN_SIDE), (h - DIALOG_HEADER).max(MIN_SIDE))
    });
    let view = build_card(win_id, preview, body_shape)
        .min_size(MIN_SIDE, MIN_SIDE + DIALOG_HEADER)
        .max_width(f32::INFINITY)
        .align(Align::Fill, Align::Fill)
        .expand()
        .on_sized(move |w, h| Message::DesktopPreviewSized(win_id, (w, h)));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "positive logical preview dimensions"
    )]
    let initial_size = (
        initial.0.round() as u32,
        (initial.1 + DIALOG_HEADER).round() as u32,
    );
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "positive constant minimum preview dimensions"
    )]
    let min_size = (MIN_SIDE as u32, (MIN_SIDE + DIALOG_HEADER) as u32);
    (view, initial_size, min_size)
}

fn fitted_frame<M: 'static>(path: PathBuf, shape: (f32, f32)) -> View<M> {
    fitted_picture(path)
        .min_size(shape.0, shape.1)
        .max_width(shape.0)
        .max_height(shape.1)
}

fn loading_frame<M: 'static>(thumb: Option<&PathBuf>, shape: (f32, f32)) -> View<M> {
    match thumb {
        Some(path) => fitted_frame(path.clone(), shape),
        None => overlay![spinner().align(Align::Center, Align::Center)]
            .min_size(shape.0, shape.1)
            .into(),
    }
}

fn build_card(win_id: WindowId, preview: &Preview, shape: (f32, f32)) -> View<Message> {
    let body: View<Message> = if let Some(video) = &preview.video {
        video_page(win_id, video, shape)
    } else {
        match (&preview.shown, preview.loading) {
            (Shown::Text(text), _) => {
                let step = Some((
                    Message::PreviewStep(win_id, -1),
                    Message::PreviewStep(win_id, 1),
                ));
                match &preview.text_editor {
                    Some(editor) => text_page(editor, preview.generation, shape, step),
                    None => text_page(
                        &TextEditor::new(&preview.entry.path, text),
                        preview.generation,
                        shape,
                        step,
                    ),
                }
            }
            (Shown::Picture(..) | Shown::Pages { .. }, _) => picture_page(win_id, preview, shape),
            (Shown::Nothing | Shown::VideoShape(_), true) => {
                loading_frame(preview.entry.thumbnail.as_ref(), shape)
            }
            (Shown::Nothing | Shown::VideoShape(_), false) => info_page(&preview.entry, shape),
        }
    };
    let zoom_in = Message::PreviewZoom(win_id, ZOOM_STEP);
    let zoom_out = Message::PreviewZoom(win_id, 1.0 / ZOOM_STEP);
    let fit = Message::PreviewZoom(win_id, 0.0);
    let mut card = dialog(
        preview.entry.display_name.clone(),
        Message::DismissDialog(win_id),
        body,
    )
    .width(shape.0)
    .no_scrim();
    for (key, message) in [
        ("space", Message::DismissDialog(win_id)),
        ("Return", Message::PreviewOpen(win_id)),
        ("KP_Enter", Message::PreviewOpen(win_id)),
        ("Left", Message::PreviewStep(win_id, -1)),
        ("Right", Message::PreviewStep(win_id, 1)),
        ("Page_Up", Message::PreviewPage(win_id, -1)),
        ("Page_Down", Message::PreviewPage(win_id, 1)),
        ("<Control>plus", zoom_in.clone()),
        ("<Control>equal", zoom_in.clone()),
        ("<Control>KP_Add", zoom_in),
        ("<Control>minus", zoom_out.clone()),
        ("<Control>KP_Subtract", zoom_out),
        ("<Control>0", fit.clone()),
        ("<Control>KP_0", fit),
    ] {
        card = card.shortcut(key, message);
    }
    if preview.video.is_some() {
        card = card
            .shortcut("k", Message::PreviewVideo(win_id, VideoEvent::TogglePlay))
            .shortcut("m", Message::PreviewVideo(win_id, VideoEvent::ToggleMute));
    }
    card.into()
}

fn video_page(win_id: WindowId, video: &Video, shape: (f32, f32)) -> View<Message> {
    let surface = video
        .0
        .player
        .surface::<Message>()
        .on_press(Message::PreviewVideo(win_id, VideoEvent::TogglePlay));
    let controls = video
        .0
        .player
        .controls(move |ev| Message::PreviewVideo(win_id, ev))
        .align(Align::Fill, Align::End)
        .margin(Insets::all(12.0));
    overlay![surface, controls]
        .min_size(shape.0, shape.1)
        .max_width(shape.0)
        .max_height(shape.1)
        .clip()
        .into()
}

fn preview_step_key<M: Clone>(keystroke: &Keystroke, prev: &M, next: &M) -> Option<M> {
    if !keystroke.pressed {
        return None;
    }
    let keys = keystroke.modifiers;
    if keys.control || keys.alt || keys.logo || keys.shift {
        return None;
    }
    match keystroke.keysym {
        Keysym::Left | Keysym::KP_Left => Some(prev.clone()),
        Keysym::Right | Keysym::KP_Right => Some(next.clone()),
        _ => None,
    }
}

/// Read-only syntax-highlighted text preview backed by [`meridian_toolkit::CodeEditor`].
fn text_page<M: Clone + 'static>(
    editor: &TextEditor,
    key_id: u64,
    shape: (f32, f32),
    step_messages: Option<(M, M)>,
) -> View<M> {
    let code = code_editor(&editor.handle)
        .highlighter_rc(Rc::clone(&editor.highlighter) as Rc<dyn SyntaxHighlighter>)
        .show_line_numbers(true)
        .highlight_current_line(false)
        .word_wrap(false)
        .read_only(true)
        .tab_width(TAB_WIDTH)
        .accessible_name(tr!("quick-preview"))
        .key(("preview-code", key_id));
    let code: View<M> = match step_messages {
        Some((prev, next)) => code
            .on_key(move |keystroke| preview_step_key(keystroke, &prev, &next))
            .into(),
        None => code.into(),
    };
    if !editor.truncated {
        return code
            .min_size(shape.0, shape.1)
            .max_width(shape.0)
            .max_height(shape.1);
    }
    let notice = label(tr!(
        "preview-truncated",
        limit = crate::prefs::size(TEXT_LIMIT as u64)
    ))
    .font(Font::SMALL)
    .opacity(DIM)
    .margin(Insets::xy(12.0, 6.0));
    column![code.expand(), notice]
        .min_size(shape.0, shape.1)
        .max_width(shape.0)
        .max_height(shape.1)
        .into()
}

/// A picture or a PDF page: fitted to the card until zoomed, then moved by dragging it.
fn picture_page(win_id: WindowId, preview: &Preview, shape: (f32, f32)) -> View<Message> {
    let Some((path, size)) = preview.picture() else {
        return overlay![spinner().align(Align::Center, Align::Center)]
            .min_size(shape.0, shape.1)
            .into();
    };
    // Laid out fitted and drawn larger, so that the card keeps its size as it zooms.
    let fit = fit_scale(size, shape);
    let fitted = (size.0 * fit, size.1 * fit);
    let times = preview.zoom.map_or(1.0, |zoom| zoom / fit);
    let (x, y) = placed((fitted.0 * times, fitted.1 * times), shape, preview.pan);
    let drawn = match preview.stand_in() {
        Some(stand_in) if !preview.picture_read => stand_in,
        _ => path,
    };
    let picture = fitted_picture(drawn.to_path_buf())
        .min_size(fitted.0, fitted.1)
        .max_width(fitted.0)
        .max_height(fitted.1)
        .scale(times)
        .offset(x, y)
        .align(Align::Center, Align::Center);
    let frame = overlay![picture]
        .min_size(shape.0, shape.1)
        .max_width(shape.0)
        .max_height(shape.1)
        .clip()
        .on_pinch(move |pinch| Message::PreviewPinch(win_id, pinch))
        .on_scroll(move |delta| Message::PreviewScroll(win_id, delta))
        .on_double_tap(Message::PreviewZoomToggle(win_id));
    let frame = if preview.zoom.is_some() {
        frame.on_drag(move |drag: Drag| Message::PreviewPan(win_id, drag.into()))
    } else {
        frame
    };
    let pages = match &preview.shown {
        Shown::Pages { pages, .. } => Some((preview.page, pages.len())),
        _ => None,
    };
    overlay![frame, zoom_controls(win_id, preview.zoom, pages)].into()
}

/// The zoom of a picture at `zoom` (none while it fits), and the page and the count of
/// pages of a PDF, on capsules floating over the bottom of the picture.
fn zoom_controls(
    win_id: WindowId,
    zoom: Option<f32>,
    pages: Option<(usize, usize)>,
) -> View<Message> {
    let level = zoom.map_or_else(|| tr!("fit"), |zoom| format!("{}%", (zoom * 100.0).round()));
    let zoomed = zoom.is_some();
    let zooming = vec![
        View::from(
            icon_button("zoom-out-symbolic", tr!("zoom-out"))
                .flat()
                .small()
                .enabled(zoomed)
                .on_press_maybe(zoom.map(|_| Message::PreviewZoom(win_id, 1.0 / ZOOM_STEP))),
        ),
        label(level)
            .font(Font::SMALL)
            .min_width(48.0)
            .align(Align::Center, Align::Center)
            .into(),
        icon_button("zoom-fit-best-symbolic", tr!("fit-to-window"))
            .flat()
            .small()
            .enabled(zoomed)
            .on_press_maybe(zoom.map(|_| Message::PreviewZoom(win_id, 0.0)))
            .into(),
        icon_button("zoom-in-symbolic", tr!("zoom-in"))
            .flat()
            .small()
            .on_press(Message::PreviewZoom(win_id, ZOOM_STEP))
            .into(),
    ];
    let mut capsules = vec![capsule(zooming)];
    if let Some((page, count)) = pages {
        let has_prev = page > 0;
        let has_next = page + 1 < count;
        capsules.push(capsule([
            View::from(
                icon_button("go-previous-symbolic", tr!("previous-page"))
                    .flat()
                    .small()
                    .enabled(has_prev)
                    .on_press_maybe(has_prev.then_some(Message::PreviewPage(win_id, -1))),
            ),
            label(format!("{} / {count}", page + 1))
                .font(Font::SMALL)
                .min_width(48.0)
                .align(Align::Center, Align::Center)
                .into(),
            icon_button("go-next-symbolic", tr!("next-page"))
                .flat()
                .small()
                .enabled(has_next)
                .on_press_maybe(has_next.then_some(Message::PreviewPage(win_id, 1)))
                .into(),
        ]));
    }
    meridian_toolkit::row(capsules)
        .spacing(8.0)
        .align(Align::Center, Align::End)
        .margin(Insets::all(12.0))
        .into()
}

/// What has nothing to show: its icon, type and size.
fn info_page<M: 'static>(entry: &FileEntry, shape: (f32, f32)) -> View<M> {
    column![
        themed_icon(entry.icon_names(), 72.0).align(Align::Center, Align::Start),
        label(entry.type_description())
            .opacity(DIM)
            .align(Align::Center, Align::Start),
        label(crate::prefs::size(entry.size))
            .font(Font::SMALL)
            .opacity(DIM)
            .align(Align::Center, Align::Start),
    ]
    .spacing(8.0)
    .align(Align::Center, Align::Center)
    .min_size(shape.0, shape.1)
    .into()
}

/// A self-contained Space preview card for secondary surfaces such as the file chooser.
pub(crate) fn quick_card<M: Clone + 'static>(
    entry: &FileEntry,
    shown: &Shown,
    text_editor: Option<&TextEditor>,
    generation: u64,
    loading: bool,
    window: Option<(f32, f32)>,
    on_close: M,
) -> View<M> {
    let available = room(window);
    let shape = match shown {
        Shown::Text(_) => (TEXT_SHAPE.0.min(available.0), TEXT_SHAPE.1.min(available.1)),
        Shown::Picture(_, Some((w, h))) => fitted(*w, *h, available),
        Shown::Picture(_, None) => (
            IMAGE_SHAPE.0.min(available.0),
            IMAGE_SHAPE.1.min(available.1),
        ),
        Shown::Pages { size, .. } => {
            let (w, h) = size.unwrap_or(PAGE_POINTS);
            filled(w, h, available)
        }
        Shown::VideoShape((w, h)) => filled(*w, *h, available),
        Shown::Nothing => match &entry.thumbnail {
            Some(_) if loading => IMAGE_SHAPE,
            _ => INFO_SHAPE,
        },
    };
    let body: View<M> = match (shown, loading) {
        (Shown::Text(text), _) => match text_editor {
            Some(editor) => text_page(editor, generation, shape, None),
            None => text_page(&TextEditor::new(&entry.path, text), generation, shape, None),
        },
        (Shown::Picture(path, _), _) => fitted_frame(path.clone(), shape),
        (Shown::Pages { pages, .. }, _) => loading_frame(
            pages.first().and_then(|p| p.as_ref().map(|r| &r.path)),
            shape,
        ),
        (Shown::Nothing | Shown::VideoShape(_), true) => {
            loading_frame(entry.thumbnail.as_ref(), shape)
        }
        (Shown::Nothing | Shown::VideoShape(_), false) => info_page(entry, shape),
    };
    dialog(entry.display_name.clone(), on_close.clone(), body)
        .width(shape.0)
        .shortcut("space", on_close.clone())
        .shortcut("Escape", on_close)
        .into()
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
mod tests {
    use super::*;

    #[test]
    fn a_picture_opens_at_its_own_size_between_the_floor_and_the_room() {
        let room = (1148.0, 656.0);
        // Small: raised to the floor, in its own proportions.
        assert_eq!(fitted(320.0, 240.0, room), (560.0, 420.0));
        assert_eq!(fitted(48.0, 48.0, room), (485.0, 485.0));
        // In between: as it is.
        assert_eq!(fitted(800.0, 600.0, room), (800.0, 600.0));
        // Large: reduced to the room.
        assert_eq!(fitted(1920.0, 1080.0, room), (1148.0, 646.0));
        // The floor never takes it past the room.
        assert_eq!(fitted(100.0, 400.0, (400.0, 300.0)), (75.0, 300.0));
        // Pages fill the room whatever their size.
        assert_eq!(filled(320.0, 240.0, room), (875.0, 656.0));
        assert_eq!(filled(720.0, 1280.0, room), (369.0, 656.0));
    }

    #[test]
    fn the_room_is_a_share_of_the_window() {
        assert_eq!(room(Some((1400.0, 800.0))), (1148.0, 656.0));
        assert_eq!(room(Some((100.0, 100.0))), (MIN_SIDE, MIN_SIDE));
        assert_eq!(room(None), ROOM_UNKNOWN);
    }

    fn picture(width: f32, height: f32) -> Preview {
        let mut preview = Preview::of(FileEntry::default(), 0);
        preview.shown = Shown::Picture(PathBuf::from("/x.png"), Some((width, height)));
        preview.loading = false;
        preview
    }

    #[test]
    fn zooming_out_stops_at_the_fit_and_in_stops_at_its_most() {
        let preview = picture(2000.0, 1000.0);
        let shape = (1000.0, 500.0);
        assert_eq!(preview.zoomed(ZOOM_STEP, shape), Some(0.5 * ZOOM_STEP));
        assert_eq!(
            preview.zoomed(1.0 / ZOOM_STEP, shape),
            None,
            "below the fit"
        );
        assert_eq!(preview.zoomed(0.0, shape), None, "fit");
        let mut deep = preview.clone();
        deep.zoom = Some(ZOOM_MAX);
        assert_eq!(deep.zoomed(ZOOM_STEP, shape), Some(ZOOM_MAX));
    }

    #[test]
    fn a_double_tap_goes_to_the_picture_s_own_size_or_twice_a_small_one_s_fit() {
        let shape = (1000.0, 500.0);
        let large = picture(2000.0, 1000.0);
        assert_eq!(large.toggled(shape), Some(1.0));
        let small = picture(500.0, 250.0);
        assert_eq!(small.toggled(shape), Some(4.0));
        let mut zoomed = large.clone();
        zoomed.zoom = Some(1.0);
        assert_eq!(zoomed.toggled(shape), None, "and back");
    }

    #[test]
    fn a_zoomed_picture_is_moved_no_further_than_its_edges() {
        let frame = (100.0, 100.0);
        assert_eq!(
            placed((50.0, 50.0), frame, (30.0, 30.0)),
            (0.0, 0.0),
            "smaller: middle"
        );
        assert_eq!(placed((300.0, 100.0), frame, (0.0, 0.0)), (0.0, 0.0));
        assert_eq!(placed((300.0, 100.0), frame, (500.0, 0.0)), (100.0, 0.0));
        assert_eq!(placed((300.0, 100.0), frame, (-500.0, 0.0)), (-100.0, 0.0));
        assert_eq!(
            placed((300.0, 100.0), frame, (0.0, 40.0)),
            (0.0, 0.0),
            "fits down"
        );
    }

    #[test]
    fn text_preview_caps_large_files_without_splitting_utf8_sequences() {
        let short = TextPreview::from_limited_bytes(b"let x = 1;\n".to_vec());
        assert!(!short.truncated);
        assert_eq!(short.text.as_ref(), "let x = 1;\n");

        // Place a 3-byte character so TEXT_LIMIT cuts through its middle.
        let mut oversized = vec![b'a'; TEXT_LIMIT - 1];
        oversized.extend_from_slice("漢".as_bytes());
        oversized.push(b'z');
        let clipped = TextPreview::from_limited_bytes(oversized);
        assert!(clipped.truncated);
        assert_eq!(clipped.text.len(), TEXT_LIMIT - 1);
        assert!(!clipped.text.contains('\u{FFFD}'));
    }

    #[test]
    fn a_file_stepped_to_keeps_the_shape_of_the_one_before_until_it_loads() {
        let room = (1400.0, 900.0);
        let before = picture(800.0, 600.0);
        let next = before.stepped_to(FileEntry::default(), 1);
        assert!(next.revealed && next.loading);
        assert_eq!(next.shape(room), before.shape(room));
        let mut loaded = next.clone();
        loaded.shown = Shown::Picture(PathBuf::from("/y.png"), Some((600.0, 800.0)));
        loaded.loading = false;
        assert_eq!(loaded.shape(room), (600.0, 800.0), "then its own");
        let after = loaded.stepped_to(FileEntry::default(), 2);
        let further = after.stepped_to(FileEntry::default(), 3);
        assert_eq!(
            further.shape(room),
            (600.0, 800.0),
            "stepped on before it loaded"
        );
        assert!(!Preview::of(FileEntry::default(), 4).revealed, "opened");
    }

    #[test]
    fn the_arrows_step_over_folders_to_the_next_file() {
        let entry = |name: &str, is_dir: bool| FileEntry {
            path: PathBuf::from(name),
            is_dir,
            ..FileEntry::default()
        };
        let entries = [
            entry("a", false),
            entry("d", true),
            entry("b", false),
            entry("c", false),
        ];
        let path = |e: Option<&FileEntry>| e.map(|e| e.path.clone());
        assert_eq!(
            path(stepped(&entries, Path::new("a"), 1)),
            Some(PathBuf::from("b"))
        );
        assert_eq!(
            path(stepped(&entries, Path::new("b"), -1)),
            Some(PathBuf::from("a"))
        );
        assert_eq!(path(stepped(&entries, Path::new("c"), 1)), None, "the last");
        assert_eq!(
            path(stepped(&entries, Path::new("a"), -1)),
            None,
            "the first"
        );
    }

    #[test]
    fn continuous_pinch_and_scroll_zoom_and_pan_preview() {
        let shape = (1000.0, 500.0);
        let mut preview = picture(2000.0, 1000.0);

        preview.pinch_step(Phase::Down, 1.0, (500.0, 250.0), shape, None);
        preview.pinch_step(Phase::Moved, 2.0, (500.0, 250.0), shape, None);
        assert_eq!(preview.zoom, Some(1.0));
        preview.pinch_step(Phase::Up, 2.0, (500.0, 250.0), shape, None);
        assert!(preview.pinch_start.is_none());

        preview.scroll_step(40.0, -25.0, false, false, shape);
        assert_eq!(preview.pan, (-40.0, 25.0));

        preview.scroll_step(0.0, -1.0, true, true, shape);
        assert_eq!(preview.zoom, Some(ZOOM_STEP));
    }

    #[test]
    fn pinch_anchors_zoom_and_translation_around_focal_point() {
        let shape = (1000.0, 500.0);
        let mut preview = picture(2000.0, 1000.0);

        // Pinching at (600, 250) — 100 px right of frame center (500, 250) —
        // at 2x zoom shifts pan by -100 px so that image point stays under (600, 250).
        preview.pinch_step(Phase::Down, 1.0, (600.0, 250.0), shape, None);
        preview.pinch_step(Phase::Moved, 2.0, (600.0, 250.0), shape, None);
        assert_eq!(preview.zoom, Some(1.0));
        assert_eq!(preview.pan, (-100.0, 0.0));

        // Translating the two-finger midpoint +25 px right pans with the fingers.
        preview.pinch_step(Phase::Moved, 2.0, (625.0, 260.0), shape, None);
        assert_eq!(preview.pan, (-75.0, 10.0));
    }

    fn bmp_header_only(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 54];
        bytes[0..2].copy_from_slice(b"BM");
        bytes[2..6].copy_from_slice(&54u32.to_le_bytes());
        bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
        bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
        bytes[18..22].copy_from_slice(&width.to_le_bytes());
        bytes[22..26].copy_from_slice(&height.to_le_bytes());
        bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
        bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
        bytes
    }

    #[test]
    fn oversized_image_bytes_or_pixels_never_falls_through_to_raw_file() {
        let dir = tempfile::tempdir().unwrap();
        let bomb = dir.path().join("bomb.bmp");
        fs::write(&bomb, bmp_header_only(10_000, 10_000)).unwrap();
        assert_eq!(image::image_dimensions(&bomb).unwrap(), (10_000, 10_000));
        let bomb_entry = FileEntry {
            path: bomb.clone(),
            mime_type: "image/bmp".into(),
            size: 54,
            thumbnail: None,
            ..FileEntry::default()
        };
        assert_eq!(
            load(&bomb_entry),
            Shown::Nothing,
            "pixel-count overflow without thumbnail must not return raw path"
        );

        let thumb = dir.path().join("thumb.bmp");
        fs::write(&thumb, bmp_header_only(64, 64)).unwrap();
        let bomb_with_thumb = FileEntry {
            thumbnail: Some(thumb.clone()),
            ..bomb_entry
        };
        assert_eq!(
            load(&bomb_with_thumb),
            Shown::Picture(thumb, Some((64.0, 64.0))),
            "pixel-count overflow with thumbnail must use thumbnail"
        );

        let huge_bytes = dir.path().join("huge.bmp");
        fs::write(&huge_bytes, bmp_header_only(64, 64)).unwrap();
        let huge_entry = FileEntry {
            path: huge_bytes,
            mime_type: "image/bmp".into(),
            size: IMAGE_LIMIT + 1,
            thumbnail: None,
            ..FileEntry::default()
        };
        assert_eq!(
            load(&huge_entry),
            Shown::Nothing,
            "byte-size overflow without thumbnail must not return raw path"
        );
    }

    #[test]
    fn rendered_pdf_page_removes_temp_dir_on_drop() {
        let work = crate::sandbox::private_dir("spiral-pdf-test").unwrap();
        let page_path = work.join("page.png");
        fs::write(&page_path, b"png").unwrap();
        let rendered = RenderedPage {
            path: page_path,
            _dir: Arc::new(TempDirGuard(work.clone())),
        };
        let cloned = rendered.clone();
        drop(rendered);
        assert!(work.exists(), "temp dir must stay alive while cloned");
        drop(cloned);
        assert!(
            !work.exists(),
            "temp dir must be removed once last RenderedPage drops"
        );
    }
}
