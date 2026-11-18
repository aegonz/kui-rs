//! A virtual grid must drop its scrollbar's hover when the scrollbar is
//! removed while hovered, as a scroll view does
//! (`scrollbar_hover_survives_scrollbar_removal.rs`).
//!
//! The grid's scrollbar sets `hover_axis` in the grid's shared scrollbar
//! state on a pointer move or enter, and its own `MouseLeft` clears it. When
//! the rows stop overflowing under a hovered bar, layout removes the bar
//! (`reconcile_scrollbar_children` → `remove_scrollbar_at`), and the hover
//! router has no element left to send `MouseLeft` to, so the removal itself
//! has to clear the hover. If it does not, the bar that appears when the
//! rows overflow again reads the stale hover: it draws expanded, lit, with
//! its track, and the idle fade never starts, wherever the pointer is.
//!
//! The second test removes the bar while its thumb is held. The host ends
//! that drag, and its `EndDrag` clears the grid's drag at the next layout,
//! before that layout can mount a bar, so a stale drag hold is not what
//! keeps the next bar open: before the fix this test failed through the
//! hover the pointer left on the thumb. For the drag, the removal's own
//! clear only keeps the shared state consistent inside the removal frame,
//! and what this test guards is that the bar that comes back is not handed
//! the ended drag.
//!
//! Each test flips the overflow off under the pointer and back on with the
//! pointer away, then compares the settled frame with a fresh build of the
//! same state, through the canonical frames of the incremental-against-fresh
//! oracle. It compares twice: once as the settled frame draws the bar, and
//! once after a full relayout. The grid ticks its scrollbar fade before it
//! mounts a returned bar, so a hold that bar takes on mounting reaches the
//! screen only at the grid's next layout, which nothing else asks for here.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{
    FreshScope, clock_anchor, diff_frames, pumped_frame, settle, short_type_name,
};
use kui::component::AnyView;
use kui::composites::{AxisExtents, GridCell, ScrollPhysics, TableIndex, VirtualGrid};
use kui::frame::Lane;
use kui::input::MouseButton;
use kui::prelude::*;
use kui::{DynView, Observable, Reactive, ReactiveContext};
use kui_test::Harness;

const WIDTH: f32 = 240.0;
const HEIGHT: f32 = 200.0;
const ROW_HEIGHT: f64 = 20.0;
/// Twenty 20 px rows overflow the 200 px grid: at offset 0 the thumb covers
/// the top half of the track.
const OVERFLOWING_ROWS: u64 = 20;
/// Five rows fit, so the grid has no scrollbar.
const FITTING_ROWS: u64 = 5;
/// On the vertical bar's painted strip (the 8 px at the right edge) and on
/// its thumb.
const ON_THE_THUMB: (f32, f32) = (236.0, 40.0);
/// Over the cells, far from the bar.
const AWAY: (f32, f32) = (60.0, 120.0);

/// A one-column grid filling the window, with `rows` rows of plain filled
/// cells and an `Auto` scrollbar.
fn grid_harness(rows: &Observable<u64>) -> Harness {
    let rows = rows.clone();
    Harness::builder()
        .size(WIDTH, HEIGHT)
        .deterministic_font()
        .record_dispatch(false)
        .clock_start(clock_anchor())
        .build(move || -> Box<dyn AnyView> {
            let rows = rows.clone();
            Box::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                let count = cx.read(&rows);
                DynView::new(Box::new(
                    VirtualGrid::new(
                        AxisExtents::uniform(TableIndex::new(count), ROW_HEIGHT)
                            .expect("valid row axis"),
                        AxisExtents::uniform(TableIndex::new(1), f64::from(WIDTH))
                            .expect("valid column axis"),
                        |cell| {
                            let shade = if cell.row.get() % 2 == 0 {
                                Color::rgb(230, 230, 230)
                            } else {
                                Color::rgb(204, 204, 204)
                            };
                            Some(GridCell::coordinate(
                                cell,
                                Box::new(RectView::filled(shade)) as Box<dyn AnyView>,
                            ))
                        },
                    )
                    .physics(ScrollPhysics::disabled()),
                ))
            }))
        })
}

fn dragging(h: &mut Harness) -> bool {
    h.container_mut()
        .interaction_state()
        .current_session()
        .is_some()
}

/// The frame a fresh harness draws for `rows` rows with the pointer at
/// `pointer`, built with kui's caches bypassed and laid out from scratch.
fn fresh_frame(rows: u64, pointer: (f32, f32)) -> incremental_oracle_support::CanonicalFrame {
    let _fresh = FreshScope::enter();
    let rows = Observable::new(rows);
    let mut h = grid_harness(&rows);
    settle(&mut h);
    h.move_mouse(pointer.0, pointer.1);
    settle(&mut h);
    force_relayout(&mut h);
    pumped_frame(&mut h)
}

/// Mark the whole tree for layout and ask for the frame that runs it: the
/// hook asks for no frame, and the frame loop lays out only in a frame
/// something asked for.
fn force_relayout(h: &mut Harness) {
    h.container_mut().force_full_relayout();
    h.request_frame(Lane::Layout);
}

/// Whether a scrollbar in `h`'s tree holds a pointer session.
fn a_scrollbar_holds_a_session(h: &mut Harness) -> bool {
    fn holds(element: &dyn AnyElement) -> bool {
        (short_type_name(element.oracle_type_name()).starts_with("Scrollbar")
            && element.retains_pointer_session())
            || element
                .children()
                .iter()
                .any(|child| holds(child.as_element()))
    }
    h.container_mut().reconciler().root().is_some_and(holds)
}

/// The settled frame of `h` against a fresh build with the same rows and
/// pointer, as drawn and again after a full relayout.
fn assert_matches_a_fresh_build(h: &mut Harness, rows: u64, pointer: (f32, f32)) {
    assert!(
        !a_scrollbar_holds_a_session(h),
        "the returned scrollbar must not hold the ended drag's session"
    );
    let incremental = pumped_frame(h);
    let fresh = fresh_frame(rows, pointer);
    if let Some(diff) = diff_frames(&incremental, &fresh) {
        panic!(
            "the returned scrollbar differs from a fresh build:\n{}",
            diff.summary
        );
    }
    // Lay the grid out again, so the frame draws whatever hold the returned
    // bar took when it mounted, after that layout's fade tick.
    force_relayout(h);
    let relaid = pumped_frame(h);
    if let Some(diff) = diff_frames(&relaid, &fresh) {
        panic!(
            "after a full relayout, the returned scrollbar differs from a fresh build:\n{}",
            diff.summary
        );
    }
}

#[test]
fn grid_scrollbar_returns_unhovered_after_overflow_ends_under_the_pointer() {
    let rows = Observable::new(OVERFLOWING_ROWS);
    let mut h = grid_harness(&rows);
    settle(&mut h);
    // Point at the bar: it shows wide and lit.
    h.move_mouse(ON_THE_THUMB.0, ON_THE_THUMB.1);
    settle(&mut h);
    // The rows fit, so the bar is removed under the pointer.
    rows.set(FITTING_ROWS);
    settle(&mut h);
    h.move_mouse(AWAY.0, AWAY.1);
    settle(&mut h);
    // Overflow again: a new bar, with the pointer far from it.
    rows.set(OVERFLOWING_ROWS);
    settle(&mut h);

    assert_matches_a_fresh_build(&mut h, OVERFLOWING_ROWS, AWAY);
}

#[test]
fn grid_scrollbar_returns_unlit_after_overflow_ends_under_a_held_thumb() {
    let rows = Observable::new(OVERFLOWING_ROWS);
    let mut h = grid_harness(&rows);
    settle(&mut h);
    // The pointer rests on the thumb, so the bar is hovered as well as held.
    h.move_mouse(ON_THE_THUMB.0, ON_THE_THUMB.1);
    settle(&mut h);
    h.mouse_down(MouseButton::Left, ON_THE_THUMB.0, ON_THE_THUMB.1);
    settle(&mut h);
    assert!(
        dragging(&mut h),
        "precondition: the press must start a thumb drag"
    );
    // The rows fit, so the bar is removed under the held thumb. The host ends
    // the drag whose bar is gone, and its `EndDrag` clears the grid's drag
    // at the next layout.
    rows.set(FITTING_ROWS);
    settle(&mut h);
    assert!(
        !dragging(&mut h),
        "the host must end a drag whose scrollbar is gone"
    );
    h.mouse_up(MouseButton::Left, ON_THE_THUMB.0, ON_THE_THUMB.1);
    h.move_mouse(AWAY.0, AWAY.1);
    settle(&mut h);
    // Overflow again: a new bar, with the pointer far from it. It must take
    // neither the hover nor the ended drag.
    rows.set(OVERFLOWING_ROWS);
    settle(&mut h);

    assert_matches_a_fresh_build(&mut h, OVERFLOWING_ROWS, AWAY);
}
