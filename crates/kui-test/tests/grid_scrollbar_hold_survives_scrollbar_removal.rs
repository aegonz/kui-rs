//! A virtual grid must drop its scrollbar's hover and drag hold when the
//! scrollbar is removed while it holds one, as a scroll view does
//! (`scrollbar_hover_survives_scrollbar_removal.rs`).
//!
//! The grid's scrollbar sets `hover_axis` in the grid's shared scrollbar
//! state on a pointer move or enter, and its own `MouseLeft` clears it; a
//! thumb press sets `drag_axis` through the grid's `BeginDrag`. When the rows
//! stop overflowing under a hovered or held bar, layout removes the bar
//! (`reconcile_scrollbar_children` → `remove_scrollbar_at`), and the hover
//! router has no element left to send `MouseLeft` to, so the removal itself
//! has to release the hold. If it does not, the bar that appears when the
//! rows overflow again reads the stale hold: it draws expanded, lit, with
//! its track, and the idle fade never starts, wherever the pointer is.
//!
//! Each test flips the overflow off under the pointer and back on with the
//! pointer away, then compares the settled frame with a fresh build of the
//! same state, through the canonical frames of the incremental-against-fresh
//! oracle.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use incremental_oracle_support::{FreshScope, clock_anchor, diff_frames, pumped_frame, settle};
use kui::component::AnyView;
use kui::composites::{AxisExtents, GridCell, ScrollPhysics, TableIndex, VirtualGrid};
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
        .legacy_pump()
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
    h.container_mut().force_full_relayout();
    pumped_frame(&mut h)
}

/// The settled frame of `h` against a fresh build with the same rows and
/// pointer.
fn assert_matches_a_fresh_build(h: &mut Harness, rows: u64, pointer: (f32, f32)) {
    let incremental = pumped_frame(h);
    let fresh = fresh_frame(rows, pointer);
    if let Some(diff) = diff_frames(&incremental, &fresh) {
        panic!(
            "the returned scrollbar differs from a fresh build:\n{}",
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
    h.move_mouse(ON_THE_THUMB.0, ON_THE_THUMB.1);
    settle(&mut h);
    h.mouse_down(MouseButton::Left, ON_THE_THUMB.0, ON_THE_THUMB.1);
    settle(&mut h);
    assert!(
        dragging(&mut h),
        "precondition: the press must start a thumb drag"
    );
    // The rows fit, so the bar is removed under the held thumb, and the host
    // ends the drag whose bar is gone.
    rows.set(FITTING_ROWS);
    settle(&mut h);
    assert!(
        !dragging(&mut h),
        "the host must end a drag whose scrollbar is gone"
    );
    h.mouse_up(MouseButton::Left, ON_THE_THUMB.0, ON_THE_THUMB.1);
    h.move_mouse(AWAY.0, AWAY.1);
    settle(&mut h);
    // Overflow again: a new bar, with the pointer far from it.
    rows.set(OVERFLOWING_ROWS);
    settle(&mut h);

    assert_matches_a_fresh_build(&mut h, OVERFLOWING_ROWS, AWAY);
}
