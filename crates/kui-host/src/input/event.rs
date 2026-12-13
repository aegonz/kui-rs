//! The input vocabulary the host delivers to a window: the event
//! timestamp and the input, pointer-signal and pointer-gesture events.
//!
//! It names no element or other UI item. The event enums are
//! `#[non_exhaustive]`: the vocabulary grows by addition. A focus loss's
//! cause ([`FocusLossCause`]) is exhaustive, so its readers map each one.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::{KeyboardEvent, Modifiers, MouseButton, ScrollDelta, TextEntry, TextInputEvent};

/// Event timestamp with two monotonic times and a serializable tick counter.
///
/// This provides three pieces of timing information:
/// - `instant`: when the input happened (the OS event time, or the receive
///   time), for latency measurement (not serializable)
/// - `received`: when the main thread received the input, on which the
///   frame scheduler schedules it (not serializable)
/// - `tick`: Monotonic counter for replay, logging, and serialization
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

/// The input the host delivers to a window.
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
        /// Modifier state at the time of the click, the latest the host's
        /// translator read, so a consumer tells a Ctrl-click or a
        /// Shift-click without tracking the modifiers itself.
        modifiers: crate::input::Modifiers,
        x: f32,
        y: f32,
        timestamp: EventTimestamp,
    },

    /// Pointer re-entered the host window.
    ///
    /// It carries no position: native backends do not report a trustworthy
    /// one on re-entry, so the core waits for a fresh
    /// [`InputEvent::MouseMoved`] before it hit-tests.
    WindowPointerEntered { timestamp: EventTimestamp },

    /// The pointer left the window.
    MouseLeft { timestamp: EventTimestamp },

    /// The window lost the pointer capture without a button release.
    PointerCaptureLost { timestamp: EventTimestamp },

    /// Keyboard event.
    Keyboard {
        event: KeyboardEvent,
        timestamp: EventTimestamp,
    },

    /// The host's text system produced text, a composition, or an
    /// editing command for the focused text input (macOS: the text view).
    Text {
        /// What it produced.
        input: TextInputEvent,
        /// Its place in the window's sequence of text inputs.
        entry: TextEntry,
        /// Raised inside a key-down, with these modifiers held.
        typed: Option<Modifiers>,
        /// Event timestamp: the key's OS time when a key raised it, else
        /// its receipt.
        timestamp: EventTimestamp,
    },

    /// OS window gained focus.
    WindowFocusGained { timestamp: EventTimestamp },

    /// OS window lost focus.
    WindowFocusLost {
        /// Where key focus went, as far as the host knows.
        cause: FocusLossCause,
        timestamp: EventTimestamp,
    },

    /// One or more files were dropped onto the window from outside the
    /// app (e.g. dragged from Finder / Explorer).
    ///
    /// `x` and `y` are the window-local cursor position at the time of
    /// the drop.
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

    /// A menu item, or its shortcut, raised `command` for the window. It
    /// takes no number: the window's channel keeps it in order with the
    /// keys around it.
    Command {
        /// What it asks.
        command: kui_types::Command,
        /// The text it carries: a Paste's, which the host read from the
        /// pasteboard on the main thread before it sent the command, so the
        /// window's thread never waits on the pasteboard; empty (no
        /// allocation) for any other command.
        text: String,
        /// A Paste's mark of order: the number of the window's last
        /// clipboard write the host had taken
        /// ([`crate::app::host_calls::HostCallCell::clipboard_taken`]) when it read
        /// the pasteboard, sampled after it ran the calls it owed and
        /// before the read. The window pastes its own last write instead
        /// when this is behind it. 0 for any other command.
        seen: u32,
        /// The command came from a held chord's key repeat; false for a
        /// click on a menu item and for the chord's press.
        repeat: bool,
        /// Event timestamp: the key's OS time when a shortcut raised it,
        /// else its receipt.
        timestamp: EventTimestamp,
    },

    /// The menu took a key press for the window, whatever its item did
    /// with it: sent a [`Self::Command`] (just before this), refused it,
    /// passed a window's action on, sent nothing for a repeat, or ran one
    /// of AppKit's own items (Hide Others, Quit), whose actions never reach
    /// the window. Every press it takes, repeats included. The press never
    /// reaches the window as a key, and nor does a first press's key-up. It
    /// takes no number: the channel keeps it in order.
    MenuTook {
        /// Event timestamp: the key-down's OS time, or its receipt when
        /// the item held the main thread past the clock's age bound, since
        /// the press is told after the item ran (a [`Self::Command`] of the
        /// same press is stamped before it, so it can keep the key's time).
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
            | Self::WindowPointerEntered { timestamp }
            | Self::MouseLeft { timestamp }
            | Self::PointerCaptureLost { timestamp }
            | Self::Keyboard { timestamp, .. }
            | Self::Text { timestamp, .. }
            | Self::WindowFocusGained { timestamp }
            | Self::WindowFocusLost { timestamp, .. }
            | Self::FileDropped { timestamp, .. }
            | Self::Command { timestamp, .. }
            | Self::MenuTook { timestamp } => *timestamp,
        }
    }
}

/// Where key focus went when a window lost it
/// ([`InputEvent::WindowFocusLost`]).
///
/// The host knows when one of the window's own sheets takes key (its
/// live-sheet table); anything else is [`Self::Elsewhere`], so a reader
/// that keeps something open for its own sheet closes it too often, never
/// too rarely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FocusLossCause {
    /// A sheet the window shows took key (a save panel shown as a sheet).
    OwnSheet,
    /// One of the app's panels took key (the colour or the font panel).
    /// Nothing reports it yet (F-840).
    OwnPanel,
    /// Anything else took key: another app, another window, a system
    /// prompt from another process, or a free-standing panel (whether key
    /// went to it the host cannot tell: the window may have been key
    /// again since it showed).
    Elsewhere,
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
/// The host delivers it only as the payload of
/// [`WheelSequenceKind::Direct`](crate::event::WheelSequenceKind::Direct),
/// inside a [`WindowEvent::WheelSequence`](crate::event::WindowEvent::WheelSequence),
/// so every gesture carries its sequence id; no window event carries it
/// alone. kui-app maps it to a phased wheel: [`Self::PanZoomStart`] begins
/// the sequence, [`Self::PanZoomEnd`] lifts the fingers but leaves the
/// sequence open for momentum under the same id, and
/// [`Self::PanZoomCancel`] ends it.
///
/// Modeled on Flutter's `PointerPanZoom*` events. Unlike
/// [`PointerSignalEvent`] (which delivers discrete scroll samples), a
/// gesture keeps the target its start reached: kui-core hit-tests its own
/// pointer position at the start and bubbles the rest of the sequence from
/// that node, whatever the cursor does after. A two-finger swipe that
/// begins on the chart keeps delivering updates to the chart even if the
/// cursor crosses into a sibling widget mid-gesture. See ADR-015.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PointerGestureEvent {
    /// Gesture began, with the host's cursor position at the start. kui-app
    /// does not pass the position on: kui-core hit-tests its own pointer
    /// position, and the rest of the sequence goes from the node it reached.
    PanZoomStart {
        /// Window-space cursor x at gesture start.
        x: f32,
        /// Window-space cursor y at gesture start.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Incremental pan and/or zoom delta, for the sequence's target —
    /// `x`/`y` reflect the OS's reported cursor position at the time of the
    /// update, but nothing re-hit-tests against them.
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

    /// The fingers lifted. The sequence stays open for momentum under the
    /// same id; when the next sequence starts with none, kui-app ends this
    /// one with a cancel.
    PanZoomEnd {
        /// Window-space cursor x at gesture end.
        x: f32,
        /// Window-space cursor y at gesture end.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },

    /// Gesture was aborted by the platform or framework. It ends the
    /// sequence for the node that holds it. Unlike [`Self::PanZoomEnd`],
    /// consumers must discard accumulated velocity and must not launch
    /// momentum.
    PanZoomCancel {
        /// Last known window-space cursor x.
        x: f32,
        /// Last known window-space cursor y.
        y: f32,
        /// Event timestamp.
        timestamp: EventTimestamp,
    },
}

impl PointerGestureEvent {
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
        let _ = InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::Text {
            input: TextInputEvent::Unmark,
            entry: TextEntry::UNNUMBERED,
            typed: None,
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::now(),
        };
        let _ = InputEvent::WindowFocusLost {
            cause: FocusLossCause::Elsewhere,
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
