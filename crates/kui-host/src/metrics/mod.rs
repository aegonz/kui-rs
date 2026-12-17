//! Frame-timing records, input-latency histograms, input-stamp counts and
//! pace counts, all compiled only with the `metrics` feature.
//!
//! The pace counts are kui-frame's `pace_counters`: the present call wait's
//! lateness and spin, and the link thread's spins, fire lateness and timed
//! waits' overshoot.

#[cfg(feature = "metrics")]
pub mod frame_timings_ring;
#[cfg(feature = "metrics")]
pub mod input_latency;
#[cfg(feature = "metrics")]
pub mod input_stamps;
#[cfg(feature = "metrics")]
pub mod latency_histogram;
#[cfg(feature = "metrics")]
pub mod window_timings;

#[cfg(feature = "metrics")]
pub use frame_timings_ring::FrameTimingsRing;
#[cfg(feature = "metrics")]
pub use input_latency::{InputLatencyHistograms, InputSpan};
#[cfg(feature = "metrics")]
pub(crate) use input_stamps::note_input_stamp;
#[cfg(feature = "metrics")]
pub use input_stamps::{InputStampCounts, input_stamp_counts};
#[cfg(feature = "metrics")]
pub use kui_frame::pace_counters::{
    BUCKETS as PACE_COUNTER_BUCKETS, DurationStats, PaceCounters, bucket_upper_ns, pace_counters,
};
#[cfg(feature = "metrics")]
pub use latency_histogram::{FRAME_LATENCY_HISTOGRAM_BUCKETS, FrameLatencyHistogram};

/// Counts how an input event was stamped (OS time or receive time); a no-op
/// without `metrics`.
#[cfg(not(feature = "metrics"))]
#[inline]
pub(crate) const fn note_input_stamp(_os: bool) {}

#[cfg(all(test, feature = "metrics"))]
mod tests {
    /// The pace counts serialize with every bucket of each series, as a
    /// list.
    #[test]
    fn the_pace_counts_serialize_with_every_bucket() {
        let value = serde_json::to_value(super::pace_counters()).expect("serialize");
        for series in [
            "pace_late",
            "pace_spun",
            "link_spin",
            "link_late_marked",
            "link_park_over",
        ] {
            let buckets = value[series]["buckets"].as_array().expect(series).len();
            assert_eq!(buckets, kui_frame::pace_counters::BUCKETS, "{series}");
        }
        assert!(value["link_nospin_marked"].is_u64());
    }
}
