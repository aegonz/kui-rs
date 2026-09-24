//! Audit C-076 pin: sub-half-pixel precise deltas must accumulate.
//!
//! Precision scrolling devices deliver streams of ~0.1–0.3 px deltas at up
//! to 120 Hz during slow, deliberate scrolling. Gating each event on
//! |d| >= 0.5 px and *discarding* the remainder makes the surface
//! completely immobile below roughly 60 px/s of input. The threshold is
//! legitimate as per-event noise rejection only if rejected deltas are
//! banked into a residual that is applied once it crosses the threshold
//! — AppKit, browsers, and Flutter all integrate fractional deltas.

use super::support::*;

#[test]
fn sub_half_pixel_pixel_deltas_accumulate_into_motion() {
    let (mut element, bounds, _start) = make_decay_ready_scroll_view();
    let before = element.scroll_offset().y;
    let now = Instant::now();

    // Ten precision-wheel samples of -0.2 px each: individually below the
    // 0.5 px noise threshold, 2 px of real motion in aggregate.
    for _ in 0..10 {
        let event = scroll_event_at(10.0, 10.0, ScrollDelta::Pixels { x: 0.0, y: -0.2 }, now);
        crate::component::AnyElement::on_pointer_signal(&mut element, &event, bounds);
    }

    let after = element.scroll_offset().y;
    assert!(
        after - before >= 1.5,
        "ten -0.2 px precise deltas must accumulate into ~2 px of scroll, got {}",
        after - before
    );
}

#[test]
fn opposing_sub_threshold_deltas_cancel_instead_of_leaking() {
    let (mut element, bounds, _start) = make_decay_ready_scroll_view();
    let before = element.scroll_offset().y;
    let now = Instant::now();

    // Alternating ±0.2 px jitter (hand tremor) must not produce net
    // motion: the residual is signed, so opposing deltas cancel.
    for i in 0..10 {
        let dy = if i % 2 == 0 { 0.2 } else { -0.2 };
        let event = scroll_event_at(10.0, 10.0, ScrollDelta::Pixels { x: 0.0, y: dy }, now);
        crate::component::AnyElement::on_pointer_signal(&mut element, &event, bounds);
    }

    let after = element.scroll_offset().y;
    assert!(
        (after - before).abs() < 0.5,
        "alternating ±0.2 px jitter must not scroll, got net {}",
        after - before
    );
}
