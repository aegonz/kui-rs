//! Records a window's placement events in the order the main thread sees
//! them (design 1.12 §3.7, S1b: the zoom, drag, resize and full-screen
//! orders test 57 replays). macOS only; opens one empty window.
//!
//! ```text
//! cargo run -p kui-host --example placement_recorder -- <out.jsonl> [--manual]
//! ```
//!
//! Each line is one JSON object, in order: a placement notification's
//! record (with the frame its block read when AppKit posted it), each
//! winit window event with the frame, zoom and full-screen state read
//! when it is handled, the end of each main-loop turn that had either,
//! and each step of the drive. Records are taken at each window event and
//! at each turn's end, where the runner takes them.
//!
//! By default a driver thread works the window as a person would, with
//! synthesized mouse events (which need the launching app's permission to
//! post events, checked first and logged): a zoom by the zoom button
//! (Option-click) and by a double click on the title bar, a full-screen
//! round trip by the button and by winit, a drag, a live resize from the
//! left edge, a drag of a zoomed window, a tile by a drag to the screen's
//! edge, a move to another display, and a programmatic move. The pointer
//! moves on its own meanwhile: do not touch the mouse or trackpad. It
//! takes about a minute and closes the window at the end.
//!
//! With `--manual` nothing is driven: a person does the actions, and keys
//! in the window help: `z` zooms or unzooms (winit's `set_maximized`),
//! `f` enters or leaves full screen, `m` moves the window 40 points right.
//! Close the window to stop.

#[cfg(target_os = "macos")]
fn main() {
    recorder::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("placement_recorder: macOS only");
}

#[cfg(target_os = "macos")]
mod recorder {
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::sync::{Arc, Mutex};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use kui_host::window::placement::{
        self, Frame, PlacementEvent, PlacementObserver, PlacementRecord, display_id, is_zoomed,
        outer_frame,
    };
    use objc2_06::MainThreadMarker;
    use objc2_06::rc::Retained;
    use objc2_app_kit_03::{NSView, NSWindow, NSWindowButton};
    use objc2_core_foundation_03::CGPoint;
    use objc2_core_graphics_03::{
        CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType,
        CGMainDisplayID, CGMouseButton, CGPreflightPostEventAccess,
    };
    use serde_json::{Value, json};
    use winit::application::ApplicationHandler;
    use winit::dpi::LogicalPosition;
    use winit::event::{ElementState, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
    use winit::keyboard::Key;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::{Fullscreen, Window, WindowId};

    /// What the driver asks of the main thread.
    #[derive(Debug, Clone)]
    enum Cue {
        /// A step begins: a line in the record.
        Step(&'static str),
        /// winit's `set_maximized`.
        Zoom(bool),
        /// winit's `set_fullscreen`, borderless on the window's display.
        FullScreen(bool),
        /// winit's `set_outer_position`, by this many points.
        MoveBy(f64, f64),
        /// The end: close the window and stop.
        Close,
    }

    /// The window's state as the main thread last read it, for the driver.
    #[derive(Debug, Clone, Default)]
    struct Snap {
        frame: Option<Frame>,
        inset: f64,
        zoom_button: Option<(f64, f64)>,
        screens: Vec<Frame>,
        live_resizes: u32,
    }

    pub fn run() {
        let mut args = std::env::args().skip(1);
        let path = args
            .next()
            .unwrap_or_else(|| "placement-events.jsonl".to_owned());
        let manual = args.any(|arg| arg == "--manual");
        let out = BufWriter::new(File::create(&path).expect("create the output file"));
        let event_loop = EventLoop::<Cue>::with_user_event()
            .build()
            .expect("an event loop");
        let snap = Arc::new(Mutex::new(Snap::default()));
        let mut app = Recorder {
            out,
            started: Instant::now(),
            window: None,
            observer: None,
            records: Vec::new(),
            snap: Arc::clone(&snap),
            busy: false,
        };
        if !manual {
            let proxy = event_loop.create_proxy();
            std::thread::Builder::new()
                .name("placement-driver".to_owned())
                .spawn(move || drive(&proxy, &snap))
                .expect("the driver thread");
        }
        event_loop.run_app(&mut app).expect("run");
        app.out.flush().expect("flush the output");
        eprintln!("placement_recorder: wrote {path}");
    }

    struct Recorder {
        out: BufWriter<File>,
        started: Instant,
        window: Option<Window>,
        observer: Option<PlacementObserver>,
        records: Vec<PlacementRecord>,
        snap: Arc<Mutex<Snap>>,
        /// This turn had a record or a window event.
        busy: bool,
    }

    fn frame(frame: Option<Frame>) -> Value {
        frame.map_or(Value::Null, |f| json!([f.x, f.y, f.w, f.h]))
    }

    /// `window`'s AppKit window (main thread).
    fn ns_window(window: &Window) -> Option<Retained<NSWindow>> {
        let _mtm = MainThreadMarker::new()?;
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        // SAFETY: the borrowed handle keeps the view alive for this call, on
        // the main thread.
        let view: &NSView = unsafe { appkit.ns_view.cast().as_ref() };
        view.window()
    }

    /// The zoom button's centre in global points, y down.
    fn zoom_button(window: &Window) -> Option<(f64, f64)> {
        let ns_window = ns_window(window)?;
        let button = ns_window.standardWindowButton(NSWindowButton::ZoomButton)?;
        let in_window = button.convertRect_toView(button.bounds(), None);
        let rect = ns_window.convertRectToScreen(in_window);
        let main_height = CGDisplayBounds(CGMainDisplayID()).size.height;
        Some((
            rect.origin.x + rect.size.width / 2.0,
            main_height - rect.origin.y - rect.size.height / 2.0,
        ))
    }

    impl Recorder {
        fn line(&mut self, mut value: Value) {
            value["t_us"] = json!(self.started.elapsed().as_micros() as u64);
            writeln!(self.out, "{value}").expect("write a line");
        }

        /// The window's state now.
        fn state(&self) -> Value {
            let Some(window) = &self.window else {
                return Value::Null;
            };
            json!({
                "frame": frame(outer_frame(window)),
                "zoomed": is_zoomed(window),
                "full_screen": window.fullscreen().is_some(),
                "display": display_id(window),
            })
        }

        /// The notifications' records since the last take, in order.
        fn take(&mut self) {
            if let Some(observer) = &self.observer {
                observer.take(&mut self.records);
            }
            let records = std::mem::take(&mut self.records);
            for record in &records {
                self.busy = true;
                if record.event == PlacementEvent::WillStartLiveResize {
                    self.snap.lock().expect("snap").live_resizes += 1;
                }
                if record.event == PlacementEvent::ScreensChanged {
                    self.publish_screens();
                }
                self.line(json!({
                    "kind": "note",
                    "event": format!("{:?}", record.event),
                    "frame": frame(record.frame),
                }));
            }
            self.records = records;
            self.records.clear();
        }

        fn publish_screens(&self) {
            let screens = placement::connected_screens();
            self.snap.lock().expect("snap").screens =
                screens.iter().map(|screen| screen.visible).collect();
        }

        /// The state the driver reads.
        fn publish(&self) {
            let Some(window) = &self.window else {
                return;
            };
            let (frame, button) = (outer_frame(window), zoom_button(window));
            let mut snap = self.snap.lock().expect("snap");
            snap.frame = frame;
            snap.zoom_button = button;
        }

        fn stop(&mut self, event_loop: &ActiveEventLoop) {
            self.take();
            self.line(json!({"kind": "end"}));
            self.observer = None;
            self.window = None;
            event_loop.exit();
        }
    }

    impl ApplicationHandler<Cue> for Recorder {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.window.is_some() {
                return;
            }
            let screens: Vec<Value> = placement::connected_screens()
                .into_iter()
                .map(|s| {
                    json!({
                        "id": s.id, "uuid": s.uuid.is_some(), "scale": s.scale,
                        "visible": frame(Some(s.visible)), "main": s.main,
                    })
                })
                .collect();
            let inset = placement::title_bar_inset(true).expect("the main thread");
            let attributes = Window::default_attributes()
                .with_title("placement recorder")
                .with_inner_size(winit::dpi::LogicalSize::new(900.0, 600.0))
                .with_resizable(true);
            let window = event_loop.create_window(attributes).expect("a window");
            self.observer = PlacementObserver::for_window(&window);
            self.window = Some(window);
            self.snap.lock().expect("snap").inset = inset;
            self.publish_screens();
            self.publish();
            let state = self.state();
            self.line(json!({
                "kind": "open", "macos": command("sw_vers", &["-productVersion"]),
                "double_click": command("defaults", &["read", "-g", "AppleActionOnDoubleClick"]),
                "post_access": CGPreflightPostEventAccess(),
                "inset": inset, "screens": screens, "state": state,
            }));
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            self.take();
            let name = match &event {
                WindowEvent::Moved(_) => "Moved",
                WindowEvent::Resized(_) => "Resized",
                WindowEvent::ScaleFactorChanged { .. } => "ScaleFactorChanged",
                WindowEvent::Focused(true) => "Focused(true)",
                WindowEvent::Focused(false) => "Focused(false)",
                WindowEvent::Occluded(true) => "Occluded(true)",
                WindowEvent::Occluded(false) => "Occluded(false)",
                WindowEvent::CloseRequested => "CloseRequested",
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed =>
                {
                    if let (Key::Character(key), Some(window)) = (&event.logical_key, &self.window)
                    {
                        match key.as_str() {
                            "z" => window.set_maximized(!window.is_maximized()),
                            "f" => window.set_fullscreen(
                                window
                                    .fullscreen()
                                    .is_none()
                                    .then_some(Fullscreen::Borderless(None)),
                            ),
                            "m" => move_by(window, 40.0, 0.0),
                            _ => {}
                        }
                    }
                    "Key"
                }
                _ => return,
            };
            self.busy = true;
            let state = self.state();
            self.line(json!({"kind": "winit", "event": name, "state": state}));
            if matches!(event, WindowEvent::CloseRequested) {
                self.stop(event_loop);
            }
        }

        fn user_event(&mut self, event_loop: &ActiveEventLoop, cue: Cue) {
            self.take();
            let state = self.state();
            let label = match &cue {
                Cue::Step(name) => format!("step {name}"),
                other => format!("{other:?}"),
            };
            self.line(json!({"kind": "cue", "cue": label, "state": state}));
            let Some(window) = &self.window else {
                return;
            };
            match cue {
                Cue::Step(_) => {}
                Cue::Zoom(on) => window.set_maximized(on),
                Cue::FullScreen(on) => {
                    window.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
                }
                Cue::MoveBy(dx, dy) => move_by(window, dx, dy),
                Cue::Close => self.stop(event_loop),
            }
        }

        fn about_to_wait(&mut self, _: &ActiveEventLoop) {
            self.take();
            self.publish();
            if std::mem::take(&mut self.busy) {
                let state = self.state();
                self.line(json!({"kind": "turn", "state": state}));
            }
        }
    }

    /// winit's `set_outer_position`, by `(dx, dy)` points from the frame.
    fn move_by(window: &Window, dx: f64, dy: f64) {
        if let Some(f) = outer_frame(window) {
            window.set_outer_position(LogicalPosition::new(f.x + dx, f.y + dy));
        }
    }

    /// A command's trimmed output, or empty.
    fn command(program: &str, args: &[&str]) -> String {
        std::process::Command::new(program)
            .args(args)
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    }

    // The driver, on its own thread: AppKit's live-resize loop holds the
    // main thread while a drag goes on.

    const SETTLE: Duration = Duration::from_secs(2);

    fn drive(proxy: &EventLoopProxy<Cue>, snap: &Mutex<Snap>) {
        let cue = |cue: Cue| {
            let _ = proxy.send_event(cue);
        };
        let read = || snap.lock().expect("snap").clone();
        let step = |name: &'static str| {
            cue(Cue::Step(name));
            sleep(Duration::from_millis(100));
        };
        sleep(Duration::from_millis(1_500));
        let parked = CGEvent::location(CGEvent::new(None).as_deref());
        let synthesized = CGPreflightPostEventAccess();
        if !synthesized {
            step("no-post-access");
        }

        if synthesized {
            for name in ["zoom-button", "unzoom-button"] {
                step(name);
                if let Some(at) = read().zoom_button {
                    click(at, CGEventFlags::MaskAlternate, 1);
                }
                sleep(SETTLE);
            }
            for name in ["dblclick-title", "dblclick-title-again"] {
                step(name);
                if let Some(at) = title_bar(&read()) {
                    click(at, CGEventFlags::empty(), 1);
                    sleep(Duration::from_millis(60));
                    click(at, CGEventFlags::empty(), 2);
                }
                sleep(SETTLE);
            }
        }
        step("zoom-winit");
        cue(Cue::Zoom(true));
        sleep(SETTLE);
        step("unzoom-winit");
        cue(Cue::Zoom(false));
        sleep(SETTLE);
        step("full-screen-winit");
        cue(Cue::FullScreen(true));
        sleep(SETTLE * 2);
        step("exit-full-screen-winit");
        cue(Cue::FullScreen(false));
        sleep(SETTLE * 2);

        if synthesized {
            step("full-screen-button");
            if let Some(at) = read().zoom_button {
                click(at, CGEventFlags::empty(), 1);
            }
            sleep(SETTLE * 2);
            step("exit-full-screen-after-button");
            cue(Cue::FullScreen(false));
            sleep(SETTLE * 2);

            step("drag");
            drag_title(&read(), 120.0, 80.0);
            sleep(SETTLE);

            step("resize-left-edge");
            let before = read().live_resizes;
            for (inset, next) in [(1.0, "resize-left-edge-outside"), (-2.0, "")] {
                if let Some(f) = read().frame {
                    let from = (f.x + inset, f.y + f.h / 2.0);
                    drag(from, (from.0 - 100.0, from.1), Duration::ZERO);
                }
                sleep(SETTLE);
                if read().live_resizes > before || next.is_empty() {
                    break;
                }
                step(next);
            }

            step("zoom-then-drag");
            cue(Cue::Zoom(true));
            sleep(SETTLE);
            drag_title(&read(), 150.0, 120.0);
            sleep(SETTLE);

            step("tile-left-by-drag");
            let s = read();
            if let (Some(at), Some(screen)) = (title_bar(&s), s.frame.and_then(|f| on(&s, f))) {
                drag(
                    at,
                    (screen.x + 1.0, screen.y + screen.h / 2.0),
                    Duration::from_millis(1_500),
                );
            }
            sleep(SETTLE);
            step("drag-out-of-tile");
            drag_title(&read(), 200.0, 150.0);
            sleep(SETTLE);

            let s = read();
            let other = s.frame.and_then(|f| {
                let here = on(&s, f)?;
                s.screens.iter().copied().find(|screen| *screen != here)
            });
            if let (Some(at), Some(there)) = (title_bar(&s), other) {
                step("drag-to-other-display");
                drag(
                    at,
                    (there.x + there.w / 2.0, there.y + 60.0),
                    Duration::from_millis(300),
                );
                sleep(SETTLE);
                step("drag-back");
                if let Some(now) = title_bar(&read()) {
                    drag(now, at, Duration::from_millis(300));
                }
                sleep(SETTLE);
            }
        }

        step("move-winit");
        cue(Cue::MoveBy(40.0, 0.0));
        sleep(SETTLE);
        if synthesized {
            post_mouse(CGEventType::MouseMoved, parked, CGEventFlags::empty(), 0);
        }
        step("end");
        cue(Cue::Close);
    }

    /// The visible frame of the screen holding `frame`'s centre (the first
    /// screen when none does).
    fn on(snap: &Snap, frame: Frame) -> Option<Frame> {
        let (cx, cy) = (frame.x + frame.w / 2.0, frame.y + frame.h / 2.0);
        snap.screens
            .iter()
            .copied()
            .find(|s| cx >= s.x && cx < s.x + s.w && cy >= s.y - 40.0 && cy < s.y + s.h)
            .or_else(|| snap.screens.first().copied())
    }

    /// A point in the middle of the title bar.
    fn title_bar(snap: &Snap) -> Option<(f64, f64)> {
        let f = snap.frame?;
        Some((f.x + f.w / 2.0, f.y + (snap.inset / 2.0).max(6.0)))
    }

    fn drag_title(snap: &Snap, dx: f64, dy: f64) {
        if let Some(at) = title_bar(snap) {
            drag(at, (at.0 + dx, at.1 + dy), Duration::ZERO);
        }
    }

    fn post_mouse(kind: CGEventType, at: CGPoint, flags: CGEventFlags, clicks: i64) {
        let event = CGEvent::new_mouse_event(None, kind, at, CGMouseButton::Left);
        if clicks > 0 {
            CGEvent::set_integer_value_field(
                event.as_deref(),
                CGEventField::MouseEventClickState,
                clicks,
            );
        }
        CGEvent::set_flags(event.as_deref(), flags);
        CGEvent::post(CGEventTapLocation::HIDEventTap, event.as_deref());
    }

    fn point((x, y): (f64, f64)) -> CGPoint {
        CGPoint::new(x, y)
    }

    fn click(at: (f64, f64), flags: CGEventFlags, clicks: i64) {
        post_mouse(CGEventType::MouseMoved, point(at), flags, 0);
        sleep(Duration::from_millis(60));
        post_mouse(CGEventType::LeftMouseDown, point(at), flags, clicks);
        sleep(Duration::from_millis(40));
        post_mouse(CGEventType::LeftMouseUp, point(at), flags, clicks);
    }

    /// A press at `from`, a drag to `to` over about half a second, held
    /// there for `hold`, and a release.
    fn drag(from: (f64, f64), to: (f64, f64), hold: Duration) {
        const STEPS: u32 = 30;
        let none = CGEventFlags::empty();
        post_mouse(CGEventType::MouseMoved, point(from), none, 0);
        sleep(Duration::from_millis(80));
        post_mouse(CGEventType::LeftMouseDown, point(from), none, 1);
        sleep(Duration::from_millis(150));
        for i in 1..=STEPS {
            let t = f64::from(i) / f64::from(STEPS);
            let at = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            post_mouse(CGEventType::LeftMouseDragged, point(at), none, 1);
            sleep(Duration::from_millis(16));
        }
        sleep(hold + Duration::from_millis(100));
        post_mouse(CGEventType::LeftMouseUp, point(to), none, 1);
    }
}
