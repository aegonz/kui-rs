//! The table's workload (`kui-render-bench ab`'s `table/`).
//!
//! - `table/tick_256x50`: a 50-slot table over 256 keyed 128-byte rows in 8
//!   fixed numeric columns under Soft Rubber; per frame 256 applies that each
//!   change their row, then the frame, which repaints exactly the 50 shown
//!   slots and runs nothing else. It is perfcheck's `table/tick_256x50` row's
//!   tick.
//!
//! The frames are `kui_table::ab`'s, as the `widgets/` workloads' are
//! kui-widgets' (base's copy of this file is built against head's crates),
//! and each asserts its exact visit and segment counts: a frame that did
//! less stops the run instead of reading as faster.

use std::hint::black_box;
use std::sync::Arc;

use kui_table::ab::TickLoad;

use super::cells::measure;
use super::compare::WorkloadRun;

/// The table's live tick (MT-D3 §3.10).
const TICK: &str = "table/tick_256x50";

/// The workloads, in report order: a slice, as [`super::cells::NAMES`]
/// explains.
pub const NAMES: &[&str] = &[TICK];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    assert_eq!(name, TICK, "no table workload is named {name}");
    let mut load = TickLoad::new(
        &kui_theme_rubber::THEME,
        Arc::new(kui_text::testing::plex_sans()),
    );
    measure(name, advisory, |_| {
        black_box(load.step());
    })
}
