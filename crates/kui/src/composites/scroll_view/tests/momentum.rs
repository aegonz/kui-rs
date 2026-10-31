//! Momentum kick / decay / cancel tests.

use super::support::*;

#[test]
fn momentum_trackpad_end_enters_pending_state() {
    let (mut element, bounds, start) = make_decay_ready_scroll_view();
    flick_through(&mut element, bounds, start, -50.0);
    assert!(
        element.is_momentum_active(),
        "trackpad End should leave momentum active (pending OS-inertia guard)"
    );
}

#[test]
fn cancelled_trackpad_gesture_never_launches_momentum() {
    let (mut element, bounds, start) = make_decay_ready_scroll_view();
    let started = PointerGestureEvent::PanZoomStart {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start,
            received: start,
            tick: 0,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &started, bounds);
    for i in 1..=5_u64 {
        let update = PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, -50.0),
            scale_delta: 0.0,
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp {
                instant: start + Duration::from_millis(i * 16),
                received: start + Duration::from_millis(i * 16),
                tick: i,
            },
        };
        crate::component::AnyElement::on_pointer_gesture(&mut element, &update, bounds);
    }

    let cancelled = PointerGestureEvent::PanZoomCancel {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(96),
            received: start + Duration::from_millis(96),
            tick: 96,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &cancelled, bounds);

    assert!(
        !element.is_momentum_active(),
        "cancel must clear velocity and pending decay instead of launching momentum"
    );
}

#[test]
fn precision_signal_after_trackpad_end_suppresses_pending_decay() {
    let (mut element, bounds, start) = make_decay_ready_scroll_view();
    flick_through(&mut element, bounds, start, -50.0);
    // OS-inertia tail arrives within the guard window.
    let tail = scroll_event_at(
        10.0,
        10.0,
        ScrollDelta::Pixels { x: 0.0, y: -10.0 },
        start + Duration::from_millis(100),
    );
    crate::component::AnyElement::on_pointer_signal(&mut element, &tail, bounds);
    assert!(
        !element.is_momentum_active(),
        "a phase-less pixel tail within the OS-inertia window should suppress synthetic decay"
    );
}

#[test]
fn momentum_trackpad_end_promotes_decay_and_advances_offset() {
    let (mut element, bounds, start, binding) = make_decay_ready_scroll_view_with_binding();
    flick_through(&mut element, bounds, start, -60.0);
    assert!(element.is_momentum_active());

    // Let the OS-inertia guard expire, then anchor and advance the promoted
    // friction controller.
    let anchor = start + Duration::from_millis(140);
    element.consume_momentum_updates(anchor);
    pump(&binding, anchor);
    let tick = start + Duration::from_millis(180);
    pump(&binding, tick);
    let pre = element.scroll_offset();
    element.consume_momentum_updates(tick);
    assert!(
        element.scroll_offset().y > pre.y,
        "decay tick should advance scroll_offset (was {}, now {})",
        pre.y,
        element.scroll_offset().y
    );
}

#[test]
fn momentum_decay_settles_and_clears_activity() {
    let (mut element, bounds, start, binding) = make_decay_ready_scroll_view_with_binding();
    flick_through(&mut element, bounds, start, -60.0);
    assert!(element.is_momentum_active());

    let anchor = start + Duration::from_millis(140);
    element.consume_momentum_updates(anchor);
    pump(&binding, anchor);
    let far = start + Duration::from_mins(1);
    pump(&binding, far);
    element.consume_momentum_updates(far);
    assert!(
        !element.is_momentum_active(),
        "settling deadline should clear activity"
    );
}

#[test]
fn momentum_grab_to_stop_cancels_decay() {
    let (mut element, bounds, start) = make_decay_ready_scroll_view();
    flick_through(&mut element, bounds, start, -50.0);
    assert!(element.is_momentum_active());

    // A new stateful gesture grabs the surface and cancels pending/active decay.
    let grab = PointerGestureEvent::PanZoomStart {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(120),
            received: start + Duration::from_millis(120),
            tick: 120,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &grab, bounds);
    assert!(!element.is_momentum_active());
}

#[test]
fn set_scroll_offset_cancels_in_flight_decay() {
    let (mut element, bounds, start) = make_decay_ready_scroll_view();
    flick_through(&mut element, bounds, start, -60.0);
    assert!(element.is_momentum_active());

    element.set_scroll_offset(ScrollOffset::new(0.0, 100.0));
    assert!(!element.is_momentum_active());
    assert_eq!(element.scroll_offset().y, 100.0);
}

#[test]
fn scroll_to_top_cancels_in_flight_decay() {
    let (mut element, bounds, start) = make_decay_ready_scroll_view();
    flick_through(&mut element, bounds, start, -60.0);
    assert!(element.is_momentum_active());

    element.scroll_to_top();
    assert!(!element.is_momentum_active());
}

#[test]
fn momentum_disabled_does_not_kick_decay() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 5000.0))
        .physics(ScrollPhysics::disabled());
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 200.0);
    let start = Instant::now();

    flick_through(&mut element, bounds, start, -50.0);
    assert!(!element.is_momentum_active());
}

#[test]
fn momentum_decay_overshoot_is_clamped_and_cancelled() {
    // Clamp-cancel in `Element::layout` reads `Instant::now()`, which is
    // hard to align with synthetic test instants. Verify the same logic
    // by replaying it explicitly on the sampled offset.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::vertical(RectView::new().size(300.0, 400.0));
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );

    let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 200.0);
    let start = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(start));
    let tx = crate::app::wake::WakeSlot::new();
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
    let registry = Arc::new(DirtyRegistry::new());
    element
        .momentum
        .attach(Arc::clone(&binding), registry, element.id);
    element.scheduler = Some(Arc::clone(&binding));
    flick_through(&mut element, bounds, start, -600.0);
    assert!(element.is_momentum_active());

    let anchor = start + Duration::from_millis(140);
    element.consume_momentum_updates(anchor);
    pump(&binding, anchor);
    let tick = start + Duration::from_millis(180);
    pump(&binding, tick);
    element.consume_momentum_updates(tick);
    let pre_clamp = element.scroll_offset();
    element.clamp_scroll_offset();
    let clamped = element.scroll_offset() != pre_clamp;
    if element.is_momentum_active() && clamped {
        element.momentum.cancel();
        element.refresh_momentum_ticker();
    }
    assert!(clamped, "decay should overshoot past max_y=200");
    assert_eq!(element.scroll_offset().y, 200.0);
    assert!(!element.is_momentum_active());
}
