%define _debugsource_template %{nil}
%define debug_package %{nil}

%global app_id io.github.sachesi.spiral

Name:           spiral
# The release workflow sets Version to the tag it builds; OBS counts the Release.
Version:        0.17.0
Release:        0
Summary:        File manager for Wayland with a file chooser portal backend

License:        GPL-3.0-or-later
URL:            https://github.com/sachesi/spiral
# Named as the Debian source package names them, which OBS builds from the same files.
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/%{name}_%{version}.orig.tar.gz
# The crates the build needs, from the release, so that it runs without a network.
Source1:        %{url}/releases/download/v%{version}/%{name}-%{version}-vendor.tar.xz#/%{name}_%{version}.orig-vendor.tar.xz

BuildRequires:  cargo
BuildRequires:  rust >= 1.95
BuildRequires:  gcc
BuildRequires:  desktop-file-utils
BuildRequires:  AppStream
# Text is shaped with the fonts fontconfig finds, keys are read through xkbcommon, and
# the thumbnailers' sandbox filters system calls with libseccomp.
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(xkbcommon)
BuildRequires:  pkgconfig(libseccomp)

# Spiral's windows and desktop are drawn by this compositor, which also decodes its
# pictures.
Requires:       meridian
Requires:       hicolor-icon-theme
Requires:       xdg-desktop-portal
# Thumbnailers, the PDF previewer and archive tools only ever run inside bubblewrap;
# without it they are turned off rather than run unconfined.
Requires:       bubblewrap
# The icon an AppImage carries is read out of it by unsquashfs.
Recommends:     squashfs
Suggests:       7zip
Suggests:       xdg-terminal-exec

%description
Spiral is a file manager for Wayland: grid, list and column views, tabs, a
places sidebar with devices and bookmarks, file operations with progress,
conflict handling and undo, archives through the tools installed on the system,
sandboxed thumbnails, a quick preview, a details panel, desktop icons and
"Open in Terminal".

It provides the org.freedesktop.FileManager1 service and a FileChooser
portal backend, so applications that open and save files through
xdg-desktop-portal get the same dialog.

%prep
%autosetup -n %{name}-%{version} -b 1

%build
export CARGO_HOME="$PWD/.cargo-home"
export RUSTFLAGS="%{?build_rustflags}"
export SPIRAL_LIBEXECDIR="%{_libexecdir}"
%if 0%{?_cargo_target_dir:1}
export CARGO_TARGET_DIR="%{_cargo_target_dir}"
%endif
cargo build --release --offline --locked

%install
%if 0%{?_cargo_target_dir:1}
target="%{_cargo_target_dir}/release"
%else
target="target/release"
%endif
install -Dpm 0755 "$target/spiral" %{buildroot}%{_bindir}/spiral
install -Dpm 0755 "$target/spiral-desktop" %{buildroot}%{_bindir}/spiral-desktop
install -Dpm 0755 "$target/xdg-desktop-portal-spiral" %{buildroot}%{_libexecdir}/xdg-desktop-portal-spiral
install -Dpm 0755 "$target/spiral-thumbnailer" %{buildroot}%{_libexecdir}/spiral-thumbnailer

install -Dpm 0644 data/%{app_id}.desktop %{buildroot}%{_datadir}/applications/%{app_id}.desktop
install -Dpm 0644 data/%{app_id}.Desktop.desktop \
  %{buildroot}%{_datadir}/applications/%{app_id}.Desktop.desktop
install -Dpm 0644 data/autostart/%{app_id}.Desktop.desktop \
  %{buildroot}%{_sysconfdir}/xdg/autostart/%{app_id}.Desktop.desktop
install -Dpm 0644 data/%{app_id}.metainfo.xml %{buildroot}%{_datadir}/metainfo/%{app_id}.metainfo.xml
install -Dpm 0644 data/icons/hicolor/scalable/apps/%{app_id}.svg \
  %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
install -Dpm 0644 data/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg \
  %{buildroot}%{_datadir}/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg
install -Dpm 0644 data/spiral.portal %{buildroot}%{_datadir}/xdg-desktop-portal/portals/spiral.portal
install -Dpm 0644 data/spiral-odf.thumbnailer %{buildroot}%{_datadir}/thumbnailers/spiral-odf.thumbnailer

install -d %{buildroot}%{_datadir}/dbus-1/services
sed 's|@bindir@|%{_bindir}|' data/%{app_id}.FileManager1.service.in \
  > %{buildroot}%{_datadir}/dbus-1/services/%{app_id}.FileManager1.service
sed 's|@libexecdir@|%{_libexecdir}|' data/org.freedesktop.impl.portal.desktop.spiral.service.in \
  > %{buildroot}%{_datadir}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service
sed 's|@libexecdir@|%{_libexecdir}|' data/xdg-desktop-portal-spiral.desktop.in \
  > %{buildroot}%{_datadir}/applications/xdg-desktop-portal-spiral.desktop

# English is built in; every other language is a catalogue read at run time.
for catalogue in locale/*/%{name}.ftl; do
  lang=$(basename "$(dirname "$catalogue")")
  [ "$lang" = en-US ] && continue
  install -Dpm 0644 "$catalogue" %{buildroot}%{_datadir}/locale/$lang/%{name}.ftl
done

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.Desktop.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/xdg-desktop-portal-spiral.desktop
appstreamcli validate --no-net %{buildroot}%{_datadir}/metainfo/%{app_id}.metainfo.xml
test -x %{buildroot}%{_bindir}/spiral

%files
%license LICENSE
%doc README.md docs
%{_bindir}/spiral
%{_bindir}/spiral-desktop
%{_libexecdir}/xdg-desktop-portal-spiral
%{_libexecdir}/spiral-thumbnailer
%{_datadir}/applications/%{app_id}.desktop
%{_datadir}/applications/%{app_id}.Desktop.desktop
%dir %{_sysconfdir}/xdg/autostart
%{_sysconfdir}/xdg/autostart/%{app_id}.Desktop.desktop
%{_datadir}/applications/xdg-desktop-portal-spiral.desktop
%{_datadir}/metainfo/%{app_id}.metainfo.xml
%{_datadir}/locale/*/%{name}.ftl
%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
%{_datadir}/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg
# openSUSE wants every directory owned; nothing required here owns these.
%dir %{_datadir}/xdg-desktop-portal
%dir %{_datadir}/xdg-desktop-portal/portals
%{_datadir}/xdg-desktop-portal/portals/spiral.portal
%dir %{_datadir}/thumbnailers
%{_datadir}/thumbnailers/spiral-odf.thumbnailer
%{_datadir}/dbus-1/services/%{app_id}.FileManager1.service
%{_datadir}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service

%changelog
