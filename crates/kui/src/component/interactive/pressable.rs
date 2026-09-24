//! Pressable wrapper for press state tracking.

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use std::sync::Arc;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::gesture::{Gesture, PressPhase};
use crate::input::MouseButton;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A wrapper that tracks press state on its child.
///
/// Press state is tracked from mouse down to mouse up, useful for
/// implementing button-like visual feedback.
///
/// # Example
///
/// ```ignore
/// Pressable::new(
///     RectView::filled(Color::GREEN).size(100.0, 50.0)
/// )
/// .on_press_change(|pressed| {
///     if pressed {
///         println!("Button pressed down!");
///     } else {
///         println!("Button released!");
///     }
/// })
/// ```
#[derive(Clone)]
pub struct Pressable<V> {
    /// The wrapped view.
    child: V,
    /// Callback when press state changes.
    on_press_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    /// Callback on press down.
    on_press: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Callback on release.
    on_release: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Which mouse button triggers the press.
    button: MouseButton,
}

impl<V: View> Pressable<V> {
    /// Create a new pressable wrapper.
    #[inline]
    pub fn new(child: V) -> Self {
        Self {
            child,
            on_press_change: None,
            on_press: None,
            on_release: None,
            button: MouseButton::Left,
        }
    }

    /// Set the press state change callback.
    ///
    /// Called with `true` on press down and `false` on release.
    #[inline]
    pub fn on_press_change<F: Fn(bool) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_press_change = Some(Arc::new(f));
        self
    }

    /// Set the press down callback.
    #[inline]
    pub fn on_press<F: Fn() + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_press = Some(Arc::new(f));
        self
    }

    /// Set the release callback.
    #[inline]
    pub fn on_release<F: Fn() + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_release = Some(Arc::new(f));
        self
    }

    /// Set which mouse button triggers the press (default: Left).
    #[inline]
    pub fn button(mut self, button: MouseButton) -> Self {
        self.button = button;
        self
    }
}

impl<V: View> View for Pressable<V> {
    type Element = PressableElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        PressableElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            on_press_change: self.on_press_change.clone(),
            on_press: self.on_press.clone(),
            on_release: self.on_release.clone(),
            button: self.button,
            pressed: false,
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
        element.on_press_change = self.on_press_change.clone();
        element.on_press = self.on_press.clone();
        element.on_release = self.on_release.clone();
        element.button = self.button;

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

/// Element backing for [`Pressable`].
pub struct PressableElement {
    /// Unique element ID for interaction tracking.
    id: ElementId,
    child: ElementNode,
    on_press_change: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    on_press: Option<Arc<dyn Fn() + Send + Sync>>,
    on_release: Option<Arc<dyn Fn() + Send + Sync>>,
    button: MouseButton,
    pressed: bool,
    child_bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl PressableElement {
    /// Check if currently pressed.
    #[inline]
    pub fn is_pressed(&self) -> bool {
        self.pressed
    }
}

impl Element for PressableElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward constraints to the child (the owner
        // caches it), record the child's LOCAL bounds at origin, return the
        // child's size.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        child_size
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

impl Lifecycle for PressableElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for PressableElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }

    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Gesture::Press {
            button,
            phase,
            position,
            ..
        } = gesture
            && *button == self.button
        {
            match phase {
                PressPhase::Started if bounds.contains(*position) => {
                    if !self.pressed {
                        self.pressed = true;
                        if let Some(ref callback) = self.on_press_change {
                            callback(true);
                        }
                        if let Some(ref callback) = self.on_press {
                            callback();
                        }
                    }
                    return EventOutcome::capture_current(ctx);
                }
                PressPhase::Ended if self.pressed => {
                    self.pressed = false;
                    if let Some(ref callback) = self.on_press_change {
                        callback(false);
                    }
                    if let Some(ref callback) = self.on_release {
                        callback();
                    }
                    return EventOutcome::release();
                }
                PressPhase::Cancelled if self.pressed => {
                    self.pressed = false;
                    if let Some(ref callback) = self.on_press_change {
                        callback(false);
                    }
                    return EventOutcome::release();
                }
                _ => {}
            }
        }

        self.child.on_gesture(gesture, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::component::traits::Element;
    use crate::environment::Environment;
    use crate::gesture::PointerId;
    use crate::layout::Point;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    fn press_gesture(button: MouseButton, phase: PressPhase, x: f32, y: f32) -> Gesture {
        Gesture::Press {
            pointer_id: PointerId::mouse_button(button),
            button,
            modifiers: crate::input::Modifiers::default(),
            phase,
            position: Point::new(x, y),
        }
    }

    #[test]
    fn test_pressable_new() {
        let pressable = Pressable::new(Empty);
        assert!(pressable.on_press_change.is_none());
        assert!(pressable.on_press.is_none());
        assert!(pressable.on_release.is_none());
        assert_eq!(pressable.button, MouseButton::Left);
    }

    #[test]
    fn test_pressable_callbacks() {
        let pressable = Pressable::new(Empty)
            .on_press_change(|_| {})
            .on_press(|| {})
            .on_release(|| {});

        assert!(pressable.on_press_change.is_some());
        assert!(pressable.on_press.is_some());
        assert!(pressable.on_release.is_some());
    }

    #[test]
    fn test_pressable_button() {
        let pressable = Pressable::new(Empty).button(MouseButton::Middle);
        assert_eq!(pressable.button, MouseButton::Middle);
    }

    #[test]
    fn test_pressable_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let pressable = Pressable::new(Empty);
        let element = pressable.build(&mut ctx);

        assert!(!element.is_pressed());
    }

    #[test]
    fn test_pressable_cached_child_bounds_are_local() {
        // layout-v2: single-pass `layout` positions the child at its local
        // origin; there is no separate `layout_children` pass. We lay the
        // wrapper out and assert the cached child bounds are LOCAL (at origin),
        // independent of where the parent ultimately places this element.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = Pressable::new(Empty).build(&mut build_ctx);

        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 50.0)),
            &mut layout_ctx,
        );

        // Empty child reports Size::ZERO, so the local child bounds sit at the
        // origin with zero extent — the key property is the origin, not size.
        assert_eq!(
            Element::cached_child_bounds(&element)[0],
            Rect::from_xywh(0.0, 0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn test_pressable_press_and_release() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let pressed_state = Arc::new(AtomicBool::new(false));
        let pressed_clone = pressed_state.clone();
        let press_count = Arc::new(AtomicU32::new(0));
        let press_clone = press_count.clone();
        let release_count = Arc::new(AtomicU32::new(0));
        let release_clone = release_count.clone();

        let pressable = Pressable::new(Empty)
            .on_press_change(move |pressed| {
                pressed_clone.store(pressed, Ordering::SeqCst);
            })
            .on_press(move || {
                press_clone.fetch_add(1, Ordering::SeqCst);
            })
            .on_release(move || {
                release_clone.fetch_add(1, Ordering::SeqCst);
            });
        let mut element = pressable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // Press down
        let result = crate::component::AnyElement::on_gesture(
            &mut element,
            &press_gesture(MouseButton::Left, PressPhase::Started, 50.0, 25.0),
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.is_handled());
        assert!(element.is_pressed());
        assert!(pressed_state.load(Ordering::SeqCst));
        assert_eq!(press_count.load(Ordering::SeqCst), 1);

        // Release
        let result = crate::component::AnyElement::on_gesture(
            &mut element,
            &press_gesture(MouseButton::Left, PressPhase::Ended, 50.0, 25.0),
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.is_handled());
        assert!(!element.is_pressed());
        assert!(!pressed_state.load(Ordering::SeqCst));
        assert_eq!(release_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_pressable_press_outside_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let press_count = Arc::new(AtomicU32::new(0));
        let press_clone = press_count.clone();

        let pressable = Pressable::new(Empty).on_press(move || {
            press_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = pressable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // Press outside bounds
        crate::component::AnyElement::on_gesture(
            &mut element,
            &press_gesture(MouseButton::Left, PressPhase::Started, 150.0, 25.0),
            &EventContext::test_default(),
            bounds,
        );

        assert!(!element.is_pressed());
        assert_eq!(press_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_pressable_cancel_clears_press_without_release() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let release_count = Arc::new(AtomicU32::new(0));
        let release_clone = release_count.clone();

        let pressable = Pressable::new(Empty).on_release(move || {
            release_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = pressable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // Press down
        crate::component::AnyElement::on_gesture(
            &mut element,
            &press_gesture(MouseButton::Left, PressPhase::Started, 50.0, 25.0),
            &EventContext::test_default(),
            bounds,
        );
        assert!(element.is_pressed());

        crate::component::AnyElement::on_gesture(
            &mut element,
            &press_gesture(MouseButton::Left, PressPhase::Cancelled, 50.0, 25.0),
            &EventContext::test_default(),
            bounds,
        );

        assert!(!element.is_pressed());
        assert_eq!(release_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_pressable_wrong_button() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let press_count = Arc::new(AtomicU32::new(0));
        let press_clone = press_count.clone();

        let pressable = Pressable::new(Empty).on_press(move || {
            press_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = pressable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // Press with right button (but pressable expects left)
        crate::component::AnyElement::on_gesture(
            &mut element,
            &press_gesture(MouseButton::Right, PressPhase::Started, 50.0, 25.0),
            &EventContext::test_default(),
            bounds,
        );

        assert!(!element.is_pressed());
        assert_eq!(press_count.load(Ordering::SeqCst), 0);
    }
}
