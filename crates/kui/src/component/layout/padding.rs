//! Padding wrapper for adding space around content.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{
    Axis, BoxConstraints, CheckLocalBounds as _, EdgeInsets, Point, Rect, Size, Transform2D,
};
use crate::lifecycle::LifecycleContext;
#[cfg(test)]
use crate::metrics::{LayoutCacheMissReason, LayoutCacheMissReasons};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A wrapper that adds padding around its child.
///
/// # Example
///
/// ```ignore
/// // Uniform padding
/// Padding::new(Text::new("Hello"), 16.0)
///
/// // Custom padding per edge
/// Padding::new(content, EdgeInsets::new(8.0, 16.0, 8.0, 16.0))
///
/// // Horizontal and vertical
/// Padding::symmetric(content, 16.0, 8.0)
/// ```
#[derive(Debug, Clone)]
pub struct Padding<V> {
    /// The wrapped view.
    child: V,
    /// Padding insets.
    insets: EdgeInsets,
}

impl<V: View> Padding<V> {
    /// Create padding with uniform insets on all sides.
    #[inline]
    pub fn new(child: V, padding: f32) -> Self {
        Self {
            child,
            insets: EdgeInsets::all(padding),
        }
    }

    /// Create padding with custom insets.
    #[inline]
    pub fn with_insets(child: V, insets: EdgeInsets) -> Self {
        Self { child, insets }
    }

    /// Create padding with symmetric horizontal and vertical values.
    #[inline]
    pub fn symmetric(child: V, horizontal: f32, vertical: f32) -> Self {
        Self {
            child,
            insets: EdgeInsets::symmetric(horizontal, vertical),
        }
    }

    /// Create padding with only horizontal insets.
    #[inline]
    pub fn horizontal(child: V, padding: f32) -> Self {
        Self {
            child,
            insets: EdgeInsets::symmetric(padding, 0.0),
        }
    }

    /// Create padding with only vertical insets.
    #[inline]
    pub fn vertical(child: V, padding: f32) -> Self {
        Self {
            child,
            insets: EdgeInsets::symmetric(0.0, padding),
        }
    }

    /// Set the top padding.
    #[inline]
    pub fn top(mut self, padding: f32) -> Self {
        self.insets.top = padding;
        self
    }

    /// Set the bottom padding.
    #[inline]
    pub fn bottom(mut self, padding: f32) -> Self {
        self.insets.bottom = padding;
        self
    }

    /// Set the left padding.
    #[inline]
    pub fn left(mut self, padding: f32) -> Self {
        self.insets.left = padding;
        self
    }

    /// Set the right padding.
    #[inline]
    pub fn right(mut self, padding: f32) -> Self {
        self.insets.right = padding;
        self
    }
}

impl<V: View> View for Padding<V> {
    type Element = PaddingElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        PaddingElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            insets: self.insets,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
            last_proposal: None,
            cache_key_version: 0,
            cached_version: None,
            cached_size: None,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through so a deep
    /// structural change reaches the root while a content tick stays
    /// content. A child TYPE switch replaces the element — structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let insets_changed = element.insets != self.insets;
        if insets_changed {
            element.invalidate_layout();
        }
        element.insets = self.insets;

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if insets_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
        } else {
            // Type mismatch - unmount old, build new
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.child, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            element.invalidate_layout();
            RebuildOutcome::StructureChanged
        };

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`Padding`].
pub struct PaddingElement {
    id: ElementId,
    child: ElementNode,
    /// The insets applied to the child.
    pub(crate) insets: EdgeInsets,
    child_bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
    /// Last constraints used for layout (for cache key).
    last_proposal: Option<BoxConstraints>,
    /// Version of layout-affecting state used in the cache key.
    /// Bumped whenever insets or the child subtree change.
    cache_key_version: u64,
    /// Version associated with the cached layout result.
    cached_version: Option<u64>,
    /// Cached size result from last layout.
    cached_size: Option<Size>,
}

impl PaddingElement {
    /// Invalidate the layout cache, forcing recomputation on the next layout pass.
    ///
    /// Call this when insets change or when the child subtree is replaced.
    /// Mirrors `StackElement::invalidate_layout`.
    #[inline]
    pub fn invalidate_layout(&mut self) {
        self.cache_key_version = self.cache_key_version.wrapping_add(1);
        self.dirty.mark_layout();
        self.last_proposal = None;
        self.cached_version = None;
        self.cached_size = None;
    }
}

#[cfg(test)]
fn padding_layout_cache_miss_reasons(
    element: &PaddingElement,
    proposal: BoxConstraints,
) -> LayoutCacheMissReasons {
    let mut reasons = LayoutCacheMissReasons::EMPTY;
    if element.dirty.needs_layout() {
        reasons.insert(LayoutCacheMissReason::Dirty);
    }
    match element.last_proposal {
        Some(last) if last != proposal => reasons.insert(LayoutCacheMissReason::ProposalChanged),
        None => reasons.insert(LayoutCacheMissReason::MissingProposal),
        Some(_) => {}
    }
    match element.cached_version {
        Some(version) if version != element.cache_key_version => {
            reasons.insert(LayoutCacheMissReason::VersionChanged);
        }
        None => reasons.insert(LayoutCacheMissReason::MissingVersion),
        Some(_) => {}
    }
    if element.cached_size.is_none() {
        reasons.insert(LayoutCacheMissReason::MissingSize);
    }
    if reasons.is_empty() {
        reasons.insert(LayoutCacheMissReason::Unspecified);
    }
    reasons
}

impl Element for PaddingElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: deflate the constraints by the padding, lay out the
        // child (the owner caches it), record the child's LOCAL position at the
        // inset offset, then add the padding back. The old self-cache fields
        // (last_proposal/cached_version/cached_size/cache_key_version) and
        // `padding_layout_cache_miss_reasons` are now dead — green-up removes them.
        let child_constraints = constraints.deflate(self.insets);
        let child_size = ctx.layout_child(&mut self.child, child_constraints, true);

        let own = constraints.constrain(child_size.expand(self.insets));
        self.child_bounds = Rect::from_xywh(
            self.insets.left,
            self.insets.top,
            child_size.width,
            child_size.height,
        );
        // Report-only overflow check (no panic).
        self.child_bounds.check_local_bounds(own, "Padding");
        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        self.retained.render(ctx);

        // Push transform for padded content position
        let inner_origin = Point::new(self.insets.left, self.insets.top);
        ctx.push_transform(Transform2D::from_translation(inner_origin));

        // Child renders at its size (insets already applied during layout)
        self.child.render_culled(ctx, self.child_bounds.size);

        ctx.pop_transform();
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        self.child.wants_fill(axis)
    }

    // `ceilings_axis` is not overridden: Padding is a single-child wrapper, so
    // the `Element` default already forwards the child's ceiling property
    // (Padding itself fills a tight constraint — its `layout` ends with
    // `constraints.constrain(...)`).

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for PaddingElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for PaddingElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        // Pass ABSOLUTE bounds to child
        let absolute_child_bounds = Rect::from_xywh(
            bounds.origin.x + self.child_bounds.origin.x,
            bounds.origin.y + self.child_bounds.origin.y,
            self.child_bounds.size.width,
            self.child_bounds.size.height,
        );

        // MouseMoved is always forwarded so children can clear hover state.
        if is_mouse_moved {
            return self.child.on_event(event, ctx, absolute_child_bounds);
        }

        // Convert screen coords to local for hit testing against local child_bounds
        let local_pos = match event {
            InputEvent::MouseButton { x, y, .. } => {
                Some((*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        // Check if event is within child bounds (padded area doesn't receive events)
        let in_bounds = match local_pos {
            Some((lx, ly)) => self.child_bounds.contains((lx, ly).into()),
            None => true,
        };

        if in_bounds {
            self.child.on_event(event, ctx, absolute_child_bounds)
        } else {
            EventOutcome::ignored()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;
    use crate::component::primitives::{Empty, RectView};
    use crate::component::traits::Element;
    use crate::composites::{Button, ButtonElement};
    use crate::environment::Environment;

    #[test]
    fn test_padding_new() {
        let padding = Padding::new(Empty, 16.0);
        assert_eq!(padding.insets, EdgeInsets::all(16.0));
    }

    #[test]
    fn test_padding_symmetric() {
        let padding = Padding::symmetric(Empty, 16.0, 8.0);
        assert_eq!(padding.insets.left, 16.0);
        assert_eq!(padding.insets.right, 16.0);
        assert_eq!(padding.insets.top, 8.0);
        assert_eq!(padding.insets.bottom, 8.0);
    }

    #[test]
    fn test_padding_horizontal() {
        let padding = Padding::horizontal(Empty, 16.0);
        assert_eq!(padding.insets.left, 16.0);
        assert_eq!(padding.insets.right, 16.0);
        assert_eq!(padding.insets.top, 0.0);
        assert_eq!(padding.insets.bottom, 0.0);
    }

    #[test]
    fn test_padding_vertical() {
        let padding = Padding::vertical(Empty, 8.0);
        assert_eq!(padding.insets.left, 0.0);
        assert_eq!(padding.insets.right, 0.0);
        assert_eq!(padding.insets.top, 8.0);
        assert_eq!(padding.insets.bottom, 8.0);
    }

    #[test]
    fn test_padding_individual() {
        let padding = Padding::new(Empty, 0.0)
            .top(1.0)
            .bottom(2.0)
            .left(3.0)
            .right(4.0);

        assert_eq!(padding.insets.top, 1.0);
        assert_eq!(padding.insets.bottom, 2.0);
        assert_eq!(padding.insets.left, 3.0);
        assert_eq!(padding.insets.right, 4.0);
    }

    #[test]
    fn test_padding_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let padding = Padding::new(Empty, 16.0);
        let element = padding.build(&mut ctx);

        assert_eq!(element.insets, EdgeInsets::all(16.0));
    }

    #[test]
    fn test_padding_layout_adds_space() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Child is 50x30
        let padding = Padding::new(RectView::new().size(50.0, 30.0), 10.0);
        let mut element = padding.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // Should be child size + padding on all sides
        assert_eq!(size.width, 50.0 + 20.0); // 70
        assert_eq!(size.height, 30.0 + 20.0); // 50
    }

    #[test]
    fn test_padding_layout_children_insets_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let padding = Padding::new(RectView::new().size(50.0, 30.0), 10.0);
        let mut element = padding.build(&mut build_ctx);

        // layout-v2: single-pass `layout` both measures and positions the
        // child; the old explicit `layout_children` pass is gone. The child's
        // LOCAL bounds are read back via `cached_child_bounds`.
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        let child_bounds = element.cached_child_bounds()[0];
        assert_eq!(child_bounds.origin.x, 10.0);
        assert_eq!(child_bounds.origin.y, 10.0);
        assert_eq!(child_bounds.size.width, 50.0);
        assert_eq!(child_bounds.size.height, 30.0);
    }

    #[test]
    fn test_padding_render() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = crate::render::RenderContext::new();

        let padding = Padding::new(
            RectView::filled(crate::style::Color::RED).size(50.0, 30.0),
            10.0,
        );
        let mut element = padding.build(&mut build_ctx);

        // layout-v2: single-pass `layout` positions the child, so render can
        // immediately paint it (no separate `layout_children`).
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        Element::render(&element, &mut render_ctx, Size::new(70.0, 50.0));

        // Should render child (1 primitive)
        assert_eq!(render_ctx.len(), 1);
    }

    /// Counts how many times its layout is invoked. Used to verify caching.
    struct LayoutCounter {
        size: Size,
    }

    struct LayoutCounterElement {
        size: Size,
        layout_calls: usize,
        id: ElementId,
    }

    impl View for LayoutCounter {
        type Element = LayoutCounterElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            LayoutCounterElement {
                size: self.size,
                layout_calls: 0,
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let changed = element.size != self.size;
            element.size = self.size;
            changed
        }
    }

    impl Element for LayoutCounterElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            self.layout_calls += 1;
            self.size
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[test]
    fn padding_layout_cache_hits_for_repeated_identical_proposals() {
        // layout-v2: the per-element padding self-cache is superseded by the
        // owner's per-node `(id, constraints)` cache. Two `layout` calls with
        // the same constraints under the same `LayoutOwner` mean the child's
        // `layout_child` hits the owner cache on the second pass — so the
        // counter child is still measured exactly once.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let padding = Padding::new(
            LayoutCounter {
                size: Size::new(40.0, 30.0),
            },
            8.0,
        );
        let mut element = padding.build(&mut build_ctx);

        let constraints = BoxConstraints::loose(Size::new(200.0, 200.0));
        let first = Element::layout(&mut element, constraints, &mut layout_ctx);
        let second = Element::layout(&mut element, constraints, &mut layout_ctx);

        assert_eq!(first, second);

        let counter = element
            .child
            .as_any()
            .downcast_ref::<LayoutCounterElement>()
            .expect("expected counter child");
        assert_eq!(counter.layout_calls, 1, "second call should hit cache");
    }

    #[test]
    fn padding_first_layout_attributes_to_missing_cache_reasons() {
        // layout-v2: `padding_layout_cache_miss_reasons` is now a pure
        // classifier over the (green-up-pending) self-cache fields — the
        // prod `layout` no longer feeds them, so a freshly built element
        // still reports all three "missing" reasons regardless of any layout
        // pass.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = Padding::new(
            LayoutCounter {
                size: Size::new(40.0, 30.0),
            },
            8.0,
        )
        .build(&mut build_ctx);

        // First layout: nothing was cached, so the miss attributes to all
        // three "missing" reasons.
        let reasons = padding_layout_cache_miss_reasons(
            &element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
        );
        assert!(reasons.contains(LayoutCacheMissReason::MissingProposal));
        assert!(reasons.contains(LayoutCacheMissReason::MissingVersion));
        assert!(reasons.contains(LayoutCacheMissReason::MissingSize));
        assert!(!reasons.is_empty());

        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
    }

    #[test]
    fn padding_proposal_change_attributes_to_proposal_changed_reason() {
        // layout-v2: the prod `layout` no longer populates the self-cache
        // fields (the owner cache supersedes them), so we prime
        // `last_proposal` / `cached_version` / `cached_size` directly to
        // exercise the `padding_layout_cache_miss_reasons` classifier — its
        // ProposalChanged-vs-Missing distinction is what this test asserts.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut element = Padding::new(
            LayoutCounter {
                size: Size::new(40.0, 30.0),
            },
            8.0,
        )
        .build(&mut build_ctx);

        // Prime the self-cache as a completed layout would have under the
        // old two-phase engine.
        element.last_proposal = Some(BoxConstraints::loose(Size::new(200.0, 200.0)));
        element.cached_version = Some(element.cache_key_version);
        element.cached_size = Some(Size::new(56.0, 46.0));
        element.dirty.clear_layout();

        // A different proposal must be classified as ProposalChanged, not as
        // missing-cache state.
        let reasons = padding_layout_cache_miss_reasons(
            &element,
            BoxConstraints::loose(Size::new(120.0, 120.0)),
        );
        assert!(reasons.contains(LayoutCacheMissReason::ProposalChanged));
        assert!(!reasons.contains(LayoutCacheMissReason::MissingProposal));
        assert!(!reasons.contains(LayoutCacheMissReason::MissingVersion));
        assert!(!reasons.contains(LayoutCacheMissReason::MissingSize));
    }

    #[test]
    fn padding_layout_cache_misses_when_proposal_changes() {
        // layout-v2: two different parent proposals deflate to two different
        // child constraints, so the owner cache misses on the second pass and
        // the counter child is measured twice.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let padding = Padding::new(
            LayoutCounter {
                size: Size::new(40.0, 30.0),
            },
            8.0,
        );
        let mut element = padding.build(&mut build_ctx);

        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(180.0, 200.0)),
            &mut layout_ctx,
        );

        let counter = element
            .child
            .as_any()
            .downcast_ref::<LayoutCounterElement>()
            .expect("expected counter child");
        assert_eq!(counter.layout_calls, 2);
    }

    #[test]
    fn padding_layout_cache_invalidates_on_inset_rebuild() {
        // layout-v2: changing the insets changes the child's deflated
        // constraints (deflate(8) → deflate(16)), so the owner cache key
        // differs and the child is re-measured. The reported padded width
        // still reflects the new insets.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Padding::new(
            LayoutCounter {
                size: Size::new(40.0, 30.0),
            },
            8.0,
        );
        let mut element = view.build(&mut build_ctx);

        let constraints = BoxConstraints::loose(Size::new(200.0, 200.0));
        let first = Element::layout(&mut element, constraints, &mut layout_ctx);

        // Rebuild with different insets — the cache must invalidate.
        let new_view = Padding::new(
            LayoutCounter {
                size: Size::new(40.0, 30.0),
            },
            16.0,
        );
        new_view.rebuild(&mut element, &mut build_ctx);

        let second = Element::layout(&mut element, constraints, &mut layout_ctx);

        assert_eq!(first.width, 40.0 + 16.0);
        assert_eq!(second.width, 40.0 + 32.0);
        let counter = element
            .child
            .as_any()
            .downcast_ref::<LayoutCounterElement>()
            .expect("expected counter child");
        assert_eq!(counter.layout_calls, 2);
    }

    #[test]
    fn padding_invalidate_layout_bumps_version_and_marks_dirty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);

        let mut element = Padding::new(Empty, 4.0).build(&mut build_ctx);
        let initial_version = element.cache_key_version;

        element.invalidate_layout();

        assert_eq!(element.cache_key_version, initial_version.wrapping_add(1));
        assert!(element.dirty.needs_layout());
        assert!(element.last_proposal.is_none());
        assert!(element.cached_version.is_none());
        assert!(element.cached_size.is_none());
    }

    #[test]
    fn test_padding_mouse_move_outside_clears_child_hover() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Padding::new(Button::text("Hover"), 8.0);
        let mut element = view.build(&mut build_ctx);

        // layout-v2: single-pass `layout` positions the child; no separate
        // `layout_children`. The padded child's bounds are read afterward.
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);

        let inner = element.child_bounds;
        let inside_x = inner.origin.x + inner.size.width * 0.5;
        let inside_y = inner.origin.y + inner.size.height * 0.5;

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: inside_x,
                y: inside_y,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        {
            let child = element
                .child
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected padded child button");
            assert!(child.is_hovered());
        }

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: 1.0,
                y: 1.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        {
            let child = element
                .child
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected padded child button");
            assert!(!child.is_hovered());
        }
    }
}
