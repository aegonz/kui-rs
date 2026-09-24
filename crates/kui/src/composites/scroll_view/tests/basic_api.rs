//! Builder + default-config tests for ScrollView and friends.

use super::support::*;

#[test]
fn test_scroll_view_new() {
    let view = ScrollView::new(Empty);
    assert!(matches!(view.direction, ScrollDirection::Vertical));
    assert_eq!(view.scrollbar_visibility, ScrollbarVisibility::Auto);
}

#[test]
fn test_scroll_view_direction() {
    let view = ScrollView::new(Empty).direction(ScrollDirection::Horizontal);
    assert!(matches!(view.direction, ScrollDirection::Horizontal));
}

#[test]
fn test_scroll_view_scrollbar_visibility() {
    let view = ScrollView::new(Empty).scrollbar_visibility(ScrollbarVisibility::Always);
    assert_eq!(view.scrollbar_visibility, ScrollbarVisibility::Always);
}

#[test]
fn test_scroll_view_vertical() {
    let view = ScrollView::vertical(Empty);
    assert!(matches!(view.direction, ScrollDirection::Vertical));
}

#[test]
fn test_scroll_view_horizontal() {
    let view = ScrollView::horizontal(Empty);
    assert!(matches!(view.direction, ScrollDirection::Horizontal));
}

#[test]
fn test_scroll_view_build() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = ScrollView::new(Empty);
    let element = view.build(&mut ctx);

    assert_eq!(element.scroll_offset.x, 0.0);
    assert_eq!(element.scroll_offset.y, 0.0);
}

#[test]
fn scroll_view_exposes_scroll_but_not_click_capability() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = ScrollView::vertical(Empty).build(&mut ctx);

    assert!(!Element::participates_in_hit_testing(&element));
    assert!(Element::participates_in_pointer_signals(&element));
}

#[test]
fn rebuild_reports_layout_affecting_scroll_config_changes() {
    use crate::component::RebuildOutcome;

    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let initial = ScrollView::vertical(Empty).scrollbar_visibility(ScrollbarVisibility::Hidden);
    let mut element = View::build(&initial, &mut ctx);

    let direction = ScrollView::horizontal(Empty).scrollbar_visibility(ScrollbarVisibility::Hidden);
    assert_eq!(
        View::rebuild_outcome(&direction, &mut element, &mut ctx),
        RebuildOutcome::ContentChanged,
        "changing the scroll axis must schedule the layout that applies its constraints",
    );

    let visibility =
        ScrollView::horizontal(Empty).scrollbar_visibility(ScrollbarVisibility::Always);
    assert_eq!(
        View::rebuild_outcome(&visibility, &mut element, &mut ctx),
        RebuildOutcome::ContentChanged,
        "changing scrollbar visibility must schedule child reconciliation in layout",
    );
}

#[test]
fn rebuild_keeps_event_only_scroll_config_cache_neutral() {
    use crate::component::RebuildOutcome;

    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let initial = ScrollView::vertical(Empty).scrollbar_visibility(ScrollbarVisibility::Hidden);
    let mut element = View::build(&initial, &mut ctx);

    let event_only = ScrollView::vertical(Empty)
        .scrollbar_visibility(ScrollbarVisibility::Hidden)
        .wheel_behavior(ScrollWheelBehavior::CrossAxisFallback)
        .physics(ScrollPhysics::disabled());
    assert_eq!(
        View::rebuild_outcome(&event_only, &mut element, &mut ctx),
        RebuildOutcome::NoChange,
        "wheel mapping and physics are read at event time and must not force layout",
    );
}

#[test]
fn test_scroll_offset_new() {
    let offset = ScrollOffset::new(10.0, 20.0);
    assert_eq!(offset.x, 10.0);
    assert_eq!(offset.y, 20.0);
}

#[test]
fn test_scroll_offset_zero() {
    assert_eq!(ScrollOffset::ZERO.x, 0.0);
    assert_eq!(ScrollOffset::ZERO.y, 0.0);
}

#[test]
fn test_scroll_direction_default() {
    assert!(matches!(
        ScrollDirection::default(),
        ScrollDirection::Vertical
    ));
}

#[test]
fn test_scrollbar_visibility_default() {
    assert_eq!(ScrollbarVisibility::default(), ScrollbarVisibility::Auto);
}

#[test]
fn test_scroll_wheel_behavior_default() {
    assert_eq!(
        ScrollWheelBehavior::default(),
        ScrollWheelBehavior::NativeAxes
    );
}

#[test]
fn focus_reveal_uses_minimum_scroll_for_fitting_offscreen_target() {
    let (mut element, viewport, now) = make_decay_ready_scroll_view();
    let target = Rect::from_xywh(0.0, 210.0, 100.0, 10.0);

    let reveal =
        crate::component::EventHandler::scroll_rect_into_view(&mut element, target, viewport, now)
            .expect("offscreen target must be revealed");

    assert_eq!(element.scroll_offset().y, 20.0);
    assert_eq!(reveal.content_translation.y, -20.0);
}

/// Audit C-023: `.animation_policy(ReducedMotion)` on a subtree wrapping a
/// ScrollView is an accessibility contract — the scroll element refreshes
/// `current_animation_policy` from the environment on EVERY layout pass, so
/// the policy scope must be live during layout, not only at build/render.
/// Before the layout-time env threading, the cache was overwritten from the
/// UNSCOPED root env each pass, silently bypassing the reduced-motion scope.
#[test]
fn animation_policy_scope_reaches_scroll_view_layout_cache() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = crate::component::layout::AnimationPolicyProvider::new(
        ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0)),
        crate::animation::AnimationPolicy::ReducedMotion,
    );
    let mut provider = View::build(&view, &mut build_ctx);
    Element::layout(
        &mut provider,
        crate::layout::BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );

    let scroll = provider.children()[0]
        .as_any()
        .downcast_ref::<ScrollViewElement>()
        .expect("provider wraps the scroll view");
    assert_eq!(
        scroll.current_animation_policy,
        crate::animation::AnimationPolicy::ReducedMotion,
        "a reduced-motion scope must reach the scroll element's layout-time \
         policy cache (audit C-023)"
    );
}
