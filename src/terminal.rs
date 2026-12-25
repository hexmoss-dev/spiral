//! Terminal discovery and "Open in Terminal" built on `meridian_desktop::terminal`.

use std::cell::Cell;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use meridian_desktop::{DesktopEntry, apps, terminal};

const AVAILABLE_TTL: Duration = Duration::from_secs(5);

thread_local! {
    static AVAILABLE_CACHE: Cell<Option<(u64, Instant, bool)>> = const { Cell::new(None) };
}

/// Installed terminal emulators as `(desktop_id, display_name)`, sorted by name.
pub fn installed() -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = apps::all()
        .into_iter()
        .filter(terminal::is_terminal)
        .map(|app| (app.id().to_owned(), app.name().clone()))
        .collect();
    found.sort_by(|a, b| {
        a.1.to_lowercase()
            .cmp(&b.1.to_lowercase())
            .then(a.0.cmp(&b.0))
    });
    found.dedup_by(|a, b| a.0 == b.0);
    found
}

/// Pick the user's configured terminal, or fall back to `xdg-terminals.list` / installed terminals.
fn chosen(all: &[DesktopEntry]) -> Option<DesktopEntry> {
    let pref = crate::prefs::general().terminal;
    if !pref.is_empty()
        && let Some(app) = all
            .iter()
            .find(|a| a.id() == pref || a.id().strip_suffix(".desktop") == Some(pref.as_str()))
    {
        return Some(app.clone());
    }
    terminal::preferred(
        all,
        &[
            "org.gnome.Ptyxis.desktop",
            "com.mitchellh.ghostty.desktop",
            "org.codeberg.dnkl.foot.desktop",
            "kitty.desktop",
            "Alacritty.desktop",
            "org.gnome.Console.desktop",
            "org.kde.konsole.desktop",
            "org.wezfurlong.wezterm.desktop",
        ],
    )
    .cloned()
}

/// Whether at least one terminal emulator can be launched.
pub fn available() -> bool {
    available_at(crate::prefs::generation(), Instant::now(), probe_available)
}

fn available_at(pref_gen: u64, now: Instant, probe: impl FnOnce() -> bool) -> bool {
    if let Some((cached_gen, at, result)) = AVAILABLE_CACHE.with(Cell::get)
        && cached_gen == pref_gen
        && now.saturating_duration_since(at) < AVAILABLE_TTL
    {
        return result;
    }
    let found = probe();
    AVAILABLE_CACHE.with(|cache| cache.set(Some((pref_gen, now, found))));
    found
}

fn probe_available() -> bool {
    let pref = crate::prefs::general().terminal;
    if !pref.is_empty()
        && !pref.ends_with(".desktop")
        && crate::launch::find_program_in_path(&pref).is_some()
    {
        return true;
    }
    let all = apps::all();
    chosen(&all).is_some()
}

#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    #[error("no terminal emulator installed")]
    NotInstalled,
    #[error("{0} has no Exec line")]
    MissingExec(String),
    #[error("empty terminal command")]
    EmptyCommand,
    #[error(transparent)]
    Spawn(#[from] std::io::Error),
}

/// Open a terminal emulator with its working directory set to `dir`.
pub fn open_in(dir: &Path) -> Result<(), TerminalError> {
    let pref = crate::prefs::general().terminal;
    if !pref.is_empty()
        && !pref.ends_with(".desktop")
        && crate::launch::find_program_in_path(&pref).is_some()
    {
        Command::new(&pref)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        return Ok(());
    }
    let all = apps::all();
    let Some(term) = chosen(&all) else {
        return Err(TerminalError::NotInstalled);
    };
    let Some(argv) = term.commands(&[]).and_then(|mut c| c.drain(..).next()) else {
        return Err(TerminalError::MissingExec(term.id().to_owned()));
    };
    let (program, cmd_args) = argv.split_first().ok_or(TerminalError::EmptyCommand)?;
    Command::new(program)
        .args(cmd_args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_cache_hits_within_generation_and_reprobes_on_change_or_expiry() {
        AVAILABLE_CACHE.with(|cache| cache.set(None));
        let start = Instant::now();
        let mut probes = 0u32;

        assert!(available_at(10, start, || {
            probes += 1;
            true
        }));
        assert_eq!(probes, 1);

        // Same generation within TTL reuses cached value without calling probe.
        assert!(available_at(10, start + Duration::from_secs(1), || {
            probes += 1;
            false
        }));
        assert_eq!(probes, 1);

        // Generation bump invalidates cache and re-probes.
        assert!(!available_at(11, start + Duration::from_secs(1), || {
            probes += 1;
            false
        }));
        assert_eq!(probes, 2);

        // TTL expiry re-probes even when generation is unchanged.
        assert!(available_at(
            11,
            start + Duration::from_secs(1) + AVAILABLE_TTL,
            || {
                probes += 1;
                true
            }
        ));
        assert_eq!(probes, 3);

        AVAILABLE_CACHE.with(|cache| cache.set(None));
    }

    #[test]
    fn available_respects_configured_executable_and_prefs_invalidation() {
        let previous = crate::prefs::general().terminal;
        let before_gen = crate::prefs::generation();
        crate::prefs::change_general(|g| g.terminal = "sh".to_owned());
        assert!(crate::prefs::generation() > before_gen);
        assert!(available());
        crate::prefs::change_general(|g| g.terminal = previous);
    }
}
