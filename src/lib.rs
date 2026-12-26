#[doc(hidden)]
pub mod appimage;
pub(crate) mod bookmarks;
pub(crate) mod config;
pub(crate) mod custom_icon;
pub(crate) mod dbus;
pub mod desktop;
#[doc(hidden)]
pub mod disks;
pub(crate) mod drop_ins;
pub mod entry;
pub mod enums;
pub mod folder;
pub mod format;
pub mod glob;
pub mod i18n;
pub(crate) mod icon_themes;
pub mod launch;
pub(crate) mod lines;
pub mod location;
pub(crate) mod metadata;
pub mod naming;
pub mod ops;
#[doc(hidden)]
pub mod portal;
pub mod prefs;
#[doc(hidden)]
pub mod programs;
pub(crate) mod recent;
pub(crate) mod sandbox;
pub mod search;
pub mod sort;
pub(crate) mod starred;
pub(crate) mod tags;
pub(crate) mod templates;
pub(crate) mod terminal;
pub mod thumbnails;
pub mod trash;
pub mod ui;
pub mod vfs;

/// Starts logging, before spawning threads or connecting to the bus.
pub fn init_early() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();
}
