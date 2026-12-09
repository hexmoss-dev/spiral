use std::env;

fn main() {
    println!("cargo:rerun-if-env-changed=SPIRAL_LIBEXECDIR");
    println!("cargo:rerun-if-env-changed=LIBEXECDIR");
    let libexecdir = env::var("SPIRAL_LIBEXECDIR")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            env::var("LIBEXECDIR")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "/usr/libexec".to_owned());
    println!("cargo:rustc-env=SPIRAL_LIBEXECDIR={libexecdir}");
}
