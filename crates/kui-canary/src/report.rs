//! Canary reports: one run with per-class distributions, and the cold tier.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use kui::LatencyProfile;
use kui_perf_schema::{
    AllocatorMode, AppReport, CaptureIdentity, Distribution, FrameTimingsSection, Metric,
    NotCapturedReason, write_json_atomic,
};
use serde::{Deserialize, Serialize};

use crate::probe::ReplicaReadings;
use crate::scene::{ColdTransition, FramePopulation, SceneId, T3Script, Tier};
use crate::t3::display::DisplayChoice;
use crate::t3::glass::{OffGrid, PresentedCoverage};
use crate::t3::latch::LatchSection;
use crate::t3::plant::Plant;
use crate::t3::reserve::ReserveSection;
use crate::t3::stages::InputStageSection;
use crate::t3::startup::StartupSection;
use crate::weights::ReplicaWeights;
use crate::workload::WorkloadReadings;

/// Version of [`CanaryRunReport`] and [`ColdTierReport`].
///
/// 4: `ColdSample` carries four compile and scan counts and `ColdTierReport` their maxima.
/// 5: `ClassSection` carries allocations per frame and `ReplicaReadings` the B scenes' workload.
/// 6: `WindowedExtras` carries the display depth and the drawable readings that joined no frame,
///    and its FrameTimings sections the presented times against their targets.
/// 7: `WindowedExtras` carries the primary window's link lateness.
/// 8: `WindowedExtras` carries the input frames' nine-stage breakdown, the display read back from
///    the window at the interval's start and end, the present mode, the presented-time reader's
///    timed wakes, the display depth's changes, the record buffers' capacity and the planted
///    delay, if any (the second sitting's reports, written before version 7's link lateness).
/// 9: version 8 with version 7's link lateness, the stages split by frame group, the presented
///    frames' exact-time coverage by streak, the share of presented times off the refresh grid,
///    and each window's size as asked, opened and read back; a run whose display reads back
///    another refresh rate than the declared one is not valid.
/// 10: `WindowedExtras` carries the late latch's per-frame terms, its GPU term checked against
///    the present call, its join losses, and the primary window's show, visible report and
///    first frame.
/// 11: the latch's terms count the presented records with no latch u beside `latch_sample_ns`.
/// 12: `WindowedExtras` carries the primary window's learned latch reserve per key.
pub const CANARY_REPORT_VERSION: u32 = 12;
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
    /// `LatencyProfile::LowLatency` (Immediate on every display that offers
    /// it).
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
    /// How often the primary window's display-depth estimate changed over
    /// the interval, a reset to no estimate included.
    pub display_depth_changes: u64,
    /// The primary window's drawable readings over the interval that never
    /// reached a frame record.
    pub presented_readings: PresentedReadingCounts,
    /// How late the primary window's loop woke for its deadlines and took
    /// its display link's ticks over the interval.
    pub link_lateness: LinkLatenessSection,
    /// Times the primary window's drawing thread woke with no frame, only to
    /// read presented times, over the interval.
    pub presented_timed_wakes: u64,
    /// The display the run opened on and how the window presented there.
    pub display: DisplaySection,
    /// Where the primary window's input-answering frames spent their time,
    /// stage by stage.
    pub input_stages: InputStageSection,
    /// Room in the driver's record buffers at the interval's start and end.
    pub record_capacity: RecordCapacity,
    /// The delay `--plant` put in one stage; `None` for a run without one.
    pub plant: Option<Plant>,
    /// The primary window's presented frames by streak, and how many carry
    /// their drawable's exact time.
    pub presented_coverage: PresentedCoverage,
    /// The share of the primary window's exact presented times off the
    /// refresh grid. Where it is high, a presented-time median is not a glass
    /// time: read it with this share beside it.
    pub off_grid: OffGrid,
    /// What the primary window's late latch did: its per-frame terms, its
    /// GPU term against the present call, and the frames its join lost.
    pub latch: LatchSection,
    /// The primary window's show, visible report and first frame.
    pub startup: StartupSection,
    /// The primary window's learned latch reserve when the interval
    /// ended.
    pub latch_reserve: ReserveSection,
}

/// Records each window's buffer held room for, at the interval's start and
/// at its end.
///
/// The start reserves for twice the refresh rate read back from the
/// window's display (a frame and a replaced frame per refresh), plus a
/// ring; a buffer that grew allocated during the interval, so the run is
/// not valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordCapacity {
    /// The refresh rate the reservation was made for, in Hz.
    pub reserved_for_hz: u32,
    /// The primary window's buffer: `[start, end]`.
    pub primary: [u64; 2],
    /// The second window's buffer (RS-08): `[start, end]`.
    pub secondary: Option<[u64; 2]>,
}

impl RecordCapacity {
    fn validate(&self) -> Result<()> {
        for (window, capacity) in [
            ("primary", Some(self.primary)),
            ("secondary", self.secondary),
        ] {
            if let Some([start, end]) = capacity {
                ensure!(
                    start == end,
                    "{CANARY_REPORT_DOCUMENT}: the {window} record buffer grew from {start} to \
                     {end} during the interval"
                );
            }
        }
        Ok(())
    }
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

/// A `wgpu::PresentMode` as recorded in reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentModeName {
    /// `AutoVsync`.
    AutoVsync,
    /// `AutoNoVsync`.
    AutoNoVsync,
    /// `Fifo`.
    Fifo,
    /// `FifoRelaxed`.
    FifoRelaxed,
    /// `Immediate`.
    Immediate,
    /// `Mailbox`.
    Mailbox,
}

impl From<wgpu::PresentMode> for PresentModeName {
    fn from(mode: wgpu::PresentMode) -> Self {
        match mode {
            wgpu::PresentMode::AutoVsync => Self::AutoVsync,
            wgpu::PresentMode::AutoNoVsync => Self::AutoNoVsync,
            wgpu::PresentMode::Fifo => Self::Fifo,
            wgpu::PresentMode::FifoRelaxed => Self::FifoRelaxed,
            wgpu::PresentMode::Immediate => Self::Immediate,
            wgpu::PresentMode::Mailbox => Self::Mailbox,
        }
    }
}

/// A display as the window read it back (`WindowController::display`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayReading {
    /// The system id (`CGDirectDisplayID`).
    pub id: u32,
    /// The display's UUID; `None` when the system gives none.
    pub uuid: Option<String>,
    /// `NSScreen.localizedName`.
    pub name: Option<String>,
    /// The current refresh rate, in mHz.
    pub refresh_millihertz: Option<u32>,
    /// The highest refresh rate the display can run at, in mHz.
    pub max_refresh_millihertz: Option<u32>,
    /// Whether it is the built-in panel.
    pub built_in: bool,
}

/// The display a windowed run measured on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplaySection {
    /// `--display`: the display the run asked for, by id or UUID; `None`
    /// when it named none and the system placed the window.
    pub requested: Option<DisplayChoice>,
    /// The primary window's display, read back from the window when the
    /// interval started. Not captured off macOS.
    pub at_start: Metric<DisplayReading>,
    /// The same, read back when the interval ended.
    pub at_end: Metric<DisplayReading>,
    /// Each window's frame top-left as the run placed it, in global logical
    /// points; empty when the system placed them.
    pub window_positions: Vec<[i32; 2]>,
    /// Each scene's content size in logical points, primary first.
    pub asked_sizes: Vec<[u32; 2]>,
    /// The content size each window was opened at: smaller than asked where
    /// `--display` shrank it to fit the display's visible frame.
    pub opened_sizes: Vec<[u32; 2]>,
    /// Each window's content size as its session recorded it when the
    /// interval started (`None`: no such session). The record follows the
    /// window's resize events, so it is the size the system gave the window
    /// once one came; that it matches the glass is not yet checked in a
    /// window.
    pub window_sizes: Vec<Option<[u32; 2]>>,
    /// The window link's last tick period when the interval ended: the rate
    /// the window actually ran at.
    pub link_period_ns: Metric<u64>,
    /// The present mode in effect when the interval ended.
    pub present_mode: Metric<PresentModeName>,
}

impl DisplaySection {
    /// The section with each window's content size as the scene asked, as
    /// opened and as read back, primary first.
    #[must_use]
    pub fn with_window_sizes(
        mut self,
        asked: Vec<[u32; 2]>,
        opened: Vec<[u32; 2]>,
        read_back: Vec<Option<[u32; 2]>>,
    ) -> Self {
        self.asked_sizes = asked;
        self.opened_sizes = opened;
        self.window_sizes = read_back;
        self
    }

    /// Whether a window opened smaller than its scene asked.
    pub fn clamped(&self) -> bool {
        self.asked_sizes != self.opened_sizes
    }

    /// The section for a run that asked for `requested`, placed its windows
    /// at `window_positions`, and read back `at_start` and `at_end`.
    pub fn new(
        requested: Option<DisplayChoice>,
        readings: [Option<DisplayReading>; 2],
        window_positions: Vec<[i32; 2]>,
        present_mode: Option<PresentModeName>,
        link_period: Option<std::time::Duration>,
    ) -> Self {
        let absent = NotCapturedReason::DriverLacksMeasurement;
        let [at_start, at_end] = readings;
        Self {
            requested,
            at_start: Metric::from_option(at_start, absent),
            at_end: Metric::from_option(at_end, absent),
            window_positions,
            asked_sizes: Vec::new(),
            opened_sizes: Vec::new(),
            window_sizes: Vec::new(),
            link_period_ns: Metric::from_option(
                link_period.map(|period| u64::try_from(period.as_nanos()).unwrap_or(u64::MAX)),
                absent,
            ),
            present_mode: Metric::from_option(present_mode, NotCapturedReason::NoPresentedFrames),
        }
    }

    /// The window stayed on the display the run asked for: the first
    /// reading is the requested display, and the second the first.
    fn validate(&self) -> Result<()> {
        if let Some(requested) = &self.requested {
            ensure!(
                self.at_start.measured().is_some_and(|reading| {
                    requested.names(reading.id, reading.uuid.as_deref())
                }),
                "{CANARY_REPORT_DOCUMENT}: the run asked for display {requested} and its window \
                 read back {:?}",
                self.at_start
            );
        }
        ensure!(
            self.at_end == self.at_start,
            "{CANARY_REPORT_DOCUMENT}: the window started the interval on {:?} and ended it on \
             {:?}",
            self.at_start,
            self.at_end
        );
        Ok(())
    }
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

/// How far a read-back refresh rate may sit from the declared one, in mHz:
/// 59.94 Hz is a 60 Hz display, 119.88 Hz a 120 Hz one.
pub const DECLARED_REFRESH_TOLERANCE_MILLIHERTZ: u32 = 1_000;

/// The display the window read back at the interval's start runs at the
/// declared refresh rate (`--refresh-hz`, or `--expect-move-to` once the
/// window moved): a run on another display would carry the declared
/// display's name.
fn validate_declared_refresh(extras: &WindowedExtras) -> Result<()> {
    let Metric::Measured(reading) = &extras.display.at_start else {
        return Ok(());
    };
    let Some(read) = reading.refresh_millihertz else {
        return Ok(());
    };
    let declared = extras.declared_refresh_hz.saturating_mul(1_000);
    ensure!(
        read.abs_diff(declared) <= DECLARED_REFRESH_TOLERANCE_MILLIHERTZ,
        "{CANARY_REPORT_DOCUMENT}: the window's display {} reads back {} mHz, not the declared \
         {} Hz",
        reading.id,
        read,
        extras.declared_refresh_hz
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
                extras.presented_coverage.validate(CANARY_REPORT_DOCUMENT)?;
                extras.off_grid.validate(CANARY_REPORT_DOCUMENT)?;
                extras.latch.validate(CANARY_REPORT_DOCUMENT)?;
                extras.startup.validate(CANARY_REPORT_DOCUMENT)?;
                extras.input_stages.validate(CANARY_REPORT_DOCUMENT)?;
                extras.display.validate()?;
                validate_declared_refresh(extras)?;
                extras.record_capacity.validate()?;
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
///
/// A report of another version is refused by its version, before its
/// fields are read: its fields differ, and a missing or unknown field would
/// hide the reason.
pub fn parse_canary_report(json: &str) -> Result<CanaryRunReport> {
    check_report_version(json, CANARY_REPORT_DOCUMENT)?;
    let report: CanaryRunReport = serde_json::from_str(json)?;
    report.validate()?;
    Ok(report)
}

/// Refuse a `document` whose `schema_version` is not [`CANARY_REPORT_VERSION`],
/// naming both versions. Text that is not a JSON object with a version
/// passes here and fails in the parse that follows.
fn check_report_version(json: &str, document: &str) -> Result<()> {
    #[derive(Deserialize)]
    struct Version {
        schema_version: Option<u32>,
    }
    let Ok(Version {
        schema_version: Some(version),
    }) = serde_json::from_str::<Version>(json)
    else {
        return Ok(());
    };
    ensure!(
        version == CANARY_REPORT_VERSION,
        "{document}: schema_version {version}, but this kui-canary reads version \
         {CANARY_REPORT_VERSION}; re-run the report with this build"
    );
    Ok(())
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

/// Parse and validate a [`ColdTierReport`], refusing another version first
/// as [`parse_canary_report`] does.
pub fn parse_cold_report(json: &str) -> Result<ColdTierReport> {
    check_report_version(json, COLD_REPORT_DOCUMENT)?;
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
    fn the_frame_group_split_and_the_glass_checks_are_report_version_9() {
        const { assert!(CANARY_REPORT_VERSION >= 9) };
    }

    #[test]
    fn presented_frames_without_a_latch_u_are_report_version_11() {
        const { assert!(CANARY_REPORT_VERSION >= 11) };
    }

    #[test]
    fn the_learned_latch_reserve_is_report_version_12() {
        const { assert!(CANARY_REPORT_VERSION >= 12) };
    }

    #[test]
    fn the_latch_and_the_first_frame_are_report_version_10() {
        const { assert!(CANARY_REPORT_VERSION >= 10) };
    }

    #[test]
    fn nine_stages_and_the_read_back_display_are_report_version_8() {
        const { assert!(CANARY_REPORT_VERSION >= 8) };
    }

    /// An older report fails on its version, with both versions named, not
    /// on the first field it lacks.
    #[test]
    fn a_report_of_another_version_names_both_versions() {
        let mut json = serde_json::to_value(t1_report()).expect("serialize");
        json["schema_version"] = serde_json::json!(6);
        json.as_object_mut()
            .expect("an object")
            .remove("windowed")
            .expect("a field an older report might lack");
        let error = parse_canary_report(&json.to_string()).expect_err("version 6");
        let text = error.to_string();
        assert!(text.contains("schema_version 6"), "{text}");
        assert!(
            text.contains(&format!("version {CANARY_REPORT_VERSION}")),
            "{text}"
        );
        let mut cold = serde_json::json!({ "schema_version": 5 });
        cold["runs"] = serde_json::json!(3);
        let error = parse_cold_report(&cold.to_string()).expect_err("version 5");
        assert!(
            error
                .to_string()
                .contains("cold-tier report: schema_version 5"),
            "{error}"
        );
        assert!(
            parse_canary_report("not json").is_err(),
            "text without a version still fails"
        );
    }

    fn reading(id: u32, uuid: Option<&str>) -> DisplayReading {
        DisplayReading {
            id,
            uuid: uuid.map(str::to_owned),
            name: Some("DELL".to_owned()),
            refresh_millihertz: Some(165_000),
            max_refresh_millihertz: Some(165_000),
            built_in: false,
        }
    }

    #[test]
    fn the_display_section_says_what_the_run_asked_for_and_read_back() {
        let section = DisplaySection::new(
            Some(DisplayChoice::Id(2)),
            [Some(reading(2, None)), Some(reading(2, None))],
            vec![[1592, 6], [2792, 6]],
            Some(PresentModeName::Immediate),
            Some(std::time::Duration::from_nanos(6_060_606)),
        );
        section
            .validate()
            .expect("the requested display throughout");
        let json = serde_json::to_value(&section).expect("serialize");
        assert_eq!(json["requested"]["id"], 2);
        assert_eq!(json["at_start"]["measured"]["name"], "DELL");
        assert_eq!(json["at_end"]["measured"]["refresh_millihertz"], 165_000);
        assert_eq!(json["window_positions"][1][0], 2792);
        assert_eq!(json["link_period_ns"]["measured"], 6_060_606);
        assert_eq!(json["present_mode"]["measured"], "immediate");
        assert_eq!(
            serde_json::from_value::<DisplaySection>(json).expect("parse"),
            section
        );
        let unlisted = DisplaySection::new(None, [None, None], Vec::new(), None, None);
        assert_eq!(
            unlisted.present_mode,
            Metric::NotCaptured(NotCapturedReason::NoPresentedFrames)
        );
        unlisted.validate().expect("nothing asked, nothing read");
        assert_eq!(
            PresentModeName::from(wgpu::PresentMode::Fifo),
            PresentModeName::Fifo
        );
    }

    /// A window that opened elsewhere than asked, or moved during the
    /// interval, fails the run.
    #[test]
    fn a_window_off_its_requested_display_fails_the_run() {
        let uuid = "37D8832A-2D66-02CA-B9F7-8F30A301B230";
        let elsewhere = DisplaySection::new(
            Some(DisplayChoice::Id(2)),
            [Some(reading(1, None)), Some(reading(1, None))],
            Vec::new(),
            None,
            None,
        );
        assert!(elsewhere.validate().is_err(), "opened on another display");
        let moved = DisplaySection::new(
            None,
            [Some(reading(1, None)), Some(reading(2, None))],
            Vec::new(),
            None,
            None,
        );
        let error = moved.validate().expect_err("moved during the interval");
        assert!(error.to_string().contains("ended it on"), "{error}");
        let by_uuid = DisplaySection::new(
            Some(DisplayChoice::Uuid(uuid.to_owned())),
            [Some(reading(5, Some(uuid))), Some(reading(5, Some(uuid)))],
            Vec::new(),
            None,
            None,
        );
        by_uuid.validate().expect("named by its UUID");
        let unread = DisplaySection::new(
            Some(DisplayChoice::Id(2)),
            [None, None],
            Vec::new(),
            None,
            None,
        );
        assert!(unread.validate().is_err(), "asked for, never read back");
    }

    #[test]
    fn a_record_buffer_that_grew_fails_the_run() {
        let steady = RecordCapacity {
            reserved_for_hz: 120,
            primary: [3_424, 3_424],
            secondary: Some([1_024, 1_024]),
        };
        steady.validate().expect("no growth");
        let grown = RecordCapacity {
            primary: [3_424, 6_848],
            ..steady
        };
        assert!(grown.validate().unwrap_err().to_string().contains("grew"));
        let secondary = RecordCapacity {
            secondary: Some([1_024, 2_048]),
            ..steady
        };
        assert!(secondary.validate().is_err());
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
