//! Conditional view rendering.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::primitives::Empty;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyElement, AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle,
    View,
};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Flexibility, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Conditional view that renders one of two branches based on a condition.
///
/// # Example
///
/// ```ignore
/// If::new(
///     is_loading,
///     Spinner::new(),
///     Content::new(data),
/// )
/// ```
#[derive(Debug, Clone)]
pub struct If<T, E> {
    /// The condition that determines which branch to render.
    condition: bool,
    /// View to render when condition is true.
    then_view: T,
    /// View to render when condition is false.
    else_view: E,
}

impl<T: View, E: View> If<T, E> {
    /// Create a new conditional view.
    ///
    /// # Arguments
    ///
    /// * `condition` - If true, renders `then_view`; if false, renders `else_view`
    /// * `then_view` - View to render when condition is true
    /// * `else_view` - View to render when condition is false
    #[inline]
    pub fn new(condition: bool, then_view: T, else_view: E) -> Self {
        Self {
            condition,
            then_view,
            else_view,
        }
    }
}

impl<T: View, E: View> View for If<T, E> {
    type Element = IfElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let active = if self.condition {
            vec![self.then_view.build_any(ctx)]
        } else {
            vec![self.else_view.build_any(ctx)]
        };

        // Note: on_mount will be called by the Reconciler's mount_tree
        IfElement {
            id: ElementId::new(),
            condition: self.condition,
            active,
            exiting: RetainedRemovals::default(),
            active_bounds: Rect::ZERO,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): a branch flip swaps the
    /// subtree (structural); the active branch's outcome passes through
    /// otherwise.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let outcome = if self.condition != element.condition {
            // Condition changed - need to switch branches
            if let Some(old) = element.active.pop() {
                element.exiting.retain_or_unmount(
                    old,
                    element.active_bounds,
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
            }

            // Build new active element
            let new_el = if self.condition {
                Reconciler::build_settled(&self.then_view, ctx)
            } else {
                Reconciler::build_settled(&self.else_view, ctx)
            };
            element.active.push(new_el);
            element.condition = self.condition;
            RebuildOutcome::StructureChanged
        } else {
            // Same condition - rebuild the active branch in place,
            // preserving its rich outcome.
            let mut result_outcome = RebuildOutcome::StructureChanged;

            if let Some(active) = element.active.first_mut() {
                let view: &dyn AnyView = if self.condition {
                    &self.then_view
                } else {
                    &self.else_view
                };

                // Outcome-preserving reconcile for dirty-skip and proper flag clearing
                let (child_outcome, type_matched) =
                    Reconciler::reconcile_any_with_outcome(view, active.as_mut(), ctx);

                if type_matched {
                    result_outcome = child_outcome;
                } else {
                    // Type mismatch - replace the element
                    let new_el = if self.condition {
                        Reconciler::build_settled(&self.then_view, ctx)
                    } else {
                        Reconciler::build_settled(&self.else_view, ctx)
                    };
                    let old = std::mem::replace(active, new_el);
                    element.exiting.retain_or_unmount(
                        old,
                        element.active_bounds,
                        ctx.transaction(),
                        &ctx.lifecycle_context(),
                    );
                }
            } else {
                // No active element - build one
                let new_el = if self.condition {
                    Reconciler::build_settled(&self.then_view, ctx)
                } else {
                    Reconciler::build_settled(&self.else_view, ctx)
                };
                element.active.push(new_el);
            }

            result_outcome
        };

        // Clear our own dirty flag after rebuild completes.
        // This mirrors what Reconciler::reconcile_any does for managed elements.
        element.dirty.clear_rebuild();

        outcome
    }
}

/// Element backing for [`If`].
pub struct IfElement {
    /// Stable element id.
    id: ElementId,
    /// Current condition state.
    condition: bool,
    /// Active element stored as vec for slice return (0 or 1 elements).
    active: Vec<ElementNode>,
    /// Transition-bearing children retained until their removal animation completes.
    exiting: RetainedRemovals,
    /// Cached bounds for the active child (only valid when active.len() == 1).
    active_bounds: Rect,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl IfElement {
    /// Get the currently active element.
    fn active(&self) -> Option<&dyn AnyElement> {
        self.active.first().map(|e| e.as_ref())
    }

    /// Get the currently active element mutably.
    fn active_mut(&mut self) -> Option<&mut dyn AnyElement> {
        self.active.first_mut().map(|e| e.as_mut())
    }

    fn drop_completed_exiting(&mut self, ctx: &crate::lifecycle::LifecycleContext) -> bool {
        self.exiting.prune_completed(ctx)
    }
}

impl Element for IfElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let lifecycle_ctx = ctx.lifecycle_context();
        self.drop_completed_exiting(&lifecycle_ctx);

        // Single-pass: lay out the active branch (the owner caches it) and
        // adopt its size. The branch fills this transparent container, so its
        // LOCAL bounds sit at origin with the measured size.
        if let Some(active) = self.active.first_mut() {
            let size = ctx.layout_child(active, constraints, true);
            self.active_bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
            constraints.constrain(size)
        } else {
            constraints.constrain(Size::ZERO)
        }
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.exiting.render_untranslated(ctx, size);

        if let Some(active) = self.active() {
            // Child renders at local origin - no transform needed (already at 0,0)
            active.render(ctx, size);
        }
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
        &self.active
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.active
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        if self.active.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&self.active_bounds)
        }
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

    fn flexibility(&self) -> Flexibility {
        self.active()
            .map_or(Flexibility::Fixed, AnyElement::flexibility)
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        // Transparent wrapper: the active branch fills this container, so its
        // fill intent IS ours. Mirrors `flexibility` above (and the trait's
        // single-child `ceilings_axis` default). Without this a `.fill_width()`
        // branch wrapped in an `If` is skipped by a parent stack's cross-axis
        // fill pass and never stretches.
        self.active().is_some_and(|active| active.wants_fill(axis))
    }

    // Default any_dirty() implementation now works since children() returns actual children
}

/// Helper function for conditional rendering without an else branch.
///
/// When the condition is false, renders [`Empty`].
///
/// # Example
///
/// ```ignore
/// if_then(show_badge, Badge::new("New"))
/// ```
#[inline]
pub fn if_then<T: View>(condition: bool, view: T) -> If<T, Empty> {
    If::new(condition, view, Empty)
}

impl Lifecycle for IfElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.exiting.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.drop_completed_exiting(ctx)
    }
}

impl EventHandler for IfElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Some(active) = self.active_mut() {
            // Pass ABSOLUTE bounds to child (child fills entire container)
            active.on_event(event, ctx, bounds)
        } else {
            EventOutcome::ignored()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{AnimationSpec, Transaction, Transition};
    use crate::component::AnimationModifiers;
    use crate::component::dirty::DirtyFlags;
    use crate::component::primitives::RectView;
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::lifecycle::MountContext;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    /// Create a test mount context (doesn't require a full runtime).
    fn test_mount_context() -> MountContext {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let h = crate::test_redraw::test_redraw_harness();
        MountContext::new(runtime.handle().clone(), h.scheduler)
    }

    // Tracked view for lifecycle testing
    struct TrackedView {
        mount_count: Arc<AtomicU32>,
        unmount_count: Arc<AtomicU32>,
    }

    struct TrackedElement {
        mount_count: Arc<AtomicU32>,
        unmount_count: Arc<AtomicU32>,
    }

    impl View for TrackedView {
        type Element = TrackedElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackedElement {
                mount_count: self.mount_count.clone(),
                unmount_count: self.unmount_count.clone(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for TrackedElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
            Some(self)
        }

        fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            ElementId::default()
        }
    }
    impl Lifecycle for TrackedElement {
        fn on_mount(&mut self, _ctx: &mut MountContext) {
            self.mount_count.fetch_add(1, Ordering::SeqCst);
        }

        fn on_unmount(&mut self, _ctx: &LifecycleContext) {
            self.unmount_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn test_if_condition_true() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = If::new(true, RectView::new(), Empty);
        let element = view.build(&mut ctx);

        assert!(element.condition);
        assert_eq!(element.active.len(), 1);
    }

    #[test]
    fn test_if_condition_false() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = If::new(false, RectView::new(), Empty);
        let element = view.build(&mut ctx);

        assert!(!element.condition);
        assert_eq!(element.active.len(), 1);
    }

    #[test]
    fn test_if_then_helper() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = if_then(true, RectView::new());
        let element = view.build(&mut ctx);

        assert!(element.condition);
        assert_eq!(element.active.len(), 1);
    }

    #[test]
    fn if_flexibility_mirrors_active_branch() {
        use crate::component::layout::Frame;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // Active = then-branch wrapped in a fill frame -> Expandable.
        let view = If::new(true, Frame::new(RectView::new()).fill(), Empty);
        let element = view.build(&mut ctx);
        assert_eq!(Element::flexibility(&element), Flexibility::Expandable);

        // Active = else-branch (Empty) -> Fixed.
        let view = If::new(false, Frame::new(RectView::new()).fill(), Empty);
        let element = view.build(&mut ctx);
        assert_eq!(Element::flexibility(&element), Flexibility::Fixed);
    }

    #[test]
    fn if_wants_fill_mirrors_active_branch() {
        use crate::component::layout::Frame;
        use crate::layout::Axis;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // `If` is a transparent wrapper: it must surface its active branch's
        // fill intent so a parent stack's cross-axis fill pass
        // (`propose_cross_axis_fills`, gated on `wants_fill`) reaches the
        // wrapped content. A `.fill_width()` branch fills horizontally only.
        let view = If::new(true, Frame::new(RectView::new()).fill_width(), Empty);
        let element = view.build(&mut ctx);
        assert!(
            Element::wants_fill(&element, Axis::Horizontal),
            "If must surface a `.fill_width()` branch's horizontal fill intent"
        );
        assert!(
            !Element::wants_fill(&element, Axis::Vertical),
            "a `.fill_width()` branch does not fill vertically"
        );

        // The inactive branch's intent must NOT leak: condition false selects
        // the non-filling `Empty` else-branch.
        let view = If::new(false, Frame::new(RectView::new()).fill_width(), Empty);
        let element = view.build(&mut ctx);
        assert!(
            !Element::wants_fill(&element, Axis::Horizontal),
            "inactive fill branch must not contribute fill intent"
        );
    }

    #[test]
    fn fill_width_branch_stretches_to_cross_extent_inside_a_vstack() {
        use crate::component::layout::{Frame, VStack};

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // A VStack measured with an UNBOUNDED cross (width) axis — the same
        // situation a `.fixed_size_horizontal()` panel creates. A fixed 200px
        // sibling sets the cross extent; the second child is a NARROW (20px)
        // rect made `.fill_width()` and wrapped in `If`. Under the unbounded
        // cross, the fill child measures at its natural 20px first, so the
        // stack's separate cross-axis fill pass (`propose_cross_axis_fills`,
        // gated on `wants_fill`) is what must stretch it to 200 — and it only
        // reaches the branch if `If` surfaces its `wants_fill`. Before the fix
        // the `If` is skipped and stays 20px.
        let children: Vec<Box<dyn AnyView>> = vec![
            Box::new(RectView::new().size(200.0, 10.0)),
            Box::new(If::new(
                true,
                Frame::new(RectView::new().size(20.0, 10.0)).fill_width(),
                Empty,
            )),
        ];
        let mut element = VStack::new(children).build(&mut build_ctx);

        Element::layout(
            &mut element,
            BoxConstraints::new(Size::new(0.0, 0.0), Size::new(f32::INFINITY, 500.0)),
            &mut layout_ctx,
        );

        // child[1] is the `If`; its local bound must have stretched to 200.
        let if_bounds = Element::cached_child_bounds(&element)[1];
        assert_eq!(
            if_bounds.size.width, 200.0,
            "fill_width branch wrapped in `If` should stretch to the 200px \
             cross extent, got {}",
            if_bounds.size.width,
        );
    }

    #[test]
    fn test_transition_branch_retains_then_drops_removal() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = if_then(
            true,
            RectView::filled(crate::style::Color::WHITE)
                .size(10.0, 10.0)
                .transition(Transition::opacity()),
        );
        let mut element = view.build(&mut ctx);

        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let hidden = if_then(
            false,
            RectView::filled(crate::style::Color::WHITE)
                .size(10.0, 10.0)
                .transition(Transition::opacity()),
        );
        assert!(hidden.rebuild(&mut element, &mut ctx));
        assert_eq!(element.exiting.len(), 1);

        ctx.set_transaction(Transaction::disabled());
        let view = if_then(
            true,
            RectView::filled(crate::style::Color::WHITE)
                .size(10.0, 10.0)
                .transition(Transition::opacity()),
        );
        assert!(view.rebuild(&mut element, &mut ctx));
        let hidden = if_then(
            false,
            RectView::filled(crate::style::Color::WHITE)
                .size(10.0, 10.0)
                .transition(Transition::opacity()),
        );
        assert!(hidden.rebuild(&mut element, &mut ctx));

        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(10.0, 10.0)),
            &mut layout_ctx,
        );
        assert_eq!(element.exiting.len(), 1);
    }

    #[test]
    fn prune_completed_removals_unmounts_exiting_transition_without_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = if_then(
            true,
            RectView::filled(crate::style::Color::WHITE)
                .size(10.0, 10.0)
                .transition(Transition::opacity()),
        );
        let mut element = view.build(&mut ctx);

        ctx.set_transaction(Transaction::disabled());
        let hidden = if_then(
            false,
            RectView::filled(crate::style::Color::WHITE)
                .size(10.0, 10.0)
                .transition(Transition::opacity()),
        );

        assert!(hidden.rebuild(&mut element, &mut ctx));
        assert_eq!(element.exiting.len(), 1);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let lifecycle_ctx = LifecycleContext::new(
            ctx.animation_time(),
            crate::lifecycle::RuntimeContext::new(runtime.handle().clone()),
        );
        assert!(AnyElement::prune_completed_removals(
            &mut element,
            &lifecycle_ctx
        ));
        assert_eq!(element.exiting.len(), 0);
    }

    #[test]
    fn test_rebuild_same_condition() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view1 = If::new(true, RectView::new(), Empty);
        let mut element = view1.build(&mut ctx);

        let view2 = If::new(true, RectView::new(), Empty);
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(!changed);
        assert_eq!(element.active.len(), 1);
        assert!(element.condition);
    }

    #[test]
    fn test_rebuild_condition_changed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view1 = If::new(true, RectView::new(), Empty);
        let mut element = view1.build(&mut ctx);

        assert_eq!(element.active.len(), 1);
        assert!(element.condition);

        let view2 = If::new(false, RectView::new(), Empty);
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.active.len(), 1);
        assert!(!element.condition);
    }

    #[test]
    fn test_lifecycle_mount() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let mount_count = Arc::new(AtomicU32::new(0));
        let unmount_count = Arc::new(AtomicU32::new(0));

        let then_view = TrackedView {
            mount_count: mount_count.clone(),
            unmount_count: unmount_count.clone(),
        };

        let view = If::new(true, then_view, Empty);
        let mut element = view.build(&mut ctx);
        // Use Reconciler::mount_tree to properly traverse children
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        assert_eq!(mount_count.load(Ordering::SeqCst), 1);
        assert_eq!(unmount_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_lifecycle_switch() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let then_mount = Arc::new(AtomicU32::new(0));
        let then_unmount = Arc::new(AtomicU32::new(0));
        let else_mount = Arc::new(AtomicU32::new(0));
        let else_unmount = Arc::new(AtomicU32::new(0));

        let then_view = TrackedView {
            mount_count: then_mount.clone(),
            unmount_count: then_unmount.clone(),
        };
        let else_view = TrackedView {
            mount_count: else_mount.clone(),
            unmount_count: else_unmount.clone(),
        };

        // Start with condition true
        let view1 = If::new(true, then_view, else_view);
        let mut element = view1.build(&mut ctx);
        // Use Reconciler::mount_tree to properly traverse children
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        assert_eq!(then_mount.load(Ordering::SeqCst), 1);
        assert_eq!(else_mount.load(Ordering::SeqCst), 0);

        // Switch to condition false
        let then_view2 = TrackedView {
            mount_count: then_mount.clone(),
            unmount_count: then_unmount.clone(),
        };
        let else_view2 = TrackedView {
            mount_count: else_mount.clone(),
            unmount_count: else_unmount.clone(),
        };
        let view2 = If::new(false, then_view2, else_view2);
        view2.rebuild(&mut element, &mut ctx);
        // Use Reconciler::mount_tree to mount newly built else branch
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Then should be unmounted, else should be mounted
        assert_eq!(then_unmount.load(Ordering::SeqCst), 1);
        assert_eq!(else_mount.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = If::new(true, RectView::new().size(100.0, 50.0), Empty);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 50.0);
    }

    #[test]
    fn test_layout_else_branch() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = If::new(false, Empty, RectView::new().size(80.0, 40.0));
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.width, 80.0);
        assert_eq!(size.height, 40.0);
    }

    #[test]
    fn test_unmount_both_branches() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let then_unmount = Arc::new(AtomicU32::new(0));
        let else_unmount = Arc::new(AtomicU32::new(0));

        let then_view = TrackedView {
            mount_count: Arc::new(AtomicU32::new(0)),
            unmount_count: then_unmount.clone(),
        };
        let else_view = TrackedView {
            mount_count: Arc::new(AtomicU32::new(0)),
            unmount_count: else_unmount.clone(),
        };

        let view1 = If::new(true, then_view, else_view);
        let mut element = view1.build(&mut ctx);
        let mut mount_ctx = test_mount_context();
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Switch to else branch
        let then_view2 = TrackedView {
            mount_count: Arc::new(AtomicU32::new(0)),
            unmount_count: then_unmount.clone(),
        };
        let else_view2 = TrackedView {
            mount_count: Arc::new(AtomicU32::new(0)),
            unmount_count: else_unmount.clone(),
        };
        let view2 = If::new(false, then_view2, else_view2);
        view2.rebuild(&mut element, &mut ctx);
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // Use Reconciler::unmount_tree to properly traverse children
        let runtime = mount_ctx.runtime_context().clone();
        Reconciler::unmount_tree(&mut element, &runtime);

        // Then was unmounted during switch, else during final unmount
        assert_eq!(then_unmount.load(Ordering::SeqCst), 1);
        assert_eq!(else_unmount.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_if_children_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = If::new(true, RectView::new(), Empty);
        let element = view.build(&mut ctx);

        // children() should expose the active element
        assert_eq!(Element::children(&element).len(), 1);
    }

    #[test]
    fn test_if_children_mut_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = If::new(true, RectView::new(), Empty);
        let mut element = view.build(&mut ctx);

        // children_mut() should expose the active element
        assert_eq!(Element::children_mut(&mut element).len(), 1);
    }

    #[test]
    fn test_if_cached_child_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = If::new(true, RectView::new().size(100.0, 50.0), Empty);
        let mut element = view.build(&mut build_ctx);

        // Before layout, bounds are zero
        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 1);
        assert_eq!(bounds[0], Rect::ZERO);

        // layout-v2: single-pass `layout` positions the child; the old
        // `layout_children` arrange step is folded in. The active branch fills
        // the container, so its LOCAL bounds sit at origin with the measured size.
        let _size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // cached_child_bounds should have valid LOCAL bounds (relative to container)
        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 1);
        assert_eq!(bounds[0].origin.x, 0.0);
        assert_eq!(bounds[0].origin.y, 0.0);
        assert_eq!(bounds[0].size.width, 100.0);
        assert_eq!(bounds[0].size.height, 50.0);
    }

    #[test]
    fn test_if_dirty_skip_with_reconcile_any() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // Use a tracking view to count rebuilds
        let rebuild_count = Arc::new(AtomicU32::new(0));

        let rc = rebuild_count.clone();
        let view = If::new(true, RebuildTrackingView { rebuild_count: rc }, Empty);
        let mut element = view.build(&mut ctx);

        // Clear rebuild flags to simulate clean element
        for child in Element::children_mut(&mut element) {
            if let Some(flags) = child.as_mut().dirty_flags_mut() {
                flags.clear_rebuild();
            }
        }
        if let Some(flags) = Element::dirty_flags_mut(&mut element) {
            flags.clear_rebuild();
        }

        // Rebuild with same condition - child should be skipped if clean
        let rc = rebuild_count.clone();
        let view2 = If::new(true, RebuildTrackingView { rebuild_count: rc }, Empty);
        let _changed = view2.rebuild(&mut element, &mut ctx);

        // The rebuild was skipped because child was clean
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 0);
    }

    /// A view that tracks rebuild calls.
    struct RebuildTrackingView {
        rebuild_count: Arc<AtomicU32>,
    }

    struct RebuildTrackingElement {
        rebuild_count: Arc<AtomicU32>,
        dirty: DirtyFlags,
    }

    impl View for RebuildTrackingView {
        type Element = RebuildTrackingElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            RebuildTrackingElement {
                rebuild_count: self.rebuild_count.clone(),
                dirty: DirtyFlags::needs_rebuild(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            element.rebuild_count.fetch_add(1, Ordering::SeqCst);
            false
        }
    }

    impl Element for RebuildTrackingElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }

        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }

        fn element_id(&self) -> ElementId {
            ElementId::default()
        }
    }

    #[test]
    fn test_if_clears_dirty_flag_after_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = If::new(true, RectView::new().size(100.0, 50.0), Empty);
        let mut element = view.build(&mut ctx);

        // After build, element should be dirty
        assert!(element.dirty.rebuild_needed());

        // After rebuild, dirty flag should be cleared
        let view2 = If::new(true, RectView::new().size(100.0, 50.0), Empty);
        view2.rebuild(&mut element, &mut ctx);

        // Now element should be clean
        assert!(
            !element.dirty.rebuild_needed(),
            "If should clear its dirty flag after rebuild"
        );
    }

    #[test]
    fn test_if_any_dirty_returns_false_after_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = If::new(true, RectView::new().size(100.0, 50.0), Empty);
        let mut element = view.build(&mut ctx);

        // After build, any_dirty should be true
        assert!(Element::any_dirty(&element));

        // Rebuild to clear flags
        let view2 = If::new(true, RectView::new().size(100.0, 50.0), Empty);
        view2.rebuild(&mut element, &mut ctx);

        // Now any_dirty should return false (wrapper and children are clean)
        assert!(
            !Element::any_dirty(&element),
            "any_dirty should return false after rebuild clears all flags"
        );
    }
}
