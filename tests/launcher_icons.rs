use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use meridian_icons::IconTheme;
use spiral_core::entry::inspect_path;

struct ThemeFixture {
    generic_text: PathBuf,
    full_exec: PathBuf,
    sym_exec: PathBuf,
    hicolor_app: PathBuf,
    hicolor_sym: PathBuf,
}

fn write_icon_fixture(icons: &Path) -> ThemeFixture {
    let write = |rel: &str, text: &str| {
        let path = icons.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
        fs::write(&path, text).expect("write fixture");
        path
    };

    write(
        "SpiralLauncherTheme/index.theme",
        "[Icon Theme]\nName=SpiralLauncherTheme\nInherits=hicolor\n\
         Directories=scalable/mimetypes,symbolic/mimetypes\n\
         [scalable/mimetypes]\nSize=64\nMinSize=8\nMaxSize=512\nType=Scalable\n\
         [symbolic/mimetypes]\nSize=16\nMinSize=8\nMaxSize=512\nType=Scalable\n",
    );
    let generic_text = write(
        "SpiralLauncherTheme/scalable/mimetypes/text-x-generic.svg",
        "<svg/>",
    );
    let full_exec = write(
        "SpiralLauncherTheme/scalable/mimetypes/application-x-executable.svg",
        "<svg/>",
    );
    let sym_exec = write(
        "SpiralLauncherTheme/symbolic/mimetypes/application-x-executable-symbolic.svg",
        "<svg/>",
    );
    write(
        "hicolor/index.theme",
        "[Icon Theme]\nName=Hicolor\nDirectories=scalable/apps,symbolic/apps\n\
         [scalable/apps]\nSize=64\nMinSize=8\nMaxSize=512\nType=Scalable\n\
         [symbolic/apps]\nSize=16\nMinSize=8\nMaxSize=512\nType=Scalable\n",
    );
    let hicolor_app = write(
        "hicolor/scalable/apps/org.hexmoss.SpiralLauncherTest.svg",
        "<svg/>",
    );
    let hicolor_sym = write(
        "hicolor/symbolic/apps/org.hexmoss.SpiralLauncherTool-symbolic.svg",
        "<svg/>",
    );

    ThemeFixture {
        generic_text,
        full_exec,
        sym_exec,
        hicolor_app,
        hicolor_sym,
    }
}

fn write_desktop(dir: &Path, filename: &str, contents: &str, mode: u32) -> PathBuf {
    let path = dir.join(filename);
    fs::write(&path, contents).expect("write desktop file");
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod desktop file");
    path
}

#[test]
#[expect(
    unsafe_code,
    reason = "icon search directories are set via XDG env vars"
)]
fn trusted_launcher_resolves_hicolor_app_icon_before_active_theme_mime_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = dir.path().join("data");
    let cache = dir.path().join("cache");
    let fixture = write_icon_fixture(&data.join("icons"));

    let app_desktop = write_desktop(
        dir.path(),
        "app.desktop",
        "[Desktop Entry]\nType=Application\nName=Frame\n\
         Icon=org.hexmoss.SpiralLauncherTest\nExec=frame %U\n",
        0o755,
    );
    let sym_desktop = write_desktop(
        dir.path(),
        "tool.desktop",
        "[Desktop Entry]\nType=Application\nName=Tool\n\
         Icon=org.hexmoss.SpiralLauncherTool-symbolic\nExec=tool\n",
        0o755,
    );
    let missing_desktop = write_desktop(
        dir.path(),
        "missing.desktop",
        "[Desktop Entry]\nType=Application\nName=Missing\n\
         Icon=org.hexmoss.SpiralLauncherMissing\nExec=true\n",
        0o755,
    );
    let missing_sym_desktop = write_desktop(
        dir.path(),
        "missing-sym.desktop",
        "[Desktop Entry]\nType=Application\nName=MissingSym\n\
         Icon=org.hexmoss.SpiralLauncherMissing-symbolic\nExec=true\n",
        0o755,
    );
    let untrusted_desktop = write_desktop(
        dir.path(),
        "untrusted.desktop",
        "[Desktop Entry]\nType=Application\nName=Frame\n\
         Icon=org.hexmoss.SpiralLauncherTest\nExec=frame %U\n",
        0o644,
    );

    // SAFETY: sole test in this integration binary before IconTheme loads.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_DATA_DIRS", format!("{}:/usr/share", data.display()));
        std::env::set_var("XDG_CACHE_HOME", &cache);
    }

    let theme = IconTheme::load("SpiralLauncherTheme");

    let app_names = inspect_path(&app_desktop, false)
        .expect("app entry")
        .icon_names();
    assert_eq!(
        theme.find_first(&app_names, 64, 1),
        Some(("org.hexmoss.SpiralLauncherTest", fixture.hicolor_app)),
    );

    let sym_names = inspect_path(&sym_desktop, false)
        .expect("symbolic entry")
        .icon_names();
    assert_eq!(
        theme.find_first(&sym_names, 64, 1),
        Some((
            "org.hexmoss.SpiralLauncherTool-symbolic",
            fixture.hicolor_sym
        )),
    );

    let missing_names = inspect_path(&missing_desktop, false)
        .expect("missing entry")
        .icon_names();
    assert_eq!(
        theme.find_first(&missing_names, 64, 1),
        Some(("application-x-executable-symbolic", fixture.sym_exec)),
    );

    let missing_sym_names = inspect_path(&missing_sym_desktop, false)
        .expect("missing symbolic entry")
        .icon_names();
    assert_eq!(
        theme.find_first(&missing_sym_names, 64, 1),
        Some(("application-x-executable", fixture.full_exec)),
    );

    let untrusted_names = inspect_path(&untrusted_desktop, false)
        .expect("untrusted entry")
        .icon_names();
    assert_eq!(
        theme.find_first(&untrusted_names, 64, 1),
        Some(("text-x-generic", fixture.generic_text)),
    );
}
