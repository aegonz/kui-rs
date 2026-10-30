//! ScrollView scrollbar animation tests (was: mod scrollbar_animation).

use super::support::*;

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::{
    SCROLLBAR_EXPAND_OUT, SCROLLBAR_FADE_IN, SCROLLBAR_FADE_OUT, SCROLLBAR_IDLE_DELAY,
};
use crate::animation::{AnimationChannel, AnimationPolicy};
use crate::layout::Axis;
use crate::scheduler::SchedulerBinding;

fn build_always_visible_vertical() -> (ScrollViewElement, Rect, Arc<SchedulerBinding>) {
    build_vertical(ScrollbarVisibility::Always)
}

fn build_vertical(
    visibility: ScrollbarVisibility,
) -> (ScrollViewElement, Rect, Arc<SchedulerBinding>) {
    let (element, bounds, binding, _registry) = build_vertical_with_registry(visibility);
    (element, bounds, binding)
}

/// [`build_vertical`], with the dirty registry the animators' value
/// listeners mark.
fn build_vertical_with_registry(
    visibility: ScrollbarVisibility,
) -> (
    ScrollViewElement,
    Rect,
    Arc<SchedulerBinding>,
    Arc<DirtyRegistry>,
) {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::new(RectView::new().fill(Color::BLACK).size(300.0, 2000.0))
        .scrollbar_visibility(visibility);
    let mut element = view.build(&mut build_ctx);
    // layout-v2: single-pass `layout` both measures and positions children,
    // so the scrollbar slot's cached bounds are populated here — the old
    // explicit `layout_children` pass is gone.
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
    let (binding, registry) = attach_scrollbar_animators_with_registry(&mut element);
    (element, bounds, binding, registry)
}

/// Force the hover flag on the vertical axis and tick the
/// fade/expand logic so the animation kicks in.
fn force_hover_and_tick(element: &mut ScrollViewElement, now: Instant) {
    element.shared.lock().hover_axis = Some(Axis::Vertical);
    element.tick_scrollbar_fade(now);
}

/// Hover shows at once: the layout that finds the pointer on the bar snaps
/// the strip to its expanded width and lights the track. An eased hover-in
/// would draw the bar at rest in the frame that hovered it, so the hover
/// would show only in later frames.
#[test]
fn hover_snaps_the_strip_wide_and_the_track_lit_in_the_hovering_layout() {
    let (mut element, _bounds, binding) = build_always_visible_vertical();
    let style = element.scrollbar_style().clone();
    let t0 = binding.current_frame_time();
    let rest = element.scrollbar_strip_thickness.value();
    assert!(
        (rest - style.thickness).abs() < f32::EPSILON,
        "rest strip = {rest}, expected {}",
        style.thickness
    );
    assert!(element.scrollbar_track_alpha.value().abs() < f32::EPSILON);

    force_hover_and_tick(&mut element, t0);

    let strip = element.scrollbar_strip_thickness.value();
    assert!(
        (strip - style.thickness_expanded).abs() < f32::EPSILON,
        "hovered strip = {strip}, expected {} at once",
        style.thickness_expanded
    );
    let alpha = element.scrollbar_track_alpha.value();
    assert!(
        (alpha - 1.0).abs() < f32::EPSILON,
        "hovered track alpha = {alpha}, expected 1.0 at once"
    );
    assert_eq!(
        binding.registration_stats().firing(),
        0,
        "a hover that shows at once runs no animation frames"
    );
}

/// An `Auto` bar at rest is transparent; hovering it makes it opaque in the
/// same layout, with no fade-in frames.
#[test]
fn hover_snaps_an_auto_scrollbar_opaque_in_the_hovering_layout() {
    let (mut element, _bounds, binding) = build_vertical(ScrollbarVisibility::Auto);
    let t0 = binding.current_frame_time();
    assert!(
        element.scrollbar_opacity.value().abs() < f32::EPSILON,
        "precondition: an Auto bar at rest is transparent"
    );

    force_hover_and_tick(&mut element, t0);

    let opacity = element.scrollbar_opacity.value();
    assert!(
        (opacity - 1.0).abs() < f32::EPSILON,
        "hovered opacity = {opacity}, expected 1.0 at once"
    );
    assert_eq!(
        binding.registration_stats().firing(),
        0,
        "a hover that shows at once runs no fade-in frames"
    );
}

/// A hover that reaches an `Auto` bar while a scroll's fade-in still runs
/// makes it opaque in the hovering layout too. The fade-in already aims at
/// 1.0, so the target alone does not call for the snap; left running, it
/// would draw the hovered bar translucent in the frame that hovers it, where
/// a fresh build draws it opaque.
#[test]
fn hover_completes_a_running_scroll_fade_in_in_the_hovering_layout() {
    let (mut element, _bounds, binding, registry) =
        build_vertical_with_registry(ScrollbarVisibility::Auto);
    let t0 = binding.current_frame_time();
    element.note_scroll_change(t0);
    // Anchor frame (lazy epoch), then half the fade-in.
    pump(&binding, t0);
    let mid = t0 + SCROLLBAR_FADE_IN / 2;
    pump(&binding, mid);
    let fading = element.scrollbar_opacity.value();
    assert!(
        fading > 0.0 && fading < 1.0 && element.scrollbar_opacity.is_animating(),
        "precondition: the scroll's fade-in is under way ({fading})"
    );
    registry.clear();

    force_hover_and_tick(&mut element, mid);

    let opacity = element.scrollbar_opacity.value();
    assert!(
        (opacity - 1.0).abs() < f32::EPSILON,
        "hovered opacity = {opacity}, expected 1.0 at once"
    );
    assert!(
        !element.scrollbar_opacity.is_animating(),
        "the hover stops the fade-in at the hovered value"
    );
    assert_eq!(
        binding.registration_stats().firing(),
        0,
        "nothing animates on after the hover"
    );
    assert!(
        !registry.has_dirty(),
        "the snap marks nothing for a next frame (paint-only: {:?})",
        registry.drain_paint_only()
    );
}

/// A hover that comes back after an earlier one has eased out snaps the bar
/// without marking the scroll view. The layout that snaps the bar paints
/// it in that frame; a mark made after the frame's rebuild would wait for
/// the next frame, which would draw the same bar again.
#[test]
fn a_hover_snap_after_an_eased_leave_marks_nothing_for_a_next_frame() {
    let (mut element, _bounds, binding, registry) =
        build_vertical_with_registry(ScrollbarVisibility::Auto);
    let style = element.scrollbar_style().clone();
    let t0 = binding.current_frame_time();
    force_hover_and_tick(&mut element, t0);

    // Leave: the strip and the track ease back, and the bar fades out
    // once the idle deadline fires. Run every one of them to its end.
    element.shared.lock().hover_axis = None;
    element.tick_scrollbar_fade(t0);
    pump(&binding, t0);
    pump(&binding, t0 + SCROLLBAR_EXPAND_OUT * 2);
    let idle = t0 + SCROLLBAR_IDLE_DELAY;
    pump(&binding, idle);
    element.tick_scrollbar_fade(idle);
    pump(&binding, idle);
    pump(&binding, idle + SCROLLBAR_FADE_OUT * 2);
    assert!(
        (element.scrollbar_strip_thickness.value() - style.thickness).abs() < f32::EPSILON
            && element.scrollbar_track_alpha.value().abs() < f32::EPSILON
            && element.scrollbar_opacity.value().abs() < f32::EPSILON,
        "precondition: the bar is back at rest"
    );
    assert_eq!(
        binding.registration_stats().firing(),
        0,
        "precondition: nothing animates"
    );
    registry.clear();

    let later = idle + SCROLLBAR_FADE_OUT * 4;
    force_hover_and_tick(&mut element, later);

    assert!(
        (element.scrollbar_opacity.value() - 1.0).abs() < f32::EPSILON
            && (element.scrollbar_strip_thickness.value() - style.thickness_expanded).abs()
                < f32::EPSILON
            && (element.scrollbar_track_alpha.value() - 1.0).abs() < f32::EPSILON,
        "the second hover shows at once too"
    );
    assert!(
        !registry.has_dirty(),
        "the snap marks nothing for a next frame (paint-only: {:?})",
        registry.drain_paint_only()
    );
}

#[test]
fn leaving_hover_animates_back_to_rest_thickness() {
    let (mut element, _bounds, binding) = build_always_visible_vertical();
    let style = element.scrollbar_style().clone();
    let t0 = binding.current_frame_time();
    force_hover_and_tick(&mut element, t0);
    // The hover snapped the bar to its hovered state; a frame later the
    // pointer leaves it.
    let post = t0 + Duration::from_millis(8);
    pump(&binding, post);
    // Leave hover and tick again.
    element.shared.lock().hover_axis = None;
    element.tick_scrollbar_fade(post);
    assert!(
        (element.scrollbar_strip_thickness.target() - style.thickness).abs() < f32::EPSILON,
        "leave-hover should retarget strip back to rest thickness"
    );
    assert!(
        element.scrollbar_track_alpha.target().abs() < f32::EPSILON,
        "leave-hover should retarget track alpha back to 0"
    );
    // Unlike the hover-in, the way back eases: halfway through, the strip
    // and the track sit between their hovered and rest values.
    pump(&binding, post);
    pump(&binding, post + SCROLLBAR_EXPAND_OUT / 2);
    let mid_strip = element.scrollbar_strip_thickness.value();
    assert!(
        mid_strip > style.thickness && mid_strip < style.thickness_expanded,
        "mid collapse: {mid_strip} between {} and {}",
        style.thickness,
        style.thickness_expanded
    );
    let mid_alpha = element.scrollbar_track_alpha.value();
    assert!(
        mid_alpha > 0.0 && mid_alpha < 1.0,
        "mid track fade-out = {mid_alpha}, expected (0,1)"
    );
}

#[test]
fn hit_test_slot_stays_at_thickness_expanded_independent_of_animation() {
    let (element, _bounds, _binding) = build_always_visible_vertical();
    let style = element.scrollbar_style().clone();
    let slot_idx = element
        .scrollbar_slot(Axis::Vertical)
        .expect("vertical slot");
    let slot = element.cached_child_bounds()[slot_idx];
    // At rest, the painted strip is at `thickness` but the slot
    // (hit-test hot-zone) is pinned to `thickness_expanded`.
    assert!(
        (slot.width() - style.thickness_expanded).abs() < f32::EPSILON,
        "slot width = {}, expected {}",
        slot.width(),
        style.thickness_expanded
    );
}

#[test]
fn animation_policy_disabled_snaps_scrollbar_animations() {
    // Build with AnimationPolicy::Disabled installed in the env.
    let mut env = Environment::new();
    env.insert(AnimationPolicy::Disabled);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::new(RectView::new().fill(Color::BLACK).size(300.0, 2000.0))
        .scrollbar_visibility(ScrollbarVisibility::Always);
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    let binding = attach_scrollbar_animators(&mut element);
    let style = element.scrollbar_style().clone();
    let t0 = binding.current_frame_time();
    element.shared.lock().hover_axis = Some(Axis::Vertical);
    element.tick_scrollbar_fade(t0);
    // Disabled policy makes the effective animation duration zero.
    // Pump a single frame so the controller settles immediately.
    pump(&binding, t0 + Duration::from_nanos(1));
    let strip = element.scrollbar_strip_thickness.value();
    let alpha = element.scrollbar_track_alpha.value();
    assert!(
        (strip - style.thickness_expanded).abs() < f32::EPSILON,
        "disabled policy: expected snap to {}, got {strip}",
        style.thickness_expanded
    );
    assert!(
        (alpha - 1.0).abs() < f32::EPSILON,
        "disabled policy: expected track alpha 1.0, got {alpha}"
    );
}

#[test]
fn animation_policy_reduced_motion_snaps_layout_keeps_opacity() {
    // Strip thickness is a Layout-channel animation and snaps under
    // ReducedMotion. Track alpha is Opacity-channel and is shortened but
    // still tweens. Hover-in snaps under every policy, so the channels
    // differ on the way back, when the pointer leaves the bar.
    let mut env = Environment::new();
    env.insert(AnimationPolicy::ReducedMotion);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::new(RectView::new().fill(Color::BLACK).size(300.0, 2000.0))
        .scrollbar_visibility(ScrollbarVisibility::Always);
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    let binding = attach_scrollbar_animators(&mut element);
    let style = element.scrollbar_style().clone();
    let t0 = binding.current_frame_time();
    element.shared.lock().hover_axis = Some(Axis::Vertical);
    element.tick_scrollbar_fade(t0);
    element.shared.lock().hover_axis = None;
    element.tick_scrollbar_fade(t0);
    // Layout-channel snap: pump a frame; controller's effective
    // duration is zero so it settles immediately.
    pump(&binding, t0 + Duration::from_nanos(1));
    let strip = element.scrollbar_strip_thickness.value();
    assert!(
        (strip - style.thickness).abs() < f32::EPSILON,
        "ReducedMotion (Layout): expected snap back to {}, got {strip}",
        style.thickness
    );
    // Opacity-channel still tweens, just briefly. The pump above anchored
    // the tween's epoch (elapsed 0); halfway through the 100 ms
    // ReducedMotion cap the track sits strictly between lit and gone. A
    // channel that snapped would read 0, and a leave that started no
    // tween would still read 1.
    pump(&binding, t0 + Duration::from_millis(50));
    let alpha = element.scrollbar_track_alpha.value();
    assert!(
        alpha > 0.0 && alpha < 1.0,
        "ReducedMotion (Opacity): track should still tween out, got {alpha}"
    );
}

// ====================================================================
// All scrollbar visual ticks ride the paint-only dirty path (audit H9)
// ====================================================================

fn assert_animator_tick_is_paint_only(
    animator: &mut crate::animation::AnimatedField<f32>,
    target: f32,
    host_id: crate::interaction::ElementId,
    binding: &Arc<SchedulerBinding>,
    registry: &Arc<DirtyRegistry>,
) {
    let before = animator.value();
    assert_ne!(before, target, "test target must advance the animator");
    registry.clear();

    animator.set_target(
        target,
        AnimationSpec::linear(Duration::from_millis(200))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
    );
    let t0 = binding.current_frame_time();
    pump(binding, t0);
    pump(binding, t0 + Duration::from_millis(100));

    assert_ne!(
        animator.value(),
        before,
        "the animator must advance before its dirty routing is asserted"
    );
    assert!(
        !registry.is_dirty(host_id),
        "a scrollbar visual tick must not request rebuild"
    );
    assert!(
        !registry.has_layout_changed(),
        "a scrollbar visual tick must not request layout"
    );
    assert!(
        registry.drain_paint_only().contains(&host_id),
        "a scrollbar visual tick must request paint"
    );
    assert_eq!(
        binding.registration_stats().layout,
        0,
        "scrollbar visual controllers must never register as layout-affecting"
    );
}

#[test]
fn all_scrollbar_animators_are_paint_only() {
    let (mut opacity_element, _) = make_interactive_vertical_scroll();
    let opacity_id = opacity_element.id;
    let (opacity_binding, opacity_registry) =
        attach_scrollbar_animators_with_registry(&mut opacity_element);
    assert_animator_tick_is_paint_only(
        &mut opacity_element.scrollbar_opacity,
        0.25,
        opacity_id,
        &opacity_binding,
        &opacity_registry,
    );

    let (mut thickness_element, _) = make_interactive_vertical_scroll();
    let thickness_id = thickness_element.id;
    let expanded = thickness_element.scrollbar_style().thickness_expanded;
    let (thickness_binding, thickness_registry) =
        attach_scrollbar_animators_with_registry(&mut thickness_element);
    assert_animator_tick_is_paint_only(
        &mut thickness_element.scrollbar_strip_thickness,
        expanded,
        thickness_id,
        &thickness_binding,
        &thickness_registry,
    );

    let (mut track_element, _) = make_interactive_vertical_scroll();
    let track_id = track_element.id;
    let (track_binding, track_registry) =
        attach_scrollbar_animators_with_registry(&mut track_element);
    assert_animator_tick_is_paint_only(
        &mut track_element.scrollbar_track_alpha,
        1.0,
        track_id,
        &track_binding,
        &track_registry,
    );
}

#[test]
fn animated_field_detach_stops_old_scheduler_and_remounts_cleanly() {
    let t0 = Instant::now();
    let old_clock = Arc::new(FakeAnimationClock::new(t0));
    let old_tx = crate::app::wake::WakeSlot::new();
    let old_binding = SchedulerBinding::new(old_clock as Arc<dyn AnimationClock>, old_tx);
    let old_registry = Arc::new(DirtyRegistry::new());
    let host_id = crate::interaction::ElementId::new();
    let mut animator = crate::animation::AnimatedField::new(0.0);
    animator.attach_explicit(
        &old_binding,
        Some((Arc::clone(&old_registry), host_id)),
        crate::frame::Lane::Paint,
        crate::frame::Activity::Essential,
    );
    animator.set_target(
        1.0,
        AnimationSpec::linear(Duration::from_millis(200))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
    );
    assert_eq!(old_binding.registration_stats().firing(), 1);
    pump(&old_binding, t0);
    pump(&old_binding, t0 + Duration::from_millis(50));
    assert!(old_registry.drain_paint_only().contains(&host_id));

    animator.detach();
    assert_eq!(
        old_binding.registration_stats().firing(),
        0,
        "detaching must unregister the old scheduler ticker immediately"
    );
    old_registry.clear();
    pump(&old_binding, t0 + Duration::from_millis(100));
    assert!(
        old_registry.drain_paint_only().is_empty(),
        "the old registry must receive no marks after detach"
    );

    let remount_time = t0 + Duration::from_millis(150);
    let new_clock = Arc::new(FakeAnimationClock::new(remount_time));
    let new_tx = crate::app::wake::WakeSlot::new();
    let new_binding = SchedulerBinding::new(new_clock as Arc<dyn AnimationClock>, new_tx);
    let new_registry = Arc::new(DirtyRegistry::new());
    animator.attach_explicit(
        &new_binding,
        Some((Arc::clone(&new_registry), host_id)),
        crate::frame::Lane::Paint,
        crate::frame::Activity::Essential,
    );
    animator.set_target(
        0.5,
        AnimationSpec::linear(Duration::from_millis(200))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
    );
    pump(&new_binding, remount_time);
    pump(&new_binding, remount_time + Duration::from_millis(50));

    assert!(new_registry.drain_paint_only().contains(&host_id));
    assert!(old_registry.drain_paint_only().is_empty());
    animator.detach();
    assert_eq!(new_binding.registration_stats().firing(), 0);
}

/// Mount a freshly-built scroll view through the blessed walk so the
/// three animation fields attach via the production `attach` path
/// (`Lifecycle::on_mount` installs their paint-only listeners), against a
/// [`FakeAnimationClock`]-backed binding and a caller-visible dirty registry.
fn mounted_scroll_view() -> (
    ScrollViewElement,
    Arc<SchedulerBinding>,
    Arc<DirtyRegistry>,
    tokio::runtime::Runtime,
    Instant,
    Arc<crate::app::wake::WakeSlot>,
) {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let view = ScrollView::new(RectView::new().fill(Color::BLACK).size(300.0, 2000.0))
        .scrollbar_visibility(ScrollbarVisibility::Always);
    let mut element = view.build(&mut build_ctx);

    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0));
    let tx = crate::app::wake::WakeSlot::new();
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, Arc::clone(&tx));
    let registry = Arc::new(DirtyRegistry::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut mount_ctx =
        crate::lifecycle::MountContext::new(runtime.handle().clone(), Arc::clone(&binding))
            .with_dirty_registry(Arc::clone(&registry));
    crate::reconciler::Reconciler::mount_tree(&mut element, &mut mount_ctx);

    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    (element, binding, registry, runtime, t0, tx)
}

/// Audit H9: all scrollbar animator values feed `render()` through the shared
/// mirror, never layout, so every tick must mark the host **paint-only**, not
/// rebuild-dirty. The rebuild route ran recompose + reconcile + layout per
/// tick of every scrollbar animation.
#[test]
fn scrollbar_fade_tick_marks_paint_only_not_rebuild() {
    let (mut element, binding, registry, _runtime, t0, _wake) = mounted_scroll_view();
    let host_id = element.id;
    let _ = registry.drain_all();

    element.scrollbar_track_alpha.set_target(
        1.0,
        AnimationSpec::linear(Duration::from_millis(200))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
    );
    // Anchor frame (lazy epoch), then advance so the value listener fires.
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(100));
    assert!(
        element.scrollbar_track_alpha.value() > 1e-3,
        "track-alpha fade must have advanced"
    );

    assert!(
        !registry.is_dirty(host_id),
        "render-only fade tick must not mark the host rebuild-dirty"
    );
    let paint = registry.drain_paint_only();
    assert!(
        paint.contains(&host_id),
        "render-only fade tick must mark the host paint-only"
    );
}

/// Companion guard: the hit-test slot is fixed at `thickness_expanded`; the
/// animated strip thickness affects paint only and must not relayout a Table
/// coordination ancestor on every hover-animation tick.
#[test]
fn strip_thickness_tick_marks_paint_only_without_layout() {
    let (mut element, binding, registry, _runtime, t0, _wake) = mounted_scroll_view();
    let host_id = element.id;
    let _ = registry.drain_all();

    let expanded = element.scrollbar_style().thickness_expanded;
    element.scrollbar_strip_thickness.set_target(
        expanded,
        AnimationSpec::linear(Duration::from_millis(200))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Layout),
    );
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(100));

    assert!(
        !registry.is_dirty(host_id),
        "strip-thickness ticks must not recompose the host"
    );
    assert!(
        !registry.has_layout_changed(),
        "painted strip thickness must not request layout"
    );
    assert!(registry.drain_paint_only().contains(&host_id));
    assert_eq!(binding.registration_stats().layout, 0);
}

/// PERF-07 and STATE-04: the idle fade is a Layout-lane deadline registration
/// on the ScrollView. Once it has fired and paused, new scroll activity
/// re-aims the same registration.
#[test]
fn a_fired_idle_fade_registration_is_re_aimed_by_new_scroll_activity() {
    let (mut element, binding, _registry, _runtime, t0, _wake) = mounted_scroll_view();
    element.scrollbar_visibility = ScrollbarVisibility::Auto;
    element.shared.lock().visibility = ScrollbarVisibility::Auto;
    element.note_scroll_change(t0);
    assert!(
        element
            .scrollbar_idle_handle
            .as_ref()
            .is_some_and(crate::scheduler::FrameRegistration::is_active),
        "scroll activity arms the idle fade"
    );
    let deadline = t0 + crate::composites::scroll_view::SCROLLBAR_IDLE_DELAY;
    let fired = binding.fire_at(deadline);
    assert_eq!(
        fired.layout_targets,
        vec![element.id],
        "the fade re-lays only this ScrollView"
    );
    assert!(element.shared.lock().idle_fade_pending);
    assert!(
        !element
            .scrollbar_idle_handle
            .as_ref()
            .expect("the fired registration is kept")
            .is_active()
    );
    element.note_scroll_change(deadline);
    assert!(
        element
            .scrollbar_idle_handle
            .as_ref()
            .expect("kept")
            .is_active(),
        "new activity re-aims the same registration"
    );
    assert!(!element.shared.lock().idle_fade_pending);
}

/// F-1: the idle fade starts in the frame that starts at its deadline, also
/// when that frame's slot began before it. Compared against V(k), the
/// deadline would read as ahead, and the registration would park on it and
/// fire again in the next slot.
#[test]
fn the_idle_fade_starts_in_a_frame_that_starts_at_its_deadline_mid_slot() {
    let (mut element, binding, _registry, _runtime, t0, _wake) = mounted_scroll_view();
    element.scrollbar_visibility = ScrollbarVisibility::Auto;
    element.shared.lock().visibility = ScrollbarVisibility::Auto;
    element.note_scroll_change(t0);
    let deadline = t0 + crate::composites::scroll_view::SCROLLBAR_IDLE_DELAY;
    let fired = binding.fire_mid_slot(deadline - Duration::from_millis(3), deadline);
    assert_eq!(fired.layout_targets, vec![element.id]);
    assert!(
        element.shared.lock().idle_fade_pending,
        "the deadline passed at the frame's start"
    );
    assert!(
        !element
            .scrollbar_idle_handle
            .as_ref()
            .expect("the fired registration is kept")
            .is_active(),
        "the fade's registration stops once it fired"
    );
}

/// PERF-06 and STATE-04: momentum is a Layout-lane registration on the
/// ScrollView. Registering wakes the host, so a mount registers nothing; the
/// first momentum run registers, and a later run resumes the same
/// registration.
#[test]
fn momentum_registers_on_its_first_run_and_resumes_the_same_registration() {
    let (mut element, binding, _registry, _runtime, t0, wake) = mounted_scroll_view();
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
    assert!(
        element.momentum_ticker.is_none(),
        "a mount registers nothing"
    );
    assert_eq!(binding.registration_cell_count(), 0);
    assert!(wake.take().is_empty(), "a mount wakes nothing");

    flick_through(&mut element, bounds, t0, -60.0);
    assert!(element.is_momentum_active());
    assert!(
        element
            .momentum_ticker
            .as_ref()
            .is_some_and(crate::scheduler::FrameRegistration::is_active),
        "the first momentum run registers"
    );
    let fired = binding.fire_at(t0 + Duration::from_millis(96));
    assert!(
        fired.layout_targets.contains(&element.id),
        "a momentum firing re-lays this ScrollView"
    );
    let cells = binding.registration_cell_count();

    element.momentum.cancel();
    element.refresh_momentum_ticker();
    assert!(
        !element
            .momentum_ticker
            .as_ref()
            .expect("the paused registration is kept")
            .is_active()
    );

    let restart = t0 + Duration::from_millis(500);
    flick_through(&mut element, bounds, restart, -60.0);
    assert!(element.is_momentum_active());
    assert!(
        element.momentum_ticker.as_ref().expect("kept").is_active(),
        "a later run resumes the same registration"
    );
    assert_eq!(
        binding.registration_cell_count(),
        cells,
        "no new registration"
    );
}

/// Audit H9 follow-through: with fade ticks on the paint path, no layout
/// pass runs between ticks — so `render()` itself must refresh the shared
/// scrollbar mirror, or the scrollbar children would paint the value from
/// the LAST layout pass for the whole fade (a visually frozen fade).
#[test]
fn render_refreshes_shared_scrollbar_visuals_without_a_layout_pass() {
    let (mut element, binding, _registry, _runtime, t0, _wake) = mounted_scroll_view();

    element.scrollbar_track_alpha.set_target(
        1.0,
        AnimationSpec::linear(Duration::from_millis(200))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
    );
    pump(&binding, t0);
    pump(&binding, t0 + Duration::from_millis(100));
    let live = element.scrollbar_track_alpha.value();
    assert!(
        live > 1e-3,
        "precondition: the animator advanced past its start"
    );

    // Paint-only frame: NO layout pass between the tick and the render.
    let mut rc = crate::render::RenderContext::new();
    Element::render(&element, &mut rc, Size::new(200.0, 200.0));

    let mirrored = element.shared.lock().track_alpha;
    assert!(
        (mirrored - live).abs() < 1e-3,
        "render must mirror the live animated value into shared \
         (live {live}, mirrored {mirrored})"
    );
}
