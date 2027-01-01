# Installing

## What you need

To build: Rust 1.95 or newer, `just`, Clang development headers (for PipeWire
bindings), `cmake` (or `opus-devel` >= 1.5.0 when linking system libopus), the toolkit's
`meridian-*` crates, and the development packages of fontconfig, xkbcommon, libseccomp,
PipeWire, and Wayland. On Fedora that is
`clang-devel cmake fontconfig-devel libxkbcommon-devel libseccomp-devel pipewire-devel wayland-devel opus-devel just`.
`just check` also wants `desktop-file-validate` and `appstreamcli`.

The `meridian-*` crates come from crates.io. To build against a `meridian` checkout
instead, beside this one as `../meridian`, list them under `[patch.crates-io]` in an
untracked `.cargo/config.toml`, each as `meridian-toolkit = { path =
"../meridian/crates/meridian-toolkit" }`.

To run: a session of the `meridian` compositor, which draws Spiral's windows and desktop
and decodes its pictures with `meridian-picture-loader`, Vulkan loader libraries, `bwrap`
from bubblewrap, `fusermount3` from `fuse3` for SMB, SFTP, WebDAV, MTP, and NFS mounts, a
session bus, and xdg-desktop-portal if you want the file chooser. Bubblewrap is not
optional: every thumbnailer, the PDF previewer and every archive tool runs inside it, and
without it those are turned off rather than run unconfined. Everything else is optional
and picked up from `PATH` when present: archive tools, a terminal emulator, `pdftoppm` or
`mutool` for PDF pages, `unsquashfs` from squashfs-tools for the icons of AppImages.

## Build

    just build          # release
    just build-debug
    just check          # rustfmt, clippy, desktop and metainfo validation
    just run ~/Music    # debug build, uninstalled

The build produces `spiral`, `spiral-desktop`, the portal backend
`xdg-desktop-portal-spiral`, `spiral-thumbnailer` (a helper run in the sandbox that
decodes images without a system thumbnailer and reads file metadata), `spiral-vfsd` (the
session supervisor for remote and device mounts), and the FUSE3 protocol workers
(`spiral-vfs-smb`, `spiral-vfs-sftp`, `spiral-vfs-dav`, `spiral-vfs-mtp`, and
`spiral-vfs-nfs`).

One path is compiled in: where the libexec helpers and VFS workers live
(`SPIRAL_LIBEXECDIR`, default `/usr/local/libexec` in `spiral` and `/usr/libexec` in
`spiral-vfsd`). Set it in the environment of `cargo build` if you install somewhere else.
If a helper is not found at the compiled path, Spiral looks next to its own binary, which
is why an uninstalled build works.

## Install

    sudo just install
    just prefix=$HOME/.local install
    DESTDIR=/tmp/stage just install

`install` copies what `just build` produced; it never builds. The default prefix is
`/usr/local`. It puts the binaries in `bin` and `libexec`, the desktop entries, metainfo,
application and action icons, portal file, thumbnailer entry, the three D-Bus service
files (`FileManager1`, the file chooser portal, and `Vfs1`), the MTP udev rule
(`lib/udev/rules.d/60-spiral-mtp.rules`), and the translations
(`share/locale/<language>/spiral.ftl`) under `share`, then refreshes the desktop and icon
caches. The D-Bus service files get the real paths substituted, so a custom prefix works
as long as its `share` directory is in `XDG_DATA_DIRS` (`/usr/local/share` and
`~/.local/share` are on most systems). `libexec=/usr/lib/spiral` puts the helpers
elsewhere, for distributions without `libexec`; build with the same `SPIRAL_LIBEXECDIR`.
With `DESTDIR` set, the desktop and icon caches are left to the package manager.

Fedora packages are published in the
[`sachesi/meridian`](https://copr.fedorainfracloud.org/coprs/sachesi/meridian/)
Copr repository:

    sudo dnf copr enable sachesi/meridian
    sudo dnf install spiral

openSUSE Tumbleweed and Slowroll packages are published in the
[`home:sachesi:meridian`](https://build.opensuse.org/project/show/home:sachesi:meridian)
OBS project (replace `openSUSE_Tumbleweed` with `openSUSE_Slowroll` for
Slowroll, or `openSUSE_Factory_ARM` on aarch64):

    sudo zypper addrepo https://download.opensuse.org/repositories/home:/sachesi:/meridian/openSUSE_Tumbleweed/home:sachesi:meridian.repo
    sudo zypper refresh
    sudo zypper install spiral

On Fedora and openSUSE, installing `spiral` pulls in the recommended
subpackages (`spiral-desktop` for desktop icons, `xdg-desktop-portal-spiral`
for the file chooser portal, and `spiral-vfs` together with its
`spiral-vfs-smb`, `spiral-vfs-sftp`, `spiral-vfs-dav`, `spiral-vfs-mtp`, and
`spiral-vfs-nfs` mount backends). Pass `--setopt=install_weak_deps=False` to
`dnf install`, `--no-recommends` to `zypper install`, or remove individual
subpackages to install only the components you need.

Arch Linux packages are published on the AUR as
[`meridian-spiral`](https://aur.archlinux.org/packages/meridian-spiral), which
installs Spiral, desktop icons, the file chooser portal backend, and the VFS
helpers together (`fuse3` and `xdg-desktop-portal` are optional dependencies):

    git clone https://aur.archlinux.org/meridian-spiral.git
    cd meridian-spiral
    makepkg -si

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
    pkill -x spiral-vfsd
    pkill -f xdg-desktop-portal-spiral

The session keeping the desktop icons running starts them again. The last one needs `-f`:
the process name is truncated to 15 characters by the kernel, so `pkill -x` never matches
it.

## Removing

    sudo just uninstall
    just unset-portal

User data stays: settings in `~/.config/org.hexmoss.Spiral`, bookmarks in `~/.config/gtk-3.0/bookmarks`, favorites
in `~/.local/share/spiral/starred`, the tag index in `~/.local/share/spiral/tags`, the tags
on the files themselves, thumbnails in `~/.cache/thumbnails`.
