//! Design 1.5 §9 test 15: a thumb drag down a fed table's 100,000 rows,
//! through rows never shown, allocates nothing once warm; nor does a fling,
//! a tick frame's apply or a re-sort's, a pinned table's sideways wheel,
//! thumb drag or crossing pair (whole to split and back), or a filter's
//! apply under a totals row. Its own test binary, one test: the counting
//! allocator counts every thread.

use std::sync::Arc;

use kui_counters::alloc::{Counting, Snapshot};
use kui_table::ab::{
    CrossingLoad, Drag, DragLoad, FlingLoad, PinnedDragLoad, PinnedScrollLoad, ResortLoad,
    TicksLoad, TotalsFilterLoad,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Warm `step`'s buffers with 8 steps, then assert `steps` more allocate
/// nothing.
fn allocates_nothing(what: &str, steps: u32, mut step: impl FnMut() -> u64) {
    for _ in 0..8 {
        let _ = step();
    }
    let start = Snapshot::now();
    for _ in 0..steps {
        let _ = step();
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        counts.allocs, 0,
        "{what} allocates nothing: {} allocations, {} bytes",
        counts.allocs, counts.alloc_bytes
    );
}

#[test]
fn fed_frames_allocate_nothing() {
    let theme = &kui_theme_rubber::THEME;
    let fonts = || {
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        ))
    };
    let mut cold = DragLoad::new(theme, fonts(), 100_000, Drag::Cold);
    allocates_nothing("a cold drag", 200, || cold.step());
    let mut fling = FlingLoad::new(theme, fonts());
    allocates_nothing("a fling", 200, || fling.step());
    let mut ticks = TicksLoad::new(theme, fonts());
    allocates_nothing("a tick frame", 50, || ticks.step());
    let mut resort = ResortLoad::new(theme, fonts());
    allocates_nothing("a re-sort's apply", 20, || resort.step());
    let mut sideways = PinnedScrollLoad::new(theme, fonts());
    allocates_nothing("a sideways wheel", 50, || sideways.step());
    let mut pinned = PinnedDragLoad::new(theme, fonts());
    allocates_nothing("a pinned thumb drag", 100, || pinned.step());
    let mut filter = TotalsFilterLoad::new(theme, fonts());
    allocates_nothing("a filter's apply", 20, || filter.step());
    let mut crossing = CrossingLoad::new(theme, fonts());
    allocates_nothing("a crossing pair", 20, || crossing.step());
}
