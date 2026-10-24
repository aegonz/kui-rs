//! An edit that moves a different `Button` under a still pointer leaves a
//! frame that draws nothing new (found by the KUI v2 A5 incremental-against-
//! fresh oracle).
//!
//! The frame that applies the edit lays the rows out again, and the
//! post-layout hover refresh hovers the button now under the pointer. The
//! button paints its hover in that frame, from its hover binding, but the
//! binding write marks the button rebuild-dirty, so the frame leaves a
//! rebuild behind. The next frame rebuilds and draws the same frame again:
//! an idle window renders one frame for nothing.
//!
//! The oracle tolerates this (a hover change may leave work), counts it and
//! logs each case ("left work whose next frame drew the same frame again;
//! hover moved under the still pointer"). This test fails until the hover
//! write stops leaving work behind a frame that already shows it.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{Incremental, Model, Op, Rng};

#[test]
#[ignore = "wasted frame: a hover change under a still pointer leaves a rebuild whose frame draws nothing new"]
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
