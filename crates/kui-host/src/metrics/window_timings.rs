//! Per-window instrumentation hub and process registry (KUI v2 V0,
//! `metrics`).
//!
//! The window's owner builds one [`WindowTimings`] per window, hands it to
//! the window's loop (`WindowLoop::with_timings`), which commits each
//! frame's record and amends it with its drawable's reading, and keeps the
//! `Arc` to read it; the data outlives the window. Recording never
//! allocates after construction.
//!
//! The owner may also register the hub for the window's lifetime. The
//! registry only lists the registered windows' ids
//! ([`window_timings_sessions`]): nothing reads a hub through it yet, and
//! kui-app's f30 test uses it only to check that its harness registers
//! nothing.

use std::sync::Arc;
use std::time::Duration;

use kui_frame::timings::{FrameOutcome, FrameTimings, timing_epoch};
use parking_lot::Mutex;

use super::frame_timings_ring::FrameTimingsRing;
use super::input_latency::InputLatencyHistograms;
use crate::window::WindowId;

static WINDOW_TIMINGS: Mutex<Vec<Arc<WindowTimings>>> = Mutex::new(Vec::new());

/// One window's FrameTimings ring and input-latency histograms.
pub struct WindowTimings {
    session_id: WindowId,
    ring: FrameTimingsRing,
    input_latency: Mutex<Box<InputLatencyHistograms>>,
}

impl WindowTimings {
    /// A hub for `session_id` with a ring of `ring_capacity` records.
    ///
    /// `frame_interval` is unused: it started the link-slot grid the hub
    /// no longer keeps, and goes when kui-app's harness stops passing it.
    pub fn new(session_id: WindowId, frame_interval: Duration, ring_capacity: usize) -> Self {
        let _ = frame_interval;
        // Pin the stamp epoch before this window's first stamp.
        timing_epoch();
        Self {
            session_id,
            ring: FrameTimingsRing::new(ring_capacity),
            input_latency: Mutex::new(Box::default()),
        }
    }

    /// The window this hub belongs to.
    pub const fn session_id(&self) -> WindowId {
        self.session_id
    }

    /// The window's FrameTimings ring.
    pub const fn ring(&self) -> &FrameTimingsRing {
        &self.ring
    }

    /// A copy of the cumulative input-latency histograms.
    pub fn input_latency(&self) -> InputLatencyHistograms {
        (**self.input_latency.lock()).clone()
    }

    /// Recorder: a frame's record took its drawable's reading; an exact one
    /// feeds the input-to-glass histograms (the window loop).
    #[doc(hidden)]
    pub fn note_presented_glass(&self, record: &FrameTimings) {
        self.input_latency.lock().record_glass(record);
    }

    /// Recorder: commit a terminal frame record (the window loop). A
    /// submitted frame also feeds the input-latency histograms.
    #[doc(hidden)]
    pub fn commit_frame(&self, record: FrameTimings) {
        self.commit_frame_with_gpu(record, &[]);
    }

    /// Recorder: amend completed earlier frames from `gpu_done` and commit a
    /// terminal frame record under a single ring lock (the window loop). A
    /// submitted frame also feeds the input-latency histograms.
    #[doc(hidden)]
    pub fn commit_frame_with_gpu(
        &self,
        record: FrameTimings,
        gpu_done: &[crate::graphics::gpu_completion::FrameGpuCost],
    ) {
        if record.outcome == FrameOutcome::Submitted {
            self.input_latency.lock().record(&record);
        }
        self.ring.commit_with_gpu(record, gpu_done);
    }
}

/// Keeps a window's timings discoverable. Dropping it unregisters them.
///
/// The guard is keyed by hub identity, not by session id: dropping it
/// removes only its own hub. A newer hub registered under the same
/// [`WindowId`] stays registered.
#[must_use = "dropping the registration unregisters the window's timings"]
pub struct WindowTimingsRegistration {
    timings: Arc<WindowTimings>,
}

impl Drop for WindowTimingsRegistration {
    fn drop(&mut self) {
        WINDOW_TIMINGS
            .lock()
            .retain(|entry| !Arc::ptr_eq(entry, &self.timings));
    }
}

/// Register `timings` under its session id, replacing any stale entry
/// (when the window is made).
#[doc(hidden)]
pub fn register_window_timings(timings: &Arc<WindowTimings>) -> WindowTimingsRegistration {
    let session_id = timings.session_id();
    let mut registry = WINDOW_TIMINGS.lock();
    registry.retain(|entry| entry.session_id() != session_id);
    registry.push(Arc::clone(timings));
    drop(registry);
    WindowTimingsRegistration {
        timings: Arc::clone(timings),
    }
}

/// Session ids of every window whose timings are registered.
pub fn window_timings_sessions() -> Vec<WindowId> {
    WINDOW_TIMINGS
        .lock()
        .iter()
        .map(|entry| entry.session_id())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use kui_frame::timings::{FrameStage, PresentedSource};

    use super::*;
    use crate::metrics::InputSpan;

    fn window_timings_for_test() -> WindowTimings {
        WindowTimings::new(WindowId::next(), Duration::from_millis(10), 16)
    }

    fn submitted_record_with_input(base: Instant) -> FrameTimings {
        let mut record = FrameTimings::new(1);
        let mut span = InputSpan::default();
        span.note(
            base - Duration::from_millis(2),
            base - Duration::from_millis(1),
        );
        span.apply_to(&mut record);
        record.set_stamp(FrameStage::ProduceStart, base);
        record.set_stamp(FrameStage::PresentCalled, base + Duration::from_millis(3));
        record.outcome = FrameOutcome::Submitted;
        record.set_presented_lower_bound();
        record
    }

    #[test]
    fn commit_frame_feeds_the_ring_and_input_latency() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        let record = submitted_record_with_input(base);
        assert_eq!(
            record.presented_source,
            PresentedSource::PresentCallLowerBound
        );
        timings.commit_frame(record);

        assert_eq!(timings.ring().total_committed(), 1);
        assert_eq!(timings.input_latency().frames_with_input, 1);
    }

    #[test]
    fn non_submitted_outcomes_are_recorded_but_feed_no_latency() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        let mut record = submitted_record_with_input(base);
        record.outcome = FrameOutcome::SkippedTransient;
        timings.commit_frame(record);

        assert_eq!(timings.ring().total_committed(), 1);
        assert_eq!(timings.input_latency().frames_with_input, 0);
    }

    #[test]
    fn registration_follows_its_guard() {
        let timings = Arc::new(window_timings_for_test());
        let session = timings.session_id();
        assert!(!window_timings_sessions().contains(&session));
        let registration = register_window_timings(&timings);
        assert!(window_timings_sessions().contains(&session));
        drop(registration);
        assert!(!window_timings_sessions().contains(&session));
    }

    #[test]
    fn dropping_an_older_registration_keeps_a_newer_hub_with_the_same_session() {
        let older = Arc::new(window_timings_for_test());
        let session = older.session_id();
        let newer = Arc::new(WindowTimings::new(session, Duration::from_millis(10), 16));
        let older_registration = register_window_timings(&older);
        let newer_registration = register_window_timings(&newer);
        let registered = || {
            window_timings_sessions()
                .iter()
                .filter(|registered| **registered == session)
                .count()
        };

        drop(older_registration);
        assert_eq!(
            registered(),
            1,
            "dropping the older guard must not unregister the newer hub"
        );
        drop(newer_registration);
        assert_eq!(registered(), 0);
    }

    #[test]
    fn commit_frame_is_allocation_free_after_construction() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        let mut record = submitted_record_with_input(base);
        timings.commit_frame(record);
        let before = crate::alloc_counter::thread_snapshot();
        for frame_id in 2..1_002 {
            record.frame_id = frame_id;
            timings.commit_frame(record);
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(
            delta.is_zero(),
            "per-frame recording must not allocate: {delta:?}"
        );
    }
}
