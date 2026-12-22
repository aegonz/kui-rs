//! The demo window on kui-host (macOS): winit's main thread, and kui-host's
//! window loop driving the demo's UI core on the window's frame thread.
//!
//! - **Main thread** (winit): makes the window on `--display`, its surface
//!   (kui-host's [`WindowSurface`], on kui-host's Metal layer, which taps
//!   each drawable's presented time), its event channel and its vsync
//!   source on the process's link thread; stamps each pointer move with
//!   kui-host's event clock and sends it down the channel; forwards the
//!   window's occlusion, size and full-screen state (the loop keeps the
//!   display's drawables in full screen, and drops them after a rest only
//!   in a window); stamps the window's show and its first
//!   not-occluded report. It ends the run `--seconds` after the show: the
//!   core builds nothing from then on, and `SETTLE` later the frame
//!   thread is asked to stop.
//! - **Frame thread** (kui-host's [`WindowLoop`], user-interactive QoS):
//!   the frame scheduler decides whether a frame is wanted (a pointer move,
//!   a bar tick, a visibility or size change) and when the link runs, and
//!   the loop's pacer, following the window's display, decides
//!   when each frame starts, which refresh it targets and when its present
//!   call goes. For each frame the demo's core (`FirstLight`) takes the
//!   newest pointer position and the bars, draws through `WindowRenderer`
//!   into the retained target, and copies the target onto the drawable the
//!   loop acquired, which the loop then submits, holds to the pacer's call
//!   and presents. The loop joins each drawable's presented reading back to
//!   its frame, feeds it to the pacer, and hands the core the frame's id,
//!   time and the pacer's reading. When the loop ends, the core writes the
//!   run's files, with the pacer's counts and the frame thread's CPU.
//!
//! **What the loop costs** (it is a measuring tool, so none of this is
//! hidden), repeated as `loop_costs` in the summary file:
//! - per frame, on the frame thread: the pacer's decide and its reading;
//!   the start's wait (a deadline on the link thread: a stretch-aware park,
//!   then up to 0.2 ms of spin there) and the present call's hold (the frame
//!   thread's `mach_wait_until`, then up to 0.25 ms of spin); one read of
//!   the thread's CPU time; the scheduler's demand check; two submits (the
//!   scene's draw, because `WindowRenderer` submits its own command buffer,
//!   then the copy onto the drawable), each taking the device's maintain
//!   lock, the copy's waits counted in relaxed atomics of the demo's own
//!   (one load and store a submit while nothing waits); the full-drawable
//!   copy on the GPU; kui-host's GPU end after each submit (the frame's own
//!   command buffers, or with `--gpu-end sentinel` a sentinel) and a
//!   compare of its four dropped-end counts; the loop's clock reads and its
//!   cost join; the
//!   counting allocator's thread-local count on every allocation and two
//!   reads of it; one push into a pre-reserved record vector. The whole
//!   scene is redrawn every frame: the renderer has no partial path yet.
//! - per wake: one take of the wake slot's bits; one drain of the presented
//!   ring, which samples the host clock again once a second, and a join of
//!   each reading to its frame.
//! - per link start or stop: a command to the link thread, which wakes it;
//!   the summary counts the starts.
//! - per pointer move, on the main thread: kui-host's event-clock stamp (a
//!   clock read and the current event's type and time), one channel send
//!   (a lock) and one wake of the frame thread. Per tick, on the link's run
//!   loop: the wake slot's store, and a wake only while the loop runs its
//!   link for the scheduler's slots: the paced loop's ticks wake nothing,
//!   and the summary counts the frame thread's wakes.
//! - twice per run, on no frame's path: a census of the process's threads
//!   and their CPU times ([`super::threads`]), on the frame thread right
//!   after the first frame's present call and on the main thread at the
//!   run's end; the summary's per-thread CPU table is their difference.
//!
//! **Placement**: the window is moved onto `--display`'s visible
//! frame before it shows, and the run is refused (exit 1, `refused` in both
//! files) unless, at the run's end, the window server has the window inside
//! that display and the display link the window's view runs on ticks within
//! 5 % of that display's refresh ([`super::placement`]). The reads happen
//! after the run: none on the frame path.
//!
//! **The load window** (`--load-display`): a second window on another
//! display, shown `LOAD_LEAD` before the measured one (so it is drawing
//! when the measured run starts), runs the same scene
//! with a bar change on every refresh on its own frame thread, through the
//! same device (so the same maintain lock) and the same link thread. It
//! ends when the measured run ends, is placed and checked the same way, and
//! writes its own files (`<name>-load-*`). Each window's files carry
//! `device_lock`: its waits for the device's maintain lock from its first
//! frame, the renderer's submits and polls and the drawable copy's submit,
//! and its surface configures' over its whole life. A configure runs under
//! the lock (it waits for the work already submitted; wgpu-core 30 failed
//! it if another thread submitted meanwhile), so the other window's
//! submits wait out its GPU drain. The windows also share the Metal queue, the GPU,
//! the link thread and the window server, which `device_lock` does not see.
//! Both windows, their surfaces and loops are made before either draws, so
//! the measured window's opening configures fall before the load's first
//! frame. With a
//! load, the measured window's startup stamps include the load's opening,
//! and its spans to its show (`created_to_shown`, `surface_ready_to_shown`)
//! include the lead. A window that ends before its run's end, a close
//! during the lead or a failed open aborts the run: no window writes files,
//! and it exits 1.
// The NSView cast that turns the open animation off, the NSScreen cast that
// places the window, the window-server reads and the hal-layer read-back,
// each with its safety argument.
#![allow(unsafe_code)]

use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kui_frame::link_thread::{LinkControl, LinkHandle, LinkThread};
use kui_frame::timings::{FrameStage, FrameTimings, stamp_ns, timing_epoch};
use kui_frame::{
    ControlFlow, GpuPrewarm, Landing, LinkSink, LinkTick, PaceDisplay, PacePlan, PaceReading,
    PaceStart, Pacer, ReserveCounts, ReserveEntry, ReserveKey, ReserveReport, SlotOutcome,
};
use kui_host::app::event_clock::{EventClock, OsInputKind};
use kui_host::app::ui_thread::{
    UI_THREAD_EXIT_TIMEOUT, UiThread, UiThreadExit, UiThreadHandle, process_cpu_time,
    thread_cpu_time,
};
use kui_host::app::vsync_select::window_vsync_source;
use kui_host::app::wake::WakeSlot;
use kui_host::app::window_loop::{
    BuildOutcome, FrameContext, FullRenderReason, PaceNote, Present, RenderOutcome, UiCore,
    WindowLoop, WindowLoopParts,
};
use kui_host::event::{
    QueueWaker, WindowEvent as HostEvent, WindowEventTx, WindowGeometry, create_window_channel,
};
use kui_host::graphics::{
    DeviceAccess, DrawablePresented, FrameGpuCost, GpuEndDropped, Presentation, SurfaceFrame,
    SurfaceOptions, WindowSurface,
};
use kui_host::input::InputEvent;
use kui_host::window::WindowPresentation;
use kui_host::window::display_info::{DisplayTarget, WindowDisplay};
use kui_render::{DeviceOptions, DeviceShared, LockWaits, RetainedTarget, WindowRenderer};
use kui_types::Size;
use serde_json::json;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow as WinitFlow, EventLoop, EventLoopProxy};
use winit::monitor::MonitorHandle;
use winit::platform::macos::MonitorHandleExtMacOS;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

use objc2_app_kit_03::{NSScreen, NSWindow};

use super::args::{Args, FirstFrame, PacePlanArm, Scene, gpu_end_name};
use super::placement::{
    self, DisplayCheck, Placement, RATE_TOLERANCE, RateCheck, Rect, WindowRead,
};
use super::record::{
    AnsweredInput, FrameRecord, Glass, Outcome, Startup, Summary, first_reachable_refresh,
    join_presented,
};
use super::scene::{BACKGROUND, BarSchedule, DemoScene};
use super::threads::{self, Census, CpuTable, Priorities, Priority};
use super::trail::TrailingPass;
use crate::counters::{Region, Snapshot};
use crate::noadapter::{EXIT_NO_ADAPTER, EXIT_PREFLIGHT_REFUSED};
use crate::preflight;

#[cfg(feature = "first-light-glyphs")]
mod glyph_core;

/// How long the run's end waits for its last presented readings before
/// the frame thread is asked to stop.
const SETTLE: Duration = Duration::from_millis(300);
/// How long the load window draws before the measured window shows: the
/// load is shown and reports itself visible in that time, so the measured
/// run is drawn under load from its first frame.
const LOAD_LEAD: Duration = Duration::from_secs(1);

const _: () = assert!(
    super::args::PACE_JUDGE_RANK_MAX == kui_frame::JUDGE_RANK_MAX,
    "--pace-judge-rank's bound is kui-frame's largest judge rank"
);

/// The module doc's cost list, for the summary file.
const LOOP_COSTS: &str = "per frame (frame thread, kui-host's paced window loop): the pacer's \
    decide and its reading; the start's wait (a link-thread deadline: a stretch-aware park, then \
    up to 0.2 ms of spin there) and the present call's hold (mach_wait_until, then up to 0.25 ms \
    of spin); one read each of the thread's and the process's CPU time; one load each of the \
    newest link tick's two words; the scheduler's demand check; two submits (the scene's draw, then the copy onto the drawable), each taking the \
    device's maintain lock, the copy's waits counted in relaxed atomics of the demo's own (one load and \
    store a submit while nothing waits; only the frame thread writes them); one full-drawable texture copy; \
    kui-host's GPU end after each submit, before the present call's hold (the take of the frame's own \
    command buffers, or with --gpu-end sentinel a sentinel's commit), and a compare of its four \
    dropped-end counts; the loop's clock reads and cost join; the counting allocator's per-thread \
    count; one push into a pre-reserved vector; the whole scene redrawn. Per wake: one take of \
    the wake slot; one drain of the presented ring (the host clock sampled again once a second) \
    and a join of each reading to its frame, and per reading the pacer's note (a scan of its \
    floor's window); one count of the iteration. Per link start or stop: a command to the link \
    thread, which wakes it; see link_starts. Per pointer move (main thread): the event-clock \
    stamp, one channel send (a lock), one wake of the frame thread. Per tick (the link's run \
    loop): the run's tick count and the tick's two words (three relaxed atomics), the wake \
    slot's store and, only while the loop runs its link for the scheduler's slots, one wake \
    (a paced loop's ticks wake nothing). Per configure of the layer's drawables (the loop's: \
    its display, and on a display that wants three a rest's drop before the burst's first \
    frame and rise after its eighth present call, F-142): two clock reads and, for the first \
    64, one push under a lock; see drawable_configures. Per main-thread wake while the window \
    is full screen, and per resize: one read of winit's full-screen state. Twice per run (no frame's path): a census of the \
    process's threads, after the first frame's present call (frame thread) and at the run's end \
    (main thread), for the per-thread CPU table. With --load-display, a second window (the load) runs all of \
    this on its own frame thread, through the same device and link thread.";
/// Where the display check reads its bounds, for the run's files.
const BOUNDS_SOURCE: &str = "the window server: kCGWindowBounds from CGWindowListCopyWindowInfo \
    for the window's number, against CGDisplayBounds, both in the window server's global \
    coordinates. Trusted because it is the window server's own record of where it composites the \
    window (not where AppKit or winit asked for it, nor the screen winit calls current, which is \
    only the screen holding most of the window); the same read found the 2026-11-19 sitting's \
    runs whose window had opened on the built-in panel.";

/// What the main thread and the frame thread share.
#[derive(Default)]
struct Bridge {
    shown_ns: AtomicU64,
    visible_ns: AtomicU64,
    /// The window's number with the window server (0 until it is visible).
    window_number: AtomicU32,
    /// The run's end, stamped by the main thread; the core builds nothing
    /// from then on.
    end_ns: AtomicU64,
    /// Times the window loop started the link.
    link_starts: AtomicU64,
    /// Ticks the link delivered, and the newest one's time (a stamp) and
    /// native period (ns; 0 before the first tick). The two words are
    /// stored apart: a frame can pair a tick with the previous one's
    /// period, which differ by the link's jitter only.
    link_ticks: AtomicU64,
    tick_ns: AtomicU64,
    tick_native_ns: AtomicU64,
    /// What the core's last act left: its files written, or why the run
    /// failed or was refused. `None` when the frame thread never got there.
    outcome: Mutex<Option<Result<(), String>>>,
    /// The main thread's census of the process's threads at the run's end,
    /// taken after it stamps every window's `end_ns`.
    threads_last: Mutex<Option<Census>>,
    /// The first [`DRAWABLE_LOG`] configures of the layer's drawables the
    /// loop made (its display, a rest's drop and rise, full screen): the
    /// count, the configure's start (a stamp) and its ns.
    drawable_configures: Mutex<Vec<[u64; 3]>>,
    /// The drawable copy's waits for the device's maintain lock (the
    /// renderer counts its own submits and polls): written by the frame
    /// thread's copy submit, read by its core at the first frame and at the
    /// run's end.
    copy_waits: CopyWaits,
    /// The surface configures' waits for the device's maintain lock, over
    /// the window's whole life: taken by each configure (the main thread's
    /// at the window's making, the frame thread's later), which are rare,
    /// and held across it. Its one reader is the core at the files'
    /// writing, on the frame thread, when no configure of the window runs.
    configure_waits: Mutex<LockWaits>,
    /// The run was aborted ([`App::abort`]): the core writes no files, so
    /// no window leaves files for a run that failed, and none is cut short.
    abort: AtomicBool,
    /// The surface's frames that gave no G-time, by cause (kui-host's
    /// `WindowSurface::gpu_end_dropped`, `GpuEndDropped`): frame-end frames
    /// whose submit handed no command buffer over, sync-word sentinels that
    /// copied a wrong word, and entries that completed with a 0 end time or
    /// errored. Stored by the presenter when they change; the frame thread
    /// writes and reads them all.
    frame_end_misses: AtomicU64,
    wrong_words: AtomicU64,
    unstamped: AtomicU64,
    errored: AtomicU64,
}

/// [`LockWaits`] in relaxed atomics, for the one thread that writes them
/// (the frame thread's copy submit) and reads them (its core): a submit
/// that waited for nothing is one load and one store.
#[derive(Default)]
struct CopyWaits {
    taken: AtomicU64,
    waited: AtomicU64,
    wait_ns: AtomicU64,
    max_ns: AtomicU64,
    buckets: [AtomicU64; LockWaits::BUCKETS],
}

impl CopyWaits {
    /// Add one submit's waits. One writer: a load and a store, no
    /// read-modify-write.
    fn add(&self, one: &LockWaits) {
        let bump = |cell: &AtomicU64, by: u64| {
            cell.store(
                cell.load(Ordering::Relaxed).saturating_add(by),
                Ordering::Relaxed,
            );
        };
        bump(&self.taken, one.taken);
        if one.waited == 0 {
            return;
        }
        bump(&self.waited, one.waited);
        bump(&self.wait_ns, one.wait_ns);
        self.max_ns.store(
            self.max_ns.load(Ordering::Relaxed).max(one.max_ns),
            Ordering::Relaxed,
        );
        for (cell, by) in self.buckets.iter().zip(one.buckets) {
            if by > 0 {
                bump(cell, by);
            }
        }
    }

    /// The waits so far.
    fn get(&self) -> LockWaits {
        LockWaits {
            taken: self.taken.load(Ordering::Relaxed),
            waited: self.waited.load(Ordering::Relaxed),
            wait_ns: self.wait_ns.load(Ordering::Relaxed),
            max_ns: self.max_ns.load(Ordering::Relaxed),
            buckets: std::array::from_fn(|at| self.buckets[at].load(Ordering::Relaxed)),
        }
    }
}

/// Submit the copy onto the drawable as the scene's draw is submitted,
/// under the device's maintain lock, counting its waits in `waits`.
/// `None` on a lost device, as the window's own submit.
fn submit_copy(
    shared: &DeviceShared,
    waits: &CopyWaits,
    commands: wgpu::CommandBuffer,
) -> Option<wgpu::SubmissionIndex> {
    let mut one = LockWaits::default();
    let index = shared.submit_counted(commands, &mut one);
    waits.add(&one);
    index
}

impl Bridge {
    /// The surface's dropped GPU ends as they stand now.
    fn note_gpu_end_dropped(&self, dropped: GpuEndDropped) {
        self.frame_end_misses
            .store(dropped.frame_end_misses, Ordering::Relaxed);
        self.wrong_words
            .store(dropped.wrong_words, Ordering::Relaxed);
        self.unstamped.store(dropped.unstamped, Ordering::Relaxed);
        self.errored.store(dropped.errored, Ordering::Relaxed);
    }
}

/// The configures [`Bridge::drawable_configures`] keeps.
const DRAWABLE_LOG: usize = 64;

/// The window's link, counting its starts for the run's files.
struct CountedLink {
    link: LinkHandle,
    bridge: Arc<Bridge>,
    /// The `--keep-link` arm: a stop is ignored.
    keep: bool,
}

impl LinkControl for CountedLink {
    fn start(&self) {
        self.bridge.link_starts.fetch_add(1, Ordering::Relaxed);
        self.link.start();
    }

    fn stop(&self) {
        if !self.keep {
            self.link.stop();
        }
    }

    fn arm_deadline(&self, at: Instant) {
        self.link.arm_deadline(at);
    }

    fn arm_frame_start(&self, at: Instant, start: u64) {
        self.link.arm_frame_start(at, start);
    }

    fn disarm_deadline(&self) {
        self.link.disarm_deadline();
    }

    fn set_period(&self, period: Duration) {
        self.link.set_period(period);
    }
}

/// The window's surface, with the `--drawables` arm: the layer keeps the
/// arm's drawable count whatever the loop asks for (configured when the
/// loop first follows the display, and not again: a rest's drop and rise
/// leave it). Each configure is logged for the run's files.
struct ArmSurface {
    surface: WindowSurface,
    drawables: Option<u32>,
    /// The count the loop last configured (0: none yet).
    layer: u32,
    /// The surface's dropped GPU ends last handed to the bridge.
    dropped: GpuEndDropped,
    bridge: Arc<Bridge>,
}

impl ArmSurface {
    /// The window's surface, with the run's `--drawables` arm.
    fn new(surface: WindowSurface, drawables: Option<u32>, bridge: Arc<Bridge>) -> Self {
        Self {
            surface,
            drawables,
            layer: 0,
            dropped: GpuEndDropped::default(),
            bridge,
        }
    }

    /// Hand the surface's dropped GPU ends to the run's files when they
    /// changed: a steady frame compares four words and stores nothing.
    #[inline]
    fn note_gpu_end_dropped(&mut self) {
        let dropped = self.surface.gpu_end_dropped();
        if dropped != self.dropped {
            self.dropped = dropped;
            self.bridge.note_gpu_end_dropped(dropped);
        }
    }
}

impl Present for ArmSurface {
    type Target = SurfaceFrame;

    fn acquire(&mut self) -> Result<(), SlotOutcome> {
        Present::acquire(&mut self.surface)
    }

    fn present(
        &mut self,
        frame_id: Option<u64>,
        call_at: Option<Instant>,
        encode: impl FnOnce(&mut SurfaceFrame),
    ) -> Result<Presentation, SlotOutcome> {
        let presentation = Present::present(&mut self.surface, frame_id, call_at, encode);
        self.note_gpu_end_dropped();
        presentation
    }

    fn drop_acquired(&mut self) {
        Present::drop_acquired(&mut self.surface);
    }

    fn resize(&mut self, width: u32, height: u32) {
        Present::resize(&mut self.surface, width, height);
    }

    fn set_drawables(&mut self, drawables: u32) {
        let count = self.drawables.unwrap_or(drawables);
        if self.drawables.is_some() && count == self.layer {
            return;
        }
        let from = Instant::now();
        Present::set_drawables(&mut self.surface, count);
        let took = u64::try_from(from.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.layer = count;
        if let Ok(mut log) = self.bridge.drawable_configures.lock()
            && log.len() < DRAWABLE_LOG
        {
            log.push([u64::from(count), stamp_ns(from), took]);
        }
    }

    fn frame_latency(&self) -> u32 {
        Present::frame_latency(&self.surface)
    }

    fn gpu_done(&self) -> &[FrameGpuCost] {
        Present::gpu_done(&self.surface)
    }

    fn drain_presented(&mut self, each: impl FnMut(DrawablePresented)) {
        Present::drain_presented(&mut self.surface, each);
    }
}

/// The window's link sink, the wake slot, counting the ticks it delivers
/// for the run's files: the display check reads the link's own ticks, not
/// the scheduler's held period.
struct CountedSink {
    wake: Arc<WakeSlot>,
    bridge: Arc<Bridge>,
}

impl LinkSink for CountedSink {
    fn tick(&self, tick: LinkTick) {
        let bridge = &self.bridge;
        bridge.link_ticks.fetch_add(1, Ordering::Relaxed);
        bridge
            .tick_ns
            .store(stamp_ns(tick.timestamp), Ordering::Relaxed);
        let native = u64::try_from(tick.native_period.as_nanos()).unwrap_or(0);
        bridge.tick_native_ns.store(native, Ordering::Relaxed);
        self.wake.tick(tick);
    }

    fn deadline(&self, at: Instant) {
        self.wake.deadline(at);
    }
}

/// The run's fixed facts, written into both files.
#[derive(Clone, Debug, Default, serde::Serialize)]
struct Meta {
    /// `measured`, or `load` for the `--load-display` window.
    window_role: &'static str,
    argv: Vec<String>,
    adapter: String,
    display_id: u32,
    display_name: Option<String>,
    display_refresh_millihertz: Option<u32>,
    /// The frame the window was moved to before it showed (AppKit's
    /// coordinates) and its content size.
    placement: Option<Placement>,
    scale: f64,
    /// The window's content size as winit reports it, device pixels; the
    /// surface is configured from it.
    window_inner_px: (u32, u32),
    surface_px: (u32, u32),
    surface_format: String,
    present_mode: String,
    frame_latency: u32,
    /// The pacer's display: its refresh kind (`Fixed`, `Adaptive`), its
    /// period, and the drawables the layer was given for it.
    refresh_kind: String,
    pace_period_ns: u64,
    drawables: u32,
    /// The GPU-end judge's rank the pacer starts with: `--pace-judge-rank`'s,
    /// or else the display's (F-281, `PaceDisplay::judge_rank`).
    pace_judge_rank: u8,
    /// The window's vsync source, as kui-host chose it.
    link: String,
    /// Where the surface reads each frame's GPU end, as it took the
    /// `--gpu-end` arm (`sentinel`, `frame-end`).
    gpu_end: &'static str,
    /// Read back from the layer after the configure.
    layer: LayerReadback,
    /// The surface is the window server's backing size: the layer's bounds
    /// times its scale (and its drawable size, which wgpu-hal sets from the
    /// configure, so only the bounds can differ). A run whose surface
    /// differs fails; `None` (no layer to read) warns and runs.
    surface_matches_backing: Option<bool>,
    screen_locked: Option<bool>,
    gpu_util_before_pct: Option<u32>,
    /// A quiet machine has WindowServer under 10 % before a timed run.
    windowserver_cpu_before_pct: Option<f64>,
    /// The bench's features this binary was built with that change a
    /// frame's work (`metrics`: the renderer's clock reads; a glyph run is
    /// comparable only with runs built the same).
    build_features: Vec<&'static str>,
}

/// The layer's own view of the surface.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
struct LayerReadback {
    maximum_drawable_count: Option<u64>,
    display_sync: Option<bool>,
    /// `drawableSize`, device pixels.
    drawable_px: Option<(u32, u32)>,
    /// `bounds.size` times `contentsScale`, device pixels.
    backing_px: Option<(u32, u32)>,
}

/// WindowServer's CPU share now, from `ps`.
fn windowserver_cpu_now() -> Option<f64> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-A", "-c", "-o", "%cpu=,comm="])
        .output()
        .ok()?;
    super::windowserver_cpu(&String::from_utf8_lossy(&output.stdout))
}

/// The process entry: exit 0 done, 1 bad flags, a failed run or a refused
/// one (its window not on `--display`), 2 no GPU, 4 a locked screen.
pub fn main() -> ExitCode {
    let process_start = Instant::now();
    timing_epoch();
    let args = match Args::parse_from_checked(std::env::args_os()) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };
    let mut meta = Meta {
        argv: std::env::args().collect(),
        screen_locked: preflight::screen_locked(),
        gpu_util_before_pct: preflight::gpu_util(),
        windowserver_cpu_before_pct: windowserver_cpu_now(),
        build_features: [
            ("metrics", cfg!(feature = "metrics")),
            ("first-light-glyphs", cfg!(feature = "first-light-glyphs")),
        ]
        .into_iter()
        .filter_map(|(name, on)| on.then_some(name))
        .collect(),
        ..Meta::default()
    };
    if meta.screen_locked == Some(true) && !args.allow_locked {
        eprintln!("kui-first-light: the screen is locked (pass --allow-locked to run anyway)");
        return ExitCode::from(EXIT_PREFLIGHT_REFUSED);
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    })) {
        Ok(adapter) => adapter,
        Err(error) => {
            eprintln!("NO GPU ADAPTER: {error}");
            return ExitCode::from(EXIT_NO_ADAPTER);
        }
    };
    // A glyph scene's heap: its scroll outgrows the product's in seconds.
    let options = DeviceOptions {
        glyph_heap_bytes: if args.scene == Scene::Bars {
            DeviceOptions::default().glyph_heap_bytes
        } else {
            args.glyph_heap_mb << 20
        },
        ..DeviceOptions::default()
    };
    let shared = match DeviceShared::from_adapter(&adapter, &options) {
        Ok(shared) => shared,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(EXIT_NO_ADAPTER);
        }
    };
    meta.adapter = shared.adapter_info().name.clone();
    let startup = Startup {
        process_start_ns: stamp_ns(process_start),
        device_ready_ns: stamp_ns(Instant::now()),
        ..Startup::default()
    };
    let event_loop = match EventLoop::<Done>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            eprintln!("kui-first-light: no event loop: {error}");
            return ExitCode::from(1);
        }
    };
    let mut app = App {
        proxy: event_loop.create_proxy(),
        args,
        meta,
        startup,
        instance,
        adapter,
        shared,
        clock: EventClock::new(),
        opened: false,
        windows: Vec::new(),
        measured_at: None,
        exit: ExitCode::SUCCESS,
        #[cfg(feature = "first-light-glyphs")]
        glyphs: None,
    };
    if let Err(error) = event_loop.run_app(&mut app) {
        eprintln!("kui-first-light: the event loop failed: {error}");
        return ExitCode::from(1);
    }
    app.exit
}

/// A window's frame thread ended (its files written, unless the run was
/// aborted), or unwound.
#[derive(Debug)]
struct Done(WindowId);

struct App {
    proxy: EventLoopProxy<Done>,
    /// The measured window's run; the load window's is [`Args::load`].
    args: Args,
    meta: Meta,
    startup: Startup,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    shared: Arc<DeviceShared>,
    clock: EventClock,
    /// The windows were made (or their making failed).
    opened: bool,
    /// The open windows: the load window first when there is one, then the
    /// measured one. A window leaves once its frame thread ended.
    windows: Vec<Open>,
    /// When the measured window shows, while the load leads it.
    measured_at: Option<Instant>,
    exit: ExitCode,
    /// A glyph scene's raster worker and fonts, kept until the process
    /// ends (after every file is written).
    #[cfg(feature = "first-light-glyphs")]
    glyphs: Option<glyph_core::GlyphDevice>,
}

/// An open window and its run.
struct Open {
    /// Kept on the main thread until the frame thread ended, so the last
    /// reference drops here (D4).
    window: Arc<Window>,
    events: WindowEventTx,
    thread: Option<UiThreadHandle>,
    bridge: Arc<Bridge>,
    /// The run's name, for its messages.
    name: String,
    /// The run's own window; the other is the load.
    measured: bool,
    /// The window's scale, as winit last reported it.
    scale: f64,
    /// The display and screen max drawable size the frame thread was last given.
    display: Option<DisplayTarget>,
    /// The presentation the frame thread's loop was last given.
    presentation: WindowPresentation,
    /// When the run ends: `--seconds` after the measured window's show.
    /// `None` for the load window, which ends with the measured one, and
    /// for the measured window until it shows.
    end: Option<Instant>,
    /// When the frame thread is asked to stop: [`SETTLE`] after the end.
    stop_at: Option<Instant>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: String) {
        eprintln!("kui-first-light: {error}");
        self.exit = ExitCode::from(1);
        // A window whose frame thread runs (the load's, when the measured
        // window failed) is stopped and joined first, so its last
        // reference drops here (D4); one that outlives the wait is hidden
        // and kept for good. The load writes no files: they would belong
        // to no measured run, and the wait could cut one short.
        self.measured_at = None;
        Self::abort(&self.windows);
        for mut open in std::mem::take(&mut self.windows) {
            if let Some(thread) = open.thread.take() {
                thread.request_shutdown();
                if thread.join_within(UI_THREAD_EXIT_TIMEOUT) == UiThreadExit::Detached {
                    open.window.set_visible(false);
                    std::mem::forget(open.window);
                }
            }
        }
        event_loop.exit();
    }

    /// The display `id` names (`--display`), or the main one.
    fn monitor(event_loop: &ActiveEventLoop, id: Option<u32>) -> Result<MonitorHandle, String> {
        let Some(id) = id else {
            return event_loop
                .primary_monitor()
                .ok_or_else(|| "no primary display".to_owned());
        };
        event_loop
            .available_monitors()
            .find(|monitor| monitor.native_id() == id)
            .ok_or_else(|| {
                let ids: Vec<u32> = event_loop
                    .available_monitors()
                    .map(|m| m.native_id())
                    .collect();
                format!("no display {id}; active displays: {ids:?}")
            })
    }

    /// Make the hidden window and move it onto `args.display` (for the
    /// refusal proof, `--place-on`) before anything reads its scale or
    /// size: winit's creation position alone left it on the main display,
    /// its title bar above the named display's top.
    /// Returns the window, the display the run is checked against, and the
    /// placement.
    fn create_window(
        event_loop: &ActiveEventLoop,
        args: &Args,
        startup: &mut Startup,
    ) -> Result<(Arc<Window>, MonitorHandle, Placement), String> {
        let monitor = Self::monitor(event_loop, args.display)?;
        let place = match args.place_on {
            Some(id) => Self::monitor(event_loop, Some(id))?,
            None => monitor.clone(),
        };
        let attributes = Window::default_attributes()
            .with_title("kui first light")
            .with_visible(false)
            .with_resizable(false)
            .with_inner_size(LogicalSize::new(args.size.width, args.size.height));
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .map_err(|error| format!("no window: {error}"))?,
        );
        startup.window_created_ns = stamp_ns(Instant::now());
        let asked = (args.size.width, args.size.height);
        let placed = place_on(&window, &place, asked)?;
        if placed.content != asked {
            eprintln!(
                "kui-first-light: warning: {}'s content is cut to {}x{} pt to fit display {}: \
                 not comparable with an uncut run",
                args.name,
                placed.content.0,
                placed.content.1,
                place.native_id()
            );
        }
        Ok((window, monitor, placed))
    }

    /// The window's link on the process's link thread, counting its starts
    /// and its ticks, and the source's kind.
    fn link(
        window: &Window,
        period: Duration,
        wake: &Arc<WakeSlot>,
        bridge: &Arc<Bridge>,
        keep: bool,
    ) -> (CountedLink, String) {
        let sink = Arc::new(CountedSink {
            wake: Arc::clone(wake),
            bridge: Arc::clone(bridge),
        }) as Arc<dyn LinkSink>;
        // The window shows after the loop starts, before its first frame:
        // it gets the view's display link, not the grid of a hidden window.
        let source = window_vsync_source(window, period, Arc::clone(&sink), true);
        let kind = format!("{:?}", source.kind());
        let link = CountedLink {
            link: LinkThread::global().register(source, sink),
            bridge: Arc::clone(bridge),
            keep,
        };
        (link, kind)
    }

    /// The display and max drawable size the window's loop follows: `monitor`,
    /// which the window was placed on, as kui-host reads it.
    fn display_target(window: &Window, monitor: &MonitorHandle) -> Result<DisplayTarget, String> {
        WindowDisplay::for_window(window)
            .filter(|display| display.id == monitor.native_id())
            .and_then(|display| display.display_target())
            .ok_or_else(|| {
                format!(
                    "the window is not on display {} with a known refresh period",
                    monitor.native_id()
                )
            })
    }

    /// Open the run's windows. With a load, both windows, their surfaces
    /// and loops are made here, before either draws, so the measured
    /// window's opening configures (each under the device's maintain lock,
    /// waiting for the GPU to drain) fall before the load's first frame;
    /// the load shows now and the measured window [`LOAD_LEAD`] later, so
    /// the measured run is drawn under load from its first frame.
    fn open_all(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let args = self.args.clone();
        let Some(load) = args.load() else {
            let mut open = self.open(event_loop, &args, true)?;
            Self::show(&mut open, args.duration());
            self.windows.push(open);
            return Ok(());
        };
        let measured = Self::monitor(event_loop, args.display)?.native_id();
        if Self::monitor(event_loop, load.display)?.native_id() == measured {
            return Err(format!(
                "--load-display {measured} is the measured window's display"
            ));
        }
        let open = self.open(event_loop, &load, false)?;
        self.windows.push(open);
        // A failure here goes to `fail`, which stops the load's parked loop.
        let open = self.open(event_loop, &args, true)?;
        self.windows.push(open);
        Self::show(&mut self.windows[0], load.duration());
        // The load's first frames wait for the window server's report that
        // it is visible, which comes after this call returns.
        self.measured_at = Some(Instant::now() + LOAD_LEAD);
        Ok(())
    }

    /// Show the window. The measured window's show starts the run's
    /// clock: its run ends `duration` later.
    fn show(open: &mut Open, duration: Duration) {
        open.window.set_visible(true);
        let shown = Instant::now();
        open.bridge
            .shown_ns
            .store(stamp_ns(shown), Ordering::Release);
        open.window.focus_window();
        open.end = open.measured.then(|| shown + duration);
    }

    /// Abort the run: no window writes files ([`Bridge::abort`]).
    fn abort(windows: &[Open]) {
        for open in windows {
            open.bridge.abort.store(true, Ordering::Release);
        }
    }

    /// Make a window, its surface, channel and link, and start the frame
    /// thread's window loop, parked until the window shows
    /// ([`Self::show`]). `measured` is the run's own window, whose show
    /// starts the run's clock; the other is the load.
    fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        args: &Args,
        measured: bool,
    ) -> Result<Open, String> {
        let mut startup = self.startup;
        let (window, monitor, placed) = Self::create_window(event_loop, args, &mut startup)?;
        let scale = window.scale_factor();
        if args.first_frame == FirstFrame::AnimationOff {
            animation_off(&window)?;
        }
        // Before the surface: kui-host's layer takes the view layer's scale
        // when it is made.
        match_layer_scale(&window, scale)?;
        let bridge = Arc::new(Bridge::default());
        let mut surface = self
            .surface(&window, &bridge)?
            .with_gpu_end(args.gpu_end.source());
        let target = Self::display_target(&window, &monitor)?;
        let display = target.display;
        // The pacer's drawables before the read-back (the loop configures
        // them again when it follows the display), or the arm's.
        surface
            .set_drawables(args.drawables.unwrap_or(display.drawables()))
            .map_err(|error| error.to_string())?;
        let inner = window.inner_size();
        let layer = layer_readback(surface.surface());
        let surface_px = surface.size();
        if layer.backing_px.is_none() {
            eprintln!(
                "kui-first-light: warning: no Metal layer to read back; the surface's match to \
                 the backing size is unchecked"
            );
        }
        startup.surface_ready_ns = stamp_ns(Instant::now());
        let wake = WakeSlot::new();
        let (events, events_rx) = create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        let period = monitor
            .refresh_rate_millihertz()
            .filter(|millihertz| *millihertz > 0)
            .map_or(kui_frame::vsync::DEFAULT_PERIOD, |millihertz| {
                Duration::from_secs_f64(1_000.0 / f64::from(millihertz))
            });
        let (link, link_kind) = Self::link(&window, period, &wake, &bridge, args.keep_link);
        let meta = Meta {
            window_role: if measured { "measured" } else { "load" },
            layer,
            surface_matches_backing: layer
                .backing_px
                .zip(layer.drawable_px)
                .map(|(backing, drawable)| backing == surface_px && drawable == surface_px),
            display_id: monitor.native_id(),
            display_name: monitor.name(),
            display_refresh_millihertz: monitor.refresh_rate_millihertz(),
            placement: Some(placed),
            scale,
            window_inner_px: (inner.width, inner.height),
            surface_px,
            surface_format: format!("{:?}", surface.format()),
            present_mode: format!("{:?}", surface.present_mode()),
            frame_latency: surface.frame_latency(),
            refresh_kind: format!("{:?}", display.kind),
            pace_period_ns: display.period_ns,
            drawables: surface.drawables(),
            pace_judge_rank: start_judge_rank(args, &display),
            link: link_kind,
            gpu_end: gpu_end_name(surface.gpu_end()),
            ..self.meta.clone()
        };
        let core = FirstLight::new(
            args.clone(),
            meta,
            startup,
            &self.shared,
            Arc::clone(&bridge),
            surface_px,
            scale as f32,
        );
        #[cfg(feature = "first-light-glyphs")]
        let core = if measured && args.scene != Scene::Bars {
            self.glyph_scene(core, args, (&events, &bridge, &wake))?
        } else {
            core
        };
        let proxy = self.proxy.clone();
        let id = window.id();
        let window_loop = WindowLoop::new(WindowLoopParts {
            core,
            presenter: ArmSurface::new(surface, args.drawables, Arc::clone(&bridge)),
            wake,
            events: events_rx,
            link: Box::new(link),
            period,
            // Until the window server reports it visible.
            occluded: true,
            display: Some(display),
            max_drawable_px: target.max_drawable_px,
            // The window's default (off, F-841); first light gives its loop
            // no pre-warm.
            gpu_prewarm: GpuPrewarm::default(),
        });
        let thread = with_arms(window_loop, args)
            .spawn(UiThread {
                name: if measured {
                    "kui-first-light-frame".to_owned()
                } else {
                    "kui-first-light-load-frame".to_owned()
                },
                // Sent on return and on unwind (no death notice is set), after
                // the loop and its core dropped.
                on_exit: Some(Box::new(move || {
                    let _ = proxy.send_event(Done(id));
                })),
                on_death: None,
            })
            .map_err(|error| format!("no frame thread: {error}"))?;
        Ok(Open {
            window,
            events,
            thread: Some(thread),
            bridge,
            name: args.name.clone(),
            measured,
            scale,
            display: Some(target),
            presentation: WindowPresentation::Windowed,
            end: None,
            stop_at: None,
        })
    }

    /// Turn the measured window's `core` to `args`' glyph scene: the
    /// device's raster worker started (once), the keys at the window's
    /// scale prewarmed and landed, and for the injected echo the key
    /// poster on the window's event channel.
    #[cfg(feature = "first-light-glyphs")]
    fn glyph_scene(
        &mut self,
        core: FirstLight,
        args: &Args,
        (events, bridge, wake): (&WindowEventTx, &Arc<Bridge>, &Arc<WakeSlot>),
    ) -> Result<FirstLight, String> {
        if self.glyphs.is_none() {
            self.glyphs = Some(glyph_core::GlyphDevice::start(&self.shared)?);
        }
        let device = self.glyphs.as_ref().expect("started above");
        let keys = device.keys(&self.shared, core.scene.scale())?;
        if args.scene == Scene::GlyphsEcho && args.echo_arm == super::args::EchoArm::Input {
            let (poster, posts) = (events.clone(), Arc::clone(bridge));
            let schedule = glyph_core::echo_schedule(args, core.meta.pace_period_ns);
            std::thread::Builder::new()
                .name("kui-echo-keys".to_owned())
                .spawn(move || glyph_core::post_keys(poster, posts, schedule))
                .map_err(|error| format!("no key poster: {error}"))?;
        }
        Ok(core.with_glyphs(keys, wake))
    }

    /// The window's surface on the shared device. The copy onto the
    /// drawable is submitted as the scene's draw is, and the surface is
    /// configured, under the device's maintain lock; the copy's and the
    /// configures' waits for that lock are counted in `bridge` (the
    /// renderer counts its own submits and polls).
    fn surface(&self, window: &Arc<Window>, bridge: &Arc<Bridge>) -> Result<WindowSurface, String> {
        let (submit_on, configure_on) = (Arc::clone(&self.shared), Arc::clone(&self.shared));
        let (copy_bridge, configure_bridge) = (Arc::clone(bridge), Arc::clone(bridge));
        let access = DeviceAccess {
            submit: Box::new(move |commands| {
                submit_copy(&submit_on, &copy_bridge.copy_waits, commands)
            }),
            configure: Box::new(move |surface, config| {
                let mut waits = configure_bridge
                    .configure_waits
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                configure_on.configure_counted(surface, config, &mut waits);
            }),
        };
        WindowSurface::new(
            &self.instance,
            &self.adapter,
            self.shared.device(),
            self.shared.queue(),
            Arc::clone(window),
            SurfaceOptions {
                format: Some(RetainedTarget::FORMAT),
                extra_usages: wgpu::TextureUsages::COPY_DST,
                background: BACKGROUND,
            },
            access,
        )
        .map_err(|error| error.to_string())
    }

    /// Record the window's number with the window server when it first
    /// shows (an AppKit property read).
    fn note_window_number(open: &Open) {
        let number = ns_window(&open.window)
            .ok()
            .and_then(|ns_window| u32::try_from(ns_window.windowNumber()).ok())
            .unwrap_or(0);
        open.bridge.window_number.store(number, Ordering::Release);
    }

    /// End every running window's run now: its core builds nothing more,
    /// and its frame thread is asked to stop once the last readings had
    /// time to arrive.
    fn end_runs(windows: &mut [Open], now: Instant) {
        if windows.iter().all(|open| open.stop_at.is_some()) {
            return;
        }
        // Every end is stamped before the census, so no window keeps
        // building while it is taken; one census serves every window.
        for open in windows.iter().filter(|open| open.stop_at.is_none()) {
            open.bridge.end_ns.store(stamp_ns(now), Ordering::Release);
        }
        let census = threads::census(stamp_ns(Instant::now()));
        for open in windows.iter_mut().filter(|open| open.stop_at.is_none()) {
            *open
                .bridge
                .threads_last
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = census.clone();
            open.stop_at = Some(now + SETTLE);
        }
    }

    /// Tell the frame thread's loop when the window entered or left full
    /// screen, as winit has it: winit marks the window full screen as AppKit
    /// starts the move in (before the resizes into it) and windowed once the
    /// move out has ended. A zoomed window counts as windowed.
    fn follow_presentation(open: &mut Open) {
        let presentation = if open.window.fullscreen().is_some() {
            WindowPresentation::Fullscreen
        } else {
            WindowPresentation::Windowed
        };
        if presentation != open.presentation {
            open.presentation = presentation;
            let _ = open
                .events
                .send(HostEvent::PresentationChanged { presentation });
        }
    }

    /// The geometry of a content `size` in device pixels at `scale`.
    fn geometry(size: PhysicalSize<u32>, scale: f64) -> WindowGeometry {
        WindowGeometry::new(
            Size::new(
                (f64::from(size.width) / scale) as f32,
                (f64::from(size.height) / scale) as f32,
            ),
            scale,
        )
    }
}

impl ApplicationHandler<Done> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !std::mem::replace(&mut self.opened, true)
            && let Err(error) = self.open_all(event_loop)
        {
            self.fail(event_loop, error);
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            // A close during the lead ends a run that never started.
            if self.measured_at.take().is_some() {
                self.exit = ExitCode::from(1);
                Self::abort(&self.windows);
            }
            Self::end_runs(&mut self.windows, Instant::now());
            return;
        }
        let Some(open) = self.windows.iter_mut().find(|open| open.window.id() == id) else {
            return;
        };
        // A full channel refuses a discrete event only behind a full queue
        // with no pointer move in it, and sizes coalesce to one: this
        // demo's discrete events (occlusion, display and presentation
        // changes) are too few to fill it.
        let event = match event {
            WindowEvent::CursorMoved { position, .. } => {
                Some(HostEvent::Input(InputEvent::MouseMoved {
                    x: (position.x / open.scale) as f32,
                    y: (position.y / open.scale) as f32,
                    timestamp: self.clock.stamp(OsInputKind::Pointer),
                }))
            }
            WindowEvent::Occluded(occluded) => {
                if !occluded
                    && open
                        .bridge
                        .visible_ns
                        .compare_exchange(
                            0,
                            stamp_ns(Instant::now()),
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                {
                    Self::note_window_number(open);
                }
                Some(HostEvent::Occluded { occluded })
            }
            WindowEvent::Resized(size) => {
                // A move into full screen reaches the loop before its sizes.
                Self::follow_presentation(open);
                Some(HostEvent::Resized {
                    geometry: Self::geometry(size, open.scale),
                })
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                open.scale = scale_factor;
                if let Some(changed) = DisplayTarget::update(
                    &mut open.display,
                    WindowDisplay::for_window(&open.window)
                        .and_then(|display| display.display_target()),
                ) {
                    let _ = open.events.send(changed);
                }
                Some(HostEvent::ScaleFactorChanged {
                    geometry: Self::geometry(open.window.inner_size(), scale_factor),
                })
            }
            WindowEvent::Moved(_) => DisplayTarget::update(
                &mut open.display,
                WindowDisplay::for_window(&open.window)
                    .and_then(|display| display.display_target()),
            ),
            _ => None,
        };
        if let Some(event) = event {
            let _ = open.events.send(event);
        }
    }

    fn new_events(&mut self, _: &ActiveEventLoop, _: StartCause) {
        // The measured window shows at the start of a turn (the wake
        // `about_to_wait` asked for): what AppKit queues while a handler
        // runs is then handled in the same turn, not after the next wake.
        if self.measured_at.is_some_and(|at| Instant::now() >= at) {
            self.measured_at = None;
            let duration = self.args.duration();
            if let Some(open) = self.windows.iter_mut().find(|open| open.measured) {
                Self::show(open, duration);
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        // The measured window's end ends every window's run.
        let ended = self
            .windows
            .iter()
            .any(|open| open.end.is_some_and(|end| now >= end));
        if ended {
            Self::end_runs(&mut self.windows, now);
        }
        let mut next: Option<Instant> = None;
        for open in &mut self.windows {
            // The move out of full screen ends after its last resize: read
            // winit's state on each wake while the window is full screen.
            if open.presentation == WindowPresentation::Fullscreen {
                Self::follow_presentation(open);
            }
            let wake = match open.stop_at {
                Some(stop_at) if now >= stop_at => {
                    if let Some(thread) = &open.thread {
                        thread.request_shutdown();
                    }
                    None
                }
                Some(stop_at) => Some(stop_at),
                None => open.end,
            };
            next = match (next, wake) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        let next = match (next, self.measured_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        event_loop.set_control_flow(next.map_or(WinitFlow::Wait, WinitFlow::WaitUntil));
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, Done(id): Done) {
        if let Some(at) = self.windows.iter().position(|open| open.window.id() == id) {
            let mut open = self.windows.remove(at);
            let ended = open
                .thread
                .take()
                .map(|thread| thread.join_within(UI_THREAD_EXIT_TIMEOUT));
            let outcome = open
                .bridge
                .outcome
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            match (ended, outcome) {
                (Some(UiThreadExit::Returned), Some(Ok(()))) => {}
                (_, Some(Err(error))) => {
                    eprintln!("kui-first-light {}: {error}", open.name);
                    self.exit = ExitCode::from(1);
                }
                (ended, _) => {
                    eprintln!(
                        "kui-first-light {}: the frame thread ended ({ended:?}) without writing \
                         its files",
                        open.name
                    );
                    self.exit = ExitCode::from(1);
                }
            }
            // A window ending before its run's end aborts the run: the
            // others write no files, and it exits 1. The measured window
            // ending, early or not, ends the others' runs (they have no end
            // of their own).
            if open.stop_at.is_none() {
                self.exit = ExitCode::from(1);
                Self::abort(&self.windows);
            }
            if open.measured || open.stop_at.is_none() {
                self.measured_at = None;
                Self::end_runs(&mut self.windows, Instant::now());
            }
            if ended == Some(UiThreadExit::Detached) {
                open.window.set_visible(false);
                std::mem::forget(open.window);
            }
        }
        if self.windows.is_empty() {
            event_loop.exit();
        }
    }
}

/// The renderer's and the drawable copy's maintain-lock waits since
/// `first` (both read at the first frame), and their sum.
fn lock_run(now: &(LockWaits, LockWaits), first: &(LockWaits, LockWaits)) -> [LockWaits; 3] {
    let renderer = now.0.since(&first.0);
    let copy = now.1.since(&first.1);
    let mut both = renderer;
    both.taken += copy.taken;
    both.waited += copy.waited;
    both.wait_ns += copy.wait_ns;
    both.max_ns = both.max_ns.max(copy.max_ns);
    for (sum, add) in both.buckets.iter_mut().zip(copy.buckets) {
        *sum += add;
    }
    [renderer, copy, both]
}

/// A glyph scene's summary line, refusal and files' part
/// ([`FirstLight::glyph_read`]).
#[derive(Default)]
struct GlyphRead {
    /// The summary's terminal line, after a line break.
    line: Option<String>,
    /// Why the read is void, as the files' `refused` says it.
    refused: Option<String>,
    files: Option<serde_json::Value>,
}

impl GlyphRead {
    /// The run's exit verdict on the glyph read: its refusal, if any.
    fn verdict(&self) -> Result<(), String> {
        (self.refused.as_ref()).map_or(Ok(()), |r| Err(format!("refused: {r}")))
    }
}

/// The files' top-level `refused`: the display check's refusal, then the
/// glyph read's, so a reader that keys on it takes neither void run as
/// good.
fn run_refused(display: Option<&str>, glyphs: Option<&str>) -> Option<String> {
    match (display, glyphs) {
        (Some(display), Some(glyphs)) => Some(format!("{display}; {glyphs}")),
        (display, glyphs) => display.or(glyphs).map(str::to_owned),
    }
}

/// The demo's UI core: the bars and the crosshair, drawn into a retained
/// target and copied onto each drawable, with a record per frame.
struct FirstLight {
    args: Args,
    meta: Meta,
    startup: Startup,
    bridge: Arc<Bridge>,
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    scene: DemoScene,
    target: RetainedTarget,
    delta: kui_records::FrameDelta,
    frames: Vec<FrameRecord>,
    /// The newest pointer position, in points.
    pointer: (f32, f32),
    /// The pointer moves no frame has answered yet.
    input: Option<AnsweredInput>,
    bars: BarSchedule,
    /// When the frame thread first saw the bars' next change due (the
    /// host's wake for it), until the frame that takes it.
    wake_ns: Option<u64>,
    /// The window loop's iterations and the frames built, from the first
    /// frame to the run's end: every iteration asks the core for its next
    /// wake, and each built frame is followed by one iteration the loop
    /// runs without parking, so the rest are wakes.
    iterations: u64,
    built: u64,
    /// The next frame applies everything (a FULL delta): the first, and
    /// any after a resize.
    full: bool,
    /// The allocation count at the newest frame's start.
    allocs: Snapshot,
    /// The first frame's start: the run's interval begins here (0 before).
    first_ns: u64,
    /// Presented readings for a frame the demo holds no record of.
    unjoined: u64,
    /// The pacer's newest note.
    pace: Option<PaceNote>,
    /// The reserve's counts on the key the pacer ended on, read once at
    /// the loop's end (F-378): `None` before it, or without a key.
    reserve: Option<ReserveEnd>,
    /// The frame thread's CPU time at the first frame's start, and at the
    /// newest present call with its instant (ns).
    cpu_first: Option<Duration>,
    cpu_last: Option<(Duration, u64)>,
    /// The process's CPU time (every thread) at the same two points.
    process_first: Option<Duration>,
    process_last: Option<Duration>,
    /// The census of the process's threads right after the first present
    /// call (the per-thread CPU table's start), taken or tried once.
    threads_first: Option<Census>,
    threads_tried: bool,
    /// The renderer's and the drawable copy's maintain-lock waits at the
    /// first frame's start: the run's waits are counted from there.
    lock_first: (LockWaits, LockWaits),
    /// The `--trailing-pass` arm's passes.
    trail: Option<TrailingPass>,
    /// A glyph scene's read: it draws instead of the bars.
    #[cfg(feature = "first-light-glyphs")]
    glyphs: Option<glyph_core::GlyphCore>,
}

impl FirstLight {
    fn new(
        args: Args,
        meta: Meta,
        startup: Startup,
        shared: &Arc<DeviceShared>,
        bridge: Arc<Bridge>,
        (width, height): (u32, u32),
        scale: f32,
    ) -> Self {
        let scene = DemoScene::new(width as f32 / scale, height as f32 / scale, scale);
        // Room for every frame at 240 Hz and some: no reallocation while
        // the run is measured.
        let room = (args.seconds * 240.0) as usize + 4096;
        let frames = Vec::with_capacity(room);
        let trail = args.trailing_pass.then(|| {
            let trail = TrailingPass::new(
                shared,
                RetainedTarget::FORMAT,
                u32::try_from(room).unwrap_or(u32::MAX),
            );
            if trail.is_none() {
                eprintln!(
                    "kui-first-light: warning: --trailing-pass, but the device has no timestamp \
                     queries: no pass is drawn and no frame gets its times"
                );
            }
            trail
        });
        let bars = BarSchedule::new(args.bars_ms, args.idle_burst_ms, args.burst_frames)
            .with_burst_span(args.burst_ms)
            .with_jitter(args.jitter_seed, meta.pace_period_ns);
        Self {
            target: RetainedTarget::new(shared, width, height),
            window: WindowRenderer::new(shared, DemoScene::config()),
            pointer: (scene.width() / 2.0, scene.height() / 2.0),
            scene,
            delta: DemoScene::delta(),
            frames,
            input: None,
            bars,
            wake_ns: None,
            iterations: 0,
            built: 0,
            full: true,
            allocs: Snapshot::default(),
            first_ns: 0,
            unjoined: 0,
            pace: None,
            reserve: None,
            cpu_first: None,
            cpu_last: None,
            process_first: None,
            process_last: None,
            threads_first: None,
            threads_tried: false,
            lock_first: (LockWaits::default(), LockWaits::default()),
            trail: trail.flatten(),
            #[cfg(feature = "first-light-glyphs")]
            glyphs: None,
            shared: Arc::clone(shared),
            args,
            meta,
            startup,
            bridge,
        }
    }

    /// Draw the glyph read's scene instead of the bars: a renderer with
    /// the scene's scale and first-use wait, whose glyph waker wakes the
    /// frame thread through `wake`, drawing `keys`.
    #[cfg(feature = "first-light-glyphs")]
    fn with_glyphs(
        mut self,
        keys: (super::glyph_scene::GlyphKeys, serde_json::Value),
        wake: &Arc<WakeSlot>,
    ) -> Self {
        let scale = self.scene.scale();
        let config = super::glyph_scene::config(scale, self.args.first_use_wait());
        self.window = WindowRenderer::new(&self.shared, config);
        self.delta = super::glyph_scene::delta();
        self.bars = BarSchedule::new(0, None, 1);
        let period_ns = self.meta.pace_period_ns;
        let core =
            glyph_core::GlyphCore::new(&self.args, keys, scale, period_ns, &mut self.window, wake);
        self.glyphs = Some(core);
        self
    }

    /// The main thread ended the run.
    fn ended(&self) -> bool {
        self.bridge.end_ns.load(Ordering::Acquire) != 0
    }

    /// The newest frame's record, if it is frame `frame_id`.
    fn record(&mut self, frame_id: u64) -> Option<&mut FrameRecord> {
        self.frames
            .last_mut()
            .filter(|record| record.frame_id == frame_id)
    }

    /// Count the frame's allocations since its start into its record.
    fn count_allocs(&mut self, frame_id: u64) {
        let allocs = Snapshot::now().since(self.allocs);
        if let Some(record) = self.record(frame_id) {
            record.allocs = allocs.allocs();
            record.own_allocs = allocs.region(Region::Own).allocs;
        }
    }

    /// A new size: a target and a scene of that size, everything drawn on
    /// the next frame. The loop resizes the surface.
    fn resize(&mut self, geometry: WindowGeometry) -> bool {
        let (width, height) = geometry.physical_size();
        let scale = geometry.scale_factor as f32;
        #[cfg(feature = "first-light-glyphs")]
        if let Some(glyphs) = self.glyphs.as_mut() {
            glyphs.rescale(scale, &mut self.window);
        }
        if (width, height) == self.target.size() {
            return false;
        }
        self.target = RetainedTarget::new(&self.shared, width, height);
        self.scene = DemoScene::new(width as f32 / scale, height as f32 / scale, scale);
        self.full = true;
        true
    }

    /// The renderer's maintain-lock waits and the drawable copy's, so far.
    fn lock_waits(&self) -> (LockWaits, LockWaits) {
        (self.window.counters().lock, self.bridge.copy_waits.get())
    }

    /// The run's maintain-lock waits, from the first frame's start: the
    /// renderer's (its submits and polls), the drawable copy's, and both;
    /// and the surface configures', over the window's whole life.
    fn lock_json(&self) -> serde_json::Value {
        let [renderer, copy, both] = lock_run(&self.lock_waits(), &self.lock_first);
        let one = |waits: &LockWaits| {
            json!({
                "taken": waits.taken,
                "waited": waits.waited,
                "wait_ns": waits.wait_ns,
                "max_ns": waits.max_ns,
                "p99_upper_us": waits.p99_upper_us(),
                "buckets": waits.buckets,
            })
        };
        let configure = *self
            .bridge
            .configure_waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        json!({
            "renderer": one(&renderer),
            "drawable_copy": one(&copy),
            "both": one(&both),
            "surface_configure": one(&configure),
            "note": "renderer, drawable_copy and both are counted from the window's first frame \
                to the files' writing (the settle's polls included); surface_configure over the \
                window's whole life, its making included; max_ns is the longest wait of the \
                window's whole life; buckets: 0 under 1 us, b from 2^(b-1) to 2^b us, the last \
                everything longer",
        })
    }

    /// The startup stamps, completed from the bridge and the first frames.
    fn startup_record(&self) -> Startup {
        let bridge = &self.bridge;
        let mut startup = self.startup;
        startup.shown_ns = bridge.shown_ns.load(Ordering::Acquire);
        startup.visible_ns = bridge.visible_ns.load(Ordering::Acquire);
        if let Some(first) = self.frames.first() {
            startup.first_start_ns = first.produce_start_ns;
            startup.first_draw_start_ns = first.produce_start_ns;
            startup.first_drawn_ns = first.rendered_ns.unwrap_or(0);
        }
        let first_presented = self.frames.iter().position(FrameRecord::presented);
        startup.first_skipped =
            u32::try_from(first_presented.unwrap_or(self.frames.len())).unwrap_or(u32::MAX);
        if let Some(first) = first_presented.map(|index| &self.frames[index]) {
            startup.first_acquired_ns = first.acquired_ns.unwrap_or(0);
            startup.first_present_called_ns = first.present_called_ns.unwrap_or(0);
            startup.first_presented_ns = first.presented_ns.unwrap_or(0);
            startup.first_glass = Some(first.glass);
        }
        startup
    }

    /// The `--trailing-pass` arm's times, resolved after the last frame,
    /// into each frame's record. A failed resolve leaves every record
    /// without them and says so.
    fn read_trail(&mut self) {
        let Some(trail) = &self.trail else {
            return;
        };
        match trail.read(&self.shared) {
            Ok(read) => {
                if read.unwritten + read.reversed > 0 {
                    eprintln!(
                        "kui-first-light: trailing pass: {} frames without times ({} not \
                         written, {} reversed)",
                        read.unwritten + read.reversed,
                        read.unwritten,
                        read.reversed
                    );
                }
                for time in read.times {
                    if let Some(record) = self.frames.get_mut(time.record) {
                        record.trail_begin_ns = Some(time.begin_ns);
                        record.trail_end_ns = Some(time.end_ns);
                    }
                }
            }
            Err(error) => eprintln!("kui-first-light: warning: {error}; no frame gets its times"),
        }
    }

    /// Write the files and print the summary.
    fn write_run(&self) -> Result<(), String> {
        let bridge = &self.bridge;
        let startup = self.startup_record();
        let start_ns = self.first_ns;
        let end_ns = match bridge.end_ns.load(Ordering::Acquire) {
            0 => stamp_ns(Instant::now()),
            end => end,
        };
        let summary = Summary::of(&self.frames, end_ns.saturating_sub(start_ns));
        let spans = startup.spans();
        let link_starts = bridge.link_starts.load(Ordering::Relaxed);
        let link_ticks = bridge.link_ticks.load(Ordering::Relaxed);
        let pacer = self.pacer_json();
        let gpu_end = self.gpu_end_json();
        let frame_thread_wakes = self.wakes_json(end_ns.saturating_sub(start_ns));
        let cpu = self.cpu_json(self.cpu_first, self.cpu_last.map(|(cpu, _)| cpu));
        let process_cpu = self.cpu_json(self.process_first, self.process_last);
        let thread_cpu = self.thread_cpu();
        let priority = self.priority();
        let device_lock = self.lock_json();
        let glyphs = self.glyph_read();
        // One block under one lock of stdout: the other window's frame
        // thread writes its own at the same time.
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "kui-first-light {}: {}",
            self.args.name,
            summary.line()
        );
        let _ = writeln!(
            out,
            "kui-first-light {}: device maintain lock: {}",
            self.args.name, device_lock["both"]
        );
        let _ = writeln!(
            out,
            "pacer: {pacer}; gpu end: {gpu_end}; link ticks {link_ticks}; frame thread wakes \
             {frame_thread_wakes}; frame thread CPU: {cpu}; process CPU: {process_cpu}"
        );
        let thread_line = line_or_none(thread_cpu.as_ref(), CpuTable::line);
        let _ = writeln!(out, "thread CPU (% of a core): {thread_line}");
        let priority_line = line_or_none(priority.as_ref(), Priority::line);
        let _ = writeln!(out, "priority: {priority_line}");
        let _ = writeln!(
            out,
            "startup (ms): {}",
            serde_json::to_string(&spans).unwrap_or_default()
        );
        let glyph_line = glyphs.line.as_deref().unwrap_or_default();
        let _ = writeln!(out, "thread priority: {}{glyph_line}", self.priority_json());
        drop(out);
        let check = self.display_check(summary.presented_per_s);
        let refused = run_refused(check.refused.as_deref(), glyphs.refused.as_deref());
        let backing = self.backing(&check).and(glyphs.verdict());
        let Some(dir) = &self.args.frames_out else {
            return backing;
        };
        let name = &self.args.name;
        write_json(
            &dir.join(format!("{name}-frames.json")),
            &json!({
                "version": 1,
                "tool": "kui-first-light",
                "clock": "ns since the process timing epoch (std::time::Instant); OS event \
                    times by kui-host's event clock, presented times by kui-frame's host clock",
                "interval_ns": [start_ns, end_ns],
                "unjoined_readings": self.unjoined,
                "link_starts": link_starts,
                "link_ticks": link_ticks,
                "frame_thread_wakes": frame_thread_wakes,
                "scene": self.scene_json(),
                "pacer": pacer,
                "gpu_end": gpu_end,
                "drawable_configures": self.drawable_configures(),
                "frame_thread_cpu": cpu,
                "process_cpu": process_cpu,
                "thread_cpu": thread_cpu,
                "priority": priority,
                "device_lock": device_lock,
                "thread_priority": self.priority_json(),
                "glyphs": glyphs.files,
                "refused": refused,
                "display_check": check,
                "meta": self.meta,
                "startup": startup,
                "frames": self.frames,
            }),
        )?;
        write_json(
            &dir.join(format!("{name}-summary.json")),
            &json!({
                "version": 1,
                "tool": "kui-first-light",
                "refused": refused,
                "display_check": check,
                "meta": self.meta,
                "startup": startup,
                "startup_ms": spans,
                "summary": summary,
                "unjoined_readings": self.unjoined,
                "link_starts": link_starts,
                "link_ticks": link_ticks,
                "frame_thread_wakes": frame_thread_wakes,
                "pacer": pacer,
                "gpu_end": gpu_end,
                "drawable_configures": self.drawable_configures(),
                "frame_thread_cpu": cpu,
                "process_cpu": process_cpu,
                "thread_cpu": thread_cpu,
                "priority": priority,
                "device_lock": device_lock,
                "thread_priority": self.priority_json(),
                "glyphs": glyphs.files,
                "gpu_util_after_pct": preflight::gpu_util(),
                "windowserver_cpu_after_pct": windowserver_cpu_now(),
                "loop_costs": LOOP_COSTS,
            }),
        )?;
        backing
    }

    /// The run's verdict on its window: refused by the display check, or
    /// its surface not the window server's backing size.
    fn backing(&self, check: &DisplayCheck) -> Result<(), String> {
        match (&check.refused, self.meta.surface_matches_backing) {
            (Some(reason), _) => Err(format!("refused: {reason}")),
            (None, Some(false)) => Err(format!(
                "the surface {:?} is not the window server's backing size (layer {:?})",
                self.meta.surface_px, self.meta.layer
            )),
            _ => Ok(()),
        }
    }

    /// The window loop's iterations, frames and wakes over a run of
    /// `run_ns`.
    fn wakes_json(&self, run_ns: u64) -> serde_json::Value {
        let seconds = run_ns as f64 / 1e9;
        let wakes = self.iterations.saturating_sub(self.built);
        json!({
            "iterations": self.iterations,
            "frames": self.built,
            "wakes": wakes,
            "per_s": if seconds > 0.0 { wakes as f64 / seconds } else { 0.0 },
        })
    }

    /// A glyph scene's summary line, refusal and files' part; nothing for
    /// the bars.
    fn glyph_read(&self) -> GlyphRead {
        #[cfg(feature = "first-light-glyphs")]
        if let Some(glyphs) = &self.glyphs {
            let (summary, files) = glyphs.files(&self.frames, &self.window, &self.shared);
            return GlyphRead {
                line: Some(format!(
                    "\nkui-first-light {}: {}",
                    self.args.name,
                    summary.line()
                )),
                refused: (!summary.refused.is_empty())
                    .then(|| format!("glyph read: {}", summary.refused.join("; "))),
                files: Some(files),
            };
        }
        GlyphRead::default()
    }

    /// The frame thread's and the raster worker's priorities at both
    /// censuses ([`Priorities`]).
    fn priority_json(&self) -> serde_json::Value {
        let Some(first) = &self.threads_first else {
            return serde_json::Value::Null;
        };
        let last = self
            .bridge
            .threads_last
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        json!({
            "first_census": Priorities::of(first, first.taker),
            "last_census": last.as_ref().map(|last| Priorities::of(last, first.taker)),
            "note": "[base, current] (thread_extended_info's pth_priority, pth_curpri) of the \
                frame thread (the first census's taker) and of each kui-raster thread. A process \
                launched under some hosts (certain launcher hosts) runs at 31 whatever its QoS asks, the \
                owner's launch at 47 (F-337; see `priority`, F-375): a read at 31 is pessimistic",
        })
    }

    /// When the bars change, and the window arms in force.
    fn scene_json(&self) -> serde_json::Value {
        let args = &self.args;
        json!({
            "scene": format!("{:?}", args.scene),
            "bars_ms": args.bars_ms,
            "idle_burst_ms": args.idle_burst_ms,
            "burst_frames": args.burst_frames,
            "burst_ms": args.burst_ms,
            "jitter_seed": args.jitter_seed,
            "jitter_span_ns": args.jitter_seed.map(|_| self.meta.pace_period_ns),
            "drawables_arm": args.drawables,
            "keep_link_arm": args.keep_link,
            "pace_plan_arm": format!("{:?}", args.pace_plan),
            "pace_fixed_m_us_arm": args.pace_fixed_m_us,
            "pace_fixed_e_us_arm": args.pace_fixed_e_us,
            "pace_judge_rank_arm": args.pace_judge_rank,
            // Whether the passes were drawn: off without timestamp queries.
            "trailing_pass_arm": self.trail.is_some(),
            "gpu_end_arm": gpu_end_name(args.gpu_end.source()),
        })
    }

    /// The run's end record of its GPU ends: the source the surface took
    /// (the meta's), and its frames that gave no G-time, by cause.
    fn gpu_end_json(&self) -> serde_json::Value {
        json!({
            "source": self.meta.gpu_end,
            "frame_end_misses": self.bridge.frame_end_misses.load(Ordering::Relaxed),
            "wrong_words": self.bridge.wrong_words.load(Ordering::Relaxed),
            "unstamped": self.bridge.unstamped.load(Ordering::Relaxed),
            "errored": self.bridge.errored.load(Ordering::Relaxed),
        })
    }

    /// The layer's drawable configures the run logged.
    fn drawable_configures(&self) -> Vec<[u64; 3]> {
        self.bridge
            .drawable_configures
            .lock()
            .map(|log| log.clone())
            .unwrap_or_default()
    }

    /// The pacer's counts and state at the loop's end; `m_ns` is the
    /// reserve it schedules with, E on the GPU-end plan (kui-host's
    /// `PaceNote::reserve_ns`).
    fn pacer_json(&self) -> serde_json::Value {
        let Some(note) = self.pace else {
            return serde_json::Value::Null;
        };
        let counts = note.counts;
        json!({
            "skips": counts.skips,
            "skipped_targets": counts.skipped_targets,
            "probes": counts.probes,
            "startup_probes": counts.startup_probes,
            "floor_changes": counts.floor_changes,
            "floor_rises": counts.floor_rises,
            "rise_checks": counts.rise_checks,
            "rise_checks_deep": counts.rise_checks_deep,
            "rise_checks_kept": counts.rise_checks_kept,
            "rise_checks_proven": counts.rise_checks_proven,
            "rise_checks_stalled": counts.rise_checks_stalled,
            "suspects_read_clean": counts.suspects_read_clean,
            "floor_late_rises": counts.floor_late_rises,
            "late_readings": counts.late_readings,
            "replans": counts.replans,
            "restores": counts.restores,
            "rebases": counts.rebases,
            "rechecks": counts.rechecks,
            "full_screen_rechecks": counts.full_screen_rechecks,
            "recheck_gpu_waits": counts.recheck_gpu_waits,
            "recheck_gpu_blind": counts.recheck_gpu_blind,
            "recheck_call_blind": counts.recheck_call_blind,
            "lowest_confirms": counts.lowest_confirms,
            "lowest_restores": counts.lowest_restores,
            "keep_alives": counts.keep_alives,
            "keep_alive_deep": counts.keep_alive_deep,
            "acquire_moves": counts.acquire_moves,
            "acquire_kept": counts.acquire_kept,
            "acquire_overruns": counts.acquire_overruns,
            "given_up": counts.given_up,
            "dropped_after_idle": counts.dropped_after_idle,
            "off_after_idle": counts.off_after_idle,
            "floor": note.floor,
            "m_ns": note.reserve_ns,
            "grid_period_ns": note.grid_period_ns,
            "grid_samples": note.grid_samples,
            "drawables": note.drawables,
            "reserve": reserve_json(self.reserve),
        })
    }

    /// The per-thread CPU table, from the census after the first present
    /// call to the main thread's at the run's end.
    fn thread_cpu(&self) -> Option<CpuTable> {
        let first = self.threads_first.as_ref()?;
        let last = self
            .bridge
            .threads_last
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        CpuTable::of(first, last.as_ref()?)
    }

    /// The run's priority (F-375), from the census after the first present
    /// call and the main thread's at the run's end; `None` without the
    /// first.
    fn priority(&self) -> Option<Priority> {
        let first = self.threads_first.as_ref()?;
        let last = self
            .bridge
            .threads_last
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Some(Priority::of(first, last.as_ref()))
    }

    /// A CPU time (the frame thread's or the process's) from the first
    /// frame's start to the newest present call, over that wall time.
    fn cpu_json(&self, first: Option<Duration>, last: Option<Duration>) -> serde_json::Value {
        let (Some(first), Some(last), Some((_, last_ns))) = (first, last, self.cpu_last) else {
            return serde_json::Value::Null;
        };
        let wall_ns = last_ns.saturating_sub(self.first_ns);
        let cpu_ns = u64::try_from(last.saturating_sub(first).as_nanos()).unwrap_or(u64::MAX);
        json!({
            "cpu_ns": cpu_ns,
            "wall_ns": wall_ns,
            "pct_of_a_core": if wall_ns > 0 { 100.0 * cpu_ns as f64 / wall_ns as f64 } else { 0.0 },
        })
    }

    /// The run's display check: the window server's bounds for the
    /// window now, and the rate its view's display link ran at.
    fn display_check(&self, presents_per_s: f64) -> DisplayCheck {
        let meta = &self.meta;
        let number = self.bridge.window_number.load(Ordering::Acquire);
        let display_bounds = window_server::display_bounds(meta.display_id);
        let (bounds, onscreen) = if number > 0 {
            window_server::window_bounds(number)
        } else {
            (None, false)
        };
        let window = WindowRead {
            visible: number > 0,
            bounds,
            onscreen,
        };
        let (link_hz, periods) =
            placement::link_rate_hz(self.frames.iter().filter_map(|f| f.refresh_period_ns));
        let rate = RateCheck {
            expected_hz: placement::display_rate_hz(meta.display_refresh_millihertz),
            link_hz,
            periods,
            tolerance: RATE_TOLERANCE,
            presents_per_s,
            glass_rate_hz: placement::median_interval_hz(
                self.frames
                    .iter()
                    .filter(|f| f.glass == Glass::Exact)
                    .filter_map(|f| f.presented_ns),
            ),
        };
        let refused = placement::verdict(meta.display_id, display_bounds, window, &rate);
        DisplayCheck {
            display_id: meta.display_id,
            bounds_source: BOUNDS_SOURCE,
            display_bounds,
            window,
            rate,
            refused,
        }
    }
}

impl UiCore<SurfaceFrame> for FirstLight {
    fn event(&mut self, event: &HostEvent, _now: Instant) -> bool {
        match event {
            HostEvent::Input(InputEvent::MouseMoved { x, y, timestamp }) => {
                let event_ns = stamp_ns(timestamp.instant);
                let input = self.input.get_or_insert(AnsweredInput {
                    count: 0,
                    event_ns,
                    received_ns: 0,
                    os_time: false,
                    oldest_event_ns: event_ns,
                });
                input.count += 1;
                input.event_ns = event_ns;
                input.received_ns = stamp_ns(timestamp.received);
                input.os_time = timestamp.instant < timestamp.received;
                self.pointer = (*x, *y);
                true
            }
            HostEvent::Resized { geometry } | HostEvent::ScaleFactorChanged { geometry } => {
                self.resize(*geometry)
            }
            #[cfg(feature = "first-light-glyphs")]
            HostEvent::Input(InputEvent::Keyboard {
                event: kui_host::input::KeyboardEvent::Pressed { repeat: false, .. },
                timestamp,
            }) => self
                .glyphs
                .as_mut()
                .is_some_and(|glyphs| glyphs.key_press(stamp_ns(timestamp.instant))),
            _ => false,
        }
    }

    fn next_wake(&mut self, now: Instant) -> ControlFlow {
        if self.first_ns == 0 || self.ended() {
            return ControlFlow::Break;
        }
        self.iterations += 1;
        let now_ns = stamp_ns(now);
        #[cfg(feature = "first-light-glyphs")]
        if let Some(glyphs) = self.glyphs.as_mut() {
            return glyphs.next_wake(now_ns, self.window.wants_glyph_landing());
        }
        if self.bars.due(now_ns) {
            if self.wake_ns.is_none() && self.bars.next_due_ns().is_some() {
                self.wake_ns = Some(now_ns);
            }
            return ControlFlow::Continue;
        }
        self.bars.next_due_ns().map_or(ControlFlow::Break, |due| {
            ControlFlow::WaitUntil(instant_of(due))
        })
    }

    fn build(&mut self, frame: &FrameContext) -> BuildOutcome {
        if self.ended() {
            return BuildOutcome::SKIP;
        }
        self.allocs = Snapshot::now();
        let start_ns = stamp_ns(Instant::now());
        let info = frame.produce.info;
        let mut record = FrameRecord::started(frame.frame_id, stamp_ns(info.now), start_ns);
        if self.first_ns == 0 {
            self.first_ns = start_ns;
            self.cpu_first = thread_cpu_time();
            self.process_first = process_cpu_time();
            self.lock_first = self.lock_waits();
            self.bars.start(start_ns);
            #[cfg(feature = "first-light-glyphs")]
            if let Some(glyphs) = self.glyphs.as_mut() {
                glyphs.start(start_ns, &self.shared);
            }
        }
        if let Some(pace) = frame.pace {
            record.pace_target_ns = Some(pace.target_ns);
            record.pace_call_ns = Some(pace.call_ns);
            record.pace_m_ns = Some(pace.reserve_ns);
            record.pace_margin_ns = pace.margin_ns;
            record.pace_gpu_predicted_ns = pace.gpu_predicted_ns;
            record.pace_lead_held = Some(pace.lead_held);
        }
        #[cfg(feature = "first-light-glyphs")]
        let drawn = match self.glyphs.as_mut() {
            Some(glyphs) => {
                let full = std::mem::take(&mut self.full);
                let (window, delta) = (&mut self.window, &mut self.delta);
                glyphs.frame(&mut record, (start_ns, full), window, delta);
                true
            }
            None => false,
        };
        #[cfg(not(feature = "first-light-glyphs"))]
        let drawn = false;
        if !drawn {
            if let Some(input) = self.input.take() {
                self.scene.move_pointer(self.pointer, &mut self.delta);
                record.input = Some(input);
            }
            if self.bars.due(start_ns) {
                self.scene.tick_bars(&mut self.delta);
                let took = self.bars.took(start_ns);
                record.bars = true;
                record.demand_ns = took.demand_ns;
                record.wake_ns = took.demand_ns.and(self.wake_ns.take());
                record.burst_frame = took.burst_frame;
            }
            if self.full {
                self.scene.full(self.pointer, &mut self.delta);
                self.full = false;
            }
            self.window.apply(&self.delta);
        }
        self.window.render_full(&self.target);
        self.delta.reset();
        record.rendered_ns = Some(stamp_ns(Instant::now()));
        self.built += 1;
        if frame.pace.is_some() {
            // A paced frame's `begin` is the pacer's, and its period the
            // scheduler's held one: the link's own newest tick instead.
            let tick = |word: &AtomicU64| Some(word.load(Ordering::Relaxed)).filter(|ns| *ns > 0);
            record.tick_ns = tick(&self.bridge.tick_ns);
            record.refresh_period_ns = tick(&self.bridge.tick_native_ns);
        } else {
            record.tick_ns = Some(stamp_ns(info.begin));
            record.refresh_period_ns = u64::try_from(info.native_period.as_nanos()).ok();
        }
        self.frames.push(record);
        BuildOutcome::present(Some(RenderOutcome::Full(FullRenderReason::Forced)))
    }

    fn encode(&mut self, frame: &mut SurfaceFrame) {
        let (width, height) = self.target.size();
        frame.encoder.copy_texture_to_texture(
            self.target.texture().as_image_copy(),
            frame.texture.as_image_copy(),
            wgpu::Extent3d {
                width: width.min(frame.texture.width()),
                height: height.min(frame.texture.height()),
                depth_or_array_layers: 1,
            },
        );
        // The frame being encoded is the newest one built.
        if let Some(trail) = &mut self.trail
            && let Some(record) = self.frames.len().checked_sub(1)
        {
            trail.encode(&mut frame.encoder, &frame.texture, record);
        }
    }

    fn presented_call(&mut self, timings: &FrameTimings) {
        let reach = self.args.reach_ns();
        if let Some(record) = self.record(timings.frame_id) {
            record.acquired_ns = timings.stamp(FrameStage::Acquired);
            record.submitted_ns = timings.stamp(FrameStage::Submitted);
            record.present_called_ns = timings.stamp(FrameStage::PresentCalled);
            let (start, called) = (record.produce_start_ns, record.present_called_ns);
            let called_ns = called.unwrap_or(start);
            record.target_ns =
                record
                    .tick_ns
                    .zip(record.refresh_period_ns)
                    .and_then(|(tick, period)| {
                        first_reachable_refresh(start, called, reach, tick, period)
                    });
            self.cpu_last = thread_cpu_time().map(|cpu| (cpu, called_ns));
            self.process_last = process_cpu_time();
        }
        self.count_allocs(timings.frame_id);
        if !self.threads_tried {
            // After the first frame's count: the census allocates. Tried
            // once: a failed census leaves no table, not a census a frame.
            self.threads_tried = true;
            self.threads_first = threads::census(stamp_ns(Instant::now()));
        }
    }

    fn presented(&mut self, frame_id: u64, at: Option<Instant>) {
        if !join_presented(&mut self.frames, frame_id, at.map(stamp_ns)) {
            self.unjoined += 1;
        }
    }

    fn paced(&mut self, frame_id: Option<u64>, pacer: &Pacer, reading: Option<PaceReading>) {
        let note = PaceNote::of(pacer, reading);
        self.pace = Some(note);
        if frame_id.is_none() {
            self.reserve = ReserveEnd::of(&pacer.reserve().report());
        }
        let window = self.frames.len().saturating_sub(super::record::JOIN_WINDOW);
        if let Some(record) = frame_id.and_then(|id| {
            self.frames[window..]
                .iter_mut()
                .rev()
                .find(|record| record.frame_id == id)
        }) {
            record.pace_late = note.reading.map(|reading| reading.late);
            record.pace_floor = note.floor;
            record.pace_skipped_targets = Some(note.counts.skipped_targets);
            record.pace_probes = Some(note.counts.probes);
            record.pace_acquire_moves = Some(note.counts.acquire_moves);
            record.pace_landing = note.reading.map(|reading| landing_name(reading.landing));
            record.gpu_cost_ns = note.reading.and_then(|reading| reading.gpu_ns);
        }
    }

    fn replanned(&mut self, frame_id: u64, pace: PaceStart) {
        if let Some(record) = self.record(frame_id) {
            let planned = record.pace_target_ns.unwrap_or(pace.target_ns);
            record.pace_moved_targets = pace
                .target_ns
                .checked_sub(planned)
                .and_then(|shift| shift.checked_div(pace.period_ns));
            record.pace_target_ns = Some(pace.target_ns);
            record.pace_call_ns = Some(pace.call_ns);
        }
    }

    fn skipped(&mut self, frame_id: u64, outcome: SlotOutcome) {
        if let Some(record) = self.record(frame_id) {
            record.outcome = match outcome {
                SlotOutcome::Occluded => Outcome::SkippedOccluded,
                SlotOutcome::AcquireTimeout => Outcome::SkippedTimeout,
                SlotOutcome::NotVsynced => Outcome::SkippedNotVsynced,
                _ => Outcome::SkippedOutdated,
            };
            record.glass = Glass::NotPresented;
        }
        self.count_allocs(frame_id);
    }

    fn finish(&mut self) {
        if self.bridge.abort.load(Ordering::Acquire) {
            return;
        }
        self.read_trail();
        let outcome = self.write_run();
        *self
            .bridge
            .outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
    }
}

/// Turn the window's open animation off (the `animation-off` first-frame
/// arm).
fn animation_off(window: &Window) -> Result<(), String> {
    ns_window(window)?.setAnimationBehavior(objc2_app_kit_03::NSWindowAnimationBehavior::None);
    Ok(())
}

/// The window's NSWindow (main thread only).
fn ns_window(window: &Window) -> Result<objc2_06::rc::Retained<NSWindow>, String> {
    use objc2_app_kit_03::NSView;
    let handle = window
        .window_handle()
        .map_err(|error| format!("no window handle: {error}"))?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return Err("not an AppKit window".to_owned());
    };
    // SAFETY: the borrowed handle keeps `ns_view` a live NSView for this
    // call, and we are on the main thread (winit's `resumed` and window
    // events).
    let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    view.window()
        .ok_or_else(|| "the view has no window".to_owned())
}

/// Give the view's layer (and so kui-host's Metal layer, which takes it
/// when it is made and follows it) the window's scale: moved to a display
/// of another scale before it shows, the window has the new scale at once,
/// but AppKit hands it to the layer only later, and the surface would be
/// configured against the old backing size.
fn match_layer_scale(window: &Window, scale: f64) -> Result<(), String> {
    let handle = window
        .window_handle()
        .map_err(|error| format!("no window handle: {error}"))?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return Err("not an AppKit window".to_owned());
    };
    // SAFETY: the borrowed handle keeps `ns_view` a live NSView for this
    // call, on the main thread (winit's `resumed`).
    let view: &objc2_app_kit_03::NSView = unsafe { appkit.ns_view.cast().as_ref() };
    // The layer kui-host's surface goes under (it asks for it too).
    view.setWantsLayer(true);
    let layer = view.layer().ok_or("the view has no layer")?;
    if layer.contentsScale() != scale {
        layer.setContentsScale(scale);
    }
    Ok(())
}

/// Move the (not yet shown) window onto `monitor`: its frame at the top
/// left of the display's visible frame, the content `content` points or cut
/// to fit ([`placement::place`]).
fn place_on(
    window: &Window,
    monitor: &MonitorHandle,
    content: (f64, f64),
) -> Result<Placement, String> {
    let ns_window = ns_window(window)?;
    let screen = monitor
        .ns_screen()
        .ok_or_else(|| format!("display {} has no screen", monitor.native_id()))?;
    // SAFETY: winit's pointer is the display's NSScreen, which
    // `NSScreen.screens` keeps alive while the display configuration
    // stands; it is read at once, on the main thread.
    let screen: &NSScreen = unsafe { &*screen.cast::<NSScreen>() };
    let visible = screen.visibleFrame();
    let mut probe = visible;
    (probe.size.width, probe.size.height) = content;
    let frame = ns_window.frameRectForContentRect(probe);
    let placed = placement::place(
        Rect::new(
            visible.origin.x,
            visible.origin.y,
            visible.size.width,
            visible.size.height,
        ),
        (frame.size.width - content.0, frame.size.height - content.1),
        content,
    );
    let mut target = visible;
    (target.origin.x, target.origin.y) = (placed.frame.x, placed.frame.y);
    (target.size.width, target.size.height) = (placed.frame.width, placed.frame.height);
    ns_window.setFrame_display(target, false);
    Ok(placed)
}

/// The window server's records: where it composites a window, and a
/// display's bounds, in its global coordinates (origin at the main
/// display's top left, y down).
mod window_server {
    use std::ffi::c_void;

    use super::Rect;

    type CfRef = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CgPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CgSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CgRect {
        origin: CgPoint,
        size: CgSize,
    }

    impl CgRect {
        fn rect(self) -> Option<Rect> {
            (self.size.width > 0.0 && self.size.height > 0.0).then_some(Rect::new(
                self.origin.x,
                self.origin.y,
                self.size.width,
                self.size.height,
            ))
        }
    }

    /// `kCGWindowListOptionIncludingWindow`: the named window alone.
    const INCLUDING_WINDOW: u32 = 1 << 3;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayBounds(display: u32) -> CgRect;
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CfRef;
        fn CGRectMakeWithDictionaryRepresentation(dict: CfRef, rect: *mut CgRect) -> bool;
        static kCGWindowBounds: CfRef;
        static kCGWindowIsOnscreen: CfRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(array: CfRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
        fn CFDictionaryGetValue(dict: CfRef, key: CfRef) -> CfRef;
        fn CFRelease(object: CfRef);
        static kCFBooleanTrue: CfRef;
    }

    /// The display's bounds; `None` for an unknown display (the call gives
    /// an empty rectangle).
    pub(super) fn display_bounds(display: u32) -> Option<Rect> {
        // SAFETY: a plain call on a display id, any thread.
        unsafe { CGDisplayBounds(display) }.rect()
    }

    /// The window's bounds (`None` if the window server has no record of
    /// it) and whether it is on screen (`kCGWindowIsOnscreen`, absent when
    /// it is not).
    pub(super) fn window_bounds(window_number: u32) -> (Option<Rect>, bool) {
        // SAFETY: the call returns a new (+1) array of window-info
        // dictionaries, or null; any thread.
        let list = unsafe { CGWindowListCopyWindowInfo(INCLUDING_WINDOW, window_number) };
        if list.is_null() {
            return (None, false);
        }
        let mut rect = CgRect::default();
        // SAFETY: `list` is a live CFArray of CFDictionary until the
        // release below; the dictionary and its values are borrowed from it
        // (the get rule) and read before the release; the keys and
        // `kCFBooleanTrue` are constants; `rect` is a valid out-pointer.
        let (found, onscreen) = unsafe {
            let read = (CFArrayGetCount(list) > 0).then(|| {
                let info = CFArrayGetValueAtIndex(list, 0);
                let bounds = CFDictionaryGetValue(info, kCGWindowBounds);
                let found = !bounds.is_null()
                    && CGRectMakeWithDictionaryRepresentation(bounds, &raw mut rect);
                let onscreen = CFDictionaryGetValue(info, kCGWindowIsOnscreen) == kCFBooleanTrue;
                (found, onscreen)
            });
            CFRelease(list);
            read.unwrap_or((false, false))
        };
        (found.then(|| rect.rect()).flatten(), onscreen)
    }
}

/// The layer's drawable count, display sync and sizes, as wgpu-hal and the
/// window server set them.
fn layer_readback(surface: &wgpu::Surface<'_>) -> LayerReadback {
    // SAFETY: `as_hal` requires that the hal surface is not used to break
    // wgpu's own state: the guard lives only for this call, on the thread
    // that owns the surface, which is neither configured nor dropped
    // meanwhile, and the layer is only read, under the lock wgpu-hal itself
    // writes it under.
    let Some(hal) = (unsafe { surface.as_hal::<wgpu::hal::api::Metal>() }) else {
        return LayerReadback::default();
    };
    let layer = hal.render_layer().lock();
    let px = |width: f64, height: f64| (width.round() as u32, height.round() as u32);
    let drawable = layer.drawableSize();
    let bounds = layer.bounds();
    let scale = layer.contentsScale();
    LayerReadback {
        maximum_drawable_count: Some(layer.maximumDrawableCount() as u64),
        display_sync: Some(layer.displaySyncEnabled()),
        drawable_px: Some(px(drawable.width, drawable.height)),
        backing_px: Some(px(bounds.size.width * scale, bounds.size.height * scale)),
    }
}

/// The instant of a stamp on the run's clock.
fn instant_of(stamp: u64) -> Instant {
    kui_frame::timings::instant_from_stamp_ns(stamp).unwrap_or_else(Instant::now)
}

/// A table's or a priority's line for the run's header, `none` without one.
fn line_or_none<T>(value: Option<&T>, line: impl FnOnce(&T) -> String) -> String {
    value.map_or_else(|| "none".to_owned(), line)
}

fn write_json(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("creating {}: {error}", parent.display()))?;
    }
    let file =
        std::fs::File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::to_writer(std::io::BufWriter::new(file), value)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// The GPU-end judge's rank a run starts with (F-281): the arm's, or else
/// the display's.
fn start_judge_rank(args: &Args, display: &PaceDisplay) -> u8 {
    match args.pace_judge_rank {
        Some(rank) => rank,
        None => display.judge_rank(),
    }
}

/// The run's `--pace-*` arms on its window loop: the plan, the fixed lead,
/// and a judge rank that holds on every display. Without one the display's
/// rank holds (F-281).
fn with_arms(
    window_loop: WindowLoop<FirstLight, ArmSurface>,
    args: &Args,
) -> WindowLoop<FirstLight, ArmSurface> {
    let (plan, fixed_lead) = pace_arms(args);
    let window_loop = window_loop.with_pace_arms(plan, fixed_lead);
    match args.pace_judge_rank {
        Some(rank) => window_loop.with_pace_judge_rank(rank),
        None => window_loop,
    }
}

/// The pacer's plan and fixed lead for the run's `--pace-*` arms.
fn pace_arms(args: &Args) -> (PacePlan, Option<i64>) {
    let plan = match args.pace_plan {
        PacePlanArm::GpuEnd => PacePlan::GpuEnd,
        PacePlanArm::Call => PacePlan::Call,
        PacePlanArm::OneSided => PacePlan::OneSided,
    };
    (plan, args.pace_fixed_lead_ns())
}

/// A reserve landing's name in the frame file.
const fn landing_name(landing: Landing) -> &'static str {
    match landing {
        Landing::Off => "off",
        Landing::Clean => "clean",
        Landing::ReserveMiss => "reserve",
        Landing::CostMiss => "cost",
        Landing::Stretch => "stretch",
        Landing::CompositorMiss => "compositor",
        Landing::GpuMiss => "gpu",
    }
}

/// The entry of the key `report` is on; `None` without one.
fn current_entry(report: &ReserveReport) -> Option<ReserveEntry> {
    let key = report.current?;
    report
        .entries
        .iter()
        .flatten()
        .find(|entry| entry.key() == key)
        .copied()
}

/// The reserve at the run's end (F-378): the key the pacer ended on, its
/// counts, and how many keys the run took. The counts are that key's alone
/// (since the reserve first took it as a paced key), where the pacer's
/// counts beside them are the whole run's: they cover the same frames only
/// when the run took one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReserveEnd {
    key: ReserveKey,
    /// The keys with an entry: the run's keys, up to the reserve's
    /// [`kui_frame::RESERVE_KEYS`] (an older key's entry is then reused).
    keys: usize,
    counts: ReserveCounts,
}

impl ReserveEnd {
    /// The reserve at `report`'s end; `None` without a key.
    fn of(report: &ReserveReport) -> Option<Self> {
        current_entry(report).map(|entry| Self {
            key: entry.key(),
            keys: report.entries.iter().flatten().count(),
            counts: entry.counts(),
        })
    }
}

/// The reserve at the run's end (F-378, [`ReserveEnd`]): the key the pacer
/// ended on and the run's key count, then that key's steps, its misses by
/// kind, and the proven and thin misses (F-303) the window's ratchet bar
/// reads beside the pacer's `rise_checks_proven`. `null` (not readable,
/// never zero) without a key, or for a run that did not end paced.
fn reserve_json(end: Option<ReserveEnd>) -> serde_json::Value {
    let Some(ReserveEnd { key, keys, counts }) = end else {
        return serde_json::Value::Null;
    };
    // Every field by name, with no `..`: a new count is a compile error
    // here, not a field the record drops.
    let ReserveCounts {
        steps_up,
        steps_down,
        reserve_misses,
        young_misses,
        cost_misses,
        oscillations,
        stretch_frames,
        compositor_misses,
        gpu_misses,
        proven_misses,
        thin_misses,
    } = counts;
    json!({
        "key": {
            "display": key.display,
            "frame_latency": key.frame_latency,
            "full_screen": key.path.full_screen,
            "work": key.path.work,
        },
        "keys": keys,
        "steps_up": steps_up,
        "steps_down": steps_down,
        "reserve_misses": reserve_misses,
        "young_misses": young_misses,
        "cost_misses": cost_misses,
        "oscillations": oscillations,
        "stretch_frames": stretch_frames,
        "compositor_misses": compositor_misses,
        "gpu_misses": gpu_misses,
        "proven_misses": proven_misses,
        "thin_misses": thin_misses,
    })
}

#[cfg(test)]
mod tests {
    use kui_frame::{
        FrameInfo, FrameKind, LatchPoint, PacePath, Produce, ReserveController, ReserveKey,
        SlotIndex,
    };
    use kui_host::graphics::GpuEndSource;
    use kui_host::input::EventTimestamp;

    use super::super::args::GpuEndArm;
    use super::super::scene::CROSSHAIR;
    use super::super::trail::MARKER;
    use super::*;

    const PERIOD: Duration = Duration::from_nanos(8_333_333);
    const MS: Duration = Duration::from_millis(1);
    /// A 512 x 320 point window at scale 2.
    const WIDTH: u32 = 1024;
    const HEIGHT: u32 = 640;

    fn core(shared: &Arc<DeviceShared>, bridge: &Arc<Bridge>) -> FirstLight {
        core_with(shared, bridge, &[])
    }

    fn core_with(shared: &Arc<DeviceShared>, bridge: &Arc<Bridge>, flags: &[&str]) -> FirstLight {
        let command = std::iter::once("kui-first-light").chain(flags.iter().copied());
        let args = Args::parse_from_checked(command).expect("the flags");
        FirstLight::new(
            args,
            Meta::default(),
            Startup::default(),
            shared,
            Arc::clone(bridge),
            (WIDTH, HEIGHT),
            2.0,
        )
    }

    /// Frame `frame_id` as the scheduler asks for it, its slot starting at
    /// `at`.
    fn frame(frame_id: u64, at: Instant) -> FrameContext {
        FrameContext {
            frame_id,
            produce: Produce {
                info: FrameInfo {
                    slot: SlotIndex(frame_id),
                    begin: at,
                    now: at,
                    target: at + PERIOD,
                    deadline: at + PERIOD,
                    period: PERIOD,
                    native_period: PERIOD,
                    kind: FrameKind::Input,
                },
                budget: PERIOD / 4,
                latch: LatchPoint {
                    at,
                    estimate: Duration::ZERO,
                    reserve: Duration::ZERO,
                },
            },
            pace: None,
        }
    }

    /// A pointer move to (`x`, `y`) points that the OS saw at `at`.
    fn pointer(x: f32, y: f32, at: Instant) -> HostEvent {
        HostEvent::Input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::new(at, at + Duration::from_micros(200), 0),
        })
    }

    /// The drawable's size in the tests.
    const DRAWABLE: wgpu::Extent3d = wgpu::Extent3d {
        width: WIDTH,
        height: HEIGHT,
        depth_or_array_layers: 1,
    };

    /// Encode the core's frame onto a drawable-sized texture, as the
    /// window loop does, after `busy` clear passes on that texture (GPU
    /// work the frame's copy waits for), and return the frame unsubmitted.
    fn encode_only(core: &mut FirstLight, shared: &DeviceShared, busy: u32) -> SurfaceFrame {
        let texture = shared.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("drawable"),
            size: DRAWABLE,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: RetainedTarget::FORMAT,
            // A render attachment as the drawable is, for the trailing pass.
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let mut frame = SurfaceFrame {
            texture,
            encoder: shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default()),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        for _ in 0..busy {
            drop(
                frame
                    .encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("busy"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                store: wgpu::StoreOp::Store,
                            },
                            depth_slice: None,
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    }),
            );
        }
        core.encode(&mut frame);
        frame
    }

    /// Encode the core's frame onto a drawable-sized texture, as the
    /// window loop does, and read it back (B, G, R, A, rows packed).
    fn encode(core: &mut FirstLight, shared: &DeviceShared) -> Vec<u8> {
        let mut frame = encode_only(core, shared, 0);
        let texture = frame.texture.clone();
        // 4096 bytes a row: already a multiple of the copy alignment.
        let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("drawable readback"),
            size: u64::from(WIDTH * 4) * u64::from(HEIGHT),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        frame.encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(WIDTH * 4),
                    rows_per_image: Some(HEIGHT),
                },
            },
            DRAWABLE,
        );
        let index = shared
            .submit(frame.encoder.finish())
            .expect("a live device submits");
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        crate::gpu_wait::submission(shared, &index, "the copy completes");
        slice
            .get_mapped_range()
            .expect("a mapped readback")
            .to_vec()
    }

    /// Whether the crosshair's vertical line covers device column `x` (at
    /// row 10, in the top margin) and its horizontal one row `y` (at
    /// column 10).
    fn crosshair_at(pixels: &[u8], x: u32, y: u32) -> (bool, bool) {
        let cross = |x: u32, y: u32| {
            let i = ((y * WIDTH + x) * 4) as usize;
            let pixel = [pixels[i + 2], pixels[i + 1], pixels[i]];
            pixel
                .iter()
                .zip([CROSSHAIR.r, CROSSHAIR.g, CROSSHAIR.b])
                .all(|(a, b)| a.abs_diff(b) <= 2)
        };
        (
            (x - 2..=x + 2).any(|x| cross(x, 10)),
            (y - 2..=y + 2).any(|y| cross(10, y)),
        )
    }

    #[test]
    fn the_device_lock_waits_count_from_the_first_frame_and_add_the_copy() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        let mut core = core(&shared, &bridge);
        let t0 = Instant::now();
        let empty = || {
            shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default())
                .finish()
        };
        // A copy submit before the run's first frame is not the run's.
        submit_copy(&shared, &bridge.copy_waits, empty());
        assert!(core.build(&frame(1, t0)).present);
        let _ = encode(&mut core, &shared);
        // Two copy submits in the run, through the copy's own path, and two
        // more takes that found the lock held, the shorter one last (made
        // up: nothing contends in a test).
        submit_copy(&shared, &bridge.copy_waits, empty());
        submit_copy(&shared, &bridge.copy_waits, empty());
        let held = |wait_ns: u64, bucket: usize| {
            let mut held = LockWaits {
                taken: 1,
                waited: 1,
                wait_ns,
                max_ns: wait_ns,
                ..LockWaits::default()
            };
            held.buckets[bucket] = 1;
            held
        };
        bridge.copy_waits.add(&held(3_000, 2));
        bridge.copy_waits.add(&held(1_000, 1));
        // A configure's waits, made up too, are their own entry, not in
        // `both`.
        *bridge
            .configure_waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = held(5_000, 3);
        let device_lock = core.lock_json();
        let (renderer, copy, both) = (
            &device_lock["renderer"],
            &device_lock["drawable_copy"],
            &device_lock["both"],
        );
        let taken = renderer["taken"].as_u64().expect("the renderer's takes");
        assert!(taken > 0, "the frame's submit and polls took the lock");
        assert_eq!(renderer["waited"], 0, "one window waits for no one");
        assert_eq!((&copy["taken"], &copy["waited"]), (&json!(4), &json!(2)));
        assert_eq!(both["taken"], taken + 4);
        assert_eq!(
            (&both["waited"], &both["wait_ns"]),
            (&json!(2), &json!(4_000))
        );
        assert_eq!(
            (&both["max_ns"], &both["buckets"][1], &both["buckets"][2]),
            (&json!(3_000), &json!(1), &json!(1))
        );
        let configure = &device_lock["surface_configure"];
        assert_eq!(
            (
                &configure["taken"],
                &configure["waited"],
                &configure["wait_ns"]
            ),
            (&json!(1), &json!(1), &json!(5_000))
        );
        assert_eq!(
            (&configure["max_ns"], &configure["buckets"][3]),
            (&json!(5_000), &json!(1))
        );
    }

    #[test]
    fn an_aborted_run_writes_no_files() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let dir = std::env::temp_dir().join(format!("kui-f198-abort-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temporary directory");
        let flags = ["--frames-out", dir.to_str().expect("a UTF-8 path")];
        let files = |dir: &Path| std::fs::read_dir(dir).expect("the directory").count();
        let aborted = Arc::new(Bridge::default());
        aborted.abort.store(true, Ordering::Release);
        core_with(&shared, &aborted, &flags).finish();
        let outcome = aborted
            .outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let after_abort = files(&dir);
        // The same core, not aborted, writes its files and its outcome.
        let bridge = Arc::new(Bridge::default());
        core_with(&shared, &bridge, &flags).finish();
        let written = bridge
            .outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        let after_run = files(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(outcome.is_none(), "an aborted core leaves no outcome");
        assert_eq!(after_abort, 0, "an aborted core writes no files");
        assert!(written, "a core that is not aborted leaves its outcome");
        assert!(after_run > 0, "a core that is not aborted writes its files");
    }

    #[test]
    fn the_run_subtracts_both_first_readings_and_sums_the_two() {
        let waits = |taken, waited, wait_ns, max_ns, bucket: usize| {
            let mut waits = LockWaits {
                taken,
                waited,
                wait_ns,
                max_ns,
                ..LockWaits::default()
            };
            waits.buckets[bucket] = waited;
            waits
        };
        let first = (waits(4, 1, 500, 500, 1), waits(3, 2, 900, 600, 1));
        // The copy waited once more in the run, longer than any renderer
        // wait.
        let mut copy_now = waits(8, 3, 3_900, 3_000, 1);
        copy_now.buckets = [0; LockWaits::BUCKETS];
        (copy_now.buckets[1], copy_now.buckets[2]) = (2, 1);
        let now = (waits(10, 3, 2_500, 1_200, 1), copy_now);
        let [renderer, copy, both] = lock_run(&now, &first);
        assert_eq!(
            (renderer.taken, renderer.waited, renderer.wait_ns),
            (6, 2, 2_000)
        );
        assert_eq!(
            (copy.taken, copy.waited, copy.wait_ns, copy.buckets[2]),
            (5, 1, 3_000, 1)
        );
        assert_eq!(
            (both.taken, both.waited, both.wait_ns, both.max_ns),
            (11, 3, 5_000, 3_000)
        );
        assert_eq!(
            (renderer.buckets[1], both.buckets[1], both.buckets[2]),
            (2, 2, 1)
        );
    }

    #[test]
    fn a_pointer_move_reaches_the_drawable_and_its_frame_record() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        let mut core = core(&shared, &bridge);
        let t0 = Instant::now();
        // Nothing of its own before the first frame, which the window's
        // visibility report brings.
        assert_eq!(core.next_wake(t0), ControlFlow::Break);

        assert!(core.event(&pointer(100.0, 80.0, t0), t0));
        assert!(core.build(&frame(1, t0)).present);
        let pixels = encode(&mut core, &shared);
        // The crosshair, at the pointer times the scale, on the drawable.
        assert_eq!(crosshair_at(&pixels, 200, 160), (true, true));
        assert_eq!(crosshair_at(&pixels, 600, 400), (false, false));

        // The loop's stamps for the frame land in its record, and its
        // presented time after them.
        let mut timings = FrameTimings::new(1);
        timings.set_stamp(FrameStage::Acquired, t0 + MS);
        timings.set_stamp(FrameStage::Submitted, t0 + 2 * MS);
        timings.set_stamp(FrameStage::PresentCalled, t0 + 3 * MS);
        core.presented_call(&timings);
        let record = core.frames[0];
        assert_eq!(
            record.input.map(|input| (input.count, input.os_time)),
            Some((1, true))
        );
        assert_eq!(record.input.map(|input| input.event_ns), Some(stamp_ns(t0)));
        assert_eq!(
            (
                record.acquired_ns,
                record.submitted_ns,
                record.present_called_ns
            ),
            (
                Some(stamp_ns(t0 + MS)),
                Some(stamp_ns(t0 + 2 * MS)),
                Some(stamp_ns(t0 + 3 * MS))
            )
        );
        assert_eq!(record.tick_ns, Some(stamp_ns(t0)));
        assert!(record.target_ns.is_some());
        let glass = t0 + 12 * MS;
        core.presented(1, Some(glass));
        assert_eq!(
            (core.frames[0].glass, core.frames[0].presented_ns),
            (Glass::Exact, Some(stamp_ns(glass)))
        );
        // The bars come due on their own, one period after the first frame.
        assert!(matches!(core.next_wake(t0), ControlFlow::WaitUntil(_)));

        // The crosshair follows the next move.
        let t1 = t0 + PERIOD;
        assert!(core.event(&pointer(300.0, 200.0, t1), t1));
        assert!(core.build(&frame(2, t1)).present);
        let pixels = encode(&mut core, &shared);
        assert_eq!(crosshair_at(&pixels, 600, 400), (true, true));
        assert_eq!(crosshair_at(&pixels, 200, 160), (false, false));
        // Its acquire failed: a skipped frame takes no reading.
        core.skipped(2, SlotOutcome::Occluded);
        assert_eq!(
            (core.frames[1].outcome, core.frames[1].glass),
            (Outcome::SkippedOccluded, Glass::NotPresented)
        );
        core.presented(2, Some(glass));
        assert_eq!(core.unjoined, 1);

        // The run's end: no frame of its own and none built.
        bridge.end_ns.store(stamp_ns(t1), Ordering::Release);
        assert_eq!(core.next_wake(t1), ControlFlow::Break);
        assert_eq!(core.build(&frame(3, t1)), BuildOutcome::SKIP);
        assert_eq!(core.frames.len(), 2);
    }

    /// A change after idle records when it fell due and when the host woke
    /// for it, and the run counts the loop's iterations and its frames
    /// (the wakes that built nothing are the difference).
    #[test]
    fn a_change_after_idle_records_its_demand_and_the_wake_for_it() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        let mut core = core_with(&shared, &bridge, &["--idle-burst-ms", "1"]);
        // The first frame starts the schedule: a change 1 ms after its start.
        assert_eq!(
            core.build(&frame(1, Instant::now())),
            BuildOutcome::present(Some(RenderOutcome::Full(FullRenderReason::Forced)))
        );
        let first_start = core.frames[0].produce_start_ns;
        assert!(!core.frames[0].bars);
        std::thread::sleep(2 * MS);
        let woke = Instant::now();
        assert_eq!(core.next_wake(woke), ControlFlow::Continue);
        assert!(core.build(&frame(2, woke)).present);
        let record = core.frames[1];
        assert!(record.bars);
        assert_eq!(record.demand_ns, Some(first_start + 1_000_000));
        assert_eq!(record.wake_ns, Some(stamp_ns(woke)));
        assert!(record.produce_start_ns >= stamp_ns(woke));
        assert_eq!(record.burst_frame, Some(0));
        // The next change is 1 ms after this frame's start: a timed wake,
        // with no stamp held for it yet.
        assert!(matches!(core.next_wake(woke), ControlFlow::WaitUntil(_)));
        assert_eq!(core.wake_ns, None);
        assert_eq!((core.iterations, core.built), (2, 2));
    }

    /// A paced frame's record carries the GPU-end plan it was planned with
    /// (E, g_hat, held) from its start, and how the pacer read it (its
    /// landing, its G-time) from its reading, filed under its own frame
    /// when the reading comes after a later frame's start.
    #[test]
    fn a_paced_frames_record_carries_its_gpu_end_plan_and_reading() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        let mut core = core(&shared, &bridge);
        let at = Instant::now();
        let planned = |frame_id: u64, margin_ns, held| FrameContext {
            pace: Some(PaceStart {
                target_ns: stamp_ns(at) + frame_id * 8_333_333,
                glass_ns: stamp_ns(at) + (frame_id + 2) * 8_333_333,
                call_ns: stamp_ns(at) + frame_id * 8_333_333 - 700_000,
                reserve_ns: 700_000,
                period_ns: 8_333_333,
                margin_ns,
                gpu_predicted_ns: Some(900_000),
                lead_held: held,
            }),
            ..frame(frame_id, at + PERIOD * u32::try_from(frame_id).unwrap_or(0))
        };
        assert!(core.build(&planned(1, Some(-200_000), false)).present);
        assert!(core.build(&planned(2, None, true)).present);
        // A pacer on a display, so its reserve has a key whose counts a
        // per-frame read would take.
        let mut pacer = Pacer::new();
        pacer.follow(PaceDisplay {
            id: 1,
            period_ns: 8_333_333,
            kind: kui_frame::RefreshKind::Adaptive,
        });
        let reading = PaceReading {
            late: 1,
            landing: Landing::GpuMiss,
            gpu_ns: Some(1_234_000),
            gpu_end_ns: Some(5_000_000),
            ..PaceReading::default()
        };
        core.paced(Some(1), &pacer, Some(reading));
        assert_eq!(core.reserve, None, "read only at the loop's end");
        let first = core.frames[0];
        assert_eq!(first.pace_margin_ns, Some(-200_000));
        assert_eq!(first.pace_gpu_predicted_ns, Some(900_000));
        assert_eq!(first.pace_lead_held, Some(false));
        assert_eq!(first.pace_landing, Some("gpu"));
        assert_eq!(first.gpu_cost_ns, Some(1_234_000));
        let second = core.frames[1];
        assert_eq!(
            (
                second.pace_margin_ns,
                second.pace_lead_held,
                second.pace_landing
            ),
            (None, Some(true), None)
        );
        let json = serde_json::to_value(first).expect("a record");
        assert_eq!(json["pace_landing"], "gpu");
        assert_eq!(json["gpu_cost_ns"], 1_234_000);
        // The loop's end: the reserve's counts on the pacer's key (F-378).
        core.paced(None, &pacer, None);
        let end = core.reserve.expect("the end read");
        assert_eq!(
            (end.key.display, end.keys, end.counts),
            (1, 1, ReserveCounts::default()),
            "a new key's"
        );
        assert_eq!(core.pacer_json()["reserve"]["proven_misses"], 0);
        assert_eq!(core.pacer_json()["rise_checks_stalled"], 0);
        assert_eq!(core.pacer_json()["suspects_read_clean"], 0);
        assert_eq!(core.pacer_json()["floor_late_rises"], 0);
    }

    /// The `--trailing-pass` arm, headless: each encoded frame
    /// ends with its timestamped pass, and after the run its record gets the
    /// pass's GPU times on the run's clock, begin before end, both between
    /// the frame's encode starting and the CPU seeing the frame done. A
    /// timestamp left on the GPU's own clock, or converted with a wrong
    /// offset, falls outside. Without the arm no pass is drawn and no frame
    /// gets times.
    #[test]
    fn the_trailing_pass_records_each_frames_gpu_times_on_the_run_clock() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        let mut traced = core_with(&shared, &bridge, &["--trailing-pass"]);
        assert!(
            traced.trail.is_some(),
            "the test's device has timestamp queries"
        );
        let t0 = Instant::now();
        let mut bounds = Vec::new();
        for frame_id in 1..=3_u32 {
            let at = t0 + PERIOD * frame_id;
            assert!(traced.event(&pointer(100.0 + 10.0 * frame_id as f32, 80.0, at), at));
            assert!(traced.build(&frame(u64::from(frame_id), at)).present);
            let before = stamp_ns(Instant::now());
            let _ = encode(&mut traced, &shared);
            bounds.push((before, stamp_ns(Instant::now())));
        }
        traced.read_trail();
        assert_eq!(traced.frames.len(), bounds.len());
        for (record, &(before, after)) in traced.frames.iter().zip(&bounds) {
            let begin = record.trail_begin_ns.expect("the pass's begin");
            let end = record.trail_end_ns.expect("the pass's end");
            assert!(
                before <= begin && begin <= end && end <= after,
                "frame {}: encode {before} <= begin {begin} <= end {end} <= done {after}",
                record.frame_id
            );
        }

        let mut plain = core(&shared, &bridge);
        assert!(plain.trail.is_none());
        assert!(plain.build(&frame(1, t0)).present);
        let _ = encode(&mut plain, &shared);
        plain.read_trail();
        assert_eq!(
            (plain.frames[0].trail_begin_ns, plain.frames[0].trail_end_ns),
            (None, None)
        );
    }

    /// The trailing pass's times are read only after the run's last frames
    /// finish: read straight after frames that nobody waited for, one of
    /// them [`BUSY`] clear passes long (the last in half the runs, a middle
    /// one in the others), no frame's timestamp is unwritten, in each of
    /// [`RUNS`] runs. A resolve run beside the last frames reads timestamps
    /// the GPU has not written yet: without the wait, the last frame lost
    /// its times in about half the runs. A pass that ends before it begins,
    /// which a loaded GPU can report, is not the wait's to answer.
    #[test]
    fn the_trailing_pass_is_read_after_the_last_frames_finish() {
        const FRAMES: u32 = 8;
        /// Clear passes before the busy frame: milliseconds of GPU time.
        const BUSY: u32 = 512;
        const RUNS: u32 = 6;
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        for run in 0..RUNS {
            let busy_frame = if run % 2 == 0 { FRAMES } else { FRAMES / 2 };
            let mut traced = core_with(&shared, &bridge, &["--trailing-pass"]);
            let t0 = Instant::now();
            for frame_id in 1..=FRAMES {
                let at = t0 + PERIOD * frame_id;
                assert!(traced.event(&pointer(100.0 + 10.0 * frame_id as f32, 80.0, at), at));
                assert!(traced.build(&frame(u64::from(frame_id), at)).present);
                let busy = if frame_id == busy_frame { BUSY } else { 0 };
                let frame = encode_only(&mut traced, &shared, busy);
                let _ = shared.submit(frame.encoder.finish());
            }
            let trail = traced
                .trail
                .as_ref()
                .expect("the test's device has timestamp queries");
            let read = trail.read(&shared).expect("the run's passes resolve");
            assert_eq!(
                (read.unwritten, read.times.len() + read.reversed),
                (0, FRAMES as usize),
                "run {run} (busy frame {busy_frame}): (unwritten, frames read) of {read:?}"
            );
        }
    }

    /// The trailing pass runs after the frame's copy onto the drawable: a
    /// pass whose draw writes its marker leaves it at pixel (0, 0), where
    /// a pass encoded before the copy is overwritten by it. The window
    /// arm's pass, which writes nothing, goes through the same `encode`.
    /// Without the pass, pixel (0, 0) is the scene's (the control).
    #[test]
    fn the_trailing_pass_runs_after_the_frames_copy() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        let rgba = |pixels: &[u8]| [pixels[2], pixels[1], pixels[0], pixels[3]];
        let mut marked = core_with(&shared, &bridge, &["--trailing-pass"]);
        marked.trail = TrailingPass::writing_its_marker(&shared, RetainedTarget::FORMAT, 4);
        assert!(
            marked.trail.is_some(),
            "the test's device has timestamp queries"
        );
        assert!(marked.build(&frame(1, Instant::now())).present);
        assert_eq!(
            rgba(&encode(&mut marked, &shared)),
            MARKER,
            "the pass's draw is the drawable's last write"
        );

        let mut plain = core(&shared, &bridge);
        assert!(plain.build(&frame(1, Instant::now())).present);
        assert_ne!(rgba(&encode(&mut plain, &shared)), MARKER);
    }

    /// Each `--pace-plan` arm reaches the pacer as its plan, with its fixed
    /// m or E in ns.
    #[test]
    fn the_pace_arms_reach_the_pacer_as_named() {
        let arms = |flags: &[&str]| {
            let command = std::iter::once("kui-first-light").chain(flags.iter().copied());
            pace_arms(&Args::parse_from_checked(command).expect("the flags"))
        };
        assert_eq!(arms(&[]), (PacePlan::GpuEnd, None));
        assert_eq!(
            arms(&["--pace-fixed-e-us", "-717"]),
            (PacePlan::GpuEnd, Some(-717_000))
        );
        assert_eq!(
            arms(&["--pace-plan", "call", "--pace-fixed-m-us", "900"]),
            (PacePlan::Call, Some(900_000))
        );
        assert_eq!(
            arms(&["--pace-plan", "one-sided"]),
            (PacePlan::OneSided, None)
        );
    }

    /// `--gpu-end` (F-253): each value parses to the surface's source of
    /// the same name, which the meta and the scene record; the product's
    /// frame end is the default (kui-host's own), and no other source is
    /// offered.
    #[test]
    fn the_gpu_end_arm_parses_to_the_source_of_its_name() {
        use clap::ValueEnum;

        let parse = |flags: &[&str]| {
            Args::parse_from_checked(
                std::iter::once("kui-first-light").chain(flags.iter().copied()),
            )
        };
        for (flags, arm, source) in [
            (&[][..], GpuEndArm::FrameEnd, GpuEndSource::FrameEnd),
            (
                &["--gpu-end", "sentinel"],
                GpuEndArm::Sentinel,
                GpuEndSource::Sentinel,
            ),
            (
                &["--gpu-end", "frame-end"],
                GpuEndArm::FrameEnd,
                GpuEndSource::FrameEnd,
            ),
        ] {
            let args = parse(flags).expect("the flags");
            assert_eq!(
                (args.gpu_end, args.gpu_end.source()),
                (arm, source),
                "{flags:?}"
            );
            let value = arm.to_possible_value().expect("a flag value");
            assert_eq!(
                gpu_end_name(source),
                value.get_name(),
                "{flags:?}: the files name the source by its flag value"
            );
        }
        for bad in ["pre-encoded-sentinel", "frame", ""] {
            assert!(
                parse(&["--gpu-end", bad]).is_err(),
                "--gpu-end {bad} parsed"
            );
        }
        // The demo runs the product: kui-host's default source.
        assert_eq!(
            parse(&[]).expect("no flags").gpu_end.source(),
            GpuEndSource::DEFAULT,
            "the default arm is kui-host's default source"
        );
        assert_eq!(GpuEndArm::default().source(), GpuEndSource::DEFAULT);
    }

    /// The `--gpu-end` arm's records (F-253): both files' meta name the
    /// source the surface took and the scene the arm asked for, and both
    /// files' end record carry it with the frames that gave no G-time, as
    /// the presenter hands them to the bridge, each cause apart (a
    /// frame-end run's misses, a sync-word run's wrong words, and entries
    /// read with a 0 end time or errored).
    #[test]
    fn the_gpu_end_source_and_its_misses_reach_both_files() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let dir =
            std::env::temp_dir().join(format!("kui-first-light-gpu-end-{}", std::process::id()));
        let out = dir.to_str().expect("a UTF-8 temp dir").to_owned();
        let read = |name: &str| -> serde_json::Value {
            let path = dir.join(name);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            serde_json::from_str(&text).expect("a JSON file")
        };
        // Each arm's flag value is its source's name in the files.
        let causes = |frame_end_misses, wrong_words, unstamped, errored| GpuEndDropped {
            frame_end_misses,
            wrong_words,
            unstamped,
            errored,
        };
        for (arm, dropped) in [
            ("frame-end", causes(3, 0, 5, 7)),
            ("sentinel", causes(0, 2, 0, 11)),
        ] {
            let bridge = Arc::new(Bridge::default());
            let mut core = core_with(
                &shared,
                &bridge,
                &["--gpu-end", arm, "--frames-out", &out, "--name", arm],
            );
            // As `open` records it: the source the surface took the arm as.
            core.meta.gpu_end = gpu_end_name(core.args.gpu_end.source());
            bridge.note_gpu_end_dropped(dropped);
            assert_eq!(
                core.build(&frame(1, Instant::now())),
                BuildOutcome::present(Some(RenderOutcome::Full(FullRenderReason::Forced)))
            );
            // No window: the display check refuses the run, and the files
            // are written all the same.
            let _refused = core.write_run();
            let end = serde_json::json!({
                "source": arm,
                "frame_end_misses": dropped.frame_end_misses,
                "wrong_words": dropped.wrong_words,
                "unstamped": dropped.unstamped,
                "errored": dropped.errored,
            });
            for file in [format!("{arm}-frames.json"), format!("{arm}-summary.json")] {
                let json = read(&file);
                assert_eq!(json["meta"]["gpu_end"], arm, "{file}: the meta's source");
                assert_eq!(json["gpu_end"], end, "{file}: the end record");
            }
            assert_eq!(
                read(&format!("{arm}-frames.json"))["scene"]["gpu_end_arm"],
                arm,
                "the scene's arm"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The scene records the judge rank the run was given (F-281), which
    /// the reader checks against the arm's name: none by default.
    #[test]
    fn the_scene_records_the_judge_rank() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let bridge = Arc::new(Bridge::default());
        let cases: [(&[&str], serde_json::Value); 2] =
            [(&[], json!(null)), (&["--pace-judge-rank", "6"], json!(6))];
        for (flags, rank) in cases {
            let core = core_with(&shared, &bridge, flags);
            assert_eq!(core.scene_json()["pace_judge_rank_arm"], rank, "{flags:?}");
        }
    }

    /// A run starts at its display's judge rank, or at the arm's (F-281):
    /// the meta records which.
    #[test]
    fn a_run_starts_at_its_displays_judge_rank_or_the_arms() {
        use kui_frame::RefreshKind::{Adaptive, Fixed};
        let display = |period_ns, kind| PaceDisplay {
            id: 1,
            period_ns,
            kind,
        };
        let (panel, dell) = (display(8_333_333, Adaptive), display(6_057_708, Fixed));
        for (flags, on, rank) in [
            (&[][..], panel, 1),
            (&[][..], dell, 6),
            (&["--pace-judge-rank", "1"][..], dell, 1),
            (&["--pace-judge-rank", "6"][..], panel, 6),
        ] {
            let command = std::iter::once("kui-first-light").chain(flags.iter().copied());
            let args = Args::parse_from_checked(command).expect("the flags");
            assert_eq!(start_judge_rank(&args, &on), rank, "{flags:?} on {on:?}");
        }
    }

    /// The pacer's end record carries the key the run ended on, its key
    /// count and that key's counts, each under its own name (every value
    /// distinct, so a swap of any two shows), and `null` without a key.
    #[test]
    fn the_pacer_record_carries_the_reserves_counts() {
        assert_eq!(reserve_json(None), serde_json::Value::Null);
        let end = ReserveEnd {
            key: ReserveKey {
                display: 7,
                frame_latency: 3,
                path: PacePath {
                    full_screen: true,
                    work: 2,
                },
            },
            keys: 4,
            counts: ReserveCounts {
                steps_up: 11,
                steps_down: 12,
                reserve_misses: 13,
                young_misses: 14,
                cost_misses: 15,
                oscillations: 16,
                stretch_frames: 17,
                compositor_misses: 18,
                gpu_misses: 19,
                proven_misses: 20,
                thin_misses: 21,
            },
        };
        assert_eq!(
            reserve_json(Some(end)),
            json!({
                "key": {"display": 7, "frame_latency": 3, "full_screen": true, "work": 2},
                "keys": 4,
                "steps_up": 11,
                "steps_down": 12,
                "reserve_misses": 13,
                "young_misses": 14,
                "cost_misses": 15,
                "oscillations": 16,
                "stretch_frames": 17,
                "compositor_misses": 18,
                "gpu_misses": 19,
                "proven_misses": 20,
                "thin_misses": 21,
            })
        );
    }

    /// The end record reads the reserve's current key: none before a key,
    /// then the key the reserve is on, not the first it took, and counts
    /// the keys the run took.
    #[test]
    fn the_end_record_reads_the_reserves_current_key() {
        let mut reserve = ReserveController::new();
        assert_eq!(current_entry(&reserve.report()), None);
        assert_eq!(ReserveEnd::of(&reserve.report()), None);
        let key = |display| ReserveKey {
            display,
            frame_latency: 2,
            path: PacePath::WINDOWED,
        };
        let on = |reserve: &ReserveController| current_entry(&reserve.report()).map(|e| e.key());
        reserve.follow_paced(key(1), PERIOD);
        reserve.follow_paced(key(2), PERIOD);
        assert_eq!(on(&reserve), Some(key(2)));
        reserve.follow_paced(key(1), PERIOD);
        assert_eq!(on(&reserve), Some(key(1)));
        let end = ReserveEnd::of(&reserve.report()).expect("a key");
        assert_eq!((end.key, end.keys), (key(1), 2));
    }

    /// A glyph scene's core on a device of its own (one raster worker a
    /// device), the product's worker serving it, its window counting its
    /// glyph records.
    #[cfg(feature = "first-light-glyphs")]
    fn glyph_core(
        shared: &Arc<DeviceShared>,
        device: &glyph_core::GlyphDevice,
        flags: &[&str],
    ) -> FirstLight {
        let bridge = Arc::new(Bridge::default());
        let keys = device.keys(shared, 2.0).expect("the prewarm lands");
        let mut core = core_with(shared, &bridge, flags).with_glyphs(keys, &WakeSlot::new());
        core.window.set_count_glyphs(true);
        core
    }

    /// The glyph read's scroll through the product's raster worker,
    /// headless, through every phase: every run is drawn texel for pixel
    /// (none transformed), the slow scroll's control rows assign only
    /// resident keys and never wait, its new rows, the fling's and the
    /// flood's are first uses, the rest's end starts the flood, and the
    /// frames' waits, differenced per frame, are the renderer's own timing
    /// of them.
    #[cfg(feature = "first-light-glyphs")]
    #[test]
    fn the_glyph_scroll_draws_through_the_product_worker() {
        use super::super::glyph_scene::{
            FLING, FLING_ROWS, FLOOD, REST, ROW, SHOWN, SLOW, SLOW_EVERY,
        };
        let options = DeviceOptions {
            glyph_heap_bytes: 128 << 20,
            ..DeviceOptions::default()
        };
        let shared = DeviceShared::new(&options)
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let device = glyph_core::GlyphDevice::start(&shared).expect("the device's worker");
        let mut core = glyph_core(&shared, &device, &["--scene", "glyphs-scroll"]);
        let t0 = Instant::now();
        let mut build = |id: u64| assert!(core.build(&frame(id, t0 + PERIOD * id as u32)).present);
        let rest = u64::from(FLING + SLOW) + 1;
        (1..=rest).for_each(&mut build);
        // The rest asks for no frame (one then only lands rasters) until
        // its end, which starts the flood; then the fling again.
        let ended = Instant::now() + REST + MS;
        assert_eq!(core.next_wake(ended), ControlFlow::Continue);
        let mut build = |id: u64| assert!(core.build(&frame(id, t0 + PERIOD * id as u32)).present);
        (rest + 1..=rest + u64::from(FLOOD) + 1).for_each(&mut build);
        let glyphs = core.window.counters().glyphs;
        assert_eq!(
            (glyphs.transformed_runs, glyphs.stale, glyphs.out_of_range),
            (0, 0, 0),
            "{glyphs:?}"
        );
        assert_eq!(glyphs.unplaced, 0, "{glyphs:?}");
        let frame_of = |at: usize| core.frames[at].glyph.expect("a glyph frame");
        for at in 0..FLING as usize {
            let g = frame_of(at);
            assert_eq!(
                g.requested,
                u64::from(FLING_ROWS * ROW),
                "frame {at}: {g:?}"
            );
            assert_eq!(g.wait_taken, g.waited, "frame {at}: {g:?}");
        }
        let mut control = 0;
        for taken in 0..SLOW {
            let at = (FLING + taken) as usize;
            let g = frame_of(at);
            if taken.is_multiple_of(SLOW_EVERY) {
                assert_eq!(g.requested, u64::from(ROW), "frame {at}: {g:?}");
            } else {
                control += 1;
                assert_eq!(
                    (g.assigned, g.resident, g.requested, g.waited),
                    (u64::from(ROW), u64::from(ROW), 0, 0),
                    "control frame {at}"
                );
            }
        }
        assert_eq!(control, SLOW - SLOW / SLOW_EVERY);
        let rest = (FLING + SLOW) as usize;
        assert_eq!((frame_of(rest).assigned, frame_of(rest).requested), (0, 0));
        for at in rest + 1..=rest + FLOOD as usize {
            let g = frame_of(at);
            assert_eq!(
                g.requested,
                u64::from(SHOWN * ROW),
                "flood frame {at}: {g:?}"
            );
            assert_eq!(g.wait_taken, g.waited, "flood frame {at}: {g:?}");
        }
        let again = frame_of(rest + FLOOD as usize + 1);
        assert_eq!(again.requested, u64::from(FLING_ROWS * ROW), "{again:?}");
        let read = core.glyphs.as_ref().expect("a glyph read");
        let (summary, files) = read.files(&core.frames, &core.window, &core.shared);
        assert!(summary.waited > 0, "{summary:?}");
        assert!(
            !(summary.refused.iter()).any(|r| r.starts_with("frame ") || r.contains("renderer's")),
            "{:?}",
            summary.refused
        );
        assert_eq!(files["atlas"]["qos_failures"], 0);
        // The flood, the heaviest delta, draws in full.
        let errors = (
            files["resync_requests"].as_u64(),
            files["row_errors"].as_u64(),
        );
        assert_eq!(errors, (Some(0), Some(0)));
        // A row past the row table: the renderer draws without it, and the
        // read is void.
        let mut past = super::super::glyph_scene::delta();
        let row = kui_records::PropId::new(4_000, 0).expect("a row id");
        past.write_row(
            row,
            kui_records::RowLocal::new(None, kui_records::RowKind::Affine),
        );
        core.window.apply(&past);
        let read = core.glyphs.as_ref().expect("a glyph read");
        let (summary, files) = read.files(&core.frames, &core.window, &core.shared);
        let errors = (
            files["resync_requests"].as_u64(),
            files["row_errors"].as_u64(),
        );
        assert_eq!(errors, (Some(0), Some(1)));
        let renderer = "the renderer asked for 0 resyncs and met 1 row errors";
        assert!(
            summary.refused.iter().any(|r| r.starts_with(renderer)),
            "{:?}",
            summary.refused
        );
    }

    /// The echo through the product's raster worker, from injected key
    /// presses: an ASCII edit assigns one resident key and never waits; a
    /// fresh one makes a first use and waits for it. A key's release and
    /// its repeats are not presses. A scale change at the same pixel size,
    /// and a frame that drew less than its delta, void the read.
    #[cfg(feature = "first-light-glyphs")]
    #[test]
    fn the_glyph_echo_answers_key_presses_through_the_product_worker() {
        use super::super::glyph_read::EchoKind;
        use kui_host::input::{Key, KeyboardEvent, Modifiers, PhysicalKey};
        let options = DeviceOptions {
            glyph_heap_bytes: 128 << 20,
            ..DeviceOptions::default()
        };
        let shared = DeviceShared::new(&options)
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let device = glyph_core::GlyphDevice::start(&shared).expect("the device's worker");
        let flags = ["--scene", "glyphs-echo", "--echo-arm", "input"];
        let mut core = glyph_core(&shared, &device, &flags);
        let t0 = Instant::now();
        let press = |at: Instant, repeat: bool| {
            HostEvent::Input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Character('e'),
                    physical_key: PhysicalKey::Unidentified,
                    modifiers: Modifiers::default(),
                    repeat,
                    text: None,
                    command: None,
                },
                timestamp: EventTimestamp::new(at, at, 0),
            })
        };
        // The first frame is FULL: no echo.
        assert!(core.build(&frame(1, t0)).present);
        assert_eq!(core.next_wake(t0), ControlFlow::Break, "no key, no frame");
        for id in 2..=9 {
            let at = t0 + PERIOD * id;
            assert!(
                core.event(&press(at, false), at),
                "the echo takes the press"
            );
            assert!(core.build(&frame(u64::from(id), at)).present);
            let g = core
                .frames
                .last()
                .and_then(|f| f.glyph)
                .expect("a glyph frame");
            let echo = g.echo.expect("an echo");
            assert_eq!(echo.stamp_ns, stamp_ns(at));
            if id % 2 == 0 {
                assert_eq!(echo.kind, EchoKind::Ascii);
                assert_eq!(
                    (g.assigned, g.resident, g.waited),
                    (1, 1, 0),
                    "frame {id}: {g:?}"
                );
            } else {
                assert_eq!(echo.kind, EchoKind::Fresh);
                assert_eq!((g.assigned, g.requested), (1, 1), "frame {id}: {g:?}");
                // It waits, unless the worker rastered it before the apply
                // looked: then this frame's glyph landed in-frame (an
                // earlier frame's timed-out glyph may also land late here).
                assert_eq!(g.wait_taken, g.waited, "frame {id}: {g:?}");
                assert!(
                    g.waited == 1 || g.landed - g.late_landed == 1,
                    "frame {id}: {g:?}"
                );
            }
        }
        // A key's release and its repeats are not the echo's presses: the
        // next frame has no echo.
        let at = t0 + PERIOD * 10;
        let release = HostEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Released {
                key: Key::Character('e'),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
            },
            timestamp: EventTimestamp::new(at, at, 0),
        });
        assert!(!core.event(&release, at), "a release is no press");
        assert!(!core.event(&press(at, true), at), "a repeat is no press");
        assert!(core.build(&frame(10, at)).present);
        let g = core
            .frames
            .last()
            .and_then(|f| f.glyph)
            .expect("a glyph frame");
        assert!(g.echo.is_none(), "{g:?}");
        let read = |core: &FirstLight| {
            let glyphs = core.glyphs.as_ref().expect("a glyph read");
            let (summary, files) = glyphs.files(&core.frames, &core.window, &core.shared);
            let errors = (
                files["resync_requests"].as_u64(),
                files["row_errors"].as_u64(),
            );
            (summary.refused, errors)
        };
        let voids = |refused: &[String]| {
            let scale = refused.iter().any(|r| r.contains("scale changed"));
            let renderer = refused
                .iter()
                .any(|r| r.contains("1 resyncs and met 0 row errors"));
            (scale, renderer)
        };
        let (refused, errors) = read(&core);
        assert_eq!(
            (voids(&refused), errors),
            ((false, false), (Some(0), Some(0)))
        );
        // The window moves to a display of scale 1 at the same pixel size:
        // no new target, but the keys are scale 2's.
        let (width, height) = core.target.size();
        let moved = WindowGeometry::from_logical_pixels(width, height, 1.0);
        assert!(!core.resize(moved), "the same pixel size");
        // An overflowed delta: the renderer keeps its picture and asks for
        // a resync.
        let mut overflowed = super::super::glyph_scene::delta();
        overflowed.flags.insert(kui_records::DeltaFlags::OVERFLOWED);
        core.window.apply(&overflowed);
        let (refused, errors) = read(&core);
        assert_eq!(voids(&refused), (true, true), "{refused:?}");
        assert_eq!(errors, (Some(1), Some(0)));
    }

    /// The echo jitters its edits without `--jitter-seed`, in both arms:
    /// each idle is [`ECHO_MS`] and 0 to one period, not always the same.
    #[cfg(feature = "first-light-glyphs")]
    #[test]
    fn the_echo_jitters_its_edits_by_default() {
        use super::super::args::ECHO_MS;
        let period = PERIOD.as_nanos() as u64;
        for flags in [
            &["--scene", "glyphs-echo"][..],
            &["--scene", "glyphs-echo", "--echo-arm", "input"],
        ] {
            let command = std::iter::once("kui-first-light").chain(flags.iter().copied());
            let args = Args::parse_from_checked(command).expect("the flags");
            let mut schedule = glyph_core::echo_schedule(&args, period);
            schedule.start(0);
            let (mut at, mut jitters) = (0, Vec::new());
            for _ in 0..16 {
                let due = schedule.next_due_ns().expect("an edit due");
                jitters.push(due - at - ECHO_MS * 1_000_000);
                schedule.took(due);
                at = due;
            }
            assert!(
                jitters.iter().all(|j| *j < period),
                "{flags:?}: {jitters:?}"
            );
            assert!(
                jitters.iter().any(|j| *j != jitters[0]),
                "{flags:?}: {jitters:?}"
            );
        }
    }

    /// A glyph scene with an empty key set is refused when its window
    /// opens, before a frame indexes the set.
    #[cfg(feature = "first-light-glyphs")]
    #[test]
    fn an_empty_key_set_is_refused_at_the_open() {
        let full =
            super::super::glyph_scene::GlyphKeys::shape(&kui_text::testing::plex_sans(), 2.0);
        assert_eq!(glyph_core::key_sets(&full, 2.0), Ok(()));
        for set in 0..3 {
            let mut keys = full.clone();
            [&mut keys.scroll, &mut keys.echo_ascii, &mut keys.echo_pool][set].clear();
            assert!(glyph_core::key_sets(&keys, 2.0).is_err(), "set {set}");
        }
    }

    /// The files' top-level refusal names the display check's and the
    /// glyph read's, so neither void run reads as good.
    #[test]
    fn the_files_refusal_names_the_display_check_and_the_glyph_read() {
        assert_eq!(run_refused(None, None), None);
        assert_eq!(run_refused(Some("d"), None).as_deref(), Some("d"));
        assert_eq!(run_refused(None, Some("g")).as_deref(), Some("g"));
        assert_eq!(run_refused(Some("d"), Some("g")).as_deref(), Some("d; g"));
    }

    /// The window's link hands each paced start's mark to the link it
    /// wraps: on a link thread of its own, a hook registered with it runs
    /// once for each start marked. It once armed only the deadline, and a
    /// pre-warm hook on it never ran (F-1069).
    #[test]
    fn the_counted_link_marks_each_start_for_the_hook() {
        use std::sync::mpsc;

        use kui_frame::link_thread::FrameStartHook;
        use kui_frame::{DeadlineGrid, LinkSink, LinkTick};

        struct Fired(Mutex<mpsc::Sender<Instant>>);
        impl LinkSink for Fired {
            fn tick(&self, _tick: LinkTick) {}
            fn deadline(&self, at: Instant) {
                let _ = self
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .send(at);
            }
        }
        #[derive(Default)]
        struct Starts(Mutex<Vec<u64>>);
        impl FrameStartHook for Starts {
            fn before_start(&self, start: u64, _lead_ns: i64) {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(start);
            }
        }
        let (tx, rx) = mpsc::channel();
        let sink: Arc<dyn LinkSink> = Arc::new(Fired(Mutex::new(tx)));
        let hook = Arc::new(Starts::default());
        let thread = LinkThread::spawn("kui-first-light-test-link");
        // A plain entry whose fire comes on a pass after the last start's.
        let (after_tx, after_rx) = mpsc::channel();
        let after_sink: Arc<dyn LinkSink> = Arc::new(Fired(Mutex::new(after_tx)));
        let after = thread.register(
            Box::new(DeadlineGrid::new(PERIOD, Arc::clone(&after_sink))),
            after_sink,
        );
        let source = Box::new(DeadlineGrid::new(PERIOD, Arc::clone(&sink)));
        let link = CountedLink {
            link: thread.register_with_hook(
                source,
                sink,
                Arc::clone(&hook) as Arc<dyn FrameStartHook>,
            ),
            bridge: Arc::new(Bridge::default()),
            keep: false,
        };
        let marks = 20_u64;
        for start in 1..=marks {
            link.arm_frame_start(Instant::now() + 3 * MS, start);
            rx.recv_timeout(Duration::from_mins(2))
                .expect("the start's deadline fired: only a failing run waits the 2 min out");
        }
        // A mark found at its fire runs its hook after the fire, on the same
        // pass: the plain entry's fire, armed now, comes on a later one.
        after.arm_deadline(Instant::now());
        after_rx
            .recv_timeout(Duration::from_mins(2))
            .expect("the plain entry's deadline fired");
        let starts = hook
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(starts, (1..=marks).collect::<Vec<_>>());
    }
}
