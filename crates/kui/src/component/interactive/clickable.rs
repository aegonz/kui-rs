//! Clickable wrapper for click detection.

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use std::sync::Arc;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::gesture::Gesture;
use crate::input::{CursorStyle, MouseButton};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A wrapper that detects clicks on its child.
///
/// # Example
///
/// ```ignore
/// Clickable::new(
///     RectView::filled(Color::BLUE).size(100.0, 50.0)
/// )
/// .on_click(|| println!("Single click!"))
/// .on_double_click(|| println!("Double click!"))
/// ```
#[derive(Clone)]
pub struct Clickable<V> {
    /// The wrapped view.
    child: V,
    /// Callback for single click.
    on_click: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Callback for double click.
    on_double_click: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Which mouse button triggers the click.
    button: MouseButton,
    /// Cursor shown while hovering the clickable area.
    cursor: Option<CursorStyle>,
}

impl<V: View> Clickable<V> {
    /// Create a new clickable wrapper.
    #[inline]
    pub fn new(child: V) -> Self {
        Self {
            child,
            on_click: None,
            on_double_click: None,
            button: MouseButton::Left,
            cursor: None,
        }
    }

    /// Set the click callback.
    #[inline]
    pub fn on_click<F: Fn() + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_click = Some(Arc::new(f));
        if self.cursor.is_none() {
            self.cursor = Some(CursorStyle::Pointer);
        }
        self
    }

    /// Set the double-click callback.
    #[inline]
    pub fn on_double_click<F: Fn() + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_double_click = Some(Arc::new(f));
        if self.cursor.is_none() {
            self.cursor = Some(CursorStyle::Pointer);
        }
        self
    }

    /// Set which mouse button triggers the click (default: Left).
    #[inline]
    pub fn button(mut self, button: MouseButton) -> Self {
        self.button = button;
        self
    }

    /// Override the cursor shown while hovering the clickable area.
    #[inline]
    pub fn cursor_style(mut self, cursor: CursorStyle) -> Self {
        self.cursor = Some(cursor);
        self
    }
}

impl<V: View> View for Clickable<V> {
    type Element = ClickableElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ClickableElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            on_click: self.on_click.clone(),
            on_double_click: self.on_double_click.clone(),
            button: self.button,
            cursor: self.cursor,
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
        element.on_click = self.on_click.clone();
        element.on_double_click = self.on_double_click.clone();
        element.button = self.button;
        element.cursor = self.cursor;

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

/// Element backing for [`Clickable`].
pub struct ClickableElement {
    /// Unique element ID for interaction tracking.
    id: ElementId,
    child: ElementNode,
    on_click: Option<Arc<dyn Fn() + Send + Sync>>,
    on_double_click: Option<Arc<dyn Fn() + Send + Sync>>,
    button: MouseButton,
    cursor: Option<CursorStyle>,
    child_bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl Element for ClickableElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child fills this element. Lay it out under
        // the same constraints (the owner caches it) and store its LOCAL bounds
        // at origin (0, 0).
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

    fn cursor_style(&self) -> Option<CursorStyle> {
        self.cursor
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

impl Lifecycle for ClickableElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ClickableElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }

    /// Consume a Tap only when a registered callback actually ran
    /// (audit C-012). A count the element has no callback for passes to
    /// the child and then bubbles, so nested clickables compose:
    /// stacked `.on_tap` / `.on_double_tap` wrappers work in either
    /// order, and a bare `Clickable::new()` is not a tap sink. An
    /// unconsumed `Tap { count: 2 }` is degraded to a single tap by the
    /// dispatcher (`route_gesture`), so a rapid second click on a plain
    /// `.on_tap` target re-fires `on_click` instead of being swallowed.
    fn on_gesture(&mut self, gesture: &Gesture, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Gesture::Tap {
            button,
            position,
            count,
            ..
        } = gesture
            && *button == self.button
            && bounds.contains(*position)
        {
            if *count == 2 {
                if let Some(ref callback) = self.on_double_click {
                    callback();
                    return EventOutcome::handled();
                }
            } else if let Some(ref callback) = self.on_click {
                callback();
                return EventOutcome::handled();
            }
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
    fn test_clickable_new() {
        let clickable = Clickable::new(Empty);
        assert!(clickable.on_click.is_none());
        assert!(clickable.on_double_click.is_none());
        assert_eq!(clickable.button, MouseButton::Left);
        assert_eq!(clickable.cursor, None);
    }

    #[test]
    fn test_clickable_on_click() {
        let counter = Arc::new(AtomicU32::new(0));
        let counter_clone = counter.clone();

        let clickable = Clickable::new(Empty).on_click(move || {
            counter_clone.fetch_add(1, Ordering::SeqCst);
        });

        assert!(clickable.on_click.is_some());
        assert_eq!(clickable.cursor, Some(CursorStyle::Pointer));
    }

    #[test]
    fn test_clickable_button() {
        let clickable = Clickable::new(Empty).button(MouseButton::Right);
        assert_eq!(clickable.button, MouseButton::Right);
    }

    #[test]
    fn test_clickable_cursor_can_be_overridden() {
        let clickable = Clickable::new(Empty)
            .on_click(|| {})
            .cursor_style(CursorStyle::NotAllowed);

        assert_eq!(clickable.cursor, Some(CursorStyle::NotAllowed));
    }

    #[test]
    fn test_clickable_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let clickable = Clickable::new(Empty);
        let element = clickable.build(&mut ctx);

        assert_eq!(element.button, MouseButton::Left);
        assert_eq!(Element::cursor_style(&element), None);
    }

    #[test]
    fn test_clickable_uses_pointer_cursor_for_click_handlers() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let element = Clickable::new(Empty).on_click(|| {}).build(&mut ctx);

        assert_eq!(Element::cursor_style(&element), Some(CursorStyle::Pointer));
    }

    #[test]
    fn test_clickable_cursor_rebuilds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let initial = Clickable::new(Empty).on_click(|| {});
        let mut element = initial.build(&mut ctx);
        assert_eq!(Element::cursor_style(&element), Some(CursorStyle::Pointer));

        let updated = Clickable::new(Empty)
            .on_click(|| {})
            .cursor_style(CursorStyle::NotAllowed);
        updated.rebuild(&mut element, &mut ctx);

        assert_eq!(
            Element::cursor_style(&element),
            Some(CursorStyle::NotAllowed)
        );
    }

    #[test]
    fn test_clickable_cached_child_bounds_are_local() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = Clickable::new(Empty).build(&mut build_ctx);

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
    fn test_clickable_click_event() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let counter = Arc::new(AtomicU32::new(0));
        let counter_clone = counter.clone();

        let clickable = Clickable::new(Empty).on_click(move || {
            counter_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = clickable.build(&mut ctx);

        let gesture = Gesture::Tap {
            button: MouseButton::Left,
            modifiers: crate::input::Modifiers::default(),
            position: Point::new(50.0, 25.0),
            count: 1,
        };

        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let result = crate::component::AnyElement::on_gesture(
            &mut element,
            &gesture,
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.is_handled());
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn clickable_can_handle_single_and_double_click_callbacks() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let single = Arc::new(AtomicU32::new(0));
        let double = Arc::new(AtomicU32::new(0));
        let single_clone = single.clone();
        let double_clone = double.clone();

        let clickable = Clickable::new(Empty)
            .on_click(move || {
                single_clone.fetch_add(1, Ordering::SeqCst);
            })
            .on_double_click(move || {
                double_clone.fetch_add(1, Ordering::SeqCst);
            });
        let mut element = clickable.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        let single_tap = Gesture::Tap {
            button: MouseButton::Left,
            modifiers: crate::input::Modifiers::default(),
            position: Point::new(50.0, 25.0),
            count: 1,
        };
        let double_tap = Gesture::Tap {
            button: MouseButton::Left,
            modifiers: crate::input::Modifiers::default(),
            position: Point::new(50.0, 25.0),
            count: 2,
        };

        assert!(
            crate::component::AnyElement::on_gesture(
                &mut element,
                &single_tap,
                &EventContext::test_default(),
                bounds
            )
            .is_handled()
        );
        assert!(
            crate::component::AnyElement::on_gesture(
                &mut element,
                &double_tap,
                &EventContext::test_default(),
                bounds
            )
            .is_handled()
        );

        assert_eq!(single.load(Ordering::SeqCst), 1);
        assert_eq!(double.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_clickable_click_outside_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let counter = Arc::new(AtomicU32::new(0));
        let counter_clone = counter.clone();

        let clickable = Clickable::new(Empty).on_click(move || {
            counter_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = clickable.build(&mut ctx);

        let gesture = Gesture::Tap {
            button: MouseButton::Left,
            modifiers: crate::input::Modifiers::default(),
            position: Point::new(150.0, 25.0),
            count: 1,
        };

        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let result = crate::component::AnyElement::on_gesture(
            &mut element,
            &gesture,
            &EventContext::test_default(),
            bounds,
        );

        // Should not trigger callback (outside bounds)
        assert!(result.is_ignored());
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_clickable_wrong_button() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let counter = Arc::new(AtomicU32::new(0));
        let counter_clone = counter.clone();

        let clickable = Clickable::new(Empty).on_click(move || {
            counter_clone.fetch_add(1, Ordering::SeqCst);
        });
        let mut element = clickable.build(&mut ctx);

        let gesture = Gesture::Tap {
            button: MouseButton::Right,
            modifiers: crate::input::Modifiers::default(),
            position: Point::new(50.0, 25.0),
            count: 1,
        };

        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let result = crate::component::AnyElement::on_gesture(
            &mut element,
            &gesture,
            &EventContext::test_default(),
            bounds,
        );

        // Should not trigger callback (wrong button)
        assert!(result.is_ignored());
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }
}
