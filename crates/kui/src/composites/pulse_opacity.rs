//! Opacity pulse — wraps a child view in a self-driving animation.
//!
//! The wrapped subtree's rendered opacity oscillates between
//! [`PulseOpacity::min_opacity`] and [`PulseOpacity::max_opacity`] using one
//! complete authored [`AnimationSpec`]. The default is an infinite 1.6-second
//! ease-in-out pulse; callers may replace it with any finite or repeating
//! tween, spring, sequence, or keyframe specification.
//!
//! ```ignore
//! use std::time::Duration;
//! use kui::animation::AnimationSpec;
//! use kui::composites::PulseOpacity;
//!
//! PulseOpacity::new(my_dot_view)
//!     .animation(AnimationSpec::linear(Duration::from_millis(600)))
//!     .min_opacity(0.4)
//! ```
//!
//! ## Why not `.animated_opacity(...)` or `.animation(spec, value)`?
//!
//! [`AnimatedOpacity`](crate::component::layout::AnimatedOpacity) is a
//! one-shot wrapper — it animates from `initial_opacity` toward `opacity`
//! at mount, then settles. Driving a continuous oscillation would
//! require the consumer to allocate its own controller and author an
//! infinite autoreversing timeline. `PulseOpacity` packages that pattern
//! as a single view so per-tile or per-row pulses don't reinvent it.
//!
//! The element owns one [`AnimationController`] across its mount lifetime.
//! Its targeted Paint registration marks the host element dirty on each
//! firing and once when Ambient activity pauses it. A paused pulse draws at
//! its authored `max_opacity`, then requests no frames until activity resumes.

use std::time::Duration;

use crate::animation::{
    AnimationChannel, AnimationController, AnimationSpec, Curve, ResolvedAnimationSpec,
};
use crate::component::{AnyView, BuildContext, DirtyFlags, Element, ElementNode, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A `View` wrapper that pulses its child's opacity.
///
/// Drives the child's rendered opacity from [`PulseOpacity::max_opacity`]
/// toward [`PulseOpacity::min_opacity`] through one complete animation. The
/// default animation autoreverses forever; a custom finite specification
/// settles at the terminal endpoint defined by its compiled timeline.
#[derive(Debug, Clone)]
pub struct PulseOpacity<Content> {
    content: Content,
    min_opacity: f32,
    max_opacity: f32,
    animation: AnimationSpec,
}

impl<Content: View> PulseOpacity<Content> {
    /// Default minimum opacity (mockup `@keyframes pulse` low point).
    pub const MIN_OPACITY: f32 = 0.4;

    /// Build a pulsing wrapper around `content` using the defaults:
    /// `min=0.4`, `max=1.0`, and one 800ms ease-in-out leg that
    /// autoreverses forever (a 1.6s full cycle).
    pub fn new(content: Content) -> Self {
        let animation = AnimationSpec::tween(Duration::from_millis(800), Curve::EaseInOut)
            .repeat_forever(true)
            .expect("the finite default pulse leg may repeat forever");
        Self {
            content,
            min_opacity: Self::MIN_OPACITY,
            max_opacity: 1.0,
            animation,
        }
    }

    /// Replace the complete authored animation.
    ///
    /// The normalized animation maps `max_opacity → min_opacity`. Delay,
    /// finite or infinite repetition, autoreverse, sequences, keyframes, and
    /// spring physics are preserved exactly through policy resolution.
    #[must_use]
    pub fn animation(mut self, animation: AnimationSpec) -> Self {
        self.animation = animation;
        self
    }

    /// Override the low point of the pulse. Default: 0.4.
    #[must_use]
    pub fn min_opacity(mut self, min: f32) -> Self {
        self.min_opacity = min.clamp(0.0, 1.0);
        self
    }

    /// Override the high point. Default: 1.0.
    #[must_use]
    pub fn max_opacity(mut self, max: f32) -> Self {
        self.max_opacity = max.clamp(0.0, 1.0);
        self
    }
}

impl<Content: View> View for PulseOpacity<Content> {
    type Element = PulseOpacityElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let child = self.content.build_any(ctx);
        PulseOpacityElement {
            id: ElementId::new(),
            params: PulseParams {
                min_opacity: self.min_opacity,
                max_opacity: self.max_opacity,
            },
            authored_animation: self.animation.clone(),
            resolved_animation: self
                .animation
                .resolve(ctx.animation_policy(), AnimationChannel::Opacity),
            controller: None,
            children: vec![child],
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own animation/config
    /// retargets are content-level; the child's outcome passes through
    /// (type switch replaces the element — structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        // Re-reconcile the child view in case the consumer re-built it.
        let (child_outcome, matched) = Reconciler::reconcile_any_with_outcome(
            &self.content,
            element.children[0].as_mut(),
            ctx,
        );
        let child_outcome = if matched {
            child_outcome
        } else {
            element.children[0] = Reconciler::build_settled(&self.content, ctx);
            RebuildOutcome::StructureChanged
        };
        let next_params = PulseParams {
            min_opacity: self.min_opacity,
            max_opacity: self.max_opacity,
        };
        let next_resolved = self
            .animation
            .resolve(ctx.animation_policy(), AnimationChannel::Opacity);
        let own_changed = element.params != next_params
            || element.authored_animation != self.animation
            || element.resolved_animation != next_resolved;
        if own_changed {
            element.params = next_params;
            element.authored_animation = self.animation.clone();
            element.resolved_animation = next_resolved;
            element.restart_animation();
        }
        element.dirty.clear_rebuild();
        let own = if own_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Opacity endpoints mapped onto the authored normalized animation.
#[derive(Debug, Clone, PartialEq)]
struct PulseParams {
    min_opacity: f32,
    max_opacity: f32,
}

/// Element backing [`PulseOpacity`].
pub struct PulseOpacityElement {
    id: ElementId,
    params: PulseParams,
    authored_animation: AnimationSpec,
    resolved_animation: Option<ResolvedAnimationSpec>,
    controller: Option<AnimationController>,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

impl PulseOpacityElement {
    /// Current animation value in `[min, max]`, or `max_opacity` while
    /// activity policy pauses the pulse. Returns `max_opacity`
    /// when the controller isn't attached yet (e.g. between view build
    /// and `on_mount`) so the first render isn't a black frame.
    fn current_opacity(&self) -> f32 {
        let params = &self.params;
        let Some(controller) = &self.controller else {
            return params.max_opacity;
        };
        if controller.is_resting() {
            return params.max_opacity;
        }
        #[allow(clippy::cast_possible_truncation)]
        let progress = controller.value() as f32;
        let opacity = params.min_opacity + (params.max_opacity - params.min_opacity) * progress;
        opacity.clamp(
            params.min_opacity.min(params.max_opacity),
            params.min_opacity.max(params.max_opacity),
        )
    }

    fn attach_controller(&mut self, ctx: &mut MountContext) {
        // ADR-047 O1: a decorative loop, so Ambient: about 30 fps, and paused
        // outside the key window.
        let controller = AnimationController::new(
            ctx.scheduler(),
            crate::frame::Lane::Paint,
            crate::frame::Activity::Ambient,
        );
        controller.set_value(1.0);

        // Every run starts through `animate_to_targeted`, so the controller's
        // registration marks this element on the Paint lane.
        // It also marks the transition to rest, when no value listener runs.
        // The pulse only multiplies the child's rendered alpha in `render()`
        // — layout is a transparent passthrough
        // and the controller fires on `Lane::Paint` — so a tick must repaint
        // the dot from the retained primitive cache, never re-run the view
        // factory / reconcile / layout. `Lane::Rebuild` would force a full
        // recompose on every frame this *continuous* pulse advances, pinning
        // ~50% of a core at the display refresh.
        self.controller = Some(controller);
        self.restart_animation();
    }

    fn restart_animation(&self) {
        let Some(controller) = &self.controller else {
            return;
        };
        let Some(animation) = self.resolved_animation.clone() else {
            controller.set_value(1.0);
            return;
        };

        // Reduced motion converts a non-essential infinite opacity pulse into
        // one finite courtesy fade. Run that courtesy from dim to full so its
        // stable endpoint is the non-animated visual. Finite authored specs
        // and essential infinite specs retain their normal max→min compiled
        // endpoint semantics.
        if self.authored_animation.is_infinite() && !animation.is_infinite() {
            controller.set_value(0.0);
            drop(controller.animate_to_targeted(1.0, animation, self.id));
        } else {
            controller.set_value(1.0);
            drop(controller.animate_to_targeted(0.0, animation, self.id));
        }
    }
}

impl Lifecycle for PulseOpacityElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        if self.controller.is_none() {
            self.attach_controller(ctx);
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        // Drop the controller so its targeted frame registration releases.
        if let Some(controller) = self.controller.take() {
            controller.stop();
        }
    }
}

impl Element for PulseOpacityElement {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent passthrough: the opacity pulse only multiplies the child's
        // rendered alpha, never its geometry. Measure + position the child in one
        // pass and adopt its size.
        let size = ctx.layout_child(&mut self.children[0], constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let opacity = self.current_opacity();
        let start = ctx.primitive_count();
        self.children[0].render(ctx, size);
        ctx.multiply_opacity_from(start, opacity);
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    use crate::animation::{AnimationClock, AnimationPolicy, FakeAnimationClock};
    use crate::component::Lifecycle;
    use crate::component::primitives::RectView;
    use crate::environment::Environment;
    use crate::lifecycle::MountContext;
    use crate::reactive::DirtyRegistry;
    use crate::scheduler::SchedulerBinding;
    use crate::style::Color;

    fn mount_pulse(
        view: PulseOpacity<RectView>,
        policy: AnimationPolicy,
        t0: Instant,
    ) -> (
        Arc<SchedulerBinding>,
        Arc<DirtyRegistry>,
        PulseOpacityElement,
    ) {
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        scheduler.attach_dirty_registry(&registry);
        let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(registry.clone());
        let mut env = Environment::new();
        env.insert(policy);
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut element = view.build(&mut build_ctx);
        mount_ctx.set_current_element_id(Some(element.id));
        element.on_mount(&mut mount_ctx);
        (scheduler, registry, element)
    }

    fn pump(scheduler: &SchedulerBinding, instant: Instant) {
        scheduler.fire_at(instant);
    }

    #[test]
    fn defaults_author_one_complete_repeat_forever_spec() {
        let pulse: PulseOpacity<RectView> = PulseOpacity::new(RectView::new().fill(Color::WHITE));
        let expected = AnimationSpec::tween(Duration::from_millis(800), Curve::EaseInOut)
            .repeat_forever(true)
            .expect("default pulse tween is repeatable");
        assert_eq!(pulse.min_opacity, 0.4);
        assert_eq!(pulse.max_opacity, 1.0);
        assert_eq!(pulse.animation, expected);
    }

    #[test]
    fn complete_animation_and_opacities_round_trip_via_builder() {
        let animation = AnimationSpec::linear(Duration::from_millis(500));
        let pulse: PulseOpacity<RectView> = PulseOpacity::new(RectView::new().fill(Color::WHITE))
            .animation(animation.clone())
            .min_opacity(0.1)
            .max_opacity(0.9);
        assert_eq!(pulse.animation, animation);
        assert_eq!(pulse.min_opacity, 0.1);
        assert_eq!(pulse.max_opacity, 0.9);
    }

    #[test]
    fn sequence_keyframe_and_repeat_structure_survives_build_resolution() {
        use crate::animation::{AnimationPolicy, AnimationStep, Keyframes};
        use crate::environment::Environment;

        let keyframes = Keyframes::linear([
            (Duration::ZERO, 0.0),
            (Duration::from_millis(40), 0.25),
            (Duration::from_millis(100), 1.0),
        ])
        .expect("strict keyframe times");
        let authored = AnimationSpec::sequence([
            AnimationStep::new(0.6, AnimationSpec::keyframes(keyframes))
                .expect("finite sequence waypoint"),
            AnimationStep::new(1.0, AnimationSpec::linear(Duration::from_millis(80)))
                .expect("finite sequence endpoint"),
        ])
        .expect("valid sequence")
        .repeat(3, true)
        .expect("finite sequence may repeat");
        let view =
            PulseOpacity::new(RectView::new().fill(Color::WHITE)).animation(authored.clone());
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);

        let element = view.build(&mut build_ctx);

        assert_eq!(element.authored_animation, authored);
        assert_eq!(
            element.resolved_animation,
            element
                .authored_animation
                .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
        );
    }

    #[test]
    fn opacity_inputs_clamp_to_unit_range() {
        let pulse: PulseOpacity<RectView> = PulseOpacity::new(RectView::new().fill(Color::WHITE))
            .min_opacity(-0.5)
            .max_opacity(2.0);
        assert_eq!(pulse.min_opacity, 0.0);
        assert_eq!(pulse.max_opacity, 1.0);
    }

    #[tokio::test]
    async fn reduced_motion_infinite_courtesy_finishes_full_and_unregisters() {
        let t0 = Instant::now();
        let view = PulseOpacity::new(RectView::new().fill(Color::WHITE));
        let (scheduler, _registry, element) = mount_pulse(view, AnimationPolicy::ReducedMotion, t0);

        assert_eq!(
            element.current_opacity(),
            PulseOpacity::<RectView>::MIN_OPACITY
        );
        assert_eq!(scheduler.registration_stats().firing(), 1);
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(100));

        assert_eq!(element.current_opacity(), 1.0);
        assert!(
            !element
                .controller
                .as_ref()
                .expect("mounted controller")
                .is_animating()
        );
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn disabled_motion_stays_full_without_registering_a_ticker() {
        let t0 = Instant::now();
        let view = PulseOpacity::new(RectView::new().fill(Color::WHITE));
        let (scheduler, _registry, element) = mount_pulse(view, AnimationPolicy::Disabled, t0);

        assert_eq!(element.current_opacity(), 1.0);
        assert!(
            !element
                .controller
                .as_ref()
                .expect("mounted controller")
                .is_animating()
        );
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn essential_infinite_pulse_remains_continuous_under_reduced_motion() {
        let t0 = Instant::now();
        let animation = AnimationSpec::linear(Duration::from_millis(200))
            .repeat_forever(true)
            .expect("finite tween can repeat forever")
            .essential();
        let view = PulseOpacity::new(RectView::new().fill(Color::WHITE)).animation(animation);
        let (scheduler, _registry, element) = mount_pulse(view, AnimationPolicy::ReducedMotion, t0);

        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(200));
        assert_eq!(
            element.current_opacity(),
            PulseOpacity::<RectView>::MIN_OPACITY
        );
        assert!(
            element
                .controller
                .as_ref()
                .expect("mounted controller")
                .is_animating()
        );
        assert!(
            scheduler.registration_stats().finite == 0,
            "essential repeat-forever pulse must remain a continuous ticker",
        );
    }

    #[tokio::test]
    async fn reduced_motion_finite_spec_preserves_its_terminal_endpoint() {
        let t0 = Instant::now();
        let view = PulseOpacity::new(RectView::new().fill(Color::WHITE))
            .animation(AnimationSpec::linear(Duration::from_millis(250)));
        let (scheduler, _registry, element) = mount_pulse(view, AnimationPolicy::ReducedMotion, t0);

        assert_eq!(element.current_opacity(), 1.0);
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(100));

        assert_eq!(
            element.current_opacity(),
            PulseOpacity::<RectView>::MIN_OPACITY
        );
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    /// Drive frames by hand against a properly-mounted pulse and assert
    /// the rendered opacity actually oscillates: down the first
    /// (max→min) leg, then back up the return leg. Reproduces the
    /// "dot doesn't blink" report at the element level.
    #[tokio::test]
    async fn pulse_opacity_uses_single_repeat_forever_simulation() {
        use std::time::Instant;

        use crate::animation::{AnimationClock, FakeAnimationClock};
        use crate::component::Lifecycle;
        use crate::environment::Environment;
        use crate::lifecycle::MountContext;
        use crate::reactive::DirtyRegistry;
        use crate::scheduler::SchedulerBinding;

        // A scheduler whose frames we pump by hand via `fire_at`.
        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        scheduler.attach_dirty_registry(&registry);
        let runtime = tokio::runtime::Handle::current();
        let mut mount_ctx =
            MountContext::new(runtime, scheduler.clone()).with_dirty_registry(registry);

        // Build + mount the default complete repeat-forever pulse.
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut element =
            PulseOpacity::new(RectView::new().fill(Color::WHITE)).build(&mut build_ctx);
        mount_ctx.set_current_element_id(Some(element.id));
        element.on_mount(&mut mount_ctx);

        // The pulse is a continuous source — it must not count as
        // bounded work, or `pump_until_idle` harnesses would spin
        // forever on any UI that shows the dot.
        assert!(
            scheduler.registration_stats().finite == 0,
            "pulse ticker must be marked continuous, not bounded work",
        );

        let pump = |t| {
            scheduler.fire_at(t);
        };

        let start = element.current_opacity();
        assert!(
            (start - 1.0).abs() < 1e-3,
            "starts fully opaque, got {start}"
        );

        // Anchor frame: the pulse ticker anchors its epoch to the first
        // frame that fires it (lazy epoch), reporting elapsed 0 here.
        pump(t0);
        // ~Halfway down the first (max→min) leg.
        pump(t0 + Duration::from_millis(400));
        let mid = element.current_opacity();
        assert!(
            mid < start - 0.05,
            "first leg must fade toward the 0.4 floor; start={start} mid={mid}"
        );

        // Bottom of the first iteration — autoreverse continues inside the
        // same compiled timeline and ticker.
        pump(t0 + Duration::from_millis(800));
        let bottom = element.current_opacity();

        // Halfway through the autoreversed iteration opacity must rise, with
        // exactly one continuous ticker still registered.
        pump(t0 + Duration::from_millis(1200));
        let rising = element.current_opacity();
        assert!(
            rising > bottom + 0.05,
            "return leg must ping-pong back up; bottom={bottom} rising={rising}"
        );
        assert!(
            element
                .controller
                .as_ref()
                .expect("mounted controller")
                .is_animating()
        );
        assert_eq!(scheduler.registration_cell_count(), 1);
        let stats = scheduler.registration_stats();
        assert_eq!(
            stats.waiting, 1,
            "the endless pulse parks until its next Ambient slot"
        );
        assert_eq!(stats.finite, 0, "the pulse remains unbounded work");
    }

    /// Config changes rebuild one repeat-forever timeline in place without
    /// reintroducing a status-listener leg loop.
    #[tokio::test]
    async fn rebuild_restarts_with_complete_finite_spec() {
        use std::time::Instant;

        use crate::animation::{AnimationClock, FakeAnimationClock};
        use crate::component::Lifecycle;
        use crate::environment::Environment;
        use crate::lifecycle::MountContext;
        use crate::reactive::DirtyRegistry;
        use crate::scheduler::SchedulerBinding;

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        scheduler.attach_dirty_registry(&registry);
        let runtime = tokio::runtime::Handle::current();
        let mut mount_ctx =
            MountContext::new(runtime, scheduler.clone()).with_dirty_registry(registry);

        // Build + mount the default complete repeat-forever pulse.
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut element =
            PulseOpacity::new(RectView::new().fill(Color::WHITE)).build(&mut build_ctx);
        mount_ctx.set_current_element_id(Some(element.id));
        element.on_mount(&mut mount_ctx);

        // Replace the default infinite pulse with a complete finite spec. The
        // persistent normalized controller resets to max and installs exactly
        // the authored finite run rather than manufacturing another pulse.
        let faster = PulseOpacity::new(RectView::new().fill(Color::WHITE))
            .animation(AnimationSpec::linear(Duration::from_millis(200)));
        assert!(faster.rebuild(&mut element, &mut build_ctx));

        let pump = |t| {
            scheduler.fire_at(t);
        };

        // Anchor the replacement timeline, then the finite run must reach min
        // and unregister. A stale default 800ms timeline would still be active
        // and near max.
        pump(t0);
        pump(t0 + Duration::from_millis(200));
        let after_new_run = element.current_opacity();
        assert!(
            (after_new_run - 0.4).abs() < 1e-3,
            "replacement must preserve the authored finite endpoint; got {after_new_run}"
        );
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn rebuild_re_resolves_authored_spec_when_policy_changes() {
        use crate::animation::AnimationPolicy;
        use crate::environment::Environment;

        let authored = AnimationSpec::linear(Duration::from_millis(250));
        let view =
            PulseOpacity::new(RectView::new().fill(Color::WHITE)).animation(authored.clone());
        let normal_env = Environment::new();
        let mut normal_ctx = crate::component::BuildContext::new(&normal_env);
        let mut element = view.build(&mut normal_ctx);
        assert_eq!(
            element.resolved_animation,
            authored.resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
        );

        let mut disabled_env = Environment::new();
        disabled_env.insert(AnimationPolicy::Disabled);
        let mut disabled_ctx = crate::component::BuildContext::new(&disabled_env);
        assert!(view.rebuild(&mut element, &mut disabled_ctx));
        assert_eq!(element.authored_animation, authored);
        assert_eq!(element.resolved_animation, None);
    }

    /// A render-only opacity pulse must mark its host element **paint-only**,
    /// never rebuild-dirty. Routing an opacity tick through the rebuild dirty
    /// set forces a full root-view-factory recompose + reconcile + layout on
    /// every animated frame — the cause of ~50% idle CPU from a single
    /// pulsing dot. Paint-only keeps the tick on the retained-primitive
    /// repaint path (no rebuild, no layout). Reproduces that report at the
    /// element level.
    #[tokio::test]
    async fn pulse_tick_marks_paint_only_not_rebuild() {
        use std::time::Instant;

        use crate::animation::{AnimationClock, FakeAnimationClock};
        use crate::component::Lifecycle;
        use crate::environment::Environment;
        use crate::lifecycle::MountContext;
        use crate::reactive::DirtyRegistry;
        use crate::scheduler::SchedulerBinding;

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        scheduler.attach_dirty_registry(&registry);
        let runtime = tokio::runtime::Handle::current();
        let mut mount_ctx =
            MountContext::new(runtime, scheduler.clone()).with_dirty_registry(registry.clone());

        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut element =
            PulseOpacity::new(RectView::new().fill(Color::WHITE)).build(&mut build_ctx);
        let element_id = element.id;
        mount_ctx.set_current_element_id(Some(element_id));
        element.on_mount(&mut mount_ctx);

        // Anchor frame (lazy epoch: the pulse ticker reports elapsed 0 on
        // its first fire), then advance the pulse so its targeted
        // registration marks this frame.
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(400));

        // The opacity actually moved — the animation is live and wants a repaint.
        assert!(
            element.current_opacity() < 1.0 - 1e-3,
            "pulse must have advanced off its 1.0 start"
        );

        // ...but a render-only tick must NOT land in the rebuild dirty set
        // (which would trip `evaluate_dirty_triggers` into a full recompose).
        assert!(
            !registry.is_dirty(element_id),
            "render-only pulse tick must not mark the element rebuild-dirty"
        );
        // It must land on the paint-only path instead.
        let paint = registry.drain_paint_only();
        assert!(
            paint.contains(&element_id),
            "render-only pulse tick must mark the element paint-only"
        );
    }

    /// An Ambient pause paints the authored peak rest state once, then stays
    /// asleep until activity changes, including a peak below full opacity.
    #[tokio::test]
    async fn a_background_pulse_repaints_its_peak_once_and_stays_asleep() {
        use crate::frame::{ActivityState, FOREGROUND, FrameKind, Lane};
        use crate::scheduler::frame_info_at;

        let t0 = Instant::now();
        let view = PulseOpacity::new(RectView::new().fill(Color::WHITE)).max_opacity(0.8);
        let (scheduler, registry, element) = mount_pulse(view, AnimationPolicy::Normal, t0);
        let period = Duration::from_micros(8_333);
        pump(&scheduler, t0);
        pump(&scheduler, t0 + Duration::from_millis(400));
        assert!(element.current_opacity() < 0.8);
        let _ = registry.drain_paint_only();

        let background = ActivityState {
            key: false,
            ..FOREGROUND
        };
        let rest_at = t0 + Duration::from_millis(416);
        let fired = scheduler.fire(
            &frame_info_at(50, rest_at, period, FrameKind::Animation),
            &background,
        );
        assert_eq!(
            element.current_opacity(),
            0.8,
            "a paused pulse rests at its authored peak"
        );
        assert!(fired.lanes.contains(Lane::Paint));
        assert!(registry.drain_paint_only().contains(&element.id));
        assert_eq!(scheduler.registration_stats().paused, 1);
        assert_eq!(
            scheduler.next_wake(),
            None,
            "the rest repaint schedules no wake"
        );
        scheduler.recycle(fired);

        for slot in 1_u32..=12 {
            let fired = scheduler.fire(
                &frame_info_at(
                    50 + u64::from(slot),
                    rest_at + period * slot,
                    period,
                    FrameKind::Animation,
                ),
                &background,
            );
            assert!(fired.is_empty(), "a resting pulse produces no more frames");
            assert_eq!(element.current_opacity(), 0.8);
            assert_eq!(scheduler.next_wake(), None);
            scheduler.recycle(fired);
        }
        assert!(registry.drain_paint_only().is_empty());

        let fired = scheduler.fire(
            &frame_info_at(63, rest_at + period * 13, period, FrameKind::Animation),
            &FOREGROUND,
        );
        assert!(fired.lanes.contains(Lane::Paint));
        assert!(
            element.current_opacity() <= 0.8,
            "foreground restores the authored opacity range"
        );
        assert!(scheduler.next_wake().is_some());
        scheduler.recycle(fired);
    }

    /// ADR-047 O1: the pulse is Ambient. It pauses outside the key window and
    /// fires again once the window is key.
    #[tokio::test]
    async fn the_pulse_is_ambient_and_pauses_outside_the_key_window() {
        use crate::frame::{ActivityState, FOREGROUND, FrameKind, Lane};
        use crate::scheduler::frame_info_at;

        let t0 = Instant::now();
        let view = PulseOpacity::new(RectView::new().fill(Color::WHITE));
        let (scheduler, _registry, _element) = mount_pulse(view, AnimationPolicy::Normal, t0);
        let period = Duration::from_micros(8_333);
        let background = ActivityState {
            key: false,
            ..FOREGROUND
        };
        let fired = scheduler.fire(
            &frame_info_at(0, t0, period, FrameKind::Animation),
            &background,
        );
        assert!(
            fired.lanes.contains(Lane::Paint),
            "an ambient pulse paints its rest state once"
        );
        assert_eq!(scheduler.registration_stats().paused, 1);
        let fired = scheduler.fire(
            &frame_info_at(1, t0 + period, period, FrameKind::Animation),
            &FOREGROUND,
        );
        assert!(fired.lanes.contains(Lane::Paint));
    }
}
