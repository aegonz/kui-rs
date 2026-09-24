//! scroll_to_animated + scrollbar fade behavior tests.

use super::support::*;

fn pump_scroll(element: &mut ScrollViewElement, binding: &Arc<SchedulerBinding>, instant: Instant) {
    pump(binding, instant);
    element.consume_momentum_updates(instant);
}

#[test]
fn scroll_to_animated_kicks_tween_to_target() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    element
        .scroll_to_animated(
            Point::new(0.0, 600.0),
            AnimationSpec::ease_out(Duration::from_millis(200)),
        )
        .expect("finite scroll animation");
    assert!(element.momentum.is_tweening());
    // Target is "make 600 visible" — viewport=200 so target.y = 600 - 200 = 400.
    assert_eq!(element.momentum.tween_target_y(), Some(400.0));
}

#[test]
fn scroll_to_top_animated_targets_zero() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    element.scroll_offset = ScrollOffset::new(0.0, 1000.0);
    element
        .scroll_to_top_animated(AnimationSpec::ease_out(Duration::from_millis(200)))
        .expect("finite scroll animation");
    assert!(element.momentum.is_tweening());
    assert_eq!(element.momentum.tween_target_y(), Some(0.0));
}

#[test]
fn set_scroll_offset_animated_clamps_target() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    // 5000 px content, 200 px viewport → max_y = 4800.
    element
        .set_scroll_offset_animated(
            ScrollOffset::new(0.0, 99_999.0),
            AnimationSpec::ease_out(Duration::from_millis(200)),
        )
        .expect("finite scroll animation");
    assert_eq!(element.momentum.tween_target_y(), Some(4800.0));
}

#[test]
fn programmatic_spring_scroll_overshoots_and_settles_exactly() {
    let (mut element, _, start, binding) = make_decay_ready_scroll_view_with_binding();
    let spring = crate::animation::Spring::from_response_damping_ratio(0.35, 0.35)
        .expect("valid underdamped spring");
    element
        .set_scroll_offset_animated(ScrollOffset::new(0.0, 400.0), AnimationSpec::spring(spring))
        .expect("finite spring scroll");

    pump_scroll(&mut element, &binding, start);
    let mut overshot = false;
    for millis in (20..=1_000).step_by(20) {
        pump_scroll(
            &mut element,
            &binding,
            start + Duration::from_millis(millis),
        );
        overshot |= element.scroll_offset().y > 400.0;
    }
    assert!(overshot, "the authored underdamped spring must overshoot");

    pump_scroll(&mut element, &binding, start + Duration::from_secs(10));
    assert_eq!(element.scroll_offset().y, 400.0);
    assert!(!element.momentum.is_active());
}

#[test]
fn keyframe_scroll_maps_frames_into_offset_range() {
    let (mut element, _, start, binding) = make_decay_ready_scroll_view_with_binding();
    let track = crate::animation::Keyframes::linear([
        (Duration::ZERO, 0.0),
        (Duration::from_millis(100), 0.25),
        (Duration::from_millis(200), 1.0),
    ])
    .expect("valid keyframes");
    element
        .set_scroll_offset_animated(
            ScrollOffset::new(0.0, 400.0),
            AnimationSpec::keyframes(track),
        )
        .expect("finite keyframe scroll");

    pump_scroll(&mut element, &binding, start);
    pump_scroll(&mut element, &binding, start + Duration::from_millis(100));
    assert!((element.scroll_offset().y - 100.0).abs() < 1e-3);
}

#[test]
fn sequence_scroll_hits_explicit_intermediate_offset() {
    let (mut element, _, start, binding) = make_decay_ready_scroll_view_with_binding();
    let sequence = AnimationSpec::sequence([
        crate::animation::AnimationStep::new(
            0.25,
            AnimationSpec::linear(Duration::from_millis(100)),
        )
        .expect("finite first step"),
        crate::animation::AnimationStep::new(
            1.0,
            AnimationSpec::linear(Duration::from_millis(100)),
        )
        .expect("finite terminal step"),
    ])
    .expect("valid sequence");
    element
        .set_scroll_offset_animated(ScrollOffset::new(0.0, 400.0), sequence)
        .expect("finite sequence scroll");

    pump_scroll(&mut element, &binding, start);
    pump_scroll(&mut element, &binding, start + Duration::from_millis(100));
    assert!((element.scroll_offset().y - 100.0).abs() < 1e-3);
}

#[test]
fn delayed_scroll_remains_stationary_before_delay() {
    let (mut element, _, start, binding) = make_decay_ready_scroll_view_with_binding();
    let delayed = AnimationSpec::linear(Duration::from_millis(100))
        .delay(Duration::from_millis(100))
        .expect("finite delay");
    element
        .set_scroll_offset_animated(ScrollOffset::new(0.0, 400.0), delayed)
        .expect("finite delayed scroll");

    pump_scroll(&mut element, &binding, start);
    pump_scroll(&mut element, &binding, start + Duration::from_millis(50));
    assert_eq!(element.scroll_offset().y, 0.0);
    pump_scroll(&mut element, &binding, start + Duration::from_millis(150));
    assert!((element.scroll_offset().y - 200.0).abs() < 1e-3);
}

#[test]
fn reduced_motion_programmatic_scroll_snaps() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    element.current_animation_policy = crate::animation::AnimationPolicy::ReducedMotion;
    element
        .set_scroll_offset_animated(
            ScrollOffset::new(0.0, 400.0),
            AnimationSpec::linear(Duration::from_secs(1)),
        )
        .expect("finite scroll animation");

    assert_eq!(element.scroll_offset().y, 400.0);
    assert!(!element.momentum.is_active());
}

#[test]
fn infinite_spec_is_rejected_for_finite_scroll_command() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    let forever = AnimationSpec::linear(Duration::from_millis(100))
        .repeat_forever(true)
        .expect("repeatable finite child");

    let error = element
        .set_scroll_offset_animated(ScrollOffset::new(0.0, 400.0), forever)
        .expect_err("finite scroll commands must reject infinite specs");

    assert_eq!(
        error,
        crate::animation::AnimationSpecError::InfiniteAnimationNotAllowed
    );
    assert_eq!(element.scroll_offset().y, 0.0);
    assert!(!element.momentum.is_active());
}

#[test]
fn scrollbar_fade_pulses_to_one_on_offset_change() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    let binding = attach_scrollbar_animators(&mut element);
    let t0 = binding.current_frame_time();
    // Initial state: rest opacity = 0 for Auto.
    assert_eq!(element.scrollbar_opacity.value(), 0.0);
    element.note_scroll_change(t0);
    // Anchor frame: the fade ticker anchors its epoch to the first frame
    // that fires it (lazy epoch), reporting elapsed 0 here.
    pump(&binding, t0);
    // Pulses target to 1.0; mid-fade-in we should see >0.
    pump(&binding, t0 + Duration::from_millis(60));
    let v = element.scrollbar_opacity.value();
    assert!(v > 0.0 && v <= 1.0, "expected 0..=1 mid-fade, got {v}");
}

#[test]
fn scroll_activity_moves_one_idle_fade_deadline_forward() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    let t0 = Instant::now();

    element.note_scroll_change(t0);
    let first = element.shared.lock().idle_fade_deadline;
    assert_eq!(first, Some(t0 + SCROLLBAR_IDLE_DELAY));
    // These unit elements have no mounted runtime, so no background task is
    // spawned. The shared deadline still models the production debounce:
    // another scroll sample extends the same idle window in place.
    assert!(element.scrollbar_idle_handle.is_none());

    let next_scroll = t0 + Duration::from_millis(100);
    element.note_scroll_change(next_scroll);
    assert_eq!(
        element.shared.lock().idle_fade_deadline,
        Some(next_scroll + SCROLLBAR_IDLE_DELAY)
    );
}

#[test]
fn scrollbar_fade_returns_to_zero_after_idle_delay() {
    let (mut element, _, _) = make_decay_ready_scroll_view();
    let binding = attach_scrollbar_animators(&mut element);
    let t0 = binding.current_frame_time();
    element.note_scroll_change(t0);
    // Anchor frame (lazy epoch: the fade-in ticker reports elapsed 0 on
    // its first fire), then pump past the fade-in so the controller
    // settles at 1.0 before we kick the fade-out. Otherwise the
    // fade-out's `current` value is read from the still-in-progress
    // fade-in.
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(200));
    // Simulate the idle-fade recurring firing: in production the
    // 700 ms recurring's closure sets this flag and calls
    // `SchedulerBinding::request_layout_pass()`. The test pokes the
    // flag directly so the next `tick_scrollbar_fade` kicks the
    // outbound animation without needing to drive a real recurring.
    let idle_fired_at = t0 + Duration::from_millis(720);
    pump(&binding, idle_fired_at);
    element.shared.lock().idle_fade_pending = true;
    element.tick_scrollbar_fade(idle_fired_at);
    // Anchor the fade-out ticker (lazy epoch), then sample well past the
    // fade-out duration: opacity should be 0.
    pump(&binding, idle_fired_at);
    pump(&binding, idle_fired_at + Duration::from_millis(500));
    let v = element.scrollbar_opacity.value();
    assert!(v.abs() < 1e-3, "expected ~0 after fade-out, got {v}");
}

#[test]
fn always_visible_scrollbar_keeps_full_opacity() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = ScrollView::vertical(Empty).scrollbar_visibility(ScrollbarVisibility::Always);
    let element = view.build(&mut build_ctx);
    // No need to attach a scheduler — the rest-state tween's `end`
    // is 1.0 (matches `scrollbar_rest_opacity(Always)`), so `value()`
    // returns 1.0 without driving any frames.
    assert_eq!(element.scrollbar_opacity.value(), 1.0);
}
