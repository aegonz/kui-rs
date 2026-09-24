//! Horizontal stack layout container.

use crate::component::ElementNode;
use crate::component::context::BuildContext;
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, EventHandler, RebuildOutcome, View};
use crate::component::view_tuple::ViewTuple;
use crate::interaction::ElementId;
use crate::layout::VerticalAlignment;

use super::stack::{StackElement, StackLayout, StackOverflowBehavior};

/// A horizontal stack that arranges children from left to right.
///
/// # Example
///
/// ```ignore
/// HStack::new((
///     Icon::new("menu"),
///     Text::new("Title"),
///     Spacer::default(),
///     Button::text("Action"),
/// ))
/// .spacing(8.0)
/// .alignment(VerticalAlignment::Center)
/// ```
///
/// # Layout: rigid by default; opt-in flex via modifiers
///
/// Children take their natural width by default. To make a child grow or
/// shrink as the row's width changes, wrap it with one of:
///
/// * [`ViewExt::flex(grow, shrink, basis)`](crate::component::ViewExt::flex) —
///   full CSS Flexbox tuning (per-child grow/shrink weights, explicit basis).
///   This is the canonical opt-in for proportional growth; for tiered
///   "priority N takes precedence over priority M" behavior, use larger
///   relative `grow` weights (`.flex(200.0, 0.0, Length::Auto)` vs
///   `.flex(50.0, 0.0, Length::Auto)` — share is `weight / sum_of_weights`).
/// * [`ViewExt::expanded()`](crate::component::ViewExt::expanded) — Flutter's
///   `Expanded`: child fills remaining space. Shortcut for
///   `.flex(1.0, 1.0, Length::Px(0.0))`.
///
/// When any child carries a [`FlexItemStyle`](crate::layout::FlexItemStyle),
/// HStack honors its grow/shrink weights automatically — no parent-side
/// opt-in is required. Siblings without a flex modifier stay at their
/// natural width (Flutter "rigid by default"), so it's safe to wrap only
/// the column you want to shrink.
///
/// For "shrink everything proportionally when over-allocated" (CSS-Flexbox
/// default semantics), opt the parent in with [`HStack::overflow_shrink`].
/// This is the right call for rows where every child should give a little
/// (e.g. equal-width pill rows) — but `.flex(...)` on a designated shrinker
/// is usually the cleaner choice.
#[derive(Debug, Clone)]
pub struct HStack<C> {
    /// The children to arrange.
    children: C,
    /// Spacing between children.
    spacing: f32,
    /// Vertical alignment of children (cross-axis).
    alignment: VerticalAlignment,
    /// How overflow on the horizontal (main) axis is handled.
    overflow: StackOverflowBehavior,
}

impl<C: ViewTuple> HStack<C> {
    /// Create a new horizontal stack with the given children.
    #[inline]
    pub fn new(children: C) -> Self {
        Self {
            children,
            spacing: 0.0,
            alignment: VerticalAlignment::Center,
            overflow: StackOverflowBehavior::default(),
        }
    }

    /// Set the spacing between children.
    #[inline]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Set the vertical alignment of children.
    ///
    /// This controls how children are positioned along the cross-axis (vertical).
    #[inline]
    pub fn alignment(mut self, alignment: VerticalAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// Align children to the top.
    #[inline]
    pub fn align_top(self) -> Self {
        self.alignment(VerticalAlignment::Top)
    }

    /// Align children to the center.
    #[inline]
    pub fn align_center(self) -> Self {
        self.alignment(VerticalAlignment::Center)
    }

    /// Align children to the bottom.
    #[inline]
    pub fn align_bottom(self) -> Self {
        self.alignment(VerticalAlignment::Bottom)
    }

    /// Align children to the first text baseline.
    #[inline]
    pub fn align_first_text_baseline(self) -> Self {
        self.alignment(VerticalAlignment::FirstTextBaseline)
    }

    /// Align children to the last text baseline.
    #[inline]
    pub fn align_last_text_baseline(self) -> Self {
        self.alignment(VerticalAlignment::LastTextBaseline)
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
    /// exceeds the available width. Shortcut for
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

impl<C: ViewTuple> View for HStack<C> {
    type Element = HStackElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let layout =
            StackLayout::horizontal(self.spacing, self.alignment).with_overflow(self.overflow);
        let children = self.children.build_all(ctx);
        HStackElement {
            id: ElementId::new(),
            inner: StackElement::new(layout, children),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Phase 3 override (ADR-021): mirrors VStack's logic — see its
    /// `rebuild_outcome` for the rationale.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let layout =
            StackLayout::horizontal(self.spacing, self.alignment).with_overflow(self.overflow);
        let layout_changed = element.inner.update_layout(layout);

        let result = element.inner.rebuild_children(&self.children, ctx);

        if layout_changed || result.changed {
            element.inner.invalidate_layout();
        }

        // `any_replaced` (add/remove/type-mismatch) or `reordered` (keyed
        // sibling slot swap) are both topology mutations that re-path every
        // moved element — see VStack's `rebuild_outcome` for the rationale.
        if result.any_replaced || result.reordered {
            RebuildOutcome::StructureChanged
        } else if layout_changed || result.changed {
            // Merge the children's outcome (audit G1 step 2): a deep
            // descendant's StructureChanged must not decay here.
            RebuildOutcome::ContentChanged.merge(result.outcome)
        } else {
            RebuildOutcome::NoChange
        }
    }
}

/// Element backing for [`HStack`].
pub struct HStackElement {
    id: ElementId,
    inner: StackElement,
}

impl Element for HStackElement {
    fn layout(
        &mut self,
        constraints: crate::layout::BoxConstraints,
        ctx: &mut crate::layout::LayoutCtx,
    ) -> crate::layout::Size {
        // Transparent delegation to the inner StackElement, whose single-pass
        // `layout` now also positions children (the old `layout_children`
        // delegation is folded away).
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
        // default would forward a one-child HStack's child ceiling property.
        self.inner.ceilings_axis(axis)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl EventHandler for HStackElement {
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
    use crate::animation::Transaction;
    use crate::component::LayoutCtx;
    use crate::component::primitives::Empty;
    use crate::component::traits::Element;
    use crate::environment::Environment;
    use crate::layout::{BoxConstraints, LayoutOwner, Rect, Size};

    #[test]
    fn test_hstack_new() {
        let stack = HStack::new((Empty, Empty));
        assert_eq!(stack.spacing, 0.0);
        assert_eq!(stack.alignment, VerticalAlignment::Center);
    }

    #[test]
    fn test_hstack_builder() {
        let stack = HStack::new((Empty, Empty))
            .spacing(8.0)
            .alignment(VerticalAlignment::Top);

        assert_eq!(stack.spacing, 8.0);
        assert_eq!(stack.alignment, VerticalAlignment::Top);
    }

    #[test]
    fn test_hstack_align_helpers() {
        let stack = HStack::new((Empty,)).align_top();
        assert_eq!(stack.alignment, VerticalAlignment::Top);

        let stack = HStack::new((Empty,)).align_center();
        assert_eq!(stack.alignment, VerticalAlignment::Center);

        let stack = HStack::new((Empty,)).align_bottom();
        assert_eq!(stack.alignment, VerticalAlignment::Bottom);

        let stack = HStack::new((Empty,)).align_first_text_baseline();
        assert_eq!(stack.alignment, VerticalAlignment::FirstTextBaseline);

        let stack = HStack::new((Empty,)).align_last_text_baseline();
        assert_eq!(stack.alignment, VerticalAlignment::LastTextBaseline);
    }

    #[test]
    fn test_hstack_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let stack = HStack::new((Empty, Empty, Empty));
        let element = stack.build(&mut ctx);

        assert_eq!(element.inner.children.len(), 3);
    }

    #[test]
    fn test_hstack_element_accepts_external_child_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let stack = HStack::new((Empty, Empty));
        let mut element = stack.build(&mut ctx);

        Element::set_child_bound(&mut element, 0, Rect::from_xywh(4.0, 8.0, 16.0, 32.0));

        assert_eq!(
            Element::cached_child_bounds(&element)[0],
            Rect::from_xywh(4.0, 8.0, 16.0, 32.0)
        );
    }

    #[test]
    fn test_hstack_layout_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let stack = HStack::new(());
        let mut element = stack.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::ZERO);
    }
}
