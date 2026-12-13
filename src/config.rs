pub const APP_ID: &str = "io.github.meridian_de.spiral";
pub const DESKTOP_APP_ID: &str = "io.github.meridian_de.spiral.Desktop";
pub const VERSION: &str = match option_env!("SPIRAL_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
pub const LIBEXECDIR: &str = match option_env!("SPIRAL_LIBEXECDIR") {
    Some(v) => v,
    None => match option_env!("LIBEXECDIR") {
        Some(v) => v,
        None => "/usr/local/libexec",
    },
};
