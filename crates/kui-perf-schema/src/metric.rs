//! Presence-aware measurements: a value is measured or not captured, never defaulted.

use serde::{Deserialize, Serialize};

/// Why a metric has no value in a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotCapturedReason {
    /// The capture has no instrument for this quantity (a Criterion run
    /// records no GPU adapter).
    DriverLacksMeasurement,
    /// The benchmark is declared wall-only and tracks no allocations.
    WallOnlyBenchmark,
    /// `KUI_PERFCHECK_CALIBRATION_ID` was not set.
    CalibrationIdUnset,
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Holder {
        value: Metric<u64>,
    }

    #[test]
    fn metric_serializes_with_an_explicit_tag() {
        assert_eq!(
            serde_json::to_value(Metric::Measured(3_u64)).unwrap(),
            json!({"measured": 3})
        );
        assert_eq!(
            serde_json::to_value(Metric::<u64>::NotCaptured(
                NotCapturedReason::WallOnlyBenchmark
            ))
            .unwrap(),
            json!({"not_captured": "wall_only_benchmark"})
        );
    }

    /// Every reason with its wire name. The exhaustive match makes a new
    /// variant fail to compile here until it is listed.
    const REASONS: [(NotCapturedReason, &str); 3] = [
        (
            NotCapturedReason::DriverLacksMeasurement,
            "driver_lacks_measurement",
        ),
        (NotCapturedReason::WallOnlyBenchmark, "wall_only_benchmark"),
        (
            NotCapturedReason::CalibrationIdUnset,
            "calibration_id_unset",
        ),
    ];

    const fn listed(reason: NotCapturedReason) -> bool {
        match reason {
            NotCapturedReason::DriverLacksMeasurement
            | NotCapturedReason::WallOnlyBenchmark
            | NotCapturedReason::CalibrationIdUnset => true,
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
        // `offscreen_driver` was an app report's reason, removed with it.
        for reason in ["because", "offscreen_driver"] {
            let metric = json!({ "not_captured": reason });
            assert!(serde_json::from_value::<Metric<u64>>(metric).is_err());
        }
    }

    #[test]
    fn from_option_records_the_reason() {
        assert_eq!(
            Metric::from_option(None::<u64>, NotCapturedReason::WallOnlyBenchmark),
            Metric::NotCaptured(NotCapturedReason::WallOnlyBenchmark)
        );
        assert_eq!(
            Metric::from_option(Some(7_u64), NotCapturedReason::WallOnlyBenchmark),
            Metric::Measured(7)
        );
    }
}
