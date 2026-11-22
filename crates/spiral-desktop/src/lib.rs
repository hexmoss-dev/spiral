//! The icons of the desktop folder on a layer under every window, for
//! Wayland compositors with the layer shell: the desktop of the Spiral file
//! manager, with its views, menus and file operations.

use std::process::ExitCode;

/// Runs the desktop until the session ends. Call
/// [`spiral_core::init_early`] first.
pub fn run() -> ExitCode {
    spiral_core::ui::run_desktop()
}
