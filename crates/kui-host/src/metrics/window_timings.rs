//! Per-window instrumentation hub and process registry (KUI v2 V0,
//! `metrics`).
//!
//! A `WindowTask` builds one [`WindowTimings`] per window, registers it for
//! the window's lifetime, and shares it with the window's render thread.
//! Readers (kui-canary, devtools, the perf harness) look it up by
//! [`WindowId`] with [`window_timings`] and keep the `Arc`; the data
//! outlives the window. Recording never allocates after construction.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_frame::timings::{
    FrameOutcome, FrameStage, FrameTimings, LatchCarry, instant_from_stamp_ns, timing_epoch,
};
use kui_frame::{
    LATENESS_BUCKETS, LATENESS_SUMMARIES, LatenessChange, LatenessHistogram, LinkLateness,
    ReserveReport, SlotOutcome, SlotOutcomeCounts, TickArrival,
};
use parking_lot::Mutex;

use super::frame_timings_ring::FrameTimingsRing;
use super::gpu_timing::GpuTimingStatus;
use super::input_latency::InputLatencyHistograms;
use super::link_slots::{LinkSlotAccountant, LinkSlotCounters};
use crate::window::WindowId;

static WINDOW_TIMINGS: Mutex<Vec<Arc<WindowTimings>>> = Mutex::new(Vec::new());

/// One window's FrameTimings ring, link-slot accountant, input-latency
/// histograms, GPU-timing status and slot-outcome counts.
pub struct WindowTimings {
    session_id: WindowId,
    ring: FrameTimingsRing,
    slots: Mutex<LinkSlotAccountant>,
    input_latency: Mutex<Box<InputLatencyHistograms>>,
    gpu_status: AtomicU8,
    /// When the window's OS occlusion began, if it is occluded (T3 fail-fast).
    occluded_since: Mutex<Option<Instant>>,
    /// The last link tick's period in nanoseconds; 0 before the first tick.
    link_period_ns: AtomicU64,
    /// Per-slot outcome counts (A9), indexed by `SlotOutcome::index`.
    /// `SkippedMissed` stays 0 here: [`Self::slot_outcomes`] reads it from
    /// the link-slot accountant.
    slot_outcomes: [AtomicU64; SlotOutcome::ALL.len()],
    /// The window UI thread's QoS: 0 before the thread recorded it, 1 set,
    /// 2 not set (DLH-j).
    qos: AtomicU8,
    /// The render thread's display-depth reading; [`NO_DEPTH`] for none.
    display_depth: AtomicI64,
    /// Times the display-depth reading changed value.
    display_depth_changes: AtomicU64,
    /// The present mode the render thread last presented in
    /// ([`present_mode_code`]); 0 before the first present.
    present_mode: AtomicU8,
    /// Readings from drawables the surface dropped without a present.
    presented_discarded: AtomicU64,
    /// Readings for a drawable neither presented nor dropped as far as the
    /// render thread knows.
    presented_unmatched: AtomicU64,
    /// Readings that joined their frame after its record left the amend
    /// search.
    presented_amend_missed: AtomicU64,
    /// Presented readings the ring overwrote before the render thread
    /// drained them.
    presented_dropped: AtomicU64,
    /// Presented frames given up before their reading arrived.
    presented_given_up: AtomicU64,
    /// Times the render thread woke with no frame to read readings.
    presented_timed_wakes: AtomicU64,
    /// Frames whose GPU cost was never measured.
    gpu_costs_unmeasured: AtomicU64,
    /// Frames whose GPU cost was measured after their record was gone.
    gpu_costs_unplaced: AtomicU64,
    /// Presented frames the late latch's join dropped when a later frame
    /// took their entry while they waited for their GPU time.
    latch_joins_lapped: AtomicU64,
    /// Frames the late latch's join dropped because a cost it waited for
    /// will never come.
    latch_joins_abandoned: AtomicU64,
    /// The window task's link lateness ([`LinkLateness`]): its histograms
    /// in `LatenessSummary::ALL`'s order, then its counts.
    link_lateness: [LatenessCells; LATENESS_SUMMARIES],
    link_coalesced: AtomicU64,
    link_undelivered: AtomicU64,
    link_landed_while_busy: AtomicU64,
    /// [`TickArrival`]: 0 `Punctual`, 1 `Late`.
    link_tick_arrival: AtomicU8,
    /// The learned latch reserve's report, copied on a change.
    latch_reserve: Mutex<ReserveReport>,
    /// When the host first asked the window to show.
    shown_at: OnceLock<Instant>,
    /// When the system first reported the window visible.
    visible_at: OnceLock<Instant>,
}

/// One [`LatenessHistogram`] as atomics.
#[derive(Debug)]
struct LatenessCells {
    buckets: [AtomicU32; LATENESS_BUCKETS],
    samples: AtomicU64,
    max_ns: AtomicU64,
}

impl LatenessCells {
    fn new() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU32::new(0)),
            samples: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
        }
    }

    fn load(&self) -> LatenessHistogram {
        LatenessHistogram::from_parts(
            std::array::from_fn(|bucket| self.buckets[bucket].load(Ordering::Relaxed)),
            self.samples.load(Ordering::Relaxed),
            self.max_ns.load(Ordering::Relaxed),
        )
    }
}

/// [`WindowTimings::display_depth`]'s "no reading".
const NO_DEPTH: i64 = i64::MIN;

/// A present mode as [`WindowTimings`] stores it: 0 for none.
const fn present_mode_code(mode: Option<wgpu::PresentMode>) -> u8 {
    match mode {
        None => 0,
        Some(wgpu::PresentMode::AutoVsync) => 1,
        Some(wgpu::PresentMode::AutoNoVsync) => 2,
        Some(wgpu::PresentMode::Fifo) => 3,
        Some(wgpu::PresentMode::FifoRelaxed) => 4,
        Some(wgpu::PresentMode::Immediate) => 5,
        Some(wgpu::PresentMode::Mailbox) => 6,
    }
}

/// Inverse of [`present_mode_code`].
const fn present_mode_from_code(code: u8) -> Option<wgpu::PresentMode> {
    match code {
        1 => Some(wgpu::PresentMode::AutoVsync),
        2 => Some(wgpu::PresentMode::AutoNoVsync),
        3 => Some(wgpu::PresentMode::Fifo),
        4 => Some(wgpu::PresentMode::FifoRelaxed),
        5 => Some(wgpu::PresentMode::Immediate),
        6 => Some(wgpu::PresentMode::Mailbox),
        _ => None,
    }
}

/// Presented readings that reached no frame record, since the window
/// opened, by cause. A frame whose reading is lost keeps its present-call
/// lower bound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentedCounters {
    /// Readings from drawables the surface dropped without presenting them
    /// (a skipped frame, a configure, a lost surface). Metal reports these
    /// too, with no time; they are expected.
    pub discarded: u64,
    /// Readings for a drawable the render thread neither presented nor
    /// dropped as far as it remembers: a failed join. Should stay 0.
    pub unmatched: u64,
    /// Readings that found their frame after its record had left the
    /// amend search (`GPU_AMEND_SCAN` records back).
    pub amend_missed: u64,
    /// Readings the ring overwrote before the render thread drained them.
    pub dropped: u64,
    /// Presented frames the render thread stopped waiting for: its table
    /// of frames awaiting a reading was full.
    pub given_up: u64,
}

impl WindowTimings {
    /// A hub for `session_id` whose slot grid starts at `frame_interval`,
    /// with a ring of `ring_capacity` records.
    pub fn new(session_id: WindowId, frame_interval: Duration, ring_capacity: usize) -> Self {
        // Pin the stamp epoch before this window's first stamp.
        timing_epoch();
        Self {
            session_id,
            ring: FrameTimingsRing::new(ring_capacity),
            slots: Mutex::new(LinkSlotAccountant::new(frame_interval)),
            input_latency: Mutex::new(Box::default()),
            gpu_status: AtomicU8::new(GpuTimingStatus::NotCompiled.as_u8()),
            occluded_since: Mutex::new(None),
            link_period_ns: AtomicU64::new(0),
            slot_outcomes: [const { AtomicU64::new(0) }; SlotOutcome::ALL.len()],
            qos: AtomicU8::new(0),
            display_depth: AtomicI64::new(NO_DEPTH),
            display_depth_changes: AtomicU64::new(0),
            present_mode: AtomicU8::new(0),
            presented_discarded: AtomicU64::new(0),
            presented_unmatched: AtomicU64::new(0),
            presented_amend_missed: AtomicU64::new(0),
            presented_dropped: AtomicU64::new(0),
            presented_given_up: AtomicU64::new(0),
            presented_timed_wakes: AtomicU64::new(0),
            gpu_costs_unmeasured: AtomicU64::new(0),
            gpu_costs_unplaced: AtomicU64::new(0),
            latch_joins_lapped: AtomicU64::new(0),
            latch_joins_abandoned: AtomicU64::new(0),
            link_lateness: std::array::from_fn(|_| LatenessCells::new()),
            link_coalesced: AtomicU64::new(0),
            link_undelivered: AtomicU64::new(0),
            link_landed_while_busy: AtomicU64::new(0),
            link_tick_arrival: AtomicU8::new(0),
            latch_reserve: Mutex::new(ReserveReport::EMPTY),
            shown_at: OnceLock::new(),
            visible_at: OnceLock::new(),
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

    /// Link-slot counters, with every slot closed as of `now`.
    ///
    /// Reading is not passive: a call before the window's first recorded
    /// event anchors the slot grid, so slot 0 starts at `now` and later
    /// slots are measured from this read.
    pub fn link_slot_counters(&self, now: Instant) -> LinkSlotCounters {
        self.slots.lock().counters_at(now)
    }

    /// Whether a scheduler slot anchored the hub's slot grid (tests).
    #[cfg(test)]
    pub(crate) fn slot_grid_linked(&self) -> bool {
        self.slots.lock().linked()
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

    /// Recorder: a paced frame started production at `at`: counted as
    /// [`Self::note_produced_in_slot`] counts it, without anchoring the slot
    /// grid, since the pacer's `begin` is on its own grid, not the
    /// scheduler's slots. A paced window's grid is therefore never linked
    /// to the link's ticks: its produced and presented counts hold, its
    /// per-slot missed and clean counts do not apply.
    #[doc(hidden)]
    pub fn note_produced_paced(&self, at: Instant, lane_continues: bool) -> u64 {
        let mut slots = self.slots.lock();
        let slot = slots.note_produced(at);
        if lane_continues {
            slots.note_demand(at, true);
        }
        slot
    }

    /// Recorder: a display-link tick began a refresh (window task, V1-D21).
    #[doc(hidden)]
    pub fn note_link_tick(&self, timestamp: Instant, period: Duration) {
        let period_ns = u64::try_from(period.as_nanos()).unwrap_or(u64::MAX);
        self.link_period_ns.store(period_ns, Ordering::Relaxed);
        self.slots.lock().note_link_tick(timestamp, period);
    }

    /// Recorder: the host asked the window to show at `at` (main thread).
    /// The first call counts.
    #[doc(hidden)]
    pub fn note_shown(&self, at: Instant) {
        let _ = self.shown_at.set(at);
    }

    /// Recorder: the system reported the window visible at `at` (main
    /// thread). The first report counts; a later one costs one load.
    #[doc(hidden)]
    pub fn note_visible(&self, at: Instant) {
        if self.visible_at.get().is_none() {
            let _ = self.visible_at.set(at);
        }
    }

    /// When the host first asked the window to show, if it has.
    pub fn shown_at(&self) -> Option<Instant> {
        self.shown_at.get().copied()
    }

    /// When the system first reported the window visible, if it has: the
    /// earliest the window's render thread can take a drawable.
    pub fn visible_at(&self) -> Option<Instant> {
        self.visible_at.get().copied()
    }

    /// Recorder: the window's OS occlusion changed at `at` (window task).
    #[doc(hidden)]
    pub fn note_occluded(&self, at: Instant, occluded: bool) {
        let mut since = self.occluded_since.lock();
        if occluded {
            since.get_or_insert(at);
        } else {
            *since = None;
        }
    }

    /// Whether the window has been occluded for at least `limit` at `now`.
    ///
    /// The T3 fail-fast reads it (MOD-14). An occluded V1 window produces
    /// no frame, so no `SkippedOccluded` record reports the occlusion.
    pub fn occluded_for(&self, now: Instant, limit: Duration) -> bool {
        self.occluded_since
            .lock()
            .is_some_and(|since| now.saturating_duration_since(since) >= limit)
    }

    /// The period the window's last link tick reported.
    ///
    /// `None` before the first tick, and after a tick that reported no
    /// period. Only a tick sets it. The slot grid's period is not the link's:
    /// every produced frame anchors the grid on the scheduler's period, and
    /// a move event sets that from the monitor's reported rate whether or
    /// not the link followed the window.
    ///
    /// While the window has demand the link runs at its display's maximum
    /// (ADR-047 O6), so a tick then reports that display's native period.
    /// The canary's display-move runs wait on it.
    pub fn link_period(&self) -> Option<Duration> {
        NonZeroU64::new(self.link_period_ns.load(Ordering::Relaxed))
            .map(|period_ns| Duration::from_nanos(period_ns.get()))
    }

    /// Recorder: one slot ended as `outcome` (render thread, frame step,
    /// window task). Relaxed: a counter that orders nothing.
    #[doc(hidden)]
    pub fn note_slot_outcome(&self, outcome: SlotOutcome) {
        self.slot_outcomes[outcome.index()].fetch_add(1, Ordering::Relaxed);
    }

    /// Per-slot outcome counts since the window opened, with every slot
    /// closed as of `now` for `SkippedMissed` (the accountant's
    /// `slots_missed`; reading anchors its grid, as
    /// [`Self::link_slot_counters`] does). The counts are not a partition:
    /// `WaitedForLatch` is counted beside the frame's own outcome.
    pub fn slot_outcomes(&self, now: Instant) -> SlotOutcomeCounts {
        let mut counts = SlotOutcomeCounts::default();
        for outcome in SlotOutcome::ALL {
            counts.add(
                outcome,
                self.slot_outcomes[outcome.index()].load(Ordering::Relaxed),
            );
        }
        counts.add(
            SlotOutcome::SkippedMissed,
            self.link_slot_counters(now).slots_missed,
        );
        counts
    }

    /// Whether this window's frame threads run at user-interactive QoS
    /// (DLH-j): its UI thread set the class, and no frame thread in the
    /// process (render, link or UI) failed to set it. `None` until the UI
    /// thread records its own result. `Some(false)` on a platform without
    /// QoS classes.
    pub fn qos_ok(&self) -> Option<bool> {
        Self::qos_from(
            self.qos.load(Ordering::Relaxed),
            kui_frame::qos::failure_count(),
        )
    }

    /// [`Self::qos_ok`] from the UI thread's recorded QoS state and the
    /// process's count of failed QoS calls.
    const fn qos_from(state: u8, failures: u32) -> Option<bool> {
        match state {
            0 => None,
            state => Some(state == 1 && failures == 0),
        }
    }

    /// Recorder: whether the window's UI thread set user-interactive QoS
    /// (the UI thread, as it starts).
    #[doc(hidden)]
    pub fn note_qos(&self, ui_thread_set: bool) {
        self.qos
            .store(if ui_thread_set { 1 } else { 2 }, Ordering::Relaxed);
    }

    /// The window's display depth: how many refreshes after the one a
    /// frame aimed at its drawable usually reached the glass, the most
    /// common value over the window's recent presented frames
    /// (`kui_frame::DisplayDepth`).
    ///
    /// `None` until enough frames carry their drawable's presented time
    /// (only on Metal), and again for a while after the window changes
    /// display or present mode, which start the reading over. It is a
    /// reading: nothing in KUI acts on it.
    pub fn display_depth(&self) -> Option<i64> {
        match self.display_depth.load(Ordering::Relaxed) {
            NO_DEPTH => None,
            depth => Some(depth),
        }
    }

    /// Recorder: the render thread's depth reading, which it notes after
    /// every drain of the presented times; a change of value is counted.
    /// Relaxed: a reading that orders nothing, written by one thread.
    #[doc(hidden)]
    pub fn note_display_depth(&self, depth: Option<i64>) {
        let depth = depth.unwrap_or(NO_DEPTH);
        if self.display_depth.swap(depth, Ordering::Relaxed) != depth {
            self.display_depth_changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// How many times the display-depth reading changed value since the
    /// window opened, a change to or from "no reading" (a reset after a
    /// display or present-mode change) included.
    pub fn display_depth_changes(&self) -> u64 {
        self.display_depth_changes.load(Ordering::Relaxed)
    }

    /// The present mode the window's frames were last presented in, `None`
    /// before its first present.
    pub fn present_mode(&self) -> Option<wgpu::PresentMode> {
        present_mode_from_code(self.present_mode.load(Ordering::Relaxed))
    }

    /// Recorder: the render thread presents in `mode` from now on (render
    /// thread, on a change only). Relaxed: a reading that orders nothing.
    #[doc(hidden)]
    pub fn note_present_mode(&self, mode: Option<wgpu::PresentMode>) {
        self.present_mode
            .store(present_mode_code(mode), Ordering::Relaxed);
    }

    /// Presented readings that reached no frame record, since the window
    /// opened.
    pub fn presented_counters(&self) -> PresentedCounters {
        PresentedCounters {
            discarded: self.presented_discarded.load(Ordering::Relaxed),
            unmatched: self.presented_unmatched.load(Ordering::Relaxed),
            amend_missed: self.presented_amend_missed.load(Ordering::Relaxed),
            dropped: self.presented_dropped.load(Ordering::Relaxed),
            given_up: self.presented_given_up.load(Ordering::Relaxed),
        }
    }

    /// Recorder: a dropped drawable's reading arrived (render thread).
    #[doc(hidden)]
    pub fn note_presented_discarded(&self) {
        self.presented_discarded.fetch_add(1, Ordering::Relaxed);
    }

    /// Recorder: a reading joined no frame (render thread).
    #[doc(hidden)]
    pub fn note_presented_unmatched(&self) {
        self.presented_unmatched.fetch_add(1, Ordering::Relaxed);
    }

    /// Recorder: a reading's record had left the amend search (render
    /// thread).
    #[doc(hidden)]
    pub fn note_presented_amend_missed(&self) {
        self.presented_amend_missed.fetch_add(1, Ordering::Relaxed);
    }

    /// Recorder: the ring overwrote `count` readings (render thread).
    #[doc(hidden)]
    pub fn note_presented_dropped(&self, count: u64) {
        self.presented_dropped.fetch_add(count, Ordering::Relaxed);
    }

    /// Recorder: a presented frame was given up (render thread).
    #[doc(hidden)]
    pub fn note_presented_given_up(&self) {
        self.presented_given_up.fetch_add(1, Ordering::Relaxed);
    }

    /// How many times the render thread woke with no frame, only to read
    /// the readings of frames it had presented: at most once per burst of
    /// frames, never while every reading is in.
    pub fn presented_timed_wakes(&self) -> u64 {
        self.presented_timed_wakes.load(Ordering::Relaxed)
    }

    /// Frames whose GPU cost was never measured: the sentinel ring was
    /// full or Metal gave no sentinel, or the sentinel errored or read no
    /// end time. Their records read `gpu_cost_ns: None` for good. A frame
    /// whose cost is still on its way is not counted.
    pub fn gpu_costs_unmeasured(&self) -> u64 {
        self.gpu_costs_unmeasured.load(Ordering::Relaxed)
    }

    /// Frames whose GPU cost was measured but found no record: it arrived
    /// after the record left the amend search (overwritten in the ring).
    pub fn gpu_costs_unplaced(&self) -> u64 {
        self.gpu_costs_unplaced.load(Ordering::Relaxed)
    }

    /// Presented frames whose costs the late latch's estimator never took
    /// because a later frame took their entry in the join while they waited
    /// for their GPU time (`kui_frame::StageCostJoin::lapped`): the GPU
    /// lagged more than [`kui_frame::JOIN_PENDING`] frames. Zero at a steady
    /// frame rate; any other value means the array is too small.
    pub fn latch_joins_lapped(&self) -> u64 {
        self.latch_joins_lapped.load(Ordering::Relaxed)
    }

    /// Published frames whose costs the late latch's estimator never took
    /// because one will never come (`kui_frame::StageCostJoin::abandoned`):
    /// a frame with no render cost (a skipped present, a displaced frame, a
    /// rider configure, a newer frame's feedback first), or whose GPU time
    /// the sentinel ring never measured. Every skipped present counts here,
    /// so read it beside the skipped slot outcomes; it is not expected to
    /// be zero.
    pub fn latch_joins_abandoned(&self) -> u64 {
        self.latch_joins_abandoned.load(Ordering::Relaxed)
    }

    /// Recorder: the late latch's join totals, as its window task last read
    /// them (window task, only when one changed).
    #[doc(hidden)]
    pub fn set_latch_join_losses(&self, lapped: u64, abandoned: u64) {
        self.latch_joins_lapped.store(lapped, Ordering::Relaxed);
        self.latch_joins_abandoned
            .store(abandoned, Ordering::Relaxed);
    }

    /// Recorder: more frames whose GPU cost never reached their record,
    /// `unmeasured` never measured and `unplaced` measured with no record
    /// left to take it (render thread).
    #[doc(hidden)]
    pub fn note_gpu_costs_lost(&self, unmeasured: u64, unplaced: u64) {
        if unmeasured > 0 {
            self.gpu_costs_unmeasured
                .fetch_add(unmeasured, Ordering::Relaxed);
        }
        if unplaced > 0 {
            self.gpu_costs_unplaced
                .fetch_add(unplaced, Ordering::Relaxed);
        }
    }

    /// How late the window's loop woke for its deadlines and took its
    /// display link's ticks, and how late its planned frames started, since
    /// the window opened ([`LinkLateness`]).
    /// Each field is read on its own, so a read that races the window
    /// task's copy can mix one sample's counts: a summary is exact once the
    /// window is quiet, and within a sample of it otherwise.
    pub fn link_lateness(&self) -> LinkLateness {
        LinkLateness::from_parts(
            std::array::from_fn(|index| self.link_lateness[index].load()),
            self.link_coalesced.load(Ordering::Relaxed),
            self.link_undelivered.load(Ordering::Relaxed),
            self.link_landed_while_busy.load(Ordering::Relaxed),
            match self.link_tick_arrival.load(Ordering::Relaxed) {
                0 => TickArrival::Punctual,
                _ => TickArrival::Late,
            },
        )
    }

    /// Recorder: the window task's summary after a tick or deadline it
    /// took. It copies the one bucket `change` names, that histogram's
    /// sample count and max, and the three counts: at most six relaxed
    /// stores. One writer; the stores order nothing.
    #[doc(hidden)]
    pub fn note_link_lateness(&self, lateness: &LinkLateness, change: Option<LatenessChange>) {
        if let Some(LatenessChange { summary, bucket }) = change {
            let cells = &self.link_lateness[summary.index()];
            let histogram = lateness.histogram(summary);
            cells.buckets[bucket].store(histogram.buckets()[bucket], Ordering::Relaxed);
            cells.samples.store(histogram.samples(), Ordering::Relaxed);
            cells.max_ns.store(histogram.max_ns(), Ordering::Relaxed);
        }
        self.link_coalesced
            .store(lateness.coalesced(), Ordering::Relaxed);
        self.link_undelivered
            .store(lateness.undelivered(), Ordering::Relaxed);
        self.link_landed_while_busy
            .store(lateness.landed_while_busy(), Ordering::Relaxed);
    }

    /// The window's learned latch reserve: m per (display, frame
    /// latency) with its steps up and down, reserve misses, cost misses,
    /// frames at the ceiling, oscillations and depth-stretch frames, the
    /// current key and the floor. Empty until the window's first exact
    /// presented reading.
    pub fn latch_reserve(&self) -> ReserveReport {
        *self.latch_reserve.lock()
    }

    /// Recorder: the render thread's reserve report, on a change.
    #[doc(hidden)]
    pub fn note_latch_reserve(&self, report: &ReserveReport) {
        *self.latch_reserve.lock() = *report;
    }

    /// Recorder: the window's link's tick arrival kind, stored beside the
    /// summary when the window task starts.
    #[doc(hidden)]
    pub fn note_link_tick_arrival(&self, arrival: TickArrival) {
        let encoded = match arrival {
            TickArrival::Punctual => 0,
            TickArrival::Late => 1,
        };
        self.link_tick_arrival.store(encoded, Ordering::Relaxed);
    }

    /// Recorder: a frame's record took its drawable's reading; an exact one
    /// feeds the input-to-glass histograms (render thread).
    #[doc(hidden)]
    pub fn note_presented_glass(&self, record: &FrameTimings) {
        self.input_latency.lock().record_glass(record);
    }

    /// Recorder: the render thread woke to read readings (render thread).
    #[doc(hidden)]
    pub fn note_presented_timed_wake(&self) {
        self.presented_timed_wakes.fetch_add(1, Ordering::Relaxed);
    }

    /// Recorder: commit a terminal frame record (render thread, or
    /// `RenderThread::publish` for overwrites). A submitted frame also
    /// counts as presented for its produce slot and feeds the input-latency
    /// histograms; an empty-damage frame leaves its produce slot current
    /// (V1-D14).
    #[doc(hidden)]
    pub fn commit_frame(&self, record: FrameTimings) {
        self.commit_frame_amending(record, &[], &LatchCarry::default());
    }

    /// Recorder: [`Self::commit_frame`], and under the ring's same lock
    /// set what the frame carries for earlier frames on their own records
    /// ([`FrameTimingsRing::commit_amending`]): each `(frame id, GPU cost
    /// in ns)` its present's poll read, and the late latch's figures the
    /// frame carries (the previous frame's u, the joined frames' GPU
    /// terms). One lock per present. Returns how many GPU costs found no
    /// record.
    #[doc(hidden)]
    pub fn commit_frame_amending(
        &self,
        record: FrameTimings,
        gpu_costs: &[(u64, u64)],
        latch: &LatchCarry,
    ) -> u32 {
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
        self.ring.commit_amending(record, gpu_costs, latch)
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
/// [`WindowId`] (for example by `App::restore_window_sessions`)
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
pub fn window_timings(session_id: WindowId) -> Option<Arc<WindowTimings>> {
    WINDOW_TIMINGS
        .lock()
        .iter()
        .find(|entry| entry.session_id() == session_id)
        .cloned()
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
    use super::*;
    use crate::metrics::InputSpan;
    use kui_frame::timings::PresentedSource;

    fn window_timings_for_test() -> WindowTimings {
        WindowTimings::new(WindowId::next(), Duration::from_millis(10), 16)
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
    fn a_window_keeps_its_first_show_and_visible_report() {
        let timings = window_timings_for_test();
        assert_eq!((timings.shown_at(), timings.visible_at()), (None, None));
        let base = timing_epoch() + Duration::from_secs(1);
        timings.note_shown(base);
        timings.note_visible(base + Duration::from_millis(12));
        timings.note_shown(base + Duration::from_secs(1));
        timings.note_visible(base + Duration::from_secs(2));
        assert_eq!(timings.shown_at(), Some(base));
        assert_eq!(timings.visible_at(), Some(base + Duration::from_millis(12)));
    }

    #[test]
    fn the_display_depth_is_unknown_until_the_render_thread_reads_one() {
        let timings = window_timings_for_test();
        assert_eq!(timings.display_depth(), None);
        timings.note_display_depth(Some(3));
        assert_eq!(timings.display_depth(), Some(3));
        timings.note_display_depth(Some(-1));
        assert_eq!(timings.display_depth(), Some(-1));
        timings.note_display_depth(None);
        assert_eq!(timings.display_depth(), None);
    }

    #[test]
    fn display_depth_changes_count_each_new_value() {
        let timings = window_timings_for_test();
        assert_eq!(timings.display_depth_changes(), 0);
        timings.note_display_depth(None);
        assert_eq!(timings.display_depth_changes(), 0, "still no reading");
        for depth in [Some(2), Some(2), Some(2), Some(3), Some(2), None, Some(2)] {
            timings.note_display_depth(depth);
        }
        assert_eq!(
            timings.display_depth_changes(),
            5,
            "none to 2, 2 to 3, 3 to 2, 2 to none, none to 2"
        );
        assert_eq!(timings.display_depth(), Some(2));
    }

    #[test]
    fn the_present_mode_is_the_last_one_noted() {
        let timings = window_timings_for_test();
        assert_eq!(timings.present_mode(), None, "before the first present");
        for mode in [
            wgpu::PresentMode::AutoVsync,
            wgpu::PresentMode::AutoNoVsync,
            wgpu::PresentMode::Fifo,
            wgpu::PresentMode::FifoRelaxed,
            wgpu::PresentMode::Immediate,
            wgpu::PresentMode::Mailbox,
        ] {
            timings.note_present_mode(Some(mode));
            assert_eq!(timings.present_mode(), Some(mode));
        }
        timings.note_present_mode(None);
        assert_eq!(timings.present_mode(), None);
    }

    #[test]
    fn presented_counters_count_what_never_joined() {
        let timings = window_timings_for_test();
        assert_eq!(timings.presented_counters(), PresentedCounters::default());
        timings.note_presented_discarded();
        timings.note_presented_discarded();
        timings.note_presented_unmatched();
        timings.note_presented_amend_missed();
        timings.note_presented_dropped(3);
        timings.note_presented_given_up();
        timings.note_presented_given_up();
        assert_eq!(
            timings.presented_counters(),
            PresentedCounters {
                discarded: 2,
                unmatched: 1,
                amend_missed: 1,
                dropped: 3,
                given_up: 2,
            },
            "each cause has its own counter"
        );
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
            native_period: period,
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
    fn slot_outcomes_count_each_note_and_read_missed_slots_from_the_accountant() {
        use kui_frame::SlotOutcome;

        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        timings.note_wake(base);
        timings.note_demand(base, true);
        timings.note_produced(base);
        timings.note_slot_outcome(SlotOutcome::Produced);
        timings.note_slot_outcome(SlotOutcome::Produced);
        timings.note_slot_outcome(SlotOutcome::IdenticalComposite);
        // Demanded from `base`, never presented: the slots up to `now` are
        // missed.
        let now = base + Duration::from_millis(35);
        let counts = timings.slot_outcomes(now);
        assert_eq!(counts.get(SlotOutcome::Produced), 2);
        assert_eq!(counts.get(SlotOutcome::IdenticalComposite), 1);
        assert_eq!(counts.get(SlotOutcome::Replaced), 0);
        let missed = timings.link_slot_counters(now).slots_missed;
        assert!(missed >= 1, "the demanded slots closed unpresented");
        assert_eq!(counts.get(SlotOutcome::SkippedMissed), missed);
    }

    #[test]
    fn slot_outcome_counts_serialize_as_a_map_by_variant_name() {
        use kui_frame::{SlotOutcome, SlotOutcomeCounts};

        let mut counts = SlotOutcomeCounts::default();
        counts.add(SlotOutcome::Replaced, 3);
        let json = serde_json::to_value(counts).expect("counts serialize");
        let map = json.as_object().expect("a map");
        assert_eq!(map.len(), SlotOutcome::ALL.len(), "one key a variant");
        assert_eq!(map["Replaced"], 3);
        assert_eq!(map["Produced"], 0);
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
    fn link_lateness_copies_each_change_and_reads_back_the_summary() {
        let timings = WindowTimings::new(WindowId::next(), Duration::from_micros(8_333), 16);
        assert_eq!(timings.link_lateness(), LinkLateness::default());
        let mut tracker = kui_frame::LinkLatenessTracker::default();
        tracker.set_tick_arrival(TickArrival::Late);
        timings.note_link_tick_arrival(TickArrival::Late);
        let at = Instant::now();
        let period = Duration::from_micros(8_333);
        let tick = |k: u32| kui_frame::LinkTick {
            timestamp: at + period * k,
            target: at + period * (k + 1),
            period,
            native_period: period,
        };
        let changes = [
            tracker.on_deadline(at, at + Duration::from_micros(300)),
            tracker.on_tick(&tick(0), 1, kui_frame::TickTaken::Parked, at),
            tracker.on_tick(&tick(4), 4, kui_frame::TickTaken::Busy, at + period * 4),
            tracker.on_tick(&tick(5), 5, kui_frame::TickTaken::AfterSample, at),
            Some(tracker.on_frame_start(
                kui_frame::FrameStart::Latch,
                at,
                at + Duration::from_micros(40),
            )),
        ];
        for change in changes {
            timings.note_link_lateness(tracker.summary(), change);
        }
        assert_eq!(timings.link_lateness(), *tracker.summary());
        assert_eq!(timings.link_lateness().coalesced(), 2);
        assert_eq!(timings.link_lateness().undelivered(), 1);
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

    #[test]
    fn occlusion_reads_after_the_limit_and_clears_on_reveal() {
        let timings = window_timings_for_test();
        let base = Instant::now();
        let limit = Duration::from_secs(5);
        assert!(!timings.occluded_for(base, limit));
        timings.note_occluded(base, true);
        timings.note_occluded(base + Duration::from_secs(1), true);
        assert!(!timings.occluded_for(base + Duration::from_millis(4_999), limit));
        assert!(
            timings.occluded_for(base + limit, limit),
            "measured from the first report"
        );
        timings.note_occluded(base + Duration::from_secs(6), false);
        assert!(!timings.occluded_for(base + Duration::from_mins(1), limit));
    }

    #[test]
    fn the_link_period_follows_the_last_link_tick() {
        // The canary's display-move runs wait on it.
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        assert_eq!(timings.link_period(), None, "the seed is not a tick");
        timings.note_produced_in_slot(&frame_info(3, base), base, false);
        assert_eq!(timings.link_period(), None, "nor is a produced frame");
        timings.note_link_tick(
            base + Duration::from_millis(10),
            Duration::from_micros(8_333),
        );
        assert_eq!(timings.link_period(), Some(Duration::from_micros(8_333)));
        timings.note_link_tick(
            base + Duration::from_millis(18),
            Duration::from_micros(13_338),
        );
        assert_eq!(timings.link_period(), Some(Duration::from_micros(13_338)));
    }

    /// A produce anchors the slot grid on the scheduler's period, which a
    /// move event sets from the monitor whether or not the link followed.
    #[test]
    fn a_produced_frame_leaves_the_link_period_alone() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        timings.note_produced_in_slot(&frame_info(3, base), base, false);
        let ticked = Duration::from_micros(8_333);
        timings.note_link_tick(base + Duration::from_millis(10), ticked);
        let produced_at = base + Duration::from_millis(11);
        timings.note_produced_in_slot(&frame_info(4, produced_at), produced_at, false);
        assert_eq!(
            timings.link_period(),
            Some(ticked),
            "the frame's 10 ms slot period is the scheduler's, not the link's"
        );
    }

    #[test]
    fn a_link_tick_rephases_the_slot_grid() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        timings.note_produced_in_slot(&frame_info(40, base), base, false);
        // 7 ms into the 10 ms slot 40: past half a slot, so the tick opens
        // slot 41. Without it, 8 ms would still read as slot 40.
        timings.note_link_tick(base + Duration::from_millis(7), Duration::from_millis(10));
        assert_eq!(timings.note_produced(base + Duration::from_millis(8)), 41);
    }

    #[test]
    fn a_tick_without_a_period_reports_no_link_period() {
        let timings = window_timings_for_test();
        let base = timing_epoch() + Duration::from_secs(1);
        timings.note_link_tick(base, Duration::from_micros(8_333));
        timings.note_link_tick(base + Duration::from_millis(8), Duration::ZERO);
        assert_eq!(
            timings.link_period(),
            None,
            "the slot grid's 120 Hz stand-in is not the link's period"
        );
    }

    /// DLH-j: `qos_ok` is `None` until the window's UI thread records its
    /// own result, then folds in every frame thread's failures. The
    /// process's count is whatever this test binary's threads produced, so
    /// the fold is also checked on the recorded state with counts the test
    /// chooses. Which count `qos_ok` passes is pinned by reading only: no
    /// QoS call fails in this binary, so passing `0` there instead of
    /// `failure_count()` would pass this test too.
    #[test]
    fn qos_ok_reads_the_ui_thread_and_the_process_failures() {
        let timings = window_timings_for_test();
        assert_eq!(timings.qos_ok(), None, "nothing recorded yet");
        timings.note_qos(false);
        assert_eq!(timings.qos_ok(), Some(false));
        timings.note_qos(true);
        assert_eq!(timings.qos_ok(), Some(kui_frame::qos::failure_count() == 0));
        let recorded = timings.qos.load(Ordering::Relaxed);
        assert_eq!(
            WindowTimings::qos_from(recorded, 0),
            Some(true),
            "the UI thread set its class and no frame thread failed"
        );
        assert_eq!(
            WindowTimings::qos_from(recorded, 1),
            Some(false),
            "a frame thread failed to set its class"
        );
    }
}
