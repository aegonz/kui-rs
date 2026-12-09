//! The table's workload (`kui-render-bench ab`'s `table/`).
//!
//! - `table/tick_256x50`: a 50-slot table over 256 keyed 128-byte rows in 8
//!   fixed numeric columns under Soft Rubber; per frame 256 applies that each
//!   change their row, then the frame, which repaints exactly the 50 shown
//!   slots and runs nothing else. It is perfcheck's `table/tick_256x50` row's
//!   tick.
//! - `table/tick_256x50_actions`: the same tick on a table with three row
//!   actions, whose labels each slot draws flat.
//! - `table/tick_256x50_alerts`: the same tick on a table built with
//!   `.alerts(true)`, one in five shown rows alerting (the plain row is the
//!   arm with alerts off).
//! - `table/arrow`: per frame `select` + reveal of the next key on a 64-slot
//!   table, 10 rows shown, then the frame, which repaints only the selection
//!   node. It is perfcheck's `table/arrow` row's step.
//!
//! The frames are `kui_table::ab`'s, as the `widgets/` workloads' are
//! kui-widgets' (base's copy of this file is built against head's crates),
//! and each asserts its exact visit and segment counts: a frame that did
//! less stops the run instead of reading as faster.

use std::hint::black_box;
use std::sync::Arc;

use kui_table::ab::{Arm, ArrowLoad, TickLoad};

use super::cells::measure;
use super::compare::WorkloadRun;

/// The table's live tick (MT-D3 §3.10).
const TICK: &str = "table/tick_256x50";
/// The tick with row actions on.
const TICK_ACTIONS: &str = "table/tick_256x50_actions";
/// The tick with alerts on.
const TICK_ALERTS: &str = "table/tick_256x50_alerts";
/// A selection move from code, as an arrow key makes (MT-D3 §3.10).
const ARROW: &str = "table/arrow";

/// The workloads, in report order: a slice, as [`super::cells::NAMES`]
/// explains.
pub const NAMES: &[&str] = &[TICK, TICK_ACTIONS, TICK_ALERTS, ARROW];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    if name == ARROW {
        let mut load = ArrowLoad::new(
            &kui_theme_rubber::THEME,
            Arc::new(kui_text::testing::plex_sans()),
        );
        return measure(name, advisory, |_| {
            black_box(load.step());
        });
    }
    let arm = match name {
        TICK => Arm::Plain,
        TICK_ACTIONS => Arm::Actions,
        TICK_ALERTS => Arm::Alerts,
        _ => panic!("no table workload is named {name}"),
    };
    let mut load = TickLoad::with_arm(
        &kui_theme_rubber::THEME,
        Arc::new(kui_text::testing::plex_sans()),
        arm,
    );
    measure(name, advisory, |_| {
        black_box(load.step());
    })
}
