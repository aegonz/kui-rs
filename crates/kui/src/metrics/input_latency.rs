//! Consumed-input capture and input→present / input→presented histograms
//! (KUI v2 V0, `metrics`). This restores, as data, the `kui::latency` probe
//! removed in 11535e84.
//!
//! Input stamps are the `EventTimestamp::instant` the event carries: the OS
//! event time the host stamped, or the receive time for input without one
//! the host could trust (a focus change, a file drop, injected input, any
//! platform but macOS). The receive time of an OS-stamped event
//! (`EventTimestamp::received`) schedules its frame; the record carries the
//! newest input's receive time beside its event time, so the span from the
//! OS event to the host's receipt can be read per frame.
//! Events coalesced away in the per-window queue
//! (`QueueCoalesceKey::PointerMove`) never reach the window task, so the
//! *oldest consumed* input is the oldest event the task processed.

use std::time::Instant;

use kui_frame::timings::{FrameTimings, PresentedSource, stamp_ns, timing_epoch};

use super::latency_histogram::{FrameLatencyHistogram, latency_bucket_index};

/// Redraw-requesting input the UI thread consumed since the previous
/// produced frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputSpan {
    count: u32,
    oldest_at: Option<Instant>,
    newest_at: Option<Instant>,
    newest_received: Option<Instant>,
    newest_dequeued: Option<Instant>,
}

impl InputSpan {
    /// Note one consumed input: its event time `at` (the OS event time, or
    /// the receive time; see the module doc), and the instant the window
    /// task `dequeued` it.
    ///
    /// `at` must not precede [`timing_epoch`]. [`stamp_ns`] clamps an
    /// earlier instant to stamp 1, so its latency would be measured from the
    /// epoch instead of from the event: too low by the event-to-epoch gap,
    /// and kept in the cumulative histograms for good. An event time equal
    /// to the epoch is harmless: the clamp from 0 to 1 is a 1 ns error.
    ///
    /// Every production event time is an `EventTimestamp::instant`.
    /// `EventTimestamp::now` pins the epoch before it reads the clock and
    /// `EventTimestamp::from_os` raises an earlier OS event time to it, so
    /// every one qualifies by construction. Debug builds assert it.
    pub fn note(&mut self, at: Instant, dequeued: Instant) {
        self.note_received(at, at, dequeued);
    }

    /// [`Self::note`] for input the host's main thread `received` after its
    /// event time `at` (an OS-stamped event; `received == at` otherwise).
    /// The newest input's receipt rides the record with its event time.
    pub fn note_received(&mut self, at: Instant, received: Instant, dequeued: Instant) {
        debug_assert!(
            at >= timing_epoch(),
            "an event time before the timing epoch would record a latency too low \
             by the event-to-epoch gap: EventTimestamp::now must pin the timing \
             epoch before it reads the clock, and EventTimestamp::from_os must \
             raise an earlier instant to it"
        );
        self.count = self.count.saturating_add(1);
        self.oldest_at = Some(self.oldest_at.map_or(at, |oldest| oldest.min(at)));
        if self.newest_at.is_none_or(|newest| at >= newest) {
            self.newest_at = Some(at);
            self.newest_received = Some(received);
            self.newest_dequeued = Some(dequeued);
        }
    }

    /// Inputs noted since the last clear.
    pub const fn count(&self) -> u32 {
        self.count
    }

    /// True when nothing was noted.
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Forget every noted input. A clean-gate skip calls this, so stale input
    /// never attaches to a later frame.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Write the span onto a frame's record.
    pub fn apply_to(self, frame: &mut FrameTimings) {
        frame.input_count = self.count;
        frame.input_oldest_ns = self.oldest_at.map_or(0, stamp_ns);
        frame.input_newest_ns = self.newest_at.map_or(0, stamp_ns);
        frame.input_newest_received_ns = self.newest_received.map_or(0, stamp_ns);
        frame.input_newest_dequeued_ns = self.newest_dequeued.map_or(0, stamp_ns);
    }
}

/// Cumulative per-window input-latency histograms (bucket upper bounds in ns).
///
/// `WindowTimings::commit_frame` records only `Submitted` frames. A frame
/// displaced in the mailbox is committed as `Overwritten` and never
/// recorded; its input is measured on the frame that displaced it, which
/// carries it (see [`FrameTimings::input_count`]).
///
/// Frames are recorded when they are committed, before their drawable's
/// presented time arrives, so the presented histograms hold the
/// present-call lower bound. The glass histograms are fed later, when a
/// frame's reading amends its record ([`Self::record_glass`]), and hold
/// exact readings only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputLatencyHistograms {
    /// Submitted frames that carried input, their own or folded in from
    /// frames they displaced.
    pub frames_with_input: u64,
    /// Newest consumed input → `Queue::present` return.
    pub to_present_call_newest: FrameLatencyHistogram,
    /// Oldest consumed input → `Queue::present` return.
    pub to_present_call_oldest: FrameLatencyHistogram,
    /// Samples whose presented time was an exact `presentedTime`.
    pub presented_exact_samples: u64,
    /// Samples whose presented time was the present-call lower bound.
    pub presented_lower_bound_samples: u64,
    /// Newest consumed input → presented.
    pub to_presented_newest: FrameLatencyHistogram,
    /// Oldest consumed input → presented.
    pub to_presented_oldest: FrameLatencyHistogram,
    /// Newest consumed input → the glass: the drawable's exact presented
    /// time, fed when its reading lands. Only exact readings; a frame
    /// whose reading is missing, given up or unmatched is counted by
    /// `WindowTimings::presented_counters`, never here.
    pub to_glass_newest: FrameLatencyHistogram,
    /// Oldest consumed input → the glass.
    pub to_glass_oldest: FrameLatencyHistogram,
}

impl InputLatencyHistograms {
    /// Add one committed frame's input latencies.
    pub fn record(&mut self, frame: &FrameTimings) {
        if let Some(latency) = frame.input_to_present_call() {
            self.frames_with_input += 1;
            bump(&mut self.to_present_call_newest, latency.newest_ns);
            bump(&mut self.to_present_call_oldest, latency.oldest_ns);
        }
        if let Some(latency) = frame.input_to_presented() {
            match frame.presented_source {
                PresentedSource::DrawablePresentedTime => self.presented_exact_samples += 1,
                // A missing reading keeps the lower bound.
                PresentedSource::PresentCallLowerBound | PresentedSource::DrawableMissing => {
                    self.presented_lower_bound_samples += 1;
                }
                PresentedSource::None => {}
            }
            bump(&mut self.to_presented_newest, latency.newest_ns);
            bump(&mut self.to_presented_oldest, latency.oldest_ns);
        }
    }

    /// Add one frame's input-to-glass latencies, once its record carries
    /// its drawable's exact presented time. A record without one (a missing
    /// reading, or still the lower bound) adds nothing.
    pub fn record_glass(&mut self, frame: &FrameTimings) {
        if frame.outcome != kui_frame::timings::FrameOutcome::Submitted
            || frame.presented_source != PresentedSource::DrawablePresentedTime
        {
            return;
        }
        if let Some(latency) = frame.input_to_presented() {
            bump(&mut self.to_glass_newest, latency.newest_ns);
            bump(&mut self.to_glass_oldest, latency.oldest_ns);
        }
    }
}

fn bump(histogram: &mut FrameLatencyHistogram, nanoseconds: u64) {
    let bucket = &mut histogram.buckets[latency_bucket_index(nanoseconds)];
    *bucket = bucket.saturating_add(1);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use kui_frame::timings::{FrameStage, timing_epoch};

    fn at_us(micros: u64) -> Instant {
        timing_epoch() + Duration::from_micros(micros)
    }

    #[test]
    fn input_span_tracks_count_oldest_and_newest_event_time() {
        let mut span = InputSpan::default();
        assert!(span.is_empty());
        span.note(at_us(3_000), at_us(4_000));
        span.note(at_us(1_000), at_us(5_000));
        span.note(at_us(7_000), at_us(7_500));
        assert_eq!(span.count(), 3);
        let mut record = FrameTimings::new(9);
        span.apply_to(&mut record);
        assert_eq!(record.input_count, 3);
        assert_eq!(record.input_oldest_ns, stamp_ns(at_us(1_000)));
        assert_eq!(record.input_newest_ns, stamp_ns(at_us(7_000)));
        assert_eq!(record.input_newest_dequeued_ns, stamp_ns(at_us(7_500)));
    }

    /// The newest input's receipt rides with its event time; an input
    /// without an OS time is received when it happened.
    #[test]
    fn input_span_carries_the_newest_inputs_receipt() {
        let mut span = InputSpan::default();
        span.note_received(at_us(1_000), at_us(1_400), at_us(1_500));
        span.note_received(at_us(3_000), at_us(3_250), at_us(3_300));
        span.note_received(at_us(2_000), at_us(2_900), at_us(3_400));
        let mut record = FrameTimings::new(4);
        span.apply_to(&mut record);
        assert_eq!(record.input_newest_ns, stamp_ns(at_us(3_000)));
        assert_eq!(
            record.input_newest_received_ns,
            stamp_ns(at_us(3_250)),
            "the receipt of the newest event, not of the last noted"
        );
        let mut injected = InputSpan::default();
        injected.note(at_us(5_000), at_us(5_100));
        injected.apply_to(&mut record);
        assert_eq!(record.input_newest_received_ns, record.input_newest_ns);
        InputSpan::default().apply_to(&mut record);
        assert_eq!(record.input_newest_received_ns, 0, "no input, no receipt");
    }

    /// The receipt is a copy of a time the host already took: noting it and
    /// writing it onto a record allocate nothing.
    #[test]
    fn noting_and_applying_input_never_allocates() {
        let mut record = FrameTimings::new(1);
        let before = crate::alloc_counter::thread_snapshot();
        for micros in 0..10_000 {
            let mut span = InputSpan::default();
            span.note_received(at_us(micros), at_us(micros + 1), at_us(micros + 2));
            span.apply_to(&mut record);
        }
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(
            delta.is_zero(),
            "input stamping must not allocate: {delta:?}"
        );
    }

    #[test]
    fn an_older_final_note_moves_only_the_oldest_event_time() {
        let mut span = InputSpan::default();
        span.note(at_us(4_000), at_us(4_100));
        span.note(at_us(6_000), at_us(6_200));
        // Last noted, but the oldest event time: it must not become the newest.
        span.note(at_us(1_000), at_us(7_000));
        assert_eq!(span.count(), 3);
        let mut record = FrameTimings::new(2);
        span.apply_to(&mut record);
        assert_eq!(record.input_oldest_ns, stamp_ns(at_us(1_000)));
        assert_eq!(record.input_newest_ns, stamp_ns(at_us(6_000)));
        assert_eq!(record.input_newest_dequeued_ns, stamp_ns(at_us(6_200)));
    }

    #[test]
    fn an_event_time_at_the_timing_epoch_is_accepted() {
        let mut span = InputSpan::default();
        span.note(timing_epoch(), at_us(1));
        let mut record = FrameTimings::new(1);
        span.apply_to(&mut record);
        assert_eq!(
            record.input_newest_ns, 1,
            "an event time at the epoch clamps to stamp 1: a 1 ns error"
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "must pin the timing epoch")]
    fn an_event_time_before_the_timing_epoch_is_rejected_in_debug_builds() {
        let before_epoch = timing_epoch()
            .checked_sub(Duration::from_nanos(1))
            .expect("the timing epoch is later than the clock origin");
        let mut span = InputSpan::default();
        span.note(before_epoch, at_us(1));
    }

    #[test]
    fn a_cleared_span_applies_no_input() {
        let mut span = InputSpan::default();
        span.note(at_us(1_000), at_us(1_100));
        span.clear();
        let mut record = FrameTimings::new(1);
        span.apply_to(&mut record);
        assert_eq!(record.input_count, 0);
        assert_eq!(record.input_oldest_ns, 0);
        assert_eq!(record.input_newest_ns, 0);
        assert_eq!(record.input_newest_dequeued_ns, 0);
    }

    #[test]
    fn histograms_record_present_call_and_presented_latency_per_source() {
        let mut histograms = InputLatencyHistograms::default();
        let mut record = FrameTimings::new(1);
        let mut span = InputSpan::default();
        span.note(at_us(1_000), at_us(1_100));
        span.note(at_us(2_000), at_us(2_100));
        span.apply_to(&mut record);
        record.set_stamp(FrameStage::PresentCalled, at_us(4_000));

        histograms.record(&record);
        assert_eq!(histograms.frames_with_input, 1);
        assert_eq!(histograms.to_present_call_newest.sample_count(), 1);
        assert!(
            histograms
                .to_present_call_newest
                .percentile_upper_bound_ns(1, 1)
                >= 2_000_000
        );
        assert!(
            histograms
                .to_present_call_oldest
                .percentile_upper_bound_ns(1, 1)
                >= 3_000_000
        );
        assert_eq!(
            histograms.to_presented_newest.sample_count(),
            0,
            "no presented time recorded yet"
        );

        record.set_presented_lower_bound();
        histograms.record(&record);
        assert_eq!(histograms.presented_lower_bound_samples, 1);
        assert_eq!(histograms.presented_exact_samples, 0);
        assert_eq!(histograms.to_presented_newest.sample_count(), 1);
    }

    #[test]
    fn the_glass_histograms_take_exact_readings_only() {
        use kui_frame::timings::{DrawableReading, FrameOutcome};

        let mut histograms = InputLatencyHistograms::default();
        let mut record = FrameTimings::new(1);
        let mut span = InputSpan::default();
        span.note(at_us(1_000), at_us(1_100));
        span.apply_to(&mut record);
        record.set_stamp(FrameStage::PresentCalled, at_us(4_000));
        record.outcome = FrameOutcome::Submitted;
        record.set_presented_lower_bound();
        histograms.record_glass(&record);
        assert_eq!(
            histograms.to_glass_newest.sample_count(),
            0,
            "a lower bound is not the glass"
        );
        record.apply_drawable_reading(DrawableReading::Missing);
        histograms.record_glass(&record);
        assert_eq!(histograms.to_glass_newest.sample_count(), 0, "nor a miss");
        record.apply_drawable_reading(DrawableReading::Presented(stamp_ns(at_us(12_000))));
        histograms.record_glass(&record);
        assert_eq!(histograms.to_glass_newest.sample_count(), 1);
        assert_eq!(histograms.to_glass_oldest.sample_count(), 1);
        assert!(histograms.to_glass_newest.percentile_upper_bound_ns(1, 1) >= 11_000_000);
        assert_eq!(histograms.frames_with_input, 0, "fed at commit only");
    }

    #[test]
    fn an_exact_presented_time_counts_as_an_exact_sample() {
        let mut histograms = InputLatencyHistograms::default();
        let mut record = FrameTimings::new(1);
        let mut span = InputSpan::default();
        span.note(at_us(1_000), at_us(1_100));
        span.note(at_us(2_000), at_us(2_100));
        span.apply_to(&mut record);
        record.set_stamp(FrameStage::PresentCalled, at_us(4_000));
        record.presented_ns = stamp_ns(at_us(12_000));
        record.presented_source = PresentedSource::DrawablePresentedTime;

        histograms.record(&record);
        assert_eq!(histograms.frames_with_input, 1);
        assert_eq!(histograms.presented_exact_samples, 1);
        assert_eq!(histograms.presented_lower_bound_samples, 0);
        assert_eq!(histograms.to_presented_newest.sample_count(), 1);
        assert_eq!(histograms.to_presented_oldest.sample_count(), 1);
        // Measured to the exact presented time, not to the present call.
        assert_eq!(
            histograms.to_presented_newest.buckets()[latency_bucket_index(10_000_000)],
            1
        );
        assert_eq!(
            histograms.to_presented_oldest.buckets()[latency_bucket_index(11_000_000)],
            1
        );
        assert_eq!(
            histograms.to_present_call_newest.buckets()[latency_bucket_index(2_000_000)],
            1
        );
    }

    #[test]
    fn frames_without_input_leave_the_histograms_empty() {
        let mut histograms = InputLatencyHistograms::default();
        let mut record = FrameTimings::new(1);
        record.set_stamp(FrameStage::PresentCalled, at_us(4_000));
        record.set_presented_lower_bound();
        histograms.record(&record);
        assert_eq!(histograms, InputLatencyHistograms::default());
    }
}
