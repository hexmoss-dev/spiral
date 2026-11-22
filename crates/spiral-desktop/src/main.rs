fn main() -> std::process::ExitCode {
    // SAFETY: first thing in main, before any thread is started.
    spiral_core::init_early();
    spiral_desktop::run()
}
