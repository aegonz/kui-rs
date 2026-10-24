//! A theme switch leaves a frame that draws nothing new (found by the KUI
//! v2 A5 incremental-against-fresh oracle).
//!
//! `ThemeController::set_mode` asks for a `Rebuild` frame. In that frame
//! `ViewContainer::rebuild` calls `sync_theme_controller`, which installs
//! the theme and calls `request_full_tree_reconcile`, and that asks for a
//! `Rebuild` frame again (`request_redraw`). The request arrives after the
//! frame fired its lanes, so it stays pending for the next slot: the theme
//! is fully applied in the first frame, and a window renders one more frame
//! that rebuilds nothing and draws the same frame again. Every theme switch
//! made through the controller costs an idle window one wasted frame
//! (inferred from the code: `ViewContainer::set_system_color_scheme` syncs
//! outside a frame, so its request is the frame that applies it, not an
//! extra one).
//!
//! The oracle tolerates this when the next frame is the same, counts it and
//! logs each case. This test fails until the theme sync stops asking for a
//! frame from inside the frame that applies it.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{Incremental, Model, Op, Rng};

#[test]
#[ignore = "wasted frame: the frame that applies a theme switch asks for another frame that draws the same"]
fn theme_switch_is_final_in_the_frame_that_applies_it() {
    let model = Model::initial(&mut Rng::new(1));
    let mut incremental = Incremental::new(model, &[false]);
    incremental.apply(&Op::Theme { dark: false });

    let first = incremental.sides[0]
        .first
        .as_ref()
        .expect("a theme switch is a one-frame operation");
    assert!(
        first.left_work.is_none(),
        "the frame that applied the theme switch left work ({:?}); the next frame drew the \
         same frame again: {:?}",
        first.left_work,
        first.next_frame_same,
    );
}
