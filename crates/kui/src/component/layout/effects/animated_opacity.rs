//! Explicitly [`AnimatedOpacity`] wrapper and its element.
//!
//! `AnimatedOpacity` animates both the entry (when the element mounts and
//! `initial_opacity != opacity`) and the exit (when the element is being
//! removed by a container that calls `begin_removal_transition`, e.g. a
//! modal overlay being dismissed). On exit the field animates back toward
//! `initial_opacity` with the same complete [`AnimationSpec`] so entry and
//! exit preserve identical timing, delay, repetition, and physics.

use super::reconcile_child;
use crate::animation::{AnimatedField, AnimationChannel, AnimationSpec, Transaction};
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::render::RenderContext;

/// An explicitly animated opacity wrapper.
///
/// `AnimatedOpacity` animates both the entry (when the element mounts and
/// `initial_opacity != opacity`) and the exit (when the element is being
/// removed by a container that calls `begin_removal_transition`, e.g. a
/// modal overlay being dismissed). On exit the field animates back toward
/// `initial_opacity` with the same complete animation so entry and exit feel
/// symmetric without callers having to re-state its timing or physics.
#[derive(Debug, Clone)]
pub struct AnimatedOpacity<Content> {
    content: Content,
    opacity: f32,
    initial_opacity: f32,
    animation: AnimationSpec,
}

impl<Content: View> AnimatedOpacity<Content> {
    /// Create an animated opacity wrapper.
    #[inline]
    pub fn new(content: Content, opacity: f32, animation: AnimationSpec) -> Self {
        Self {
            content,
            opacity,
            initial_opacity: opacity,
            animation,
        }
    }

    /// Set the starting opacity used when the element first mounts.
    #[inline]
    pub fn initial_opacity(mut self, opacity: f32) -> Self {
        self.initial_opacity = opacity;
        self
    }
}

impl<Content: View> View for AnimatedOpacity<Content> {
    type Element = AnimatedOpacityElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let mut animated = AnimatedField::new(self.initial_opacity);
        if (self.initial_opacity - self.opacity).abs() > f32::EPSILON {
            let tx = opacity_build_transaction(ctx, self.animation.clone());
            animated.set_target(
                self.opacity,
                tx.effective_animation(AnimationChannel::Opacity),
            );
        }

        AnimatedOpacityElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            animated,
            target_opacity: self.opacity,
            initial_opacity: self.initial_opacity,
            animation: self.animation.clone(),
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
        let child_outcome = reconcile_child(
            &self.content,
            &mut element.child,
            element.child_bounds[0],
            &mut element.retained,
            ctx,
        );

        let mut own_changed = false;
        let tx = opacity_build_transaction(ctx, self.animation.clone());
        if element.animated.set_target(
            self.opacity,
            tx.effective_animation(AnimationChannel::Opacity),
        ) {
            element.target_opacity = self.opacity;
            own_changed = true;
        }

        if element.animation != self.animation {
            element.animation = self.animation.clone();
            own_changed = true;
        }

        if (element.initial_opacity - self.initial_opacity).abs() > f32::EPSILON {
            element.initial_opacity = self.initial_opacity;
            own_changed = true;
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

/// Element backing [`AnimatedOpacity`].
pub struct AnimatedOpacityElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) animated: AnimatedField<f32>,
    pub(super) target_opacity: f32,
    pub(super) initial_opacity: f32,
    pub(super) animation: AnimationSpec,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for AnimatedOpacityElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child takes the full proposed box, and our
        // size is the child's size. Record the child at our local origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let opacity = self.animated.value();

        let start = ctx.primitive_count();
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
        ctx.multiply_opacity_from(start, opacity);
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

impl Lifecycle for AnimatedOpacityElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.animated.attach(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.animated.detach();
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
        // Animate back toward the initial opacity (typically 0.0 for fade-in
        // wrappers like `.animated_opacity(1.0).initial_opacity(0.0)`) so
        // the exit is symmetric with the entry. Containers that retain the
        // element until `removal_transition_complete` returns `true` (modal
        // overlays do) will keep us mounted for the duration so the fade is
        // visible.
        let target = self.target_opacity;
        let exit_target = self.initial_opacity;
        if (target - exit_target).abs() <= f32::EPSILON {
            // No visible change to animate; nothing to retain.
            return false;
        }
        let tx = opacity_transaction(transaction, self.animation.clone());
        self.animated.set_target(
            exit_target,
            tx.effective_animation(AnimationChannel::Opacity),
        );
        self.target_opacity = exit_target;
        true
    }

    fn removal_transition_complete(&self, _ctx: &LifecycleContext) -> bool {
        !self.animated.is_animating()
            && (self.animated.value() - self.target_opacity).abs() <= f32::EPSILON
    }
}

impl EventHandler for AnimatedOpacityElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

fn opacity_transaction(transaction: Transaction, animation: AnimationSpec) -> Transaction {
    transaction.merged(Transaction::animated(animation))
}

fn opacity_build_transaction(ctx: &BuildContext<'_>, animation: AnimationSpec) -> Transaction {
    let environment_policy = Transaction::default().with_policy(ctx.animation_policy());
    opacity_transaction(environment_policy.merged(ctx.transaction()), animation)
}
