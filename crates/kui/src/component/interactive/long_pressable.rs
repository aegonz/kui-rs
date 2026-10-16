//! Long-press handler wrapper.
//!
//! Wraps any view and fires `on_long_press` when the user holds a press
//! within the view's bounds for longer than `duration` (default 500ms).
//! Detection lives in the host [`GestureArena`](crate::gesture::GestureArena);
//! this element receives the resulting [`Gesture::LongPress`] and dispatches
//! it to the user callback.

use std::sync::Arc;
use std::time::Duration;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::gesture::Gesture;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Wrapper that fires `on_long_press` after a sustained press inside its
/// bounds.
///
/// `.on_long_press(duration, callback)` constructs this from any view via
/// [`ViewExt`](crate::component::ViewExt). Cancellation matches the
/// recognizer's slop / release rules — moving more than ~5px or releasing
/// before the duration suppresses the gesture.
#[derive(Clone)]
pub struct LongPressable<V> {
    child: V,
    duration: Duration,
    on_long_press: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<V: View> LongPressable<V> {
    /// Wrap `child` with the platform default 500ms threshold.
    #[inline]
    pub fn new(child: V) -> Self {
        Self {
            child,
            duration: Duration::from_millis(500),
            on_long_press: None,
        }
    }

    /// Set the duration the user must hold before the gesture fires.
    #[inline]
    pub const fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }

    /// Register the callback that fires when the long-press is recognized.
    #[inline]
    pub fn on_long_press<F: Fn() + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_long_press = Some(Arc::new(f));
        self
    }
}

impl<V: View> View for LongPressable<V> {
    type Element = LongPressableElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        LongPressableElement {
            id: ElementId::new(),
            child: ElementNode::from_view(&self.child, ctx),
            duration: self.duration,
            on_long_press: self.on_long_press.clone(),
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
        element.duration = self.duration;
        element.on_long_press = self.on_long_press.clone();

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

/// Element backing [`LongPressable`].
pub struct LongPressableElement {
    id: ElementId,
    child: ElementNode,
    duration: Duration,
    on_long_press: Option<Arc<dyn Fn() + Send + Sync>>,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl LongPressableElement {
    /// Configured minimum hold duration.
    #[inline]
    pub const fn duration(&self) -> Duration {
        self.duration
    }
}

impl Element for LongPressableElement {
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

    fn long_press_duration(&self) -> Option<Duration> {
        Some(self.duration)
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

impl Lifecycle for LongPressableElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for LongPressableElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }

    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Gesture::LongPress { position, .. } = gesture
            && bounds.contains(*position)
            && let Some(callback) = &self.on_long_press
        {
            callback();
            return EventOutcome::handled();
        }
        self.child.on_gesture(gesture, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;
    use crate::layout::Point;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn long_pressable_default_duration_is_500ms() {
        let view = LongPressable::new(Empty);
        assert_eq!(view.duration, Duration::from_millis(500));
    }

    #[test]
    fn long_pressable_duration_setter_overrides_default() {
        let view = LongPressable::new(Empty).duration(Duration::from_secs(1));
        assert_eq!(view.duration, Duration::from_secs(1));
    }

    #[test]
    fn long_pressable_callback_fires_on_long_press_within_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let count = Arc::new(AtomicU32::new(0));
        let count_clone = Arc::clone(&count);
        let view = LongPressable::new(Empty).on_long_press(move || {
            count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        let result = crate::component::AnyElement::on_gesture(
            &mut element,
            &Gesture::LongPress {
                modifiers: crate::input::Modifiers::default(),
                position: Point::new(50.0, 50.0),
                duration: Duration::from_millis(600),
            },
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.is_handled());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn long_pressable_does_not_fire_outside_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let count = Arc::new(AtomicU32::new(0));
        let count_clone = Arc::clone(&count);
        let view = LongPressable::new(Empty).on_long_press(move || {
            count_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

        let _ = crate::component::AnyElement::on_gesture(
            &mut element,
            &Gesture::LongPress {
                modifiers: crate::input::Modifiers::default(),
                position: Point::new(150.0, 150.0),
                duration: Duration::from_millis(600),
            },
            &EventContext::test_default(),
            bounds,
        );

        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn long_pressable_passes_other_gestures_to_child() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = LongPressable::new(Empty).on_long_press(|| {});
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);

        let result = crate::component::AnyElement::on_gesture(
            &mut element,
            &Gesture::Tap {
                button: crate::input::MouseButton::Left,
                modifiers: crate::input::Modifiers::default(),
                position: Point::new(25.0, 25.0),
                count: 1,
            },
            &EventContext::test_default(),
            bounds,
        );

        // Empty doesn't handle taps, so the outcome is "ignored" — verifying
        // the long-press wrapper passes other gestures through.
        assert!(!result.is_handled());
    }
}
