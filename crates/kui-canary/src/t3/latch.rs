//! What a windowed run's late latch did, from the primary window's records
//! and its join counters.
//!
//! - [`LatchTerms`]: each frame's three costs as the latch's estimator took
//!   them, the sample they sum to, and what each slot's latch point was
//!   computed from, as distributions over the interval's records.
//! - [`GpuTermCheck`]: per frame, the measured GPU cost less the latch's GPU
//!   term against the submit-to-present-call span on the frame's own stamps.
//!   The latch takes off the present call it measured on the GPU clock, so
//!   the difference is the two clocks' reads apart: near zero. A term capped
//!   at one period or fixed at the GPU budget is outside that identity, so
//!   those frames are counted and left out. A term fixed at kui's unmeasured
//!   constant cannot be told apart here; such a frame normally has no
//!   measured cost, so it has no check.
//! - [`LatchJoins`]: frames the join lost over the interval, the abandoned
//!   ones also counted from [`LATCH_STEADY_AFTER`] on, outside the
//!   interval's first frames; [`UnjoinedPresented`] counts the presented
//!   frames among them from the records.

use std::time::Duration;

use anyhow::{Result, ensure};
use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings};
use kui_frame::{HANDOFF_AND_ACQUIRE, JOIN_PENDING, StageBudgets};
use kui_perf_schema::{Distribution, Metric, NotCapturedReason, SignedDistribution};
use serde::{Deserialize, Serialize};

/// Where a run's steady state starts, from the interval's start: abandoned
/// joins before it are the interval's first frames (about 120 at 120 Hz,
/// after the run's 1 s warm-up).
pub const LATCH_STEADY_AFTER: Duration = Duration::from_secs(1);

/// The measured GPU cost less the latch's GPU term, minus the
/// submit-to-present-call span, for one frame: `None` unless the frame has
/// all four.
pub fn gpu_term_check_ns(record: &FrameTimings) -> Option<i64> {
    let gpu = i64::try_from(record.gpu_cost_ns?).ok()?;
    let term = i64::try_from(record.latch_gpu_ns?).ok()?;
    let span =
        i64::try_from(record.span_ns(FrameStage::Submitted, FrameStage::PresentCalled)?).ok()?;
    Some(gpu - term - span)
}

/// The latch's GPU term was capped at one native period: the check does
/// not hold for it by design.
fn capped(record: &FrameTimings) -> bool {
    record.native_period_ns != 0 && record.latch_gpu_ns == Some(record.native_period_ns)
}

/// The latch's GPU term was fixed at the GPU budget while the GPU was
/// behind: the budget the scheduler derives from the period and the
/// reserve's m (the record's reserve is m + h + a).
fn fixed_at_budget(record: &FrameTimings) -> bool {
    let (Some(term), Some(reserve)) = (record.latch_gpu_ns, record.latch_reserve_ns) else {
        return false;
    };
    if record.native_period_ns == 0 {
        return false;
    }
    let m = Duration::from_nanos(reserve).saturating_sub(HANDOFF_AND_ACQUIRE);
    let budget = StageBudgets::for_period(Duration::from_nanos(record.native_period_ns), m).gpu;
    u128::from(term) == budget.as_nanos()
}

/// The latch's per-frame terms over the interval's records, in ns. Each
/// distribution is over the records that carry its field.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatchTerms {
    /// u: the step's start to its first reading after the publish returned.
    pub latch_ui_ns: Metric<Distribution>,
    /// r: the drawing thread's check plus its render to the present call's
    /// return, the acquire wait left out.
    pub render_cost_ns: Metric<Distribution>,
    /// The measured GPU cost, from the submit's return.
    pub gpu_cost_ns: Metric<Distribution>,
    /// g: the latch's GPU term.
    pub latch_gpu_ns: Metric<Distribution>,
    /// u + r + g, for the frames the latch joined.
    pub latch_sample_ns: Metric<Distribution>,
    /// Presented records with no `latch_ui_ns`, the interval's last
    /// presented frame left out (its u arrives with the next frame's
    /// commit, after the interval's last read): frames `latch_sample_ns`
    /// cannot hold.
    pub presented_without_latch_ui: u64,
    /// The estimator's p95 of u + r + g a slot's latch point was computed
    /// from.
    pub latch_estimate_ns: Metric<Distribution>,
    /// The reserve a slot's latch point left after the estimate.
    pub latch_reserve_ns: Metric<Distribution>,
    /// The slot's target refresh less its latch point: how early the latch
    /// sat (the estimate plus the reserve, unless clamped to the slot's
    /// start).
    pub latch_lead_ns: Metric<Distribution>,
}

/// Presented records with no `latch_ui_ns`, the highest-numbered presented
/// record left out.
fn presented_without_latch_ui(records: &[FrameTimings]) -> u64 {
    let presented = || {
        records
            .iter()
            .filter(|record| record.outcome == FrameOutcome::Submitted)
    };
    let last = presented().map(|record| record.frame_id).max();
    presented()
        .filter(|record| record.latch_ui_ns.is_none() && Some(record.frame_id) != last)
        .count() as u64
}

impl LatchTerms {
    fn from_records(records: &[FrameTimings]) -> Self {
        let of = |field: fn(&FrameTimings) -> Option<u64>| {
            let values: Vec<u64> = records.iter().filter_map(field).collect();
            Metric::from_option(
                Distribution::from_samples(&values),
                NotCapturedReason::NoFramesRecorded,
            )
        };
        Self {
            latch_ui_ns: of(|record| record.latch_ui_ns),
            render_cost_ns: of(|record| record.render_cost_ns),
            gpu_cost_ns: of(|record| record.gpu_cost_ns),
            latch_gpu_ns: of(|record| record.latch_gpu_ns),
            latch_sample_ns: of(FrameTimings::latch_sample_ns),
            presented_without_latch_ui: presented_without_latch_ui(records),
            latch_estimate_ns: of(|record| record.latch_estimate_ns),
            latch_reserve_ns: of(|record| record.latch_reserve_ns),
            latch_lead_ns: of(|record| {
                let point = record.latch_point_ns?;
                (record.link_target != 0).then(|| record.link_target.saturating_sub(point))
            }),
        }
    }

    fn fields(&self) -> [(&'static str, &Metric<Distribution>); 8] {
        [
            ("latch_ui_ns", &self.latch_ui_ns),
            ("render_cost_ns", &self.render_cost_ns),
            ("gpu_cost_ns", &self.gpu_cost_ns),
            ("latch_gpu_ns", &self.latch_gpu_ns),
            ("latch_sample_ns", &self.latch_sample_ns),
            ("latch_estimate_ns", &self.latch_estimate_ns),
            ("latch_reserve_ns", &self.latch_reserve_ns),
            ("latch_lead_ns", &self.latch_lead_ns),
        ]
    }
}

/// `gpu_cost_ns − latch_gpu_ns` against `present_called − submitted`, per
/// frame ([`gpu_term_check_ns`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuTermCheck {
    /// Frames with a GPU cost, a GPU term and both stamps, the capped and
    /// fixed ones left out: the population of `difference_ns`.
    pub frames: u64,
    /// Frames whose GPU term was capped at one native period, left out.
    pub capped_frames: u64,
    /// Frames whose GPU term was fixed at the GPU budget while the GPU was
    /// behind, left out.
    pub fixed_frames: u64,
    /// The difference, in ns: the latch's present call is read on the GPU
    /// clock and the stamps on the frame clock, so it is the reads apart,
    /// near zero.
    pub difference_ns: Metric<SignedDistribution>,
}

impl GpuTermCheck {
    fn from_records(records: &[FrameTimings]) -> Self {
        let mut capped_frames = 0;
        let mut fixed_frames = 0;
        let mut differences = Vec::new();
        for record in records {
            let Some(difference) = gpu_term_check_ns(record) else {
                continue;
            };
            if capped(record) {
                capped_frames += 1;
            } else if fixed_at_budget(record) {
                fixed_frames += 1;
            } else {
                differences.push(difference);
            }
        }
        Self {
            frames: differences.len() as u64,
            capped_frames,
            fixed_frames,
            difference_ns: Metric::from_option(
                SignedDistribution::from_samples(&differences),
                NotCapturedReason::NoFramesRecorded,
            ),
        }
    }
}

/// The join's running totals (`kui::metrics::WindowTimings`) at one
/// instant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JoinTotals {
    /// `latch_joins_lapped`.
    pub lapped: u64,
    /// `latch_joins_abandoned`.
    pub abandoned: u64,
}

/// Frames the late latch's join lost over the interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatchJoins {
    /// Presented frames a later frame lapped in the join while they waited
    /// for their GPU time: 0 at a steady frame rate.
    pub lapped: u64,
    /// Published frames whose costs will never come: every skipped present
    /// counts, so read it beside the skipped outcomes.
    pub abandoned: u64,
    /// [`LATCH_STEADY_AFTER`], in ms.
    pub steady_after_ms: u64,
    /// `abandoned` from that point to the interval's end; `None` for an
    /// interval that ended first.
    pub abandoned_at_steady: Option<u64>,
}

impl LatchJoins {
    /// The counts between `start`, `steady` (read at
    /// [`LATCH_STEADY_AFTER`], if the interval lasted that long) and `end`.
    pub fn between(start: JoinTotals, steady: Option<JoinTotals>, end: JoinTotals) -> Self {
        Self {
            lapped: end.lapped.saturating_sub(start.lapped),
            abandoned: end.abandoned.saturating_sub(start.abandoned),
            steady_after_ms: LATCH_STEADY_AFTER.as_millis() as u64,
            abandoned_at_steady: steady
                .map(|steady| end.abandoned.saturating_sub(steady.abandoned)),
        }
    }
}

/// Presented frames the latch never joined, from the records.
///
/// Such a frame has a render cost and no GPU term. The last
/// [`JOIN_PENDING`] frames of the interval are left out, since their join
/// may complete after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnjoinedPresented {
    /// Over the interval.
    pub frames: u64,
    /// Those whose step started at or after [`LATCH_STEADY_AFTER`]; `None`
    /// for an interval that ended first.
    pub at_steady: Option<u64>,
}

impl UnjoinedPresented {
    fn from_records(records: &[FrameTimings], steady_from_ns: Option<u64>) -> Self {
        let last = records.iter().map(|record| record.frame_id).max();
        let settled = |record: &&FrameTimings| {
            last.is_some_and(|last| record.frame_id + JOIN_PENDING as u64 <= last)
        };
        let unjoined: Vec<&FrameTimings> = records
            .iter()
            .filter(settled)
            .filter(|record| {
                record.outcome == FrameOutcome::Submitted
                    && record.render_cost_ns.is_some()
                    && record.latch_gpu_ns.is_none()
            })
            .collect();
        Self {
            frames: unjoined.len() as u64,
            at_steady: steady_from_ns.map(|from| {
                unjoined
                    .iter()
                    .filter(|record| {
                        record
                            .stamp(FrameStage::ProduceStart)
                            .is_some_and(|start| start >= from)
                    })
                    .count() as u64
            }),
        }
    }
}

/// What the primary window's late latch did over the interval.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatchSection {
    /// The per-frame terms.
    pub terms: LatchTerms,
    /// The GPU term against the present call.
    pub gpu_check: GpuTermCheck,
    /// The join's losses.
    pub joins: LatchJoins,
    /// The presented frames among them.
    pub presented_unjoined: UnjoinedPresented,
}

impl LatchSection {
    /// The section of the interval's `records` and the join's `joins`;
    /// `steady_from_ns` is the steady state's start on the records' clock,
    /// `None` for an interval that ended first.
    pub fn from_records(
        records: &[FrameTimings],
        joins: LatchJoins,
        steady_from_ns: Option<u64>,
    ) -> Self {
        Self {
            terms: LatchTerms::from_records(records),
            gpu_check: GpuTermCheck::from_records(records),
            joins,
            presented_unjoined: UnjoinedPresented::from_records(records, steady_from_ns),
        }
    }

    /// The one line a run prints: the join's losses and the GPU check.
    pub fn summary(&self) -> String {
        let count = |count: Option<u64>| {
            count.map_or_else(|| "not reached".to_owned(), |count| count.to_string())
        };
        let check = match &self.gpu_check.difference_ns {
            Metric::Measured(d) => format!(
                "gpu_cost - latch_gpu - present call over {} frames ({} capped, {} fixed): min \
                 {} p50 {} p99 {} max {} ns",
                d.samples,
                self.gpu_check.capped_frames,
                self.gpu_check.fixed_frames,
                d.min,
                d.p50,
                d.p99,
                d.max
            ),
            Metric::NotCaptured(_) => "no frame to check gpu_cost - latch_gpu against".to_owned(),
        };
        format!(
            "latch joins lapped {}, abandoned {} ({} after {} ms), presented unjoined {} ({} \
             after), presented without u {}; {check}",
            self.joins.lapped,
            self.joins.abandoned,
            count(self.joins.abandoned_at_steady),
            self.joins.steady_after_ms,
            self.presented_unjoined.frames,
            count(self.presented_unjoined.at_steady),
            self.terms.presented_without_latch_ui
        )
    }

    /// Every distribution is well formed, and the steady count is within
    /// the interval's.
    pub fn validate(&self, document: &'static str) -> Result<()> {
        for (field, metric) in self.terms.fields() {
            metric.validate_distribution(document, field, None)?;
        }
        match &self.gpu_check.difference_ns {
            Metric::Measured(difference) => {
                difference.validate(document, "latch.gpu_check.difference_ns")?;
                ensure!(
                    difference.samples == self.gpu_check.frames,
                    "{document}: latch.gpu_check counts {} frames over {} samples",
                    self.gpu_check.frames,
                    difference.samples
                );
            }
            Metric::NotCaptured(_) => ensure!(
                self.gpu_check.frames == 0,
                "{document}: latch.gpu_check counts frames with no difference"
            ),
        }
        ensure!(
            self.joins
                .abandoned_at_steady
                .is_none_or(|steady| steady <= self.joins.abandoned),
            "{document}: latch.joins counts more abandoned joins at steady state than in the \
             interval: {:?}",
            self.joins
        );
        let unjoined = self.presented_unjoined;
        ensure!(
            unjoined
                .at_steady
                .is_none_or(|steady| steady <= unjoined.frames)
                && unjoined.at_steady.is_some() == self.joins.abandoned_at_steady.is_some(),
            "{document}: latch.presented_unjoined does not add up: {unjoined:?}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use kui_frame::LatchPoint;
    use kui_frame::timings::FrameOutcome;

    use super::*;

    const PERIOD: u64 = 8_333_000;

    /// A presented frame whose latch took a measured GPU time: the term is
    /// the cost less the present call, 30 µs on the stamps, 31 µs on the
    /// GPU clock.
    fn joined(frame_id: u64) -> FrameTimings {
        // After the timing epoch, whichever test sets it first.
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let mut record = FrameTimings::new(frame_id);
        record.outcome = FrameOutcome::Submitted;
        record.native_period_ns = PERIOD;
        record.set_stamp(FrameStage::Submitted, base);
        record.set_stamp(FrameStage::PresentCalled, base + Duration::from_micros(30));
        record.link_target = kui_frame::timings::stamp_ns(base + Duration::from_millis(4));
        record.set_latch(LatchPoint {
            at: base + Duration::from_millis(1),
            estimate: Duration::from_millis(2),
            reserve: Duration::from_millis(1),
        });
        record.latch_ui_ns = Some(300_000);
        record.render_cost_ns = Some(1_200_000);
        record.gpu_cost_ns = Some(1_000_000);
        record.latch_gpu_ns = Some(1_000_000 - 31_000);
        record
    }

    #[test]
    fn the_check_is_the_cost_less_the_term_less_the_present_call() {
        assert_eq!(gpu_term_check_ns(&joined(1)), Some(1_000));
        let mut unjoined = joined(2);
        unjoined.latch_gpu_ns = None;
        assert_eq!(gpu_term_check_ns(&unjoined), None);
        let mut unmeasured = joined(3);
        unmeasured.gpu_cost_ns = None;
        assert_eq!(gpu_term_check_ns(&unmeasured), None);
    }

    #[test]
    fn the_section_summarises_the_terms_and_leaves_capped_frames_out_of_the_check() {
        let mut capped = joined(2);
        capped.gpu_cost_ns = Some(20_000_000);
        capped.latch_gpu_ns = Some(PERIOD);
        let mut behind = joined(3);
        behind.latch_gpu_ns = Some(250_000);
        let skipped = FrameTimings::new(4);
        let records = [joined(1), capped, behind, skipped];
        let section = LatchSection::from_records(
            &records,
            LatchJoins::between(JoinTotals::default(), None, JoinTotals::default()),
            None,
        );
        section.validate("test").expect("valid");
        assert_eq!(
            (section.gpu_check.frames, section.gpu_check.capped_frames),
            (2, 1)
        );
        let Metric::Measured(difference) = section.gpu_check.difference_ns else {
            panic!("measured");
        };
        assert_eq!(
            (difference.min, difference.max),
            (1_000, 1_000_000 - 30_000 - 250_000)
        );
        let Metric::Measured(sample) = section.terms.latch_sample_ns else {
            panic!("measured");
        };
        assert_eq!(sample.samples, 3);
        assert_eq!(
            (sample.p50, sample.max),
            (300_000 + 1_200_000 + 969_000, 300_000 + 1_200_000 + PERIOD)
        );
        let Metric::Measured(lead) = section.terms.latch_lead_ns else {
            panic!("measured");
        };
        assert_eq!((lead.samples, lead.p50), (3, 3_000_000));
        let Metric::Measured(estimate) = section.terms.latch_estimate_ns else {
            panic!("measured");
        };
        assert_eq!((estimate.samples, estimate.p50), (3, 2_000_000));
    }

    #[test]
    fn a_term_fixed_at_the_gpu_budget_is_counted_and_left_out_of_the_check() {
        // `joined`'s reserve is 1 ms, so m is 0.7 ms: at 120 Hz the GPU
        // budget is about 2.5 ms.
        let budget =
            StageBudgets::for_period(Duration::from_nanos(PERIOD), Duration::from_micros(700)).gpu;
        let budget = u64::try_from(budget.as_nanos()).expect("fits");
        assert_eq!(budget / 100_000, 24, "{budget}");
        let mut fixed = joined(2);
        fixed.latch_gpu_ns = Some(budget);
        let mut near = joined(3);
        near.latch_gpu_ns = Some(budget + 1);
        let check = GpuTermCheck::from_records(&[joined(1), fixed, near]);
        assert_eq!(
            (check.frames, check.fixed_frames, check.capped_frames),
            (2, 1, 0)
        );
    }

    #[test]
    fn presented_frames_the_latch_never_joined_are_counted_whole_and_at_steady() {
        let base = kui_frame::timings::timing_epoch() + Duration::from_secs(1);
        let unjoined = |frame_id: u64, started_ms: u64| {
            let mut record = joined(frame_id);
            record.latch_gpu_ns = None;
            record.set_stamp(
                FrameStage::ProduceStart,
                base + Duration::from_millis(started_ms),
            );
            record
        };
        let mut skipped = unjoined(3, 1_500);
        skipped.outcome = FrameOutcome::SkippedEmptyDamage;
        let mut records = vec![unjoined(1, 100), unjoined(2, 1_200), skipped, joined(4)];
        // The interval's last frames, whose join may complete after it.
        records.extend((20..20 + JOIN_PENDING as u64).map(|frame_id| unjoined(frame_id, 2_000)));
        let steady_from = kui_frame::timings::stamp_ns(base + Duration::from_secs(1));
        let counts = UnjoinedPresented::from_records(&records, Some(steady_from));
        assert_eq!((counts.frames, counts.at_steady), (2, Some(1)));
        assert_eq!(
            UnjoinedPresented::from_records(&records, None).at_steady,
            None
        );
        let mut section = LatchSection::from_records(
            &records,
            LatchJoins::between(JoinTotals::default(), None, JoinTotals::default()),
            None,
        );
        section.validate("test").expect("valid");
        section.presented_unjoined.at_steady = Some(1);
        assert!(
            section.validate("test").is_err(),
            "steady without the joins' steady"
        );
    }

    #[test]
    fn a_run_with_no_latch_records_captures_nothing() {
        let section = LatchSection::from_records(
            &[FrameTimings::new(1)],
            LatchJoins::between(JoinTotals::default(), None, JoinTotals::default()),
            None,
        );
        section.validate("test").expect("valid");
        assert_eq!(section.gpu_check.frames, 0);
        assert!(!section.terms.render_cost_ns.is_measured());
        assert!(!section.gpu_check.difference_ns.is_measured());
    }

    #[test]
    fn the_joins_count_the_interval_and_its_steady_part() {
        let start = JoinTotals {
            lapped: 2,
            abandoned: 10,
        };
        let steady = JoinTotals {
            lapped: 2,
            abandoned: 14,
        };
        let end = JoinTotals {
            lapped: 3,
            abandoned: 15,
        };
        let joins = LatchJoins::between(start, Some(steady), end);
        assert_eq!(
            (joins.lapped, joins.abandoned, joins.abandoned_at_steady),
            (1, 5, Some(1))
        );
        assert_eq!(joins.steady_after_ms, 1_000);
        assert_eq!(
            LatchJoins::between(start, None, end).abandoned_at_steady,
            None
        );
        let mut section = LatchSection::from_records(&[], joins, Some(0));
        section.validate("test").expect("valid");
        section.joins.abandoned_at_steady = Some(6);
        assert!(section.validate("test").is_err());
    }

    #[test]
    fn the_summary_reads_the_joins_and_the_check_in_one_line() {
        let joins = LatchJoins::between(
            JoinTotals::default(),
            Some(JoinTotals::default()),
            JoinTotals {
                lapped: 0,
                abandoned: 2,
            },
        );
        let line = LatchSection::from_records(&[joined(1)], joins, Some(0)).summary();
        assert_eq!(
            line,
            "latch joins lapped 0, abandoned 2 (2 after 1000 ms), presented unjoined 0 (0 \
             after), presented without u 0; gpu_cost - latch_gpu - present call over 1 frames \
             (0 capped, 0 fixed): min 1000 p50 1000 p99 1000 max 1000 ns"
        );
    }

    /// F-76: presented records that lost their u are counted, the run's
    /// last presented frame and unpresented records left out.
    #[test]
    fn presented_records_without_a_latch_u_are_counted_but_the_last() {
        let without_u = |frame_id: u64| {
            let mut record = joined(frame_id);
            record.latch_ui_ns = None;
            record
        };
        let mut displaced = FrameTimings::new(6);
        displaced.outcome = FrameOutcome::Overwritten;
        let joins = || LatchJoins::between(JoinTotals::default(), None, JoinTotals::default());
        // The last presented frame is 4, not the displaced 6.
        let records = [joined(1), joined(2), without_u(3), without_u(4), displaced];
        let section = LatchSection::from_records(&records, joins(), None);
        assert_eq!(section.terms.presented_without_latch_ui, 1);
        let Metric::Measured(sample) = section.terms.latch_sample_ns else {
            panic!("measured");
        };
        assert_eq!(sample.samples, 2);
        assert!(section.summary().contains("presented without u 1;"));
        // A lost u before a last frame that has its own is still counted.
        let lost_first = LatchSection::from_records(&[without_u(2), joined(4)], joins(), None);
        assert_eq!(lost_first.terms.presented_without_latch_ui, 1);
    }

    #[test]
    fn a_check_count_that_disagrees_with_its_samples_is_refused() {
        let mut section = LatchSection::from_records(
            &[joined(1)],
            LatchJoins::between(JoinTotals::default(), None, JoinTotals::default()),
            None,
        );
        section.validate("test").expect("valid");
        section.gpu_check.frames = 2;
        assert!(section.validate("test").is_err());
    }
}
