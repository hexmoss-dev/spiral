# Spiral

Spiral is a file manager for Wayland, written in Rust. It is also a file chooser portal
backend, so other applications open and save files in the same dialog.

It runs in a session of the `meridian` compositor, which draws its windows and its
desktop icons, and needs a session bus.

![A folder of photos beside the details panel, which gives the size, the date taken, the camera, the lens and the exposure of the selected picture](data/screenshots/02-details-panel.png)

Grid and list views, an optional column view, tabs, a places sidebar with devices and
bookmarks, background file operations with progress, conflict handling and undo, archives
through whatever tools are installed, thumbnails, a Space preview for images, text and
PDFs, a details panel, drag and drop, desktop icons, "Open in Terminal", the
`org.freedesktop.FileManager1` service for "Show in folder" and the portal backend. It
works with a touchscreen alone: a tap opens, a long press opens a menu, a swipe from the
window's edge brings the sidebar, pinching zooms, and several files are picked out in
selection mode. Thumbnailers, the reader of file details for the details panel, archive
tools and the PDF previewer run under bubblewrap, which is required: they read files from
anywhere, and Spiral has no unsandboxed path for them.

## Packages

Fedora 44, 45 and Rawhide, from the Copr project
[sachesi/meridian](https://copr.fedorainfracloud.org/coprs/sachesi/meridian/):

    sudo dnf copr enable sachesi/meridian
    sudo dnf install spiral-meridian

If the GTK4 `spiral` package is already installed, replace it in one step (the two
packages conflict because both install the `spiral` command and portal files):

    sudo dnf swap spiral spiral-meridian

The installed command remains `spiral`. Fedora packages and offline crate archives are
also attached to each [release](https://github.com/sachesi/spiral/releases).

## Building and installing

    just build
    sudo just install        # or: just prefix=$HOME/.local install
    just set-default         # folders open in Spiral
    just setup-portal        # file dialogs of other apps use Spiral

Build needs Rust 1.95, `just`, `clang-devel`, `cmake` (or `opus-devel`), and the
development packages for fontconfig, xkbcommon, libseccomp, PipeWire, and Wayland.
Runtime requires `meridian`, `bubblewrap`, and `fuse3`. Details, other prefixes, and
removal are in [docs/installing.md](docs/installing.md).

After an update, quit the old processes:
`pkill -x spiral; pkill -x spiral-desktop; pkill -x spiral-vfsd; pkill -f xdg-desktop-portal-spiral`.
The session keeping the desktop icons running starts them again.

## Documentation

- [Installing](docs/installing.md)
- [Using Spiral](docs/usage.md), including [keyboard shortcuts](docs/keyboard-shortcuts.md) and [settings](docs/settings.md)
- [File operations](docs/file-operations.md)
- [Archives](docs/archives.md), [thumbnails](docs/thumbnails.md), [terminal](docs/terminal.md)
- [Portal and D-Bus integration](docs/integration.md)
- [Desktop icons](docs/desktop.md)
- [Contributing](CONTRIBUTING.md), including where things are in the code, and [reporting a vulnerability](SECURITY.md)

Search walks subfolders and can look inside text files, without an index. Tabs are not
restored between runs. The interface is available in English, Russian and Ukrainian.

GPL-3.0-or-later.
