//! Performance metrics and instrumentation for kui.
//!
//! This module provides lightweight observability for rebuild/layout/render
//! phases. Metrics are collected per-frame and can be used for profiling
//! and debugging.
//!
//! **Note**: Metrics collection is gated behind the `metrics` feature flag.
//! Without the feature, all metric operations are no-ops with zero overhead.
//!
//! # Enabling metrics
//!
//! ```toml
//! kui = { version = "0.1", features = ["metrics"] }
//! ```
//!
//! # Usage
//!
//! ```ignore
//! use kui::metrics::{reset_metrics, collect_metrics};
//!
//! // At frame start
//! reset_metrics();
//!
//! // ... frame processing ...
//!
//! let metrics = collect_metrics();
//! println!("Rebuilds: {}", metrics.rebuild_count);
//! ```
//!
//! Render-thread present-submission metrics use a separate collector-lifetime epoch:
//! [`reset_metrics`] never clears it. [`collect_metrics`] exposes its coherent
//! scalar summary cheaply; capture [`collect_present_submission_metrics`] only at
//! interval boundaries when fixed histograms are needed.
//! The timed boundary ends when `wgpu::Queue::present` returns after scheduling;
//! WGPU exposes no portable display-completion feedback.
//!
//! # Layout
//!
//! - [`reasons`]: `LayoutCacheMissReason` enum + bitmask helpers.
//! - [`frame_metrics`]: the `FrameMetrics` snapshot struct.
//! - [`collector`]: the global `MetricsCollector` with feature-gated
//!   atomic counters, plus the `metrics() / reset_metrics() /
//!   collect_metrics() / collect_present_submission_metrics()` entry points.
//!
//! KUI v2 V0 per-window frame instrumentation. These modules are compiled
//! only with `metrics`; `gpu-timing` adds GPU main-pass times:
//!
//! - `frame_timings`: `FrameTimings` records (12 UI and render stage stamps,
//!   consumed input, outcome, presented time and its provenance) on a
//!   process-wide `timing_epoch`.
//! - `frame_timings_ring`: the allocation-free per-window `FrameTimingsRing`.
//! - `link_slots`: the `LinkSlotAccountant` (demanded, produced, presented
//!   and missed slots).
//! - `input_latency`: `InputSpan` and the input→present / input→presented
//!   histograms (the 11535e84 probe, restored as data).
//! - `gpu_timing`: `GpuFrameTiming` and pass-label helpers. With
//!   `gpu-timing`, main passes are sampled, at most one timed frame in
//!   flight, and each result is amended into its ring record frames later.
//! - `window_timings`: the `WindowTimings` hub and the `window_timings`
//!   registry keyed by `WindowSessionId`.
//!
//! The instrumentation is write-only: no stamp or counter feeds gating,
//! pacing or scheduling. Points that are easy to misread:
//!
//! - **Epoch.** `EventTimestamp::now` pins `timing_epoch` before it reads
//!   the clock, so no input stamp precedes the epoch.
//! - **Encoded stamp.** `FrameStage::Encoded` is taken after
//!   `CommandEncoder::finish` returns. wgpu-core does the real encode inside
//!   `finish`, so `Encoded`→`Submitted` is `Queue::submit` alone.
//! - **Render stamps.** The render thread reads its stage instants from
//!   `kui::graphics::RenderStageStamps`, returned in `SurfaceFrameOutcome`.
//!   The struct is `#[non_exhaustive]` because its fields exist only with
//!   `metrics`: code outside KUI builds it with `RenderStageStamps::new` or
//!   `Default`, never with a struct literal.
//! - **Input fold.** When the latest-wins mailbox displaces a frame before
//!   the render thread dequeues it, the displaced frame's consumed input is
//!   folded into the frame that displaced it, the frame that shows it. The
//!   counts add, the oldest input is the earlier of the two, and the
//!   survivor keeps its own newest input unless it consumed none. The
//!   displaced record is committed as `Overwritten` with its input
//!   unchanged, so input totals over a ring batch skip `Overwritten`
//!   records. Only `Submitted` records feed the input-latency histograms.
//! - **Link-slot demand.** Demand is ADR-047's "pending content or
//!   unprocessed input", noted where it arises: redraw-requesting input at
//!   its dequeue, a ticker that became due while the produce loop slept, the
//!   clean-frame gate's render-forcing inputs at a wake, and content already
//!   pending after a publish. `needs_render` alone is not demand. V0 has no
//!   lanes, so it approximates ADR-047's fired-lane rule: a tick produced
//!   content when the dirty registry's mark generation (a counter that exists
//!   only with `metrics`) advanced across `handle_begin_frame`. That lane
//!   stays demanded from the frame's start
//!   (`WindowTimings::note_produced_keeping_demand`) until a later wake
//!   produces or clean-skips, or is released at the publish when no wake
//!   will follow. An occluded window demands nothing.
//! - **Known errors of that rule.** They are listed with their review
//!   measurements in `app/window_task.rs`, in the link-slot demand block.
//!   - Demand counts at any point in a slot, so a feed-driven window
//!     over-reads `slots_missed` (a 20/s feed reads 8 missed against a
//!     truth of 2).
//!   - A throttled paint-marking ticker (10 Hz) reads about 3.2 spurious
//!     misses a second.
//!   - A present that lands after its produce slot closed adds one miss
//!     (`late_presents` counts it). Read hitches from the present-interval
//!     distribution in the ring, and `slots_missed` for demand-miss rates.
//!   - A lane that stops producing content adds at most one miss per end.
//!   - A passive layout-affecting ticker reads as demand.
//!   - A mark from another thread that lands during the tick counts as the
//!     tick's.
//!   - The render thread can commit a present between the publish and the
//!     post-publish demand note. The slots up to that commit then
//!     undercount pending content, or overcount a released lane, by at most
//!     ceil(present latency / refresh interval) slots each time.

mod collector;
mod frame_metrics;
#[cfg(feature = "metrics")]
mod frame_timings;
#[cfg(feature = "metrics")]
mod frame_timings_ring;
#[cfg(feature = "metrics")]
mod gpu_timing;
#[cfg(feature = "metrics")]
mod input_latency;
mod latency_histogram;
#[cfg(feature = "metrics")]
mod link_slots;
mod reasons;
#[cfg(feature = "metrics")]
mod window_timings;

#[cfg(test)]
mod tests;

pub use collector::{
    MetricsCollector, collect_metrics, collect_present_submission_metrics, metrics, reset_metrics,
};
pub use frame_metrics::FrameMetrics;
#[cfg(feature = "metrics")]
pub use frame_timings::{
    FRAME_STAGE_COUNT, FrameOutcome, FrameStage, FrameTimings, InputLatency, PresentedSource,
    instant_from_stamp_ns, stamp_ns, timing_epoch,
};
#[cfg(feature = "metrics")]
pub use frame_timings_ring::{
    DEFAULT_FRAME_TIMINGS_CAPACITY, FrameTimingsRing, GPU_AMEND_SCAN, RingRead,
};
#[cfg(feature = "metrics")]
pub use gpu_timing::{
    GpuFrameTiming, GpuTimingStatus, gpu_pass_label, parse_gpu_pass_label, summarize_pass_ranges,
};
#[cfg(feature = "metrics")]
pub use input_latency::{InputLatencyHistograms, InputSpan};
pub use latency_histogram::{
    FRAME_LATENCY_HISTOGRAM_BUCKETS, FrameLatencyHistogram, PresentSubmissionInterval,
    PresentSubmissionMetrics,
};
#[cfg(feature = "metrics")]
pub use link_slots::{DEFAULT_SLOT_PERIOD, LinkSlotAccountant, LinkSlotCounters, SLOT_CLOSE_LAG};
pub use reasons::{LayoutCacheMissReason, LayoutCacheMissReasons};
#[cfg(feature = "metrics")]
pub use window_timings::{
    WindowTimings, WindowTimingsRegistration, register_window_timings, window_timings,
    window_timings_sessions,
};
