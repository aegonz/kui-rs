//! AnimationSpec and visual-effect view wrappers.

use std::sync::Arc;

use crate::animation::{AnimationPolicy, AnimationSpec, Transaction};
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

mod modifiers;
mod transform;
mod transition;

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
        self.offset.attach_if_pending(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.scale.attach_if_pending(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.rotation.attach_if_pending(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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
        self.progress.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::animation::Transition;
    use crate::component::AnimationModifiers;
    use crate::component::primitives::RectView;
    use crate::environment::Environment;
    use crate::style::Color;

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
}
