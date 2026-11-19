//! Criterion gate documents: the committed baseline, run observations and
//! the union-of-keys comparison (QA-03, QA-04).
//!
//! A run is compared over every ID that `cargo bench -- --list` selected,
//! every ID the run emitted, and every ID in the baseline. A selected
//! benchmark without a record, a baseline entry whose benchmark no longer
//! exists, output for an unselected ID, and a retired ID that reappears
//! all fail; retiring an ID is an explicit update.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::SCHEMA_VERSION;
use crate::alloc::{AllocCounter, AllocTotals};
use crate::error::{
    SchemaError, check_schema_version, from_json_str, parse_json_value, require_schema_version,
};
use crate::identity::{CaptureIdentity, IdentityMismatch, describe_mismatches};
use crate::metric::{Metric, NotCapturedReason};

/// Document kind used in `BenchBaseline` errors.
pub const BENCH_BASELINE_DOCUMENT: &str = "bench baseline";

/// How a baseline entry's allocation totals gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllocGate {
    /// Any increase in any counter's rate fails.
    Exact,
    /// Increases are reported as drift. Used for wall-only entries and for
    /// entries whose totals differed between the two seed passes.
    Advisory,
}

/// Which capture produced a baseline entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryIdentity {
    /// The baseline's root identity (a full capture).
    Root,
    /// Its own identity (a partial update).
    Own(Box<CaptureIdentity>),
}

/// One benchmark's baseline.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchRecord {
    /// Criterion's median time per iteration, in ns; the bencher format
    /// prints the median.
    pub wall_ns_median: u64,
    /// Exact allocation totals, or `not_captured: wall_only_benchmark`.
    pub alloc: Metric<AllocTotals>,
    /// How `alloc` gates.
    pub alloc_gate: AllocGate,
    /// Which capture produced this entry.
    pub identity: EntryIdentity,
}

/// The Criterion gate's committed baseline.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchBaseline {
    /// `SCHEMA_VERSION`.
    pub schema_version: u32,
    /// Identity of the last full capture.
    pub identity: CaptureIdentity,
    /// Entries by Criterion benchmark ID.
    pub benches: BTreeMap<String, BenchRecord>,
    /// IDs retired on purpose; they must not reappear.
    pub retired: BTreeSet<String>,
}

impl BenchBaseline {
    /// Check the version, the IDs, allocation policies and the retired set.
    ///
    /// The version check matches `parse_bench_baseline`: 0 is `Malformed`,
    /// and any other value is a `Version` error that is never legacy.
    pub fn validate(&self) -> Result<(), SchemaError> {
        require_schema_version(self.schema_version, BENCH_BASELINE_DOCUMENT)?;
        if let Some(id) = self.retired.iter().find(|id| id.trim().is_empty()) {
            return Err(SchemaError::invalid(
                BENCH_BASELINE_DOCUMENT,
                format!("retired.{id:?}"),
                "a blank benchmark ID",
            ));
        }
        for (id, record) in &self.benches {
            let field = format!("benches.{id}");
            if id.trim().is_empty() {
                return Err(SchemaError::invalid(
                    BENCH_BASELINE_DOCUMENT,
                    format!("benches.{id:?}"),
                    "a blank benchmark ID",
                ));
            }
            if self.retired.contains(id) {
                return Err(SchemaError::invalid(
                    BENCH_BASELINE_DOCUMENT,
                    field,
                    "an ID cannot be both measured and retired",
                ));
            }
            match &record.alloc {
                Metric::Measured(totals) => totals.validate(BENCH_BASELINE_DOCUMENT, &field)?,
                Metric::NotCaptured(NotCapturedReason::WallOnlyBenchmark) => {
                    if record.alloc_gate == AllocGate::Exact {
                        return Err(SchemaError::invalid(
                            BENCH_BASELINE_DOCUMENT,
                            field,
                            "a wall-only entry cannot have an exact allocation gate",
                        ));
                    }
                }
                Metric::NotCaptured(reason) => {
                    return Err(SchemaError::invalid(
                        BENCH_BASELINE_DOCUMENT,
                        field,
                        format!(
                            "allocation totals may only be absent as wall_only_benchmark, not {reason:?}"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// The identity that produced `record`.
    pub fn entry_identity<'a>(&'a self, record: &'a BenchRecord) -> &'a CaptureIdentity {
        match &record.identity {
            EntryIdentity::Root => &self.identity,
            EntryIdentity::Own(identity) => identity,
        }
    }
}

/// Parse and validate a `BenchBaseline`.
pub fn parse_bench_baseline(json: &str) -> Result<BenchBaseline, SchemaError> {
    let value = parse_json_value(json, BENCH_BASELINE_DOCUMENT)?;
    check_schema_version(&value, BENCH_BASELINE_DOCUMENT)?;
    let baseline: BenchBaseline = from_json_str(json, BENCH_BASELINE_DOCUMENT)?;
    baseline.validate()?;
    Ok(baseline)
}

/// What one run produced for an ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BenchObservation {
    /// The last bencher median seen.
    pub wall_ns_median: Option<u64>,
    /// Bencher lines seen for the ID.
    pub wall_records: u32,
    /// The last `[alloc-totals]` record seen.
    pub alloc: Option<AllocTotals>,
    /// `[alloc-totals]` records seen for the ID.
    pub alloc_records: u32,
}

/// Which IDs a run was expected to produce.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct BenchSelection {
    /// IDs the run's filter selected (`cargo bench -- --list <filter>`).
    pub selected: BTreeSet<String>,
    /// Every benchmark ID that exists (`cargo bench -- --list`).
    pub universe: BTreeSet<String>,
    /// Whether the run measured wall time (false under `--test`).
    pub wall_measured: bool,
}

/// Options of one comparison.
#[derive(Clone, Copy, Debug)]
pub struct CompareOptions<'a> {
    /// Show wall time when the timing identity matches (false under
    /// `--host-override`).
    pub wall_allowed: bool,
    /// Baseline IDs this run retires (`--retire`).
    pub retiring: &'a BTreeSet<String>,
    /// IDs whose byte counters are advisory. On them only the counts
    /// (`allocs`, `deallocs`) gate; a rise in `alloc_bytes` or
    /// `dealloc_bytes` with no count rising is drift, and a fall in them
    /// alone is no improvement.
    pub bytes_advisory: fn(&str) -> bool,
}

/// The outcome of one ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BenchVerdict {
    /// Allocation rates equal the baseline's (or the entry is wall-only).
    Same,
    /// No counter increased and at least one gating counter decreased.
    Improved,
    /// A counter increased on an advisory entry, or only advisory bytes
    /// rose (`CompareOptions::bytes_advisory`).
    Drift,
    /// A gating counter increased on an exact entry.
    Regressed,
    /// No baseline entry, or allocations newly tracked.
    New,
    /// A selected benchmark lacks a wall record, or lacks the allocation
    /// record its baseline entry tracks.
    Missing,
    /// A baseline entry whose benchmark no longer exists.
    Removed,
    /// A baseline entry this run retires.
    Retiring,
    /// A record for an ID the run did not select.
    Unexpected,
    /// More than one wall or allocation record for an ID.
    Duplicate,
    /// A retired ID that exists again.
    Resurrected,
    /// The allocation baseline was captured under another target or toolchain.
    IdentityMismatch,
}

impl BenchVerdict {
    /// Whether the verdict fails the gate (exit 1).
    pub const fn fails_gate(self) -> bool {
        matches!(
            self,
            Self::Regressed
                | Self::Missing
                | Self::Removed
                | Self::Unexpected
                | Self::Duplicate
                | Self::Resurrected
                | Self::IdentityMismatch
        )
    }

    /// Whether the verdict forbids `--update-baseline`.
    pub const fn blocks_update(self) -> bool {
        matches!(
            self,
            Self::Missing | Self::Removed | Self::Unexpected | Self::Duplicate | Self::Resurrected
        )
    }

    /// Display label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Improved => "improved",
            Self::Drift => "drift+",
            Self::Regressed => "REGRESSION",
            Self::New => "new",
            Self::Missing => "MISSING",
            Self::Removed => "REMOVED",
            Self::Retiring => "retiring",
            Self::Unexpected => "UNEXPECTED",
            Self::Duplicate => "DUPLICATE",
            Self::Resurrected => "RESURRECTED",
            Self::IdentityMismatch => "RE-SEED",
        }
    }
}

/// One allocation counter's comparison.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CounterDelta {
    /// The counter.
    pub counter: AllocCounter,
    /// Baseline rate per iteration (display only).
    pub baseline_per_iter: f64,
    /// Current rate per iteration (display only).
    pub current_per_iter: f64,
    /// The exact comparison of the rates.
    pub ordering: Ordering,
}

/// Wall time of a timing-comparable ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WallDelta {
    /// Baseline median.
    pub baseline_ns: u64,
    /// Current median.
    pub current_ns: u64,
}

/// One compared ID.
#[derive(Clone, Debug, PartialEq)]
pub struct BenchRow {
    /// The benchmark ID.
    pub id: String,
    /// Its verdict.
    pub verdict: BenchVerdict,
    /// Why, when the verdict is not a plain comparison.
    pub detail: String,
    /// Per-counter allocation comparisons.
    pub counters: Vec<CounterDelta>,
    /// Wall time, when the timing identity matches and wall is allowed.
    pub wall: Option<WallDelta>,
}

/// A whole comparison.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BenchComparison {
    /// One row per ID.
    pub rows: Vec<BenchRow>,
    /// Why the baseline's root identity is not timing-comparable.
    pub timing_mismatches: Vec<IdentityMismatch>,
}

impl BenchComparison {
    /// Whether any row fails the gate.
    pub fn fails_gate(&self) -> bool {
        self.rows.iter().any(|row| row.verdict.fails_gate())
    }

    /// Whether any row forbids `--update-baseline`.
    pub fn blocks_update(&self) -> bool {
        self.rows.iter().any(|row| row.verdict.blocks_update())
    }

    /// Rows with `verdict`.
    pub fn count(&self, verdict: BenchVerdict) -> usize {
        self.rows
            .iter()
            .filter(|row| row.verdict == verdict)
            .count()
    }
}

/// Compare a run with its baseline over the union of their IDs.
pub fn compare_benches(
    baseline: Option<&BenchBaseline>,
    observations: &BTreeMap<String, BenchObservation>,
    selection: &BenchSelection,
    current: &CaptureIdentity,
    options: &CompareOptions<'_>,
) -> BenchComparison {
    let mut ids: BTreeSet<&String> = selection.selected.iter().collect();
    ids.extend(observations.keys());
    let mut rows: Vec<BenchRow> = ids
        .into_iter()
        .map(|id| {
            compare_one(
                id,
                baseline,
                observations.get(id),
                selection,
                current,
                options,
            )
        })
        .collect();
    if let Some(baseline) = baseline {
        for id in baseline.benches.keys() {
            if selection.universe.contains(id) {
                continue;
            }
            let (verdict, detail) = if options.retiring.contains(id) {
                (BenchVerdict::Retiring, "retired by --retire")
            } else {
                (
                    BenchVerdict::Removed,
                    "the benchmark no longer exists; retire it with --retire <id>",
                )
            };
            rows.push(plain_row(id, verdict, detail.to_owned()));
        }
    }
    let timing_mismatches = baseline.map_or_else(Vec::new, |baseline| {
        baseline.identity.timing_mismatches(current)
    });
    BenchComparison {
        rows,
        timing_mismatches,
    }
}

fn plain_row(id: &str, verdict: BenchVerdict, detail: String) -> BenchRow {
    BenchRow {
        id: id.to_owned(),
        verdict,
        detail,
        counters: Vec::new(),
        wall: None,
    }
}

fn compare_one(
    id: &str,
    baseline: Option<&BenchBaseline>,
    observation: Option<&BenchObservation>,
    selection: &BenchSelection,
    current: &CaptureIdentity,
    options: &CompareOptions<'_>,
) -> BenchRow {
    if !selection.selected.contains(id) {
        return plain_row(
            id,
            BenchVerdict::Unexpected,
            "the run emitted a record for an ID that `--list` did not select".to_owned(),
        );
    }
    if baseline.is_some_and(|baseline| baseline.retired.contains(id)) {
        return plain_row(
            id,
            BenchVerdict::Resurrected,
            "this ID is retired; give the benchmark a new ID".to_owned(),
        );
    }
    let observation = observation.copied().unwrap_or_default();
    if observation.wall_records > 1 || observation.alloc_records > 1 {
        return plain_row(
            id,
            BenchVerdict::Duplicate,
            format!(
                "{} wall and {} allocation records; expected at most one of each",
                observation.wall_records, observation.alloc_records
            ),
        );
    }
    if selection.wall_measured && observation.wall_records == 0 {
        return plain_row(id, BenchVerdict::Missing, "no wall-time record".to_owned());
    }
    let Some((baseline, record)) =
        baseline.and_then(|baseline| baseline.benches.get(id).map(|record| (baseline, record)))
    else {
        return plain_row(
            id,
            BenchVerdict::New,
            "no baseline entry; seed it with --update-baseline".to_owned(),
        );
    };
    let identity = baseline.entry_identity(record);
    let wall = if options.wall_allowed
        && selection.wall_measured
        && identity.timing_mismatches(current).is_empty()
    {
        observation.wall_ns_median.map(|current_ns| WallDelta {
            baseline_ns: record.wall_ns_median,
            current_ns,
        })
    } else {
        None
    };
    let bytes_advisory = (options.bytes_advisory)(id);
    let (verdict, detail, counters) =
        compare_alloc(record, &observation, identity, current, bytes_advisory);
    BenchRow {
        id: id.to_owned(),
        verdict,
        detail,
        counters,
        wall,
    }
}

fn compare_alloc(
    record: &BenchRecord,
    observation: &BenchObservation,
    identity: &CaptureIdentity,
    current: &CaptureIdentity,
    bytes_advisory: bool,
) -> (BenchVerdict, String, Vec<CounterDelta>) {
    let (base, current_totals) = match (&record.alloc, observation.alloc) {
        (Metric::Measured(_), None) => {
            return (
                BenchVerdict::Missing,
                "the baseline tracks allocations but the run emitted no [alloc-totals] record"
                    .to_owned(),
                Vec::new(),
            );
        }
        (Metric::NotCaptured(_), Some(_)) => {
            return (
                BenchVerdict::New,
                "allocations are now tracked; re-seed to gate them".to_owned(),
                Vec::new(),
            );
        }
        (Metric::NotCaptured(_), None) => return (BenchVerdict::Same, String::new(), Vec::new()),
        (Metric::Measured(base), Some(current_totals)) => (*base, current_totals),
    };
    let mismatches = identity.allocation_mismatches(current);
    if !mismatches.is_empty() {
        return (
            BenchVerdict::IdentityMismatch,
            format!(
                "allocation baseline captured under another target or toolchain ({}); re-seed required",
                describe_mismatches(&mismatches)
            ),
            Vec::new(),
        );
    }
    let counters: Vec<CounterDelta> = AllocCounter::ALL
        .iter()
        .map(|counter| CounterDelta {
            counter: *counter,
            baseline_per_iter: base.per_iter(*counter),
            current_per_iter: current_totals.per_iter(*counter),
            ordering: current_totals.compare_rate(&base, *counter),
        })
        .collect();
    // A counter gates unless it counts bytes on a row whose bytes are
    // advisory.
    let moved = |ordering: Ordering, gates: bool| {
        counters.iter().any(|delta| {
            delta.ordering == ordering && (bytes_advisory && delta.counter.is_bytes()) != gates
        })
    };
    let (gating_rise, advisory_rise) = (
        moved(Ordering::Greater, true),
        moved(Ordering::Greater, false),
    );
    let decreased = moved(Ordering::Less, true);
    let verdict = match (gating_rise, record.alloc_gate) {
        (true, AllocGate::Exact) => BenchVerdict::Regressed,
        (true, AllocGate::Advisory) => BenchVerdict::Drift,
        (false, _) if advisory_rise => BenchVerdict::Drift,
        (false, _) if decreased => BenchVerdict::Improved,
        (false, _) => BenchVerdict::Same,
    };
    let detail = if advisory_rise && !gating_rise {
        "bytes rose with no count rising; this row's bytes are advisory, so only its counts gate"
            .to_owned()
    } else {
        String::new()
    };
    (verdict, detail, counters)
}

/// How to apply an update.
#[derive(Clone, Copy, Debug)]
pub struct UpdatePlan<'a> {
    /// A filtered or quick run: replace only the selected entries.
    pub partial: bool,
    /// IDs to move from `benches` to `retired`.
    pub retiring: &'a BTreeSet<String>,
    /// IDs whose totals differed between the two seed passes: advisory gate.
    pub nondeterministic: &'a BTreeSet<String>,
}

/// Build the updated baseline. Callers refuse the update first when
/// `BenchComparison::blocks_update` is true.
pub fn apply_bench_update(
    baseline: Option<&BenchBaseline>,
    observations: &BTreeMap<String, BenchObservation>,
    selection: &BenchSelection,
    current: &CaptureIdentity,
    plan: &UpdatePlan<'_>,
) -> Result<BenchBaseline, SchemaError> {
    if !selection.wall_measured {
        return Err(SchemaError::invalid(
            BENCH_BASELINE_DOCUMENT,
            "update",
            "an update needs wall-time records; do not update from --alloc-only",
        ));
    }
    let partial = plan.partial && baseline.is_some();
    let entry_identity = if partial {
        EntryIdentity::Own(Box::new(current.clone()))
    } else {
        EntryIdentity::Root
    };
    let mut fresh = BTreeMap::new();
    for id in &selection.selected {
        let observation = observations.get(id).copied().unwrap_or_default();
        let Some(wall_ns_median) = observation.wall_ns_median else {
            return Err(SchemaError::invalid(
                BENCH_BASELINE_DOCUMENT,
                id.clone(),
                "no wall-time record to seed",
            ));
        };
        let (alloc, alloc_gate) = match observation.alloc {
            Some(totals) if !plan.nondeterministic.contains(id) => {
                (Metric::Measured(totals), AllocGate::Exact)
            }
            Some(totals) => (Metric::Measured(totals), AllocGate::Advisory),
            None => (
                Metric::NotCaptured(NotCapturedReason::WallOnlyBenchmark),
                AllocGate::Advisory,
            ),
        };
        fresh.insert(
            id.clone(),
            BenchRecord {
                wall_ns_median,
                alloc,
                alloc_gate,
                identity: entry_identity.clone(),
            },
        );
    }
    let mut retired = baseline.map_or_else(BTreeSet::new, |baseline| baseline.retired.clone());
    retired.extend(plan.retiring.iter().cloned());
    let (identity, mut benches) = match baseline {
        Some(baseline) if partial => (baseline.identity.clone(), baseline.benches.clone()),
        _ => (current.clone(), BTreeMap::new()),
    };
    benches.retain(|id, _| !plan.retiring.contains(id));
    benches.extend(fresh);
    if let Some(id) = benches.keys().find(|id| !selection.universe.contains(*id)) {
        return Err(SchemaError::invalid(
            BENCH_BASELINE_DOCUMENT,
            id.clone(),
            "the update would keep an entry whose benchmark no longer exists; retire it",
        ));
    }
    let updated = BenchBaseline {
        schema_version: SCHEMA_VERSION,
        identity,
        benches,
        retired,
    };
    updated.validate()?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::test_identity;

    fn totals(allocs: u64) -> AllocTotals {
        AllocTotals {
            iters: 128,
            allocs,
            deallocs: allocs,
            alloc_bytes: allocs * 16,
            dealloc_bytes: allocs * 16,
        }
    }

    fn observed(wall: u64, allocs: Option<u64>) -> BenchObservation {
        BenchObservation {
            wall_ns_median: Some(wall),
            wall_records: 1,
            alloc: allocs.map(totals),
            alloc_records: u32::from(allocs.is_some()),
        }
    }

    fn record(allocs: Option<u64>, alloc_gate: AllocGate) -> BenchRecord {
        BenchRecord {
            wall_ns_median: 100,
            alloc: Metric::from_option(allocs.map(totals), NotCapturedReason::WallOnlyBenchmark),
            alloc_gate,
            identity: EntryIdentity::Root,
        }
    }

    fn baseline(entries: &[(&str, BenchRecord)], retired: &[&str]) -> BenchBaseline {
        BenchBaseline {
            schema_version: SCHEMA_VERSION,
            identity: test_identity(),
            benches: entries
                .iter()
                .map(|(id, record)| ((*id).to_owned(), record.clone()))
                .collect(),
            retired: retired.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    fn ids(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn selection(selected: &[&str]) -> BenchSelection {
        BenchSelection {
            selected: ids(selected),
            universe: ids(selected),
            wall_measured: true,
        }
    }

    fn observations(entries: &[(&str, BenchObservation)]) -> BTreeMap<String, BenchObservation> {
        entries
            .iter()
            .map(|(id, observation)| ((*id).to_owned(), *observation))
            .collect()
    }

    fn compare(
        baseline: Option<&BenchBaseline>,
        observations: &BTreeMap<String, BenchObservation>,
        selection: &BenchSelection,
    ) -> BenchComparison {
        let retiring = BTreeSet::new();
        compare_benches(
            baseline,
            observations,
            selection,
            &test_identity(),
            &CompareOptions {
                wall_allowed: true,
                retiring: &retiring,
                bytes_advisory: |_| false,
            },
        )
    }

    fn row<'a>(comparison: &'a BenchComparison, id: &str) -> &'a BenchRow {
        comparison
            .rows
            .iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("no row for {id}"))
    }

    fn plan<'a>(
        partial: bool,
        retiring: &'a BTreeSet<String>,
        nondeterministic: &'a BTreeSet<String>,
    ) -> UpdatePlan<'a> {
        UpdatePlan {
            partial,
            retiring,
            nondeterministic,
        }
    }

    #[test]
    fn same_totals_are_same_and_show_wall() {
        let baseline = baseline(&[("a", record(Some(8), AllocGate::Exact))], &[]);
        let comparison = compare(
            Some(&baseline),
            &observations(&[("a", observed(110, Some(8)))]),
            &selection(&["a"]),
        );
        let row = row(&comparison, "a");
        assert_eq!(row.verdict, BenchVerdict::Same);
        assert_eq!(
            row.wall,
            Some(WallDelta {
                baseline_ns: 100,
                current_ns: 110
            })
        );
        assert!(!comparison.fails_gate());
    }

    #[test]
    fn one_extra_allocation_in_the_sample_regresses() {
        let baseline = baseline(&[("a", record(Some(8), AllocGate::Exact))], &[]);
        let comparison = compare(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(9)))]),
            &selection(&["a"]),
        );
        let row = row(&comparison, "a");
        assert_eq!(row.verdict, BenchVerdict::Regressed);
        assert!(
            row.counters
                .iter()
                .any(|delta| delta.counter == AllocCounter::Allocs
                    && delta.ordering == Ordering::Greater)
        );
        assert!(comparison.fails_gate());
        assert!(
            !comparison.blocks_update(),
            "a deliberate re-seed may bless a regression"
        );
    }

    #[test]
    fn an_advisory_gate_reports_drift() {
        let baseline = baseline(&[("a", record(Some(8), AllocGate::Advisory))], &[]);
        let comparison = compare(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(9)))]),
            &selection(&["a"]),
        );
        assert_eq!(row(&comparison, "a").verdict, BenchVerdict::Drift);
        assert!(!comparison.fails_gate());
    }

    #[test]
    fn fewer_allocations_improve() {
        let baseline = baseline(&[("a", record(Some(8), AllocGate::Exact))], &[]);
        let comparison = compare(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(7)))]),
            &selection(&["a"]),
        );
        assert_eq!(row(&comparison, "a").verdict, BenchVerdict::Improved);
    }

    #[test]
    fn a_lost_allocation_record_is_missing() {
        let baseline = baseline(&[("a", record(Some(8), AllocGate::Exact))], &[]);
        let comparison = compare(
            Some(&baseline),
            &observations(&[("a", observed(100, None))]),
            &selection(&["a"]),
        );
        assert_eq!(row(&comparison, "a").verdict, BenchVerdict::Missing);
        assert!(comparison.fails_gate());
        assert!(comparison.blocks_update());
    }

    #[test]
    fn a_selected_benchmark_without_output_is_missing() {
        let baseline = baseline(&[("a", record(None, AllocGate::Advisory))], &[]);
        let comparison = compare(Some(&baseline), &observations(&[]), &selection(&["a"]));
        assert_eq!(row(&comparison, "a").verdict, BenchVerdict::Missing);
    }

    #[test]
    fn an_alloc_only_run_does_not_need_wall_records() {
        let baseline = baseline(
            &[
                ("tracked", record(Some(8), AllocGate::Exact)),
                ("wall_only", record(None, AllocGate::Advisory)),
            ],
            &[],
        );
        let alloc_only = BenchObservation {
            wall_ns_median: None,
            wall_records: 0,
            alloc: Some(totals(8)),
            alloc_records: 1,
        };
        let mut selection = selection(&["tracked", "wall_only"]);
        selection.wall_measured = false;
        let comparison = compare(
            Some(&baseline),
            &observations(&[("tracked", alloc_only)]),
            &selection,
        );
        assert_eq!(row(&comparison, "tracked").verdict, BenchVerdict::Same);
        assert_eq!(row(&comparison, "tracked").wall, None);
        assert_eq!(row(&comparison, "wall_only").verdict, BenchVerdict::Same);
    }

    #[test]
    fn a_vanished_benchmark_is_removed_unless_retiring() {
        let baseline = baseline(
            &[
                ("a", record(Some(8), AllocGate::Exact)),
                ("gone", record(Some(1), AllocGate::Exact)),
            ],
            &[],
        );
        let observations = observations(&[("a", observed(100, Some(8)))]);
        let comparison = compare(Some(&baseline), &observations, &selection(&["a"]));
        assert_eq!(row(&comparison, "gone").verdict, BenchVerdict::Removed);
        assert!(comparison.fails_gate());
        assert!(comparison.blocks_update());

        let retiring = ids(&["gone"]);
        let retired = compare_benches(
            Some(&baseline),
            &observations,
            &selection(&["a"]),
            &test_identity(),
            &CompareOptions {
                wall_allowed: true,
                retiring: &retiring,
                bytes_advisory: |_| false,
            },
        );
        assert_eq!(row(&retired, "gone").verdict, BenchVerdict::Retiring);
        assert!(!retired.fails_gate());
    }

    #[test]
    fn output_outside_the_selection_is_unexpected() {
        let comparison = compare(
            None,
            &observations(&[("a", observed(100, None)), ("stray", observed(1, None))]),
            &selection(&["a"]),
        );
        assert_eq!(row(&comparison, "stray").verdict, BenchVerdict::Unexpected);
        assert!(comparison.fails_gate());
    }

    #[test]
    fn duplicate_records_fail() {
        let duplicate = BenchObservation {
            wall_records: 2,
            ..observed(100, Some(8))
        };
        let comparison = compare(None, &observations(&[("a", duplicate)]), &selection(&["a"]));
        assert_eq!(row(&comparison, "a").verdict, BenchVerdict::Duplicate);
        assert!(comparison.blocks_update());
    }

    #[test]
    fn a_new_benchmark_is_new_and_passes() {
        let comparison = compare(
            None,
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a"]),
        );
        assert_eq!(row(&comparison, "a").verdict, BenchVerdict::New);
        assert!(!comparison.fails_gate());
        assert_eq!(comparison.count(BenchVerdict::New), 1);
    }

    #[test]
    fn newly_tracked_allocations_are_new() {
        let baseline = baseline(&[("a", record(None, AllocGate::Advisory))], &[]);
        let comparison = compare(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a"]),
        );
        assert_eq!(row(&comparison, "a").verdict, BenchVerdict::New);
    }

    #[test]
    fn a_retired_id_that_reappears_is_resurrected() {
        let baseline = baseline(&[], &["back"]);
        let comparison = compare(
            Some(&baseline),
            &observations(&[("back", observed(100, None))]),
            &selection(&["back"]),
        );
        assert_eq!(row(&comparison, "back").verdict, BenchVerdict::Resurrected);
        assert!(comparison.blocks_update());
    }

    #[test]
    fn a_toolchain_change_requires_a_reseed() {
        let mut baseline = baseline(&[("a", record(Some(8), AllocGate::Exact))], &[]);
        baseline.identity.rustc_release = "1.95.0".to_owned();
        let comparison = compare(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a"]),
        );
        let row = row(&comparison, "a");
        assert_eq!(row.verdict, BenchVerdict::IdentityMismatch);
        assert!(row.detail.contains("rustc_release"), "{}", row.detail);
        assert_eq!(row.wall, None);
        assert!(comparison.fails_gate());
        assert!(!comparison.blocks_update(), "re-seeding is the fix");
        assert!(!comparison.timing_mismatches.is_empty());
    }

    #[test]
    fn wall_is_hidden_when_not_allowed() {
        let baseline = baseline(&[("a", record(Some(8), AllocGate::Exact))], &[]);
        let retiring = BTreeSet::new();
        let comparison = compare_benches(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a"]),
            &test_identity(),
            &CompareOptions {
                wall_allowed: false,
                retiring: &retiring,
                bytes_advisory: |_| false,
            },
        );
        assert_eq!(row(&comparison, "a").wall, None);
    }

    #[test]
    fn a_full_update_writes_the_root_identity_and_exact_gates() {
        let observations =
            observations(&[("a", observed(100, Some(8))), ("b", observed(200, None))]);
        let none = BTreeSet::new();
        let current = CaptureIdentity {
            git_sha: "1".repeat(40),
            ..test_identity()
        };
        let updated = apply_bench_update(
            None,
            &observations,
            &selection(&["a", "b"]),
            &current,
            &plan(false, &none, &none),
        )
        .expect("full update");
        assert_eq!(updated.identity, current);
        assert_eq!(updated.benches["a"].alloc, Metric::Measured(totals(8)));
        assert_eq!(updated.benches["a"].alloc_gate, AllocGate::Exact);
        assert_eq!(updated.benches["a"].identity, EntryIdentity::Root);
        assert_eq!(
            updated.benches["b"].alloc,
            Metric::NotCaptured(NotCapturedReason::WallOnlyBenchmark)
        );
        assert_eq!(updated.benches["b"].alloc_gate, AllocGate::Advisory);
        assert!(updated.retired.is_empty());
    }

    #[test]
    fn a_partial_update_keeps_other_entries_and_stamps_its_own_identity() {
        let baseline = baseline(
            &[
                ("a", record(Some(8), AllocGate::Exact)),
                ("b", record(Some(4), AllocGate::Exact)),
            ],
            &[],
        );
        let current = CaptureIdentity {
            git_sha: "1".repeat(40),
            ..test_identity()
        };
        let mut selection = selection(&["a"]);
        selection.universe = ids(&["a", "b"]);
        let none = BTreeSet::new();
        let updated = apply_bench_update(
            Some(&baseline),
            &observations(&[("a", observed(120, Some(9)))]),
            &selection,
            &current,
            &plan(true, &none, &none),
        )
        .expect("partial update");
        assert_eq!(updated.identity, baseline.identity);
        assert_eq!(updated.benches["a"].wall_ns_median, 120);
        assert_eq!(
            updated.benches["a"].identity,
            EntryIdentity::Own(Box::new(current))
        );
        assert_eq!(updated.benches["b"], baseline.benches["b"]);
    }

    #[test]
    fn nondeterministic_totals_seed_an_advisory_gate() {
        let none = BTreeSet::new();
        let flaky = ids(&["a"]);
        let updated = apply_bench_update(
            None,
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a"]),
            &test_identity(),
            &plan(false, &none, &flaky),
        )
        .expect("update");
        assert_eq!(updated.benches["a"].alloc_gate, AllocGate::Advisory);
    }

    #[test]
    fn an_update_retires_vanished_ids() {
        let baseline = baseline(
            &[
                ("a", record(Some(8), AllocGate::Exact)),
                ("gone", record(Some(1), AllocGate::Exact)),
            ],
            &[],
        );
        let retiring = ids(&["gone"]);
        let none = BTreeSet::new();
        let updated = apply_bench_update(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a"]),
            &test_identity(),
            &plan(false, &retiring, &none),
        )
        .expect("update");
        assert_eq!(updated.benches.keys().collect::<Vec<_>>(), ["a"]);
        assert!(updated.retired.contains("gone"));
    }

    #[test]
    fn an_update_needs_wall_records() {
        let mut selection = selection(&["a"]);
        selection.wall_measured = false;
        let none = BTreeSet::new();
        assert!(
            apply_bench_update(
                None,
                &observations(&[("a", observed(100, Some(8)))]),
                &selection,
                &test_identity(),
                &plan(false, &none, &none),
            )
            .is_err()
        );
    }

    #[test]
    fn counters_moving_in_opposite_directions_count_as_an_increase() {
        let fewer_bytes = BenchObservation {
            alloc: Some(AllocTotals {
                allocs: 9,
                alloc_bytes: 16,
                ..totals(8)
            }),
            ..observed(100, Some(8))
        };
        for (gate, verdict) in [
            (AllocGate::Exact, BenchVerdict::Regressed),
            (AllocGate::Advisory, BenchVerdict::Drift),
        ] {
            let baseline = baseline(&[("a", record(Some(8), gate))], &[]);
            let comparison = compare(
                Some(&baseline),
                &observations(&[("a", fewer_bytes)]),
                &selection(&["a"]),
            );
            assert_eq!(row(&comparison, "a").verdict, verdict, "{gate:?}");
        }
    }

    /// On a row whose bytes are advisory only the counts gate.
    #[test]
    fn advisory_bytes_drift_and_counts_still_gate() {
        let with = |allocs: u64, alloc_bytes: u64, dealloc_bytes: u64| BenchObservation {
            alloc: Some(AllocTotals {
                allocs,
                deallocs: allocs,
                alloc_bytes,
                dealloc_bytes,
                ..totals(8)
            }),
            ..observed(100, Some(8))
        };
        let baseline = baseline(
            &[
                ("r/wgpu", record(Some(8), AllocGate::Exact)),
                ("r/own", record(Some(8), AllocGate::Exact)),
            ],
            &[],
        );
        let run = |observation: BenchObservation| {
            let retiring = BTreeSet::new();
            compare_benches(
                Some(&baseline),
                &observations(&[("r/wgpu", observation), ("r/own", observation)]),
                &selection(&["r/wgpu", "r/own"]),
                &test_identity(),
                &CompareOptions {
                    wall_allowed: true,
                    retiring: &retiring,
                    bytes_advisory: |id| id.ends_with("/wgpu"),
                },
            )
        };
        // 48 more bytes allocated and freed with the same counts, as when a
        // PR adds GPU buffers and wgpu's per-encoder trackers grow.
        let bytes = run(with(8, 128 + 48, 128 + 48));
        let wgpu = row(&bytes, "r/wgpu");
        assert_eq!(wgpu.verdict, BenchVerdict::Drift);
        assert!(
            wgpu.detail.contains("only its counts gate"),
            "{}",
            wgpu.detail
        );
        assert_eq!(row(&bytes, "r/own").verdict, BenchVerdict::Regressed);
        // Only freed bytes rose.
        let freed = run(with(8, 128, 129));
        assert_eq!(row(&freed, "r/wgpu").verdict, BenchVerdict::Drift);
        // One more allocation gates even with fewer bytes.
        let count = run(with(9, 100, 100));
        let wgpu = row(&count, "r/wgpu");
        assert_eq!(wgpu.verdict, BenchVerdict::Regressed);
        assert!(wgpu.detail.is_empty(), "{}", wgpu.detail);
        // Fewer bytes with equal counts are no improvement there, but are
        // on a row whose bytes gate; fewer allocations improve both.
        let fewer = run(with(8, 100, 100));
        assert_eq!(row(&fewer, "r/wgpu").verdict, BenchVerdict::Same);
        assert_eq!(row(&fewer, "r/own").verdict, BenchVerdict::Improved);
        let fewer_allocs = run(with(7, 112, 112));
        assert_eq!(row(&fewer_allocs, "r/wgpu").verdict, BenchVerdict::Improved);
        assert_eq!(
            row(&run(with(8, 128, 128)), "r/wgpu").verdict,
            BenchVerdict::Same
        );
    }

    #[test]
    fn an_update_needs_a_wall_record_for_every_selected_id() {
        let none = BTreeSet::new();
        let error = apply_bench_update(
            None,
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a", "b"]),
            &test_identity(),
            &plan(false, &none, &none),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("no wall-time record to seed"),
            "{error}"
        );
    }

    #[test]
    fn a_partial_update_refuses_to_keep_a_vanished_entry() {
        let baseline = baseline(
            &[
                ("a", record(Some(8), AllocGate::Exact)),
                ("gone", record(Some(1), AllocGate::Exact)),
            ],
            &[],
        );
        let none = BTreeSet::new();
        let error = apply_bench_update(
            Some(&baseline),
            &observations(&[("a", observed(100, Some(8)))]),
            &selection(&["a"]),
            &test_identity(),
            &plan(true, &none, &none),
        )
        .unwrap_err();
        assert!(error.to_string().contains("gone"), "{error}");
        assert!(error.to_string().contains("no longer exists"), "{error}");
    }

    #[test]
    fn baseline_validation_rejects_contradictions() {
        let both = baseline(&[("a", record(Some(8), AllocGate::Exact))], &["a"]);
        assert!(both.validate().is_err());
        let exact_wall_only = baseline(&[("a", record(None, AllocGate::Exact))], &[]);
        assert!(exact_wall_only.validate().is_err());
        baseline(&[("a", record(None, AllocGate::Advisory))], &[])
            .validate()
            .expect("an advisory wall-only entry is valid");
    }
}
