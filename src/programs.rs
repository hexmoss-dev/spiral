//! The programs Spiral installs, each run from a `main` of a few lines in `crates/spiral`.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use ashpd::zbus;
use futures_util::StreamExt;

use crate::portal::backend::{ActiveSlot, BUS_NAME, MAX_ACTIVE_REQUESTS, SpiralChooser};
use crate::portal::chooser_window;

/// The file manager. Run [`crate::init_early`] first.
pub fn file_manager() -> ExitCode {
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("spiral {}", crate::config::VERSION);
        return ExitCode::SUCCESS;
    }
    crate::ui::run()
}

/// The `FileChooser` portal backend: serves `org.freedesktop.impl.portal.desktop.spiral` and
/// shows Spiral's chooser window for each request.
pub fn portal() -> ExitCode {
    let (tx, rx) = async_channel::bounded(MAX_ACTIVE_REQUESTS);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();

    std::thread::Builder::new()
        .name("portal-dbus".into())
        .spawn(move || {
            let result = zbus::block_on(async move {
                let failed = |e: zbus::Error| ashpd::PortalError::Failed(e.to_string());
                let connection = zbus::Connection::session().await.map_err(failed)?;
                let mut acquired = zbus::fdo::DBusProxy::new(&connection)
                    .await
                    .map_err(failed)?
                    .receive_name_acquired()
                    .await
                    .map_err(failed)?;
                let serving = ashpd::backend::Builder::new(BUS_NAME)?
                    .file_chooser(SpiralChooser::new(tx))
                    .with_spawn(RequestThreads::new())
                    .with_name_lost(|| std::process::exit(0))
                    .build_with_connection(connection);
                let ready = async move {
                    if acquired.next().await.is_some() {
                        let _ = ready_tx.send(());
                    }
                };
                futures_util::future::join(serving, ready).await.0
            });
            if let Err(e) = result {
                eprintln!("xdg-desktop-portal-spiral: {e}");
                std::process::exit(1);
            }
        })
        .expect("spawn portal bus thread");

    if ready_rx.recv().is_err() {
        return ExitCode::FAILURE;
    }

    chooser_window::run(rx)
}

/// Upper bound on concurrent portal D-Bus handler threads to prevent OS thread exhaustion.
pub(crate) const MAX_REQUEST_THREADS: usize = 32;

/// Runs each task the portal backend starts on a thread of its own: a
/// request lives while its dialog is open, and few are open at once.
pub(crate) struct RequestThreads {
    active: Arc<AtomicUsize>,
}

impl RequestThreads {
    pub(crate) fn new() -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl futures_util::task::Spawn for RequestThreads {
    fn spawn_obj(
        &self,
        future: futures_util::task::FutureObj<'static, ()>,
    ) -> Result<(), futures_util::task::SpawnError> {
        let Some(slot) = ActiveSlot::acquire(&self.active, MAX_REQUEST_THREADS) else {
            return Err(futures_util::task::SpawnError::shutdown());
        };
        std::thread::Builder::new()
            .name("portal-request".into())
            .spawn(move || {
                let _slot = slot;
                zbus::block_on(future);
            })
            .map(drop)
            .map_err(|_| futures_util::task::SpawnError::shutdown())
    }
}

/// Helper run inside the bubblewrap sandbox for thumbnails, metadata probing, and `AppImage` icons.
pub fn thumbnailer() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if let [_, flag, kind, input] = args.as_slice()
        && flag == "--probe"
    {
        print!("{}", crate::metadata::probe(kind, Path::new(input)));
        return ExitCode::SUCCESS;
    }
    if let [_, flag, input, output, size] = args.as_slice()
        && flag == "--appimage"
    {
        let size = size.parse().unwrap_or(256);
        return match crate::appimage::thumbnail(Path::new(input), Path::new(output), size) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("spiral-thumbnailer: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if let [_, flag, input, out_dir] = args.as_slice()
        && flag == "--appimage-meta"
    {
        return match crate::appimage::extract::extract_in_sandbox(
            Path::new(input),
            Path::new(out_dir),
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("spiral-thumbnailer: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if let [_, flag, input, output, size] = args.as_slice()
        && flag == "--video"
    {
        let size = size.parse().unwrap_or(256);
        return match crate::thumbnails::render_video_thumbnail(
            Path::new(input),
            Path::new(output),
            size,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("spiral-thumbnailer: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if let [_, flag, input, output, orientation] = args.as_slice()
        && flag == "--decode"
    {
        let orientation = orientation.parse().unwrap_or(1);
        return match crate::thumbnails::decode_image_to_png(
            Path::new(input),
            Path::new(output),
            orientation,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("spiral-thumbnailer: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let [_, input, output, size] = args.as_slice() else {
        eprintln!("usage: spiral-thumbnailer INPUT OUTPUT SIZE");
        return ExitCode::from(2);
    };
    let size: u32 = size.parse().unwrap_or(256);
    match crate::thumbnails::render_image_thumbnail(Path::new(input), Path::new(output), size) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("spiral-thumbnailer: {e}");
            ExitCode::FAILURE
        }
    }
}
