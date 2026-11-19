//! `kui-perfcheck`: local performance regression gate for the KUI framework.
//!
//! The Criterion gate lists every `[[bench]]` target's benchmarks with
//! `cargo bench -- --list`, runs them, reads the median wall time from
//! Criterion's `--output-format bencher` stream and the exact allocation
//! totals from the `[alloc-totals]` records that `kui/benches/common`
//! prints, and compares them with a `kui_perf_schema::BenchBaseline` over
//! the union of listed, emitted and baseline IDs.
//!
//! - Allocation totals are the hard gate. For `exact` entries any increase
//!   in any counter's rate fails (exit 1), compared exactly by integer
//!   cross-multiplication. `advisory` entries (wall-only, or nondeterministic
//!   between the two seed passes) report drift. On the renderer's
//!   `wgpu`-region rows (`render/*/wgpu`) only the counts gate: their bytes
//!   follow the device's buffer count, so a bytes-only rise is drift, and
//!   the seed's determinism pass compares their counts only (F-78).
//! - A selected benchmark without a record, a baseline entry whose benchmark
//!   is gone, output for an unlisted ID, and a retired ID that reappears all
//!   fail. Retire a vanished ID explicitly with `--update-baseline --retire`;
//!   an ID that is not an entry of the baseline is refused, so a typo is
//!   never retired.
//! - Allocation comparisons need the baseline's target and toolchain. Wall
//!   time is shown only when the full timing identity matches, and stays
//!   advisory (ADR-001).
//! - A baseline is per target. Allocation totals depend on the target, and
//!   a bench target may register benchmarks on one platform only, so another
//!   target's `--list` is not the baseline's universe. When this host's
//!   target (`target_triple`, `os` or `arch`, each known on both sides)
//!   differs from the baseline's root identity, the gate and
//!   `verify-baseline` print `baseline was captured for <target>; this host
//!   is <target>; not comparable` and exit 0 without listing or comparing;
//!   `verify-baseline --require-timing-identity` fails instead, since no host
//!   of another target can match. `--update-baseline` and `--retire` refuse
//!   there, so another target's baseline is never rewritten or retired; keep
//!   each target's baseline at its own `--baseline` path. An unknown target
//!   field is no evidence of another target: that run compares and fails
//!   closed as a re-seed. On the baseline's target the union-of-keys rule
//!   applies unchanged, so a vanished benchmark fails.
//! - A pre-schema baseline records only its `uname -sm` host, which the
//!   per-target rule cannot read. A full `--update-baseline` replaces it
//!   only on a host whose `uname -sm` equals that field.
//!
//! `cargo perfcheck app` gates one kui-perf-harness run (`app_gate`), and
//! `cargo perfcheck verify-baseline` validates a committed baseline.
//!
//! Run from the workspace root via the alias `cargo perfcheck`.

mod app_gate;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use kui_perf_schema::{
    AllocCounter, BenchBaseline, BenchComparison, BenchObservation, BenchRow, BenchSelection,
    BenchVerdict, CALIBRATION_ID_ENV, CaptureIdentity, CompareOptions, Metric, NotCapturedReason,
    UpdatePlan, apply_bench_update, calibration_id_from_env, compare_benches, describe_mismatches,
    parse_alloc_totals_line, parse_bench_baseline, write_json_atomic,
};
use serde_json::Value;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Parser, Debug)]
#[command(
    name = "kui-perfcheck",
    about = "Local performance regression gate for the KUI framework.",
    version,
    after_help = "Baselines are per target. When this host's target (target triple, OS \
                  or architecture) differs from the one the baseline was captured for, \
                  the gate and verify-baseline print \"baseline was captured for \
                  <target>; this host is <target>; not comparable\" and exit 0 without \
                  comparing (verify-baseline --require-timing-identity fails instead), \
                  and --update-baseline and --retire refuse. Keep each target's baseline \
                  at its own --baseline path. On the baseline's target every listed, \
                  emitted and baseline ID is compared: a vanished benchmark fails until \
                  --update-baseline --retire <ID> retires it."
)]
struct Args {
    /// Path to the committed Criterion baseline. A baseline belongs to the
    /// target it was captured for; see the note below.
    #[arg(long, default_value = "crates/kui/benches/baseline.json")]
    baseline: PathBuf,

    /// Run only benchmarks whose ID matches this Criterion regular expression.
    #[arg(long)]
    filter: Option<String>,

    /// Run a curated subset (about one minute) instead of the full suite.
    #[arg(long)]
    quick: bool,

    /// Replace the selected baseline entries with this run. Needs
    /// KUI_PERFCHECK_CALIBRATION_ID, and runs a second allocation pass to
    /// mark nondeterministic entries advisory. Refused on another target; a
    /// pre-schema baseline is replaced only by a full update on the host
    /// (`uname -sm`) it records.
    #[arg(long)]
    update_baseline: bool,

    /// Acknowledge a non-baseline host: hide wall time. Allocation gates stay.
    #[arg(long)]
    host_override: bool,

    /// Run Criterion in `--test` mode: allocation totals only, no wall time.
    #[arg(long)]
    alloc_only: bool,

    /// With --update-baseline, move a baseline ID whose benchmark no longer
    /// exists to the retired set (repeatable). The ID must be an entry of
    /// the baseline. Refused on another target.
    #[arg(long = "retire", value_name = "ID")]
    retire: Vec<String>,

    /// Additional Cargo features for every `cargo bench` invocation.
    /// Target-level `required-features` are enabled automatically.
    #[arg(long, default_value = "")]
    features: String,

    /// Extra args appended after the `--` separator of measuring runs.
    #[arg(last = true)]
    cargo_args: Vec<String>,

    /// Optional subcommand. Without one, the Criterion gate runs.
    #[command(subcommand)]
    command: Option<PerfSubcommand>,
}

#[derive(Subcommand, Debug)]
enum PerfSubcommand {
    /// Run a perf harness and gate its `kui_perf_schema::AppReport` against
    /// an app baseline.
    App {
        /// Scene to drive (passed to harness `--scene`).
        #[arg(long, default_value = "chart_grid_stress")]
        scene: String,

        /// Driver mode (passed to harness `--mode`).
        #[arg(long, default_value = "offscreen")]
        mode: String,

        /// Frame count to capture (passed to harness `--frames`).
        #[arg(long, default_value = "600")]
        frames: u64,

        /// Path to the app baseline.
        #[arg(long, default_value = "crates/kui/benches/app-baseline.json")]
        app_baseline: PathBuf,

        /// Replace the app baseline with this run. Needs
        /// KUI_PERFCHECK_CALIBRATION_ID, and the harness report must record
        /// the same calibration ID. A pre-schema baseline is replaced only
        /// on the host (`uname -sm`) it records.
        #[arg(long)]
        update_baseline: bool,

        /// Acknowledge a non-baseline host: hide timing rows.
        #[arg(long)]
        host_override: bool,

        /// Cargo bin to invoke for the harness.
        #[arg(long, default_value = "kui-perf-harness")]
        harness_bin: String,

        /// Cargo package containing the harness bin.
        #[arg(long, default_value = "kui-perf-harness")]
        harness_package: String,

        /// Cargo features for the harness bin (comma-separated).
        #[arg(long, default_value = "")]
        harness_features: String,
    },
    /// Validate a committed Criterion baseline against the listed benchmarks.
    ///
    /// A baseline is per target. On a host of another target (target
    /// triple, OS or architecture) this prints `baseline was captured for
    /// <target>; this host is <target>; not comparable` and exits 0 without
    /// listing benchmarks, so none is reported removed;
    /// --require-timing-identity makes that a failure.
    VerifyBaseline {
        /// Path to the baseline.
        #[arg(long, default_value = "crates/kui/benches/baseline.json")]
        baseline: PathBuf,

        /// Validate only benchmarks whose ID matches this Criterion regular
        /// expression.
        #[arg(long)]
        filter: Option<String>,

        /// Also require this host to match every selected entry's timing
        /// identity.
        #[arg(long)]
        require_timing_identity: bool,
    },
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

const C_RED: &str = "\x1b[31m";
const C_YELLOW: &str = "\x1b[33m";
const C_GREEN: &str = "\x1b[32m";
const C_DIM: &str = "\x1b[2m";
const C_RESET: &str = "\x1b[0m";

/// The closed registry of canonical table and virtual-grid benchmarks. Any
/// listed ID under these prefixes must be one of these, and every one of
/// them must track allocations.
const SELECTED_FRAMEWORK_IDS: [&str; 22] = [
    "frame_steady_state/virtual_grid/vertical_scroll",
    "frame_steady_state/virtual_grid/horizontal_scroll",
    "frame_steady_state/virtual_grid/active_scrollbar_drag",
    "frame_steady_state/virtual_grid/deep_jump",
    "frame_steady_state/virtual_grid/diagonal",
    "frame_steady_state/virtual_grid/count_invariance",
    "frame_steady_state/virtual_grid/range_update",
    "frame_steady_state/table/vertical_scroll",
    "frame_steady_state/table/horizontal_scroll",
    "frame_steady_state/table/active_scrollbar_drag",
    "frame_steady_state/table/deep_jump",
    "frame_steady_state/table/diagonal",
    "frame_steady_state/table/header_recycle",
    "frame_steady_state/table/tile_publication",
    "frame_steady_state/table/sparse_selection",
    "frame_steady_state/table/selection_drag",
    "frame_steady_state/table/count_invariance",
    "frame_steady_state/table/resize_commit",
    "frame_steady_state/table/reorder_commit",
    "frame_steady_state/table/upsert_1_of_100k",
    "frame_steady_state/table/upsert_20_of_100k",
    "frame_steady_state/table/range_update",
];

const SELECTED_FRAMEWORK_PREFIXES: [&str; 2] = [
    "frame_steady_state/virtual_grid/",
    "frame_steady_state/table/",
];

/// Benchmark filters of `--quick`: one signal per subsystem in about one
/// minute, joined into one Criterion regex.
const QUICK_FILTERS: &[&str] = &[
    "^frame_steady_state/virtual_grid/vertical_scroll$",
    "^frame_steady_state/table/active_scrollbar_drag$",
    "^frame_steady_state/table/tile_publication$",
    "^frame_steady_state/overlay/visible_modal$",
    "keyed_list_churn/window/50",
    "layout_dirty_path",
    "hit_test_deep_path",
    "render_steady_state",
    "arc_clone_churn",
];

fn is_selected_framework_id(id: &str) -> bool {
    SELECTED_FRAMEWORK_IDS.contains(&id)
}

fn has_selected_framework_prefix(id: &str) -> bool {
    SELECTED_FRAMEWORK_PREFIXES
        .iter()
        .any(|prefix| id.starts_with(prefix))
}

/// The listed IDs under the canonical prefixes must equal the registry.
fn validate_selected_registry(universe: &BTreeSet<String>) -> Result<()> {
    let listed: BTreeSet<&str> = universe
        .iter()
        .map(String::as_str)
        .filter(|id| has_selected_framework_prefix(id))
        .collect();
    let expected: BTreeSet<&str> = SELECTED_FRAMEWORK_IDS.into_iter().collect();
    if listed != expected {
        let missing: Vec<&str> = expected.difference(&listed).copied().collect();
        let unexpected: Vec<&str> = listed.difference(&expected).copied().collect();
        bail!(
            "the canonical table/virtual-grid registry changed; missing={missing:?}, unexpected={unexpected:?}"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse one `--output-format bencher` line: `test <id> ... bench: N ns/iter (+/- M)`.
fn parse_bencher_line(line: &str) -> Option<(String, u64)> {
    let after_test = line.trim().strip_prefix("test ")?;
    let (id, after_id) = after_test.split_once(" ... ")?;
    let after_bench = after_id.trim().strip_prefix("bench:")?.trim();
    let ns_part = after_bench.split("ns/iter").next()?;
    let digits: String = ns_part.chars().filter(char::is_ascii_digit).collect();
    Some((id.trim().to_owned(), digits.parse().ok()?))
}

/// Parse `cargo bench -- --list`: one `<id>: benchmark` line per benchmark.
fn parse_list_output(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| line.trim().strip_suffix(": benchmark"))
        .map(str::to_owned)
        .collect()
}

/// Merge bencher (stdout) and `[alloc-totals]` (stderr) records by ID,
/// counting every record so duplicates are visible to the comparison.
fn parse_observations(stdout: &str, stderr: &str) -> Result<BTreeMap<String, BenchObservation>> {
    let mut observations: BTreeMap<String, BenchObservation> = BTreeMap::new();
    for line in stdout.lines() {
        if let Some((id, ns)) = parse_bencher_line(line) {
            let observation = observations.entry(id).or_default();
            observation.wall_records += 1;
            observation.wall_ns_median = Some(ns);
        }
    }
    for line in stderr.lines() {
        let record = parse_alloc_totals_line(line)
            .with_context(|| format!("parsing the benchmark stderr line {line:?}"))?;
        if let Some((id, totals)) = record {
            let observation = observations.entry(id).or_default();
            observation.alloc_records += 1;
            observation.alloc = Some(totals);
        }
    }
    Ok(observations)
}

// ---------------------------------------------------------------------------
// Bench discovery and invocation
// ---------------------------------------------------------------------------

/// `(package, bench target, required features)`.
type BenchTarget = (String, String, Vec<String>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchInvocation {
    /// Criterion timing plus allocation records.
    Measure,
    /// Criterion `--test`: each benchmark once, allocation records only.
    AllocOnly,
    /// Criterion `--list`: enumerate IDs.
    List,
}

fn metadata_command_args() -> [&'static str; 4] {
    ["metadata", "--locked", "--no-deps", "--format-version=1"]
}

fn discover_bench_targets() -> Result<Vec<BenchTarget>> {
    let output = Command::new("cargo")
        .args(metadata_command_args())
        .output()
        .context("running cargo metadata")?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let metadata: Value =
        serde_json::from_slice(&output.stdout).context("parsing cargo metadata")?;
    Ok(bench_targets_from_metadata(&metadata))
}

fn bench_targets_from_metadata(metadata: &Value) -> Vec<BenchTarget> {
    let mut targets = Vec::new();
    let Some(packages) = metadata["packages"].as_array() else {
        return targets;
    };
    for package in packages {
        let package_name = package["name"].as_str().unwrap_or("").to_owned();
        let Some(package_targets) = package["targets"].as_array() else {
            continue;
        };
        for target in package_targets {
            let name = target["name"].as_str().unwrap_or("");
            let is_bench = target["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bench")));
            if is_bench && !name.is_empty() {
                let mut required: Vec<String> = target["required-features"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                required.sort_unstable();
                required.dedup();
                targets.push((package_name.clone(), name.to_owned(), required));
            }
        }
    }
    targets.sort_unstable();
    targets
}

fn target_features(required: &[String], extra: &str) -> Vec<String> {
    let mut features = required.to_vec();
    features.extend(
        extra
            .split(',')
            .map(str::trim)
            .filter(|feature| !feature.is_empty())
            .map(str::to_owned),
    );
    features.sort_unstable();
    features.dedup();
    features
}

fn bench_command_args(
    package: &str,
    bench: &str,
    features: &[String],
    invocation: BenchInvocation,
    filter: Option<&str>,
    cargo_args: &[String],
) -> Vec<String> {
    let mut args: Vec<String> = ["bench", "--locked", "-p", package, "--bench", bench]
        .into_iter()
        .map(str::to_owned)
        .collect();
    if !features.is_empty() {
        args.push("--features".to_owned());
        args.push(features.join(","));
    }
    args.push("--".to_owned());
    match invocation {
        BenchInvocation::Measure => {
            args.push("--output-format".to_owned());
            args.push("bencher".to_owned());
        }
        BenchInvocation::AllocOnly => args.push("--test".to_owned()),
        BenchInvocation::List => args.push("--list".to_owned()),
    }
    if let Some(filter) = filter {
        args.push(filter.to_owned());
    }
    if invocation == BenchInvocation::Measure {
        args.extend(cargo_args.iter().cloned());
    }
    args
}

fn run_bench_targets(
    targets: &[BenchTarget],
    extra_features: &str,
    cargo_args: &[String],
    invocation: BenchInvocation,
    filter: Option<&str>,
) -> Result<(String, String)> {
    let mut stdout = String::new();
    let mut stderr = String::new();
    for (package, bench, required) in targets {
        let features = target_features(required, extra_features);
        eprintln!("{C_DIM}{invocation:?} {package}::{bench}...{C_RESET}");
        let output = Command::new("cargo")
            .args(bench_command_args(
                package, bench, &features, invocation, filter, cargo_args,
            ))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .context("failed to spawn cargo bench")?;
        if !output.status.success() {
            bail!(
                "cargo bench {package}::{bench} exited with {}:\nstderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        stdout.push_str(&String::from_utf8_lossy(&output.stdout));
        stderr.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    Ok((stdout, stderr))
}

/// The benchmark IDs every target lists under `filter`.
fn list_bench_ids(
    targets: &[BenchTarget],
    extra_features: &str,
    filter: Option<&str>,
) -> Result<BTreeSet<String>> {
    let (stdout, _) =
        run_bench_targets(targets, extra_features, &[], BenchInvocation::List, filter)?;
    let mut ids = BTreeSet::new();
    for id in parse_list_output(&stdout) {
        if ids.contains(&id) {
            bail!("benchmark ID {id:?} is listed by more than one target");
        }
        ids.insert(id);
    }
    Ok(ids)
}

fn effective_filter(filter: Option<&str>, quick: bool) -> Option<String> {
    filter
        .map(str::to_owned)
        .or_else(|| quick.then(|| QUICK_FILTERS.join("|")))
}

// ---------------------------------------------------------------------------
// Baseline I/O and policy
// ---------------------------------------------------------------------------

/// A committed baseline, or the pre-schema file a full update replaces.
struct LoadedBaseline {
    baseline: Option<BenchBaseline>,
    legacy: Option<LegacyBaseline>,
}

impl LoadedBaseline {
    /// Whether `id` is an entry or a retired ID of the baseline, or an
    /// entry of the pre-schema file.
    fn knows(&self, id: &str) -> bool {
        self.baseline.as_ref().is_some_and(|baseline| {
            baseline.benches.contains_key(id) || baseline.retired.contains(id)
        }) || self
            .legacy
            .as_ref()
            .is_some_and(|legacy| legacy.ids.contains(id))
    }
}

/// What a pre-schema baseline records: its IDs and the `uname -sm` host.
struct LegacyBaseline {
    ids: BTreeSet<String>,
    host: Option<String>,
}

fn load_bench_baseline(path: &Path, full_update: bool) -> Result<LoadedBaseline> {
    if !path.exists() {
        return Ok(LoadedBaseline {
            baseline: None,
            legacy: None,
        });
    }
    let body = std::fs::read_to_string(path)
        .with_context(|| format!("reading baseline {}", path.display()))?;
    match parse_bench_baseline(&body) {
        Ok(baseline) => Ok(LoadedBaseline {
            baseline: Some(baseline),
            legacy: None,
        }),
        Err(error) if error.is_legacy() && full_update => {
            eprintln!(
                "{C_YELLOW}note:{C_RESET} {} is a pre-schema baseline; this full update replaces it",
                path.display()
            );
            Ok(LoadedBaseline {
                baseline: None,
                legacy: Some(read_legacy_baseline(&body)?),
            })
        }
        Err(error) => Err(error).with_context(|| format!("reading baseline {}", path.display())),
    }
}

/// The IDs under `benches` and the top-level `host` of a pre-schema baseline.
fn read_legacy_baseline(body: &str) -> Result<LegacyBaseline> {
    let value: Value = serde_json::from_str(body).context("parsing the pre-schema baseline")?;
    Ok(LegacyBaseline {
        ids: value
            .get("benches")
            .and_then(Value::as_object)
            .map(|benches| benches.keys().cloned().collect())
            .unwrap_or_default(),
        host: legacy_host(&value),
    })
}

/// The top-level `host` (`uname -sm`) of a pre-schema document.
fn legacy_host(document: &Value) -> Option<String> {
    document
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_owned)
}

/// This machine's `uname -sm`, the only host identity pre-schema documents
/// record.
fn this_legacy_host() -> Option<String> {
    let output = Command::new("uname").arg("-sm").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let host = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!host.is_empty()).then_some(host)
}

/// Refuse to replace a pre-schema document captured on another host.
///
/// A pre-schema baseline records only `uname -sm`, so the per-target rule
/// (`CaptureIdentity::target_mismatches`) cannot guard it. Until the owner's
/// full re-seed replaces it, an update must run on a host whose `uname -sm`
/// equals that field. A document without the field, or a host where
/// `uname -sm` fails, refuses too.
fn check_legacy_host(path: &Path, legacy: Option<&str>, this_host: Option<&str>) -> Result<()> {
    match (legacy, this_host) {
        (Some(legacy), Some(host)) if legacy == host => Ok(()),
        (Some(legacy), Some(host)) => bail!(
            "refusing to replace the pre-schema baseline {}: it was captured on {legacy:?} (`uname -sm`), and this host is {host:?}; a baseline is per target, so write this target's baseline to its own path",
            path.display()
        ),
        (Some(legacy), None) => bail!(
            "refusing to replace the pre-schema baseline {}: it was captured on {legacy:?}, and `uname -sm` failed on this host",
            path.display()
        ),
        (None, _) => bail!(
            "refusing to replace the pre-schema baseline {}: it records no host, so this update cannot show that it belongs to this target",
            path.display()
        ),
    }
}

fn validate_run_policy(args: &Args, calibration_id: Option<&str>) -> Result<()> {
    if args.host_override && args.update_baseline {
        bail!("--host-override cannot be combined with --update-baseline");
    }
    if args.alloc_only && args.update_baseline {
        bail!("--alloc-only records no wall time and cannot update a baseline");
    }
    if args.update_baseline && calibration_id.is_none() {
        bail!(
            "--update-baseline requires a non-empty {CALIBRATION_ID_ENV} naming the calibrated host"
        );
    }
    if !args.retire.is_empty() && !args.update_baseline {
        bail!("--retire only applies with --update-baseline");
    }
    Ok(())
}

fn validate_retire_requests(retire: &[String], universe: &BTreeSet<String>) -> Result<()> {
    if let Some(id) = retire.iter().find(|id| universe.contains(*id)) {
        bail!("cannot retire {id:?}: a benchmark still lists it");
    }
    Ok(())
}

/// Every `--retire` ID must be an entry of the loaded baseline, or already
/// retired there, so a mistyped ID fails instead of being retired for good.
fn validate_retire_known(retire: &[String], loaded: &LoadedBaseline, path: &Path) -> Result<()> {
    if let Some(id) = retire.iter().find(|id| !loaded.knows(id)) {
        bail!(
            "cannot retire {id:?}: {} has no entry or retired ID by that name (check the spelling)",
            path.display()
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Targets: a baseline is per target
// ---------------------------------------------------------------------------

/// A baseline captured for another target than this host's.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ForeignTarget {
    /// The baseline's target, as `target_label` prints it.
    baseline: String,
    /// This host's target.
    host: String,
}

impl ForeignTarget {
    /// `Some` when a target field is known on both sides and differs
    /// (`CaptureIdentity::target_mismatches`, the rule kui-canary shares).
    ///
    /// An unknown value is no evidence of another target, so such a run
    /// stays in the comparison, where `allocation_mismatches` fails closed
    /// and makes it a re-seed failure.
    fn between(baseline: &CaptureIdentity, current: &CaptureIdentity) -> Option<Self> {
        let differs = !baseline.target_mismatches(current).is_empty();
        differs.then(|| Self {
            baseline: target_label(baseline),
            host: target_label(current),
        })
    }

    /// The not-comparable notice that the gate and `verify-baseline` print.
    fn notice(&self) -> String {
        format!(
            "baseline was captured for {}; this host is {}; not comparable",
            self.baseline, self.host
        )
    }
}

/// `<target_triple> (<os>/<arch>)`.
fn target_label(identity: &CaptureIdentity) -> String {
    format!(
        "{} ({}/{})",
        identity.target_triple, identity.os, identity.arch
    )
}

fn print_not_comparable(foreign: &ForeignTarget, consequence: &str) {
    println!(
        "{C_YELLOW}note:{C_RESET} {}; {consequence}",
        foreign.notice()
    );
}

/// Whether the gate may compare with `baseline` on this host.
///
/// `Ok(Some(_))` means the baseline belongs to another target: the gate
/// prints the notice and exits 0 without listing or comparing. An update or
/// a retirement is refused there, because it would rewrite or retire
/// entries of another target's baseline.
fn check_gate_target(
    args: &Args,
    baseline: Option<&BenchBaseline>,
    current: &CaptureIdentity,
) -> Result<Option<ForeignTarget>> {
    let Some(foreign) =
        baseline.and_then(|baseline| ForeignTarget::between(&baseline.identity, current))
    else {
        return Ok(None);
    };
    if args.update_baseline || !args.retire.is_empty() {
        bail!(
            "refusing to update or retire entries of {}: {}; a baseline is per target, so keep this target's baseline at its own path with --baseline <path>",
            args.baseline.display(),
            foreign.notice()
        );
    }
    Ok(Some(foreign))
}

// ---------------------------------------------------------------------------
// The Criterion gate
// ---------------------------------------------------------------------------

/// Everything an update needs from the gate run.
struct GateRun<'a> {
    targets: &'a [BenchTarget],
    filter: Option<&'a str>,
    baseline: Option<&'a BenchBaseline>,
    observations: &'a BTreeMap<String, BenchObservation>,
    selection: &'a BenchSelection,
    current: &'a CaptureIdentity,
    retiring: &'a BTreeSet<String>,
    comparison: &'a BenchComparison,
}

fn run_criterion_gate(args: &Args) -> Result<()> {
    let calibration_id = calibration_id_from_env();
    validate_run_policy(args, calibration_id.as_deref())?;
    let filter = effective_filter(args.filter.as_deref(), args.quick);
    let loaded = load_bench_baseline(&args.baseline, args.update_baseline && filter.is_none())?;
    let current = CaptureIdentity::detect(
        "bench",
        calibration_id,
        Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
    );
    // A baseline is per target: on another target, build, list and compare
    // nothing, and never rewrite or retire its entries.
    if let Some(foreign) = check_gate_target(args, loaded.baseline.as_ref(), &current)? {
        print_not_comparable(
            &foreign,
            "the Criterion gate compared nothing (baselines are per target)",
        );
        return Ok(());
    }
    if let Some(legacy) = &loaded.legacy {
        check_legacy_host(
            &args.baseline,
            legacy.host.as_deref(),
            this_legacy_host().as_deref(),
        )?;
    }
    validate_retire_known(&args.retire, &loaded, &args.baseline)?;
    let targets = discover_bench_targets()?;
    if targets.is_empty() {
        bail!("no [[bench]] targets discovered via cargo metadata");
    }
    eprintln!("{C_DIM}listing benchmarks...{C_RESET}");
    let universe = list_bench_ids(&targets, &args.features, None)?;
    validate_selected_registry(&universe)?;
    let selected = match filter.as_deref() {
        Some(filter) => list_bench_ids(&targets, &args.features, Some(filter))?,
        None => universe.clone(),
    };
    if selected.is_empty() {
        bail!("the filter selects no benchmarks");
    }
    validate_retire_requests(&args.retire, &universe)?;
    let mut retiring: BTreeSet<String> = args.retire.iter().cloned().collect();
    let legacy_ids = loaded.legacy.iter().flat_map(|legacy| &legacy.ids);
    for id in legacy_ids.filter(|id| !universe.contains(*id)) {
        eprintln!("{C_YELLOW}note:{C_RESET} retiring pre-schema ID {id} (no benchmark lists it)");
        retiring.insert(id.clone());
    }
    let invocation = if args.alloc_only {
        BenchInvocation::AllocOnly
    } else {
        BenchInvocation::Measure
    };
    eprintln!("{C_DIM}running cargo bench...{C_RESET}");
    let (stdout, stderr) = run_bench_targets(
        &targets,
        &args.features,
        &args.cargo_args,
        invocation,
        filter.as_deref(),
    )?;
    let observations = parse_observations(&stdout, &stderr)?;
    let selection = BenchSelection {
        selected,
        universe,
        wall_measured: invocation == BenchInvocation::Measure,
    };
    let comparison = compare_benches(
        loaded.baseline.as_ref(),
        &observations,
        &selection,
        &current,
        &CompareOptions {
            wall_allowed: !args.host_override,
            retiring: &retiring,
            bytes_advisory,
        },
    );
    render_comparison(&comparison, !args.host_override);
    if args.update_baseline {
        let run = GateRun {
            targets: &targets,
            filter: filter.as_deref(),
            baseline: loaded.baseline.as_ref(),
            observations: &observations,
            selection: &selection,
            current: &current,
            retiring: &retiring,
            comparison: &comparison,
        };
        return update_baseline_file(args, &run);
    }
    if comparison.fails_gate() {
        eprintln!(
            "{C_RED}FAIL:{C_RESET} allocation regressions, missing or unexpected records, or a required re-seed (see the rows above)"
        );
        std::process::exit(1);
    }
    if comparison.count(BenchVerdict::New) > 0 {
        eprintln!(
            "{C_YELLOW}note:{C_RESET} {} benchmark(s) have no baseline entry; seed them with --update-baseline",
            comparison.count(BenchVerdict::New)
        );
    }
    Ok(())
}

fn update_baseline_file(args: &Args, run: &GateRun<'_>) -> Result<()> {
    if run.comparison.blocks_update() {
        bail!(
            "refusing to update {}: fix the MISSING, REMOVED, UNEXPECTED, DUPLICATE or RESURRECTED rows above (retire vanished IDs with --retire <id>)",
            args.baseline.display()
        );
    }
    eprintln!("{C_DIM}determinism pass: re-running the allocation samples with --test...{C_RESET}");
    let (stdout, stderr) = run_bench_targets(
        run.targets,
        &args.features,
        &[],
        BenchInvocation::AllocOnly,
        run.filter,
    )?;
    let second = parse_observations(&stdout, &stderr)?;
    let nondeterministic = nondeterministic_ids(run.observations, &second);
    for id in &nondeterministic {
        eprintln!(
            "{C_YELLOW}advisory:{C_RESET} {id}: allocation totals differ between the two passes; its allocation gate is advisory"
        );
    }
    let updated = apply_bench_update(
        run.baseline,
        run.observations,
        run.selection,
        run.current,
        &UpdatePlan {
            partial: run.filter.is_some(),
            retiring: run.retiring,
            nondeterministic: &nondeterministic,
        },
    )?;
    write_json_atomic(&args.baseline, &updated)?;
    eprintln!(
        "{C_GREEN}updated baseline:{C_RESET} {} ({} entries, {} retired, {} advisory)",
        args.baseline.display(),
        updated.benches.len(),
        updated.retired.len(),
        nondeterministic.len()
    );
    Ok(())
}

/// Whether an ID's byte counters are advisory, so only its counts gate
/// (F-78): the renderer's `wgpu`-region rows, `render/<scene>/<backend>/wgpu`.
///
/// wgpu sizes the trackers it allocates for each command encoder by the
/// number of buffers on the device, so these rows' bytes move with every
/// buffer a PR adds and with the order the rows run in; their counts do
/// not. A row renamed out of this pattern gates on bytes again.
fn bytes_advisory(id: &str) -> bool {
    id.starts_with("render/") && id.ends_with("/wgpu")
}

/// IDs whose first-pass allocation totals are missing from, or differ from,
/// the `--test` second pass, in a counter that gates ([`bytes_advisory`]).
fn nondeterministic_ids(
    first: &BTreeMap<String, BenchObservation>,
    second: &BTreeMap<String, BenchObservation>,
) -> BTreeSet<String> {
    first
        .iter()
        .filter_map(|(id, observation)| {
            let totals = observation.alloc?;
            let gates = |counter: &&AllocCounter| !(bytes_advisory(id) && counter.is_bytes());
            let repeated = second
                .get(id)
                .and_then(|again| again.alloc)
                .is_some_and(|again| {
                    AllocCounter::ALL
                        .iter()
                        .filter(gates)
                        .all(|counter| again.compare_rate(&totals, *counter) == Ordering::Equal)
                });
            (!repeated).then(|| id.clone())
        })
        .collect()
}

fn render_comparison(comparison: &BenchComparison, wall_allowed: bool) {
    if wall_allowed && !comparison.timing_mismatches.is_empty() {
        eprintln!(
            "{C_YELLOW}note:{C_RESET} wall time hidden: the baseline's timing identity differs ({}); a wall re-seed is required on this host",
            describe_mismatches(&comparison.timing_mismatches)
        );
    }
    for row in &comparison.rows {
        render_row(row);
    }
    let failing = comparison
        .rows
        .iter()
        .filter(|row| row.verdict.fails_gate())
        .count();
    println!();
    println!(
        "Summary: {} benches | {C_RED}{failing} failing{C_RESET} | {C_GREEN}{} improved{C_RESET} | {C_YELLOW}{} new{C_RESET} | {C_YELLOW}{} drift{C_RESET}",
        comparison.rows.len(),
        comparison.count(BenchVerdict::Improved),
        comparison.count(BenchVerdict::New),
        comparison.count(BenchVerdict::Drift),
    );
}

fn render_row(row: &BenchRow) {
    let color = if row.verdict.fails_gate() {
        C_RED
    } else {
        match row.verdict {
            BenchVerdict::Improved => C_GREEN,
            BenchVerdict::New | BenchVerdict::Drift | BenchVerdict::Retiring => C_YELLOW,
            _ => C_DIM,
        }
    };
    if row.detail.is_empty() {
        println!("{color}{:<12}{C_RESET} {}", row.verdict.label(), row.id);
    } else {
        println!(
            "{color}{:<12}{C_RESET} {} ({})",
            row.verdict.label(),
            row.id,
            row.detail
        );
    }
    for delta in &row.counters {
        if delta.ordering != Ordering::Equal {
            println!(
                "    {}/iter: {:.3} (was {:.3})",
                delta.counter.name(),
                delta.current_per_iter,
                delta.baseline_per_iter
            );
        }
    }
    if let Some(wall) = row.wall {
        println!(
            "    wall_ns_median: {} (was {}, {})",
            wall.current_ns,
            wall.baseline_ns,
            percent_change(wall.baseline_ns, wall.current_ns)
        );
    }
}

fn percent_change(baseline: u64, current: u64) -> String {
    if baseline == 0 {
        "n/a".to_owned()
    } else {
        format!(
            "{:+.1}%",
            (current as f64 - baseline as f64) / baseline as f64 * 100.0
        )
    }
}

// ---------------------------------------------------------------------------
// verify-baseline
// ---------------------------------------------------------------------------

fn run_verify_baseline(
    path: &Path,
    filter: Option<&str>,
    require_timing_identity: bool,
) -> Result<()> {
    let body = std::fs::read_to_string(path)
        .with_context(|| format!("reading baseline {}", path.display()))?;
    let baseline = parse_bench_baseline(&body)
        .with_context(|| format!("reading baseline {}", path.display()))?;
    let current = CaptureIdentity::detect(
        "bench",
        calibration_id_from_env(),
        Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
    );
    // Another target lists other benchmarks, and verify_baseline returns
    // before it reads the listing there, so skip building and listing.
    let (selected, universe) = if ForeignTarget::between(&baseline.identity, &current).is_some() {
        (BTreeSet::new(), BTreeSet::new())
    } else {
        let targets = discover_bench_targets()?;
        let universe = list_bench_ids(&targets, "", None)?;
        validate_selected_registry(&universe)?;
        let selected = match filter {
            Some(filter) => list_bench_ids(&targets, "", Some(filter))?,
            None => universe.clone(),
        };
        (selected, universe)
    };
    match verify_baseline(
        &baseline,
        &selected,
        &universe,
        &current,
        require_timing_identity,
    )? {
        Verification::Verified => println!(
            "validated {} selected entries of {} ({} retired) against this host",
            selected.len(),
            path.display(),
            baseline.retired.len()
        ),
        Verification::NotComparable(foreign) => print_not_comparable(
            &foreign,
            &format!(
                "{} is a valid baseline document, but its entries were not verified on this host",
                path.display()
            ),
        ),
    }
    Ok(())
}

/// What `verify_baseline` concluded.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Verification {
    /// Every check passed on a host of the baseline's target.
    Verified,
    /// The baseline belongs to another target, so nothing was compared.
    NotComparable(ForeignTarget),
}

/// The checks behind `verify-baseline`.
///
/// On a host of another target nothing is compared, so a benchmark that
/// the host does not list is never reported removed; requiring the timing
/// identity there fails, since no such host can match it. On the
/// baseline's target an empty selection fails, as in the Criterion gate.
fn verify_baseline(
    baseline: &BenchBaseline,
    selected: &BTreeSet<String>,
    universe: &BTreeSet<String>,
    current: &CaptureIdentity,
    require_timing_identity: bool,
) -> Result<Verification> {
    if let Some(foreign) = ForeignTarget::between(&baseline.identity, current) {
        if require_timing_identity {
            bail!(
                "{}; --require-timing-identity needs a host of the baseline's target",
                foreign.notice()
            );
        }
        return Ok(Verification::NotComparable(foreign));
    }
    if selected.is_empty() {
        bail!("the filter selects no benchmarks");
    }
    let missing: Vec<&String> = selected
        .iter()
        .filter(|id| !baseline.benches.contains_key(*id))
        .collect();
    if !missing.is_empty() {
        bail!("the baseline lacks selected benchmarks: {missing:?}");
    }
    let removed: Vec<&String> = baseline
        .benches
        .keys()
        .filter(|id| !universe.contains(*id))
        .collect();
    if !removed.is_empty() {
        bail!(
            "the baseline keeps entries whose benchmarks no longer exist: {removed:?}; retire them with --update-baseline --retire"
        );
    }
    let resurrected: Vec<&String> = baseline
        .retired
        .iter()
        .filter(|id| universe.contains(*id))
        .collect();
    if !resurrected.is_empty() {
        bail!("retired IDs exist again: {resurrected:?}");
    }
    for id in selected {
        let record = &baseline.benches[id];
        if is_selected_framework_id(id) && !record.alloc.is_measured() {
            bail!("{id}: canonical table and virtual-grid benchmarks must track allocations");
        }
        let identity = baseline.entry_identity(record);
        let allocation = identity.allocation_mismatches(current);
        if !allocation.is_empty() {
            bail!(
                "{id}: allocation identity differs ({}); re-seed",
                describe_mismatches(&allocation)
            );
        }
        if require_timing_identity {
            let timing = identity.timing_mismatches(current);
            if !timing.is_empty() {
                bail!(
                    "{id}: timing identity differs ({})",
                    describe_mismatches(&timing)
                );
            }
        }
    }
    Ok(Verification::Verified)
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() -> Result<()> {
    let args = Args::parse();
    match &args.command {
        Some(PerfSubcommand::App {
            scene,
            mode,
            frames,
            app_baseline,
            update_baseline,
            host_override,
            harness_bin,
            harness_package,
            harness_features,
        }) => app_gate::run(&app_gate::AppGateArgs {
            scene,
            mode,
            frames: *frames,
            app_baseline,
            update_baseline: *update_baseline,
            host_override: *host_override,
            harness_bin,
            harness_package,
            harness_features,
            calibration_id: calibration_id_from_env(),
        }),
        Some(PerfSubcommand::VerifyBaseline {
            baseline,
            filter,
            require_timing_identity,
        }) => run_verify_baseline(baseline, filter.as_deref(), *require_timing_identity),
        None => run_criterion_gate(&args),
    }
}

#[cfg(test)]
mod tests {
    use kui_perf_schema::{AllocGate, AllocTotals, UNKNOWN};

    use super::*;

    fn fixture_baseline() -> BenchBaseline {
        parse_bench_baseline(include_str!(
            "../../kui-perf-schema/tests/fixtures/bench_baseline_valid.json"
        ))
        .expect("baseline fixture")
    }

    fn ids(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn fixture_ids() -> BTreeSet<String> {
        ids(&[
            "clean_tree_reconcile/100",
            "frame_steady_state/table/vertical_scroll",
            "keyboard_dispatch/autofocus_root",
        ])
    }

    fn parse_args(extra: &[&str]) -> Args {
        Args::parse_from(std::iter::once("kui-perfcheck").chain(extra.iter().copied()))
    }

    #[test]
    fn parses_bencher_line_simple() {
        let line = "test keyed_list_churn/window/50 ... bench:        2650 ns/iter (+/- 6)";
        assert_eq!(
            parse_bencher_line(line),
            Some(("keyed_list_churn/window/50".to_owned(), 2_650))
        );
    }

    #[test]
    fn parses_bencher_line_with_thousand_separators() {
        let line = "test bench_x ... bench:   12,345 ns/iter (+/- 100)";
        assert_eq!(
            parse_bencher_line(line),
            Some(("bench_x".to_owned(), 12_345))
        );
    }

    #[test]
    fn rejects_non_bench_lines() {
        assert!(parse_bencher_line("running 13 tests").is_none());
        assert!(parse_bencher_line("test result: ok. 13 passed").is_none());
        assert!(parse_bencher_line("").is_none());
        assert!(parse_bencher_line("Compiling kui v0.1.0").is_none());
    }

    #[test]
    fn parses_list_output() {
        let stdout = "keyboard_dispatch/autofocus_root: benchmark\n   Compiling kui\n\
                      frame_steady_state/table/vertical_scroll: benchmark\n";
        assert_eq!(
            parse_list_output(stdout),
            [
                "keyboard_dispatch/autofocus_root",
                "frame_steady_state/table/vertical_scroll"
            ]
        );
    }

    #[test]
    fn observations_merge_wall_and_exact_allocation_records() {
        let stdout = "test foo ... bench:        100 ns/iter (+/- 1)\n\
                      test bar ... bench:        200 ns/iter (+/- 2)\n";
        let stderr = "[alloc-totals] foo: iters=128 allocs=640 deallocs=640 \
                      alloc_bytes=10240 dealloc_bytes=10240\n";
        let observations = parse_observations(stdout, stderr).expect("valid streams");
        assert_eq!(observations["foo"].wall_ns_median, Some(100));
        assert_eq!(observations["foo"].alloc.expect("allocations").allocs, 640);
        assert_eq!(observations["bar"].alloc, None);
        assert_eq!(observations["bar"].wall_records, 1);
    }

    #[test]
    fn duplicate_records_are_counted_not_merged() {
        let line = "test foo ... bench: 100 ns/iter (+/- 1)\n";
        let observations = parse_observations(&format!("{line}{line}"), "").expect("valid streams");
        assert_eq!(observations["foo"].wall_records, 2);
    }

    #[test]
    fn a_legacy_alloc_budget_line_is_rejected() {
        let stderr = "[alloc-budget] foo: allocs/iter=0.125 deallocs/iter=0.125 \
                      alloc_bytes/iter=2 dealloc_bytes/iter=2 (over 128 iterations)\n";
        assert!(parse_observations("", stderr).is_err());
    }

    #[test]
    fn bench_commands_are_locked_and_mode_specific() {
        let features = ["bench-internals".to_owned()];
        let extra = ["--measurement-time".to_owned(), "3".to_owned()];
        let measure = bench_command_args(
            "kui",
            "bench_virtual_grid",
            &features,
            BenchInvocation::Measure,
            Some("filter"),
            &extra,
        );
        let separator = measure.iter().position(|arg| arg == "--").unwrap();
        let locked = measure.iter().position(|arg| arg == "--locked").unwrap();
        assert!(locked < separator, "{measure:?}");
        assert!(measure.ends_with(&[
            "filter".to_owned(),
            "--measurement-time".to_owned(),
            "3".to_owned()
        ]));
        let alloc_only = bench_command_args(
            "kui",
            "bench_virtual_grid",
            &features,
            BenchInvocation::AllocOnly,
            Some("filter"),
            &extra,
        );
        assert!(alloc_only.iter().any(|arg| arg == "--test"));
        assert!(!alloc_only.iter().any(|arg| arg == "--measurement-time"));
        let list = bench_command_args(
            "kui",
            "bench_virtual_grid",
            &features,
            BenchInvocation::List,
            None,
            &extra,
        );
        assert_eq!(
            &list[list.len() - 2..],
            ["--".to_owned(), "--list".to_owned()]
        );
    }

    #[test]
    fn metadata_command_is_locked() {
        assert_eq!(
            metadata_command_args(),
            ["metadata", "--locked", "--no-deps", "--format-version=1"]
        );
    }

    #[test]
    fn bench_discovery_is_deterministic_and_preserves_required_features() {
        let metadata = serde_json::json!({
            "packages": [
                {
                    "name": "z-package",
                    "targets": [{
                        "name": "z-bench",
                        "kind": ["bench"],
                        "required-features": ["second", "first"]
                    }]
                },
                {
                    "name": "a-package",
                    "targets": [
                        {"name": "a-bench", "kind": ["bench"], "required-features": ["feature"]},
                        {"name": "a-package", "kind": ["lib"]}
                    ]
                }
            ]
        });
        assert_eq!(
            bench_targets_from_metadata(&metadata),
            vec![
                (
                    "a-package".to_owned(),
                    "a-bench".to_owned(),
                    vec!["feature".to_owned()],
                ),
                (
                    "z-package".to_owned(),
                    "z-bench".to_owned(),
                    vec!["first".to_owned(), "second".to_owned()],
                ),
            ]
        );
    }

    #[test]
    fn target_features_merge_and_dedupe() {
        assert_eq!(
            target_features(&["b".to_owned(), "a".to_owned()], " a, c ,"),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn quick_mode_selects_only_the_framework_representatives() {
        let framework_filters: Vec<&str> = QUICK_FILTERS
            .iter()
            .copied()
            .filter(|filter| filter.contains("frame_steady_state"))
            .collect();
        assert_eq!(
            framework_filters,
            [
                "^frame_steady_state/virtual_grid/vertical_scroll$",
                "^frame_steady_state/table/active_scrollbar_drag$",
                "^frame_steady_state/table/tile_publication$",
                "^frame_steady_state/overlay/visible_modal$",
            ]
        );
    }

    #[test]
    fn an_explicit_filter_wins_over_quick() {
        assert_eq!(effective_filter(Some("x"), true).as_deref(), Some("x"));
        assert_eq!(effective_filter(None, true), Some(QUICK_FILTERS.join("|")));
        assert_eq!(effective_filter(None, false), None);
    }

    #[test]
    fn the_canonical_registry_is_closed() {
        let mut universe = ids(&SELECTED_FRAMEWORK_IDS);
        universe.insert("keyboard_dispatch/autofocus_root".to_owned());
        validate_selected_registry(&universe).expect("exact registry");
        let mut missing = universe.clone();
        missing.remove(SELECTED_FRAMEWORK_IDS[18]);
        let error = validate_selected_registry(&missing).unwrap_err();
        assert!(
            error.to_string().contains(SELECTED_FRAMEWORK_IDS[18]),
            "{error:#}"
        );
        let mut legacy = universe;
        legacy.insert("frame_steady_state/table/legacy_scroll".to_owned());
        assert!(validate_selected_registry(&legacy).is_err());
    }

    /// `bench_table_scroll` lists the keyed-upsert rows under the table
    /// prefix, so a registry without any one of them stops every run before
    /// it compares a row.
    #[test]
    fn the_registry_admits_the_table_upsert_rows() {
        let upsert_rows = [
            "frame_steady_state/table/upsert_1_of_100k",
            "frame_steady_state/table/upsert_20_of_100k",
            "frame_steady_state/table/range_update",
        ];
        let mut universe = ids(&SELECTED_FRAMEWORK_IDS);
        universe.extend(ids(&upsert_rows));
        if let Err(error) = validate_selected_registry(&universe) {
            panic!("{error:#}");
        }
    }

    #[test]
    fn run_policy_guards_updates() {
        assert!(
            validate_run_policy(
                &parse_args(&["--update-baseline", "--host-override"]),
                Some("host")
            )
            .is_err()
        );
        assert!(
            validate_run_policy(
                &parse_args(&["--update-baseline", "--alloc-only"]),
                Some("host")
            )
            .is_err()
        );
        assert!(validate_run_policy(&parse_args(&["--update-baseline"]), None).is_err());
        assert!(validate_run_policy(&parse_args(&["--retire", "gone"]), Some("host")).is_err());
        validate_run_policy(
            &parse_args(&["--update-baseline", "--retire", "gone"]),
            Some("host"),
        )
        .expect("a calibrated update may retire");
        validate_run_policy(&parse_args(&["--alloc-only"]), None).expect("an alloc-only check");
    }

    #[test]
    fn a_listed_benchmark_cannot_be_retired() {
        let universe = ids(&["a"]);
        assert!(validate_retire_requests(&["a".to_owned()], &universe).is_err());
        validate_retire_requests(&["gone".to_owned()], &universe).expect("a vanished ID");
    }

    #[test]
    fn only_ids_the_baseline_knows_can_be_retired() {
        let path = Path::new("baseline.json");
        let loaded = LoadedBaseline {
            baseline: Some(fixture_baseline()),
            legacy: None,
        };
        let retire =
            |ids: &[&str]| -> Vec<String> { ids.iter().map(|id| (*id).to_owned()).collect() };
        validate_retire_known(
            &retire(&[
                "clean_tree_reconcile/100",
                "frame_steady_state/table_wheel_scroll_100k_x_10",
            ]),
            &loaded,
            path,
        )
        .expect("an entry, and an ID that is already retired");
        let error = validate_retire_known(&retire(&["clean_tree_reconcile/10O"]), &loaded, path)
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("clean_tree_reconcile/10O"), "{message}");
        assert!(message.contains("baseline.json"), "{message}");

        let absent = LoadedBaseline {
            baseline: None,
            legacy: None,
        };
        assert!(validate_retire_known(&retire(&["anything"]), &absent, path).is_err());
        validate_retire_known(&[], &absent, path).expect("nothing to retire");

        let legacy = LoadedBaseline {
            baseline: None,
            legacy: Some(LegacyBaseline {
                ids: ids(&["keyboard_dispatch/autofocus_root"]),
                host: None,
            }),
        };
        validate_retire_known(
            &retire(&["keyboard_dispatch/autofocus_root"]),
            &legacy,
            path,
        )
        .expect("an entry of the pre-schema baseline");
        assert!(validate_retire_known(&retire(&["typo"]), &legacy, path).is_err());
    }

    #[test]
    fn nondeterministic_ids_flag_differing_or_missing_second_passes() {
        let observed = |allocs| BenchObservation {
            wall_ns_median: Some(1),
            wall_records: 1,
            alloc: Some(AllocTotals {
                iters: 128,
                allocs,
                deallocs: allocs,
                alloc_bytes: 0,
                dealloc_bytes: 0,
            }),
            alloc_records: 1,
        };
        let first: BTreeMap<String, BenchObservation> = [
            ("same", observed(8)),
            ("flaky", observed(8)),
            ("gone", observed(8)),
        ]
        .into_iter()
        .map(|(id, observation)| (id.to_owned(), observation))
        .collect();
        let second: BTreeMap<String, BenchObservation> =
            [("same", observed(8)), ("flaky", observed(9))]
                .into_iter()
                .map(|(id, observation)| (id.to_owned(), observation))
                .collect();
        assert_eq!(
            nondeterministic_ids(&first, &second)
                .into_iter()
                .collect::<Vec<_>>(),
            ["flaky", "gone"]
        );
    }

    /// F-78 applies to the renderer's six `wgpu` rows and nothing else.
    #[test]
    fn bytes_are_advisory_on_the_renderer_wgpu_rows_only() {
        let scenes = [
            "quads_static/1k",
            "quads_static/145k",
            "quads_tick/1k",
            "quads_tick/145k",
            "rrect_dense",
            "lines_grid",
        ];
        for scene in scenes {
            assert!(bytes_advisory(&format!("render/{scene}/metal/wgpu")));
            assert!(!bytes_advisory(&format!("render/{scene}/metal/own")));
        }
        for id in [
            "frame_steady_state/table/vertical_scroll",
            "render/quads_static/1k/metal/wgpu_extra",
            "wgpu/render/quads",
            "text/render/x/wgpu",
        ] {
            assert!(!bytes_advisory(id), "{id}");
        }
    }

    /// The seed's determinism pass ignores a `wgpu` row's bytes, so a byte
    /// difference between the passes leaves its counts an exact gate.
    #[test]
    fn nondeterministic_ids_compare_only_counts_on_wgpu_rows() {
        let observed = |allocs, bytes| BenchObservation {
            wall_ns_median: Some(1),
            wall_records: 1,
            alloc: Some(AllocTotals {
                iters: 64,
                allocs,
                deallocs: allocs,
                alloc_bytes: bytes,
                dealloc_bytes: bytes,
            }),
            alloc_records: 1,
        };
        let map = |entries: &[(&str, BenchObservation)]| -> BTreeMap<String, BenchObservation> {
            entries
                .iter()
                .map(|(id, observation)| ((*id).to_owned(), *observation))
                .collect()
        };
        let wgpu = "render/quads_static/1k/metal/wgpu";
        let wgpu_count = "render/lines_grid/metal/wgpu";
        let own = "render/quads_static/1k/metal/own";
        let first = map(&[
            (wgpu, observed(2432, 506_880)),
            (wgpu_count, observed(2432, 506_880)),
            (own, observed(0, 0)),
        ]);
        let second = map(&[
            (wgpu, observed(2432, 502_272)),
            (wgpu_count, observed(2433, 506_880)),
            (own, observed(0, 16)),
        ]);
        assert_eq!(
            nondeterministic_ids(&first, &second)
                .into_iter()
                .collect::<Vec<_>>(),
            [wgpu_count, own]
        );
    }

    const LEGACY_BASELINE: &str =
        include_str!("../../kui-perf-schema/tests/fixtures/bench_baseline_legacy_v0.json");

    #[test]
    fn legacy_baseline_ids_and_host_are_read() {
        let legacy = read_legacy_baseline(LEGACY_BASELINE).expect("legacy JSON");
        assert_eq!(
            legacy.ids.into_iter().collect::<Vec<_>>(),
            ["keyboard_dispatch/autofocus_root"]
        );
        assert_eq!(legacy.host.as_deref(), Some("Darwin arm64"));
        let hostless = read_legacy_baseline(r#"{"benches": {}}"#).expect("legacy JSON");
        assert_eq!(hostless.host, None);
    }

    #[test]
    fn a_legacy_baseline_is_replaced_only_from_its_own_host() {
        let path = std::env::temp_dir().join(format!(
            "kui-perfcheck-legacy-baseline-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, LEGACY_BASELINE).expect("writes the fixture");
        let loaded = load_bench_baseline(&path, true);
        let _ = std::fs::remove_file(&path);
        let loaded = loaded.expect("a full update may replace a pre-schema baseline");
        assert!(loaded.baseline.is_none());
        let legacy = loaded.legacy.expect("the pre-schema baseline");
        let legacy_host = legacy.host.as_deref();

        check_legacy_host(&path, legacy_host, Some("Darwin arm64"))
            .expect("the host that captured it");
        for (this_host, needle) in [
            (Some("Linux x86_64"), "\"Linux x86_64\""),
            (Some("Darwin x86_64"), "\"Darwin x86_64\""),
            (None, "uname -sm"),
        ] {
            let error = check_legacy_host(&path, legacy_host, this_host).unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("refusing"), "{message}");
            assert!(message.contains(needle), "{message}");
            assert!(message.contains(&path.display().to_string()), "{message}");
        }
        let error = check_legacy_host(&path, None, Some("Darwin arm64")).unwrap_err();
        assert!(
            format!("{error:#}").contains("records no host"),
            "{error:#}"
        );
    }

    #[test]
    fn verify_baseline_accepts_a_complete_calibrated_baseline() {
        let baseline = fixture_baseline();
        let all = fixture_ids();
        verify_baseline(&baseline, &all, &all, &baseline.identity, true)
            .expect("complete and calibrated");
    }

    #[test]
    fn verify_baseline_rejects_an_empty_selection() {
        let baseline = fixture_baseline();
        let error = verify_baseline(
            &baseline,
            &BTreeSet::new(),
            &fixture_ids(),
            &baseline.identity,
            false,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("the filter selects no benchmarks"),
            "{error:#}"
        );
    }

    #[test]
    fn verify_baseline_rejects_gaps_leftovers_and_resurrections() {
        let baseline = fixture_baseline();
        let all = fixture_ids();
        let mut with_new = all.clone();
        with_new.insert("new/bench".to_owned());
        let gap = verify_baseline(&baseline, &with_new, &with_new, &baseline.identity, false)
            .unwrap_err();
        assert!(gap.to_string().contains("lacks selected"), "{gap:#}");
        let shrunk = ids(&[
            "clean_tree_reconcile/100",
            "keyboard_dispatch/autofocus_root",
        ]);
        let leftover =
            verify_baseline(&baseline, &shrunk, &shrunk, &baseline.identity, false).unwrap_err();
        assert!(
            leftover.to_string().contains("no longer exist"),
            "{leftover:#}"
        );
        let mut universe = all.clone();
        universe.insert("frame_steady_state/table_wheel_scroll_100k_x_10".to_owned());
        let resurrected =
            verify_baseline(&baseline, &all, &universe, &baseline.identity, false).unwrap_err();
        assert!(
            resurrected.to_string().contains("retired"),
            "{resurrected:#}"
        );
    }

    #[test]
    fn verify_baseline_checks_allocation_and_timing_identities() {
        let baseline = fixture_baseline();
        let all = fixture_ids();
        let other_cpu = CaptureIdentity {
            cpu_brand: "Apple M1".to_owned(),
            ..baseline.identity.clone()
        };
        verify_baseline(&baseline, &all, &all, &other_cpu, false)
            .expect("allocations only need target and toolchain");
        assert!(verify_baseline(&baseline, &all, &all, &other_cpu, true).is_err());
        let other_toolchain = CaptureIdentity {
            rustc_release: "1.97.0".to_owned(),
            ..baseline.identity.clone()
        };
        assert!(verify_baseline(&baseline, &all, &all, &other_toolchain, false).is_err());
    }

    #[test]
    fn canonical_benchmarks_must_track_allocations() {
        let mut baseline = fixture_baseline();
        let record = baseline
            .benches
            .get_mut("frame_steady_state/table/vertical_scroll")
            .expect("fixture entry");
        record.alloc = Metric::NotCaptured(NotCapturedReason::WallOnlyBenchmark);
        record.alloc_gate = AllocGate::Advisory;
        let all = fixture_ids();
        let error = verify_baseline(&baseline, &all, &all, &baseline.identity, false).unwrap_err();
        assert!(error.to_string().contains("canonical"), "{error:#}");
    }

    // -----------------------------------------------------------------------
    // Baselines are per target (owner amendment, 2026-09-23)
    // -----------------------------------------------------------------------

    /// The fixture baseline's capture, as a Linux x86_64 host would detect it.
    fn linux_host(baseline: &BenchBaseline) -> CaptureIdentity {
        CaptureIdentity {
            target_triple: "x86_64-unknown-linux-gnu".to_owned(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            cpu_brand: "AMD EPYC 7B13".to_owned(),
            ..baseline.identity.clone()
        }
    }

    /// Another Mac of the baseline's target: other CPU, same target.
    fn other_mac(baseline: &BenchBaseline) -> CaptureIdentity {
        CaptureIdentity {
            cpu_brand: "Apple M1".to_owned(),
            logical_cores: 8,
            ..baseline.identity.clone()
        }
    }

    #[test]
    fn a_baseline_for_another_target_is_not_comparable() {
        let baseline = fixture_baseline();
        let linux = linux_host(&baseline);
        let checks: [&[&str]; 4] = [&[], &["--alloc-only"], &["--host-override"], &["--quick"]];
        for flags in checks {
            let foreign = check_gate_target(&parse_args(flags), Some(&baseline), &linux)
                .expect("a check run on another target is not refused")
                .expect("the baseline belongs to another target");
            assert_eq!(
                foreign.notice(),
                "baseline was captured for aarch64-apple-darwin (macos/aarch64); \
                 this host is x86_64-unknown-linux-gnu (linux/x86_64); not comparable"
            );
        }
    }

    #[test]
    fn a_foreign_target_refuses_updates_and_retirements() {
        let baseline = fixture_baseline();
        let linux = linux_host(&baseline);
        let writes: [&[&str]; 3] = [
            &["--update-baseline"],
            &["--update-baseline", "--retire", "gone"],
            &["--retire", "gone"],
        ];
        for flags in writes {
            let error = check_gate_target(&parse_args(flags), Some(&baseline), &linux).unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("refusing"), "{message}");
            assert!(message.contains("not comparable"), "{message}");
        }
        assert_eq!(
            check_gate_target(&parse_args(&["--update-baseline"]), None, &linux)
                .expect("without a baseline there is nothing to rewrite"),
            None
        );
    }

    #[test]
    fn only_a_known_differing_target_field_makes_a_baseline_foreign() {
        let baseline = fixture_baseline();
        let root = &baseline.identity;
        let other_toolchain = CaptureIdentity {
            rustc_release: "1.97.0".to_owned(),
            ..other_mac(&baseline)
        };
        assert_eq!(
            ForeignTarget::between(root, &other_toolchain),
            None,
            "another host or toolchain of the same target stays comparable (and re-seeds)"
        );
        let arm64e = CaptureIdentity {
            target_triple: "arm64e-apple-darwin".to_owned(),
            ..root.clone()
        };
        assert!(
            ForeignTarget::between(root, &arm64e).is_some(),
            "the triple alone differs"
        );
        let unknown_triple = CaptureIdentity {
            target_triple: UNKNOWN.to_owned(),
            ..root.clone()
        };
        assert_eq!(
            ForeignTarget::between(root, &unknown_triple),
            None,
            "an unknown triple is no evidence of another target"
        );
        assert!(
            !root.allocation_mismatches(&unknown_triple).is_empty(),
            "so the comparison fails closed as a re-seed instead"
        );
        let unknown_linux = CaptureIdentity {
            target_triple: UNKNOWN.to_owned(),
            ..linux_host(&baseline)
        };
        assert!(
            ForeignTarget::between(root, &unknown_linux).is_some(),
            "os and arch still differ"
        );
    }

    #[test]
    fn verify_baseline_on_a_foreign_target_reports_not_comparable_not_removed() {
        let baseline = fixture_baseline();
        let linux = linux_host(&baseline);
        // A Linux run lists fewer benchmarks (macOS-only targets register none).
        let listed = ids(&[
            "clean_tree_reconcile/100",
            "keyboard_dispatch/autofocus_root",
        ]);
        let outcome = verify_baseline(&baseline, &listed, &listed, &linux, false)
            .expect("another target is not a failure");
        assert_eq!(
            outcome,
            Verification::NotComparable(
                ForeignTarget::between(&baseline.identity, &linux).expect("foreign")
            )
        );
        let error = verify_baseline(&baseline, &listed, &listed, &linux, true).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("not comparable"), "{message}");
        assert!(!message.contains("no longer exist"), "{message}");
    }

    #[test]
    fn a_same_target_host_still_fails_a_vanished_benchmark() {
        let baseline = fixture_baseline();
        let mac = other_mac(&baseline);
        assert_eq!(
            check_gate_target(&parse_args(&["--alloc-only"]), Some(&baseline), &mac)
                .expect("a check run"),
            None
        );
        let listed = ids(&[
            "clean_tree_reconcile/100",
            "keyboard_dispatch/autofocus_root",
        ]);
        let zero = AllocTotals {
            iters: 128,
            allocs: 0,
            deallocs: 0,
            alloc_bytes: 0,
            dealloc_bytes: 0,
        };
        let observations: BTreeMap<String, BenchObservation> = [
            ("clean_tree_reconcile/100", None),
            ("keyboard_dispatch/autofocus_root", Some(zero)),
        ]
        .into_iter()
        .map(|(id, alloc)| {
            let observation = BenchObservation {
                wall_ns_median: None,
                wall_records: 0,
                alloc,
                alloc_records: u32::from(alloc.is_some()),
            };
            (id.to_owned(), observation)
        })
        .collect();
        let retiring = BTreeSet::new();
        let comparison = compare_benches(
            Some(&baseline),
            &observations,
            &BenchSelection {
                selected: listed.clone(),
                universe: listed.clone(),
                wall_measured: false,
            },
            &mac,
            &CompareOptions {
                wall_allowed: true,
                retiring: &retiring,
                bytes_advisory,
            },
        );
        let failing: Vec<(&str, BenchVerdict)> = comparison
            .rows
            .iter()
            .filter(|row| row.verdict.fails_gate())
            .map(|row| (row.id.as_str(), row.verdict))
            .collect();
        assert_eq!(
            failing,
            [(
                "frame_steady_state/table/vertical_scroll",
                BenchVerdict::Removed
            )]
        );
        let error = verify_baseline(&baseline, &listed, &listed, &mac, false).unwrap_err();
        assert!(error.to_string().contains("no longer exist"), "{error:#}");
    }

    #[test]
    fn the_dedicated_workflow_delegates_its_registry_checks_to_the_binary() {
        let workflow = include_str!("../../../.github/workflows/perfcheck.yml");
        assert!(
            workflow.contains("-- verify-baseline"),
            "workflow must pass verify-baseline to the binary"
        );
        assert!(
            !workflow.contains("python3 - <<'PY'"),
            "the canonical registry lives in the binary, not in workflow Python (QA-04)"
        );
        assert!(workflow.contains("--require-timing-identity"));
    }
}
