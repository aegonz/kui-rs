//! Transaction and animation-policy modifier wrappers.

use std::sync::Arc;

use crate::animation::{AnimationPolicy, Transaction};
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{AnyView, Element, EventHandler, Lifecycle, View};
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::render::RenderContext;

use super::{edited_transaction, policy_environment, reconcile_child};

/// Edits the inherited animation transaction for a subtree.
pub struct TransactionModifier<Content> {
    content: Content,
    edit: Arc<dyn Fn(&mut Transaction) + Send + Sync>,
}

impl<Content: View> TransactionModifier<Content> {
    /// Create a transaction modifier.
    #[inline]
    pub fn new(content: Content, edit: impl Fn(&mut Transaction) + Send + Sync + 'static) -> Self {
        Self {
            content,
            edit: Arc::new(edit),
        }
    }
}

impl<Content: View> View for TransactionModifier<Content> {
    type Element = TransactionElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let tx = edited_transaction(ctx.transaction(), &self.edit);
        let child = ctx.with_transaction(tx, |ctx| self.content.build_any(ctx));
        TransactionElement {
            id: ElementId::new(),
            child,
            edit: Arc::clone(&self.edit),
            child_bounds: [Rect::ZERO],
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): pure pass-through — the
    /// transaction edit changes HOW children animate, not what changed.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        let tx = edited_transaction(ctx.transaction(), &self.edit);
        let child_outcome = ctx.with_transaction(tx, |ctx| {
            reconcile_child(
                &self.content,
                &mut element.child,
                element.child_bounds[0],
                &mut element.retained,
                ctx,
            )
        });
        element.edit = Arc::clone(&self.edit);
        element.dirty.clear_rebuild();
        child_outcome
    }
}

/// Element backing [`TransactionModifier`].
pub struct TransactionElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) edit: Arc<dyn Fn(&mut Transaction) + Send + Sync>,
    pub(super) child_bounds: [Rect; 1],
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for TransactionElement {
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

/// Provides an animation policy to a subtree.
#[derive(Debug, Clone)]
pub struct AnimationPolicyProvider<Content> {
    content: Content,
    policy: AnimationPolicy,
}

impl<Content: View> AnimationPolicyProvider<Content> {
    /// Create a policy provider.
    #[inline]
    pub const fn new(content: Content, policy: AnimationPolicy) -> Self {
        Self { content, policy }
    }
}

impl<Content: View> View for AnimationPolicyProvider<Content> {
    type Element = AnimationPolicyElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let env = policy_environment(ctx.environment(), self.policy);
        let tx = ctx.transaction().with_policy(self.policy);
        let child = ctx.with_environment(&env, |ctx| {
            ctx.with_transaction(tx, |ctx| self.content.build_any(ctx))
        });
        AnimationPolicyElement {
            id: ElementId::new(),
            child,
            policy: self.policy,
            env_cache: crate::environment::ScopedEnvCache::new(),
            layout_env_cache: crate::environment::ScopedEnvCache::new(),
            policy_generation: 0,
            last_layout_generation: None,
            child_bounds: [Rect::ZERO],
            retained: RetainedRemovals::default(),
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
        let policy_changed = element.policy != self.policy;
        let env = policy_environment(ctx.environment(), self.policy);
        let tx = ctx.transaction().with_policy(self.policy);
        let child_outcome = ctx.with_environment(&env, |ctx| {
            ctx.with_transaction(tx, |ctx| {
                reconcile_child(
                    &self.content,
                    &mut element.child,
                    element.child_bounds[0],
                    &mut element.retained,
                    ctx,
                )
            })
        });
        if policy_changed {
            element.policy_generation = element.policy_generation.wrapping_add(1);
        }
        element.policy = self.policy;
        element.dirty.clear_rebuild();
        let own = if policy_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

/// Element backing [`AnimationPolicyProvider`].
pub struct AnimationPolicyElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) policy: AnimationPolicy,
    /// Identity-stable child-env cache for the render walk (audit C-022).
    pub(super) env_cache: crate::environment::ScopedEnvCache,
    /// Identity-stable child-env cache for the LAYOUT walk (audit C-023).
    /// Separate instance — see
    /// [`crate::component::layout::StylingScopeElement`]'s field docs.
    pub(super) layout_env_cache: crate::environment::ScopedEnvCache,
    /// Bumped when `policy` changes so the caches invalidate.
    pub(super) policy_generation: u64,
    /// `policy_generation` observed by the previous layout pass (audit
    /// H7: a policy flip must layout-invalidate the subtree, or
    /// descendants behind a constraints firewall keep stale cached
    /// policy snapshots).
    pub(super) last_layout_generation: Option<u64>,
    pub(super) child_bounds: [Rect; 1],
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl AnimationPolicyElement {
    fn child_environment(&self, parent: &Environment) -> Environment {
        self.env_cache
            .get_or_build(parent, self.policy_generation, |parent| {
                policy_environment(parent, self.policy)
            })
    }

    fn layout_child_environment(&self, parent: &Environment) -> Environment {
        self.layout_env_cache
            .get_or_build(parent, self.policy_generation, |parent| {
                policy_environment(parent, self.policy)
            })
    }
}

impl Element for AnimationPolicyElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Thread the policy-scoped environment through the layout walk
        // (audit C-023): layout-time policy readers below this provider
        // (`LayoutCtx::animation_policy` — the read behind ScrollView's and
        // VirtualGrid's per-pass policy cache, an accessibility contract)
        // and subtrees built during layout must see the scoped policy. Only
        // the TRANSACTION policy tag stays build/rebuild-scoped —
        // `LayoutCtx` carries one transaction per pass, and no layout-time
        // consumer reads it for policy. The env comes from a layout-walk
        // `ScopedEnvCache`, so quiet passes reuse the same Arc identities
        // (audit C-022 discipline); a policy flip layout-invalidates the
        // subtree per the H7 caching contract.
        let env = self.layout_child_environment(ctx.environment());
        if self
            .last_layout_generation
            .is_some_and(|generation| generation != self.policy_generation)
        {
            ctx.invalidate_layout_subtree(self.child.as_element());
        }
        self.last_layout_generation = Some(self.policy_generation);
        let child_size = ctx.layout_child_in_env(&mut self.child, constraints, true, &env);
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        child_size
    }

    fn observes_descendant_layout(&self) -> bool {
        true
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let env = self.child_environment(ctx.environment());
        ctx.with_environment(env, |ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render_culled(ctx, size);
        });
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
