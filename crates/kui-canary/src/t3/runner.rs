//! T3: real kui-canary windows. Every entry point but `active_displays` opens
//! windows (owner-run).
//!
//! The canary builds RS-01 to RS-03, RS-07 and B1 to B4. A script on
//! another scene (RS-04 tabs, RS-06 resize, RS-08 two windows) fails in
//! `windows_for` before a window opens, and `KUI_CANARY_NO_WINDOWS` stops
//! every run there.

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use kui::component::EventTimestamp;
use kui::event::{WheelSequenceId, WindowEvent};
use kui::layout::Rect;
use kui::metrics::{FrameMetrics, PresentSubmissionMetrics, PresentedCounters, WindowTimings};
use kui::window::{InjectError, WindowDisplay, WindowInjector, window_injector};
use kui::{
    App, DynView, LatencyProfile, WindowController, WindowError, WindowInstancePolicy,
    WindowOpenRequest, WindowOptions, WindowSessionContext, WindowSessionId,
};
use kui_frame::timings::{FrameTimings, stamp_ns};
use kui_perf_harness::frame_timings::WindowTimingsReader;
use kui_perf_harness::{FrameSample, ReportContext, aggregate_with_present_submission_metrics};
use kui_perf_schema::{DriverMode, FrameTimingsSection, Metric, NotCapturedReason};
use kui_test::Harness;

use super::display::{ActiveDisplay, DisplayBounds, DisplayChoice, place_on_display};
use super::frames::FrameLog;
use super::gaps::{PresentLog, count_parks};
use super::glass::{OffGrid, PresentedCoverage};
use super::latch::{JoinTotals, LATCH_STEADY_AFTER, LatchJoins, LatchSection};
use super::load::{LoadedHost, default_threads};
use super::plant::{Plant, PlantedStage};
use super::pointer::{GridSweep, PointerSweep, pace_until};
use super::reserve::ReserveSection;
use super::resize::{RESIZE_INTERVAL, resize_size_at};
use super::stages::InputStageSection;
use super::startup::StartupSection;
use crate::dense::scrub::track_point;
use crate::fling::{FlingDirection, FlingScript};
use crate::probe::ReplicaReadings;
use crate::report::{
    CANARY_REPORT_VERSION, CanaryRunReport, ClassSection, DisplayReading, DisplaySection,
    FrameStartSection, LatenessSummarySection, LinkLatenessSection, LinkTickArrival,
    PresentModeName, PresentedReadingCounts, ProfileName, RecordCapacity, WindowedExtras,
};
use crate::scene::{
    CanaryScene, LiveStimulus, REPLICA_FONT_FAMILY, SceneConfig, SceneId, T3Script, Tier,
};
use crate::scenes::b2_chart_manipulation::{
    GESTURE_HZ, GRID_ROWS, GestureInput, axis_point, gesture_event, gesture_input,
};
use crate::scenes::b3_replay_group::{CROSSHAIR_HZ, GROUP_ROWS};
use crate::scenes::b4_scrub_seek::{DRAG_LENGTHS, SEEK_SETTLE};
use crate::scenes::build_scene;
use crate::scenes::rs07_table_100k::{DRAG_STEPS, THUMB_DRAG_HZ, thumb_drag_point};
use crate::weights::ReplicaWeights;

/// A HOST-15 park: a present gap at least this long…
pub const PARK_THRESHOLD: Duration = Duration::from_millis(250);
/// …that spans at least this many feed publishes.
pub const PARK_MIN_PUBLISHES: usize = 5;

/// Set (to any value, even empty) to stop `run_t3` before its first window.
///
/// The CLI tests set it, so a test that reaches `run_t3` fails instead of
/// opening a window on the display of whoever runs the suite.
pub const NO_WINDOWS_ENV: &str = "KUI_CANARY_NO_WINDOWS";

fn windows_allowed(value: Option<&std::ffi::OsStr>) -> Result<()> {
    ensure!(
        value.is_none(),
        "{NO_WINDOWS_ENV} is set: T3 opens native windows, so the run stops before the first one"
    );
    Ok(())
}

const WARMUP: Duration = Duration::from_secs(1);
const OCCLUSION_LIMIT: Duration = Duration::from_secs(5);
/// How long a display-move run waits for the window to reach its
/// destination display, from the end of the warm-up.
const MOVE_LIMIT: Duration = Duration::from_secs(10);
/// How long the window's link must keep ticking at the destination's period
/// before a display-move run measures: six ticks at 60 Hz, so a link that
/// reported the destination's frame time once and went back to its old
/// cadence has overwritten that reading by then.
const MOVE_HOLD: Duration = Duration::from_millis(100);
const SESSION_WAIT: Duration = Duration::from_secs(20);
const IDLE_BEFORE_TRIAL: Duration = Duration::from_secs(10);
const PRIMARY_KIND: &str = "canary_primary";
const SECONDARY_KIND: &str = "canary_secondary";
/// RS-07's trackpad and pointer rate (I-34: a driver constant).
const TABLE_INPUT_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / THUMB_DRAG_HZ);
/// Injected wheel sequences count from here, clear of the host's own ids.
const INJECTED_SEQUENCE_BASE: u64 = 1 << 62;

/// One windowed run.
#[derive(Clone, Debug)]
pub struct T3Config {
    /// The scenario.
    pub script: T3Script,
    /// `LowLatency` (Immediate on every display that offers it) or `Balanced` (Fifo).
    pub profile: LatencyProfile,
    /// The refresh rate of the display the window opens on, as the owner declares it (120 internal, 75 external on the owner's rig).
    pub refresh_hz: u32,
    /// The display-move runs: the refresh rate of the display the owner
    /// drags the window onto. The measured interval starts once the
    /// window's link has ticked at that rate for 100 ms in a row.
    pub expect_move_to: Option<u32>,
    /// Measured interval after a 1 s warm-up.
    pub duration: Duration,
    /// Run the 2x-cores loaded-host spinners.
    pub loaded_host: bool,
    /// Replica weights.
    pub weights: ReplicaWeights,
    /// The display to open the windows on (`--display`), by id or UUID;
    /// `None` lets the system place them. Either way the report says which
    /// display the window read back.
    pub display: Option<DisplayChoice>,
    /// Keep the interval's per-frame records for [`T3Run::frames`].
    pub keep_frames: bool,
    /// A delay planted in one stage (`--plant`), crosshair scripts only.
    pub plant: Option<Plant>,
}

/// A windowed run's report, and its per-frame records when the config kept
/// them.
#[derive(Debug)]
pub struct T3Run {
    /// The report.
    pub report: CanaryRunReport,
    /// The per-frame records ([`T3Config::keep_frames`]).
    pub frames: Option<FrameLog>,
}

/// Frames the driver reserves room for, per second of the interval and per
/// refresh: a frame per refresh, plus as many replaced frames.
const RECORDS_PER_REFRESH: u64 = 2;

/// The records a run of `duration` at `refresh_hz` can commit: two per
/// refresh (a margin of two over a frame a refresh), plus one ring that the
/// final read may still hold.
fn expected_records(duration: Duration, refresh_hz: u32, ring_capacity: usize) -> usize {
    let refreshes = duration.as_secs_f64() * f64::from(refresh_hz.max(1));
    let records = (refreshes * RECORDS_PER_REFRESH as f64).ceil() as usize;
    records.saturating_add(ring_capacity)
}

struct Windows {
    report_scene: SceneId,
    primary: Arc<dyn CanaryScene>,
    secondary: Option<Arc<dyn CanaryScene>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Regions {
    pointer: Option<Rect>,
    /// The track a drag script uses: RS-07's scrollbar, B4's scrub track.
    drag_track: Option<Rect>,
    /// B2's gesture target: the first chart.
    gesture: Option<Rect>,
}

/// `Regions` in which `ensure_script_regions` found the script's target.
///
/// The driver takes only this, so the check comes before `spawn_driver` and
/// with it before `App::run` opens the first window.
#[derive(Clone, Copy, Debug)]
struct CheckedRegions(Regions);

struct DriverInputs {
    config: T3Config,
    primary: Arc<dyn CanaryScene>,
    secondary: Option<Arc<dyn CanaryScene>>,
    regions: CheckedRegions,
    primary_cell: Arc<OnceLock<WindowSessionContext>>,
    secondary_cell: Arc<OnceLock<WindowSessionContext>>,
    /// Raised by `run_t3` once `App::run` returns.
    app_exited: Arc<AtomicBool>,
}

/// Why the measured interval ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntervalEnd {
    /// The configured duration elapsed with every window open.
    Elapsed,
    /// The primary window presented only occluded frames for `OCCLUSION_LIMIT`.
    Occluded,
    /// A window closed, or the app exited, `after` this much of the interval.
    Closed { after: Duration },
}

struct DriverOutcome {
    end: IntervalEnd,
    samples: Vec<FrameSample>,
    missed_submissions: u64,
    present_baseline: PresentSubmissionMetrics,
    primary: FrameTimingsSection,
    secondary: Option<FrameTimingsSection>,
    presented_ns: Vec<u64>,
    duration: Duration,
    /// `stamp_ns` of the interval's start and end.
    interval_ns: RangeInclusive<u64>,
    loaded_threads: u32,
    /// The primary window's display depth when the interval ended.
    display_depth: Option<i64>,
    /// The primary window's readings that joined no frame, over the
    /// interval.
    presented_readings: PresentedReadingCounts,
    /// How late the primary window's loop took its link's ticks, over the
    /// interval.
    link_lateness: kui_frame::LinkLateness,
    /// The primary window's records over the interval, in commit order.
    records: Vec<FrameTimings>,
    /// Timed wakes the drawing thread took to read presented times.
    presented_timed_wakes: u64,
    /// Changes of the display-depth estimate over the interval.
    display_depth_changes: u64,
    /// The present mode in effect when the interval ended.
    present_mode: Option<wgpu::PresentMode>,
    /// The window link's last tick period when the interval ended.
    link_period: Option<Duration>,
    /// The primary window's display, read back at the interval's start and
    /// end.
    displays: [Option<WindowDisplay>; 2],
    /// Each window's content size as its session recorded it when the
    /// interval started, primary first.
    window_sizes: Vec<Option<[u32; 2]>>,
    /// The record buffers' room at the interval's start and end.
    record_capacity: RecordCapacity,
    /// The primary window's late-latch join losses over the interval.
    latch_joins: LatchJoins,
    /// The primary window's show, visible report and first frame.
    startup: StartupSection,
    /// The primary window's learned latch reserve when the interval ended.
    latch_reserve: ReserveSection,
}

/// Open the script's window(s), measure, close them and report.
///
/// Owner-run: this opens native windows, on `config.display` or where the
/// system places them.
pub fn run_t3(config: &T3Config) -> Result<T3Run> {
    windows_allowed(std::env::var_os(NO_WINDOWS_ENV).as_deref())?;
    ensure_plant_script(config)?;
    let windows = windows_for(config)?;
    let regions = ensure_script_regions(config.script, probe_regions(config)?)?;
    let mut asked = vec![window_frame(windows.primary.as_ref())];
    asked.extend(windows.secondary.as_deref().map(window_frame));
    let placement = config
        .display
        .as_ref()
        .map(|choice| place_on_display(&active_displays(), choice, &asked))
        .transpose()?;
    let at = |index: usize| {
        placement.as_ref().map(|placement| WindowPlace {
            display: placement.display.id,
            position: placement.positions[index],
            shrink: shrink(asked[index], placement.frames[index]),
        })
    };
    let scenes = std::iter::once(windows.primary.as_ref()).chain(windows.secondary.as_deref());
    let placed = PlacedWindows {
        positions: placement.as_ref().map_or_else(Vec::new, |placement| {
            placement
                .positions
                .iter()
                .map(|&position| <[i32; 2]>::from(position))
                .collect()
        }),
        asked_sizes: scenes
            .clone()
            .map(|scene| <[u32; 2]>::from(window_size(scene)))
            .collect(),
        opened_sizes: scenes
            .enumerate()
            .map(|(index, scene)| opened_size(scene, at(index)))
            .collect(),
    };
    if placed.asked_sizes != placed.opened_sizes {
        eprintln!(
            "kui-canary: the window(s) do not fit the display's visible frame: \
             opening at {:?} pt of content, not {:?}",
            placed.opened_sizes, placed.asked_sizes
        );
    }
    let _plant = super::plant::arm(config.plant);
    windows.primary.setup();
    if let Some(secondary) = &windows.secondary {
        secondary.setup();
    }
    let primary_cell = Arc::new(OnceLock::new());
    let secondary_cell = Arc::new(OnceLock::new());
    let app_exited = Arc::new(AtomicBool::new(false));
    let driver = spawn_driver(DriverInputs {
        config: config.clone(),
        primary: Arc::clone(&windows.primary),
        secondary: windows.secondary.clone(),
        regions,
        primary_cell: Arc::clone(&primary_cell),
        secondary_cell: Arc::clone(&secondary_cell),
        app_exited: Arc::clone(&app_exited),
    });
    // client-app's App uses this default font (`src/app/bootstrap.rs:50`), so
    // T3 shapes and rasterizes the same faces the app does.
    let mut app = App::new()
        .default_font(REPLICA_FONT_FAMILY)
        .window_scene(
            PRIMARY_KIND,
            WindowInstancePolicy::Singleton,
            scene_factory(&windows.primary, &primary_cell),
        )
        .open_initial_window(WindowOpenRequest::new(
            PRIMARY_KIND,
            window_options(
                windows.primary.as_ref(),
                config.profile,
                "KUI canary",
                at(0),
            ),
        ));
    if let Some(secondary) = &windows.secondary {
        app = app
            .window_scene(
                SECONDARY_KIND,
                WindowInstancePolicy::Singleton,
                scene_factory(secondary, &secondary_cell),
            )
            .open_initial_window(WindowOpenRequest::new(
                SECONDARY_KIND,
                window_options(
                    secondary.as_ref(),
                    config.profile,
                    "KUI canary secondary",
                    at(1),
                ),
            ));
    }
    app.run();
    // The event loop exits when the last window closes, whoever closed it; a
    // driver still measuring must stop rather than time an absent window.
    app_exited.store(true, Ordering::Release);
    let present_final = final_present_epoch();
    let outcome = driver
        .join()
        .map_err(|_| anyhow!("the T3 driver thread panicked"))??;
    build_report(config, &windows, outcome, &present_final, placed)
}

/// Refuse a plant on a script it cannot reach: only the crosshair sweep
/// stamps before it sends, and only RS-01's crosshair frames each render
/// the chart.
fn ensure_plant_script(config: &T3Config) -> Result<()> {
    ensure!(
        config.plant.is_none() || matches!(config.script, T3Script::Crosshair { .. }),
        "--plant needs a crosshair script, not {}",
        config.script.label()
    );
    Ok(())
}

fn windows_for(config: &T3Config) -> Result<Windows> {
    let id = config.script.scene();
    let scene = build_scene(id, SceneConfig::t3(config.script, config.weights.clone()))
        .with_context(|| {
            format!(
                "T3 script {} runs on {} {}, which is not built in the slim canary",
                config.script.label(),
                id.code(),
                id.name()
            )
        })?;
    if config.script == T3Script::TwoWindows {
        let primary = scene.companion().context("RS-08 has an RS-01 companion")?;
        return Ok(Windows {
            report_scene: SceneId::Rs08,
            primary,
            secondary: Some(scene),
        });
    }
    Ok(Windows {
        report_scene: scene.id(),
        primary: scene,
        secondary: None,
    })
}

fn probe_regions(config: &T3Config) -> Result<Regions> {
    let id = match config.script {
        T3Script::TwoWindows => SceneId::Rs01,
        script => script.scene(),
    };
    let probe = build_scene(id, SceneConfig::t1(config.weights.clone()))
        .with_context(|| format!("probe scene {} is not built in the slim canary", id.code()))?;
    let factory = Arc::clone(&probe);
    let (width, height) = probe.size();
    let mut harness = Harness::builder()
        .legacy_pump()
        .size(width, height)
        .scale_factor(probe.scale_factor())
        .build(move || factory.root_blueprint());
    harness.pump_until_idle();
    probe.after_warmup(&mut harness);
    Ok(Regions {
        pointer: probe.pointer_region(),
        drag_track: probe.drag_track(),
        gesture: probe.gesture_target(),
    })
}

/// Refuse a script whose target the headless probe did not find.
///
/// Its driver would inject nothing, yet the run would still report its
/// frames under the script's class. The driver needs the returned
/// `CheckedRegions`, so the refusal comes before the first window opens.
fn ensure_script_regions(script: T3Script, regions: Regions) -> Result<CheckedRegions> {
    let (region, what) = match script {
        T3Script::TableWheel | T3Script::TableUpserts => (regions.pointer, "table region"),
        T3Script::TableThumbDrag => (regions.drag_track, "scrollbar track"),
        T3Script::ChartCrosshair { .. } | T3Script::ReplayGroup => {
            (regions.pointer, "chart region")
        }
        T3Script::ChartGestures => (regions.gesture, "gesture target"),
        T3Script::ScrubSeek { .. } => (regions.drag_track, "scrub track"),
        T3Script::LiveTicks
        | T3Script::Crosshair { .. }
        | T3Script::Replay { .. }
        | T3Script::Spinner
        | T3Script::StaticIdle
        | T3Script::InactivePulseCaret
        | T3Script::SparseFeedSoak { .. }
        | T3Script::IdleToActive { .. }
        | T3Script::TabCycle
        | T3Script::LiveResize
        | T3Script::TwoWindows
        | T3Script::DenseLive => return Ok(CheckedRegions(regions)),
    };
    ensure!(
        region.is_some(),
        "T3 script {}: the headless probe found no {what}, so its driver would inject nothing",
        script.label()
    );
    Ok(CheckedRegions(regions))
}

fn scene_factory(
    scene: &Arc<dyn CanaryScene>,
    cell: &Arc<OnceLock<WindowSessionContext>>,
) -> impl Fn(WindowSessionContext) -> DynView + Send + Sync + 'static {
    let scene = Arc::clone(scene);
    let cell = Arc::clone(cell);
    move |session| {
        let _ = cell.set(session);
        DynView::new(scene.root_blueprint())
    }
}

/// A scene's window size in logical points.
fn window_size(scene: &dyn CanaryScene) -> (u32, u32) {
    let (width, height) = scene.size();
    (width as u32, height as u32)
}

/// A scene's window's outer size, title bar included: what must fit the
/// display's visible frame. Its content size where the system cannot say
/// (off the main thread, off macOS).
fn window_frame(scene: &dyn CanaryScene) -> (f64, f64) {
    let (width, height) = window_size(scene);
    let content = (f64::from(width), f64::from(height));
    kui::window::titled_window_frame_size(content).unwrap_or(content)
}

/// Where `--display` put one window: its display, its frame's top-left, and
/// how many points its content gives up to fit the visible frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct WindowPlace {
    display: u32,
    position: (i32, i32),
    shrink: (u32, u32),
}

/// How much a window clamped from frame `asked` to `placed` loses, in whole
/// points: what its content gives up, the title bar keeping its height.
fn shrink(asked: (f64, f64), placed: (f64, f64)) -> (u32, u32) {
    let lost = |asked: f64, placed: f64| (asked - placed).max(0.0).ceil() as u32;
    (lost(asked.0, placed.0), lost(asked.1, placed.1))
}

/// The content size a window opens at: the scene's, less what its frame
/// lost to fit the display.
fn opened_size(scene: &dyn CanaryScene, placement: Option<WindowPlace>) -> [u32; 2] {
    let (width, height) = window_size(scene);
    let (lost_width, lost_height) = placement.map_or((0, 0), |place| place.shrink);
    [
        width.saturating_sub(lost_width).max(1),
        height.saturating_sub(lost_height).max(1),
    ]
}

/// Where and at what size the run opened its windows, primary first.
#[derive(Clone, Debug, Default, PartialEq)]
struct PlacedWindows {
    /// Each window's frame top-left as `--display` placed it; empty when the
    /// system placed them.
    positions: Vec<[i32; 2]>,
    /// Each scene's content size.
    asked_sizes: Vec<[u32; 2]>,
    /// The content size each window was opened at.
    opened_sizes: Vec<[u32; 2]>,
}

fn window_options(
    scene: &dyn CanaryScene,
    profile: LatencyProfile,
    title: &str,
    placement: Option<WindowPlace>,
) -> WindowOptions {
    let [width, height] = opened_size(scene, placement);
    let options = WindowOptions::new(title)
        .size(width, height)
        .latency_profile(profile)
        .focus_on_open(true);
    match placement {
        Some(place) => options
            .display(place.display)
            .position(place.position.0, place.position.1),
        None => options,
    }
}

fn spawn_driver(inputs: DriverInputs) -> JoinHandle<Result<DriverOutcome>> {
    thread::Builder::new()
        .name("kui-canary-t3-driver".to_owned())
        .spawn(move || drive(&inputs))
        .expect("spawning the T3 driver thread")
}

fn drive(inputs: &DriverInputs) -> Result<DriverOutcome> {
    let primary = wait_for_session(&inputs.primary_cell)?;
    let primary_id = primary.session_id();
    let controller = primary.controller().clone();
    let secondary_id = match &inputs.secondary {
        Some(_) => match wait_for_session(&inputs.secondary_cell) {
            Ok(session) => Some(session.session_id()),
            Err(error) => {
                // Close the open window so the event loop exits and `run_t3`
                // returns the error instead of waiting forever in `App::run`.
                return after_close(Err(error), close_session(&controller, primary_id));
            }
        },
        None => None,
    };
    let result = measure(inputs, &controller, primary_id, secondary_id);
    let secondary_closed = secondary_id.map_or(Ok(()), |id| close_session(&controller, id));
    let primary_closed = close_session(&controller, primary_id);
    after_close(result, secondary_closed.and(primary_closed))
}

/// The driver's result once it has tried to close its windows.
///
/// A failed close leaves `App::run` waiting until the owner closes the window
/// by hand; the run then fails with the close error rather than reporting.
fn after_close<T>(result: Result<T>, closed: Result<()>) -> Result<T> {
    match (result, closed) {
        (result, Ok(())) => result,
        (Ok(_), Err(close)) => Err(close),
        (Err(error), Err(close)) => Err(error.context(format!(
            "the T3 driver also failed to close its windows: {close:#}"
        ))),
    }
}

/// Every active display the framework lists, as the placement's plain data.
pub fn active_displays() -> Vec<ActiveDisplay> {
    let area = |bounds: kui::window::DisplayBounds| DisplayBounds {
        x: bounds.x,
        y: bounds.y,
        width: bounds.width,
        height: bounds.height,
    };
    kui::window::active_displays()
        .into_iter()
        .map(|display| ActiveDisplay {
            id: display.id,
            uuid: display.uuid,
            name: display.name,
            built_in: display.built_in,
            main: display.main,
            bounds: area(display.bounds),
            visible: display.visible.map(area),
            refresh_millihertz: display.refresh_millihertz,
        })
        .collect()
}

/// The report's reading of the display a window read back.
fn display_reading(display: &WindowDisplay) -> DisplayReading {
    DisplayReading {
        id: display.id,
        uuid: display.uuid.clone(),
        name: display.info.monitor_name.clone(),
        refresh_millihertz: display.info.current_refresh_millihertz,
        max_refresh_millihertz: display.info.max_refresh_millihertz,
        built_in: display.info.built_in,
    }
}

/// The display `session`'s window is on, read on the main thread.
fn read_display(
    controller: &WindowController,
    session: WindowSessionId,
) -> Result<Option<WindowDisplay>> {
    pollster::block_on(controller.display(session))
        .map_err(|error| anyhow!("reading the window's display: {error}"))
}

/// Each window's content size as its session records it, primary first;
/// `None` for a session not found. The record follows the window's resize
/// events, so it is the size the system gave the window once one came.
fn window_sizes(
    controller: &WindowController,
    primary: WindowSessionId,
    secondary: Option<WindowSessionId>,
) -> Vec<Option<[u32; 2]>> {
    let sessions = controller.sessions().sessions;
    std::iter::once(primary)
        .chain(secondary)
        .map(|id| {
            sessions
                .iter()
                .find(|session| session.id == id)
                .map(|session| [session.width, session.height])
        })
        .collect()
}

/// The refresh rate the record buffers reserve for: the display's highest,
/// as the window read it back, else the declared rate.
fn reserve_hz(display: Option<&WindowDisplay>, declared_hz: u32) -> u32 {
    display
        .and_then(|display| {
            display
                .info
                .max_refresh_millihertz
                .max(display.info.current_refresh_millihertz)
        })
        .map_or(declared_hz, |millihertz| millihertz.div_ceil(1_000))
}

/// The stimuli, the script and the loaded-host spinners of a run.
struct RunningInputs {
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
    script: JoinHandle<()>,
    load: Option<LoadedHost>,
}

impl RunningInputs {
    fn start(inputs: &DriverInputs, injector: WindowInjector) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut stimuli = inputs.primary.live_stimuli();
        if let Some(secondary) = &inputs.secondary {
            stimuli.extend(secondary.live_stimuli());
        }
        let workers = spawn_stimuli(stimuli, &stop);
        let receipt_plant = inputs
            .config
            .plant
            .filter(|plant| plant.stage == PlantedStage::ReceiptToDequeue)
            .map(Plant::delay);
        let script = spawn_script(
            inputs.config.script,
            injector,
            inputs.regions.0,
            receipt_plant,
            &stop,
        );
        let load = inputs
            .config
            .loaded_host
            .then(|| LoadedHost::start(default_threads()));
        Self {
            stop,
            workers,
            script,
            load,
        }
    }

    /// Stop them all and wait for them.
    fn stop(self) {
        self.stop.store(true, Ordering::Release);
        for worker in self.workers {
            let _ = worker.join();
        }
        let _ = self.script.join();
        drop(self.load);
    }
}

/// The interval's record readers and the room each held at the start.
struct Readers {
    primary: WindowTimingsReader,
    secondary: Option<WindowTimingsReader>,
    capacity_at_start: (u64, Option<u64>),
}

/// The interval's record readers, each with room reserved for every record
/// of a `duration` interval at `reserved_for_hz`, so the driver's copy of
/// each frame's record never allocates; and that room at the start.
fn start_readers(
    duration: Duration,
    reserved_for_hz: u32,
    primary: &Arc<WindowTimings>,
    secondary: Option<Arc<WindowTimings>>,
    started: Instant,
) -> Result<Readers> {
    let expected = |timings: &WindowTimings| {
        expected_records(duration, reserved_for_hz, timings.ring().capacity())
    };
    let reader = WindowTimingsReader::try_start_with_capacity(
        Arc::clone(primary),
        started,
        expected(primary),
    )
    .context("reserving the interval's frame records")?;
    let secondary = secondary
        .map(|timings| {
            let expected = expected(&timings);
            WindowTimingsReader::try_start_with_capacity(timings, started, expected)
        })
        .transpose()
        .context("reserving the second window's frame records")?;
    let capacity = (
        reader.records_capacity() as u64,
        secondary
            .as_ref()
            .map(|reader| reader.records_capacity() as u64),
    );
    Ok(Readers {
        primary: reader,
        secondary,
        capacity_at_start: capacity,
    })
}

fn measure(
    inputs: &DriverInputs,
    controller: &WindowController,
    primary_id: WindowSessionId,
    secondary_id: Option<WindowSessionId>,
) -> Result<DriverOutcome> {
    let primary_timings = wait_for_timings(primary_id)?;
    let secondary_timings = secondary_id.map(wait_for_timings).transpose()?;
    thread::sleep(WARMUP);
    let startup = read_startup(&primary_timings);
    // kui-canary always enables kui's `testing` feature, so a missing
    // injector means the window already closed.
    let injector = window_injector(primary_id).context(
        "the window closed during the warm-up (or registered no injector: kui `testing` feature)",
    )?;
    let running = RunningInputs::start(inputs, injector);
    let loaded_threads = running.load.as_ref().map_or(0, LoadedHost::threads);
    // The display-move runs: measure only on the destination.
    // The stimuli already run, so the link ticks while the owner drags.
    if let Some(hz) = inputs.config.expect_move_to {
        let moved = wait_for_move(&primary_timings, hz, MOVE_LIMIT, Instant::now, || {
            windows_open(&inputs.app_exited, primary_id, secondary_id)
        });
        if let Err(error) = moved {
            running.stop();
            return Err(error);
        }
    }
    let display_at_start = match read_display(controller, primary_id) {
        Ok(display) => display,
        Err(error) => {
            running.stop();
            return Err(error);
        }
    };
    let window_sizes = window_sizes(controller, primary_id, secondary_id);
    let reserved_for_hz = reserve_hz(display_at_start.as_ref(), inputs.config.refresh_hz);
    let (present_baseline, baseline_metrics) = aligned_baseline();
    let mut sampler = MetricsSampler::starting_at(baseline_metrics);
    let at_start = CountsAtStart::read(&primary_timings);
    let mut joins_at_steady = None;
    let started = Instant::now();
    let readers = start_readers(
        inputs.config.duration,
        reserved_for_hz,
        &primary_timings,
        secondary_timings,
        started,
    );
    let Readers {
        primary: mut reader,
        secondary: mut secondary_reader,
        capacity_at_start,
    } = match readers {
        Ok(readers) => readers,
        Err(error) => {
            running.stop();
            return Err(error);
        }
    };
    let mut log = PresentLog::start(&primary_timings);
    let end = run_interval(
        started,
        inputs.config.duration,
        || windows_open(&inputs.app_exited, primary_id, secondary_id),
        || {
            reader.poll();
            if let Some(active) = secondary_reader.as_mut() {
                active.poll();
            }
            log.poll(&primary_timings);
            note_steady(&mut joins_at_steady, started.elapsed(), &primary_timings);
            sampler.poll()?;
            Ok(log.occluded_for(OCCLUSION_LIMIT)
                || primary_timings.occluded_for(Instant::now(), OCCLUSION_LIMIT))
        },
    );
    // One instant ends the interval, before the stimuli stop: the rates'
    // duration, the link slots, the live frame counters and the present log
    // all stop here, so no stop/join tail enters one and not the others.
    let ended = Instant::now();
    log.poll(&primary_timings);
    let (primary, records) = reader.finish_with_records(ended);
    let secondary = secondary_reader.map(|active| active.finish_with_records(ended));
    let record_capacity = RecordCapacity {
        reserved_for_hz,
        primary: [capacity_at_start.0, records.capacity() as u64],
        secondary: capacity_at_start
            .1
            .zip(secondary.as_ref())
            .map(|(start, (_, records))| [start, records.capacity() as u64]),
    };
    let secondary = secondary.map(|(section, _)| section);
    let display_depth = primary_timings.display_depth();
    let latch_reserve = ReserveSection::new(&primary_timings.latch_reserve());
    let over = at_start.over_interval(&primary_timings, joins_at_steady);
    let present_mode = primary_timings.present_mode();
    let link_period = primary_timings.link_period();
    let display_at_end = read_display(controller, primary_id);
    running.stop();
    Ok(DriverOutcome {
        end: end?,
        samples: sampler.samples,
        missed_submissions: sampler.missed,
        present_baseline,
        primary,
        secondary,
        presented_ns: log.presented_ns().to_vec(),
        duration: ended.duration_since(started),
        interval_ns: stamp_ns(started)..=stamp_ns(ended),
        loaded_threads,
        display_depth,
        presented_readings: over.presented_readings,
        link_lateness: over.link_lateness,
        records,
        presented_timed_wakes: over.presented_timed_wakes,
        display_depth_changes: over.display_depth_changes,
        present_mode,
        link_period,
        displays: [display_at_start, display_at_end?],
        window_sizes,
        record_capacity,
        latch_joins: over.latch_joins,
        startup,
        latch_reserve,
    })
}

/// The window's running counters at the interval's start.
struct CountsAtStart {
    presented: PresentedCounters,
    lateness: kui_frame::LinkLateness,
    timed_wakes: u64,
    depth_changes: u64,
    joins: JoinTotals,
}

/// Those counters over the interval.
struct CountsOver {
    presented_readings: PresentedReadingCounts,
    link_lateness: kui_frame::LinkLateness,
    presented_timed_wakes: u64,
    display_depth_changes: u64,
    latch_joins: LatchJoins,
}

impl CountsAtStart {
    fn read(timings: &WindowTimings) -> Self {
        Self {
            presented: timings.presented_counters(),
            lateness: timings.link_lateness(),
            timed_wakes: timings.presented_timed_wakes(),
            depth_changes: timings.display_depth_changes(),
            joins: join_totals(timings),
        }
    }

    /// From the start to now, the joins also from `steady` on.
    fn over_interval(self, timings: &WindowTimings, steady: Option<JoinTotals>) -> CountsOver {
        CountsOver {
            presented_readings: presented_since(self.presented, timings.presented_counters()),
            link_lateness: timings.link_lateness().since(&self.lateness),
            presented_timed_wakes: timings
                .presented_timed_wakes()
                .saturating_sub(self.timed_wakes),
            display_depth_changes: timings
                .display_depth_changes()
                .saturating_sub(self.depth_changes),
            latch_joins: LatchJoins::between(self.joins, steady, join_totals(timings)),
        }
    }
}

/// Read the join totals once, at the first poll [`LATCH_STEADY_AFTER`] or
/// more into the interval.
fn note_steady(steady: &mut Option<JoinTotals>, elapsed: Duration, timings: &WindowTimings) {
    if steady.is_none() && elapsed >= LATCH_STEADY_AFTER {
        *steady = Some(join_totals(timings));
    }
}

/// The steady state's start on the records' clock, when the interval
/// reached it.
fn steady_from_ns(interval_ns: &RangeInclusive<u64>, joins: LatchJoins) -> Option<u64> {
    let after = u64::try_from(LATCH_STEADY_AFTER.as_nanos()).unwrap_or(u64::MAX);
    joins
        .abandoned_at_steady
        .map(|_| interval_ns.start().saturating_add(after))
}

/// The late latch's join totals as the window last published them.
fn join_totals(timings: &WindowTimings) -> JoinTotals {
    JoinTotals {
        lapped: timings.latch_joins_lapped(),
        abandoned: timings.latch_joins_abandoned(),
    }
}

/// The window's show and visible stamps and its first presented frame,
/// read from its ring before the interval (the copy allocates, outside it).
fn read_startup(timings: &WindowTimings) -> StartupSection {
    let ring = timings.ring();
    let mut records = Vec::with_capacity(ring.capacity());
    let read = ring.read_since(0, 0, &mut records);
    StartupSection::new(
        timings.shown_at().map(stamp_ns),
        timings.visible_at().map(stamp_ns),
        &records,
        read.dropped > 0,
    )
}

/// The interval's link lateness as the report carries it.
fn link_lateness_section(lateness: &kui_frame::LinkLateness) -> LinkLatenessSection {
    LinkLatenessSection {
        tick_arrival: match lateness.tick_arrival() {
            kui_frame::TickArrival::Punctual => LinkTickArrival::Punctual,
            kui_frame::TickArrival::Late => LinkTickArrival::Late,
        },
        frame_start: FrameStartSection {
            latch: lateness_summary_section(lateness.frame_start(kui_frame::FrameStart::Latch)),
            tick: lateness_summary_section(lateness.frame_start(kui_frame::FrameStart::Tick)),
            backup: lateness_summary_section(lateness.frame_start(kui_frame::FrameStart::Backup)),
        },
        timed: lateness_summary_section(lateness.timed()),
        tick: lateness_summary_section(lateness.tick()),
        busy: lateness_summary_section(lateness.busy()),
        coalesced: lateness.coalesced(),
        undelivered: lateness.undelivered(),
        landed_while_busy: lateness.landed_while_busy(),
    }
}

/// One histogram as the report carries it.
fn lateness_summary_section(histogram: &kui_frame::LatenessHistogram) -> LatenessSummarySection {
    let us = |value: Option<Duration>| {
        Metric::from_option(
            value.map(|d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX)),
            NotCapturedReason::NoFramesRecorded,
        )
    };
    LatenessSummarySection {
        samples: histogram.samples(),
        p50_us: us(histogram.percentile(500)),
        p99_us: us(histogram.percentile(990)),
        max_us: us(histogram.max()),
    }
}

/// The window's display depth, or why it is absent: off macOS the driver
/// has no drawable readings; on macOS, none arrived, or too few frames
/// carried one (`exact_frames`) for the depth.
fn display_depth_metric(depth: Option<i64>, exact_frames: u64) -> Metric<i64> {
    let reason = if !cfg!(target_os = "macos") {
        NotCapturedReason::DriverLacksMeasurement
    } else if exact_frames == 0 {
        NotCapturedReason::NoDrawableReadings
    } else {
        NotCapturedReason::TooFewDrawableReadings
    };
    Metric::from_option(depth, reason)
}

/// The readings that joined no frame between two readings of a window's
/// cumulative counters.
const fn presented_since(
    start: PresentedCounters,
    end: PresentedCounters,
) -> PresentedReadingCounts {
    PresentedReadingCounts {
        discarded: end.discarded.saturating_sub(start.discarded),
        unmatched: end.unmatched.saturating_sub(start.unmatched),
        amend_missed: end.amend_missed.saturating_sub(start.amend_missed),
        dropped: end.dropped.saturating_sub(start.dropped),
        given_up: end.given_up.saturating_sub(start.given_up),
    }
}

/// Whether the app still runs and every window of the run is still open.
///
/// The event loop unregisters a window's injector on both close paths (the
/// owner closing it, `handle_close_requested`, and a controller close,
/// `close_session`), and `run_t3` raises `app_exited` once `App::run` returns.
fn windows_open(
    app_exited: &AtomicBool,
    primary: WindowSessionId,
    secondary: Option<WindowSessionId>,
) -> bool {
    !app_exited.load(Ordering::Acquire)
        && window_injector(primary).is_some()
        && secondary.is_none_or(|id| window_injector(id).is_some())
}

/// Poll about once a millisecond until the interval ends.
///
/// `open` says whether every window is still open; `poll` reads the run's
/// counters and says whether the primary window has been occluded for too
/// long. A closed window presents nothing, so closure is checked first: its
/// silence must read neither as occlusion nor as a finished interval.
fn run_interval(
    started: Instant,
    duration: Duration,
    mut open: impl FnMut() -> bool,
    mut poll: impl FnMut() -> Result<bool>,
) -> Result<IntervalEnd> {
    loop {
        if !open() {
            return Ok(IntervalEnd::Closed {
                after: started.elapsed(),
            });
        }
        if poll()? {
            return Ok(IntervalEnd::Occluded);
        }
        if started.elapsed() >= duration {
            return Ok(IntervalEnd::Elapsed);
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// Wait until the primary window's link has ticked at `hz`'s period, within
/// 1%, for [`MOVE_HOLD`] in a row: the window reached the destination
/// display of a display-move run, and its link runs at that display's rate.
///
/// A CV window's registration follows it onto the destination's link, and
/// a view link re-requests the destination's maximum (O6), so either link
/// then ticks at that display's period. One reading proves nothing: a view
/// link's first tick on a new display reports that display's frame time
/// whether or not its re-request takes effect. A link that kept the old
/// display's range ticks at its old cadence from the next callback on
/// (60 Hz for the 75 Hz display's range on the 120 Hz panel), which ends
/// the hold, and the run fails with that rate. A link that stays on the old
/// display fails with the old display's rate. A reading that matches when
/// `limit` runs out still gets its hold.
///
/// Only a tick's own period counts ([`WindowTimings::link_period`]). A
/// produced frame's does not: every move event sets the scheduler's period
/// from the destination monitor, whether or not the link followed.
///
/// The hold and `limit` are measured on `now`'s clock ([`Instant::now`] in a
/// run), read once per poll, after `open`.
fn wait_for_move(
    timings: &WindowTimings,
    hz: u32,
    limit: Duration,
    mut now: impl FnMut() -> Instant,
    mut open: impl FnMut() -> bool,
) -> Result<()> {
    let target = Duration::from_secs(1) / hz.max(1);
    let deadline = now() + limit;
    let mut matched_since = None;
    loop {
        if !open() {
            bail!("the window closed before it reached the {hz} Hz display");
        }
        let at = now();
        let period = timings.link_period();
        if period.is_some_and(|period| period.abs_diff(target) <= target / 100) {
            let since = *matched_since.get_or_insert(at);
            if at.duration_since(since) >= MOVE_HOLD {
                return Ok(());
            }
        } else {
            matched_since = None;
            if at >= deadline {
                let kept = period.map_or_else(
                    || "its link has not ticked".to_owned(),
                    |period| {
                        format!(
                            "its link last ticked at {:.1} Hz",
                            1.0 / period.as_secs_f64()
                        )
                    },
                );
                bail!(
                    "the window did not reach a {hz} Hz display within {} s: {kept}. \
                     Drag it onto that display within the first 5 s of the run",
                    limit.as_secs()
                );
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// Fail a run whose interval did not run its whole length on a visible window.
fn check_interval(end: IntervalEnd, configured: Duration) -> Result<()> {
    match end {
        IntervalEnd::Elapsed => Ok(()),
        IntervalEnd::Occluded => bail!(
            "the window was occluded for {} s; T3 needs a visible window (MOD-14)",
            OCCLUSION_LIMIT.as_secs()
        ),
        IntervalEnd::Closed { after } => bail!(
            "the window closed after {} ms of the {} ms interval; T3 needs the whole interval",
            millis(after),
            millis(configured)
        ),
    }
}

fn wait_for_session(cell: &OnceLock<WindowSessionContext>) -> Result<&WindowSessionContext> {
    let deadline = Instant::now() + SESSION_WAIT;
    loop {
        if let Some(session) = cell.get() {
            return Ok(session);
        }
        if Instant::now() >= deadline {
            bail!("the window never opened");
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn wait_for_timings(session: WindowSessionId) -> Result<Arc<WindowTimings>> {
    let deadline = Instant::now() + SESSION_WAIT;
    loop {
        if let Some(timings) = kui::metrics::window_timings(session) {
            return Ok(timings);
        }
        if Instant::now() >= deadline {
            bail!("window timings for session {session} were never registered");
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// Close `session`, retrying while the command queue is full.
///
/// A window that is already gone counts as closed. Any other failure is
/// logged at once, since `App::run` keeps waiting for that window.
fn close_session(controller: &WindowController, session: WindowSessionId) -> Result<()> {
    loop {
        match close_attempt(pollster::block_on(controller.close(session))) {
            Ok(true) => return Ok(()),
            Ok(false) => thread::sleep(Duration::from_millis(1)),
            Err(error) => {
                let error = error.context(format!("closing T3 window {session}"));
                tracing::error!("{error:#}; close the window by hand to end the run");
                return Err(error);
            }
        }
    }
}

/// Whether one close attempt finished (`false`: the queue is full, retry).
fn close_attempt(result: Result<(), WindowError>) -> Result<bool> {
    match result {
        Ok(())
        | Err(
            WindowError::MissingSession(_)
            | WindowError::ClosedSession(_)
            | WindowError::CommandChannelClosed
            | WindowError::ResponseDropped,
        ) => Ok(true),
        Err(WindowError::CommandQueueFull) => Ok(false),
        Err(error) => Err(anyhow!("the window controller refused the close: {error}")),
    }
}

/// A present-submission cursor and a metrics snapshot at one submission count.
///
/// The sampler then attributes or counts as missed every submission after the
/// baseline, as kui-perf-harness's windowed driver does.
fn aligned_baseline() -> (PresentSubmissionMetrics, FrameMetrics) {
    loop {
        let present = kui::metrics::collect_present_submission_metrics();
        let metrics = kui::metrics::collect_metrics();
        if present.present_submission_count == metrics.present_submission_count {
            return (present, metrics);
        }
        thread::yield_now();
    }
}

/// The final present-submission cursor, once every render thread has exited.
///
/// A render thread can still submit while the event loop winds down, so the
/// cursor waits for it, as kui-perf-harness's windowed driver does.
fn final_present_epoch() -> PresentSubmissionMetrics {
    loop {
        let present = kui::metrics::collect_present_submission_metrics();
        if present.active_render_threads == 0 {
            return present;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn spawn_stimuli(
    stimuli: Vec<Arc<dyn LiveStimulus>>,
    stop: &Arc<AtomicBool>,
) -> Vec<JoinHandle<()>> {
    stimuli
        .into_iter()
        .map(|stimulus| {
            let stop = Arc::clone(stop);
            thread::spawn(move || {
                let started = Instant::now();
                while !stop.load(Ordering::Acquire) {
                    stimulus.step(started.elapsed());
                    thread::sleep(stimulus.period());
                }
            })
        })
        .collect()
}

fn spawn_script(
    script: T3Script,
    injector: WindowInjector,
    regions: Regions,
    receipt_plant: Option<Duration>,
    stop: &Arc<AtomicBool>,
) -> JoinHandle<()> {
    let stop = Arc::clone(stop);
    thread::spawn(move || run_script(script, injector, regions, receipt_plant, &stop))
}

fn run_script(
    script: T3Script,
    injector: WindowInjector,
    regions: Regions,
    receipt_plant: Option<Duration>,
    stop: &AtomicBool,
) {
    match script {
        T3Script::Crosshair { hz } => sweep(injector, regions.pointer, hz, receipt_plant, stop),
        T3Script::Replay { .. } => sweep(injector, regions.pointer, 120, None, stop),
        T3Script::InactivePulseCaret => {
            let _ = injector.window_focus(false);
        }
        T3Script::IdleToActive { trials } => {
            idle_to_active(injector, regions.pointer, trials, stop)
        }
        T3Script::LiveResize => live_resize(injector, stop),
        // `table_upserts` flings under the feed, which runs as a live stimulus.
        T3Script::TableWheel | T3Script::TableUpserts => {
            table_flings(injector, regions.pointer, stop);
        }
        T3Script::TableThumbDrag => thumb_drags(injector, regions.drag_track, stop),
        T3Script::ChartCrosshair { hz } => {
            grid_sweep(injector, regions.pointer, GRID_ROWS, hz, stop);
        }
        T3Script::ChartGestures => chart_gestures(injector, regions.gesture, stop),
        T3Script::ReplayGroup => {
            grid_sweep(injector, regions.pointer, GROUP_ROWS, CROSSHAIR_HZ, stop);
        }
        T3Script::ScrubSeek { hz } => scrub_drags(injector, regions.drag_track, hz, stop),
        T3Script::LiveTicks
        | T3Script::Spinner
        | T3Script::StaticIdle
        | T3Script::SparseFeedSoak { .. }
        | T3Script::TabCycle
        | T3Script::TwoWindows
        | T3Script::DenseLive => {}
    }
}

fn steps(interval: Duration, count: u64) -> Duration {
    interval * u32::try_from(count).unwrap_or(u32::MAX)
}

/// The pointer sweep. With `receipt_plant`, each move is stamped, held for
/// that long, then sent with its stamp: the hold lands between the input's
/// receipt and its dequeue.
fn sweep(
    injector: WindowInjector,
    region: Option<Rect>,
    hz: u32,
    receipt_plant: Option<Duration>,
    stop: &AtomicBool,
) {
    let Some(region) = region else {
        tracing::warn!("no pointer region; the sweep is skipped");
        return;
    };
    let sweep = PointerSweep { region, hz };
    let started = Instant::now();
    let mut index = 0_u64;
    while !stop.load(Ordering::Acquire) {
        let (x, y) = sweep.position(index);
        let _ = match receipt_plant {
            Some(delay) => {
                let stamp = EventTimestamp::now();
                super::plant::spin(delay);
                injector.mouse_moved_at(x, y, stamp)
            }
            None => injector.mouse_moved(x, y),
        };
        index += 1;
        pace_until(started + steps(sweep.interval(), index));
    }
}

fn sleep_unless_stopped(duration: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

fn idle_to_active(injector: WindowInjector, region: Option<Rect>, trials: u32, stop: &AtomicBool) {
    let Some(region) = region else {
        tracing::warn!("no pointer region; the idle-to-active trials are skipped");
        return;
    };
    let (x, y) = PointerSweep { region, hz: 1 }.position(0);
    for trial in 0..trials {
        if !sleep_unless_stopped(IDLE_BEFORE_TRIAL, stop) {
            return;
        }
        let _ = injector.mouse_moved(x + trial as f32, y);
    }
}

fn live_resize(injector: WindowInjector, stop: &AtomicBool) {
    let started = Instant::now();
    let mut index = 0_u64;
    while !stop.load(Ordering::Acquire) {
        let (width, height) = resize_size_at(index);
        let _ = injector.request_inner_size(width, height);
        index += 1;
        pace_until(started + steps(RESIZE_INTERVAL, index));
    }
}

/// Where a script's input goes: the window's injector in a run, a log in the
/// tests.
trait ScriptInput: Copy {
    fn send(self, event: WindowEvent) -> Result<(), InjectError>;
    fn mouse_moved(self, x: f32, y: f32) -> Result<(), InjectError>;
    fn mouse_button(self, pressed: bool, x: f32, y: f32) -> Result<(), InjectError>;
}

impl ScriptInput for WindowInjector {
    fn send(self, event: WindowEvent) -> Result<(), InjectError> {
        WindowInjector::send(self, event)
    }

    fn mouse_moved(self, x: f32, y: f32) -> Result<(), InjectError> {
        WindowInjector::mouse_moved(self, x, y)
    }

    fn mouse_button(self, pressed: bool, x: f32, y: f32) -> Result<(), InjectError> {
        WindowInjector::mouse_button(self, pressed, x, y)
    }
}

/// RS-07's 2 s flings, back to back over the table, sampled at 120 Hz.
fn table_flings(injector: impl ScriptInput, region: Option<Rect>, stop: &AtomicBool) {
    let Some(region) = region else {
        tracing::warn!("no table region; the flings are skipped");
        return;
    };
    let at = region.center();
    let script = FlingScript::new(TABLE_INPUT_INTERVAL, FlingDirection::LaterRows);
    let started = Instant::now();
    let mut sample = 0_u64;
    while !stop.load(Ordering::Acquire) {
        let id = WheelSequenceId(INJECTED_SEQUENCE_BASE + sample / script.samples());
        if let Some(phase) = script.phase(sample % script.samples()) {
            let event = phase.event(id, at.x, at.y, EventTimestamp::now());
            let _ = injector.send(WindowEvent::WheelSequence(event));
        }
        sample += 1;
        pace_until(started + steps(script.interval(), sample));
    }
}

/// RS-07's thumb drag: the whole track in `DRAG_STEPS` 120 Hz moves,
/// alternately down and up. A stop in mid-drag still releases the button.
fn thumb_drags(injector: impl ScriptInput, track: Option<Rect>, stop: &AtomicBool) {
    let Some(track) = track else {
        tracing::warn!("no scrollbar track; the thumb drag is skipped");
        return;
    };
    let started = Instant::now();
    let mut tick = 0_u64;
    let mut downward = true;
    while !stop.load(Ordering::Acquire) {
        let point =
            |step: u64| thumb_drag_point(track, if downward { step } else { DRAG_STEPS - step });
        let (x, y) = point(0);
        let _ = injector.mouse_button(true, x, y);
        let mut moved = 0;
        while moved < DRAG_STEPS && !stop.load(Ordering::Acquire) {
            moved += 1;
            tick += 1;
            pace_until(started + steps(TABLE_INPUT_INTERVAL, tick));
            let (x, y) = point(moved);
            let _ = injector.mouse_moved(x, y);
        }
        let (x, y) = point(moved);
        let _ = injector.mouse_button(false, x, y);
        downward = !downward;
    }
}

/// B2 and B3's crosshair: a grid sweep at `hz`, one row per back-and-forth.
fn grid_sweep(
    injector: impl ScriptInput,
    region: Option<Rect>,
    rows: u32,
    hz: u32,
    stop: &AtomicBool,
) {
    let Some(region) = region else {
        tracing::warn!("no chart region; the crosshair is skipped");
        return;
    };
    let sweep = GridSweep { region, rows, hz };
    let started = Instant::now();
    let mut index = 0_u64;
    while !stop.load(Ordering::Acquire) {
        let (x, y) = sweep.position(index);
        let _ = injector.mouse_moved(x, y);
        index += 1;
        pace_until(started + steps(sweep.interval(), index));
    }
}

/// B2's gesture cycle at 120 Hz on the gesture target, looped. A stop ends
/// an open gesture and releases a held axis drag.
fn chart_gestures(injector: impl ScriptInput, chart: Option<Rect>, stop: &AtomicBool) {
    let Some(chart) = chart else {
        tracing::warn!("no gesture target; the gestures are skipped");
        return;
    };
    let interval = Duration::from_secs(1) / GESTURE_HZ;
    let (axis_x, axis_y) = axis_point(chart);
    let started = Instant::now();
    let mut index = 0_u64;
    let mut gesture_open = false;
    let mut pressed = false;
    while !stop.load(Ordering::Acquire) {
        let input = gesture_input(index);
        if let Some(event) = gesture_event(input, chart, EventTimestamp::now()) {
            let _ = injector.send(WindowEvent::PointerGesture(event));
        }
        match input {
            GestureInput::Start => gesture_open = true,
            GestureInput::End => gesture_open = false,
            GestureInput::AxisPress => {
                let _ = injector.mouse_button(true, axis_x, axis_y);
                pressed = true;
            }
            GestureInput::AxisMove(offset) => {
                let _ = injector.mouse_moved(axis_x, axis_y + offset);
            }
            GestureInput::AxisRelease => {
                let _ = injector.mouse_button(false, axis_x, axis_y);
                pressed = false;
            }
            GestureInput::Rest | GestureInput::Pan(_) | GestureInput::Pinch(_) => {}
        }
        index += 1;
        pace_until(started + steps(interval, index));
    }
    let end = gesture_open
        .then(|| gesture_event(GestureInput::End, chart, EventTimestamp::now()))
        .flatten();
    if let Some(end) = end {
        let _ = injector.send(WindowEvent::PointerGesture(end));
    }
    if pressed {
        let _ = injector.mouse_button(false, axis_x, axis_y);
    }
}

/// B4's scrub drags at `hz`: across the track in 1 s, then in 5 s, left to
/// right, then both right to left, and again, each between the lane's left
/// end and one move short of its right end (`track_point`). Each release
/// commits and `SEEK_SETTLE` follows it. A stop in mid-drag still releases.
fn scrub_drags(injector: impl ScriptInput, track: Option<Rect>, hz: u32, stop: &AtomicBool) {
    let Some(track) = track else {
        tracing::warn!("no scrub track; the drags are skipped");
        return;
    };
    let interval = Duration::from_secs(1) / hz.max(1);
    let mut drag = 0_usize;
    while !stop.load(Ordering::Acquire) {
        let length = DRAG_LENGTHS[drag % DRAG_LENGTHS.len()];
        let total = u64::from(hz.max(1)) * length.as_secs();
        let reverse = !(drag / DRAG_LENGTHS.len()).is_multiple_of(2);
        let point =
            |step: u64| track_point(track, if reverse { total - 1 - step } else { step }, total);
        let started = Instant::now();
        let (x, y) = point(0);
        let _ = injector.mouse_button(true, x, y);
        let mut moved = 0;
        while moved + 1 < total && !stop.load(Ordering::Acquire) {
            moved += 1;
            pace_until(started + steps(interval, moved));
            let (x, y) = point(moved);
            let _ = injector.mouse_moved(x, y);
        }
        let (x, y) = point(moved);
        let _ = injector.mouse_button(false, x, y);
        drag += 1;
        if !sleep_unless_stopped(SEEK_SETTLE, stop) {
            return;
        }
    }
}

struct MetricsSampler {
    last: FrameMetrics,
    last_wall: Instant,
    samples: Vec<FrameSample>,
    missed: u64,
}

impl MetricsSampler {
    fn starting_at(baseline: FrameMetrics) -> Self {
        Self {
            last: baseline,
            last_wall: Instant::now(),
            samples: Vec::new(),
            missed: 0,
        }
    }

    fn poll(&mut self) -> Result<()> {
        self.observe(kui::metrics::collect_metrics(), Instant::now())
    }

    /// Attribute the submissions since the last snapshot to `current`.
    ///
    /// Counters that move backwards or saturate fail the run, as in
    /// kui-perf-harness's windowed sampler, rather than dropping the sample.
    fn observe(&mut self, current: FrameMetrics, now: Instant) -> Result<()> {
        ensure!(
            !current.present_submission_saturated,
            "the present-submission metrics saturated during the T3 run"
        );
        let observed = current
            .present_submission_count
            .checked_sub(self.last.present_submission_count)
            .context("the present-submission count moved backwards during the T3 run")?;
        if observed == 0 {
            return Ok(());
        }
        if observed == 1 {
            let sample = FrameSample::from_cumulative_metrics_interval(
                self.samples.len() as u64,
                now.saturating_duration_since(self.last_wall),
                &current,
                &self.last,
                1,
            )
            .context("the cumulative frame metrics moved backwards during the T3 run")?;
            self.samples.push(sample);
        } else {
            self.missed += observed - 1;
        }
        self.last = current;
        self.last_wall = now;
        Ok(())
    }
}

fn per_second_milli(count: u64, duration: Duration) -> u64 {
    let seconds = duration.as_secs_f64().max(1e-9);
    (count as f64 / seconds * 1_000.0).round() as u64
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The script's class section over the primary window's presented frames;
/// none when it presented nothing.
fn class_sections(config: &T3Config, primary: &FrameTimingsSection) -> Vec<ClassSection> {
    let submitted = primary.outcomes.submitted;
    if submitted == 0 {
        return Vec::new();
    }
    vec![ClassSection {
        class: config.script.class(),
        frames: submitted,
        ui_ns: primary.spans.ui_ns.clone(),
        render_cpu_ns: primary.spans.render_cpu_ns.clone(),
        gpu_busy_ns: primary.gpu.busy_ns.clone(),
        primitives: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        allocs: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        alloc_bytes: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
    }]
}

fn build_report(
    config: &T3Config,
    windows: &Windows,
    outcome: DriverOutcome,
    present_final: &PresentSubmissionMetrics,
    placed: PlacedWindows,
) -> Result<T3Run> {
    check_interval(outcome.end, config.duration)?;
    // The stimuli start publishing just before the interval and stop just
    // after it; count only the publishes inside it.
    let publishes: Vec<u64> = windows
        .primary
        .feed_publish_stamps()
        .into_iter()
        .filter(|stamp| outcome.interval_ns.contains(stamp))
        .collect();
    let threshold_ns = u64::try_from(PARK_THRESHOLD.as_nanos()).unwrap_or(u64::MAX);
    let parks = count_parks(
        &outcome.presented_ns,
        &publishes,
        threshold_ns,
        PARK_MIN_PUBLISHES,
    );
    let context = ReportContext::detect(windows.report_scene.name(), DriverMode::Windowed, 1.0);
    let app = if outcome.samples.is_empty() {
        Metric::NotCaptured(NotCapturedReason::NoPresentedFrames)
    } else {
        let interval = present_final
            .checked_delta_since(&outcome.present_baseline)
            .context("the present-submission epoch changed, moved backwards or saturated")?;
        let mut app = aggregate_with_present_submission_metrics(
            &context,
            &outcome.samples,
            Some(&interval),
            Metric::Measured(outcome.primary.clone()),
        );
        if let Metric::Measured(delivery) = &mut app.delivery {
            delivery.sampler_missed_submission_count = outcome.missed_submissions;
        }
        Metric::Measured(app)
    };
    let records_dropped = outcome.primary.records_dropped;
    let slots = outcome.primary.link_slots;
    let classes = class_sections(config, &outcome.primary);
    let exact_frames = outcome
        .primary
        .input
        .presented_source
        .drawable_presented_time;
    let extras = WindowedExtras {
        latency_profile: ProfileName::from(config.profile),
        declared_refresh_hz: config.expect_move_to.unwrap_or(config.refresh_hz),
        duration_ms: millis(outcome.duration),
        loaded_host_threads: outcome.loaded_threads,
        presented_per_s_milli: per_second_milli(slots.frames_presented, outcome.duration),
        wakes_per_s_milli: per_second_milli(slots.wakes, outcome.duration),
        primary_timings: outcome.primary,
        secondary_timings: Metric::from_option(outcome.secondary, NotCapturedReason::NoWindowTask),
        parks,
        park_threshold_ms: millis(PARK_THRESHOLD),
        feed_publishes: publishes.len() as u64,
        sampler_missed_submissions: outcome.missed_submissions,
        display_depth: display_depth_metric(outcome.display_depth, exact_frames),
        display_depth_changes: outcome.display_depth_changes,
        presented_readings: outcome.presented_readings,
        link_lateness: link_lateness_section(&outcome.link_lateness),
        presented_timed_wakes: outcome.presented_timed_wakes,
        display: DisplaySection::new(
            config.display.clone(),
            outcome
                .displays
                .each_ref()
                .map(|display| display.as_ref().map(display_reading)),
            placed.positions,
            outcome.present_mode.map(PresentModeName::from),
            outcome.link_period,
        )
        .with_window_sizes(
            placed.asked_sizes,
            placed.opened_sizes,
            outcome.window_sizes,
        ),
        input_stages: InputStageSection::from_records(&outcome.records),
        record_capacity: outcome.record_capacity,
        plant: config.plant,
        presented_coverage: PresentedCoverage::from_records(&outcome.records),
        off_grid: OffGrid::from_records(&outcome.records),
        latch: LatchSection::from_records(
            &outcome.records,
            outcome.latch_joins,
            steady_from_ns(&outcome.interval_ns, outcome.latch_joins),
        ),
        startup: outcome.startup,
        latch_reserve: outcome.latch_reserve,
    };
    let mut readings = ReplicaReadings::not_captured(NotCapturedReason::DriverLacksMeasurement);
    let scene_readings = windows.primary.readings();
    if windows.report_scene == SceneId::Rs07
        && let Metric::Measured(mut table) = scene_readings.table
    {
        // The feed's caller times and intent counts (AT-06) come from the
        // scene; the drag's cell counts need a harness, so they stay T1's.
        let unread = Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement);
        table.drag_cells_built = unread.clone();
        table.drag_realized_cells = unread;
        readings.table = Metric::Measured(table);
    }
    // A B scene counts on the window's UI thread; T3 has totals only.
    if let Metric::Measured(workload) = scene_readings.workload {
        readings.workload = Metric::Measured(workload);
    }
    let report = CanaryRunReport {
        schema_version: CANARY_REPORT_VERSION,
        scene: windows.report_scene,
        tier: Tier::T3,
        script: Some(config.script),
        weights: config.weights.clone(),
        app,
        readings,
        classes,
        windowed: Metric::Measured(extras),
    };
    report.validate()?;
    let frames = config.keep_frames.then(|| {
        FrameLog::from_records(
            config.script,
            [*outcome.interval_ns.start(), *outcome.interval_ns.end()],
            records_dropped,
            &outcome.records,
        )
    });
    Ok(T3Run { report, frames })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::AtomicU64;

    use kui::component::PointerGestureEvent;
    use kui::event::WheelSequenceEvent;
    use parking_lot::Mutex;

    use super::*;
    use crate::scene::FramePopulation;
    use crate::workload::{WorkloadCounters, WorkloadProbe, WorkloadReadings, bump};

    fn config(script: T3Script) -> T3Config {
        T3Config {
            script,
            profile: LatencyProfile::LowLatency,
            refresh_hz: 120,
            expect_move_to: None,
            duration: Duration::from_secs(1),
            loaded_host: false,
            weights: ReplicaWeights::default(),
            display: None,
            keep_frames: false,
            plant: None,
        }
    }

    fn small_table(script: T3Script) -> T3Config {
        T3Config {
            weights: ReplicaWeights {
                table_rows: 20_000,
                ..ReplicaWeights::default()
            },
            ..config(script)
        }
    }

    /// The scheduler's frame for `slot`, which began at `begin` and lasts `period`.
    fn frame_info(slot: u64, begin: Instant, period: Duration) -> kui_frame::FrameInfo {
        kui_frame::FrameInfo {
            slot: kui_frame::SlotIndex(slot),
            begin,
            now: begin,
            target: begin + period,
            deadline: begin + period,
            period,
            native_period: period,
            kind: kui_frame::FrameKind::Content,
        }
    }

    /// A hub whose link ticks at `period`, with one frame produced on it.
    fn linked_hub(period: Duration) -> Arc<WindowTimings> {
        let hub = Arc::new(WindowTimings::new(WindowSessionId::next(), period, 8));
        let begin = Instant::now();
        hub.note_produced_in_slot(&frame_info(0, begin, period), begin, false);
        hub.note_link_tick(begin, period);
        hub
    }

    /// The clock a display-move test passes to [`wait_for_move`]: each
    /// reading is [`SteppedClock::STEP`] after the last. Its time moves only
    /// with the polls, so a test thread that is descheduled between polls
    /// (other builds share the machine) cannot complete a hold before the
    /// test changes the link's period.
    struct SteppedClock(Cell<Instant>);

    impl SteppedClock {
        const STEP: Duration = Duration::from_millis(10);

        fn new() -> Self {
            Self(Cell::new(Instant::now()))
        }

        /// Move one step on and read the clock.
        fn read(&self) -> Instant {
            let at = self.0.get() + Self::STEP;
            self.0.set(at);
            at
        }

        /// The latest reading.
        fn last(&self) -> Instant {
            self.0.get()
        }
    }

    /// [`wait_for_move`] to a 120 Hz display, on a [`SteppedClock`].
    fn wait_stepped(
        hub: &WindowTimings,
        limit: Duration,
        open: impl FnMut() -> bool,
    ) -> Result<()> {
        let clock = SteppedClock::new();
        wait_for_move(hub, 120, limit, || clock.read(), open)
    }

    #[test]
    fn a_display_move_run_starts_once_the_link_ticks_at_the_destination() {
        let hub = linked_hub(Duration::from_nanos(16_666_667));
        hub.note_link_tick(Instant::now(), Duration::from_nanos(8_333_333));
        let clock = SteppedClock::new();
        let ticked = clock.last();
        let limit = Duration::from_millis(500);
        wait_for_move(&hub, 120, limit, || clock.read(), || true).expect("moved");
        let held = clock.last() - ticked;
        assert!(held >= MOVE_HOLD, "the period held first: {held:?}");
        assert!(held < limit, "the run started once it held: {held:?}");
    }

    /// The hold restarts with each run of matching readings: a link that
    /// left the destination's period and came back holds it anew.
    #[test]
    fn a_display_move_run_holds_the_period_from_its_latest_return() {
        let hub = linked_hub(Duration::from_nanos(16_666_667));
        hub.note_link_tick(Instant::now(), Duration::from_nanos(8_333_333));
        let clock = SteppedClock::new();
        let started = clock.last();
        let mut polls = 0;
        let mut returned = None;
        wait_for_move(
            &hub,
            120,
            Duration::from_secs(5),
            || clock.read(),
            || {
                polls += 1;
                if polls == 3 {
                    hub.note_link_tick(Instant::now(), Duration::from_nanos(16_666_667));
                }
                if returned.is_none() && clock.last() - started >= MOVE_HOLD * 3 / 2 {
                    hub.note_link_tick(Instant::now(), Duration::from_nanos(8_333_333));
                    returned = Some(clock.last());
                }
                true
            },
        )
        .expect("moved");
        let returned = returned.expect("the link came back to the destination's period");
        assert!(
            clock.last() - returned >= MOVE_HOLD,
            "the hold counted from the link's first visit"
        );
    }

    /// A move that completes as the limit runs out is not failed for it.
    #[test]
    fn a_display_move_run_lets_a_match_at_the_limit_finish_its_hold() {
        let hub = linked_hub(Duration::from_nanos(8_333_333));
        wait_stepped(&hub, Duration::ZERO, || true).expect("moved");
    }

    /// A view link's first tick on a faster display reports that display's
    /// frame time whether or not its re-request takes effect. A link that
    /// kept the old display's range ticks at its old cadence from the next
    /// callback on (60 Hz for the 75 Hz display's range on the 120 Hz
    /// panel), and the run must fail with that rate.
    #[test]
    fn a_display_move_run_fails_when_the_link_falls_back_after_one_tick() {
        let hub = linked_hub(Duration::from_nanos(16_666_667));
        hub.note_link_tick(Instant::now(), Duration::from_nanos(8_333_333));
        let mut polls = 0;
        let error = wait_stepped(&hub, Duration::from_millis(300), || {
            polls += 1;
            if polls == 3 {
                hub.note_link_tick(Instant::now(), Duration::from_nanos(16_666_667));
            }
            true
        })
        .expect_err("the link fell back to its old cadence");
        let text = error.to_string();
        assert!(text.contains("did not reach a 120 Hz display"), "{text}");
        assert!(text.contains("60.0 Hz"), "{text}");
    }

    #[test]
    fn a_display_move_run_fails_when_the_window_stays_on_its_display() {
        let hub = linked_hub(Duration::from_nanos(16_666_667));
        let error = wait_stepped(&hub, Duration::from_millis(20), || true).expect_err("no move");
        let text = error.to_string();
        assert!(text.contains("did not reach a 120 Hz display"), "{text}");
        assert!(text.contains("60.0 Hz"), "{text}");
    }

    /// A move onto another display sets the scheduler's period from the
    /// monitor, so a frame produced before the next tick carries the
    /// destination's period while the link still ticks on the old display.
    #[test]
    fn a_display_move_run_does_not_take_a_produced_frames_period_for_the_links() {
        let old = Duration::from_nanos(16_666_667);
        let hub = linked_hub(old);
        let produced_at = Instant::now();
        hub.note_produced_in_slot(
            &frame_info(1, produced_at, Duration::from_nanos(8_333_333)),
            produced_at,
            false,
        );
        let error = wait_stepped(&hub, Duration::from_millis(20), || true)
            .expect_err("the link still ticks on the old display");
        let text = error.to_string();
        assert!(text.contains("did not reach a 120 Hz display"), "{text}");
        assert!(text.contains("60.0 Hz"), "{text}");
    }

    /// Neither the hub's seed nor a produced frame is a link tick.
    #[test]
    fn a_display_move_run_does_not_start_before_the_link_ticks() {
        let destination = Duration::from_nanos(8_333_333);
        let hub = WindowTimings::new(WindowSessionId::next(), destination, 8);
        let begin = Instant::now();
        hub.note_produced_in_slot(&frame_info(0, begin, destination), begin, false);
        let error =
            wait_stepped(&hub, Duration::from_millis(20), || true).expect_err("no link tick yet");
        let text = error.to_string();
        assert!(text.contains("did not reach a 120 Hz display"), "{text}");
        assert!(text.contains("its link has not ticked"), "{text}");
    }

    #[test]
    fn a_display_move_run_stops_when_the_window_closes() {
        let hub = linked_hub(Duration::from_nanos(16_666_667));
        let error = wait_stepped(&hub, Duration::from_secs(10), || false).expect_err("closed");
        assert!(error.to_string().contains("closed before"), "{error}");
    }

    /// A window `--display` shrinks to fit opens with its content smaller by
    /// what its frame lost, on that display, at the placed position.
    #[test]
    fn a_clamped_window_opens_smaller_by_what_its_frame_lost() {
        let windows = windows_for(&config(T3Script::LiveTicks)).expect("windows");
        let (width, height) = window_size(windows.primary.as_ref());
        let asked = (f64::from(width), f64::from(height) + 28.0);
        let placed = (asked.0, asked.1 - 40.5);
        assert_eq!(shrink(asked, placed), (0, 41), "whole points, rounded up");
        assert_eq!(shrink(asked, asked), (0, 0));
        let place = WindowPlace {
            display: 1,
            position: (156, 33),
            shrink: shrink(asked, placed),
        };
        let options = window_options(
            windows.primary.as_ref(),
            LatencyProfile::default(),
            "clamped",
            Some(place),
        );
        assert_eq!((options.width, options.height), (width, height - 41));
        assert_eq!(options.display, Some(1));
        let unplaced = window_options(
            windows.primary.as_ref(),
            LatencyProfile::default(),
            "free",
            None,
        );
        assert_eq!((unplaced.width, unplaced.height), (width, height));
    }

    #[test]
    fn a_single_window_script_runs_its_scene_alone() {
        let windows = windows_for(&config(T3Script::LiveTicks)).expect("windows");
        assert_eq!(windows.report_scene, SceneId::Rs01);
        assert_eq!(windows.primary.id(), SceneId::Rs01);
        assert!(windows.secondary.is_none());
    }

    #[test]
    fn scripts_on_scenes_the_slim_canary_does_not_build_are_rejected() {
        for script in [
            T3Script::TabCycle,
            T3Script::LiveResize,
            T3Script::TwoWindows,
        ] {
            let Err(error) = windows_for(&config(script)) else {
                panic!("{} runs on an unbuilt scene", script.label());
            };
            assert!(
                error.to_string().contains("not built in the slim canary"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn the_no_windows_variable_stops_t3_before_a_window() {
        assert!(windows_allowed(None).is_ok());
        for value in ["1", ""] {
            let error = windows_allowed(Some(std::ffi::OsStr::new(value)))
                .expect_err("set, even empty, refuses");
            assert!(error.to_string().contains(NO_WINDOWS_ENV), "{error}");
        }
    }

    #[test]
    fn the_headless_probe_finds_the_crosshair_region() {
        let regions = probe_regions(&config(T3Script::Crosshair { hz: 120 })).expect("probe");
        let region = regions.pointer.expect("chart region");
        assert!(
            region.size.width > 400.0 && region.size.height > 300.0,
            "{region:?}"
        );
    }

    #[test]
    fn a_table_script_runs_rs07_alone() {
        let windows = windows_for(&small_table(T3Script::TableWheel)).expect("windows");
        assert_eq!(windows.report_scene, SceneId::Rs07);
        assert_eq!(windows.primary.id(), SceneId::Rs07);
        assert!(windows.secondary.is_none());
    }

    #[test]
    fn the_headless_probe_finds_the_table_region_and_track() {
        let regions = probe_regions(&small_table(T3Script::TableThumbDrag)).expect("probe");
        let table = regions.pointer.expect("the table region");
        let track = regions.drag_track.expect("the scrollbar track");
        assert!(
            table.size.width > 400.0 && table.size.height > 300.0,
            "{table:?}"
        );
        assert!(track.size.height > track.size.width * 2.0, "{track:?}");
        assert!(table.contains_rect(&track), "{track:?} outside {table:?}");
    }

    #[test]
    fn a_table_script_without_its_region_is_refused() {
        let rect = Rect::from_xywh(1_276.0, 119.0, 12.0, 836.0);
        let only = |pointer: bool, track: bool| Regions {
            pointer: pointer.then_some(rect),
            drag_track: track.then_some(rect),
            gesture: None,
        };
        for script in [T3Script::TableWheel, T3Script::TableUpserts] {
            let error = ensure_script_regions(script, only(false, true))
                .expect_err("a fling script needs the table region");
            assert!(error.to_string().contains(&script.label()), "{error}");
            assert!(ensure_script_regions(script, only(true, false)).is_ok());
        }
        let drag = T3Script::TableThumbDrag;
        let error =
            ensure_script_regions(drag, only(true, false)).expect_err("the drag needs the track");
        assert!(error.to_string().contains(&drag.label()), "{error}");
        assert!(ensure_script_regions(drag, only(false, true)).is_ok());
    }

    #[test]
    fn the_region_check_hands_the_probed_regions_to_the_driver() {
        let regions = Regions {
            pointer: Some(Rect::from_xywh(244.0, 119.0, 1_044.0, 836.0)),
            drag_track: Some(Rect::from_xywh(1_276.0, 119.0, 12.0, 836.0)),
            gesture: None,
        };
        for script in [
            T3Script::Crosshair { hz: 120 },
            T3Script::TableWheel,
            T3Script::TableUpserts,
            T3Script::TableThumbDrag,
        ] {
            let checked = ensure_script_regions(script, regions).expect("both regions found");
            assert_eq!(checked.0, regions, "{}", script.label());
        }
    }

    #[test]
    fn table_scripts_inject_at_120_hz() {
        assert_eq!(TABLE_INPUT_INTERVAL, Duration::from_nanos(8_333_333));
        let fling = FlingScript::new(TABLE_INPUT_INTERVAL, FlingDirection::LaterRows);
        assert_eq!(fling.samples(), 240);
        let drag = steps(TABLE_INPUT_INTERVAL, DRAG_STEPS);
        assert!(
            (drag.as_secs_f64() - 5.0).abs() < 0.001,
            "one drag spans 5 s: {drag:?}"
        );
    }

    /// A pointer call a script made.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum PointerCall {
        Moved(f32, f32),
        Button { pressed: bool, x: f32, y: f32 },
    }

    /// A script's input, logged in place of a window's; the script is
    /// stopped once `limit` calls have arrived.
    struct InputLog {
        pointer: Mutex<Vec<PointerCall>>,
        wheel: Mutex<Vec<WheelSequenceEvent>>,
        gestures: Mutex<Vec<&'static str>>,
        other: AtomicU64,
        calls: AtomicU64,
        limit: u64,
        stop: AtomicBool,
    }

    impl InputLog {
        fn stopping_after(limit: u64) -> Self {
            Self {
                pointer: Mutex::new(Vec::new()),
                wheel: Mutex::new(Vec::new()),
                gestures: Mutex::new(Vec::new()),
                other: AtomicU64::new(0),
                calls: AtomicU64::new(0),
                limit,
                stop: AtomicBool::new(false),
            }
        }

        fn call(&self) {
            if self.calls.fetch_add(1, Ordering::AcqRel) + 1 >= self.limit {
                self.stop.store(true, Ordering::Release);
            }
        }
    }

    impl ScriptInput for &InputLog {
        fn send(self, event: WindowEvent) -> Result<(), InjectError> {
            match event {
                WindowEvent::WheelSequence(event) => self.wheel.lock().push(event),
                WindowEvent::PointerGesture(event) => {
                    self.gestures.lock().push(gesture_kind(&event));
                }
                _ => {
                    self.other.fetch_add(1, Ordering::Relaxed);
                }
            }
            self.call();
            Ok(())
        }

        fn mouse_moved(self, x: f32, y: f32) -> Result<(), InjectError> {
            self.pointer.lock().push(PointerCall::Moved(x, y));
            self.call();
            Ok(())
        }

        fn mouse_button(self, pressed: bool, x: f32, y: f32) -> Result<(), InjectError> {
            self.pointer
                .lock()
                .push(PointerCall::Button { pressed, x, y });
            self.call();
            Ok(())
        }
    }

    /// Runs one fling and two samples of the next: about 2 s of real time.
    #[test]
    fn table_flings_run_back_to_back_one_sequence_id_per_fling() {
        let region = Rect::from_xywh(100.0, 80.0, 600.0, 400.0);
        let script = FlingScript::new(TABLE_INPUT_INTERVAL, FlingDirection::LaterRows);
        let log = InputLog::stopping_after(script.samples() + 2);
        table_flings(&log, Some(region), &log.stop);
        assert_eq!(log.other.load(Ordering::Acquire), 0);
        assert!(log.pointer.lock().is_empty());
        let wheel = log.wheel.lock();
        assert_eq!(wheel.len() as u64, script.samples() + 2);
        let at = region.center();
        for (sample, event) in (0_u64..).zip(wheel.iter()) {
            let (id, phase) = if sample < script.samples() {
                (INJECTED_SEQUENCE_BASE, sample)
            } else {
                (INJECTED_SEQUENCE_BASE + 1, sample - script.samples())
            };
            let expected = script.phase(phase).expect("inside a fling").event(
                WheelSequenceId(id),
                at.x,
                at.y,
                event.timestamp(),
            );
            // A wheel-sequence event has no `PartialEq`; equal Debug forms
            // are the same event.
            assert_eq!(
                format!("{event:?}"),
                format!("{expected:?}"),
                "sample {sample}"
            );
        }
    }

    /// Runs one whole drag and the first move of the next: about 5 s of
    /// real time.
    #[test]
    fn the_thumb_drag_runs_down_then_up_and_releases_on_stop() {
        let track = Rect::from_xywh(780.0, 120.0, 12.0, 600.0);
        // Press, every move down, release; then press and one move up.
        let log = InputLog::stopping_after(DRAG_STEPS + 4);
        thumb_drags(&log, Some(track), &log.stop);
        let at = |step: u64| thumb_drag_point(track, step);
        let button = |pressed: bool, step: u64| {
            let (x, y) = at(step);
            PointerCall::Button { pressed, x, y }
        };
        let mut expected = vec![button(true, 0)];
        expected.extend((1..=DRAG_STEPS).map(|step| {
            let (x, y) = at(step);
            PointerCall::Moved(x, y)
        }));
        let (x, y) = at(DRAG_STEPS - 1);
        expected.extend([
            button(false, DRAG_STEPS),
            button(true, DRAG_STEPS),
            PointerCall::Moved(x, y),
            button(false, DRAG_STEPS - 1),
        ]);
        assert_eq!(*log.pointer.lock(), expected);
        assert!(log.wheel.lock().is_empty());
        assert_eq!(log.other.load(Ordering::Acquire), 0);
    }

    fn gesture_kind(event: &PointerGestureEvent) -> &'static str {
        match event {
            PointerGestureEvent::PanZoomStart { .. } => "start",
            PointerGestureEvent::PanZoomUpdate { .. } => "update",
            PointerGestureEvent::PanZoomEnd { .. } => "end",
            PointerGestureEvent::PanZoomCancel { .. } => "cancel",
            _ => "other",
        }
    }

    #[test]
    fn the_headless_probe_finds_the_b2_to_b4_targets() {
        let b2 = probe_regions(&config(T3Script::ChartGestures)).expect("b2 probe");
        let grid = b2.pointer.expect("the six charts");
        let chart = b2.gesture.expect("the gesture target");
        assert!(grid.contains_rect(&chart), "{chart:?} outside {grid:?}");
        let b3 = probe_regions(&config(T3Script::ReplayGroup)).expect("b3 probe");
        assert!(b3.pointer.is_some(), "the four charts");
        let b4 = probe_regions(&config(T3Script::ScrubSeek { hz: 120 })).expect("b4 probe");
        let track = b4.drag_track.expect("the scrub track");
        assert!(
            track.size.width > 1_000.0 && track.size.height < 100.0,
            "{track:?}"
        );
    }

    #[test]
    fn b2_to_b4_scripts_without_their_targets_are_refused() {
        let rect = Rect::from_xywh(8.0, 900.0, 1_496.0, 48.0);
        let all = Regions {
            pointer: Some(rect),
            drag_track: Some(rect),
            gesture: Some(rect),
        };
        for script in [
            T3Script::ChartCrosshair { hz: 120 },
            T3Script::ChartCrosshair { hz: 1000 },
            T3Script::ChartGestures,
            T3Script::ReplayGroup,
            T3Script::ScrubSeek { hz: 120 },
            T3Script::ScrubSeek { hz: 1000 },
        ] {
            let error = ensure_script_regions(script, Regions::default())
                .expect_err("every B2-B4 script needs its target");
            assert!(error.to_string().contains(&script.label()), "{error}");
            assert_eq!(ensure_script_regions(script, all).expect("found").0, all);
        }
    }

    /// Two seconds of real time at 1000 Hz.
    #[test]
    fn the_grid_sweep_driver_reaches_the_second_row() {
        let region = Rect::from_xywh(0.0, 100.0, 1_000.0, 800.0);
        let log = InputLog::stopping_after(2_001);
        grid_sweep(&log, Some(region), 2, 1_000, &log.stop);
        let sweep = GridSweep {
            region,
            rows: 2,
            hz: 1_000,
        };
        let expected: Vec<PointerCall> = (0..2_001)
            .map(|step| {
                let (x, y) = sweep.position(step);
                PointerCall::Moved(x, y)
            })
            .collect();
        assert_eq!(*log.pointer.lock(), expected);
        assert_eq!(sweep.position(2_000).1, 700.0, "the second row's middle");
    }

    #[test]
    fn the_gesture_driver_ends_the_gesture_it_was_stopped_in() {
        let chart = Rect::from_xywh(0.0, 40.0, 500.0, 300.0);
        let log = InputLog::stopping_after(3);
        chart_gestures(&log, Some(chart), &log.stop);
        assert_eq!(*log.gestures.lock(), ["start", "update", "update", "end"]);
        assert!(log.pointer.lock().is_empty());
    }

    /// One 1 s drag, the settle, and the press of the next: about 2.5 s.
    #[test]
    fn scrub_drags_commit_each_drag_and_release_on_stop() {
        let track = Rect::from_xywh(0.0, 900.0, 1_512.0, 48.0);
        let log = InputLog::stopping_after(122);
        scrub_drags(&log, Some(track), 120, &log.stop);
        let at = |step: u64, total: u64| track_point(track, step, total);
        let button = |pressed: bool, (x, y): (f32, f32)| PointerCall::Button { pressed, x, y };
        let mut expected = vec![button(true, at(0, 120))];
        expected.extend((1..120).map(|step| {
            let (x, y) = at(step, 120);
            PointerCall::Moved(x, y)
        }));
        expected.push(button(false, at(119, 120)));
        // The 5 s drag presses after `SEEK_SETTLE`; the stop releases it there.
        expected.extend([button(true, at(0, 600)), button(false, at(0, 600))]);
        assert_eq!(*log.pointer.lock(), expected);
        assert!(log.gestures.lock().is_empty());
    }

    #[test]
    fn an_rs07_run_reports_its_feed_but_not_the_drag_counts() {
        let config = small_table(T3Script::TableUpserts);
        let windows = windows_for(&config).expect("windows");
        let feed = windows.primary.live_stimuli().pop().expect("RS-07's feed");
        // 20 upserts/s: two by 100 ms.
        feed.step(Duration::from_millis(100));
        let report = report_of(
            &config,
            &windows,
            outcome(0..=u64::MAX),
            &PresentSubmissionMetrics::default(),
        )
        .expect("a valid report");
        let Metric::Measured(table) = &report.readings.table else {
            panic!("RS-07's T3 report carries its table readings");
        };
        assert_eq!((table.upserts, table.upserts_failed), (2, 0));
        let caller = table.upsert_caller_ns.measured().expect("caller times");
        assert_eq!(caller.samples, 2);
        // T3 drives no harness, so the drag's grid counts are not read.
        let unread = Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement);
        assert_eq!(table.drag_cells_built, unread);
        assert_eq!(table.drag_realized_cells, unread);
    }

    /// A scene whose readings carry a workload, as a B scene's do in T3, and
    /// an element count, which only a harness reads.
    struct WorkloadScene {
        config: SceneConfig,
        workload: WorkloadReadings,
    }

    impl kui_perf_harness::Scene for WorkloadScene {
        fn name(&self) -> &'static str {
            "workload_scene"
        }

        fn root_blueprint(&self) -> Box<dyn kui::component::AnyView> {
            Box::new(kui::Empty)
        }
    }

    impl CanaryScene for WorkloadScene {
        fn id(&self) -> SceneId {
            SceneId::Rs01
        }

        fn config(&self) -> &SceneConfig {
            &self.config
        }

        fn frames(&self) -> u64 {
            1
        }

        fn frame_class(&self, _frame: u64) -> FramePopulation {
            FramePopulation::LiveTick
        }

        fn readings(&self) -> ReplicaReadings {
            let mut readings = ReplicaReadings::not_captured(NotCapturedReason::NoFramesRecorded);
            readings.element_count = Metric::Measured(7);
            readings.workload = Metric::Measured(self.workload.clone());
            readings
        }

        fn t3_scripts(&self) -> &'static [T3Script] {
            &[T3Script::LiveTicks]
        }
    }

    #[test]
    fn a_b_scene_run_reports_its_workload_totals() {
        let config = config(T3Script::LiveTicks);
        let counters = Arc::new(WorkloadCounters::default());
        bump(&counters.model_clones, 12);
        bump(&counters.prints_published, 40);
        // No harness hook runs in T3, so the probe has totals only.
        let workload = WorkloadProbe::new(6, counters, 0).readings();
        let windows = Windows {
            report_scene: SceneId::Rs01,
            primary: Arc::new(WorkloadScene {
                config: SceneConfig::t3(config.script, config.weights.clone()),
                workload: workload.clone(),
            }),
            secondary: None,
        };
        let report = report_of(
            &config,
            &windows,
            outcome(0..=u64::MAX),
            &PresentSubmissionMetrics::default(),
        )
        .expect("a valid report");
        assert_eq!(report.readings.workload, Metric::Measured(workload));
        assert_eq!(
            report.readings.element_count,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
            "the harness readings stay T1's"
        );
    }

    #[test]
    fn rates_are_per_second_in_thousandths() {
        assert_eq!(per_second_milli(97, Duration::from_secs(1)), 97_000);
        assert_eq!(per_second_milli(0, Duration::from_secs(10)), 0);
    }

    const HOUR: Duration = Duration::from_hours(1);

    #[test]
    fn a_window_closing_mid_interval_ends_the_measurement_at_once() {
        let mut checks = 0;
        let mut polls = 0;
        let end = run_interval(
            Instant::now(),
            HOUR,
            || {
                checks += 1;
                checks < 3
            },
            || {
                polls += 1;
                // Fail fast instead of measuring the absent window for an hour.
                ensure!(polls < 100, "still measuring after the window closed");
                Ok(false)
            },
        )
        .expect("interval");
        let IntervalEnd::Closed { after } = end else {
            panic!("an hour-long interval ended with {end:?} after its window closed");
        };
        assert!(after < Duration::from_secs(1), "{after:?}");
        assert_eq!(polls, 2, "nothing is read once the window is gone");
    }

    #[test]
    fn a_closed_window_is_not_read_as_occlusion() {
        let end = run_interval(Instant::now(), HOUR, || false, || Ok(true)).expect("interval");
        assert!(matches!(end, IntervalEnd::Closed { .. }), "{end:?}");
    }

    #[test]
    fn the_interval_ends_on_occlusion_or_after_its_duration() {
        let occluded = run_interval(Instant::now(), HOUR, || true, || Ok(true)).expect("interval");
        assert_eq!(occluded, IntervalEnd::Occluded);
        let short = Duration::from_millis(5);
        let elapsed = run_interval(Instant::now(), short, || true, || Ok(false)).expect("interval");
        assert_eq!(elapsed, IntervalEnd::Elapsed);
    }

    #[test]
    fn a_sampler_failure_ends_the_interval_with_its_error() {
        let error = run_interval(
            Instant::now(),
            HOUR,
            || true,
            || bail!("counters went back"),
        )
        .expect_err("sampler failure");
        assert_eq!(error.to_string(), "counters went back");
    }

    #[test]
    fn a_window_with_no_registered_injector_or_a_finished_app_is_not_open() {
        let never_opened = WindowSessionId::next();
        assert!(!windows_open(&AtomicBool::new(false), never_opened, None));
        assert!(!windows_open(&AtomicBool::new(true), never_opened, None));
    }

    #[test]
    fn a_run_cut_short_by_a_closed_window_is_refused() {
        let closed = IntervalEnd::Closed {
            after: Duration::from_millis(1_200),
        };
        let error = check_interval(closed, HOUR).expect_err("closed early");
        assert_eq!(
            error.to_string(),
            "the window closed after 1200 ms of the 3600000 ms interval; \
             T3 needs the whole interval"
        );
        assert!(check_interval(IntervalEnd::Occluded, HOUR).is_err());
        check_interval(IntervalEnd::Elapsed, HOUR).expect("a whole interval");
    }

    fn metrics(present_submissions: u64) -> FrameMetrics {
        FrameMetrics {
            present_submission_count: present_submissions,
            ..FrameMetrics::default()
        }
    }

    #[test]
    fn the_sampler_attributes_single_submissions_and_counts_bursts_as_missed() {
        let now = Instant::now();
        let mut sampler = MetricsSampler::starting_at(metrics(5));
        sampler.observe(metrics(5), now).expect("unchanged");
        sampler.observe(metrics(6), now).expect("one submission");
        sampler.observe(metrics(9), now).expect("a burst");
        assert_eq!(sampler.samples.len(), 1);
        assert_eq!(sampler.missed, 2);
    }

    #[test]
    fn present_counters_that_move_backwards_or_saturate_fail_the_sampler() {
        let mut sampler = MetricsSampler::starting_at(metrics(5));
        let error = sampler
            .observe(metrics(4), Instant::now())
            .expect_err("backwards");
        assert!(error.to_string().contains("moved backwards"), "{error:#}");
        let saturated = FrameMetrics {
            present_submission_saturated: true,
            ..metrics(6)
        };
        assert!(sampler.observe(saturated, Instant::now()).is_err());
    }

    #[test]
    fn closing_a_window_that_is_already_gone_succeeds_and_other_failures_surface() {
        let session = WindowSessionId::next();
        for gone in [
            WindowError::MissingSession(session),
            WindowError::ClosedSession(session),
            WindowError::CommandChannelClosed,
            WindowError::ResponseDropped,
        ] {
            assert!(close_attempt(Err(gone)).expect("already gone"));
        }
        assert!(close_attempt(Ok(())).expect("closed"));
        assert!(!close_attempt(Err(WindowError::CommandQueueFull)).expect("retry"));
        let refused = WindowError::PayloadSerialization("refused".to_owned());
        assert!(close_attempt(Err(refused)).is_err());
    }

    #[test]
    fn a_failed_close_fails_the_driver_and_keeps_any_measurement_error() {
        assert_eq!(after_close(Ok(1), Ok(())).expect("closed"), 1);
        let close_only = after_close(Ok(1), Err(anyhow!("close refused"))).expect_err("close");
        assert_eq!(close_only.to_string(), "close refused");
        let both = after_close::<u32>(
            Err(anyhow!("measure failed")),
            Err(anyhow!("close refused")),
        )
        .expect_err("both");
        let text = format!("{both:#}");
        assert!(
            text.contains("measure failed") && text.contains("close refused"),
            "{text}"
        );
    }

    /// A primary window's section: one presented frame, with its
    /// drawable's exact time, as a valid windowed run needs.
    fn empty_section() -> FrameTimingsSection {
        use kui_frame::timings::{DrawableReading, FrameOutcome, FrameStage, FrameTimings};

        let hub = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_millis(1),
            8,
        ));
        let now = Instant::now();
        let reader = WindowTimingsReader::start(Arc::clone(&hub), now);
        let mut record = FrameTimings::new(1);
        record.set_stamp(FrameStage::PresentCalled, now);
        record.set_presented_lower_bound();
        record.outcome = FrameOutcome::Submitted;
        hub.commit_frame(record);
        hub.ring()
            .amend_presented(1, DrawableReading::Presented(stamp_ns(now)));
        reader.finish(now)
    }

    /// [`build_report`]'s report, for a run with no display listed.
    fn report_of(
        config: &T3Config,
        windows: &Windows,
        outcome: DriverOutcome,
        present_final: &PresentSubmissionMetrics,
    ) -> Result<CanaryRunReport> {
        build_report(
            config,
            windows,
            outcome,
            present_final,
            PlacedWindows::default(),
        )
        .map(|run| run.report)
    }

    fn outcome(interval_ns: RangeInclusive<u64>) -> DriverOutcome {
        DriverOutcome {
            end: IntervalEnd::Elapsed,
            samples: Vec::new(),
            missed_submissions: 0,
            present_baseline: PresentSubmissionMetrics::default(),
            primary: empty_section(),
            secondary: None,
            presented_ns: Vec::new(),
            duration: Duration::from_secs(1),
            interval_ns,
            loaded_threads: 0,
            display_depth: None,
            presented_readings: PresentedReadingCounts::default(),
            link_lateness: kui_frame::LinkLateness::default(),
            records: Vec::new(),
            presented_timed_wakes: 0,
            display_depth_changes: 0,
            present_mode: None,
            link_period: None,
            displays: [None, None],
            window_sizes: vec![Some([1200, 800])],
            record_capacity: RecordCapacity {
                reserved_for_hz: 120,
                primary: [1_024, 1_024],
                secondary: None,
            },
            latch_joins: LatchJoins::between(JoinTotals::default(), None, JoinTotals::default()),
            startup: StartupSection::new(None, None, &[], false),
            latch_reserve: ReserveSection::default(),
        }
    }

    fn pause() -> u64 {
        thread::sleep(Duration::from_millis(2));
        let stamp = stamp_ns(Instant::now());
        thread::sleep(Duration::from_millis(2));
        stamp
    }

    #[test]
    fn a_run_without_samples_reports_no_app_section_and_only_its_own_publishes() {
        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let feed = windows.primary.live_stimuli().pop().expect("RS-01's feed");
        // 50 ticks/s: 5 publishes before, 5 inside and 5 (plus a mock) after.
        feed.step(Duration::from_millis(100));
        let started = pause();
        feed.step(Duration::from_millis(200));
        let ended = pause();
        feed.step(Duration::from_millis(300));
        let report = report_of(
            &config,
            &windows,
            outcome(started..=ended),
            &PresentSubmissionMetrics::default(),
        )
        .expect("a valid report");
        assert!(
            matches!(
                report.app,
                Metric::NotCaptured(NotCapturedReason::NoPresentedFrames)
            ),
            "{:?}",
            report.app
        );
        let Metric::Measured(extras) = &report.windowed else {
            panic!("a T3 report carries its windowed extras");
        };
        assert_eq!(extras.feed_publishes, 5);
        // The section's one presented frame, over one second.
        assert_eq!(extras.presented_per_s_milli, 1_000);
    }

    /// static_idle presents nothing in a window; the
    /// run still writes its report, with no frame held to the exact-time
    /// rule. A streak whose layer reported no times still fails.
    #[test]
    fn a_run_that_presented_nothing_still_writes_a_report() {
        use kui_frame::timings::{FrameOutcome, FrameTimings, PresentedSource};

        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let hub = Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_millis(1),
            8,
        ));
        let now = Instant::now();
        let silent = WindowTimingsReader::start(Arc::clone(&hub), now).finish(now);
        assert_eq!(silent.outcomes.submitted, 0);
        let mut idle = outcome(0..=1);
        idle.primary = silent;
        let report = report_of(
            &config,
            &windows,
            idle,
            &PresentSubmissionMetrics::default(),
        )
        .expect("a run that presented nothing is still a run");
        let Metric::Measured(extras) = &report.windowed else {
            panic!("a T3 report carries its windowed extras");
        };
        assert_eq!(extras.presented_coverage.presented, 0);
        assert_eq!(extras.off_grid.exact_frames, 0);
        let mut broken = outcome(0..=1);
        broken.records = (1..=20)
            .map(|slot| {
                let mut record = FrameTimings::new(slot);
                record.slot_index = slot;
                record.outcome = FrameOutcome::Submitted;
                record.presented_source = PresentedSource::PresentCallLowerBound;
                record
            })
            .collect();
        let error = report_of(
            &config,
            &windows,
            broken,
            &PresentSubmissionMetrics::default(),
        )
        .expect_err("a streak with no exact times");
        assert!(error.to_string().contains("in a streak"), "{error:#}");
    }

    /// The window's join totals, its show and visible stamps and its first
    /// presented record reach the report's latch and startup sections.
    #[test]
    fn a_run_reports_its_latch_and_its_first_frame() {
        use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings};

        let hub = WindowTimings::new(WindowSessionId::next(), Duration::from_millis(8), 4);
        let shown = Instant::now();
        hub.note_shown(shown);
        hub.note_visible(shown + Duration::from_millis(20));
        let mut first = FrameTimings::new(1);
        first.outcome = FrameOutcome::Submitted;
        first.set_stamp(FrameStage::PresentCalled, shown + Duration::from_millis(25));
        hub.ring().commit(first);
        hub.set_latch_join_losses(1, 7);
        let startup = read_startup(&hub);
        assert_eq!(startup.first_frame.map(|frame| frame.frame_id), Some(1));
        assert_eq!(startup.shown_to_visible_ns, Some(20_000_000));
        assert_eq!(startup.visible_to_first_present_call_ns, Some(5_000_000));
        let start = join_totals(&hub);
        assert_eq!((start.lapped, start.abandoned), (1, 7));
        // Five more records wrap the ring of four: its oldest is not the
        // window's first frame any more.
        for frame_id in 2..=6 {
            hub.ring().commit(FrameTimings::new(frame_id));
        }
        let wrapped = read_startup(&hub);
        assert!(wrapped.ring_wrapped);
        assert_eq!(wrapped.first_frame, None);

        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let mut run = outcome(0..=u64::MAX);
        let at_start = CountsAtStart::read(&hub);
        let mut steady = None;
        hub.set_latch_join_losses(1, 8);
        note_steady(&mut steady, Duration::from_millis(999), &hub);
        assert_eq!(steady, None, "before the steady state");
        hub.set_latch_join_losses(1, 9);
        note_steady(&mut steady, LATCH_STEADY_AFTER, &hub);
        hub.set_latch_join_losses(1, 10);
        note_steady(&mut steady, Duration::from_secs(2), &hub);
        assert_eq!(steady.map(|totals| totals.abandoned), Some(9), "read once");
        run.latch_joins = at_start.over_interval(&hub, steady).latch_joins;
        assert_eq!(
            steady_from_ns(&(5..=10), run.latch_joins),
            Some(5 + 1_000_000_000)
        );
        run.startup = startup;
        let mut joined = FrameTimings::new(9);
        joined.render_cost_ns = Some(1_000_000);
        run.records = vec![joined];
        let report = report_of(&config, &windows, run, &PresentSubmissionMetrics::default())
            .expect("report");
        let Metric::Measured(extras) = &report.windowed else {
            panic!("a T3 report carries its windowed extras");
        };
        assert_eq!(
            (
                extras.latch.joins.lapped,
                extras.latch.joins.abandoned,
                extras.latch.joins.abandoned_at_steady
            ),
            (0, 3, Some(1))
        );
        assert!(extras.latch.terms.render_cost_ns.is_measured());
        assert_eq!(extras.startup, startup);
        let json = serde_json::to_string(&report).expect("serialize");
        assert_eq!(
            crate::report::parse_canary_report(&json).expect("parses back"),
            report
        );
    }

    #[test]
    fn a_run_reports_its_display_depth_and_unjoined_readings() {
        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let mut run = outcome(0..=u64::MAX);
        run.display_depth = Some(2);
        run.presented_readings = presented_since(
            PresentedCounters {
                discarded: 5,
                unmatched: 1,
                amend_missed: 0,
                dropped: 0,
                given_up: 4,
            },
            PresentedCounters {
                discarded: 9,
                unmatched: 3,
                amend_missed: 1,
                dropped: 1,
                given_up: 4,
            },
        );
        let report = report_of(&config, &windows, run, &PresentSubmissionMetrics::default())
            .expect("a valid report");
        let Metric::Measured(extras) = &report.windowed else {
            panic!("a T3 report carries its windowed extras");
        };
        assert_eq!(extras.display_depth, Metric::Measured(2));
        assert_eq!(
            extras.presented_readings,
            PresentedReadingCounts {
                discarded: 4,
                unmatched: 2,
                amend_missed: 1,
                dropped: 1,
                given_up: 0,
            },
            "the interval's share of the window's counters"
        );
        let mut unread = outcome(0..=u64::MAX);
        unread.display_depth = None;
        let report = report_of(
            &config,
            &windows,
            unread,
            &PresentSubmissionMetrics::default(),
        )
        .expect("a valid report");
        let Metric::Measured(extras) = &report.windowed else {
            panic!("a T3 report carries its windowed extras");
        };
        assert_eq!(
            extras.display_depth,
            Metric::NotCaptured(NotCapturedReason::TooFewDrawableReadings),
            "one exact frame is too few for a depth"
        );
    }

    /// A missing depth names its cause: no reading at all is not a driver
    /// without readings.
    #[test]
    fn a_run_reports_its_link_lateness_over_the_interval() {
        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let period = Duration::from_nanos(8_333_333);
        let v0 = std::time::Instant::now();
        let tick = |k: u32| kui_frame::LinkTick {
            timestamp: v0 + period * k,
            target: v0 + period * (k + 1),
            period,
            native_period: period,
        };
        let mut tracker = kui_frame::LinkLatenessTracker::default();
        tracker.set_tick_arrival(kui_frame::TickArrival::Late);
        // Before the interval: a 40 ms busy stall.
        tracker.on_tick(
            &tick(0),
            1,
            kui_frame::TickTaken::Busy,
            v0 + Duration::from_millis(40),
        );
        let before = *tracker.summary();
        // The interval: 99 parked ticks 120 µs late, refresh 100 never
        // delivered, a 300 µs late deadline and a 20 ms stall.
        for k in 1..100 {
            tracker.on_tick(
                &tick(k),
                u64::from(k) + 1,
                kui_frame::TickTaken::Parked,
                v0 + period * k + Duration::from_micros(120),
            );
        }
        tracker.on_tick(
            &tick(101),
            101,
            kui_frame::TickTaken::Busy,
            v0 + period * 101 + Duration::from_millis(20),
        );
        tracker.on_deadline(v0, v0 + Duration::from_micros(300));
        tracker.on_frame_start(
            kui_frame::FrameStart::Latch,
            v0,
            v0 + Duration::from_micros(300),
        );
        let mut run = outcome(0..=u64::MAX);
        run.link_lateness = tracker.summary().since(&before);
        let report = build_report(
            &config,
            &windows,
            run,
            &PresentSubmissionMetrics::default(),
            PlacedWindows::default(),
        )
        .expect("a valid report")
        .report;
        let Metric::Measured(extras) = &report.windowed else {
            panic!("a T3 report carries its windowed extras");
        };
        let none = || LatenessSummarySection {
            samples: 0,
            p50_us: Metric::NotCaptured(NotCapturedReason::NoFramesRecorded),
            p99_us: Metric::NotCaptured(NotCapturedReason::NoFramesRecorded),
            max_us: Metric::NotCaptured(NotCapturedReason::NoFramesRecorded),
        };
        let summary = |samples, p50, p99, max| LatenessSummarySection {
            samples,
            p50_us: Metric::Measured(p50),
            p99_us: Metric::Measured(p99),
            max_us: Metric::Measured(max),
        };
        assert_eq!(
            extras.link_lateness,
            LinkLatenessSection {
                tick_arrival: LinkTickArrival::Late,
                frame_start: FrameStartSection {
                    latch: summary(1, 300, 300, 300),
                    tick: none(),
                    backup: none(),
                },
                timed: summary(1, 300, 300, 300),
                tick: summary(99, 120, 120, 120),
                // The interval's stall overflowed the histogram, so its
                // max is bounded by the window's largest, the 40 ms stall
                // before the interval.
                busy: summary(1, 40_000, 40_000, 40_000),
                coalesced: 0,
                undelivered: 1,
                landed_while_busy: 0,
            },
            "the interval's samples only"
        );
        let quiet = link_lateness_section(&kui_frame::LinkLateness::default());
        assert_eq!(quiet.tick.samples, 0);
        assert_eq!(
            quiet.tick.p99_us,
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_missing_display_depth_says_whether_any_reading_came() {
        assert_eq!(display_depth_metric(Some(2), 40), Metric::Measured(2));
        assert_eq!(
            display_depth_metric(None, 0),
            Metric::NotCaptured(NotCapturedReason::NoDrawableReadings)
        );
        assert_eq!(
            display_depth_metric(None, 3),
            Metric::NotCaptured(NotCapturedReason::TooFewDrawableReadings)
        );
    }

    #[test]
    fn a_run_cut_short_builds_no_report() {
        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let mut cut = outcome(0..=u64::MAX);
        cut.end = IntervalEnd::Closed {
            after: Duration::from_millis(300),
        };
        let error = report_of(&config, &windows, cut, &PresentSubmissionMetrics::default())
            .expect_err("closed early");
        assert!(
            error.to_string().contains("closed after 300 ms"),
            "{error:#}"
        );
    }

    #[test]
    fn samples_in_one_present_submission_epoch_make_the_app_section() {
        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let collector = kui::metrics::MetricsCollector::new();
        let mut run = outcome(0..=u64::MAX);
        run.present_baseline = collector.collect_present_submission_metrics();
        collector.record_frame_publication(1, false);
        collector.record_present_submission(
            Some(Duration::from_millis(12)),
            Some(Duration::from_millis(5)),
        );
        run.samples.push(FrameSample::from_metrics(
            0,
            Duration::from_millis(8),
            &collector.collect(),
        ));
        run.missed_submissions = 2;
        let report = report_of(
            &config,
            &windows,
            run,
            &collector.collect_present_submission_metrics(),
        )
        .expect("a valid report");
        let Metric::Measured(app) = &report.app else {
            panic!("samples make an app section: {:?}", report.app);
        };
        let delivery = app.delivery.measured().expect("windowed delivery");
        assert_eq!(delivery.present_submission_count, 1);
        assert_eq!(delivery.sampler_missed_submission_count, 2);
    }

    #[test]
    fn samples_against_another_present_submission_epoch_fail_the_report() {
        let config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let earlier = kui::metrics::MetricsCollector::new();
        let later = kui::metrics::MetricsCollector::new();
        let mut run = outcome(0..=u64::MAX);
        run.present_baseline = earlier.collect_present_submission_metrics();
        run.samples.push(FrameSample::from_metrics(
            0,
            Duration::from_millis(8),
            &later.collect(),
        ));
        let error = report_of(
            &config,
            &windows,
            run,
            &later.collect_present_submission_metrics(),
        )
        .expect_err("mismatched epochs");
        assert!(error.to_string().contains("epoch"), "{error:#}");
    }

    /// A presented frame answering one input, whose stages are 0.2, 0.8,
    /// 1.5, 0.1, 1.4 and 8 ms.
    fn answered_frame(frame_id: u64) -> FrameTimings {
        use kui_frame::timings::{DrawableReading, FrameOutcome, FrameStage};

        let base = kui_frame::timings::timing_epoch()
            + Duration::from_secs(1)
            + Duration::from_millis(frame_id * 8);
        let at = |micros: u64| stamp_ns(base + Duration::from_micros(micros));
        let mut record = FrameTimings::new(frame_id);
        record.slot_index = frame_id;
        record.outcome = FrameOutcome::Submitted;
        record.input_count = 1;
        record.input_newest_ns = at(0);
        record.input_oldest_ns = at(0);
        record.input_newest_received_ns = at(200);
        record.input_newest_dequeued_ns = at(250);
        record.input_newest_os = kui_frame::timings::OsEventTime::Os;
        record.step_start_ns = at(1_100);
        for (stage, micros) in [
            (FrameStage::ProduceStart, 1_000),
            (FrameStage::Published, 2_500),
            (FrameStage::Dequeued, 2_550),
            (FrameStage::TakeLatest, 2_600),
            (FrameStage::Acquired, 3_000),
            (FrameStage::PresentCalled, 4_000),
        ] {
            record.stamps_ns[stage.index()] = at(micros);
        }
        record.set_presented_lower_bound();
        record.apply_drawable_reading(DrawableReading::Presented(at(12_000)));
        record
    }

    fn dell() -> WindowDisplay {
        WindowDisplay {
            id: 2,
            uuid: None,
            info: kui::window::DisplayInfo {
                monitor_name: Some("DELL".to_owned()),
                current_refresh_millihertz: Some(165_000),
                max_refresh_millihertz: Some(165_000),
                min_refresh_interval: None,
                max_refresh_interval: None,
                built_in: false,
            },
        }
    }

    /// A window that reads back another display's refresh rate than the
    /// one declared fails the run; a 59.94 Hz display is a 60 Hz one.
    #[test]
    fn a_run_on_a_display_of_another_refresh_rate_is_refused() {
        let mut config = config(T3Script::LiveTicks);
        let windows = windows_for(&config).expect("windows");
        let on = |config: &T3Config, millihertz: u32| {
            let mut display = dell();
            display.info.current_refresh_millihertz = Some(millihertz);
            let mut run = outcome(0..=1);
            run.displays = [Some(display.clone()), Some(display)];
            report_of(config, &windows, run, &PresentSubmissionMetrics::default())
        };
        config.refresh_hz = 120;
        let error = on(&config, 75_000).expect_err("the 75 Hz display, declared 120");
        assert!(
            error.to_string().contains("not the declared 120 Hz"),
            "{error:#}"
        );
        on(&config, 120_000).expect("the declared rate");
        config.refresh_hz = 60;
        on(&config, 59_940).expect("59.94 Hz is a 60 Hz display");
    }

    #[test]
    fn a_run_reports_its_input_stages_and_the_reader_s_wakes() {
        let mut config = config(T3Script::LiveTicks);
        config.display = Some(DisplayChoice::Id(2));
        config.refresh_hz = 165;
        let windows = windows_for(&config).expect("windows");
        let mut run = outcome(0..=u64::MAX);
        run.records = (1..=4).map(answered_frame).collect();
        run.presented_timed_wakes = 3;
        run.display_depth_changes = 2;
        run.present_mode = Some(wgpu::PresentMode::Immediate);
        run.link_period = Some(Duration::from_nanos(6_060_606));
        run.displays = [Some(dell()), Some(dell())];
        let run = build_report(
            &config,
            &windows,
            run,
            &PresentSubmissionMetrics::default(),
            PlacedWindows {
                positions: vec![[1592, 6]],
                asked_sizes: vec![[1512, 982]],
                opened_sizes: vec![[1200, 800]],
            },
        )
        .expect("a valid report");
        assert!(run.frames.is_none(), "no per-frame log unless asked for");
        let Metric::Measured(extras) = &run.report.windowed else {
            panic!("a T3 report carries its windowed extras");
        };
        assert_eq!(extras.presented_timed_wakes, 3);
        assert_eq!(extras.display_depth_changes, 2);
        assert_eq!(extras.display.requested, Some(DisplayChoice::Id(2)));
        assert_eq!(
            extras.display.at_start.measured().map(|reading| reading.id),
            Some(2)
        );
        assert_eq!(extras.display.window_positions, [[1592, 6]]);
        assert_eq!(
            extras.display.window_sizes,
            [Some([1200, 800])],
            "read back"
        );
        assert_eq!(extras.display.opened_sizes, [[1200, 800]]);
        assert!(
            extras.display.clamped(),
            "opened smaller than the scene asked"
        );
        assert_eq!(
            extras.display.present_mode,
            Metric::Measured(PresentModeName::Immediate)
        );
        let stages = &extras.input_stages;
        assert_eq!((stages.input_frames, stages.complete_frames), (4, 4));
        let total = stages
            .total
            .metric()
            .measured()
            .expect("four complete frames");
        assert_eq!((total.samples, total.p50), (4, 12_000_000));
        let handoff = stages
            .stages_ns
            .handoff
            .measured()
            .expect("four complete frames");
        assert_eq!(handoff.p50, 100_000);
        let json = serde_json::to_string(&run.report).expect("serialize");
        assert_eq!(
            crate::report::parse_canary_report(&json).expect("parse"),
            run.report
        );
    }

    /// The reservation follows the display the window read back, not the
    /// declared rate.
    #[test]
    fn the_record_buffer_reserves_for_the_read_back_refresh() {
        assert_eq!(reserve_hz(Some(&dell()), 120), 165);
        assert_eq!(reserve_hz(None, 120), 120, "nothing read back");
        let mut panel = dell();
        panel.info.current_refresh_millihertz = Some(60_000);
        panel.info.max_refresh_millihertz = Some(120_000);
        assert_eq!(reserve_hz(Some(&panel), 75), 120, "the display's highest");
    }

    #[test]
    fn a_plant_needs_a_crosshair_script() {
        let mut config = config(T3Script::LiveTicks);
        config.plant = Some("app_work=2000".parse().expect("a plant"));
        assert!(ensure_plant_script(&config).is_err());
        config.script = T3Script::Crosshair { hz: 120 };
        ensure_plant_script(&config).expect("a crosshair run takes one");
    }

    #[test]
    fn a_run_that_keeps_its_frames_logs_each_one_in_frame_order() {
        let mut config = config(T3Script::LiveTicks);
        config.keep_frames = true;
        let windows = windows_for(&config).expect("windows");
        let mut run = outcome(5..=9);
        run.records = [3, 1, 2].into_iter().map(answered_frame).collect();
        let run = build_report(
            &config,
            &windows,
            run,
            &PresentSubmissionMetrics::default(),
            PlacedWindows::default(),
        )
        .expect("a valid report");
        let log = run.frames.expect("kept");
        assert_eq!(log.interval_ns, [5, 9]);
        let ids: Vec<u64> = log.frames.iter().map(|frame| frame.frame_id).collect();
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(log.frames[1].slot_gap, Some(1));
    }

    /// The driver's record buffer holds two records a refresh plus a ring.
    #[test]
    fn the_record_buffer_covers_two_records_a_refresh() {
        assert_eq!(expected_records(Duration::from_secs(10), 120, 1024), 3_424);
        assert_eq!(
            expected_records(Duration::from_millis(1_500), 165, 1024),
            495 + 1024
        );
        assert_eq!(expected_records(Duration::ZERO, 0, 8), 8);
    }
}
