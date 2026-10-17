//! Devtools switch for the late latch's GPU stage cost (G-time).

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
        let Ok(value) = std::env::var(Self::ENV) else {
            return Self::Measured;
        };
        Self::parse(&value).unwrap_or_else(|| {
            tracing::warn!(
                %value,
                "{} must be `measured` or `budget`; using `measured`",
                Self::ENV
            );
            Self::Measured
        })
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
}
