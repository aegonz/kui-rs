//! Behavior modifier wrappers: `.disabled`, `.hidden`, `.allows_hit_testing`.
//!
//! These wrappers gate event delivery and rendering without affecting
//! layout. They map to SwiftUI's `.disabled`, `.hidden`, and
//! `.allowsHitTesting` semantics:
//!
//! - [`Disabled`]: when `disabled = true`, the wrapper swallows every event
//!   targeted at the subtree (pointer, keyboard, gestures). Layout and
//!   rendering still happen so the disabled control stays visible. Visual
//!   treatment (greyed-out chrome) is the consumer control's responsibility
//!   today; a future shared environment-driven control style will let
//!   composites read this flag without a separate `.opacity(0.5)` call.
//! - [`Hidden`]: when `hidden = true`, the wrapper still proposes the same
//!   size to layout but emits no render primitives. Sibling layout therefore
//!   doesn't move when toggling hidden — exactly SwiftUI's `.hidden()`. Use
//!   [`crate::component::layout::ResponsiveHidden`] if you also want layout
//!   to collapse.
//! - [`AllowsHitTesting`]: when `enabled = false`, the wrapper makes its
//!   subtree transparent to pointer hit testing, so pointer input resolves to
//!   spatially underlying content while keyboard, focus, and accessibility
//!   events can still reach the subtree. Mirrors SwiftUI's
//!   `.allowsHitTesting(false)` "decorative overlay" use case.
//!
//! # How the gates reach production dispatch (audit C-011)
//!
//! A wrapper's target-phase `on_event` only runs when the wrapper itself
//! is the hit-test target — production three-phase dispatch delivers
//! `on_event` solely to the DEEPEST hit-test leaf, and the gesture
//! channel delivers `on_gesture` leaf-first. A participating descendant
//! (nearly all real content) therefore shadows the wrapper, so each
//! gate acts on the channels dispatch actually flows through:
//!
//! | wrapper                  | spatial index            | three-phase           | gesture channel |
//! |--------------------------|--------------------------|-----------------------|-----------------|
//! | `Disabled(true)`         | kept — still occludes    | `on_capture` stops    | ancestor gate   |
//! | `Hidden(true)`           | subtree pruned           | `on_capture` backstop | ancestor gate   |
//! | `AllowsHitTesting(false)`| subtree pruned           | `on_capture` backstop | ancestor gate   |
//!
//! - **Disabled** = non-interactive but still OCCLUDING (SwiftUI/DOM
//!   semantics): the subtree stays in the spatial index so a disabled
//!   control swallows clicks instead of letting them fall through to
//!   content behind it, while `on_capture` (`EventOutcome::stop()`) and
//!   the gesture-channel ancestor gate ([`Element::blocks_input_delivery`])
//!   block delivery INTO the subtree — including synthesized
//!   `PointerEntered`, so hover/press visuals inside stay off.
//! - **Hidden** = not hit-testable at all: [`Element::hit_test_transparent`]
//!   prunes the subtree from both spatial walks, so it neither activates
//!   nor occludes — clicks pass through to whatever is behind.
//! - **AllowsHitTesting(false)** = transparent to hits: same prune, but
//!   keyboard/focus/accessibility still flow (per-event gate, not a
//!   subtree teardown).
//!
//! The `on_capture` gates forward the hover/focus CLEANUP events
//! (`MouseMoved`, `MouseLeft`, `FocusLost`, `PointerCaptureLost`) so
//! descendants can drop stale hover/press state when the wrapper flips
//! mid-interaction; the gesture-channel gate similarly blocks only
//! INITIATING gestures (see `route_gesture`).

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

// ---------------------------------------------------------------------------
// Disabled
// ---------------------------------------------------------------------------

/// View wrapper that, when `disabled`, swallows every event targeted at the
/// wrapped subtree. See module docs for the full semantics.
#[derive(Debug, Clone)]
pub struct Disabled<V> {
    content: V,
    disabled: bool,
}

impl<V: View> Disabled<V> {
    /// Wrap `content`, marking it disabled when `disabled` is true.
    #[inline]
    pub fn new(content: V, disabled: bool) -> Self {
        Self { content, disabled }
    }
}

impl<V: View> View for Disabled<V> {
    type Element = DisabledElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        DisabledElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            disabled: self.disabled,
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
        let disabled_changed = element.disabled != self.disabled;
        element.disabled = self.disabled;
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.content,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if disabled_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }
}

/// Element backing [`Disabled`].
pub struct DisabledElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    disabled: bool,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl DisabledElement {
    /// Returns true while events are being suppressed.
    #[inline]
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }
}

impl Element for DisabledElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: layout is a pure passthrough (disabled only
        // gates events). The child is laid out under the same constraints
        // (the owner caches it) and positioned at the local origin.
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

    /// Disabled subtrees stay IN the spatial index (they occlude), but
    /// the gesture channel must not deliver initiating gestures into
    /// them (audit C-011).
    fn blocks_input_delivery(&self, _local_pos: Point, _size: Size) -> bool {
        self.disabled
    }
}

// ---------------------------------------------------------------------------
// Hidden
// ---------------------------------------------------------------------------

/// View wrapper that, when `hidden`, suppresses render output but keeps
/// proposing the same layout. See module docs.
#[derive(Debug, Clone)]
pub struct Hidden<V> {
    content: V,
    hidden: bool,
}

impl<V: View> Hidden<V> {
    /// Wrap `content`, hiding its rendering when `hidden` is true.
    #[inline]
    pub fn new(content: V, hidden: bool) -> Self {
        Self { content, hidden }
    }
}

impl<V: View> View for Hidden<V> {
    type Element = HiddenElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        HiddenElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            hidden: self.hidden,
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
        let hidden_changed = element.hidden != self.hidden;
        element.hidden = self.hidden;
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.content,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if hidden_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }
}

/// Element backing [`Hidden`].
pub struct HiddenElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    hidden: bool,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl HiddenElement {
    /// Returns true while render output is suppressed.
    #[inline]
    pub fn is_hidden(&self) -> bool {
        self.hidden
    }
}

impl Element for HiddenElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: hidden keeps the same layout (only render is
        // suppressed), so this is a pure passthrough. Child is laid out under
        // the same constraints (the owner caches it) and placed at origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if self.hidden {
            // Skip render entirely — layout already reserved the space.
            return;
        }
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

    /// Hidden = not hit-testable at all (audit C-011): the whole
    /// subtree is pruned from the spatial walks, so it neither
    /// activates nor occludes — like empty space.
    fn hit_test_transparent(&self) -> bool {
        self.hidden
    }

    /// Stale-window backstop (audit C-011): the spatial index refreshes
    /// only after layout, so a gesture latched before the `hidden`
    /// toggle can still resolve a path into the subtree.
    fn blocks_input_delivery(&self, _local_pos: Point, _size: Size) -> bool {
        self.hidden
    }
}

// ---------------------------------------------------------------------------
// AllowsHitTesting
// ---------------------------------------------------------------------------

/// Pointer-hit-test transparency wrapper.
///
/// When `enabled = false`, pointer input can resolve to spatially underlying
/// content; keyboard, focus, and accessibility events can still reach the
/// child. See module docs.
#[derive(Debug, Clone)]
pub struct AllowsHitTesting<V> {
    content: V,
    enabled: bool,
}

impl<V: View> AllowsHitTesting<V> {
    /// Wrap `content`. `enabled = true` is the default and is a no-op.
    /// `enabled = false` makes the subtree non-hit-testable.
    #[inline]
    pub fn new(content: V, enabled: bool) -> Self {
        Self { content, enabled }
    }
}

impl<V: View> View for AllowsHitTesting<V> {
    type Element = AllowsHitTestingElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AllowsHitTestingElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            enabled: self.enabled,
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
        let enabled_changed = element.enabled != self.enabled;
        element.enabled = self.enabled;
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.content,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if enabled_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }
}

/// Element backing [`AllowsHitTesting`].
pub struct AllowsHitTestingElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    enabled: bool,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl AllowsHitTestingElement {
    /// Returns true when pointer-class events reach the child.
    #[inline]
    pub fn is_hit_testing_enabled(&self) -> bool {
        self.enabled
    }
}

impl Element for AllowsHitTestingElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: layout is a pure passthrough (only pointer-class
        // hit testing is gated). Child is laid out under the same constraints
        // (the owner caches it) and positioned at the local origin.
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

    /// AllowsHitTesting(false) = transparent to pointer hits (audit
    /// C-011): the subtree is pruned from the spatial walks so clicks
    /// pass through to whatever is spatially behind it.
    fn hit_test_transparent(&self) -> bool {
        !self.enabled
    }

    /// Stale-window backstop — see [`HiddenElement`]'s override.
    fn blocks_input_delivery(&self, _local_pos: Point, _size: Size) -> bool {
        !self.enabled
    }
}

#[inline]
fn is_pointer_class_event(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::MouseMoved { .. }
            | InputEvent::MouseButton { .. }
            | InputEvent::MouseLeft { .. }
            | InputEvent::PointerCaptureLost { .. }
    )
}

/// Hover/focus CLEANUP events that a gating wrapper must keep
/// forwarding to descendants even while blocking (audit C-011): a
/// subtree gated mid-interaction still needs to drop its stale hover /
/// press / focus state. Mirrors the forward list the wrappers' target-
/// phase `on_event` implementations already use.
#[inline]
fn is_cleanup_event(event: &InputEvent) -> bool {
    matches!(
        event,
        InputEvent::MouseMoved { .. }
            | InputEvent::MouseLeft { .. }
            | InputEvent::FocusLost { .. }
            | InputEvent::PointerCaptureLost { .. }
    )
}

impl Lifecycle for DisabledElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for HiddenElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl Lifecycle for AllowsHitTestingElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for DisabledElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if self.disabled {
            // Always forward MouseLeft / MouseMoved / FocusLost so descendants
            // can clear their own hover and focus state cleanly. Everything
            // else is swallowed.
            if is_cleanup_event(event) {
                return self.child.on_event(event, ctx, bounds);
            }
            return EventOutcome::ignored();
        }
        self.child.on_event(event, ctx, bounds)
    }

    /// Capture-phase gate (audit C-011): production three-phase
    /// dispatch targets the deepest hit-test leaf, so a disabled
    /// wrapper only ever sees events for its descendants HERE.
    /// `EventOutcome::stop()` halts the walk before the target — no
    /// press, hover-enter, keyboard, or IME reaches the subtree —
    /// while cleanup events keep flowing (see [`is_cleanup_event`]).
    fn on_capture(
        &mut self,
        event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if !self.disabled || is_cleanup_event(event) {
            return EventOutcome::ignored();
        }
        EventOutcome::stop()
    }
}

impl EventHandler for HiddenElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Hidden views are not interactive — they look like empty space.
        if self.hidden {
            if is_cleanup_event(event) {
                return self.child.on_event(event, ctx, bounds);
            }
            return EventOutcome::ignored();
        }
        self.child.on_event(event, ctx, bounds)
    }

    /// Capture-phase backstop (audit C-011): the spatial prune keeps
    /// hidden subtrees out of hit testing, but a stale path (index
    /// refreshes only after layout) can still target a descendant in
    /// the toggle→layout window. Same gate shape as
    /// [`DisabledElement::on_capture`].
    fn on_capture(
        &mut self,
        event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if !self.hidden || is_cleanup_event(event) {
            return EventOutcome::ignored();
        }
        EventOutcome::stop()
    }
}

impl EventHandler for AllowsHitTestingElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if !self.enabled && is_pointer_class_event(event) {
            return EventOutcome::ignored();
        }
        self.child.on_event(event, ctx, bounds)
    }

    /// Capture-phase backstop for stale-window paths (audit C-011).
    /// Pointer-class only: keyboard, focus, and accessibility events
    /// keep flowing to the subtree per the wrapper's contract. Cleanup
    /// events flow too (see [`is_cleanup_event`]); `PointerEntered` is
    /// blocked so hover chrome inside a non-hittable subtree stays off.
    fn on_capture(
        &mut self,
        event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if self.enabled || is_cleanup_event(event) {
            return EventOutcome::ignored();
        }
        if is_pointer_class_event(event) || matches!(event, InputEvent::PointerEntered { .. }) {
            return EventOutcome::stop();
        }
        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;
    use crate::component::primitives::{Empty, RectView};
    use crate::component::traits::Element;
    use crate::environment::Environment;
    use crate::input::{Key, KeyboardEvent, Modifiers, PhysicalKey};
    use crate::style::Color;

    fn mouse_press(x: f32, y: f32) -> InputEvent {
        InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x,
            y,
            modifiers: Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }
    }

    fn key_a_press() -> InputEvent {
        InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Character('a'),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: Some("a".to_string()),
            },
            timestamp: EventTimestamp::now(),
        }
    }

    /// A child element that always claims pointer events as handled, so the
    /// wrappers' suppression behavior is observable.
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
            Size::new(40.0, 30.0)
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
    fn disabled_swallows_mouse_events() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Disabled::new(EagerChild, true).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &mouse_press(5.0, 5.0),
            &EventContext::test_default(),
            bounds,
        );
        assert!(outcome.is_ignored());
    }

    #[test]
    fn disabled_swallows_keyboard_events() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Disabled::new(EagerChild, true).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &key_a_press(),
            &EventContext::test_default(),
            bounds,
        );
        assert!(outcome.is_ignored());
    }

    #[test]
    fn disabled_false_passes_events_through() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Disabled::new(EagerChild, false).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &mouse_press(5.0, 5.0),
            &EventContext::test_default(),
            bounds,
        );
        assert!(outcome.is_handled());
    }

    #[test]
    fn disabled_still_forwards_mouse_left_so_child_clears_hover() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Disabled::new(EagerChild, true).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseLeft {
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        // EagerChildElement claims handled() for any event, including MouseLeft.
        // The point of this test is that the wrapper *forwards* the event so the
        // child can react, rather than swallowing it.
        assert!(outcome.is_handled());
    }

    #[test]
    fn disabled_rebuild_toggles_state() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Disabled::new(EagerChild, false).build(&mut ctx);
        assert!(!element.is_disabled());

        Disabled::new(EagerChild, true).rebuild(&mut element, &mut ctx);
        assert!(element.is_disabled());
    }

    #[test]
    fn hidden_skips_render_but_keeps_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = RenderContext::new();

        let view = Hidden::new(RectView::filled(Color::RED).size(40.0, 30.0), true);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::new(40.0, 30.0), "layout must be preserved");

        Element::render(&element, &mut render_ctx, size);
        assert_eq!(render_ctx.len(), 0, "no primitives should be emitted");
    }

    #[test]
    fn hidden_false_renders_normally() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = RenderContext::new();

        let view = Hidden::new(RectView::filled(Color::RED).size(40.0, 30.0), false);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        Element::render(&element, &mut render_ctx, size);
        assert_eq!(render_ctx.len(), 1);
    }

    #[test]
    fn hidden_swallows_mouse_events() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Hidden::new(EagerChild, true).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &mouse_press(5.0, 5.0),
            &EventContext::test_default(),
            bounds,
        );
        assert!(outcome.is_ignored());
    }

    #[test]
    fn hidden_rebuild_toggles_render_state() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = RenderContext::new();

        let view = Hidden::new(RectView::filled(Color::RED).size(40.0, 30.0), false);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        Element::render(&element, &mut render_ctx, size);
        assert_eq!(render_ctx.len(), 1);

        Hidden::new(RectView::filled(Color::RED).size(40.0, 30.0), true)
            .rebuild(&mut element, &mut build_ctx);

        let mut render_ctx2 = RenderContext::new();
        Element::render(&element, &mut render_ctx2, size);
        assert_eq!(render_ctx2.len(), 0);
    }

    #[test]
    fn allows_hit_testing_false_ignores_direct_pointer_events() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = AllowsHitTesting::new(EagerChild, false).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &mouse_press(5.0, 5.0),
            &EventContext::test_default(),
            bounds,
        );
        assert!(outcome.is_ignored());
    }

    #[test]
    fn allows_hit_testing_false_lets_keyboard_events_through() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = AllowsHitTesting::new(EagerChild, false).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &key_a_press(),
            &EventContext::test_default(),
            bounds,
        );
        assert!(
            outcome.is_handled(),
            "keyboard events must still reach the child"
        );
    }

    #[test]
    fn allows_hit_testing_true_is_a_noop() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = AllowsHitTesting::new(EagerChild, true).build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 30.0);
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &mouse_press(5.0, 5.0),
            &EventContext::test_default(),
            bounds,
        );
        assert!(outcome.is_handled());
    }

    #[test]
    fn allows_hit_testing_renders_child() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = RenderContext::new();

        let view = AllowsHitTesting::new(RectView::filled(Color::BLUE).size(40.0, 30.0), false);
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        Element::render(&element, &mut render_ctx, size);
        assert_eq!(
            render_ctx.len(),
            1,
            "the child must still render even when hit-testing is disabled",
        );
    }

    #[test]
    fn build_passes_layout_size_through_for_empty_child() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = Disabled::new(Empty, true).build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::ZERO);
    }
}
