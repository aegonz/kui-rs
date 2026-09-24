//! `.content_shape(shape)` modifier — restricts the wrapped subtree's
//! hit-testing region without touching its visual paint.
//!
//! Mirrors the hit-test half of SwiftUI's `.contentShape(_:)`. Visual rendering
//! and layout stay untouched; pointer events outside the shape return
//! [`EventOutcome::ignored`] so the parent keeps walking siblings as if the
//! wrapper weren't there. Inside the shape, events are forwarded as usual.
//!
//! # Why this lives at the wrapper boundary
//!
//! KUI's framework currently hit-tests a rect from the spatial index and then
//! dispatches events through the element tree. A path-precise hit test trait is
//! a Phase 6 concern (stencil/path clipping). Until that exists,
//! `.content_shape` behaves as: the wrapper claims clicks inside its declared
//! shape and explicitly ignores clicks outside it. This handles the realistic
//! cases — a pill-shaped chip whose corners shouldn't catch clicks, a button
//! with a custom safe touch zone — without designing a full hit-test trait.
//!
//! The gate acts on both production channels (audit C-011): the wrapper's
//! `on_capture` stops three-phase delivery into the subtree for presses and
//! hover-enters outside the shape, and the gesture dispatch loop consults
//! [`Element::blocks_input_delivery`] before delivering initiating gestures
//! along the hit path. Composition order matters under the rect model:
//! apply `.content_shape` OUTSIDE the interactive wrapper it should gate
//! (`view.on_tap(h).content_shape(s)`, or `Button::..().content_shape(s)`).
//! With the shape INSIDE (`view.content_shape(s).on_tap(h)`) the outer
//! `Clickable` claims its own full rect — SwiftUI-style hit-region
//! composition needs the Phase 6 hit-test trait. Likewise, clicks outside
//! the shape do not yet fall through to content spatially BEHIND the
//! wrapper (the rect R-tree has no shape-aware re-query).
//!
//! # Non-pointer events
//!
//! Keyboard, focus, and accessibility events flow through unchanged. The shape
//! gates pointer-class events only (mouse button, scroll, hover-style).

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, EdgeInsets, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Geometric shape used by [`ContentShape`] to filter pointer events.
///
/// Coordinates are in the wrapper's local space (origin at the wrapper's
/// top-left, units in pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HitShape {
    /// A rectangle in local coordinates. Use this when the hit region is a
    /// fixed sub-region of the wrapper, e.g. a 40 pt-wide drag handle on the
    /// left edge of a wider row.
    Rect(Rect),
    /// Insets applied to the wrapper's full bounds. Use this when the hit
    /// region is the wrapper minus some symmetric or asymmetric padding (e.g.
    /// a chip whose corners shouldn't catch clicks).
    Inset(EdgeInsets),
    /// An ellipse inscribed in the wrapper's bounds. Use this for circular
    /// avatar bubbles and pill shapes whose bounding rect would otherwise
    /// capture corner clicks.
    Ellipse,
}

impl HitShape {
    /// Returns `true` if `local_pos` lies inside the shape evaluated against a
    /// wrapper of `size` (origin at 0,0).
    pub fn contains(self, local_pos: Point, size: Size) -> bool {
        match self {
            Self::Rect(rect) => rect.contains(local_pos),
            Self::Inset(insets) => {
                let inner = Rect::from_xywh(
                    insets.left,
                    insets.top,
                    (size.width - insets.left - insets.right).max(0.0),
                    (size.height - insets.top - insets.bottom).max(0.0),
                );
                inner.contains(local_pos)
            }
            Self::Ellipse => {
                if size.width <= 0.0 || size.height <= 0.0 {
                    return false;
                }
                let cx = size.width * 0.5;
                let cy = size.height * 0.5;
                let dx = (local_pos.x - cx) / cx;
                let dy = (local_pos.y - cy) / cy;
                dx * dx + dy * dy <= 1.0
            }
        }
    }
}

/// View wrapper that overrides the wrapped subtree's hit-testing region.
///
/// See module docs for the full semantics.
#[derive(Debug, Clone)]
pub struct ContentShape<V> {
    content: V,
    shape: HitShape,
}

impl<V: View> ContentShape<V> {
    /// Wrap `content`, restricting pointer hit testing to `shape`.
    #[inline]
    pub const fn new(content: V, shape: HitShape) -> Self {
        Self { content, shape }
    }
}

impl<V: View> View for ContentShape<V> {
    type Element = ContentShapeElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ContentShapeElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            shape: self.shape,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through (type switch
    /// replaces the element — structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let shape_changed = element.shape != self.shape;
        element.shape = self.shape;
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.content,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if shape_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }
}

/// Element backing [`ContentShape`].
pub struct ContentShapeElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    shape: HitShape,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl ContentShapeElement {
    /// The configured hit shape.
    #[inline]
    pub const fn shape(&self) -> HitShape {
        self.shape
    }
}

fn is_pointer_class(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::MouseButton { .. }
            | InputEvent::MouseMoved { .. }
            | InputEvent::MouseLeft { .. }
            | InputEvent::PointerCaptureLost { .. }
    )
}

fn pointer_event_local_pos(event: &InputEvent, bounds: Rect) -> Option<Point> {
    match event {
        InputEvent::MouseMoved { x, y, .. }
        | InputEvent::MouseButton { x, y, .. }
        | InputEvent::PointerEntered { x, y, .. } => {
            Some(Point::new(*x - bounds.origin.x, *y - bounds.origin.y))
        }
        _ => None,
    }
}

impl Element for ContentShapeElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: `.content_shape` only filters hit testing, so
        // layout is a pure passthrough. Child is laid out under the same
        // constraints (the owner caches it) and positioned at the local origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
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
        std::slice::from_ref(&self.child_bounds)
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

    /// Gesture-channel gate (audit C-011): initiating gestures whose
    /// position falls outside the declared shape must not activate
    /// handlers INSIDE the wrapped subtree. Position-aware, unlike the
    /// boolean gating wrappers.
    fn blocks_input_delivery(&self, local_pos: Point, size: Size) -> bool {
        !self.shape.contains(local_pos, size)
    }
}

impl Lifecycle for ContentShapeElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ContentShapeElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if !is_pointer_class(event) {
            return self.child.on_event(event, ctx, bounds);
        }
        // Forward MouseLeft / MouseMoved / PointerCaptureLost so the child can
        // clear hover/capture state cleanly even when the cursor exits the
        // shape from a previously-hovered point.
        if matches!(
            event,
            InputEvent::MouseMoved { .. }
                | InputEvent::MouseLeft { .. }
                | InputEvent::PointerCaptureLost { .. }
        ) {
            return self.child.on_event(event, ctx, bounds);
        }

        if let Some(local) = pointer_event_local_pos(event, bounds) {
            if self.shape.contains(local, bounds.size) {
                return self.child.on_event(event, ctx, bounds);
            }
            return EventOutcome::ignored();
        }
        self.child.on_event(event, ctx, bounds)
    }

    /// Capture-phase gate (audit C-011): production three-phase
    /// dispatch targets the deepest hit-test leaf inside the wrapped
    /// subtree, so the shape filter must run here for events targeting
    /// descendants. Blocks presses and synthesized hover-enters outside
    /// the shape; `MouseMoved` / `MouseLeft` / capture-lost keep
    /// flowing so descendants clear stale hover state (same exemptions
    /// as the target-phase `on_event`).
    fn on_capture(
        &mut self,
        event: &InputEvent,
        _ctx: &EventContext,
        bounds: Rect,
    ) -> EventOutcome {
        let gated = matches!(
            event,
            InputEvent::MouseButton { .. } | InputEvent::PointerEntered { .. }
        );
        if gated
            && let Some(local) = pointer_event_local_pos(event, bounds)
            && !self.shape.contains(local, bounds.size)
        {
            return EventOutcome::stop();
        }
        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;
    use crate::input::{Modifiers, MouseButton};
    use crate::layout::LayoutOwner;

    fn click_at(x: f32, y: f32) -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            modifiers: Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }
    }

    #[test]
    fn rect_shape_contains_point_inside() {
        let shape = HitShape::Rect(Rect::from_xywh(10.0, 10.0, 50.0, 50.0));
        assert!(shape.contains(Point::new(20.0, 20.0), Size::new(100.0, 100.0)));
        assert!(!shape.contains(Point::new(5.0, 5.0), Size::new(100.0, 100.0)));
    }

    #[test]
    fn inset_shape_shrinks_bounds() {
        let shape = HitShape::Inset(EdgeInsets::all(10.0));
        let size = Size::new(100.0, 100.0);
        assert!(shape.contains(Point::new(50.0, 50.0), size));
        assert!(!shape.contains(Point::new(5.0, 5.0), size));
        assert!(!shape.contains(Point::new(95.0, 95.0), size));
        assert!(shape.contains(Point::new(15.0, 15.0), size));
    }

    #[test]
    fn ellipse_shape_excludes_corners() {
        let shape = HitShape::Ellipse;
        let size = Size::new(100.0, 100.0);
        // Center is inside.
        assert!(shape.contains(Point::new(50.0, 50.0), size));
        // Corners (0,0), (100,0), (0,100), (100,100) are outside the inscribed
        // ellipse for a square of equal width and height.
        assert!(!shape.contains(Point::new(0.0, 0.0), size));
        assert!(!shape.contains(Point::new(100.0, 100.0), size));
        // A point on the horizontal boundary is just inside (within tolerance).
        assert!(shape.contains(Point::new(99.9, 50.0), size));
    }

    #[test]
    fn ellipse_with_zero_size_is_empty() {
        let shape = HitShape::Ellipse;
        assert!(!shape.contains(Point::ZERO, Size::ZERO));
    }

    /// A child element that always claims pointer events as handled, so the
    /// wrapper's gating behavior is observable.
    struct EagerChild;

    struct EagerChildElement {
        id: ElementId,
    }

    impl View for EagerChild {
        type Element = EagerChildElement;
        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            EagerChildElement {
                id: ElementId::new(),
            }
        }
        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for EagerChildElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::new(100.0, 100.0)
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }
    impl EventHandler for EagerChildElement {
        fn on_event(
            &mut self,
            _event: &InputEvent,
            _ctx: &EventContext,
            _bounds: Rect,
        ) -> EventOutcome {
            EventOutcome::handled()
        }
    }

    #[test]
    fn click_inside_shape_reaches_child() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element =
            ContentShape::new(EagerChild, HitShape::Inset(EdgeInsets::all(10.0))).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        // (50, 50) is well inside the inset region.
        assert!(
            crate::component::AnyElement::on_event(
                &mut element,
                &click_at(50.0, 50.0),
                &EventContext::test_default(),
                bounds
            )
            .is_handled()
        );
    }

    #[test]
    fn click_outside_shape_swallows_to_ignored() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element =
            ContentShape::new(EagerChild, HitShape::Inset(EdgeInsets::all(10.0))).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        // (5, 5) is in the wrapper bounds but outside the 10 pt inset.
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &click_at(5.0, 5.0),
            &EventContext::test_default(),
            bounds,
        );
        assert!(
            outcome.is_ignored(),
            "outside-shape click must not reach child"
        );
    }

    #[test]
    fn keyboard_event_passes_through_regardless_of_shape() {
        use crate::input::{Key, KeyboardEvent, PhysicalKey};
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element =
            ContentShape::new(EagerChild, HitShape::Inset(EdgeInsets::all(40.0))).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let event = InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Character('a'),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: Some("a".to_string()),
            },
            timestamp: EventTimestamp::now(),
        };
        // Keyboard is not a pointer-class event — child handles it regardless.
        assert!(
            crate::component::AnyElement::on_event(
                &mut element,
                &event,
                &EventContext::test_default(),
                bounds
            )
            .is_handled()
        );
    }

    #[test]
    fn rebuild_with_changed_shape_observes_new_filter() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element =
            ContentShape::new(EagerChild, HitShape::Inset(EdgeInsets::all(10.0))).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        // Initial: 5,5 is outside the inset shape.
        assert!(
            crate::component::AnyElement::on_event(
                &mut element,
                &click_at(5.0, 5.0),
                &EventContext::test_default(),
                bounds
            )
            .is_ignored()
        );

        // Update to a larger Rect-shape that includes (5,5).
        let updated = ContentShape::new(
            EagerChild,
            HitShape::Rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0)),
        );
        let _ = updated.rebuild(&mut element, &mut ctx);
        assert!(
            crate::component::AnyElement::on_event(
                &mut element,
                &click_at(5.0, 5.0),
                &EventContext::test_default(),
                bounds
            )
            .is_handled()
        );
    }

    #[test]
    fn shape_does_not_affect_layout_size() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let view = ContentShape::new(EagerChild, HitShape::Inset(EdgeInsets::all(40.0)));
        let mut element = view.build(&mut build_ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        // Child reports 100x100 regardless of shape.
        assert_eq!(size, Size::new(100.0, 100.0));
    }

    #[test]
    fn empty_view_through_content_shape_builds_cleanly() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = ContentShape::new(Empty, HitShape::Ellipse).build(&mut ctx);
        assert_eq!(element.shape(), HitShape::Ellipse);
    }
}
