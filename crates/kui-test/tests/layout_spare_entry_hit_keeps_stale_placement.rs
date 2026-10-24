//! A layout-cache hit on the owner's spare entry keeps a placement laid out
//! under other constraints (F-9, found by the KUI v2 A5 incremental-against-
//! fresh oracle): the hit returns the right size for a subtree that its last
//! real layout placed under other constraints.
//!
//! `LayoutOwner` keeps two (constraints → size) entries per node so a
//! two-pass container's measure and final proposals both hit (audit H4).
//! A hit skips the child's `layout`, and the placement that layout leaves
//! (child bounds, a scroll view's content size) is what renders. The
//! watchlist's scope sees three proposals when the sidebar width changes:
//! the row stack's measure (unbounded width), the new width, and the old
//! width still cached. The frame lays the middle row out twice (measure,
//! then final height) and the row stack lays the watchlist out twice in each
//! (measure, then the new width), so the scope gets: measure, a hit; new
//! width, a miss that evicts the measure entry; measure, a miss and now the
//! last real layout; new width, a hit on the spare entry. The rows stay laid
//! out at their intrinsic width inside a wider scroll view.
//!
//! The recompute-on-hit check compares sizes, which are right, and its
//! re-layout repairs the placement, so only the frame comparison of the
//! plain harness (checks off) sees this. Other sequences reach it too (seed 46 of the
//! default mix: two resizes, then an insert, leave the sidebar's column at
//! its intrinsic size). Recorded in
//! `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md` and as F-9 in the
//! v2 follow-ups. The default oracle runs leave sidebar-width changes out
//! (`KUI_A5_SIDEBAR=1` puts them back); this test fails until F-9 is fixed.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{FreshFrames, Incremental, Model, Op, Rng};

/// The oracle's model after one sidebar-width change, from seed 2 (the seed
/// that found it: step 4 of `KUI_A5_SEED=2 KUI_A5_SIDEBAR=1`, minimised to
/// the one operation), on a plain harness.
fn widened_sidebar() -> Incremental {
    let model = Model::initial(&mut Rng::new(2));
    let mut incremental = Incremental::new(model, &[false]);
    incremental.apply(&Op::SidebarWidth(189.0));
    incremental
}

#[test]
#[ignore = "F-9: a layout-cache hit on the spare entry keeps a placement laid out under other constraints"]
fn rows_fill_the_watchlist_after_a_sidebar_width_change() {
    let mut incremental = widened_sidebar();
    if let Some(problems) = incremental.mismatch(0, &mut FreshFrames::new()) {
        panic!("F-9: after a sidebar-width change:\n{problems}");
    }
}
