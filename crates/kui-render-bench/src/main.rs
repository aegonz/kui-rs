//! The renderer bench driver. Headless; exits 2 without a GPU adapter.

#[global_allocator]
static ALLOCATOR: kui_render_bench::counters::Counting = kui_render_bench::counters::counting();

fn main() -> std::process::ExitCode {
    kui_render_bench::cli::main()
}
