# Spiral build and install tasks.
#
#   just build
#   sudo just install              (prefix /usr/local)
#   just prefix=$HOME/.local install
#   just setup-portal              (once, per user)

set shell := ["bash", "-euo", "pipefail", "-c"]

app_id := "io.github.sachesi.spiral"
prefix := env("PREFIX", "/usr/local")
destdir := env("DESTDIR", "")
# Distributions without /usr/libexec pass their own, e.g. libexec=/usr/lib/spiral.
libexec := prefix + "/libexec"
bindir := destdir + prefix + "/bin"
libexecdir := destdir + libexec
datadir := destdir + prefix + "/share"
udevdir := destdir + prefix + "/lib/udev/rules.d"
vfs_bins := "spiral-vfsd spiral-vfs-smb spiral-vfs-sftp spiral-vfs-dav spiral-vfs-mtp spiral-vfs-nfs"
autostartdir := if prefix == "/usr" { destdir + "/etc/xdg/autostart" } else if prefix == "/usr/local" { destdir + "/etc/xdg/autostart" } else { destdir + env("XDG_CONFIG_HOME", env("HOME") + "/.config") + "/autostart" }
release := "target/release"
check_dir := "target/check"
# The English is built in; each other language is read from the data folder.
translations := `(ls locale/*/spiral.ftl | grep -v /en-US/ || true) | paste -sd' ' -`
# Icons the interface draws that icon themes need not have.
action_icons := "view-columns-symbolic tag-symbolic"
version := `sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1`

default:
    @just --list

# Release build of all the binaries.
build:
    SPIRAL_LIBEXECDIR={{libexec}} cargo build --release --workspace --locked

# Debug build.
build-debug:
    SPIRAL_LIBEXECDIR={{libexec}} cargo build --workspace --locked

# Run the debug build uninstalled: just run [PATH]
run *args: build-debug
    target/debug/spiral {{args}}

# Run the portal backend uninstalled (needs a session bus and xdg-desktop-portal).
run-portal: build-debug
    target/debug/xdg-desktop-portal-spiral

# Lints: rustfmt, clippy, desktop entries, D-Bus services, and metainfo validation.
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    mkdir -p {{check_dir}}
    desktop-file-validate data/{{app_id}}.desktop data/{{app_id}}.Desktop.desktop
    test -s data/autostart/{{app_id}}.Desktop.desktop
    sed 's|@libexecdir@|/usr/libexec|' data/xdg-desktop-portal-spiral.desktop.in > {{check_dir}}/portal.desktop && desktop-file-validate {{check_dir}}/portal.desktop
    for svc in data/{{app_id}}.FileManager1.service.in data/org.freedesktop.impl.portal.desktop.spiral.service.in data/io.github.sachesi.Spiral.Vfs1.service.in; do grep -q '^\[D-BUS Service\]$' "$svc" && grep -q '^Exec=' "$svc"; done
    appstreamcli validate --no-net data/{{app_id}}.metainfo.xml

# Unit tests.
test:
    cargo test --workspace --locked

# Advisories, licenses and sources of the dependencies.
deny:
    cargo deny check

# Install the release build. Does not build: run `just build` first.
install:
    @test -x {{release}}/spiral -a -x {{release}}/spiral-desktop -a -x {{release}}/xdg-desktop-portal-spiral -a -x {{release}}/spiral-thumbnailer || { echo "error: {{release}}/spiral missing; run 'just build' first" >&2; exit 1; }
    @for bin in {{vfs_bins}}; do test -x {{release}}/$bin || { echo "error: {{release}}/$bin missing; run 'just build' first" >&2; exit 1; }; done
    install -Dm755 {{release}}/spiral {{bindir}}/spiral
    install -Dm755 {{release}}/spiral-desktop {{bindir}}/spiral-desktop
    install -Dm755 {{release}}/xdg-desktop-portal-spiral {{libexecdir}}/xdg-desktop-portal-spiral
    install -Dm755 {{release}}/spiral-thumbnailer {{libexecdir}}/spiral-thumbnailer
    for bin in {{vfs_bins}}; do install -Dm755 {{release}}/$bin {{libexecdir}}/$bin; done
    install -Dm644 data/{{app_id}}.desktop {{datadir}}/applications/{{app_id}}.desktop
    install -Dm644 data/{{app_id}}.Desktop.desktop {{datadir}}/applications/{{app_id}}.Desktop.desktop
    install -Dm644 data/autostart/{{app_id}}.Desktop.desktop {{autostartdir}}/{{app_id}}.Desktop.desktop
    install -Dm644 data/{{app_id}}.metainfo.xml {{datadir}}/metainfo/{{app_id}}.metainfo.xml
    install -Dm644 data/icons/hicolor/scalable/apps/{{app_id}}.svg {{datadir}}/icons/hicolor/scalable/apps/{{app_id}}.svg
    install -Dm644 data/icons/hicolor/symbolic/apps/{{app_id}}-symbolic.svg {{datadir}}/icons/hicolor/symbolic/apps/{{app_id}}-symbolic.svg
    for icon in {{action_icons}}; do install -Dm644 data/icons/hicolor/scalable/actions/$icon.svg {{datadir}}/icons/hicolor/scalable/actions/$icon.svg; done
    install -Dm644 data/spiral.portal {{datadir}}/xdg-desktop-portal/portals/spiral.portal
    install -Dm644 data/spiral-odf.thumbnailer {{datadir}}/thumbnailers/spiral-odf.thumbnailer
    sed 's|@bindir@|{{prefix}}/bin|' data/io.github.sachesi.spiral.FileManager1.service.in | install -Dm644 /dev/stdin {{datadir}}/dbus-1/services/io.github.sachesi.spiral.FileManager1.service
    sed 's|@libexecdir@|{{libexec}}|' data/org.freedesktop.impl.portal.desktop.spiral.service.in | install -Dm644 /dev/stdin {{datadir}}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service
    sed 's|@libexecdir@|{{libexec}}|' data/io.github.sachesi.Spiral.Vfs1.service.in | install -Dm644 /dev/stdin {{datadir}}/dbus-1/services/io.github.sachesi.Spiral.Vfs1.service
    install -Dm644 data/60-spiral-mtp.rules {{udevdir}}/60-spiral-mtp.rules
    sed 's|@libexecdir@|{{libexec}}|' data/xdg-desktop-portal-spiral.desktop.in | install -Dm644 /dev/stdin {{datadir}}/applications/xdg-desktop-portal-spiral.desktop
    for file in {{translations}}; do install -Dm644 $file {{datadir}}/$file; done
    # A staged install (DESTDIR) leaves the caches to the package manager's triggers.
    [ -n "{{destdir}}" ] || update-desktop-database -q {{datadir}}/applications || true
    [ -n "{{destdir}}" ] || gtk4-update-icon-cache -qtf {{datadir}}/icons/hicolor || gtk-update-icon-cache -qtf {{datadir}}/icons/hicolor || true
    @echo "installed to {{prefix}}"

# Remove what install put in place, with the same prefix.
uninstall:
    rm -f {{bindir}}/spiral {{bindir}}/spiral-desktop {{libexecdir}}/xdg-desktop-portal-spiral {{libexecdir}}/spiral-thumbnailer
    for bin in {{vfs_bins}}; do rm -f {{libexecdir}}/$bin; done
    rm -f {{datadir}}/applications/{{app_id}}.desktop {{datadir}}/applications/{{app_id}}.Desktop.desktop {{datadir}}/applications/xdg-desktop-portal-spiral.desktop {{datadir}}/metainfo/{{app_id}}.metainfo.xml
    rm -f {{autostartdir}}/{{app_id}}.Desktop.desktop
    rm -f {{datadir}}/icons/hicolor/scalable/apps/{{app_id}}.svg {{datadir}}/icons/hicolor/symbolic/apps/{{app_id}}-symbolic.svg
    for icon in {{action_icons}}; do rm -f {{datadir}}/icons/hicolor/scalable/actions/$icon.svg; done
    rm -f {{datadir}}/xdg-desktop-portal/portals/spiral.portal
    rm -f {{datadir}}/thumbnailers/spiral-odf.thumbnailer
    rm -f {{datadir}}/dbus-1/services/io.github.sachesi.spiral.FileManager1.service {{datadir}}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service {{datadir}}/dbus-1/services/io.github.sachesi.Spiral.Vfs1.service
    rm -f {{udevdir}}/60-spiral-mtp.rules
    for file in {{translations}}; do rm -f {{datadir}}/$file; done
    update-desktop-database -q {{datadir}}/applications || true
    # A cache that still lists the removed icons hides the same icons installed elsewhere.
    gtk4-update-icon-cache -qtf {{datadir}}/icons/hicolor || gtk-update-icon-cache -qtf {{datadir}}/icons/hicolor || true

# Make Spiral the default folder handler for the current user.
set-default:
    xdg-mime default {{app_id}}.desktop inode/directory
    @echo "inode/directory -> $(xdg-mime query default inode/directory)"

# Point xdg-desktop-portal's FileChooser at xdg-desktop-portal-spiral for the current user, then restart it.
setup-portal:
    #!/usr/bin/env bash
    set -euo pipefail
    dir="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal"
    mkdir -p "$dir"
    # A <desktop>-portals.conf outranks portals.conf, so edit that one when present.
    conf="$dir/portals.conf"
    IFS=: read -ra desktops <<< "${XDG_CURRENT_DESKTOP:-}"
    for d in "${desktops[@]}"; do
        f="$dir/${d,,}-portals.conf"
        if [ -f "$f" ]; then conf="$f"; break; fi
    done
    touch "$conf"
    grep -q '^\[preferred\]' "$conf" || printf '[preferred]\n' >> "$conf"
    if grep -q '^org.freedesktop.impl.portal.FileChooser=' "$conf"; then
        sed -i 's|^org.freedesktop.impl.portal.FileChooser=.*|org.freedesktop.impl.portal.FileChooser=spiral|' "$conf"
    else
        sed -i '/^\[preferred\]/a org.freedesktop.impl.portal.FileChooser=spiral' "$conf"
    fi
    systemctl --user restart xdg-desktop-portal.service
    echo "FileChooser portal -> spiral ($conf)"
    # Qt asks the portal for a file dialog only with its portal theme; left to itself it
    # shows its own dialog, or GTK 3's.
    envd="${XDG_CONFIG_HOME:-$HOME/.config}/environment.d"
    theme="${QT_QPA_PLATFORMTHEME:-}"
    if [ -n "$theme" ] && [ "$theme" != xdgdesktopportal ]; then
        echo "Qt: QT_QPA_PLATFORMTHEME is $theme, left alone; Qt applications keep their own dialogs"
    else
        mkdir -p "$envd"
        printf 'QT_QPA_PLATFORMTHEME=xdgdesktopportal\n' > "$envd/60-spiral-qt-portal.conf"
        echo "Qt: QT_QPA_PLATFORMTHEME=xdgdesktopportal ($envd/60-spiral-qt-portal.conf, from the next login)"
    fi

# Remove the portal preference again, from whichever file setup-portal wrote it to.
unset-portal:
    for f in "${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal/"*portals.conf; do [ -f "$f" ] && sed -i '/^org.freedesktop.impl.portal.FileChooser=spiral$/d' "$f"; done; true
    rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/environment.d/60-spiral-qt-portal.conf"
    systemctl --user restart xdg-desktop-portal.service
