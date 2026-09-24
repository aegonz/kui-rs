//! Hoverable wrapper for hover state tracking.
//!
//! # Why hover lives outside the gesture arena
//!
//! Click and press recognition routes through [`crate::gesture::GestureArena`]
//! because both are about *pointer state classification* — "did this stream of
//! mouse events constitute a tap or a drag?" Hover is a different kind of
//! signal: it asks "which element does the pointer currently overlap?", which
//! is fundamentally a hit-test question, not a pointer-state question.
//!
//! The container is already the single source of truth for the answer (it
//! owns the spatial index and the cached hover path). Each frame it diffs the
//! current hover path against the previous one and emits targeted
//! [`InputEvent::PointerEntered`] / [`InputEvent::MouseLeft`] events. This
//! `Hoverable` element simply consumes those — and so do gesture recognizers
//! that want to react to hover (long-press-on-hover, hover-tooltips), since
//! the synthesised events are regular `InputEvent`s and reach the arena along
//! the same path as raw mouse events.
//!
//! Routing hover through the arena would force every recognizer to duplicate
//! the container's spatial-index query for no win in expressivity.

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use std::sync::Arc;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A wrapper that tracks hover state on its child.
///
/// # Example
///
/// ```ignore
/// Hoverable::new(
///     RectView::filled(Color::GRAY).size(100.0, 50.0)
/// )
/// .on_hover_change(|hovered| {
///     if hovered {
///         println!("Mouse entered!");
///     } else {
///         println!("Mouse left!");
///     }
/// })
/// ```
#[derive(Clone)]
pub struct Hoverable<V> {
    /// The wrapped view.
    child: V,
    /// Callback when hover state changes.
    on_hover_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
}

impl<V: View> Hoverable<V> {
    /// Create a new hoverable wrapper.
    #[inline]
    pub fn new(child: V) -> Self {
        Self {
            child,
            on_hover_change: None,
        }
    }

    /// Set the hover change callback.
    ///
    /// The callback receives `true` when the mouse enters and `false` when it leaves.
    #[inline]
    pub fn on_hover_change<F: Fn(bool) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_hover_change = Some(Arc::new(f));
        self
    }
}

impl<V: View> View for Hoverable<V> {
    type Element = HoverableElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        HoverableElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            on_hover_change: self.on_hover_change.clone(),
            hovered: false,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): callback/config rebinds are
    /// not user-visible changes; the child's outcome passes through and
    /// a child type switch (element replacement) is structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        // Note: element.id is preserved across rebuilds
        element.on_hover_change = self.on_hover_change.clone();

        // Use reconcile_any to properly clear child dirty flags
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            child_outcome // Callback rebinds are not user-visible changes
        } else {
            // Type mismatch - unmount old, build new
            let old = std::mem::replace(
                &mut element.child,
                crate::component::ElementNode::from_view(&self.child, ctx),
            );
            let bounds = Rect::from_xywh(
                0.0,
                0.0,
                element.child_bounds.size.width,
                element.child_bounds.size.height,
            );
            element.retained.retain_or_unmount(
                old,
                bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            crate::component::RebuildOutcome::StructureChanged
        };

        // Clear our own dirty flag after rebuild completes
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`Hoverable`].
pub struct HoverableElement {
    /// Unique element ID for interaction tracking.
    id: ElementId,
    child: ElementNode,
    on_hover_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    hovered: bool,
    child_bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl HoverableElement {
    /// Check if currently hovered.
    #[inline]
    pub fn is_hovered(&self) -> bool {
        self.hovered
    }
}

impl Element for HoverableElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: pass constraints straight through to the child
        // (the owner caches it), then mirror the child's size as our own. The
        // child sits at our local origin, matching the full-bounds rect the old
        // `layout_children` stored.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(crate::layout::Point::ZERO, child_size);
        constraints.constrain(child_size)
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

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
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
}

impl Lifecycle for HoverableElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl HoverableElement {
    /// Apply one hover transition; returns true when state changed (and
    /// the callback fired). The `hovered` guard makes repeated enters /
    /// leaves — and the target-phase + capture-phase double delivery
    /// that can never happen for a single event, but can across the
    /// container's duplicate `MouseLeft` broadcasts — idempotent.
    fn apply_hover_transition(&mut self, entering: bool) -> bool {
        if self.hovered == entering {
            return false;
        }
        self.hovered = entering;
        if let Some(ref callback) = self.on_hover_change {
            callback(entering);
        }
        true
    }
}

impl EventHandler for HoverableElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            // Handle synthesized hover events from the container
            InputEvent::PointerEntered { .. } => {
                self.apply_hover_transition(true);
                // Forward to child
                return self.child.on_event(event, ctx, bounds);
            }
            InputEvent::MouseLeft { .. } => {
                self.apply_hover_transition(false);
                // Forward to child
                return self.child.on_event(event, ctx, bounds);
            }
            _ => {}
        }

        // Forward events to child (hover doesn't consume events)
        self.child.on_event(event, ctx, bounds)
    }

    /// Capture-phase hover observation (audit C-010): when a
    /// hit-testing descendant (e.g. `RectView`) wins the hit test, the
    /// container's synthesized `PointerEntered` / `MouseLeft` go
    /// three-phase to that LEAF — the wrapper only ever sees them here.
    /// Observing in the capture phase (rather than bubble) keeps the
    /// transition visible even when a descendant stops propagation, and
    /// lets an ancestor gating wrapper (`.disabled`) suppress hover
    /// inside its subtree by stopping the capture walk first.
    ///
    /// Known sub-case: hover moving between two hit-testing children of
    /// the SAME wrapper synthesizes leave+enter along the two paths, so
    /// the callback sees a false→true flicker within one input event
    /// (peer `mouseenter`/`mouseleave` would coalesce; that requires
    /// container-side path diffing).
    fn on_capture(
        &mut self,
        event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        let changed = match event {
            InputEvent::PointerEntered { .. } => self.apply_hover_transition(true),
            InputEvent::MouseLeft { .. } => self.apply_hover_transition(false),
            _ => false,
        };
        if changed {
            EventOutcome::handled()
        } else {
            EventOutcome::ignored()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;
    use crate::component::primitives::Empty;
    use crate::component::traits::Element;
    use crate::environment::Environment;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    #[test]
    fn test_hoverable_new() {
        let hoverable = Hoverable::new(Empty);
        assert!(hoverable.on_hover_change.is_none());
    }

    #[test]
    fn test_hoverable_on_hover_change() {
        let hoverable = Hoverable::new(Empty).on_hover_change(|_| {});
        assert!(hoverable.on_hover_change.is_some());
    }

    #[test]
    fn test_hoverable_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let hoverable = Hoverable::new(Empty);
        let element = hoverable.build(&mut ctx);

        assert!(!element.hovered);
    }

    #[test]
    fn test_hoverable_cached_child_bounds_are_local() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = Hoverable::new(Empty).build(&mut build_ctx);

        // layout-v2: single-pass layout positions the child at the wrapper's
        // local origin. Tight 100x50 constraints make the (otherwise zero-size)
        // Empty child fill the wrapper, mirroring the old layout_children bounds.
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 50.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            Element::cached_child_bounds(&element)[0],
            Rect::from_xywh(0.0, 0.0, 100.0, 50.0)
        );
    }

    #[test]
    fn test_hoverable_mouse_enter() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let entered = Arc::new(AtomicBool::new(false));
        let entered_clone = entered.clone();

        let hoverable = Hoverable::new(Empty).on_hover_change(move |hovered| {
            entered_clone.store(hovered, Ordering::SeqCst);
        });
        let mut element = hoverable.build(&mut ctx);

        // Simulate centralized hover entering this element.
        let event = InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        };
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );

        assert!(element.is_hovered());
        assert!(entered.load(Ordering::SeqCst));
    }

    #[test]
    fn test_hoverable_mouse_leave() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let call_count = Arc::new(AtomicU32::new(0));
        let call_count_clone = call_count.clone();
        let last_state = Arc::new(AtomicBool::new(false));
        let last_state_clone = last_state.clone();

        let hoverable = Hoverable::new(Empty).on_hover_change(move |hovered| {
            call_count_clone.fetch_add(1, Ordering::SeqCst);
            last_state_clone.store(hovered, Ordering::SeqCst);
        });
        let mut element = hoverable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // Mouse enters
        let event = InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        };
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );
        assert!(element.is_hovered());
        assert!(last_state.load(Ordering::SeqCst));

        // Mouse leaves
        let event = InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        };
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );
        assert!(!element.is_hovered());
        assert!(!last_state.load(Ordering::SeqCst));
        assert_eq!(call_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_hoverable_no_duplicate_callbacks() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let call_count = Arc::new(AtomicU32::new(0));
        let call_count_clone = call_count.clone();

        let hoverable = Hoverable::new(Empty).on_hover_change(move |_| {
            call_count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = hoverable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // Repeated synthesized enter events should not duplicate callbacks.
        let event1 = InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        };
        let event2 = InputEvent::PointerEntered {
            x: 60.0,
            y: 30.0,
            timestamp: EventTimestamp::now(),
        };
        let event3 = InputEvent::PointerEntered {
            x: 70.0,
            y: 35.0,
            timestamp: EventTimestamp::now(),
        };

        crate::component::AnyElement::on_event(
            &mut element,
            &event1,
            &EventContext::test_default(),
            bounds,
        );
        crate::component::AnyElement::on_event(
            &mut element,
            &event2,
            &EventContext::test_default(),
            bounds,
        );
        crate::component::AnyElement::on_event(
            &mut element,
            &event3,
            &EventContext::test_default(),
            bounds,
        );

        // Should only call once (on enter, not on every move)
        assert_eq!(call_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_hoverable_responds_to_synthesized_mouse_entered() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let call_count = Arc::new(AtomicU32::new(0));
        let call_count_clone = call_count.clone();

        let hoverable = Hoverable::new(Empty).on_hover_change(move |_| {
            call_count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = hoverable.build(&mut ctx);

        // With centralized hover, PointerEntered is synthesized by the container
        // and sent to specific elements. Hoverable should respond to it.
        let event = InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        };
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );

        // Should be hovered after receiving synthesized PointerEntered
        assert!(element.is_hovered());
        assert_eq!(call_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_hoverable_mouse_left_event() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let last_state = Arc::new(AtomicBool::new(true));
        let last_state_clone = last_state.clone();

        let hoverable = Hoverable::new(Empty).on_hover_change(move |hovered| {
            last_state_clone.store(hovered, Ordering::SeqCst);
        });
        let mut element = hoverable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // First enter via centralized hover.
        let event = InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        };
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );
        assert!(element.is_hovered());

        // Then window loses mouse focus
        let event = InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        };
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );
        assert!(!element.is_hovered());
        assert!(!last_state.load(Ordering::SeqCst));
    }
}
