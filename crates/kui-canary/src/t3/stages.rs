//! Where an input-answering frame's time goes, stage by stage.
//!
//! A frame that answered input of its own and reached `Queue::present` is
//! split at ten boundaries, every one a stamp the framework already takes
//! (the step start only where frames are recorded, `metrics`), all in
//! nanoseconds since the process's timing epoch
//! (`kui_frame::timings::timing_epoch`). With R the newest input's receipt,
//! D its dequeue (the loop-top clock read of the window task's iteration
//! that took it off the channel), T the producing iteration's loop-top read
//! (`ProduceStart`), K the take and A the drawable acquire:
//!
//! | boundary | stamp |
//! |---|---|
//! | the event | `input_newest_ns`, the OS event time; for a stale OS stamp the OS time the host did not use (`input_newest_os_ns`) |
//! | the receipt, R | `input_newest_received_ns`: the host's main thread received it |
//! | the dequeue | max(R, D) |
//! | the producing loop top | max(R, T) |
//! | the step start | `step_start_ns`: `FrameStep::run` began, after the iteration's event batch |
//! | the publish | `Published`: the snapshot entered the drawing thread's mailbox |
//! | the take | `TakeLatest`: the drawing thread took that snapshot |
//! | the drawable | max(K, A): `Acquired`, the drawable acquire returned |
//! | the present call | `PresentCalled`: `Queue::present` returned |
//! | the glass | `presented_ns` under `DrawablePresentedTime`: the drawable's own presented time |
//!
//! The nine stages between them are differences of consecutive boundaries,
//! so they sum to the total, the event to the glass, exactly. Two stamps can
//! fall before the boundary ahead of them, and each is clamped, counted,
//! and kept:
//! - an input received after its dequeuing iteration's clock read (it came
//!   in while the iteration drained the channel): R > D, so its
//!   `receipt_to_dequeue` is 0 (`received_after_loop_read`);
//! - a frame taken in place of the one the drawing thread woke for
//!   (`swapped_after_acquire`) was acquired for before its own take: A < K,
//!   so its `drawable_wait` is 0 and that wait, spent before its publish,
//!   is in no stage of its own (`acquired_before_take`).
//!
//! A frame with a boundary missing (no receipt, no step start, no acquire,
//! no exact presented time) or with any other boundary before the one ahead
//! of it is counted apart and kept out of every distribution: no stage is
//! guessed. A frame whose newest input came from a frame it displaced
//! carries input it did not answer, so it is reported apart, with its
//! total only (`carried_input`).
//!
//! The labels are not yet proved in a window: the planted-delay runs that
//! check each stage holds what its name says (`--plant`, in
//! `docs/perf/v2-v0-canary-slim.md`) wait for the owner's go-ahead. Until
//! they pass, read a stage as the span between the stamps above.
//!
//! What the stages hold:
//! - the event to its receipt: AppKit's dispatch delay, and a main thread
//!   that held the event; not captured when every input was injected;
//! - the receipt to its dequeue: the window channel's queue and the app
//!   thread's wake;
//! - the wait for the frame: an input dequeued in an earlier iteration
//!   waits there for the slot of the frame that answers it; 0 when the
//!   producing iteration dequeued it;
//! - the event dispatch: the producing iteration's handlers and hit tests,
//!   with the scheduler's step (from the receipt, for input that arrived
//!   during the iteration's drain);
//! - the app thread's work: rebuild, layout, recording and the publish;
//! - the hand-off: the mailbox until the drawing thread took the frame, its
//!   wake included. While the drawing thread waits for a drawable for one
//!   frame, the next frame's hand-off grows by that wait too;
//! - the drawable wait: the take to the drawable, the check (damage diff)
//!   and the wait for a free drawable, which is the swapchain's
//!   backpressure under Fifo;
//! - the drawing work: encode, submit and the present call;
//! - the present call to the glass: the compositor and the display.

use kui_frame::timings::{
    FrameGroup, FrameOutcome, FrameStage, FrameTimings, OsEventTime, PresentedSource,
};
use kui_perf_schema::{Distribution, Metric, NotCapturedReason};
use serde::{Deserialize, Serialize};

/// The stages of an input-answering frame, in pipeline order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputStage {
    /// The newest input's event to its receipt on the host's main thread.
    EventToReceipt,
    /// The receipt to the window task's dequeue.
    ReceiptToDequeue,
    /// The dequeue to the producing iteration's loop top.
    WaitForFrame,
    /// The producing iteration's loop top to the frame step's start.
    EventDispatch,
    /// The frame step's work on the app thread, through its publish.
    AppWork,
    /// The publish until the drawing thread took the frame.
    Handoff,
    /// The take to the drawable acquire's return.
    DrawableWait,
    /// The drawable to the present call's return.
    DrawingWork,
    /// The present call's return to the drawable's presented time.
    PresentToGlass,
}

/// Every stage, in pipeline order.
pub const INPUT_STAGES: [InputStage; 9] = [
    InputStage::EventToReceipt,
    InputStage::ReceiptToDequeue,
    InputStage::WaitForFrame,
    InputStage::EventDispatch,
    InputStage::AppWork,
    InputStage::Handoff,
    InputStage::DrawableWait,
    InputStage::DrawingWork,
    InputStage::PresentToGlass,
];

impl InputStage {
    /// The stage's report name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::EventToReceipt => "event_to_receipt",
            Self::ReceiptToDequeue => "receipt_to_dequeue",
            Self::WaitForFrame => "wait_for_frame",
            Self::EventDispatch => "event_dispatch",
            Self::AppWork => "app_work",
            Self::Handoff => "handoff",
            Self::DrawableWait => "drawable_wait",
            Self::DrawingWork => "drawing_work",
            Self::PresentToGlass => "present_to_glass",
        }
    }

    /// The stage `--plant <name>=<microseconds>` names, if any.
    pub fn from_name(name: &str) -> Option<Self> {
        INPUT_STAGES.into_iter().find(|stage| stage.name() == name)
    }
}

/// A value per stage, serialized under each stage's name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerStage<T> {
    /// See [`InputStage::EventToReceipt`].
    pub event_to_receipt: T,
    /// See [`InputStage::ReceiptToDequeue`].
    pub receipt_to_dequeue: T,
    /// See [`InputStage::WaitForFrame`].
    pub wait_for_frame: T,
    /// See [`InputStage::EventDispatch`].
    pub event_dispatch: T,
    /// See [`InputStage::AppWork`].
    pub app_work: T,
    /// See [`InputStage::Handoff`].
    pub handoff: T,
    /// See [`InputStage::DrawableWait`].
    pub drawable_wait: T,
    /// See [`InputStage::DrawingWork`].
    pub drawing_work: T,
    /// See [`InputStage::PresentToGlass`].
    pub present_to_glass: T,
}

impl<T> PerStage<T> {
    /// The values in [`INPUT_STAGES`] order.
    pub fn from_array(values: [T; INPUT_STAGES.len()]) -> Self {
        let [
            event_to_receipt,
            receipt_to_dequeue,
            wait_for_frame,
            event_dispatch,
            app_work,
            handoff,
            drawable_wait,
            drawing_work,
            present_to_glass,
        ] = values;
        Self {
            event_to_receipt,
            receipt_to_dequeue,
            wait_for_frame,
            event_dispatch,
            app_work,
            handoff,
            drawable_wait,
            drawing_work,
            present_to_glass,
        }
    }

    /// Each stage's value, in [`INPUT_STAGES`] order.
    pub const fn get(&self, stage: InputStage) -> &T {
        match stage {
            InputStage::EventToReceipt => &self.event_to_receipt,
            InputStage::ReceiptToDequeue => &self.receipt_to_dequeue,
            InputStage::WaitForFrame => &self.wait_for_frame,
            InputStage::EventDispatch => &self.event_dispatch,
            InputStage::AppWork => &self.app_work,
            InputStage::Handoff => &self.handoff,
            InputStage::DrawableWait => &self.drawable_wait,
            InputStage::DrawingWork => &self.drawing_work,
            InputStage::PresentToGlass => &self.present_to_glass,
        }
    }

    fn get_mut(&mut self, stage: InputStage) -> &mut T {
        match stage {
            InputStage::EventToReceipt => &mut self.event_to_receipt,
            InputStage::ReceiptToDequeue => &mut self.receipt_to_dequeue,
            InputStage::WaitForFrame => &mut self.wait_for_frame,
            InputStage::EventDispatch => &mut self.event_dispatch,
            InputStage::AppWork => &mut self.app_work,
            InputStage::Handoff => &mut self.handoff,
            InputStage::DrawableWait => &mut self.drawable_wait,
            InputStage::DrawingWork => &mut self.drawing_work,
            InputStage::PresentToGlass => &mut self.present_to_glass,
        }
    }
}

impl PerStage<u64> {
    fn total(&self) -> u64 {
        INPUT_STAGES.into_iter().map(|stage| *self.get(stage)).sum()
    }
}

/// A boundary a frame can lack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StageBoundary {
    /// The newest input's OS time came more than
    /// `kui_frame::timings::MAX_OS_FUTURE_SKEW` after its receipt: no time
    /// the event could have had.
    OsEventTime,
    /// The newest input's receipt.
    Receipt,
    /// Its dequeue.
    Dequeue,
    /// `ProduceStart`.
    ProduceStart,
    /// The step start.
    StepStart,
    /// `Published`.
    Published,
    /// `TakeLatest`.
    TakeLatest,
    /// `Acquired`.
    Acquired,
    /// `PresentCalled`.
    PresentCalled,
    /// The drawable's exact presented time.
    Glass,
}

/// What the host knew of the newest input's OS event time, as a report
/// names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsTimeCause {
    /// The OS event time.
    Os,
    /// Injected by the driver: no OS event.
    Injected,
    /// No OS event of a type that can back the input.
    Unmatched,
    /// The OS time came just after the receipt (clock skew): the receipt
    /// stands for it.
    FutureSkew,
    /// The OS time came far after the receipt: rejected.
    Rejected,
    /// The OS time came long before the receipt: kept, so the hold shows.
    Stale,
}

impl From<OsEventTime> for OsTimeCause {
    fn from(time: OsEventTime) -> Self {
        match time {
            OsEventTime::Os => Self::Os,
            OsEventTime::Injected => Self::Injected,
            OsEventTime::Unmatched => Self::Unmatched,
            OsEventTime::FutureSkew => Self::FutureSkew,
            OsEventTime::Rejected => Self::Rejected,
            OsEventTime::Stale => Self::Stale,
        }
    }
}

/// One frame split into its stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageSplit {
    /// Nanoseconds per stage.
    pub stages_ns: PerStage<u64>,
    /// The newest input's event to the glass.
    pub total_ns: u64,
    /// The oldest input's event to the glass.
    pub oldest_total_ns: u64,
    /// What the host knew of the newest input's OS time.
    pub os_time: OsTimeCause,
    /// The input came in after its dequeuing iteration's clock read: its
    /// `receipt_to_dequeue` was clamped to 0.
    pub received_after_loop_read: bool,
    /// The frame was acquired for before its take: its `drawable_wait` was
    /// clamped to 0.
    pub acquired_before_take: bool,
    /// The frame's group, from the class its step recorded.
    pub group: FrameGroup,
}

/// What [`split_frame`] made of one input-answering frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameSplit {
    /// Every boundary stamped, in order.
    Complete(StageSplit),
    /// The newest input came from a frame this one displaced: the frame
    /// answered no input of its own. Its total, when its glass is exact.
    Carried(Option<u64>),
    /// The first boundary the frame lacks.
    Missing(StageBoundary),
    /// The first stage whose end precedes its start.
    OutOfOrder(InputStage),
}

/// Split `record` into its stages, or `None` when it is no input frame: it
/// carried no input, or did not reach `Queue::present`.
pub fn split_frame(record: &FrameTimings) -> Option<FrameSplit> {
    if record.outcome != FrameOutcome::Submitted || record.input_count == 0 {
        return None;
    }
    let glass = (record.presented_source == PresentedSource::DrawablePresentedTime)
        .then_some(record.presented_ns)
        .filter(|&glass| glass != 0);
    if record.input_newest_carried {
        return Some(FrameSplit::Carried(
            glass.map(|glass| glass.saturating_sub(record.input_newest_ns)),
        ));
    }
    let os_time = OsTimeCause::from(record.input_newest_os);
    let event = match os_time {
        OsTimeCause::Rejected => return Some(FrameSplit::Missing(StageBoundary::OsEventTime)),
        OsTimeCause::Stale if record.input_newest_os_ns != 0 => record.input_newest_os_ns,
        _ => record.input_newest_ns,
    };
    let stamp = |boundary, value: Option<u64>| match value {
        Some(value) if value != 0 => Ok(value),
        _ => Err(FrameSplit::Missing(boundary)),
    };
    let ends = (|| {
        let received = stamp(
            StageBoundary::Receipt,
            Some(record.input_newest_received_ns),
        )?;
        let dequeued = stamp(
            StageBoundary::Dequeue,
            Some(record.input_newest_dequeued_ns),
        )?;
        let loop_top = stamp(
            StageBoundary::ProduceStart,
            record.stamp(FrameStage::ProduceStart),
        )?;
        let step_start = stamp(StageBoundary::StepStart, Some(record.step_start_ns))?;
        let published = stamp(
            StageBoundary::Published,
            record.stamp(FrameStage::Published),
        )?;
        let taken = stamp(
            StageBoundary::TakeLatest,
            record.stamp(FrameStage::TakeLatest),
        )?;
        let acquired = stamp(StageBoundary::Acquired, record.stamp(FrameStage::Acquired))?;
        let present_called = stamp(
            StageBoundary::PresentCalled,
            record.stamp(FrameStage::PresentCalled),
        )?;
        let glass = stamp(StageBoundary::Glass, glass)?;
        Ok((
            [
                received,
                received.max(dequeued),
                received.max(loop_top),
                step_start,
                published,
                taken,
                taken.max(acquired),
                present_called,
                glass,
            ],
            received > dequeued,
            acquired < taken,
        ))
    })();
    let (ends, received_after_loop_read, acquired_before_take) = match ends {
        Ok(ends) => ends,
        Err(split) => return Some(split),
    };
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
        stages_ns: PerStage::from_array(stages_ns),
        total_ns: start - event,
        oldest_total_ns: start.saturating_sub(record.input_oldest_ns.min(event)),
        os_time,
        received_after_loop_read,
        acquired_before_take,
        group: record.class.group(),
    }))
}

/// Frames left out of the distributions, by the first boundary they lack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingBoundaryCounts {
    /// The OS time came too far after the receipt to be the event's.
    pub os_event_time: u64,
    /// No receipt.
    pub receipt: u64,
    /// No dequeue.
    pub dequeue: u64,
    /// No `ProduceStart`.
    pub produce_start: u64,
    /// No step start: a build that does not stamp it.
    pub step_start: u64,
    /// No `Published`.
    pub published: u64,
    /// No `TakeLatest`.
    pub take_latest: u64,
    /// No `Acquired`.
    pub acquired: u64,
    /// No `PresentCalled`.
    pub present_called: u64,
    /// No exact presented time: the reading was missing, or had not
    /// arrived when the run ended.
    pub glass: u64,
}

impl MissingBoundaryCounts {
    fn add(&mut self, boundary: StageBoundary) {
        let count = match boundary {
            StageBoundary::OsEventTime => &mut self.os_event_time,
            StageBoundary::Receipt => &mut self.receipt,
            StageBoundary::Dequeue => &mut self.dequeue,
            StageBoundary::ProduceStart => &mut self.produce_start,
            StageBoundary::StepStart => &mut self.step_start,
            StageBoundary::Published => &mut self.published,
            StageBoundary::TakeLatest => &mut self.take_latest,
            StageBoundary::Acquired => &mut self.acquired,
            StageBoundary::PresentCalled => &mut self.present_called,
            StageBoundary::Glass => &mut self.glass,
        };
        *count += 1;
    }

    /// Every frame counted here.
    pub const fn total(&self) -> u64 {
        self.os_event_time
            + self.receipt
            + self.dequeue
            + self.produce_start
            + self.step_start
            + self.published
            + self.take_latest
            + self.acquired
            + self.present_called
            + self.glass
    }
}

/// Why the newest input of an input frame had no OS event time the
/// framework used, per cause.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoOsEventTimeCounts {
    /// Injected by the driver.
    pub injected: u64,
    /// No OS event of a type that can back the input.
    pub unmatched: u64,
    /// Clamped to the receipt: at most 1 ms after it.
    pub future_skew: u64,
    /// Rejected: more than 1 ms after the receipt (those frames are under
    /// `missing.os_event_time`).
    pub rejected: u64,
    /// Older than the host's age bound: the age is kept in the frame's
    /// `event_to_receipt`.
    pub stale: u64,
}

impl NoOsEventTimeCounts {
    const fn add(&mut self, cause: OsTimeCause) {
        match cause {
            OsTimeCause::Os => {}
            OsTimeCause::Injected => self.injected += 1,
            OsTimeCause::Unmatched => self.unmatched += 1,
            OsTimeCause::FutureSkew => self.future_skew += 1,
            OsTimeCause::Rejected => self.rejected += 1,
            OsTimeCause::Stale => self.stale += 1,
        }
    }
}

/// Input-carrying frames that never reached the glass, by outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotPresentedInputCounts {
    /// The acquire failed transiently.
    pub skipped_transient: u64,
    /// The window was occluded.
    pub skipped_occluded: u64,
    /// Its damage was empty: nothing on screen changed.
    pub skipped_empty_damage: u64,
    /// Replaced in the mailbox: a later frame carries its input.
    pub replaced: u64,
}

/// Frames whose input a later frame folded in when it displaced them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FoldedFrameCounts {
    /// Folded into a frame that answered input of its own.
    pub into_own_input: u64,
    /// Folded into a frame with no input of its own, which then carries
    /// theirs (`carried_input`).
    pub into_carried_input: u64,
}

/// Presented frames that answered no input of their own: their newest input
/// came from a frame they displaced.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CarriedInputSection {
    /// Such frames.
    pub frames: u64,
    /// The carried input's event to the glass, over those with an exact
    /// glass time.
    pub total_ns: Metric<Distribution>,
}

/// The newest input's event to the glass, named for where it starts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputTotal {
    /// From the OS event: some input of the interval had an OS time.
    EventToGlass(Metric<Distribution>),
    /// From the driver's injection: every input was injected, so the OS's
    /// share is in no stage.
    InjectionToGlass(Metric<Distribution>),
}

impl InputTotal {
    /// The distribution, whatever it starts at.
    pub const fn metric(&self) -> &Metric<Distribution> {
        match self {
            Self::EventToGlass(metric) | Self::InjectionToGlass(metric) => metric,
        }
    }
}

/// The complete frames at or above one percentile of the total.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailSet {
    /// The total at that percentile.
    pub at_or_above_ns: u64,
    /// How many frames the set holds.
    pub frames: u64,
    /// Each stage's mean over the set, truncated.
    pub mean_ns: PerStage<u64>,
    /// In how many of the set's frames each stage is the largest (a tie
    /// counts for the earlier stage).
    pub largest_in: PerStage<u64>,
}

impl TailSet {
    fn of(splits: &[StageSplit], at_or_above_ns: u64) -> Self {
        let set: Vec<&StageSplit> = splits
            .iter()
            .filter(|split| split.total_ns >= at_or_above_ns)
            .collect();
        let frames = set.len() as u64;
        let mut sums = PerStage::<u64>::default();
        let mut largest_in = PerStage::<u64>::default();
        for split in &set {
            let mut largest = InputStage::EventToReceipt;
            for stage in INPUT_STAGES {
                let value = *split.stages_ns.get(stage);
                *sums.get_mut(stage) += value;
                if value > *split.stages_ns.get(largest) {
                    largest = stage;
                }
            }
            *largest_in.get_mut(largest) += 1;
        }
        let mut mean_ns = PerStage::<u64>::default();
        for stage in INPUT_STAGES {
            *mean_ns.get_mut(stage) = sums.get(stage).checked_div(frames).unwrap_or(0);
        }
        Self {
            at_or_above_ns,
            frames,
            mean_ns,
            largest_in,
        }
    }
}

/// Which stages hold the tail: the frames at or above the total's 95th and
/// 99th percentiles. At 120 Hz for 10 s the 99th-percentile set is about a
/// dozen frames; `frames` says how many it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageTail {
    /// At or above the total's 95th percentile.
    pub p95: TailSet,
    /// At or above the total's 99th percentile.
    pub p99: TailSet,
}

/// The stage distributions of the complete frames of one frame group.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupStages {
    /// The group's complete frames: the population of its distributions.
    pub complete_frames: u64,
    /// Each stage's distribution; `event_to_receipt` is not captured when
    /// every complete frame of the run was injected.
    pub stages_ns: PerStage<Metric<Distribution>>,
    /// The newest input's event, or injection, to the glass.
    pub total_ns: Metric<Distribution>,
}

/// The stages split by the group of the frame's class
/// (`kui_frame::timings::FrameClass::group`): a frame that only repainted,
/// one that reconciled or laid out, and one that redrew the whole frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagesByGroup {
    /// Paint-only frames.
    pub paint_only: GroupStages,
    /// Frames that reconciled, changed the tree or laid out.
    pub reconciled: GroupStages,
    /// Frames that did neither but redrew the whole frame.
    pub full_damage: GroupStages,
}

impl StagesByGroup {
    fn groups(&self) -> [(&'static str, &GroupStages); 3] {
        [
            ("paint_only", &self.paint_only),
            ("reconciled", &self.reconciled),
            ("full_damage", &self.full_damage),
        ]
    }
}

/// Each stage's distribution and the total's over `splits`.
fn distributions(
    splits: &[&StageSplit],
    injected_only: bool,
    reason: NotCapturedReason,
) -> (PerStage<Metric<Distribution>>, Metric<Distribution>) {
    let metric = |values: &[u64]| Metric::from_option(Distribution::from_samples(values), reason);
    let mut stages = PerStage::from_array(std::array::from_fn(|_| Metric::NotCaptured(reason)));
    for stage in INPUT_STAGES {
        let values: Vec<u64> = splits
            .iter()
            .map(|split| *split.stages_ns.get(stage))
            .collect();
        *stages.get_mut(stage) = metric(&values);
    }
    if injected_only {
        stages.event_to_receipt = Metric::NotCaptured(NotCapturedReason::InjectedInput);
    }
    let totals: Vec<u64> = splits.iter().map(|split| split.total_ns).collect();
    (stages, metric(&totals))
}

/// Each distribution of `stages` and `total` covers `complete` frames; an
/// injected run's `event_to_receipt` is not captured.
fn validate_distributions(
    document: &'static str,
    stages: &PerStage<Metric<Distribution>>,
    total: &Metric<Distribution>,
    complete: u64,
    injected_only: bool,
) -> anyhow::Result<()> {
    let mut fields: Vec<(&str, &Metric<Distribution>)> = INPUT_STAGES
        .into_iter()
        .map(|stage| (stage.name(), stages.get(stage)))
        .collect();
    fields.push(("total", total));
    for (field, metric) in fields {
        if field == InputStage::EventToReceipt.name() && injected_only {
            anyhow::ensure!(
                *metric == Metric::NotCaptured(NotCapturedReason::InjectedInput),
                "{document}: an injected run measured input_stages.event_to_receipt"
            );
            continue;
        }
        let samples = (complete > 0).then_some(complete);
        metric.validate_distribution(document, field, samples)?;
        anyhow::ensure!(
            metric.is_measured() == (complete > 0),
            "{document}: input_stages.{field} is measured only over complete frames"
        );
    }
    Ok(())
}

/// The stage breakdown of a run's input-answering frames.
///
/// Every distribution is over the same `complete_frames` frames, so a
/// frame's stages sum to its total; the percentiles of the stages do not
/// sum to the total's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputStageSection {
    /// Presented frames that carried input, their own or folded in from
    /// frames they displaced.
    pub input_frames: u64,
    /// Frames with every boundary stamped, in order: the population of every
    /// distribution below.
    pub complete_frames: u64,
    /// Input frames whose newest input had no OS time the framework used,
    /// by cause, over the frames that answered input of their own.
    pub no_os_event_time: NoOsEventTimeCounts,
    /// Complete frames whose input came in after its dequeuing iteration's
    /// clock read: `receipt_to_dequeue` clamped to 0.
    pub received_after_loop_read: u64,
    /// Complete frames acquired for before their take (taken in place of
    /// the frame the drawing thread woke for): `drawable_wait` clamped to 0.
    pub acquired_before_take: u64,
    /// Each stage's distribution. `event_to_receipt` is not captured when
    /// every complete frame's input was injected.
    pub stages_ns: PerStage<Metric<Distribution>>,
    /// The newest input's event, or injection, to the glass.
    pub total: InputTotal,
    /// The same stages and total, split by the frame's group.
    pub by_group: StagesByGroup,
    /// The oldest input's event time to the glass. Its start is the time
    /// the framework measures from, so a stale oldest stamp starts at its
    /// receipt.
    pub oldest_event_to_glass_ns: Metric<Distribution>,
    /// Which stages hold the tail; not captured with no complete frame.
    pub tail: Metric<StageTail>,
    /// Input frames left out for a missing boundary.
    pub missing: MissingBoundaryCounts,
    /// Input frames left out for a boundary out of order.
    pub out_of_order: PerStage<u64>,
    /// Input frames that answered no input of their own.
    pub carried_input: CarriedInputSection,
    /// Frames whose input a later frame folded in.
    pub folded_frames: FoldedFrameCounts,
    /// Input-carrying frames that were not presented.
    pub not_presented: NotPresentedInputCounts,
}

impl InputStageSection {
    /// The breakdown of `records` (any order).
    pub fn from_records(records: &[FrameTimings]) -> Self {
        let mut splits = Vec::new();
        let mut carried_totals = Vec::new();
        let mut section = Self::empty();
        for record in records {
            section.count_record(record);
            let Some(split) = split_frame(record) else {
                continue;
            };
            section.input_frames += 1;
            if !record.input_newest_carried {
                section
                    .no_os_event_time
                    .add(OsTimeCause::from(record.input_newest_os));
            }
            match split {
                FrameSplit::Complete(split) => {
                    section.complete_frames += 1;
                    section.received_after_loop_read += u64::from(split.received_after_loop_read);
                    section.acquired_before_take += u64::from(split.acquired_before_take);
                    splits.push(split);
                }
                FrameSplit::Carried(total) => {
                    section.carried_input.frames += 1;
                    carried_totals.extend(total);
                }
                FrameSplit::Missing(boundary) => section.missing.add(boundary),
                FrameSplit::OutOfOrder(stage) => *section.out_of_order.get_mut(stage) += 1,
            }
        }
        let reason = if section.input_frames == 0 {
            NotCapturedReason::NoInputConsumed
        } else {
            NotCapturedReason::StageNotStamped
        };
        let metric =
            |values: &[u64]| Metric::from_option(Distribution::from_samples(values), reason);
        let injected_only = !splits.is_empty()
            && splits
                .iter()
                .all(|split| split.os_time == OsTimeCause::Injected);
        let all: Vec<&StageSplit> = splits.iter().collect();
        let (stages, total) = distributions(&all, injected_only, reason);
        section.stages_ns = stages;
        section.total = if injected_only {
            InputTotal::InjectionToGlass(total)
        } else {
            InputTotal::EventToGlass(total)
        };
        let group = |group: FrameGroup| {
            let members: Vec<&StageSplit> =
                splits.iter().filter(|split| split.group == group).collect();
            // A group no frame fell into is empty, not unstamped.
            let reason = if members.is_empty() && section.input_frames > 0 {
                NotCapturedReason::NoFramesRecorded
            } else {
                reason
            };
            let (stages_ns, total_ns) = distributions(&members, injected_only, reason);
            GroupStages {
                complete_frames: members.len() as u64,
                stages_ns,
                total_ns,
            }
        };
        section.by_group = StagesByGroup {
            paint_only: group(FrameGroup::PaintOnly),
            reconciled: group(FrameGroup::Reconciled),
            full_damage: group(FrameGroup::FullDamage),
        };
        let oldest: Vec<u64> = splits.iter().map(|split| split.oldest_total_ns).collect();
        section.oldest_event_to_glass_ns = metric(&oldest);
        section.tail = match section.total.metric() {
            Metric::Measured(total) => Metric::Measured(StageTail {
                p95: TailSet::of(&splits, total.p95),
                p99: TailSet::of(&splits, total.p99),
            }),
            Metric::NotCaptured(reason) => Metric::NotCaptured(*reason),
        };
        section.carried_input.total_ns = Metric::from_option(
            Distribution::from_samples(&carried_totals),
            if section.carried_input.frames == 0 {
                NotCapturedReason::NoInputConsumed
            } else {
                NotCapturedReason::StageNotStamped
            },
        );
        section
    }

    /// Count what every record says of folds and unpresented input.
    fn count_record(&mut self, record: &FrameTimings) {
        if record.input_count == 0 {
            return;
        }
        match record.outcome {
            FrameOutcome::SkippedTransient => self.not_presented.skipped_transient += 1,
            FrameOutcome::SkippedOccluded => self.not_presented.skipped_occluded += 1,
            FrameOutcome::SkippedEmptyDamage => self.not_presented.skipped_empty_damage += 1,
            FrameOutcome::Overwritten => {
                // Its survivor counts it among its folded frames.
                self.not_presented.replaced += 1;
                return;
            }
            FrameOutcome::Submitted | FrameOutcome::Pending => {}
        }
        let folded = u64::from(record.input_folded_frames);
        if record.input_newest_carried {
            self.folded_frames.into_carried_input += folded;
        } else {
            self.folded_frames.into_own_input += folded;
        }
    }

    fn empty() -> Self {
        let none = || Metric::NotCaptured(NotCapturedReason::NoInputConsumed);
        let empty_group = || GroupStages {
            complete_frames: 0,
            stages_ns: PerStage::from_array(std::array::from_fn(|_| none())),
            total_ns: none(),
        };
        Self {
            input_frames: 0,
            complete_frames: 0,
            no_os_event_time: NoOsEventTimeCounts::default(),
            received_after_loop_read: 0,
            acquired_before_take: 0,
            stages_ns: PerStage::from_array(std::array::from_fn(|_| none())),
            total: InputTotal::EventToGlass(none()),
            by_group: StagesByGroup {
                paint_only: empty_group(),
                reconciled: empty_group(),
                full_damage: empty_group(),
            },
            oldest_event_to_glass_ns: none(),
            tail: Metric::NotCaptured(NotCapturedReason::NoInputConsumed),
            missing: MissingBoundaryCounts::default(),
            out_of_order: PerStage::default(),
            carried_input: CarriedInputSection {
                frames: 0,
                total_ns: none(),
            },
            folded_frames: FoldedFrameCounts::default(),
            not_presented: NotPresentedInputCounts::default(),
        }
    }

    /// The counts add up, and every distribution covers the complete frames.
    pub fn validate(&self, document: &'static str) -> anyhow::Result<()> {
        let left_out = self.missing.total() + self.out_of_order.total() + self.carried_input.frames;
        anyhow::ensure!(
            self.complete_frames + left_out == self.input_frames,
            "{document}: input_stages counts {} complete and {left_out} left out of {} input frames",
            self.complete_frames,
            self.input_frames
        );
        anyhow::ensure!(
            self.received_after_loop_read <= self.complete_frames
                && self.acquired_before_take <= self.complete_frames,
            "{document}: input_stages clamps more frames than it completed"
        );
        anyhow::ensure!(
            self.no_os_event_time.rejected == self.missing.os_event_time,
            "{document}: input_stages rejected {} OS times but left out {} frames for them",
            self.no_os_event_time.rejected,
            self.missing.os_event_time
        );
        let injected_only = matches!(self.total, InputTotal::InjectionToGlass(_));
        validate_distributions(
            document,
            &self.stages_ns,
            self.total.metric(),
            self.complete_frames,
            injected_only,
        )?;
        self.oldest_event_to_glass_ns.validate_distribution(
            document,
            "oldest_event_to_glass_ns",
            (self.complete_frames > 0).then_some(self.complete_frames),
        )?;
        anyhow::ensure!(
            self.oldest_event_to_glass_ns.is_measured() == (self.complete_frames > 0),
            "{document}: input_stages.oldest_event_to_glass_ns is measured only over complete \
             frames"
        );
        let mut grouped = 0;
        for (name, group) in self.by_group.groups() {
            validate_distributions(
                document,
                &group.stages_ns,
                &group.total_ns,
                group.complete_frames,
                injected_only,
            )
            .map_err(|error| error.context(format!("input_stages.by_group.{name}")))?;
            grouped += group.complete_frames;
        }
        anyhow::ensure!(
            grouped == self.complete_frames,
            "{document}: input_stages.by_group holds {grouped} of {} complete frames",
            self.complete_frames
        );
        if let Metric::Measured(tail) = &self.tail {
            for (name, set) in [("p95", &tail.p95), ("p99", &tail.p99)] {
                anyhow::ensure!(
                    set.frames >= 1 && set.frames <= self.complete_frames,
                    "{document}: input_stages.tail.{name} holds {} of {} complete frames",
                    set.frames,
                    self.complete_frames
                );
                anyhow::ensure!(
                    set.largest_in.total() == set.frames,
                    "{document}: input_stages.tail.{name} names a largest stage for {} of {} frames",
                    set.largest_in.total(),
                    set.frames
                );
            }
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

    /// The boundaries of a frame, in microseconds after a base.
    #[derive(Clone, Copy, Debug)]
    struct Times {
        event: u64,
        received: u64,
        dequeued: u64,
        loop_top: u64,
        step_start: u64,
        published: u64,
        taken: u64,
        acquired: u64,
        present_called: u64,
        glass: u64,
    }

    const TYPICAL: Times = Times {
        event: 0,
        received: 300,
        dequeued: 500,
        loop_top: 900,
        step_start: 1_000,
        published: 2_500,
        taken: 2_600,
        acquired: 3_000,
        present_called: 4_000,
        glass: 12_000,
    };

    /// A presented frame answering one input of its own.
    fn input_frame(frame_id: u64, times: Times) -> FrameTimings {
        let mut record = FrameTimings::new(frame_id);
        record.outcome = FrameOutcome::Submitted;
        record.input_count = 1;
        record.input_newest_os = OsEventTime::Os;
        record.input_newest_ns = at_us(times.event);
        record.input_oldest_ns = record.input_newest_ns;
        record.input_newest_received_ns = at_us(times.received);
        record.input_newest_dequeued_ns = at_us(times.dequeued);
        record.stamps_ns[FrameStage::ProduceStart.index()] = at_us(times.loop_top);
        record.step_start_ns = at_us(times.step_start);
        record.stamps_ns[FrameStage::Published.index()] = at_us(times.published);
        record.stamps_ns[FrameStage::Dequeued.index()] = at_us(times.published + 5);
        record.stamps_ns[FrameStage::TakeLatest.index()] = at_us(times.taken);
        record.stamps_ns[FrameStage::Acquired.index()] = at_us(times.acquired);
        record.stamps_ns[FrameStage::PresentCalled.index()] = at_us(times.present_called);
        record.set_presented_lower_bound();
        record.apply_drawable_reading(DrawableReading::Presented(at_us(times.glass)));
        record
    }

    fn complete(record: &FrameTimings) -> StageSplit {
        match split_frame(record) {
            Some(FrameSplit::Complete(split)) => split,
            other => panic!("a complete frame: {other:?}"),
        }
    }

    #[test]
    fn a_frame_splits_at_its_boundaries() {
        let split = complete(&input_frame(1, TYPICAL));
        assert_eq!(
            split.stages_ns,
            PerStage::from_array([
                300_000, 200_000, 400_000, 100_000, 1_500_000, 100_000, 400_000, 1_000_000,
                8_000_000
            ])
        );
        assert_eq!(split.total_ns, 12_000_000);
        assert_eq!(split.os_time, OsTimeCause::Os);
        assert!(!split.received_after_loop_read && !split.acquired_before_take);
    }

    /// An input dequeued by the producing iteration waits for no frame:
    /// its dequeue is that iteration's loop top.
    #[test]
    fn input_dequeued_by_the_producing_iteration_waits_for_no_frame() {
        let split = complete(&input_frame(
            1,
            Times {
                dequeued: 900,
                ..TYPICAL
            },
        ));
        assert_eq!(split.stages_ns.receipt_to_dequeue, 600_000);
        assert_eq!(split.stages_ns.wait_for_frame, 0);
        assert_eq!(split.stages_ns.event_dispatch, 100_000);
    }

    /// An input that came in while its iteration drained the channel, after
    /// the iteration's clock read: its dequeue is clamped to its receipt,
    /// and its dispatch runs from the receipt.
    #[test]
    fn input_received_after_its_loop_read_is_clamped_and_counted() {
        let record = input_frame(
            1,
            Times {
                received: 950,
                dequeued: 900,
                ..TYPICAL
            },
        );
        let split = complete(&record);
        assert!(split.received_after_loop_read);
        assert_eq!(split.stages_ns.receipt_to_dequeue, 0);
        assert_eq!(split.stages_ns.wait_for_frame, 0);
        assert_eq!(split.stages_ns.event_dispatch, 50_000, "from the receipt");
        assert_eq!(split.stages_ns.total(), split.total_ns);
        let section = InputStageSection::from_records(&[record]);
        assert_eq!(section.received_after_loop_read, 1);
        assert_eq!(section.complete_frames, 1, "kept, never out of order");
    }

    /// A frame taken in place of the one the drawing thread woke for was
    /// acquired for before its take: no drawable wait of its own.
    #[test]
    fn a_frame_acquired_for_before_its_take_waits_for_no_drawable() {
        let record = input_frame(
            1,
            Times {
                acquired: 2_550,
                ..TYPICAL
            },
        );
        let split = complete(&record);
        assert!(split.acquired_before_take);
        assert_eq!(split.stages_ns.drawable_wait, 0);
        assert_eq!(split.stages_ns.drawing_work, 1_400_000);
        assert_eq!(split.stages_ns.total(), split.total_ns);
    }

    #[test]
    fn a_frame_without_an_acquire_or_a_step_start_is_missing_it() {
        let mut record = input_frame(1, TYPICAL);
        record.stamps_ns[FrameStage::Acquired.index()] = 0;
        assert_eq!(
            split_frame(&record),
            Some(FrameSplit::Missing(StageBoundary::Acquired))
        );
        let mut record = input_frame(2, TYPICAL);
        record.step_start_ns = 0;
        assert_eq!(
            split_frame(&record),
            Some(FrameSplit::Missing(StageBoundary::StepStart))
        );
    }

    /// The property the breakdown rests on: for every frame, the stages sum
    /// to the total, whatever the boundaries, both clamps included.
    #[test]
    fn the_stages_of_every_frame_sum_to_its_total() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = |limit: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % limit
        };
        let (mut complete, mut clamped_receipt, mut clamped_acquire) = (0, 0, 0);
        for frame_id in 0..10_000 {
            let mut us = [0_u64; 10];
            for index in 1..10 {
                // Mostly in order, sometimes a boundary before its neighbour.
                let step = next(3_000);
                us[index] = if next(30) == 0 {
                    us[index - 1].saturating_sub(step)
                } else {
                    us[index - 1] + step
                };
            }
            let times = Times {
                event: us[0],
                received: us[1],
                dequeued: us[2],
                loop_top: us[3],
                step_start: us[4],
                published: us[5],
                taken: us[6],
                acquired: us[7],
                present_called: us[8],
                glass: us[9],
            };
            let record = input_frame(frame_id, times);
            if let Some(FrameSplit::Complete(split)) = split_frame(&record) {
                complete += 1;
                clamped_receipt += u64::from(split.received_after_loop_read);
                clamped_acquire += u64::from(split.acquired_before_take);
                assert_eq!(
                    split.stages_ns.total(),
                    split.total_ns,
                    "frame {frame_id}: {times:?}"
                );
                assert_eq!(
                    split.total_ns,
                    record.presented_ns - record.input_newest_ns,
                    "the total is the event to the glass"
                );
            }
        }
        assert!(complete > 5_000, "most frames complete: {complete}");
        assert!(
            clamped_receipt > 0 && clamped_acquire > 0,
            "both clamps ran: {clamped_receipt} receipts, {clamped_acquire} acquires"
        );
    }

    #[test]
    fn a_frame_without_an_exact_presented_time_is_counted_apart() {
        let mut record = input_frame(1, TYPICAL);
        record.apply_drawable_reading(DrawableReading::Missing);
        assert_eq!(
            split_frame(&record),
            Some(FrameSplit::Missing(StageBoundary::Glass))
        );
        let mut lower_bound = input_frame(2, TYPICAL);
        lower_bound.presented_source = PresentedSource::PresentCallLowerBound;
        assert_eq!(
            split_frame(&lower_bound),
            Some(FrameSplit::Missing(StageBoundary::Glass)),
            "a lower bound is never taken for the glass"
        );
        let mut no_receipt = input_frame(3, TYPICAL);
        no_receipt.input_newest_received_ns = 0;
        assert_eq!(
            split_frame(&no_receipt),
            Some(FrameSplit::Missing(StageBoundary::Receipt))
        );
    }

    #[test]
    fn a_boundary_out_of_order_names_its_stage() {
        // Taken before it was published: not a frame this split can read.
        let record = input_frame(
            1,
            Times {
                taken: 2_400,
                ..TYPICAL
            },
        );
        assert_eq!(
            split_frame(&record),
            Some(FrameSplit::OutOfOrder(InputStage::Handoff))
        );
    }

    #[test]
    fn frames_without_input_or_present_are_not_input_frames() {
        let mut idle = input_frame(1, TYPICAL);
        idle.input_count = 0;
        assert_eq!(split_frame(&idle), None);
        let mut replaced = input_frame(2, TYPICAL);
        replaced.outcome = FrameOutcome::Overwritten;
        assert_eq!(
            split_frame(&replaced),
            None,
            "its survivor carries the input"
        );
    }

    /// A stale OS stamp keeps its age, so a main thread that held the event
    /// shows in `event_to_receipt`; a far-future one is no event time.
    #[test]
    fn a_stale_os_time_keeps_its_age_and_a_far_future_one_is_left_out() {
        let mut stale = input_frame(1, TYPICAL);
        stale.input_newest_os = OsEventTime::Stale;
        stale.input_newest_ns = stale.input_newest_received_ns;
        stale.input_newest_os_ns = at_us(0) - 400_000_000;
        let split = complete(&stale);
        assert_eq!(split.os_time, OsTimeCause::Stale);
        assert_eq!(split.stages_ns.event_to_receipt, 400_300_000);
        assert_eq!(split.stages_ns.total(), split.total_ns);
        let mut rejected = input_frame(2, TYPICAL);
        rejected.input_newest_os = OsEventTime::Rejected;
        assert_eq!(
            split_frame(&rejected),
            Some(FrameSplit::Missing(StageBoundary::OsEventTime))
        );
        let mut skewed = input_frame(3, TYPICAL);
        skewed.input_newest_os = OsEventTime::FutureSkew;
        skewed.input_newest_ns = skewed.input_newest_received_ns;
        assert_eq!(complete(&skewed).stages_ns.event_to_receipt, 0);
        let section = InputStageSection::from_records(&[stale, rejected, skewed]);
        assert_eq!(
            section.no_os_event_time,
            NoOsEventTimeCounts {
                stale: 1,
                rejected: 1,
                future_skew: 1,
                ..NoOsEventTimeCounts::default()
            }
        );
        assert_eq!(section.missing.os_event_time, 1);
        section.validate("test").expect("consistent");
    }

    /// Injected input carries no OS event: the OS's share is not captured,
    /// and the total starts at the injection.
    #[test]
    fn an_injected_run_does_not_claim_the_os_share() {
        let mut records = vec![input_frame(1, TYPICAL), input_frame(2, TYPICAL)];
        for record in &mut records {
            record.input_newest_os = OsEventTime::Injected;
            record.input_newest_received_ns = record.input_newest_ns;
        }
        let injected = InputStageSection::from_records(&records);
        assert_eq!(
            injected.stages_ns.event_to_receipt,
            Metric::NotCaptured(NotCapturedReason::InjectedInput)
        );
        assert!(matches!(injected.total, InputTotal::InjectionToGlass(_)));
        assert_eq!(injected.no_os_event_time.injected, 2);
        injected.validate("test").expect("consistent");
        let json = serde_json::to_value(&injected).expect("serialize");
        assert!(json["total"]["injection_to_glass"]["measured"].is_object());

        records.push(input_frame(3, TYPICAL));
        let real = InputStageSection::from_records(&records);
        assert!(real.stages_ns.event_to_receipt.is_measured());
        assert!(matches!(real.total, InputTotal::EventToGlass(_)));
        real.validate("test").expect("consistent");
    }

    /// A frame that only carries a displaced frame's input is reported apart
    /// with its total; folds and unpresented input are counted.
    #[test]
    fn carried_input_folds_and_unpresented_input_are_counted() {
        let mut carried = input_frame(1, TYPICAL);
        carried.input_newest_carried = true;
        carried.input_folded_frames = 2;
        let mut own = input_frame(2, TYPICAL);
        own.input_folded_frames = 1;
        let mut replaced = input_frame(3, TYPICAL);
        replaced.outcome = FrameOutcome::Overwritten;
        let mut empty = input_frame(4, TYPICAL);
        empty.outcome = FrameOutcome::SkippedEmptyDamage;
        let section = InputStageSection::from_records(&[carried, own, replaced, empty]);
        assert_eq!(section.input_frames, 2);
        assert_eq!(section.complete_frames, 1);
        assert_eq!(section.carried_input.frames, 1);
        let Metric::Measured(total) = &section.carried_input.total_ns else {
            panic!("an exact glass time");
        };
        assert_eq!(total.max, 12_000_000);
        assert_eq!(
            section.folded_frames,
            FoldedFrameCounts {
                into_own_input: 1,
                into_carried_input: 2,
            }
        );
        assert_eq!(
            section.not_presented,
            NotPresentedInputCounts {
                skipped_empty_damage: 1,
                replaced: 1,
                ..NotPresentedInputCounts::default()
            }
        );
        assert_eq!(
            section.no_os_event_time,
            NoOsEventTimeCounts::default(),
            "a carried frame's cause is its survivor's, not counted twice"
        );
        section.validate("test").expect("consistent");
    }

    /// The stages are split by the frame's group, from the class its step
    /// recorded; the groups hold every complete frame between them.
    #[test]
    fn the_stages_split_by_the_frames_group() {
        use kui_frame::timings::FrameClass;

        let mut reconciled = input_frame(1, TYPICAL);
        reconciled.class = FrameClass::PAINT.with(FrameClass::RECONCILED);
        let mut full = input_frame(
            2,
            Times {
                present_called: 6_000,
                glass: 14_000,
                ..TYPICAL
            },
        );
        full.class = FrameClass::PAINT.with(FrameClass::FULL_DAMAGE);
        let paint = input_frame(3, TYPICAL);
        let records = [reconciled, full, paint];
        let section = InputStageSection::from_records(&records);
        let groups = &section.by_group;
        assert_eq!(
            (
                groups.paint_only.complete_frames,
                groups.reconciled.complete_frames,
                groups.full_damage.complete_frames
            ),
            (1, 1, 1)
        );
        let full_drawing = groups
            .full_damage
            .stages_ns
            .drawing_work
            .measured()
            .expect("one full-damage frame");
        assert_eq!(full_drawing.p50, 3_000_000);
        let paint_drawing = groups
            .paint_only
            .stages_ns
            .drawing_work
            .measured()
            .expect("one paint-only frame");
        assert_eq!(paint_drawing.p50, 1_000_000);
        section.validate("test").expect("consistent");
        // Each group stays consistent on its own, but one frame is in none.
        let mut lost = section.clone();
        let injected = matches!(section.total, InputTotal::InjectionToGlass(_));
        let (stages_ns, total_ns) =
            distributions(&[], injected, NotCapturedReason::NoFramesRecorded);
        lost.by_group.reconciled = GroupStages {
            complete_frames: 0,
            stages_ns,
            total_ns,
        };
        let error = lost.validate("test").unwrap_err();
        assert!(error.to_string().contains("holds 2 of 3"), "{error:#}");
        // A group no frame fell into says so.
        let paint = InputStageSection::from_records(&records[2..]);
        assert_eq!(
            paint.by_group.full_damage.total_ns,
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
    }

    /// The oldest input's total runs from its own event time.
    #[test]
    fn the_oldest_input_has_its_own_total() {
        let mut record = input_frame(1, TYPICAL);
        record.input_oldest_ns = at_us(0) - 5_000_000;
        let split = complete(&record);
        assert_eq!(split.oldest_total_ns, 17_000_000);
        assert_eq!(split.total_ns, 12_000_000);
    }

    /// The tail sets say how many frames they hold and which stage is the
    /// largest in each.
    #[test]
    fn the_tail_names_the_stage_that_holds_it() {
        // Two slow frames among a hundred, slow in their drawable wait: the
        // 99th percentile (index 98 of 100) is the first of them.
        let slow = Times {
            acquired: 20_600,
            present_called: 21_600,
            glass: 29_600,
            ..TYPICAL
        };
        let records: Vec<FrameTimings> = (0..100)
            .map(|id| input_frame(id, if id >= 98 { slow } else { TYPICAL }))
            .collect();
        let section = InputStageSection::from_records(&records);
        let Metric::Measured(tail) = &section.tail else {
            panic!("a tail over complete frames");
        };
        assert_eq!(tail.p99.frames, 2);
        assert_eq!(tail.p99.largest_in.drawable_wait, 2);
        assert_eq!(tail.p99.mean_ns.drawable_wait, 18_000_000);
        assert_eq!(tail.p95.frames, 100, "the typical frames tie at p95");
        assert_eq!(tail.p95.largest_in.present_to_glass, 98);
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
            section.total,
            InputTotal::EventToGlass(Metric::NotCaptured(NotCapturedReason::NoInputConsumed))
        );
        section
            .validate("test")
            .expect("an empty breakdown is valid");
    }

    #[test]
    fn inconsistent_counts_are_rejected() {
        let records = [input_frame(1, TYPICAL)];
        let mut section = InputStageSection::from_records(&records);
        section.input_frames += 1;
        assert!(section.validate("test").is_err());
    }
}
