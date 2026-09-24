//! `ScrollBoundaryElement` — a transparent single-child wrapper that is
//! **opaque to scroll**.
//!
//! Layout and render are a pure pass-through to the single child: the
//! boundary measures to exactly the child's size and forwards every
//! framework concern (children, cached bounds, dirty flags) straight
//! down — modeled on [`OverlayStackElement`](super::OverlayStackElement),
//! the canonical transparent single-child wrapper in this crate. It is
//! deliberately **not** a semantic boundary, so the spatial-index walk
//! descends *into* the child; a real scroll-view nested inside the
//! wrapped subtree is indexed at its own (higher) z and still wins the
//! scroll query when the cursor is over it.
//!
//! What it adds on top of a plain pass-through is a **scroll backstop**.
//! It opts into pointer signals ([`participates_in_pointer_signals`] →
//! `true`) and declares itself opaque to them
//! ([`occludes_pointer_signals`] → `true`), and its
//! [`EventHandler`] consumes both discrete scroll signals and stateful
//! pan/zoom gestures with [`EventOutcome::handled`]. Because the boundary
//! is an *ancestor* of the wrapped content, the leaf-to-root scroll walk
//! reaches it only when no descendant consumed the scroll — so scroll
//! over a non-blocking popup is absorbed here instead of bleeding through
//! to whatever content sits behind the popup, while a scroll-view *inside*
//! the popup still scrolls normally.
//!
//! This element only builds the boundary; wiring it into the overlay
//! layer is handled separately.
//!
//! [`participates_in_pointer_signals`]: crate::component::Element::participates_in_pointer_signals
//! [`occludes_pointer_signals`]: crate::component::Element::occludes_pointer_signals

use crate::animation::Transaction;
use crate::component::{
    DirtyFlags, Element, ElementNode, EventContext, EventHandler, EventOutcome, InputEvent,
    LayoutCtx, Lifecycle, PointerGestureEvent, PointerSignalEvent,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::render::RenderContext;

/// Transparent single-child wrapper that is opaque to scroll.
///
/// See the module docs for the full contract. In short: a layout/render
/// pass-through to its child that nonetheless acts as a scroll backstop
/// for the subtree it wraps.
pub struct ScrollBoundaryElement {
    id: ElementId,
    child: ElementNode,
    /// Cached LOCAL bounds of the single child from the last layout pass.
    /// Mirrors [`OverlayStackElement`](super::OverlayStackElement): the
    /// child is full-bleed, so this is `Rect::new(Point::ZERO, own_size)`.
    child_bounds: Rect,
    dirty: DirtyFlags,
}

impl ScrollBoundaryElement {
    /// Wrap `child` in a scroll boundary. The boundary takes the child's
    /// size and renders it unchanged; it differs from a bare wrapper only
    /// in that it absorbs scroll that bubbles up past the child.
    pub(crate) fn new(child: ElementNode) -> Self {
        Self {
            id: ElementId::new(),
            child,
            child_bounds: Rect::ZERO,
            dirty: DirtyFlags::default(),
        }
    }

    /// Mutable access to the wrapped content node.
    ///
    /// The overlay layer reconciles a non-blocking overlay's content
    /// *through* the boundary by reconciling this child in place, so the
    /// transparent wrapper survives the declarative re-emit pass instead of
    /// being torn down on every frame (a fresh content view never matches
    /// the boundary's own element type).
    pub(crate) fn child_node_mut(&mut self) -> &mut ElementNode {
        &mut self.child
    }
}

impl Element for ScrollBoundaryElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward our constraints to the child, adopt its
        // size, and record the child's full-bleed LOCAL bounds.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        let own = constraints.constrain(size);
        self.child_bounds = Rect::new(Point::ZERO, own);
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.child.render(ctx, size);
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

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }

    fn occludes_pointer_signals(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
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
}

impl Lifecycle for ScrollBoundaryElement {
    // Removal-transition hooks are dispatched DIRECTLY to the overlay's
    // stored element (this boundary) and are NOT auto-recursed by the
    // `AnyElement` blanket impl. Forward them to the child so a non-blocking
    // popup or tooltip whose content animates its exit plays the fade-out
    // instead of being torn down immediately. See `overlay/PROPAGATION.md`.
    fn begin_removal_transition(
        &mut self,
        transaction: Transaction,
        ctx: &LifecycleContext,
    ) -> bool {
        self.child
            .as_element_mut()
            .begin_removal_transition(transaction, ctx)
    }

    fn removal_transition_complete(&self, ctx: &LifecycleContext) -> bool {
        self.child.as_element().removal_transition_complete(ctx)
    }
}

impl EventHandler for ScrollBoundaryElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        // Backstop: absorb any wheel/trackpad scroll that bubbled up past
        // the wrapped content so it never reaches content behind the popup.
        EventOutcome::handled()
    }

    fn on_pointer_gesture(&mut self, _event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        // Backstop: absorb stateful trackpad pan/zoom that bubbled up past
        // the wrapped content.
        EventOutcome::handled()
    }

    fn on_event(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        // The boundary is transparent to ordinary positional/keyboard
        // events — only scroll signals and pan/zoom gestures are absorbed.
        EventOutcome::ignored()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{AnyElement, AnyView, BuildContext, Empty, EventTimestamp};
    use crate::input::ScrollDelta;

    /// Test-only build context. Mirrors the helper in `stack_view.rs`: a
    /// static `Environment` is enough to plumb `build_any` for the child
    /// node — these tests don't exercise subscriptions.
    fn empty_build_context() -> BuildContext<'static> {
        use crate::environment::Environment;
        static ENV: std::sync::OnceLock<Environment> = std::sync::OnceLock::new();
        let env = ENV.get_or_init(Environment::new);
        BuildContext::new(env)
    }

    fn boundary() -> ScrollBoundaryElement {
        let child = Empty.build_any(&mut empty_build_context());
        ScrollBoundaryElement::new(child)
    }

    #[test]
    fn opts_into_and_occludes_pointer_signals() {
        let element = boundary();
        // Both `Element` and `AnyElement` are in scope here, so the bare
        // method calls are ambiguous — disambiguate through `AnyElement`,
        // which is the trait the framework dispatch path actually uses.
        assert!(
            AnyElement::occludes_pointer_signals(&element),
            "scroll boundary must occlude pointer signals so scroll does not bleed through"
        );
        assert!(
            AnyElement::participates_in_pointer_signals(&element),
            "scroll boundary must participate in pointer signals to act as a backstop"
        );
    }

    #[test]
    fn exposes_single_child_and_is_not_a_semantic_boundary() {
        let element = boundary();
        // Pass-through wrapper: exactly one child, exposed for the index walk.
        assert_eq!(AnyElement::children(&element).len(), 1);
        assert_eq!(AnyElement::cached_child_bounds(&element).len(), 1);
        // NOT a semantic boundary: the spatial-index walk must descend into
        // the child so a nested scroll-view can be indexed and win queries.
        assert!(
            !AnyElement::is_semantic_boundary(&element),
            "scroll boundary must not be a semantic boundary"
        );
    }

    #[test]
    fn absorbs_scroll_signal() {
        let mut element = boundary();
        let outcome = crate::component::AnyElement::on_pointer_signal(
            &mut element,
            &PointerSignalEvent::Scroll {
                delta: ScrollDelta::Pixels { x: 0.0, y: -10.0 },
                x: 5.0,
                y: 5.0,
                timestamp: EventTimestamp::now(),
            },
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        );
        assert!(
            outcome.is_handled(),
            "scroll boundary must handle the scroll signal as a backstop"
        );
    }

    #[test]
    fn absorbs_pan_zoom_gesture() {
        let mut element = boundary();
        let outcome = crate::component::AnyElement::on_pointer_gesture(
            &mut element,
            &PointerGestureEvent::PanZoomUpdate {
                pan_delta: (0.0, -10.0),
                scale_delta: 0.0,
                x: 5.0,
                y: 5.0,
                timestamp: EventTimestamp::now(),
            },
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        );
        assert!(
            outcome.is_handled(),
            "scroll boundary must handle the pan/zoom gesture as a backstop"
        );
    }
}
