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
use tokio::sync::mpsc;

/// Owned tokio runtime + redraw channel pair backing one [`crate::Harness`].
///
/// The runtime is single-threaded (`new_current_thread`) so tests are
/// reproducible across machines and don't pull in tokio's work-stealing
/// scheduler. Tokio time is *paused* (`start_paused(true)`) so that
/// [`tokio::time::sleep`] calls inside production code (tooltip delay,
/// scrollbar idle fade, caret blink wake schedule) only advance when the
/// harness explicitly calls [`tokio::time::advance`] via
/// `Harness::advance_time`.
///
/// The redraw receiver is retained so `try_send` calls from production
/// code (state mutations, animation driver) never fail.
pub(crate) struct TestRuntime {
    pub(crate) runtime: Runtime,
    /// Held to keep the redraw channel open. v1 doesn't drain it; v1.1 may
    /// expose pending-redraw counts to tests.
    #[allow(dead_code)]
    redraw_rx: mpsc::Receiver<()>,
    pub(crate) redraw_tx: mpsc::Sender<()>,
}

impl TestRuntime {
    /// Build a current-thread tokio runtime with paused time and a
    /// bounded redraw channel.
    pub(crate) fn new() -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("tokio current-thread runtime should build");
        let (redraw_tx, redraw_rx) = mpsc::channel(16);
        Self {
            runtime,
            redraw_rx,
            redraw_tx,
        }
    }
}

/// Monotonic synthetic-timestamp generator used to stamp dispatched
/// `InputEvent`s deterministically.
///
/// Each call to [`Self::next`] advances the instant by 16 ms (one nominal
/// frame at 60 Hz) and the tick by 1.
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
            tick: self.next_tick,
        };
        self.next_instant += Duration::from_millis(16);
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
