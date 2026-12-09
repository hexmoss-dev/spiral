# Installing

## What you need

To build: Rust 1.95 or newer, `just`, the toolkit's `meridian-*` crates, and the
development packages of fontconfig, xkbcommon and libseccomp. On Fedora that is
`fontconfig-devel libxkbcommon-devel libseccomp-devel just`; on Debian
`libfontconfig-dev libxkbcommon-dev libseccomp-dev just`. `just check` also wants
`desktop-file-validate` and `appstreamcli`.

The `meridian-*` crates come from crates.io. To build against a `meridian` checkout
instead, beside this one as `../meridian`, list them under `[patch.crates-io]` in an
untracked `.cargo/config.toml`, each as `meridian-toolkit = { path =
"../meridian/crates/meridian-toolkit" }`.

To run: a session of the `meridian` compositor, which draws Spiral's windows and desktop
and decodes its pictures with its picture loader, `bwrap` from bubblewrap, a session
bus, and xdg-desktop-portal if you want the file chooser. Bubblewrap is not optional:
every thumbnailer, the PDF previewer and every archive tool runs inside it, and without
it those are turned off rather than run unconfined. Everything else is optional and
picked up from `PATH` when present: archive tools, a terminal emulator, `pdftoppm` or
`mutool` for PDF pages, `unsquashfs` from squashfs-tools for the icons of AppImages.

## Build

    just build          # release
    just build-debug
    just check          # rustfmt, clippy, desktop and metainfo validation
    just run ~/Music    # debug build, uninstalled

The build produces `spiral`, the portal backend `xdg-desktop-portal-spiral`, and
`spiral-thumbnailer`, a small helper, run in the sandbox, that decodes images that
have no system thumbnailer and reads what photos, recordings, videos and documents say
about themselves.

One path is compiled in: where the thumbnailer helper lives (`SPIRAL_LIBEXECDIR`,
default `/usr/local/libexec`). Set it in the environment of `cargo build` if you install
somewhere else. If the helper is not found at the compiled path, Spiral looks next to its
own binary, which is why an uninstalled build works.

## Install

    sudo just install
    just prefix=$HOME/.local install
    DESTDIR=/tmp/stage just install

`install` copies what `just build` produced; it never builds. The default prefix is
`/usr/local`. It puts the binaries in `bin` and `libexec`, the desktop entries, metainfo,
icon, portal file, thumbnailer entry, the two D-Bus service files and the translations
(`share/locale/<language>/spiral.ftl`) under `share`, then refreshes the desktop and
icon caches. The
D-Bus service files get the real paths substituted, so a custom prefix works as long as
its `share` directory is in `XDG_DATA_DIRS` (`/usr/local/share` and `~/.local/share` are
on most systems). `libexec=/usr/lib/spiral` puts the two helpers elsewhere, for distributions
without `libexec`; build with the same `SPIRAL_LIBEXECDIR`. With `DESTDIR` set, the desktop and icon
caches are left to the package manager.

Packages for Fedora, openSUSE, Debian, Ubuntu and Arch Linux, and how to install them, are in
the [README](../README.md#packages).

xdg-desktop-portal older than 1.17 only reads portal files from
`/usr/share/xdg-desktop-portal/portals`; with another prefix, symlink `spiral.portal` there.

## Make it the default

    just set-default

registers Spiral for `inode/directory`, so `xdg-open` on a folder and "Show in folder"
in browsers land in Spiral.

## The file chooser portal

    just setup-portal

adds `org.freedesktop.impl.portal.FileChooser=spiral` to the `[preferred]` section of
`~/.config/xdg-desktop-portal/portals.conf` and restarts xdg-desktop-portal. If a
`<desktop>-portals.conf` exists there for one of the names in `XDG_CURRENT_DESKTOP`, that
file is edited instead, since it takes precedence.

Qt applications outside a Flatpak only go through the portal with Qt's portal platform
theme; otherwise they show Qt's own dialog, or on some desktops GTK 3's. So the
same command writes `QT_QPA_PLATFORMTHEME=xdgdesktopportal` to
`~/.config/environment.d/60-spiral-qt-portal.conf`, which the session picks up at the next
login, unless `QT_QPA_PLATFORMTHEME` is already set to something else, such as `qt6ct`,
which it leaves alone.

The backend is started by D-Bus activation the first time a file dialog is requested, so
`WAYLAND_DISPLAY` has to be in the bus activation environment. Sessions that run
`dbus-update-activation-environment` at start are fine. See
[integration.md](integration.md) for what the backend does and how to check it is in use.

## Updating

Spiral stays alive while file operations run, and the portal backend is a long-running
process. After installing a new build:

    pkill -x spiral
    pkill -x spiral-desktop
    pkill -f xdg-desktop-portal-spiral

The session keeping the desktop icons running starts them again. The last one needs `-f`:
the process name is truncated to 15 characters by the kernel, so `pkill -x` never matches
it.

## Removing

    sudo just uninstall
    just unset-portal

User data stays: settings in `~/.config/io.github.sachesi.spiral`, bookmarks in `~/.config/gtk-3.0/bookmarks`, favorites
in `~/.local/share/spiral/starred`, the tag index in `~/.local/share/spiral/tags`, the tags
on the files themselves, thumbnails in `~/.cache/thumbnails`.
