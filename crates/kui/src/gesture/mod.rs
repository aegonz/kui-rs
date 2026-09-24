//! Gesture recognition system.
//!
//! This module interprets low-level [`InputEvent`](crate::component::InputEvent)
//! streams into high-level [`Gesture`]s (tap, drag, long-press, …) by
//! running a unified press-lifecycle state machine inside
//! [`GestureArena`]. See [`crate::interaction`] for stateful tracking
//! such as focus, hover, pointer capture, and cursor state.
//!
//! # Architecture
//!
//! ```text
//! InputEvent (Mouse/Touch)
//!        │
//!        ▼
//! GestureArena         ── owns ──▶ PressLifecycleHandler (per-press)
//!  ├─ TapSequence (cross-press multi-tap counter)
//!  └─ PointerTracker (diagnostic position tracker)
//!        │
//!        ▼
//! Gesture (Tap, Press, Drag, LongPress)
//! ```
//!
//! `GestureArena` exclusively owns the per-press state machine and
//! cross-press tap sequencing. Widgets consume the emitted gestures; custom
//! interaction lifetimes use [`PointerSession`](crate::interaction::PointerSession)
//! instead of driving a second recognizer path.
//!
//! # Usage
//!
//! ```ignore
//! use kui::gesture::GestureArena;
//!
//! let mut arena = GestureArena::new();
//! for gesture in arena.process_event(&event) {
//!     match gesture {
//!         Gesture::Tap { position, count, .. } => handle_tap(position, count),
//!         Gesture::Drag { phase, delta, .. } => handle_drag(phase, delta),
//!         _ => {}
//!     }
//! }
//! ```

mod arena;
mod pointer;
mod recognizers;

pub use arena::GestureArena;
pub use pointer::{Pointer, PointerId, PointerTracker};

use std::time::Duration;

use crate::input::{Modifiers, MouseButton};
use crate::layout::Point;

/// A recognized gesture.
#[derive(Debug, Clone)]
pub enum Gesture {
    /// A tap gesture (quick press and release).
    Tap {
        /// Mouse button that completed the tap.
        button: MouseButton,
        /// Modifier chord captured by the initiating press.
        modifiers: Modifiers,
        /// Position of the tap.
        position: Point,
        /// Number of taps (1 = single, 2 = double, etc.).
        count: u8,
    },

    /// A press gesture.
    Press {
        /// The pointer being pressed.
        pointer_id: PointerId,
        /// Mouse button associated with the press.
        button: MouseButton,
        /// Modifier chord captured by the initiating press.
        modifiers: Modifiers,
        /// Current phase of the press.
        phase: PressPhase,
        /// Current position.
        position: Point,
    },

    /// A long press gesture.
    LongPress {
        /// Modifier chord captured by the initiating press.
        modifiers: Modifiers,
        /// Position of the long press.
        position: Point,
        /// Duration of the press.
        duration: Duration,
    },

    /// A drag gesture.
    Drag {
        /// The pointer being dragged.
        pointer_id: PointerId,
        /// Modifier chord captured by the initiating press.
        modifiers: Modifiers,
        /// Current phase of the drag.
        phase: DragPhase,
        /// Starting position of the drag.
        start: Point,
        /// Current position.
        current: Point,
        /// Delta since last event.
        delta: Point,
        /// Current velocity (units per second).
        velocity: Point,
    },
}

/// Phase of a drag gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragPhase {
    /// Drag just started.
    Started,
    /// Drag is in progress.
    Updated,
    /// Drag ended (released).
    Ended,
    /// Drag was cancelled.
    Cancelled,
}

/// Phase of a press gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressPhase {
    /// Press just started.
    Started,
    /// Press completed with a release before drag slop was exceeded.
    Ended,
    /// Press was cancelled, usually because drag slop was exceeded or input left the window.
    Cancelled,
}

/// Phase of a continuous gesture (pinch, rotate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GesturePhase {
    /// Gesture just started.
    Started,
    /// Gesture is in progress.
    Changed,
    /// Gesture ended.
    Ended,
    /// Gesture was cancelled.
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gesture_tap_debug() {
        let tap = Gesture::Tap {
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            position: Point::new(100.0, 200.0),
            count: 2,
        };
        let debug = format!("{:?}", tap);
        assert!(debug.contains("Tap"));
        assert!(debug.contains("100"));
        assert!(debug.contains("200"));
    }

    #[test]
    fn test_drag_phase() {
        assert_ne!(DragPhase::Started, DragPhase::Ended);
        assert_eq!(DragPhase::Updated, DragPhase::Updated);
    }

    #[test]
    fn test_press_phase() {
        assert_ne!(PressPhase::Started, PressPhase::Ended);
        assert_eq!(PressPhase::Cancelled, PressPhase::Cancelled);
    }

    #[test]
    fn test_gesture_phase() {
        assert_ne!(GesturePhase::Started, GesturePhase::Ended);
        assert_eq!(GesturePhase::Changed, GesturePhase::Changed);
    }
}
