//! Tab strip component for dynamic horizontal layouts.
//!
//! A container that lays out children horizontally with proper flex behavior.
//! Unlike static tuples, this accepts a dynamic `Vec<Box<dyn AnyView>>`.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::data::TabStrip;
//! use kui::component::layout::Spacer;
//! use kui::composites::Button;
//!
//! TabStrip::new(vec![
//!     Box::new(TabBar::new(0, vec!["Main", "Charts"], |_| {})),
//!     Box::new(Spacer::default()),
//!     Box::new(Button::text("Settings")),
//! ])
//! .spacing(8.0)
//! ```

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::layout::{StackElement, StackLayout};
use crate::component::traits::{
    AnyElement, AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size, VerticalAlignment};
use crate::render::RenderContext;

/// A horizontal strip that lays out dynamic children.
///
/// Uses the stack layout algorithm with proper flex behavior:
/// - Fixed children get their natural size
/// - Expandable children (like Spacer) share remaining space
pub struct TabStrip {
    children: Vec<Box<dyn AnyView>>,
    spacing: f32,
    alignment: VerticalAlignment,
}

impl TabStrip {
    /// Create a new tab strip with the given children.
    pub fn new(children: Vec<Box<dyn AnyView>>) -> Self {
        Self {
            children,
            spacing: 0.0,
            alignment: VerticalAlignment::Center,
        }
    }

    /// Set the spacing between children.
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing;
        self
    }

    /// Set the vertical alignment of children.
    pub fn alignment(mut self, alignment: VerticalAlignment) -> Self {
        self.alignment = alignment;
        self
    }
}

impl View for TabStrip {
    type Element = TabStripElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let children: Vec<ElementNode> = self.children.iter().map(|v| v.build_any(ctx)).collect();

        let layout = StackLayout::horizontal(self.spacing, self.alignment);

        TabStripElement {
            id: ElementId::new(),
            stack: StackElement::new(layout, children),
            spacing: self.spacing,
            alignment: self.alignment,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        // Update layout config
        let layout_changed = element.spacing != self.spacing || element.alignment != self.alignment;
        element.spacing = self.spacing;
        element.alignment = self.alignment;

        if layout_changed {
            let layout = StackLayout::horizontal(self.spacing, self.alignment);
            element.stack.update_layout(layout);
        }

        let rebuilt = element.stack.rebuild_children(&self.children, ctx);
        let changed = layout_changed || rebuilt.changed || rebuilt.any_replaced;
        if changed {
            element.stack.invalidate_layout();
        }

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        changed
    }
}

/// Element backing for [`TabStrip`].
pub struct TabStripElement {
    id: ElementId,
    stack: StackElement,
    spacing: f32,
    alignment: VerticalAlignment,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl Element for TabStripElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Pure delegation to the inner stack, which now positions its own
        // children inside this single pass. `cached_child_bounds` forwards to
        // the stack, so no local bounds bookkeeping is needed here.
        Element::layout(&mut self.stack, constraints, ctx)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        Element::render(&self.stack, ctx, size)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        Element::children(&self.stack)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        Element::children_mut(&mut self.stack)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        Element::cached_child_bounds(&self.stack)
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

impl EventHandler for TabStripElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        AnyElement::on_event(&mut self.stack, event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::RectView;
    use crate::component::layout::Spacer;
    use crate::environment::Environment;
    use crate::style::Color;

    #[test]
    fn test_tab_strip_new() {
        let strip = TabStrip::new(vec![]);
        assert_eq!(strip.spacing, 0.0);
    }

    #[test]
    fn test_tab_strip_spacing() {
        let strip = TabStrip::new(vec![]).spacing(8.0);
        assert_eq!(strip.spacing, 8.0);
    }

    #[test]
    fn test_tab_strip_build_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let strip = TabStrip::new(vec![]);
        let element = strip.build(&mut ctx);

        assert!(element.stack.children.is_empty());
    }

    #[test]
    fn test_tab_strip_build_with_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let strip = TabStrip::new(vec![
            Box::new(RectView::new().fill(Color::RED).size(50.0, 30.0)),
            Box::new(Spacer::default()),
            Box::new(RectView::new().fill(Color::BLUE).size(50.0, 30.0)),
        ]);

        let element = strip.build(&mut ctx);
        assert_eq!(element.stack.children.len(), 3);
    }

    #[test]
    fn test_tab_strip_layout_with_spacer() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let strip = TabStrip::new(vec![
            Box::new(RectView::new().fill(Color::RED).size(50.0, 30.0)),
            Box::new(Spacer::default()),
            Box::new(RectView::new().fill(Color::BLUE).size(50.0, 30.0)),
        ]);

        let mut element = strip.build(&mut build_ctx);

        // Layout with constrained width. layout-v2: single-pass layout
        // positions children, so we read cached_child_bounds afterward
        // instead of a separate layout_children pass.
        let size = Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(300.0, 40.0)),
            &mut layout_ctx,
        );

        // Should use full width
        assert_eq!(size.width, 300.0);

        // Check child positions
        let child_bounds = Element::cached_child_bounds(&element);
        assert_eq!(child_bounds.len(), 3);

        // First child at left edge
        assert_eq!(child_bounds[0].origin.x, 0.0);
        assert_eq!(child_bounds[0].width(), 50.0);

        // Last child should be at right edge (300 - 50 = 250)
        assert_eq!(child_bounds[2].origin.x, 250.0);
        assert_eq!(child_bounds[2].width(), 50.0);

        // Spacer fills the middle (200 pixels)
        assert_eq!(child_bounds[1].origin.x, 50.0);
        assert_eq!(child_bounds[1].width(), 200.0);
    }

    #[test]
    fn test_tab_strip_height_from_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let strip = TabStrip::new(vec![
            Box::new(RectView::new().fill(Color::RED).size(50.0, 20.0)),
            Box::new(RectView::new().fill(Color::BLUE).size(50.0, 40.0)), // Taller
            Box::new(RectView::new().fill(Color::GREEN).size(50.0, 30.0)),
        ]);

        let mut element = strip.build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );

        // Height should be max of children
        assert_eq!(size.height, 40.0);
    }

    #[test]
    fn test_tab_strip_rebuild_same_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let strip1 = TabStrip::new(vec![Box::new(
            RectView::new().fill(Color::RED).size(50.0, 30.0),
        )]);

        let mut element = strip1.build(&mut ctx);
        assert_eq!(element.stack.children.len(), 1);

        let strip2 = TabStrip::new(vec![Box::new(
            RectView::new().fill(Color::BLUE).size(60.0, 40.0),
        )]);

        // RectElement doesn't have dirty tracking (dirty_flags_mut returns None),
        // so it's always rebuilt. The rebuild detects the change (RED -> BLUE, 50x30 -> 60x40).
        let changed = strip2.rebuild(&mut element, &mut ctx);
        // Child was rebuilt and data changed
        assert!(changed);
        assert_eq!(element.stack.children.len(), 1);
    }

    #[test]
    fn test_tab_strip_rebuild_different_count() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let strip1 = TabStrip::new(vec![Box::new(
            RectView::new().fill(Color::RED).size(50.0, 30.0),
        )]);

        let mut element = strip1.build(&mut ctx);
        assert_eq!(element.stack.children.len(), 1);

        let strip2 = TabStrip::new(vec![
            Box::new(RectView::new().fill(Color::RED).size(50.0, 30.0)),
            Box::new(RectView::new().fill(Color::BLUE).size(50.0, 30.0)),
        ]);

        let changed = strip2.rebuild(&mut element, &mut ctx);
        assert!(changed);
        assert_eq!(element.stack.children.len(), 2);
    }
}
