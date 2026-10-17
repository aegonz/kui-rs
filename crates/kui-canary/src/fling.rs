//! RS-07's fling: a 2 s trackpad fling at any sample rate (frame budget §5.3).
//!
//! A 200 ms direct phase at 1440 px/s, then an OS momentum tail released at
//! 7200 px/s that decays by 0.96 per 60 Hz frame (estimates of a brisk macOS
//! fling). The schedule is shaped in time, not in samples, so a 60 Hz T1
//! fling and a 120 Hz T3 fling move the content about the same 3250 px.

use std::time::Duration;

use kui::event::PointerMomentumPhase;
use kui_test::input::ScrollPhase;

/// One fling.
pub const FLING_LENGTH: Duration = Duration::from_secs(2);
/// The finger-down part, its start and end samples included.
pub const DIRECT_LENGTH: Duration = Duration::from_millis(200);
/// Direct-phase speed, px/s.
pub const DIRECT_VELOCITY: f64 = 1_440.0;
/// Tail speed at release, px/s.
pub const RELEASE_VELOCITY: f64 = 7_200.0;
/// Tail decay per 60 Hz frame.
pub const DECAY_PER_60HZ_FRAME: f64 = 0.96;
/// The frame `DECAY_PER_60HZ_FRAME` is defined over.
const REFERENCE_FRAME: Duration = Duration::from_micros(16_667);

/// Which way a fling moves the content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlingDirection {
    /// Toward higher row indices (negative deltas).
    LaterRows,
    /// Toward row 0 (positive deltas).
    EarlierRows,
}

impl FlingDirection {
    const fn sign(self) -> f64 {
        match self {
            Self::LaterRows => -1.0,
            Self::EarlierRows => 1.0,
        }
    }
}

/// One fling, sampled every `interval`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlingScript {
    interval: Duration,
    direction: FlingDirection,
    samples: u64,
    direct: u64,
}

impl FlingScript {
    /// A fling sampled every `interval`.
    ///
    /// # Panics
    ///
    /// If `interval` is zero or too long for a direct phase and a two-sample tail.
    pub fn new(interval: Duration, direction: FlingDirection) -> Self {
        assert!(!interval.is_zero(), "a fling needs a sample interval");
        let count =
            |length: Duration| (length.as_secs_f64() / interval.as_secs_f64()).round() as u64;
        let samples = count(FLING_LENGTH);
        let direct = count(DIRECT_LENGTH).max(3);
        assert!(
            samples >= direct + 2,
            "{interval:?} leaves no momentum tail"
        );
        Self {
            interval,
            direction,
            samples,
            direct,
        }
    }

    /// Samples in the fling.
    pub const fn samples(&self) -> u64 {
        self.samples
    }

    /// Time between samples.
    pub const fn interval(&self) -> Duration {
        self.interval
    }

    /// The phase at `sample`; `None` past the end.
    pub fn phase(&self, sample: u64) -> Option<ScrollPhase> {
        if sample >= self.samples {
            return None;
        }
        let sign = self.direction.sign();
        let phase = if sample == 0 {
            ScrollPhase::DirectStart
        } else if sample + 1 < self.direct {
            let step = DIRECT_VELOCITY * DIRECT_LENGTH.as_secs_f64() / (self.direct - 2) as f64;
            ScrollPhase::Direct {
                dx: 0.0,
                dy: (sign * step) as f32,
            }
        } else if sample + 1 == self.direct {
            ScrollPhase::DirectEnd
        } else {
            let k = sample - self.direct;
            let phase = if k == 0 {
                PointerMomentumPhase::Start
            } else if sample + 1 == self.samples {
                PointerMomentumPhase::End
            } else {
                PointerMomentumPhase::Update
            };
            let dt = self.interval.as_secs_f64();
            let frames = k as f64 * dt / REFERENCE_FRAME.as_secs_f64();
            ScrollPhase::Momentum {
                phase,
                dx: 0.0,
                dy: sign * RELEASE_VELOCITY * DECAY_PER_60HZ_FRAME.powf(frames) * dt,
            }
        };
        Some(phase)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::FRAME_DT;

    fn delta(phase: Option<ScrollPhase>) -> f64 {
        match phase {
            Some(ScrollPhase::Direct { dy, .. }) => f64::from(dy),
            Some(ScrollPhase::Momentum { dy, .. }) => dy,
            _ => 0.0,
        }
    }

    fn distance(script: &FlingScript) -> f64 {
        (0..script.samples())
            .map(|sample| delta(script.phase(sample)))
            .sum()
    }

    #[test]
    fn a_t1_fling_has_120_samples_with_a_200_ms_direct_phase() {
        let script = FlingScript::new(FRAME_DT, FlingDirection::LaterRows);
        assert_eq!(script.samples(), 120);
        assert_eq!(script.interval(), FRAME_DT);
        assert_eq!(script.phase(0), Some(ScrollPhase::DirectStart));
        assert_eq!(script.phase(11), Some(ScrollPhase::DirectEnd));
        let Some(ScrollPhase::Momentum {
            phase: PointerMomentumPhase::Start,
            dy,
            ..
        }) = script.phase(12)
        else {
            panic!("sample 12 starts the tail: {:?}", script.phase(12));
        };
        assert!((dy + 120.0).abs() < 0.01, "release sample {dy}");
        assert!(matches!(
            script.phase(119),
            Some(ScrollPhase::Momentum {
                phase: PointerMomentumPhase::End,
                ..
            })
        ));
        assert_eq!(script.phase(120), None);
        let direct: f64 = (1..11).map(|sample| delta(script.phase(sample))).sum();
        assert!((direct + 288.0).abs() < 0.01, "direct distance {direct}");
    }

    #[test]
    fn the_fling_distance_matches_at_60_and_120_hz() {
        let t1 = distance(&FlingScript::new(FRAME_DT, FlingDirection::LaterRows));
        let t3 = distance(&FlingScript::new(
            Duration::from_nanos(8_333_333),
            FlingDirection::LaterRows,
        ));
        let ratio = t1 / t3;
        assert!(
            (0.98..1.02).contains(&ratio),
            "{t1} px at 60 Hz against {t3} px at 120 Hz"
        );
        assert!(
            (-3_400.0..-3_100.0).contains(&t1),
            "a fling moves about 3250 px: {t1}"
        );
    }

    #[test]
    fn the_direction_sets_every_delta_sign() {
        for (direction, sign) in [
            (FlingDirection::LaterRows, -1.0),
            (FlingDirection::EarlierRows, 1.0),
        ] {
            let script = FlingScript::new(FRAME_DT, direction);
            assert!(distance(&script) * sign > 3_000.0, "{direction:?}");
            for sample in 0..script.samples() {
                let dy = delta(script.phase(sample));
                assert!(dy * sign >= 0.0, "{direction:?} sample {sample}: {dy}");
            }
        }
    }
}
