use std::path::Path;

use meridian_style::DIM;
use meridian_toolkit::{
    Align, Answer, Font, Insets, View, WidgetInput, WidgetLayout, WidgetLook, alert, button,
    column, empty, entry, expander_row, label, password_entry, row, section, switch_row,
    themed_icon,
};

use crate::entry::FileEntry;
use crate::ops::job::{Resolution, name};
use crate::ops::{ErrorChoice, Question, Verb};
use crate::tr;
use crate::ui::state::{Message, Reply};

use super::Asking;

/// Window title for `asking` when shown as a standalone desktop window.
pub fn question_title(asking: &Asking) -> String {
    match &asking.question {
        Question::Conflict {
            destination, merge, ..
        } => {
            let dest_name = name(destination);
            if *merge {
                tr!("merge-folder-name", name = &dest_name)
            } else {
                tr!("replace-file-name", name = &dest_name)
            }
        }
        Question::Error { verb, file, .. } => match verb {
            Verb::Trashing => tr!("error-while-trashing-name", name = name(file)),
            Verb::Moving => tr!("error-while-moving-name", name = name(file)),
            Verb::Copying => tr!("error-while-copying-name", name = name(file)),
            Verb::Deleting => tr!("error-while-deleting-name", name = name(file)),
            Verb::Renaming => tr!("error-while-renaming-name", name = name(file)),
        },
        Question::PermanentDelete { file, .. } => {
            tr!("cannot-move-name-to-trash", name = name(file))
        }
        Question::IntoItself { is_move, .. } => {
            if *is_move {
                tr!("you-cannot-move-a-folder-into")
            } else {
                tr!("you-cannot-copy-a-folder-into")
            }
        }
        Question::Password { .. } => tr!("enter-password"),
    }
}

/// The question on screen, as an alert over the window.
pub fn question_view(asking: &Asking, clock_24h: bool) -> View<Message> {
    let reply = |reply: Reply| Message::Answer(reply);
    match &asking.question {
        Question::Conflict {
            destination, merge, ..
        } => conflict_view(asking, destination, *merge, clock_24h),
        Question::Error {
            verb,
            file,
            message,
            ..
        } => alert(match verb {
            Verb::Trashing => tr!("error-while-trashing-name", name = name(file)),
            Verb::Moving => tr!("error-while-moving-name", name = name(file)),
            Verb::Copying => tr!("error-while-copying-name", name = name(file)),
            Verb::Deleting => tr!("error-while-deleting-name", name = name(file)),
            Verb::Renaming => tr!("error-while-renaming-name", name = name(file)),
        })
        .body(message.clone())
        .answer(
            tr!("cancel"),
            Answer::Plain,
            reply(Reply::Error(ErrorChoice::Cancel)),
        )
        .answer(
            tr!("retry"),
            Answer::Plain,
            reply(Reply::Error(ErrorChoice::Retry)),
        )
        .answer(
            tr!("skip"),
            Answer::Suggested,
            reply(Reply::Error(ErrorChoice::Skip)),
        )
        .no_scrim()
        .into(),
        Question::PermanentDelete { file, more, .. } => {
            let body = if *more {
                tr!("this-location-does-not-support-trashing")
            } else {
                tr!("this-location-does-not-support-trashing-delete")
            };
            alert(tr!("cannot-move-name-to-trash", name = name(file)))
                .body(body)
                .answer(tr!("cancel"), Answer::Plain, reply(Reply::Delete(false)))
                .answer(
                    tr!("delete-permanently"),
                    Answer::Destructive,
                    reply(Reply::Delete(true)),
                )
                .no_scrim()
                .into()
        }
        Question::IntoItself { is_move, .. } => alert(if *is_move {
            tr!("you-cannot-move-a-folder-into")
        } else {
            tr!("you-cannot-copy-a-folder-into")
        })
        .body(tr!("the-destination-folder-is-inside-the"))
        .answer(tr!("ok"), Answer::Suggested, reply(Reply::Understood))
        .no_scrim()
        .into(),
        Question::Password {
            archive,
            exposed_to,
            ..
        } => {
            let field = password_entry(&asking.password)
                .revealable()
                .on_password_input(Message::QuestionPassword)
                .on_submit(reply(Reply::Password(true)))
                .autofocus();
            let protected = tr!("name-is-password-protected", name = name(archive));
            let body = match exposed_to {
                Some(program) => format!(
                    "{protected}\n\n{}",
                    tr!("program-takes-the-password-on-its", program = *program)
                ),
                None => protected,
            };
            alert(tr!("enter-password"))
                .body(body)
                .content(field)
                .answer(tr!("cancel"), Answer::Plain, reply(Reply::Password(false)))
                .answer(
                    tr!("extract"),
                    Answer::Suggested,
                    reply(Reply::Password(true)),
                )
                .no_scrim()
                .into()
        }
    }
}

fn conflict_view(
    asking: &Asking,
    destination: &Path,
    merge: bool,
    clock_24h: bool,
) -> View<Message> {
    let dest_name = name(destination);
    let dest_dir = destination.parent().map(name).unwrap_or_default();
    let (heading, body) = if merge {
        (
            tr!("merge-folder-name", name = &dest_name),
            tr!("merging-will-ask-for-confirmation-before"),
        )
    } else {
        (
            tr!("replace-file-name", name = &dest_name),
            tr!("another-file-with-the-same-name", folder = &dest_dir),
        )
    };
    let mut parts: Vec<View<Message>> = Vec::new();
    if let Some((original, incoming)) = &asking.files {
        let (first, second) = if merge {
            (tr!("original-folder"), tr!("merge-with"))
        } else {
            (tr!("original-file"), tr!("replace-with"))
        };
        parts.push(file_row(original, first, clock_24h));
        parts.push(file_row(incoming, second, clock_24h));
    }
    let renaming = asking
        .rename
        .as_ref()
        .map(|typed| typed.trim())
        .filter(|typed| !typed.is_empty() && *typed != dest_name);
    let expanded = asking.rename.is_some();
    let toggle_rename = if expanded {
        Message::QuestionName(None)
    } else {
        Message::QuestionName(Some(dest_name.clone()))
    };
    let rename_child: View<Message> = if let Some(typed) = &asking.rename {
        let mut field = entry(typed)
            .on_input(|text| Message::QuestionName(Some(text)))
            .autofocus()
            .expand_width();
        if let Some(new_name) = renaming {
            field = field.on_submit(Message::Answer(Reply::Conflict(Resolution::Rename(
                new_name.to_owned(),
            ))));
        }
        row![
            field,
            button(tr!("reset")).on_press(Message::QuestionName(Some(dest_name.clone())))
        ]
        .spacing(6.0)
        .margin(Insets::xy(12.0, 8.0))
        .into()
    } else {
        empty()
    };
    parts.push(
        section(String::new())
            .rows([
                View::from(
                    expander_row(tr!("select-a-new-name-for-the"), [rename_child])
                        .on_expand(expanded, toggle_rename),
                ),
                View::from(
                    switch_row(
                        tr!("apply-this-action-to-all-files"),
                        asking.apply_all && renaming.is_none(),
                        Message::QuestionApplyAll,
                    )
                    .enabled(renaming.is_none()),
                ),
            ])
            .into(),
    );
    let last = match renaming {
        Some(new_name) => (
            tr!("rename"),
            Reply::Conflict(Resolution::Rename(new_name.to_owned())),
        ),
        None if merge => (tr!("merge"), Reply::Conflict(Resolution::Replace)),
        None => (tr!("replace"), Reply::Conflict(Resolution::Replace)),
    };
    alert(heading)
        .body(body)
        .content(column(parts).spacing(12.0))
        .answer(
            tr!("cancel"),
            Answer::Plain,
            Message::Answer(Reply::Conflict(Resolution::Cancel)),
        )
        .answer(
            tr!("skip"),
            Answer::Plain,
            Message::Answer(Reply::Conflict(Resolution::Skip)),
        )
        .answer(last.0, Answer::Suggested, Message::Answer(last.1))
        .no_scrim()
        .into()
}

/// A file as the collision question shows it: its icon, `heading`, its size and when it
/// was last changed.
fn file_row(file: &FileEntry, heading: String, clock_24h: bool) -> View<Message> {
    let mut lines: Vec<View<Message>> = vec![
        label(heading)
            .font(Font::BODY.bold())
            .align(Align::Start, Align::Center)
            .into(),
    ];
    if !file.is_dir {
        lines.push(
            label(tr!("size-size", size = crate::prefs::size(file.size)))
                .opacity(DIM)
                .align(Align::Start, Align::Center)
                .into(),
        );
    }
    if let Some(modified) = &file.modified {
        lines.push(
            label(tr!(
                "last-modified-date",
                date = crate::prefs::date(modified, clock_24h)
            ))
            .opacity(DIM)
            .align(Align::Start, Align::Center)
            .into(),
        );
    }
    row![
        themed_icon(file.icon_names(), 48.0).align(Align::Center, Align::Center),
        column(lines)
            .spacing(2.0)
            .align(Align::Start, Align::Center),
    ]
    .spacing(12.0)
    .margin(Insets::default())
    .into()
}
