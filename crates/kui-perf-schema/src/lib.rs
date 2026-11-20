//! Versioned performance documents for KUI (KUI v2 V0).
//!
//! This crate owns every performance document that crosses a process
//! boundary:
//!
//! - `AppReport`: one whole-frame run. `kui-perf-harness` and `kui-canary`
//!   wrote it and `cargo perfcheck app` gated it; HC-2 deleted both
//!   writers and F-106 removed the gate, so only this crate's own tests
//!   use it now.
//! - `BenchBaseline`: the committed baseline of the Criterion gate, plus
//!   the exact `[alloc-totals]` record that the benches print.
//!
//! Rules (audit findings QA-01 to QA-04 and PERF-34):
//!
//! - Missing is never zero. Every measured quantity is a `Metric`, either
//!   `measured` or `not_captured` with a closed `NotCapturedReason`. No
//!   field has a serde default, so an absent key fails to parse, with four
//!   exceptions for documents written before the field existed, which must
//!   stay readable without a `SCHEMA_VERSION` change. On `AppReport`, an
//!   absent `startup` reads as `not_captured` (`stage_not_stamped`) and an
//!   absent `compiles` as zero counts. In `FrameTimingsSection`, an absent
//!   `presented` reads as `not_captured` (`driver_lacks_measurement`), and
//!   an absent `presented_source.drawable_missing` as 0: no reading could
//!   be missing before readings existed. Those two are the places an absent
//!   key reads as zero.
//! - Populations are explicit. A `Distribution` carries its sample count,
//!   and an empty population cannot be written as zeros.
//! - Allocation totals are exact integers with an iteration count, and
//!   rates compare by integer cross-multiplication.
//! - Every document carries `CaptureIdentity` provenance. Comparability is
//!   decided by explicit field matches that fail closed on unknown values.
//! - Parsing validates a document before it can be compared, and
//!   `write_json_atomic` replaces files in one rename.
//!
//! The crate depends on serde only, never on `kui` or wgpu, so
//! `kui-perfcheck` stays a light binary. The FrameTimings mirror types are
//! no longer pinned against `kui_frame::timings`: the parity tests lived in
//! `kui-perf-harness`, which HC-2 deleted.

mod alloc;
mod app;
mod bench;
mod conditions;
mod error;
mod frame_timings;
mod identity;
mod io;
mod metric;
mod startup;

pub use alloc::{
    ALLOC_TOTALS_PREFIX, AllocCounter, AllocTotals, LEGACY_ALLOC_BUDGET_PREFIX, compare_rates,
    format_alloc_totals_line, parse_alloc_totals_line,
};
pub use app::{
    APP_REPORT_DOCUMENT, AnimationTotals, AppReport, CacheTotals, DeliverySection, DriverMode,
    TextCounters, parse_app_report,
};
pub use bench::{
    AllocGate, BENCH_BASELINE_DOCUMENT, BenchBaseline, BenchComparison, BenchObservation,
    BenchRecord, BenchRow, BenchSelection, BenchVerdict, CompareOptions, CounterDelta,
    EntryIdentity, UpdatePlan, WallDelta, apply_bench_update, compare_benches,
    parse_bench_baseline,
};
pub use conditions::{
    PowerMode, PowerSource, PresentModeName, RunConditions, parse_load_average_milli,
    parse_pmset_power_mode, parse_pmset_power_source,
};
pub use error::SchemaError;
pub use frame_timings::{
    FRAME_SPAN_STAGES, FRAME_STAGE_NAMES, FrameOutcomeCounts, FrameSpans, FrameTimingsSection,
    GpuTimingSection, GpuTimingState, InputLatencySection, LinkSlotSection, PresentedSourceCounts,
    PresentedTimeSection, REPLACED_FRAME_SPAN_STAGES, RefreshCount, SignedDistribution,
};
pub use identity::{
    AllocatorMode, CALIBRATION_ID_ENV, CaptureIdentity, FrameBoundary, GpuAdapterIdentity,
    IdentityMismatch, Instrumentation, RustcVersion, UNKNOWN, calibration_id_from_env,
    describe_mismatches, parse_cpuinfo_model, parse_rustc_verbose,
};
pub use io::write_json_atomic;
pub use metric::{Distribution, Metric, NotCapturedReason};
pub use startup::{CompileCounts, StartupStamp, StartupTimeline};

/// Version of every document this crate reads and writes.
pub const SCHEMA_VERSION: u32 = 1;
