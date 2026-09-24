//! Unit tests for [`super::AnimatedSize`].
//!
//! These tests bypass the view layer and drive [`AnimatedSizeElement`]
//! directly. A real [`SchedulerBinding`] backed by a [`FakeAnimationClock`]
//! is wired into each fixture so the push-based controller advances when
//! the test pumps frames via `binding.handle_begin_frame(t); binding.handle_post_frame_callbacks()`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::{AnimatedSizeElement, SizeAxes};
use crate::animation::{
    Animation, AnimationClock, AnimationController, AnimationPolicy, AnimationSpec,
    FakeAnimationClock, Spring, Transaction, Tween,
};
use crate::component::{DirtyFlags, Element, ElementNode, LayoutCtx};
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutOwner, Rect, Size};
use crate::render::{Primitive, RenderContext};
use crate::scheduler::SchedulerBinding;

/// Mutable-intrinsic-size test child. The intrinsic size is stored
/// behind a mutex so tests can update it between layout passes.
struct FakeChild {
    id: ElementId,
    size: Arc<Mutex<Size>>,
}

impl Element for FakeChild {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        *self.size.lock().expect("test child mutex poisoned")
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        // Tests don't assert on render output; nothing to emit.
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

struct Fixture {
    element: AnimatedSizeElement,
    handle: Arc<Mutex<Size>>,
    binding: Arc<SchedulerBinding>,
    t0: Instant,
}

fn make_fixture(initial: Size, animation: AnimationSpec, axes: SizeAxes) -> Fixture {
    let size_handle = Arc::new(Mutex::new(initial));
    let child = FakeChild {
        id: ElementId::new(),
        size: Arc::clone(&size_handle),
    };
    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0));
    let (tx, _rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);

    let controller = AnimationController::with_bounds(
        &binding,
        0.0,
        1.0,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let tween = Arc::new(Tween::new(Size::ZERO, Size::ZERO));
    let animation_value: Arc<dyn Animation<Size>> =
        Arc::clone(&tween).animate(controller.animation());

    let resolved_animation = animation.resolve(
        AnimationPolicy::Normal,
        crate::animation::AnimationChannel::Layout,
    );
    let element = AnimatedSizeElement {
        id: ElementId::new(),
        child: ElementNode::new(child),
        child_bounds: vec![Rect::ZERO],
        current_tween: tween,
        current_controller: Some(controller),
        current_animation: Some(animation_value),
        current_subscription: None,
        seeded: false,
        child_intrinsic: Size::ZERO,
        animation,
        axes,
        resolved_animation,
        policy: AnimationPolicy::default(),
        dirty: DirtyFlags::needs_rebuild(),
    };
    Fixture {
        element,
        handle: size_handle,
        binding,
        t0,
    }
}

/// Run a layout pass at a specific frame time. `handle_begin_frame(now)`
/// snapshots the time into the binding so the controller's ticker
/// observes `elapsed = now - started_at` on this frame.
fn layout_at(
    fixture: &mut Fixture,
    now: Instant,
    env: &Environment,
    constraints: BoxConstraints,
) -> Size {
    fixture.binding.handle_begin_frame(now);
    let result = {
        // layout-v2: a fresh `LayoutOwner` per pass so the child's
        // `(id, constraints)` owner-cache entry never stale-hits — these tests
        // mutate the `FakeChild`'s intrinsic size between passes at identical
        // constraints and expect the new size to be re-measured. The animator
        // is driven by the scheduler clock (`handle_begin_frame`), not
        // `ctx.animation_time()`, so the explicit `now` here only documents the
        // frame; AnimatedSize ignores it during layout.
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::new(
            &mut owner,
            env,
            &transaction,
            now,
            None,
            None,
            None,
            crate::layout::EdgeInsets::ZERO,
            false,
        );
        fixture.element.layout(constraints, &mut ctx)
    };
    fixture.binding.handle_post_frame_callbacks();
    result
}

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.5
}

#[test]
fn first_layout_snaps_straight_to_child_intrinsic_with_no_animation() {
    let env = Environment::new();
    let mut f = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::ease_out(Duration::from_millis(120)),
        SizeAxes::Both,
    );
    let t0 = f.t0;
    let reported = layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(reported.width, 100.0) && approx(reported.height, 40.0),
        "first layout must snap, got {reported:?}",
    );
}

#[test]
fn intrinsic_change_kicks_off_height_animation_over_duration() {
    let env = Environment::new();
    let mut f = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::linear(Duration::from_millis(100)),
        SizeAxes::Both,
    );
    let t0 = f.t0;
    // Seed.
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    *f.handle.lock().unwrap() = Size::new(100.0, 200.0);
    // Kick-off pass at `t0`: arms the animation.
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    // Anchor pass: the controller's ticker anchors its epoch to the
    // first frame that fires it (lazy epoch), reporting elapsed 0 here.
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    let mid_time = t0 + Duration::from_millis(50);
    let mid = layout_at(
        &mut f,
        mid_time,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(mid.height, 120.0),
        "mid-animation height should be ~120, got {}",
        mid.height
    );

    let end_time = t0 + Duration::from_millis(200);
    let end = layout_at(
        &mut f,
        end_time,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(end.height, 200.0),
        "settled height should be 200, got {}",
        end.height
    );
}

#[test]
fn animated_size_spring_overshoots_before_constraints_clamp() {
    let env = Environment::new();
    let spring = Spring::new(1.0, 100.0, 5.0).expect("underdamped spring is valid");
    let mut fixture = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::spring(spring),
        SizeAxes::Both,
    );
    let t0 = fixture.t0;
    let constraints = BoxConstraints::loose(Size::new(400.0, 400.0));
    layout_at(&mut fixture, t0, &env, constraints);
    *fixture.handle.lock().unwrap() = Size::new(100.0, 200.0);
    layout_at(&mut fixture, t0, &env, constraints);
    layout_at(&mut fixture, t0, &env, constraints);

    let overshot = (1..=90).any(|frame| {
        let size = layout_at(
            &mut fixture,
            t0 + Duration::from_millis(frame * 16),
            &env,
            constraints,
        );
        size.height > 200.5 && size.height <= 400.0
    });
    assert!(
        overshot,
        "typed size interpolation must preserve spring overshoot until constraints clamp it"
    );
}

#[test]
fn animated_size_active_same_target_spec_change_and_policy_snap_apply() {
    let normal = Environment::new();
    let original = AnimationSpec::linear(Duration::from_millis(100));
    let mut fixture = make_fixture(Size::new(100.0, 40.0), original, SizeAxes::Both);
    let t0 = fixture.t0;
    let constraints = BoxConstraints::loose(Size::new(400.0, 400.0));
    layout_at(&mut fixture, t0, &normal, constraints);
    *fixture.handle.lock().unwrap() = Size::new(100.0, 200.0);
    layout_at(&mut fixture, t0, &normal, constraints);
    layout_at(&mut fixture, t0, &normal, constraints);
    let sampled = layout_at(
        &mut fixture,
        t0 + Duration::from_millis(25),
        &normal,
        constraints,
    )
    .height;

    let delayed = AnimationSpec::linear(Duration::from_millis(100))
        .delay(Duration::from_millis(75))
        .expect("short delay is valid");
    fixture.element.animation = delayed;
    layout_at(
        &mut fixture,
        t0 + Duration::from_millis(25),
        &normal,
        constraints,
    );
    let held = layout_at(
        &mut fixture,
        t0 + Duration::from_millis(75),
        &normal,
        constraints,
    )
    .height;
    assert!(
        approx(held, sampled),
        "same-target spec change must restart at sampled height {sampled}, got {held}"
    );

    let mut disabled = Environment::new();
    disabled.insert(AnimationPolicy::Disabled);
    let snapped = layout_at(
        &mut fixture,
        t0 + Duration::from_millis(75),
        &disabled,
        constraints,
    );
    assert!(approx(snapped.height, 200.0));
    assert!(
        !fixture
            .element
            .current_controller
            .as_ref()
            .expect("fixture controller")
            .is_animating()
    );
}

#[test]
fn axes_vertical_only_animates_height_and_snaps_width() {
    let env = Environment::new();
    let mut f = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::linear(Duration::from_millis(100)),
        SizeAxes::Vertical,
    );
    let t0 = f.t0;
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    *f.handle.lock().unwrap() = Size::new(180.0, 200.0);
    let snap = layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(snap.width, 100.0),
        "axes=Vertical: width target stays at seeded width, got {}",
        snap.width
    );

    // Anchor pass: the ticker anchors its epoch to the first frame that
    // fires it (lazy epoch), reporting elapsed 0 here.
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    let mid_time = t0 + Duration::from_millis(50);
    let mid = layout_at(
        &mut f,
        mid_time,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(mid.width, 100.0),
        "axes=Vertical: width still at seeded value mid-animation, got {}",
        mid.width
    );
    assert!(
        mid.height > 40.0 && mid.height < 200.0,
        "height must be mid-animation, got {}",
        mid.height
    );
}

#[test]
fn axes_horizontal_only_animates_width_and_snaps_height() {
    let env = Environment::new();
    let mut f = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::linear(Duration::from_millis(100)),
        SizeAxes::Horizontal,
    );
    let t0 = f.t0;
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    *f.handle.lock().unwrap() = Size::new(180.0, 200.0);
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    // Anchor pass: the ticker anchors its epoch to the first frame that
    // fires it (lazy epoch), reporting elapsed 0 here.
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    let mid_time = t0 + Duration::from_millis(50);
    let mid = layout_at(
        &mut f,
        mid_time,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(mid.height, 40.0),
        "axes=Horizontal: height target stays at seeded value, got {}",
        mid.height
    );
    assert!(
        mid.width > 100.0 && mid.width < 180.0,
        "width must be mid-animation, got {}",
        mid.width
    );
}

#[test]
fn disabled_animation_policy_snaps_layout_channel() {
    let mut env_with_policy = Environment::new();
    env_with_policy.insert(AnimationPolicy::Disabled);
    let mut f = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::ease_out(Duration::from_millis(200)),
        SizeAxes::Both,
    );
    let t0 = f.t0;
    layout_at(
        &mut f,
        t0,
        &env_with_policy,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    *f.handle.lock().unwrap() = Size::new(100.0, 200.0);
    let next = layout_at(
        &mut f,
        t0 + Duration::from_nanos(1),
        &env_with_policy,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(next.height, 200.0),
        "Disabled policy must snap on the Layout channel, got {}",
        next.height
    );
}

#[test]
fn reduced_motion_policy_snaps_layout_channel() {
    let mut env_with_policy = Environment::new();
    env_with_policy.insert(AnimationPolicy::ReducedMotion);
    let mut f = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::ease_out(Duration::from_millis(200)),
        SizeAxes::Both,
    );
    let t0 = f.t0;
    layout_at(
        &mut f,
        t0,
        &env_with_policy,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    *f.handle.lock().unwrap() = Size::new(100.0, 200.0);
    let next = layout_at(
        &mut f,
        t0 + Duration::from_nanos(1),
        &env_with_policy,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        approx(next.height, 200.0),
        "ReducedMotion must snap the Layout channel, got {}",
        next.height
    );
}

#[test]
fn child_lays_out_at_intrinsic_size_not_animated_size_during_shrink() {
    let env = Environment::new();
    let mut f = make_fixture(
        Size::new(100.0, 200.0),
        AnimationSpec::linear(Duration::from_millis(100)),
        SizeAxes::Both,
    );
    let t0 = f.t0;
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    *f.handle.lock().unwrap() = Size::new(100.0, 40.0);
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    // Anchor pass: the ticker anchors its epoch to the first frame that
    // fires it (lazy epoch), reporting elapsed 0 here.
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    let mid_time = t0 + Duration::from_millis(50);
    let mid_reported = layout_at(
        &mut f,
        mid_time,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    assert!(
        mid_reported.height > 40.0 && mid_reported.height < 200.0,
        "expected mid-animation height, got {}",
        mid_reported.height
    );

    // layout-v2: single-pass `layout` already positioned the child at its
    // intrinsic size during the `mid_time` pass above (the old explicit
    // `layout_children` pass is gone). Read the recorded child bounds back via
    // `cached_child_bounds` and confirm the child used its intrinsic height
    // (40), not the mid-animation reported height.
    let child_rect = f.element.cached_child_bounds()[0];
    assert!(
        approx(child_rect.size.height, 40.0),
        "child must use its intrinsic size (40), got {}",
        child_rect.size.height,
    );
}

#[test]
fn render_emits_clip_at_animated_bounds() {
    let env = Environment::new();
    let mut f = make_fixture(
        Size::new(100.0, 40.0),
        AnimationSpec::linear(Duration::from_millis(100)),
        SizeAxes::Both,
    );
    let t0 = f.t0;
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    *f.handle.lock().unwrap() = Size::new(100.0, 200.0);
    layout_at(
        &mut f,
        t0,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );
    let mid_time = t0 + Duration::from_millis(50);
    let reported = layout_at(
        &mut f,
        mid_time,
        &env,
        BoxConstraints::loose(Size::new(400.0, 400.0)),
    );

    let mut rc = RenderContext::new();
    rc.set_animation_time(mid_time);
    f.element.render(&mut rc, reported);
    let primitives = rc.into_primitives();
    assert!(
        primitives.iter().all(|p| matches!(p, Primitive::Group(_))),
        "expected only clip-group primitives, got {primitives:#?}",
    );
}
