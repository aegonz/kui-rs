//! An edit that moves a different `Button` under a still pointer leaves no
//! work behind the frame that applies it (found by the KUI v2 A5
//! incremental-against-fresh oracle).
//!
//! The frame that applies the edit lays the rows out again, and the
//! post-layout hover refresh hovers the button now under the pointer. The
//! button's hover binding write marks it rebuild-dirty; the same `layout()`
//! call rebuilds that mark before the frame renders, so the frame shows the
//! hover and asks for no next frame. Were the mark left for the next frame,
//! that frame would draw the same frame again: an idle window would render
//! one frame for nothing.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{Incremental, Model, Op, Rng};

#[test]
fn insert_that_moves_a_button_under_the_pointer_leaves_no_work() {
    let model = Model::initial(&mut Rng::new(1));
    let mut incremental = Incremental::new(model, &[false]);
    // The fourth row's "Buy" button spans (506, 176)-(566, 212) in the
    // initial layout: rest the pointer on it.
    incremental.apply(&Op::Pointer { x: 536.0, y: 194.0 });
    // A row inserted above moves the third row's button under the pointer.
    incremental.apply(&Op::Insert {
        at: 0,
        id: 13,
        label: "NEW13".to_owned(),
        cents: 1_000,
    });

    let first = incremental.sides[0]
        .first
        .as_ref()
        .expect("an insert is a one-frame operation");
    assert!(
        first.hover_moved,
        "precondition: the insert must move a different button under the pointer"
    );
    assert!(
        first.left_work.is_none(),
        "the frame that applied the insert left work ({:?}); the next frame drew the same \
         frame again: {:?}",
        first.left_work,
        first.next_frame_same,
    );
}
