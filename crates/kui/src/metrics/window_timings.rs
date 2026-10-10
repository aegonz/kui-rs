//! Per-window instrumentation hub and process registry (KUI v2 V0,
//! `metrics`).
//!
//! A `WindowTask` builds one [`WindowTimings`] per window, registers it for
//! the window's lifetime, and shares it with the window's render thread.
//! Readers (kui-canary, devtools, the perf harness) look it up by
//! [`WindowSessionId`] with [`window_timings`] and keep the `Arc`; the data
//! outlives the window. Recording never allocates after construction.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use kui_frame::timings::{
    FrameOutcome, FrameStage, FrameTimings, instant_from_stamp_ns, timing_epoch,
};
use parking_lot::Mutex;

use super::frame_timings_ring::FrameTimingsRing;
use super::gpu_timing::GpuTimingStatus;
use super::input_latency::InputLatencyHistograms;
use super::link_slots::{LinkSlotAccountant, LinkSlotCounters};
use crate::window::WindowSessionId;

static WINDOW_TIMINGS: Mutex<Vec<Arc<WindowTimings>>> = Mutex::new(Vec::new());

/// One window's FrameTimings ring, link-slot accountant, input-latency
/// histograms and GPU-timing status.
pub struct WindowTimings {
    session_id: WindowSessionId,
    ring: FrameTimingsRing,
    slots: Mutex<LinkSlotAccountant>,
    input_latency: Mutex<Box<InputLatencyHistograms>>,
    gpu_status: AtomicU8,
}

impl WindowTimings {
    /// A hub for `session_id` whose slot grid starts at `frame_interval`,
    /// with a ring of `ring_capacity` records.
    pub fn new(
        session_id: WindowSessionId,
        frame_interval: Duration,
        ring_capacity: usize,
    ) -> Self {
        // Pin the stamp epoch before this window's first stamp.
        timing_epoch();
        Self {
            session_id,
            ring: FrameTimingsRing::new(ring_capacity),
            slots: Mutex::new(LinkSlotAccountant::new(frame_interval)),
            input_latency: Mutex::new(Box::default()),
            gpu_status: AtomicU8::new(GpuTimingStatus::NotCompiled.as_u8()),
        }
    }

    /// The window this hub belongs to.
    pub const fn session_id(&self) -> WindowSessionId {
        self.session_id
    }

    /// The window's FrameTimings ring.
    pub const fn ring(&self) -> &FrameTimingsRing {
        &self.ring
    }

    /// Link-slot counters, with every slot closed as of `now`.
    ///
    /// Reading is not passive: a call before the window's first recorded
    /// event anchors the slot grid, so slot 0 starts at `now` and later
    /// slots are measured from this read.
    pub fn link_slot_counters(&self, now: Instant) -> LinkSlotCounters {
        self.slots.lock().counters_at(now)
    }

    /// A copy of the cumulative input-latency histograms.
    pub fn input_latency(&self) -> InputLatencyHistograms {
        (**self.input_latency.lock()).clone()
    }

    /// Whether GPU pass timing is active for this window.
    pub fn gpu_timing_status(&self) -> GpuTimingStatus {
        GpuTimingStatus::from_u8(self.gpu_status.load(Ordering::Relaxed))
    }

    /// Recorder: the window's frame loop woke (window task).
    #[doc(hidden)]
    pub fn note_wake(&self, at: Instant) {
        self.slots.lock().note_wake(at);
    }

    /// Recorder: whether demand is pending (window task).
    #[doc(hidden)]
    pub fn note_demand(&self, at: Instant, active: bool) {
        self.slots.lock().note_demand(at, active);
    }

    /// Recorder: a produce attempt was clean and published nothing (window
    /// task).
    #[doc(hidden)]
    pub fn note_clean_skip(&self, at: Instant) {
        self.slots.lock().note_clean_skip(at);
    }

    /// Recorder: a frame started production. Returns its slot (window task).
    #[doc(hidden)]
    pub fn note_produced(&self, at: Instant) -> u64 {
        self.slots.lock().note_produced(at)
    }

    /// Recorder: a frame of scheduler slot `info.slot` started production at
    /// `at` (window task, KUI v2 V1). It anchors the slot grid on the slot,
    /// counts the produce and, when `lane_continues`, keeps demand active from
    /// `at`. All under one lock, so a present the render thread commits
    /// concurrently cannot open a slot between them. Returns the frame's slot.
    #[doc(hidden)]
    pub fn note_produced_in_slot(
        &self,
        info: &kui_frame::FrameInfo,
        at: Instant,
        lane_continues: bool,
    ) -> u64 {
        let mut slots = self.slots.lock();
        slots.anchor(info.slot, info.begin, info.period);
        let slot = slots.note_produced(at);
        if lane_continues {
            slots.note_demand(at, true);
        }
        slot
    }

    /// Recorder: commit a terminal frame record (render thread, or
    /// `RenderThread::publish` for overwrites). A submitted frame also
    /// counts as presented for its produce slot and feeds the input-latency
    /// histograms; an empty-damage frame leaves its produce slot current
    /// (V1-D14).
    #[doc(hidden)]
    pub fn commit_frame(&self, record: FrameTimings) {
        if record.outcome == FrameOutcome::Submitted {
            if let Some(at) = record
                .stamp(FrameStage::PresentCalled)
                .and_then(instant_from_stamp_ns)
            {
                self.slots.lock().note_presented(record.slot_index, at);
            }
            self.input_latency.lock().record(&record);
        } else if record.outcome == FrameOutcome::SkippedEmptyDamage
            && let Some(at) = record
                .stamp(FrameStage::DamageDiffed)
                .and_then(instant_from_stamp_ns)
        {
            self.slots.lock().note_unchanged(record.slot_index, at);
        }
        self.ring.commit(record);
    }

    /// Recorder: publish the render thread's GPU-timing status.
    #[doc(hidden)]
    pub fn set_gpu_timing_status(&self, status: GpuTimingStatus) {
        self.gpu_status.store(status.as_u8(), Ordering::Relaxed);
    }
}

/// Keeps a window's timings discoverable. Dropping it unregisters them.
///
/// The guard is keyed by hub identity, not by session id: dropping it
/// removes only its own hub. A newer hub registered under the same
/// [`WindowSessionId`] (for example by `App::restore_window_sessions`)
/// stays registered.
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
/// (window-task construction).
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

/// The registered timings of `session_id`, while its window task lives.
///
/// Returns `None` before the window task is constructed and after it exits.
/// Keep the returned `Arc` to read after the window closes.
pub fn window_timings(session_id: WindowSessionId) -> Option<Arc<WindowTimings>> {
    WINDOW_TIMINGS
        .lock()
        .iter()
        .find(|entry| entry.session_id() == session_id)
        .cloned()
}

/// Session ids of every window whose timings are registered.
pub fn window_timings_sessions() -> Vec<WindowSessionId> {
    WINDOW_TIMINGS
        .lock()
        .iter()
        .map(|entry| entry.session_id())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::InputSpan;
    use kui_frame::timings::PresentedSource;

    fn window_timings_for_test() -> WindowTimings {
        WindowTimings::new(WindowSessionId::next(), Duration::from_millis(10), 16)
    }

    fn submitted_record_with_input(base: Instant, slot_index: u64) -> FrameTimings {
        let mut record = FrameTimings::new(1);
        record.slot_index = slot_index;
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
    fn commit_frame_feeds_the_ring_the_slots_and_input_latency() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        timings.note_wake(base);
        timings.note_demand(base, true);
        let slot = timings.note_produced(base);
        let record = submitted_record_with_input(base, slot);
        assert_eq!(
            record.presented_source,
            PresentedSource::PresentCallLowerBound
        );
        timings.commit_frame(record);

        assert_eq!(timings.ring().total_committed(), 1);
        assert_eq!(timings.input_latency().frames_with_input, 1);
        let counters = timings.link_slot_counters(base + Duration::from_millis(35));
        assert_eq!(counters.frames_produced, 1);
        assert_eq!(counters.frames_presented, 1);
        assert_eq!(counters.slots_presented, 1);
        assert_eq!(counters.slots_missed, 0);
    }

    #[test]
    fn non_submitted_outcomes_are_recorded_but_never_presented() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        let slot = timings.note_produced(base);
        let mut record = submitted_record_with_input(base, slot);
        record.outcome = FrameOutcome::Overwritten;
        timings.commit_frame(record);

        assert_eq!(timings.ring().total_committed(), 1);
        assert_eq!(timings.input_latency().frames_with_input, 0);
        assert_eq!(
            timings
                .link_slot_counters(base + Duration::from_millis(35))
                .frames_presented,
            0
        );
    }

    #[test]
    fn an_empty_damage_commit_leaves_its_produce_slot_current() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        timings.note_wake(base);
        timings.note_demand(base, true);
        let slot = timings.note_produced(base);
        let mut record = FrameTimings::new(1);
        record.slot_index = slot;
        record.set_stamp(FrameStage::ProduceStart, base);
        record.set_stamp(FrameStage::DamageDiffed, base + Duration::from_millis(2));
        record.outcome = FrameOutcome::SkippedEmptyDamage;
        timings.commit_frame(record);

        assert_eq!(timings.ring().total_committed(), 1);
        assert_eq!(timings.input_latency().frames_with_input, 0);
        let counters = timings.link_slot_counters(base + Duration::from_millis(35));
        assert_eq!(counters.slots_demanded, 1);
        assert_eq!(
            counters.slots_missed, 0,
            "V1-D14: an empty-damage frame is not a missed refresh"
        );
        assert_eq!(counters.slots_clean_skipped, 1);
        assert_eq!(counters.frames_presented, 0);
    }

    fn frame_info(slot: u64, begin: Instant) -> kui_frame::FrameInfo {
        let period = Duration::from_millis(10);
        kui_frame::FrameInfo {
            slot: kui_frame::SlotIndex(slot),
            begin,
            now: begin,
            target: begin + period,
            deadline: begin + period,
            period,
            kind: kui_frame::FrameKind::Content,
        }
    }

    #[test]
    fn a_produce_anchors_on_its_slot_and_keeps_a_continuing_lane() {
        let demanded = |lane_continues: bool| {
            let timings = window_timings_for_test();
            let base = timing_epoch() + Duration::from_secs(1);
            assert_eq!(
                timings.note_produced_in_slot(&frame_info(7, base), base, lane_continues),
                7
            );
            // Slots 7-9 close at 55 ms: the produce slot and the two after it.
            timings
                .link_slot_counters(base + Duration::from_millis(55))
                .slots_demanded
        };
        assert_eq!(demanded(true), 3);
        assert_eq!(demanded(false), 1);
    }

    #[test]
    fn gpu_status_round_trips() {
        let timings = window_timings_for_test();
        assert_eq!(timings.gpu_timing_status(), GpuTimingStatus::NotCompiled);
        timings.set_gpu_timing_status(GpuTimingStatus::Active);
        assert_eq!(timings.gpu_timing_status(), GpuTimingStatus::Active);
    }

    #[test]
    fn registry_lookup_follows_the_registration_guard() {
        let timings = Arc::new(window_timings_for_test());
        let session = timings.session_id();
        assert!(window_timings(session).is_none());
        let registration = register_window_timings(&timings);
        assert!(window_timings(session).is_some_and(|found| Arc::ptr_eq(&found, &timings)));
        assert!(window_timings_sessions().contains(&session));
        drop(registration);
        assert!(window_timings(session).is_none());
    }

    #[test]
    fn dropping_an_older_registration_keeps_a_newer_hub_with_the_same_session() {
        // `App::restore_window_sessions` can hand two windows one session id.
        let older = Arc::new(window_timings_for_test());
        let session = older.session_id();
        let newer = Arc::new(WindowTimings::new(session, Duration::from_millis(10), 16));
        let older_registration = register_window_timings(&older);
        let newer_registration = register_window_timings(&newer);

        drop(older_registration);
        assert!(
            window_timings(session).is_some_and(|found| Arc::ptr_eq(&found, &newer)),
            "dropping the older guard must not unregister the newer hub"
        );
        assert_eq!(
            window_timings_sessions()
                .iter()
                .filter(|registered| **registered == session)
                .count(),
            1
        );

        drop(newer_registration);
        assert!(window_timings(session).is_none());
    }

    #[test]
    fn commit_frame_is_allocation_free_after_construction() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        let slot = timings.note_produced(base);
        let mut record = submitted_record_with_input(base, slot);
        timings.commit_frame(record);
        let before = crate::alloc_counter::thread_snapshot();
        for frame_id in 2..1_002 {
            record.frame_id = frame_id;
            timings.note_wake(base);
            timings.commit_frame(record);
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(
            delta.is_zero(),
            "per-frame recording must not allocate: {delta:?}"
        );
    }
}
