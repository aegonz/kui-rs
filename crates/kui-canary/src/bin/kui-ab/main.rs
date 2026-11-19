//! `kui-ab`: the old core's workloads for the paired check of CPU work per
//! frame (`workloads.rs`).
//!
//! The driver (`list`, `run`, `compare`), the comparison and its limits
//! are `kui_render_bench::ab`, which the renderer's workloads use as
//! `kui-render-bench ab`; the counters are `kui-counters`.
//! `scripts/v2-ab-check.sh` builds both tools at base and head and runs
//! each one's `compare`; docs/perf/v2-ab-check.md says what the numbers
//! mean. This binary goes with the old core at the cut-over (HC-2).

mod workloads;

use std::process::ExitCode;

/// Counting allocator: allocations per frame are exact, process-wide once
/// `run` switches that on.
#[global_allocator]
static ALLOCATOR: kui_counters::alloc::Counting = kui_counters::alloc::Counting::untagged();

fn main() -> ExitCode {
    ExitCode::from(kui_render_bench::ab::main(
        &workloads::TOOL,
        std::env::args_os().skip(1),
    ))
}
