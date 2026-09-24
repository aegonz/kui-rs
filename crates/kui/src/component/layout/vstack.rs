//! Vertical stack layout container.

use crate::component::ElementNode;
use crate::component::context::BuildContext;
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, EventHandler, RebuildOutcome, View};
use crate::component::view_tuple::ViewTuple;
use crate::interaction::ElementId;
use crate::layout::HorizontalAlignment;

use super::stack::{StackElement, StackLayout, StackOverflowBehavior};

/// A vertical stack that arranges children from top to bottom.
///
/// # Example
///
/// ```ignore
/// VStack::new((
///     Text::new("Header"),
///     Text::new("Body"),
///     Text::new("Footer"),
/// ))
/// .spacing(8.0)
/// .alignment(HorizontalAlignment::Leading)
/// ```
///
/// # Layout: rigid by default; opt-in flex via modifiers
///
/// Children take their natural height by default. Use
/// [`ViewExt::flex`](crate::component::ViewExt::flex) /
/// [`ViewExt::expanded`](crate::component::ViewExt::expanded)
/// to opt individual children into grow/shrink distribution. VStack honors
/// [`FlexItemStyle`](crate::layout::FlexItemStyle) automatically — see
/// [`HStack`](crate::component::layout::HStack)'s docs for the full model.
#[derive(Debug, Clone)]
pub struct VStack<C> {
    /// The children to arrange.
    children: C,
    /// Spacing between children.
    spacing: f32,
    /// Horizontal alignment of children (cross-axis).
    alignment: HorizontalAlignment,
    /// How overflow on the vertical (main) axis is handled.
    overflow: StackOverflowBehavior,
}

impl<C: ViewTuple> VStack<C> {
    /// Create a new vertical stack with the given children.
    #[inline]
    pub fn new(children: C) -> Self {
        Self {
            children,
            spacing: 0.0,
            alignment: HorizontalAlignment::Center,
            overflow: StackOverflowBehavior::default(),
        }
    }

    /// Set the spacing between children.
    #[inline]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Set the horizontal alignment of children.
    ///
    /// This controls how children are positioned along the cross-axis (horizontal).
    #[inline]
    pub fn alignment(mut self, alignment: HorizontalAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// Align children to the leading edge (left).
    #[inline]
    pub fn align_leading(self) -> Self {
        self.alignment(HorizontalAlignment::Leading)
    }

    /// Align children to the center.
    #[inline]
    pub fn align_center(self) -> Self {
        self.alignment(HorizontalAlignment::Center)
    }

    /// Align children to the trailing edge (right).
    #[inline]
    pub fn align_trailing(self) -> Self {
        self.alignment(HorizontalAlignment::Trailing)
    }

    /// Set how the stack handles main-axis overflow. See
    /// [`StackOverflowBehavior`].
    #[inline]
    #[must_use]
    pub const fn overflow(mut self, overflow: StackOverflowBehavior) -> Self {
        self.overflow = overflow;
        self
    }

    /// Proportionally shrink non-flexible children when their natural sum
    /// exceeds the available height. Shortcut for
    /// `.overflow(StackOverflowBehavior::Shrink)`.
    #[inline]
    #[must_use]
    pub const fn overflow_shrink(self) -> Self {
        self.overflow(StackOverflowBehavior::Shrink)
    }

    /// Clip painted output to the parent's bounds (no shrink applied).
    /// Shortcut for `.overflow(StackOverflowBehavior::Clip)`.
    #[inline]
    #[must_use]
    pub const fn overflow_clip(self) -> Self {
        self.overflow(StackOverflowBehavior::Clip)
    }
}

impl<C: ViewTuple> View for VStack<C> {
    type Element = VStackElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let layout =
            StackLayout::vertical(self.spacing, self.alignment).with_overflow(self.overflow);
        let children = self.children.build_all(ctx);
        VStackElement {
            id: ElementId::new(),
            inner: StackElement::new(layout, children),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Phase 3 override (ADR-021): VStack mutates topology when a child is
    /// added, removed, or replaced (`RebuildResult.any_replaced`) OR when
    /// keyed siblings swap slots (`RebuildResult.reordered`) — both move
    /// elements to new paths, so both lift to `StructureChanged`. Per-tick
    /// content rewrites inside children — e.g. a `TextView` whose string
    /// updates during SPY replay — report `ContentChanged` here, so
    /// `Reconciler::structural_version` stays pinned and the hit-test +
    /// dirty-path caches survive.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let layout =
            StackLayout::vertical(self.spacing, self.alignment).with_overflow(self.overflow);
        let layout_changed = element.inner.update_layout(layout);

        let result = element.inner.rebuild_children(&self.children, ctx);

        if layout_changed || result.changed {
            element.inner.invalidate_layout();
        }

        if result.any_replaced || result.reordered {
            // A child was added / removed / replaced by type-mismatch
            // (`any_replaced`), or keyed siblings swapped slots
            // (`reordered`). Either is a true topology mutation — every
            // moved element gets a new path, so invalidate the
            // topology-keyed hit-test + dirty-path caches. Mirrors the
            // reorder escalation in ForEach / `KeyedListElement`.
            RebuildOutcome::StructureChanged
        } else if layout_changed || result.changed {
            // Child contents or VStack layout fields changed but this
            // stack's own child slot composition is unchanged. MERGE the
            // children's outcome (audit G1 step 2): a StructureChanged
            // reported by a deep descendant must propagate to the root,
            // not decay to ContentChanged here.
            RebuildOutcome::ContentChanged.merge(result.outcome)
        } else {
            RebuildOutcome::NoChange
        }
    }
}

/// Element backing for [`VStack`].
pub struct VStackElement {
    id: ElementId,
    inner: StackElement,
}

impl Element for VStackElement {
    fn layout(
        &mut self,
        constraints: crate::layout::BoxConstraints,
        ctx: &mut crate::component::context::LayoutCtx,
    ) -> crate::layout::Size {
        self.inner.layout(constraints, ctx)
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, size: crate::layout::Size) {
        self.inner.render(ctx, size)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        self.inner.children()
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        self.inner.children_mut()
    }

    fn cached_child_bounds(&self) -> &[crate::layout::Rect] {
        self.inner.cached_child_bounds()
    }

    fn set_child_bound(&mut self, index: usize, bounds: crate::layout::Rect) {
        self.inner.set_child_bound(index, bounds);
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.inner.dirty_flags()
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        self.inner.dirty_flags_mut()
    }

    fn ceilings_axis(&self, axis: crate::layout::Axis) -> bool {
        // Delegate to the inner StackElement (always `false`): a stack fills a
        // tight constraint. Without this, the single-child `ceilings_axis`
        // default would forward a one-child VStack's child ceiling property.
        self.inner.ceilings_axis(axis)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl EventHandler for VStackElement {
    fn on_event(
        &mut self,
        event: &crate::component::traits::InputEvent,
        ctx: &crate::component::traits::EventContext,
        bounds: crate::layout::Rect,
    ) -> crate::component::traits::EventOutcome {
        self.inner.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::component::traits::Element;
    use crate::environment::Environment;
    use crate::layout::{BoxConstraints, LayoutOwner, Size};

    #[test]
    fn test_vstack_new() {
        let stack = VStack::new((Empty, Empty));
        assert_eq!(stack.spacing, 0.0);
        assert_eq!(stack.alignment, HorizontalAlignment::Center);
    }

    #[test]
    fn test_vstack_builder() {
        let stack = VStack::new((Empty, Empty))
            .spacing(8.0)
            .alignment(HorizontalAlignment::Leading);

        assert_eq!(stack.spacing, 8.0);
        assert_eq!(stack.alignment, HorizontalAlignment::Leading);
    }

    #[test]
    fn test_vstack_align_helpers() {
        let stack = VStack::new((Empty,)).align_leading();
        assert_eq!(stack.alignment, HorizontalAlignment::Leading);

        let stack = VStack::new((Empty,)).align_center();
        assert_eq!(stack.alignment, HorizontalAlignment::Center);

        let stack = VStack::new((Empty,)).align_trailing();
        assert_eq!(stack.alignment, HorizontalAlignment::Trailing);
    }

    #[test]
    fn test_vstack_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let stack = VStack::new((Empty, Empty, Empty));
        let element = stack.build(&mut ctx);

        assert_eq!(element.inner.children.len(), 3);
    }

    #[test]
    fn test_vstack_layout_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let stack = VStack::new(());
        let mut element = stack.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::ZERO);
    }
}
