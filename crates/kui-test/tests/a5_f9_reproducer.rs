//! F-9, found by the A5 oracle: a layout-cache hit on the owner's spare
//! entry returns the right size for a subtree that its last real layout
//! placed under other constraints.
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
//! re-layout repairs the placement, so only the frame comparison with the
//! checks off sees this. Other sequences reach it too (seed 46 of the
//! default mix: two resizes, then an insert, leave the sidebar's column at
//! its intrinsic size). Recorded in
//! `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md` and as F-9 in the
//! v2 follow-ups. The default oracle runs leave sidebar-width changes out
//! (`KUI_A5_SIDEBAR=1` puts them back); this test fails until F-9 is fixed.

mod a5_support;

use a5_support::{
    Incremental, Model, Op, Rng, canonical_frame, diff_frames, fresh_frame, scroll_offset,
};

/// The oracle's model after one sidebar-width change, from seed 2 (the seed
/// that found it: step 4 of `KUI_A5_SEED=2 KUI_A5_SIDEBAR=1`, minimised to
/// the one operation).
fn widened_sidebar() -> Incremental {
    let model = Model::initial(&mut Rng::new(2));
    let mut incremental = Incremental::new(model);
    incremental.apply(&Op::SidebarWidth(189.0));
    incremental
}

#[test]
#[ignore = "F-9: a layout-cache hit on the spare entry keeps a placement laid out under other constraints"]
fn f9_rows_fill_the_watchlist_after_a_sidebar_width_change() {
    let mut incremental = widened_sidebar();
    let actual = canonical_frame(&mut incremental.harness);
    let scroll = scroll_offset(&mut incremental.harness);
    let expected = fresh_frame(&incremental.model, scroll, incremental.pointer);
    if let Some(diff) = diff_frames(&actual, &expected) {
        panic!(
            "F-9: the frame after a sidebar-width change differs from a fresh build:\n{}",
            diff.summary
        );
    }
}
