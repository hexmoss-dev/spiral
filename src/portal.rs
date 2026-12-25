//! xdg-desktop-portal FileChooser backend. The D-Bus side (`backend`) runs on a background
//! thread and forwards each request to the UI event loop, where `chooser_window` shows the dialog.

pub mod backend;
pub mod chooser_window;

use ashpd::WindowIdentifierType;
use ashpd::backend::Result;
use ashpd::desktop::file_chooser::{
    OpenFileOptions, SaveFileOptions, SaveFilesOptions, SelectedFiles,
};
use futures_channel::oneshot;

pub enum Kind {
    Open(OpenFileOptions),
    Save(SaveFileOptions),
    SaveFiles(SaveFilesOptions),
}

/// One portal request, everything in it is `Send`.
pub struct Request {
    pub kind: Kind,
    pub title: String,
    pub parent: Option<WindowIdentifierType>,
    /// Dropped on the other end when the portal closes the request.
    pub reply: oneshot::Sender<Result<SelectedFiles>>,
}

/// Encodes `path` as an `ashpd::FilePath` for headless portal tests.
#[doc(hidden)]
pub fn file_path(path: &std::path::Path) -> ashpd::FilePath {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    let ctx = ashpd::zbus::zvariant::serialized::Context::new_dbus(
        ashpd::zbus::zvariant::Endian::Little,
        0,
    );
    let encoded = ashpd::zbus::zvariant::to_bytes(ctx, &bytes).expect("encode portal path");
    encoded.deserialize().expect("decode portal path").0
}
