//! Library API for the kui performance harness.
//!
//! The `kui-perf-harness` binary is one consumer; kui-canary registers its
//! own scenes against this library and reuses the offscreen/windowed
//! runners and the aggregator.
//!
//! Public surface:
//! - [`Scene`] trait — implement to describe a workload.
//! - [`run_offscreen`] / [`run_windowed`] — driver loops.
//! - [`aggregate()`] + [`ReportContext`] / [`FrameSample`] — reduction into a
//!   `kui_perf_schema::AppReport`, and [`write_report`] to persist it.
//! - [`frame_timings`] — FrameTimings summaries and the windowed
//!   `WindowTimingsReader` (KUI v2 V0 instrumentation).
//!
//! The binary's `--scene NAME` flag uses `all_scenes()` from this
//! library (which lists the built-in synthetic scenes). Downstream
//! binaries build their own `Vec<Arc<dyn Scene>>` and feed them
//! through their own CLI lookup.

pub mod aggregate;
pub mod frame_timings;
pub mod offscreen;
pub mod scene;
pub mod scenes;
pub mod windowed;

pub use aggregate::{
    FrameSample, ReportContext, aggregate, aggregate_with_present_submission_metrics,
    detect_allocator_mode, write_report, write_timeline_csv,
};
pub use offscreen::run as run_offscreen;
pub use scene::{Scene, all_scenes, find_scene};
pub use windowed::run as run_windowed;
