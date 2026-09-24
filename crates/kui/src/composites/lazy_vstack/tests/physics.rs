//! Scroll physics: wheel / trackpad delta handling, momentum decay,
//! rubber-band overscroll, tweened scrolling, and the public scroll
//! API (offsets, clamping, scroll-to-index).

use super::support::*;

fn test_runtime() -> (tokio::runtime::Runtime, RuntimeContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let context = RuntimeContext::new(runtime.handle().clone());
    (runtime, context)
}

fn build_laid_out_lazy(
    items: Vec<i32>,
    item_height: f32,
    viewport_height: f32,
    physics: ScrollPhysics,
) -> LazyVStackElement<i32, Empty, fn(&i32) -> Empty> {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let view_fn: fn(&i32) -> Empty = |_| Empty;
    let mut element = LazyVStack::new(items, item_height, view_fn)
        .physics(physics)
        .build(&mut build_ctx);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, viewport_height)),
        &mut layout_ctx,
    );
    element
}

fn runtime_layout_ctx<'a>(
    owner: &'a mut LayoutOwner,
    env: &'a Environment,
    transaction: &'a Transaction,
    runtime: &'a RuntimeContext,
    storage: &'a Arc<parking_lot::RwLock<StateStorage>>,
) -> LayoutCtx<'a> {
    LayoutCtx::new(
        owner,
        env,
        transaction,
        Instant::now(),
        None,
        Some(runtime),
        Some(storage),
        crate::layout::EdgeInsets::ZERO,
        false,
    )
}

fn scroll_event_at(delta: ScrollDelta, instant: Instant) -> PointerSignalEvent {
    PointerSignalEvent::Scroll {
        delta,
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp { instant, tick: 0 },
    }
}

#[test]
fn test_lazy_vstack_new() {
    let items: Vec<i32> = vec![1, 2, 3, 4, 5];
    let view = LazyVStack::new(items.clone(), 32.0, |_item| Empty);

    assert_eq!(view.len(), 5);
    assert!(!view.is_empty());
}

#[test]
fn test_lazy_vstack_empty() {
    let items: Vec<i32> = vec![];
    let view = LazyVStack::new(items, 32.0, |_item| Empty);

    assert_eq!(view.len(), 0);
    assert!(view.is_empty());
}

#[test]
fn test_lazy_vstack_build() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let items: Vec<String> = (0..100).map(|i| format!("Item {}", i)).collect();
    let view = LazyVStack::new(items, 32.0, |_item| Empty);
    let element = view.build(&mut ctx);

    assert_eq!(element.items.len(), 100);
    assert_eq!(element.item_height, 32.0);
    assert_eq!(element.scroll_offset, 0.0);
}

#[test]
fn test_lazy_vstack_element_content_height() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let items: Vec<i32> = (0..100).collect();
    let view = LazyVStack::new(items, 32.0, |_item| Empty);
    let element = view.build(&mut ctx);

    assert_eq!(element.content_height(), 3200.0); // 100 * 32
}

#[test]
fn pre_layout_lazy_vstack_pointer_input_is_ignored() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut element =
        LazyVStack::new((0..100).collect(), 32.0, |_item| Empty).build(&mut build_ctx);
    let event = scroll_event_at(ScrollDelta::Lines { x: 0.0, y: -3.0 }, Instant::now());

    let outcome = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &event,
        Rect::from_xywh(0.0, 0.0, 200.0, 320.0),
    );

    assert_eq!(outcome, EventOutcome::ignored());
    assert_eq!(element.scroll_offset(), 0.0);
}

#[test]
fn pre_layout_lazy_vstack_scroll_key_is_ignored() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut element =
        LazyVStack::new((0..100).collect(), 32.0, |_item| Empty).build(&mut build_ctx);
    let event = KeyboardEvent::Pressed {
        key: Key::Named(NamedKey::ArrowDown),
        physical_key: crate::input::PhysicalKey::Unidentified,
        modifiers: crate::input::Modifiers::default(),
        repeat: false,
        text: None,
    };

    let outcome = EventHandler::on_scroll_key(
        &mut element,
        &event,
        Instant::now(),
        Rect::from_xywh(0.0, 0.0, 200.0, 320.0),
    );

    assert_eq!(outcome, EventOutcome::ignored());
    assert_eq!(element.scroll_offset(), 0.0);
}

#[test]
fn pre_layout_lazy_vstack_focus_reveal_is_ignored() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut element =
        LazyVStack::new((0..100).collect(), 32.0, |_item| Empty).build(&mut build_ctx);

    let reveal = EventHandler::scroll_rect_into_view(
        &mut element,
        Rect::from_xywh(0.0, 400.0, 200.0, 32.0),
        Rect::from_xywh(0.0, 0.0, 200.0, 320.0),
        Instant::now(),
    );

    assert!(reveal.is_none());
    assert_eq!(element.scroll_offset(), 0.0);
}

#[test]
fn test_lazy_vstack_element_scroll() {
    let mut element =
        build_laid_out_lazy((0..100).collect(), 32.0, 320.0, ScrollPhysics::default());
    element.set_scroll_offset(640.0); // Scroll to item 20

    assert_eq!(element.scroll_offset(), 640.0);
}

#[test]
fn test_lazy_vstack_element_scroll_clamp() {
    let mut element = build_laid_out_lazy((0..10).collect(), 32.0, 320.0, ScrollPhysics::default());
    element.set_scroll_offset(1000.0); // Try to scroll beyond content

    assert_eq!(element.scroll_offset(), 0.0); // Clamped to max (0 because all visible)
}

#[test]
fn lazy_vstack_offset_survives_unconstrained_height_remeasure() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let (_tokio_runtime, runtime) = test_runtime();
    let mut build_ctx = _harness.build_context(&env);
    build_ctx.set_runtime_context(Some(runtime.clone()));
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx =
        runtime_layout_ctx(&mut owner, &env, &transaction, &runtime, &_harness.storage);

    let items: Vec<i32> = (0..100).collect();
    let view_fn: fn(&i32) -> Empty = |_| Empty;
    let view = LazyVStack::new(items, 32.0, view_fn);
    let mut element = view.build(&mut build_ctx);

    // layout-v2: each `Element::layout` call runs the element body
    // directly (the owner's `(id, constraints)` cache is only consulted via
    // `layout_child`), so the bounded-height clamp re-executes on the third
    // pass. The intent — a live scroll offset survives an unbounded-height
    // remeasure — is preserved.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 320.0)),
        &mut layout_ctx,
    );
    element.set_scroll_offset(640.0);
    assert_eq!(element.scroll_offset(), 640.0);

    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(200.0, 0.0), Size::new(200.0, f32::INFINITY)),
        &mut layout_ctx,
    );

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 320.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.scroll_offset(), 640.0);
}

#[test]
fn unbounded_cancel_recovers_against_last_bounded_viewport_without_zeroing_latent_offset() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let (_tokio_runtime, runtime) = test_runtime();
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(runtime.clone()));
    let items: Vec<i32> = (0..20).collect();
    let view_fn: fn(&i32) -> Empty = |_| Empty;
    let mut element = LazyVStack::new(items, 20.0, view_fn)
        .physics(ScrollPhysics {
            rubber_band: true,
            max_overscroll: 100.0,
            ..ScrollPhysics::default()
        })
        .build(&mut build_ctx);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx =
        runtime_layout_ctx(&mut owner, &env, &transaction, &runtime, &harness.storage);
    let bounded = BoxConstraints::tight(Size::new(100.0, 60.0));
    Element::layout(&mut element, bounded, &mut layout_ctx);
    let bounded_max = 20.0 * 20.0 - 60.0;
    element.set_scroll_offset(bounded_max - 5.0);
    let start = Instant::now();

    apply_lazy_trackpad(&mut element, 0.0, TouchPhase::Started, start);
    apply_lazy_trackpad(
        &mut element,
        -30.0,
        TouchPhase::Moved,
        start + Duration::from_millis(16),
    );
    assert!(
        element.scroll_offset() > bounded_max,
        "precondition: stretch"
    );
    assert!(element.momentum.velocity_sample_count() > 0);

    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(100.0, 0.0), Size::new(100.0, f32::INFINITY)),
        &mut layout_ctx,
    );
    assert!(!element.last_layout_bounded_height);

    let outcome = element.apply_scroll(
        crate::input::ScrollInput {
            dx: 0.0,
            dy: 0.0,
            phase: TouchPhase::Cancelled,
            source: crate::input::ScrollSource::Trackpad,
            scale: 0.0,
        },
        start + Duration::from_millis(32),
    );

    assert!(
        outcome.is_ignored(),
        "unbounded natural-size pass must bubble"
    );
    assert_eq!(element.scroll_offset(), bounded_max);
    assert!(!element.momentum.is_active());
    assert_eq!(element.momentum.velocity_sample_count(), 0);

    Element::layout(&mut element, bounded, &mut layout_ctx);
    assert_eq!(element.scroll_offset(), bounded_max);
    let row_seventeen = element.item_to_slot[&17];
    assert_eq!(element.rendered_bounds[row_seventeen].origin.y, 0.0);
}

#[test]
fn test_lazy_vstack_element_scroll_to_index() {
    let mut element =
        build_laid_out_lazy((0..100).collect(), 32.0, 320.0, ScrollPhysics::default());
    element.scroll_to_index(50);

    assert_eq!(element.scroll_offset(), 1600.0); // 50 * 32
}

fn build_lazy_for_momentum() -> LazyVStackElement<i32, Empty, fn(&i32) -> Empty> {
    build_laid_out_lazy((0..1000).collect(), 32.0, 320.0, ScrollPhysics::default())
}

type LazyMomentumRig = (
    LazyVStackElement<i32, Empty, fn(&i32) -> Empty>,
    Arc<SchedulerBinding>,
    Instant,
);

/// Like [`build_lazy_for_momentum`] but additionally attaches a
/// [`SchedulerBinding`] to MomentumState so per-axis controllers
/// can run. Returns the binding so tests can drive frames forward.
fn build_lazy_for_momentum_with_binding() -> LazyMomentumRig {
    let mut element = build_lazy_for_momentum();
    let t0 = Instant::now();
    let clock = Arc::new(crate::animation::FakeAnimationClock::new(t0))
        as Arc<dyn crate::animation::AnimationClock>;
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let binding = SchedulerBinding::new(clock, tx);
    let registry = Arc::new(crate::reactive::DirtyRegistry::new());
    element
        .momentum
        .attach(Arc::clone(&binding), registry, element.id);
    element.scheduler = Some(Arc::clone(&binding));
    (element, binding, t0)
}

fn pump_binding(binding: &Arc<SchedulerBinding>, t: Instant) {
    binding.handle_begin_frame(t);
    binding.handle_post_frame_callbacks();
}

fn flick_lazy(
    element: &mut LazyVStackElement<i32, Empty, fn(&i32) -> Empty>,
    bounds: Rect,
    start: Instant,
    per_frame_dy: f32,
) {
    let started = PointerGestureEvent::PanZoomStart {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start,
            tick: 0,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(element, &started, bounds);
    for i in 0..5_u64 {
        let update = PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, per_frame_dy),
            scale_delta: 0.0,
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp {
                instant: start + Duration::from_millis(i * 16),
                tick: i,
            },
        };
        crate::component::AnyElement::on_pointer_gesture(element, &update, bounds);
    }
    let ended = PointerGestureEvent::PanZoomEnd {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(80),
            tick: 80,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(element, &ended, bounds);
}

#[test]
fn lazy_vstack_trackpad_end_enters_pending_state() {
    let mut element = build_lazy_for_momentum();
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);
    let start = Instant::now();

    flick_lazy(&mut element, bounds, start, -50.0);

    assert!(element.is_momentum_active());
}

#[test]
fn lazy_vstack_trackpad_end_advances_offset_via_tick() {
    let (mut element, binding, start) = build_lazy_for_momentum_with_binding();
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);

    flick_lazy(&mut element, bounds, start, -60.0);

    assert!(element.is_momentum_active());
    let pre = element.scroll_offset();
    let anchor = start + Duration::from_millis(140);
    element.promote_pending_momentum(anchor);
    pump_binding(&binding, anchor);
    let tick = start + Duration::from_millis(180);
    pump_binding(&binding, tick);
    element.consume_momentum_updates();
    assert!(
        element.scroll_offset() > pre,
        "decay tick should advance scroll_offset (was {pre}, now {})",
        element.scroll_offset()
    );
}

#[test]
fn lazy_vstack_grab_to_stop_cancels_decay() {
    let mut element = build_lazy_for_momentum();
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);
    let start = Instant::now();

    flick_lazy(&mut element, bounds, start, -60.0);
    assert!(element.is_momentum_active());

    let grab = PointerGestureEvent::PanZoomStart {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(120),
            tick: 120,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &grab, bounds);
    assert!(!element.is_momentum_active());
}

#[test]
fn lazy_vstack_set_scroll_offset_cancels_decay() {
    let mut element = build_lazy_for_momentum();
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);
    let start = Instant::now();

    flick_lazy(&mut element, bounds, start, -60.0);
    assert!(element.is_momentum_active());

    element.set_scroll_offset(640.0);
    assert!(!element.is_momentum_active());
    assert_eq!(element.scroll_offset(), 640.0);
}

#[test]
fn lazy_vstack_trackpad_pan_advances_offset() {
    let mut element = build_lazy_for_momentum();
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);
    let start = Instant::now();

    let pan_start = PointerGestureEvent::PanZoomStart {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start,
            tick: 0,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &pan_start, bounds);

    // Negative pan_delta.y scrolls DOWN: the apply path negates dy
    // (`raw = -dy`), so a negative delta drives the offset positive.
    // Sign matches the existing wheel tests (e.g.
    // `lazy_vstack_pixels_ended_enters_pending_state` uses y: -50.0).
    let pan_update = PointerGestureEvent::PanZoomUpdate {
        pan_delta: (0.0, -50.0),
        scale_delta: 0.0,
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(16),
            tick: 0,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(&mut element, &pan_update, bounds);

    assert!(
        element.scroll_offset() > 0.0,
        "trackpad pan should advance scroll_offset, got {}",
        element.scroll_offset()
    );
}

fn build_lazy_with_physics(
    physics: ScrollPhysics,
) -> LazyVStackElement<i32, Empty, fn(&i32) -> Empty> {
    build_laid_out_lazy((0..1000).collect(), 32.0, 320.0, physics)
}

fn apply_lazy_trackpad(
    element: &mut LazyVStackElement<i32, Empty, fn(&i32) -> Empty>,
    dy: f32,
    phase: TouchPhase,
    now: Instant,
) {
    let _ = element.apply_scroll(
        crate::input::ScrollInput {
            dx: 0.0,
            dy,
            phase,
            source: crate::input::ScrollSource::Trackpad,
            scale: 0.0,
        },
        now,
    );
}

#[test]
fn lazy_smooth_wheel_routes_through_tween() {
    let physics = ScrollPhysics {
        smooth_wheel: true,
        ..ScrollPhysics::default()
    };
    let mut element = build_lazy_with_physics(physics);
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);
    let event = scroll_event_at(ScrollDelta::Lines { x: 0.0, y: -3.0 }, Instant::now());
    crate::component::AnyElement::on_pointer_signal(&mut element, &event, bounds);
    assert!(element.momentum.is_tweening());
    assert_eq!(element.momentum.tween_target_y(), Some(60.0));
    // Direct apply should NOT have happened.
    assert_eq!(element.scroll_offset(), 0.0);
}

#[test]
fn lazy_reduced_motion_snaps_smooth_wheel_input() {
    let physics = ScrollPhysics {
        smooth_wheel: true,
        ..ScrollPhysics::default()
    };
    let mut env = Environment::new();
    env.insert(crate::animation::AnimationPolicy::ReducedMotion);
    let _harness = crate::test_redraw::test_redraw_harness();
    let (_tokio_runtime, runtime) = test_runtime();
    let mut build_ctx = _harness.build_context(&env);
    build_ctx.set_runtime_context(Some(runtime.clone()));
    let items: Vec<i32> = (0..1000).collect();
    let view_fn: fn(&i32) -> Empty = |_| Empty;
    let mut element = LazyVStack::new(items, 32.0, view_fn)
        .physics(physics)
        .build(&mut build_ctx);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx =
        runtime_layout_ctx(&mut owner, &env, &transaction, &runtime, &_harness.storage);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 320.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);

    crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(ScrollDelta::Lines { x: 0.0, y: -3.0 }, Instant::now()),
        bounds,
    );

    assert_eq!(element.scroll_offset(), 60.0);
    assert!(!element.momentum.is_tweening());
}

#[test]
fn lazy_direct_wheel_interrupts_programmatic_tween_with_physics_disabled() {
    let mut element = build_lazy_with_physics(ScrollPhysics::disabled());
    element
        .set_scroll_offset_animated(1_000.0, AnimationSpec::ease_out(Duration::from_millis(200)))
        .expect("finite scroll animation");
    assert!(element.momentum.is_tweening());
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);

    crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(ScrollDelta::Lines { x: 0.0, y: -1.0 }, Instant::now()),
        bounds,
    );

    assert_eq!(element.scroll_offset(), 20.0);
    assert!(!element.momentum.is_tweening());
}

#[test]
fn lazy_precision_wheel_does_not_rubber_band_past_top() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let mut element = build_lazy_with_physics(physics);
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);

    let outcome = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(ScrollDelta::Pixels { x: 0.0, y: 50.0 }, Instant::now()),
        bounds,
    );

    assert!(outcome.is_ignored());
    assert_eq!(element.scroll_offset(), 0.0);
}

#[test]
fn lazy_rubber_band_stretches_past_top() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let mut element = build_lazy_with_physics(physics);
    let now = Instant::now();
    apply_lazy_trackpad(&mut element, 50.0, TouchPhase::Moved, now);
    assert!(
        element.scroll_offset() < 0.0,
        "expected stretch past top, got {}",
        element.scroll_offset()
    );
}

#[test]
fn lazy_rubber_band_springs_back_on_ended() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let mut element = build_lazy_with_physics(physics);
    let now = Instant::now();
    apply_lazy_trackpad(&mut element, 30.0, TouchPhase::Started, now);
    apply_lazy_trackpad(
        &mut element,
        30.0,
        TouchPhase::Moved,
        now + Duration::from_millis(16),
    );
    assert!(element.scroll_offset() < 0.0);
    apply_lazy_trackpad(
        &mut element,
        0.0,
        TouchPhase::Ended,
        now + Duration::from_millis(32),
    );
    assert!(element.momentum.is_tweening());
    assert_eq!(element.momentum.tween_target_y(), Some(0.0));
}

#[test]
fn lazy_rubber_band_cancel_recovers_synchronously_without_momentum() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let mut element = build_lazy_with_physics(physics);
    let now = Instant::now();
    apply_lazy_trackpad(&mut element, 0.0, TouchPhase::Started, now);
    apply_lazy_trackpad(
        &mut element,
        50.0,
        TouchPhase::Moved,
        now + Duration::from_millis(16),
    );
    assert!(element.scroll_offset() < 0.0);

    let outcome = element.apply_scroll(
        crate::input::ScrollInput {
            dx: 0.0,
            dy: 0.0,
            phase: TouchPhase::Cancelled,
            source: crate::input::ScrollSource::Trackpad,
            scale: 0.0,
        },
        now + Duration::from_millis(32),
    );

    assert_eq!(element.scroll_offset(), 0.0);
    assert!(!element.momentum.is_active());
    assert!(!element.momentum.is_tweening());
    assert!(outcome.needs_layout());
    assert_eq!(outcome.layout_target, Some(element.id));
}

#[test]
fn lazy_scroll_to_index_animated_kicks_tween() {
    let mut element = build_lazy_with_physics(ScrollPhysics::default());
    element
        .scroll_to_index_animated(50, AnimationSpec::ease_out(Duration::from_millis(200)))
        .expect("finite scroll animation");
    assert!(element.momentum.is_tweening());
    assert_eq!(element.momentum.tween_target_y(), Some(50.0 * 32.0));
}

#[test]
fn lazy_set_scroll_offset_animated_clamps_target() {
    let mut element = build_lazy_with_physics(ScrollPhysics::default());
    // 1000 items × 32 px = 32000 content; 320 viewport → max_y = 31680.
    element
        .set_scroll_offset_animated(
            99_999.0,
            AnimationSpec::ease_out(Duration::from_millis(200)),
        )
        .expect("finite scroll animation");
    assert_eq!(element.momentum.tween_target_y(), Some(31_680.0));
}

#[test]
fn focus_reveal_keeps_visible_leading_edge_for_item_taller_than_viewport() {
    let mut element =
        build_laid_out_lazy((0..1000).collect(), 32.0, 80.0, ScrollPhysics::default());
    let viewport = Rect::from_xywh(0.0, 0.0, 200.0, 80.0);
    let oversized_item = Rect::from_xywh(0.0, 0.0, 200.0, 120.0);

    let reveal =
        EventHandler::scroll_rect_into_view(&mut element, oversized_item, viewport, Instant::now());

    assert!(
        reveal.is_none(),
        "an oversized focused row whose leading edge is visible must not jump to expose an impossible trailing edge",
    );
    assert_eq!(element.scroll_offset(), 0.0);
}

#[test]
fn focus_reveal_uses_minimum_scroll_for_fitting_offscreen_item() {
    let mut element =
        build_laid_out_lazy((0..1000).collect(), 32.0, 80.0, ScrollPhysics::default());
    let viewport = Rect::from_xywh(0.0, 0.0, 200.0, 80.0);
    let item = Rect::from_xywh(0.0, 90.0, 200.0, 10.0);

    let reveal = EventHandler::scroll_rect_into_view(&mut element, item, viewport, Instant::now())
        .expect("offscreen item must be revealed");

    assert_eq!(element.scroll_offset(), 20.0);
    assert_eq!(reveal.content_translation.y, -20.0);
}

#[test]
fn unbounded_probe_renders_from_origin_without_losing_lazy_offset() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let (_tokio_runtime, runtime) = test_runtime();
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(runtime.clone()));
    let items: Vec<i32> = (0..20).collect();
    let view_fn: fn(&i32) -> Empty = |_| Empty;
    let mut element = LazyVStack::new(items, 20.0, view_fn).build(&mut build_ctx);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx =
        runtime_layout_ctx(&mut owner, &env, &transaction, &runtime, &harness.storage);
    let bounded = BoxConstraints::tight(Size::new(100.0, 60.0));
    Element::layout(&mut element, bounded, &mut layout_ctx);
    element.set_scroll_offset(100.0);

    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(100.0, 0.0), Size::new(100.0, f32::INFINITY)),
        &mut layout_ctx,
    );
    assert_eq!(element.scroll_offset(), 100.0);
    let row_zero = element.item_to_slot[&0];
    assert_eq!(element.rendered_bounds[row_zero].origin.y, 0.0);

    Element::layout(&mut element, bounded, &mut layout_ctx);
    assert_eq!(element.scroll_offset(), 100.0);
    let row_five = element.item_to_slot[&5];
    assert_eq!(element.rendered_bounds[row_five].origin.y, 0.0);
}

#[test]
fn unbounded_lazy_list_ignores_scroll_keys_without_erasing_latent_offset() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let (_tokio_runtime, runtime) = test_runtime();
    let mut build_ctx = harness.build_context(&env);
    build_ctx.set_runtime_context(Some(runtime.clone()));
    let items: Vec<i32> = (0..20).collect();
    let view_fn: fn(&i32) -> Empty = |_| Empty;
    let mut element = LazyVStack::new(items, 20.0, view_fn).build(&mut build_ctx);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx =
        runtime_layout_ctx(&mut owner, &env, &transaction, &runtime, &harness.storage);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 60.0)),
        &mut layout_ctx,
    );
    element.set_scroll_offset(100.0);
    Element::layout(
        &mut element,
        BoxConstraints::new(Size::new(100.0, 0.0), Size::new(100.0, f32::INFINITY)),
        &mut layout_ctx,
    );

    let outcome = EventHandler::on_scroll_key(
        &mut element,
        &KeyboardEvent::Pressed {
            key: Key::Named(NamedKey::PageDown),
            physical_key: crate::input::PhysicalKey::Unidentified,
            modifiers: crate::input::Modifiers::default(),
            repeat: false,
            text: None,
        },
        Instant::now(),
        Rect::from_xywh(0.0, 0.0, 100.0, 400.0),
    );

    assert_eq!(outcome, EventOutcome::ignored());
    assert_eq!(
        element.scroll_offset(),
        100.0,
        "a key that must chain to an outer scroller cannot erase the preserved bounded offset",
    );

    let terminal = PointerGestureEvent::PanZoomEnd {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp::now(),
    };
    let outcome = crate::component::AnyElement::on_pointer_gesture(
        &mut element,
        &terminal,
        Rect::from_xywh(0.0, 0.0, 100.0, 400.0),
    );
    assert_eq!(outcome, EventOutcome::ignored());
    assert_eq!(
        element.scroll_offset(),
        100.0,
        "a trackpad gesture end on an unbounded list must not spring latent state to zero",
    );
}

/// Audit C-076 pin: sub-half-pixel precise deltas must accumulate —
/// ten -0.2 px precision-wheel samples are ~2 px of real motion, not zero.
#[test]
fn lazy_vstack_sub_half_pixel_deltas_accumulate() {
    let mut element = build_lazy_for_momentum();
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 320.0);
    let start = Instant::now();
    let before = element.scroll_offset;

    for i in 0..10_u64 {
        let event = scroll_event_at(
            ScrollDelta::Pixels { x: 0.0, y: -0.2 },
            start + Duration::from_millis(i * 8),
        );
        crate::component::AnyElement::on_pointer_signal(&mut element, &event, bounds);
    }

    assert!(
        element.scroll_offset - before >= 1.5,
        "ten -0.2 px precise deltas must accumulate into ~2 px of scroll, got {}",
        element.scroll_offset - before
    );
}
