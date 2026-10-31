//! A theme switch leaves no frame behind (found by the KUI v2 A5
//! incremental-against-fresh oracle).
//!
//! `ThemeController::set_mode` asks for a `Rebuild` frame. In that frame
//! `ViewContainer::rebuild` calls `sync_theme_controller`, which installs
//! the theme and marks the whole tree for the reconcile that same rebuild
//! runs. The sync used to ask for a `Rebuild` frame again as well
//! (`request_full_tree_reconcile`, then `request_redraw`); the request
//! arrived after the frame fired its lanes, so it stayed pending for the
//! next slot, and a window rendered one more frame that rebuilt nothing and
//! drew the same frame again. The sync now only marks the reconcile; the
//! controller's change already asked every attached window for the frame,
//! also when it arrives outside a frame
//! (`ViewContainer::set_system_color_scheme`).
//!
//! This test switches the seed-1 screen to light and checks that the frame
//! that applies the switch leaves no work for a next frame. The oracle
//! checks the same for every theme switch of its mix.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{Incremental, Model, Op, Rng};

#[test]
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
