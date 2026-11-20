//! First light: the new renderer in a raw winit window (macOS). See
//! `kui_render_bench::first_light`.

#[global_allocator]
static ALLOCATOR: kui_render_bench::counters::Counting = kui_render_bench::counters::counting();

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    kui_render_bench::first_light::window::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("kui-first-light runs on macOS only");
    std::process::ExitCode::from(1)
}
