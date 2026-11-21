//! Frame-timing records, input-latency histograms and input-stamp counts,
//! all compiled only with the `metrics` feature.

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
pub use frame_timings_ring::{FrameTimingsRing, GPU_AMEND_SCAN};
#[cfg(feature = "metrics")]
pub use input_latency::{InputLatencyHistograms, InputSpan};
#[cfg(feature = "metrics")]
pub(crate) use input_stamps::note_input_stamp;
#[cfg(feature = "metrics")]
pub use input_stamps::{InputStampCounts, input_stamp_counts};
#[cfg(feature = "metrics")]
pub use latency_histogram::{FRAME_LATENCY_HISTOGRAM_BUCKETS, FrameLatencyHistogram};

/// Counts how an input event was stamped (OS time or receive time); a no-op
/// without `metrics`.
#[cfg(not(feature = "metrics"))]
#[inline]
pub(crate) const fn note_input_stamp(_os: bool) {}
