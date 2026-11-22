fn main() -> std::process::ExitCode {
    // SAFETY: the first thing the program does; no thread has been started.
    spiral_core::init_early();
    spiral_core::programs::file_manager()
}
