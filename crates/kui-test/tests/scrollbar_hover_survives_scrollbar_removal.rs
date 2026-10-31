//! A scroll view must drop its scrollbar's hover state when the scrollbar is
//! removed while hovered (found by the incremental-against-fresh oracle,
//! `incremental_frame_matches_fresh_build.rs`).
//!
//! The scrollbar sets `hover_axis` in the scroll view's shared state on a
//! pointer move or enter, and its own `MouseLeft` clears it. When the content
//! stops overflowing under a hovered scrollbar, layout removes the scrollbar
//! child (`reconcile_scrollbar_children` → `remove_scrollbar_at`), and the
//! hover router has no element left to send `MouseLeft` to, so the removal
//! itself has to clear the hover. If it does not, the new scrollbar that
//! appears when the content overflows again reads the stale flag: it draws
//! expanded, with its track, and the idle fade never starts, wherever the
//! pointer is.
//!
//! Recorded in `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md`.
//! Found as step 12 of `KUI_A5_SEED=27 KUI_A5_SIDEBAR=1`, minimised here to
//! six operations. The second test removes the bar while its thumb is held:
//! the host ends that drag, and the bar that comes back must again match a
//! fresh build.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{FreshFrames, Incremental, Model, Op, Rng};
use kui::component::InputEvent;
use kui::input::{Modifiers, MouseButton};

/// Press or release the left button at `(x, y)` on the only side, stamped
/// with the loop clock's reading as a window stamps input, then settle with
/// every frame through the oracle's pump.
fn left_button(incremental: &mut Incremental, pressed: bool, x: f32, y: f32) {
    let side = &mut incremental.sides[0];
    let timestamp = side.driven.harness.next_timestamp();
    let _ = side
        .driven
        .harness
        .dispatch_unpumped(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            x,
            y,
            modifiers: Modifiers::default(),
            timestamp,
        });
    side.driven.settle();
}

fn dragging(incremental: &mut Incremental) -> bool {
    incremental.sides[0]
        .driven
        .harness
        .container_mut()
        .interaction_state()
        .current_session()
        .is_some()
}

#[test]
fn scrollbar_returns_unhovered_after_overflow_ends_under_the_pointer() {
    let model = Model::initial(&mut Rng::new(1));
    let mut incremental = Incremental::new(model, &[false]);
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

    if let Some(problems) = incremental.mismatch(0, &mut FreshFrames::new()) {
        panic!("the returned scrollbar differs from a fresh build:\n{problems}");
    }
}

#[test]
fn scrollbar_returns_unlit_after_overflow_ends_under_a_held_thumb() {
    let model = Model::initial(&mut Rng::new(1));
    let mut incremental = Incremental::new(model, &[false]);
    // Twelve rows overflow the 412 px list, and at offset 0 the thumb covers
    // the top of the track: point at it and press.
    incremental.apply(&Op::Pointer { x: 564.0, y: 200.0 });
    left_button(&mut incremental, true, 564.0, 200.0);
    assert!(
        dragging(&mut incremental),
        "precondition: the press must start a thumb drag"
    );
    // Nine rows fit, so the bar is removed under the held thumb, and the host
    // ends the drag whose bar is gone.
    for _ in 0..3 {
        incremental.apply(&Op::Remove { at: 0 });
    }
    assert!(
        !dragging(&mut incremental),
        "the host must end a drag whose scrollbar is gone"
    );
    left_button(&mut incremental, false, 564.0, 200.0);
    incremental.apply(&Op::Pointer { x: 300.0, y: 100.0 });
    // Overflow again: a new scrollbar, with the pointer far from it.
    incremental.apply(&Op::Insert {
        at: 0,
        id: 13,
        label: "NEW13".to_owned(),
        cents: 1_000,
    });

    if let Some(problems) = incremental.mismatch(0, &mut FreshFrames::new()) {
        panic!("the returned scrollbar differs from a fresh build:\n{problems}");
    }
}
