//! Report section for the KUI v2 FrameTimings instrumentation.
//!
//! This crate cannot depend on `kui`, so these types mirror
//! `kui_frame::timings` and `kui::metrics` by name: `FrameStage` through
//! `FRAME_STAGE_NAMES`, and `FrameOutcome`, `PresentedSource`,
//! `LinkSlotCounters` and `GpuTimingStatus` field by field. `kui-perf-harness`
//! pinned the mirror with parity tests and exhaustive conversions until HC-2
//! deleted it; nothing pins it now.

use serde::{Deserialize, Serialize};

use crate::error::SchemaError;
use crate::metric::{Distribution, Metric, NotCapturedReason};

/// `kui_frame::timings::FrameStage::name()` of every stage, in pipeline order.
pub const FRAME_STAGE_NAMES: [&str; 13] = [
    "produce_start",
    "rebuilt",
    "laid_out",
    "a11y_done",
    "recorded",
    "published",
    "dequeued",
    "acquired",
    "take_latest",
    "damage_diffed",
    "encoded",
    "submitted",
    "present_called",
];

/// `(field, from stage, to stage)` of every `FrameSpans` field, in field order,
/// for a frame checked before its acquire (A9).
///
/// A frame replaced after the acquire pairs four of them as
/// [`REPLACED_FRAME_SPAN_STAGES`] does.
pub const FRAME_SPAN_STAGES: [(&str, &str, &str); 14] = [
    ("ui_ns", "produce_start", "published"),
    ("handoff_ns", "published", "dequeued"),
    ("render_cpu_ns", "dequeued", "present_called"),
    ("rebuild_ns", "produce_start", "rebuilt"),
    ("layout_ns", "rebuilt", "laid_out"),
    ("a11y_ns", "laid_out", "a11y_done"),
    ("record_ns", "a11y_done", "recorded"),
    ("publish_ns", "recorded", "published"),
    ("acquire_wait_ns", "damage_diffed", "acquired"),
    ("take_latest_ns", "dequeued", "take_latest"),
    ("damage_diff_ns", "take_latest", "damage_diffed"),
    ("encode_ns", "acquired", "encoded"),
    ("submit_ns", "encoded", "submitted"),
    ("present_call_ns", "submitted", "present_called"),
];

/// The four spans a frame replaced after its acquire (A9) pairs in V1's
/// order: its take and its damage diff follow the acquire. Every other
/// span pairs as in [`FRAME_SPAN_STAGES`].
pub const REPLACED_FRAME_SPAN_STAGES: [(&str, &str, &str); 4] = [
    ("acquire_wait_ns", "dequeued", "acquired"),
    ("take_latest_ns", "acquired", "take_latest"),
    ("damage_diff_ns", "take_latest", "damage_diffed"),
    ("encode_ns", "damage_diffed", "encoded"),
];

/// Committed records by terminal outcome (`kui_frame::timings::FrameOutcome`).
///
/// `FrameOutcome::Pending` has no count: records are never committed in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameOutcomeCounts {
    /// `Queue::present` returned.
    pub submitted: u64,
    /// The surface acquire failed transiently.
    pub skipped_transient: u64,
    /// The window was occluded.
    pub skipped_occluded: u64,
    /// Empty damage: neither rendered nor presented (V1-D14).
    pub skipped_empty_damage: u64,
    /// Displaced in the mailbox before the render thread dequeued it.
    pub overwritten: u64,
}

impl FrameOutcomeCounts {
    /// Records across every outcome, or `None` if the sum overflows `u64`.
    pub const fn total(&self) -> Option<u64> {
        let Some(skipped) = self.skipped_transient.checked_add(self.skipped_occluded) else {
            return None;
        };
        let Some(skipped) = skipped.checked_add(self.skipped_empty_damage) else {
            return None;
        };
        let Some(terminal) = self.submitted.checked_add(self.overwritten) else {
            return None;
        };
        terminal.checked_add(skipped)
    }
}

/// Per-span distributions; `FRAME_SPAN_STAGES` gives each field's stages.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameSpans {
    /// `produce_start` to `published`: UI produce cost.
    pub ui_ns: Metric<Distribution>,
    /// `published` to `dequeued`: mailbox handoff, until the render thread
    /// wakes. `dequeued` is the wake for the slot, so a frame taken in
    /// place of the one the thread woke for (`swapped_after_acquire`)
    /// contributes 0: the thread was already awake when it was published.
    pub handoff_ns: Metric<Distribution>,
    /// `dequeued` to `present_called`: render thread from its wake for the
    /// slot through the present call, acquire wait included. On a
    /// `swapped_after_acquire` frame that wake precedes the frame's publish.
    pub render_cpu_ns: Metric<Distribution>,
    /// `produce_start` to `rebuilt`.
    pub rebuild_ns: Metric<Distribution>,
    /// `rebuilt` to `laid_out`.
    pub layout_ns: Metric<Distribution>,
    /// `laid_out` to `a11y_done`.
    pub a11y_ns: Metric<Distribution>,
    /// `a11y_done` to `recorded`.
    pub record_ns: Metric<Distribution>,
    /// `recorded` to `published`.
    pub publish_ns: Metric<Distribution>,
    /// `damage_diffed` to `acquired`: the drawable wait, after the check (A9);
    /// a replaced frame's runs from `dequeued`.
    pub acquire_wait_ns: Metric<Distribution>,
    /// `dequeued` to `take_latest`: taking the newest publication, before the
    /// check; a replaced frame's runs from `acquired`.
    pub take_latest_ns: Metric<Distribution>,
    /// `take_latest` to `damage_diffed`: the check's damage diff.
    pub damage_diff_ns: Metric<Distribution>,
    /// `acquired` to `encoded`: prep, encoding and `CommandEncoder::finish`,
    /// inside which wgpu-core does the real encode; a replaced frame's runs
    /// from `damage_diffed`.
    pub encode_ns: Metric<Distribution>,
    /// `encoded` to `submitted`: `Queue::submit` alone.
    pub submit_ns: Metric<Distribution>,
    /// `submitted` to `present_called`: `Queue::present`.
    pub present_call_ns: Metric<Distribution>,
}

impl FrameSpans {
    /// Build from spans in `FRAME_SPAN_STAGES` order.
    pub fn from_array(spans: [Metric<Distribution>; 14]) -> Self {
        let [
            ui_ns,
            handoff_ns,
            render_cpu_ns,
            rebuild_ns,
            layout_ns,
            a11y_ns,
            record_ns,
            publish_ns,
            acquire_wait_ns,
            take_latest_ns,
            damage_diff_ns,
            encode_ns,
            submit_ns,
            present_call_ns,
        ] = spans;
        Self {
            ui_ns,
            handoff_ns,
            render_cpu_ns,
            rebuild_ns,
            layout_ns,
            a11y_ns,
            record_ns,
            publish_ns,
            acquire_wait_ns,
            take_latest_ns,
            damage_diff_ns,
            encode_ns,
            submit_ns,
            present_call_ns,
        }
    }

    /// The spans in `FRAME_SPAN_STAGES` order.
    pub const fn in_order(&self) -> [&Metric<Distribution>; 14] {
        [
            &self.ui_ns,
            &self.handoff_ns,
            &self.render_cpu_ns,
            &self.rebuild_ns,
            &self.layout_ns,
            &self.a11y_ns,
            &self.record_ns,
            &self.publish_ns,
            &self.acquire_wait_ns,
            &self.take_latest_ns,
            &self.damage_diff_ns,
            &self.encode_ns,
            &self.submit_ns,
            &self.present_call_ns,
        ]
    }
}

/// Submitted frames by presented-time source (`kui_frame::timings::PresentedSource`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentedSourceCounts {
    /// No presented time.
    pub none: u64,
    /// The `Queue::present` return, a labelled lower bound.
    pub present_call_lower_bound: u64,
    /// Exact `MTLDrawable.presentedTime`.
    pub drawable_presented_time: u64,
    /// The drawable reported no presented time; the frame keeps the lower
    /// bound. Absent from documents written before the reading existed.
    #[serde(default)]
    pub drawable_missing: u64,
}

impl PresentedSourceCounts {
    /// Frames across every source, or `None` if the sum overflows `u64`.
    pub const fn total(&self) -> Option<u64> {
        let Some(presented) = self
            .present_call_lower_bound
            .checked_add(self.drawable_presented_time)
        else {
            return None;
        };
        let Some(presented) = presented.checked_add(self.drawable_missing) else {
            return None;
        };
        presented.checked_add(self.none)
    }
}

/// Input latency of submitted frames that consumed input.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputLatencySection {
    /// Submitted frames that carried redraw-requesting input, their own or
    /// folded in from frames they displaced in the mailbox.
    pub frames_with_input: u64,
    /// Newest consumed input to the `Queue::present` return.
    pub to_present_call_newest_ns: Metric<Distribution>,
    /// Oldest consumed input to the `Queue::present` return.
    pub to_present_call_oldest_ns: Metric<Distribution>,
    /// Window-task dequeue of the newest input to the present return: the
    /// probe boundary removed in `11535e84`.
    pub dequeued_to_present_call_ns: Metric<Distribution>,
    /// Provenance of the presented times below.
    pub presented_source: PresentedSourceCounts,
    /// Newest consumed input to presented (a lower bound unless exact).
    pub to_presented_newest_ns: Metric<Distribution>,
    /// Oldest consumed input to presented.
    pub to_presented_oldest_ns: Metric<Distribution>,
}

/// `kui::metrics::LinkSlotCounters` over the capture interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkSlotSection {
    /// Producer-loop wakes.
    pub wakes: u64,
    /// Slots fully accounted.
    pub slots_closed: u64,
    /// Closed slots with a pending or produced frame.
    pub slots_demanded: u64,
    /// Closed slots in which a frame started production.
    pub slots_produced: u64,
    /// Closed slots with a frame that reached `Queue::present`.
    pub slots_presented: u64,
    /// Demanded slots with no presented frame: missed refreshes.
    pub slots_missed: u64,
    /// Demanded slots that needed no present: their demand was clean, or
    /// their frame's damage was empty (V1-D14).
    pub slots_clean_skipped: u64,
    /// Frames that started production.
    pub frames_produced: u64,
    /// Frames whose `Queue::present` returned.
    pub frames_presented: u64,
    /// Frames beyond the first produced in one slot.
    pub over_produced_frames: u64,
    /// Presents that arrived after their produce slot had closed.
    pub late_presents: u64,
}

/// `kui::metrics::GpuTimingStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuTimingState {
    /// The `gpu-timing` feature is not compiled in.
    NotCompiled,
    /// The device lacks `TIMESTAMP_QUERY`.
    Unsupported,
    /// wgpu-profiler failed to initialise.
    InitFailed,
    /// Main passes are timed.
    Active,
}

/// Main-pass GPU timing (`kui_frame::timings::GpuFrameTiming`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuTimingSection {
    /// Whether GPU timing was active.
    pub status: GpuTimingState,
    /// Frames with a valid GPU timing.
    pub frames_timed: u64,
    /// Frames whose GPU timing had a degenerate pass (timestamps missing or
    /// `end <= begin`).
    pub frames_degenerate: u64,
    /// Sum of valid pass durations per timed frame.
    pub busy_ns: Metric<Distribution>,
    /// First pass begin to last pass end per timed frame.
    pub span_ns: Metric<Distribution>,
}

/// One capture interval of a window's FrameTimings ring.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameTimingsSection {
    /// Records summarized.
    pub records: u64,
    /// Records the ring overwrote before the reader saw them; must be 0.
    pub records_dropped: u64,
    /// Records by outcome.
    pub outcomes: FrameOutcomeCounts,
    /// Records whose frame was taken in place of the publication the render
    /// thread woke for (`FrameTimings::swapped_after_acquire`).
    pub swapped_after_acquire: u64,
    /// Stage spans.
    pub spans: FrameSpans,
    /// Intervals between consecutive presented times; `max` is the longest hitch.
    pub present_interval_ns: Metric<Distribution>,
    /// Input latency.
    pub input: InputLatencySection,
    /// Link-slot counters: `slots_missed` counts missed refreshes.
    pub link_slots: LinkSlotSection,
    /// GPU timing.
    pub gpu: GpuTimingSection,
    /// Drawables' presented times against the refresh each frame aimed at.
    /// Not captured off a windowed macOS driver, when no frame had both a
    /// reading and a target, and in documents written before the field
    /// existed (an absent key, the one serde default in this section).
    #[serde(default = "presented_not_captured")]
    pub presented: Metric<PresentedTimeSection>,
}

const fn presented_not_captured() -> Metric<PresentedTimeSection> {
    Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
}

/// A population of signed values: like [`Distribution`], with its
/// smallest sample, for a quantity that can be negative.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedDistribution {
    /// Number of samples; at least 1 in a valid document.
    pub samples: u64,
    /// Smallest sample.
    pub min: i64,
    /// 50th percentile.
    pub p50: i64,
    /// 95th percentile.
    pub p95: i64,
    /// 99th percentile.
    pub p99: i64,
    /// Largest sample.
    pub max: i64,
    /// Integer mean, truncated toward zero.
    pub mean: i64,
}

impl SignedDistribution {
    /// Percentiles of `values` by [`Distribution::from_samples`]'s index
    /// rule, or `None` for an empty population.
    pub fn from_samples(values: &[i64]) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let n = sorted.len();
        let at = |q: f64| sorted[((q * (n as f64 - 1.0)).round() as usize).min(n - 1)];
        let sum: i128 = sorted.iter().map(|value| i128::from(*value)).sum();
        Some(Self {
            samples: n as u64,
            min: sorted[0],
            p50: at(0.50),
            p95: at(0.95),
            p99: at(0.99),
            max: sorted[n - 1],
            mean: i64::try_from(sum / n as i128).unwrap_or(i64::MAX),
        })
    }

    /// Check the population size and the ordering invariants.
    pub fn validate(&self, document: &'static str, field: &str) -> Result<(), SchemaError> {
        if self.samples == 0 {
            return Err(SchemaError::invalid(
                document,
                field,
                "empty population (samples = 0)",
            ));
        }
        if self.min > self.p50 || self.p50 > self.p95 || self.p95 > self.p99 || self.p99 > self.max
        {
            return Err(SchemaError::invalid(
                document,
                field,
                format!(
                    "percentiles out of order: min {} p50 {} p95 {} p99 {} max {}",
                    self.min, self.p50, self.p95, self.p99, self.max
                ),
            ));
        }
        if self.mean < self.min || self.mean > self.max {
            return Err(SchemaError::invalid(
                document,
                field,
                format!(
                    "mean {} outside min {} and max {}",
                    self.mean, self.min, self.max
                ),
            ));
        }
        Ok(())
    }
}

/// Frames that reached the glass `refreshes` refreshes after the one they
/// aimed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshCount {
    /// `round((presented - target) / T)`, T the display's native period,
    /// halves away from zero.
    pub refreshes: i64,
    /// Frames, at least 1.
    pub frames: u64,
}

/// Submitted frames whose drawable reported a presented time and whose
/// frame had a target refresh, V(k+1).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentedTimeSection {
    /// Presented time minus the target refresh, in ns: negative for a frame
    /// shown before the refresh it aimed at.
    pub after_target_ns: SignedDistribution,
    /// The same frames by refreshes after the target, ascending. Their
    /// most common value is the display depth the window read.
    pub refreshes_after_target: Vec<RefreshCount>,
}

impl FrameTimingsSection {
    /// Check populations and cross-field invariants.
    ///
    /// Link-slot counters are interval deltas of cumulative counters, so
    /// frames in flight at the interval edges may break per-field
    /// inequalities; they are recorded as observed and not checked here.
    pub fn validate(&self, document: &'static str) -> Result<(), SchemaError> {
        if self.records_dropped != 0 {
            return Err(SchemaError::invalid(
                document,
                "frame_timings.records_dropped",
                format!(
                    "the ring overwrote {} records before the reader saw them; poll it more often",
                    self.records_dropped
                ),
            ));
        }
        match self.outcomes.total() {
            None => {
                return Err(SchemaError::invalid(
                    document,
                    "frame_timings.outcomes",
                    "the outcome counts overflow u64",
                ));
            }
            Some(total) if total != self.records => {
                return Err(SchemaError::invalid(
                    document,
                    "frame_timings.outcomes",
                    format!("outcomes sum to {total} for {} records", self.records),
                ));
            }
            Some(_) => {}
        }
        if self.swapped_after_acquire > self.records {
            return Err(SchemaError::invalid(
                document,
                "frame_timings.swapped_after_acquire",
                format!(
                    "{} swapped frames for {} records",
                    self.swapped_after_acquire, self.records
                ),
            ));
        }
        for ((name, _, _), metric) in FRAME_SPAN_STAGES.iter().zip(self.spans.in_order()) {
            bounded_population(
                metric,
                document,
                &format!("frame_timings.spans.{name}"),
                self.records,
            )?;
        }
        bounded_population(
            &self.present_interval_ns,
            document,
            "frame_timings.present_interval_ns",
            self.outcomes.submitted,
        )?;
        self.validate_input(document)?;
        self.validate_gpu(document)?;
        self.validate_presented(document)
    }

    fn validate_presented(&self, document: &'static str) -> Result<(), SchemaError> {
        let Metric::Measured(presented) = &self.presented else {
            return Ok(());
        };
        let field = "frame_timings.presented.after_target_ns";
        presented.after_target_ns.validate(document, field)?;
        let readings = self.input.presented_source.drawable_presented_time;
        if presented.after_target_ns.samples > readings {
            return Err(SchemaError::invalid(
                document,
                field,
                format!(
                    "{} samples exceed the {readings} frames with a drawable's time",
                    presented.after_target_ns.samples
                ),
            ));
        }
        let field = "frame_timings.presented.refreshes_after_target";
        let mut frames: u64 = 0;
        let mut previous: Option<i64> = None;
        for count in &presented.refreshes_after_target {
            if previous.is_some_and(|previous| previous >= count.refreshes) {
                return Err(SchemaError::invalid(
                    document,
                    field,
                    "refreshes must be ascending and distinct",
                ));
            }
            if count.frames == 0 {
                return Err(SchemaError::invalid(
                    document,
                    field,
                    format!("{} refreshes with no frame", count.refreshes),
                ));
            }
            previous = Some(count.refreshes);
            frames = frames.checked_add(count.frames).ok_or_else(|| {
                SchemaError::invalid(document, field, "the frame counts overflow u64")
            })?;
        }
        if frames != presented.after_target_ns.samples {
            return Err(SchemaError::invalid(
                document,
                field,
                format!(
                    "{frames} frames for {} samples",
                    presented.after_target_ns.samples
                ),
            ));
        }
        Ok(())
    }

    fn validate_input(&self, document: &'static str) -> Result<(), SchemaError> {
        let input = &self.input;
        if input.frames_with_input > self.outcomes.submitted {
            return Err(SchemaError::invalid(
                document,
                "frame_timings.input.frames_with_input",
                "exceeds the submitted frames",
            ));
        }
        match input.presented_source.total() {
            None => {
                return Err(SchemaError::invalid(
                    document,
                    "frame_timings.input.presented_source",
                    "the presented-source counts overflow u64",
                ));
            }
            Some(total) if total != self.outcomes.submitted => {
                return Err(SchemaError::invalid(
                    document,
                    "frame_timings.input.presented_source",
                    format!(
                        "{total} sources for {} submitted frames",
                        self.outcomes.submitted
                    ),
                ));
            }
            Some(_) => {}
        }
        for (field, metric) in [
            (
                "to_present_call_newest_ns",
                &input.to_present_call_newest_ns,
            ),
            (
                "to_present_call_oldest_ns",
                &input.to_present_call_oldest_ns,
            ),
            (
                "dequeued_to_present_call_ns",
                &input.dequeued_to_present_call_ns,
            ),
        ] {
            exact_population(
                metric,
                document,
                &format!("frame_timings.input.{field}"),
                input.frames_with_input,
            )?;
        }
        for (field, metric) in [
            ("to_presented_newest_ns", &input.to_presented_newest_ns),
            ("to_presented_oldest_ns", &input.to_presented_oldest_ns),
        ] {
            bounded_population(
                metric,
                document,
                &format!("frame_timings.input.{field}"),
                input.frames_with_input,
            )?;
        }
        Ok(())
    }

    fn validate_gpu(&self, document: &'static str) -> Result<(), SchemaError> {
        let gpu = &self.gpu;
        if gpu.status != GpuTimingState::Active {
            let reports_frames = gpu.frames_timed != 0
                || gpu.frames_degenerate != 0
                || gpu.busy_ns.is_measured()
                || gpu.span_ns.is_measured();
            if reports_frames {
                return Err(SchemaError::invalid(
                    document,
                    "frame_timings.gpu",
                    "GPU timing is inactive, so it cannot report timed frames",
                ));
            }
            return Ok(());
        }
        if gpu.frames_timed.saturating_add(gpu.frames_degenerate) > self.records {
            return Err(SchemaError::invalid(
                document,
                "frame_timings.gpu",
                "more GPU-timed frames than records",
            ));
        }
        exact_population(
            &gpu.busy_ns,
            document,
            "frame_timings.gpu.busy_ns",
            gpu.frames_timed,
        )?;
        exact_population(
            &gpu.span_ns,
            document,
            "frame_timings.gpu.span_ns",
            gpu.frames_timed,
        )
    }
}

/// A population that is not captured when `count` is 0, and otherwise
/// measured with exactly `count` samples.
pub(crate) fn exact_population(
    metric: &Metric<Distribution>,
    document: &'static str,
    field: &str,
    count: u64,
) -> Result<(), SchemaError> {
    match (metric.measured(), count) {
        (None, 0) => Ok(()),
        (Some(_), 0) => Err(SchemaError::invalid(
            document,
            field,
            "measured over an empty population",
        )),
        (None, _) => Err(SchemaError::invalid(
            document,
            field,
            format!("not captured, but the population has {count} members"),
        )),
        (Some(_), _) => metric.validate_distribution(document, field, Some(count)),
    }
}

/// A valid measured population no larger than `bound`, or not captured.
fn bounded_population(
    metric: &Metric<Distribution>,
    document: &'static str,
    field: &str,
    bound: u64,
) -> Result<(), SchemaError> {
    metric.validate_distribution(document, field, None)?;
    match metric.measured() {
        Some(distribution) if distribution.samples > bound => Err(SchemaError::invalid(
            document,
            field,
            format!(
                "{} samples exceed the population of {bound}",
                distribution.samples
            ),
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(samples: u64) -> Metric<Distribution> {
        Metric::Measured(Distribution {
            samples,
            p50: 100,
            p95: 200,
            p99: 300,
            max: 400,
            mean: 150,
        })
    }

    fn not_captured(reason: NotCapturedReason) -> Metric<Distribution> {
        Metric::NotCaptured(reason)
    }

    fn section() -> FrameTimingsSection {
        FrameTimingsSection {
            records: 10,
            records_dropped: 0,
            outcomes: FrameOutcomeCounts {
                submitted: 8,
                skipped_transient: 0,
                skipped_occluded: 0,
                skipped_empty_damage: 0,
                overwritten: 2,
            },
            swapped_after_acquire: 1,
            spans: FrameSpans::from_array([
                measured(10),
                measured(8),
                measured(8),
                measured(10),
                measured(10),
                measured(10),
                measured(10),
                measured(10),
                measured(8),
                measured(8),
                measured(8),
                measured(8),
                measured(8),
                measured(8),
            ]),
            present_interval_ns: measured(7),
            input: InputLatencySection {
                frames_with_input: 3,
                to_present_call_newest_ns: measured(3),
                to_present_call_oldest_ns: measured(3),
                dequeued_to_present_call_ns: measured(3),
                presented_source: PresentedSourceCounts {
                    none: 0,
                    present_call_lower_bound: 8,
                    drawable_presented_time: 0,
                    drawable_missing: 0,
                },
                to_presented_newest_ns: measured(3),
                to_presented_oldest_ns: measured(3),
            },
            link_slots: LinkSlotSection {
                wakes: 20,
                slots_closed: 12,
                slots_demanded: 10,
                slots_produced: 10,
                slots_presented: 8,
                slots_missed: 2,
                slots_clean_skipped: 0,
                frames_produced: 10,
                frames_presented: 8,
                over_produced_frames: 0,
                late_presents: 1,
            },
            gpu: GpuTimingSection {
                status: GpuTimingState::NotCompiled,
                frames_timed: 0,
                frames_degenerate: 0,
                busy_ns: not_captured(NotCapturedReason::GpuTimingNotCompiled),
                span_ns: not_captured(NotCapturedReason::GpuTimingNotCompiled),
            },
            presented: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        }
    }

    #[test]
    fn a_consistent_section_validates_and_round_trips() {
        let section = section();
        section.validate("test").expect("consistent section");
        let json = serde_json::to_string(&section).unwrap();
        assert_eq!(
            serde_json::from_str::<FrameTimingsSection>(&json).unwrap(),
            section
        );
    }

    #[test]
    fn stage_names_and_span_stages_agree() {
        assert_eq!(FRAME_STAGE_NAMES.len(), 13);
        // A9: a checked frame runs take, check, acquire; a replaced frame
        // runs V1's acquire, take, check, which is the stage enum's order.
        let checked_order = [
            "produce_start",
            "rebuilt",
            "laid_out",
            "a11y_done",
            "recorded",
            "published",
            "dequeued",
            "take_latest",
            "damage_diffed",
            "acquired",
            "encoded",
            "submitted",
            "present_called",
        ];
        let forward = |order: &[&str], field: &str, from: &str, to: &str| {
            let from_index = order.iter().position(|name| *name == from);
            let to_index = order.iter().position(|name| *name == to);
            assert!(from_index.is_some() && to_index.is_some(), "{field}");
            assert!(
                from_index < to_index,
                "{field} must run forward in pipeline order"
            );
        };
        for (field, from, to) in FRAME_SPAN_STAGES {
            forward(&checked_order, field, from, to);
        }
        for (field, from, to) in REPLACED_FRAME_SPAN_STAGES {
            assert!(
                FRAME_SPAN_STAGES.iter().any(|(name, _, _)| *name == field),
                "{field}"
            );
            forward(&FRAME_STAGE_NAMES, field, from, to);
        }
        let section = section();
        let spans = section.spans.in_order();
        assert!(std::ptr::eq(spans[0], &raw const section.spans.ui_ns));
        assert!(std::ptr::eq(
            spans[13],
            &raw const section.spans.present_call_ns
        ));
    }

    #[test]
    fn swapped_frames_cannot_exceed_the_records() {
        let mut section = section();
        section.swapped_after_acquire = 11;
        let error = section.validate("test").unwrap_err();
        assert!(
            error.to_string().contains("swapped_after_acquire"),
            "{error}"
        );
    }

    #[test]
    fn empty_damage_skips_count_toward_the_records() {
        let mut section = section();
        section.outcomes.skipped_empty_damage = 1;
        section.validate("test").unwrap_err();
        section.records = 11;
        section
            .validate("test")
            .expect("an empty-damage skip is a terminal outcome");
    }

    #[test]
    fn dropped_records_are_rejected() {
        let mut section = section();
        section.records_dropped = 3;
        let error = section.validate("test").unwrap_err();
        assert!(error.to_string().contains("overwrote 3 records"), "{error}");
    }

    #[test]
    fn outcomes_must_account_for_every_record() {
        let mut section = section();
        section.outcomes.overwritten = 1;
        assert!(section.validate("test").is_err());
    }

    #[test]
    fn a_span_cannot_exceed_the_record_population() {
        let mut section = section();
        section.spans.ui_ns = measured(11);
        assert!(section.validate("test").is_err());
    }

    #[test]
    fn input_latency_populations_must_match_frames_with_input() {
        let mut short = section();
        short.input.to_present_call_newest_ns = measured(2);
        assert!(short.validate("test").is_err());
        let mut absent = section();
        absent.input.to_present_call_oldest_ns = not_captured(NotCapturedReason::NoInputConsumed);
        assert!(absent.validate("test").is_err());
        let mut none = section();
        none.input.frames_with_input = 0;
        assert!(
            none.validate("test").is_err(),
            "measured latency without input frames"
        );
    }

    #[test]
    fn presented_sources_must_cover_every_submitted_frame() {
        let mut section = section();
        section.input.presented_source.present_call_lower_bound = 7;
        assert!(section.validate("test").is_err());
    }

    #[test]
    fn inactive_gpu_timing_cannot_report_frames() {
        let mut section = section();
        section.gpu.frames_timed = 1;
        assert!(section.validate("test").is_err());
    }

    #[test]
    fn an_all_empty_section_validates() {
        let empty = FrameTimingsSection {
            records: 0,
            records_dropped: 0,
            outcomes: FrameOutcomeCounts::default(),
            swapped_after_acquire: 0,
            spans: FrameSpans::from_array(std::array::from_fn(|_| {
                not_captured(NotCapturedReason::NoFramesRecorded)
            })),
            present_interval_ns: not_captured(NotCapturedReason::NoPresentedFrames),
            input: InputLatencySection {
                frames_with_input: 0,
                to_present_call_newest_ns: not_captured(NotCapturedReason::NoInputConsumed),
                to_present_call_oldest_ns: not_captured(NotCapturedReason::NoInputConsumed),
                dequeued_to_present_call_ns: not_captured(NotCapturedReason::NoInputConsumed),
                presented_source: PresentedSourceCounts::default(),
                to_presented_newest_ns: not_captured(NotCapturedReason::NoInputConsumed),
                to_presented_oldest_ns: not_captured(NotCapturedReason::NoInputConsumed),
            },
            link_slots: LinkSlotSection::default(),
            gpu: GpuTimingSection {
                status: GpuTimingState::NotCompiled,
                frames_timed: 0,
                frames_degenerate: 0,
                busy_ns: not_captured(NotCapturedReason::GpuTimingNotCompiled),
                span_ns: not_captured(NotCapturedReason::GpuTimingNotCompiled),
            },
            presented: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        };
        empty.validate("test").expect("an empty interval is valid");
    }

    #[test]
    fn a_stage_that_was_never_stamped_is_not_captured() {
        let mut section = section();
        section.spans.a11y_ns = not_captured(NotCapturedReason::StageNotStamped);
        section
            .validate("test")
            .expect("records exist, the stage was not stamped");
    }

    #[test]
    fn counts_that_overflow_are_rejected() {
        // Saturating sums would equal u64::MAX and pass the equality checks.
        let mut outcomes = section();
        outcomes.records = u64::MAX;
        outcomes.outcomes.submitted = u64::MAX;
        outcomes.outcomes.overwritten = 5;
        outcomes.input.presented_source = PresentedSourceCounts {
            none: 0,
            present_call_lower_bound: u64::MAX,
            drawable_presented_time: 0,
            drawable_missing: 0,
        };
        let error = outcomes.validate("test").unwrap_err();
        assert!(
            error.to_string().contains("frame_timings.outcomes"),
            "{error}"
        );
        assert!(error.to_string().contains("overflow"), "{error}");

        let mut sources = section();
        sources.records = u64::MAX;
        sources.outcomes.submitted = u64::MAX;
        sources.outcomes.overwritten = 0;
        sources.input.presented_source = PresentedSourceCounts {
            none: 0,
            present_call_lower_bound: u64::MAX,
            drawable_presented_time: 7,
            drawable_missing: 0,
        };
        let error = sources.validate("test").unwrap_err();
        assert!(error.to_string().contains("presented_source"), "{error}");
        assert!(error.to_string().contains("overflow"), "{error}");
    }

    #[test]
    fn a_missing_drawable_reading_is_one_of_the_sources() {
        let mut section = section();
        let submitted = section.outcomes.submitted;
        section.input.presented_source = PresentedSourceCounts {
            none: 0,
            present_call_lower_bound: 1,
            drawable_presented_time: submitted - 2,
            drawable_missing: 1,
        };
        section
            .validate("test")
            .expect("every submitted frame has a source");
        section.input.presented_source.drawable_missing = 2;
        let error = section.validate("test").unwrap_err();
        assert!(error.to_string().contains("presented_source"), "{error}");
    }

    #[test]
    fn a_document_from_before_missing_readings_parses() {
        let counts: PresentedSourceCounts = serde_json::from_str(
            r#"{"none": 0, "present_call_lower_bound": 3, "drawable_presented_time": 2}"#,
        )
        .expect("an older document");
        assert_eq!(counts.drawable_missing, 0);
        assert_eq!(counts.total(), Some(5));
    }

    #[test]
    fn frames_with_input_cannot_exceed_the_submitted_frames() {
        let mut section = section();
        section.input.frames_with_input = 9;
        let error = section.validate("test").unwrap_err();
        assert!(error.to_string().contains("frames_with_input"), "{error}");
    }

    #[test]
    fn every_input_population_is_checked() {
        let mut dequeued = section();
        dequeued.input.dequeued_to_present_call_ns = measured(2);
        let error = dequeued.validate("test").unwrap_err();
        assert!(
            error.to_string().contains("dequeued_to_present_call_ns"),
            "{error}"
        );
        type Pick = fn(&mut InputLatencySection) -> &mut Metric<Distribution>;
        let fields: [(&str, Pick); 2] = [
            ("to_presented_newest_ns", |input| {
                &mut input.to_presented_newest_ns
            }),
            ("to_presented_oldest_ns", |input| {
                &mut input.to_presented_oldest_ns
            }),
        ];
        for (field, pick) in fields {
            let mut presented = section();
            *pick(&mut presented.input) = measured(4);
            let error = presented.validate("test").unwrap_err();
            assert!(error.to_string().contains(field), "{error}");
            *pick(&mut presented.input) = not_captured(NotCapturedReason::NoPresentedFrames);
            presented
                .validate("test")
                .expect("a frame can carry input without a presented time");
        }
    }

    #[test]
    fn the_section_is_strict_json() {
        let valid = serde_json::to_value(section()).unwrap();
        let mut missing = valid.clone();
        missing.as_object_mut().unwrap().remove("gpu");
        assert!(serde_json::from_value::<FrameTimingsSection>(missing).is_err());
        let mut unknown = valid.clone();
        unknown
            .as_object_mut()
            .unwrap()
            .insert("frames".to_owned(), serde_json::json!(10));
        assert!(serde_json::from_value::<FrameTimingsSection>(unknown).is_err());
        let mut state = valid;
        state["gpu"]["status"] = serde_json::json!("sometimes");
        assert!(serde_json::from_value::<FrameTimingsSection>(state).is_err());
    }

    /// A section whose submitted frames all carry their drawable's time.
    fn presented_section() -> FrameTimingsSection {
        let mut section = section();
        section.input.presented_source = PresentedSourceCounts {
            none: 0,
            present_call_lower_bound: 0,
            drawable_presented_time: 8,
            drawable_missing: 0,
        };
        section.presented = Metric::Measured(PresentedTimeSection {
            after_target_ns: SignedDistribution::from_samples(&[
                -1_100_000, 200_000, 900_000, 1_500_000, 2_900_000, 8_000_000, 9_000_000,
            ])
            .expect("samples"),
            refreshes_after_target: vec![
                RefreshCount {
                    refreshes: 0,
                    frames: 5,
                },
                RefreshCount {
                    refreshes: 1,
                    frames: 2,
                },
            ],
        });
        section
    }

    #[test]
    fn a_section_with_presented_times_validates_and_round_trips() {
        let section = presented_section();
        section
            .validate("test")
            .expect("consistent presented times");
        let json = serde_json::to_string(&section).unwrap();
        assert_eq!(
            serde_json::from_str::<FrameTimingsSection>(&json).unwrap(),
            section
        );
    }

    #[test]
    fn a_signed_distribution_keeps_early_frames() {
        let distribution =
            SignedDistribution::from_samples(&[-3, -1, 0, 2, 9]).expect("five samples");
        assert_eq!(distribution.samples, 5);
        assert_eq!(distribution.min, -3);
        assert_eq!(distribution.p50, 0);
        assert_eq!(distribution.max, 9);
        assert_eq!(distribution.mean, 1, "7 / 5, truncated");
        assert_eq!(SignedDistribution::from_samples(&[]), None);
        assert_eq!(
            SignedDistribution::from_samples(&[-7, -2]).map(|d| d.mean),
            Some(-4),
            "a negative mean truncates toward zero"
        );
        distribution.validate("test", "x").expect("ordered");
        let mut disordered = distribution;
        disordered.min = 1;
        assert!(disordered.validate("test", "x").is_err(), "min above p50");
        let mut low_mean = distribution;
        low_mean.mean = -4;
        assert!(low_mean.validate("test", "x").is_err(), "mean below min");
    }

    #[test]
    fn presented_times_cannot_exceed_the_drawable_readings() {
        let mut section = presented_section();
        section.input.presented_source.drawable_presented_time = 6;
        section.input.presented_source.present_call_lower_bound = 2;
        let error = section.validate("test").unwrap_err();
        assert!(
            error.to_string().contains("frame_timings.presented"),
            "{error}"
        );
    }

    #[test]
    fn refresh_counts_cover_the_presented_samples_in_order() {
        let mut short = presented_section();
        if let Metric::Measured(presented) = &mut short.presented {
            presented.refreshes_after_target[1].frames = 1;
        }
        let error = short.validate("test").unwrap_err();
        assert!(
            error.to_string().contains("refreshes_after_target"),
            "{error}"
        );

        let mut unordered = presented_section();
        if let Metric::Measured(presented) = &mut unordered.presented {
            presented.refreshes_after_target.swap(0, 1);
        }
        let error = unordered.validate("test").unwrap_err();
        assert!(error.to_string().contains("ascending"), "{error}");

        let mut empty = presented_section();
        if let Metric::Measured(presented) = &mut empty.presented {
            presented.refreshes_after_target.push(RefreshCount {
                refreshes: 4,
                frames: 0,
            });
        }
        assert!(empty.validate("test").is_err(), "a refresh with no frame");
    }

    #[test]
    fn a_document_from_before_presented_times_parses_as_not_captured() {
        let mut older = serde_json::to_value(section()).unwrap();
        older.as_object_mut().unwrap().remove("presented");
        let section: FrameTimingsSection = serde_json::from_value(older).expect("older document");
        assert_eq!(
            section.presented,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
        );
        section.validate("test").expect("valid");
    }

    #[test]
    fn active_gpu_timing_needs_one_sample_per_timed_frame() {
        let mut section = section();
        section.gpu = GpuTimingSection {
            status: GpuTimingState::Active,
            frames_timed: 5,
            frames_degenerate: 1,
            busy_ns: measured(5),
            span_ns: measured(5),
        };
        section.validate("test").expect("active GPU timing");
        section.gpu.span_ns = measured(4);
        assert!(section.validate("test").is_err());
    }
}
