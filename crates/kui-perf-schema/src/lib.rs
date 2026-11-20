//! Versioned performance documents for KUI (KUI v2 V0).
//!
//! This crate owns the Criterion gate's documents: `BenchBaseline`, the
//! committed baseline that `cargo perfcheck` compares against, and the
//! exact `[alloc-totals]` record that the benches print.
//!
//! Rules (audit findings QA-01 to QA-04 and PERF-34):
//!
//! - Missing is never zero. Every measured quantity is a `Metric`, either
//!   `measured` or `not_captured` with a closed `NotCapturedReason`. No
//!   field has a serde default, so an absent key fails to parse.
//! - Allocation totals are exact integers with an iteration count, and
//!   rates compare by integer cross-multiplication.
//! - Every document carries `CaptureIdentity` provenance. Comparability is
//!   decided by explicit field matches that fail closed on unknown values.
//! - Parsing validates a document before it can be compared, and
//!   `write_json_atomic` replaces files in one rename.
//!
//! The crate depends only on serde, serde_json and thiserror, never on
//! wgpu, so `kui-perfcheck` stays a light binary.

mod alloc;
mod bench;
mod error;
mod identity;
mod io;
mod metric;

pub use alloc::{
    ALLOC_TOTALS_PREFIX, AllocCounter, AllocTotals, LEGACY_ALLOC_BUDGET_PREFIX, compare_rates,
    format_alloc_totals_line, parse_alloc_totals_line,
};
pub use bench::{
    AllocGate, BENCH_BASELINE_DOCUMENT, BenchBaseline, BenchComparison, BenchObservation,
    BenchRecord, BenchRow, BenchSelection, BenchVerdict, CompareOptions, CounterDelta,
    EntryIdentity, UpdatePlan, WallDelta, apply_bench_update, compare_benches,
    parse_bench_baseline,
};
pub use error::SchemaError;
pub use identity::{
    CALIBRATION_ID_ENV, CaptureIdentity, GpuAdapterIdentity, IdentityMismatch, RustcVersion,
    UNKNOWN, calibration_id_from_env, describe_mismatches, parse_cpuinfo_model,
    parse_rustc_verbose,
};
pub use io::write_json_atomic;
pub use metric::{Metric, NotCapturedReason};

/// Version of every document this crate reads and writes.
pub const SCHEMA_VERSION: u32 = 1;
