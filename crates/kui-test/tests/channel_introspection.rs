//! Tests for the dispatch-channel introspection hook exposed by
//! [`kui_test::Harness::assert_received`].
//!
//! These tests close the gap that masked the scrub bug: previous tests
//! reached into elements with `on_event` directly and never verified
//! that synthetic input flowed through the right per-channel entry
//! point. With the channel observer installed, a test can dispatch a
//! scroll via [`Harness::scroll`] and confirm the scroll target
//! actually received it through `on_pointer_signal` — not the generic
//! `on_event` channel.

use kui::LayoutModifiers;
use kui::component::primitives::RectView;
use kui::component::{AnyView, InteractionModifiers, VStack};
use kui::composites::ScrollView;
use kui::style::Color;
use kui_test::{DispatchChannel, Harness};

/// A scroll dispatch over a `ScrollView` must reach a scroll-signal
/// participant via the `PointerSignal` channel — not the generic
/// `Event` channel. This is the routing contract that the scrub bug
/// violated: pointer signals must flow through `on_pointer_signal`,
/// never `on_event`.
#[test]
fn scroll_reaches_scroll_target_via_pointer_signal_channel() {
    let mut h = Harness::legacy(|| -> Box<dyn AnyView> {
        Box::new(
            ScrollView::vertical(RectView::filled(Color::RED).size(120.0, 1200.0))
                .frame_size(120.0, 80.0),
        )
    });
    h.pump_until_idle();

    h.clear_dispatch_log();
    h.scroll(0.0, -64.0, 60.0, 40.0);

    let log = h.dispatch_log();

    // The dispatch must include at least one PointerSignal record.
    // This confirms the signal reached a participating element via
    // `on_pointer_signal` rather than leaking into `on_event`.
    let pointer_signal_records: Vec<_> = log
        .iter()
        .filter(|r| r.channel == DispatchChannel::PointerSignal)
        .collect();
    assert!(
        !pointer_signal_records.is_empty(),
        "scroll dispatch must produce at least one PointerSignal record; log:\n{log:#?}",
    );
    assert!(
        pointer_signal_records
            .iter()
            .any(|r| r.event_kind == "Scroll"),
        "PointerSignal records must include a Scroll event_kind; got:\n{pointer_signal_records:#?}",
    );

    // And the scroll must NOT have leaked through `on_event` to *any*
    // element. The dispatcher routes pointer signals exclusively
    // through `on_pointer_signal`; a future refactor that accidentally
    // folds them into `on_event` would surface here.
    let leaked_via_event: Vec<_> = log
        .iter()
        .filter(|r| r.channel == DispatchChannel::Event && r.event_kind == "Scroll")
        .collect();
    assert!(
        leaked_via_event.is_empty(),
        "scroll signals must never reach elements via the Event channel; leaked records:\n{leaked_via_event:#?}",
    );

    // Use one of the PointerSignal-channel ids to exercise the
    // assert_received helper end-to-end. This is the most important
    // assertion in this test — it's what the scrub-bug regression
    // gate looks like in a real test.
    let signal_target = pointer_signal_records[0].element_id;
    h.assert_received(signal_target, DispatchChannel::PointerSignal);
}

/// A click on a tappable RectView must reach the target's element
/// through the `Event` channel. It must NOT reach via `PointerSignal`
/// — that channel is reserved for wheel / pinch input.
#[test]
fn click_reaches_target_via_event_channel() {
    let mut h = Harness::legacy(|| -> Box<dyn AnyView> {
        Box::new(
            RectView::filled(Color::BLUE)
                .size(60.0, 40.0)
                .on_tap(|| {})
                .key("clickable"),
        )
    });
    h.pump_until_idle();

    let target = h.find_by_key("clickable");
    let centre = target.center();

    h.clear_dispatch_log();
    h.click_at(centre.x, centre.y);

    let log = h.dispatch_log();
    // Every recorded `MouseButton` delivery must be on Event or
    // Capture / Bubble — never PointerSignal.
    for record in log.iter().filter(|r| r.event_kind == "MouseButton") {
        assert_ne!(
            record.channel,
            DispatchChannel::PointerSignal,
            "MouseButton must not reach any element via PointerSignal; got: {record:?}",
        );
    }

    // At least one element must have received a target-phase
    // `Event` MouseButton dispatch — that's the press delivery.
    let event_target_count = log
        .iter()
        .filter(|r| r.channel == DispatchChannel::Event && r.event_kind == "MouseButton")
        .count();
    assert!(
        event_target_count >= 1,
        "click must produce at least one target-phase Event dispatch for MouseButton; log:\n{log:#?}",
    );
}

/// A tap on a RectView with an `.on_tap` handler must produce a
/// Gesture-channel record. Mirrors the bubble-on-ignored behavior
/// covered by `tap_bubbles_up_to_clickable_wrapper_around_a_leaf_primitive`
/// in `smoke.rs`, but asserted via the channel observer rather than
/// via the click counter.
#[test]
fn tap_generates_gesture_channel_record() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let taps = Arc::new(AtomicUsize::new(0));
    let taps_c = taps.clone();
    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        let taps = taps_c.clone();
        Box::new(
            RectView::filled(Color::RED)
                .size(60.0, 40.0)
                .on_tap(move || {
                    taps.fetch_add(1, Ordering::Relaxed);
                })
                .key("tap-target"),
        )
    });
    h.pump_until_idle();

    let handle = h.find_by_key("tap-target");
    let centre = handle.center();

    h.clear_dispatch_log();
    h.click_at(centre.x, centre.y);

    assert_eq!(
        taps.load(Ordering::Relaxed),
        1,
        "on_tap callback must fire so the test is exercising the gesture path",
    );

    let gesture_records: Vec<_> = h
        .dispatch_log()
        .into_iter()
        .filter(|r| r.channel == DispatchChannel::Gesture)
        .collect();
    assert!(
        !gesture_records.is_empty(),
        "tap should produce at least one Gesture-channel dispatch; full log:\n{:#?}",
        h.dispatch_log(),
    );
}

/// `assert_received` must panic when the target element never received
/// the named channel — proves the diagnostic actually catches the
/// regression class it's designed to catch.
#[test]
#[should_panic(expected = "expected element")]
fn assert_received_panics_when_channel_not_reached() {
    let mut h = Harness::legacy(|| -> Box<dyn AnyView> {
        Box::new(
            RectView::filled(Color::BLUE)
                .size(60.0, 40.0)
                .on_tap(|| {})
                .key("clickable"),
        )
    });
    h.pump_until_idle();

    let target = h.find_by_key("clickable");
    let target_id = target.id.expect("KeyedView wrapper must have an ElementId");

    h.clear_dispatch_log();
    // Click instead of scroll — the wrapper never receives a
    // PointerSignal dispatch, so this assertion must trip.
    h.click_at(target.center().x, target.center().y);
    h.assert_received(target_id, DispatchChannel::PointerSignal);
}

/// `clear_dispatch_log` must actually drop accumulated records so a
/// follow-on dispatch's assertions are not polluted by warm-up input.
#[test]
fn clear_dispatch_log_drops_accumulated_records() {
    let mut h = Harness::legacy(|| -> Box<dyn AnyView> {
        Box::new(
            RectView::filled(Color::BLUE)
                .size(60.0, 40.0)
                .on_tap(|| {})
                .key("clickable"),
        )
    });
    h.pump_until_idle();

    let handle = h.find_by_key("clickable");
    let centre = handle.center();
    h.click_at(centre.x, centre.y);

    assert!(
        !h.dispatch_log().is_empty(),
        "first click should populate the dispatch log",
    );

    h.clear_dispatch_log();
    assert!(
        h.dispatch_log().is_empty(),
        "clear_dispatch_log must empty the buffer",
    );
}

/// Performance fixtures can disable the test-only observer so production-path
/// allocation measurements are not polluted by dispatch-log growth.
#[test]
fn disabled_dispatch_recording_keeps_log_empty() {
    let mut h = Harness::builder()
        .legacy_pump()
        .record_dispatch(false)
        .build(|| -> Box<dyn AnyView> {
            Box::new(
                RectView::filled(Color::BLUE)
                    .size(60.0, 40.0)
                    .on_tap(|| {})
                    .key("clickable"),
            )
        });
    h.pump_until_idle();

    let target = h.find_by_key("clickable");
    h.click_at(target.center().x, target.center().y);

    assert!(
        h.dispatch_log().is_empty(),
        "record_dispatch(false) must leave the diagnostic log untouched",
    );
}

/// Three-phase dispatch must reach ancestors through the Capture and
/// Bubble channels. We use a parent VStack wrapping a tappable
/// RectView — the parent VStack's element sits in the capture/bubble
/// walk between the root and the leaf.
#[test]
fn three_phase_dispatch_records_capture_and_bubble_channels() {
    let mut h = Harness::legacy(|| -> Box<dyn AnyView> {
        let inner: Box<dyn AnyView> = Box::new(
            RectView::filled(Color::RED)
                .size(60.0, 40.0)
                .on_tap(|| {})
                .key("leaf"),
        );
        Box::new(VStack::new(vec![inner]))
    });
    h.pump_until_idle();

    let leaf = h.find_by_key("leaf");
    let centre = leaf.center();

    h.clear_dispatch_log();
    h.click_at(centre.x, centre.y);

    let log = h.dispatch_log();
    // Capture phase must visit at least one ancestor for the press.
    let capture_press = log
        .iter()
        .filter(|r| r.channel == DispatchChannel::Capture && r.event_kind == "MouseButton")
        .count();
    let bubble_press = log
        .iter()
        .filter(|r| r.channel == DispatchChannel::Bubble && r.event_kind == "MouseButton")
        .count();
    assert!(
        capture_press >= 1,
        "press must record at least one Capture-channel dispatch; log:\n{log:#?}",
    );
    assert!(
        bubble_press >= 1,
        "press must record at least one Bubble-channel dispatch; log:\n{log:#?}",
    );
}
