//! A kui-core window on screen. winit's event loop runs on the main
//! thread, and kui-host's window loop drives the window's [`CoreWindow`] on
//! the window's own UI thread.
//!
//! [`run`] opens one window and returns when it closes.
//! - **Main thread** (winit). It makes the device and the hidden window,
//!   then the window's surface (kui-host's [`WindowSurface`], whose Metal
//!   layer reports each drawable's presented time), its event channel, its
//!   vsync source on the process's link thread, and the display the loop's
//!   pacer follows. It spawns the UI thread, then shows the window. From
//!   then on, each winit event becomes a host event and goes down the
//!   channel:
//!   - input goes through kui-host's [`InputTranslator`], which stamps each
//!     event with the event clock while the OS event is still current;
//!   - the window's occlusion, size, scale, display and full-screen state
//!     go as they are.
//! - **UI thread** (`kui-ui-<id>`, user-interactive QoS). kui-host's
//!   [`WindowLoop`] paces every frame to the window's display. The
//!   window's [`CoreWindow`] dispatches the waiting input at each frame's
//!   produce point, runs the phases and draws into its retained target,
//!   and the encode copies that target onto the drawable.
//! - **Close.** The close button asks the loop to end and hides the
//!   window. The main thread keeps the window until the UI thread has ended
//!   (D4, [`kui_host::app::ui_thread`]), for at most
//!   [`UI_THREAD_EXIT_TIMEOUT`] after the close; then the event loop exits.
//!   A panic on the UI thread closes the window, and [`run`] returns
//!   [`RunError::Died`].
//!
//! **Costs**, all on the main thread and none on the frame path:
//! - per OS input event, the translator's stamp (a clock read and the
//!   current event's time), one channel send (a lock) and one wake of the
//!   UI thread;
//! - per move of the window, a read of its display;
//! - per main-thread wake while the window is full screen, and per resize,
//!   one read of winit's full-screen state.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::phase::{Body, Config};
use kui_frame::PaceDisplay;
use kui_frame::link_thread::LinkThread;
use kui_host::app::translate::InputTranslator;
use kui_host::app::ui_thread::{UI_THREAD_EXIT_TIMEOUT, UiThread, UiThreadExit, UiThreadHandle};
use kui_host::app::vsync_select::{DisplayFollower, WindowVsync, window_vsync_source};
use kui_host::app::wake::WakeSlot;
use kui_host::app::window_loop::{WindowLoop, WindowLoopParts};
use kui_host::event::{
    QueueWaker, WindowEvent as HostEvent, WindowEventTx, WindowGeometry, create_window_channel,
};
use kui_host::graphics::{SurfaceOptions, WindowSurface};
use kui_host::window::display_info::WindowDisplay;
use kui_host::window::placement::WindowPresentation;
use kui_render::{DeviceOptions, DeviceShared, NoAdapter, RetainedTarget, WindowConfig};
use kui_types::{Color, Size};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow as WinitFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

use crate::window::{CoreWindow, Drawing, Viewport};

/// What [`run`] opens.
#[derive(Debug, Clone)]
pub struct WindowOptions {
    /// The window's title.
    pub title: String,
    /// The content's width and height, in points.
    pub size: (f64, f64),
    /// Whether the user can resize the window.
    pub resizable: bool,
    /// The phases' settings.
    pub config: Config,
    /// The renderer's capacities.
    pub renderer: WindowConfig,
    /// The colour the layer shows before the first frame, and beside the
    /// last frame during a live resize.
    pub background: Color,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            title: "kui".to_owned(),
            size: (800.0, 600.0),
            resizable: true,
            config: Config::default(),
            renderer: WindowConfig::default(),
            background: Color::rgb(0, 0, 0),
        }
    }
}

/// Why [`run`] failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum RunError {
    /// The machine has no GPU device for the window.
    NoAdapter(NoAdapter),
    /// winit made no event loop, or its loop failed.
    EventLoop(String),
    /// The window, its surface or its UI thread could not be made.
    Open(String),
    /// The window's UI thread panicked, and the window closed.
    Died,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoAdapter(error) => write!(f, "no GPU device: {error}"),
            Self::EventLoop(error) => write!(f, "the event loop failed: {error}"),
            Self::Open(error) => write!(f, "the window did not open: {error}"),
            Self::Died => f.write_str("the window's UI thread panicked"),
        }
    }
}

impl std::error::Error for RunError {}

/// Open a window that shows `root` and run it until it closes. Call it on
/// the main thread.
///
/// `root` makes the root node's body, for the window's first viewport.
/// `setup` runs once on the main thread, before the window's UI thread
/// starts. It can add states and flags through [`CoreWindow::lease`], or
/// make off-thread cells against [`CoreWindow::changes`]. The window's
/// first frame writes everything.
///
/// # Errors
///
/// No GPU device, no event loop, a window that could not be opened, or a
/// UI thread that panicked ([`RunError`]).
pub fn run<B, R, S>(options: WindowOptions, root: R, setup: S) -> Result<(), RunError>
where
    B: Body,
    R: FnOnce(Viewport) -> B + 'static,
    S: FnOnce(&mut CoreWindow) + 'static,
{
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else {
            wgpu::Backends::PRIMARY
        },
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .map_err(|error| RunError::NoAdapter(NoAdapter::NotFound(error.to_string())))?;
    let shared = DeviceShared::from_adapter(&adapter, &DeviceOptions::default())
        .map_err(RunError::NoAdapter)?;
    let event_loop = EventLoop::<Notice>::with_user_event()
        .build()
        .map_err(|error| RunError::EventLoop(error.to_string()))?;
    let mut app = App {
        proxy: event_loop.create_proxy(),
        options,
        make: Some(Box::new(
            move |viewport, wake: &Arc<WakeSlot>, config, drawing| {
                let mut window =
                    CoreWindow::new(viewport, wake, config, root(viewport), Some(drawing));
                setup(&mut window);
                window
            },
        )),
        instance,
        adapter,
        shared,
        open: None,
        result: Ok(()),
    };
    event_loop
        .run_app(&mut app)
        .map_err(|error| RunError::EventLoop(error.to_string()))?;
    app.result
}

/// What the UI thread tells the main thread as it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Notice {
    /// The loop returned.
    Ended,
    /// The loop panicked.
    Died,
}

/// Makes the window's core, on the main thread, from its viewport, its
/// loop's wake slot, its settings and its drawing.
type MakeCore = Box<dyn FnOnce(Viewport, &Arc<WakeSlot>, Config, Drawing) -> CoreWindow>;

struct App {
    proxy: EventLoopProxy<Notice>,
    options: WindowOptions,
    /// Taken when the window opens.
    make: Option<MakeCore>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    shared: Arc<DeviceShared>,
    open: Option<Open>,
    result: Result<(), RunError>,
}

/// The open window.
struct Open {
    /// Kept on the main thread until the UI thread has ended, so the last
    /// reference drops here (D4).
    window: Arc<Window>,
    events: WindowEventTx,
    /// `None` once the thread was joined or detached.
    thread: Option<UiThreadHandle>,
    translator: InputTranslator,
    /// Keeps a CoreVideo link on the window's display; the view link needs
    /// none.
    follower: Option<DisplayFollower>,
    /// The display the loop's pacer was last given.
    display: Option<PaceDisplay>,
    /// The presentation the loop was last given.
    presentation: WindowPresentation,
    /// The window's scale, as winit last reported it.
    scale: f64,
    /// The close asked the loop to end: the main thread gives up waiting
    /// for the UI thread at this instant.
    closing: Option<Instant>,
}

/// The viewport of a content `size` in device pixels at `scale`.
fn viewport(size: PhysicalSize<u32>, scale: f64) -> Viewport {
    Viewport {
        width: size.width,
        height: size.height,
        scale: scale as f32,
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

/// The loop's period before the pacer knows the display: the monitor's
/// refresh, or kui-frame's default.
fn period(window: &Window) -> Duration {
    window
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .filter(|millihertz| *millihertz > 0)
        .map_or(kui_frame::vsync::DEFAULT_PERIOD, |millihertz| {
            Duration::from_secs_f64(1_000.0 / f64::from(millihertz))
        })
}

/// The display the window's pacer follows, when kui-host can read it.
fn pace_display(window: &Window) -> Option<PaceDisplay> {
    WindowDisplay::for_window(window).and_then(|display| display.pace_display())
}

/// The window's presentation, as winit has it: winit marks the window full
/// screen as AppKit starts the move in (before the resizes into it), and
/// windowed once the move out has ended. A zoomed window counts as
/// windowed.
fn presentation(window: &Window) -> WindowPresentation {
    if window.fullscreen().is_some() {
        WindowPresentation::Fullscreen
    } else {
        WindowPresentation::Windowed
    }
}

impl App {
    /// Make the window, its surface, channel and link, start its UI thread,
    /// and show it.
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<Open, String> {
        let make = self.make.take().ok_or("the window opens once")?;
        let options = &self.options;
        let attributes = Window::default_attributes()
            .with_title(options.title.clone())
            .with_visible(false)
            .with_resizable(options.resizable)
            .with_inner_size(LogicalSize::new(options.size.0, options.size.1));
        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .map_err(|error| format!("no window: {error}"))?,
        );
        let scale = window.scale_factor();
        let surface = WindowSurface::new(
            &self.instance,
            &self.adapter,
            self.shared.device(),
            self.shared.queue(),
            Arc::clone(&window),
            SurfaceOptions {
                format: Some(RetainedTarget::FORMAT),
                extra_usages: wgpu::TextureUsages::COPY_DST,
                background: options.background,
            },
        )
        .map_err(|error| error.to_string())?;
        // The renderer submits through the device's maintain lock, so the
        // copy onto the drawable is submitted the same way.
        let submit_on = Arc::clone(&self.shared);
        let surface = surface.with_submit(Box::new(move |commands| {
            submit_on.submit(commands);
        }));
        let display = pace_display(&window);
        let wake = WakeSlot::new();
        let (events, events_rx) = create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        let period = period(&window);
        // The window shows after the loop starts, before its first frame:
        // it gets the view's display link, not a hidden window's grid.
        let WindowVsync { source, follower } =
            window_vsync_source(&window, period, Arc::clone(&wake) as _, true);
        let link = LinkThread::global().register(source, Arc::clone(&wake) as _);
        let first = viewport(window.inner_size(), scale);
        let drawing = Drawing::new(&self.shared, options.renderer, first);
        // Covered until the window server reports it visible, as the loop
        // is (no event reports the start).
        let core = make(first, &wake, options.config, drawing).with_occluded(true);
        let proxy = self.proxy.clone();
        let died = self.proxy.clone();
        let thread = WindowLoop::new(WindowLoopParts {
            core,
            presenter: surface,
            wake,
            events: events_rx,
            link: Box::new(link),
            period,
            occluded: true,
            display,
        })
        .spawn(UiThread {
            name: format!("kui-ui-{}", u64::from(window.id())),
            on_exit: Some(Box::new(move || {
                let _ = proxy.send_event(Notice::Ended);
            })),
            on_death: Some(Box::new(move || {
                let _ = died.send_event(Notice::Died);
            })),
        })
        .map_err(|error| format!("no UI thread: {error}"))?;
        window.set_visible(true);
        window.focus_window();
        Ok(Open {
            translator: InputTranslator::new(scale),
            window,
            events,
            thread: Some(thread),
            follower,
            display,
            presentation: WindowPresentation::Windowed,
            scale,
            closing: None,
        })
    }

    /// The UI thread ended, or the main thread gave up on it: join it
    /// (or detach it), drop the window here, and exit.
    fn close(&mut self, event_loop: &ActiveEventLoop, wait: Duration) {
        if let Some(mut open) = self.open.take() {
            if let Some(thread) = open.thread.take() {
                thread.request_shutdown();
                if thread.join_within(wait) == UiThreadExit::Panicked && self.result.is_ok() {
                    self.result = Err(RunError::Died);
                }
            }
            // The last `Arc<Window>`, on the main thread.
            drop(open);
        }
        event_loop.exit();
    }
}

/// The host event for a winit event that is the window's occlusion, size,
/// scale or a redraw; `None` for any other. `scale` is the window's scale
/// as winit last reported it, and a scale change updates it. `points`
/// reads the content's size in points now: a scale change keeps it.
fn host_event(
    event: &WindowEvent,
    scale: &mut f64,
    points: impl FnOnce() -> LogicalSize<f64>,
) -> Option<HostEvent> {
    match *event {
        WindowEvent::Occluded(occluded) => Some(HostEvent::Occluded { occluded }),
        WindowEvent::Resized(size) => Some(HostEvent::Resized {
            geometry: geometry(size, *scale),
        }),
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
            *scale = scale_factor;
            let size = points();
            Some(HostEvent::ScaleFactorChanged {
                geometry: WindowGeometry::new(
                    Size::new(size.width as f32, size.height as f32),
                    scale_factor,
                ),
            })
        }
        WindowEvent::RedrawRequested => Some(HostEvent::RedrawRequested),
        _ => None,
    }
}

impl Open {
    /// The host event a winit event that is not input stands for, if any.
    fn forward(&mut self, event: &WindowEvent) -> Option<HostEvent> {
        match event {
            // A move into full screen reaches the loop before its sizes.
            WindowEvent::Resized(_) => self.follow_presentation(),
            WindowEvent::Moved(_) => return self.follow_display(),
            _ => {}
        }
        let window = &self.window;
        // Both reads are the window's own, taken together.
        host_event(event, &mut self.scale, || {
            window.inner_size().to_logical(window.scale_factor())
        })
    }

    /// The window moved: keep a CoreVideo link on its display, and give
    /// the loop's pacer the display when it changed.
    fn follow_display(&mut self) -> Option<HostEvent> {
        if let Some(follower) = &self.follower {
            follower.follow(&self.window);
        }
        let display = pace_display(&self.window).filter(|now| Some(*now) != self.display)?;
        self.display = Some(display);
        Some(HostEvent::DisplayChanged { display })
    }

    /// Tell the loop when the window entered or left full screen.
    fn follow_presentation(&mut self) {
        let now = presentation(&self.window);
        if now != self.presentation {
            self.presentation = now;
            let _ = self
                .events
                .send(HostEvent::PresentationChanged { presentation: now });
        }
    }

    /// Send `event` to the loop. A full channel refuses only a discrete
    /// event behind a full queue of them; the loop drains 64 per iteration.
    fn send(&self, event: HostEvent) {
        let _ = self.events.send(event);
    }
}

impl ApplicationHandler<Notice> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.open.is_some() || self.make.is_none() {
            return;
        }
        match self.open(event_loop) {
            Ok(open) => self.open = Some(open),
            Err(error) => {
                self.result = Err(RunError::Open(error));
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(open) = &mut self.open else {
            return;
        };
        // The translator first, while the OS event is current: it stamps
        // the input and keeps the modifiers, the cursor and the scale.
        if let Some(input) = open.translator.translate(&event) {
            open.send(HostEvent::Input(input));
        }
        if let Some(host) = open.forward(&event) {
            open.send(host);
        }
        if matches!(event, WindowEvent::CloseRequested) && open.closing.is_none() {
            // The UI thread's exit notice ends the run; `about_to_wait`
            // gives up on it after the timeout.
            open.window.set_visible(false);
            if let Some(thread) = &open.thread {
                thread.request_shutdown();
            }
            open.closing = Some(Instant::now() + UI_THREAD_EXIT_TIMEOUT);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(open) = &mut self.open else {
            return;
        };
        // The move out of full screen ends after its last resize: read
        // winit's state on each wake while the window is full screen.
        if open.presentation == WindowPresentation::Fullscreen {
            open.follow_presentation();
        }
        match open.closing {
            Some(at) if Instant::now() >= at => self.close(event_loop, Duration::ZERO),
            Some(at) => event_loop.set_control_flow(WinitFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(WinitFlow::Wait),
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, notice: Notice) {
        if notice == Notice::Died {
            self.result = Err(RunError::Died);
        }
        // The thread has ended (its notice is its last act), so the join
        // waits at most for the notice to return.
        self.close(event_loop, UI_THREAD_EXIT_TIMEOUT);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // The app quits another way (the menu's Quit): end the loop first.
        self.close(event_loop, UI_THREAD_EXIT_TIMEOUT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A resize reaches the loop in points, at the window's scale, and
    /// keeps that scale.
    #[test]
    fn a_resize_reaches_the_loop_in_points() {
        let mut scale = 2.0;
        let event = host_event(
            &WindowEvent::Resized(PhysicalSize::new(1600, 1200)),
            &mut scale,
            || unreachable!("a resize reads no size"),
        );
        let Some(HostEvent::Resized { geometry }) = event else {
            panic!("{event:?}")
        };
        assert_eq!(geometry.logical_size, Size::new(800.0, 600.0));
        assert_eq!(geometry.scale_factor, 2.0);
        assert_eq!(geometry.physical_size(), (1600, 1200));
        assert_eq!(scale, 2.0);
    }

    /// Occlusion and redraws reach the loop as they are. A close, focus
    /// and the window's end are not host events here: the close is the
    /// runner's, and focus is input, the translator's.
    #[test]
    fn occlusion_and_redraws_reach_the_loop_and_nothing_else_does() {
        let mut scale = 1.0;
        let mut one = |event| host_event(&event, &mut scale, || unreachable!("no size read"));
        assert!(matches!(
            one(WindowEvent::Occluded(true)),
            Some(HostEvent::Occluded { occluded: true })
        ));
        assert!(matches!(
            one(WindowEvent::Occluded(false)),
            Some(HostEvent::Occluded { occluded: false })
        ));
        assert!(matches!(
            one(WindowEvent::RedrawRequested),
            Some(HostEvent::RedrawRequested)
        ));
        for other in [
            WindowEvent::CloseRequested,
            WindowEvent::Focused(true),
            WindowEvent::Destroyed,
        ] {
            assert!(one(other).is_none());
        }
    }

    /// The core's viewport is the content in device pixels, at the
    /// window's scale.
    #[test]
    fn the_viewport_is_the_content_in_device_pixels() {
        assert_eq!(
            viewport(PhysicalSize::new(3024, 1964), 2.0),
            Viewport {
                width: 3024,
                height: 1964,
                scale: 2.0,
            }
        );
    }
}
