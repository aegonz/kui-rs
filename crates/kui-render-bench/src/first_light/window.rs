//! The temporary raw winit host (macOS): one window, one render thread.
//!
//! - **Main thread** (winit): makes the window on `--display`, its surface
//!   on kui-host's Metal layer (which taps each drawable's presented time
//!   into a ring) and kui-frame's view display link; stamps each pointer
//!   move with kui-host's event clock (OS time and receipt) into a mailbox;
//!   stamps the window's show and its first not-occluded report.
//! - **Render thread** (user-interactive QoS): on each link tick with
//!   something to show (a pointer move, a bar tick) it takes the mailbox,
//!   builds the delta, draws through `WindowRenderer` into the retained
//!   target, acquires a drawable, copies the target onto it (as the old
//!   core presents its retained frame), submits and presents. It drains the
//!   presented ring at every wake and joins each reading to its frame by
//!   drawable id. Four ticks with nothing to show stop the link; the next
//!   input or bar tick starts it.
//!
//! **What the loop costs** (it is a measuring tool, so none of this is
//! hidden), repeated as `loop_costs` in the summary file:
//! - per frame, on the render thread: a second submit (the copy onto the
//!   drawable, apart from the scene's draw, because `WindowRenderer`
//!   submits its own command buffer) and the full-drawable copy on the
//!   GPU; the device's maintain lock in each of the two submits; the
//!   pointer mailbox's lock when a move is waiting (an atomic flag says so;
//!   no lock to look); five clock reads; the counting allocator's
//!   thread-local count on every allocation and two reads of it; one push
//!   into a pre-reserved record vector; with `--lead-ms`, a sleep and a
//!   spin of up to 1 ms before the start. The whole scene is redrawn every
//!   frame: the renderer has no partial path yet.
//! - per wake: two clock reads; the tick mailbox's lock only when a new
//!   tick has arrived (an atomic sequence number says so); one drain of the
//!   presented ring, which samples the host clock again once a second.
//! - per link start or stop (the idle rule; at 50 ms bars, one of each per
//!   frame): a job posted to the link's run loop, which allocates, locks
//!   and wakes it, outside the frame's allocation count; the summary counts
//!   the starts.
//! - per pointer move, on the main thread: kui-host's event-clock stamp (a
//!   clock read and the current event's type and time), the mailbox's lock
//!   and one `unpark`. Per tick, on the link thread: the tick mailbox's
//!   lock and one `unpark`.
//! - the first frame alone polls the acquire every 0.5 ms while the window
//!   is occluded.
//!
//! **Placement**: the window is moved onto `--display`'s visible
//! frame before it shows, and the run is refused (exit 1, `refused` in both
//! files) unless, at the run's end, the window server has the window inside
//! that display and the display link the window's view runs on ticks within
//! 5 % of that display's refresh ([`super::placement`]). The reads happen
//! after the run: none on the frame path.
// The NSView cast that turns the open animation off, the NSScreen cast that
// places the window, the window-server reads and the hal-layer read-back,
// each with its safety argument.
#![allow(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use kui_frame::timings::{stamp_ns, timing_epoch};
use kui_frame::vsync::macos::ViewDisplayLink;
use kui_frame::vsync::macos::host_time::{HostClock, secs_to_host_ns};
use kui_frame::{LinkSink, LinkTick, PresentedReader, VsyncSource};
use kui_host::app::event_clock::{EventClock, OsInputKind};
use kui_host::graphics::metal_layer::{
    DrawableBook, DrawableTap, configure_layer, create_window_surface,
};
use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowRenderer};
use serde_json::json;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::monitor::MonitorHandle;
use winit::platform::macos::MonitorHandleExtMacOS;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

use objc2_app_kit_03::{NSScreen, NSWindow};

use super::args::{Args, FirstFrame};
use super::placement::{
    self, DisplayCheck, Placement, RATE_TOLERANCE, RateCheck, Rect, WindowRead,
};
use super::record::{
    FrameRecord, Glass, Outcome, Startup, Summary, first_reachable_refresh, join_presented,
};
use super::scene::{BACKGROUND, BarSchedule, DemoScene};
use crate::counters::{Region, Snapshot};
use crate::noadapter::{EXIT_NO_ADAPTER, EXIT_PREFLIGHT_REFUSED};
use crate::preflight;

/// Ticks with nothing to show before the link stops.
const IDLE_STOP_TICKS: u32 = 4;
/// The longest the first frame waits for its go signal.
const GO_BOUND: Duration = Duration::from_secs(2);
/// How long the run's end waits for its last presented readings.
const SETTLE: Duration = Duration::from_millis(300);
/// The first frame's poll for a visible window.
const OCCLUDED_POLL: Duration = Duration::from_micros(500);
/// The module doc's cost list, for the summary file.
const LOOP_COSTS: &str = "per frame (render thread): two submits (the scene's draw, then the \
    copy onto the drawable), each taking the device's maintain lock; one full-drawable texture \
    copy; the pointer mailbox's lock when a move waits; five clock reads; the counting \
    allocator's per-thread count; one push into a pre-reserved vector; with --lead-ms a sleep and \
    up to 1 ms of spin; the whole scene redrawn. Per wake: two clock reads; the tick mailbox's \
    lock only when a new tick arrived; one drain of the presented ring (the host clock sampled \
    again once a second). Per link start or stop: a job \
    posted to the link's run loop (an allocation, a lock, a wake), outside the frame's allocation \
    count; see link_starts. Per pointer move (main thread): the event-clock stamp, one lock, one \
    unpark. Per tick (link thread): one lock, one unpark. The first frame alone polls the acquire \
    every 0.5 ms while the window is occluded.";
/// Where the display check reads its bounds, for the run's files.
const BOUNDS_SOURCE: &str = "the window server: kCGWindowBounds from CGWindowListCopyWindowInfo \
    for the window's number, against CGDisplayBounds, both in the window server's global \
    coordinates. Trusted because it is the window server's own record of where it composites the \
    window (not where AppKit or winit asked for it, nor the screen winit calls current, which is \
    only the screen holding most of the window); the same read found the 2026-11-19 sitting's \
    runs whose window had opened on the built-in panel.";

/// The newest pointer moves since the render thread last took them.
#[derive(Clone, Copy, Debug, Default)]
struct PointerMail {
    /// The newest position, in points.
    at: (f32, f32),
    count: u32,
    event_ns: u64,
    received_ns: u64,
    os_time: bool,
    oldest_event_ns: u64,
}

/// The newest display-link tick, ns on the run's clock.
#[derive(Clone, Copy, Debug, Default)]
struct TickMail {
    seq: u64,
    vsync_ns: u64,
    next_ns: u64,
    period_ns: u64,
}

/// What the main, link and render threads share.
#[derive(Default)]
struct Bridge {
    pointer: Mutex<PointerMail>,
    /// The pointer mailbox holds a move; written under its lock, read
    /// without it.
    pointer_pending: AtomicBool,
    tick: Mutex<TickMail>,
    /// The tick mailbox's newest `seq`; written under its lock, read
    /// without it.
    tick_seq: AtomicU64,
    resized: Mutex<Option<(PhysicalSize<u32>, f64)>>,
    /// The resize mailbox holds a size; written under its lock.
    resize_pending: AtomicBool,
    render: OnceLock<Thread>,
    stop: AtomicBool,
    shown_ns: AtomicU64,
    visible_ns: AtomicU64,
    /// The window's number with the window server (0 until it is visible).
    window_number: AtomicU32,
}

impl Bridge {
    fn wake(&self) {
        if let Some(thread) = self.render.get() {
            thread.unpark();
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The link's sink: records the tick and wakes the render thread.
struct LinkWake(Arc<Bridge>);

impl LinkSink for LinkWake {
    fn tick(&self, tick: LinkTick) {
        {
            let mut mail = locked(&self.0.tick);
            mail.seq += 1;
            mail.vsync_ns = stamp_ns(tick.timestamp);
            mail.next_ns = stamp_ns(tick.target);
            mail.period_ns = u64::try_from(tick.native_period.as_nanos()).unwrap_or(0);
            self.0.tick_seq.store(mail.seq, Ordering::Release);
        }
        self.0.wake();
    }
}

/// The run's fixed facts, written into both files.
#[derive(Clone, Debug, Default, serde::Serialize)]
struct Meta {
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
    let shared = match DeviceShared::from_adapter(&adapter, &DeviceOptions::default()) {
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
        bridge: Arc::new(Bridge::default()),
        clock: EventClock::new(),
        window: None,
        scale: 1.0,
        render: None,
        exit: ExitCode::SUCCESS,
    };
    if let Err(error) = event_loop.run_app(&mut app) {
        eprintln!("kui-first-light: the event loop failed: {error}");
        return ExitCode::from(1);
    }
    app.exit
}

/// The render thread finished (its files are written), or panicked.
#[derive(Debug)]
struct Done;

/// Sends [`Done`] when dropped. A panic reaches it only where panics
/// unwind (dev and test builds); the release profile aborts instead.
struct DoneOnDrop(EventLoopProxy<Done>);

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send_event(Done);
    }
}

struct App {
    proxy: EventLoopProxy<Done>,
    args: Args,
    meta: Meta,
    startup: Startup,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    shared: Arc<DeviceShared>,
    bridge: Arc<Bridge>,
    clock: EventClock,
    window: Option<Arc<Window>>,
    scale: f64,
    render: Option<JoinHandle<Result<(), String>>>,
    exit: ExitCode,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, error: String) {
        eprintln!("kui-first-light: {error}");
        self.exit = ExitCode::from(1);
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

    /// Make the hidden window and move it onto `--display` (for the refusal
    /// proof, `--place-on`) before anything reads its scale or size:
    /// winit's creation position alone left it on the main display, its
    /// title bar above the named display's top.
    /// Returns the window, the display the run is checked against, and the
    /// placement.
    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Result<(Arc<Window>, MonitorHandle, Placement), String> {
        let monitor = Self::monitor(event_loop, self.args.display)?;
        let place = match self.args.place_on {
            Some(id) => Self::monitor(event_loop, Some(id))?,
            None => monitor.clone(),
        };
        let attributes = Window::default_attributes()
            .with_title("kui first light")
            .with_visible(false)
            .with_resizable(false)
            .with_inner_size(LogicalSize::new(
                self.args.size.width,
                self.args.size.height,
            ));
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .map_err(|error| format!("no window: {error}"))?,
        );
        self.startup.window_created_ns = stamp_ns(Instant::now());
        let asked = (self.args.size.width, self.args.size.height);
        let placed = place_on(&window, &place, asked)?;
        if placed.content != asked {
            eprintln!(
                "kui-first-light: warning: the content is cut to {}x{} pt to fit display {}: \
                 not comparable with an uncut run",
                placed.content.0,
                placed.content.1,
                place.native_id()
            );
        }
        Ok((window, monitor, placed))
    }

    /// Make the window, its surface and link, and start the render thread.
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let (window, monitor, placed) = self.create_window(event_loop)?;
        self.scale = window.scale_factor();
        if self.args.first_frame == FirstFrame::AnimationOff {
            animation_off(&window)?;
        }
        let tap = DrawableTap::new();
        let surface = create_window_surface(&self.instance, &window, Some(Arc::clone(&tap)))
            .ok_or("the window is not an AppKit window")?;
        match_layer_scale(&window, self.scale)?;
        configure_layer(&surface, BACKGROUND);
        let inner = window.inner_size();
        let caps = surface.get_capabilities(&self.adapter);
        if !caps.usages.contains(wgpu::TextureUsages::COPY_DST) {
            return Err("the surface cannot be copied into (no COPY_DST)".to_owned());
        }
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|format| *format == RetainedTarget::FORMAT)
            .ok_or("the surface does not offer the retained target's format")?;
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: inner.width.max(1),
            height: inner.height.max(1),
            present_mode: self.args.present.mode(),
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: self.args.frame_latency,
        };
        surface.configure(self.shared.device(), &config);
        let layer = layer_readback(&surface);
        let surface_px = (config.width, config.height);
        if layer.backing_px.is_none() {
            eprintln!(
                "kui-first-light: warning: no Metal layer to read back; the surface's match to \
                 the backing size is unchecked"
            );
        }
        self.startup.surface_ready_ns = stamp_ns(Instant::now());
        let meta = Meta {
            layer,
            surface_matches_backing: layer
                .backing_px
                .zip(layer.drawable_px)
                .map(|(backing, drawable)| backing == surface_px && drawable == surface_px),
            display_id: monitor.native_id(),
            display_name: monitor.name(),
            display_refresh_millihertz: monitor.refresh_rate_millihertz(),
            placement: Some(placed),
            scale: self.scale,
            window_inner_px: (inner.width, inner.height),
            surface_px,
            surface_format: format!("{format:?}"),
            present_mode: format!("{:?}", config.present_mode),
            frame_latency: config.desired_maximum_frame_latency,
            ..self.meta.clone()
        };
        let handle = window
            .window_handle()
            .map_err(|error| format!("no window handle: {error}"))?;
        let link = ViewDisplayLink::new(handle, Arc::new(LinkWake(Arc::clone(&self.bridge))))
            .map_err(|error| format!("no display link: {error}"))?;
        let (drawn_tx, drawn_rx) = mpsc::sync_channel(1);
        let run = Run::new(
            RunSetup {
                args: self.args.clone(),
                meta,
                startup: self.startup,
                shared: Arc::clone(&self.shared),
                surface,
                config,
                tap,
                bridge: Arc::clone(&self.bridge),
                scale: self.scale as f32,
            },
            Box::new(link),
        );
        let done = DoneOnDrop(self.proxy.clone());
        let present_on_show = self.args.first_frame == FirstFrame::PresentOnShow;
        self.render = Some(
            thread::Builder::new()
                .name("kui-first-light-render".to_owned())
                .spawn(move || {
                    // Dropped on return or while a panic unwinds (a dev
                    // build; release aborts), so the main thread joins
                    // this thread and exits.
                    let _done = done;
                    run.run(present_on_show.then_some(drawn_tx))
                })
                .map_err(|error| format!("no render thread: {error}"))?,
        );
        if present_on_show {
            // The first frame is drawn before the window shows.
            let _ = drawn_rx.recv_timeout(GO_BOUND);
        }
        window.set_visible(true);
        self.bridge
            .shown_ns
            .store(stamp_ns(Instant::now()), Ordering::Release);
        self.bridge.wake();
        window.focus_window();
        self.window = Some(window);
        Ok(())
    }

    /// Record the window's number with the window server when it first
    /// shows (an AppKit property read, after the render thread's wake).
    fn note_window_number(&self) {
        let number = self
            .window
            .as_deref()
            .and_then(|window| ns_window(window).ok())
            .and_then(|ns_window| u32::try_from(ns_window.windowNumber()).ok())
            .unwrap_or(0);
        self.bridge.window_number.store(number, Ordering::Release);
    }
}

impl ApplicationHandler<Done> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none()
            && let Err(error) = self.open(event_loop)
        {
            self.fail(event_loop, error);
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let stamp = self.clock.stamp(OsInputKind::Pointer);
                let (event_ns, received_ns) = (stamp_ns(stamp.instant), stamp_ns(stamp.received));
                {
                    let mut mail = locked(&self.bridge.pointer);
                    if mail.count == 0 {
                        mail.oldest_event_ns = event_ns;
                    }
                    mail.count += 1;
                    mail.at = (
                        (position.x / self.scale) as f32,
                        (position.y / self.scale) as f32,
                    );
                    mail.event_ns = event_ns;
                    mail.received_ns = received_ns;
                    mail.os_time = stamp.instant < stamp.received;
                    self.bridge.pointer_pending.store(true, Ordering::Release);
                }
                self.bridge.wake();
            }
            WindowEvent::Occluded(false) => {
                let now = stamp_ns(Instant::now());
                let first = self
                    .bridge
                    .visible_ns
                    .compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok();
                self.bridge.wake();
                if first {
                    self.note_window_number();
                }
            }
            WindowEvent::Resized(size) => {
                let mut resized = locked(&self.bridge.resized);
                *resized = Some((size, self.scale));
                self.bridge.resize_pending.store(true, Ordering::Release);
                drop(resized);
                self.bridge.wake();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => self.scale = scale_factor,
            WindowEvent::CloseRequested => {
                self.bridge.stop.store(true, Ordering::Release);
                self.bridge.wake();
            }
            _ => {}
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _: Done) {
        if let Some(render) = self.render.take() {
            match render.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    eprintln!("kui-first-light: {error}");
                    self.exit = ExitCode::from(1);
                }
                Err(_) => self.exit = ExitCode::from(1),
            }
        }
        event_loop.exit();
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

/// Give the view's layer (and so kui-host's Metal layer, which follows
/// it) the window's scale: moved to a display of another scale before it
/// shows, the window has the new scale at once, but AppKit hands it to the
/// layer only later, and the surface would be configured against the old
/// backing size.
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

/// What the render thread is handed.
struct RunSetup {
    args: Args,
    meta: Meta,
    startup: Startup,
    shared: Arc<DeviceShared>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    tap: Arc<DrawableTap>,
    bridge: Arc<Bridge>,
    scale: f32,
}

/// The render thread's state.
struct Run {
    setup: RunSetup,
    link: Box<dyn VsyncSource>,
    window: WindowRenderer,
    scene: DemoScene,
    target: RetainedTarget,
    delta: kui_records::FrameDelta,
    frames: Vec<FrameRecord>,
    book: DrawableBook,
    reader: PresentedReader,
    clock: HostClock,
    pointer: (f32, f32),
    tick: TickMail,
    bars: BarSchedule,
    /// The next frame applies everything (a FULL delta): the first, and
    /// any after a resize.
    full: bool,
    /// The `present-on-show` arm's draw before the show: began, ended.
    predrawn: Option<(u64, u64)>,
    /// Acquires the first frame retried while the window was occluded.
    first_occluded_polls: u32,
    /// Presented readings no frame took.
    unjoined: u64,
    /// Times the link was started.
    link_starts: u64,
}

impl Run {
    fn new(setup: RunSetup, link: Box<dyn VsyncSource>) -> Self {
        let (width, height) = (setup.config.width, setup.config.height);
        let scale = setup.scale;
        let scene = DemoScene::new(width as f32 / scale, height as f32 / scale, scale);
        let target = RetainedTarget::new(&setup.shared, width, height);
        let window = WindowRenderer::new(&setup.shared, DemoScene::config());
        // Room for every frame at 240 Hz and some: no reallocation while
        // the run is measured.
        let frames = Vec::with_capacity((setup.args.seconds * 240.0) as usize + 4096);
        let args = &setup.args;
        let bars = BarSchedule::new(args.bars_ms, args.idle_burst_ms, args.burst_frames);
        Self {
            link,
            window,
            pointer: (scene.width() / 2.0, scene.height() / 2.0),
            scene,
            target,
            delta: DemoScene::delta(),
            frames,
            book: DrawableBook::new(),
            reader: PresentedReader::new(),
            clock: HostClock::sample(),
            tick: TickMail::default(),
            bars,
            full: true,
            predrawn: None,
            first_occluded_polls: 0,
            unjoined: 0,
            link_starts: 0,
            setup,
        }
    }

    fn run(mut self, drawn: Option<mpsc::SyncSender<()>>) -> Result<(), String> {
        let bridge = Arc::clone(&self.setup.bridge);
        let _ = bridge.render.set(thread::current());
        let _ = kui_frame::qos::set_current_thread_user_interactive();
        let present_on_show = drawn.is_some();
        if let Some(drawn) = drawn {
            let draw_start = stamp_ns(Instant::now());
            self.draw();
            self.predrawn = Some((draw_start, stamp_ns(Instant::now())));
            let _ = drawn.send(());
        }
        let go = if present_on_show {
            &bridge.shown_ns
        } else {
            &bridge.visible_ns
        };
        let go_wait = Instant::now();
        while go.load(Ordering::Acquire) == 0
            && !bridge.stop.load(Ordering::Acquire)
            && go_wait.elapsed() < GO_BOUND
        {
            thread::park_timeout(Duration::from_millis(5));
        }
        let first = Instant::now();
        self.bars.start(stamp_ns(first));
        self.frame(first, None, present_on_show);
        let end = first + self.setup.args.duration();
        self.start_link();
        let mut idle_ticks = 0;
        loop {
            let now = Instant::now();
            if now >= end || bridge.stop.load(Ordering::Acquire) {
                break;
            }
            // Bars already due wait for a tick (the loop body starts a
            // stopped link), never for a timer in the past.
            let wake_at = self
                .bars
                .next_due_ns()
                .map(instant_of)
                .filter(|due| *due > now)
                .map_or(end, |due| due.min(end));
            thread::park_timeout(wake_at.saturating_duration_since(now));
            let woke = Instant::now();
            self.drain();
            self.take_resize();
            let wanted =
                self.bars.due(stamp_ns(woke)) || bridge.pointer_pending.load(Ordering::Acquire);
            if bridge.tick_seq.load(Ordering::Acquire) != self.tick.seq {
                let tick = *locked(&bridge.tick);
                self.tick = tick;
                if wanted {
                    idle_ticks = 0;
                    self.frame(woke, Some(tick), false);
                } else {
                    idle_ticks += 1;
                    if idle_ticks >= IDLE_STOP_TICKS {
                        self.link.stop();
                    }
                }
            } else if wanted && !self.link.is_running() {
                idle_ticks = 0;
                self.start_link();
            }
        }
        self.link.stop();
        let settle = Instant::now();
        while settle.elapsed() < SETTLE
            && self
                .frames
                .iter()
                .rev()
                .take(8)
                .any(|f| f.presented() && f.glass == Glass::NotArrived)
        {
            thread::sleep(Duration::from_millis(5));
            self.drain();
        }
        self.finish(stamp_ns(first), stamp_ns(end.min(Instant::now())))
    }

    fn start_link(&mut self) {
        self.link.start();
        self.link_starts += 1;
    }

    /// Apply the pending delta (everything, when due) and draw it into the
    /// retained target.
    fn draw(&mut self) {
        if self.full {
            self.scene.full(self.pointer, &mut self.delta);
            self.full = false;
        }
        self.window.apply(&self.delta);
        self.window.render_full(&self.target);
        self.delta.reset();
    }

    /// One frame: take the input, draw, acquire, copy, present.
    fn frame(&mut self, dequeued: Instant, tick: Option<TickMail>, predrawn: bool) {
        if let (Some(lead), Some(tick)) = (self.setup.args.lead_ns(), tick) {
            pace_until(instant_of(tick.next_ns.saturating_sub(lead)));
        }
        let allocs = Snapshot::now();
        let start = Instant::now();
        let start_ns = stamp_ns(start);
        let mut record =
            FrameRecord::started(self.frames.len() as u64 + 1, stamp_ns(dequeued), start_ns);
        if !predrawn {
            let bridge = &self.setup.bridge;
            let mail = if bridge.pointer_pending.load(Ordering::Acquire) {
                let mut mail = locked(&bridge.pointer);
                bridge.pointer_pending.store(false, Ordering::Release);
                std::mem::take(&mut *mail)
            } else {
                PointerMail::default()
            };
            if mail.count > 0 {
                self.pointer = mail.at;
                self.scene.move_pointer(mail.at, &mut self.delta);
                record.input = Some(super::record::AnsweredInput {
                    count: mail.count,
                    event_ns: mail.event_ns,
                    received_ns: mail.received_ns,
                    os_time: mail.os_time,
                    oldest_event_ns: mail.oldest_event_ns,
                });
            }
            if self.bars.due(start_ns) {
                self.scene.tick_bars(&mut self.delta);
                self.bars.took(start_ns);
                record.bars = true;
            }
            self.draw();
        }
        record.rendered_ns = Some(match (predrawn, self.predrawn) {
            (true, Some((_, drawn))) => drawn,
            _ => stamp_ns(Instant::now()),
        });
        let first = self.frames.is_empty();
        let frame = loop {
            match self.setup.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame)
                | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => break Some(frame),
                wgpu::CurrentSurfaceTexture::Timeout => {
                    record.outcome = Outcome::SkippedTimeout;
                    break None;
                }
                // wgpu-hal acquires nothing until the window server calls
                // the window visible (it reads `occlusionState` first), so
                // the first frame polls for that instead of waiting for
                // the next tick: in `present-on-show` it is drawn already.
                wgpu::CurrentSurfaceTexture::Occluded if first && start.elapsed() < GO_BOUND => {
                    self.first_occluded_polls += 1;
                    thread::sleep(OCCLUDED_POLL);
                }
                wgpu::CurrentSurfaceTexture::Occluded => {
                    record.outcome = Outcome::SkippedOccluded;
                    break None;
                }
                _ => {
                    record.outcome = Outcome::SkippedOutdated;
                    self.setup
                        .surface
                        .configure(self.setup.shared.device(), &self.setup.config);
                    break None;
                }
            }
        };
        if let Some(frame) = frame {
            record.acquired_ns = Some(stamp_ns(Instant::now()));
            let id = self.setup.tap.last_acquired();
            self.book.acquired(id);
            record.drawable_id = id;
            let (width, height) = self.target.size();
            let mut encoder = self
                .setup
                .shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.copy_texture_to_texture(
                self.target.texture().as_image_copy(),
                frame.texture.as_image_copy(),
                wgpu::Extent3d {
                    width: width.min(self.setup.config.width),
                    height: height.min(self.setup.config.height),
                    depth_or_array_layers: 1,
                },
            );
            self.setup.shared.submit(encoder.finish());
            record.submitted_ns = Some(stamp_ns(Instant::now()));
            self.setup.shared.queue().present(frame);
            record.present_called_ns = Some(stamp_ns(Instant::now()));
            let _ = self.book.presented();
        } else {
            record.glass = Glass::NotPresented;
        }
        if let Some(tick) = tick.filter(|tick| tick.period_ns > 0) {
            record.tick_ns = Some(tick.vsync_ns);
            record.refresh_period_ns = Some(tick.period_ns);
            record.target_ns = first_reachable_refresh(
                start_ns,
                record.present_called_ns,
                self.setup.args.reach_ns(),
                tick.vsync_ns,
                tick.period_ns,
            );
        }
        let allocs = Snapshot::now().since(allocs);
        record.allocs = allocs.allocs();
        record.own_allocs = allocs.region(Region::Own).allocs;
        self.frames.push(record);
    }

    /// Join every presented reading that has arrived to its frame.
    fn drain(&mut self) {
        let Self {
            setup,
            book,
            reader,
            frames,
            clock,
            unjoined,
            ..
        } = self;
        setup.tap.ring().drain(reader, |entry| {
            if book.take_discarded(entry.drawable_id) {
                return;
            }
            let presented = entry.reading_host_s().map(|seconds| {
                let host_ns = secs_to_host_ns(seconds);
                if clock.is_stale_at_host_ns(host_ns) {
                    *clock = HostClock::sample();
                }
                stamp_ns(clock.to_instant(host_ns))
            });
            if !join_presented(frames, entry.drawable_id, presented) {
                *unjoined += 1;
            }
        });
    }

    /// A resize: configure the surface and a target of the new size, and
    /// draw everything on the next frame.
    fn take_resize(&mut self) {
        let bridge = &self.setup.bridge;
        if !bridge.resize_pending.load(Ordering::Acquire) {
            return;
        }
        let taken = {
            let mut resized = locked(&bridge.resized);
            bridge.resize_pending.store(false, Ordering::Release);
            resized.take()
        };
        let Some((size, scale)) = taken else {
            return;
        };
        let (width, height) = (size.width.max(1), size.height.max(1));
        if (width, height) == (self.setup.config.width, self.setup.config.height) {
            return;
        }
        self.setup.config.width = width;
        self.setup.config.height = height;
        self.setup
            .surface
            .configure(self.setup.shared.device(), &self.setup.config);
        self.target = RetainedTarget::new(&self.setup.shared, width, height);
        let scale = scale as f32;
        self.scene = DemoScene::new(width as f32 / scale, height as f32 / scale, scale);
        self.full = true;
    }

    /// Write the files and print the summary.
    fn finish(self, start_ns: u64, end_ns: u64) -> Result<(), String> {
        let bridge = &self.setup.bridge;
        let mut startup = self.setup.startup;
        startup.shown_ns = bridge.shown_ns.load(Ordering::Acquire);
        startup.visible_ns = bridge.visible_ns.load(Ordering::Acquire);
        if let Some(first) = self.frames.first() {
            (startup.first_draw_start_ns, startup.first_drawn_ns) = self
                .predrawn
                .unwrap_or((first.produce_start_ns, first.rendered_ns.unwrap_or(0)));
            startup.first_start_ns = first.produce_start_ns;
            startup.first_occluded_polls = self.first_occluded_polls;
            startup.first_acquired_ns = first.acquired_ns.unwrap_or(0);
            startup.first_present_called_ns = first.present_called_ns.unwrap_or(0);
            startup.first_presented_ns = first.presented_ns.unwrap_or(0);
            startup.first_glass = Some(first.glass);
        }
        let summary = Summary::of(&self.frames, end_ns.saturating_sub(start_ns));
        let spans = startup.spans();
        println!(
            "kui-first-light {}: {}",
            self.setup.args.name,
            summary.line()
        );
        println!(
            "startup (ms): {}",
            serde_json::to_string(&spans).unwrap_or_default()
        );
        let check = self.display_check(summary.presented_per_s);
        let backing = match (&check.refused, self.setup.meta.surface_matches_backing) {
            (Some(reason), _) => Err(format!("refused: {reason}")),
            (None, Some(false)) => Err(format!(
                "the surface {:?} is not the window server's backing size (layer {:?})",
                self.setup.meta.surface_px, self.setup.meta.layer
            )),
            _ => Ok(()),
        };
        let Some(dir) = &self.setup.args.frames_out else {
            return backing;
        };
        let name = &self.setup.args.name;
        write_json(
            &dir.join(format!("{name}-frames.json")),
            &json!({
                "version": 1,
                "tool": "kui-first-light",
                "clock": "ns since the process timing epoch (std::time::Instant); OS event \
                    times by kui-host's event clock, presented times by kui-frame's host clock",
                "interval_ns": [start_ns, end_ns],
                "records_dropped": self.reader.dropped(),
                "unjoined_readings": self.unjoined,
                "link_starts": self.link_starts,
                "refused": check.refused,
                "display_check": check,
                "meta": self.setup.meta,
                "startup": startup,
                "frames": self.frames,
            }),
        )?;
        write_json(
            &dir.join(format!("{name}-summary.json")),
            &json!({
                "version": 1,
                "tool": "kui-first-light",
                "refused": check.refused,
                "display_check": check,
                "meta": self.setup.meta,
                "startup": startup,
                "startup_ms": spans,
                "summary": summary,
                "records_dropped": self.reader.dropped(),
                "unjoined_readings": self.unjoined,
                "link_starts": self.link_starts,
                "gpu_util_after_pct": preflight::gpu_util(),
                "windowserver_cpu_after_pct": windowserver_cpu_now(),
                "loop_costs": LOOP_COSTS,
            }),
        )?;
        backing
    }

    /// The run's display check: the window server's bounds for the
    /// window now, and the rate its view's display link ran at.
    fn display_check(&self, presents_per_s: f64) -> DisplayCheck {
        let (bridge, meta) = (&self.setup.bridge, &self.setup.meta);
        let number = bridge.window_number.load(Ordering::Acquire);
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

/// The instant of a stamp on the run's clock.
fn instant_of(stamp: u64) -> Instant {
    kui_frame::timings::instant_from_stamp_ns(stamp).unwrap_or_else(Instant::now)
}

/// Sleep, then spin, until `deadline`.
fn pace_until(deadline: Instant) {
    let now = Instant::now();
    if deadline <= now {
        return;
    }
    let remaining = deadline - now;
    if remaining > Duration::from_micros(1_500) {
        thread::sleep(remaining - Duration::from_millis(1));
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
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
