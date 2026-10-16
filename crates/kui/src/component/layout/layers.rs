//! Layering modifiers for composing views.
//!
//! This module provides [`Background`] and [`Overlay`] which layer views
//! on top of each other, similar to SwiftUI's `.background()` and `.overlay()`.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{Alignment, Axis, BoxConstraints, Flexibility, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A view that places a background behind its content.
///
/// The background fills the full bounds, while the content is aligned within those bounds.
/// This allows creating full-width colored bars with centered text, for example.
///
/// # Example
///
/// ```ignore
/// TextView::new("Hello")
///     .background(RectView::new().fill(Color::BLUE))
///     .fill_width()  // Background fills width, text centered
/// ```
#[derive(Debug, Clone)]
pub struct Background<Content, Back> {
    content: Content,
    background: Back,
    /// Alignment of content within the background bounds.
    alignment: Alignment,
}

impl<Content: View, Back: View> Background<Content, Back> {
    /// Create a new background wrapper.
    #[inline]
    pub fn new(content: Content, background: Back) -> Self {
        Self {
            content,
            background,
            alignment: Alignment::CENTER,
        }
    }

    /// Set the alignment of the content within the background bounds.
    ///
    /// Default is CENTER, which centers the content both horizontally and vertically.
    ///
    /// Accepts any type that can be converted to Alignment, including:
    /// - `Alignment` constants (e.g., `Alignment::LEADING`)
    /// - `HorizontalAlignment` (uses center vertical)
    /// - `VerticalAlignment` (uses center horizontal)
    /// - `Align2` for backwards compatibility
    #[inline]
    pub fn alignment(mut self, alignment: impl Into<Alignment>) -> Self {
        self.alignment = alignment.into();
        self
    }
}

impl<Content: View, Back: View> View for Background<Content, Back> {
    type Element = BackgroundElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        BackgroundElement {
            id: ElementId::new(),
            children: vec![
                self.background.build_any(ctx), // index 0: background
                self.content.build_any(ctx),    // index 1: content (on top)
            ],
            alignment: self.alignment,
            content_size: Size::ZERO,
            child_bounds: vec![Rect::ZERO, Rect::ZERO],
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; child outcomes merge through (slot replacement on
    /// type switch is structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let alignment_changed = element.alignment != self.alignment;
        element.alignment = self.alignment;

        let mut outcome = if alignment_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };

        // Rebuild background (index 0), merging the slot's outcome.
        let (bg_outcome, bg_matched) = Reconciler::reconcile_any_with_outcome(
            &self.background,
            element.children[0].as_mut(),
            ctx,
        );
        if bg_matched {
            outcome = outcome.merge(bg_outcome);
        } else {
            let old = std::mem::replace(
                &mut element.children[0],
                Reconciler::build_settled(&self.background, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            outcome = RebuildOutcome::StructureChanged;
        }

        // Rebuild content (index 1), merging the slot's outcome.
        let (content_outcome, content_matched) = Reconciler::reconcile_any_with_outcome(
            &self.content,
            element.children[1].as_mut(),
            ctx,
        );
        if content_matched {
            outcome = outcome.merge(content_outcome);
        } else {
            let old = std::mem::replace(
                &mut element.children[1],
                Reconciler::build_settled(&self.content, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[1],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            outcome = RebuildOutcome::StructureChanged;
        }

        // Invalidate layout cache if anything changed
        if outcome.any_change() {
            element.invalidate_layout();
        }

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`Background`].
///
/// Children order: [background, content] - content is on top (index 1).
pub struct BackgroundElement {
    id: ElementId,
    /// Children: [background, content]
    children: Vec<ElementNode>,
    alignment: Alignment,
    content_size: Size,
    /// Child bounds: [background_bounds, content_bounds] - stored in local coordinates
    child_bounds: Vec<Rect>,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl BackgroundElement {
    /// Invalidate layout cache, forcing recomputation on next layout pass.
    #[inline]
    pub fn invalidate_layout(&mut self) {
        self.dirty.mark_layout();
    }
}

impl Element for BackgroundElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: the content (index 1) determines the size; the
        // background (index 0) is then sized tightly to the content. Child
        // positions (folded in from the old `layout_children`) are recorded in
        // `child_bounds` in LOCAL coordinates. The owner now provides the
        // per-node layout cache, so this element keeps no self-cache of its own.
        self.content_size = ctx.layout_child(&mut self.children[1], constraints, true);

        // Background (index 0) is offered the content's size, tight.
        let bg_constraints = BoxConstraints::tight(self.content_size);
        let _bg_size = ctx.layout_child(&mut self.children[0], bg_constraints, true);

        // Arrange: background fills the local bounds; content is aligned within.
        let local_bounds = Rect::new(Point::ZERO, self.content_size);
        self.child_bounds[0] = local_bounds;
        self.child_bounds[1] = self.alignment.align_rect(self.content_size, local_bounds);

        self.dirty.needs_layout = false;

        constraints.constrain(self.content_size)
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        use crate::layout::Transform2D;
        // Render background first (behind) with transform
        ctx.push_transform(Transform2D::from_translation(self.child_bounds[0].origin));
        self.children[0].render_culled(ctx, self.child_bounds[0].size);
        ctx.pop_transform();
        self.retained.render(ctx);
        // Render content on top with transform
        ctx.push_transform(Transform2D::from_translation(self.child_bounds[1].origin));
        self.children[1].render_culled(ctx, self.child_bounds[1].size);
        ctx.pop_transform();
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
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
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

    fn wants_fill(&self, axis: Axis) -> bool {
        // children = [background, content]; only the content carries
        // user-facing fill intent — the background tracks content size.
        self.children.get(1).is_some_and(|c| c.wants_fill(axis))
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        // children = [background, content]; the wrapper is sized by the
        // content, so the ceiling property is the content's.
        self.children.get(1).is_some_and(|c| c.ceilings_axis(axis))
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

/// A view that places an overlay on top of its content.
///
/// The overlay is sized to match the content and rendered on top of it.
///
/// # Example
///
/// ```ignore
/// RectView::new()
///     .fill(Color::BLUE)
///     .size(100.0, 100.0)
///     .overlay(TextView::new("Label"))
/// ```
#[derive(Debug, Clone)]
pub struct Overlay<Content, Over> {
    content: Content,
    overlay: Over,
    alignment: Alignment,
}

impl<Content: View, Over: View> Overlay<Content, Over> {
    /// Create a new overlay wrapper.
    #[inline]
    pub fn new(content: Content, overlay: Over) -> Self {
        Self {
            content,
            overlay,
            alignment: Alignment::CENTER,
        }
    }

    /// Set the alignment of the overlay within the content bounds.
    ///
    /// Accepts any type that can be converted to Alignment, including:
    /// - `Alignment` constants (e.g., `Alignment::TOP_TRAILING`)
    /// - `HorizontalAlignment` (uses center vertical)
    /// - `VerticalAlignment` (uses center horizontal)
    /// - `Align2` for backwards compatibility
    #[inline]
    pub fn alignment(mut self, alignment: impl Into<Alignment>) -> Self {
        self.alignment = alignment.into();
        self
    }
}

impl<Content: View, Over: View> View for Overlay<Content, Over> {
    type Element = OverlayElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        OverlayElement {
            id: ElementId::new(),
            children: vec![
                self.content.build_any(ctx), // index 0: content (behind)
                self.overlay.build_any(ctx), // index 1: overlay (on top)
            ],
            alignment: self.alignment,
            content_size: Size::ZERO,
            overlay_size: Size::ZERO,
            child_bounds: vec![Rect::ZERO, Rect::ZERO],
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; child outcomes merge through (slot replacement on
    /// type switch is structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let alignment_changed = element.alignment != self.alignment;
        element.alignment = self.alignment;

        let mut outcome = if alignment_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };

        // Rebuild content (index 0), merging the slot's outcome.
        let (content_outcome, content_matched) = Reconciler::reconcile_any_with_outcome(
            &self.content,
            element.children[0].as_mut(),
            ctx,
        );
        if content_matched {
            outcome = outcome.merge(content_outcome);
        } else {
            let old = std::mem::replace(
                &mut element.children[0],
                Reconciler::build_settled(&self.content, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            outcome = RebuildOutcome::StructureChanged;
        }

        // Rebuild overlay (index 1), merging the slot's outcome.
        let (overlay_outcome, overlay_matched) = Reconciler::reconcile_any_with_outcome(
            &self.overlay,
            element.children[1].as_mut(),
            ctx,
        );
        if overlay_matched {
            outcome = outcome.merge(overlay_outcome);
        } else {
            let old = std::mem::replace(
                &mut element.children[1],
                Reconciler::build_settled(&self.overlay, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[1],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            outcome = RebuildOutcome::StructureChanged;
        }

        // Invalidate layout cache if anything changed
        if outcome.any_change() {
            element.invalidate_layout();
        }

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`Overlay`].
///
/// Children order: [content, overlay] - overlay is on top (index 1).
pub struct OverlayElement {
    id: ElementId,
    /// Children: [content, overlay]
    children: Vec<ElementNode>,
    alignment: Alignment,
    content_size: Size,
    overlay_size: Size,
    /// Child bounds: [content_bounds, overlay_bounds] - stored in local coordinates
    child_bounds: Vec<Rect>,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl OverlayElement {
    /// Invalidate layout cache, forcing recomputation on next layout pass.
    #[inline]
    pub fn invalidate_layout(&mut self) {
        self.dirty.mark_layout();
    }
}

impl Element for OverlayElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: the content (index 0) determines the size; the overlay
        // (index 1) is offered the content's size as a loose max. Child
        // positions (folded in from the old `layout_children`) are recorded in
        // `child_bounds` in LOCAL coordinates. The owner now provides the
        // per-node layout cache, so this element keeps no self-cache of its own.
        self.content_size = ctx.layout_child(&mut self.children[0], constraints, true);

        // Overlay (index 1) is offered the content's size as max (loose).
        let overlay_constraints = BoxConstraints::loose(self.content_size);
        self.overlay_size = ctx.layout_child(&mut self.children[1], overlay_constraints, true);

        // Arrange: content fills the local bounds; overlay is aligned within.
        let local_bounds = Rect::new(Point::ZERO, self.content_size);
        self.child_bounds[0] = local_bounds;
        self.child_bounds[1] = self.alignment.align_rect(self.overlay_size, local_bounds);

        self.dirty.needs_layout = false;

        constraints.constrain(self.content_size)
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        use crate::layout::Transform2D;
        // Render content first (behind) with transform
        ctx.push_transform(Transform2D::from_translation(self.child_bounds[0].origin));
        self.children[0].render_culled(ctx, self.child_bounds[0].size);
        ctx.pop_transform();
        self.retained.render(ctx);
        // Render overlay on top with transform
        ctx.push_transform(Transform2D::from_translation(self.child_bounds[1].origin));
        self.children[1].render_culled(ctx, self.child_bounds[1].size);
        ctx.pop_transform();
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
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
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

    fn flexibility(&self) -> Flexibility {
        // Overlay reports its content's flexibility — the overlay layer is
        // size-constrained to the content, so the wrapper should not flatten
        // an `.fill()` content into a Fixed slot when measured by parents
        // like VStack that branch on flexibility for proposal distribution.
        self.children[0].flexibility()
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        // children = [content, overlay]; the overlay is sized to follow
        // content, so the user-facing fill intent lives on the content.
        self.children.first().is_some_and(|c| c.wants_fill(axis))
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        // children = [content, overlay]; the wrapper is sized by the content,
        // so the ceiling property lives on the content.
        self.children.first().is_some_and(|c| c.ceilings_axis(axis))
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Lifecycle for BackgroundElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        let pruned = self.retained.prune_completed(ctx);
        if pruned {
            self.invalidate_layout();
        }
        pruned
    }
}

impl Lifecycle for OverlayElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        let pruned = self.retained.prune_completed(ctx);
        if pruned {
            self.invalidate_layout();
        }
        pruned
    }
}

impl EventHandler for BackgroundElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        // Convert screen coordinates to local for hit testing
        let (in_content, absolute_content_bounds, absolute_bg_bounds) = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                let in_content = self.child_bounds[1].contains(local_pos);
                // Compute absolute bounds for children
                let absolute_content = Rect::new(
                    Point::new(
                        bounds.origin.x + self.child_bounds[1].origin.x,
                        bounds.origin.y + self.child_bounds[1].origin.y,
                    ),
                    self.child_bounds[1].size,
                );
                (in_content, absolute_content, bounds)
            }
            _ => {
                // For non-positional events, compute absolute bounds
                let absolute_content = Rect::new(
                    Point::new(
                        bounds.origin.x + self.child_bounds[1].origin.x,
                        bounds.origin.y + self.child_bounds[1].origin.y,
                    ),
                    self.child_bounds[1].size,
                );
                (true, absolute_content, bounds)
            }
        };

        // MouseMoved is broadcast: both children need the event to correctly
        // update hover state (including clearing hover when pointer exits).
        if is_mouse_moved {
            let content_result = self.children[1].on_event(event, ctx, absolute_content_bounds);
            let background_result = self.children[0].on_event(event, ctx, absolute_bg_bounds);
            return content_result.or(background_result);
        }

        // Content (index 1) gets events first if in bounds (it's on top)
        if in_content {
            let result = self.children[1].on_event(event, ctx, absolute_content_bounds);
            if result.is_handled() {
                return result;
            }
        }

        // Then background (index 0)
        self.children[0].on_event(event, ctx, absolute_bg_bounds)
    }
}

impl EventHandler for OverlayElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        // Convert screen coordinates to local for hit testing
        let (in_overlay, absolute_overlay_bounds, absolute_content_bounds) = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                let in_overlay = self.child_bounds[1].contains(local_pos);
                // Compute absolute bounds for children
                let absolute_overlay = Rect::new(
                    Point::new(
                        bounds.origin.x + self.child_bounds[1].origin.x,
                        bounds.origin.y + self.child_bounds[1].origin.y,
                    ),
                    self.child_bounds[1].size,
                );
                (in_overlay, absolute_overlay, bounds)
            }
            _ => {
                // For non-positional events, compute absolute bounds
                let absolute_overlay = Rect::new(
                    Point::new(
                        bounds.origin.x + self.child_bounds[1].origin.x,
                        bounds.origin.y + self.child_bounds[1].origin.y,
                    ),
                    self.child_bounds[1].size,
                );
                (true, absolute_overlay, bounds)
            }
        };

        // MouseMoved is broadcast: both children need the event to correctly
        // update hover state (including clearing hover when pointer exits).
        if is_mouse_moved {
            let overlay_result = self.children[1].on_event(event, ctx, absolute_overlay_bounds);
            let content_result = self.children[0].on_event(event, ctx, absolute_content_bounds);
            return overlay_result.or(content_result);
        }

        // Overlay (index 1) gets events first if in bounds (it's on top)
        if in_overlay {
            let result = self.children[1].on_event(event, ctx, absolute_overlay_bounds);
            if result.is_handled() {
                return result;
            }
        }

        // Then content (index 0)
        self.children[0].on_event(event, ctx, absolute_content_bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;
    use crate::component::primitives::{Empty, RectView, TextView};
    use crate::composites::ButtonElement;
    use crate::composites::{Button, ButtonShape};
    use crate::environment::{ControlSize, Environment};
    use crate::style::Color;

    #[test]
    fn test_background_new() {
        let bg = Background::new(Empty, Empty);
        assert_eq!(bg.alignment, Alignment::CENTER);
    }

    #[test]
    fn test_background_alignment() {
        let bg = Background::new(Empty, Empty).alignment(Alignment::TOP_LEADING);
        assert_eq!(bg.alignment, Alignment::TOP_LEADING);
    }

    #[test]
    fn test_background_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = Background::new(
            RectView::new().size(100.0, 50.0),
            RectView::new().fill(Color::BLUE),
        );
        let _element = view.build(&mut ctx);
    }

    #[test]
    fn test_background_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Background::new(
            RectView::new().size(100.0, 50.0),
            RectView::new().fill(Color::BLUE),
        );
        let mut element = view.build(&mut build_ctx);

        // Size should match content
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 50.0);
    }

    #[test]
    fn test_background_render_order() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Background::new(
            RectView::new().size(100.0, 50.0).fill(Color::RED),
            RectView::new().fill(Color::BLUE),
        );
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned both children.

        let mut render_ctx = RenderContext::new();
        Element::render(&element, &mut render_ctx, size);

        // Should have 2 primitives (background rect + content rect)
        assert_eq!(render_ctx.len(), 2);
    }

    #[test]
    fn test_overlay_new() {
        let overlay = Overlay::new(Empty, Empty);
        assert_eq!(overlay.alignment, Alignment::CENTER);
    }

    #[test]
    fn test_overlay_alignment() {
        let overlay = Overlay::new(Empty, Empty).alignment(Alignment::BOTTOM_TRAILING);
        assert_eq!(overlay.alignment, Alignment::BOTTOM_TRAILING);
    }

    #[test]
    fn test_overlay_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = Overlay::new(
            RectView::new().fill(Color::BLUE).size(100.0, 100.0),
            TextView::new("Label"),
        );
        let _element = view.build(&mut ctx);
    }

    #[test]
    fn test_overlay_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Overlay::new(RectView::new().size(100.0, 50.0), TextView::new("Hi"));
        let mut element = view.build(&mut build_ctx);

        // Size should match content, not overlay
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        assert_eq!(size.width, 100.0);
        assert_eq!(size.height, 50.0);
    }

    #[test]
    fn overlay_flexibility_propagates_from_content_child() {
        use crate::component::layout::Frame;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // A fill-frame content => Frame reports Expandable; Overlay should
        // surface that so VStack/HStack ancestors don't measure it as Fixed.
        let view = Overlay::new(Frame::new(RectView::new()).fill(), TextView::new("topbar"));
        let element = view.build(&mut ctx);
        assert_eq!(Element::flexibility(&element), Flexibility::Expandable);

        // Fixed-size content => Fixed.
        let view = Overlay::new(RectView::new().size(100.0, 50.0), TextView::new("topbar"));
        let element = view.build(&mut ctx);
        assert_eq!(Element::flexibility(&element), Flexibility::Fixed);
    }

    #[test]
    fn test_overlay_render_order() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Overlay::new(
            RectView::new().size(100.0, 50.0).fill(Color::BLUE),
            RectView::new().size(20.0, 20.0).fill(Color::RED),
        );
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned both children.

        let mut render_ctx = RenderContext::new();
        Element::render(&element, &mut render_ctx, size);

        // Should have 2 primitives (content rect + overlay rect)
        assert_eq!(render_ctx.len(), 2);
    }

    #[test]
    fn test_overlay_alignment_positioning() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Overlay::new(
            RectView::new().size(100.0, 100.0),
            RectView::new().size(20.0, 20.0),
        )
        .alignment(Alignment::TOP_TRAILING);

        let mut element = view.build(&mut build_ctx);

        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned the overlay
        // relative to the content size (100×100) using the alignment.

        // Overlay should be at top-right (index 1 in child_bounds)
        assert_eq!(element.child_bounds[1].origin.x, 80.0); // 100 - 20
        assert_eq!(element.child_bounds[1].origin.y, 0.0);
    }

    #[test]
    fn test_background_mouse_move_outside_clears_content_hover() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Background::new(
            Button::text("Hover")
                .control_size(ControlSize::Small)
                .shape(ButtonShape::Capsule),
            RectView::new().fill(Color::BLUE),
        );
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        // layout-v2: single-pass `layout` already positioned both children.

        let content_bounds = element.child_bounds[1];
        let inside_x = content_bounds.origin.x + content_bounds.size.width * 0.5;
        let inside_y = content_bounds.origin.y + content_bounds.size.height * 0.5;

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
            let button = element.children[1]
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected background content button");
            assert!(button.is_hovered());
        }

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: size.width + 20.0,
                y: size.height + 20.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        {
            let button = element.children[1]
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected background content button");
            assert!(!button.is_hovered());
        }
    }

    #[test]
    fn test_overlay_mouse_move_outside_clears_overlay_child_hover() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Overlay::new(
            RectView::new().size(120.0, 80.0),
            Button::text("Close")
                .control_size(ControlSize::Small)
                .shape(ButtonShape::Capsule),
        )
        .alignment(Alignment::TOP_TRAILING);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        // layout-v2: single-pass `layout` already positioned both children.

        let overlay_bounds = element.child_bounds[1];
        let inside_x = overlay_bounds.origin.x + overlay_bounds.size.width * 0.5;
        let inside_y = overlay_bounds.origin.y + overlay_bounds.size.height * 0.5;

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
            let overlay_button = element.children[1]
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected overlay child to be a button");
            assert!(overlay_button.is_hovered());
        }

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: 1.0,
                y: size.height - 1.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        {
            let overlay_button = element.children[1]
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected overlay child to be a button");
            assert!(!overlay_button.is_hovered());
        }
    }
}
