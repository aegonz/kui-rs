//! InteractionState wrapper providing hover/press bindings to child views.
//!
//! This component provides a SwiftUI-like pattern for managing interaction state:
//! instead of using callbacks, it provides `Binding<bool>` for hover and press
//! that can be directly used to control child view appearance.
//!
//! # Example
//!
//! ```ignore
//! InteractionState::new(|state| {
//!     RectView::filled(if state.hovered.get().unwrap_or(false) { Color::RED } else { Color::GRAY })
//!         .size(100.0, 50.0)
//! })
//! ```

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::state::{Binding, StateRef, StateStorage};

/// Type alias for the boxed builder function.
type InteractionBuilder = Arc<dyn Fn(&InteractionData) -> Box<dyn AnyView> + Send + Sync>;

/// Data provided to the InteractionState builder function.
///
/// Contains bindings for hover and press states that automatically
/// trigger rebuilds when changed.
#[derive(Clone)]
pub struct InteractionData {
    /// Whether the element is currently hovered.
    pub hovered: Binding<bool>,
    /// Whether the element is currently pressed.
    pub pressed: Binding<bool>,
}

impl InteractionData {
    /// Check if currently hovered.
    #[inline]
    pub fn is_hovered(&self) -> bool {
        self.hovered.get().unwrap_or(false)
    }

    /// Check if currently pressed.
    #[inline]
    pub fn is_pressed(&self) -> bool {
        self.pressed.get().unwrap_or(false)
    }
}

/// A wrapper that provides hover/press state bindings to its child.
///
/// Unlike `Hoverable` and `Pressable` which use callbacks, `InteractionState`
/// provides `Binding<bool>` values that can be used to directly control the
/// child view's appearance. When the bindings are updated, the view is
/// automatically rebuilt.
///
/// # Example
///
/// ```ignore
/// InteractionState::new(|state| {
///     let bg_color = if state.is_pressed() {
///         Color::DARK_GRAY
///     } else if state.is_hovered() {
///         Color::LIGHT_GRAY
///     } else {
///         Color::GRAY
///     };
///     RectView::filled(bg_color).size(100.0, 50.0)
/// })
/// ```
pub struct InteractionState<F> {
    /// Builder function that receives InteractionData and produces a view.
    builder: F,
}

impl<F> InteractionState<F> {
    /// Create a new interaction state wrapper.
    ///
    /// The builder function receives `InteractionData` containing bindings
    /// for hover and press states, and should return a view that uses them.
    #[inline]
    pub fn new(builder: F) -> Self {
        Self { builder }
    }
}

impl<F, V> View for InteractionState<F>
where
    F: Fn(&InteractionData) -> V + Clone + Send + Sync + 'static,
    V: View,
{
    type Element = InteractionStateElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let element_id = ElementId::new();

        // Create state storage for this element's bindings
        let (state_storage, state_ref) = create_element_state(ctx, element_id);

        // Provision the hover/press pair with one storage write lock.
        let painted = crate::state::OwnerInvalidation::AlwaysWithPaint;
        let signals = crate::state::get_or_init_positional_bool_batch(
            &state_storage,
            element_id,
            &[(0, painted), (1, painted)],
        );
        let mut signals = signals.into_iter();
        let hovered = signals.next().expect("InteractionState hover slot");
        let pressed = signals.next().expect("InteractionState press slot");
        let hovered_binding = Binding::new(hovered, state_ref.clone());
        let pressed_binding = Binding::new(pressed, state_ref.clone());

        let interaction_data = InteractionData {
            hovered: hovered_binding.clone(),
            pressed: pressed_binding.clone(),
        };

        // Build child view with interaction data
        let child_view = (self.builder)(&interaction_data);
        let child = crate::component::ElementNode::from_view(&child_view, ctx);

        // Store the builder for rebuilds
        let builder: InteractionBuilder = Arc::new({
            let builder = self.builder.clone();
            move |data| Box::new(builder(data))
        });

        InteractionStateElement {
            id: element_id,
            child,
            builder,
            interaction_data,
            state_storage,
            state_ref,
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
        // Rebuild child with current interaction data
        let child_view = (self.builder)(&element.interaction_data);
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&child_view, element.child.as_mut(), ctx);

        let outcome = if type_matched {
            child_outcome
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&child_view, ctx),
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

        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`InteractionState`].
pub struct InteractionStateElement {
    id: ElementId,
    child: ElementNode,
    #[allow(dead_code)]
    builder: InteractionBuilder,
    interaction_data: InteractionData,
    #[allow(dead_code)]
    state_storage: Arc<RwLock<StateStorage>>,
    #[allow(dead_code)]
    state_ref: StateRef,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl InteractionStateElement {
    /// Get the interaction data (for testing).
    #[inline]
    pub fn interaction_data(&self) -> &InteractionData {
        &self.interaction_data
    }
}

impl Element for InteractionStateElement {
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

// Helper functions

fn create_element_state(
    ctx: &BuildContext,
    _element_id: ElementId,
) -> (Arc<RwLock<StateStorage>>, StateRef) {
    let storage = ctx
        .state_storage()
        .expect(
            "InteractionState requires BuildContext::with_state_support — \
             ViewContainer wires this in production; tests must too",
        )
        .clone();
    let state_ref = ctx.state_ref();
    (storage, state_ref)
}

impl Lifecycle for InteractionStateElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for InteractionStateElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { .. } => {
                if !self.interaction_data.hovered.get().unwrap_or(false) {
                    self.interaction_data.hovered.set(true);
                }
                self.child.on_event(event, ctx, bounds)
            }

            InputEvent::MouseLeft { .. } => {
                if self.interaction_data.hovered.get().unwrap_or(false) {
                    self.interaction_data.hovered.set(false);
                }
                if self.interaction_data.pressed.get().unwrap_or(false) {
                    self.interaction_data.pressed.set(false);
                }
                self.child.on_event(event, ctx, bounds)
            }

            InputEvent::MouseMoved { x, y, .. } => {
                let pos = Point::new(*x, *y);
                let in_bounds = bounds.contains(pos);
                let was_hovered = self.interaction_data.hovered.get().unwrap_or(false);

                if in_bounds && !was_hovered {
                    self.interaction_data.hovered.set(true);
                } else if !in_bounds && was_hovered {
                    self.interaction_data.hovered.set(false);
                    if self.interaction_data.pressed.get().unwrap_or(false) {
                        self.interaction_data.pressed.set(false);
                    }
                }

                self.child.on_event(event, ctx, bounds)
            }

            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } => {
                if *button == crate::input::MouseButton::Left {
                    let pos = Point::new(*x, *y);
                    let in_bounds = bounds.contains(pos);

                    if *pressed && in_bounds {
                        self.interaction_data.pressed.set(true);
                    } else if !*pressed {
                        self.interaction_data.pressed.set(false);
                    }
                }

                self.child.on_event(event, ctx, bounds)
            }

            _ => self.child.on_event(event, ctx, bounds),
        }
    }

    /// Capture-phase state observation (audit C-010): when a
    /// hit-testing descendant wins the hit test, hover / press events
    /// go three-phase to that LEAF and this wrapper's target-phase
    /// `on_event` never runs. Mirror the same binding updates here —
    /// guarded, so target-phase and capture-phase never double-write —
    /// and stay a pure observer (never consume, never stop the walk).
    fn on_capture(
        &mut self,
        event: &InputEvent,
        _ctx: &EventContext,
        bounds: Rect,
    ) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { .. } => {
                if !self.interaction_data.hovered.get().unwrap_or(false) {
                    self.interaction_data.hovered.set(true);
                }
            }
            InputEvent::MouseLeft { .. } => {
                if self.interaction_data.hovered.get().unwrap_or(false) {
                    self.interaction_data.hovered.set(false);
                }
                if self.interaction_data.pressed.get().unwrap_or(false) {
                    self.interaction_data.pressed.set(false);
                }
            }
            InputEvent::MouseMoved { x, y, .. } => {
                let pos = Point::new(*x, *y);
                let in_bounds = bounds.contains(pos);
                let was_hovered = self.interaction_data.hovered.get().unwrap_or(false);
                if in_bounds && !was_hovered {
                    self.interaction_data.hovered.set(true);
                } else if !in_bounds && was_hovered {
                    self.interaction_data.hovered.set(false);
                    if self.interaction_data.pressed.get().unwrap_or(false) {
                        self.interaction_data.pressed.set(false);
                    }
                }
            }
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } if *button == crate::input::MouseButton::Left => {
                let pos = Point::new(*x, *y);
                let in_bounds = bounds.contains(pos);
                if *pressed && in_bounds {
                    if !self.interaction_data.pressed.get().unwrap_or(false) {
                        self.interaction_data.pressed.set(true);
                    }
                } else if !*pressed && self.interaction_data.pressed.get().unwrap_or(false) {
                    self.interaction_data.pressed.set(false);
                }
            }
            _ => {}
        }
        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;
    use crate::component::primitives::Empty;
    use crate::component::traits::Element as ElementTrait;
    use crate::environment::Environment;

    #[test]
    fn test_interaction_state_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = InteractionState::new(|_data: &InteractionData| Empty);
        let element = view.build(&mut ctx);

        assert!(!element.interaction_data().is_hovered());
        assert!(!element.interaction_data().is_pressed());
    }

    #[test]
    fn test_interaction_state_cached_child_bounds_are_local() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        let view = InteractionState::new(|_data: &InteractionData| Empty);
        let mut element = view.build(&mut build_ctx);

        // layout-v2: single-pass layout positions the child at the wrapper's
        // local origin. Tight 100x50 constraints make the (otherwise zero-size)
        // Empty child fill the wrapper, mirroring the old layout_children bounds.
        ElementTrait::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 50.0)),
            &mut layout_ctx,
        );

        assert_eq!(
            ElementTrait::cached_child_bounds(&element)[0],
            Rect::from_xywh(0.0, 0.0, 100.0, 50.0)
        );
    }

    #[test]
    fn test_interaction_state_hover() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = InteractionState::new(|_data: &InteractionData| Empty);
        let mut element = view.build(&mut ctx);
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

        assert!(element.interaction_data().is_hovered());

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

        assert!(!element.interaction_data().is_hovered());
    }

    #[test]
    fn test_interaction_state_press() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = InteractionState::new(|_data: &InteractionData| Empty);
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        // Mouse press
        let event = InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 50.0,
            y: 25.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        };
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );

        assert!(element.interaction_data().is_pressed());

        // Mouse release
        let event = InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: false,
            x: 50.0,
            y: 25.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        };
        crate::component::AnyElement::on_event(
            &mut element,
            &event,
            &EventContext::test_default(),
            bounds,
        );

        assert!(!element.interaction_data().is_pressed());
    }
}
