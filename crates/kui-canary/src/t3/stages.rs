//! Where an input-answering frame's time goes, stage by stage.
//!
//! A frame that carried input and reached `Queue::present` is split at
//! seven boundaries, every one a stamp the framework already takes, all in
//! nanoseconds since the process's timing epoch
//! (`kui_frame::timings::timing_epoch`):
//!
//! | boundary | stamp |
//! |---|---|
//! | the newest input's event | `input_newest_ns`: the OS event time, or the receive time for input without one |
//! | its receipt | `input_newest_received_ns`: the host's main thread received it |
//! | the frame's start | `ProduceStart`: the window task's frame step began |
//! | the hand-off | `Published`: the snapshot entered the drawing thread's mailbox |
//! | the take | `TakeLatest`: the drawing thread took that snapshot |
//! | the present call | `PresentCalled`: `Queue::present` returned |
//! | the glass | `presented_ns` under `DrawablePresentedTime`: the drawable's own presented time |
//!
//! The six stages between them are differences of consecutive boundaries,
//! so they sum to the total, the event to the glass, exactly. A frame with
//! a boundary missing (no receipt, no exact presented time) or with a
//! boundary before the one ahead of it is counted apart and kept out of
//! every distribution: no stage is guessed.
//!
//! What the stages hold:
//! - the event to its receipt: AppKit's dispatch delay (0 for injected
//!   input, which carries no OS time);
//! - the receipt to the frame's start: the window task's dequeue and the
//!   wait for the frame's slot;
//! - the app thread's work: rebuild, layout, recording and the publish;
//! - the hand-off: the mailbox until the drawing thread took the frame,
//!   its wake included. A frame taken in place of the one the thread woke
//!   for (`swapped_after_acquire`) was published while the thread was
//!   already acquiring, so its hand-off is short and its acquire wait falls
//!   before its own publish, outside its stages;
//! - the drawing thread's work: the damage diff, the drawable acquire (for
//!   a checked frame), the encode, the submit and the present call;
//! - the present call to the glass: the compositor and the display.

use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings, PresentedSource};
use kui_perf_schema::{Distribution, Metric, NotCapturedReason};
use serde::{Deserialize, Serialize};

/// The stages of an input-answering frame, in pipeline order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputStage {
    /// The newest input's event to its receipt on the host's main thread.
    EventToReceipt,
    /// The receipt to the frame's start on the app thread.
    ReceiptToStart,
    /// The frame's work on the app thread, through its publish.
    AppWork,
    /// The publish until the drawing thread took the frame.
    Handoff,
    /// The drawing thread's work, from its take to the present call's return.
    DrawingWork,
    /// The present call's return to the drawable's presented time.
    PresentToGlass,
}

/// Every stage, in pipeline order.
pub const INPUT_STAGES: [InputStage; 6] = [
    InputStage::EventToReceipt,
    InputStage::ReceiptToStart,
    InputStage::AppWork,
    InputStage::Handoff,
    InputStage::DrawingWork,
    InputStage::PresentToGlass,
];

impl InputStage {
    /// The stage's report name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::EventToReceipt => "event_to_receipt",
            Self::ReceiptToStart => "receipt_to_start",
            Self::AppWork => "app_work",
            Self::Handoff => "handoff",
            Self::DrawingWork => "drawing_work",
            Self::PresentToGlass => "present_to_glass",
        }
    }
}

/// A boundary between stages, after the event: the one a frame can lack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StageBoundary {
    /// The newest input's receipt.
    Receipt,
    /// `ProduceStart`.
    ProduceStart,
    /// `Published`.
    Published,
    /// `TakeLatest`.
    TakeLatest,
    /// `PresentCalled`.
    PresentCalled,
    /// The drawable's exact presented time.
    Glass,
}

/// One frame split into its stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageSplit {
    /// Nanoseconds per stage, in [`INPUT_STAGES`] order.
    pub stages_ns: [u64; INPUT_STAGES.len()],
    /// The newest input's event to the glass.
    pub total_ns: u64,
    /// The input carried no OS event time, so its receipt is its event.
    pub receipt_is_event_time: bool,
}

/// What [`split_frame`] made of one input-answering frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameSplit {
    /// Every boundary stamped, in order.
    Complete(StageSplit),
    /// The first boundary the frame lacks.
    Missing(StageBoundary),
    /// The first stage whose end precedes its start.
    OutOfOrder(InputStage),
}

/// Split `record` into its stages, or `None` when it is no input-answering
/// frame: it carried no input, or did not reach `Queue::present`.
pub fn split_frame(record: &FrameTimings) -> Option<FrameSplit> {
    if record.outcome != FrameOutcome::Submitted || record.input_count == 0 {
        return None;
    }
    let glass = (record.presented_source == PresentedSource::DrawablePresentedTime)
        .then_some(record.presented_ns);
    let boundaries = [
        (
            StageBoundary::Receipt,
            Some(record.input_newest_received_ns),
        ),
        (
            StageBoundary::ProduceStart,
            record.stamp(FrameStage::ProduceStart),
        ),
        (
            StageBoundary::Published,
            record.stamp(FrameStage::Published),
        ),
        (
            StageBoundary::TakeLatest,
            record.stamp(FrameStage::TakeLatest),
        ),
        (
            StageBoundary::PresentCalled,
            record.stamp(FrameStage::PresentCalled),
        ),
        (StageBoundary::Glass, glass),
    ];
    let event = record.input_newest_ns;
    let mut ends = [0_u64; INPUT_STAGES.len()];
    for (end, (boundary, stamp)) in ends.iter_mut().zip(boundaries) {
        match stamp {
            Some(stamp) if stamp != 0 => *end = stamp,
            _ => return Some(FrameSplit::Missing(boundary)),
        }
    }
    let mut stages_ns = [0_u64; INPUT_STAGES.len()];
    let mut start = event;
    for ((stage_ns, end), stage) in stages_ns.iter_mut().zip(ends).zip(INPUT_STAGES) {
        let Some(span) = end.checked_sub(start) else {
            return Some(FrameSplit::OutOfOrder(stage));
        };
        *stage_ns = span;
        start = end;
    }
    Some(FrameSplit::Complete(StageSplit {
        stages_ns,
        total_ns: start - event,
        receipt_is_event_time: record.input_newest_received_ns == event,
    }))
}

/// Frames left out of the distributions, by the first boundary they lack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingBoundaryCounts {
    /// No receipt: a record from before the receipt was carried.
    pub receipt: u64,
    /// No `ProduceStart`.
    pub produce_start: u64,
    /// No `Published`.
    pub published: u64,
    /// No `TakeLatest`.
    pub take_latest: u64,
    /// No `PresentCalled`.
    pub present_called: u64,
    /// No exact presented time: the reading was missing, or had not
    /// arrived when the run ended.
    pub glass: u64,
}

impl MissingBoundaryCounts {
    fn add(&mut self, boundary: StageBoundary) {
        let count = match boundary {
            StageBoundary::Receipt => &mut self.receipt,
            StageBoundary::ProduceStart => &mut self.produce_start,
            StageBoundary::Published => &mut self.published,
            StageBoundary::TakeLatest => &mut self.take_latest,
            StageBoundary::PresentCalled => &mut self.present_called,
            StageBoundary::Glass => &mut self.glass,
        };
        *count += 1;
    }

    /// Every frame counted here.
    pub const fn total(&self) -> u64 {
        self.receipt
            + self.produce_start
            + self.published
            + self.take_latest
            + self.present_called
            + self.glass
    }
}

/// Frames left out of the distributions, by the first stage whose end
/// preceded its start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageCounts {
    /// See [`InputStage::EventToReceipt`].
    pub event_to_receipt: u64,
    /// See [`InputStage::ReceiptToStart`].
    pub receipt_to_start: u64,
    /// See [`InputStage::AppWork`].
    pub app_work: u64,
    /// See [`InputStage::Handoff`].
    pub handoff: u64,
    /// See [`InputStage::DrawingWork`].
    pub drawing_work: u64,
    /// See [`InputStage::PresentToGlass`].
    pub present_to_glass: u64,
}

impl StageCounts {
    fn add(&mut self, stage: InputStage) {
        let count = match stage {
            InputStage::EventToReceipt => &mut self.event_to_receipt,
            InputStage::ReceiptToStart => &mut self.receipt_to_start,
            InputStage::AppWork => &mut self.app_work,
            InputStage::Handoff => &mut self.handoff,
            InputStage::DrawingWork => &mut self.drawing_work,
            InputStage::PresentToGlass => &mut self.present_to_glass,
        };
        *count += 1;
    }

    /// Every frame counted here.
    pub const fn total(&self) -> u64 {
        self.event_to_receipt
            + self.receipt_to_start
            + self.app_work
            + self.handoff
            + self.drawing_work
            + self.present_to_glass
    }
}

/// The stage breakdown of a run's input-answering frames.
///
/// Every distribution is over the same `complete_frames` frames, so a
/// frame's stages sum to its total; the percentiles of the stages do not
/// sum to the total's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputStageSection {
    /// Submitted frames that carried input, their own or folded in from
    /// frames they displaced.
    pub input_frames: u64,
    /// Frames with every boundary stamped in order: the population of every
    /// distribution below.
    pub complete_frames: u64,
    /// Complete frames whose newest input carried no OS event time
    /// (injected input): their `event_to_receipt` is 0 by construction.
    pub receipt_is_event_time: u64,
    /// See [`InputStage::EventToReceipt`].
    pub event_to_receipt_ns: Metric<Distribution>,
    /// See [`InputStage::ReceiptToStart`].
    pub receipt_to_start_ns: Metric<Distribution>,
    /// See [`InputStage::AppWork`].
    pub app_work_ns: Metric<Distribution>,
    /// See [`InputStage::Handoff`].
    pub handoff_ns: Metric<Distribution>,
    /// See [`InputStage::DrawingWork`].
    pub drawing_work_ns: Metric<Distribution>,
    /// See [`InputStage::PresentToGlass`].
    pub present_to_glass_ns: Metric<Distribution>,
    /// The newest input's event to the glass.
    pub total_ns: Metric<Distribution>,
    /// Input frames left out for a missing boundary.
    pub missing: MissingBoundaryCounts,
    /// Input frames left out for a boundary out of order.
    pub out_of_order: StageCounts,
}

impl InputStageSection {
    /// The breakdown of `records` (any order; only submitted input frames
    /// count).
    pub fn from_records(records: &[FrameTimings]) -> Self {
        let mut per_stage: [Vec<u64>; INPUT_STAGES.len()] = Default::default();
        let mut totals = Vec::new();
        let mut section = Self::empty();
        for split in records.iter().filter_map(split_frame) {
            section.input_frames += 1;
            match split {
                FrameSplit::Complete(split) => {
                    section.complete_frames += 1;
                    section.receipt_is_event_time += u64::from(split.receipt_is_event_time);
                    for (values, stage_ns) in per_stage.iter_mut().zip(split.stages_ns) {
                        values.push(stage_ns);
                    }
                    totals.push(split.total_ns);
                }
                FrameSplit::Missing(boundary) => section.missing.add(boundary),
                FrameSplit::OutOfOrder(stage) => section.out_of_order.add(stage),
            }
        }
        let reason = if section.input_frames == 0 {
            NotCapturedReason::NoInputConsumed
        } else {
            NotCapturedReason::StageNotStamped
        };
        let metric =
            |values: &[u64]| Metric::from_option(Distribution::from_samples(values), reason);
        let [event, receipt, app, handoff, drawing, glass] = &per_stage;
        section.event_to_receipt_ns = metric(event);
        section.receipt_to_start_ns = metric(receipt);
        section.app_work_ns = metric(app);
        section.handoff_ns = metric(handoff);
        section.drawing_work_ns = metric(drawing);
        section.present_to_glass_ns = metric(glass);
        section.total_ns = metric(&totals);
        section
    }

    fn empty() -> Self {
        let none = Metric::NotCaptured(NotCapturedReason::NoInputConsumed);
        Self {
            input_frames: 0,
            complete_frames: 0,
            receipt_is_event_time: 0,
            event_to_receipt_ns: none.clone(),
            receipt_to_start_ns: none.clone(),
            app_work_ns: none.clone(),
            handoff_ns: none.clone(),
            drawing_work_ns: none.clone(),
            present_to_glass_ns: none.clone(),
            total_ns: none,
            missing: MissingBoundaryCounts::default(),
            out_of_order: StageCounts::default(),
        }
    }

    /// The counts add up, and every distribution covers the complete frames.
    pub fn validate(&self, document: &'static str) -> anyhow::Result<()> {
        let left_out = self.missing.total() + self.out_of_order.total();
        anyhow::ensure!(
            self.complete_frames + left_out == self.input_frames,
            "{document}: input_stages counts {} complete and {left_out} left out of {} input frames",
            self.complete_frames,
            self.input_frames
        );
        anyhow::ensure!(
            self.receipt_is_event_time <= self.complete_frames,
            "{document}: input_stages has more receipts at the event time than complete frames"
        );
        for (field, metric) in [
            ("event_to_receipt_ns", &self.event_to_receipt_ns),
            ("receipt_to_start_ns", &self.receipt_to_start_ns),
            ("app_work_ns", &self.app_work_ns),
            ("handoff_ns", &self.handoff_ns),
            ("drawing_work_ns", &self.drawing_work_ns),
            ("present_to_glass_ns", &self.present_to_glass_ns),
            ("total_ns", &self.total_ns),
        ] {
            let samples = (self.complete_frames > 0).then_some(self.complete_frames);
            metric.validate_distribution(document, field, samples)?;
            anyhow::ensure!(
                metric.is_measured() == (self.complete_frames > 0),
                "{document}: input_stages.{field} is measured only over complete frames"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui_frame::timings::{DrawableReading, stamp_ns, timing_epoch};

    use super::*;

    fn at_us(micros: u64) -> u64 {
        stamp_ns(timing_epoch() + Duration::from_secs(1) + Duration::from_micros(micros))
    }

    /// A presented frame answering one input, with its boundaries at the
    /// given microseconds after a base: event, receipt, start, publish,
    /// take, present call, glass.
    fn input_frame(frame_id: u64, us: [u64; 7]) -> FrameTimings {
        let mut record = FrameTimings::new(frame_id);
        record.outcome = FrameOutcome::Submitted;
        record.input_count = 1;
        record.input_newest_ns = at_us(us[0]);
        record.input_oldest_ns = record.input_newest_ns;
        record.input_newest_received_ns = at_us(us[1]);
        record.input_newest_dequeued_ns = at_us(us[1] + 10);
        record.stamps_ns[FrameStage::ProduceStart.index()] = at_us(us[2]);
        record.stamps_ns[FrameStage::Published.index()] = at_us(us[3]);
        record.stamps_ns[FrameStage::Dequeued.index()] = at_us(us[3] + 5);
        record.stamps_ns[FrameStage::TakeLatest.index()] = at_us(us[4]);
        record.stamps_ns[FrameStage::PresentCalled.index()] = at_us(us[5]);
        record.set_presented_lower_bound();
        record.apply_drawable_reading(DrawableReading::Presented(at_us(us[6])));
        record
    }

    #[test]
    fn a_frame_splits_at_its_boundaries() {
        let record = input_frame(1, [0, 300, 1_000, 2_500, 2_600, 4_000, 12_000]);
        let Some(FrameSplit::Complete(split)) = split_frame(&record) else {
            panic!("a complete frame: {:?}", split_frame(&record));
        };
        assert_eq!(
            split.stages_ns,
            [300_000, 700_000, 1_500_000, 100_000, 1_400_000, 8_000_000]
        );
        assert_eq!(split.total_ns, 12_000_000);
        assert!(!split.receipt_is_event_time);
    }

    /// The property the breakdown rests on: for every frame, the stages sum
    /// to the total, whatever the boundaries.
    #[test]
    fn the_stages_of_every_frame_sum_to_its_total() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |limit: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % limit
        };
        let mut complete = 0;
        for frame_id in 0..10_000 {
            let mut us = [0_u64; 7];
            for index in 1..7 {
                // Mostly in order, sometimes a boundary before its neighbour.
                let step = next(3_000);
                us[index] = if next(50) == 0 {
                    us[index - 1].saturating_sub(step)
                } else {
                    us[index - 1] + step
                };
            }
            let record = input_frame(frame_id, us);
            if let Some(FrameSplit::Complete(split)) = split_frame(&record) {
                complete += 1;
                assert_eq!(
                    split.stages_ns.iter().sum::<u64>(),
                    split.total_ns,
                    "frame {frame_id}: {us:?}"
                );
                assert_eq!(
                    split.total_ns,
                    record.presented_ns - record.input_newest_ns,
                    "the total is the event to the glass"
                );
            }
        }
        assert!(complete > 5_000, "most frames complete: {complete}");
    }

    #[test]
    fn a_frame_without_an_exact_presented_time_is_counted_apart() {
        let mut record = input_frame(1, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]);
        record.apply_drawable_reading(DrawableReading::Missing);
        assert_eq!(
            split_frame(&record),
            Some(FrameSplit::Missing(StageBoundary::Glass))
        );
        let mut lower_bound = input_frame(2, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]);
        lower_bound.presented_source = PresentedSource::PresentCallLowerBound;
        assert_eq!(
            split_frame(&lower_bound),
            Some(FrameSplit::Missing(StageBoundary::Glass)),
            "a lower bound is never taken for the glass"
        );
        let mut no_receipt = input_frame(3, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]);
        no_receipt.input_newest_received_ns = 0;
        assert_eq!(
            split_frame(&no_receipt),
            Some(FrameSplit::Missing(StageBoundary::Receipt))
        );
    }

    #[test]
    fn a_boundary_out_of_order_names_its_stage() {
        // Taken before it was published: not a frame this split can read.
        let record = input_frame(1, [0, 100, 1_000, 2_000, 1_900, 3_000, 10_000]);
        assert_eq!(
            split_frame(&record),
            Some(FrameSplit::OutOfOrder(InputStage::Handoff))
        );
    }

    #[test]
    fn frames_without_input_or_present_are_not_input_frames() {
        let mut idle = input_frame(1, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]);
        idle.input_count = 0;
        assert_eq!(split_frame(&idle), None);
        let mut replaced = input_frame(2, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]);
        replaced.outcome = FrameOutcome::Overwritten;
        assert_eq!(
            split_frame(&replaced),
            None,
            "its survivor carries the input"
        );
    }

    #[test]
    fn the_section_counts_every_input_frame_once() {
        let mut records = vec![
            input_frame(1, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]),
            input_frame(2, [0, 400, 1_000, 2_000, 2_100, 3_000, 9_000]),
            input_frame(3, [0, 0, 1_000, 2_000, 1_900, 3_000, 10_000]),
        ];
        let mut missing = input_frame(4, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]);
        missing.apply_drawable_reading(DrawableReading::Missing);
        records.push(missing);
        let mut idle = input_frame(5, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000]);
        idle.input_count = 0;
        records.push(idle);
        let section = InputStageSection::from_records(&records);
        assert_eq!(section.input_frames, 4);
        assert_eq!(section.complete_frames, 2);
        assert_eq!(section.receipt_is_event_time, 1);
        assert_eq!(section.missing.glass, 1);
        assert_eq!(section.out_of_order.handoff, 1);
        let Metric::Measured(total) = &section.total_ns else {
            panic!("two complete frames");
        };
        assert_eq!((total.samples, total.max), (2, 10_000_000));
        let Metric::Measured(event) = &section.event_to_receipt_ns else {
            panic!("two complete frames");
        };
        assert_eq!((event.samples, event.max), (2, 400_000));
        section.validate("test").expect("consistent");
        let json = serde_json::to_string(&section).expect("serialize");
        let parsed: InputStageSection = serde_json::from_str(&json).expect("parse");
        assert_eq!(parsed, section);
    }

    #[test]
    fn a_run_without_input_frames_reports_none() {
        let section = InputStageSection::from_records(&[]);
        assert_eq!(section.input_frames, 0);
        assert_eq!(
            section.total_ns,
            Metric::NotCaptured(NotCapturedReason::NoInputConsumed)
        );
        section
            .validate("test")
            .expect("an empty breakdown is valid");
    }

    #[test]
    fn inconsistent_counts_are_rejected() {
        let records = [input_frame(1, [0, 0, 1_000, 2_000, 2_100, 3_000, 10_000])];
        let mut section = InputStageSection::from_records(&records);
        section.input_frames += 1;
        assert!(section.validate("test").is_err());
    }
}
