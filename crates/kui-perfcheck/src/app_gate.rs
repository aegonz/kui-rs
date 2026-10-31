//! `cargo perfcheck app`: gate one kui-perf-harness run against a baseline.
//!
//! Both documents are `kui_perf_schema::AppReport`s, parsed and validated
//! by the schema before anything is compared or written.
//!
//! - A metric the baseline measured but the current run did not is a
//!   failure (`MISSING`), never an improvement (QA-01).
//! - Render-count rows (`render_primitives`, `render_vertices`) are
//!   hard-gated in both modes. Allocation rows are hard-gated offscreen
//!   only; windowed allocation samples are store-last, so there they report
//!   drift. Both runs must use the counting allocator and share the
//!   baseline's target and toolchain (QA-02); otherwise the gate stops and
//!   asks for a re-seed.
//! - Timing rows appear only when the full timing identity matches.
//!   `render_cpu_ns.p50` and `render_gpu_submit_ns.p50` then fail at +15%
//!   (PERF-34, MS-06); the other timing rows report drift at +10%.
//! - Windowed runs keep the exact delivery-conservation contract, and their
//!   present-submission tails fail at +10% when calibrated.
//! - An absent baseline makes every row new. `--update-baseline` writes the
//!   full current report atomically. It needs `KUI_PERFCHECK_CALIBRATION_ID`,
//!   and the harness report must record that same calibration ID. A
//!   pre-schema baseline is replaced only from the host (`uname -sm`) it
//!   records.
//! - The harness writes its report to a temporary file, which is removed
//!   once the report parses. A report the schema rejects is kept, and the
//!   error names it.

use std::cmp::Ordering;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use kui_perf_schema::{
    AllocatorMode, AppReport, CALIBRATION_ID_ENV, DeliverySection, Distribution, DriverMode,
    Metric, describe_mismatches, parse_app_report, write_json_atomic,
};

use crate::{C_DIM, C_GREEN, C_RED, C_RESET, C_YELLOW};

/// Advisory drift threshold for calibrated timing rows, in percent.
const SOFT_DRIFT_PCT: u64 = 10;

/// Hard threshold for calibrated render sub-component timing, in percent.
const HARD_TIMING_PCT: u64 = 15;

/// Inputs of one `cargo perfcheck app` run.
pub(crate) struct AppGateArgs<'a> {
    pub(crate) scene: &'a str,
    pub(crate) mode: &'a str,
    pub(crate) frames: u64,
    pub(crate) app_baseline: &'a Path,
    pub(crate) update_baseline: bool,
    pub(crate) host_override: bool,
    pub(crate) harness_bin: &'a str,
    pub(crate) harness_package: &'a str,
    pub(crate) harness_features: &'a str,
    pub(crate) calibration_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppVerdict {
    Same,
    Improved,
    RegressedHard,
    RegressedSoft,
    New,
    Missing,
}

impl AppVerdict {
    const fn fails(self) -> bool {
        matches!(self, Self::RegressedHard | Self::Missing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    /// Any increase fails.
    Hard,
    /// Any increase is drift.
    Advisory,
    /// Timing: drift from +10%, a failure from `hard_pct` when set.
    Timing { hard_pct: Option<u64> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    field: &'static str,
    baseline: Option<u64>,
    current: Option<u64>,
    verdict: AppVerdict,
}

/// Run the harness and gate its report.
pub(crate) fn run(args: &AppGateArgs<'_>) -> Result<()> {
    if args.host_override && args.update_baseline {
        bail!("--host-override cannot be combined with --update-baseline");
    }
    if args.update_baseline && args.calibration_id.is_none() {
        bail!(
            "app baseline updates require a non-empty {CALIBRATION_ID_ENV} naming the calibrated host"
        );
    }
    let current = invoke_harness(args)?;
    // Identity is a hard input contract, checked before any baseline read or
    // write: a user-closed partial window never passes as the requested run.
    validate_app_report_identity(&current, args.scene, args.mode, args.frames)?;
    validate_present_submission_coverage(&current, None)?;
    let baseline = load_app_baseline(
        args.app_baseline,
        args.update_baseline,
        crate::this_legacy_host,
    )?;
    validate_app_baseline_identity(baseline.as_ref(), args.scene, args.mode, args.frames)?;
    if args.update_baseline {
        if current.instrumentation.allocator != AllocatorMode::Counting {
            bail!(
                "refusing to seed an app baseline without the counting allocator; dhat builds are diagnostic-only"
            );
        }
        validate_update_calibration(&current, args.calibration_id.as_deref())?;
        write_json_atomic(args.app_baseline, &current)?;
        eprintln!(
            "{C_GREEN}updated app baseline:{C_RESET} {}",
            args.app_baseline.display()
        );
        return Ok(());
    }
    let Some(baseline) = baseline else {
        println!(
            "{C_YELLOW}new{C_RESET}        no app baseline at {}; every row is new. Seed it with --update-baseline and {CALIBRATION_ID_ENV}.",
            args.app_baseline.display()
        );
        return Ok(());
    };
    compare_with_baseline(&baseline, &current, args.host_override)
}

fn compare_with_baseline(
    baseline: &AppReport,
    current: &AppReport,
    host_override: bool,
) -> Result<()> {
    let counting = baseline.instrumentation.allocator == AllocatorMode::Counting
        && current.instrumentation.allocator == AllocatorMode::Counting;
    if !counting {
        bail!(
            "allocation gates need the counting allocator in both runs; dhat builds are diagnostic-only"
        );
    }
    let allocation = baseline.identity.allocation_mismatches(&current.identity);
    if !allocation.is_empty() {
        bail!(
            "the app baseline was captured under another target or toolchain ({}); re-seed it on this host with --update-baseline",
            describe_mismatches(&allocation)
        );
    }
    let calibrated = timing_calibrated(baseline, current, host_override);
    if host_override {
        eprintln!(
            "{C_YELLOW}note:{C_RESET} --host-override keeps the allocation and count gates but hides timing rows"
        );
    } else if !calibrated {
        eprintln!(
            "{C_YELLOW}note:{C_RESET} timing rows hidden: the baseline's timing identity differs ({}); a wall re-seed is required on this host",
            describe_mismatches(&baseline.identity.timing_mismatches(&current.identity))
        );
    }
    let tails = tails_calibrated(current, baseline, calibrated)?;
    println!(
        "{C_DIM}=== {} ({}){C_RESET}",
        current.scene,
        current.mode.as_str()
    );
    let rows = gate_rows(baseline, current, calibrated, tails);
    let mut failures = 0_usize;
    let mut drifts = 0_usize;
    for row in &rows {
        render_row(row);
        if row.verdict.fails() {
            failures += 1;
        } else if row.verdict == AppVerdict::RegressedSoft {
            drifts += 1;
        }
    }
    if let Some(delivery) = current.delivery.measured() {
        render_delivery(delivery);
    }
    println!();
    println!("Summary: {C_RED}{failures} regressions{C_RESET} | {C_YELLOW}{drifts} drift{C_RESET}");
    if failures > 0 {
        eprintln!(
            "{C_RED}FAIL:{C_RESET} {failures} app-level field(s) regressed or went missing (hard gate)"
        );
        std::process::exit(1);
    }
    Ok(())
}

/// An update seeds the baseline's calibration, so the harness report must
/// record the `KUI_PERFCHECK_CALIBRATION_ID` this gate read. A harness that
/// ignores the variable would otherwise seed an uncalibrated baseline, and
/// every later run would silently hide its timing rows.
fn validate_update_calibration(current: &AppReport, expected: Option<&str>) -> Result<()> {
    let Some(expected) = expected else {
        bail!(
            "app baseline updates require a non-empty {CALIBRATION_ID_ENV} naming the calibrated host"
        );
    };
    match current.identity.calibration_id.measured() {
        Some(recorded) if recorded == expected => Ok(()),
        Some(recorded) => bail!(
            "refusing to seed an app baseline: the harness recorded calibration_id {recorded:?}, but {CALIBRATION_ID_ENV} is {expected:?}"
        ),
        None => bail!(
            "refusing to seed an app baseline: the harness report records no calibration_id; the harness must read {CALIBRATION_ID_ENV} ({expected:?})"
        ),
    }
}

fn timing_calibrated(baseline: &AppReport, current: &AppReport, host_override: bool) -> bool {
    !host_override
        && baseline
            .identity
            .timing_mismatches(&current.identity)
            .is_empty()
}

/// Whether windowed present-submission tails can be compared. A diagnostic
/// (uncalibrated) run never validates the baseline's population.
fn tails_calibrated(current: &AppReport, baseline: &AppReport, calibrated: bool) -> Result<bool> {
    if !calibrated {
        return Ok(false);
    }
    validate_present_submission_coverage(current, Some(baseline))
}

fn p50(distribution: &Distribution) -> u64 {
    distribution.p50
}

fn p95(distribution: &Distribution) -> u64 {
    distribution.p95
}

fn p99(distribution: &Distribution) -> u64 {
    distribution.p99
}

#[allow(clippy::too_many_lines)] // one `push_row` call per gated row.
fn gate_rows(baseline: &AppReport, current: &AppReport, calibrated: bool, tails: bool) -> Vec<Row> {
    let mut rows = presence_rows(baseline, current);
    let allocation = if current.mode == DriverMode::Offscreen {
        Policy::Hard
    } else {
        Policy::Advisory
    };
    let (b, c) = (baseline, current);
    push_row(
        &mut rows,
        "allocs_per_frame.p50",
        &b.allocs_per_frame,
        &c.allocs_per_frame,
        p50,
        allocation,
    );
    push_row(
        &mut rows,
        "allocs_per_frame.p95",
        &b.allocs_per_frame,
        &c.allocs_per_frame,
        p95,
        allocation,
    );
    push_row(
        &mut rows,
        "alloc_bytes_per_frame.p95",
        &b.alloc_bytes_per_frame,
        &c.alloc_bytes_per_frame,
        p95,
        allocation,
    );
    push_row(
        &mut rows,
        "render_primitives.p95",
        &b.render_primitives,
        &c.render_primitives,
        p95,
        Policy::Hard,
    );
    push_row(
        &mut rows,
        "render_vertices.p95",
        &b.render_vertices,
        &c.render_vertices,
        p95,
        Policy::Hard,
    );
    if calibrated {
        let soft = Policy::Timing { hard_pct: None };
        let hard = Policy::Timing {
            hard_pct: Some(HARD_TIMING_PCT),
        };
        push_row(&mut rows, "wall_ns.p50", &b.wall_ns, &c.wall_ns, p50, soft);
        push_row(&mut rows, "wall_ns.p95", &b.wall_ns, &c.wall_ns, p95, soft);
        push_row(
            &mut rows,
            "render_ns.p50",
            &b.render_ns,
            &c.render_ns,
            p50,
            soft,
        );
        push_row(
            &mut rows,
            "render_ns.p95",
            &b.render_ns,
            &c.render_ns,
            p95,
            soft,
        );
        push_row(
            &mut rows,
            "rebuild_ns.p95",
            &b.rebuild_ns,
            &c.rebuild_ns,
            p95,
            soft,
        );
        push_row(
            &mut rows,
            "layout_ns.p95",
            &b.layout_ns,
            &c.layout_ns,
            p95,
            soft,
        );
        push_row(
            &mut rows,
            "render_cpu_ns.p50",
            &b.render_cpu_ns,
            &c.render_cpu_ns,
            p50,
            hard,
        );
        push_row(
            &mut rows,
            "render_cpu_ns.p95",
            &b.render_cpu_ns,
            &c.render_cpu_ns,
            p95,
            soft,
        );
        push_row(
            &mut rows,
            "render_gpu_submit_ns.p50",
            &b.render_gpu_submit_ns,
            &c.render_gpu_submit_ns,
            p50,
            hard,
        );
        push_row(
            &mut rows,
            "render_gpu_submit_ns.p95",
            &b.render_gpu_submit_ns,
            &c.render_gpu_submit_ns,
            p95,
            soft,
        );
    }
    if tails && let (Some(bd), Some(cd)) = (b.delivery.measured(), c.delivery.measured()) {
        let tail = Policy::Timing {
            hard_pct: Some(SOFT_DRIFT_PCT),
        };
        push_row(
            &mut rows,
            "publish_to_present_submission_ns.p95",
            &bd.publish_to_present_submission_ns,
            &cd.publish_to_present_submission_ns,
            p95,
            tail,
        );
        push_row(
            &mut rows,
            "publish_to_present_submission_ns.p99",
            &bd.publish_to_present_submission_ns,
            &cd.publish_to_present_submission_ns,
            p99,
            tail,
        );
        push_row(
            &mut rows,
            "render_thread_present_submission_ns.p95",
            &bd.render_thread_present_submission_ns,
            &cd.render_thread_present_submission_ns,
            p95,
            tail,
        );
        push_row(
            &mut rows,
            "render_thread_present_submission_ns.p99",
            &bd.render_thread_present_submission_ns,
            &cd.render_thread_present_submission_ns,
            p99,
            tail,
        );
    }
    rows
}

/// A `MISSING` row for every per-frame metric the baseline measured and the
/// current run did not.
fn presence_rows(baseline: &AppReport, current: &AppReport) -> Vec<Row> {
    baseline
        .per_frame_metrics()
        .into_iter()
        .zip(current.per_frame_metrics())
        .filter(|((_, before), (_, after))| before.is_measured() && !after.is_measured())
        .map(|((field, _), _)| Row {
            field,
            baseline: None,
            current: None,
            verdict: AppVerdict::Missing,
        })
        .collect()
}

fn push_row(
    rows: &mut Vec<Row>,
    field: &'static str,
    baseline: &Metric<Distribution>,
    current: &Metric<Distribution>,
    pick: fn(&Distribution) -> u64,
    policy: Policy,
) {
    let before = baseline.measured().map(pick);
    let after = current.measured().map(pick);
    let verdict = match (before, after) {
        (Some(before), Some(after)) => diff_values(before, after, policy),
        (None, Some(_)) => AppVerdict::New,
        // A value the baseline had and the run lacks is reported once by
        // `presence_rows`; with neither side measured there is no row.
        (_, None) => return,
    };
    rows.push(Row {
        field,
        baseline: before,
        current: after,
        verdict,
    });
}

fn diff_values(baseline: u64, current: u64, policy: Policy) -> AppVerdict {
    match current.cmp(&baseline) {
        Ordering::Equal => AppVerdict::Same,
        Ordering::Less => AppVerdict::Improved,
        Ordering::Greater => match policy {
            Policy::Hard => AppVerdict::RegressedHard,
            Policy::Advisory => AppVerdict::RegressedSoft,
            Policy::Timing { hard_pct } => {
                if hard_pct.is_some_and(|pct| increased_by_at_least(baseline, current, pct)) {
                    AppVerdict::RegressedHard
                } else if increased_by_at_least(baseline, current, SOFT_DRIFT_PCT) {
                    AppVerdict::RegressedSoft
                } else {
                    AppVerdict::Same
                }
            }
        },
    }
}

/// True when `current` is at least `pct` percent above `baseline`, exactly.
fn increased_by_at_least(baseline: u64, current: u64, pct: u64) -> bool {
    u128::from(current) * 100 >= u128::from(baseline) * (u128::from(pct) + 100)
}

fn render_row(row: &Row) {
    let (color, label) = match row.verdict {
        AppVerdict::Same => (C_DIM, "same"),
        AppVerdict::Improved => (C_GREEN, "improved"),
        AppVerdict::RegressedHard => (C_RED, "REGRESSION"),
        AppVerdict::RegressedSoft => (C_YELLOW, "drift+"),
        AppVerdict::New => (C_YELLOW, "new"),
        AppVerdict::Missing => (C_RED, "MISSING"),
    };
    match (row.baseline, row.current) {
        (Some(before), Some(after)) => println!(
            "  {color}{label:<10}{C_RESET} {}: {after} (was {before}, {})",
            row.field,
            percent_text(before, after)
        ),
        (None, Some(after)) => println!(
            "  {color}{label:<10}{C_RESET} {}: {after} (no baseline value)",
            row.field
        ),
        _ => println!(
            "  {color}{label:<10}{C_RESET} {}: not captured (the baseline measured it)",
            row.field
        ),
    }
}

fn percent_text(baseline: u64, current: u64) -> String {
    if baseline == 0 {
        "n/a".to_owned()
    } else {
        format!(
            "{:+.1}%",
            (current as f64 - baseline as f64) / baseline as f64 * 100.0
        )
    }
}

fn render_delivery(delivery: &DeliverySection) {
    println!(
        "  {C_DIM}delivery{C_RESET} submitted: {}, published: {}, starting in-flight: {}, ratio: {} ppm, overwrites: {}, failures: {}, latency samples: {}",
        delivery.present_submission_count,
        delivery.published_frame_count,
        delivery.starting_inflight_frame_count,
        delivery.delivery_ratio_ppm,
        delivery.mailbox_overwrite_count,
        delivery.present_submission_failure_count,
        delivery.publish_to_present_submission_sample_count,
    );
    println!(
        "  {C_DIM}diagnostic{C_RESET} writer contentions: {}, sampler missed submissions: {}",
        delivery.present_submission_writer_contentions, delivery.sampler_missed_submission_count,
    );
}

fn validate_app_report_identity(
    current: &AppReport,
    scene: &str,
    mode: &str,
    frames: u64,
) -> Result<()> {
    if current.scene != scene {
        bail!(
            "app harness returned scene {:?}, requested {scene:?}",
            current.scene
        );
    }
    if current.mode.as_str() != mode {
        bail!(
            "app harness returned mode {:?}, requested {mode:?}",
            current.mode.as_str()
        );
    }
    if current.frames != frames {
        bail!(
            "app harness returned {} frames, requested {frames}; partial captures cannot seed or pass the gate",
            current.frames
        );
    }
    Ok(())
}

fn validate_app_baseline_identity(
    baseline: Option<&AppReport>,
    scene: &str,
    mode: &str,
    frames: u64,
) -> Result<()> {
    let Some(baseline) = baseline else {
        return Ok(());
    };
    if baseline.scene != scene {
        bail!(
            "app baseline scene {:?} does not match requested scene {scene:?}",
            baseline.scene
        );
    }
    if baseline.mode.as_str() != mode {
        bail!(
            "app baseline mode {:?} does not match requested mode {mode:?}",
            baseline.mode.as_str()
        );
    }
    if baseline.frames != frames {
        bail!(
            "app baseline has {} frames, requested {frames}",
            baseline.frames
        );
    }
    Ok(())
}

/// Exact publication-to-terminal conservation and latency coverage. The
/// dedicated runner has a no-loss contract: every published frame must
/// terminate as a returned submission with one latency sample. An
/// empty-damage skip (KUI v2 V1-D14) counts in
/// `present_submission_failure_count` with the surface failures, so it
/// breaks this contract too: a windowed scene must change on every frame it
/// publishes. A frame a newer publication replaced after its acquire (A9)
/// counts there too, so a windowed scene must also never publish while the
/// render thread acquires.
fn validate_windowed_delivery(delivery: &DeliverySection, frames: u64, label: &str) -> Result<()> {
    if delivery.sampler_missed_submission_count != 0 {
        bail!(
            "{label} missed {} present submissions between sampler polls",
            delivery.sampler_missed_submission_count
        );
    }
    if delivery.ending_inflight_frame_count != 0 {
        bail!(
            "{label} ended with {} in-flight frames",
            delivery.ending_inflight_frame_count
        );
    }
    if delivery.published_frame_id_span != delivery.published_frame_count {
        bail!(
            "{label} publication frame-id span {} does not match {} published frames",
            delivery.published_frame_id_span,
            delivery.published_frame_count
        );
    }
    let entered = u128::from(delivery.starting_inflight_frame_count)
        + u128::from(delivery.published_frame_count);
    let terminal = u128::from(delivery.mailbox_overwrite_count)
        + u128::from(delivery.present_submission_count)
        + u128::from(delivery.present_submission_failure_count);
    if entered != terminal + u128::from(delivery.ending_inflight_frame_count) {
        bail!(
            "{label} delivery population is not conserved: {entered} entered, {terminal} terminal"
        );
    }
    if delivery.publish_to_present_submission_sample_count != delivery.present_submission_count {
        bail!(
            "{label} has {} latency samples for {} independent present submissions",
            delivery.publish_to_present_submission_sample_count,
            delivery.present_submission_count
        );
    }
    if delivery.present_submission_count < frames {
        bail!(
            "{label} has {} present submissions for {frames} sampled frames",
            delivery.present_submission_count
        );
    }
    let computed = u64::try_from(
        (u128::from(delivery.present_submission_count) * 1_000_000)
            .checked_div(terminal)
            .unwrap_or(0),
    )
    .map_err(|_| anyhow::anyhow!("{label} delivery ratio exceeded the report domain"))?;
    if delivery.delivery_ratio_ppm != computed {
        bail!(
            "{label} delivery ratio metadata is inconsistent: reported {} ppm, computed {computed} ppm",
            delivery.delivery_ratio_ppm
        );
    }
    if computed != 1_000_000 {
        bail!(
            "{label} delivery lost frames: {}/{terminal} terminal frames survived ({computed} ppm)",
            delivery.present_submission_count
        );
    }
    Ok(())
}

fn validate_present_submission_distribution(
    label: &str,
    metric: &Metric<Distribution>,
) -> Result<()> {
    let Some(distribution) = metric.measured() else {
        bail!("{label} was not captured");
    };
    if distribution.p50 == 0 || distribution.mean == 0 {
        bail!(
            "invalid {label} distribution: a present submission cannot take 0 ns (p50 {}, mean {})",
            distribution.p50,
            distribution.mean
        );
    }
    Ok(())
}

/// Validate the windowed delivery population of `current`, and of
/// `baseline` when given. Returns whether the tails are comparable.
fn validate_present_submission_coverage(
    current: &AppReport,
    baseline: Option<&AppReport>,
) -> Result<bool> {
    if current.mode != DriverMode::Windowed {
        return Ok(false);
    }
    let Some(delivery) = current.delivery.measured() else {
        bail!("windowed perfcheck report has no delivery section");
    };
    validate_windowed_delivery(delivery, current.frames, "windowed perfcheck")?;
    validate_present_submission_distribution(
        "publish_to_present_submission_ns",
        &delivery.publish_to_present_submission_ns,
    )?;
    validate_present_submission_distribution(
        "render_thread_present_submission_ns",
        &delivery.render_thread_present_submission_ns,
    )?;
    let Some(baseline) = baseline else {
        return Ok(false);
    };
    if baseline.mode != DriverMode::Windowed {
        return Ok(false);
    }
    let Some(baseline_delivery) = baseline.delivery.measured() else {
        bail!("windowed app baseline has no delivery section");
    };
    validate_windowed_delivery(baseline_delivery, baseline.frames, "windowed app baseline")?;
    validate_present_submission_distribution(
        "baseline publish_to_present_submission_ns",
        &baseline_delivery.publish_to_present_submission_ns,
    )?;
    validate_present_submission_distribution(
        "baseline render_thread_present_submission_ns",
        &baseline_delivery.render_thread_present_submission_ns,
    )?;
    Ok(true)
}

/// Load the app baseline at `path`: `None` when there is none, or when an
/// update replaces a pre-schema file. `this_host` reports this machine's
/// `uname -sm`, which must match the pre-schema file's `host`.
fn load_app_baseline(
    path: &Path,
    update_baseline: bool,
    this_host: fn() -> Option<String>,
) -> Result<Option<AppReport>> {
    if !path.exists() {
        return Ok(None);
    }
    let body = fs::read_to_string(path)
        .with_context(|| format!("reading app baseline {}", path.display()))?;
    match parse_app_report(&body) {
        Ok(report) => Ok(Some(report)),
        Err(error) if error.is_legacy() && update_baseline => {
            let legacy: serde_json::Value = serde_json::from_str(&body).with_context(|| {
                format!("parsing the pre-schema app baseline {}", path.display())
            })?;
            crate::check_legacy_host(
                path,
                crate::legacy_host(&legacy).as_deref(),
                this_host().as_deref(),
            )?;
            eprintln!(
                "{C_YELLOW}note:{C_RESET} {} is a pre-schema baseline; this update replaces it",
                path.display()
            );
            Ok(None)
        }
        Err(error) => {
            Err(error).with_context(|| format!("reading app baseline {}", path.display()))
        }
    }
}

fn invoke_harness(args: &AppGateArgs<'_>) -> Result<AppReport> {
    let json_out = std::env::temp_dir().join(format!(
        "kui-perfcheck-app-{}-{}.json",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    ));
    eprintln!(
        "{C_DIM}running {} (-p {}) scene={} mode={} frames={}...{C_RESET}",
        args.harness_bin, args.harness_package, args.scene, args.mode, args.frames
    );
    let status = Command::new("cargo")
        .args(harness_command_args(args, &json_out))
        .status()
        .context("spawning the perf harness")?;
    if !status.success() {
        // The harness may have written a report before it failed.
        remove_harness_output(&json_out);
        bail!("the perf harness exited with {status}; see stderr for details");
    }
    read_harness_report(&json_out)
}

/// Read and parse the harness report at `path`.
///
/// The file is removed once the report parses. A report the schema rejects
/// (for example a legacy `HarnessReport` from a downstream `--harness-bin`)
/// is kept, and the error names it, so the rejected document can be read.
fn read_harness_report(path: &Path) -> Result<AppReport> {
    let body = fs::read_to_string(path)
        .with_context(|| format!("reading harness output from {}", path.display()))?;
    let report = parse_app_report(&body).with_context(|| {
        format!(
            "parsing the harness report (kept at {} for inspection)",
            path.display()
        )
    })?;
    remove_harness_output(path);
    Ok(report)
}

/// Remove a harness report file; a file the harness never wrote is fine.
fn remove_harness_output(path: &Path) {
    let _ = fs::remove_file(path);
}

fn harness_command_args(args: &AppGateArgs<'_>, json_out: &Path) -> Vec<OsString> {
    let mut command: Vec<OsString> = vec![
        "run".into(),
        "--locked".into(),
        "-p".into(),
        args.harness_package.into(),
    ];
    if !args.harness_features.is_empty() {
        command.push("--features".into());
        command.push(args.harness_features.into());
    }
    command.extend([
        "--bin".into(),
        args.harness_bin.into(),
        "--release".into(),
        "--".into(),
        "--scene".into(),
        args.scene.into(),
        "--mode".into(),
        args.mode.into(),
        "--frames".into(),
        args.frames.to_string().into(),
        "--json-out".into(),
        json_out.as_os_str().to_owned(),
    ]);
    command
}

#[cfg(test)]
mod tests {
    use kui_perf_schema::NotCapturedReason;

    use super::*;

    fn offscreen() -> AppReport {
        parse_app_report(include_str!(
            "../../kui-perf-schema/tests/fixtures/app_offscreen_valid.json"
        ))
        .expect("offscreen fixture")
    }

    fn windowed() -> AppReport {
        parse_app_report(include_str!(
            "../../kui-perf-schema/tests/fixtures/app_windowed_valid.json"
        ))
        .expect("windowed fixture")
    }

    fn delivery_mut(report: &mut AppReport) -> &mut DeliverySection {
        match &mut report.delivery {
            Metric::Measured(delivery) => delivery,
            Metric::NotCaptured(reason) => panic!("fixture has no delivery: {reason:?}"),
        }
    }

    fn distribution_mut(metric: &mut Metric<Distribution>) -> &mut Distribution {
        match metric {
            Metric::Measured(distribution) => distribution,
            Metric::NotCaptured(reason) => panic!("fixture metric not captured: {reason:?}"),
        }
    }

    fn set_submissions(report: &mut AppReport, count: u64) {
        let delivery = delivery_mut(report);
        delivery.published_frame_count = count;
        delivery.published_frame_id_span = count;
        delivery.present_submission_count = count;
        delivery.publish_to_present_submission_sample_count = count;
        delivery.delivery_ratio_ppm = if count == 0 { 0 } else { 1_000_000 };
    }

    fn row<'a>(rows: &'a [Row], field: &str) -> &'a Row {
        rows.iter()
            .find(|row| row.field == field)
            .unwrap_or_else(|| panic!("no row {field}"))
    }

    fn gate_args(app_baseline: &Path) -> AppGateArgs<'_> {
        AppGateArgs {
            scene: "chart_grid_stress",
            mode: "windowed",
            frames: 600,
            app_baseline,
            update_baseline: false,
            host_override: false,
            harness_bin: "kui-perf-harness",
            harness_package: "kui-perf-harness",
            harness_features: "",
            calibration_id: None,
        }
    }

    #[test]
    fn harness_invocation_is_lockfile_immutable() {
        let command = harness_command_args(
            &gate_args(Path::new("unused.json")),
            Path::new("/tmp/report.json"),
        );
        let text: Vec<String> = command
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&text[..4], ["run", "--locked", "-p", "kui-perf-harness"]);
        assert!(text.iter().any(|arg| arg == "--json-out"));
    }

    #[test]
    fn report_identity_must_match_the_requested_capture() {
        let current = windowed();
        validate_app_report_identity(&current, "chart_grid_stress", "windowed", 600)
            .expect("exact capture identity");
        assert!(
            validate_app_report_identity(&current, "realistic_dashboard", "windowed", 600).is_err()
        );
        assert!(
            validate_app_report_identity(&current, "chart_grid_stress", "offscreen", 600).is_err()
        );
        assert!(
            validate_app_report_identity(&current, "chart_grid_stress", "windowed", 601).is_err(),
            "a partial report never seeds or passes a full capture"
        );
    }

    #[test]
    fn a_present_baseline_must_match_the_requested_capture() {
        validate_app_baseline_identity(None, "chart_grid_stress", "windowed", 600)
            .expect("no baseline is an unseeded baseline");
        validate_app_baseline_identity(Some(&windowed()), "chart_grid_stress", "windowed", 600)
            .expect("matching baseline");
        assert!(
            validate_app_baseline_identity(
                Some(&offscreen()),
                "chart_grid_stress",
                "windowed",
                600
            )
            .is_err(),
            "windowed runs never compare against an offscreen baseline"
        );
    }

    #[test]
    fn thresholds_are_integer_percentages() {
        assert!(increased_by_at_least(100, 115, 15));
        assert!(!increased_by_at_least(100, 114, 15));
        assert!(increased_by_at_least(0, 1, 10));
        assert!(!increased_by_at_least(u64::MAX, u64::MAX, 10));
        let tail = Policy::Timing { hard_pct: Some(10) };
        assert_eq!(diff_values(1_000, 1_100, tail), AppVerdict::RegressedHard);
        assert_eq!(diff_values(1_000, 1_099, tail), AppVerdict::Same);
        assert_eq!(
            diff_values(1_000, 1_100, Policy::Timing { hard_pct: None }),
            AppVerdict::RegressedSoft
        );
        assert_eq!(diff_values(1_000, 900, Policy::Hard), AppVerdict::Improved);
        assert_eq!(
            diff_values(1_000, 1_001, Policy::Advisory),
            AppVerdict::RegressedSoft
        );
    }

    #[test]
    fn a_twenty_percent_render_cpu_regression_fails_when_calibrated() {
        let baseline = offscreen();
        let mut current = offscreen();
        let cpu = distribution_mut(&mut current.render_cpu_ns);
        cpu.p50 = cpu.p50 * 120 / 100;
        let rows = gate_rows(&baseline, &current, true, false);
        let render_cpu = row(&rows, "render_cpu_ns.p50");
        assert_eq!(render_cpu.verdict, AppVerdict::RegressedHard);
        assert!(render_cpu.verdict.fails());
    }

    #[test]
    fn a_twelve_percent_render_cpu_increase_is_drift() {
        let baseline = offscreen();
        let mut current = offscreen();
        let cpu = distribution_mut(&mut current.render_cpu_ns);
        cpu.p50 = cpu.p50 * 112 / 100;
        let rows = gate_rows(&baseline, &current, true, false);
        assert_eq!(
            row(&rows, "render_cpu_ns.p50").verdict,
            AppVerdict::RegressedSoft
        );
    }

    #[test]
    fn uncalibrated_runs_hide_timing_rows() {
        let rows = gate_rows(&offscreen(), &offscreen(), false, false);
        assert!(rows.iter().all(
            |row| !row.field.starts_with("wall_ns") && !row.field.starts_with("render_cpu_ns")
        ));
        assert_eq!(row(&rows, "allocs_per_frame.p95").verdict, AppVerdict::Same);
    }

    #[test]
    fn a_metric_the_baseline_measured_is_missing_when_absent() {
        let baseline = offscreen();
        let mut current = offscreen();
        current.render_primitives = Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement);
        let rows = gate_rows(&baseline, &current, false, false);
        let missing = row(&rows, "render_primitives");
        assert_eq!(missing.verdict, AppVerdict::Missing);
        assert!(missing.verdict.fails());
        assert!(
            rows.iter().all(|row| row.field != "render_primitives.p95"),
            "a missing metric is reported once, as MISSING"
        );
    }

    #[test]
    fn offscreen_allocation_growth_is_a_hard_regression() {
        let baseline = offscreen();
        let mut current = offscreen();
        let allocs = distribution_mut(&mut current.allocs_per_frame);
        allocs.p95 += 1;
        allocs.p99 += 1;
        allocs.max += 1;
        let rows = gate_rows(&baseline, &current, false, false);
        assert_eq!(
            row(&rows, "allocs_per_frame.p95").verdict,
            AppVerdict::RegressedHard
        );
    }

    #[test]
    fn windowed_store_last_allocations_are_advisory() {
        let baseline = windowed();
        let mut current = windowed();
        distribution_mut(&mut current.allocs_per_frame).p95 += 1;
        let rows = gate_rows(&baseline, &current, false, false);
        assert_eq!(
            row(&rows, "allocs_per_frame.p95").verdict,
            AppVerdict::RegressedSoft
        );
    }

    #[test]
    fn calibration_requires_the_full_timing_identity() {
        let baseline = offscreen();
        assert!(timing_calibrated(&baseline, &offscreen(), false));
        assert!(
            !timing_calibrated(&baseline, &offscreen(), true),
            "--host-override hides timing"
        );
        let mut other_host = offscreen();
        other_host.identity.cpu_brand = "Apple M1".to_owned();
        assert!(!timing_calibrated(&baseline, &other_host, false));
    }

    #[test]
    fn calibrated_present_submission_tail_growth_fails() {
        let baseline = windowed();
        let mut current = windowed();
        distribution_mut(&mut delivery_mut(&mut current).publish_to_present_submission_ns).p95 *= 2;
        let rows = gate_rows(&baseline, &current, true, true);
        assert_eq!(
            row(&rows, "publish_to_present_submission_ns.p95").verdict,
            AppVerdict::RegressedHard
        );
    }

    #[test]
    fn a_diagnostic_run_skips_baseline_coverage_but_validates_the_current_run() {
        let current = windowed();
        let mut baseline = windowed();
        set_submissions(&mut baseline, 500);
        assert!(
            !tails_calibrated(&current, &baseline, false)
                .expect("diagnostic runs skip the baseline")
        );
        assert!(tails_calibrated(&current, &baseline, true).is_err());
        let mut invalid_current = windowed();
        set_submissions(&mut invalid_current, 0);
        assert!(validate_present_submission_coverage(&invalid_current, None).is_err());
    }

    #[test]
    fn zero_latency_distributions_are_rejected() {
        let mut zero_p50 = windowed();
        distribution_mut(&mut delivery_mut(&mut zero_p50).publish_to_present_submission_ns).p50 = 0;
        assert!(validate_present_submission_coverage(&zero_p50, None).is_err());
        let mut zero_mean = windowed();
        distribution_mut(&mut delivery_mut(&mut zero_mean).render_thread_present_submission_ns)
            .mean = 0;
        assert!(validate_present_submission_coverage(&zero_mean, None).is_err());
    }

    #[test]
    fn a_lossy_sampler_fails_the_current_run_and_a_calibrated_baseline() {
        let mut current = windowed();
        delivery_mut(&mut current).sampler_missed_submission_count = 1;
        let error = validate_present_submission_coverage(&current, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("present submissions between sampler polls"),
            "{error:#}"
        );
        let mut baseline = windowed();
        delivery_mut(&mut baseline).sampler_missed_submission_count = 2;
        let error = validate_present_submission_coverage(&windowed(), Some(&baseline)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("windowed app baseline missed 2 present submissions"),
            "{error:#}"
        );
    }

    #[test]
    fn writer_contention_is_reported_but_accepted() {
        let mut current = windowed();
        delivery_mut(&mut current).present_submission_writer_contentions = 2;
        assert!(
            !validate_present_submission_coverage(&current, None)
                .expect("serialized writers keep a coherent delivery epoch")
        );
    }

    #[test]
    fn massive_loss_behind_survivor_samples_fails() {
        let mut current = windowed();
        let delivery = delivery_mut(&mut current);
        delivery.published_frame_count = 6_000;
        delivery.published_frame_id_span = 6_000;
        delivery.mailbox_overwrite_count = 5_400;
        delivery.delivery_ratio_ppm = 100_000;
        let error = validate_present_submission_coverage(&current, None).unwrap_err();
        assert!(error.to_string().contains("delivery"), "{error:#}");
    }

    #[test]
    fn latency_samples_must_match_submissions() {
        let mut current = windowed();
        delivery_mut(&mut current).publish_to_present_submission_sample_count = 599;
        let error = validate_present_submission_coverage(&current, None).unwrap_err();
        assert!(error.to_string().contains("latency samples"), "{error:#}");
    }

    fn scratch_file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "kui-perfcheck-app-gate-{name}-{}.json",
            std::process::id()
        ))
    }

    const OFFSCREEN_FIXTURE: &str =
        include_str!("../../kui-perf-schema/tests/fixtures/app_offscreen_valid.json");
    const LEGACY_FIXTURE: &str =
        include_str!("../../kui-perf-schema/tests/fixtures/app_legacy_v0.json");

    #[test]
    fn a_parsed_harness_report_is_removed() {
        let path = scratch_file("parsed");
        fs::write(&path, OFFSCREEN_FIXTURE).expect("writes the report");
        let report = read_harness_report(&path).expect("a valid report");
        assert_eq!(report.scene, "chart_grid_stress");
        assert!(!path.exists(), "a parsed report is removed");
    }

    #[test]
    fn a_rejected_harness_report_is_kept_and_named() {
        let path = scratch_file("rejected");
        fs::write(&path, LEGACY_FIXTURE).expect("writes the report");
        let error = read_harness_report(&path).unwrap_err();
        let kept = path.exists();
        let _ = fs::remove_file(&path);
        let message = format!("{error:#}");
        assert!(kept, "the rejected report is kept for inspection");
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("pre-schema"), "{message}");
    }

    #[test]
    fn an_update_needs_the_calibration_the_harness_recorded() {
        let current = offscreen();
        validate_update_calibration(&current, Some("fixture-m4pro"))
            .expect("the harness recorded the gate's calibration id");
        let error = validate_update_calibration(&current, Some("other-host")).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("fixture-m4pro"), "{message}");
        assert!(message.contains("other-host"), "{message}");
        assert!(validate_update_calibration(&current, None).is_err());
        let mut uncalibrated = offscreen();
        uncalibrated.identity.calibration_id =
            Metric::NotCaptured(NotCapturedReason::CalibrationIdUnset);
        let error = validate_update_calibration(&uncalibrated, Some("fixture-m4pro")).unwrap_err();
        assert!(
            format!("{error:#}").contains("no calibration_id"),
            "{error:#}"
        );
    }

    #[test]
    fn comparison_refuses_uncounted_or_foreign_allocations() {
        let baseline = offscreen();
        let mut dhat = offscreen();
        dhat.instrumentation.allocator = AllocatorMode::NotCounting;
        let error = compare_with_baseline(&baseline, &dhat, false).unwrap_err();
        assert!(
            error.to_string().contains("counting allocator"),
            "{error:#}"
        );
        let mut toolchain = offscreen();
        toolchain.identity.rustc_release = "1.97.0".to_owned();
        let error = compare_with_baseline(&baseline, &toolchain, false).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("rustc_release"), "{message}");
        assert!(message.contains("re-seed"), "{message}");
    }

    #[test]
    fn loading_an_app_baseline_handles_absent_valid_and_legacy_files() {
        let darwin = || Some("Darwin arm64".to_owned());
        let linux = || Some("Linux x86_64".to_owned());
        let absent = scratch_file("absent");
        assert_eq!(
            load_app_baseline(&absent, false, darwin).expect("new"),
            None
        );

        let valid = scratch_file("valid");
        fs::write(&valid, OFFSCREEN_FIXTURE).expect("writes the baseline");
        let loaded = load_app_baseline(&valid, false, darwin);
        let _ = fs::remove_file(&valid);
        assert_eq!(loaded.expect("valid").expect("present").frames, 600);

        let legacy = scratch_file("legacy");
        fs::write(&legacy, LEGACY_FIXTURE).expect("writes the baseline");
        let check = load_app_baseline(&legacy, false, darwin);
        let same_host_update = load_app_baseline(&legacy, true, darwin);
        let other_host_update = load_app_baseline(&legacy, true, linux);
        let _ = fs::remove_file(&legacy);
        let message = format!("{:#}", check.unwrap_err());
        assert!(message.contains("pre-schema"), "{message}");
        assert!(
            message.contains("cargo perfcheck app --update-baseline"),
            "{message}"
        );
        assert_eq!(same_host_update.expect("its own host may replace it"), None);
        let message = format!("{:#}", other_host_update.unwrap_err());
        assert!(message.contains("refusing"), "{message}");
        assert!(message.contains("Linux x86_64"), "{message}");
    }

    #[test]
    fn coverage_accepts_more_submissions_and_shutdown_differences() {
        let mut better = windowed();
        set_submissions(&mut better, 601);
        assert!(
            validate_present_submission_coverage(&better, Some(&windowed()))
                .expect("more coverage")
        );
        let mut shutdown_baseline = windowed();
        set_submissions(&mut shutdown_baseline, 601);
        assert!(
            validate_present_submission_coverage(&windowed(), Some(&shutdown_baseline))
                .expect("a baseline-only shutdown present is not lost coverage")
        );
    }
}
