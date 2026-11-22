fn main() -> std::process::ExitCode {
    // SAFETY: before the bus thread the portal starts, the only other thread of the program.
    spiral_core::init_early();
    spiral_core::programs::portal()
}
