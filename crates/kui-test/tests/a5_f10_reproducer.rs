//! F-10, found by the A5 oracle: a scroll view keeps its scrollbar's hover
//! state after the scrollbar is removed while hovered.
//!
//! The scrollbar sets `hover_axis` in the scroll view's shared state on a
//! pointer move or enter, and only its own `MouseLeft` clears it. When the
//! content stops overflowing under a hovered scrollbar, layout removes the
//! scrollbar child (`reconcile_scrollbar_children` → `remove_scrollbar_at`)
//! and nothing clears `hover_axis`; the hover router has no element left to
//! send `MouseLeft` to. When the content overflows again the new scrollbar
//! reads the stale flag: it draws expanded, with its track, and the idle
//! fade never starts, wherever the pointer is.
//!
//! Recorded in `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md` and
//! as F-10 in the v2 follow-ups. Found as step 12 of
//! `KUI_A5_SEED=27 KUI_A5_SIDEBAR=1`, minimised here to six operations. This
//! test fails until F-10 is fixed.

mod a5_support;

use a5_support::{
    Incremental, Model, Op, Rng, canonical_frame, diff_frames, fresh_frame, scroll_offset,
};

#[test]
#[ignore = "F-10: a scrollbar removed while hovered leaves hover_axis set for the next one"]
fn f10_scrollbar_returns_unhovered_after_overflow_ends_under_the_pointer() {
    let model = Model::initial(&mut Rng::new(1));
    let mut incremental = Incremental::new(model);
    // Twelve rows overflow the 412 px list: point at its scrollbar.
    incremental.apply(&Op::Pointer { x: 564.0, y: 200.0 });
    // Nine rows fit, so the scrollbar is removed under the pointer.
    for _ in 0..3 {
        incremental.apply(&Op::Remove { at: 0 });
    }
    incremental.apply(&Op::Pointer { x: 300.0, y: 100.0 });
    // Overflow again: a new scrollbar, with the pointer far from it.
    incremental.apply(&Op::Insert {
        at: 0,
        id: 13,
        label: "NEW13".to_owned(),
        cents: 1_000,
    });

    let actual = canonical_frame(&mut incremental.harness);
    let scroll = scroll_offset(&mut incremental.harness);
    let expected = fresh_frame(&incremental.model, scroll, incremental.pointer);
    if let Some(diff) = diff_frames(&actual, &expected) {
        panic!(
            "F-10: the returned scrollbar differs from a fresh build:\n{}",
            diff.summary
        );
    }
}
