//! Alignment guide modifier for customizing alignment guide values.
//!
//! This module provides the `AlignmentGuide` view modifier that allows
//! customizing where alignment guides are positioned for a specific view.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, LayoutGuide, View,
};
use crate::interaction::ElementId;
use crate::layout::{
    BoxConstraints, GuideValue, HorizontalAlignment, Point, Rect, Size, VerticalAlignment,
};
use crate::render::RenderContext;

/// Stores custom guide overrides for a view.
///
/// Used by containers to query custom alignment guide positions.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AlignmentGuideOverride {
    /// Custom horizontal alignment guide (alignment type and value).
    pub horizontal: Option<(HorizontalAlignment, GuideValue)>,
    /// Custom vertical alignment guide (alignment type and value).
    pub vertical: Option<(VerticalAlignment, GuideValue)>,
}

impl AlignmentGuideOverride {
    /// Create an empty override (no customization).
    pub const fn none() -> Self {
        Self {
            horizontal: None,
            vertical: None,
        }
    }

    /// Create a horizontal guide override.
    pub const fn horizontal(align: HorizontalAlignment, value: GuideValue) -> Self {
        Self {
            horizontal: Some((align, value)),
            vertical: None,
        }
    }

    /// Create a vertical guide override.
    pub const fn vertical(align: VerticalAlignment, value: GuideValue) -> Self {
        Self {
            horizontal: None,
            vertical: Some((align, value)),
        }
    }

    /// Returns true if this has any overrides.
    pub fn has_override(&self) -> bool {
        self.horizontal.is_some() || self.vertical.is_some()
    }
}

/// A view modifier that customizes alignment guide values.
///
/// This modifier wraps a child view and overrides its alignment guide
/// for a specific alignment. The override only affects how the parent
/// container positions this view when using that alignment.
///
/// # Example
///
/// ```ignore
/// // Move the leading guide to 25% of the view width
/// TextView::new("Indented")
///     .alignment_guide_h(HorizontalAlignment::Leading, GuideValue::Fraction(0.25))
/// ```
#[derive(Debug, Clone)]
pub struct AlignmentGuide<V> {
    child: V,
    horizontal: Option<(HorizontalAlignment, GuideValue)>,
    vertical: Option<(VerticalAlignment, GuideValue)>,
}

impl<V> AlignmentGuide<V> {
    /// Create a new alignment guide modifier with a horizontal override.
    pub fn horizontal(child: V, align: HorizontalAlignment, value: impl Into<GuideValue>) -> Self {
        Self {
            child,
            horizontal: Some((align, value.into())),
            vertical: None,
        }
    }

    /// Create a new alignment guide modifier with a vertical override.
    pub fn vertical(child: V, align: VerticalAlignment, value: impl Into<GuideValue>) -> Self {
        Self {
            child,
            horizontal: None,
            vertical: Some((align, value.into())),
        }
    }

    /// Create a new alignment guide modifier with both horizontal and vertical overrides.
    pub fn both(
        child: V,
        h_align: HorizontalAlignment,
        h_value: impl Into<GuideValue>,
        v_align: VerticalAlignment,
        v_value: impl Into<GuideValue>,
    ) -> Self {
        Self {
            child,
            horizontal: Some((h_align, h_value.into())),
            vertical: Some((v_align, v_value.into())),
        }
    }
}

impl<V: View> View for AlignmentGuide<V> {
    type Element = AlignmentGuideElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AlignmentGuideElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            horizontal: self.horizontal,
            vertical: self.vertical,
            child_size: Size::ZERO,
            child_bounds: Rect::ZERO,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let h_changed = element.horizontal != self.horizontal;
        let v_changed = element.vertical != self.vertical;

        element.horizontal = self.horizontal;
        element.vertical = self.vertical;

        // Rebuild child completely (simple approach for now)
        element.child = crate::component::ElementNode::from_view(&self.child, ctx);

        h_changed || v_changed
    }
}

/// Element backing for [`AlignmentGuide`].
pub struct AlignmentGuideElement {
    id: ElementId,
    child: ElementNode,
    horizontal: Option<(HorizontalAlignment, GuideValue)>,
    vertical: Option<(VerticalAlignment, GuideValue)>,
    child_size: Size,
    child_bounds: Rect,
}

impl AlignmentGuideElement {
    /// Get the alignment guide override for this element.
    pub fn guide_override(&self) -> AlignmentGuideOverride {
        AlignmentGuideOverride {
            horizontal: self.horizontal,
            vertical: self.vertical,
        }
    }
}

impl Element for AlignmentGuideElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Pass through — the alignment guide doesn't affect size. Measure the
        // child (the owner caches it), record its LOCAL bounds at origin, and
        // return its size unchanged.
        self.child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, self.child_size);
        self.child_size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Child renders at local origin - no transform needed (already at 0,0)
        self.child.render_culled(ctx, size);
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

    fn as_layout_guide(&self) -> Option<&dyn LayoutGuide> {
        Some(self)
    }

    fn as_layout_guide_mut(&mut self) -> Option<&mut dyn LayoutGuide> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl LayoutGuide for AlignmentGuideElement {
    fn horizontal_guide_override(&self, alignment: HorizontalAlignment) -> Option<GuideValue> {
        // Return the guide value only if it matches the requested alignment
        self.horizontal
            .filter(|(stored_align, _)| *stored_align == alignment)
            .map(|(_, value)| value)
    }

    fn vertical_guide_override(&self, alignment: VerticalAlignment) -> Option<GuideValue> {
        // Return the guide value only if it matches the requested alignment
        self.vertical
            .filter(|(stored_align, _)| *stored_align == alignment)
            .map(|(_, value)| value)
    }
}

impl EventHandler for AlignmentGuideElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Pass ABSOLUTE bounds to child (child fills entire container)
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;

    #[test]
    fn test_alignment_guide_override_none() {
        let override_ = AlignmentGuideOverride::none();
        assert!(!override_.has_override());
        assert!(override_.horizontal.is_none());
        assert!(override_.vertical.is_none());
    }

    #[test]
    fn test_alignment_guide_override_horizontal() {
        let override_ = AlignmentGuideOverride::horizontal(
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.25),
        );
        assert!(override_.has_override());
        assert!(override_.horizontal.is_some());
        assert!(override_.vertical.is_none());

        let (align, value) = override_.horizontal.unwrap();
        assert_eq!(align, HorizontalAlignment::Leading);
        assert_eq!(value, GuideValue::Fraction(0.25));
    }

    #[test]
    fn test_alignment_guide_override_vertical() {
        let override_ =
            AlignmentGuideOverride::vertical(VerticalAlignment::Top, GuideValue::Absolute(10.0));
        assert!(override_.has_override());
        assert!(override_.horizontal.is_none());
        assert!(override_.vertical.is_some());
    }

    #[test]
    fn test_alignment_guide_horizontal() {
        let guide = AlignmentGuide::horizontal(
            Empty,
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.5),
        );
        assert!(guide.horizontal.is_some());
        assert!(guide.vertical.is_none());
    }

    #[test]
    fn test_alignment_guide_vertical() {
        let guide =
            AlignmentGuide::vertical(Empty, VerticalAlignment::Center, GuideValue::Offset(5.0));
        assert!(guide.horizontal.is_none());
        assert!(guide.vertical.is_some());
    }

    #[test]
    fn test_alignment_guide_both() {
        let guide = AlignmentGuide::both(
            Empty,
            HorizontalAlignment::Trailing,
            GuideValue::Fraction(0.75),
            VerticalAlignment::Bottom,
            GuideValue::Absolute(20.0),
        );
        assert!(guide.horizontal.is_some());
        assert!(guide.vertical.is_some());
    }

    #[test]
    fn test_alignment_guide_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let guide = AlignmentGuide::horizontal(
            Empty,
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.25),
        );
        let element = guide.build(&mut ctx);

        let override_ = element.guide_override();
        assert!(override_.horizontal.is_some());
    }

    #[test]
    fn test_alignment_guide_element_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let guide = AlignmentGuide::horizontal(
            Empty,
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.5),
        );
        let mut element = guide.build(&mut build_ctx);

        // Layout should pass through to child
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 50.0)),
            &mut layout_ctx,
        );

        // Empty view returns Size::ZERO
        assert_eq!(size, Size::ZERO);
    }

    #[test]
    fn test_alignment_guide_from_f32() {
        // Test that f32 converts to GuideValue::Absolute
        let guide = AlignmentGuide::horizontal(Empty, HorizontalAlignment::Leading, 25.0);
        let (_, value) = guide.horizontal.unwrap();
        assert_eq!(value, GuideValue::Absolute(25.0));
    }
}
