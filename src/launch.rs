//! Application lookup, executable discovery, and program launching.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use meridian_desktop::defaults::Associations;
use meridian_desktop::exec::Target;
use meridian_desktop::launch::{Launch, launch};
use meridian_desktop::{DesktopEntry, apps, terminal};

use crate::entry::mime_db;
use crate::tr;

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("{}", tr!("no-application-is-installed-to-open"))]
    NoDefaultApplication,
    #[error("{}", tr!("cannot-run-remote-program"))]
    RemoteProgram,
    #[error(transparent)]
    Spawn(#[from] std::io::Error),
}

/// All installed desktop applications and MIME associations.
pub fn load_apps() -> (Vec<DesktopEntry>, Associations) {
    (apps::all(), Associations::load())
}

/// Find an executable in `PATH`.
pub fn find_program_in_path(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_absolute() {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(name);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

/// Open a local file with its default application without blocking the UI thread.
pub fn open_with_default_async(
    path: PathBuf,
    known_mime: String,
    on_error: impl FnOnce(String) + 'static,
) {
    let target = Target::Path(path.clone());
    meridian_loop::Task::start(async move {
        let resolved = blocking::unblock(move || {
            let db = mime_db();
            let mime = if known_mime.is_empty() {
                db.guess_file(&path)
            } else {
                known_mime
            };
            let (all_apps, assoc) = load_apps();
            let app = assoc.default_for(&mime, &all_apps, &db)?.clone();
            let term = terminal::preferred(&all_apps, &[]).cloned();
            Some((app, term))
        })
        .await;
        let Some((app, term)) = resolved else {
            on_error(tr!("no-application-is-installed-to-open"));
            return;
        };
        let opts = Launch {
            terminal: term.as_ref(),
            ..Launch::default()
        };
        if let Err(err) = launch(&app, &[target], &opts).await {
            tracing::warn!("failed to open with {}: {err}", app.id());
            on_error(format!("{}: {err}", tr!("file-operation-failed")));
        }
    })
    .detach();
}

/// Open a local file with its default application.
pub fn open_with_default(path: &Path) -> Result<(), LaunchError> {
    let db = mime_db();
    let mime = db.guess_file(path);
    let (all_apps, assoc) = load_apps();
    let Some(app) = assoc.default_for(&mime, &all_apps, &db) else {
        return Err(LaunchError::NoDefaultApplication);
    };
    let app = app.clone();
    let term = terminal::preferred(&all_apps, &[]).cloned();
    let target = Target::Path(path.to_path_buf());
    meridian_loop::Task::start(async move {
        let opts = Launch {
            terminal: term.as_ref(),
            ..Launch::default()
        };
        if let Err(err) = launch(&app, &[target], &opts).await {
            tracing::warn!("failed to open with {}: {err}", app.id());
        }
    })
    .detach();
    Ok(())
}

/// Open files with a specific desktop entry.
pub fn open_with_entry(
    app: DesktopEntry,
    paths: Vec<PathBuf>,
    on_error: impl FnOnce(String) + 'static,
) {
    let targets: Vec<Target> = paths.into_iter().map(Target::Path).collect();
    meridian_loop::Task::start(async move {
        let term = blocking::unblock(|| {
            let (all_apps, _) = load_apps();
            terminal::preferred(&all_apps, &[]).cloned()
        })
        .await;
        let opts = Launch {
            terminal: term.as_ref(),
            ..Launch::default()
        };
        if let Err(err) = launch(&app, &targets, &opts).await {
            tracing::warn!("failed to launch {}: {err}", app.id());
            on_error(format!("{}: {err}", tr!("file-operation-failed")));
        }
    })
    .detach();
}

/// Execute a local binary/AppImage directly, or launch a `.desktop` entry.
pub fn run_program(path: &Path) -> Result<(), LaunchError> {
    if !crate::disks::is_local_path(path) {
        return Err(LaunchError::RemoteProgram);
    }
    if path.extension().is_some_and(|e| e == "desktop") {
        let id = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(entry) = DesktopEntry::load(id, path)
            && entry.kind().as_deref() == Some("Application")
        {
            open_with_entry(entry, Vec::new(), |_| {});
            return Ok(());
        }
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("/"));
    std::process::Command::new(path)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}

/// The command line the launcher at `path` starts, if it is one.
pub fn launcher_command(path: &Path) -> Option<String> {
    let id = path.file_name()?.to_string_lossy().into_owned();
    DesktopEntry::load(id, path)
        .filter(|entry| entry.kind().as_deref() == Some("Application"))?
        .exec()
}

/// Make a file executable for every class that can read it.
pub fn mark_executable(path: &Path) -> std::io::Result<()> {
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode();
    let add = ((mode & 0o444) >> 2) | 0o100;
    fs::set_permissions(path, fs::Permissions::from_mode(mode | add))
}
