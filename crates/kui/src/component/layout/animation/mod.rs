//! AnimationSpec and visual-effect view wrappers.

use std::sync::Arc;

use crate::animation::{AnimationInvalidation, AnimationPolicy, AnimationSpec, Transaction};
use crate::component::ElementNode;
use crate::component::context::BuildContext;
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

mod matched_geometry;
mod modifiers;
mod transform;
mod transition;

pub use matched_geometry::{MatchedGeometryEffect, MatchedGeometryElement};
pub use modifiers::{
    AnimationPolicyElement, AnimationPolicyProvider, TransactionElement, TransactionModifier,
};
pub use transform::{TransformEffect, TransformEffectElement};
pub use transition::{TransitionElement, TransitionView};

use crate::component::context::LayoutCtx;

/// Applies an implicit animation when `value` changes.
#[derive(Debug, Clone)]
pub struct AnimationModifier<Content, Value> {
    content: Content,
    animation: AnimationSpec,
    value: Value,
}

impl<Content: View, Value> AnimationModifier<Content, Value>
where
    Value: Clone + PartialEq + Send + Sync + 'static,
{
    /// Create an implicit animation modifier.
    #[inline]
    pub fn new(content: Content, animation: AnimationSpec, value: Value) -> Self {
        Self {
            content,
            animation,
            value,
        }
    }
}

impl<Content, Value> View for AnimationModifier<Content, Value>
where
    Content: View,
    Value: Clone + PartialEq + Send + Sync + 'static,
{
    type Element = AnimationElement<Value>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AnimationElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: [Rect::ZERO],
            retained: RetainedRemovals::default(),
            value: self.value.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let value_changed = element.value != self.value;
        element.value = self.value.clone();

        let child_outcome = if value_changed {
            let tx = ctx
                .transaction()
                .merged(Transaction::animated(self.animation.clone()));
            ctx.with_transaction(tx, |ctx| {
                reconcile_child(
                    &self.content,
                    &mut element.child,
                    element.child_bounds[0],
                    &mut element.retained,
                    ctx,
                )
            })
        } else {
            reconcile_child(
                &self.content,
                &mut element.child,
                element.child_bounds[0],
                &mut element.retained,
                ctx,
            )
        };

        element.dirty.clear_rebuild();
        let own = if value_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`AnimationModifier`].
pub struct AnimationElement<Value> {
    id: ElementId,
    child: ElementNode,
    child_bounds: [Rect; 1],
    retained: RetainedRemovals,
    value: Value,
    dirty: DirtyFlags,
}

impl<Value: Send + 'static> Element for AnimationElement<Value> {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward constraints to the child (the owner
        // caches it), record its LOCAL bounds at origin, return the child size.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        child_size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render_culled(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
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

    fn element_id(&self) -> ElementId {
        self.id
    }
}

pub(super) fn edited_transaction(
    mut transaction: Transaction,
    edit: &Arc<dyn Fn(&mut Transaction) + Send + Sync>,
) -> Transaction {
    edit(&mut transaction);
    transaction
}

pub(super) fn reconcile_child<Content: View>(
    content: &Content,
    child: &mut ElementNode,
    child_bounds: Rect,
    retained: &mut RetainedRemovals,
    ctx: &mut BuildContext,
) -> crate::component::RebuildOutcome {
    // Outcome-preserving single-child reconcile (audit G1 step 3): the
    // child's structural signal passes through; a type switch replaces
    // the element and reports StructureChanged.
    Reconciler::reconcile_child_outcome(content, child, child_bounds, retained, ctx)
}

pub(super) fn policy_environment(parent: &Environment, policy: AnimationPolicy) -> Environment {
    let mut env = parent.child();
    env.insert(policy);
    env
}

pub(crate) fn transition_transaction(transaction: Transaction) -> Transaction {
    if transaction.animation().is_some() || transaction.disables_animations() {
        transaction
    } else {
        transaction.with_animation(Some(AnimationSpec::default()))
    }
}

impl<Value: Send + 'static> Lifecycle for AnimationElement<Value> {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for TransactionElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for AnimationPolicyElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for TransformEffectElement {
    fn on_mount(&mut self, ctx: &mut crate::lifecycle::MountContext) {
        // Transform effects (offset / scale / rotation) re-render the
        // child untouched and apply the transform on output — purely
        // render-time.
        self.offset.attach(ctx, AnimationInvalidation::Paint);
        self.scale.attach(ctx, AnimationInvalidation::Paint);
        self.rotation.attach(ctx, AnimationInvalidation::Paint);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.offset.detach();
        self.scale.detach();
        self.rotation.detach();
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for TransitionElement {
    fn on_mount(&mut self, ctx: &mut crate::lifecycle::MountContext) {
        self.progress.attach(ctx, AnimationInvalidation::Paint);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.progress.detach();
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }

    fn begin_removal_transition(
        &mut self,
        transaction: Transaction,
        _ctx: &LifecycleContext,
    ) -> bool {
        self.start_removal(transaction);
        true
    }

    fn removal_transition_complete(&self, _ctx: &LifecycleContext) -> bool {
        self.is_removal_complete()
    }
}

impl Lifecycle for MatchedGeometryElement {
    fn on_mount(&mut self, ctx: &mut crate::lifecycle::MountContext) {
        // Matched-geometry transforms render-only — the child lays out
        // at its target rect, the wrapper just paints the in-flight
        // transform on top.
        self.visual_rect.attach(ctx, AnimationInvalidation::Paint);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.visual_rect.detach();
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl<Value: Send + 'static> EventHandler for AnimationElement<Value> {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for TransactionElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for AnimationPolicyElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for TransformEffectElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for TransitionElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl EventHandler for MatchedGeometryElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::animation::{
        AnimatedField, AnimationClock, FakeAnimationClock, MatchedGeometryKey,
        MatchedGeometryNamespace, MatchedGeometryRegistry, MatchedGeometryRole, Transition,
    };
    use crate::component::AnimationModifiers;
    use crate::component::primitives::RectView;
    use crate::component::services::ComponentServices;
    use crate::environment::Environment;
    use crate::scheduler::SchedulerBinding;
    use crate::style::Color;

    /// Wire a `MatchedGeometryElement`'s `visual_rect` to a freshly
    /// constructed [`SchedulerBinding`] backed by a [`FakeAnimationClock`]
    /// so tests can drive frames against it. Returns the binding (and
    /// the anchor time `t0`) so the test can pump frames.
    fn attach_visual_rect(
        element: &mut MatchedGeometryElement,
    ) -> (Arc<SchedulerBinding>, Instant) {
        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0));
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
        element
            .visual_rect
            .attach_explicit(&binding, None, AnimationInvalidation::Paint);
        (binding, t0)
    }

    fn pump(binding: &Arc<SchedulerBinding>, t: Instant) {
        binding.handle_begin_frame(t);
        binding.handle_post_frame_callbacks();
    }

    /// Build a single-pass [`LayoutCtx`] wired to a matched-geometry registry.
    ///
    /// layout-v2: `LayoutCtx::for_test` carries no services, so the
    /// matched-geometry tests construct the context directly via the
    /// crate-private `LayoutCtx::new` with a [`ComponentServices`] bundle that
    /// holds the registry (the old `LayoutContext::with_matched_geometry`
    /// convenience constructor has no `LayoutCtx` analogue).
    fn matched_geometry_layout_ctx<'a>(
        owner: &'a mut crate::layout::LayoutOwner,
        env: &'a Environment,
        transaction: &'a Transaction,
        services: &'a ComponentServices,
    ) -> LayoutCtx<'a> {
        LayoutCtx::new(
            owner,
            env,
            transaction,
            Instant::now(),
            Some(services),
            None,
            None,
            crate::layout::EdgeInsets::ZERO,
            false,
        )
    }

    #[test]
    fn animation_modifier_applies_transaction_when_value_changes() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = RectView::filled(Color::RED).animation(AnimationSpec::snappy(), false);
        let mut element = view.build(&mut ctx);

        let view = RectView::filled(Color::BLUE).animation(AnimationSpec::snappy(), true);
        assert!(view.rebuild(&mut element, &mut ctx));
    }

    #[test]
    fn transaction_modifier_edits_inherited_transaction() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let edited = Arc::new(AtomicBool::new(false));
        let edited_clone = Arc::clone(&edited);
        let view = RectView::filled(Color::RED).transaction(move |tx| {
            *tx = tx.clone().with_disabled(true);
            edited_clone.store(true, Ordering::Relaxed);
        });

        let _element = view.build(&mut ctx);

        assert!(edited.load(Ordering::Relaxed));
    }

    #[derive(Clone)]
    struct PolicyProbe {
        seen: Arc<std::sync::Mutex<Option<AnimationPolicy>>>,
    }

    struct PolicyProbeElement {
        seen: Arc<std::sync::Mutex<Option<AnimationPolicy>>>,
        id: ElementId,
    }

    impl View for PolicyProbe {
        type Element = PolicyProbeElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            *self.seen.lock().expect("policy probe mutex poisoned") =
                Some(ctx.transaction().policy());
            PolicyProbeElement {
                seen: Arc::clone(&self.seen),
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            *element.seen.lock().expect("policy probe mutex poisoned") =
                Some(ctx.transaction().policy());
            false
        }
    }

    impl Element for PolicyProbeElement {
        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
            // Layout-time consumers read the policy from the ENVIRONMENT
            // (`LayoutCtx::animation_policy` — the read ScrollView and
            // VirtualGrid cache), so that is what the probe records here.
            *self.seen.lock().expect("policy probe mutex poisoned") = Some(ctx.animation_policy());
            // layout-v2: honor the incoming constraints so the owner's
            // `constrain(returned) == returned` invariant holds. A naked
            // `Size::ZERO` trips it under a tight box (the provider forwards
            // its `Exact(1, 1)` constraints unchanged); the probe only cares
            // about the scoped policy, so it adopts the constrained zero.
            constraints.constrain(Size::ZERO)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[test]
    fn animation_policy_provider_scopes_build_and_layout_policy() {
        // The policy provider scopes the child's transaction policy at BUILD
        // time (the child is built under a policy-tagged transaction) AND the
        // env-carried policy during LAYOUT (audit C-023: the layout walk
        // threads the scoped environment via `layout_child_in_env`, so
        // `LayoutCtx::animation_policy` below the provider — ScrollView's /
        // VirtualGrid's cached policy — sees the scoped value). Only the
        // TRANSACTION tag stays build-scoped: `LayoutCtx` carries one
        // transaction per pass, and no layout-time consumer reads it for
        // policy.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        ctx.set_transaction(Transaction::animated(AnimationSpec::snappy()));
        let seen = Arc::new(std::sync::Mutex::new(None));
        let view = AnimationPolicyProvider::new(
            PolicyProbe {
                seen: Arc::clone(&seen),
            },
            AnimationPolicy::ReducedMotion,
        );

        let mut element = view.build(&mut ctx);

        assert_eq!(
            *seen.lock().expect("policy probe mutex poisoned"),
            Some(AnimationPolicy::ReducedMotion)
        );

        // Clear the build-time recording so the post-layout assertion can
        // only be satisfied by the LAYOUT pass re-scoping the policy.
        *seen.lock().expect("policy probe mutex poisoned") = None;

        let transaction = Transaction::animated(AnimationSpec::snappy());
        let mut owner = crate::layout::LayoutOwner::new();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(1.0, 1.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            *seen.lock().expect("policy probe mutex poisoned"),
            Some(AnimationPolicy::ReducedMotion),
            "the provider must re-scope the environment policy during layout \
             (audit C-023)"
        );
    }

    #[test]
    fn transition_wrapper_emits_partially_transparent_insertion() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        build_ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let view = RectView::filled(Color::WHITE)
            .size(10.0, 10.0)
            .transition(Transition::opacity());
        let element = view.build(&mut build_ctx);
        let mut render_ctx = RenderContext::new();

        Element::render(&element, &mut render_ctx, Size::new(10.0, 10.0));

        assert!(!render_ctx.primitives().is_empty());
    }

    #[tokio::test]
    async fn matched_geometry_uses_previous_registry_rect_for_new_destination() {
        // layout-v2: single-pass `layout` records the wrapper's LOCAL rect
        // (origin ZERO, size from the incoming constraints) into the registry
        // and uses it as the tween target — the old `layout_children` recorded
        // the parent-assigned ABSOLUTE rect (see the UNCERTAIN note on
        // `MatchedGeometryElement::layout`). The surviving contract this test
        // pins: on first layout the wrapper resets `visual_rect` to the
        // registry's PREVIOUS rect and tweens from there toward the new local
        // bounds. We give the child a tight box so its measured size is known,
        // and assert the tween interpolates from `previous` toward the local
        // (origin-ZERO) target rather than asserting absolute origins.
        let env = Environment::new();
        let registry = MatchedGeometryRegistry::default();
        let namespace = MatchedGeometryNamespace::new();
        let key = MatchedGeometryKey::new("hero", namespace);
        let previous = Rect::from_xywh(4.0, 5.0, 20.0, 22.0);
        // Local target produced by the wrapper: origin ZERO, size = constraints.
        let target = Rect::from_xywh(0.0, 0.0, 80.0, 90.0);

        registry.begin_layout();
        registry.record(key, previous);
        registry.begin_layout();

        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        build_ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let view = MatchedGeometryEffect::new(RectView::filled(Color::WHITE), key);
        let mut element = view.build(&mut build_ctx);
        let (binding, t0) = attach_visual_rect(&mut element);
        let transaction = build_ctx.transaction();
        let services = ComponentServices::new().with_matched_geometry(registry.clone());
        let mut owner = crate::layout::LayoutOwner::new();
        let mut layout_ctx = matched_geometry_layout_ctx(&mut owner, &env, &transaction, &services);

        Element::layout(
            &mut element,
            BoxConstraints::tight(target.size),
            &mut layout_ctx,
        );

        assert_eq!(element.current_rect, target);
        assert_eq!(element.visual_rect.target(), &target);
        // Anchor frame: the tween's ticker anchors its epoch to the first
        // frame that fires it (lazy epoch), reporting elapsed 0 here.
        pump(&binding, t0);
        // Sample mid-flight: tween animates `previous → target` over 100 ms,
        // so 50 ms in the x-origin should sit strictly between them (here the
        // target origin is 0, so the x-origin shrinks from previous toward 0).
        pump(&binding, t0 + Duration::from_millis(50));
        let sampled = element.visual_rect.value();
        assert!(sampled.origin.x < previous.origin.x);
        assert!(sampled.origin.x > target.origin.x);
    }

    /// End-to-end matched-geometry tween test: drive two complete layout
    /// frames through a source-tagged element followed by a destination-
    /// tagged element with the same key, and assert the destination's
    /// `visual_rect` is *actively* animating from the source's last
    /// recorded bounds toward the destination's new bounds.
    ///
    /// This is the visual contract the matched-geometry registry exists
    /// to enforce: when a source/destination pair swaps across frames,
    /// the surviving wrapper picks up the tween from the other side's
    /// last position and the active flag flips on so the animation
    /// driver schedules a redraw.
    #[tokio::test]
    async fn matched_geometry_swap_drives_active_tween_across_frames() {
        // layout-v2: the wrapper records its LOCAL rect (origin ZERO, size from
        // the incoming constraints) instead of the parent-assigned ABSOLUTE
        // rect (see the UNCERTAIN note on `MatchedGeometryElement::layout`). The
        // cross-frame swap contract still holds: frame 2's destination picks up
        // frame 1's source rect as "previous" and tweens from there. With local
        // rects both origins are ZERO, so we drive distinct SIZES across the two
        // frames and assert the in-flight tween interpolates width (the spatial
        // origin assertion the old absolute path used is no longer meaningful).
        let env = Environment::new();
        let registry = MatchedGeometryRegistry::default();
        let namespace = MatchedGeometryNamespace::new();
        let key = MatchedGeometryKey::new("hero", namespace);
        let source_size = Size::new(40.0, 40.0);
        let destination_size = Size::new(80.0, 80.0);
        // Local target rect the destination wrapper produces (origin ZERO).
        let destination_rect = Rect::new(Point::ZERO, destination_size);
        let animation = AnimationSpec::linear(Duration::from_millis(200));

        // Frame 1 — source side records its bounds, destination wrapper
        // hasn't laid out yet.
        registry.begin_layout();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        build_ctx.set_transaction(Transaction::animated(animation.clone()));
        let source_view = MatchedGeometryEffect::new(RectView::filled(Color::WHITE), key).source();
        let mut source_element = source_view.build(&mut build_ctx);
        let tx_a = Transaction::animated(animation.clone());
        let services_a = ComponentServices::new().with_matched_geometry(registry.clone());
        let mut owner_a = crate::layout::LayoutOwner::new();
        let mut layout_ctx = matched_geometry_layout_ctx(&mut owner_a, &env, &tx_a, &services_a);
        Element::layout(
            &mut source_element,
            BoxConstraints::tight(source_size),
            &mut layout_ctx,
        );

        // Frame 2 — the source element is gone; a destination wrapper
        // with the same key lays out at a new rect. Because the registry
        // promoted the source's position to "previous", the destination
        // initialises its animation from the source rect.
        registry.begin_layout();
        let mut build_ctx_b = BuildContext::new(&env);
        build_ctx_b.set_transaction(Transaction::animated(animation.clone()));
        let destination_view =
            MatchedGeometryEffect::new(RectView::filled(Color::WHITE), key).destination();
        let mut destination_element = destination_view.build(&mut build_ctx_b);
        let (binding, t0) = attach_visual_rect(&mut destination_element);
        let tx_b = Transaction::animated(animation);
        let services_b = ComponentServices::new().with_matched_geometry(registry.clone());
        let mut owner_b = crate::layout::LayoutOwner::new();
        let mut layout_ctx_b = matched_geometry_layout_ctx(&mut owner_b, &env, &tx_b, &services_b);
        Element::layout(
            &mut destination_element,
            BoxConstraints::tight(destination_size),
            &mut layout_ctx_b,
        );

        // The destination wrapper must report the swap as an in-flight
        // tween (controller animating, target == destination local rect,
        // sample mid-way somewhere between source and destination size).
        assert_eq!(destination_element.visual_rect.target(), &destination_rect);
        assert!(
            destination_element.visual_rect.is_animating(),
            "controller must be animating after the source/destination swap \
             so the binding produces frames",
        );
        // Anchor frame: the tween's ticker anchors its epoch to the first
        // frame that fires it (lazy epoch), reporting elapsed 0 here.
        pump(&binding, t0);
        // AnimationSpec is 200 ms total; sample at 100 ms in.
        pump(&binding, t0 + Duration::from_millis(100));
        let mid_sample = destination_element.visual_rect.value();
        assert!(
            mid_sample.size.width > source_size.width
                && mid_sample.size.width < destination_size.width,
            "mid-flight sample width {} should sit between source ({}) and destination ({})",
            mid_sample.size.width,
            source_size.width,
            destination_size.width
        );
    }

    /// Pin down the matched-geometry visual contract: even when layout
    /// runs again mid-animation with a *new* target rect, the effect's
    /// rendered transform continues to interpolate smoothly without
    /// snapping to the new target. This is the property the lookahead
    /// rework was scoped to guarantee — verifying that the existing
    /// implementation already meets it via velocity-carry retargeting.
    #[tokio::test]
    async fn matched_geometry_visual_transform_does_not_snap_under_mid_flight_relayout() {
        // layout-v2: single-pass `layout` records the wrapper's LOCAL rect
        // (origin ZERO, size from constraints), so the old origin-based
        // continuity assertion (which relied on parent-assigned ABSOLUTE
        // origins) is no longer meaningful — every recorded origin is ZERO.
        // The "no snap under mid-flight relayout" contract is preserved by
        // driving distinct SIZES across the retarget and asserting WIDTH
        // continuity across the relayout (velocity-carry retargeting keeps the
        // value continuous regardless of which dimension carries the motion).
        let env = Environment::new();
        let registry = MatchedGeometryRegistry::default();
        let namespace = MatchedGeometryNamespace::new();
        let key = MatchedGeometryKey::new("hero", namespace);
        let from = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let first_target = Size::new(110.0, 10.0);
        let second_target = Size::new(60.0, 10.0);

        registry.begin_layout();
        registry.record(key, from);
        registry.begin_layout();

        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let animation = AnimationSpec::linear(Duration::from_millis(200));
        build_ctx.set_transaction(Transaction::animated(animation.clone()));
        let view = MatchedGeometryEffect::new(RectView::filled(Color::WHITE), key);
        let mut element = view.build(&mut build_ctx);
        let (binding, t0) = attach_visual_rect(&mut element);
        let tx_a = Transaction::animated(animation.clone());
        let services_a = ComponentServices::new().with_matched_geometry(registry.clone());
        let mut owner_a = crate::layout::LayoutOwner::new();
        let mut layout_ctx = matched_geometry_layout_ctx(&mut owner_a, &env, &tx_a, &services_a);

        Element::layout(
            &mut element,
            BoxConstraints::tight(first_target),
            &mut layout_ctx,
        );
        // Sample mid-flight (100 ms into a 200 ms tween).
        pump(&binding, t0 + Duration::from_millis(100));
        let mid_t0 = element.visual_rect.value();

        // Mid-flight retarget to new bounds while the previous animation is
        // still progressing. The set_target call inside `layout` sees
        // `current = mid_t0` and starts a new animation from there toward to_b.
        let tx_mid = Transaction::animated(animation);
        let services_mid = ComponentServices::new().with_matched_geometry(registry.clone());
        let mut owner_mid = crate::layout::LayoutOwner::new();
        let mut layout_ctx_mid =
            matched_geometry_layout_ctx(&mut owner_mid, &env, &tx_mid, &services_mid);
        Element::layout(
            &mut element,
            BoxConstraints::tight(second_target),
            &mut layout_ctx_mid,
        );

        // Sample one frame after the relayout: the value must be
        // continuous with the in-flight position — i.e., no snap.
        pump(&binding, t0 + Duration::from_millis(116));
        let post_relayout = element.visual_rect.value();
        let mid_w = mid_t0.size.width;
        let post_w = post_relayout.size.width;
        assert!(
            (post_w - mid_w).abs() < 8.0,
            "visual rect should continue smoothly across relayout: \
             mid_w={mid_w}, post_w={post_w}"
        );
    }

    /// Spy element that records the constraints it is measured under so tests
    /// can verify the wrapper forwards measurement to its child.
    ///
    /// layout-v2: this previously recorded the separate `lookahead_layout`
    /// target-bounds pass; that pass is gone, so it now records inside the
    /// single-pass `layout` (the only measurement path).
    struct LookaheadSpy {
        recorded: Arc<std::sync::Mutex<Vec<Rect>>>,
        dirty: DirtyFlags,
        id: ElementId,
    }

    impl LookaheadSpy {
        fn new() -> (Self, Arc<std::sync::Mutex<Vec<Rect>>>) {
            let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    recorded: Arc::clone(&recorded),
                    dirty: DirtyFlags::default(),
                    id: ElementId::new(),
                },
                recorded,
            )
        }
    }

    impl Element for LookaheadSpy {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            // layout-v2: record the constraints' max as the "target bounds" the
            // child is measured against. The old `lookahead_layout` hook (a
            // separate target-bounds pass) is gone; single-pass layout is the
            // only measurement path, so the spy records here instead.
            self.recorded
                .lock()
                .expect("lookahead spy mutex poisoned")
                .push(Rect::new(Point::ZERO, _constraints.max));
            Size::new(10.0, 10.0)
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }
        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }
        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[test]
    fn matched_geometry_measures_child_with_target_constraints() {
        // layout-v2: the separate `lookahead_layout` target-bounds pass is gone.
        // Single-pass `layout` forwards the wrapper's incoming constraints
        // straight to the child via `layout_child`, so the child is measured
        // against the target size in one pass. The spy records the constraints'
        // max it was measured under; since `BoxConstraints` carries size but not
        // a parent-assigned origin, we assert the recorded SIZE matches the
        // target (the old absolute target ORIGIN is no longer threaded).
        let env = Environment::new();
        let registry = MatchedGeometryRegistry::default();
        let namespace = MatchedGeometryNamespace::new();
        let key = MatchedGeometryKey::new("hero", namespace);
        registry.begin_layout();

        // Build a MatchedGeometryElement around a spy by hand so we can
        // observe the measurement call without going through a separate view.
        let (spy, recorded) = LookaheadSpy::new();
        let mut element = MatchedGeometryElement {
            id: ElementId::new(),
            child: ElementNode::new(spy),
            key,
            role: MatchedGeometryRole::Automatic,
            child_bounds: [Rect::ZERO],
            current_rect: Rect::ZERO,
            visual_rect: AnimatedField::new(Rect::ZERO),
            pending_transaction: Transaction::default(),
            has_layout: false,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::default(),
        };
        let target = Rect::from_xywh(20.0, 30.0, 40.0, 50.0);
        let transaction = Transaction::default();
        let services = ComponentServices::new().with_matched_geometry(registry);
        let mut owner = crate::layout::LayoutOwner::new();
        let mut layout_ctx = matched_geometry_layout_ctx(&mut owner, &env, &transaction, &services);
        // Loose (not tight) constraints so the spy's fixed 10x10 size stays
        // within bounds (the single-pass owner debug-asserts the returned size
        // is inside its constraints). The spy records the constraints' max.
        Element::layout(
            &mut element,
            BoxConstraints::loose(target.size),
            &mut layout_ctx,
        );

        let recorded = recorded.lock().expect("lookahead spy mutex poisoned");
        assert_eq!(recorded.len(), 1, "child should be measured exactly once");
        assert_eq!(recorded[0].size, target.size);
    }
}
