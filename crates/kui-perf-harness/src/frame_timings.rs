//! FrameTimings summaries for windowed drivers (KUI v2 V0).
//!
//! `kui-perf-schema` cannot depend on `kui`, so its `FrameTimingsSection`
//! mirrors `kui_frame::timings` and `kui::metrics` by name. This module
//! converts one capture interval of a window's FrameTimings ring into that
//! section. Its tests pin the mirror: stage names, span stage pairs,
//! link-slot fields (through exhaustive destructuring) and GPU states
//! (through an exhaustive match).
//!
//! Counting rules:
//! - Every record counts in `records`. A `FrameOutcome::Pending` record
//!   (production never commits one) counts in no outcome, so the section
//!   fails `FrameTimingsSection::validate` on `frame_timings.outcomes` and
//!   `write_report` refuses the report. It is never dropped silently.
//! - Present intervals, presented-time sources and input latency come from
//!   `Submitted` records only. An `Overwritten` record keeps the input it
//!   consumed, and the frame that displaced it carries that input too, so
//!   totalling input over every record would count it twice.
//! - A GPU timing with a degenerate pass counts as degenerate; one with
//!   timed passes and none degenerate counts as timed. One with no pass at
//!   all timed nothing, so it counts as neither.
//! - A span or active-GPU population with no sample is not captured, for
//!   `NoFramesRecorded` when the interval has no record at all, and for
//!   `StageNotStamped` when records exist but none stamped that stage (or,
//!   for GPU timing, carried a valid timing).
//!
//! The ring holds records in commit order, not `frame_id` order, because
//! `Overwritten` records interleave with the render thread's commits. No
//! count here depends on that order, and present intervals sort the
//! presented times before differencing them.

use std::collections::TryReserveError;
use std::sync::Arc;
use std::time::Instant;

use kui::metrics::{GPU_AMEND_SCAN, GpuTimingStatus, LinkSlotCounters, WindowTimings};
use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings, PresentedSource};
use kui_perf_schema::{
    Distribution, FrameOutcomeCounts, FrameSpans, FrameTimingsSection, GpuTimingSection,
    GpuTimingState, InputLatencySection, LinkSlotSection, Metric, NotCapturedReason,
    PresentedSourceCounts, PresentedTimeSection, RefreshCount, SignedDistribution,
};

/// The stage pair of every `FrameSpans` field, in `FRAME_SPAN_STAGES` order,
/// for a frame checked before its acquire (A9).
pub const SPAN_STAGE_PAIRS: [(FrameStage, FrameStage); 14] = [
    (FrameStage::ProduceStart, FrameStage::Published),
    (FrameStage::Published, FrameStage::Dequeued),
    (FrameStage::Dequeued, FrameStage::PresentCalled),
    (FrameStage::ProduceStart, FrameStage::Rebuilt),
    (FrameStage::Rebuilt, FrameStage::LaidOut),
    (FrameStage::LaidOut, FrameStage::A11yDone),
    (FrameStage::A11yDone, FrameStage::Recorded),
    (FrameStage::Recorded, FrameStage::Published),
    (FrameStage::DamageDiffed, FrameStage::Acquired),
    (FrameStage::Dequeued, FrameStage::TakeLatest),
    (FrameStage::TakeLatest, FrameStage::DamageDiffed),
    (FrameStage::Acquired, FrameStage::Encoded),
    (FrameStage::Encoded, FrameStage::Submitted),
    (FrameStage::Submitted, FrameStage::PresentCalled),
];

/// [`SPAN_STAGE_PAIRS`] for a frame replaced after its acquire (A9): the
/// four spans of `REPLACED_FRAME_SPAN_STAGES` pair in V1's order.
pub const REPLACED_SPAN_STAGE_PAIRS: [(FrameStage, FrameStage); 14] = {
    let mut pairs = SPAN_STAGE_PAIRS;
    pairs[8] = (FrameStage::Dequeued, FrameStage::Acquired);
    pairs[9] = (FrameStage::Acquired, FrameStage::TakeLatest);
    pairs[10] = (FrameStage::TakeLatest, FrameStage::DamageDiffed);
    pairs[11] = (FrameStage::DamageDiffed, FrameStage::Encoded);
    pairs
};

/// The pairs that fit `record`'s own stamps: a take stamped after the
/// acquire is a replaced frame's (A9). A frame with no acquire (an
/// identical composite) pairs as a checked one.
fn span_pairs(record: &FrameTimings) -> &'static [(FrameStage, FrameStage); 14] {
    match (
        record.stamp(FrameStage::Acquired),
        record.stamp(FrameStage::TakeLatest),
    ) {
        (Some(acquired), Some(taken)) if taken > acquired => &REPLACED_SPAN_STAGE_PAIRS,
        _ => &SPAN_STAGE_PAIRS,
    }
}

/// One capture interval's records and counters.
#[derive(Clone, Copy, Debug)]
pub struct FrameTimingsInput<'a> {
    /// Records committed during the interval, in the ring's commit order.
    pub records: &'a [FrameTimings],
    /// Records the ring overwrote before the reader saw them.
    pub records_dropped: u64,
    /// Link-slot counters over the interval.
    pub link_slots: LinkSlotSection,
    /// The window's GPU-timing status.
    pub gpu_status: GpuTimingStatus,
}

/// Summarize one capture interval.
///
/// A `Pending` record is counted in `records` but in no outcome, which
/// makes the section invalid (see the module docs).
pub fn summarize_frame_timings(input: &FrameTimingsInput<'_>) -> FrameTimingsSection {
    let records = input.records;
    let submitted: Vec<&FrameTimings> = records
        .iter()
        .filter(|record| record.outcome == FrameOutcome::Submitted)
        .collect();
    let unstamped = unstamped_reason(records);
    FrameTimingsSection {
        records: records.len() as u64,
        records_dropped: input.records_dropped,
        outcomes: count_outcomes(records),
        swapped_after_acquire: records
            .iter()
            .filter(|record| record.swapped_after_acquire)
            .count() as u64,
        spans: FrameSpans::from_array(std::array::from_fn(|span| {
            let values: Vec<u64> = records
                .iter()
                .filter_map(|record| {
                    let (from, to) = span_pairs(record)[span];
                    record.span_ns(from, to)
                })
                .collect();
            population(&values, unstamped)
        })),
        present_interval_ns: present_intervals(&submitted),
        input: input_latency(&submitted),
        link_slots: input.link_slots,
        gpu: gpu_section(records, input.gpu_status),
        presented: presented_times(&submitted),
    }
}

/// Submitted frames' drawable times against the refresh each aimed at:
/// presented - V(k+1), and the same in the display's native refreshes.
/// Not captured when no frame has both a reading and a target: on macOS,
/// where every window's layer measures them, frames presented with no
/// reading at all say so ([`NotCapturedReason::NoDrawableReadings`]).
fn presented_times(submitted: &[&FrameTimings]) -> Metric<PresentedTimeSection> {
    let mut after_target = Vec::new();
    let mut refreshes: Vec<i64> = Vec::new();
    for record in submitted {
        if record.presented_source != PresentedSource::DrawablePresentedTime {
            continue;
        }
        // In the display's refreshes, not the link's slots, which can be
        // longer.
        let Some(after) = kui_frame::refreshes_after_target(
            record.presented_ns,
            record.link_target,
            record.native_period_ns,
        ) else {
            continue;
        };
        let Ok(offset) =
            i64::try_from(i128::from(record.presented_ns) - i128::from(record.link_target))
        else {
            continue;
        };
        after_target.push(offset);
        refreshes.push(after);
    }
    let Some(after_target_ns) = SignedDistribution::from_samples(&after_target) else {
        return Metric::NotCaptured(no_presented_times_reason(submitted));
    };
    refreshes.sort_unstable();
    let mut counts: Vec<RefreshCount> = Vec::new();
    for value in refreshes {
        match counts.last_mut() {
            Some(last) if last.refreshes == value => last.frames += 1,
            _ => counts.push(RefreshCount {
                refreshes: value,
                frames: 1,
            }),
        }
    }
    Metric::Measured(PresentedTimeSection {
        after_target_ns,
        refreshes_after_target: counts,
    })
}

/// Why no presented time was read against a target. Off macOS the driver
/// has no reading. On macOS a run that presented frames but read none had
/// its readings fail, which must not look like a driver without them.
fn no_presented_times_reason(submitted: &[&FrameTimings]) -> NotCapturedReason {
    if !cfg!(target_os = "macos") || submitted.is_empty() {
        return NotCapturedReason::DriverLacksMeasurement;
    }
    if submitted
        .iter()
        .any(|record| record.presented_source == PresentedSource::DrawablePresentedTime)
    {
        // Readings came, but none with a target to read them against.
        NotCapturedReason::TooFewDrawableReadings
    } else {
        NotCapturedReason::NoDrawableReadings
    }
}

/// `kui::metrics::GpuTimingStatus` as its schema mirror.
pub const fn gpu_state(status: GpuTimingStatus) -> GpuTimingState {
    match status {
        GpuTimingStatus::NotCompiled => GpuTimingState::NotCompiled,
        GpuTimingStatus::Unsupported => GpuTimingState::Unsupported,
        GpuTimingStatus::InitFailed => GpuTimingState::InitFailed,
        GpuTimingStatus::Active => GpuTimingState::Active,
    }
}

/// Link-slot counters between two cumulative readings.
///
/// The subtraction saturates, so a counter that moved backwards reads as 0.
/// Two readings of one hub cannot do that: its counters only grow.
pub fn link_slot_delta(start: &LinkSlotCounters, end: &LinkSlotCounters) -> LinkSlotSection {
    let LinkSlotCounters {
        wakes,
        slots_closed,
        slots_demanded,
        slots_produced,
        slots_presented,
        slots_missed,
        slots_clean_skipped,
        frames_produced,
        frames_presented,
        over_produced_frames,
        late_presents,
    } = *end;
    LinkSlotSection {
        wakes: wakes.saturating_sub(start.wakes),
        slots_closed: slots_closed.saturating_sub(start.slots_closed),
        slots_demanded: slots_demanded.saturating_sub(start.slots_demanded),
        slots_produced: slots_produced.saturating_sub(start.slots_produced),
        slots_presented: slots_presented.saturating_sub(start.slots_presented),
        slots_missed: slots_missed.saturating_sub(start.slots_missed),
        slots_clean_skipped: slots_clean_skipped.saturating_sub(start.slots_clean_skipped),
        frames_produced: frames_produced.saturating_sub(start.frames_produced),
        frames_presented: frames_presented.saturating_sub(start.frames_presented),
        over_produced_frames: over_produced_frames.saturating_sub(start.over_produced_frames),
        late_presents: late_presents.saturating_sub(start.late_presents),
    }
}

/// Why a stage population of `records` is empty: no record at all, or
/// records none of which stamped the stage.
const fn unstamped_reason(records: &[FrameTimings]) -> NotCapturedReason {
    if records.is_empty() {
        NotCapturedReason::NoFramesRecorded
    } else {
        NotCapturedReason::StageNotStamped
    }
}

fn population(values: &[u64], empty: NotCapturedReason) -> Metric<Distribution> {
    Metric::from_option(Distribution::from_samples(values), empty)
}

fn count_outcomes(records: &[FrameTimings]) -> FrameOutcomeCounts {
    let mut counts = FrameOutcomeCounts::default();
    for record in records {
        match record.outcome {
            FrameOutcome::Submitted => counts.submitted += 1,
            FrameOutcome::SkippedTransient => counts.skipped_transient += 1,
            FrameOutcome::SkippedOccluded => counts.skipped_occluded += 1,
            FrameOutcome::SkippedEmptyDamage => counts.skipped_empty_damage += 1,
            FrameOutcome::Overwritten => counts.overwritten += 1,
            // Counted as an error, not dropped: the record is in
            // `records`, so the outcomes no longer sum to it and the
            // schema's outcome-total check rejects the section.
            FrameOutcome::Pending => {}
        }
    }
    counts
}

fn present_intervals(submitted: &[&FrameTimings]) -> Metric<Distribution> {
    let mut presented: Vec<u64> = submitted
        .iter()
        .map(|record| record.presented_ns)
        .filter(|presented_ns| *presented_ns != 0)
        .collect();
    presented.sort_unstable();
    let intervals: Vec<u64> = presented.windows(2).map(|pair| pair[1] - pair[0]).collect();
    population(&intervals, NotCapturedReason::NoPresentedFrames)
}

fn input_latency(submitted: &[&FrameTimings]) -> InputLatencySection {
    let mut newest = Vec::new();
    let mut oldest = Vec::new();
    let mut dequeued = Vec::new();
    let mut presented_newest = Vec::new();
    let mut presented_oldest = Vec::new();
    let mut sources = PresentedSourceCounts::default();
    for record in submitted {
        match record.presented_source {
            PresentedSource::None => sources.none += 1,
            PresentedSource::PresentCallLowerBound => sources.present_call_lower_bound += 1,
            PresentedSource::DrawablePresentedTime => sources.drawable_presented_time += 1,
            PresentedSource::DrawableMissing => sources.drawable_missing += 1,
        }
        if let Some(latency) = record.input_to_present_call() {
            newest.push(latency.newest_ns);
            oldest.push(latency.oldest_ns);
        }
        if let Some(latency) = record.input_dequeued_to_present_call_ns() {
            dequeued.push(latency);
        }
        if let Some(latency) = record.input_to_presented() {
            presented_newest.push(latency.newest_ns);
            presented_oldest.push(latency.oldest_ns);
        }
    }
    let absent = NotCapturedReason::NoInputConsumed;
    InputLatencySection {
        frames_with_input: newest.len() as u64,
        to_present_call_newest_ns: population(&newest, absent),
        to_present_call_oldest_ns: population(&oldest, absent),
        dequeued_to_present_call_ns: population(&dequeued, absent),
        presented_source: sources,
        to_presented_newest_ns: population(&presented_newest, absent),
        to_presented_oldest_ns: population(&presented_oldest, absent),
    }
}

fn gpu_section(records: &[FrameTimings], status: GpuTimingStatus) -> GpuTimingSection {
    let state = gpu_state(status);
    let absent = match state {
        GpuTimingState::Active => unstamped_reason(records),
        GpuTimingState::NotCompiled => NotCapturedReason::GpuTimingNotCompiled,
        GpuTimingState::Unsupported | GpuTimingState::InitFailed => {
            NotCapturedReason::GpuTimingUnavailable
        }
    };
    if state != GpuTimingState::Active {
        return GpuTimingSection {
            status: state,
            frames_timed: 0,
            frames_degenerate: 0,
            busy_ns: Metric::NotCaptured(absent),
            span_ns: Metric::NotCaptured(absent),
        };
    }
    let mut busy = Vec::new();
    let mut span = Vec::new();
    let mut frames_degenerate = 0_u64;
    for gpu in records.iter().filter_map(|record| record.gpu) {
        if gpu.degenerate_pass_count > 0 {
            frames_degenerate += 1;
        } else if gpu.is_valid() {
            busy.push(gpu.busy_ns);
            span.push(gpu.span_ns);
        }
        // Otherwise no pass was timed and none was degenerate: the frame
        // has no GPU measurement, valid or broken, so it counts as neither.
    }
    GpuTimingSection {
        status: state,
        frames_timed: busy.len() as u64,
        frames_degenerate,
        busy_ns: population(&busy, absent),
        span_ns: population(&span, absent),
    }
}

/// Reads one window's FrameTimings ring over a capture interval.
///
/// Start it after warm-up: records committed earlier are excluded. Poll it
/// often enough that the ring (by default
/// [`DEFAULT_FRAME_TIMINGS_CAPACITY`](kui::metrics::DEFAULT_FRAME_TIMINGS_CAPACITY)
/// records, about 8.5 s at 120 Hz) never wraps past the cursor. A wrap is
/// reported as `records_dropped` and fails schema validation.
///
/// Each read goes through one batch buffer pre-sized to the ring's
/// capacity, so the ring's pre-lock reservation never allocates. The
/// interval's records accumulate in a second buffer, pre-sized to the
/// ring's capacity by [`start`](Self::start), or to a caller's estimate by
/// [`try_start_with_capacity`](Self::try_start_with_capacity) (the windowed
/// driver passes the target frame count plus one ring). A capture that
/// commits more records grows it on the reader's thread, outside the ring
/// lock. Under a process-global counting allocator, that growth, and the
/// two start-time reservations themselves, are charged to whichever frame
/// the window is producing at the time.
pub struct WindowTimingsReader {
    timings: Arc<WindowTimings>,
    cursor: u64,
    dropped: u64,
    batch: Vec<FrameTimings>,
    records: Vec<FrameTimings>,
    slots_at_start: LinkSlotCounters,
}

impl WindowTimingsReader {
    /// Start reading at the ring's current end. `now` is the capture start.
    pub fn start(timings: Arc<WindowTimings>, now: Instant) -> Self {
        let records = Vec::with_capacity(timings.ring().capacity());
        Self::start_with_records(timings, now, records)
    }

    /// Like [`start`](Self::start), with room for `expected_records`
    /// records (at least the ring's capacity) before the accumulator grows.
    ///
    /// # Errors
    ///
    /// Returns the reservation error if the accumulator cannot be
    /// allocated; the reader is not started.
    pub fn try_start_with_capacity(
        timings: Arc<WindowTimings>,
        now: Instant,
        expected_records: usize,
    ) -> Result<Self, TryReserveError> {
        let mut records = Vec::new();
        records.try_reserve_exact(expected_records.max(timings.ring().capacity()))?;
        Ok(Self::start_with_records(timings, now, records))
    }

    fn start_with_records(
        timings: Arc<WindowTimings>,
        now: Instant,
        records: Vec<FrameTimings>,
    ) -> Self {
        let batch = Vec::with_capacity(timings.ring().capacity());
        let cursor = timings.ring().total_committed();
        let slots_at_start = timings.link_slot_counters(now);
        Self {
            timings,
            cursor,
            dropped: 0,
            batch,
            records,
            slots_at_start,
        }
    }

    /// Read newly committed records, holding back the newest
    /// `GPU_AMEND_SCAN` so late GPU amendments still land.
    pub fn poll(&mut self) {
        self.read(GPU_AMEND_SCAN as u64);
    }

    /// Read everything left and summarize the interval.
    ///
    /// Call it once the window's render thread has stopped, so the final
    /// read (with no hold-back) sees every record.
    ///
    /// `now` must be the capture end: the instant the window stopped
    /// producing frames, not the time the report is assembled. Reading
    /// link-slot counters is not passive. It closes every slot up to
    /// `now`, so a later `now` counts slots from after the window exited.
    /// If the window exited with a frame still demanded, each of those
    /// slots also counts as demanded and missed. A `now` at or before the
    /// hub's last recorded event closes nothing new.
    pub fn finish(self, now: Instant) -> FrameTimingsSection {
        self.finish_with_records(now).0
    }

    /// [`finish`](Self::finish), handing back the interval's records too,
    /// in the ring's commit order, for a caller that reads them per frame.
    pub fn finish_with_records(mut self, now: Instant) -> (FrameTimingsSection, Vec<FrameTimings>) {
        self.read(0);
        let end = self.timings.link_slot_counters(now);
        let section = summarize_frame_timings(&FrameTimingsInput {
            records: &self.records,
            records_dropped: self.dropped,
            link_slots: link_slot_delta(&self.slots_at_start, &end),
            gpu_status: self.timings.gpu_timing_status(),
        });
        (section, self.records)
    }

    /// Records the interval's buffer holds before it must grow.
    pub fn records_capacity(&self) -> usize {
        self.records.capacity()
    }

    fn read(&mut self, hold_back: u64) {
        self.batch.clear();
        let read = self
            .timings
            .ring()
            .read_since(self.cursor, hold_back, &mut self.batch);
        self.cursor = read.next_cursor;
        self.dropped = self.dropped.saturating_add(read.dropped);
        self.records.extend_from_slice(&self.batch);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui::WindowSessionId;
    use kui_frame::timings::{GpuFrameTiming, stamp_ns, timing_epoch};
    use kui_perf_schema::{FRAME_SPAN_STAGES, FRAME_STAGE_NAMES, REPLACED_FRAME_SPAN_STAGES};

    use super::*;

    fn record(frame_id: u64, at_ms: u64, outcome: FrameOutcome, with_input: bool) -> FrameTimings {
        let base = timing_epoch() + Duration::from_secs(1) + Duration::from_millis(at_ms);
        let mut record = FrameTimings::new(frame_id);
        for stage in FrameStage::ALL {
            let rendered = stage.index() >= FrameStage::Dequeued.index();
            if outcome == FrameOutcome::Overwritten && rendered {
                continue;
            }
            record.set_stamp(
                stage,
                base + Duration::from_micros(100 * (stage.index() as u64 + 1)),
            );
        }
        if with_input {
            record.input_count = 1;
            record.input_oldest_ns = stamp_ns(base - Duration::from_micros(500));
            record.input_newest_ns = record.input_oldest_ns;
            record.input_newest_dequeued_ns = stamp_ns(base - Duration::from_micros(400));
        }
        record.outcome = outcome;
        if outcome == FrameOutcome::Submitted {
            record.set_presented_lower_bound();
        }
        record
    }

    fn input(records: &[FrameTimings], gpu_status: GpuTimingStatus) -> FrameTimingsInput<'_> {
        FrameTimingsInput {
            records,
            records_dropped: 0,
            link_slots: LinkSlotSection::default(),
            gpu_status,
        }
    }

    fn gpu_timing(frame_id: u64, pass_count: u32, degenerate_pass_count: u32) -> GpuFrameTiming {
        GpuFrameTiming {
            frame_id,
            pass_count,
            degenerate_pass_count,
            busy_ns: 900_000,
            span_ns: 1_000_000,
        }
    }

    #[test]
    fn summarizes_outcomes_spans_input_and_presentation() {
        let records = [
            record(1, 0, FrameOutcome::Submitted, false),
            record(2, 8, FrameOutcome::Submitted, true),
            record(3, 16, FrameOutcome::Submitted, false),
            record(4, 20, FrameOutcome::Overwritten, false),
        ];
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        assert_eq!(section.records, 4);
        assert_eq!(section.outcomes.submitted, 3);
        assert_eq!(section.outcomes.overwritten, 1);
        assert_eq!(section.spans.ui_ns.measured().expect("ui").samples, 4);
        assert_eq!(
            section
                .spans
                .handoff_ns
                .measured()
                .expect("handoff")
                .samples,
            3
        );
        assert_eq!(
            section
                .spans
                .render_cpu_ns
                .measured()
                .expect("render")
                .samples,
            3
        );
        let intervals = section.present_interval_ns.measured().expect("intervals");
        assert_eq!(intervals.samples, 2);
        assert_eq!(intervals.p50, 8_000_000);
        assert_eq!(section.input.frames_with_input, 1);
        // PresentCalled is stage 12 (V1-D12 re-indexing): 1.3 ms + 0.5 ms.
        assert_eq!(
            section
                .input
                .to_present_call_newest_ns
                .measured()
                .expect("latency")
                .p50,
            1_800_000
        );
        assert_eq!(section.input.presented_source.present_call_lower_bound, 3);
        assert_eq!(section.gpu.status, GpuTimingState::NotCompiled);
        assert_eq!(
            section.gpu.busy_ns,
            Metric::NotCaptured(NotCapturedReason::GpuTimingNotCompiled)
        );
        section.validate("test").expect("consistent section");
    }

    #[test]
    fn an_empty_interval_is_explicitly_not_captured() {
        let section = summarize_frame_timings(&input(&[], GpuTimingStatus::NotCompiled));
        assert_eq!(section.records, 0);
        assert_eq!(
            section.spans.ui_ns,
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
        assert_eq!(
            section.present_interval_ns,
            Metric::NotCaptured(NotCapturedReason::NoPresentedFrames)
        );
        assert_eq!(
            section.input.to_present_call_newest_ns,
            Metric::NotCaptured(NotCapturedReason::NoInputConsumed)
        );
        section
            .validate("test")
            .expect("an empty interval is valid");
        let active = summarize_frame_timings(&input(&[], GpuTimingStatus::Active));
        assert_eq!(
            active.gpu.busy_ns,
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
    }

    #[test]
    fn stages_that_no_record_stamped_are_not_stamped_rather_than_unrecorded() {
        // The render thread stamped these frames, but the window task never
        // stamped a UI stage, and no GPU timing arrived.
        let mut records = [
            record(1, 0, FrameOutcome::Submitted, false),
            record(2, 8, FrameOutcome::Submitted, false),
        ];
        for record in &mut records {
            for stage in FrameStage::ALL {
                if stage.index() < FrameStage::Dequeued.index() {
                    record.stamps_ns[stage.index()] = 0;
                }
            }
        }
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::Active));
        assert_eq!(section.records, 2);
        let unstamped = Metric::NotCaptured(NotCapturedReason::StageNotStamped);
        assert_eq!(section.spans.ui_ns, unstamped);
        assert_eq!(section.spans.layout_ns, unstamped);
        assert_eq!(
            section
                .spans
                .render_cpu_ns
                .measured()
                .expect("render")
                .samples,
            2
        );
        assert_eq!(section.gpu.frames_timed, 0);
        assert_eq!(section.gpu.busy_ns, unstamped);
        assert_eq!(section.gpu.span_ns, unstamped);
        section.validate("test").expect("consistent section");

        let displaced = [record(3, 16, FrameOutcome::Overwritten, false)];
        let section = summarize_frame_timings(&input(&displaced, GpuTimingStatus::NotCompiled));
        assert_eq!(
            section.spans.render_cpu_ns, unstamped,
            "a displaced frame never reaches the render thread"
        );
        assert!(section.spans.ui_ns.is_measured());
    }

    #[test]
    fn active_gpu_timing_counts_valid_and_degenerate_frames() {
        let mut records = [
            record(1, 0, FrameOutcome::Submitted, false),
            record(2, 8, FrameOutcome::Submitted, false),
            record(3, 16, FrameOutcome::Submitted, false),
        ];
        records[0].gpu = Some(gpu_timing(1, 1, 0));
        records[1].gpu = Some(gpu_timing(2, 1, 0));
        records[2].gpu = Some(gpu_timing(3, 1, 1));
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::Active));
        assert_eq!(section.gpu.status, GpuTimingState::Active);
        assert_eq!(section.gpu.frames_timed, 2);
        assert_eq!(section.gpu.frames_degenerate, 1);
        assert_eq!(section.gpu.busy_ns.measured().expect("busy").p50, 900_000);
        section.validate("test").expect("active GPU timing");
    }

    #[test]
    fn a_gpu_timing_without_passes_is_neither_timed_nor_degenerate() {
        let mut records = [
            record(1, 0, FrameOutcome::Submitted, false),
            record(2, 8, FrameOutcome::Submitted, false),
        ];
        records[0].gpu = Some(gpu_timing(1, 1, 0));
        records[1].gpu = Some(GpuFrameTiming {
            frame_id: 2,
            ..GpuFrameTiming::default()
        });
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::Active));
        assert_eq!(section.gpu.frames_timed, 1);
        assert_eq!(
            section.gpu.frames_degenerate, 0,
            "a frame with no timed pass has no degenerate pass either"
        );
        assert_eq!(section.gpu.busy_ns.measured().expect("busy").samples, 1);
        assert_eq!(section.gpu.span_ns.measured().expect("span").samples, 1);
        section
            .validate("test")
            .expect("a pass-less timing is skipped");
    }

    #[test]
    fn a_pending_record_is_counted_as_an_error_not_dropped() {
        let records = [
            record(1, 0, FrameOutcome::Submitted, false),
            record(2, 8, FrameOutcome::Pending, false),
        ];
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        assert_eq!(section.records, 2, "the pending record is counted");
        assert_eq!(section.outcomes.total(), Some(1), "but it has no outcome");
        let error = section
            .validate("test")
            .expect_err("a pending record invalidates the section");
        assert!(
            error.to_string().contains("frame_timings.outcomes"),
            "{error}"
        );
    }

    #[test]
    fn input_and_presented_sources_count_submitted_records_only() {
        // Commit order, as the ring holds it: frame 3 is displaced while
        // frame 2 is still presenting, so its Overwritten record lands
        // first. Frame 4 displaced frame 3 and carries its input too.
        // Frame 5 reached the present call with input but was skipped.
        let records = [
            record(1, 0, FrameOutcome::Submitted, false),
            record(3, 20, FrameOutcome::Overwritten, true),
            record(2, 8, FrameOutcome::Submitted, false),
            record(4, 24, FrameOutcome::Submitted, true),
            record(5, 32, FrameOutcome::SkippedTransient, true),
        ];
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        assert_eq!(
            section.input.frames_with_input, 1,
            "only submitted frame 4 counts; skipped frame 5 is excluded"
        );
        assert_eq!(
            section.input.presented_source,
            PresentedSourceCounts {
                none: 0,
                present_call_lower_bound: 3,
                drawable_presented_time: 0,
                drawable_missing: 0,
            },
            "one presented source per submitted record; the Overwritten and \
             SkippedTransient records add no `none`"
        );
        let intervals = section.present_interval_ns.measured().expect("intervals");
        assert_eq!(intervals.samples, 2);
        assert_eq!(intervals.max, 16_000_000);
        section.validate("test").expect("consistent section");
    }

    #[test]
    fn dropped_records_fail_validation() {
        let records = [record(1, 0, FrameOutcome::Submitted, false)];
        let section = summarize_frame_timings(&FrameTimingsInput {
            records_dropped: 5,
            ..input(&records, GpuTimingStatus::NotCompiled)
        });
        assert_eq!(section.records_dropped, 5);
        assert!(section.validate("test").is_err());
    }

    #[test]
    fn stage_names_mirror_kui() {
        assert_eq!(FrameStage::ALL.map(FrameStage::name), FRAME_STAGE_NAMES);
    }

    #[test]
    fn span_stage_pairs_mirror_the_schema() {
        for ((from, to), (field, schema_from, schema_to)) in
            SPAN_STAGE_PAIRS.iter().zip(FRAME_SPAN_STAGES)
        {
            assert_eq!(from.name(), schema_from, "{field}");
            assert_eq!(to.name(), schema_to, "{field}");
        }
        for ((from, to), (field, schema_from, schema_to)) in REPLACED_SPAN_STAGE_PAIRS[8..12]
            .iter()
            .zip(REPLACED_FRAME_SPAN_STAGES)
        {
            assert_eq!(from.name(), schema_from, "{field}");
            assert_eq!(to.name(), schema_to, "{field}");
        }
    }

    #[test]
    fn a_checked_frame_and_a_replaced_frame_pair_their_own_stamp_order() {
        // A9: a checked frame stamps take, check, acquire; a replaced one
        // acquire, take, check. Each span reads its own frame's order.
        let base = timing_epoch() + Duration::from_secs(1);
        let at = |micros: u64| base + Duration::from_micros(micros);
        let mut checked = record(1, 0, FrameOutcome::Submitted, false);
        checked.set_stamp(FrameStage::Dequeued, at(700));
        checked.set_stamp(FrameStage::TakeLatest, at(710));
        checked.set_stamp(FrameStage::DamageDiffed, at(730));
        checked.set_stamp(FrameStage::Acquired, at(1_730));
        checked.set_stamp(FrameStage::Encoded, at(2_030));
        let mut replaced = record(2, 0, FrameOutcome::Submitted, false);
        replaced.set_stamp(FrameStage::Dequeued, at(700));
        replaced.set_stamp(FrameStage::Acquired, at(1_700));
        replaced.set_stamp(FrameStage::TakeLatest, at(1_720));
        replaced.set_stamp(FrameStage::DamageDiffed, at(1_750));
        replaced.set_stamp(FrameStage::Encoded, at(2_050));
        for (record, wait_ns, take_ns, diff_ns, encode_ns) in [
            (checked, 1_000_000, 10_000, 20_000, 300_000),
            (replaced, 1_000_000, 20_000, 30_000, 300_000),
        ] {
            let records = [record];
            let spans =
                summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled)).spans;
            let max = |span: &Metric<Distribution>| span.measured().map(|span| span.max);
            assert_eq!(max(&spans.acquire_wait_ns), Some(wait_ns));
            assert_eq!(max(&spans.take_latest_ns), Some(take_ns));
            assert_eq!(max(&spans.damage_diff_ns), Some(diff_ns));
            assert_eq!(max(&spans.encode_ns), Some(encode_ns));
        }
    }

    #[test]
    fn link_slot_delta_subtracts_every_counter() {
        let start = LinkSlotCounters {
            wakes: 1,
            slots_closed: 2,
            slots_demanded: 3,
            slots_produced: 4,
            slots_presented: 5,
            slots_missed: 6,
            slots_clean_skipped: 7,
            frames_produced: 8,
            frames_presented: 9,
            over_produced_frames: 10,
            late_presents: 11,
        };
        let end = LinkSlotCounters {
            wakes: 11,
            slots_closed: 12,
            slots_demanded: 13,
            slots_produced: 14,
            slots_presented: 15,
            slots_missed: 16,
            slots_clean_skipped: 17,
            frames_produced: 18,
            frames_presented: 19,
            over_produced_frames: 20,
            late_presents: 21,
        };
        assert_eq!(
            link_slot_delta(&start, &end),
            LinkSlotSection {
                wakes: 10,
                slots_closed: 10,
                slots_demanded: 10,
                slots_produced: 10,
                slots_presented: 10,
                slots_missed: 10,
                slots_clean_skipped: 10,
                frames_produced: 10,
                frames_presented: 10,
                over_produced_frames: 10,
                late_presents: 10,
            }
        );
    }

    #[test]
    fn the_reader_excludes_frames_committed_before_it_started() {
        let timings = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_micros(8_333),
            64,
        ));
        for id in 1..=2 {
            timings.commit_frame(record(id, id * 8, FrameOutcome::Submitted, false));
        }
        let mut reader = WindowTimingsReader::start(Arc::clone(&timings), Instant::now());
        for id in 3..=5 {
            timings.commit_frame(record(id, id * 8, FrameOutcome::Submitted, false));
        }
        reader.poll();
        let section = reader.finish(Instant::now());
        assert_eq!(section.records, 3);
        assert_eq!(section.records_dropped, 0);
        assert_eq!(section.outcomes.submitted, 3);
        section.validate("test").expect("valid interval");
    }

    #[test]
    fn polling_holds_back_records_that_gpu_timing_can_still_amend() {
        let timings = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_micros(8_333),
            64,
        ));
        timings.set_gpu_timing_status(GpuTimingStatus::Active);
        let mut reader = WindowTimingsReader::start(Arc::clone(&timings), Instant::now());
        for id in 1..=40 {
            timings.commit_frame(record(id, id * 8, FrameOutcome::Submitted, false));
        }
        reader.poll();
        assert!(
            timings.ring().amend_gpu(40, gpu_timing(40, 1, 0)),
            "frame 40's GPU timing arrives after the poll"
        );
        reader.poll();
        let section = reader.finish(Instant::now());
        assert_eq!(section.records, 40, "no record is read twice");
        assert_eq!(
            section.gpu.frames_timed, 1,
            "the held-back record was read after its amendment"
        );
        section.validate("test").expect("valid interval");
    }

    /// The records handed back are the ones the section counted, each once,
    /// and a buffer reserved for the interval never grows inside it.
    #[test]
    fn finishing_with_records_hands_back_the_interval_s_records() {
        let timings = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_micros(8_333),
            64,
        ));
        timings.commit_frame(record(1, 8, FrameOutcome::Submitted, false));
        let mut reader =
            WindowTimingsReader::try_start_with_capacity(Arc::clone(&timings), Instant::now(), 200)
                .expect("reserved");
        let reserved = reader.records_capacity();
        assert!(reserved >= 200);
        for id in 2..=150 {
            timings.commit_frame(record(id, id * 8, FrameOutcome::Submitted, id % 3 == 0));
            if id % 10 == 0 {
                reader.poll();
            }
        }
        assert_eq!(
            reader.records_capacity(),
            reserved,
            "no growth inside the interval"
        );
        let (section, records) = reader.finish_with_records(Instant::now());
        assert_eq!(section.records, 149);
        let ids: Vec<u64> = records.iter().map(|record| record.frame_id).collect();
        assert_eq!(
            ids,
            (2..=150).collect::<Vec<_>>(),
            "each record once, in commit order"
        );
    }

    #[test]
    fn the_reader_reports_a_ring_overflow() {
        let timings = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_micros(8_333),
            4,
        ));
        let reader = WindowTimingsReader::start(Arc::clone(&timings), Instant::now());
        for id in 1..=10 {
            timings.commit_frame(record(id, id * 8, FrameOutcome::Submitted, false));
        }
        let section = reader.finish(Instant::now());
        assert_eq!(section.records, 4);
        assert_eq!(section.records_dropped, 6);
        assert!(section.validate("test").is_err());
    }

    #[test]
    fn records_dropped_accumulates_exactly_across_polls_and_an_overflow() {
        let timings = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_micros(8_333),
            64,
        ));
        let mut reader = WindowTimingsReader::start(Arc::clone(&timings), Instant::now());
        let mut committed = 0;
        let mut commit = |count: u64| {
            for _ in 0..count {
                committed += 1;
                timings.commit_frame(record(committed, committed, FrameOutcome::Submitted, false));
            }
        };
        commit(40);
        // Reads records 1-8 and holds back the newest 32.
        reader.poll();
        commit(60);
        // The ring now holds records 37-100: 9-36 left it unread.
        reader.poll();
        commit(10);
        let section = reader.finish(Instant::now());
        assert_eq!(section.records_dropped, 28);
        assert_eq!(section.records, 82);
        assert_eq!(
            section.records + section.records_dropped,
            110,
            "every committed record is read or reported dropped exactly once"
        );
    }

    #[test]
    fn a_pre_sized_reader_does_not_grow_its_accumulator() {
        let timings = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_micros(8_333),
            64,
        ));
        let mut reader =
            WindowTimingsReader::try_start_with_capacity(Arc::clone(&timings), Instant::now(), 200)
                .expect("an addressable estimate");
        let capacity = reader.records.capacity();
        let buffer = reader.records.as_ptr();
        assert!(capacity >= 200);
        for id in 1..=192 {
            timings.commit_frame(record(id, id * 8, FrameOutcome::Submitted, false));
            if id % 16 == 0 {
                reader.poll();
            }
        }
        reader.read(0);
        assert_eq!(reader.records.len(), 192);
        assert_eq!(reader.dropped, 0);
        assert_eq!(reader.records.capacity(), capacity, "no growth mid-capture");
        assert_eq!(reader.records.as_ptr(), buffer, "no reallocation");
    }

    #[test]
    fn an_unaddressable_estimate_is_an_error_not_an_abort() {
        let timings = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_micros(8_333),
            64,
        ));
        assert!(
            WindowTimingsReader::try_start_with_capacity(timings, Instant::now(), usize::MAX)
                .is_err()
        );
    }

    #[test]
    fn finishing_at_the_capture_end_counts_no_slots_after_the_window_exits() {
        // The window exits right after noting demand. With a 10 ms grid, a
        // report assembled 500 ms later closes 48 more slots, and the
        // still-active demand counts every one of them as missed.
        let capture = |finish_after: Duration| {
            let timings = Arc::new(WindowTimings::new(
                WindowSessionId::next(),
                Duration::from_millis(10),
                64,
            ));
            let capture_start = Instant::now();
            let reader = WindowTimingsReader::start(Arc::clone(&timings), capture_start);
            timings.note_demand(capture_start, true);
            reader.finish(capture_start + finish_after).link_slots
        };

        let at_capture_end = capture(Duration::ZERO);
        assert_eq!(at_capture_end.slots_closed, 0);
        assert_eq!(at_capture_end.slots_demanded, 0);
        assert_eq!(
            at_capture_end.slots_missed, 0,
            "finishing at the capture end adds no slots after the last event"
        );

        let at_report_time = capture(Duration::from_millis(500));
        assert_eq!(at_report_time.slots_closed, 48);
        assert_eq!(at_report_time.slots_demanded, 48);
        assert_eq!(
            at_report_time.slots_missed, 48,
            "a late `now` turns the time after the window exited into missed slots"
        );
    }

    #[test]
    fn empty_damage_skips_and_swaps_are_counted() {
        let mut swapped = record(2, 8, FrameOutcome::Submitted, false);
        swapped.swapped_after_acquire = true;
        let records = [
            record(1, 0, FrameOutcome::SkippedEmptyDamage, false),
            swapped,
        ];
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        assert_eq!(section.outcomes.skipped_empty_damage, 1);
        assert_eq!(section.outcomes.submitted, 1);
        assert_eq!(section.swapped_after_acquire, 1);
        section.validate("test").expect("consistent section");
    }

    #[test]
    fn drawable_readings_are_counted_by_their_own_sources() {
        use kui_frame::timings::DrawableReading;

        let mut records = vec![
            record(1, 0, FrameOutcome::Submitted, false),
            record(2, 8, FrameOutcome::Submitted, false),
            record(3, 16, FrameOutcome::Submitted, false),
        ];
        let glass = records[0].presented_ns + 20_000_000;
        records[0].apply_drawable_reading(DrawableReading::Presented(glass));
        records[1].apply_drawable_reading(DrawableReading::Missing);
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        assert_eq!(
            section.input.presented_source,
            PresentedSourceCounts {
                none: 0,
                present_call_lower_bound: 1,
                drawable_presented_time: 1,
                drawable_missing: 1,
            }
        );
        section.validate("test").expect("consistent section");
    }

    #[test]
    fn presented_times_are_read_against_the_refresh_each_frame_aimed_at() {
        use kui_frame::timings::DrawableReading;
        use kui_perf_schema::{Metric, RefreshCount};

        const PERIOD: u64 = 8_333_333;
        let mut records: Vec<FrameTimings> = (1..=5)
            .map(|id| record(id, id * 8, FrameOutcome::Submitted, false))
            .collect();
        // Aimed at refresh k + 1, reached the glass at these offsets.
        let offsets: [i64; 4] = [-1_000_000, 2_000_000, 2_000_000, 3 * PERIOD as i64];
        for (record, offset) in records.iter_mut().zip(offsets) {
            let target = record.presented_ns + 4_000_000;
            // A link the OS runs at half the display's rate: two refreshes
            // long, the display's one.
            record.link_timestamp = target - 2 * PERIOD;
            record.link_target = target;
            record.native_period_ns = PERIOD;
            record.apply_drawable_reading(DrawableReading::Presented(
                target.saturating_add_signed(offset),
            ));
        }
        // The fifth frame's reading came with no target: counted as a
        // reading, not against a target.
        let fifth_presented = records[4].presented_ns + 1;
        records[4].apply_drawable_reading(DrawableReading::Presented(fifth_presented));
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        let Metric::Measured(presented) = &section.presented else {
            panic!("presented times were read: {:?}", section.presented);
        };
        assert_eq!(presented.after_target_ns.samples, 4);
        assert_eq!(presented.after_target_ns.min, -1_000_000);
        assert_eq!(presented.after_target_ns.max, 3 * PERIOD as i64);
        assert_eq!(
            presented.refreshes_after_target,
            [
                RefreshCount {
                    refreshes: 0,
                    frames: 3,
                },
                RefreshCount {
                    refreshes: 3,
                    frames: 1,
                },
            ]
        );
        section.validate("test").expect("consistent section");
    }

    /// Presented frames without a drawable's time read no presented
    /// section. On macOS, where the layer measures them, that is a failure
    /// of the readings, not a driver without them.
    #[test]
    fn frames_without_a_drawable_time_read_no_presented_section() {
        use kui_frame::timings::DrawableReading;
        use kui_perf_schema::Metric;

        let mut records = [record(1, 0, FrameOutcome::Submitted, false)];
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        let none = if cfg!(target_os = "macos") {
            NotCapturedReason::NoDrawableReadings
        } else {
            NotCapturedReason::DriverLacksMeasurement
        };
        assert_eq!(section.presented, Metric::NotCaptured(none));
        // A reading with no target to read it against.
        records[0].link_target = 0;
        records[0].apply_drawable_reading(DrawableReading::Presented(records[0].presented_ns + 1));
        let section = summarize_frame_timings(&input(&records, GpuTimingStatus::NotCompiled));
        let few = if cfg!(target_os = "macos") {
            NotCapturedReason::TooFewDrawableReadings
        } else {
            NotCapturedReason::DriverLacksMeasurement
        };
        assert_eq!(section.presented, Metric::NotCaptured(few));
        let section = summarize_frame_timings(&input(&[], GpuTimingStatus::NotCompiled));
        assert_eq!(
            section.presented,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
            "nothing presented, nothing to read"
        );
    }
}
