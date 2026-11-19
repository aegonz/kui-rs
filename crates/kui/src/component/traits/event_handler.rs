//! `EventHandler` capability trait — split off from [`Element`].
//!
//! Most leaf elements do not handle events directly; the framework
//! routes events to elements that opt in. Elements that handle events
//! (target, capture, bubble, gesture, pointer signal) implement
//! `EventHandler` and return `Some(self)` from
//! [`Element::as_event_handler`](super::Element::as_event_handler) /
//! [`Element::as_event_handler_mut`](super::Element::as_event_handler_mut).

use std::time::Instant;

use crate::gesture::Gesture;
use crate::input::KeyboardEvent;
use crate::layout::{Point, Rect};

use super::events::{EventContext, EventInvalidation, EventOutcome};
use super::{InputEvent, PointerGestureEvent, PointerSignalEvent};

/// Result of asking a scroll container to reveal a descendant rectangle.
///
/// `content_translation` is the window-space movement applied to that
/// descendant. The focus router accumulates it while walking nested scroll
/// ancestors from inside out, so every ancestor sees the descendant's updated
/// position without requiring an intermediate layout pass.
#[derive(Debug, Clone, Copy)]
pub struct ScrollReveal {
    pub outcome: EventOutcome,
    pub content_translation: Point,
}

/// Event-handling capability trait.
///
/// Elements that consume input events implement this trait and the
/// projection on [`Element`](super::Element).
pub trait EventHandler: Send + 'static {
    /// Handle an event in the target phase.
    ///
    /// `ctx` carries the dispatch phase, target id, and current id (which
    /// equals the target id while routing the target phase). Handlers that
    /// need to claim pointer capture for themselves use
    /// [`EventOutcome::capture_current(ctx)`] to construct an outcome with
    /// an explicit element id.
    #[inline]
    fn on_event(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }

    /// Handle a stateless pointer signal — wheel / precision scroll.
    ///
    /// Pointer signals are routed via a separate deepest-to-root walk
    /// (NOT capture/target/bubble) and bypass the gesture arena and
    /// pointer capture. See ADR-015.
    #[inline]
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        EventOutcome::ignored()
    }

    /// Handle a stateful pointer gesture — trackpad pan/zoom with an
    /// explicit start / update / end-or-cancel lifecycle.
    ///
    /// Gestures are routed via a separate channel that latches to the
    /// initial target. Once `PanZoomStart` lands on a widget, every
    /// subsequent `PanZoomUpdate` goes to the same widget until
    /// `PanZoomEnd` or `PanZoomCancel` clears the latch — regardless of
    /// whether the cursor moves off the widget mid-gesture. Distinct from
    /// [`Self::on_pointer_signal`], which carries discrete scroll samples
    /// and re-hit-tests per event. See ADR-015.
    #[inline]
    fn on_pointer_gesture(&mut self, _event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        EventOutcome::ignored()
    }

    /// Observe continuous movement for the topmost passive-hover target.
    ///
    /// This is deliberately phase-less and returns only invalidation. Passive
    /// hover must remain independent of active target, pointer-capture, and
    /// pointer-session routing, and therefore cannot stop propagation, move
    /// focus, claim capture, or elect/end a session.
    #[inline]
    fn on_passive_hover_move(&mut self, _position: Point, _bounds: Rect) -> EventInvalidation {
        EventInvalidation::NONE
    }

    /// Apply the platform's default scrolling action for an otherwise
    /// unhandled keyboard event. The focus router tries scroll ancestors from
    /// nearest to outermost and stops at the first one that can move.
    #[inline]
    fn on_scroll_key(
        &mut self,
        _event: &KeyboardEvent,
        _timestamp: Instant,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }

    /// Reveal `target_bounds` inside this scroll container's
    /// `viewport_bounds`. Both rectangles are in window coordinates.
    #[inline]
    fn scroll_rect_into_view(
        &mut self,
        _target_bounds: Rect,
        _viewport_bounds: Rect,
        _timestamp: Instant,
    ) -> Option<ScrollReveal> {
        None
    }

    /// Handle an event in the capture phase.
    #[inline]
    fn on_capture(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }

    /// Handle an event in the bubble phase.
    #[inline]
    fn on_bubble(
        &mut self,
        _event: &InputEvent,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }

    /// Handle a recognized gesture.
    #[inline]
    fn on_gesture(
        &mut self,
        _gesture: &Gesture,
        _ctx: &EventContext,
        _bounds: Rect,
    ) -> EventOutcome {
        EventOutcome::ignored()
    }
}
