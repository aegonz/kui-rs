//! Host orchestrator for press-derived gestures.
//!
//! [`GestureArena`] is the dispatcher-side owner of the
//! [`PressLifecycleHandler`](super::recognizers::PressLifecycleHandler)
//! and its companion [`TapSequence`](super::recognizers::TapSequence).
//! It receives raw [`InputEvent`]s, drives the handler through its
//! per-press lifecycle, and returns the [`Gesture`]s the handler
//! emitted.
//!
//! "Arena" denotes its ownership of press resolution: it coordinates the
//! active lifecycle, cross-press tap sequence, thresholds, and pointer tracker
//! behind one dispatcher surface.
//!
//! # Lifecycle
//!
//! 1. On `MouseButton{pressed:true}` the arena instantiates a new
//!    [`PressLifecycleHandler`]. The handler's constructor queues the
//!    [`PressPhase::Started`] gesture so the arena can return it on
//!    the same event.
//! 2. On `MouseMoved` the arena forwards `(position, instant)` to
//!    [`PressLifecycleHandler::process_move`] and drains the queue.
//! 3. On matching `MouseButton{pressed:false}` the arena drives
//!    [`PressLifecycleHandler::process_release`] with the shared
//!    [`TapSequence`] so the tap count survives the press boundary,
//!    then drops the handler.
//! 4. On `MouseLeft` the arena drives [`process_cancel`] and drops the
//!    handler. The host calls [`GestureArena::reset`] at broader ownership
//!    boundaries such as window blur and exclusive-session promotion, which
//!    also clears cross-press tap state and pointer tracking.
//!
//! The current input policy permits one active press lifecycle. A second
//! press is ignored while that lifecycle is active; the current handler
//! remains its owner until release or cancellation.

use crate::component::InputEvent;
use crate::input::{Modifiers, MouseButton};
use crate::layout::Point;
use smallvec::SmallVec;

use super::Gesture;
use super::pointer::{PointerId, PointerTracker};
use super::recognizers::{PressLifecycleHandler, RecognizerConfig, TapSequence};

/// Host orchestrator for the press-lifecycle state machine.
pub struct GestureArena {
    /// Current in-flight press handler, if any.
    active: Option<PressLifecycleHandler>,
    /// Cross-press multi-tap state (survives the handler).
    tap_sequence: TapSequence,
    /// Recognizer thresholds. Cloned into each new handler.
    config: RecognizerConfig,
    /// Position / press tracker. Maintained for diagnostic inspection
    /// via [`Self::tracker`]; not consulted by the state machine.
    tracker: PointerTracker,
}

impl Default for GestureArena {
    fn default() -> Self {
        Self::new()
    }
}

impl GestureArena {
    /// Create an arena with default thresholds.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: None,
            tap_sequence: TapSequence::default(),
            config: RecognizerConfig::default(),
            tracker: PointerTracker::new(),
        }
    }

    /// Process an input event. Returns any [`Gesture`]s the press
    /// lifecycle emitted in response.
    pub fn process_event(&mut self, event: &InputEvent) -> SmallVec<[Gesture; 2]> {
        self.update_tracker(event);
        match event {
            InputEvent::MouseButton {
                button,
                pressed: true,
                modifiers,
                x,
                y,
                timestamp,
                ..
            } => self.on_press(*button, *modifiers, Point::new(*x, *y), timestamp.instant),
            InputEvent::MouseMoved { x, y, timestamp } => {
                self.on_move(Point::new(*x, *y), timestamp.instant)
            }
            InputEvent::MouseButton {
                button,
                pressed: false,
                x,
                y,
                timestamp,
                ..
            } => self.on_release(*button, Point::new(*x, *y), timestamp.instant),
            InputEvent::MouseLeft { .. } => self.on_cancel(),
            _ => SmallVec::new(),
        }
    }

    /// Reset the entire arena: drop the in-flight handler, clear the
    /// multi-tap counter, and clear the tracker.
    pub fn reset(&mut self) {
        self.active = None;
        self.tap_sequence.clear();
        self.tracker.clear();
    }

    /// Cancel the in-flight press lifecycle (if any), returning the
    /// cancel gestures it emitted ([`Gesture::Drag`]
    /// [`DragPhase::Cancelled`](super::DragPhase::Cancelled) and/or
    /// [`Gesture::Press`]
    /// [`PressPhase::Cancelled`](super::PressPhase::Cancelled)) so the
    /// caller can deliver them. Same state transition as the
    /// `MouseLeft` cancel; used by the dispatcher when the latched
    /// gesture target became unreachable mid-interaction (audit G2) —
    /// the press lifecycle must end so the next press is not swallowed
    /// by the stale one.
    pub fn cancel_active_press(&mut self) -> SmallVec<[Gesture; 2]> {
        self.on_cancel()
    }

    /// The wall-clock instant the active press's long-press becomes
    /// due, or `None` when no press is active or the long-press has
    /// already fired / been poisoned. The host arms a one-shot
    /// deadline timer at this instant (audit G3) so a stationary hold
    /// — which produces zero `MouseMoved` events — still fires.
    #[must_use]
    pub fn long_press_deadline(&self) -> Option<std::time::Instant> {
        self.active
            .as_ref()
            .and_then(PressLifecycleHandler::long_press_deadline)
    }

    /// Evaluate the active press's long-press rule at `now` and return
    /// any gestures emitted — the deadline-pump driver for stationary
    /// holds (audit G3). Slop is re-checked at fire time; a press that
    /// wandered past `long_press_max_distance` is poisoned instead.
    /// No-op (empty) when no press is active or the long-press already
    /// fired / poisoned.
    pub fn fire_due_long_press(&mut self, now: std::time::Instant) -> SmallVec<[Gesture; 2]> {
        let Some(handler) = self.active.as_mut() else {
            return SmallVec::new();
        };
        handler.evaluate_long_press(now);
        handler.drain_pending()
    }

    /// Override the ACTIVE press's long-press threshold with a
    /// per-element duration (audit G3 — honors
    /// `LongPressable::duration`). The override lives on the press's
    /// own config copy; the arena's defaults are untouched for the
    /// next press. No-op when no press is active.
    pub fn override_long_press_duration(&mut self, duration: std::time::Duration) {
        if let Some(handler) = self.active.as_mut() {
            handler.override_long_press_duration(duration);
        }
    }

    /// Diagnostic access to the pointer tracker (e.g. for tests that
    /// inspect the press count). The tracker is no longer consulted by
    /// gesture recognition — the state machine holds its own position
    /// state — but the tracker is preserved for any callers that
    /// observe pointer state through it.
    #[must_use]
    pub fn tracker(&self) -> &PointerTracker {
        &self.tracker
    }

    /// Diagnostic accessor: are we currently inside a press lifecycle?
    #[must_use]
    pub fn has_active_press(&self) -> bool {
        self.active.is_some()
    }

    fn on_press(
        &mut self,
        button: MouseButton,
        modifiers: Modifiers,
        position: Point,
        instant: std::time::Instant,
    ) -> SmallVec<[Gesture; 2]> {
        if self.active.is_some() {
            // The current policy admits one active press lifecycle; a second
            // press cannot preempt its owner.
            return SmallVec::new();
        }
        let mut handler =
            PressLifecycleHandler::new(button, modifiers, position, instant, self.config);
        let gestures = handler.drain_pending();
        self.active = Some(handler);
        gestures
    }

    fn on_move(&mut self, position: Point, instant: std::time::Instant) -> SmallVec<[Gesture; 2]> {
        let Some(handler) = self.active.as_mut() else {
            return SmallVec::new();
        };
        handler.process_move(position, instant);
        handler.drain_pending()
    }

    fn on_release(
        &mut self,
        button: MouseButton,
        position: Point,
        instant: std::time::Instant,
    ) -> SmallVec<[Gesture; 2]> {
        let mut handler = match self.active.take() {
            Some(handler) if handler.button() == button => handler,
            Some(other) => {
                // A release for a button we didn't track — put the
                // active handler back and ignore.
                self.active = Some(other);
                return SmallVec::new();
            }
            None => return SmallVec::new(),
        };
        handler.process_release(position, instant, &mut self.tap_sequence);
        handler.drain_pending()
    }

    fn on_cancel(&mut self) -> SmallVec<[Gesture; 2]> {
        let Some(mut handler) = self.active.take() else {
            return SmallVec::new();
        };
        handler.process_cancel();
        self.tap_sequence.clear();
        handler.drain_pending()
    }

    fn update_tracker(&mut self, event: &InputEvent) {
        match event {
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                timestamp,
                ..
            } => {
                let position = Point::new(*x, *y);
                let pointer_id = PointerId::mouse_button(*button);
                if *pressed {
                    self.tracker
                        .press_at(pointer_id, position, timestamp.instant);
                } else {
                    self.tracker.release_at(pointer_id, timestamp.instant);
                }
            }
            InputEvent::MouseMoved { x, y, timestamp } => {
                self.tracker.update_position_at(
                    PointerId::MOUSE,
                    Point::new(*x, *y),
                    timestamp.instant,
                );
            }
            InputEvent::MouseLeft { .. } => {
                self.tracker.remove(PointerId::MOUSE);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::EventTimestamp;
    use crate::gesture::{DragPhase, PressPhase};
    use crate::input::Modifiers;
    use std::time::Duration;

    fn mouse_press(x: f32, y: f32) -> InputEvent {
        mouse_press_with(x, y, Modifiers::default())
    }

    fn mouse_press_with(x: f32, y: f32, modifiers: Modifiers) -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            modifiers,
            timestamp: EventTimestamp::now(),
        }
    }

    fn mouse_release(x: f32, y: f32) -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: false,
            x,
            y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }
    }

    fn mouse_move(x: f32, y: f32) -> InputEvent {
        InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::now(),
        }
    }

    #[test]
    fn empty_event_outside_press_lifecycle_emits_nothing() {
        let mut arena = GestureArena::new();
        let gestures = arena.process_event(&mouse_move(10.0, 10.0));
        assert!(gestures.is_empty());
    }

    #[test]
    fn press_emits_press_started() {
        let mut arena = GestureArena::new();
        let gestures = arena.process_event(&mouse_press(100.0, 100.0));
        assert!(matches!(
            gestures.as_slice(),
            [Gesture::Press {
                phase: PressPhase::Started,
                ..
            }]
        ));
        assert!(arena.has_active_press());
    }

    #[test]
    fn quick_release_emits_press_ended_and_tap() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        let gestures = arena.process_event(&mouse_release(100.0, 100.0));
        assert!(gestures.iter().any(|gesture| matches!(
            gesture,
            Gesture::Press {
                phase: PressPhase::Ended,
                ..
            }
        )));
        assert!(
            gestures
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { .. }))
        );
        assert!(!arena.has_active_press());
    }

    #[test]
    fn initiating_modifier_chord_survives_press_and_tap_lifecycle() {
        let chord = Modifiers {
            shift: true,
            control: true,
            alt: false,
            super_key: true,
        };
        let mut arena = GestureArena::new();
        let started = arena.process_event(&mouse_press_with(100.0, 100.0, chord));
        assert!(matches!(
            started.as_slice(),
            [Gesture::Press {
                modifiers,
                phase: PressPhase::Started,
                ..
            }] if *modifiers == chord
        ));

        let released = arena.process_event(&mouse_release(100.0, 100.0));
        assert!(matches!(
            released.as_slice(),
            [
                Gesture::Press {
                    modifiers: press_modifiers,
                    phase: PressPhase::Ended,
                    ..
                },
                Gesture::Tap {
                    modifiers: tap_modifiers,
                    count: 1,
                    ..
                }
            ] if *press_modifiers == chord && *tap_modifiers == chord
        ));
    }

    #[test]
    fn initiating_modifier_chord_survives_every_drag_phase() {
        let chord = Modifiers {
            shift: true,
            control: false,
            alt: true,
            super_key: false,
        };
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press_with(100.0, 100.0, chord));
        let started = arena.process_event(&mouse_move(120.0, 100.0));
        assert!(started.iter().all(|gesture| match gesture {
            Gesture::Press { modifiers, .. } | Gesture::Drag { modifiers, .. } => {
                *modifiers == chord
            }
            Gesture::Tap { .. } | Gesture::LongPress { .. } => false,
        }));
        let ended = arena.process_event(&mouse_release(120.0, 100.0));
        assert!(matches!(
            ended.as_slice(),
            [Gesture::Drag {
                modifiers,
                phase: DragPhase::Ended,
                ..
            }] if *modifiers == chord
        ));
    }

    #[test]
    fn initiating_modifier_chord_survives_stationary_long_press() {
        let chord = Modifiers {
            shift: false,
            control: true,
            alt: true,
            super_key: false,
        };
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press_with(100.0, 100.0, chord));
        let deadline = arena.long_press_deadline().expect("deadline armed");
        let due = arena.fire_due_long_press(deadline);
        assert!(matches!(
            due.as_slice(),
            [Gesture::LongPress { modifiers, .. }] if *modifiers == chord
        ));
    }

    #[test]
    fn intervening_drag_cancel_resets_the_multi_tap_sequence() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        let first = arena.process_event(&mouse_release(100.0, 100.0));
        assert!(
            first
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { count: 1, .. }))
        );

        arena.process_event(&mouse_press(100.0, 100.0));
        arena.process_event(&mouse_move(120.0, 100.0));
        arena.process_event(&InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        });

        arena.process_event(&mouse_press(100.0, 100.0));
        let after_cancel = arena.process_event(&mouse_release(100.0, 100.0));
        assert!(
            after_cancel
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { count: 1, .. }))
        );
    }

    #[test]
    fn drag_cancels_press_and_suppresses_tap() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));

        let gestures = arena.process_event(&mouse_move(120.0, 100.0));
        assert!(gestures.iter().any(|gesture| matches!(
            gesture,
            Gesture::Press {
                phase: PressPhase::Cancelled,
                ..
            }
        )));
        assert!(gestures.iter().any(|gesture| matches!(
            gesture,
            Gesture::Drag {
                phase: DragPhase::Started,
                ..
            }
        )));

        let gestures = arena.process_event(&mouse_release(120.0, 100.0));
        assert!(gestures.iter().all(|gesture| {
            !matches!(gesture, Gesture::Tap { .. })
                && !matches!(
                    gesture,
                    Gesture::Press {
                        phase: PressPhase::Ended,
                        ..
                    }
                )
        }));
        assert!(gestures.iter().any(|gesture| matches!(
            gesture,
            Gesture::Drag {
                phase: DragPhase::Ended,
                ..
            }
        )));
    }

    #[test]
    fn tracker_records_press_state_for_diagnostics() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        assert_eq!(arena.tracker().pressed_count(), 1);
        arena.process_event(&mouse_release(100.0, 100.0));
        assert_eq!(arena.tracker().pressed_count(), 0);
    }

    #[test]
    fn reset_drops_active_press_and_clears_tap_history() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        assert!(arena.has_active_press());

        arena.reset();
        assert!(!arena.has_active_press());
        assert_eq!(arena.tracker().pressed_count(), 0);
    }

    #[test]
    fn mouse_left_during_press_cancels_lifecycle() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        arena.process_event(&mouse_move(120.0, 100.0)); // start a drag

        let gestures = arena.process_event(&InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        });
        assert!(gestures.iter().any(|gesture| matches!(
            gesture,
            Gesture::Drag {
                phase: DragPhase::Cancelled,
                ..
            }
        )));
        assert!(!arena.has_active_press());
    }

    #[test]
    fn second_press_while_active_does_not_preempt() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        let _ = arena.process_event(&mouse_press(200.0, 200.0));
        assert!(arena.has_active_press());
    }

    #[test]
    fn release_for_unmatched_button_is_ignored() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        let gestures = arena.process_event(&InputEvent::MouseButton {
            button: MouseButton::Right,
            pressed: false,
            x: 100.0,
            y: 100.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        });
        assert!(gestures.is_empty());
        assert!(arena.has_active_press());
    }

    // ----------------------------------------------------------------
    // Long-press deadline lifecycle (audit G3): the deadline is SET by
    // a press and symmetrically CLEARED by every exit from the press
    // lifecycle — release, cancel, slop-poisoning, and the fire itself.
    // ----------------------------------------------------------------

    #[test]
    fn long_press_deadline_is_set_by_press_and_cleared_by_release() {
        let mut arena = GestureArena::new();
        assert!(arena.long_press_deadline().is_none());

        arena.process_event(&mouse_press(100.0, 100.0));
        assert!(
            arena.long_press_deadline().is_some(),
            "an active press must expose its long-press deadline"
        );

        arena.process_event(&mouse_release(100.0, 100.0));
        assert!(
            arena.long_press_deadline().is_none(),
            "release ends the press lifecycle; the deadline must clear with it"
        );
    }

    #[test]
    fn long_press_deadline_is_cleared_by_cancel() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        assert!(arena.long_press_deadline().is_some());

        arena.process_event(&InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        });
        assert!(arena.long_press_deadline().is_none());
    }

    #[test]
    fn long_press_deadline_is_cleared_by_slop_poisoning() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        assert!(arena.long_press_deadline().is_some());

        // 20 px exceeds long_press_max_distance (5 px default).
        arena.process_event(&mouse_move(120.0, 100.0));
        assert!(
            arena.long_press_deadline().is_none(),
            "a poisoned long-press has no deadline; the host must not keep \
             a timer armed for it"
        );
        assert!(arena.has_active_press(), "the press itself continues");
    }

    #[test]
    fn fire_due_long_press_emits_exactly_once_on_a_stationary_hold() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        let deadline = arena.long_press_deadline().expect("deadline armed");

        // Not yet due: nothing fires.
        let early = arena.fire_due_long_press(deadline - Duration::from_millis(1));
        assert!(early.is_empty(), "before the deadline nothing fires");
        assert!(arena.long_press_deadline().is_some());

        // Due, with ZERO mouse moves: the long-press fires.
        let due = arena.fire_due_long_press(deadline);
        assert!(
            matches!(due.as_slice(), [Gesture::LongPress { .. }]),
            "a stationary hold must fire LongPress at the deadline; got {due:?}"
        );
        assert!(
            arena.long_press_deadline().is_none(),
            "the fire consumes the deadline"
        );

        // One-shot: a later evaluation emits nothing more.
        let again = arena.fire_due_long_press(deadline + Duration::from_secs(1));
        assert!(again.is_empty(), "long-press fires exactly once per press");
    }

    #[test]
    fn override_long_press_duration_moves_the_deadline_for_this_press_only() {
        let mut arena = GestureArena::new();
        arena.process_event(&mouse_press(100.0, 100.0));
        let default_deadline = arena.long_press_deadline().expect("deadline armed");

        arena.override_long_press_duration(Duration::from_millis(100));
        let overridden = arena.long_press_deadline().expect("deadline still armed");
        assert!(
            overridden < default_deadline,
            "a shorter per-element duration must pull the deadline earlier"
        );

        // The override is per-press: the next press reverts to default.
        arena.process_event(&mouse_release(100.0, 100.0));
        arena.process_event(&mouse_press(100.0, 100.0));
        let next = arena.long_press_deadline().expect("deadline armed");
        assert!(
            next > overridden,
            "the override must not leak into the next press's config"
        );
    }
}
