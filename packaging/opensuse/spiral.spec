# Link against the distribution's shared libopus by dropping opusic-sys's bundled default.
%bcond_without system_opus

%global app_id org.hexmoss.Spiral

Name:           spiral
# OBS reads Version directly from this spec on main and numbers Release automatically.
Version:        0.31.2
Release:        0
Summary:        File manager of the Meridian desktop

# Own crates: GPL-3.0-or-later, with statically linked vendored crates.
License:        (0BSD OR Apache-2.0 OR MIT) AND Apache-2.0 AND (Apache-2.0 OR Apache-2.0 WITH LLVM-exception OR MIT) AND (Apache-2.0 OR BSD-2-Clause OR MIT) AND (Apache-2.0 OR BSD-3-Clause) AND (Apache-2.0 OR BSD-3-Clause OR MIT) AND (Apache-2.0 OR GPL-2.0-only) AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR MIT) AND (Apache-2.0 OR MIT OR Zlib) AND BSD-2-Clause AND BSD-3-Clause AND (BSD-3-Clause OR MIT) AND GPL-3.0-or-later AND ISC AND MIT AND (MIT OR Unlicense) AND Unicode-3.0 AND Unlicense AND Zlib
URL:            https://github.com/hexmoss-dev/spiral
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/%{name}-%{version}.tar.gz
# Offline vendored crate sources produced for each release tag.
Source1:        %{url}/releases/download/v%{version}/%{name}-%{version}-vendor.tar.xz

# seccompiler 0.5 supports x86_64, aarch64, and riscv64 on Linux.
ExclusiveArch:  x86_64 aarch64 riscv64

BuildRequires:  AppStream
BuildRequires:  cargo
BuildRequires:  clang-devel
BuildRequires:  dbus-1-common
BuildRequires:  desktop-file-utils
BuildRequires:  gcc
BuildRequires:  hicolor-icon-theme
BuildRequires:  memory-constraints
BuildRequires:  pkgconfig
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
Requires:       meridian-picture-loader
Requires:       libvulkan.so.1()(64bit)
Requires:       dbus-1-common
Requires:       hicolor-icon-theme >= 0.17
# Thumbnailers, the PDF previewer, and archive tools only run inside bubblewrap;
# without it they stay disabled rather than running unconfined.
Requires:       bubblewrap

Recommends:     %{name}-desktop = %{version}-%{release}
Recommends:     xdg-desktop-portal-%{name} = %{version}-%{release}
Recommends:     %{name}-vfs = %{version}-%{release}
# AppImage icons are extracted with unsquashfs inside the thumbnail sandbox.
Recommends:     squashfs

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
Requires:       %{name} = %{version}-%{release}

%description desktop
Layer-shell desktop icons daemon (spiral-desktop) for Spiral, with its
application entry and XDG autostart configuration.

%package -n xdg-desktop-portal-spiral
Summary:        XDG desktop portal file chooser backend for Spiral
Requires:       %{name} = %{version}-%{release}
Requires:       dbus-1-common
Requires:       xdg-desktop-portal

%description -n xdg-desktop-portal-spiral
XDG desktop portal FileChooser backend for Spiral so applications that open and
save files through xdg-desktop-portal use the same file dialog.

%package vfs
Summary:        FUSE3 virtual filesystem daemon for Spiral
Requires:       %{name} = %{version}-%{release}
Requires:       dbus-1-common
# Remote and device mounts (SMB, SFTP, WebDAV, MTP, NFS) run through FUSE3.
Requires:       fuse3
Recommends:     %{name}-vfs-smb = %{version}-%{release}
Recommends:     %{name}-vfs-sftp = %{version}-%{release}
Recommends:     %{name}-vfs-dav = %{version}-%{release}
Recommends:     %{name}-vfs-mtp = %{version}-%{release}
Recommends:     %{name}-vfs-nfs = %{version}-%{release}

%description vfs
Session supervisor daemon (spiral-vfsd) and D-Bus service managing FUSE3 remote
and device mounts for Spiral. Protocol workers are packaged separately as
spiral-vfs-smb, spiral-vfs-sftp, spiral-vfs-dav, spiral-vfs-mtp, and
spiral-vfs-nfs.

%package vfs-smb
Summary:        SMB2/3 mount backend for Spiral VFS
Requires:       %{name}-vfs = %{version}-%{release}

%description vfs-smb
FUSE3 SMB2 and SMB3 share mount worker (spiral-vfs-smb) for Spiral VFS.

%package vfs-sftp
Summary:        SFTP mount backend for Spiral VFS
Requires:       %{name}-vfs = %{version}-%{release}

%description vfs-sftp
FUSE3 SFTP mount worker (spiral-vfs-sftp) for Spiral VFS.

%package vfs-dav
Summary:        WebDAV mount backend for Spiral VFS
Requires:       %{name}-vfs = %{version}-%{release}

%description vfs-dav
FUSE3 WebDAV mount worker (spiral-vfs-dav) for Spiral VFS.

%package vfs-mtp
Summary:        MTP device mount backend for Spiral VFS
Requires:       %{name}-vfs = %{version}-%{release}
Requires:       udev

%description vfs-mtp
FUSE3 MTP device mount worker (spiral-vfs-mtp) and udev uaccess rules for
Spiral VFS.

%package vfs-nfs
Summary:        NFS mount backend for Spiral VFS
Requires:       %{name}-vfs = %{version}-%{release}

%description vfs-nfs
FUSE3 NFS mount worker (spiral-vfs-nfs) for Spiral VFS.

%prep
%autosetup -n %{name}-%{version} -b 1
find vendor -type f \( -name '*.rs' -o -name '*.c' -o -name '*.h' \) -perm /111 -exec chmod -x {} +
%if %{with system_opus}
# opus 0.4 enables opusic-sys's bundled default unconditionally; drop it and
# remove the bundled C tree so pkg-config resolves the system shared libopus.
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
# Limit concurrent thin-LTO debuginfo=1 rustc links by available worker memory.
%limit_build -m 6144
export CARGO_BUILD_JOBS="%{_smp_build_ncpus}"
export CARGO_HOME="$PWD/.cargo-home"
export LIBEXECDIR="%{_libexecdir}"
export SPIRAL_LIBEXECDIR="%{_libexecdir}"
# Undo -flto=auto from optflags so C archives built by cc-rs link cleanly with rustc.
export CFLAGS="%{optflags} -fno-lto"
export CXXFLAGS="%{optflags} -fno-lto"
# Line-table debuginfo preserves -debuginfo/-debugsource packages with half the link memory.
export RUSTFLAGS="-C debuginfo=1 -C strip=none -C link-arg=-Wl,-z,relro,-z,now"
%if 0%{?_cargo_target_dir:1}
export CARGO_TARGET_DIR="%{_cargo_target_dir}"
%endif
# system_opus drops opusic-sys's bundled/cmake feature, updating Cargo.lock offline.
cargo build --release --workspace --offline

%install
render_template() {
  sed \
    -e 's|@bindir@|%{_bindir}|g' \
    -e 's|@libexecdir@|%{_libexecdir}|g' \
    "$1" | install -Dpm 0644 /dev/stdin "$2"
}

%if 0%{?_cargo_target_dir:1}
target="%{_cargo_target_dir}/release"
%else
target="target/release"
%endif

for program in spiral spiral-desktop; do
  install -Dpm 0755 "${target}/${program}" "%{buildroot}%{_bindir}/${program}"
done

for helper in xdg-desktop-portal-spiral spiral-thumbnailer spiral-vfsd \
              spiral-vfs-smb spiral-vfs-sftp spiral-vfs-dav \
              spiral-vfs-mtp spiral-vfs-nfs; do
  install -Dpm 0755 "${target}/${helper}" "%{buildroot}%{_libexecdir}/${helper}"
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
  %{buildroot}%{_datadir}/metainfo/%{app_id}.metainfo.xml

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

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.Desktop.desktop
desktop-file-validate %{buildroot}%{_datadir}/applications/%{app_id}.Chooser.desktop
test -s %{buildroot}%{_sysconfdir}/xdg/autostart/%{app_id}.Desktop.desktop
appstreamcli validate --no-net --pedantic %{buildroot}%{_datadir}/metainfo/%{app_id}.metainfo.xml
grep -qx 'Exec=%{_bindir}/spiral --service' \
  %{buildroot}%{_datadir}/dbus-1/services/%{app_id}.FileManager1.service
grep -qx 'Exec=%{_libexecdir}/xdg-desktop-portal-spiral' \
  %{buildroot}%{_datadir}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service
grep -qx 'Exec=%{_libexecdir}/spiral-vfsd' \
  %{buildroot}%{_datadir}/dbus-1/services/org.hexmoss.Spiral.Vfs1.service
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
%doc README.md docs
%{_bindir}/spiral
%{_libexecdir}/spiral-thumbnailer
%{_datadir}/applications/%{app_id}.desktop
%{_datadir}/metainfo/%{app_id}.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/%{app_id}.svg
%{_datadir}/icons/hicolor/symbolic/apps/%{app_id}-symbolic.svg
%{_datadir}/icons/hicolor/scalable/actions/view-columns-symbolic.svg
%{_datadir}/icons/hicolor/scalable/actions/tag-symbolic.svg
%dir %{_datadir}/thumbnailers
%{_datadir}/thumbnailers/spiral-odf.thumbnailer
%{_datadir}/dbus-1/services/%{app_id}.FileManager1.service

%files desktop
%license LICENSE
%{_bindir}/spiral-desktop
%{_datadir}/applications/%{app_id}.Desktop.desktop
%dir %{_sysconfdir}/xdg/autostart
%config(noreplace) %{_sysconfdir}/xdg/autostart/%{app_id}.Desktop.desktop

%files -n xdg-desktop-portal-spiral
%license LICENSE
%{_libexecdir}/xdg-desktop-portal-spiral
%dir %{_datadir}/xdg-desktop-portal
%dir %{_datadir}/xdg-desktop-portal/portals
%{_datadir}/xdg-desktop-portal/portals/spiral.portal
%{_datadir}/applications/%{app_id}.Chooser.desktop
%{_datadir}/dbus-1/services/org.freedesktop.impl.portal.desktop.spiral.service

%files vfs
%license LICENSE
%{_libexecdir}/spiral-vfsd
%{_datadir}/dbus-1/services/org.hexmoss.Spiral.Vfs1.service

%files vfs-smb
%license LICENSE
%{_libexecdir}/spiral-vfs-smb

%files vfs-sftp
%license LICENSE
%{_libexecdir}/spiral-vfs-sftp

%files vfs-dav
%license LICENSE
%{_libexecdir}/spiral-vfs-dav

%files vfs-mtp
%license LICENSE
%{_libexecdir}/spiral-vfs-mtp
%dir %{_prefix}/lib/udev
%dir %{_udevrulesdir}
%{_udevrulesdir}/60-spiral-mtp.rules

%files vfs-nfs
%license LICENSE
%{_libexecdir}/spiral-vfs-nfs

%changelog
* Fri Jan 01 2027 sachesi <xsachesi@pm.me> - 0.31.2-0
- Build against meridian-toolkit and meridian crates 0.12.1
- Add openSUSE OBS and Arch AUR packaging

* Thu Dec 31 2026 sachesi <xsachesi@pm.me> - 0.31.1-0
- Package spiral 0.31.1 for openSUSE OBS
