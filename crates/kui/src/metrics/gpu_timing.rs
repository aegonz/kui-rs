//! GPU main-pass timing data (KUI v2 V0, `metrics`; filled by `gpu-timing`).

use std::ops::Range;

use serde::Serialize;

/// One frame's main-pass GPU timing, from pass-level timestamp writes.
///
/// Durations only: wgpu-profiler reports times in an undefined origin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GpuFrameTiming {
    /// The frame these passes belong to.
    pub frame_id: u64,
    /// Timed passes in the frame.
    pub pass_count: u32,
    /// Passes whose timestamps were missing or had `end <= begin`. On Apple
    /// Metal, resolving a frame's queries before the GPU has completed it
    /// reads a stale end value (`end < begin`). `gpu-timing` resolves only
    /// completed frames, so a nonzero count points at the driver.
    pub degenerate_pass_count: u32,
    /// Sum of valid pass durations.
    pub busy_ns: u64,
    /// First valid pass begin → last valid pass end.
    pub span_ns: u64,
}

impl GpuFrameTiming {
    /// True when at least one pass was timed and none was degenerate.
    pub const fn is_valid(&self) -> bool {
        self.pass_count > 0 && self.degenerate_pass_count == 0
    }
}

/// Whether GPU pass timing is active for a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[repr(u8)]
pub enum GpuTimingStatus {
    /// The `gpu-timing` feature is not compiled in.
    #[default]
    NotCompiled = 0,
    /// The device lacks `wgpu::Features::TIMESTAMP_QUERY`.
    Unsupported = 1,
    /// wgpu-profiler failed to initialise.
    InitFailed = 2,
    /// Main passes are timed.
    Active = 3,
}

impl GpuTimingStatus {
    /// Encode for atomic storage.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decode from [`Self::as_u8`]. Unknown values map to `NotCompiled`.
    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Unsupported,
            2 => Self::InitFailed,
            3 => Self::Active,
            _ => Self::NotCompiled,
        }
    }
}

const PASS_LABEL_PREFIX: &str = "kui.main#";

/// Profiler label for timed pass `pass_index` of frame `frame_id`. GPU
/// results arrive frames later, and the label maps them back to their record.
pub fn gpu_pass_label(frame_id: u64, pass_index: u32) -> String {
    format!("{PASS_LABEL_PREFIX}{frame_id}.{pass_index}")
}

/// Inverse of [`gpu_pass_label`].
pub fn parse_gpu_pass_label(label: &str) -> Option<(u64, u32)> {
    let (frame_id, pass_index) = label.strip_prefix(PASS_LABEL_PREFIX)?.split_once('.')?;
    Some((frame_id.parse().ok()?, pass_index.parse().ok()?))
}

/// Summarise one frame's pass time ranges, in seconds with an arbitrary
/// origin, as wgpu-profiler reports them. A pass with no range, or with
/// `end <= start`, counts as degenerate.
pub fn summarize_pass_ranges(
    frame_id: u64,
    ranges: impl IntoIterator<Item = Option<Range<f64>>>,
) -> GpuFrameTiming {
    let mut timing = GpuFrameTiming {
        frame_id,
        ..GpuFrameTiming::default()
    };
    let mut first_begin: Option<f64> = None;
    let mut last_end: Option<f64> = None;
    for range in ranges {
        timing.pass_count += 1;
        match range {
            Some(pass) if pass.end > pass.start => {
                timing.busy_ns += seconds_to_ns(pass.end - pass.start);
                first_begin = Some(first_begin.map_or(pass.start, |begin| begin.min(pass.start)));
                last_end = Some(last_end.map_or(pass.end, |end| end.max(pass.end)));
            }
            _ => timing.degenerate_pass_count += 1,
        }
    }
    if let (Some(begin), Some(end)) = (first_begin, last_end) {
        timing.span_ns = seconds_to_ns(end - begin);
    }
    timing
}

fn seconds_to_ns(seconds: f64) -> u64 {
    (seconds * 1e9).round().max(0.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_timing_status_round_trips_through_u8() {
        for status in [
            GpuTimingStatus::NotCompiled,
            GpuTimingStatus::Unsupported,
            GpuTimingStatus::InitFailed,
            GpuTimingStatus::Active,
        ] {
            assert_eq!(GpuTimingStatus::from_u8(status.as_u8()), status);
        }
        assert_eq!(GpuTimingStatus::from_u8(200), GpuTimingStatus::NotCompiled);
        assert_eq!(GpuTimingStatus::default(), GpuTimingStatus::NotCompiled);
    }

    #[test]
    fn a_frame_is_valid_only_with_passes_and_no_degenerate_ones() {
        let valid = GpuFrameTiming {
            frame_id: 1,
            pass_count: 2,
            degenerate_pass_count: 0,
            busy_ns: 900_000,
            span_ns: 1_000_000,
        };
        assert!(valid.is_valid());
        assert!(
            !GpuFrameTiming {
                degenerate_pass_count: 1,
                ..valid
            }
            .is_valid()
        );
        assert!(!GpuFrameTiming::default().is_valid());
    }

    #[test]
    fn pass_labels_round_trip_frame_and_pass_index() {
        let label = gpu_pass_label(42, 3);
        assert_eq!(label, "kui.main#42.3");
        assert_eq!(parse_gpu_pass_label(&label), Some((42, 3)));
        assert_eq!(parse_gpu_pass_label("kui.main#x.3"), None);
        assert_eq!(parse_gpu_pass_label("other#1.2"), None);
    }

    #[test]
    fn summaries_sum_valid_passes_and_count_degenerate_ones() {
        let timing = summarize_pass_ranges(
            7,
            [
                Some(1.0..1.0004),
                Some(1.0005..1.0005),
                Some(1.0006..1.001),
                None,
            ],
        );
        assert_eq!(timing.frame_id, 7);
        assert_eq!(timing.pass_count, 4);
        assert_eq!(timing.degenerate_pass_count, 2);
        assert_eq!(timing.busy_ns, 800_000);
        assert_eq!(timing.span_ns, 1_000_000);
        assert!(!timing.is_valid());

        let valid = summarize_pass_ranges(8, [Some(2.0..2.0003)]);
        assert!(valid.is_valid());
        assert_eq!(valid.busy_ns, 300_000);
    }
}
