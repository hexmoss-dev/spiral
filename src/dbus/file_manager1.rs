//! `org.freedesktop.FileManager1` served over `zbus` so browsers and other applications
//! can ask Spiral to show folders, select files, or open item properties.

use std::path::PathBuf;

use meridian_desktop::exec::path_of_uri;
use zbus::fdo::RequestNameFlags;

use crate::location::Location;

#[derive(Debug, Clone)]
pub enum FileManager1Request {
    Folders(Vec<Location>),
    Items(Vec<PathBuf>),
    ItemProperties(Vec<PathBuf>),
}

struct Service {
    tx: async_channel::Sender<FileManager1Request>,
}

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl Service {
    async fn show_folders(&self, uris: Vec<String>, startup_id: String) {
        let _ = startup_id;
        let locs: Vec<Location> = uris.iter().filter_map(|u| Location::from_uri(u)).collect();
        if !locs.is_empty() {
            let _ = self.tx.send(FileManager1Request::Folders(locs)).await;
        }
    }

    async fn show_items(&self, uris: Vec<String>, startup_id: String) {
        let _ = startup_id;
        let paths: Vec<PathBuf> = uris.iter().filter_map(|u| path_of_uri(u)).collect();
        if !paths.is_empty() {
            let _ = self.tx.send(FileManager1Request::Items(paths)).await;
        }
    }

    async fn show_item_properties(&self, uris: Vec<String>, startup_id: String) {
        let _ = startup_id;
        let paths: Vec<PathBuf> = uris.iter().filter_map(|u| path_of_uri(u)).collect();
        if !paths.is_empty() {
            let _ = self
                .tx
                .send(FileManager1Request::ItemProperties(paths))
                .await;
        }
    }
}

/// Start serving `org.freedesktop.FileManager1` on the session bus on a background task,
/// returning a receiver of incoming requests and a handle that owns the connection.
pub fn start() -> (
    async_channel::Receiver<FileManager1Request>,
    meridian_loop::Task,
) {
    let (tx, rx) = async_channel::unbounded();
    let task = meridian_loop::Task::start(async move {
        let Ok(bus) = zbus::Connection::session().await else {
            tracing::warn!("FileManager1: cannot connect to session bus");
            return;
        };
        if let Err(err) = bus
            .object_server()
            .at("/org/freedesktop/FileManager1", Service { tx })
            .await
        {
            tracing::warn!("FileManager1: object registration failed: {err}");
            return;
        }
        if let Err(err) = bus
            .request_name_with_flags(
                "org.freedesktop.FileManager1",
                RequestNameFlags::AllowReplacement.into(),
            )
            .await
        {
            tracing::debug!("FileManager1: bus name not acquired: {err}");
        }
        // Keep the connection alive for the lifetime of the task.
        std::future::pending::<()>().await;
    });
    (rx, task)
}
