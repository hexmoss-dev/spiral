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
        .map(|app| (app.id().to_owned(), app.name().to_owned()))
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
    let pref_gen = crate::prefs::generation();
    let now = Instant::now();
    if let Some((cached_gen, at, result)) = AVAILABLE_CACHE.with(Cell::get)
        && cached_gen == pref_gen
        && now.saturating_duration_since(at) < AVAILABLE_TTL
    {
        return result;
    }
    let found = probe_available();
    AVAILABLE_CACHE.with(|cache| cache.set(Some((pref_gen, now, found))));
    found
}

fn probe_available() -> bool {
    let pref = crate::prefs::general().terminal;
    if !pref.is_empty()
        && !pref.ends_with(".desktop")
        && crate::file_utils::find_program_in_path(&pref).is_some()
    {
        return true;
    }
    let all = apps::all();
    chosen(&all).is_some()
}

/// Open a terminal emulator with its working directory set to `dir`.
pub fn open_in(dir: &Path) -> Result<(), String> {
    let pref = crate::prefs::general().terminal;
    if !pref.is_empty()
        && !pref.ends_with(".desktop")
        && crate::file_utils::find_program_in_path(&pref).is_some()
    {
        Command::new(&pref)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let all = apps::all();
    let Some(term) = chosen(&all) else {
        return Err("no terminal emulator installed".to_owned());
    };
    let Some(argv) = term.commands(&[]).and_then(|mut c| c.drain(..).next()) else {
        return Err(format!("{} has no Exec line", term.id()));
    };
    let (program, args) = argv.split_first().ok_or("empty terminal command")?;
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_respects_configured_executable_and_invalidates_on_pref_change() {
        let previous = crate::prefs::general().terminal;
        crate::prefs::change_general(|g| g.terminal = "sh".to_owned());
        assert!(available());

        // Switching to a missing executable invalidates the cached result on prefs generation bump.
        crate::prefs::change_general(|g| {
            g.terminal = "spiral-nonexistent-terminal-binary-xyz".to_owned();
        });
        let expected = probe_available();
        assert_eq!(available(), expected);

        crate::prefs::change_general(|g| g.terminal = previous);
    }
}
