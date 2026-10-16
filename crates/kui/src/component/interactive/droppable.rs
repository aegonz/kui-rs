//! File-drop handler wrapper.
//!
//! Wraps any view and fires `on_drop` when a file is dropped from
//! outside the application (e.g. dragged from Finder / Explorer) and
//! the cursor at drop time falls inside the wrapped view's bounds.
//!
//! v1 ships the OS file-drop side only. In-app drag sources (`.on_drag`)
//! and cross-process drag-out are deferred to a future epic — they
//! require a drag-source registry in the overlay layer plus a typed
//! payload registry, which are non-trivial scope.

use std::path::PathBuf;
use std::sync::Arc;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

type DropCallback = Arc<dyn Fn(&PathBuf, Point) + Send + Sync>;

/// Wrapper that fires `on_drop` when an external file is dropped onto
/// the wrapped view. The callback receives the file path and the
/// drop position in window-local coordinates.
#[derive(Clone)]
pub struct Droppable<V> {
    child: V,
    on_drop: Option<DropCallback>,
}

impl<V: View> Droppable<V> {
    /// Wrap `child`.
    #[inline]
    pub fn new(child: V) -> Self {
        Self {
            child,
            on_drop: None,
        }
    }

    /// Register the callback that fires when a file is dropped within
    /// this view's bounds.
    #[inline]
    pub fn on_drop<F: Fn(&PathBuf, Point) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_drop = Some(Arc::new(f));
        self
    }
}

impl<V: View> View for Droppable<V> {
    type Element = DroppableElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        DroppableElement {
            id: ElementId::new(),
            child: ElementNode::from_view(&self.child, ctx),
            on_drop: self.on_drop.clone(),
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
        element.on_drop = self.on_drop.clone();
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            child_outcome
        } else {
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
            crate::component::RebuildOutcome::StructureChanged
        };
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`Droppable`].
pub struct DroppableElement {
    id: ElementId,
    child: ElementNode,
    on_drop: Option<DropCallback>,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for DroppableElement {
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

impl Lifecycle for DroppableElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl DroppableElement {
    /// Fire the drop callback for an in-bounds `FileDropped`; `None`
    /// when the event is not a matching drop. Stops propagation on fire
    /// so the deepest `.on_drop` wins — without the stop, an outer
    /// Droppable's bubble-phase handler would fire a second time for
    /// the same drop.
    fn handle_file_drop(&mut self, event: &InputEvent, bounds: Rect) -> Option<EventOutcome> {
        if let InputEvent::FileDropped { path, x, y, .. } = event {
            let position = Point::new(*x, *y);
            if bounds.contains(position)
                && let Some(callback) = &self.on_drop
            {
                callback(path, position);
                return Some(EventOutcome::stop());
            }
        }
        None
    }
}

impl EventHandler for DroppableElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Some(outcome) = self.handle_file_drop(event, bounds) {
            return outcome;
        }
        self.child.on_event(event, ctx, bounds)
    }

    /// Bubble-phase drop delivery (audit C-010): `FileDropped` is
    /// positional, so production dispatch targets the deepest hit-test
    /// leaf — a Droppable wrapping hit-testing content only ever sees
    /// the drop as an ancestor. Bubble order is inner → outer, so the
    /// deepest `.on_drop` on the path wins (matching the modifier's
    /// documented contract).
    fn on_bubble(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.handle_file_drop(event, bounds)
            .unwrap_or_else(EventOutcome::ignored)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::component::traits::EventTimestamp;
    use crate::environment::Environment;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn droppable_callback_fires_inside_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let count = Arc::new(AtomicU32::new(0));
        let captured_path = Arc::new(parking_lot::Mutex::new(PathBuf::new()));
        let cap = Arc::clone(&captured_path);
        let count_clone = Arc::clone(&count);
        let view = Droppable::new(Empty).on_drop(move |path, _pos| {
            *cap.lock() = path.clone();
            count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        let event = InputEvent::FileDropped {
            path: PathBuf::from("/tmp/example.txt"),
            x: 50.0,
            y: 50.0,
            timestamp: EventTimestamp::now(),
        };
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );
        assert!(outcome.is_handled());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(*captured_path.lock(), PathBuf::from("/tmp/example.txt"));
    }

    #[test]
    fn droppable_callback_does_not_fire_outside_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let count = Arc::new(AtomicU32::new(0));
        let count_clone = Arc::clone(&count);
        let view = Droppable::new(Empty).on_drop(move |_, _| {
            count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        let event = InputEvent::FileDropped {
            path: PathBuf::from("/tmp/example.txt"),
            x: 200.0,
            y: 200.0,
            timestamp: EventTimestamp::now(),
        };
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );
        assert!(!outcome.is_handled());
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn droppable_without_callback_passes_event_to_child() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = Droppable::new(Empty);
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        let event = InputEvent::FileDropped {
            path: PathBuf::from("/tmp/example.txt"),
            x: 50.0,
            y: 50.0,
            timestamp: EventTimestamp::now(),
        };
        // Empty's on_event is also ignored, but the event flows through.
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );
        assert!(!outcome.is_handled());
    }
}
