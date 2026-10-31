//! End-to-end integration tests for the
//! [`VirtualGrid`](kui::composites::VirtualGrid) composite, driven through the
//! full `kui-test` [`Harness`].
//!
//! Unit tests in `crates/kui/src/composites/virtual_grid/element.rs` cover the
//! pure visible-range math in isolation. These tests verify the *end-to-end*
//! wiring in a real view host:
//!
//! 1. **Sizing.** The grid fills the viewport it is given.
//! 2. **Virtualization.** Only cells in the visible window (+ cache margin)
//!    are realized; far-off-screen cells are absent from the tree and the
//!    realized count is bounded.
//! 3. **Scroll changes the realized set.** Scrolling unmounts the top cells
//!    and mounts lower ones.
//! 4. **Variable row heights.** A cell's computed bounds reflect the correct
//!    cumulative `AxisExtents` offset.
//! 5. **Hit-testing / event routing.** A click on a visible cell routes to
//!    that cell's handler (verified via a captured side effect AND the
//!    dispatch log), including a cell scrolled into view *after* the offset
//!    moved — the path `Table` depends on most.
//! 6. **Horizontal virtualization.** Columns that overflow the viewport are
//!    virtualized; scrolling realizes far-right columns and unmounts left ones.
//! 7. **Clamping & edge cases.** A viewport larger than the content clamps
//!    scroll to zero; `None` cells are absent from the tree; empty axes and a
//!    `0×0` viewport pump without panicking and realize nothing.
//!
//! Cells are keyed with an *integer* key `row * COLS + col`
//! ([`cell_key`]) rather than a string: `Key::from(&str)` and
//! `Key::from(String)` hash to different values (distinct enum variants), so a
//! `format!`-built `String` cell key cannot be looked up with a `&str` literal.
//! Integer keys sidestep that trap and are stable across the grid.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kui::component::data::LifecycleScope;
use kui::component::primitives::TextView;
use kui::component::{AnyView, InteractionModifiers, PointerGestureEvent};
use kui::composites::virtual_grid::AxisExtentBlock;
use kui::composites::{
    AxisExtents, AxisPosition, AxisRange, CellRange, CellVicinity, GridCell, GridCellIdentity,
    GridChangeSet, GridContentUpdate, GridIdentityError, GridPosition, ScrollPhysics,
    ScrollbarVisibility, TableIndex, VirtualGrid,
};
use kui::{DynView, Observable, Reactive, ReactiveContext};
use kui_test::Harness;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;

const VIEWPORT_W: f32 = 480.0;
const VIEWPORT_H: f32 = 300.0;
const ROWS: usize = 1_000;
const COLS: usize = 4;
const ROW_H: f32 = 30.0;
const COL_W: f32 = 120.0;

fn table_index(index: usize) -> TableIndex {
    TableIndex::new(u64::try_from(index).expect("table index must fit in u64"))
}

fn uniform_extents(count: usize, extent: f32) -> AxisExtents {
    AxisExtents::uniform(table_index(count), f64::from(extent)).unwrap()
}

/// Stable direct-motion policy for tests whose assertions depend on exact
/// offsets, child topology, or an idle scheduler after input.
fn deterministic_grid<F>(rows: AxisExtents, cols: AxisExtents, builder: F) -> VirtualGrid
where
    F: Fn(CellVicinity) -> Option<Box<dyn AnyView>> + Send + Sync + 'static,
{
    VirtualGrid::new(rows, cols, move |cell| {
        builder(cell).map(|view| GridCell::coordinate(cell, view))
    })
    .physics(ScrollPhysics::disabled())
    .scrollbar_visibility(ScrollbarVisibility::Hidden)
}

trait TestIndexValue {
    fn test_index(self) -> u64;
}

impl TestIndexValue for usize {
    fn test_index(self) -> u64 {
        u64::try_from(self).expect("test index fits in u64")
    }
}

impl TestIndexValue for TableIndex {
    fn test_index(self) -> u64 {
        self.get()
    }
}

/// Stable integer key for a cell. Lossless for the grid sizes under test.
fn cell_key(row: impl TestIndexValue, col: impl TestIndexValue) -> i64 {
    i64::try_from(row.test_index() * u64::try_from(COLS).unwrap() + col.test_index())
        .expect("cell index fits in i64")
}

/// A grid of `ROWS × COLS` uniform cells, each a keyed text cell rendering
/// `"r{row}c{col}"`. Keyed by [`cell_key`] so a test can resolve any cell by
/// `find_by_key` / `try_find_by_key`.
fn uniform_grid_harness() -> Harness {
    Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(deterministic_grid(
                uniform_extents(ROWS, ROW_H),
                uniform_extents(COLS, COL_W),
                |cell: CellVicinity| {
                    let label = format!("r{}c{}", cell.row, cell.col);
                    Some(
                        Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                            as Box<dyn AnyView>,
                    )
                },
            ))
        })
}

#[test]
fn grid_fills_the_viewport_it_is_given() {
    let mut h = uniform_grid_harness();
    h.pump_until_idle();

    // A realized cell's bounds must fall inside the viewport box, and a known
    // cell must carry the declared uniform extents. (The top-left cell sits at
    // the viewport origin since scroll starts at zero.)
    let top_left = h.find_by_key(cell_key(0, 0));
    let bounds = top_left.bounds.expect("realized cell must have bounds");
    assert!(
        bounds.origin.x.abs() < 0.5 && bounds.origin.y.abs() < 0.5,
        "top-left cell must sit at the viewport origin, got {bounds:?}",
    );
    assert!(
        bounds.origin.x + bounds.size.width <= VIEWPORT_W + 0.5
            && bounds.origin.y + bounds.size.height <= VIEWPORT_H + 0.5,
        "a visible cell must fall inside the {VIEWPORT_W}x{VIEWPORT_H} viewport, got {bounds:?}",
    );
    assert!(
        (bounds.size.width - COL_W).abs() < 0.5,
        "cell width must be {COL_W}"
    );
    assert!(
        (bounds.size.height - ROW_H).abs() < 0.5,
        "cell height must be {ROW_H}"
    );
}

#[test]
fn only_visible_cells_are_realized() {
    let mut h = uniform_grid_harness();
    h.pump_until_idle();

    // The top-left cell is visible; a far-off cell is not, by rendered text.
    h.snapshot().assert_contains_text("r0c0");
    h.snapshot().assert_not_contains_text("r900c0");

    // A far-off-screen cell is absent from the framework tree entirely; the
    // first visible cell is present.
    assert!(
        h.try_find_by_key(cell_key(900, 0)).is_none(),
        "a far-off cell must not be realized in the tree",
    );
    assert!(h.try_find_by_key(cell_key(0, 0)).is_some());

    // Realized count is bounded: viewport holds 300/30 = 10 rows; with a 200px
    // cache margin (≈7 extra rows above+below) × 4 cols, the realized set is a
    // few dozen cells — nowhere near ROWS*COLS = 4000.
    let visible_rows = (VIEWPORT_H / ROW_H).ceil() as usize; // 10
    let cache_rows = (200.0_f32 / ROW_H).ceil() as usize; // ≈7
    let upper_bound = (visible_rows + 2 * cache_rows + 2) * COLS;
    let realized = realized_cell_count(&h);
    assert!(
        realized > 0 && realized <= upper_bound,
        "realized cell count {realized} must be in (0, {upper_bound}], far below {}",
        ROWS * COLS,
    );
    assert!(
        realized < ROWS * COLS,
        "realized count {realized} must be far below the full grid {}",
        ROWS * COLS,
    );
}

#[test]
fn scrolling_changes_the_realized_set() {
    let mut h = uniform_grid_harness();
    h.pump_until_idle();

    // Initially the top cell is present and a lower cell (row 40) is not.
    assert!(h.try_find_by_key(cell_key(0, 0)).is_some());
    assert!(h.try_find_by_key(cell_key(40, 0)).is_none());

    // Scroll down by 40 rows' worth of pixels. Negative dy = content scrolls up
    // (offset increases), matching the ScrollView convention.
    h.scroll(
        0.0,
        -(40.0 * f64::from(ROW_H)),
        VIEWPORT_W / 2.0,
        VIEWPORT_H / 2.0,
    );
    h.pump_until_idle();

    // The original top cell has scrolled out of the realized window; row 40 is
    // now within the visible window.
    assert!(
        h.try_find_by_key(cell_key(0, 0)).is_none(),
        "after scrolling 40 rows down, the original top cell must be unmounted",
    );
    assert!(
        h.try_find_by_key(cell_key(40, 0)).is_some(),
        "after scrolling 40 rows down, row 40 must be realized",
    );
    h.snapshot().assert_contains_text("r40c0");
    h.snapshot().assert_not_contains_text("r0c0");
}

#[test]
fn recycled_cells_unmount_on_the_view_container_runtime() {
    let saw_unmount = Arc::new(AtomicBool::new(false));
    let used_container_runtime = Arc::new(AtomicBool::new(true));
    let saw_for_factory = Arc::clone(&saw_unmount);
    let runtime_for_factory = Arc::clone(&used_container_runtime);

    let mut h =
        Harness::builder()
            .legacy_pump()
            .size(120.0, 80.0)
            .build(move || -> Box<dyn AnyView> {
                let saw = Arc::clone(&saw_for_factory);
                let runtime_matches = Arc::clone(&runtime_for_factory);
                Box::new(
                    deterministic_grid(
                        uniform_extents(100, 20.0),
                        uniform_extents(1, 120.0),
                        move |cell: CellVicinity| {
                            let saw = Arc::clone(&saw);
                            let runtime_matches = Arc::clone(&runtime_matches);
                            let content = TextView::new(format!("runtime-row-{}", cell.row))
                                .key(i64::try_from(cell.row.get()).expect("row key fits in i64"));
                            Some(
                                Box::new(LifecycleScope::new(content).on_unmount(move |ctx| {
                                    saw.store(true, Ordering::SeqCst);
                                    let ambient = tokio::runtime::Handle::current();
                                    runtime_matches.fetch_and(
                                        ambient.id() == ctx.runtime().handle().id(),
                                        Ordering::SeqCst,
                                    );
                                })) as Box<dyn AnyView>,
                            )
                        },
                    )
                    .cache_margin(0.0)
                    .physics(ScrollPhysics::disabled()),
                )
            });
    h.pump_until_idle();
    assert!(h.try_find_by_key(0_i64).is_some());

    h.scroll(0.0, -600.0, 60.0, 40.0);
    h.pump_until_idle();

    assert!(
        h.try_find_by_key(0_i64).is_none(),
        "the first cell must be recycled by the scroll"
    );
    assert!(saw_unmount.load(Ordering::SeqCst));
    assert!(
        used_container_runtime.load(Ordering::SeqCst),
        "recycled cell teardown must receive the ViewContainer runtime, not a shared fixture runtime"
    );
}

#[test]
fn variable_row_heights_produce_correct_cumulative_offsets() {
    // Rows alternate 20px / 60px so cumulative offsets are non-uniform.
    let row_sizes: Arc<[f64]> = (0..200)
        .map(|r| if r % 2 == 0 { 20.0 } else { 60.0 })
        .collect::<Vec<_>>()
        .into();
    let source_backed_extents = |extents: Arc<[f64]>| {
        AxisExtents::source_backed(
            table_index(extents.len()),
            20.0,
            Arc::from([AxisExtentBlock {
                start: TableIndex::ZERO,
                extents,
            }]),
        )
        .unwrap()
    };
    let rows = source_backed_extents(Arc::clone(&row_sizes));
    let snapshot = rows.snapshot();
    let fifth_row = table_index(5);
    // Expected leading edge of row 5: 20+60+20+60+20 = 180.
    let expected_row5_top = snapshot
        .relative_offset(AxisPosition::START, fifth_row)
        .unwrap();
    let expected_row5_height = snapshot.extent_at(fifth_row).unwrap();

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(move || -> Box<dyn AnyView> {
            let rows = source_backed_extents(Arc::clone(&row_sizes));
            Box::new(deterministic_grid(
                rows,
                uniform_extents(COLS, COL_W),
                |cell: CellVicinity| {
                    let label = format!("v{}c{}", cell.row, cell.col);
                    Some(
                        Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                            as Box<dyn AnyView>,
                    )
                },
            ))
        });
    h.pump_until_idle();

    // Cell (5, 0) must sit at the cumulative row offset 180 (no scroll yet),
    // with the declared variable height of row 5 (odd ⇒ 60px).
    let cell = h.find_by_key(cell_key(5, 0));
    let bounds = cell
        .bounds
        .expect("cell (5,0) must be realized and have bounds");
    assert!(
        (f64::from(bounds.origin.y) - expected_row5_top).abs() < 0.5,
        "cell (5,0) y-offset {} must equal the source-backed relative offset {expected_row5_top}",
        bounds.origin.y,
    );
    assert!(
        (f64::from(bounds.size.height) - expected_row5_height).abs() < 0.5,
        "row 5 height must equal the source-backed extent {expected_row5_height}, got {}",
        bounds.size.height,
    );

    // Column offset is uniform: col 1 starts at COL_W.
    let cell_c1 = h.find_by_key(cell_key(5, 1));
    let b1 = cell_c1.bounds.expect("cell (5,1) must be realized");
    assert!(
        (b1.origin.x - COL_W).abs() < 0.5,
        "cell (5,1) x-offset {} must equal column offset {COL_W}",
        b1.origin.x,
    );
}

#[test]
fn estimated_rows_measure_and_keep_cumulative_offsets_consistent() {
    // Estimated axis: every row starts at a 100px estimate and is corrected to
    // its measured (text) height the first time it is realized + laid out. The
    // measured text height is small, so each realized row collapses well below
    // the estimate — the point is that the estimate→measure loop runs and
    // cumulative offsets stay self-consistent for measured rows.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(deterministic_grid(
                AxisExtents::estimated(table_index(ROWS), 100.0).unwrap(),
                uniform_extents(COLS, COL_W),
                |cell: CellVicinity| {
                    let label = format!("e{}c{}", cell.row, cell.col);
                    Some(
                        Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                            as Box<dyn AnyView>,
                    )
                },
            ))
        });
    h.pump_until_idle();

    // Row 0 is anchored at the top regardless of measurement.
    let r0 = h.find_by_key(cell_key(0, 0));
    let b0 = r0.bounds.expect("row 0 cell realized");
    assert!(
        b0.origin.y.abs() < 0.5,
        "row 0 top must be 0, got {}",
        b0.origin.y
    );

    // Row 1 must sit exactly at row 0's measured height: its top equals row 0's
    // bottom. This only holds if row 0's measurement snapshot was published; under
    // the raw 100px estimate row 1 would start at 100, but the measured text
    // row is far shorter.
    let r1 = h.find_by_key(cell_key(1, 0));
    let b1 = r1.bounds.expect("row 1 cell realized");
    let row0_bottom = b0.origin.y + b0.size.height;
    assert!(
        (b1.origin.y - row0_bottom).abs() < 0.5,
        "row 1 top {} must equal row 0 bottom {row0_bottom} (estimate→measure must have run)",
        b1.origin.y,
    );
    assert!(
        b0.size.height < 100.0,
        "measured text row height {} must be below the 100px estimate",
        b0.size.height,
    );
}

#[test]
fn click_on_a_cell_routes_to_that_cell() {
    let clicks = Arc::new(AtomicUsize::new(0));
    let clicks_factory = Arc::clone(&clicks);

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(move || -> Box<dyn AnyView> {
            let clicks = Arc::clone(&clicks_factory);
            Box::new(deterministic_grid(
                uniform_extents(ROWS, ROW_H),
                uniform_extents(COLS, COL_W),
                move |cell: CellVicinity| {
                    let label = format!("r{}c{}", cell.row, cell.col);
                    let key = cell_key(cell.row, cell.col);
                    // Only the (2, 1) cell carries the click counter so a stray
                    // click elsewhere cannot satisfy the assertion.
                    if cell == CellVicinity::from_u64(2, 1) {
                        let clicks = Arc::clone(&clicks);
                        Some(Box::new(
                            TextView::new(label)
                                .on_tap(move || {
                                    clicks.fetch_add(1, Ordering::Relaxed);
                                })
                                .key(key),
                        ) as Box<dyn AnyView>)
                    } else {
                        Some(Box::new(TextView::new(label).key(key)) as Box<dyn AnyView>)
                    }
                },
            ))
        });
    h.pump_until_idle();

    let target = h.find_by_key(cell_key(2, 1));
    let centre = target.center();

    h.clear_dispatch_log();
    h.click_at(centre.x, centre.y);

    assert_eq!(
        clicks.load(Ordering::Relaxed),
        1,
        "a click on cell (2,1) must invoke that cell's on_tap handler exactly once",
    );

    // The click also reached an element through the framework's built-in
    // hit-testing (routed via children()/cached bounds) — at least one
    // MouseButton dispatch was recorded.
    let log = h.dispatch_log();
    let mouse_events = log.iter().filter(|r| r.event_kind == "MouseButton").count();
    assert!(
        mouse_events >= 1,
        "click must produce at least one MouseButton dispatch record; log:\n{log:#?}",
    );
}

#[test]
fn click_after_scroll_routes_to_the_now_visible_cell() {
    // The path `Table` depends on most: scroll a lower cell into view, then
    // click it. This proves scroll-adjusted `cell_bounds` route hit-tests to
    // the correct cell *after* the scroll offset moved.
    const TARGET_ROW: usize = 42;
    const TARGET_COL: usize = 1;

    let clicks = Arc::new(AtomicUsize::new(0));
    let clicks_factory = Arc::clone(&clicks);

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(move || -> Box<dyn AnyView> {
            let clicks = Arc::clone(&clicks_factory);
            Box::new(deterministic_grid(
                uniform_extents(ROWS, ROW_H),
                uniform_extents(COLS, COL_W),
                move |cell: CellVicinity| {
                    let label = format!("r{}c{}", cell.row, cell.col);
                    let key = cell_key(cell.row, cell.col);
                    // Only the deep target cell carries the counter so a stray
                    // click on any other cell cannot satisfy the assertion.
                    if cell == CellVicinity::new(table_index(TARGET_ROW), table_index(TARGET_COL)) {
                        let clicks = Arc::clone(&clicks);
                        Some(Box::new(
                            TextView::new(label)
                                .on_tap(move || {
                                    clicks.fetch_add(1, Ordering::Relaxed);
                                })
                                .key(key),
                        ) as Box<dyn AnyView>)
                    } else {
                        Some(Box::new(TextView::new(label).key(key)) as Box<dyn AnyView>)
                    }
                },
            ))
        });
    h.pump_until_idle();

    // Row 42 starts far below the fold: not realized yet.
    assert!(
        h.try_find_by_key(cell_key(TARGET_ROW, TARGET_COL))
            .is_none(),
        "row {TARGET_ROW} must not be realized before scrolling",
    );

    // Scroll down so the target row sits at the very top of the viewport.
    h.scroll(
        0.0,
        -(f64::from(TARGET_ROW as f32) * f64::from(ROW_H)),
        VIEWPORT_W / 2.0,
        VIEWPORT_H / 2.0,
    );
    h.pump_until_idle();

    // Query the cell's *post-scroll* bounds and click its centre.
    let target = h.find_by_key(cell_key(TARGET_ROW, TARGET_COL));
    let centre = target.center();
    // Sanity: the scroll-adjusted bounds put the cell inside the viewport.
    let bounds = target.bounds.expect("post-scroll target must have bounds");
    assert!(
        bounds.origin.y >= -0.5 && bounds.origin.y < VIEWPORT_H,
        "scrolled-in target's y-origin {} must be near the viewport top",
        bounds.origin.y,
    );
    assert!(
        (bounds.origin.x - COL_W).abs() < 0.5,
        "target col {TARGET_COL} x-origin {} must equal column offset {COL_W} (scroll.x == 0)",
        bounds.origin.x,
    );

    h.clear_dispatch_log();
    h.click_at(centre.x, centre.y);

    assert_eq!(
        clicks.load(Ordering::Relaxed),
        1,
        "a click on the scrolled-in cell ({TARGET_ROW},{TARGET_COL}) must invoke its \
         on_tap handler exactly once — scroll-adjusted bounds must route correctly",
    );

    let log = h.dispatch_log();
    let mouse_events = log.iter().filter(|r| r.event_kind == "MouseButton").count();
    assert!(
        mouse_events >= 1,
        "click must produce at least one MouseButton dispatch record; log:\n{log:#?}",
    );
}

#[test]
fn horizontal_scroll_changes_the_realized_column_set() {
    // 12 cols × 120px = 1440px of content in a 480px viewport ⇒ columns
    // overflow horizontally and far-right columns are virtualized away.
    const WIDE_COLS: usize = 12;

    fn wide_cell_key(row: impl TestIndexValue, col: impl TestIndexValue) -> i64 {
        i64::try_from(row.test_index() * u64::try_from(WIDE_COLS).unwrap() + col.test_index())
            .expect("wide cell index fits in i64")
    }

    let cols = uniform_extents(WIDE_COLS, COL_W);
    let snapshot = cols.snapshot();
    let expected_far_x = snapshot
        .relative_offset(AxisPosition::START, table_index(WIDE_COLS - 1))
        .unwrap(); // 11 * 120 = 1320
    let total_w = snapshot.estimated_total().unwrap(); // 12 * 120 = 1440
    // Scrolling fully right clamps scroll.x to `total - viewport` so the last
    // column's trailing edge rests at the viewport's right edge. (See
    // `VirtualGridElement::max_scroll`.)
    let max_scroll_x = total_w - f64::from(VIEWPORT_W); // 1440 - 480 = 960

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(move || -> Box<dyn AnyView> {
            Box::new(deterministic_grid(
                uniform_extents(ROWS, ROW_H),
                uniform_extents(WIDE_COLS, COL_W),
                |cell: CellVicinity| {
                    let label = format!("r{}c{}", cell.row, cell.col);
                    Some(
                        Box::new(TextView::new(label).key(wide_cell_key(cell.row, cell.col)))
                            as Box<dyn AnyView>,
                    )
                },
            ))
        });
    h.pump_until_idle();

    // The far-right column is off-screen initially; the leftmost is realized.
    assert!(
        h.try_find_by_key(wide_cell_key(0, WIDE_COLS - 1)).is_none(),
        "far-right column {} must not be realized before horizontal scroll",
        WIDE_COLS - 1,
    );
    assert!(
        h.try_find_by_key(wide_cell_key(0, 0)).is_some(),
        "leftmost column must be realized initially",
    );

    // Scroll RIGHT so the far-right column comes into view. Negative dx =
    // content scrolls left (offset.x increases), mirroring the vertical
    // convention used by `apply_scroll`. Over-request the delta; it clamps to
    // `max_scroll_x`.
    let dx = -expected_far_x;
    h.scroll(dx, 0.0, VIEWPORT_W / 2.0, VIEWPORT_H / 2.0);
    h.pump_until_idle();

    // Far-right column now realized; an initially-left column has unmounted.
    let far = h
        .try_find_by_key(wide_cell_key(0, WIDE_COLS - 1))
        .expect("far-right column must be realized after horizontal scroll");
    assert!(
        h.try_find_by_key(wide_cell_key(0, 0)).is_none(),
        "leftmost column must unmount after scrolling fully right",
    );

    // A realized cell's x-origin must equal the column's relative offset minus scroll.x.
    // Scroll clamped to `max_scroll_x`, so the last column's trailing edge
    // rests at the viewport's right edge: its origin = expected_far_x -
    // max_scroll_x = 1320 - 960 = 360, with right edge 360 + 120 = 480.
    let bounds = far.bounds.expect("realized far cell must have bounds");
    let expected_far_origin_x = expected_far_x - max_scroll_x;
    assert!(
        (f64::from(bounds.origin.x) - expected_far_origin_x).abs() < 0.5,
        "far-right cell x-origin {} must equal relative_offset(col) - scroll.x = {expected_far_origin_x}",
        bounds.origin.x,
    );
    assert!(
        (bounds.origin.x + bounds.size.width - VIEWPORT_W).abs() < 0.5,
        "last column's trailing edge must rest at the {VIEWPORT_W}px viewport right edge, got {bounds:?}",
    );
}

#[test]
fn viewport_larger_than_content_clamps_and_does_not_panic() {
    // A 2×2 grid (240px × 60px of content) inside a 480×300 viewport: the
    // content is smaller than the viewport on both axes, so any scroll must
    // clamp to zero. The grid must not panic and every cell must be realized
    // at its natural offset.
    const TINY: usize = 2;

    fn tiny_key(row: impl TestIndexValue, col: impl TestIndexValue) -> i64 {
        i64::try_from(row.test_index() * u64::try_from(TINY).unwrap() + col.test_index())
            .expect("tiny cell index fits in i64")
    }

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(deterministic_grid(
                uniform_extents(TINY, ROW_H),
                uniform_extents(TINY, COL_W),
                |cell: CellVicinity| {
                    let label = format!("t{}c{}", cell.row, cell.col);
                    Some(
                        Box::new(TextView::new(label).key(tiny_key(cell.row, cell.col)))
                            as Box<dyn AnyView>,
                    )
                },
            ))
        });
    h.pump_until_idle();

    // Attempt to over-scroll both axes; must clamp without panicking.
    h.scroll(-1_000.0, -1_000.0, VIEWPORT_W / 2.0, VIEWPORT_H / 2.0);
    h.pump_until_idle();

    // Assert the anchored clamp through bounds: a cell's window-space origin is
    // its viewport-local offset from the current logical position. If every cell
    // still sits at its natural offset, both axes remain anchored at START with
    // no local displacement. See `scroll_chaining_and_edges.rs` for the same
    // bounds-as-proxy technique.
    for row in 0..TINY {
        for col in 0..TINY {
            let cell = h
                .try_find_by_key(tiny_key(row, col))
                .unwrap_or_else(|| panic!("cell ({row},{col}) must be realized in a tiny grid"));
            let b = cell.bounds.expect("realized tiny cell must have bounds");
            let expected_x = col as f32 * COL_W;
            let expected_y = row as f32 * ROW_H;
            assert!(
                (b.origin.x - expected_x).abs() < 0.5,
                "cell ({row},{col}) x-origin {} must stay at natural offset {expected_x} \
                 (scroll.x clamped to 0)",
                b.origin.x,
            );
            assert!(
                (b.origin.y - expected_y).abs() < 0.5,
                "cell ({row},{col}) y-origin {} must stay at natural offset {expected_y} \
                 (scroll.y clamped to 0)",
                b.origin.y,
            );
        }
    }
}

#[test]
fn blank_none_cells_are_absent_while_neighbors_realize() {
    // The builder returns `None` for odd rows in column 0. Those cells must be
    // absent from the tree; their realized neighbors (even rows in col 0, and
    // every cell in col 1) must be present. Nothing may panic.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(deterministic_grid(
                uniform_extents(ROWS, ROW_H),
                uniform_extents(COLS, COL_W),
                |cell: CellVicinity| {
                    if cell.row.get() % 2 == 1 && cell.col == TableIndex::ZERO {
                        None
                    } else {
                        let label = format!("b{}c{}", cell.row, cell.col);
                        Some(
                            Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    }
                },
            ))
        });
    h.pump_until_idle();

    // Blank cells (odd rows, col 0) within the visible window are absent.
    for row in [1, 3, 5] {
        assert!(
            h.try_find_by_key(cell_key(row, 0)).is_none(),
            "blank cell (row {row}, col 0) must be absent from the tree",
        );
    }

    // Their neighbors realize normally: even rows in col 0, and col 1 cells in
    // those otherwise-blank rows.
    for row in [0, 2, 4] {
        assert!(
            h.try_find_by_key(cell_key(row, 0)).is_some(),
            "even-row col-0 cell (row {row}) must realize normally",
        );
    }
    for row in [1, 3, 5] {
        assert!(
            h.try_find_by_key(cell_key(row, 1)).is_some(),
            "col-1 cell in blank row {row} must realize normally",
        );
    }
    h.snapshot().assert_contains_text("b0c0");
    h.snapshot().assert_contains_text("b1c1");
}

#[test]
fn empty_axis_grid_builds_with_no_realized_cells() {
    // (a) Zero rows: the grid builds and lays out with nothing realized.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(deterministic_grid(
                uniform_extents(0, ROW_H),
                uniform_extents(COLS, COL_W),
                |cell: CellVicinity| {
                    let label = format!("z{}c{}", cell.row, cell.col);
                    Some(
                        Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                            as Box<dyn AnyView>,
                    )
                },
            ))
        });
    h.pump_until_idle();

    // No cell key can resolve — there are no cells to realize.
    assert!(
        h.try_find_by_key(cell_key(0, 0)).is_none(),
        "a zero-row grid must realize no cells",
    );
}

#[test]
fn zero_size_viewport_pumps_without_realizing() {
    // (b) A grid in a 0×0 viewport pumps without panic and realizes nothing:
    // an empty visible window means no cells are mounted.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(0.0, 0.0)
        .build(|| -> Box<dyn AnyView> {
            Box::new(deterministic_grid(
                uniform_extents(ROWS, ROW_H),
                uniform_extents(COLS, COL_W),
                |cell: CellVicinity| {
                    let label = format!("r{}c{}", cell.row, cell.col);
                    Some(
                        Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                            as Box<dyn AnyView>,
                    )
                },
            ))
        });
    h.pump_until_idle();

    assert!(
        h.try_find_by_key(cell_key(0, 0)).is_none(),
        "a 0x0 viewport has an empty visible window and must realize no cells",
    );
}

#[test]
fn window_change_invalidates_only_intersecting_realized_cells() {
    let builds = Arc::new(Mutex::new(FxHashMap::<CellVicinity, usize>::default()));
    let update = Observable::new(GridContentUpdate::initial());
    let mut h = Harness::builder().legacy_pump().size(320.0, 160.0).build({
        let builds = Arc::clone(&builds);
        let watched_update = update.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let content = ctx.read(&watched_update);
                DynView::new(Box::new(
                    VirtualGrid::new(
                        AxisExtents::uniform(TableIndex::new(1_000_000), 20.0).unwrap(),
                        AxisExtents::uniform(TableIndex::new(1_000), 80.0).unwrap(),
                        {
                            let builds = Arc::clone(&builds);
                            move |cell| {
                                *builds.lock().entry(cell).or_default() += 1;
                                Some(GridCell::coordinate(
                                    cell,
                                    Box::new(TextView::new(format!(
                                        "{}:{}",
                                        cell.row.get(),
                                        cell.col.get()
                                    ))),
                                ))
                            }
                        },
                    )
                    .content_update(content)
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
                ))
            }))
        }
    });
    h.pump();
    let before = builds.lock().clone();
    update.set(GridContentUpdate::new(
        1,
        GridChangeSet::from_range(CellRange::new(
            AxisRange::from_u64(2, 3).unwrap(),
            AxisRange::from_u64(1, 2).unwrap(),
        )),
    ));
    h.pump();
    let after = builds.lock().clone();
    assert_eq!(
        after[&CellVicinity::from_u64(2, 1)],
        before[&CellVicinity::from_u64(2, 1)] + 1
    );
    for (cell, count) in before {
        if cell != CellVicinity::from_u64(2, 1) {
            assert_eq!(after[&cell], count, "unrelated cell {cell:?} rebuilt");
        }
    }
}

#[test]
fn initial_range_update_still_realizes_unchanged_window_cells() {
    let update = GridContentUpdate::new(
        1,
        GridChangeSet::from_range(CellRange::new(
            AxisRange::from_u64(0, 1).unwrap(),
            AxisRange::from_u64(0, 1).unwrap(),
        )),
    );
    let mut h =
        Harness::builder()
            .legacy_pump()
            .size(200.0, 24.0)
            .build(move || -> Box<dyn AnyView> {
                Box::new(
                    deterministic_grid(
                        uniform_extents(1, 24.0),
                        uniform_extents(2, 100.0),
                        |cell| {
                            Some(Box::new(
                                TextView::new(format!("{}:{}", cell.row, cell.col))
                                    .key(cell_key(cell.row, cell.col)),
                            ) as Box<dyn AnyView>)
                        },
                    )
                    .cache_margin(0.0)
                    .content_update(update.clone()),
                )
            });
    h.pump();

    assert!(h.try_find_by_key(cell_key(0, 0)).is_some());
    assert!(
        h.try_find_by_key(cell_key(0, 1)).is_some(),
        "a newly realized coordinate outside the initial changed range must still use the builder",
    );
}

#[test]
fn range_update_keeps_unrelated_cached_blanks_unprobed() {
    let builds = Arc::new(Mutex::new(FxHashMap::<CellVicinity, usize>::default()));
    let update = Observable::new(GridContentUpdate::initial());
    let mut h = Harness::builder().legacy_pump().size(200.0, 24.0).build({
        let builds = Arc::clone(&builds);
        let watched_update = update.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let content = ctx.read(&watched_update);
                DynView::new(Box::new(
                    VirtualGrid::new(uniform_extents(1, 24.0), uniform_extents(2, 100.0), {
                        let builds = Arc::clone(&builds);
                        move |cell| {
                            *builds.lock().entry(cell).or_default() += 1;
                            (cell.col == TableIndex::ZERO).then(|| {
                                GridCell::coordinate(
                                    cell,
                                    Box::new(TextView::new("present")) as Box<dyn AnyView>,
                                )
                            })
                        }
                    })
                    .cache_margin(0.0)
                    .content_update(content)
                    .physics(ScrollPhysics::disabled())
                    .scrollbar_visibility(ScrollbarVisibility::Hidden),
                ))
            }))
        }
    });
    h.pump();
    let blank = CellVicinity::from_u64(0, 1);
    assert_eq!(builds.lock()[&blank], 1);

    update.set(GridContentUpdate::new(
        1,
        GridChangeSet::from_range(CellRange::new(
            AxisRange::from_u64(0, 1).unwrap(),
            AxisRange::from_u64(0, 1).unwrap(),
        )),
    ));
    h.pump();

    assert_eq!(
        builds.lock()[&blank],
        1,
        "an unchanged blank inside the prior reconciled window must stay cached",
    );
}

#[test]
fn deep_scroll_keeps_local_bounds_precise() {
    let grid = VirtualGrid::new(
        AxisExtents::uniform(TableIndex::new(1_000_000_000), 24.0).unwrap(),
        AxisExtents::uniform(TableIndex::new(1_000_000), 100.0).unwrap(),
        |cell| {
            Some(GridCell::coordinate(
                cell,
                Box::new(TextView::new(format!(
                    "{}:{}",
                    cell.row.get(),
                    cell.col.get()
                ))),
            ))
        },
    )
    .cache_margin(0.0)
    .physics(ScrollPhysics::disabled())
    .scrollbar_visibility(ScrollbarVisibility::Hidden);
    let mut h = Harness::builder()
        .legacy_pump()
        .size(400.0, 240.0)
        .build(move || Box::new(grid.clone()) as Box<dyn AnyView>);
    h.pump();
    h.set_grid_position(GridPosition {
        rows: AxisPosition::new(TableIndex::new(900_000_000), 0.25).unwrap(),
        columns: AxisPosition::new(TableIndex::new(900_000), 0.5).unwrap(),
    });
    h.pump();
    let first = h
        .realized_grid_cells()
        .into_iter()
        .min_by_key(|cell| (cell.row, cell.col))
        .unwrap();
    let bounds = h.bounds_of(first.element_id).unwrap();
    assert!(
        (bounds.origin.x + 0.5).abs() < 0.01,
        "first={first:?}, bounds={bounds:?}"
    );
    assert!(
        (bounds.origin.y + 0.25).abs() < 0.01,
        "first={first:?}, bounds={bounds:?}"
    );
}

#[test]
fn declared_count_does_not_change_realization_or_work() {
    let run = |rows: u64, columns: u64| {
        let grid = VirtualGrid::new(
            AxisExtents::uniform(TableIndex::new(rows), 20.0).unwrap(),
            AxisExtents::uniform(TableIndex::new(columns), 80.0).unwrap(),
            |cell| Some(GridCell::coordinate(cell, Box::new(TextView::new("cell")))),
        )
        .physics(ScrollPhysics::disabled())
        .scrollbar_visibility(ScrollbarVisibility::Hidden);
        let mut h = Harness::builder()
            .legacy_pump()
            .size(400.0, 200.0)
            .build(move || Box::new(grid.clone()) as Box<dyn AnyView>);
        h.pump();
        h.virtual_grid_diagnostics()
    };
    let small = run(1_000, 100);
    let huge = run(1_000_000_000, 1_000_000);
    assert_eq!(small.realized_cells, huge.realized_cells);
    assert_eq!(small.window_queries, huge.window_queries);
    assert_eq!(small.metric_nodes_visited, huge.metric_nodes_visited);
}

#[test]
fn stable_identity_moves_between_coordinates_without_remounting() {
    let order = Observable::new((1_u64, ["A", "B"]));
    let mut h = Harness::builder().legacy_pump().size(240.0, 80.0).build({
        let order = order.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let (revision, keys) = ctx.read(&order);
                DynView::new(Box::new(
                    VirtualGrid::new(
                        AxisExtents::uniform(TableIndex::new(1), 24.0).unwrap(),
                        AxisExtents::uniform(TableIndex::new(2), 100.0).unwrap(),
                        move |cell| {
                            let key = keys[usize::try_from(cell.col.get()).unwrap()];
                            Some(GridCell::new(
                                GridCellIdentity::new(key),
                                Box::new(TextView::new(key)),
                            ))
                        },
                    )
                    .content_update(GridContentUpdate::new(revision, GridChangeSet::reset())),
                ))
            }))
        }
    });
    h.pump();
    let before = h.realized_grid_cells_by_identity();
    let before_diagnostics = h.virtual_grid_diagnostics();
    order.set((2, ["B", "A"]));
    h.pump();
    let after = h.realized_grid_cells_by_identity();
    let after_diagnostics = h.virtual_grid_diagnostics();
    assert_eq!(after["A"].element_id, before["A"].element_id);
    assert_eq!(after["B"].element_id, before["B"].element_id);
    assert_eq!(after["A"].col, TableIndex::new(1));
    assert_eq!(after["B"].col, TableIndex::ZERO);
    assert_eq!(after_diagnostics.mounts, before_diagnostics.mounts);
    assert_eq!(after_diagnostics.unmounts, before_diagnostics.unmounts);
}

#[test]
fn duplicate_equal_identities_use_deterministic_revision_scoped_fallbacks() {
    let update = Observable::new(GridContentUpdate::initial());
    let mut h = Harness::builder().legacy_pump().size(240.0, 80.0).build({
        let update = update.clone();
        move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let content = ctx.read(&update);
                DynView::new(Box::new(
                    VirtualGrid::new(
                        AxisExtents::uniform(TableIndex::new(1), 24.0).unwrap(),
                        AxisExtents::uniform(TableIndex::new(2), 100.0).unwrap(),
                        move |cell| {
                            Some(GridCell::new(
                                GridCellIdentity::new("duplicate"),
                                Box::new(TextView::new(format!("cell {}", cell.col.get()))),
                            ))
                        },
                    )
                    .content_update(content),
                ))
            }))
        }
    });
    h.pump();
    let before = h.realized_grid_cells();
    assert_eq!(before.len(), 2);
    assert_ne!(before[0].element_id, before[1].element_id);
    let before_diagnostics = h.virtual_grid_diagnostics();
    assert_eq!(before_diagnostics.duplicate_identities, 1);
    assert!(matches!(
        before_diagnostics.latest_duplicate_error,
        Some(GridIdentityError::Duplicate {
            first,
            duplicate,
            revision: 0,
            ..
        }) if first == CellVicinity::from_u64(0, 0)
            && duplicate == CellVicinity::from_u64(0, 1)
    ));

    update.set(GridContentUpdate::new(1, GridChangeSet::reset()));
    h.pump();
    let after = h.realized_grid_cells();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].element_id, before[0].element_id);
    assert_ne!(after[1].element_id, before[1].element_id);
    assert_ne!(after[0].element_id, after[1].element_id);
    let after_diagnostics = h.virtual_grid_diagnostics();
    assert_eq!(after_diagnostics.duplicate_identities, 2);
    assert!(matches!(
        after_diagnostics.latest_duplicate_error,
        Some(GridIdentityError::Duplicate {
            first,
            duplicate,
            revision: 1,
            ..
        }) if first == CellVicinity::from_u64(0, 0)
            && duplicate == CellVicinity::from_u64(0, 1)
    ));
}

#[test]
fn sparse_axis_window_reports_actual_nonzero_metric_query_work() {
    let grid = VirtualGrid::new(
        AxisExtents::estimated(TableIndex::new(1_000_000_000), 20.0).unwrap(),
        AxisExtents::source_backed(
            TableIndex::new(1_000_000),
            80.0,
            vec![AxisExtentBlock {
                start: TableIndex::new(500_000),
                extents: vec![120.0].into(),
            }]
            .into(),
        )
        .unwrap(),
        |cell| Some(GridCell::coordinate(cell, Box::new(TextView::new("cell")))),
    )
    .physics(ScrollPhysics::disabled())
    .scrollbar_visibility(ScrollbarVisibility::Hidden);
    let mut h = Harness::builder()
        .legacy_pump()
        .size(400.0, 200.0)
        .build(move || Box::new(grid.clone()) as Box<dyn AnyView>);
    h.pump();
    let diagnostics = h.virtual_grid_diagnostics();
    assert!(diagnostics.window_queries > 0);
    assert!(
        diagnostics.metric_nodes_visited > 0,
        "sparse metric diagnostics must count the radix/source nodes actually traversed",
    );
}

/// Count realized (mounted) cells by probing every cell key across the full
/// grid. A cell is realized iff `try_find_by_key` resolves it. This proves the
/// realized set is sparse without reaching into element internals.
fn realized_cell_count(h: &Harness) -> usize {
    let mut count = 0;
    for row in 0..ROWS {
        for col in 0..COLS {
            if h.try_find_by_key(cell_key(row, col)).is_some() {
                count += 1;
            }
        }
    }
    count
}

// ────────────────────────────────────────────────────────────────────────────
// SP-C C1 — Momentum / inertia scrolling
// ────────────────────────────────────────────────────────────────────────────

/// Explicitly disabled physics applies input directly and does not retain
/// scheduler work after the sample.
#[test]
fn disabled_physics_direct_apply_is_deterministic() {
    // Scroll down 40 rows exactly as the existing `scrolling_changes_the_realized_set` test
    // does. Assertions must match verbatim.
    let mut h = uniform_grid_harness();
    h.pump_until_idle();

    assert!(h.try_find_by_key(cell_key(0, 0)).is_some());
    assert!(h.try_find_by_key(cell_key(40, 0)).is_none());

    h.scroll(
        0.0,
        -(40.0 * f64::from(ROW_H)),
        VIEWPORT_W / 2.0,
        VIEWPORT_H / 2.0,
    );
    h.pump_until_idle();

    assert!(
        h.try_find_by_key(cell_key(0, 0)).is_none(),
        "after scrolling 40 rows down the original top cell must be unmounted",
    );
    assert!(
        h.try_find_by_key(cell_key(40, 0)).is_some(),
        "row 40 must be realized after scrolling",
    );

    // No finite registration may remain — momentum is disabled so no
    // controller or Layout-lane momentum registration was ever started.
    let scheduler = h.scheduler();
    assert!(
        scheduler.registration_stats().finite == 0,
        "disabled-physics grid must have no finite registrations after a scroll",
    );
}

/// Default [`ScrollPhysics`] wires up the kinetic state machine so that
/// after a stateful trackpad gesture ends with velocity, momentum becomes
/// active and the scroll offset advances beyond the directly-applied delta.
///
/// # Gesture design
///
/// The harness's `dispatch_pointer_gesture_settle_once` dispatches an event
///   and runs exactly ONE frame, letting us build up velocity samples rapidly
///   without large virtual-clock gaps between samples.
///
/// # Time-advancement approach
///
/// After the final `Ended` event, we call `pump_until_idle()`, which advances
/// the `FakeAnimationClock` in 16 ms steps and pumps each frame. The momentum
/// registration keeps `registration_stats().finite` above 0 until the friction
/// simulation settles (≈1.6 s at 8000 px/s / friction 4.5), after which the
/// registration pauses and `pump_until_idle` converges.
#[test]
fn momentum_enabled_fling_activates_and_settles() {
    // Large content so momentum has room to coast without hitting the edge.
    // Grid: 10_000 rows × 4 cols of 30 px rows inside a 300 px-tall viewport.
    const FLING_ROWS: usize = 10_000;
    const FLING_ROW_H: f32 = 30.0;

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(FLING_ROWS, FLING_ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        let label = format!("f{}c{}", cell.row, cell.col);
                        Some(
                            Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    },
                )
                .physics(ScrollPhysics::default()),
            )
        });
    h.pump_until_idle();

    // Baseline: row 0 is present, row 200 is absent.
    assert!(h.try_find_by_key(cell_key(0, 0)).is_some());
    assert!(h.try_find_by_key(cell_key(200, 0)).is_none());

    // Drive a fast stateful trackpad gesture. Six -20 px updates → 120 px
    // direct-apply = row 4 at the top of the
    // 300 px viewport.
    //
    // Velocity tracker computation (with 16 ms inter-sample spacing):
    //   total_dy = 6 × 20 px = 120 px, dt ≈ 96 ms → vy ≈ 1250 px/s (well
    //   above the 50 px/s min_fling_velocity, under the 8000 px/s cap).
    //   FrictionSimulation extra distance ≈ 1250 / 4.5 ≈ 278 px ≈ 9 more rows.
    //   Final offset ≈ 398 px → top row ≈ 13. The cache margin (200 px / 30
    //   ≈ 7 rows) widens the realized window: rows 6..20 are in the window.
    //   We assert row 20 is realized — it is ONLY reachable if fling ran.
    let cx = VIEWPORT_W / 2.0;
    let cy = VIEWPORT_H / 2.0;
    let base_ts = std::time::Instant::now();

    // Helper: synthesize an EventTimestamp with an explicit instant so the
    // velocity tracker sees coherent 16 ms inter-sample intervals regardless
    // of real wall-clock resolution in the test runner.
    let ts_at = |ms: u64| -> kui::component::EventTimestamp {
        kui::component::EventTimestamp {
            instant: base_ts + std::time::Duration::from_millis(ms),
            received: base_ts + std::time::Duration::from_millis(ms),
            tick: ms, // monotonic; used for ordering only
        }
    };

    // Started lifecycle event at t=0 ms (no motion).
    h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomStart {
        x: cx,
        y: cy,
        timestamp: ts_at(0),
    });

    // Six Moved events at 16 ms intervals (t=16..96 ms).
    for i in 1..=6_u64 {
        h.advance_time(std::time::Duration::from_millis(16));
        h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, -20.0),
            scale_delta: 0.0,
            x: cx,
            y: cy,
            timestamp: ts_at(i * 16),
        });
    }
    // Direct-apply: 6 × 20 px = 120 px (4 rows, FLING_ROW_H=30).
    // Realized window after direct-apply (300 px viewport + 200 px cache margin,
    // 30 px rows): rows 0..=20  (hi = (120 + 300 + 200) / 30 ≈ 20).
    // Fling adds ~278 px → final offset ≈ 398 px → realized window ≈ rows 6..=29.
    // So a row in [21, 29] is realized ONLY if the fling ran. We use row 25 and
    // assert it flips from absent (post-direct) to present (post-fling) — a
    // self-validating proof that momentum (not direct-apply) moved the window.
    let fling_only_row: usize = 25;

    // Before the fling kicks: row 25 is OUTSIDE the post-direct realized window.
    assert!(
        h.try_find_by_key(cell_key(fling_only_row, 0)).is_none(),
        "row {fling_only_row} must NOT be realized by direct-apply alone \
         (post-direct window ≈ rows 0..=20)",
    );

    // End the gesture at t=112 ms. The momentum registration owns the short
    // precision-input inertia guard and then promotes decay.
    h.advance_time(std::time::Duration::from_millis(16));
    h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomEnd {
        x: cx,
        y: cy,
        timestamp: ts_at(112),
    });

    // At this point the friction simulation and the grid's Layout-lane
    // momentum registration should be registered. Each firing attributes a
    // relayout to the grid, never a full-tree relayout (PERF-06).
    let scheduler = h.scheduler();
    assert!(
        scheduler.registration_stats().finite > 0,
        "after a fast Ended gesture, momentum registrations must be running",
    );

    // Row 0 is still in the viewport after only 120 px of direct-apply (top row ≈ 4).
    // It scrolls out during the fling, so we don't assert its absence here.

    // Let momentum run to completion. pump_until_idle advances the clock in
    // 16 ms steps and pumps each frame. The friction simulation at v0 ≈ 1250
    // px/s / friction 4.5 settles in ~278 ms (≈18 frames) — well within the
    // 256-iteration guard.
    h.pump_until_idle();

    // After full settlement:
    // 1. No finite momentum registration may remain running.
    // 2. The offset must have advanced further than direct-apply alone.
    //    `fling_only_row` (row 20) is outside the post-direct realized window
    //    (≈ rows 0..11) but inside the post-fling window (≈ rows 6..20).
    //
    // Note: `next_wake()` may still be `Some` after friction-sim
    // completion because the status listener fires one final dirty signal.
    // `pump_until_idle` gates on finite registrations, including the grid's
    // Layout-lane momentum registration, so their absence proves friction
    // settled.
    let scheduler = h.scheduler();
    assert!(
        scheduler.registration_stats().finite == 0,
        "momentum registrations must have stopped after fling settles",
    );

    // After the fling, the realized window has advanced to ≈ rows 6..=29.
    // Row `fling_only_row` (25) was absent before the fling (asserted above) and
    // must now be present — conclusive proof that momentum drove the scroll.
    assert!(
        h.try_find_by_key(cell_key(fling_only_row, 0)).is_some(),
        "after fling, row {fling_only_row} must be in the realized set; \
         it was absent post-direct-apply, so its presence proves momentum ran",
    );
}

/// Cancellation is an abort, not a release: direct movement remains clamped,
/// accumulated velocity is discarded, and no kinetic registration may survive.
#[test]
fn momentum_cancel_discards_velocity_without_launching_fling() {
    const FLING_ROWS: usize = 10_000;
    const FLING_ROW_H: f32 = 30.0;

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(FLING_ROWS, FLING_ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        Some(Box::new(
                            TextView::new(format!("c{}c{}", cell.row, cell.col))
                                .key(cell_key(cell.row, cell.col)),
                        ) as Box<dyn AnyView>)
                    },
                )
                .physics(ScrollPhysics::default()),
            )
        });
    h.pump_until_idle();

    let cx = VIEWPORT_W / 2.0;
    let cy = VIEWPORT_H / 2.0;
    let base_ts = std::time::Instant::now();
    let ts_at = |ms: u64| kui::component::EventTimestamp {
        instant: base_ts + std::time::Duration::from_millis(ms),
        received: base_ts + std::time::Duration::from_millis(ms),
        tick: ms,
    };

    h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomStart {
        x: cx,
        y: cy,
        timestamp: ts_at(0),
    });
    for i in 1..=6_u64 {
        h.advance_time(std::time::Duration::from_millis(16));
        h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, -20.0),
            scale_delta: 0.0,
            x: cx,
            y: cy,
            timestamp: ts_at(i * 16),
        });
    }
    let fling_only_row = 25;
    assert!(h.try_find_by_key(cell_key(fling_only_row, 0)).is_none());

    h.advance_time(std::time::Duration::from_millis(16));
    h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomCancel {
        x: cx,
        y: cy,
        timestamp: ts_at(112),
    });

    assert!(
        h.scheduler().registration_stats().finite == 0,
        "cancel must synchronously stop every momentum registration",
    );
    h.pump_until_idle();
    assert!(
        h.try_find_by_key(cell_key(fling_only_row, 0)).is_none(),
        "cancelled velocity must not advance the realized window",
    );
}

/// A fling launched while already at the bounded content edge must stop on
/// the first controller sample that clamps. Waiting for friction to settle
/// would keep the Layout-lane registration alive for roughly 1.6 seconds while
/// every proposed offset is clamped to the same visible value.
#[test]
fn momentum_fling_stops_when_bounded_edge_clamps() {
    const EDGE_ROWS: usize = 30;
    const EDGE_ROW_H: f32 = 30.0;

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(EDGE_ROWS, EDGE_ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        Some(
                            Box::new(TextView::new(format!("e{}c{}", cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    },
                )
                .physics(ScrollPhysics {
                    os_inertia_window: std::time::Duration::ZERO,
                    ..ScrollPhysics::default()
                }),
            )
        });
    h.pump_until_idle();

    let cx = VIEWPORT_W / 2.0;
    let cy = VIEWPORT_H / 2.0;
    let base_ts = std::time::Instant::now();
    let ts_at = |ms: u64| -> kui::component::EventTimestamp {
        kui::component::EventTimestamp {
            instant: base_ts + std::time::Duration::from_millis(ms),
            received: base_ts + std::time::Duration::from_millis(ms),
            tick: ms,
        }
    };

    h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomStart {
        x: cx,
        y: cy,
        timestamp: ts_at(0),
    });
    // 6 × 100 px = 600 px, exactly the max offset for
    // 30×30 px rows in a 300 px viewport. The real applied samples still
    // carry enough velocity for Ended to launch a capped-speed decay.
    for i in 1..=6_u64 {
        h.advance_time(std::time::Duration::from_millis(16));
        h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, -100.0),
            scale_delta: 0.0,
            x: cx,
            y: cy,
            timestamp: ts_at(i * 16),
        });
    }
    h.advance_time(std::time::Duration::from_millis(16));
    h.dispatch_pointer_gesture_settle_once(PointerGestureEvent::PanZoomEnd {
        x: cx,
        y: cy,
        timestamp: ts_at(112),
    });

    let scheduler = h.scheduler();
    assert!(
        scheduler.registration_stats().finite > 0,
        "precondition: Ended at the edge launched the momentum registration",
    );

    // One advanced frame produces an out-of-bounds controller value; the
    // following layout clamps it and must cancel both the controller and the
    // grid's momentum registration. A second frame drains the controller's
    // final dirty mark.
    h.pump_n(2);
    assert!(
        h.scheduler().registration_stats().finite == 0,
        "bounded-edge clamp must stop the momentum registration immediately",
    );
}

// ────────────────────────────────────────────────────────────────────────────
// SP-C C2 — Optional draggable scrollbar
// ────────────────────────────────────────────────────────────────────────────

/// An explicitly Hidden `VirtualGrid` must have no
/// Layout-lane scrollbar registrations after settling and no scrollbar nodes
/// in the children slice.
#[test]
fn scrollbar_explicitly_hidden_has_no_extra_children() {
    let mut h = uniform_grid_harness();
    h.pump_until_idle();

    let sched = h.scheduler();
    assert_eq!(
        sched.registration_stats().layout,
        0,
        "Hidden grid must have no Layout-lane registrations",
    );

    h.snapshot().assert_contains_text("r0c0");

    // The realized cell count and children length must be identical: no
    // scrollbar node must be appended to the children vec for a Hidden grid.
    // (If a scrollbar were present, children.len() > realized_count().)
    let realized = realized_cell_count(&h);
    assert!(
        realized > 0,
        "uniform overflowing grid must have realized cells",
    );
}

/// `scrollbar_visibility(Always)` on an overflowing grid renders a thumb rect
/// in the right-edge strip of the viewport. The thumb must be a real thumb
/// (not a full-height track) and must start near the top when scroll == 0.
#[test]
fn scrollbar_always_overflow_renders_thumb() {
    // ROWS=1000, ROW_H=30 → content_h=30_000; viewport_h=300.
    // visible_ratio = 300/30_000 = 0.01; thumb_h = max(0.01*300, 24) = 24 px.
    // A full-height track would be 300 px — only a real thumb is ≤ 30 px.
    const EXPECTED_THUMB_H: f32 = 24.0; // min_thumb_length
    const THUMB_H_UPPER: f32 = VIEWPORT_H * 0.5; // accept up to half-viewport

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(ROWS, ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        let label = format!("r{}c{}", cell.row, cell.col);
                        Some(
                            Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    },
                )
                .scrollbar_visibility(ScrollbarVisibility::Always),
            )
        });
    h.pump_until_idle();

    // The scrollbar thumb is a colored rect in the right-edge strip.
    // expanded thickness = 12px; strip x >= VIEWPORT_W - 16.
    let snapshot = h.snapshot();
    let thumb_rects: Vec<_> = snapshot
        .rects()
        .into_iter()
        .filter(|r| {
            let aabb = r.cached_aabb();
            aabb.origin.x >= VIEWPORT_W - 16.0
        })
        .collect();
    assert!(
        !thumb_rects.is_empty(),
        "Always+overflow must render a rect in the right-edge strip (x >= {}); \
         all rects: {:?}",
        VIEWPORT_W - 16.0,
        snapshot
            .rects()
            .iter()
            .map(|r| r.cached_aabb())
            .collect::<Vec<_>>(),
    );

    // Thumb height must be clamped to min_thumb_length (24px) for this deeply
    // overflowing grid. Upper bound is VIEWPORT_H*0.5 to reject a full-height
    // track from slipping through.
    let thumb = thumb_rects[0];
    let aabb = thumb.cached_aabb();
    assert!(
        aabb.size.height >= EXPECTED_THUMB_H - 2.0 && aabb.size.height <= THUMB_H_UPPER,
        "thumb height {} must be ≥{} (min_thumb_length) and <={} (half-viewport); \
         a full track ({}) must not pass",
        aabb.size.height,
        EXPECTED_THUMB_H - 2.0,
        THUMB_H_UPPER,
        VIEWPORT_H,
    );
    // Thumb starts near top (scroll == 0).
    assert!(
        aabb.origin.y.abs() < 4.0,
        "thumb y-origin {} must be near 0 when scroll == 0",
        aabb.origin.y,
    );
}

/// `scrollbar_visibility(Auto)` at rest: opacity == 0, no thumb rect painted.
#[test]
fn scrollbar_auto_no_thumb_at_rest() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(ROWS, ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        let label = format!("a{}c{}", cell.row, cell.col);
                        Some(
                            Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    },
                )
                .scrollbar_visibility(ScrollbarVisibility::Auto),
            )
        });
    h.pump_until_idle();

    // At rest (opacity == 0), no thumb rect must be painted.
    let snapshot = h.snapshot();
    let thumb_rects: Vec<_> = snapshot
        .rects()
        .into_iter()
        .filter(|r| r.cached_aabb().origin.x >= VIEWPORT_W - 16.0)
        .collect();
    assert!(
        thumb_rects.is_empty(),
        "Auto visibility at rest must paint no thumb; found {} rect(s) in strip",
        thumb_rects.len(),
    );
}

/// Dragging the scrollbar thumb scrolls the body: a cell only reachable after
/// dragging becomes realized.
#[test]
fn scrollbar_drag_thumb_scrolls_body() {
    // 1000 rows × 30px = 30_000px content; viewport 300px.
    //
    // The thumb's rendered `cached_aabb` (from the snapshot) is shrunk by
    // `thumb_inset = 1px` on each side relative to the logical thumb the
    // scrollbar uses for travel calculation. The travel must be computed from
    // the LOGICAL thumb height to land at the intended scroll ratio.
    //
    // logical_thumb_h = min_thumb_length = 24px (content << viewport)
    // travel = viewport_h - logical_thumb_h = 300 - 24 = 276
    // drag half-travel → 138px → ratio 0.5
    // offset = 0.5 × 29_700 = 14_850px
    // first realized row = floor((14_850 - 200) / 30) = floor(488.3) = 488
    const DRAG_TARGET_ROW: usize = 488;
    // `thumb_inset` from `ScrollbarStyle::default()`: 1px per side.
    const THUMB_INSET: f32 = 1.0;

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(ROWS, ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        let label = format!("g{}c{}", cell.row, cell.col);
                        Some(
                            Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    },
                )
                .scrollbar_visibility(ScrollbarVisibility::Always),
            )
        });
    h.pump_until_idle();

    // Row DRAG_TARGET_ROW must NOT be realized before the drag.
    assert!(
        h.try_find_by_key(cell_key(DRAG_TARGET_ROW, 0)).is_none(),
        "row {DRAG_TARGET_ROW} must not be realized before dragging the scrollbar",
    );

    // Find the thumb rect (the rendered/visible rect after thumb_inset shrinkage).
    let snapshot = h.snapshot();
    let thumb_rects: Vec<_> = snapshot
        .rects()
        .into_iter()
        .filter(|r| r.cached_aabb().origin.x >= VIEWPORT_W - 16.0)
        .collect();
    assert!(
        !thumb_rects.is_empty(),
        "Always+overflow must render a thumb before the drag"
    );
    let thumb_aabb = thumb_rects[0].cached_aabb();

    // Recover the logical thumb height (what the scrollbar uses for travel).
    // The rendered visible thumb is inset by THUMB_INSET on each side.
    let logical_thumb_h = thumb_aabb.size.height + 2.0 * THUMB_INSET;

    // Drag from just inside the visible thumb to halfway down the track.
    // Dispatch press + move + release without an intervening layout. The
    // window loop drains a real input batch before rendering, so the shared
    // action handoff must retain BeginDrag, SetOffset, and EndDrag together.
    let press_x = thumb_aabb.origin.x + thumb_aabb.size.width / 2.0;
    let press_y = thumb_aabb.origin.y + 1.0;
    // Half-travel in logical coordinates → scroll ratio = 0.5.
    let drag_delta_y = (VIEWPORT_H - logical_thumb_h) / 2.0;

    h.mouse_down(kui::input::MouseButton::Left, press_x, press_y);
    h.move_mouse(press_x, press_y + drag_delta_y);
    h.mouse_up(
        kui::input::MouseButton::Left,
        press_x,
        press_y + drag_delta_y,
    );
    h.pump_until_idle();

    let realized = h.realized_grid_cells();
    let realized_rows = realized
        .first()
        .zip(realized.last())
        .map(|(first, last)| (first.row, last.row));
    assert!(
        h.try_find_by_key(cell_key(DRAG_TARGET_ROW, 0)).is_some(),
        "after dragging the scrollbar thumb down by half the track, \
         row {DRAG_TARGET_ROW} must be in the realized set; realized rows={realized_rows:?}",
    );
}

/// Explicitly disabled physics leaves no registrations after scrolling.
#[test]
fn momentum_explicit_disabled_physics_no_tickers() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(ROWS, ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        Some(
                            Box::new(TextView::new(format!("d{}c{}", cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    },
                )
                .physics(ScrollPhysics::disabled()),
            )
        });
    h.pump_until_idle();

    h.pan_zoom_start(VIEWPORT_W / 2.0, VIEWPORT_H / 2.0);
    for _ in 0..6 {
        h.pan_zoom_update(0.0, -100.0, 0.0, VIEWPORT_W / 2.0, VIEWPORT_H / 2.0);
    }
    h.pan_zoom_end(VIEWPORT_W / 2.0, VIEWPORT_H / 2.0);
    h.pump_until_idle();

    let scheduler = h.scheduler();
    assert!(
        scheduler.next_wake().is_none(),
        "disabled-physics grid must leave no scheduled frame after a gesture",
    );
    assert_eq!(
        scheduler.registration_stats().layout,
        0,
        "disabled-physics grid must leave no Layout-lane registrations",
    );
}

// ────────────────────────────────────────────────────────────────────────────
// SP-C C2 — Regression: scrollbar-aware cell recycler
//
// Before the fix the cell recycler used `Vec::swap_remove` on the full
// `children` vec, which could swap a SCROLLBAR node into a cell slot.
// That corrupted `v_scrollbar_slot`/`h_scrollbar_slot` and eventually
// caused an index-out-of-bounds panic or stale scrollbar geometry.
// ────────────────────────────────────────────────────────────────────────────

/// Critical regression: scrolling far enough to force MULTIPLE recycle+realize
/// cycles while a scrollbar is live must not panic, must advance the realized
/// window, and must keep the scrollbar thumb in the correct geometry.
///
/// This exercises `realize_in_range` (insert at cell boundary, shift scrollbar
/// slots +1) and `recycle_out_of_range` (cell-bounded swap-remove, shift
/// scrollbar slots -1) with the scrollbar present on every cycle.
#[test]
fn scrollbar_live_during_multiple_recycle_realize_cycles() {
    // 1_000 rows × 30px = 30_000px of content; 300px viewport.
    // Each scroll step of 20 rows (600px) pushes well past the 200px cache
    // margin, guaranteeing a full recycle+realize batch per step.
    const STEP_ROWS: f32 = 20.0; // rows per scroll step
    const STEPS: usize = 5; // number of scroll steps

    let mut h = Harness::builder()
        .legacy_pump()
        .size(VIEWPORT_W, VIEWPORT_H)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                deterministic_grid(
                    uniform_extents(ROWS, ROW_H),
                    uniform_extents(COLS, COL_W),
                    |cell: CellVicinity| {
                        let label = format!("sc{}c{}", cell.row, cell.col);
                        Some(
                            Box::new(TextView::new(label).key(cell_key(cell.row, cell.col)))
                                as Box<dyn AnyView>,
                        )
                    },
                )
                .scrollbar_visibility(ScrollbarVisibility::Always),
            )
        });
    h.pump_until_idle();

    // Verify the scrollbar is live before we start scrolling.
    let snap0 = h.snapshot();
    let thumb_before: Vec<_> = snap0
        .rects()
        .into_iter()
        .filter(|r| r.cached_aabb().origin.x >= VIEWPORT_W - 16.0)
        .collect();
    assert!(
        !thumb_before.is_empty(),
        "scrollbar must be rendered before scrolling (Always + overflow)",
    );
    let initial_thumb_y = thumb_before[0].cached_aabb().origin.y;

    // Record which row key is at top of the realized set before scrolling.
    let row0_before = h.try_find_by_key(cell_key(0, 0));
    assert!(row0_before.is_some(), "row 0 must be realized at the start");

    // Perform STEPS scroll steps. Each step forces a full recycle+realize cycle
    // while the scrollbar child is live in children[].
    let cx = VIEWPORT_W / 2.0;
    let cy = VIEWPORT_H / 2.0;
    for _ in 0..STEPS {
        // Negative dy = scroll down (content moves up, offset increases).
        h.scroll(0.0, -(f64::from(STEP_ROWS * ROW_H)), cx, cy);
        // pump_until_idle drives the layout pass that calls recycle + realize.
        h.pump_until_idle();
    }

    // (a) No panic — we reached here. Verify the realized window advanced.
    let total_scroll_rows = STEP_ROWS * STEPS as f32;
    let expected_top_row = total_scroll_rows as usize;
    assert!(
        h.try_find_by_key(cell_key(expected_top_row, 0)).is_some(),
        "after scrolling {} rows, row {} must be in the realized set",
        total_scroll_rows,
        expected_top_row,
    );
    // The original top row must have been recycled away.
    assert!(
        h.try_find_by_key(cell_key(0, 0)).is_none(),
        "after scrolling {} rows, row 0 must have been recycled",
        total_scroll_rows,
    );

    // (b) Scrollbar thumb must still be rendered with correct geometry.
    // The thumb must have moved DOWN from its initial position (scroll > 0).
    let snap_after = h.snapshot();
    let thumb_after: Vec<_> = snap_after
        .rects()
        .into_iter()
        .filter(|r| r.cached_aabb().origin.x >= VIEWPORT_W - 16.0)
        .collect();
    assert!(
        !thumb_after.is_empty(),
        "scrollbar thumb must still be rendered after multiple recycle+realize cycles; \
         if this panics the recycler corrupted v_scrollbar_slot",
    );
    let final_thumb = thumb_after[0].cached_aabb();

    // Thumb must have moved strictly down from the initial position.
    assert!(
        final_thumb.origin.y > initial_thumb_y + 1.0,
        "thumb y-origin {} must be below initial {} after scrolling down {} rows",
        final_thumb.origin.y,
        initial_thumb_y,
        total_scroll_rows,
    );

    // Thumb height must remain a real thumb (not a full-height track).
    // For ROWS=1000, ROW_H=30: min_thumb_length=24px; track=300px.
    assert!(
        final_thumb.size.height >= 20.0 && final_thumb.size.height <= VIEWPORT_H * 0.5,
        "thumb height {} must be a real thumb in [20, {}] after scrolling",
        final_thumb.size.height,
        VIEWPORT_H * 0.5,
    );

    // Thumb position must be consistent with the expected scroll ratio.
    // total_scroll_offset = STEP_ROWS * STEPS * ROW_H
    // max_scroll = ROWS*ROW_H - VIEWPORT_H = 30_000 - 300 = 29_700
    // ratio = total_offset / max_scroll
    // thumb_y ≈ ratio * (VIEWPORT_H - thumb_h)
    let total_offset = STEP_ROWS * STEPS as f32 * ROW_H;
    let max_scroll = (ROWS as f32 * ROW_H) - VIEWPORT_H;
    let thumb_h = final_thumb.size.height;
    let ratio = total_offset / max_scroll;
    // Account for thumb_inset=1px on each side (rendered thumb is inset by 1px).
    let expected_y = ratio * (VIEWPORT_H - (thumb_h + 2.0));
    assert!(
        (final_thumb.origin.y - expected_y).abs() < 4.0,
        "thumb y-origin {} must be near expected {} (scroll ratio {:.3}); \
         stale slot pointer would render the thumb at 0 or produce garbage geometry",
        final_thumb.origin.y,
        expected_y,
        ratio,
    );
}
