//! A scrollbar that an edit moves under a still pointer draws its hover one
//! frame late (found by the KUI v2 A5 incremental-against-fresh oracle).
//!
//! Hiding the details panel widens the watchlist, so its scrollbar moves
//! under a pointer resting where the panel was. The post-layout hover
//! refresh hovers the scrollbar in the frame that moved it, but the
//! scrollbar's `PointerEntered` asks for its scroll view's relayout through
//! a scheduler lane rather than a dirty flag, so the expanded, lit track
//! and thumb a fresh build draws under that pointer appear only from a later
//! frame. The input-to-screen latency of the hover is one frame more than
//! the frame that caused it.
//!
//! The oracle tolerates this (a hover change may show late inside the hover
//! rects), counts it and logs each case ("the hover reaction came a frame
//! late"). This test fails until the scrollbar shows its hover in the frame
//! that hovers it.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{FreshFrames, Incremental, Model, Op, Rng, diff_frames};

#[test]
#[ignore = "late hover: a scrollbar moved under a still pointer shows its hover a frame after the frame that moved it"]
fn hiding_the_details_panel_under_the_pointer_shows_the_scrollbar_hovered_at_once() {
    let model = Model::initial(&mut Rng::new(1));
    let mut incremental = Incremental::new(model, &[false]);
    // Over the details panel, where the scrollbar lands once it hides.
    incremental.apply(&Op::Pointer { x: 714.0, y: 200.0 });
    incremental.apply(&Op::Details { show: false });

    let scroll = incremental.sides[0].scroll_offset();
    let pointer = incremental.pointer;
    let model = incremental.model.clone();
    let mut fresh = FreshFrames::new();
    let expected = fresh.get(&model, scroll, pointer);
    let first = incremental.sides[0]
        .first
        .as_ref()
        .expect("show/hide is a one-frame operation");
    assert!(
        first.hover_moved,
        "precondition: hiding the panel must move the scrollbar under the pointer"
    );
    if let Some(diff) = diff_frames(&first.frame, expected) {
        panic!(
            "the frame that moved the scrollbar under the pointer differs from a fresh build \
             with the pointer there:\n{}",
            diff.summary
        );
    }
}
