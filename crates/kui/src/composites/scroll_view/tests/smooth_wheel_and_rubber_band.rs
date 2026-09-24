//! Smooth-wheel tween + rubber-band stretch tests.

use super::support::*;

fn apply_trackpad(element: &mut ScrollViewElement, dy: f32, phase: TouchPhase, now: Instant) {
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
fn smooth_wheel_routes_lines_through_tween() {
    let physics = ScrollPhysics {
        smooth_wheel: true,
        ..ScrollPhysics::default()
    };
    let (mut element, bounds) = make_scroll_view_with_physics(physics);
    let now = Instant::now();
    let event = scroll_event_at(10.0, 10.0, ScrollDelta::Lines { x: 0.0, y: -3.0 }, now);
    let outcome = crate::component::AnyElement::on_pointer_signal(&mut element, &event, bounds);
    assert!(outcome.is_handled());
    // The tween path does NOT mutate scroll_offset directly.
    assert_eq!(element.scroll_offset().y, 0.0);
    assert!(element.momentum.is_tweening());
    // Target should be the destination offset (3 lines * 20 px = 60).
    assert_eq!(element.momentum.tween_target_y(), Some(60.0));
}

#[test]
fn smooth_wheel_off_keeps_step_apply() {
    let (mut element, bounds, _) = make_decay_ready_scroll_view();
    let now = Instant::now();
    let event = scroll_event_at(10.0, 10.0, ScrollDelta::Lines { x: 0.0, y: -3.0 }, now);
    crate::component::AnyElement::on_pointer_signal(&mut element, &event, bounds);
    // Default physics has smooth_wheel=false → direct apply.
    assert!(!element.momentum.is_tweening());
    assert_eq!(element.scroll_offset().y, 60.0);
}

#[test]
fn trackpad_samples_do_not_allocate_a_discrete_wheel_spec() {
    let physics = ScrollPhysics {
        smooth_wheel: true,
        ..ScrollPhysics::default()
    };
    let (mut element, _bounds) = make_scroll_view_with_physics(physics);
    let input = crate::input::ScrollInput {
        dx: 0.0,
        dy: -1.0,
        phase: TouchPhase::Moved,
        source: crate::input::ScrollSource::Trackpad,
        scale: 0.0,
    };
    let now = Instant::now();

    // Warm every non-spec branch before measuring the same ineligible source.
    let _ = element.apply_scroll(input, now);
    let _warm_thread_counter = crate::alloc_counter::AllocSnapshot::current_thread();
    let before = crate::alloc_counter::AllocSnapshot::current_thread();
    let _ = element.apply_scroll(input, now + Duration::from_millis(1));
    let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(
        delta.allocs, 0,
        "trackpad input must hit the cheap source guard before wheel spec resolution"
    );
}

#[test]
fn smooth_wheel_consecutive_clicks_retarget_tween() {
    let physics = ScrollPhysics {
        smooth_wheel: true,
        ..ScrollPhysics::default()
    };
    let (mut element, bounds) = make_scroll_view_with_physics(physics);
    let now = Instant::now();
    crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(10.0, 10.0, ScrollDelta::Lines { x: 0.0, y: -3.0 }, now),
        bounds,
    );
    crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(
            10.0,
            10.0,
            ScrollDelta::Lines { x: 0.0, y: -2.0 },
            now + Duration::from_millis(20),
        ),
        bounds,
    );
    // Two clicks of 60 + 40 = 100 px target.
    assert_eq!(element.momentum.tween_target_y(), Some(100.0));
}

#[test]
fn smooth_wheel_at_content_edge_is_ignored_without_an_overshooting_tween() {
    let physics = ScrollPhysics {
        smooth_wheel: true,
        rubber_band: true,
        ..ScrollPhysics::default()
    };
    let (mut element, bounds) = make_scroll_view_with_physics(physics);
    element.set_scroll_offset(ScrollOffset::new(0.0, 4_800.0));

    let outcome = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(
            10.0,
            10.0,
            ScrollDelta::Lines { x: 0.0, y: -3.0 },
            Instant::now(),
        ),
        bounds,
    );

    assert!(outcome.is_ignored());
    assert_eq!(element.scroll_offset().y, 4_800.0);
    assert!(!element.momentum.is_tweening());
}

#[test]
fn reduced_motion_snaps_smooth_wheel_input_to_its_clamped_step() {
    let physics = ScrollPhysics {
        smooth_wheel: true,
        ..ScrollPhysics::default()
    };
    let (mut element, bounds) = make_scroll_view_with_physics(physics);
    element.current_animation_policy = crate::animation::AnimationPolicy::ReducedMotion;

    let outcome = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(
            10.0,
            10.0,
            ScrollDelta::Lines { x: 0.0, y: -3.0 },
            Instant::now(),
        ),
        bounds,
    );

    assert!(outcome.is_handled());
    assert_eq!(element.scroll_offset().y, 60.0);
    assert!(!element.momentum.is_tweening());
}

#[test]
fn direct_wheel_input_interrupts_programmatic_tween_when_physics_is_disabled() {
    let (mut element, bounds) = make_scroll_view_with_physics(ScrollPhysics::disabled());
    element
        .set_scroll_offset_animated(
            ScrollOffset::new(0.0, 1_000.0),
            crate::animation::AnimationSpec::ease_out(Duration::from_millis(200)),
        )
        .expect("finite scroll animation");
    assert!(element.momentum.is_tweening());

    crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(
            10.0,
            10.0,
            ScrollDelta::Lines { x: 0.0, y: -1.0 },
            Instant::now(),
        ),
        bounds,
    );

    assert_eq!(element.scroll_offset().y, 20.0);
    assert!(!element.momentum.is_tweening());
}

#[test]
fn line_wheel_does_not_rubber_band_past_an_edge() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let (mut element, bounds) = make_scroll_view_with_physics(physics);

    let outcome = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(
            10.0,
            10.0,
            ScrollDelta::Lines { x: 0.0, y: 3.0 },
            Instant::now(),
        ),
        bounds,
    );

    assert!(outcome.is_ignored());
    assert_eq!(element.scroll_offset().y, 0.0);
}

#[test]
fn precision_wheel_does_not_rubber_band_past_an_edge() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let (mut element, bounds) = make_scroll_view_with_physics(physics);

    let outcome = crate::component::AnyElement::on_pointer_signal(
        &mut element,
        &scroll_event_at(
            10.0,
            10.0,
            ScrollDelta::Pixels { x: 0.0, y: 50.0 },
            Instant::now(),
        ),
        bounds,
    );

    assert!(outcome.is_ignored());
    assert_eq!(element.scroll_offset().y, 0.0);
}

#[test]
fn rubber_band_lets_offset_stretch_past_top_edge() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let (mut element, _bounds) = make_scroll_view_with_physics(physics);
    let now = Instant::now();
    // Drag past the top edge.
    apply_trackpad(&mut element, 50.0, TouchPhase::Moved, now);
    // Without rubber-band the offset would clamp to 0; with it, we stretch.
    assert!(
        element.scroll_offset().y < 0.0,
        "expected stretch past top edge, got {}",
        element.scroll_offset().y
    );
}

#[test]
fn rubber_band_resists_further_pull_as_stretch_grows() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let (mut element, _bounds) = make_scroll_view_with_physics(physics);
    let now = Instant::now();
    // First pull at the edge: full delta should apply.
    apply_trackpad(&mut element, 50.0, TouchPhase::Moved, now);
    let after_first = element.scroll_offset().y;
    // Second pull while already stretched: tapered delta.
    apply_trackpad(
        &mut element,
        50.0,
        TouchPhase::Moved,
        now + Duration::from_millis(16),
    );
    let after_second = element.scroll_offset().y;
    let first_stretch = after_first.abs();
    let second_stretch = (after_second - after_first).abs();
    assert!(
        second_stretch < first_stretch,
        "second pull (Δ={second_stretch}) should be smaller than first (Δ={first_stretch})"
    );
}

#[test]
fn rubber_band_springs_back_on_ended() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let (mut element, _bounds) = make_scroll_view_with_physics(physics);
    let now = Instant::now();
    apply_trackpad(&mut element, 30.0, TouchPhase::Started, now);
    apply_trackpad(
        &mut element,
        30.0,
        TouchPhase::Moved,
        now + Duration::from_millis(16),
    );
    assert!(element.scroll_offset().y < 0.0);
    // Release while stretched: spring-back tween should kick in.
    apply_trackpad(
        &mut element,
        0.0,
        TouchPhase::Ended,
        now + Duration::from_millis(32),
    );
    assert!(
        element.momentum.is_tweening(),
        "rubber-band Ended should kick a spring-back tween"
    );
    assert_eq!(element.momentum.tween_target_y(), Some(0.0));
}

#[test]
fn rubber_band_cancel_recovers_synchronously_without_momentum() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let (mut element, _bounds) = make_scroll_view_with_physics(physics);
    let now = Instant::now();
    apply_trackpad(&mut element, 0.0, TouchPhase::Started, now);
    apply_trackpad(
        &mut element,
        50.0,
        TouchPhase::Moved,
        now + Duration::from_millis(16),
    );
    assert!(element.scroll_offset().y < 0.0);
    assert!(element.cached_child_bounds[0].origin.y > 0.0);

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

    assert_eq!(element.scroll_offset().y, 0.0);
    assert_eq!(element.cached_child_bounds[0].origin.y, 0.0);
    assert!(!element.momentum.is_active());
    assert!(!element.momentum.is_tweening());
    assert!(outcome.needs_hit_test());
}

#[test]
fn rubber_band_cancel_recovers_while_scrollbar_drag_owns_surface() {
    let physics = ScrollPhysics {
        rubber_band: true,
        max_overscroll: 100.0,
        ..ScrollPhysics::default()
    };
    let (mut element, _bounds) = make_scroll_view_with_physics(physics);
    let now = Instant::now();
    apply_trackpad(&mut element, 0.0, TouchPhase::Started, now);
    apply_trackpad(
        &mut element,
        50.0,
        TouchPhase::Moved,
        now + Duration::from_millis(16),
    );
    assert!(element.scroll_offset().y < 0.0);
    element.set_activity(ScrollActivity::ScrollbarDrag {
        axis: crate::layout::Axis::Vertical,
    });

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

    assert_eq!(element.scroll_offset().y, 0.0);
    assert_eq!(element.cached_child_bounds[0].origin.y, 0.0);
    assert!(!element.momentum.is_active());
    assert!(outcome.needs_hit_test());
    assert!(element.activity.is_user_drag());
}
