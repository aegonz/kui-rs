//! Presence-aware measurements: a value is measured or not captured, never defaulted.

use serde::{Deserialize, Serialize};

use crate::error::SchemaError;

/// Why a metric has no value in a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotCapturedReason {
    /// The driver has no instrument for this quantity.
    DriverLacksMeasurement,
    /// Only a windowed driver observes present submissions and presentation.
    OffscreenDriver,
    /// The driver runs no window task, so there is no FrameTimings ring.
    NoWindowTask,
    /// The run did not use the counting allocator.
    AllocatorNotCounting,
    /// Windowed allocation samples are store-last, not frame-exact.
    StoreLastFrameBoundary,
    /// The `gpu-timing` feature is not compiled in.
    GpuTimingNotCompiled,
    /// The adapter lacks timestamp queries, or the profiler failed to start.
    GpuTimingUnavailable,
    /// No frame record fell into this population.
    NoFramesRecorded,
    /// Records exist, but this stage or GPU value was never stamped for any
    /// of them.
    StageNotStamped,
    /// The run consumed no redraw-requesting input.
    NoInputConsumed,
    /// Fewer than two frames reached presentation.
    NoPresentedFrames,
    /// The benchmark is declared wall-only and tracks no allocations.
    WallOnlyBenchmark,
    /// `KUI_PERFCHECK_CALIBRATION_ID` was not set.
    CalibrationIdUnset,
    /// A host probe (`pmset`, `sysctl`, `/proc`) was missing or unparsable.
    HostProbeUnavailable,
    /// The window's layer measures presented times, but no presented frame
    /// carried one: the drawables' readings never arrived.
    NoDrawableReadings,
    /// Some frames carried a drawable's reading, too few for this value.
    TooFewDrawableReadings,
    /// Every input of the interval was injected by the driver, which stamps
    /// it as it sends it: no OS event preceded it, so nothing measured the
    /// OS's share.
    InjectedInput,
}

/// A measured value, or the documented reason it is absent.
///
/// Serialized as `{"measured": <value>}` or `{"not_captured": "<reason>"}`.
/// There is no default: a document that omits a metric fails to parse.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric<T> {
    /// The value was measured.
    Measured(T),
    /// The value was not captured, for the stated reason.
    NotCaptured(NotCapturedReason),
}

impl<T> Metric<T> {
    /// The measured value, if any.
    pub fn measured(&self) -> Option<&T> {
        match self {
            Self::Measured(value) => Some(value),
            Self::NotCaptured(_) => None,
        }
    }

    /// True when the value was measured.
    pub fn is_measured(&self) -> bool {
        matches!(self, Self::Measured(_))
    }

    /// `Measured(value)` when present, otherwise `NotCaptured(reason)`.
    pub fn from_option(value: Option<T>, reason: NotCapturedReason) -> Self {
        value.map_or(Self::NotCaptured(reason), Self::Measured)
    }
}

impl Metric<Distribution> {
    /// Validate a measured distribution; `expected_samples` pins its population.
    pub fn validate_distribution(
        &self,
        document: &'static str,
        field: &str,
        expected_samples: Option<u64>,
    ) -> Result<(), SchemaError> {
        let Some(distribution) = self.measured() else {
            return Ok(());
        };
        distribution.validate(document, field)?;
        match expected_samples {
            Some(expected) if distribution.samples != expected => Err(SchemaError::invalid(
                document,
                field,
                format!("{} samples, expected {expected}", distribution.samples),
            )),
            _ => Ok(()),
        }
    }
}

/// Percentiles of one sampled population, with its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Distribution {
    /// Number of samples; at least 1 in a valid document.
    pub samples: u64,
    /// 50th percentile.
    pub p50: u64,
    /// 95th percentile.
    pub p95: u64,
    /// 99th percentile.
    pub p99: u64,
    /// Largest sample.
    pub max: u64,
    /// Integer (truncated) mean.
    pub mean: u64,
}

impl Distribution {
    /// Percentiles of `values`, or `None` for an empty population.
    ///
    /// Uses the pre-schema harness's legacy `round((n - 1) * q)` index rule:
    /// the sample at index `round((n - 1) * q)` of the sorted values, so
    /// values stay comparable with older captures.
    pub fn from_samples(values: &[u64]) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let n = sorted.len();
        let at = |q: f64| sorted[((q * (n as f64 - 1.0)).round() as usize).min(n - 1)];
        let sum: u128 = sorted.iter().map(|value| u128::from(*value)).sum();
        Some(Self {
            samples: n as u64,
            p50: at(0.50),
            p95: at(0.95),
            p99: at(0.99),
            max: sorted[n - 1],
            mean: u64::try_from(sum / n as u128).unwrap_or(u64::MAX),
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
        if self.p50 > self.p95 || self.p95 > self.p99 || self.p99 > self.max {
            return Err(SchemaError::invalid(
                document,
                field,
                format!(
                    "percentiles out of order: p50 {} p95 {} p99 {} max {}",
                    self.p50, self.p95, self.p99, self.max
                ),
            ));
        }
        if self.mean > self.max {
            return Err(SchemaError::invalid(
                document,
                field,
                format!("mean {} exceeds max {}", self.mean, self.max),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Holder {
        value: Metric<u64>,
    }

    fn distribution(
        samples: u64,
        p50: u64,
        p95: u64,
        p99: u64,
        max: u64,
        mean: u64,
    ) -> Distribution {
        Distribution {
            samples,
            p50,
            p95,
            p99,
            max,
            mean,
        }
    }

    #[test]
    fn metric_serializes_with_an_explicit_tag() {
        assert_eq!(
            serde_json::to_value(Metric::Measured(3_u64)).unwrap(),
            json!({"measured": 3})
        );
        assert_eq!(
            serde_json::to_value(Metric::<u64>::NotCaptured(
                NotCapturedReason::OffscreenDriver
            ))
            .unwrap(),
            json!({"not_captured": "offscreen_driver"})
        );
    }

    /// Every reason with its wire name. The exhaustive match makes a new
    /// variant fail to compile here until it is listed.
    const REASONS: [(NotCapturedReason, &str); 17] = [
        (
            NotCapturedReason::DriverLacksMeasurement,
            "driver_lacks_measurement",
        ),
        (NotCapturedReason::OffscreenDriver, "offscreen_driver"),
        (NotCapturedReason::NoWindowTask, "no_window_task"),
        (
            NotCapturedReason::AllocatorNotCounting,
            "allocator_not_counting",
        ),
        (
            NotCapturedReason::StoreLastFrameBoundary,
            "store_last_frame_boundary",
        ),
        (
            NotCapturedReason::GpuTimingNotCompiled,
            "gpu_timing_not_compiled",
        ),
        (
            NotCapturedReason::GpuTimingUnavailable,
            "gpu_timing_unavailable",
        ),
        (NotCapturedReason::NoFramesRecorded, "no_frames_recorded"),
        (NotCapturedReason::StageNotStamped, "stage_not_stamped"),
        (NotCapturedReason::NoInputConsumed, "no_input_consumed"),
        (NotCapturedReason::NoPresentedFrames, "no_presented_frames"),
        (NotCapturedReason::WallOnlyBenchmark, "wall_only_benchmark"),
        (
            NotCapturedReason::CalibrationIdUnset,
            "calibration_id_unset",
        ),
        (
            NotCapturedReason::HostProbeUnavailable,
            "host_probe_unavailable",
        ),
        (
            NotCapturedReason::NoDrawableReadings,
            "no_drawable_readings",
        ),
        (
            NotCapturedReason::TooFewDrawableReadings,
            "too_few_drawable_readings",
        ),
        (NotCapturedReason::InjectedInput, "injected_input"),
    ];

    const fn listed(reason: NotCapturedReason) -> bool {
        match reason {
            NotCapturedReason::DriverLacksMeasurement
            | NotCapturedReason::OffscreenDriver
            | NotCapturedReason::NoWindowTask
            | NotCapturedReason::AllocatorNotCounting
            | NotCapturedReason::StoreLastFrameBoundary
            | NotCapturedReason::GpuTimingNotCompiled
            | NotCapturedReason::GpuTimingUnavailable
            | NotCapturedReason::NoFramesRecorded
            | NotCapturedReason::StageNotStamped
            | NotCapturedReason::NoInputConsumed
            | NotCapturedReason::NoPresentedFrames
            | NotCapturedReason::WallOnlyBenchmark
            | NotCapturedReason::CalibrationIdUnset
            | NotCapturedReason::HostProbeUnavailable
            | NotCapturedReason::NoDrawableReadings
            | NotCapturedReason::TooFewDrawableReadings
            | NotCapturedReason::InjectedInput => true,
        }
    }

    #[test]
    fn every_reason_has_a_stable_wire_name() {
        for (reason, name) in REASONS {
            assert!(listed(reason));
            assert_eq!(
                serde_json::to_value(Metric::<u64>::NotCaptured(reason)).unwrap(),
                json!({ "not_captured": name })
            );
            assert_eq!(
                serde_json::from_value::<Metric<u64>>(json!({ "not_captured": name })).unwrap(),
                Metric::NotCaptured(reason)
            );
        }
        let distinct: std::collections::HashSet<_> =
            REASONS.iter().map(|(reason, _)| *reason).collect();
        assert_eq!(distinct.len(), REASONS.len(), "each reason is listed once");
    }

    #[test]
    fn a_measured_metric_reads_back() {
        let holder: Holder = serde_json::from_value(json!({"value": {"measured": 3}})).unwrap();
        assert_eq!(holder.value, Metric::Measured(3));
        assert_eq!(holder.value.measured(), Some(&3));
        assert!(holder.value.is_measured());
    }

    #[test]
    fn an_absent_metric_is_a_parse_error_not_a_zero() {
        let error = serde_json::from_value::<Holder>(json!({})).unwrap_err();
        assert!(
            error.to_string().contains("missing field `value`"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn an_unknown_reason_is_rejected() {
        assert!(serde_json::from_value::<Metric<u64>>(json!({"not_captured": "because"})).is_err());
    }

    #[test]
    fn from_option_records_the_reason() {
        assert_eq!(
            Metric::from_option(None::<u64>, NotCapturedReason::NoFramesRecorded),
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
        assert_eq!(
            Metric::from_option(Some(7_u64), NotCapturedReason::NoFramesRecorded),
            Metric::Measured(7)
        );
    }

    #[test]
    fn from_samples_uses_the_legacy_round_index_rule() {
        let values: Vec<u64> = (1..=100).collect();
        assert_eq!(
            Distribution::from_samples(&values),
            Some(distribution(100, 51, 95, 99, 100, 50))
        );
        assert_eq!(
            Distribution::from_samples(&[42]),
            Some(distribution(1, 42, 42, 42, 42, 42))
        );
    }

    #[test]
    fn an_empty_population_has_no_distribution() {
        assert_eq!(Distribution::from_samples(&[]), None);
    }

    #[test]
    fn validate_rejects_empty_and_disordered_populations() {
        let empty = distribution(0, 0, 0, 0, 0, 0)
            .validate("test", "x")
            .unwrap_err();
        assert!(empty.to_string().contains("empty population"), "{empty}");
        let disordered = distribution(3, 5, 4, 6, 7, 5)
            .validate("test", "x")
            .unwrap_err();
        assert!(
            disordered.to_string().contains("out of order"),
            "{disordered}"
        );
        let mean = distribution(3, 1, 2, 3, 4, 5)
            .validate("test", "x")
            .unwrap_err();
        assert!(mean.to_string().contains("mean"), "{mean}");
    }

    #[test]
    fn an_observed_zero_is_valid() {
        distribution(600, 0, 0, 0, 0, 0)
            .validate("test", "render_vertices")
            .expect("zero is a legitimate observation");
    }

    #[test]
    fn validate_distribution_pins_the_population() {
        let metric = Metric::Measured(distribution(599, 1, 2, 3, 4, 2));
        let error = metric
            .validate_distribution("test", "wall_ns", Some(600))
            .unwrap_err();
        assert!(
            error.to_string().contains("599 samples, expected 600"),
            "{error}"
        );
        Metric::<Distribution>::NotCaptured(NotCapturedReason::OffscreenDriver)
            .validate_distribution("test", "wall_ns", Some(600))
            .expect("a documented absence has no population to check");
    }

    #[test]
    fn a_distribution_rejects_unknown_fields() {
        let error = serde_json::from_value::<Distribution>(json!({
            "samples": 1, "p50": 1, "p95": 1, "p99": 1, "max": 1, "mean": 1, "p90": 1
        }))
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }
}
