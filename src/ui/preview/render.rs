use std::path::PathBuf;
use std::rc::Rc;

use meridian_style::DIM;
use meridian_toolkit::video::VideoEvent;
use meridian_toolkit::{
    Align, Drag, Font, Insets, Keystroke, Keysym, SyntaxHighlighter, View, Widget, WidgetAccess,
    WidgetInput, WidgetLayout, WidgetLook, capsule, code_editor, column, dialog, fitted_picture,
    icon_button, label, overlay, spinner, themed_icon,
};

use crate::entry::FileEntry;
use crate::tr;
use crate::ui::state::{Message, WindowId};

use super::{
    DIALOG_HEADER, IMAGE_SHAPE, INFO_SHAPE, MIN_SIDE, PAGE_POINTS, Preview, Shown, TEXT_LIMIT,
    TEXT_SHAPE, TextEditor, Video, ZOOM_STEP, filled, fit_scale, fitted, placed, room,
};

/// How many characters wide a tab is drawn.
const TAB_WIDTH: usize = 4;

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
                .on_toolbar()
                .enabled(zoomed)
                .on_press_maybe(zoom.map(|_| Message::PreviewZoom(win_id, 1.0 / ZOOM_STEP))),
        ),
        label(level)
            .font(Font::SMALL)
            .min_width(48.0)
            .align(Align::Center, Align::Center)
            .into(),
        icon_button("zoom-fit-best-symbolic", tr!("fit-to-window"))
            .on_toolbar()
            .enabled(zoomed)
            .on_press_maybe(zoom.map(|_| Message::PreviewZoom(win_id, 0.0)))
            .into(),
        icon_button("zoom-in-symbolic", tr!("zoom-in"))
            .on_toolbar()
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
                    .on_toolbar()
                    .enabled(has_prev)
                    .on_press_maybe(has_prev.then_some(Message::PreviewPage(win_id, -1))),
            ),
            label(format!("{} / {count}", page + 1))
                .font(Font::SMALL)
                .min_width(48.0)
                .align(Align::Center, Align::Center)
                .into(),
            icon_button("go-next-symbolic", tr!("next-page"))
                .on_toolbar()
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
