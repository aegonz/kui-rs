//! Canary reports: one run with per-class distributions, and the cold tier.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use kui::LatencyProfile;
use kui_perf_schema::{
    AllocatorMode, AppReport, CaptureIdentity, Distribution, FrameTimingsSection, Metric,
    write_json_atomic,
};
use serde::{Deserialize, Serialize};

use crate::probe::ReplicaReadings;
use crate::scene::{ColdTransition, FramePopulation, SceneId, T3Script, Tier};
use crate::weights::ReplicaWeights;
use crate::workload::WorkloadReadings;

/// Version of [`CanaryRunReport`] and [`ColdTierReport`].
///
/// 4: `ColdSample` carries four compile and scan counts and `ColdTierReport` their maxima.
/// 5: `ClassSection` carries allocations per frame and `ReplicaReadings` the B scenes' workload.
/// 6: `WindowedExtras` carries the display depth and the drawable readings that joined no frame,
///    and its FrameTimings sections the presented times against their targets.
pub const CANARY_REPORT_VERSION: u32 = 7;
/// Document kind used in errors.
pub const CANARY_REPORT_DOCUMENT: &str = "canary report";
/// Document kind used in cold-tier errors.
pub const COLD_REPORT_DOCUMENT: &str = "canary cold-tier report";

/// Distributions of one frame population in a run.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassSection {
    /// The class.
    pub class: FramePopulation,
    /// Frames in the class.
    pub frames: u64,
    /// UI produce time (T1: rebuild + layout + primitive emission; T3: FrameTimings `ui_ns`).
    pub ui_ns: Metric<Distribution>,
    /// Render-thread CPU (T1/T2: encode and submit; T3: dequeue to present call).
    pub render_cpu_ns: Metric<Distribution>,
    /// Main-pass GPU busy time (T2 and T3 with `gpu-timing`).
    pub gpu_busy_ns: Metric<Distribution>,
    /// Primitives per frame.
    pub primitives: Metric<Distribution>,
    /// Allocations per frame (T1; T2 and T3 do not count them per class).
    pub allocs: Metric<Distribution>,
    /// Bytes allocated per frame.
    pub alloc_bytes: Metric<Distribution>,
}

impl ClassSection {
    /// A class has frames and well-formed distributions.
    ///
    /// Populations are not pinned to `frames`: a T3 span population counts
    /// FrameTimings records, which include overwritten frames.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.frames > 0,
            "{CANARY_REPORT_DOCUMENT}: class {} has no frames",
            self.class.name()
        );
        for (field, metric) in [
            ("ui_ns", &self.ui_ns),
            ("render_cpu_ns", &self.render_cpu_ns),
            ("gpu_busy_ns", &self.gpu_busy_ns),
            ("primitives", &self.primitives),
            ("allocs", &self.allocs),
            ("alloc_bytes", &self.alloc_bytes),
        ] {
            metric.validate_distribution(CANARY_REPORT_DOCUMENT, field, None)?;
        }
        Ok(())
    }
}

/// A window latency profile as recorded in reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProfileName {
    /// `LatencyProfile::LowLatency` (Immediate where the window presents at
    /// a variable rate, else Fifo).
    #[serde(rename = "low_latency")]
    LowLatency,
    /// `LatencyProfile::Balanced` (Fifo).
    #[serde(rename = "balanced")]
    Balanced,
}

impl ProfileName {
    /// The KUI profile.
    pub const fn profile(self) -> LatencyProfile {
        match self {
            Self::LowLatency => LatencyProfile::LowLatency,
            Self::Balanced => LatencyProfile::Balanced,
        }
    }

    /// The report and file-name form.
    pub const fn name(self) -> &'static str {
        match self {
            Self::LowLatency => "low_latency",
            Self::Balanced => "balanced",
        }
    }

    /// Parse `low-latency`, `low_latency` or `balanced`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "low-latency" | "low_latency" => Some(Self::LowLatency),
            "balanced" => Some(Self::Balanced),
            _ => None,
        }
    }
}

impl From<LatencyProfile> for ProfileName {
    fn from(profile: LatencyProfile) -> Self {
        match profile {
            LatencyProfile::LowLatency => Self::LowLatency,
            LatencyProfile::Balanced => Self::Balanced,
        }
    }
}

/// What only a windowed (T3) run observes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowedExtras {
    /// The window's latency profile.
    pub latency_profile: ProfileName,
    /// The refresh rate the owner declared for the display the run was
    /// measured on: `--refresh-hz`, or `--expect-move-to` in a display-move
    /// run (120 internal, 75 external on the owner's rig).
    pub declared_refresh_hz: u32,
    /// Measured interval length.
    pub duration_ms: u64,
    /// Background spinner threads of the loaded-host runner (0 when quiet).
    pub loaded_host_threads: u32,
    /// The primary window's FrameTimings over the interval.
    pub primary_timings: FrameTimingsSection,
    /// The second window's FrameTimings (RS-08).
    pub secondary_timings: Metric<FrameTimingsSection>,
    /// Presented frames per second, in thousandths.
    pub presented_per_s_milli: u64,
    /// Producer wakes per second, in thousandths.
    pub wakes_per_s_milli: u64,
    /// Present gaps of at least `park_threshold_ms` spanning feed publishes (HOST-15).
    pub parks: u64,
    /// The park threshold.
    pub park_threshold_ms: u64,
    /// Feed publishes during the interval.
    pub feed_publishes: u64,
    /// Present submissions the metrics sampler could not attribute to one frame.
    pub sampler_missed_submissions: u64,
    /// The primary window's display depth when the interval ended: the
    /// most common number of refreshes between the one a frame aimed at and
    /// the one that showed it. Not captured before enough frames joined
    /// their readings, or off macOS.
    pub display_depth: Metric<i64>,
    /// The primary window's drawable readings over the interval that never
    /// reached a frame record.
    pub presented_readings: PresentedReadingCounts,
    /// How late the primary window's loop woke for its deadlines and took
    /// its display link's ticks over the interval.
    pub link_lateness: LinkLatenessSection,
}

/// How late a window's loop woke and took its display link's ticks over
/// one interval (`kui::metrics::WindowTimings::link_lateness`), each
/// sample from the loop's one clock sample per iteration.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkLatenessSection {
    /// When the window's link calls back after a refresh: what the `tick`
    /// summary includes beside the loop's wake.
    pub tick_arrival: LinkTickArrival,
    /// How late a parked loop's wake started the frames the scheduler had
    /// planned for an instant, keyed by what started them: the figure the
    /// latch's reserve is read from. The summaries below are diagnostics.
    pub frame_start: FrameStartSection,
    /// The loop parked with a deadline and woke for it: clock sample minus
    /// the deadline.
    pub timed: LatenessSummarySection,
    /// The loop parked and woke for a tick: clock sample minus the oldest
    /// untaken tick's refresh time, the link's delivery included.
    pub tick: LatenessSummarySection,
    /// The loop was running when a tick landed (a diagnostic of its work):
    /// clock sample minus the oldest untaken tick's refresh time.
    pub busy: LatenessSummarySection,
    /// Ticks the link delivered that a newer one overwrote before the loop
    /// took them.
    pub coalesced: u64,
    /// Refreshes the link never delivered: its own skips.
    pub undelivered: u64,
    /// Ticks and deadlines that landed after an iteration's clock sample,
    /// while the loop was working (an event batch, mostly): stalls the
    /// `busy` summary cannot time, since no sample follows them. Read it
    /// beside `busy`.
    pub landed_while_busy: u64,
}

/// Frame-start lateness (`kui_frame::FrameStart`).
///
/// Clock sample minus the instant the frame was planned to start, for an
/// iteration whose wait blocked and that produced it. Retry deadlines,
/// registration waits and frames an event started are not in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameStartSection {
    /// Started by the timed wake at L(k): minus the deadline.
    pub latch: LatenessSummarySection,
    /// Started by the slot's tick: minus the tick's refresh time, the
    /// link's delivery included (`tick_arrival` says how late by design).
    pub tick: LatenessSummarySection,
    /// Started by the slot's backup deadline when its tick had not come:
    /// minus the deadline.
    pub backup: LatenessSummarySection,
}

/// A link's tick arrival kind (`kui_frame::TickArrival`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTickArrival {
    /// Just after the refresh: the view link.
    Punctual,
    /// Half a period or more after it: CVDisplayLink.
    Late,
}

/// One lateness histogram over an interval.
///
/// Percentiles and the max read as their bucket's upper edge (exact for a
/// sample past the last edge), in µs; not captured with no sample.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatenessSummarySection {
    /// Samples taken.
    pub samples: u64,
    /// Median lateness.
    pub p50_us: Metric<u64>,
    /// 99th-percentile lateness.
    pub p99_us: Metric<u64>,
    /// Largest lateness, an upper bound to the bucket.
    pub max_us: Metric<u64>,
}

/// Drawable readings that never reached a frame record
/// (`kui::metrics::PresentedCounters`, over one interval).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentedReadingCounts {
    /// Readings for drawables the surface dropped without a present.
    pub discarded: u64,
    /// Readings for a presented drawable no remembered frame holds: a
    /// real join failure.
    pub unmatched: u64,
    /// Readings whose frame record had left the search window.
    pub amend_missed: u64,
    /// Readings the layer's ring overwrote before the render thread read
    /// them.
    pub dropped: u64,
    /// Presented frames given up while their reading had not come.
    pub given_up: u64,
}

/// The share of presented frames a windowed run needs with their
/// drawable's exact time, in percent.
pub const MIN_EXACT_PRESENTED_PERCENT: u64 = 99;

/// A windowed run presented frames, and at least
/// [`MIN_EXACT_PRESENTED_PERCENT`] of them carry their drawable's exact
/// time: a run whose layer reported nothing (a broken tap) is not valid.
fn validate_presented_coverage(timings: &FrameTimingsSection) -> Result<()> {
    let submitted = timings.outcomes.submitted;
    let exact = timings.input.presented_source.drawable_presented_time;
    ensure!(
        submitted > 0,
        "{CANARY_REPORT_DOCUMENT}: a windowed run presented no frames, so none has an exact time"
    );
    ensure!(
        u128::from(exact) * 100 >= u128::from(submitted) * u128::from(MIN_EXACT_PRESENTED_PERCENT),
        "{CANARY_REPORT_DOCUMENT}: {exact} of {submitted} presented frames carry an exact \
         presented time, below {MIN_EXACT_PRESENTED_PERCENT} %"
    );
    Ok(())
}

/// A display depth inside the range the window counts.
fn validate_display_depth(depth: &Metric<i64>) -> Result<()> {
    if let Metric::Measured(depth) = depth {
        let range = i64::from(kui_frame::MIN_DEPTH)..=i64::from(kui_frame::MAX_DEPTH);
        ensure!(
            range.contains(depth),
            "{CANARY_REPORT_DOCUMENT}: display_depth {depth} is outside {range:?}"
        );
    }
    Ok(())
}

/// One canary run.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanaryRunReport {
    /// [`CANARY_REPORT_VERSION`].
    pub schema_version: u32,
    /// The scene.
    pub scene: SceneId,
    /// The tier.
    pub tier: Tier,
    /// The windowed script (T3 only).
    pub script: Option<T3Script>,
    /// The replica weights that produced the run.
    pub weights: ReplicaWeights,
    /// The kui-perf-schema report; not captured for a windowed run that presented nothing.
    pub app: Metric<AppReport>,
    /// Structural readings.
    pub readings: ReplicaReadings,
    /// Per-class distributions.
    pub classes: Vec<ClassSection>,
    /// Windowed observations (T3 only).
    pub windowed: Metric<WindowedExtras>,
}

impl CanaryRunReport {
    /// Check every invariant `calibrate` and `reproduce` rely on.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == CANARY_REPORT_VERSION,
            "{CANARY_REPORT_DOCUMENT}: schema_version {} (expected {CANARY_REPORT_VERSION})",
            self.schema_version
        );
        if let Metric::Measured(app) = &self.app {
            app.validate()?;
        }
        // Another allocator leaves the counters at zero, which would read as
        // frames that allocated nothing.
        let counting = matches!(
            &self.app,
            Metric::Measured(app) if app.instrumentation.allocator == AllocatorMode::Counting
        );
        for class in &self.classes {
            class.validate()?;
            let allocations = class.allocs.is_measured() || class.alloc_bytes.is_measured();
            ensure!(
                counting || !allocations,
                "{CANARY_REPORT_DOCUMENT}: class {} allocations need the counting allocator",
                class.class.name()
            );
        }
        if let Metric::Measured(workload) = &self.readings.workload {
            validate_workload(workload)?;
        }
        match (self.tier, &self.windowed) {
            (Tier::T3, Metric::Measured(extras)) => {
                ensure!(
                    self.script.is_some(),
                    "{CANARY_REPORT_DOCUMENT}: a T3 run names its script"
                );
                extras.primary_timings.validate(CANARY_REPORT_DOCUMENT)?;
                if let Metric::Measured(secondary) = &extras.secondary_timings {
                    secondary.validate(CANARY_REPORT_DOCUMENT)?;
                }
                validate_display_depth(&extras.display_depth)?;
                validate_presented_coverage(&extras.primary_timings)?;
            }
            (Tier::T3, Metric::NotCaptured(_)) => {
                bail!("{CANARY_REPORT_DOCUMENT}: a T3 run must carry windowed extras")
            }
            (_, Metric::Measured(_)) => {
                bail!("{CANARY_REPORT_DOCUMENT}: only a T3 run has windowed extras")
            }
            (_, Metric::NotCaptured(_)) => ensure!(
                self.app.is_measured(),
                "{CANARY_REPORT_DOCUMENT}: an offscreen run must carry its app report"
            ),
        }
        Ok(())
    }
}

/// A B scene's measured workload distributions are well formed.
fn validate_workload(workload: &WorkloadReadings) -> Result<()> {
    for (field, metric) in [
        ("primitives_per_frame", &workload.primitives_per_frame),
        ("text_runs_per_frame", &workload.text_runs_per_frame),
        ("clone_bytes_per_frame", &workload.clone_bytes_per_frame),
        ("events_per_frame", &workload.events_per_frame),
        ("clone_bytes_per_event", &workload.clone_bytes_per_event),
        ("new_bars_per_frame", &workload.new_bars_per_frame),
        (
            "publications_coalesced_per_frame",
            &workload.publications_coalesced_per_frame,
        ),
    ] {
        metric.validate_distribution(CANARY_REPORT_DOCUMENT, field, None)?;
    }
    Ok(())
}

/// Validate, then write `report` atomically.
pub fn write_canary_report(path: &Path, report: &CanaryRunReport) -> Result<()> {
    report.validate()?;
    write_json_atomic(path, report).with_context(|| format!("writing {}", path.display()))
}

/// Parse and validate a [`CanaryRunReport`].
pub fn parse_canary_report(json: &str) -> Result<CanaryRunReport> {
    let report: CanaryRunReport = serde_json::from_str(json)?;
    report.validate()?;
    Ok(report)
}

/// One fresh-process transition measurement (RS-05).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColdSample {
    /// The transition.
    pub transition: ColdTransition,
    /// UI time of the transition frame.
    pub ui_ns: u64,
    /// Render CPU of the transition frame (encode, glyph and icon raster).
    pub render_ns: u64,
    /// The transition's critical path.
    pub total_ns: u64,
    /// Shader compiles on a UI or render thread during the transition: a
    /// process delta. ADR-047 rule 5 reads 0.
    pub frame_path_compiles: u64,
    /// Shader compiles on any other thread during the transition: a process
    /// delta, so it includes the builds of a background prewarm's threads.
    pub worker_compiles: u64,
    /// Font-match scans on the transition's UI half: this thread's delta
    /// under `FramePath::Ui`. AT-08 reads 0 once the app's declared fonts
    /// are prewarmed.
    pub ui_thread_scans: u64,
    /// Font-match scans on the transition's render half: this thread's
    /// delta under `FramePath::Render`.
    pub render_thread_scans: u64,
}

/// The largest of each [`ColdSample`] count over a tier's processes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColdCountMaxima {
    /// See [`ColdSample::frame_path_compiles`].
    pub frame_path_compiles: u64,
    /// See [`ColdSample::worker_compiles`].
    pub worker_compiles: u64,
    /// See [`ColdSample::ui_thread_scans`].
    pub ui_thread_scans: u64,
    /// See [`ColdSample::render_thread_scans`].
    pub render_thread_scans: u64,
}

impl ColdCountMaxima {
    /// The maxima over `samples`; zeros for none.
    #[must_use]
    pub fn of(samples: &[ColdSample]) -> Self {
        samples.iter().fold(Self::default(), |max, sample| Self {
            frame_path_compiles: max.frame_path_compiles.max(sample.frame_path_compiles),
            worker_compiles: max.worker_compiles.max(sample.worker_compiles),
            ui_thread_scans: max.ui_thread_scans.max(sample.ui_thread_scans),
            render_thread_scans: max.render_thread_scans.max(sample.render_thread_scans),
        })
    }
}

/// K fresh processes of one transition; gates read `total_ns.max`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColdTierReport {
    /// [`CANARY_REPORT_VERSION`].
    pub schema_version: u32,
    /// The transition.
    pub transition: ColdTransition,
    /// Processes measured.
    pub runs: u64,
    /// Capture provenance.
    pub identity: CaptureIdentity,
    /// The replica weights.
    pub weights: ReplicaWeights,
    /// Critical path per process.
    pub total_ns: Distribution,
    /// UI time per process.
    pub ui_ns: Distribution,
    /// Render CPU per process.
    pub render_ns: Distribution,
    /// The count maxima over the processes, which AT-08 reads.
    pub counts: ColdCountMaxima,
}

impl ColdTierReport {
    /// Aggregate the samples of one transition.
    pub fn from_samples(
        transition: ColdTransition,
        identity: CaptureIdentity,
        weights: ReplicaWeights,
        samples: &[ColdSample],
    ) -> Result<Self> {
        ensure!(
            samples.iter().all(|sample| sample.transition == transition),
            "{COLD_REPORT_DOCUMENT}: samples of another transition"
        );
        let pick = |field: fn(&ColdSample) -> u64| {
            let values: Vec<u64> = samples.iter().map(field).collect();
            Distribution::from_samples(&values)
                .with_context(|| format!("{COLD_REPORT_DOCUMENT}: no samples"))
        };
        let report = Self {
            schema_version: CANARY_REPORT_VERSION,
            transition,
            runs: samples.len() as u64,
            identity,
            weights,
            total_ns: pick(|sample| sample.total_ns)?,
            ui_ns: pick(|sample| sample.ui_ns)?,
            render_ns: pick(|sample| sample.render_ns)?,
            counts: ColdCountMaxima::of(samples),
        };
        report.validate()?;
        Ok(report)
    }

    /// Populations match `runs`.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == CANARY_REPORT_VERSION,
            "{COLD_REPORT_DOCUMENT}: schema_version {}",
            self.schema_version
        );
        for (field, distribution) in [
            ("total_ns", &self.total_ns),
            ("ui_ns", &self.ui_ns),
            ("render_ns", &self.render_ns),
        ] {
            distribution.validate(COLD_REPORT_DOCUMENT, field)?;
            ensure!(
                distribution.samples == self.runs,
                "{COLD_REPORT_DOCUMENT}: {field} has {} samples for {} runs",
                distribution.samples,
                self.runs
            );
        }
        Ok(())
    }
}

/// Validate, then write a cold-tier report atomically.
pub fn write_cold_report(path: &Path, report: &ColdTierReport) -> Result<()> {
    report.validate()?;
    write_json_atomic(path, report).with_context(|| format!("writing {}", path.display()))
}

/// Parse and validate a [`ColdTierReport`].
pub fn parse_cold_report(json: &str) -> Result<ColdTierReport> {
    let report: ColdTierReport = serde_json::from_str(json)?;
    report.validate()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui::FrameMetrics;
    use kui_perf_harness::{FrameSample, ReportContext, aggregate};
    use kui_perf_schema::{DriverMode, NotCapturedReason};

    use super::*;
    use crate::probe::ReplicaReadings;
    use crate::workload::WorkloadTotals;

    fn offscreen_app() -> AppReport {
        let context = ReportContext::detect("report_test", DriverMode::Offscreen, 2.0);
        let samples: Vec<FrameSample> = (0..4)
            .map(|frame| {
                FrameSample::from_metrics(
                    frame,
                    Duration::from_micros(500),
                    &FrameMetrics::default(),
                )
                .with_render_split(
                    Duration::from_micros(100),
                    Duration::from_micros(200),
                    Duration::ZERO,
                )
            })
            .collect();
        aggregate(&context, &samples)
    }

    fn t1_report() -> CanaryRunReport {
        CanaryRunReport {
            schema_version: CANARY_REPORT_VERSION,
            scene: SceneId::Rs01,
            tier: Tier::T1,
            script: None,
            weights: ReplicaWeights::default(),
            app: Metric::Measured(offscreen_app()),
            readings: ReplicaReadings::not_captured(NotCapturedReason::NoFramesRecorded),
            classes: vec![ClassSection {
                class: FramePopulation::LiveTick,
                frames: 3,
                ui_ns: Metric::from_option(
                    Distribution::from_samples(&[10, 20, 30]),
                    NotCapturedReason::NoFramesRecorded,
                ),
                render_cpu_ns: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
                gpu_busy_ns: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
                primitives: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
                allocs: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
                alloc_bytes: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
            }],
            windowed: Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
        }
    }

    /// `t1_report` as a process with the counting allocator writes it.
    fn counting_t1_report() -> CanaryRunReport {
        let mut report = t1_report();
        let Metric::Measured(app) = &mut report.app else {
            unreachable!("t1_report carries its app report");
        };
        app.instrumentation.allocator = AllocatorMode::Counting;
        report
    }

    #[test]
    fn a_t1_report_round_trips_through_json() {
        let report = t1_report();
        let json = serde_json::to_string(&report).expect("serialize");
        assert_eq!(parse_canary_report(&json).expect("parse"), report);
    }

    #[test]
    fn a_wrong_schema_version_is_rejected() {
        let mut report = t1_report();
        report.schema_version = 0;
        assert!(report.validate().is_err());
    }

    #[test]
    fn a_t3_report_without_windowed_extras_is_rejected() {
        let mut report = t1_report();
        report.tier = Tier::T3;
        report.script = Some(T3Script::LiveTicks);
        assert!(report.validate().is_err());
    }

    #[test]
    fn an_empty_class_is_rejected() {
        let mut report = t1_report();
        report.classes[0].frames = 0;
        assert!(report.validate().is_err());
    }

    #[test]
    fn a_class_carries_its_allocations() {
        let mut report = counting_t1_report();
        report.classes[0].allocs = crate::t1::distribution(&[0, 4, 9]);
        let json = serde_json::to_value(&report).expect("serialize");
        assert_eq!(json["classes"][0]["allocs"]["measured"]["max"], 9);
        assert_eq!(
            json["classes"][0]["alloc_bytes"]["not_captured"],
            "driver_lacks_measurement"
        );
        assert_eq!(
            parse_canary_report(&json.to_string()).expect("parse"),
            report
        );
    }

    #[test]
    fn a_malformed_allocation_distribution_is_rejected() {
        for field in ["allocs", "alloc_bytes"] {
            let mut report = counting_t1_report();
            let empty = Metric::Measured(Distribution {
                samples: 0,
                p50: 0,
                p95: 0,
                p99: 0,
                max: 0,
                mean: 0,
            });
            if field == "allocs" {
                report.classes[0].allocs = empty;
            } else {
                report.classes[0].alloc_bytes = empty;
            }
            let error = report.validate().expect_err(field);
            assert!(error.to_string().contains(field), "{error:#}");
        }
    }

    #[test]
    fn a_malformed_workload_distribution_is_rejected() {
        let fields = [
            "primitives_per_frame",
            "text_runs_per_frame",
            "clone_bytes_per_frame",
            "events_per_frame",
            "clone_bytes_per_event",
            "new_bars_per_frame",
            "publications_coalesced_per_frame",
        ];
        for field in fields {
            let well_formed = crate::t1::distribution(&[3, 5, 8]);
            let mut workload = WorkloadReadings {
                charts: 6,
                totals: WorkloadTotals::default(),
                primitives_per_frame: well_formed.clone(),
                text_runs_per_frame: well_formed.clone(),
                clone_bytes_per_frame: well_formed.clone(),
                events_per_frame: well_formed.clone(),
                clone_bytes_per_event: well_formed.clone(),
                new_bars_per_frame: well_formed.clone(),
                publications_coalesced_per_frame: well_formed,
            };
            let mut report = t1_report();
            report.readings.workload = Metric::Measured(workload.clone());
            report.validate().expect("well-formed workload readings");
            let target = match field {
                "primitives_per_frame" => &mut workload.primitives_per_frame,
                "text_runs_per_frame" => &mut workload.text_runs_per_frame,
                "clone_bytes_per_frame" => &mut workload.clone_bytes_per_frame,
                "events_per_frame" => &mut workload.events_per_frame,
                "clone_bytes_per_event" => &mut workload.clone_bytes_per_event,
                "new_bars_per_frame" => &mut workload.new_bars_per_frame,
                _ => &mut workload.publications_coalesced_per_frame,
            };
            *target = Metric::Measured(Distribution {
                samples: 0,
                p50: 0,
                p95: 0,
                p99: 0,
                max: 0,
                mean: 0,
            });
            report.readings.workload = Metric::Measured(workload);
            let error = report.validate().expect_err(field);
            assert!(error.to_string().contains(field), "{error:#}");
        }
    }

    #[test]
    fn class_allocations_need_the_counting_allocator() {
        let mut report = counting_t1_report();
        report.classes[0].alloc_bytes = crate::t1::distribution(&[64]);
        report
            .validate()
            .expect("a counting process measures allocations");
        let Metric::Measured(app) = &mut report.app else {
            unreachable!("t1_report carries its app report");
        };
        app.instrumentation.allocator = AllocatorMode::NotCounting;
        let error = report
            .validate()
            .expect_err("zeros from an allocator that does not count");
        assert!(
            error.to_string().contains("counting allocator"),
            "{error:#}"
        );
    }

    #[test]
    fn the_cold_tier_gates_on_the_worst_process() {
        let identity = offscreen_app().identity;
        // Each count peaks at its own value, and two of them in a process
        // that is not the slowest, so a maximum taken from the wrong field
        // or from the worst process alone fails.
        let samples: Vec<ColdSample> = [4_000_000, 9_000_000, 5_000_000]
            .into_iter()
            .map(|total_ns| ColdSample {
                transition: ColdTransition::FirstBoldItalic,
                ui_ns: total_ns / 2,
                render_ns: total_ns / 2,
                total_ns,
                frame_path_compiles: u64::from(total_ns == 4_000_000) * 3,
                worker_compiles: total_ns / 1_000_000,
                ui_thread_scans: u64::from(total_ns == 9_000_000),
                render_thread_scans: u64::from(total_ns == 5_000_000) * 2,
            })
            .collect();
        let report = ColdTierReport::from_samples(
            ColdTransition::FirstBoldItalic,
            identity,
            ReplicaWeights::default(),
            &samples,
        )
        .expect("three samples");
        assert_eq!(report.runs, 3);
        assert_eq!(report.total_ns.max, 9_000_000);
        assert_eq!(
            report.counts,
            ColdCountMaxima {
                frame_path_compiles: 3,
                worker_compiles: 9,
                ui_thread_scans: 1,
                render_thread_scans: 2,
            }
        );
        let json = serde_json::to_string(&report).expect("serialize");
        assert_eq!(parse_cold_report(&json).expect("parse"), report);
    }

    #[test]
    fn profile_names_parse_both_forms() {
        for text in ["low-latency", "low_latency"] {
            assert_eq!(
                ProfileName::parse(text),
                Some(ProfileName::LowLatency),
                "{text}"
            );
        }
        assert_eq!(ProfileName::parse("balanced"), Some(ProfileName::Balanced));
        // The old name, in two pieces: the deleted-surface gate forbids it
        // whole.
        assert_eq!(
            ProfileName::parse(concat!("low_latency", "_120hz")),
            None,
            "no alias"
        );
        assert_eq!(
            serde_json::to_value(ProfileName::LowLatency).expect("serialize"),
            "low_latency"
        );
        assert_eq!(ProfileName::LowLatency.name(), "low_latency");
    }

    // The version is a `const`, so these pins are checked at compile time.
    // Each reads `>=`: a later report change adds one to the version.
    #[test]
    fn table_readings_are_report_version_2() {
        const { assert!(CANARY_REPORT_VERSION >= 2) };
    }

    #[test]
    fn the_low_latency_profile_name_is_report_version_3() {
        const { assert!(CANARY_REPORT_VERSION >= 3) };
    }

    #[test]
    fn cold_samples_carry_counts_from_report_version_4() {
        const { assert!(CANARY_REPORT_VERSION >= 4) };
    }

    #[test]
    fn workload_readings_are_report_version_5() {
        const { assert!(CANARY_REPORT_VERSION >= 5) };
    }

    #[test]
    fn presented_times_and_the_display_depth_are_report_version_6() {
        const { assert!(CANARY_REPORT_VERSION >= 6) };
    }

    #[test]
    fn link_lateness_is_report_version_7() {
        const { assert!(CANARY_REPORT_VERSION >= 7) };
    }

    #[test]
    fn a_display_depth_is_one_the_window_can_read() {
        validate_display_depth(&Metric::Measured(3)).expect("three refreshes");
        validate_display_depth(&Metric::Measured(-1)).expect("a refresh early");
        validate_display_depth(&Metric::NotCaptured(
            kui_perf_schema::NotCapturedReason::DriverLacksMeasurement,
        ))
        .expect("no depth read");
        let deep = i64::from(kui_frame::MAX_DEPTH) + 1;
        let error = validate_display_depth(&Metric::Measured(deep)).unwrap_err();
        assert!(error.to_string().contains("display_depth"), "{error}");
        let early = i64::from(kui_frame::MIN_DEPTH) - 1;
        assert!(validate_display_depth(&Metric::Measured(early)).is_err());
    }

    /// A section of `submitted` presented frames, `exact` of them with
    /// their drawable's time.
    fn presented_section(submitted: u64, exact: u64) -> kui_perf_schema::FrameTimingsSection {
        use kui_frame::timings::{DrawableReading, FrameOutcome, FrameStage, FrameTimings};

        let hub = std::sync::Arc::new(kui::metrics::WindowTimings::new(
            kui::window::WindowSessionId::next(),
            Duration::from_millis(8),
            256,
        ));
        let start = std::time::Instant::now();
        let reader = kui_perf_harness::frame_timings::WindowTimingsReader::start(
            std::sync::Arc::clone(&hub),
            start,
        );
        for frame_id in 1..=submitted {
            let mut record = FrameTimings::new(frame_id);
            record.set_stamp(FrameStage::PresentCalled, std::time::Instant::now());
            record.set_presented_lower_bound();
            record.outcome = FrameOutcome::Submitted;
            hub.commit_frame(record);
            if frame_id <= exact {
                let presented = kui_frame::timings::stamp_ns(std::time::Instant::now());
                hub.ring()
                    .amend_presented(frame_id, DrawableReading::Presented(presented));
            }
        }
        reader.finish(std::time::Instant::now())
    }

    #[test]
    fn a_windowed_run_needs_an_exact_time_on_almost_every_presented_frame() {
        assert!(validate_presented_coverage(&presented_section(100, 99)).is_ok());
        assert!(validate_presented_coverage(&presented_section(100, 100)).is_ok());
        let error = validate_presented_coverage(&presented_section(100, 98)).unwrap_err();
        assert!(error.to_string().contains("exact"), "{error}");
        assert!(
            validate_presented_coverage(&presented_section(50, 0)).is_err(),
            "a broken tap does not look valid"
        );
        assert!(
            validate_presented_coverage(&presented_section(0, 0)).is_err(),
            "nor does a run that presented nothing"
        );
    }

    #[test]
    fn presented_reading_counts_are_strict_json() {
        let counts = PresentedReadingCounts {
            discarded: 3,
            unmatched: 1,
            amend_missed: 4,
            dropped: 0,
            given_up: 2,
        };
        let json = serde_json::to_value(counts).expect("serialize");
        assert_eq!(
            serde_json::from_value::<PresentedReadingCounts>(json.clone()).expect("parse"),
            counts
        );
        let mut unknown = json;
        unknown["lost"] = serde_json::json!(1);
        assert!(serde_json::from_value::<PresentedReadingCounts>(unknown).is_err());
    }
}
