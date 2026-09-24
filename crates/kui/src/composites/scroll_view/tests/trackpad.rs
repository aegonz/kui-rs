//! Trackpad pan-zoom gesture tests.
//!
//! The macOS trackpad delivers scroll on the `PointerGestureEvent`
//! (PanZoom) channel, distinct from the wheel's `PointerSignalEvent`.
//! These tests pin that a two-finger pan reaches `apply_scroll` — the
//! same path the wheel uses — so the device is never silently
//! unsupported (the trackpad bug this overhaul fixes).

use super::support::*;

use crate::component::PointerGestureEvent;

#[test]
fn trackpad_pan_scrolls_content_down() {
    let (mut element, bounds, _start) = make_decay_ready_scroll_view();
    let before_y = element.scroll_offset().y;

    // PanZoomStart is a lifecycle marker (no motion); the dispatcher
    // latches the gesture target here.
    let start_event = PointerGestureEvent::PanZoomStart {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &start_event, bounds);

    // `from_gesture` carries `pan_delta` straight through as (dx, dy),
    // and `apply_scroll` applies `-scroll_y` to the offset. The wheel
    // path proves a negative delta-y scrolls DOWN (Lines y:-3 → +60 px
    // offset, see `smooth_wheel_off_keeps_step_apply`), so a NEGATIVE
    // pan-delta y is the down direction here too.
    let update_event = PointerGestureEvent::PanZoomUpdate {
        pan_delta: (0.0, -50.0),
        scale_delta: 0.0,
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &update_event, bounds);

    let after_y = element.scroll_offset().y;
    assert!(
        after_y > before_y,
        "trackpad pan should scroll content down (offset.y {before_y} → {after_y})"
    );
}
