//! Devtools present-mode override for the owner's present-mode A/B
//! (V1-D15).

use wgpu::PresentMode;

/// A forced present configuration, read once per window surface from
/// [`PresentModeOverride::ENV`] in devtools builds.
///
/// The A/B compares production (no override: `LowLatency` presents
/// Immediate where the window presents at a variable rate, at
/// [`crate::window::LatencyProfile::frame_latency`]) with the two candidates
/// below. Its verdict waits for presentedTime (owner decision 7), and the
/// ProMotion hold is not built until then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentModeOverride {
    /// Immediate at frame latency 1. Sitting 2 (2026-11-18) measured this
    /// arm and made it the production configuration where the window
    /// presents at a variable rate; it still forces Immediate on displays
    /// where production presents with Fifo.
    Immediate,
    /// Fifo at frame latency 1 with link pacing: GPUI's configuration and
    /// ADR-047 O4's fallback.
    FifoLatency1,
}

impl PresentModeOverride {
    /// The environment variable naming the override: `immediate` or
    /// `fifo_latency1`.
    pub const ENV: &'static str = "KUI_PRESENT_MODE_OVERRIDE";

    /// Parse an [`Self::ENV`] value.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "immediate" => Some(Self::Immediate),
            "fifo_latency1" => Some(Self::FifoLatency1),
            _ => None,
        }
    }

    /// The override [`Self::ENV`] names, if it is set. An unrecognised value
    /// is ignored with a warning.
    pub fn from_env() -> Option<Self> {
        let value = std::env::var(Self::ENV).ok()?;
        let parsed = Self::parse(&value);
        if parsed.is_none() {
            tracing::warn!(
                %value,
                "{} must be `immediate` or `fifo_latency1`; ignoring it",
                Self::ENV
            );
        }
        parsed
    }

    /// The present mode and `desired_maximum_frame_latency` this override
    /// forces.
    pub const fn present_config(self) -> (PresentMode, u32) {
        match self {
            Self::Immediate => (PresentMode::Immediate, 1),
            Self::FifoLatency1 => (PresentMode::Fifo, 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_values_parse_and_force_latency_one() {
        assert_eq!(
            PresentModeOverride::parse("immediate"),
            Some(PresentModeOverride::Immediate)
        );
        assert_eq!(
            PresentModeOverride::parse(" fifo_latency1\n"),
            Some(PresentModeOverride::FifoLatency1)
        );
        assert_eq!(PresentModeOverride::parse("mailbox"), None);
        assert_eq!(
            PresentModeOverride::Immediate.present_config(),
            (PresentMode::Immediate, 1)
        );
        assert_eq!(
            PresentModeOverride::FifoLatency1.present_config(),
            (PresentMode::Fifo, 1)
        );
    }
}
