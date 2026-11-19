//! Devtools switch for the late latch's GPU stage cost (G-time).

use std::time::Duration;

use kui_frame::GpuTerm;

/// Where the window task takes the late latch's GPU stage cost g from.
///
/// Read once per window from [`Self::ENV`] in devtools builds. The owner's
/// A/B compares the measured cost with the budget KUI used before G-time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuCostSource {
    /// The render thread's sample: the measured GPU completion time while
    /// fresh, the budget while the GPU is behind, and a constant well under
    /// the budget while nothing is measured (the default).
    #[default]
    Measured,
    /// Always the GPU budget, as before G-time.
    Budget,
}

impl GpuCostSource {
    /// The environment variable: `measured` or `budget`.
    pub const ENV: &'static str = "KUI_GPU_COST";

    /// Parse an [`Self::ENV`] value.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "measured" => Some(Self::Measured),
            "budget" => Some(Self::Budget),
            _ => None,
        }
    }

    /// The source [`Self::ENV`] names. Unset is [`Self::Measured`]; an
    /// unrecognised value is too, with a warning.
    pub fn from_env() -> Self {
        Self::from_value(std::env::var(Self::ENV).ok().as_deref())
    }

    /// The source an [`Self::ENV`] value names, `None` when it is unset.
    fn from_value(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Measured;
        };
        Self::parse(value).unwrap_or_else(|| {
            tracing::warn!(
                %value,
                "{} must be `measured` or `budget`; using `measured`",
                Self::ENV
            );
            Self::Measured
        })
    }

    /// Where the late latch takes a frame's GPU term under this source:
    /// `measured`, the render thread's sample as the window task maps it,
    /// or the GPU `budget` for the A/B arm.
    #[doc(hidden)]
    #[inline]
    pub const fn term(self, measured: GpuTerm, budget: Duration) -> GpuTerm {
        match self {
            Self::Measured => measured,
            Self::Budget => GpuTerm::Fixed(budget),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_cost_sources_parse() {
        assert_eq!(
            GpuCostSource::parse("measured"),
            Some(GpuCostSource::Measured)
        );
        assert_eq!(
            GpuCostSource::parse(" budget\n"),
            Some(GpuCostSource::Budget)
        );
        assert_eq!(GpuCostSource::parse("p95"), None);
        assert_eq!(GpuCostSource::default(), GpuCostSource::Measured);
    }

    #[test]
    fn an_unset_or_unknown_value_measures() {
        assert_eq!(GpuCostSource::from_value(None), GpuCostSource::Measured);
        assert_eq!(
            GpuCostSource::from_value(Some("p95")),
            GpuCostSource::Measured
        );
        assert_eq!(
            GpuCostSource::from_value(Some("budget")),
            GpuCostSource::Budget
        );
    }

    #[test]
    fn the_budget_arm_takes_the_budget_whatever_was_measured() {
        let budget = Duration::from_micros(2_500);
        for measured in [
            GpuTerm::Measured,
            GpuTerm::Fixed(Duration::from_micros(500)),
            GpuTerm::Fixed(Duration::from_millis(8)),
        ] {
            assert_eq!(
                GpuCostSource::Budget.term(measured, budget),
                GpuTerm::Fixed(budget),
                "the A/B arm pins g to the budget"
            );
            assert_eq!(GpuCostSource::Measured.term(measured, budget), measured);
        }
    }
}
