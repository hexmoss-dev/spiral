# Link against Fedora's shared libopus by dropping opusic-sys's bundled default.
%bcond system_opus 1

%global app_id org.hexmoss.Spiral
# Line-table debuginfo preserves -debuginfo/-debugsource packages with half the link memory.
%global rustflags_debuginfo 1

Name:           spiral
Version:        0.31.2
Release:        1%{?dist}
Summary:        File manager of the Meridian desktop

# Own crates: GPL-3.0-or-later.
# Statically linked dependency breakdown is installed in LICENSE.dependencies.
License:        (0BSD OR Apache-2.0 OR MIT) AND Apache-2.0 AND (Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT) AND (Apache-2.0 OR BSD-2-Clause OR MIT) AND (Apache-2.0 OR BSD-3-Clause) AND (Apache-2.0 OR BSD-3-Clause OR MIT) AND (Apache-2.0 OR GPL-2.0-only) AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR MIT) AND (Apache-2.0 OR MIT OR Zlib) AND BSD-2-Clause AND BSD-3-Clause AND (BSD-3-Clause OR MIT) AND GPL-3.0-or-later AND ISC AND MIT AND (MIT OR Unlicense) AND Unicode-3.0 AND Unlicense AND Zlib
URL:            https://github.com/hexmoss-dev/spiral
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/spiral-%{version}.tar.gz
# Offline vendored crate sources produced for each release tag.
Source1:        %{url}/releases/download/v%{version}/spiral-%{version}-vendor.tar.xz

# seccompiler 0.5 supports x86_64, aarch64, and riscv64 on Linux.
ExclusiveArch:  x86_64 aarch64 riscv64

BuildRequires:  appstream
BuildRequires:  cargo-rpm-macros >= 24
BuildRequires:  clang-devel
BuildRequires:  desktop-file-utils
BuildRequires:  gcc
BuildRequires:  rust >= 1.95
BuildRequires:  systemd-rpm-macros
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(libpipewire-0.3)
BuildRequires:  pkgconfig(libseccomp)
BuildRequires:  pkgconfig(libspa-0.2)
BuildRequires:  pkgconfig(wayland-client)
BuildRequires:  pkgconfig(xkbcommon)
%if %{with system_opus}
BuildRequires:  pkgconfig(opus) >= 1.5.0
BuildRequires:  python3
%else
BuildRequires:  cmake
%endif

# Spiral runs in a meridian session and spawns meridian-picture-loader for
# sandboxed image decoding; ash loads libvulkan.so.1 dynamically at run time.
Requires:       meridian
Requires:       meridian-picture-loader%{?_isa}
Requires:       vulkan-loader%{?_isa}
Requires:       dbus-common
Requires:       hicolor-icon-theme
# Thumbnailers, the PDF previewer, and archive tools only run inside bubblewrap;
# without it they stay disabled rather than running unconfined.
Requires:       bubblewrap

Recommends:     %{name}-desktop%{?_isa} = %{version}-%{release}
Recommends:     xdg-desktop-portal-%{name}%{?_isa} = %{version}-%{release}
Recommends:     %{name}-vfs%{?_isa} = %{version}-%{release}
# AppImage icons are extracted with unsquashfs inside the thumbnail sandbox.
Recommends:     squashfs-tools

Suggests:       7zip
Suggests:       xdg-terminal-exec

%description
Spiral is the file manager of the Meridian desktop, written in Rust: grid, list,
and column views, tabs, a places sidebar with devices, network shares, and
bookmarks, background file operations with progress, conflict handling, and
undo, archives through installed system tools, sandboxed thumbnails, quick
preview, a details panel, "Open in Terminal", and the
org.freedesktop.FileManager1 service.

Optional subpackages provide desktop icons (spiral-desktop), the XDG desktop
portal file chooser backend (xdg-desktop-portal-spiral), and FUSE3 mounts for
SMB, SFTP, WebDAV, MTP, and NFS (spiral-vfs and its protocol backends).

%package desktop
Summary:        Desktop icons daemon for Spiral
Requires:       %{name}%{?_isa} = %{version}-%{release}

%description desktop
Layer-shell desktop icons daemon (spiral-desktop) for Spiral, with its
application entry and XDG autostart configuration.

%package -n xdg-desktop-portal-spiral
Summary:        XDG desktop portal file chooser backend for Spiral
Requires:       %{name}%{?_isa} = %{version}-%{release}
Requires:       dbus-common
Requires:       xdg-desktop-portal

%description -n xdg-desktop-portal-spiral
XDG desktop portal FileChooser backend for Spiral so applications that open and
save files through xdg-desktop-portal use the same file dialog.

%package vfs
Summary:        FUSE3 virtual filesystem daemon for Spiral
Requires:       %{name}%{?_isa} = %{version}-%{release}
Requires:       dbus-common
# Remote and device mounts (SMB, SFTP, WebDAV, MTP, NFS) run through FUSE3.
Requires:       fuse3
Recommends:     %{name}-vfs-smb%{?_isa} = %{version}-%{release}
Recommends:     %{name}-vfs-sftp%{?_isa} = %{version}-%{release}
Recommends:     %{name}-vfs-dav%{?_isa} = %{version}-%{release}
Recommends:     %{name}-vfs-mtp%{?_isa} = %{version}-%{release}
Recommends:     %{name}-vfs-nfs%{?_isa} = %{version}-%{release}

%description vfs
Session supervisor daemon (spiral-vfsd) and D-Bus service managing FUSE3 remote
and device mounts for Spiral. Protocol workers are packaged separately as
spiral-vfs-smb, spiral-vfs-sftp, spiral-vfs-dav, spiral-vfs-mtp, and
spiral-vfs-nfs.

%package vfs-smb
Summary:        SMB2/3 mount backend for Spiral VFS
Requires:       %{name}-vfs%{?_isa} = %{version}-%{release}

%description vfs-smb
FUSE3 SMB2 and SMB3 share mount worker (spiral-vfs-smb) for Spiral VFS.

%package vfs-sftp
Summary:        SFTP mount backend for Spiral VFS
Requires:       %{name}-vfs%{?_isa} = %{version}-%{release}

%description vfs-sftp
FUSE3 SFTP mount worker (spiral-vfs-sftp) for Spiral VFS.

%package vfs-dav
Summary:        WebDAV mount backend for Spiral VFS
Requires:       %{name}-vfs%{?_isa} = %{version}-%{release}

%description vfs-dav
FUSE3 WebDAV mount worker (spiral-vfs-dav) for Spiral VFS.

%package vfs-mtp
Summary:        MTP device mount backend for Spiral VFS
Requires:       %{name}-vfs%{?_isa} = %{version}-%{release}
Requires:       systemd-udev

%description vfs-mtp
FUSE3 MTP device mount worker (spiral-vfs-mtp) and udev uaccess rules for
Spiral VFS.

%package vfs-nfs
Summary:        NFS mount backend for Spiral VFS
Requires:       %{name}-vfs%{?_isa} = %{version}-%{release}

%description vfs-nfs
FUSE3 NFS mount worker (spiral-vfs-nfs) for Spiral VFS.

%prep
%autosetup -n spiral-%{version} -b 1
%cargo_prep -v vendor
# Upstream crates occasionally ship executable source files whose #![...]
# attributes trip brp-mangle-shebangs when copied into debugsource.
find vendor -type f \( -name '*.rs' -o -name '*.c' -o -name '*.h' \) -perm /111 -exec chmod -x {} +
%if %{with system_opus}
# opus 0.4 enables opusic-sys's bundled default unconditionally; drop it and
# remove the bundled C tree so pkg-config resolves Fedora's shared libopus.
python3 - <<'PY'
import glob, hashlib, json, pathlib, shutil
manifests = sorted(glob.glob("vendor/opusic-sys*/Cargo.toml"))
if not manifests:
    raise SystemExit("no vendored opusic-sys crate found")
for manifest_str in manifests:
    manifest = pathlib.Path(manifest_str)
    original = manifest.read_text(encoding="utf-8")
    updated = original.replace('default = ["bundled"]', "default = []", 1)
    if updated == original:
        raise SystemExit(f"expected bundled default feature in {manifest}")
    manifest.write_text(updated, encoding="utf-8")
    bundled_dir = manifest.parent / "opus"
    if bundled_dir.is_dir():
        shutil.rmtree(bundled_dir)
    checksum_path = manifest.parent / ".cargo-checksum.json"
    checksum = json.loads(checksum_path.read_text(encoding="utf-8"))
    files = {k: v for k, v in checksum["files"].items() if not k.startswith("opus/")}
    files["Cargo.toml"] = hashlib.sha256(updated.encode("utf-8")).hexdigest()
    checksum["files"] = files
    checksum_path.write_text(json.dumps(checksum, separators=(",", ":")), encoding="utf-8")
PY
%endif

%build
# Limit concurrent thin-LTO debuginfo=1 rustc links to 3 on 8 GiB Copr builders.
# Export RPM_BUILD_NCPUS explicitly because RPM 6 expands %%{_smp_mflags} to it.
%constrain_build -m 2400
export RPM_BUILD_NCPUS="%{_smp_build_ncpus}"
export SPIRAL_LIBEXECDIR="%{_libexecdir}"
%{cargo_build} --workspace

%cargo_license_summary
%{cargo_license} > LICENSE.dependencies
%cargo_vendor_manifest
chmod 0644 LICENSE.dependencies cargo-vendor.txt

%install
render_template() {
  sed \
    -e 's|@bindir@|%{_bindir}|g' \
    -e 's|@libexecdir@|%{_libexecdir}|g' \
    "$1" | install -Dpm 0644 /dev/stdin "$2"
}

for program in spiral spiral-desktop; do
  install -Dpm 0755 "target/rpm/${program}" "%{buildroot}%{_bindir}/${program}"
done

for helper in xdg-desktop-portal-spiral spiral-thumbnailer spiral-vfsd \
              spiral-vfs-smb spiral-vfs-sftp spiral-vfs-dav \
              spiral-vfs-mtp spiral-vfs-nfs; do
  install -Dpm 0755 "target/rpm/${helper}" "%{buildroot}%{_libexecdir}/${helper}"
done

install -Dpm 0644 data/%{app_id}.desktop \
  %{buildroot}%{_datadir}/applications/%{app_id}.desktop
install -Dpm 0644 data/%{app_id}.Desktop.desktop \
  %{buildroot}%{_datadir}/applications/%{app_id}.Desktop.desktop
install -Dpm 0644 data/autostart/%{app_id}.Desktop.desktop \
  %{buildroot}%{_sysconfdir}/xdg/autostart/%{app_id}.Desktop.desktop
render_template data/%{app_id}.Chooser.desktop.in \
  %{buildroot}%{_datadir}/applications/%{app_id}.Chooser.desktop

install -Dpm 0644 data/%{app_id}.metainfo.xml \
  %{buildroot}%{_metainfodir}/%{app_id}.metainfo.xml

install -Dpm 0644 data/icons/hicolor/scalable/apps/%{app_id}.svg \
  %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
install -Dpm 0644 data/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg \
  %{buildroot}%{_datadir}/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg
for icon in view-columns-symbolic tag-symbolic; do
  install -Dpm 0644 "data/icons/hicolor/scalable/actions/${icon}.svg" \
    "%{buildroot}%{_datadir}/icons/hicolor/scalable/actions/${icon}.svg"
done

install -Dpm 0644 data/spiral.portal \
  %{buildroot}%{_datadir}/xdg-desktop-portal/portals/spiral.portal
install -Dpm 0644 data/spiral-odf.thumbnailer \
  %{buildroot}%{_datadir}/thumbnailers/spiral-odf.thumbnailer

render_template data/%{app_id}.FileManager1.service.in \
  %{buildroot}%{_datadir}/dbus-1/services/%{app_id}.FileManager1.service
render_template data/org.freedesktop.impl.portal.desktop.spiral.service.in \
  %{buildroot}%{_datadir}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service
render_template data/org.hexmoss.Spiral.Vfs1.service.in \
  %{buildroot}%{_datadir}/dbus-1/services/org.hexmoss.Spiral.Vfs1.service

install -Dpm 0644 data/60-spiral-mtp.rules \
  %{buildroot}%{_udevrulesdir}/60-spiral-mtp.rules

# English strings are compiled in; tag runtime Fluent catalogs with %%lang.
: > %{name}.lang
for catalog in locale/*/spiral.ftl; do
  lang=$(basename "$(dirname "$catalog")")
  [ "$lang" = "en-US" ] && continue
  rpm_lang=${lang//-/_}
  install -Dpm 0644 "$catalog" "%{buildroot}%{_datadir}/locale/${lang}/spiral.ftl"
  echo "%%lang(${rpm_lang}) %{_datadir}/locale/${lang}/spiral.ftl" >> %{name}.lang
done
sort -u -o %{name}.lang %{name}.lang
# Clear inherited setgid or default ACL bits on staged directories.
find %{buildroot} -type d -exec chmod 00755 {} +

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.Desktop.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.Chooser.desktop
test -s %{buildroot}%{_sysconfdir}/xdg/autostart/%{app_id}.Desktop.desktop
appstreamcli validate --no-net --pedantic %{buildroot}%{_metainfodir}/%{app_id}.metainfo.xml
for program in spiral spiral-desktop; do
  test -x "%{buildroot}%{_bindir}/${program}"
done
for helper in xdg-desktop-portal-spiral spiral-thumbnailer spiral-vfsd \
              spiral-vfs-smb spiral-vfs-sftp spiral-vfs-dav \
              spiral-vfs-mtp spiral-vfs-nfs; do
  test -x "%{buildroot}%{_libexecdir}/${helper}"
done

%files -f %{name}.lang
%license LICENSE
%license LICENSE.dependencies
%license cargo-vendor.txt
%doc README.md docs
%{_bindir}/spiral
%{_libexecdir}/spiral-thumbnailer
%{_datadir}/applications/%{app_id}.desktop
%{_metainfodir}/%{app_id}.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
%{_datadir}/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg
%{_datadir}/icons/hicolor/scalable/actions/view-columns-symbolic.svg
%{_datadir}/icons/hicolor/scalable/actions/tag-symbolic.svg
%dir %{_datadir}/thumbnailers
%{_datadir}/thumbnailers/spiral-odf.thumbnailer
%{_datadir}/dbus-1/services/%{app_id}.FileManager1.service

%files desktop
%license LICENSE
%license LICENSE.dependencies
%{_bindir}/spiral-desktop
%{_datadir}/applications/%{app_id}.Desktop.desktop
%config(noreplace) %{_sysconfdir}/xdg/autostart/%{app_id}.Desktop.desktop

%files -n xdg-desktop-portal-spiral
%license LICENSE
%license LICENSE.dependencies
%{_libexecdir}/xdg-desktop-portal-spiral
%{_datadir}/xdg-desktop-portal/portals/spiral.portal
%{_datadir}/applications/%{app_id}.Chooser.desktop
%{_datadir}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service

%files vfs
%license LICENSE
%license LICENSE.dependencies
%{_libexecdir}/spiral-vfsd
%{_datadir}/dbus-1/services/org.hexmoss.Spiral.Vfs1.service

%files vfs-smb
%license LICENSE
%license LICENSE.dependencies
%{_libexecdir}/spiral-vfs-smb

%files vfs-sftp
%license LICENSE
%license LICENSE.dependencies
%{_libexecdir}/spiral-vfs-sftp

%files vfs-dav
%license LICENSE
%license LICENSE.dependencies
%{_libexecdir}/spiral-vfs-dav

%files vfs-mtp
%license LICENSE
%license LICENSE.dependencies
%{_libexecdir}/spiral-vfs-mtp
%{_udevrulesdir}/60-spiral-mtp.rules

%files vfs-nfs
%license LICENSE
%license LICENSE.dependencies
%{_libexecdir}/spiral-vfs-nfs

%changelog
* Fri Jan 01 2027 sachesi <xsachesi@pm.me> - 0.31.2-1
- Build against meridian-toolkit and meridian crates 0.12.1
- Add openSUSE OBS and Arch AUR packaging

* Thu Dec 31 2026 sachesi <xsachesi@pm.me> - 0.31.1-1
- Preserve and restore tab scroll positions directly across List, Grid, Strip, and Computer views when switching, closing, detaching, or splitting tabs
- Build against meridian-toolkit and meridian crates 0.12.0

* Wed Dec 30 2026 sachesi <xsachesi@pm.me> - 0.31.0-1
- Name the file chooser desktop entry org.hexmoss.Spiral.Chooser and publish File, Edit, View, and Go menus through the global menu bar
- Build against meridian-toolkit and meridian crates 0.11.2

* Wed Dec 30 2026 sachesi <xsachesi@pm.me> - 0.30.0-1
- Add Send to Device submenu in file manager and desktop icon context menus for online paired devices
- Scroll overflowing tab strips with the mouse wheel instead of switching tabs
- Build against meridian-* 0.11.0 and zbus 6.11

* Tue Dec 29 2026 sachesi <xsachesi@pm.me> - 0.29.0-1
- Publish File, Edit, View, Go, and Window menus through the global menu bar
- Keep toolbar search and location bars visible and focused in narrow windows
- Write bookmarks, tags, favorites, and desktop state atomically, bound VFS/archive/chooser operations, and build against meridian-* 0.10.0 and zbus 6.9

* Sat Dec 26 2026 sachesi <xsachesi@pm.me> - 0.28.0-1
- Add opt-in AppImage desktop integration, settings dialog, and HTTPS updater
- Add preferences, submenus, and ordering for context menu drop-ins and localized trusted launchers
- Keep desktop icon surface areas, drag tile keys, bounded thumbnails, off-thread trash, and meridian 0.9.0

* Thu Dec 24 2026 sachesi <xsachesi@pm.me> - 0.27.2-1
- Build against meridian-* 0.8.3

* Thu Dec 24 2026 sachesi <xsachesi@pm.me> - 0.27.1-1
- Scroll list views and file chooser rows under a unified floating toolbar and column header band
- Keep details panel content rendered during the closing slide animation
- Build against meridian-* 0.8.2

* Thu Dec 24 2026 sachesi <xsachesi@pm.me> - 0.27.0-1
- Switch application and VFS identifiers to org.hexmoss.Spiral and show the localized Files name in the About dialog
- Sort streaming folder batches off-thread, defer vfsd startup, memoize sidebar and portal views, and cache thumbnail MIME probes and sandbox BPF
- Animate search filter clearance across resizes, keep focus in the search field when clearing, and build against meridian-* 0.8.1

* Tue Dec 22 2026 sachesi <xsachesi@pm.me> - 0.26.0-1
- Release 0.26.0 against meridian-* 0.7.0 crates
- Flow folder views beneath the floating toolbar, align file chooser layout, and tint sculpted satin icon with session accent
- Rank shallow prefix search matches first, preload startup folders, lock desktop card windows, and deduplicate shared mount ids

* Fri Dec 18 2026 sachesi <xsachesi@pm.me> - 0.25.1-1
- Release 0.25.1 against meridian-drives and meridian-toolkit 0.6.1 crates
- Restore internal data partitions in sidebar and computer view while keeping internal drives off the desktop
- Follow session clock format in timestamps and use active styling on toolbar and chooser toggle buttons

* Thu Dec 17 2026 sachesi <xsachesi@pm.me> - 0.25.0-1
- Release 0.25.0 against Meridian 0.6.0
- Scale file views, desktop icons, sidebar, folder chooser, and toolbar capsules from the active density setting
- Use accent-tinted hover fills, control-radius rounding on selection pills and drag badges, and translucent drag cards

* Thu Dec 17 2026 sachesi <xsachesi@pm.me> - 0.24.1-1
- Release 0.24.1 against Meridian 0.5.1
- Pace removable-drive writeback with sliding-window sync_file_range and per-file fdatasync
- Guard drive unmount, eject, and lock against active transfers with confirmation, syncfs flushing, and busy sidebar state

* Wed Dec 16 2026 sachesi <xsachesi@pm.me> - 0.24.0-1
- Release 0.24.0 against Meridian 0.5.0
- Render syntax-highlighted text previews in a read-only CodeEditor with keyboard stepping and localized truncation notices
- Use fixed desktop sizing across views, the sidebar, and the file chooser
- Run fusermount3 under the C locale and return DeviceBusy over D-Bus on busy VFS unmounts

* Wed Dec 16 2026 sachesi <xsachesi@pm.me> - 0.23.1-1
- Release 0.23.1
- Support pausing and resuming copy and move transfers across the operations popover, sidebar footer, and dock Transfers applet
- Use line-table debuginfo and 2400 MiB per-job build constraint for RPM builds

* Wed Dec 16 2026 sachesi <xsachesi@pm.me> - 0.23.0-1
- Release 0.23.0 against Meridian 0.4.0
- Report active transfers to the dock applet and unify drive handling through meridian-drives
- Add stacked thumbnail drag cards, Selection Mode controls, compact tile hitboxes, and localized size units
- Guard destination replacements, FUSE busy unmounts and symlinks, MTP/WebDAV transfers, and async preferences writes

* Mon Dec 14 2026 sachesi <xsachesi@pm.me> - 0.22.0-1
- Release 0.22.0 against Meridian 0.3.0
- Split Fedora packaging into desktop, portal, and VFS subpackages
- Fix multi-window launching, background job persistence, search, portal chooser, and operations checks

* Sun Dec 13 2026 sachesi <xsachesi@pm.me> - 0.21.0-1
- Release 0.21.0 as the standalone spiral package under meridian-de/spiral with app ID io.github.meridian_de.spiral

* Sat Dec 12 2026 sachesi <xsachesi@pm.me> - 0.20.0-1
- Package Spiral for Fedora with VFS daemons and offline vendored sources
