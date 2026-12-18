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
//! - `table/scroll_in_window_1k` and `_100k`: a scroll of a point inside the
//!   realized window of a 24-slot table over 1,000 and 100,000 keyed rows,
//!   which writes only the port's and its bar's rows (design 1.5 §6.1).
//! - `table/sorted_shift_1`: a publication that shifts every position of a
//!   24-slot table over 1,000 keyed rows by one, which repaints at most 2
//!   slots; `table/sorted_shift_1_anchored`: the same scrolled to row 500,
//!   where the write anchors on the top row's key.
//! - `table/step_past_pool`: scrolls of 2 rows on that table, 100 down from
//!   row 300 and 100 back, each re-keying at most 2 slots.
//! - The fed table's (design 1.5 §6.1): `table/thumb_drag_100k_30x20`,
//!   `table/thumb_drag_cold_100k` and `_1m`, `table/thumb_drag_text_100k`,
//!   `table/fling_100k_8col`, `table/sorted_ticks_300`,
//!   `table/sorted_ticks_300_cursor` (advisory: the ticks on a source that
//!   keeps the cursor's row in a cell of its own, which costs the
//!   difference while no drained row is the cursor's),
//!   `table/sorted_ticks_300_cursor_ticking` (advisory: the same with the
//!   cursor on a ticking row, whose slot changes every frame),
//!   `table/resort_apply_100k` and `table/scroll_in_window_1m`, each a frame
//!   of a table whose rows a data worker orders (`kui_table::ab`'s module
//!   doc says what each does).
//! - `table/arrow_fed_100k`: per frame an arrow key (`Source::nav`) on a fed
//!   24-slot table over 100,000 rows, 10 rows shown, inside the reveal's
//!   margin, then the frame, which repaints only the selection node: the
//!   fed table's `table/arrow`.
//! - `table/resize_drag_100k`: per frame a column resize drag on a fed
//!   table over 100,000 rows in 8 columns, 30 rows shown, moving the first
//!   column's edge a point, then the frame, which lays out and paints the
//!   head and the realized slots, never the rows. Its 16 widths repeat, so
//!   every shape is the cache's once warm.
//! - `table/resize_drag_text_100k`: the drag over a column of names, in a
//!   point a frame, a width not seen before each frame, so each frame cuts
//!   the names in view anew and shapes each cut (60 frames after 4, the
//!   drag's room to the least; advisory).
//! - `table/hscroll_pinned`: per frame a sideways wheel of a point on a
//!   fed table that pins its first column, 960 points wide, so its 20
//!   columns split into the pinned one and a sideways port; the frame
//!   moves the head's, the rows' and the totals row's ports in Props and
//!   paints nothing.
//! - `table/thumb_drag_100k_30x20_pinned`: `table/thumb_drag_100k_30x20`
//!   on that split table: each re-keyed row paints its two halves.
//! - `table/pinned_crossing_pair`: per step that table widened until its
//!   columns fit and narrowed again, a rebuild each way (advisory).
//! - `table/totals_filter`: per frame the apply of the worker's
//!   publications for two filters, by turns, on a fed table with a totals
//!   row: the count, the rows in view and the sums change (advisory).
//!
//! The frames are `kui_table::ab`'s, as the `widgets/` workloads' are
//! kui-widgets' (base's copy of this file is built against head's crates),
//! and each asserts its exact visit and segment counts: a frame that did
//! less stops the run instead of reading as faster.

use std::hint::black_box;
use std::sync::Arc;

use kui_table::ab::{
    Arm, ArrowLoad, CrossingLoad, Drag, DragLoad, FedArrowLoad, FedResizeLoad, FedScrollLoad,
    FlingLoad, PinnedDragLoad, PinnedScrollLoad, ResortLoad, ScrollLoad, ShiftLoad, StepLoad,
    TickLoad, TicksLoad, TotalsFilterLoad,
};

use super::cells::{measure, measure_for};
use super::compare::WorkloadRun;

/// The table's live tick (MT-D3 §3.10).
const TICK: &str = "table/tick_256x50";
/// The tick with row actions on.
const TICK_ACTIONS: &str = "table/tick_256x50_actions";
/// The tick with alerts on.
const TICK_ALERTS: &str = "table/tick_256x50_alerts";
/// A selection move from code, as an arrow key makes (MT-D3 §3.10).
const ARROW: &str = "table/arrow";
/// A scroll inside the window, at two row counts (design 1.5 §6.1).
const SCROLLS: &[(&str, u32)] = &[
    ("table/scroll_in_window_1k", 1_000),
    ("table/scroll_in_window_100k", 100_000),
];
/// A publication shifting every position by one (design 1.5 §6.1).
const SHIFT: &str = "table/sorted_shift_1";
/// The shift, scrolled down: the write anchors.
const SHIFT_ANCHORED: &str = "table/sorted_shift_1_anchored";
/// A scroll of one window step past the pool.
const STEP: &str = "table/step_past_pool";
/// A fed table's thumb drags: random, cold at two row counts, with text.
const DRAGS: &[(&str, u32, Drag)] = &[
    ("table/thumb_drag_100k_30x20", 100_000, Drag::Random),
    ("table/thumb_drag_cold_100k", 100_000, Drag::Cold),
    ("table/thumb_drag_cold_1m", 1_000_000, Drag::Cold),
    ("table/thumb_drag_text_100k", 100_000, Drag::Text),
];
/// A fed table's fling.
const FLING: &str = "table/fling_100k_8col";
/// Ticks on a fed table's sorted column.
const TICKS: &str = "table/sorted_ticks_300";
/// The ticks on a source that keeps the cursor's row in a cell.
const TICKS_CURSOR: &str = "table/sorted_ticks_300_cursor";
/// The same, the cursor on a ticking row.
const TICKS_CURSOR_TICKING: &str = "table/sorted_ticks_300_cursor_ticking";
/// A fed table's re-sort apply.
const RESORT: &str = "table/resort_apply_100k";
/// A scroll inside a fed table's window.
const FED_SCROLL: &str = "table/scroll_in_window_1m";
/// An arrow key on a fed table.
const FED_ARROW: &str = "table/arrow_fed_100k";
/// A column resize drag on a fed table.
const FED_RESIZE: &str = "table/resize_drag_100k";
/// The drag over a column of names, at a new width every frame.
const FED_RESIZE_TEXT: &str = "table/resize_drag_text_100k";
/// A sideways wheel on a table that pins its first column.
const HSCROLL_PINNED: &str = "table/hscroll_pinned";
/// The random thumb drag on that table.
const DRAG_PINNED: &str = "table/thumb_drag_100k_30x20_pinned";
/// That table widened until its columns fit and narrowed again.
const CROSSING: &str = "table/pinned_crossing_pair";
/// A filter's apply on a table with a totals row.
const TOTALS_FILTER: &str = "table/totals_filter";

/// The workloads, in report order: a slice, as [`super::cells::NAMES`]
/// explains.
pub const NAMES: &[&str] = &[
    TICK,
    TICK_ACTIONS,
    TICK_ALERTS,
    ARROW,
    SCROLLS[0].0,
    SCROLLS[1].0,
    SHIFT,
    SHIFT_ANCHORED,
    STEP,
    DRAGS[0].0,
    DRAGS[1].0,
    DRAGS[2].0,
    DRAGS[3].0,
    FLING,
    TICKS,
    TICKS_CURSOR,
    TICKS_CURSOR_TICKING,
    RESORT,
    FED_SCROLL,
    FED_ARROW,
    FED_RESIZE,
    FED_RESIZE_TEXT,
    HSCROLL_PINNED,
    DRAG_PINNED,
    CROSSING,
    TOTALS_FILTER,
];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    if let Some(run) = run_fed(name, advisory) {
        return run;
    }
    if let Some(&(_, count)) = SCROLLS.iter().find(|(n, _)| *n == name) {
        let mut load = ScrollLoad::new(
            &kui_theme_rubber::THEME,
            Arc::new(kui_text::testing::plex_sans_with(
                kui_theme_rubber::RUBBER_GLYPHS.sets(),
            )),
            count,
        );
        return measure(name, advisory, |_| {
            black_box(load.step());
        });
    }
    if name == SHIFT || name == SHIFT_ANCHORED {
        let theme = &kui_theme_rubber::THEME;
        let fonts = Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        ));
        let mut load = if name == SHIFT {
            ShiftLoad::new(theme, fonts)
        } else {
            ShiftLoad::anchored(theme, fonts)
        };
        return measure(name, advisory, |_| {
            black_box(load.step());
        });
    }
    if name == STEP {
        let mut load = StepLoad::new(
            &kui_theme_rubber::THEME,
            Arc::new(kui_text::testing::plex_sans_with(
                kui_theme_rubber::RUBBER_GLYPHS.sets(),
            )),
        );
        return measure(name, advisory, |_| {
            black_box(load.step());
        });
    }
    if name == ARROW {
        let mut load = ArrowLoad::new(
            &kui_theme_rubber::THEME,
            Arc::new(kui_text::testing::plex_sans_with(
                kui_theme_rubber::RUBBER_GLYPHS.sets(),
            )),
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
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        )),
        arm,
    );
    measure(name, advisory, |_| {
        black_box(load.step());
    })
}

/// Run the fed table's workload `name`, if it is one.
fn run_fed(name: &str, advisory: bool) -> Option<WorkloadRun> {
    let theme = &kui_theme_rubber::THEME;
    let fonts = || {
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        ))
    };
    if name == FED_RESIZE_TEXT {
        // In a point a frame: the column's room to the least holds 64.
        let mut load = FedResizeLoad::text(theme, fonts());
        return Some(measure_for(name, advisory, 4, 60, |_| {
            black_box(load.step());
        }));
    }
    if let Some(&(_, count, drag)) = DRAGS.iter().find(|(n, _, _)| *n == name) {
        let mut load = DragLoad::new(theme, fonts(), count, drag);
        return Some(measure(name, advisory, |_| {
            black_box(load.step());
        }));
    }
    let mut step: Box<dyn FnMut() -> u64> = match name {
        FLING => {
            let mut load = FlingLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        TICKS => {
            let mut load = TicksLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        TICKS_CURSOR => {
            let mut load = TicksLoad::with_cursor_cell(theme, fonts());
            Box::new(move || load.step())
        }
        TICKS_CURSOR_TICKING => {
            let mut load = TicksLoad::with_cursor_ticking(theme, fonts());
            Box::new(move || load.step())
        }
        RESORT => {
            let mut load = ResortLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        FED_SCROLL => {
            let mut load = FedScrollLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        FED_ARROW => {
            let mut load = FedArrowLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        FED_RESIZE => {
            let mut load = FedResizeLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        HSCROLL_PINNED => {
            let mut load = PinnedScrollLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        DRAG_PINNED => {
            let mut load = PinnedDragLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        CROSSING => {
            let mut load = CrossingLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        TOTALS_FILTER => {
            let mut load = TotalsFilterLoad::new(theme, fonts());
            Box::new(move || load.step())
        }
        _ => return None,
    };
    Some(measure(name, advisory, |_| {
        black_box(step());
    }))
}
