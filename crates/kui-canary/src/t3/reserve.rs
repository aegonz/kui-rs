//! The primary window's learned latch reserve in a windowed report.

use serde::{Deserialize, Serialize};

/// One (display, frame latency) key: m, its ceiling, the remembered
/// reserve miss m does not step down to, and the controller's counts
/// (`kui_frame::ReserveCounts`) since the window opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReserveKeyReading {
    pub display: u32,
    pub frame_latency: u32,
    /// The window was on this key when the interval ended.
    pub current: bool,
    pub reserve_ns: u64,
    pub ceiling_ns: u64,
    pub miss_level_ns: Option<u64>,
    pub steps_up: u64,
    pub steps_down: u64,
    pub reserve_misses: u64,
    pub cost_misses: u64,
    pub frames_at_ceiling: u64,
    pub oscillations: u64,
    pub stretch_frames: u64,
    pub compositor_misses: u64,
}

/// The learned reserve when the interval ended: the floor and every key,
/// none before the window's first exact presented reading.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReserveSection {
    pub floor_ns: u64,
    pub keys: Vec<ReserveKeyReading>,
}

fn ns(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

impl ReserveSection {
    /// The section of the window hub's reserve report.
    pub fn new(report: &kui_frame::ReserveReport) -> Self {
        let keys = report.entries.iter().flatten().map(|entry| {
            let counts = entry.counts();
            ReserveKeyReading {
                display: entry.key().display,
                frame_latency: entry.key().frame_latency,
                current: report.current == Some(entry.key()),
                reserve_ns: ns(entry.reserve()),
                ceiling_ns: ns(entry.ceiling()),
                miss_level_ns: entry.miss_level().map(ns),
                steps_up: counts.steps_up,
                steps_down: counts.steps_down,
                reserve_misses: counts.reserve_misses,
                cost_misses: counts.cost_misses,
                frames_at_ceiling: counts.frames_at_ceiling,
                oscillations: counts.oscillations,
                stretch_frames: counts.stretch_frames,
                compositor_misses: counts.compositor_misses,
            }
        });
        Self {
            floor_ns: ns(report.floor),
            keys: keys.collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui_frame::{ReserveController, ReserveKey};

    use super::*;

    #[test]
    fn the_section_names_each_key_and_the_current_one() {
        let mut controller = ReserveController::new();
        assert_eq!(ReserveSection::new(&controller.report()).keys, []);
        let period = Duration::from_nanos(8_333_333);
        controller.follow(
            ReserveKey {
                display: 1,
                frame_latency: 1,
            },
            period,
            None,
        );
        let fixture = Some(Duration::from_micros(2_250));
        controller.follow(
            ReserveKey {
                display: 2,
                frame_latency: 1,
            },
            period,
            fixture,
        );
        let section = ReserveSection::new(&controller.report());
        assert_eq!(section.floor_ns, 1_500_000);
        let keys: Vec<_> = section
            .keys
            .iter()
            .map(|k| (k.display, k.current, k.reserve_ns))
            .collect();
        assert_eq!(keys, [(1, false, 4_000_000), (2, true, 2_250_000)]);
    }
}
