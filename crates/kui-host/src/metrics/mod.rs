//! Frame-timing records, latency histograms, input-stamp counts and the
//! process startup timeline.
//!
//! The per-frame records are compiled only with the `metrics` feature; the
//! histograms and the startup timeline always.

#[cfg(feature = "metrics")]
pub mod frame_timings_ring;
#[cfg(feature = "metrics")]
pub mod gpu_timing;
#[cfg(feature = "metrics")]
pub mod input_latency;
#[cfg(feature = "metrics")]
pub mod input_stamps;
pub mod latency_histogram;
#[cfg(feature = "metrics")]
pub mod link_slots;
pub mod startup;
#[cfg(feature = "metrics")]
pub mod window_timings;

#[cfg(feature = "metrics")]
pub use frame_timings_ring::{
    DEFAULT_FRAME_TIMINGS_CAPACITY, FrameTimingsRing, GPU_AMEND_SCAN, RingRead,
};
#[cfg(feature = "metrics")]
pub use gpu_timing::{
    GpuTimingStatus, gpu_pass_label, parse_gpu_pass_label, summarize_pass_ranges,
};
#[cfg(feature = "metrics")]
pub use input_latency::{InputLatencyHistograms, InputSpan};
#[cfg(feature = "metrics")]
pub(crate) use input_stamps::note_input_stamp;
#[cfg(feature = "metrics")]
pub use input_stamps::{InputStampCounts, input_stamp_counts};
pub use latency_histogram::{
    FRAME_LATENCY_HISTOGRAM_BUCKETS, FrameLatencyHistogram, PresentSubmissionInterval,
    PresentSubmissionMetrics,
};
#[cfg(feature = "metrics")]
pub use link_slots::{DEFAULT_SLOT_PERIOD, LinkSlotAccountant, LinkSlotCounters, SLOT_CLOSE_LAG};

/// Counts how an input event was stamped (OS time or receive time); a no-op
/// without `metrics`.
#[cfg(not(feature = "metrics"))]
#[inline]
pub(crate) const fn note_input_stamp(_os: bool) {}
