//! Press-lifecycle gesture recognition owned by the host [`GestureArena`].
//!
//! # Shape
//!
//! One handler — [`PressLifecycleHandler`] — runs all four state
//! machines for the current press. Cross-press state (multi-tap
//! counter) lives in [`TapSequence`] on the host
//! ([`GestureArena`](super::GestureArena)). The arena is the sole recognizer
//! owner, preserving event timestamps and cross-press tap state. Widget-owned
//! interactions use the separate pointer-session API.
//!
//! Configuration thresholds live on [`RecognizerConfig`] so individual
//! gestures can be tuned without re-plumbing the call site.

use std::time::{Duration, Instant};

use smallvec::SmallVec;

use crate::input::{Modifiers, MouseButton};
use crate::layout::Point;

use super::{DragPhase, Gesture, PointerId, PressPhase};

/// Tuning thresholds for the press-lifecycle state machine.
///
/// Defaults provide platform-neutral mouse/touch thresholds.
#[derive(Debug, Clone, Copy)]
pub(super) struct RecognizerConfig {
    /// Maximum press duration that still counts as a tap.
    pub max_tap_duration: Duration,
    /// Maximum drag distance that still counts as a tap.
    pub max_tap_distance: f32,
    /// Maximum gap between consecutive taps that still counts as
    /// multi-tap (double/triple).
    pub max_multi_tap_interval: Duration,
    /// Drag distance at which a still-running press cancels.
    pub max_press_distance: f32,
    /// Minimum drag distance before the drag phase begins.
    pub min_drag_distance: f32,
    /// Minimum press duration before a long-press fires.
    pub long_press_min_duration: Duration,
    /// Maximum drag distance that still permits a long-press to fire.
    pub long_press_max_distance: f32,
}

impl Default for RecognizerConfig {
    fn default() -> Self {
        Self {
            max_tap_duration: Duration::from_millis(300),
            max_tap_distance: 10.0,
            max_multi_tap_interval: Duration::from_millis(300),
            max_press_distance: 5.0,
            min_drag_distance: 5.0,
            long_press_min_duration: Duration::from_millis(500),
            long_press_max_distance: 5.0,
        }
    }
}

/// Cross-press tap counter for multi-tap (double / triple click).
///
/// Persists between presses because a second tap within
/// [`RecognizerConfig::max_multi_tap_interval`] of a previous tap
/// increments the count instead of starting a fresh sequence. Owned
/// by [`GestureArena`](super::GestureArena), passed by mutable
/// reference into the handler on each release.
#[derive(Debug, Default, Clone)]
pub(super) struct TapSequence {
    last_tap_time: Option<Instant>,
    last_tap_position: Option<Point>,
    last_button: Option<MouseButton>,
    last_modifiers: Option<Modifiers>,
    count: u8,
}

impl TapSequence {
    /// Record a tap and return its count in the current sequence.
    ///
    /// A tap is a continuation of the previous sequence when both the
    /// inter-tap delay and the inter-tap distance are within the
    /// configured tolerances; otherwise the count resets to 1.
    fn record_tap(
        &mut self,
        button: MouseButton,
        modifiers: Modifiers,
        position: Point,
        now: Instant,
        max_multi_tap_interval: Duration,
        max_tap_distance: f32,
    ) -> u8 {
        let continues_sequence = match (self.last_tap_time, self.last_tap_position) {
            (Some(prev_time), Some(prev_pos)) => {
                now.duration_since(prev_time) <= max_multi_tap_interval
                    && distance(position, prev_pos) <= max_tap_distance
                    && self.last_button == Some(button)
                    && self.last_modifiers == Some(modifiers)
            }
            _ => false,
        };

        if continues_sequence {
            self.count = self.count.saturating_add(1);
        } else {
            self.count = 1;
        }
        self.last_tap_time = Some(now);
        self.last_tap_position = Some(position);
        self.last_button = Some(button);
        self.last_modifiers = Some(modifiers);
        self.count
    }

    /// Reset cross-press state (used by [`GestureArena::reset`]).
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Per-press state machine: emits [`Gesture::Press`], [`Gesture::Drag`],
/// [`Gesture::LongPress`], and [`Gesture::Tap`] events in response to
/// move / release / cancel callbacks.
///
/// One instance per press. The handler is constructed on
/// `MouseButton{pressed:true}` and dropped when the press ends. Cross-
/// press state (multi-tap count) is threaded in via [`TapSequence`].
///
/// # Emitted gestures
///
/// Constructor emits [`Gesture::Press`] with [`PressPhase::Started`].
///
/// [`process_move`](Self::process_move):
/// - Emits [`Gesture::Press`] [`PressPhase::Cancelled`] when drag
///   distance crosses [`RecognizerConfig::max_press_distance`].
/// - Emits [`Gesture::LongPress`] exactly once, when the press has been
///   held for [`RecognizerConfig::long_press_min_duration`] and drag
///   distance is still within
///   [`RecognizerConfig::long_press_max_distance`].
/// - Emits [`Gesture::Drag`] [`DragPhase::Started`] on first move past
///   [`RecognizerConfig::min_drag_distance`], then
///   [`DragPhase::Updated`] on every move thereafter.
///
/// [`process_release`](Self::process_release):
/// - Emits [`Gesture::Drag`] [`DragPhase::Ended`] if a drag was active.
/// - Emits [`Gesture::Press`] [`PressPhase::Ended`] if the press was
///   still active (not cancelled).
/// - Emits [`Gesture::Tap`] if release was within the tap duration and
///   distance tolerances. Tap count comes from [`TapSequence`].
///
/// [`process_cancel`](Self::process_cancel):
/// - Emits [`DragPhase::Cancelled`] if drag active and
///   [`PressPhase::Cancelled`] if press active. Never emits Tap.
pub(super) struct PressLifecycleHandler {
    button: MouseButton,
    modifiers: Modifiers,
    pointer_id: PointerId,
    start_position: Point,
    last_position: Point,
    last_event_time: Instant,
    started_at: Instant,
    press_active: bool,
    drag_active: bool,
    long_press_fired_or_poisoned: bool,
    velocity: Point,
    config: RecognizerConfig,
    // One input sample emits at most two lifecycle gestures (for example,
    // Press::Cancelled followed by Drag::Started). Keep that protocol bound
    // inline so steady-state pointer moves never allocate.
    pending: SmallVec<[Gesture; 2]>,
}

impl PressLifecycleHandler {
    /// Construct a handler for a fresh press and queue the
    /// [`PressPhase::Started`] gesture.
    #[must_use]
    pub(super) fn new(
        button: MouseButton,
        modifiers: Modifiers,
        start_position: Point,
        started_at: Instant,
        config: RecognizerConfig,
    ) -> Self {
        let pointer_id = PointerId::mouse_button(button);
        let mut handler = Self {
            button,
            modifiers,
            pointer_id,
            start_position,
            last_position: start_position,
            last_event_time: started_at,
            started_at,
            press_active: true,
            drag_active: false,
            long_press_fired_or_poisoned: false,
            velocity: Point::ZERO,
            config,
            pending: SmallVec::new(),
        };
        handler.pending.push(Gesture::Press {
            pointer_id,
            button,
            modifiers,
            phase: PressPhase::Started,
            position: start_position,
        });
        handler
    }

    /// The mouse button that opened this press.
    #[inline]
    #[must_use]
    pub(super) const fn button(&self) -> MouseButton {
        self.button
    }

    /// Drain any queued [`Gesture`]s emitted since the last drain.
    pub(super) fn drain_pending(&mut self) -> SmallVec<[Gesture; 2]> {
        std::mem::take(&mut self.pending)
    }

    /// Drive the state machine forward on a pointer-move at `position`.
    pub(super) fn process_move(&mut self, position: Point, now: Instant) {
        let delta = Point::new(
            position.x - self.last_position.x,
            position.y - self.last_position.y,
        );
        let dt = now
            .saturating_duration_since(self.last_event_time)
            .as_secs_f32();
        if dt > 0.0 {
            self.velocity = Point::new(delta.x / dt, delta.y / dt);
        }
        self.last_position = position;
        self.last_event_time = now;

        let drag_distance = self.drag_distance();

        // Press cancellation: crossing drag slop poisons the press
        // recogniser before the drag has formally started, so the
        // press fires Cancelled before Drag fires Started in the
        // same event burst.
        if self.press_active && drag_distance >= self.config.max_press_distance {
            self.press_active = false;
            self.pending.push(Gesture::Press {
                pointer_id: self.pointer_id,
                button: self.button,
                modifiers: self.modifiers,
                phase: PressPhase::Cancelled,
                position,
            });
        }

        // Long-press: shared deadline evaluation (also driven by the
        // host's wall-clock deadline pump for stationary holds —
        // audit G3). Fires once past the duration threshold provided
        // slop hasn't been exceeded; exceeding slop first poisons it.
        self.evaluate_long_press(now);

        // Drag recognition is intentionally primary-button only.
        if self.drag_active {
            self.pending.push(Gesture::Drag {
                pointer_id: self.pointer_id,
                modifiers: self.modifiers,
                phase: DragPhase::Updated,
                start: self.start_position,
                current: position,
                delta,
                velocity: self.velocity,
            });
        } else if self.button == MouseButton::Left && drag_distance >= self.config.min_drag_distance
        {
            self.drag_active = true;
            self.pending.push(Gesture::Drag {
                pointer_id: self.pointer_id,
                modifiers: self.modifiers,
                phase: DragPhase::Started,
                start: self.start_position,
                current: position,
                delta,
                velocity: self.velocity,
            });
        }
    }

    /// Drive the state machine to a clean release. Emits Drag::Ended,
    /// Press::Ended, and/or Tap as appropriate. Tap count is fetched
    /// from the host-owned [`TapSequence`].
    pub(super) fn process_release(
        &mut self,
        position: Point,
        now: Instant,
        tap_sequence: &mut TapSequence,
    ) {
        let delta = Point::new(
            position.x - self.last_position.x,
            position.y - self.last_position.y,
        );
        self.last_position = position;

        if self.drag_active {
            self.pending.push(Gesture::Drag {
                pointer_id: self.pointer_id,
                modifiers: self.modifiers,
                phase: DragPhase::Ended,
                start: self.start_position,
                current: position,
                delta,
                velocity: self.velocity,
            });
            self.drag_active = false;
        }

        if self.press_active {
            self.pending.push(Gesture::Press {
                pointer_id: self.pointer_id,
                button: self.button,
                modifiers: self.modifiers,
                phase: PressPhase::Ended,
                position,
            });
            self.press_active = false;
        }

        let duration = self.press_duration_at(now);
        let drag_dist = self.drag_distance();
        if duration <= self.config.max_tap_duration && drag_dist <= self.config.max_tap_distance {
            let count = tap_sequence.record_tap(
                self.button,
                self.modifiers,
                position,
                now,
                self.config.max_multi_tap_interval,
                self.config.max_tap_distance,
            );
            self.pending.push(Gesture::Tap {
                button: self.button,
                modifiers: self.modifiers,
                position,
                count,
            });
        } else {
            tap_sequence.clear();
        }
    }

    /// Evaluate the long-press rule at `now`: fire exactly once when
    /// the press has been held for
    /// [`RecognizerConfig::long_press_min_duration`] with drag distance
    /// still within [`RecognizerConfig::long_press_max_distance`];
    /// poison (never fire) once slop is exceeded.
    ///
    /// Two drivers share this evaluation (audit G3): every
    /// [`Self::process_move`], and the host's wall-clock deadline pump
    /// — a stationary hold produces zero moves, so without the
    /// deadline driver `Gesture::LongPress` never fired at rest. The
    /// slop re-check at fire time keeps the two drivers equivalent: a
    /// deadline that elapses after the pointer wandered must not fire.
    pub(super) fn evaluate_long_press(&mut self, now: Instant) {
        if self.long_press_fired_or_poisoned {
            return;
        }
        if self.drag_distance() > self.config.long_press_max_distance {
            self.long_press_fired_or_poisoned = true;
            return;
        }
        let duration = self.press_duration_at(now);
        if duration >= self.config.long_press_min_duration {
            self.long_press_fired_or_poisoned = true;
            self.pending.push(Gesture::LongPress {
                modifiers: self.modifiers,
                position: self.last_position,
                duration,
            });
        }
    }

    /// The wall-clock instant at which the long-press becomes due, or
    /// `None` once it has fired or been poisoned (slop exceeded). The
    /// host arms its one-shot deadline timer at this instant.
    #[must_use]
    pub(super) fn long_press_deadline(&self) -> Option<Instant> {
        (!self.long_press_fired_or_poisoned)
            .then(|| self.started_at + self.config.long_press_min_duration)
    }

    /// Override this press's long-press threshold with the element's
    /// configured duration (audit G3 — `LongPressable::duration` was
    /// dead config). Per-press: the config is this handler's own copy,
    /// so the arena's defaults are untouched for the next press.
    pub(super) fn override_long_press_duration(&mut self, duration: Duration) {
        self.config.long_press_min_duration = duration;
    }

    /// Drive the state machine to a cancelled exit (e.g. pointer left
    /// the window or window blurred). Emits Drag::Cancelled and/or
    /// Press::Cancelled but never Tap.
    pub(super) fn process_cancel(&mut self) {
        if self.drag_active {
            self.pending.push(Gesture::Drag {
                pointer_id: self.pointer_id,
                modifiers: self.modifiers,
                phase: DragPhase::Cancelled,
                start: self.start_position,
                current: self.last_position,
                delta: Point::ZERO,
                velocity: Point::ZERO,
            });
            self.drag_active = false;
        }
        if self.press_active {
            self.pending.push(Gesture::Press {
                pointer_id: self.pointer_id,
                button: self.button,
                modifiers: self.modifiers,
                phase: PressPhase::Cancelled,
                position: self.last_position,
            });
            self.press_active = false;
        }
    }

    fn drag_distance(&self) -> f32 {
        distance(self.last_position, self.start_position)
    }

    fn press_duration_at(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started_at)
    }
}

fn distance(a: Point, b: Point) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx.hypot(dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time_after(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    fn left_press_handler(start: Instant, position: Point) -> PressLifecycleHandler {
        PressLifecycleHandler::new(
            MouseButton::Left,
            Modifiers::default(),
            position,
            start,
            RecognizerConfig::default(),
        )
    }

    #[test]
    fn construction_emits_press_started() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(10.0, 10.0));
        let drained = handler.drain_pending();
        assert_eq!(drained.len(), 1);
        assert!(matches!(
            drained[0],
            Gesture::Press {
                phase: PressPhase::Started,
                ..
            }
        ));
    }

    #[test]
    fn quick_release_within_slop_emits_press_ended_and_tap() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(10.0, 10.0));
        let _ = handler.drain_pending();
        let mut tap_seq = TapSequence::default();
        handler.process_release(Point::new(11.0, 10.0), time_after(start, 50), &mut tap_seq);

        let drained = handler.drain_pending();
        assert_eq!(drained.len(), 2);
        assert!(matches!(
            drained[0],
            Gesture::Press {
                phase: PressPhase::Ended,
                ..
            }
        ));
        assert!(matches!(drained[1], Gesture::Tap { count: 1, .. }));
    }

    #[test]
    fn release_outside_distance_or_duration_does_not_emit_tap() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(10.0, 10.0));
        let _ = handler.drain_pending();
        let mut tap_seq = TapSequence::default();
        // Far past max_tap_distance:
        handler.process_release(Point::new(100.0, 10.0), time_after(start, 50), &mut tap_seq);
        let drained = handler.drain_pending();
        assert!(
            !drained
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { .. })),
            "release past tap distance must not emit Tap; got {drained:?}",
        );
    }

    #[test]
    fn move_past_press_slop_cancels_press_and_starts_drag() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(100.0, 100.0));
        let _ = handler.drain_pending();

        handler.process_move(Point::new(120.0, 100.0), time_after(start, 16));
        let drained = handler.drain_pending();

        assert!(drained.iter().any(|gesture| matches!(
            gesture,
            Gesture::Press {
                phase: PressPhase::Cancelled,
                ..
            }
        )));
        assert!(drained.iter().any(|gesture| matches!(
            gesture,
            Gesture::Drag {
                phase: DragPhase::Started,
                ..
            }
        )));
    }

    #[test]
    fn move_below_drag_threshold_does_not_emit_drag() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(100.0, 100.0));
        let _ = handler.drain_pending();

        handler.process_move(Point::new(102.0, 100.0), time_after(start, 16));
        let drained = handler.drain_pending();
        assert!(
            !drained
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Drag { .. })),
        );
    }

    #[test]
    fn drag_release_emits_drag_ended_and_no_tap() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(0.0, 0.0));
        let _ = handler.drain_pending();
        handler.process_move(Point::new(20.0, 0.0), time_after(start, 16));
        let _ = handler.drain_pending();

        let mut tap_seq = TapSequence::default();
        handler.process_release(Point::new(20.0, 0.0), time_after(start, 32), &mut tap_seq);
        let drained = handler.drain_pending();

        assert!(drained.iter().any(|gesture| matches!(
            gesture,
            Gesture::Drag {
                phase: DragPhase::Ended,
                ..
            }
        )));
        assert!(
            !drained
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { .. })),
        );
        // Press already cancelled by the drag, so no Press::Ended here.
        assert!(!drained.iter().any(|gesture| matches!(
            gesture,
            Gesture::Press {
                phase: PressPhase::Ended,
                ..
            }
        )));
    }

    #[test]
    fn long_press_fires_after_min_duration_when_pointer_stationary() {
        let start = Instant::now();
        let mut handler = PressLifecycleHandler::new(
            MouseButton::Left,
            Modifiers::default(),
            Point::new(50.0, 50.0),
            start,
            RecognizerConfig {
                long_press_min_duration: Duration::from_millis(100),
                ..RecognizerConfig::default()
            },
        );
        let _ = handler.drain_pending();
        handler.process_move(Point::new(51.0, 50.0), time_after(start, 150));
        let drained = handler.drain_pending();
        assert!(
            drained
                .iter()
                .any(|gesture| matches!(gesture, Gesture::LongPress { .. })),
        );
    }

    #[test]
    fn long_press_fires_at_most_once_per_press() {
        let start = Instant::now();
        let mut handler = PressLifecycleHandler::new(
            MouseButton::Left,
            Modifiers::default(),
            Point::new(0.0, 0.0),
            start,
            RecognizerConfig {
                long_press_min_duration: Duration::from_millis(50),
                ..RecognizerConfig::default()
            },
        );
        let _ = handler.drain_pending();
        handler.process_move(Point::new(1.0, 0.0), time_after(start, 100));
        let first = handler.drain_pending();
        assert!(
            first
                .iter()
                .any(|gesture| matches!(gesture, Gesture::LongPress { .. })),
        );

        handler.process_move(Point::new(2.0, 0.0), time_after(start, 200));
        let second = handler.drain_pending();
        assert!(
            !second
                .iter()
                .any(|gesture| matches!(gesture, Gesture::LongPress { .. })),
            "long press should not re-fire: {second:?}",
        );
    }

    #[test]
    fn long_press_poisoned_after_slop_does_not_fire_later() {
        let start = Instant::now();
        let mut handler = PressLifecycleHandler::new(
            MouseButton::Left,
            Modifiers::default(),
            Point::new(0.0, 0.0),
            start,
            RecognizerConfig {
                long_press_min_duration: Duration::from_millis(100),
                long_press_max_distance: 5.0,
                ..RecognizerConfig::default()
            },
        );
        let _ = handler.drain_pending();
        // First move crosses slop before duration would have fired.
        handler.process_move(Point::new(20.0, 0.0), time_after(start, 30));
        let _ = handler.drain_pending();
        // Later move past the duration must not fire LongPress.
        handler.process_move(Point::new(21.0, 0.0), time_after(start, 200));
        let drained = handler.drain_pending();
        assert!(
            !drained
                .iter()
                .any(|gesture| matches!(gesture, Gesture::LongPress { .. })),
        );
    }

    #[test]
    fn tap_sequence_counts_multi_tap_within_interval() {
        let start = Instant::now();
        let mut tap_seq = TapSequence::default();
        let pos = Point::new(10.0, 10.0);

        let mut handler1 = left_press_handler(start, pos);
        let _ = handler1.drain_pending();
        handler1.process_release(pos, time_after(start, 30), &mut tap_seq);
        let first = handler1.drain_pending();
        assert!(
            first
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { count: 1, .. }))
        );

        let mut handler2 = left_press_handler(time_after(start, 100), pos);
        let _ = handler2.drain_pending();
        handler2.process_release(pos, time_after(start, 130), &mut tap_seq);
        let second = handler2.drain_pending();
        assert!(
            second
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { count: 2, .. }))
        );
    }

    #[test]
    fn tap_sequence_resets_outside_interval() {
        let start = Instant::now();
        let mut tap_seq = TapSequence::default();
        let pos = Point::new(10.0, 10.0);

        let mut handler1 = left_press_handler(start, pos);
        let _ = handler1.drain_pending();
        handler1.process_release(pos, time_after(start, 30), &mut tap_seq);
        let _ = handler1.drain_pending();

        // After max_multi_tap_interval has elapsed: count restarts at 1.
        let mut handler2 = left_press_handler(time_after(start, 1_000), pos);
        let _ = handler2.drain_pending();
        handler2.process_release(pos, time_after(start, 1_030), &mut tap_seq);
        let second = handler2.drain_pending();
        assert!(
            second
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { count: 1, .. }))
        );
    }

    #[test]
    fn tap_sequence_resets_when_mouse_button_changes() {
        let start = Instant::now();
        let position = Point::new(10.0, 10.0);
        let mut sequence = TapSequence::default();
        let mut left = PressLifecycleHandler::new(
            MouseButton::Left,
            Modifiers::default(),
            position,
            start,
            RecognizerConfig::default(),
        );
        let _ = left.drain_pending();
        left.process_release(position, time_after(start, 30), &mut sequence);
        let _ = left.drain_pending();

        let mut right = PressLifecycleHandler::new(
            MouseButton::Right,
            Modifiers::default(),
            position,
            time_after(start, 100),
            RecognizerConfig::default(),
        );
        let _ = right.drain_pending();
        right.process_release(position, time_after(start, 130), &mut sequence);
        assert!(
            right
                .drain_pending()
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { count: 1, .. }))
        );
    }

    #[test]
    fn tap_sequence_resets_when_initiating_modifier_chord_changes() {
        let start = Instant::now();
        let position = Point::new(10.0, 10.0);
        let mut sequence = TapSequence::default();
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let mut modified = PressLifecycleHandler::new(
            MouseButton::Left,
            control,
            position,
            start,
            RecognizerConfig::default(),
        );
        let _ = modified.drain_pending();
        modified.process_release(position, time_after(start, 30), &mut sequence);
        let _ = modified.drain_pending();

        let mut plain = PressLifecycleHandler::new(
            MouseButton::Left,
            Modifiers::default(),
            position,
            time_after(start, 100),
            RecognizerConfig::default(),
        );
        let _ = plain.drain_pending();
        plain.process_release(position, time_after(start, 130), &mut sequence);
        assert!(
            plain
                .drain_pending()
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Tap { count: 1, .. }))
        );
    }

    #[test]
    fn cancel_emits_press_cancelled_only_when_press_was_active() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(0.0, 0.0));
        let _ = handler.drain_pending();
        handler.process_cancel();
        let drained = handler.drain_pending();
        assert!(drained.iter().any(|gesture| matches!(
            gesture,
            Gesture::Press {
                phase: PressPhase::Cancelled,
                ..
            }
        )));

        // Second cancel is a no-op (press already cancelled).
        handler.process_cancel();
        assert!(handler.drain_pending().is_empty());
    }

    #[test]
    fn cancel_emits_drag_cancelled_when_drag_active() {
        let start = Instant::now();
        let mut handler = left_press_handler(start, Point::new(0.0, 0.0));
        let _ = handler.drain_pending();
        handler.process_move(Point::new(20.0, 0.0), time_after(start, 16));
        let _ = handler.drain_pending();
        handler.process_cancel();
        let drained = handler.drain_pending();
        assert!(drained.iter().any(|gesture| matches!(
            gesture,
            Gesture::Drag {
                phase: DragPhase::Cancelled,
                ..
            }
        )));
    }

    #[test]
    fn right_button_press_does_not_emit_drag() {
        let start = Instant::now();
        let mut handler = PressLifecycleHandler::new(
            MouseButton::Right,
            Modifiers::default(),
            Point::new(0.0, 0.0),
            start,
            RecognizerConfig::default(),
        );
        let _ = handler.drain_pending();
        handler.process_move(Point::new(50.0, 0.0), time_after(start, 16));
        let drained = handler.drain_pending();
        // Press should cancel, but no Drag is emitted for non-left buttons.
        assert!(drained.iter().any(|gesture| matches!(
            gesture,
            Gesture::Press {
                phase: PressPhase::Cancelled,
                ..
            }
        )));
        assert!(
            !drained
                .iter()
                .any(|gesture| matches!(gesture, Gesture::Drag { .. })),
        );
    }

    #[test]
    fn tap_sequence_clear_resets_state() {
        let mut tap_seq = TapSequence::default();
        let pos = Point::new(10.0, 10.0);
        let now = Instant::now();
        tap_seq.record_tap(
            MouseButton::Left,
            Modifiers::default(),
            pos,
            now,
            Duration::from_millis(300),
            10.0,
        );
        tap_seq.record_tap(
            MouseButton::Left,
            Modifiers::default(),
            pos,
            now + Duration::from_millis(100),
            Duration::from_millis(300),
            10.0,
        );
        assert_eq!(tap_seq.count, 2);
        tap_seq.clear();
        assert_eq!(tap_seq.count, 0);
        assert!(tap_seq.last_tap_time.is_none());
    }
}
