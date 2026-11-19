//! The input vocabulary the host delivers to a window: the event
//! timestamp and the input, pointer-signal and pointer-gesture events.
//!
//! It names no element or other UI item. The enums are
//! `#[non_exhaustive]`: the vocabulary grows by addition.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::{KeyboardEvent, MouseButton, ScrollDelta};

/// Event timestamp with two monotonic times and a serializable tick counter.
///
/// This provides three pieces of timing information:
/// - `instant`: when the input happened (the OS event time, or the receive
///   time), for latency measurement (not serializable)
/// - `received`: when the main thread received the input, on which the
///   frame scheduler schedules it (not serializable)
/// - `tick`: Monotonic counter for replay, logging, and serialization
///
/// # Usage
///
/// ```ignore
/// let ts = EventTimestamp::now();
/// let later = EventTimestamp::now();
/// let elapsed = later.duration_since(ts);
/// ```
///
/// Input from the OS uses [`Self::from_os`] with the OS event time and the
/// receive time; `now` is the receive time for both. [`Self::new`] takes
/// all three, for input made with chosen times.
#[derive(Debug, Clone, Copy)]
pub struct EventTimestamp {
    /// When the input happened, for latency measurement: the OS event time
    /// the host stamped, or the receive time for input without one it
    /// could trust.
    ///
    /// This is NOT serializable and NOT stable across process restarts.
    /// Use for measuring durations and detecting double-clicks.
    pub instant: Instant,

    /// When the host's main thread received the input. The frame scheduler
    /// schedules input on this time, never on `instant`, which precedes it
    /// by the OS's dispatch delay. Equal to `instant` for input without an
    /// OS event time.
    pub received: Instant,

    /// Monotonic tick counter for replay and logging.
    ///
    /// This is serializable and strictly increasing within a process.
    /// Use for event ordering and deterministic replay.
    pub tick: u64,

    /// What the host knew of the OS event time, for frame records
    /// (`metrics`; zero-sized without it).
    os: OsStamp,
}

/// What the host's event clock knew of an input's OS event time.
///
/// Only frame records read it, so without `metrics` it is zero-sized and
/// the clock fills nothing in.
#[cfg(feature = "metrics")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct OsStamp {
    /// Why the event time is, or is not, the OS time.
    pub(crate) cause: kui_frame::timings::OsEventTime,
    /// The converted OS time the clock had but did not use.
    pub(crate) unused: Option<Instant>,
}

#[cfg(feature = "metrics")]
impl OsStamp {
    /// No OS time known yet: the stamp of input that carries none.
    pub(crate) const NONE: Self = Self {
        cause: kui_frame::timings::OsEventTime::Injected,
        unused: None,
    };
}

/// Zero-sized without `metrics`: nothing reads it.
#[cfg(not(feature = "metrics"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct OsStamp;

#[cfg(not(feature = "metrics"))]
impl OsStamp {
    /// Nothing to know without `metrics`.
    pub(crate) const NONE: Self = Self;
}

/// The next event tick: unique and increasing within the process.
#[inline]
fn next_tick() -> u64 {
    static TICK: AtomicU64 = AtomicU64::new(0);
    TICK.fetch_add(1, Ordering::Relaxed)
}

impl EventTimestamp {
    /// Create a new timestamp at the current time, which is both the event
    /// time and the receive time.
    ///
    /// Each call increments the global tick counter, ensuring unique ticks.
    ///
    /// With the `metrics` feature it pins the FrameTimings epoch
    /// ([`kui_frame::timings::timing_epoch`]) before it reads the clock, so every
    /// event instant is at or after the epoch by construction. After the
    /// first call that costs one `OnceLock` read and never allocates.
    #[inline]
    pub fn now() -> Self {
        #[cfg(feature = "metrics")]
        kui_frame::timings::timing_epoch();
        let now = Instant::now();
        Self {
            instant: now,
            received: now,
            tick: next_tick(),
            os: OsStamp::NONE,
        }
    }

    /// A timestamp with the given times and tick, for input made with
    /// chosen times (tests, replay, an injector that stamps before it
    /// sends). It carries no OS event, as [`Self::now`]'s does not.
    #[inline]
    pub fn new(instant: Instant, received: Instant, tick: u64) -> Self {
        Self {
            instant,
            received,
            tick,
            os: OsStamp::NONE,
        }
    }

    /// A timestamp at the instant the OS reported for the event, received by
    /// the main thread at `received`. The host's event clock maps
    /// `NSEvent.timestamp` onto `Instant` and calls this with the receive
    /// time it read beside it.
    ///
    /// Each call takes a new tick, as [`Self::now`] does. With the `metrics`
    /// feature an instant before the FrameTimings epoch
    /// ([`kui_frame::timings::timing_epoch`]) is raised to it, so every event
    /// instant is still at or after the epoch. `received` is kept as given:
    /// it times scheduling, not latency.
    #[inline]
    pub fn from_os(instant: Instant, received: Instant) -> Self {
        #[cfg(feature = "metrics")]
        let instant = instant.max(kui_frame::timings::timing_epoch());
        Self {
            instant,
            received,
            tick: next_tick(),
            os: OsStamp::NONE,
        }
    }

    /// The same timestamp with what the event clock knew of the OS time.
    #[cfg_attr(not(feature = "metrics"), allow(dead_code))]
    #[inline]
    pub(crate) const fn with_os_stamp(mut self, os: OsStamp) -> Self {
        self.os = os;
        self
    }

    /// What the event clock knew of the OS time (`metrics`).
    #[cfg(feature = "metrics")]
    #[inline]
    pub(crate) const fn os_stamp(&self) -> OsStamp {
        self.os
    }

    /// Duration since an earlier timestamp.
    ///
    /// # Panics
    ///
    /// Panics if `earlier` is actually later than `self`.
    #[inline]
    pub fn duration_since(&self, earlier: Self) -> std::time::Duration {
        self.instant.duration_since(earlier.instant)
    }

    /// Elapsed time since this timestamp was created.
    #[inline]
    pub fn elapsed(&self) -> std::time::Duration {
        self.instant.elapsed()
    }
}

impl Default for EventTimestamp {
    fn default() -> Self {
        Self::now()
    }
}

impl PartialEq for EventTimestamp {
    fn eq(&self, other: &Self) -> bool {
        // Compare by tick for deterministic equality
        self.tick == other.tick
    }
}

impl Eq for EventTimestamp {}

/// Reason for a framework element focus transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusReason {
    /// Focus changed because of pointer input.
    Pointer,
    /// Focus changed because of keyboard traversal.
    Keyboard,
    /// Focus changed because code requested it.
    Programmatic,
    /// Focus changed because an accessibility action requested it.
    Accessibility,
    /// Focus was cleared because the target disappeared or became unavailable.
    Removed,
    /// Focus was cleared because a press landed outside the focused
    /// element's bounds and that element opted into
    /// `blur_on_outside_press`.
    OutsidePress,
}

/// Input events delivered to elements.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum InputEvent {
    /// Mouse moved to a position.
    MouseMoved {
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },

    /// Mouse button pressed or released.
    MouseButton {
        button: MouseButton,
        pressed: bool,
        /// Modifier state at the time of the click.
        ///
        /// Tracked by the event loop alongside `KeyboardEvent::Pressed`
        /// modifiers so that Ctrl-click, Shift-click, and similar
        /// chorded gestures can be recognized at the consumer level
        /// without re-implementing modifier tracking per element.
        modifiers: crate::input::Modifiers,
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },

    /// Pointer entered an element's bounds.
    ///
    /// This event is synthesized by KUI's hover router after a fresh pointer
    /// position has been hit-tested. Platform/host window re-entry uses
    /// [`InputEvent::WindowPointerEntered`] instead because native backends do
    /// not consistently provide a trustworthy current coordinate there.
    PointerEntered {
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },

    /// Pointer re-entered the host window.
    ///
    /// This event is a host/window lifecycle signal, not an element hover
    /// signal. It intentionally carries no position; the container clears stale
    /// pointer-derived state and waits for a fresh [`InputEvent::MouseMoved`]
    /// before hit-testing.
    WindowPointerEntered { timestamp: EventTimestamp },

    /// Mouse left the element's bounds.
    MouseLeft { timestamp: EventTimestamp },

    /// Element lost pointer capture without a normal button release.
    PointerCaptureLost { timestamp: EventTimestamp },

    /// Keyboard event.
    Keyboard {
        event: KeyboardEvent,
        timestamp: EventTimestamp,
    },

    /// IME preedit/composition text changed.
    ///
    /// `cursor` is the optional byte range reported by the platform inside the
    /// preedit string. Empty `preedit` clears the active composition.
    ImeComposition {
        preedit: String,
        cursor: Option<(usize, usize)>,
        timestamp: EventTimestamp,
    },

    /// IME committed text.
    ///
    /// Text controls should insert this into their editable value and clear any
    /// active composition.
    ImeCommit {
        text: String,
        timestamp: EventTimestamp,
    },

    /// IME composition is now available for the focused control.
    ///
    /// Most controls don't need to react — the platform fires this when the
    /// IME becomes ready to compose for the focused window. Composition then
    /// arrives via [`InputEvent::ImeComposition`] /
    /// [`InputEvent::ImeCommit`].
    ImeEnabled { timestamp: EventTimestamp },

    /// IME composition was disabled or torn down (input method change,
    /// window blur, language switch).
    ///
    /// Text controls must clear any pending preedit state — the OS will not
    /// send a follow-up composition or commit, so a stale preedit overlay
    /// would otherwise persist indefinitely.
    ImeDisabled { timestamp: EventTimestamp },

    /// Element gained focus.
    FocusGained {
        reason: FocusReason,
        /// Whether the element should show visible focus chrome.
        visible: bool,
        timestamp: EventTimestamp,
    },

    /// The focused element's visible focus chrome changed without changing
    /// the semantic focus target.
    FocusVisibilityChanged {
        reason: FocusReason,
        visible: bool,
        timestamp: EventTimestamp,
    },

    /// Element lost focus.
    FocusLost {
        reason: FocusReason,
        timestamp: EventTimestamp,
    },

    /// OS window gained focus.
    WindowFocusGained { timestamp: EventTimestamp },

    /// OS window lost focus.
    WindowFocusLost { timestamp: EventTimestamp },

    /// One or more files were dropped onto the window from outside the
    /// app (e.g. dragged from Finder / Explorer).
    ///
    /// `position` is the window-local cursor position at the time of
    /// the drop. Routed via the standard event walk so the deepest
    /// `.on_drop` handler wins, just like a click.
    FileDropped {
        /// File path that was dropped.
        path: std::path::PathBuf,
        /// Window-local cursor position when the drop occurred.
        x: f32,
        /// Window-local cursor position when the drop occurred.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },
}

impl InputEvent {
    /// Get the position of a positional event.
    ///
    /// Returns `Some((x, y))` for positional events.
    /// Returns `None` for non-positional events.
    #[inline]
    pub fn position(&self) -> Option<(f32, f32)> {
        match self {
            Self::MouseMoved { x, y, .. }
            | Self::MouseButton { x, y, .. }
            | Self::PointerEntered { x, y, .. }
            | Self::FileDropped { x, y, .. } => Some((*x, *y)),
            _ => None,
        }
    }

    /// Get the timestamp of this event.
    ///
    /// All events have timestamps.
    #[inline]
    pub fn timestamp(&self) -> EventTimestamp {
        match self {
            Self::MouseMoved { timestamp, .. }
            | Self::MouseButton { timestamp, .. }
            | Self::PointerEntered { timestamp, .. }
            | Self::WindowPointerEntered { timestamp }
            | Self::MouseLeft { timestamp }
            | Self::PointerCaptureLost { timestamp }
            | Self::Keyboard { timestamp, .. }
            | Self::ImeComposition { timestamp, .. }
            | Self::ImeCommit { timestamp, .. }
            | Self::ImeEnabled { timestamp }
            | Self::ImeDisabled { timestamp }
            | Self::FocusGained { timestamp, .. }
            | Self::FocusVisibilityChanged { timestamp, .. }
            | Self::FocusLost { timestamp, .. }
            | Self::WindowFocusGained { timestamp }
            | Self::WindowFocusLost { timestamp }
            | Self::FileDropped { timestamp, .. } => *timestamp,
        }
    }

    /// Check if this is a pointer event (mouse-related).
    ///
    /// Pointer events include MouseMoved, MouseButton, PointerEntered,
    /// WindowPointerEntered, and MouseLeft. Discrete wheel samples are
    /// [`PointerSignalEvent`]s; stateful trackpad pan/pinch transactions are
    /// [`PointerGestureEvent`]s.
    #[inline]
    pub fn is_pointer_event(&self) -> bool {
        matches!(
            self,
            Self::MouseMoved { .. }
                | Self::MouseButton { .. }
                | Self::PointerEntered { .. }
                | Self::WindowPointerEntered { .. }
                | Self::MouseLeft { .. }
                | Self::PointerCaptureLost { .. }
        )
    }

    /// Check if this is a keyboard event.
    #[inline]
    pub fn is_keyboard_event(&self) -> bool {
        matches!(
            self,
            Self::Keyboard { .. }
                | Self::ImeComposition { .. }
                | Self::ImeCommit { .. }
                | Self::ImeEnabled { .. }
                | Self::ImeDisabled { .. }
        )
    }

    /// Get the keyboard event if this is a keyboard event.
    #[inline]
    pub fn keyboard_event(&self) -> Option<&KeyboardEvent> {
        match self {
            Self::Keyboard { event, .. } => Some(event),
            _ => None,
        }
    }

    /// Check if this is a focus event.
    #[inline]
    pub fn is_focus_event(&self) -> bool {
        matches!(
            self,
            Self::FocusGained { .. } | Self::FocusVisibilityChanged { .. } | Self::FocusLost { .. }
        )
    }

    /// Check if this is an OS window focus event.
    #[inline]
    pub fn is_window_focus_event(&self) -> bool {
        matches!(
            self,
            Self::WindowFocusGained { .. } | Self::WindowFocusLost { .. }
        )
    }
}

/// Pointer-signal events: stateless, discrete samples from wheel or
/// precision-scroll hardware.
///
/// Routed through KUI's deepest-to-root signal walk
/// (`on_pointer_signal`), bypassing the gesture arena and pointer
/// capture. See ADR-015 for the rationale and contract.
///
/// Kept as an enum rather than a struct so future discrete-signal
/// variants (e.g. a single pinch tick from a hypothetical input
/// source) can be added without a breaking-change pass.
///
/// Outside `kui-host` a match needs a wildcard arm, and naming only
/// `Scroll` does not compile:
///
/// ```compile_fail,E0004
/// fn kind(event: &kui_host::input::PointerSignalEvent) -> &'static str {
///     match event {
///         kui_host::input::PointerSignalEvent::Scroll { .. } => "scroll",
///     }
/// }
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PointerSignalEvent {
    /// Discrete wheel or phase-less precision-scroll sample.
    Scroll {
        delta: ScrollDelta,
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },
}

impl PointerSignalEvent {
    /// Window-space cursor position at the time of this signal event.
    #[inline]
    pub fn position(&self) -> (f32, f32) {
        match self {
            Self::Scroll { x, y, .. } => (*x, *y),
        }
    }

    /// Timestamp this signal event was observed at the event loop.
    #[inline]
    pub fn timestamp(&self) -> EventTimestamp {
        match self {
            Self::Scroll { timestamp, .. } => *timestamp,
        }
    }
}

/// Stateful pointer gesture: continuous trackpad pan/zoom with an
/// explicit start / update / end-or-cancel lifecycle.
///
/// Modeled on Flutter's `PointerPanZoom*` events. Unlike
/// [`PointerSignalEvent`] (which delivers discrete scroll samples), a
/// gesture latches to its initial target at
/// [`Self::PanZoomStart`]: the dispatcher caches the target path on
/// start, reuses it for every [`Self::PanZoomUpdate`] regardless of
/// the cursor's current position, and clears the latch on
/// [`Self::PanZoomEnd`] or [`Self::PanZoomCancel`]. A two-finger swipe that
/// begins on the chart keeps delivering updates to the chart even if the
/// cursor crosses into a sibling widget mid-gesture. See ADR-015.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PointerGestureEvent {
    /// Gesture began at the given cursor position. The dispatcher
    /// hit-tests this position once and caches the resulting target
    /// path; later `PanZoomUpdate`s and the terminal `PanZoomEnd` or
    /// `PanZoomCancel` reuse the cached path without consulting the cursor
    /// position again.
    PanZoomStart {
        /// Window-space cursor x at gesture start.
        x: f32,
        /// Window-space cursor y at gesture start.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Incremental pan and/or zoom delta. Routed to the cached gesture
    /// target — `x`/`y` reflect the OS's reported cursor position at
    /// the time of the update, but the dispatcher does NOT re-hit-test
    /// against them.
    PanZoomUpdate {
        /// Pan delta in logical pixels (positive = right, down).
        pan_delta: (f32, f32),
        /// Multiplicative scale delta around the cursor focal point.
        /// `0.0` means no zoom change for this update. Positive values
        /// represent magnification (zoom-in); negative values represent
        /// minification (zoom-out). Most platforms only emit pan deltas
        /// on a two-finger swipe and reserve scale for the dedicated
        /// pinch event; the field is plumbed through unconditionally so
        /// future platforms that combine the two on a single gesture
        /// channel do not need a schema change.
        scale_delta: f32,
        /// Window-space cursor x at the time of this update.
        x: f32,
        /// Window-space cursor y at the time of this update.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Gesture finished. The dispatcher routes one final event to the
    /// cached gesture target and then clears the latch so a subsequent
    /// gesture re-hit-tests at its own start position.
    PanZoomEnd {
        /// Window-space cursor x at gesture end.
        x: f32,
        /// Window-space cursor y at gesture end.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Gesture was aborted by the platform or framework. The dispatcher
    /// routes one final cancellation to the cached gesture target and then
    /// clears the latch. Unlike [`Self::PanZoomEnd`], consumers must discard
    /// accumulated velocity and must not launch momentum.
    PanZoomCancel {
        /// Last known window-space cursor x.
        x: f32,
        /// Last known window-space cursor y.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },
}

/// Lifecycle phase of a [`PointerGestureEvent`].
///
/// Each variant of [`PointerGestureEvent`] maps one-to-one onto a
/// discriminant here so handlers and tests can match on the phase
/// without re-destructuring the event payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerGesturePhase {
    /// Gesture began — corresponds to [`PointerGestureEvent::PanZoomStart`].
    Start,
    /// Gesture is in progress — corresponds to
    /// [`PointerGestureEvent::PanZoomUpdate`].
    Update,
    /// Gesture ended — corresponds to [`PointerGestureEvent::PanZoomEnd`].
    End,
    /// Gesture was aborted — corresponds to
    /// [`PointerGestureEvent::PanZoomCancel`].
    Cancel,
}

impl PointerGestureEvent {
    /// Lifecycle phase discriminant for this gesture event.
    #[inline]
    pub fn phase(&self) -> PointerGesturePhase {
        match self {
            Self::PanZoomStart { .. } => PointerGesturePhase::Start,
            Self::PanZoomUpdate { .. } => PointerGesturePhase::Update,
            Self::PanZoomEnd { .. } => PointerGesturePhase::End,
            Self::PanZoomCancel { .. } => PointerGesturePhase::Cancel,
        }
    }

    /// Window-space cursor position carried by this event. For
    /// `PanZoomUpdate` this is the OS-reported cursor position at the
    /// time of the update; the dispatcher does NOT re-hit-test against
    /// it.
    #[inline]
    pub fn position(&self) -> (f32, f32) {
        match self {
            Self::PanZoomStart { x, y, .. }
            | Self::PanZoomUpdate { x, y, .. }
            | Self::PanZoomEnd { x, y, .. }
            | Self::PanZoomCancel { x, y, .. } => (*x, *y),
        }
    }

    /// Timestamp this gesture event was observed at the event loop.
    #[inline]
    pub fn timestamp(&self) -> EventTimestamp {
        match self {
            Self::PanZoomStart { timestamp, .. }
            | Self::PanZoomUpdate { timestamp, .. }
            | Self::PanZoomEnd { timestamp, .. }
            | Self::PanZoomCancel { timestamp, .. } => *timestamp,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_input_event_variants() {
        // Just ensure all variants can be constructed
        let _ = InputEvent::MouseMoved {
            x: 0.0,
            y: 0.0,
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: 0.0,
            y: 0.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        };
        let _ = PointerSignalEvent::Scroll {
            delta: ScrollDelta::Lines { x: 0.0, y: 1.0 },
            x: 0.0,
            y: 0.0,
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::PointerEntered {
            x: 0.0,
            y: 0.0,
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::ImeComposition {
            preedit: "a".to_string(),
            cursor: Some((1, 1)),
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::ImeCommit {
            text: "a".to_string(),
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::FocusGained {
            reason: FocusReason::Programmatic,
            visible: true,
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::FocusVisibilityChanged {
            reason: FocusReason::Pointer,
            visible: false,
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::FocusLost {
            reason: FocusReason::Programmatic,
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::WindowFocusLost {
            timestamp: EventTimestamp::now(),
        };
    }

    #[test]
    fn test_input_event_position() {
        // Positional events return Some
        assert_eq!(
            InputEvent::MouseMoved {
                x: 10.0,
                y: 20.0,
                timestamp: EventTimestamp::now()
            }
            .position(),
            Some((10.0, 20.0))
        );
        assert_eq!(
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x: 30.0,
                y: 40.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            }
            .position(),
            Some((30.0, 40.0))
        );
        assert_eq!(
            PointerSignalEvent::Scroll {
                delta: ScrollDelta::Lines { x: 0.0, y: 1.0 },
                x: 50.0,
                y: 60.0,
                timestamp: EventTimestamp::now(),
            }
            .position(),
            (50.0, 60.0)
        );

        // PointerEntered is synthesized from a reliable hit-tested pointer
        // position; host/window pointer entry is deliberately non-positional.
        assert_eq!(
            InputEvent::PointerEntered {
                x: 70.0,
                y: 80.0,
                timestamp: EventTimestamp::now()
            }
            .position(),
            Some((70.0, 80.0))
        );
        assert_eq!(
            InputEvent::WindowPointerEntered {
                timestamp: EventTimestamp::now()
            }
            .position(),
            None
        );
        assert_eq!(
            InputEvent::MouseLeft {
                timestamp: EventTimestamp::now()
            }
            .position(),
            None
        );
        assert_eq!(
            InputEvent::FocusGained {
                reason: FocusReason::Programmatic,
                visible: true,
                timestamp: EventTimestamp::now()
            }
            .position(),
            None
        );
        assert_eq!(
            InputEvent::FocusLost {
                reason: FocusReason::Programmatic,
                timestamp: EventTimestamp::now()
            }
            .position(),
            None
        );
    }

    #[test]
    fn test_input_event_is_pointer_event() {
        assert!(
            InputEvent::MouseMoved {
                x: 0.0,
                y: 0.0,
                timestamp: EventTimestamp::now()
            }
            .is_pointer_event()
        );
        assert!(
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x: 0.0,
                y: 0.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            }
            .is_pointer_event()
        );
        assert!(
            InputEvent::PointerEntered {
                x: 0.0,
                y: 0.0,
                timestamp: EventTimestamp::now()
            }
            .is_pointer_event()
        );
        assert!(
            InputEvent::MouseLeft {
                timestamp: EventTimestamp::now()
            }
            .is_pointer_event()
        );

        // Non-pointer events
        assert!(
            !InputEvent::FocusGained {
                reason: FocusReason::Programmatic,
                visible: true,
                timestamp: EventTimestamp::now()
            }
            .is_pointer_event()
        );
        assert!(
            !InputEvent::FocusLost {
                reason: FocusReason::Programmatic,
                timestamp: EventTimestamp::now()
            }
            .is_pointer_event()
        );
    }

    #[test]
    fn test_ime_events_route_as_keyboard_events() {
        assert!(
            InputEvent::ImeComposition {
                preedit: "あ".to_string(),
                cursor: Some((3, 3)),
                timestamp: EventTimestamp::now(),
            }
            .is_keyboard_event()
        );
        assert!(
            InputEvent::ImeCommit {
                text: "あ".to_string(),
                timestamp: EventTimestamp::now(),
            }
            .is_keyboard_event()
        );
    }

    #[test]
    fn test_input_event_is_focus_event() {
        assert!(
            InputEvent::FocusGained {
                reason: FocusReason::Programmatic,
                visible: true,
                timestamp: EventTimestamp::now()
            }
            .is_focus_event()
        );
        assert!(
            InputEvent::FocusVisibilityChanged {
                reason: FocusReason::Pointer,
                visible: false,
                timestamp: EventTimestamp::now()
            }
            .is_focus_event()
        );
        assert!(
            InputEvent::FocusLost {
                reason: FocusReason::Programmatic,
                timestamp: EventTimestamp::now()
            }
            .is_focus_event()
        );
        assert!(
            !InputEvent::WindowFocusGained {
                timestamp: EventTimestamp::now()
            }
            .is_focus_event()
        );
        assert!(
            InputEvent::WindowFocusLost {
                timestamp: EventTimestamp::now()
            }
            .is_window_focus_event()
        );
        assert!(
            !InputEvent::MouseMoved {
                x: 0.0,
                y: 0.0,
                timestamp: EventTimestamp::now()
            }
            .is_focus_event()
        );
    }

    /// `EventTimestamp::now` pins the FrameTimings epoch before it reads the
    /// clock, so an event minted before any window's timing hub exists still
    /// qualifies for `InputSpan::note`, whatever order the tests run in.
    #[test]
    #[cfg(feature = "metrics")]
    fn event_timestamps_never_precede_the_timing_epoch() {
        let timestamp = EventTimestamp::now();
        assert!(
            timestamp.instant >= kui_frame::timings::timing_epoch(),
            "an event instant must not precede the FrameTimings epoch"
        );
        let mut span = crate::metrics::InputSpan::default();
        span.note(timestamp.instant, std::time::Instant::now());
        assert_eq!(span.count(), 1);
    }

    /// Pinning the epoch costs one `OnceLock` read per event: no allocation
    /// once it is initialised.
    #[test]
    #[cfg(feature = "metrics")]
    fn event_timestamps_are_allocation_free_once_the_epoch_is_pinned() {
        let _ = EventTimestamp::now();
        let before = crate::alloc_counter::thread_snapshot();
        for _ in 0..1_000 {
            std::hint::black_box(EventTimestamp::now());
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(
            delta.is_zero(),
            "EventTimestamp::now must not allocate: {delta:?}"
        );
    }
}

#[cfg(test)]
mod from_os_tests {
    use std::time::Duration;

    use super::EventTimestamp;

    #[test]
    fn now_is_both_the_event_time_and_the_receive_time() {
        let stamped = EventTimestamp::now();
        assert_eq!(stamped.instant, stamped.received);
    }

    #[test]
    fn from_os_keeps_the_os_instant_and_the_receipt_and_takes_a_new_tick() {
        // `now` pins the FrameTimings epoch (metrics), so `base` and
        // everything after it are at or after the epoch.
        let base = EventTimestamp::now();
        let at = base.instant + Duration::from_millis(1);
        let received = at + Duration::from_micros(700);
        let stamped = EventTimestamp::from_os(at, received);
        assert_eq!(stamped.instant, at);
        assert_eq!(stamped.received, received);
        assert!(
            stamped.tick > base.tick,
            "ticks stay unique and in call order"
        );
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn from_os_never_precedes_the_timing_epoch() {
        let epoch = kui_frame::timings::timing_epoch();
        let early = epoch.checked_sub(Duration::from_millis(5)).unwrap_or(epoch);
        let stamped = EventTimestamp::from_os(early, early);
        assert_eq!(stamped.instant, epoch);
        assert_eq!(stamped.received, early, "the receipt is kept as given");
    }
}
