//! The renderer bench driver. Headless; exits 2 without a GPU adapter.

use kui_render_bench::alloc::CountingAlloc;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

fn main() {
    std::process::exit(kui_render_bench::acceptance::main(std::env::args().skip(1)));
}
