use super::*;
use crate::animation::AnimationSpec;
use crate::component::LayoutCtx;
use crate::component::primitives::{Empty, RectView};
use crate::environment::Environment;
use crate::layout::{BoxConstraints, LayoutOwner};
use crate::style::Color;

#[test]
fn opacity_wrapper_multiplies_child_primitives() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = Opacity::new(RectView::new().fill(Color::WHITE), 0.5);
    let mut element = view.build(&mut build_ctx);

    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(20.0, 20.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);

    let [crate::render::Primitive::Rect(rect)] = render_ctx.primitives() else {
        panic!("expected rect");
    };
    assert_eq!(
        rect.fill,
        Some(crate::style::Paint::Solid(Color::rgba(255, 255, 255, 127)))
    );
}

#[test]
fn opacity_cached_child_bounds_are_local() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = Opacity::new(Empty, 0.5);
    let mut element = view.build(&mut build_ctx);

    // layout-v2: single-pass layout positions the child at the local origin
    // (there is no separate layout_children step). Lay out a 100x50 box and
    // assert the cached child bounds are local — origin reset to (0,0).
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 50.0)),
        &mut layout_ctx,
    );

    assert_eq!(
        Element::cached_child_bounds(&element)[0],
        Rect::from_xywh(0.0, 0.0, 100.0, 50.0)
    );
}

#[test]
fn animated_opacity_cached_child_bounds_are_local() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = AnimatedOpacity::new(
        Empty,
        1.0,
        AnimationSpec::tween(Duration::from_millis(100), Curve::Linear),
    )
    .initial_opacity(0.0);
    let mut element = view.build(&mut build_ctx);

    // layout-v2: single-pass layout positions the child at the local origin
    // (there is no separate layout_children step). Lay out a 100x50 box and
    // assert the cached child bounds are local — origin reset to (0,0).
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(100.0, 50.0)),
        &mut layout_ctx,
    );

    assert_eq!(
        Element::cached_child_bounds(&element)[0],
        Rect::from_xywh(0.0, 0.0, 100.0, 50.0)
    );
}

#[tokio::test]
async fn animated_opacity_registers_only_while_active() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = AnimatedOpacity::new(
        Empty,
        1.0,
        AnimationSpec::tween(Duration::from_millis(100), Curve::Linear),
    )
    .initial_opacity(0.0);
    let mut element = view.build(&mut build_ctx);
    let h = crate::test_redraw::test_redraw_harness();
    let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone());
    let scheduler = h.scheduler;

    crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);

    // Mount kicks off the 0 → 1 fade-in, which registers a controller
    // ticker on the binding.
    assert_eq!(scheduler.transient_callback_count(), 1);
    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
        std::time::Instant::now(),
        mount_ctx.runtime_context().clone(),
    );
    crate::component::AnyElement::on_unmount(&mut element, &lifecycle_ctx);
    // Detach drops the controller (and its ticker).
    assert_eq!(scheduler.transient_callback_count(), 0);
}

#[tokio::test]
async fn animated_opacity_preserves_keyframe_timing() {
    use std::sync::Arc;
    use std::time::Instant;

    use crate::animation::{AnimationClock, FakeAnimationClock, Keyframes};
    use crate::scheduler::SchedulerBinding;

    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
    let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel(8);
    let scheduler = SchedulerBinding::new(clock, redraw_tx);
    let env = Environment::new();
    let mut build_ctx = crate::component::BuildContext::new(&env);
    let track = Keyframes::linear([
        (Duration::ZERO, 0.0),
        (Duration::from_millis(80), 0.0),
        (Duration::from_millis(100), 1.0),
    ])
    .expect("keyframe times are strictly increasing");
    let mut element = AnimatedOpacity::new(Empty, 1.0, AnimationSpec::keyframes(track))
        .initial_opacity(0.0)
        .build(&mut build_ctx);
    let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
    crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);

    scheduler.handle_begin_frame(t0);
    scheduler.handle_post_frame_callbacks();
    scheduler.handle_begin_frame(t0 + Duration::from_millis(50));
    scheduler.handle_post_frame_callbacks();
    assert!(
        element.animated.value().abs() <= f32::EPSILON,
        "opacity must honor the authored 80 ms hold waypoint"
    );

    scheduler.handle_begin_frame(t0 + Duration::from_millis(90));
    scheduler.handle_post_frame_callbacks();
    assert!(
        element.animated.value() > 0.0 && element.animated.value() < 1.0,
        "opacity must interpolate only after the held keyframe"
    );
}

#[tokio::test]
async fn animated_opacity_active_same_target_spec_change_and_policy_snap_apply() {
    use std::sync::Arc;
    use std::time::Instant;

    use crate::animation::{AnimationClock, AnimationPolicy, FakeAnimationClock};
    use crate::scheduler::SchedulerBinding;

    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
    let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel(8);
    let scheduler = SchedulerBinding::new(clock, redraw_tx);
    let environment = Environment::new();
    let mut build_ctx = crate::component::BuildContext::new(&environment);
    let original = AnimationSpec::linear(Duration::from_millis(100));
    let mut element = AnimatedOpacity::new(Empty, 1.0, original)
        .initial_opacity(0.0)
        .build(&mut build_ctx);
    let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
    crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);

    scheduler.handle_begin_frame(t0);
    scheduler.handle_post_frame_callbacks();
    scheduler.handle_begin_frame(t0 + Duration::from_millis(25));
    scheduler.handle_post_frame_callbacks();
    let sampled = element.animated.value();
    assert!(sampled > 0.0 && sampled < 1.0);

    let delayed = AnimationSpec::linear(Duration::from_millis(100))
        .delay(Duration::from_millis(75))
        .expect("short delay is valid");
    AnimatedOpacity::new(Empty, 1.0, delayed.clone())
        .initial_opacity(0.0)
        .rebuild(&mut element, &mut build_ctx);
    scheduler.handle_begin_frame(t0 + Duration::from_millis(25));
    scheduler.handle_post_frame_callbacks();
    scheduler.handle_begin_frame(t0 + Duration::from_millis(75));
    scheduler.handle_post_frame_callbacks();
    assert!(
        (element.animated.value() - sampled).abs() <= f32::EPSILON,
        "active same-target spec change must restart from the sampled opacity"
    );

    let mut disabled_environment = Environment::new();
    disabled_environment.insert(AnimationPolicy::Disabled);
    let mut disabled_ctx = crate::component::BuildContext::new(&disabled_environment);
    AnimatedOpacity::new(Empty, 1.0, delayed)
        .initial_opacity(0.0)
        .rebuild(&mut element, &mut disabled_ctx);
    assert!(!element.animated.is_animating());
    assert_eq!(element.animated.value(), 1.0);
}

#[tokio::test]
async fn animated_opacity_exit_targets_latest_nonzero_initial_opacity() {
    use std::sync::Arc;

    let environment = Environment::new();
    let mut build_ctx = crate::component::BuildContext::new(&environment);
    let animation = AnimationSpec::linear(Duration::from_millis(100));
    let mut element = AnimatedOpacity::new(Empty, 1.0, animation.clone())
        .initial_opacity(0.25)
        .build(&mut build_ctx);

    // Rebuild must update the retained exit endpoint independently of the
    // visible target. This catches both the old hard-coded zero convention
    // and a stale mount-time initial value.
    AnimatedOpacity::new(Empty, 1.0, animation)
        .initial_opacity(0.6)
        .rebuild(&mut element, &mut build_ctx);

    let harness = crate::test_redraw::test_redraw_harness();
    let mount_ctx = MountContext::new(
        tokio::runtime::Handle::current(),
        Arc::clone(&harness.scheduler),
    );
    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
        std::time::Instant::now(),
        mount_ctx.runtime_context().clone(),
    );
    assert!(crate::component::AnyElement::begin_removal_transition(
        &mut element,
        crate::animation::Transaction::disabled(),
        &lifecycle_ctx,
    ));

    assert_eq!(element.target_opacity, 0.6);
    assert_eq!(element.animated.value(), 0.6);
}

#[test]
fn blur_modifier_emits_blur_group_around_child() {
    use crate::render::GroupEffect;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = Blur::new(RectView::filled(Color::WHITE), 8.0);
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();

    Element::render(&element, &mut render_ctx, Size::new(50.0, 50.0));

    assert_eq!(render_ctx.len(), 1);
    let crate::render::Primitive::Group(group) = &render_ctx.primitives()[0] else {
        panic!("expected blur group, got {:?}", render_ctx.primitives()[0]);
    };
    assert_eq!(group.effect, Some(GroupEffect::Blur(8.0)));
    assert_eq!(group.primitives.len(), 1);
}

#[test]
fn blur_modifier_skips_wrap_for_subpixel_radius() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = Blur::new(RectView::filled(Color::WHITE), 0.1);
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();

    Element::render(&element, &mut render_ctx, Size::new(50.0, 50.0));

    // Sub-pixel radius => no group, child renders inline.
    assert_eq!(render_ctx.len(), 1);
    assert!(matches!(
        &render_ctx.primitives()[0],
        crate::render::Primitive::Rect(_)
    ));
}

#[test]
fn shadow_modifier_emits_shadow_then_rect_for_rect_child() {
    use crate::style::Shadow as ShadowStyle;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let shadow = ShadowStyle::new(2.0, 4.0, 8.0, Color::BLACK);
    let view = Shadowed::new(RectView::filled(Color::WHITE), shadow);
    let element = view.build(&mut build_ctx);

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));

    let prims = render_ctx.primitives();
    assert_eq!(prims.len(), 2, "shadow + rect");
    let crate::render::Primitive::Shadow(shadow_prim) = &prims[0] else {
        panic!("expected ShadowPrimitive first, got {:?}", prims[0]);
    };
    assert_eq!(shadow_prim.shadow, shadow);
    assert!(matches!(prims[1], crate::render::Primitive::Rect(_)));
}

#[test]
fn shadow_modifier_emits_shadow_then_circle_for_circle_child() {
    use crate::component::primitives::CircleView;
    use crate::style::Shadow as ShadowStyle;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let shadow = ShadowStyle::new(0.0, 2.0, 4.0, Color::BLACK);
    let view = Shadowed::new(CircleView::new().fill(Color::WHITE), shadow);
    let element = view.build(&mut build_ctx);

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, Size::new(20.0, 20.0));

    let prims = render_ctx.primitives();
    assert_eq!(prims.len(), 2, "shadow + circle");
    let crate::render::Primitive::Shadow(shadow_prim) = &prims[0] else {
        panic!("expected ShadowPrimitive first, got {:?}", prims[0]);
    };
    // Inscribed-circle synthesis: shadow corner radii match the circle's radius.
    assert!(shadow_prim.corner_radii.top_left > 0.0);
    assert!(matches!(prims[1], crate::render::Primitive::Circle(_)));
}

#[test]
fn shadow_modifier_emits_offset_text_then_text_for_text_child() {
    use crate::component::primitives::TextView;
    use crate::style::Shadow as ShadowStyle;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let shadow = ShadowStyle::new(1.0, 2.0, 0.0, Color::rgb(50, 50, 50));
    let view = Shadowed::new(TextView::new("hi").color(Color::WHITE), shadow);
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 30.0)),
        &mut layout_ctx,
    );

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);

    // TextView with default Clip overflow wraps its text in a clipping
    // Group, so the buffer is `[Group([Text])]` — the shadow path peers
    // through the single-child group and emits Text + Group.
    let prims = render_ctx.primitives();
    assert_eq!(prims.len(), 2, "shadow text + original text-group");
    let crate::render::Primitive::Text(shadow_text) = &prims[0] else {
        panic!("expected text shadow first, got {:?}", prims[0]);
    };
    let crate::render::Primitive::Group(group) = &prims[1] else {
        panic!("expected text group second, got {:?}", prims[1]);
    };
    let crate::render::Primitive::Text(original) = &group.primitives[0] else {
        panic!("expected text inside group, got {:?}", group.primitives[0]);
    };
    assert_eq!(shadow_text.style.color, Color::rgb(50, 50, 50));
    assert!((shadow_text.position.x - original.position.x - 1.0).abs() < 0.01);
    assert!((shadow_text.position.y - original.position.y - 2.0).abs() < 0.01);
}

#[test]
fn shadow_modifier_passes_through_when_shadow_is_none() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = Shadowed::new(RectView::filled(Color::WHITE), crate::style::Shadow::NONE);
    let element = view.build(&mut build_ctx);

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, Size::new(20.0, 20.0));

    // Just the rect, no shadow primitive.
    assert_eq!(render_ctx.len(), 1);
    assert!(matches!(
        render_ctx.primitives()[0],
        crate::render::Primitive::Rect(_)
    ));
}

#[test]
fn compositing_group_emits_composite_group_around_children() {
    use crate::render::GroupEffect;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = CompositingGroup::new(RectView::filled(Color::WHITE));
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();

    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));

    assert_eq!(render_ctx.len(), 1);
    let crate::render::Primitive::Group(group) = &render_ctx.primitives()[0] else {
        panic!(
            "expected compositing group, got {:?}",
            render_ctx.primitives()[0]
        );
    };
    assert_eq!(group.effect, Some(GroupEffect::Composite));
    assert_eq!(group.primitives.len(), 1);
}

#[test]
fn compositing_group_passes_through_when_child_emits_nothing() {
    use crate::component::primitives::Empty;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = CompositingGroup::new(Empty);
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();

    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));

    // Empty subtree → no group emitted (matches with_blur's behavior).
    assert_eq!(render_ctx.len(), 0);
}

#[test]
fn opacity_around_compositing_group_propagates_into_group() {
    use crate::render::GroupEffect;

    // SwiftUI semantics: `.opacity(0.5).compositing_group()` should
    // produce a single composited image at 0.5. The render emits a
    // composite group whose children's alphas have been multiplied
    // (via OpacityElement's `multiply_opacity_from`).
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = Opacity::new(CompositingGroup::new(RectView::filled(Color::WHITE)), 0.5);
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();

    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));

    assert_eq!(render_ctx.len(), 1);
    let crate::render::Primitive::Group(group) = &render_ctx.primitives()[0] else {
        panic!("expected compositing group");
    };
    assert_eq!(group.effect, Some(GroupEffect::Composite));
    // The inner rect should have its alpha multiplied to 127 (=255*0.5).
    let crate::render::Primitive::Rect(rect) = &group.primitives[0] else {
        panic!("expected rect inside compositing group");
    };
    assert_eq!(
        rect.fill,
        Some(crate::style::Paint::Solid(Color::rgba(255, 255, 255, 127)))
    );
}

#[test]
fn mask_modifier_emits_mask_group_with_correct_split() {
    use crate::render::GroupEffect;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = Mask::new(
        RectView::filled(Color::WHITE),
        RectView::filled(Color::BLACK),
    );
    let mut element = view.build(&mut build_ctx);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(40.0, 40.0)),
        &mut layout_ctx,
    );

    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);

    assert_eq!(render_ctx.len(), 1);
    let crate::render::Primitive::Group(group) = &render_ctx.primitives()[0] else {
        panic!("expected mask group");
    };
    let GroupEffect::Mask {
        mask_primitive_count,
    } = group.effect.clone().expect("effect set")
    else {
        panic!("expected Mask variant, got {:?}", group.effect);
    };
    // First primitive is the mask, second is the content.
    assert_eq!(mask_primitive_count, 1);
    assert_eq!(group.primitives.len(), 2);
}

#[test]
fn mask_modifier_passes_through_when_either_subtree_is_empty() {
    use crate::component::primitives::Empty;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);

    // Empty content
    let view = Mask::new(Empty, RectView::filled(Color::WHITE));
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));
    assert_eq!(
        render_ctx.len(),
        0,
        "empty content => no mask group emitted"
    );

    // Empty mask
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = Mask::new(RectView::filled(Color::WHITE), Empty);
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));
    // Empty mask = fully-transparent mask = no visible output.
    assert_eq!(render_ctx.len(), 0, "empty mask => no mask group emitted");
}

#[test]
fn mask_only_content_participates_in_event_walk() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = Mask::new(
        RectView::filled(Color::WHITE),
        RectView::filled(Color::BLACK),
    );
    let element = view.build(&mut build_ctx);
    // Mask is visual-only — only content shows up in children().
    assert_eq!(Element::children(&element).len(), 1);
}

#[test]
fn drawing_group_emits_drawing_group_with_stable_hash() {
    use crate::render::GroupEffect;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = DrawingGroup::new(RectView::filled(Color::WHITE));
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();

    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));

    assert_eq!(render_ctx.len(), 1);
    let crate::render::Primitive::Group(group) = &render_ctx.primitives()[0] else {
        panic!(
            "expected drawing group, got {:?}",
            render_ctx.primitives()[0]
        );
    };
    let GroupEffect::DrawingGroup { content_hash } = group.effect.clone().expect("effect set")
    else {
        panic!("expected DrawingGroup variant");
    };
    // Hash is stable across two identical renders.
    let mut second_ctx = RenderContext::new();
    Element::render(&element, &mut second_ctx, Size::new(40.0, 40.0));
    let crate::render::Primitive::Group(second_group) = &second_ctx.primitives()[0] else {
        panic!("expected drawing group");
    };
    let GroupEffect::DrawingGroup {
        content_hash: second_hash,
    } = second_group.effect.clone().expect("effect set")
    else {
        panic!("expected DrawingGroup variant");
    };
    assert_eq!(content_hash, second_hash);
}

#[test]
fn drawing_group_passes_through_when_child_emits_nothing() {
    use crate::component::primitives::Empty;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let view = DrawingGroup::new(Empty);
    let element = view.build(&mut build_ctx);
    let mut render_ctx = RenderContext::new();

    Element::render(&element, &mut render_ctx, Size::new(40.0, 40.0));

    assert_eq!(render_ctx.len(), 0);
}

#[test]
fn drawing_group_hash_changes_with_content() {
    use crate::render::GroupEffect;

    let env = Environment::new();
    let mut build_ctx_a = BuildContext::new(&env);
    let view_a = DrawingGroup::new(RectView::filled(Color::WHITE));
    let element_a = view_a.build(&mut build_ctx_a);
    let mut ctx_a = RenderContext::new();
    Element::render(&element_a, &mut ctx_a, Size::new(40.0, 40.0));
    let crate::render::Primitive::Group(group_a) = &ctx_a.primitives()[0] else {
        panic!("expected group");
    };
    let GroupEffect::DrawingGroup { content_hash: ha } = group_a.effect.clone().unwrap() else {
        panic!("expected drawing group");
    };

    let mut build_ctx_b = BuildContext::new(&env);
    let view_b = DrawingGroup::new(RectView::filled(Color::RED));
    let element_b = view_b.build(&mut build_ctx_b);
    let mut ctx_b = RenderContext::new();
    Element::render(&element_b, &mut ctx_b, Size::new(40.0, 40.0));
    let crate::render::Primitive::Group(group_b) = &ctx_b.primitives()[0] else {
        panic!("expected group");
    };
    let GroupEffect::DrawingGroup { content_hash: hb } = group_b.effect.clone().unwrap() else {
        panic!("expected drawing group");
    };
    assert_ne!(ha, hb, "different fill colors must yield different hashes");
}

#[test]
fn shadow_modifier_skips_shadow_for_composite_subtree() {
    use crate::component::primitives::Empty;
    use crate::style::Shadow as ShadowStyle;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let shadow = ShadowStyle::new(2.0, 2.0, 4.0, Color::BLACK);
    // VStack of two rects -> composite subtree.
    let composite = crate::component::layout::VStack::new((
        RectView::filled(Color::WHITE),
        RectView::filled(Color::RED),
    ));
    let view = Shadowed::new(composite, shadow);
    let mut element = view.build(&mut build_ctx);
    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(40.0, 40.0)),
        &mut layout_ctx,
    );
    let mut render_ctx = RenderContext::new();
    Element::render(&element, &mut render_ctx, size);

    // No ShadowPrimitive emitted; just the two rects pass through.
    for prim in render_ctx.primitives() {
        assert!(
            !matches!(prim, crate::render::Primitive::Shadow(_)),
            "composite subtree should not emit ShadowPrimitive in v1"
        );
    }
    // Suppress unused warning even when Empty is dead-code-eliminated.
    let _ = Empty;
}
