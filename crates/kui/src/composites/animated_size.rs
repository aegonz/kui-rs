//! Wrap a view and animate its reported size when the child's intrinsic
//! size changes.
//!
//! The wrapped child renders at its **intrinsic** size each frame so its
//! inner content never reflows mid-animation. The wrapper's reported size
//! tweens between successive intrinsic measurements through one persistent
//! [`AnimationController`] and [`Tween<Size>`]; render-time clipping crops
//! the overdraw, producing a smooth grow/shrink without the child collapsing
//! inside.
//!
//! Useful when a container's contents change between layouts — for
//! example, a search popup that toggles between a one-line "Searching…"
//! row and a multi-row results list. Without animated size the parent
//! popup hard-snaps between heights on every change.
//!
//! ## Axis selection
//!
//! [`SizeAxes`] lets the caller narrow animation to one axis. A growing
//! dropdown only needs vertical animation; constraining to
//! [`SizeAxes::Vertical`] prevents the wrapper from pulsing horizontally
//! when individual result-label widths change.
//!
//! ## AnimationSpec policy
//!
//! Layout-channel animations: [`AnimationPolicy::ReducedMotion`] and
//! [`AnimationPolicy::Disabled`] both snap the reported size, matching
//! the rest of KUI's policy contract.

use crate::animation::{
    Animation, AnimationChannel, AnimationController, AnimationPolicy, AnimationSpec,
    ListenerHandle, ResolvedAnimationSpec, Tween,
};
use crate::component::{AnyView, BuildContext, DirtyFlags, Element, ElementNode, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use std::sync::Arc;

/// Which axes [`AnimatedSize`] should animate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeAxes {
    /// Animate both width and height.
    Both,
    /// Animate width only; height tracks the child's intrinsic measurement.
    Horizontal,
    /// Animate height only; width tracks the child's intrinsic measurement.
    Vertical,
}

impl Default for SizeAxes {
    #[inline]
    fn default() -> Self {
        Self::Both
    }
}

/// View modifier that smoothly animates its child's reported size.
///
/// Construct via [`Self::new`] or the
/// [`.animated_size(...)`][crate::component::AnimationModifiers::animated_size]
/// shortcut from [`AnimationModifiers`](crate::component::AnimationModifiers).
#[derive(Debug, Clone)]
pub struct AnimatedSize<Content> {
    content: Content,
    animation: AnimationSpec,
    axes: SizeAxes,
}

impl<Content: View> AnimatedSize<Content> {
    /// Wrap `content` with an animated-size container.
    #[inline]
    pub fn new(content: Content, animation: AnimationSpec) -> Self {
        Self {
            content,
            animation,
            axes: SizeAxes::Both,
        }
    }

    /// Restrict size animation to the chosen axes.
    #[inline]
    #[must_use]
    pub const fn axes(mut self, axes: SizeAxes) -> Self {
        self.axes = axes;
        self
    }
}

impl<Content: View> View for AnimatedSize<Content> {
    type Element = AnimatedSizeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let policy = ctx.animation_policy();
        AnimatedSizeElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            current_tween: Arc::new(Tween::new(Size::ZERO, Size::ZERO)),
            current_controller: None,
            current_animation: None,
            current_subscription: None,
            seeded: false,
            child_intrinsic: Size::ZERO,
            animation: self.animation.clone(),
            axes: self.axes,
            resolved_animation: self.animation.resolve(policy, AnimationChannel::Layout),
            policy,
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
        let child_outcome = reconcile_child(&self.content, &mut element.child, ctx);
        let mut own_changed = false;
        let policy = ctx.animation_policy();
        if element.apply_resolved_animation_change(
            self.animation.resolve(policy, AnimationChannel::Layout),
        ) {
            own_changed = true;
        }
        element.policy = policy;
        if element.animation != self.animation {
            element.animation = self.animation.clone();
            own_changed = true;
        }
        if element.axes != self.axes {
            element.axes = self.axes;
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

/// Backing element for [`AnimatedSize`].
pub struct AnimatedSizeElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Vec<Rect>,
    /// Mutable tween whose endpoints are the from/to sizes for the
    /// in-flight (or settled) layout animation. `lerp(controller.value())`
    /// is the displayed size.
    current_tween: Arc<Tween<Size>>,
    /// Controller driving the tween's progress. Constructed in
    /// [`Self::on_mount`] once the scheduler is available.
    current_controller: Option<AnimationController>,
    /// Typed animation produced by `current_tween.animate(controller.animation())`.
    current_animation: Option<Arc<dyn Animation<Size>>>,
    /// Listener handle from [`MountContext::observe`]. Drop
    /// unsubscribes the dirty-mark callback.
    current_subscription: Option<ListenerHandle>,
    seeded: bool,
    child_intrinsic: Size,
    animation: AnimationSpec,
    axes: SizeAxes,
    resolved_animation: Option<ResolvedAnimationSpec>,
    policy: AnimationPolicy,
    dirty: DirtyFlags,
}

impl AnimatedSizeElement {
    fn merge_axes(&self, current_target: Size, new_intrinsic: Size) -> Size {
        match self.axes {
            SizeAxes::Both => new_intrinsic,
            SizeAxes::Horizontal => Size::new(new_intrinsic.width, current_target.height),
            SizeAxes::Vertical => Size::new(current_target.width, new_intrinsic.height),
        }
    }

    /// Currently displayed size — the tween sampled at the controller's
    /// progress. Returns the tween's `end` (which equals the snap target)
    /// when no controller has been wired yet.
    fn current_value(&self) -> Size {
        self.current_animation
            .as_ref()
            .map_or_else(|| self.current_tween.end(), |a| a.value())
    }

    /// Currently armed target (the tween's `end`). Used by axis merging
    /// to keep the unselected axis pinned to its previous value.
    fn current_target(&self) -> Size {
        self.current_tween.end()
    }

    /// Snap both tween endpoints to `target` so subsequent reads return
    /// the new value with no in-flight progress. Used on the seeding
    /// pass and when policy disables animation on this channel.
    fn snap_to(&self, target: Size) {
        self.current_tween.retarget(target, target);
        if let Some(controller) = &self.current_controller {
            controller.set_value(0.0);
        }
    }

    fn apply_resolved_animation_change(&mut self, resolved: Option<ResolvedAnimationSpec>) -> bool {
        let changed = self.resolved_animation != resolved;
        let active = self
            .current_controller
            .as_ref()
            .is_some_and(AnimationController::is_animating);
        if changed && active {
            let current = self.current_value();
            let target = self.current_target();
            self.current_tween.retarget(current, target);
            match (&self.current_controller, resolved.clone()) {
                (Some(controller), Some(animation)) => {
                    controller.set_value(0.0);
                    controller.animate_to(1.0, animation);
                }
                _ => self.snap_to(target),
            }
        }
        self.resolved_animation = resolved;
        changed && active
    }
}

impl Element for AnimatedSizeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.policy = ctx.animation_policy();
        let resolved_animation = self
            .animation
            .resolve(self.policy, AnimationChannel::Layout);
        self.apply_resolved_animation_change(resolved_animation);
        // Measure the child at the incoming constraints. `layout_child` lays
        // the child's subtree out at its intrinsic size so internal content
        // doesn't reflow during the animation; `render` clips any overdraw to
        // the wrapper's animated bounds. The child's local bounds are stored
        // at the intrinsic size (what `layout_children` used to record).
        let child_intrinsic = ctx.layout_child(&mut self.child, constraints, true);
        self.child_intrinsic = child_intrinsic;
        self.child_bounds[0] = Rect::new(Point::ZERO, self.child_intrinsic);

        if !self.seeded {
            // First layout: snap straight to the measured size so we
            // don't burn a frame animating from zero.
            self.snap_to(child_intrinsic);
            self.seeded = true;
        } else {
            let target = self.merge_axes(self.current_target(), child_intrinsic);
            if size_differs(self.current_target(), target) {
                let current = self.current_value();
                self.current_tween.retarget(current, target);
                match (&self.current_controller, self.resolved_animation.clone()) {
                    (Some(controller), Some(animation)) => {
                        controller.set_value(0.0);
                        controller.animate_to(1.0, animation);
                    }
                    _ => {
                        // Policy-disabled layout motion and pre-mount fixtures
                        // snap explicitly; no fake zero-duration tween enters
                        // the controller pipeline.
                        self.snap_to(target);
                    }
                }
            }
        }

        // Report the (possibly mid-tween) animated size, clamped so the
        // result satisfies the layout contract.
        constraints.constrain(self.current_value())
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        ctx.with_clip(Rect::new(Point::ZERO, size), |ctx| {
            self.child.render(ctx, self.child_intrinsic);
        });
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

impl Lifecycle for AnimatedSizeElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let scheduler = Arc::clone(ctx.scheduler());
        let controller = AnimationController::new(
            &scheduler,
            crate::frame::Lane::Layout,
            crate::frame::Activity::Essential,
        );
        let animation: Arc<dyn Animation<Size>> =
            Arc::clone(&self.current_tween).animate(controller.animation());
        // The size is read in layout(): a Layout-lane mark re-lays only this
        // node's relayout boundary (PERF-06).
        self.current_subscription = ctx.observe(&animation, crate::frame::Lane::Layout);
        self.current_controller = Some(controller);
        self.current_animation = Some(animation);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.current_subscription = None;
        self.current_animation = None;
        self.current_controller = None;
    }
}

#[inline]
fn size_differs(a: Size, b: Size) -> bool {
    (a.width - b.width).abs() > f32::EPSILON || (a.height - b.height).abs() > f32::EPSILON
}

fn reconcile_child<Content: View>(
    view: &Content,
    element: &mut ElementNode,
    ctx: &mut BuildContext,
) -> crate::component::RebuildOutcome {
    let (child_outcome, matched) =
        Reconciler::reconcile_any_with_outcome(view, element.as_mut(), ctx);
    if matched {
        return child_outcome;
    }
    *element = Reconciler::build_settled(view, ctx);
    crate::component::RebuildOutcome::StructureChanged
}

#[cfg(test)]
mod tests;
