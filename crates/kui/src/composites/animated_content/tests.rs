//! Unit tests for [`super::AnimatedContent`].
//!
//! These tests drive `AnimatedContentElement` directly. A real
//! [`SchedulerBinding`] backed by a [`FakeAnimationClock`] is wired
//! into the element via a synthetic mount so the push-based controller
//! advances when the test pumps frames via
//! `binding.handle_begin_frame(t); binding.handle_post_frame_callbacks()`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::{AnimatedContent, AnimatedContentElement};
use crate::animation::{
    Animation, AnimationClock, AnimationController, AnimationExt, AnimationPolicy, AnimationSpec,
    FakeAnimationClock, Transaction,
};
use crate::component::primitives::RectView;
use crate::component::{BuildContext, DirtyKind, Element, ElementNode, LayoutCtx, Lifecycle, View};
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutOwner, Size};
use crate::lifecycle::{LifecycleContext, MountContext, RuntimeContext};
use crate::reactive::DirtyRegistry;
use crate::reactive::dependency::{DependencyLease, SubscriberTarget};
use crate::reconciler::Reconciler;
use crate::render::{Primitive, RenderContext};
use crate::scheduler::SchedulerBinding;
use crate::state::{Observable, StateSlot};
use crate::style::Color;

const COLOR_A: Color = Color::rgba(255, 0, 0, 255);
const COLOR_B: Color = Color::rgba(0, 255, 0, 255);

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

/// Construct an AnimatedContent that always builds a [`RectView`] sized
/// from the (color, size) cell. The cell's state is captured by the
/// closure and shared with the test for in-flight mutation.
type CellState = Arc<Mutex<(Color, Size)>>;

fn make_animated_content(
    key: &'static str,
    cell: CellState,
    animation: AnimationSpec,
) -> AnimatedContent<&'static str, impl Fn() -> RectView + Send + Sync + 'static, RectView> {
    AnimatedContent::new(
        key,
        move || {
            let (color, size) = *cell.lock().expect("test cell poisoned");
            RectView::filled(color).size(size.width, size.height)
        },
        animation,
    )
}

struct TestRig {
    binding: Arc<SchedulerBinding>,
    t0: Instant,
}

fn make_rig() -> TestRig {
    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0));
    let (tx, _rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
    TestRig { binding, t0 }
}

/// Stand in for `Lifecycle::on_mount` without invoking the real
/// reconciler: install a controller / animation / dirty subscription
/// on `element` against `rig.binding`.
fn synthetic_mount(element: &mut AnimatedContentElement<&'static str>, rig: &TestRig) {
    let controller = AnimationController::new(
        &rig.binding,
        crate::frame::Lane::Paint,
        crate::frame::Activity::Essential,
    );
    let animation: Arc<dyn Animation<f32>> =
        Arc::clone(&element.current_tween).animate(controller.animation());
    let registry = Arc::new(DirtyRegistry::new());
    let id = element.id;
    let registry_for_listener = Arc::clone(&registry);
    // Mirrors the production paint-only routing (audit H9).
    let subscription = animation.add_listener(move || {
        registry_for_listener.mark_dirty_with_kind(id, crate::component::DirtyKind::Paint);
    });
    element.current_controller = Some(controller);
    element.current_animation = Some(animation);
    element.current_subscription = Some(subscription);
    element.scheduler = Some(Arc::clone(&rig.binding));
    element.dirty_registry = Some(registry);
}

/// Pump a frame so any active controllers advance.
fn pump(rig: &TestRig, now: Instant) {
    rig.binding.handle_begin_frame(now);
    rig.binding.handle_post_frame_callbacks();
}

#[test]
fn first_build_shows_content_at_full_opacity_and_reports_child_size() {
    let env = Environment::new();
    let mut bctx = BuildContext::new(&env);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let view = make_animated_content(
        "a",
        Arc::clone(&cell),
        AnimationSpec::ease_out(Duration::from_millis(120)),
    );
    let mut element = view.build(&mut bctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);

    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut lctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = element.layout(BoxConstraints::loose(Size::new(400.0, 400.0)), &mut lctx);
    assert!(
        approx(size.width, 120.0) && approx(size.height, 40.0),
        "first build should report the current child's size, got {size:?}",
    );
    let alpha = element
        .current_animation
        .as_ref()
        .map(|a| a.value())
        .unwrap_or(1.0);
    assert!(approx(alpha, 1.0), "first child should mount fully visible");
    assert!(element.outgoing.is_none(), "no outgoing on first build");
}

#[test]
fn key_change_starts_cross_fade_with_both_children_mounted() {
    let env = Environment::new();
    let mut bctx = BuildContext::new(&env);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let view_a = make_animated_content(
        "a",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut element = view_a.build(&mut bctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);

    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut lctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    element.layout(BoxConstraints::loose(Size::new(400.0, 400.0)), &mut lctx);

    *cell.lock().unwrap() = (COLOR_B, Size::new(120.0, 200.0));
    let view_b = make_animated_content(
        "b",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut bctx2 = BuildContext::new(&env);
    bctx2.set_animation_time(rig.t0);
    rig.binding.handle_begin_frame(rig.t0);
    let changed = view_b.rebuild(&mut element, &mut bctx2);
    rig.binding.handle_post_frame_callbacks();
    assert!(changed, "rebuild after key change should report changed");
    assert!(
        element.outgoing.is_some(),
        "outgoing cell should hold the previous child",
    );

    // Anchor frame: the fade tickers anchor their epoch to the first
    // frame that fires them (lazy epoch), reporting elapsed 0 here.
    pump(&rig, rig.t0);
    let mid = rig.t0 + Duration::from_millis(50);
    pump(&rig, mid);
    let outgoing_op = element.outgoing.as_ref().unwrap().animation.value();
    let incoming_op = element
        .current_animation
        .as_ref()
        .map(|a| a.value())
        .unwrap_or(1.0);
    assert!(
        outgoing_op > 0.0 && outgoing_op < 1.0,
        "outgoing opacity should be mid-fade, got {outgoing_op}",
    );
    assert!(
        incoming_op > 0.0 && incoming_op < 1.0,
        "incoming opacity should be mid-fade, got {incoming_op}",
    );
    assert!(
        approx(outgoing_op + incoming_op, 1.0),
        "linear cross-fade sums to ~1.0, got {} + {}",
        outgoing_op,
        incoming_op,
    );
}

#[test]
fn animated_content_preserves_delay() {
    let env = Environment::new();
    let mut bctx = BuildContext::new(&env);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let mut element = make_animated_content(
        "a",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    )
    .build(&mut bctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);

    *cell.lock().unwrap() = (COLOR_B, Size::new(120.0, 40.0));
    let delayed = AnimationSpec::linear(Duration::from_millis(100))
        .delay(Duration::from_millis(75))
        .expect("short delay is valid");
    let replacement = make_animated_content("b", Arc::clone(&cell), delayed);
    let mut rebuild_ctx = BuildContext::new(&env);
    assert!(replacement.rebuild(&mut element, &mut rebuild_ctx));

    pump(&rig, rig.t0);
    pump(&rig, rig.t0 + Duration::from_millis(50));
    let outgoing = element
        .outgoing
        .as_ref()
        .expect("delayed crossfade retains outgoing")
        .animation
        .value();
    let incoming = element
        .current_animation
        .as_ref()
        .expect("mounted incoming animation")
        .value();
    assert!(
        approx(outgoing, 1.0),
        "outgoing moved during delay: {outgoing}"
    );
    assert!(
        approx(incoming, 0.0),
        "incoming moved during delay: {incoming}"
    );

    pump(&rig, rig.t0 + Duration::from_millis(125));
    let incoming_after_delay = element
        .current_animation
        .as_ref()
        .expect("mounted incoming animation")
        .value();
    assert!(
        incoming_after_delay > 0.0,
        "incoming must advance after the authored delay"
    );
}

#[test]
fn animated_content_active_same_key_spec_change_and_policy_snap_apply() {
    let environment = Environment::new();
    let mut build_ctx = BuildContext::new(&environment);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let original = AnimationSpec::linear(Duration::from_millis(100));
    let mut element =
        make_animated_content("a", Arc::clone(&cell), original.clone()).build(&mut build_ctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);

    *cell.lock().unwrap() = (COLOR_B, Size::new(120.0, 40.0));
    make_animated_content("b", Arc::clone(&cell), original).rebuild(&mut element, &mut build_ctx);
    pump(&rig, rig.t0);
    pump(&rig, rig.t0 + Duration::from_millis(25));
    let sampled_incoming = element
        .current_animation
        .as_ref()
        .expect("mounted current animation")
        .value();
    let sampled_outgoing = element
        .outgoing
        .as_ref()
        .expect("active outgoing cell")
        .animation
        .value();

    let delayed = AnimationSpec::linear(Duration::from_millis(100))
        .delay(Duration::from_millis(75))
        .expect("short delay is valid");
    make_animated_content("b", Arc::clone(&cell), delayed.clone())
        .rebuild(&mut element, &mut build_ctx);
    pump(&rig, rig.t0 + Duration::from_millis(25));
    pump(&rig, rig.t0 + Duration::from_millis(75));
    assert!(approx(
        element
            .current_animation
            .as_ref()
            .expect("mounted current animation")
            .value(),
        sampled_incoming
    ));
    assert!(approx(
        element
            .outgoing
            .as_ref()
            .expect("outgoing remains during delay")
            .animation
            .value(),
        sampled_outgoing
    ));

    let mut disabled_environment = Environment::new();
    disabled_environment.insert(AnimationPolicy::Disabled);
    let mut disabled_ctx = BuildContext::new(&disabled_environment);
    make_animated_content("b", Arc::clone(&cell), delayed).rebuild(&mut element, &mut disabled_ctx);
    assert!(approx(element.current_opacity(), 1.0));
    assert!(
        element.outgoing.is_none(),
        "policy snap must complete and release the outgoing cell"
    );
}

#[test]
fn outgoing_cell_drops_after_cross_fade_settles() {
    let env = Environment::new();
    let mut bctx = BuildContext::new(&env);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let view_a = make_animated_content(
        "a",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut element = view_a.build(&mut bctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut lctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    element.layout(BoxConstraints::loose(Size::new(400.0, 400.0)), &mut lctx);

    *cell.lock().unwrap() = (COLOR_B, Size::new(120.0, 200.0));
    let view_b = make_animated_content(
        "b",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut bctx2 = BuildContext::new(&env);
    bctx2.set_animation_time(rig.t0);
    rig.binding.handle_begin_frame(rig.t0);
    view_b.rebuild(&mut element, &mut bctx2);
    rig.binding.handle_post_frame_callbacks();

    // Anchor frame (lazy epoch: first fire reports elapsed 0), then pump
    // past the fade duration so the controllers settle.
    pump(&rig, rig.t0);
    let later = rig.t0 + Duration::from_millis(200);
    pump(&rig, later);

    // A subsequent rebuild past the fade duration drops the outgoing
    // cell. The rebuild's own outgoing-drop check runs at the end.
    let view_b_same = make_animated_content(
        "b",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut bctx3 = BuildContext::new(&env);
    bctx3.set_animation_time(later);
    view_b_same.rebuild(&mut element, &mut bctx3);

    assert!(
        element.outgoing.is_none(),
        "outgoing should be dropped once its opacity reaches zero",
    );
}

#[test]
fn disabled_animation_policy_snaps_cross_fade() {
    let mut env_with_policy = Environment::new();
    env_with_policy.insert(AnimationPolicy::Disabled);
    let mut bctx = BuildContext::new(&env_with_policy);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let view_a = make_animated_content(
        "a",
        Arc::clone(&cell),
        AnimationSpec::ease_out(Duration::from_millis(200)),
    );
    let mut element = view_a.build(&mut bctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut lctx = LayoutCtx::for_test(&mut owner, &env_with_policy, &transaction);
    element.layout(BoxConstraints::loose(Size::new(400.0, 400.0)), &mut lctx);
    // `policy` is captured during layout; ensure that's the path
    // exercised before the rebuild.
    assert_eq!(element.policy, AnimationPolicy::Disabled);

    *cell.lock().unwrap() = (COLOR_B, Size::new(120.0, 200.0));
    let view_b = make_animated_content(
        "b",
        Arc::clone(&cell),
        AnimationSpec::ease_out(Duration::from_millis(200)),
    );
    let mut bctx2 = BuildContext::new(&env_with_policy);
    bctx2.set_animation_time(rig.t0);
    rig.binding.handle_begin_frame(rig.t0);
    view_b.rebuild(&mut element, &mut bctx2);
    rig.binding.handle_post_frame_callbacks();

    // Disabled policy makes the effective animation duration zero;
    // pumping any frame past the kick-off instantly settles both
    // controllers.
    let after = rig.t0 + Duration::from_nanos(1);
    pump(&rig, after);

    let incoming_op = element
        .current_animation
        .as_ref()
        .map(|a| a.value())
        .unwrap_or(1.0);
    let outgoing_op = element
        .outgoing
        .as_ref()
        .map_or(0.0, |c| c.animation.value());
    assert!(
        approx(incoming_op, 1.0),
        "Disabled policy must snap incoming opacity to 1, got {incoming_op}",
    );
    assert!(
        approx(outgoing_op, 0.0),
        "Disabled policy must snap outgoing opacity to 0, got {outgoing_op}",
    );
}

#[test]
fn render_paints_both_children_during_cross_fade() {
    let env = Environment::new();
    let mut bctx = BuildContext::new(&env);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let view_a = make_animated_content(
        "a",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut element = view_a.build(&mut bctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut lctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    // layout-v2: single-pass `layout` measures and positions both children;
    // the old explicit `layout_children` pass is gone.
    let _size = element.layout(BoxConstraints::loose(Size::new(400.0, 400.0)), &mut lctx);

    *cell.lock().unwrap() = (COLOR_B, Size::new(120.0, 200.0));
    let view_b = make_animated_content(
        "b",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut bctx2 = BuildContext::new(&env);
    bctx2.set_animation_time(rig.t0);
    rig.binding.handle_begin_frame(rig.t0);
    view_b.rebuild(&mut element, &mut bctx2);
    rig.binding.handle_post_frame_callbacks();

    // Anchor frame: lazy epoch — the fade tickers report elapsed 0 here.
    pump(&rig, rig.t0);
    let mid = rig.t0 + Duration::from_millis(50);
    pump(&rig, mid);
    // Fresh owner so the post-rebuild current child (a new element id) and the
    // outgoing child are both re-measured this pass.
    let mut owner_mid = LayoutOwner::new();
    let transaction_mid = Transaction::default();
    let mut lctx_mid = LayoutCtx::for_test(&mut owner_mid, &env, &transaction_mid);
    let size_mid = element.layout(
        BoxConstraints::loose(Size::new(400.0, 400.0)),
        &mut lctx_mid,
    );

    let mut rc = RenderContext::new();
    rc.set_animation_time(mid);
    element.render(&mut rc, size_mid);
    let primitives = rc.into_primitives();
    let saw_a = primitives
        .iter()
        .any(|p| matches!(p, Primitive::Rect(r) if rect_has_color(r, COLOR_A)));
    let saw_b = primitives
        .iter()
        .any(|p| matches!(p, Primitive::Rect(r) if rect_has_color(r, COLOR_B)));
    assert!(
        saw_a && saw_b,
        "expected both children to paint during fade: {primitives:#?}"
    );
}

#[test]
fn render_after_fade_only_paints_new_child() {
    let env = Environment::new();
    let mut bctx = BuildContext::new(&env);
    let cell: CellState = Arc::new(Mutex::new((COLOR_A, Size::new(120.0, 40.0))));
    let view_a = make_animated_content(
        "a",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut element = view_a.build(&mut bctx);
    let rig = make_rig();
    synthetic_mount(&mut element, &rig);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut lctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    // layout-v2: single-pass `layout` measures and positions the child; the old
    // explicit `layout_children` pass is gone.
    let _size = element.layout(BoxConstraints::loose(Size::new(400.0, 400.0)), &mut lctx);

    *cell.lock().unwrap() = (COLOR_B, Size::new(120.0, 200.0));
    let view_b = make_animated_content(
        "b",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut bctx2 = BuildContext::new(&env);
    bctx2.set_animation_time(rig.t0);
    rig.binding.handle_begin_frame(rig.t0);
    view_b.rebuild(&mut element, &mut bctx2);
    rig.binding.handle_post_frame_callbacks();

    // Anchor frame: lazy epoch — the fade tickers report elapsed 0 here.
    pump(&rig, rig.t0);
    let later = rig.t0 + Duration::from_millis(200);
    pump(&rig, later);
    // Trigger the outgoing-cell drop via a no-op rebuild past the
    // fade duration.
    let view_b_same = make_animated_content(
        "b",
        Arc::clone(&cell),
        AnimationSpec::linear(Duration::from_millis(100)),
    );
    let mut bctx3 = BuildContext::new(&env);
    bctx3.set_animation_time(later);
    view_b_same.rebuild(&mut element, &mut bctx3);

    // Fresh owner so the surviving child is re-measured after the outgoing cell
    // was dropped.
    let mut owner_late = LayoutOwner::new();
    let transaction_late = Transaction::default();
    let mut lctx_late = LayoutCtx::for_test(&mut owner_late, &env, &transaction_late);
    let size_late = element.layout(
        BoxConstraints::loose(Size::new(400.0, 400.0)),
        &mut lctx_late,
    );

    let mut rc = RenderContext::new();
    rc.set_animation_time(later);
    element.render(&mut rc, size_late);
    let primitives = rc.into_primitives();
    let saw_a = primitives
        .iter()
        .any(|p| matches!(p, Primitive::Rect(r) if rect_has_color(r, COLOR_A)));
    let saw_b = primitives
        .iter()
        .any(|p| matches!(p, Primitive::Rect(r) if rect_has_color(r, COLOR_B)));
    assert!(!saw_a, "outgoing child must not paint after fade settles");
    assert!(saw_b, "new child should paint after the fade");
}

fn rect_has_color(prim: &crate::render::RectPrimitive, color: Color) -> bool {
    use crate::style::Paint;
    // RGB-only match: the cross-fade multiplies the rendered alpha,
    // so the painted alpha won't equal the source color's alpha.
    matches!(
        &prim.fill,
        Some(Paint::Solid(c)) if c.r == color.r && c.g == color.g && c.b == color.b,
    )
}

// ====================================================================
// Outgoing-cell deep teardown (audit A5)
// ====================================================================

/// Tab body with a NESTED subscriber: the root element holds one leaf
/// child that subscribes to `data` at build time — modelling a
/// live-data tab over an observable feed. The cell ROOT holds no
/// subscription of its own, so only a DEEP teardown walk can release
/// the leaf's; a root-only `on_unmount` (or a wholesale drop) cannot.
#[derive(Clone)]
struct TabContentView {
    data: Observable<u32>,
}

struct TabContentElement {
    id: ElementId,
    children: Vec<ElementNode>,
}

struct TabLeafElement {
    id: ElementId,
    lease: Option<DependencyLease>,
}

impl View for TabContentView {
    type Element = TabContentElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let registry = ctx
            .dirty_registry()
            .expect("tab content fixture requires a dirty registry");
        let (_, lease) = self
            .data
            .subscribe_dependency_and_snapshot(SubscriberTarget::new(
                id,
                Arc::downgrade(registry),
                DirtyKind::Rebuild,
            ));
        let leaf = TabLeafElement {
            id,
            lease: Some(lease),
        };
        TabContentElement {
            id: ElementId::new(),
            children: vec![ElementNode::new(leaf)],
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for TabContentElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(100.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for TabLeafElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.lease = None;
    }
}

impl Element for TabLeafElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::ZERO)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

const FADE: Duration = Duration::from_millis(100);

fn tab_view(
    key: &'static str,
    data: &Observable<u32>,
) -> AnimatedContent<
    &'static str,
    impl Fn() -> TabContentView + Send + Sync + 'static,
    TabContentView,
> {
    let data = data.clone();
    AnimatedContent::new(
        key,
        move || TabContentView { data: data.clone() },
        AnimationSpec::linear(FADE),
    )
}

/// Fixture for the A5 teardown tests: an AnimatedContent on "tab-a",
/// built with a state-supporting BuildContext and mounted through the
/// blessed recursive walk (real `Lifecycle::on_mount`), its controller
/// driven by a [`FakeAnimationClock`]-backed binding.
struct TabRig {
    env: Environment,
    harness: crate::test_redraw::TestRedrawHarness,
    runtime: tokio::runtime::Runtime,
    binding: Arc<SchedulerBinding>,
    /// Keeps the binding's redraw channel open for the rig's lifetime.
    _rx: tokio::sync::mpsc::Receiver<()>,
    t0: Instant,
    data: Observable<u32>,
    element: AnimatedContentElement<&'static str>,
}

fn tab_rig() -> TabRig {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0));
    let (tx, rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
    let data = Observable::new(0_u32);

    let view = tab_view("tab-a", &data);
    let mut element = view.build(&mut harness.build_context(&env));
    let mut mount_ctx = MountContext::new(runtime.handle().clone(), Arc::clone(&binding))
        .with_dirty_registry(harness.registry.clone());
    Reconciler::mount_tree(&mut element, &mut mount_ctx);

    TabRig {
        env,
        harness,
        runtime,
        binding,
        _rx: rx,
        t0,
        data,
        element,
    }
}

impl TabRig {
    /// Key-swap rebuild at `now` — starts the cross-fade, moving the
    /// previous current child into the outgoing cell.
    fn swap_key(&mut self, key: &'static str, now: Instant) {
        let view = tab_view(key, &self.data);
        let mut ctx = self.harness.build_context(&self.env);
        ctx.set_animation_time(now);
        self.binding.handle_begin_frame(now);
        View::rebuild(&view, &mut self.element, &mut ctx);
        let mut mount_ctx =
            MountContext::new(self.runtime.handle().clone(), Arc::clone(&self.binding))
                .with_dirty_registry(self.harness.registry.clone());
        Reconciler::mount_tree(&mut self.element, &mut mount_ctx);
        self.binding.handle_post_frame_callbacks();
    }

    /// Same-key rebuild at `now` — runs the rebuild's fade-complete
    /// outgoing-drop check without retargeting anything.
    fn rebuild_same_key(&mut self, key: &'static str, now: Instant) {
        let view = tab_view(key, &self.data);
        let mut ctx = self.harness.build_context(&self.env);
        ctx.set_animation_time(now);
        View::rebuild(&view, &mut self.element, &mut ctx);
    }

    /// Pump one frame at `now` so active controllers advance.
    fn pump(&self, now: Instant) {
        self.binding.handle_begin_frame(now);
        self.binding.handle_post_frame_callbacks();
    }

    /// Element id of the NESTED leaf under the CURRENT cell root.
    fn current_leaf_id(&self) -> ElementId {
        self.element.current.as_ref().children()[0]
            .as_ref()
            .element_id()
    }
}

/// A5 drop path 1 — fade completion. Once the outgoing controller
/// settles at zero alpha, the rebuild drops the cell; the cell is NOT
/// part of `children()`, so this drop is the only chance to release
/// the outgoing tab's whole subtree. `ElementId`s never recycle: a
/// wholesale drop leaks the subscriptions for the life of the process
/// and every later `data` write re-marks the dead ids dirty.
#[test]
fn completed_crossfade_unmounts_outgoing_subtree() {
    let mut rig = tab_rig();
    let baseline = rig.data.subscriber_count();
    assert_eq!(baseline, 1, "precondition: tab-a's nested leaf subscribed");

    // Seed a use_state slot on tab-a's NESTED leaf, like any
    // interactive tab descendant would hold.
    let leaf_a = rig.current_leaf_id();
    let _ = crate::state::get_or_init_state(
        &rig.harness.storage,
        leaf_a,
        StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Always,
        || 0_u32,
    );
    assert!(rig.harness.storage.read().has_state_for(leaf_a));

    rig.swap_key("tab-b", rig.t0); // outgoing = tab-a
    assert!(
        rig.element.outgoing.is_some(),
        "precondition: cross-fade in flight"
    );
    assert_eq!(
        rig.data.subscriber_count(),
        baseline + 1,
        "precondition: both tabs subscribed during the fade"
    );

    // Anchor frame (lazy epoch: the fade tickers report elapsed 0 on
    // their first fire), then advance past the fade so the outgoing
    // controller completes, then run the rebuild that hits the
    // fade-complete drop.
    rig.pump(rig.t0);
    let settled = rig.t0 + FADE + Duration::from_millis(1);
    rig.pump(settled);
    rig.rebuild_same_key("tab-b", settled);
    assert!(
        rig.element.outgoing.is_none(),
        "precondition: settled outgoing cell dropped"
    );

    assert_eq!(
        rig.data.subscriber_count(),
        baseline,
        "outgoing tab's subscriptions must be released when the fade completes"
    );
    assert!(
        !rig.harness.storage.read().has_state_for(leaf_a),
        "outgoing tab descendants must drop their use_state slots"
    );
}

/// A5 drop path 2 — rapid re-key mid-fade. The second key change
/// overwrites `outgoing` while the first fade is still in flight;
/// the overwritten cell (tab-a) must go through the deep teardown,
/// not a wholesale drop.
#[test]
fn rekey_mid_fade_unmounts_overwritten_outgoing_subtree() {
    let mut rig = tab_rig();
    let baseline = rig.data.subscriber_count();
    assert_eq!(baseline, 1, "precondition: tab-a's nested leaf subscribed");

    rig.swap_key("tab-b", rig.t0); // outgoing = tab-a
    let mid = rig.t0 + Duration::from_millis(50);
    rig.pump(mid); // mid-fade — tab-a's cell still in flight
    rig.swap_key("tab-c", mid); // outgoing = tab-b; tab-a's cell overwritten

    assert!(
        rig.element.outgoing.is_some(),
        "precondition: the second fade is in flight"
    );
    // tab-b (outgoing) + tab-c (current) stay subscribed; the
    // overwritten tab-a cell must be gone — a leaked tab-a would read
    // baseline + 2.
    assert_eq!(
        rig.data.subscriber_count(),
        baseline + 1,
        "the overwritten in-flight outgoing cell's subscriptions must be released"
    );
}

/// A5 drop path 3 — unmounting the AnimatedContent itself mid-fade
/// through the blessed reconciler walk. The walk recurses `children()`
/// (the current child only); the outgoing cell is invisible to it, so
/// `on_unmount` must deep-clean the cell — releasing BOTH subtrees.
#[test]
fn element_unmount_mid_fade_releases_current_and_outgoing_subtrees() {
    let mut rig = tab_rig();
    let baseline = rig.data.subscriber_count();
    assert_eq!(baseline, 1, "precondition: tab-a's nested leaf subscribed");
    let leaf_a = rig.current_leaf_id();
    rig.swap_key("tab-b", rig.t0);
    rig.pump(rig.t0 + Duration::from_millis(50)); // mid-fade
    assert!(
        rig.element.outgoing.is_some(),
        "precondition: outgoing cell in flight at unmount time"
    );
    assert_eq!(
        rig.data.subscriber_count(),
        baseline + 1,
        "precondition: both tabs subscribed during the fade"
    );
    // Seed a use_state slot on the OUTGOING cell's nested leaf — the
    // on_unmount path must clean it through the LifecycleContext's
    // threaded storage.
    let _ = crate::state::get_or_init_state(
        &rig.harness.storage,
        leaf_a,
        StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Always,
        || 0_u32,
    );
    assert!(rig.harness.storage.read().has_state_for(leaf_a));

    // Unmount the AnimatedContent itself through the blessed walk.
    let runtime_ctx = RuntimeContext::new(rig.runtime.handle().clone());
    Reconciler::unmount_tree_with_cleanup(
        &mut rig.element,
        Some(&rig.harness.storage),
        &runtime_ctx,
    );

    assert_eq!(
        rig.data.subscriber_count(),
        0,
        "both the current and the in-flight outgoing subtree must unsubscribe"
    );
    assert!(
        !rig.harness.storage.read().has_state_for(leaf_a),
        "the outgoing leaf's use_state slot must drop on element unmount"
    );
}

// ====================================================================
// Render-only cross-fade ticks ride the paint-only dirty path (audit H9)
// ====================================================================

/// Audit H9: both cross-fade controllers fire on `Lane::Paint`
/// and their values are consumed only in `render()` (alpha multiplies),
/// so every mid-fade tick must mark the element **paint-only**, never
/// rebuild-dirty. The rebuild route ran recompose + reconcile + layout
/// on every frame of every tab switch.
#[test]
fn crossfade_tick_marks_paint_only_not_rebuild() {
    let mut rig = tab_rig();
    let element_id = rig.element.id;

    rig.swap_key("tab-b", rig.t0);
    // The swap rebuild may legitimately mark (structural change); the
    // per-tick discipline is what's under test — start from a clean
    // registry.
    let _ = rig.harness.registry.drain_all();

    // Anchor frame (lazy epoch), then advance to mid-fade so both
    // value-change listeners fire.
    rig.pump(rig.t0);
    rig.pump(rig.t0 + FADE / 2);

    let outgoing_alpha = rig
        .element
        .outgoing
        .as_ref()
        .expect("cross-fade in flight")
        .animation
        .value();
    assert!(
        outgoing_alpha > 0.0 && outgoing_alpha < 1.0,
        "precondition: mid-fade, got {outgoing_alpha}"
    );

    assert!(
        !rig.harness.registry.is_dirty(element_id),
        "render-only fade ticks must not mark the element rebuild-dirty"
    );
    let paint = rig.harness.registry.drain_paint_only();
    assert!(
        paint.contains(&element_id),
        "render-only fade ticks must mark the element paint-only"
    );
}

/// With ticks on the paint path, NOTHING runs the rebuild that performs
/// the outgoing drop — unless completion itself requests one. The
/// outgoing controller's `Completed` status transition must mark the
/// element rebuild-dirty exactly so the next reconcile pass executes
/// the fade-complete drop (the drop changes children — that IS a
/// rebuild-class change).
#[test]
fn fade_completion_marks_rebuild_so_the_drop_runs() {
    let mut rig = tab_rig();
    let baseline = rig.data.subscriber_count();
    let element_id = rig.element.id;

    rig.swap_key("tab-b", rig.t0);
    let _ = rig.harness.registry.drain_all();

    // Anchor, then run the fade to completion.
    rig.pump(rig.t0);
    let settled = rig.t0 + FADE + Duration::from_millis(1);
    rig.pump(settled);

    assert!(
        rig.harness.registry.is_dirty(element_id),
        "the outgoing fade's completion must mark the element rebuild-dirty \
         (the drop changes children; paint-only ticks never run rebuild)"
    );

    // The rebuild that the mark provokes performs the deep drop.
    rig.rebuild_same_key("tab-b", settled);
    assert!(
        rig.element.outgoing.is_none(),
        "completion-triggered rebuild must drop the settled outgoing cell"
    );
    assert_eq!(
        rig.data.subscriber_count(),
        baseline,
        "outgoing subtree's subscriptions must be released"
    );
}

/// A5's fourth wholesale-drop path (key-change arm, implicit else): a
/// re-key on a never-mounted element has no controllers to repurpose,
/// so the replaced `old_current` used to drop wholesale — leaking its
/// subscription tree. It must route through the deep teardown like
/// every other displaced subtree.
#[test]
fn never_mounted_rekey_releases_the_replaced_subtree() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let data = Observable::new(0_u32);

    let view_a = tab_view("tab-a", &data);
    let mut element = view_a.build(&mut harness.build_context(&env));
    assert_eq!(
        data.subscriber_count(),
        1,
        "precondition: tab-a's nested leaf subscribed at build"
    );

    // Re-key WITHOUT mounting: no scheduler, no controllers — the old
    // current child is displaced with no fade to ride.
    let view_b = tab_view("tab-b", &data);
    let mut ctx = harness.build_context(&env);
    View::rebuild(&view_b, &mut element, &mut ctx);

    assert!(
        element.outgoing.is_none(),
        "precondition: no outgoing cell without controllers"
    );
    assert_eq!(
        data.subscriber_count(),
        1,
        "the displaced never-mounted subtree's subscriptions must be released \
         (leak would read 2: replaced tab-a + new tab-b)"
    );
}
