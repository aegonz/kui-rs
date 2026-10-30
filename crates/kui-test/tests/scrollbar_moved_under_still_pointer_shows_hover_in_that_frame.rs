//! A scrollbar that an edit moves under a still pointer draws its hover in
//! the frame that moves it (found by the KUI v2 A5 incremental-against-fresh
//! oracle).
//!
//! Hiding the details panel widens the watchlist, so its scrollbar moves
//! under a pointer resting where the panel was. The post-layout hover
//! refresh hovers the scrollbar in the frame that moved it, and the
//! scrollbar's `PointerEntered` asks for its scroll view's relayout. The
//! same `layout()` call runs that relayout before the frame renders, and the
//! hovered bar snaps opaque, wide and lit rather than easing in, so the frame
//! matches a fresh build with the pointer there. The hover's input-to-screen
//! latency is the frame that caused it, not one frame or a fade more.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{FreshFrames, Incremental, Model, Op, Rng, diff_frames};

#[test]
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
