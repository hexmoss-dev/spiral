//! Terminal discovery and "Open in Terminal" built on `meridian_desktop::terminal`.

use std::path::Path;
use std::process::{Command, Stdio};

use meridian_desktop::{DesktopEntry, apps, terminal};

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
