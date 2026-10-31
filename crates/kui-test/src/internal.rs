//! Internal glue used by [`crate::Harness`].
//!
//! Mirrors the existing private test helpers at
//! `crates/kui/src/view_host/container/tests.rs:44-65`. Centralizing them
//! here keeps `harness.rs` focused on the public API surface.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kui::component::EventTimestamp;
use kui::interaction::ElementId;
use kui::view_host::{DispatchChannel, DispatchObserver};
use tokio::runtime::Runtime;

/// Owned tokio runtime + wake slot backing one [`crate::Harness`].
///
/// The runtime is single-threaded (`new_current_thread`) so tests are
/// reproducible across machines and don't pull in tokio's work-stealing
/// scheduler. Tokio time is *paused* (`start_paused(true)`) so that
/// [`tokio::time::sleep`] calls inside production code (tooltip delay,
/// scrollbar idle fade, caret blink wake schedule) only advance when the
/// harness explicitly calls [`tokio::time::advance`] via
/// `Harness::advance_time`.
///
/// The wake slot is retained so frame requests from production code have a
/// live target.
pub(crate) struct TestRuntime {
    pub(crate) runtime: Runtime,
    /// The window's wake slot, handed to the container's scheduler. The
    /// frame loop reads it as a window task does; the legacy pump does not.
    pub(crate) wake: Arc<kui::app::wake::WakeSlot>,
}

impl TestRuntime {
    /// Build a current-thread tokio runtime with paused time and a wake
    /// slot.
    pub(crate) fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("tokio current-thread runtime should build");
        let wake = kui::app::wake::WakeSlot::new();
        Self { runtime, wake }
    }
}

/// Monotonic synthetic-timestamp generator used to stamp dispatched
/// `InputEvent`s deterministically.
///
/// [`Self::next`] (the legacy pump) advances the instant by 16 ms and the
/// tick by 1; [`Self::next_at`] (the frame loop) stamps the loop clock's
/// reading and advances the tick.
pub(crate) struct TimestampCursor {
    next_instant: Instant,
    next_tick: u64,
}

impl TimestampCursor {
    pub(crate) fn new(start: Instant) -> Self {
        Self {
            next_instant: start,
            next_tick: 0,
        }
    }

    pub(crate) fn next(&mut self) -> EventTimestamp {
        let ts = EventTimestamp {
            instant: self.next_instant,
            received: self.next_instant,
            tick: self.next_tick,
        };
        self.next_instant += Duration::from_millis(16);
        self.next_tick += 1;
        ts
    }

    /// The next timestamp at `instant` (the frame loop's clock), received
    /// at that same instant, as the host stamps input that carries no OS
    /// event time. The tick still counts events; the legacy cursor does not
    /// move.
    pub(crate) fn next_at(&mut self, instant: Instant) -> EventTimestamp {
        let ts = EventTimestamp {
            instant,
            received: instant,
            tick: self.next_tick,
        };
        self.next_tick += 1;
        ts
    }
}

/// A single per-element dispatch entry recorded by the harness's
/// [`DispatchObserver`] hook.
///
/// One [`DispatchRecord`] is appended every time the container's
/// dispatcher invokes an element's per-channel entry point. Tests read
/// these via [`crate::Harness::dispatch_log`] and assert routing
/// invariants via [`crate::Harness::assert_received`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRecord {
    /// Element that received the dispatch (the dispatcher's `current_id`
    /// for capture / bubble walks; the target for target-phase events).
    pub element_id: ElementId,
    /// Channel the event was delivered through.
    pub channel: DispatchChannel,
    /// Stable string discriminant of the event payload — e.g. `"Scroll"`,
    /// `"MouseButton"`, `"PointerEntered"`. Produced by the dispatch-side
    /// `input_event_kind` / `pointer_signal_kind` / `gesture_kind`
    /// helpers in kui.
    pub event_kind: &'static str,
}

/// Buffer of [`DispatchRecord`]s appended by the harness's observer.
/// Shared between the harness (read/clear side) and the observer
/// installed on the container (write side) via an [`Arc<Mutex<_>>`].
#[derive(Default)]
pub(crate) struct DispatchRecorder {
    pub(crate) records: Vec<DispatchRecord>,
}

/// Cloneable handle to the recorder buffer. The harness keeps one
/// `Arc<Mutex<DispatchRecorder>>` and installs a [`SharedRecorder`]
/// wrapper around the same `Arc` as the container's
/// [`DispatchObserver`].
pub(crate) struct SharedRecorder(pub(crate) Arc<Mutex<DispatchRecorder>>);

impl DispatchObserver for SharedRecorder {
    fn record(
        &mut self,
        element_id: ElementId,
        channel: DispatchChannel,
        event_kind: &'static str,
    ) {
        self.0
            .lock()
            .expect("DispatchRecorder mutex poisoned")
            .records
            .push(DispatchRecord {
                element_id,
                channel,
                event_kind,
            });
    }
}
