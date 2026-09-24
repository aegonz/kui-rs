use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use super::curve::Curve;
use super::definition::AnimationSpecError;

/// Interpolation behaviour between two keyframes.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyframeInterpolation {
    /// Hold the previous waypoint until the next one's time, then snap.
    Hold,
    /// Linear interpolation between waypoints.
    Linear,
    /// Curved interpolation using an owned [`Curve`].
    Curved(Curve),
    /// Cubic Hermite interpolation with neighbouring-frame tangents.
    Cubic,
}

impl Default for KeyframeInterpolation {
    fn default() -> Self {
        Self::Curved(Curve::EaseInOut)
    }
}

/// One waypoint in a validated [`Keyframes`] track.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframe {
    /// Time offset from the start of the track.
    pub time: Duration,
    /// Normalized progress. Intermediate frames may reverse or overshoot.
    pub value: f32,
    /// Interpolation from the previous keyframe to this one.
    pub interpolation: KeyframeInterpolation,
}

impl Keyframe {
    /// Create a linearly interpolated keyframe.
    #[inline]
    pub const fn new(time: Duration, value: f32) -> Self {
        Self {
            time,
            value,
            interpolation: KeyframeInterpolation::Linear,
        }
    }

    /// Set the interpolation used to arrive at this keyframe.
    #[inline]
    #[must_use]
    pub fn interpolation(mut self, interpolation: KeyframeInterpolation) -> Self {
        self.interpolation = interpolation;
        self
    }
}

/// Validated immutable keyframe track.
///
/// Tracks begin at `(0, 0)`, end at value `1`, and retain the author's strict
/// time ordering. Clones share the immutable frame allocation.
#[derive(Debug, Clone, PartialEq)]
pub struct Keyframes {
    keyframes: Arc<[Keyframe]>,
}

impl Keyframes {
    /// Build a track without sorting or repairing malformed input.
    pub fn new(keyframes: Vec<Keyframe>) -> Result<Self, AnimationSpecError> {
        validate_keyframes(&keyframes)?;
        Ok(Self {
            keyframes: keyframes.into(),
        })
    }

    /// Build a linearly interpolated track from `(time, value)` pairs.
    pub fn linear(
        points: impl IntoIterator<Item = (Duration, f32)>,
    ) -> Result<Self, AnimationSpecError> {
        Self::new(
            points
                .into_iter()
                .map(|(time, value)| Keyframe::new(time, value))
                .collect(),
        )
    }

    /// Build a track with the same owned curve between every waypoint.
    pub fn curved(
        curve: Curve,
        points: impl IntoIterator<Item = (Duration, f32)>,
    ) -> Result<Self, AnimationSpecError> {
        Self::new(
            points
                .into_iter()
                .map(|(time, value)| {
                    Keyframe::new(time, value)
                        .interpolation(KeyframeInterpolation::Curved(curve.clone()))
                })
                .collect(),
        )
    }

    /// Total duration covered by the track.
    pub fn total_duration(&self) -> Duration {
        self.keyframes
            .last()
            .expect("validated keyframes contain at least two frames")
            .time
    }

    /// Frames in author order for the simulation compiler.
    pub(crate) fn frames(&self) -> &[Keyframe] {
        &self.keyframes
    }

    pub(crate) fn hash_structural<H: Hasher>(&self, state: &mut H) {
        self.keyframes.len().hash(state);
        for frame in self.keyframes.iter() {
            frame.time.hash(state);
            if frame.value == 0.0 {
                0_u32.hash(state);
            } else {
                frame.value.to_bits().hash(state);
            }
            match &frame.interpolation {
                KeyframeInterpolation::Hold => 0_u8.hash(state),
                KeyframeInterpolation::Linear => 1_u8.hash(state),
                KeyframeInterpolation::Curved(curve) => {
                    2_u8.hash(state);
                    curve.hash_structural(state);
                }
                KeyframeInterpolation::Cubic => 3_u8.hash(state),
            }
        }
    }

    /// Sample progress at elapsed time `t` using binary segment lookup.
    pub fn sample(&self, t: Duration) -> f64 {
        if t <= self.keyframes[0].time {
            return f64::from(self.keyframes[0].value);
        }
        if t >= self.total_duration() {
            return f64::from(
                self.keyframes
                    .last()
                    .expect("validated keyframes contain at least two frames")
                    .value,
            );
        }

        let next_index = self.keyframes.partition_point(|frame| frame.time <= t);
        let prev_index = next_index - 1;
        let prev = &self.keyframes[prev_index];
        let next = &self.keyframes[next_index];
        let segment_duration = (next.time - prev.time).as_secs_f64();
        let local_t = (t - prev.time).as_secs_f64() / segment_duration;

        match &next.interpolation {
            KeyframeInterpolation::Hold => f64::from(prev.value),
            KeyframeInterpolation::Linear => interpolate(prev.value, next.value, local_t),
            KeyframeInterpolation::Curved(curve) => {
                interpolate(prev.value, next.value, curve.sample(local_t))
            }
            KeyframeInterpolation::Cubic => self.sample_cubic(prev_index, next_index, local_t),
        }
    }

    fn sample_cubic(&self, prev_index: usize, next_index: usize, local_t: f64) -> f64 {
        let prev = &self.keyframes[prev_index];
        let next = &self.keyframes[next_index];
        let segment_duration = (next.time - prev.time).as_secs_f64();
        let m0 = self.tangent_at(prev_index) * segment_duration;
        let m1 = self.tangent_at(next_index) * segment_duration;

        let t2 = local_t * local_t;
        let t3 = t2 * local_t;
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + local_t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;

        h00 * f64::from(prev.value) + h10 * m0 + h01 * f64::from(next.value) + h11 * m1
    }

    pub(crate) fn tangent_at(&self, index: usize) -> f64 {
        if index == 0 {
            return slope_between(&self.keyframes[0], &self.keyframes[1]);
        }
        if index == self.keyframes.len() - 1 {
            return slope_between(&self.keyframes[index - 1], &self.keyframes[index]);
        }
        slope_between(&self.keyframes[index - 1], &self.keyframes[index + 1])
    }
}

fn interpolate(start: f32, end: f32, progress: f64) -> f64 {
    f64::from(start) + (f64::from(end) - f64::from(start)) * progress
}

fn slope_between(start: &Keyframe, end: &Keyframe) -> f64 {
    (f64::from(end.value) - f64::from(start.value)) / (end.time - start.time).as_secs_f64()
}

fn validate_keyframes(keyframes: &[Keyframe]) -> Result<(), AnimationSpecError> {
    if keyframes.len() < 2 {
        return Err(AnimationSpecError::TooFewKeyframes);
    }
    if keyframes.iter().any(|frame| !frame.value.is_finite()) {
        return Err(AnimationSpecError::NonFiniteParameter("keyframe value"));
    }
    if keyframes[0].time != Duration::ZERO || keyframes[0].value != 0.0 {
        return Err(AnimationSpecError::KeyframeMustStartAtZero);
    }
    for (index, pair) in keyframes.windows(2).enumerate() {
        if pair[1].time <= pair[0].time {
            return Err(AnimationSpecError::KeyframeTimesNotStrictlyIncreasing {
                index: index + 1,
            });
        }
    }
    if keyframes
        .last()
        .expect("keyframes contain at least two frames")
        .value
        != 1.0
    {
        return Err(AnimationSpecError::KeyframeMustEndAtOne);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_reject_empty_and_single_frame_tracks() {
        assert!(Keyframes::new(Vec::new()).is_err());
        assert!(Keyframes::new(vec![Keyframe::new(Duration::ZERO, 0.0)]).is_err());
    }

    #[test]
    fn keyframes_reject_duplicate_and_unsorted_times() {
        assert!(Keyframes::linear([(Duration::ZERO, 0.0), (Duration::ZERO, 1.0)]).is_err());
        assert!(
            Keyframes::linear([
                (Duration::ZERO, 0.0),
                (Duration::from_millis(20), 0.5),
                (Duration::from_millis(10), 1.0),
            ])
            .is_err()
        );
    }

    #[test]
    fn keyframes_reject_non_finite_values() {
        assert!(
            Keyframes::linear([
                (Duration::ZERO, 0.0),
                (Duration::from_millis(100), f32::NAN),
                (Duration::from_millis(200), 1.0),
            ])
            .is_err()
        );
    }

    #[test]
    fn keyframes_require_zero_start_and_unit_terminal_value() {
        assert!(
            Keyframes::linear([(Duration::ZERO, 0.1), (Duration::from_millis(100), 1.0),]).is_err()
        );
        assert!(
            Keyframes::linear([
                (Duration::from_millis(1), 0.0),
                (Duration::from_millis(100), 1.0),
            ])
            .is_err()
        );
        assert!(
            Keyframes::linear([(Duration::ZERO, 0.0), (Duration::from_millis(100), 0.9),]).is_err()
        );
    }

    #[test]
    fn keyframes_accept_intermediate_overshoot() {
        let track = Keyframes::linear([
            (Duration::ZERO, 0.0),
            (Duration::from_millis(100), 1.4),
            (Duration::from_millis(200), 1.0),
        ])
        .unwrap();
        assert_eq!(track.sample(Duration::from_millis(100)), f64::from(1.4_f32));
    }

    #[test]
    fn linear_track_samples_segment_endpoints() {
        let track = Keyframes::linear([
            (Duration::ZERO, 0.0),
            (Duration::from_millis(100), 0.5),
            (Duration::from_millis(200), 1.0),
        ])
        .unwrap();

        assert_eq!(track.sample(Duration::ZERO), 0.0);
        assert!((track.sample(Duration::from_millis(50)) - 0.25).abs() < 1e-4);
        assert!((track.sample(Duration::from_millis(150)) - 0.75).abs() < 1e-4);
        assert_eq!(track.sample(Duration::from_millis(200)), 1.0);
        assert_eq!(track.sample(Duration::from_millis(500)), 1.0);
    }

    #[test]
    fn hold_interpolation_snaps_at_next_time_without_repair() {
        let track = Keyframes::new(vec![
            Keyframe::new(Duration::ZERO, 0.0),
            Keyframe::new(Duration::from_millis(100), 1.0)
                .interpolation(KeyframeInterpolation::Hold),
        ])
        .unwrap();
        assert_eq!(track.sample(Duration::from_millis(50)), 0.0);
        assert_eq!(track.sample(Duration::from_millis(100)), 1.0);
    }

    #[test]
    fn cubic_interpolation_smooths_through_waypoints() {
        let track = Keyframes::new(vec![
            Keyframe::new(Duration::ZERO, 0.0),
            Keyframe::new(Duration::from_millis(100), 0.8)
                .interpolation(KeyframeInterpolation::Cubic),
            Keyframe::new(Duration::from_millis(200), 1.0)
                .interpolation(KeyframeInterpolation::Cubic),
        ])
        .unwrap();
        let mid = track.sample(Duration::from_millis(150));
        assert!((0.8..=1.0).contains(&mid), "got {mid}");
    }

    #[test]
    fn cubic_interpolation_has_continuous_velocity_across_unequal_segments() {
        let waypoint = Duration::from_millis(100);
        let delta = Duration::from_micros(10);
        let track = Keyframes::new(vec![
            Keyframe::new(Duration::ZERO, 0.0),
            Keyframe::new(waypoint, 0.2).interpolation(KeyframeInterpolation::Cubic),
            Keyframe::new(Duration::from_millis(400), 1.0)
                .interpolation(KeyframeInterpolation::Cubic),
        ])
        .unwrap();

        let at_waypoint = track.sample(waypoint);
        let left_velocity = (at_waypoint - track.sample(waypoint - delta)) / delta.as_secs_f64();
        let right_velocity = (track.sample(waypoint + delta) - at_waypoint) / delta.as_secs_f64();
        assert!(
            (left_velocity - right_velocity).abs() < 0.01,
            "left {left_velocity}, right {right_velocity}"
        );
    }

    #[test]
    fn curved_tracks_own_their_curve() {
        let curve = Curve::interval(0.2, 0.8, Curve::EaseInOut).unwrap();
        let track = Keyframes::curved(
            curve,
            [(Duration::ZERO, 0.0), (Duration::from_millis(100), 1.0)],
        )
        .unwrap();
        assert!(track.sample(Duration::from_millis(50)).is_finite());
    }

    #[test]
    fn elastic_curves_preserve_exact_internal_keyframes() {
        for interpolation in [
            KeyframeInterpolation::Curved(Curve::ElasticIn),
            KeyframeInterpolation::Curved(Curve::ElasticOut),
            KeyframeInterpolation::Curved(Curve::ElasticInOut),
        ] {
            let exact_value = 0.25_f32;
            let track = Keyframes::new(vec![
                Keyframe::new(Duration::ZERO, 0.0),
                Keyframe::new(Duration::from_millis(100), exact_value),
                Keyframe::new(Duration::from_millis(200), 0.75).interpolation(interpolation),
                Keyframe::new(Duration::from_millis(300), 1.0),
            ])
            .unwrap();

            assert_eq!(
                track.sample(Duration::from_millis(100)),
                f64::from(exact_value)
            );
        }
    }

    #[test]
    fn extreme_linear_and_curved_midpoints_do_not_overflow() {
        for interpolation in [
            KeyframeInterpolation::Linear,
            KeyframeInterpolation::Curved(Curve::Linear),
        ] {
            let track = Keyframes::new(vec![
                Keyframe::new(Duration::ZERO, 0.0),
                Keyframe::new(Duration::from_secs(1), -f32::MAX),
                Keyframe::new(Duration::from_secs(3), f32::MAX).interpolation(interpolation),
                Keyframe::new(Duration::from_secs(4), 1.0),
            ])
            .unwrap();

            assert_eq!(track.sample(Duration::from_secs(2)), 0.0);
        }
    }

    #[test]
    fn extreme_cubic_tangents_and_samples_do_not_overflow() {
        let track = Keyframes::new(vec![
            Keyframe::new(Duration::ZERO, 0.0),
            Keyframe::new(Duration::from_secs(1), -f32::MAX),
            Keyframe::new(Duration::from_secs(2), 0.0).interpolation(KeyframeInterpolation::Cubic),
            Keyframe::new(Duration::from_secs(3), f32::MAX)
                .interpolation(KeyframeInterpolation::Cubic),
            Keyframe::new(Duration::from_secs(4), 1.0),
        ])
        .unwrap();

        assert_eq!(track.tangent_at(2), f64::from(f32::MAX));
        let sample = track.sample(Duration::from_millis(2_500));
        assert!(sample.is_finite(), "cubic sample overflowed: {sample}");
        assert!(
            sample > f64::from(f32::MAX) * 0.6,
            "unexpected cubic sample: {sample}"
        );
    }

    #[test]
    fn curved_extreme_overshoot_remains_finite_beyond_f32_range() {
        let track = Keyframes::new(vec![
            Keyframe::new(Duration::ZERO, 0.0),
            Keyframe::new(Duration::from_secs(1), -f32::MAX),
            Keyframe::new(Duration::from_secs(3), f32::MAX)
                .interpolation(KeyframeInterpolation::Curved(Curve::EaseOutBack)),
            Keyframe::new(Duration::from_secs(4), 1.0),
        ])
        .unwrap();

        let sample = track.sample(Duration::from_secs(2));
        assert!(sample.is_finite(), "curved overshoot overflowed: {sample}");
        assert!(
            sample > f64::from(f32::MAX),
            "curved overshoot was truncated: {sample}"
        );
    }

    #[test]
    fn cubic_extreme_overshoot_remains_finite_beyond_f32_range() {
        let track = Keyframes::new(vec![
            Keyframe::new(Duration::ZERO, 0.0),
            Keyframe::new(Duration::from_secs(1), f32::MAX),
            Keyframe::new(Duration::from_secs(2), f32::MAX)
                .interpolation(KeyframeInterpolation::Cubic),
            Keyframe::new(Duration::from_secs(3), -f32::MAX),
            Keyframe::new(Duration::from_secs(4), 1.0),
        ])
        .unwrap();

        let sample = track.sample(Duration::from_millis(1_500));
        assert!(sample.is_finite(), "cubic overshoot overflowed: {sample}");
        assert!(
            sample > f64::from(f32::MAX),
            "cubic overshoot was truncated: {sample}"
        );
    }

    #[test]
    fn segment_lookup_handles_one_hundred_thousand_frames() {
        const FRAME_COUNT: u64 = 100_000;
        let mut frames = Vec::with_capacity(FRAME_COUNT as usize);
        frames.push(Keyframe::new(Duration::ZERO, 0.0));
        for index in 1..FRAME_COUNT - 1 {
            frames.push(Keyframe::new(
                Duration::from_nanos(index),
                index as f32 / (FRAME_COUNT - 1) as f32,
            ));
        }
        frames.push(Keyframe::new(Duration::from_nanos(FRAME_COUNT - 1), 1.0));
        let track = Keyframes::new(frames).unwrap();
        assert_eq!(track.frames().len(), FRAME_COUNT as usize);
        let index = 73_421_u64;
        assert_eq!(
            track.sample(Duration::from_nanos(index)),
            f64::from(index as f32 / (FRAME_COUNT - 1) as f32)
        );
    }

    #[test]
    fn curved_keyframes_clone_deep_owned_curves_without_recursing() {
        const PROBE_ENV: &str = "KUI_DEEP_KEYFRAME_CURVE_CLONE_PROBE";
        if std::env::var_os(PROBE_ENV).is_some() {
            let mut curve = Curve::Linear;
            for _ in 0..100_000 {
                curve = Curve::flipped(curve);
            }
            let track = Keyframes::curved(
                curve,
                [(Duration::ZERO, 0.0), (Duration::from_millis(1), 1.0)],
            )
            .unwrap();
            let cloned = track.clone();
            assert_eq!(track, cloned);
            assert_eq!(track.sample(Duration::from_micros(500)), 0.5);
            assert!(!format!("{track:?}").is_empty());
            drop(track);
            drop(cloned);
            return;
        }

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "animation::keyframes::tests::curved_keyframes_clone_deep_owned_curves_without_recursing",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .status()
            .unwrap();
        assert!(
            status.success(),
            "deep keyframe clone probe failed: {status}"
        );
    }
}
