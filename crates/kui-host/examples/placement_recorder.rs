//! Records a window's placement events in the order the main thread sees
//! them (design 1.12 §3.7, S1b: the zoom, drag, resize and full-screen
//! orders test 57 replays). macOS only; opens one empty window.
//!
//! ```text
//! cargo run -p kui-host --example placement_recorder -- <out.jsonl> [--displays | --manual]
//! ```
//!
//! Each line is one JSON object, in order: a placement notification (and,
//! when the screens changed, the screens as they are then), each winit
//! window event with the frame, zoom and full-screen state read when it is
//! handled, the end of each main-loop turn that had either, and each step
//! of the drive. Notifications are taken at each window event and at each
//! turn's end, where the runner takes them.
//!
//! By default a driver thread works the window as a person would, with
//! synthesized mouse events (which need the launching app's permission to
//! post events, checked first and logged): a zoom by the zoom button
//! (Option-click) and by a double click on the title bar, a full-screen
//! round trip by the button and by winit, a drag, a live resize from the
//! left edge, a drag of a zoomed window, a drag to another display and
//! back, a tile by a drag to the screen's edge and a drag out of it, and a
//! programmatic move. The pointer moves on its own meanwhile: do not touch
//! the mouse or trackpad. It takes about a minute and closes the window at
//! the end. With `--displays` it does only the drags to the other display
//! and back, with a full-screen round trip there, and the tile, in about
//! half a minute.
//!
//! A drag jumps over the points that are on no display (displays that
//! touch at a corner). macOS may not take a posted drag as one to tile by:
//! when the window keeps its size, the step is tried once more with the
//! Option key on the drag, then logged as `tile-did-not-tile`.
//!
//! Posted events land on whatever window is under the pointer, so none is
//! posted unless the window is this one's. First the window is ordered in
//! front, which posts nothing and activates nothing (an app started from
//! a background shell opens behind the active one's windows), and the
//! driver waits up to 30 s for it to be key and its app active: a
//! `waiting-key` line, flushed at once, has the window's frame, its middle
//! (`click`) and what a click there would hit (`hit`, `ours` for this
//! window: then click it once to give it the key). If it never is key, the
//! driver logs `not-key` and posts nothing. Then,
//! before each step that presses, twice (before the pointer moves there,
//! and again just before the press), the main thread reads the window as
//! it is now, and the driver checks that it is key, the app active and
//! the window not in full screen (its buttons and title bar are elsewhere
//! then), that the point is inside the window's frame, and that a press there
//! would hit this window (`+[NSWindow windowNumberAtPoint:
//! belowWindowWithWindowNumber:]`: the window list alone does not say, as
//! the Dock's clear window covers the whole screen). A move to another
//! display and the one back also check that the target is in that
//! display's visible frame, and that the window ended there. Any check
//! that fails stops the drive: an `abort-step` line with the step and the
//! reason (the window that would be hit, its owner and layer), the pointer
//! back where it was, and the window closed. So does a file named
//! `<out.jsonl>.stop`, or 180 s gone, before the next press.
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
    use std::cell::Cell;
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use kui_host::window::placement::{
        self, Frame, HostScreen, PlacementEvent, PlacementObserver, window_now,
    };
    use objc2_06::MainThreadMarker;
    use objc2_06::rc::Retained;
    use objc2_app_kit_03::{NSApplication, NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
    use objc2_core_foundation_03::{CFDictionary, CFNumber, CFString, CGPoint};
    use objc2_core_graphics_03::{
        CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType,
        CGMainDisplayID, CGMouseButton, CGPreflightPostEventAccess, CGWindowListCopyWindowInfo,
        CGWindowListOption, kCGNullWindowID, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerName,
        kCGWindowOwnerPID,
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
        /// The driver asks for the window's state as it is now, and, with
        /// a point, what a press there would hit: no line. The answer is
        /// in [`Snap`] once its `looks` is this number.
        Look(u64, Option<(f64, f64)>),
        /// Orders the window in front, without activating the app: no
        /// line.
        Raise,
        /// The driver waits for the window to be key: a line with its
        /// frame, its middle and what a click there would hit.
        WaitingKey,
        /// The window was never key: nothing is posted.
        NotKey,
        /// A step's check failed (the step, the reason): the drive stops.
        Abort(&'static str, String),
    }

    /// What a press at the point last asked about would hit.
    #[derive(Debug, Clone, Default)]
    enum Hit {
        /// Not asked, or not read.
        #[default]
        Unknown,
        /// The recorder's window.
        Ours,
        /// Another window, or none: what it is.
        Other(String),
    }

    /// The window's state as the main thread last read it, for the driver.
    #[derive(Debug, Clone, Default)]
    struct Snap {
        frame: Option<Frame>,
        inset: f64,
        zoom_button: Option<(f64, f64)>,
        screens: Vec<Frame>,
        live_resizes: u32,
        /// winit reported `Focused(true)` at least once.
        focused_once: bool,
        /// The window is key (`-isKeyWindow`).
        key: bool,
        /// The app is active (`NSApp.isActive`).
        active: bool,
        /// The window is in full screen (its style mask, not winit's
        /// request).
        full_screen: bool,
        /// What a press at the last [`Cue::Look`]'s point would hit.
        hit: Hit,
        /// The last [`Cue::Look`] answered.
        looks: u64,
    }

    /// The left button is down by a posted press.
    static DOWN: AtomicBool = AtomicBool::new(false);

    /// The presses posted so far: the number of the press that an event of
    /// the left button belongs to.
    static PRESSES: AtomicI64 = AtomicI64::new(0);

    /// A panic that ends the process during a press lets the button go
    /// first.
    fn release_on_panic() {
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if DOWN.load(Ordering::SeqCst) {
                post_mouse(
                    CGEventType::LeftMouseUp,
                    pointer(),
                    CGEventFlags::empty(),
                    1,
                );
            }
            report(info);
        }));
    }

    /// A line for the person watching. Unlike `eprintln!`, a closed
    /// stderr does not panic.
    fn say(text: &str) {
        let _ = writeln!(std::io::stderr(), "placement_recorder: {text}");
    }

    pub fn run() {
        release_on_panic();
        let mut args = std::env::args().skip(1);
        let path = args
            .next()
            .unwrap_or_else(|| "placement-events.jsonl".to_owned());
        let mode = args.next().unwrap_or_default();
        let (manual, displays) = (mode == "--manual", mode == "--displays");
        assert!(manual || displays || mode.is_empty(), "unknown: {mode}");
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
            events: Vec::new(),
            screens: Vec::new(),
            snap: Arc::clone(&snap),
            displays,
            busy: false,
        };
        if !manual {
            let proxy = event_loop.create_proxy();
            let stop_file = PathBuf::from(format!("{path}.stop"));
            std::thread::Builder::new()
                .name("placement-driver".to_owned())
                .spawn(move || drive(&proxy, &snap, &stop_file, displays))
                .expect("the driver thread");
        }
        event_loop.run_app(&mut app).expect("run");
        app.out.flush().expect("flush the output");
        say(&format!("wrote {path}"));
    }

    struct Recorder {
        out: BufWriter<File>,
        started: Instant,
        window: Option<Window>,
        observer: Option<PlacementObserver>,
        events: Vec<PlacementEvent>,
        /// The screens as last read.
        screens: Vec<HostScreen>,
        snap: Arc<Mutex<Snap>>,
        /// Only the drags between displays and the tile.
        displays: bool,
        /// This turn had a notification or a window event.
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
        // The button's own window: full screen moves it to another.
        let rect = button.window()?.convertRectToScreen(in_window);
        let main_height = CGDisplayBounds(CGMainDisplayID()).size.height;
        Some((
            rect.origin.x + rect.size.width / 2.0,
            main_height - rect.origin.y - rect.size.height / 2.0,
        ))
    }

    /// What a press at `(x, y)` (global points, y down) would hit, by
    /// AppKit's own answer, which passes through the windows that take no
    /// clicks there.
    fn hit(window: &Window, (x, y): (f64, f64)) -> Hit {
        let (Some(mtm), Some(ns_window)) = (MainThreadMarker::new(), ns_window(window)) else {
            return Hit::Unknown;
        };
        let main_height = CGDisplayBounds(CGMainDisplayID()).size.height;
        // Half a point down, into the row of points that starts at `y`.
        let at = CGPoint::new(x, main_height - y - 0.5);
        let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(at, 0, mtm);
        if number > 0 && number == ns_window.windowNumber() {
            Hit::Ours
        } else {
            Hit::Other(describe(number as i64))
        }
    }

    /// On-screen window `number`, for a log line: its owner, the owner's
    /// pid and its layer.
    fn describe(number: i64) -> String {
        let unlisted = format!("window #{number}");
        let Some(list) =
            CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)
        else {
            return unlisted;
        };
        for index in 0..list.count() {
            // SAFETY: the list holds one dictionary per window, alive while
            // `list` is. The keys are the window list's own constant
            // strings; a window's number, layer and owner's pid are
            // numbers, its owner's name a string.
            let (found, pid, layer, owner) = unsafe {
                let Some(info) = list.value_at_index(index).cast::<CFDictionary>().as_ref() else {
                    continue;
                };
                let number_at = |key: &CFString| {
                    info.value(std::ptr::from_ref(key).cast())
                        .cast::<CFNumber>()
                        .as_ref()
                        .and_then(CFNumber::as_i64)
                };
                let owner = info
                    .value(std::ptr::from_ref(kCGWindowOwnerName).cast())
                    .cast::<CFString>()
                    .as_ref()
                    .map(ToString::to_string);
                (
                    number_at(kCGWindowNumber),
                    number_at(kCGWindowOwnerPID),
                    number_at(kCGWindowLayer),
                    owner,
                )
            };
            if found == Some(number) {
                return format!(
                    "{unlisted} of {} (pid {}, layer {})",
                    owner.as_deref().unwrap_or("?"),
                    pid.unwrap_or(-1),
                    layer.unwrap_or(-1),
                );
            }
        }
        unlisted
    }

    impl Recorder {
        /// Writes a line, flushed at once (the run is watched as it goes).
        fn line(&mut self, mut value: Value) {
            value["t_us"] = json!(self.started.elapsed().as_micros() as u64);
            writeln!(self.out, "{value}").expect("write a line");
            self.out.flush().expect("flush a line");
        }

        /// The window's state now.
        fn state(&self) -> Value {
            let Some(window) = &self.window else {
                return Value::Null;
            };
            let now = window_now(window);
            let on = now.and_then(|now| now.screen);
            let display = self.screens.iter().find(|screen| Some(screen.frame) == on);
            json!({
                "frame": frame(now.map(|now| now.frame)),
                "zoomed": now.map(|now| now.zoomed),
                "full_screen": window.fullscreen().is_some(),
                "display": display.map(|screen| screen.id),
            })
        }

        /// The notifications since the last take, in order.
        fn take(&mut self) {
            if let Some(observer) = &self.observer {
                observer.take(&mut self.events);
            }
            for event in std::mem::take(&mut self.events) {
                self.busy = true;
                if event == PlacementEvent::WillStartLiveResize {
                    self.snap.lock().expect("snap").live_resizes += 1;
                }
                self.line(json!({"kind": "note", "event": format!("{event:?}")}));
                if event == PlacementEvent::ScreensChanged {
                    self.read_screens();
                    let screens = self.screens_line();
                    self.line(json!({"kind": "screens", "screens": screens}));
                }
            }
        }

        /// The screens as AppKit has them now, for the lines and the driver.
        fn read_screens(&mut self) {
            self.screens = placement::connected_screens();
            self.snap.lock().expect("snap").screens =
                self.screens.iter().map(|screen| screen.visible).collect();
        }

        fn screens_line(&self) -> Vec<Value> {
            let line = |s: &HostScreen| {
                json!({
                    "id": s.id, "uuid": s.uuid.is_some(), "scale": s.scale,
                    "frame": frame(Some(s.frame)), "visible": frame(Some(s.visible)),
                    "main": s.main,
                })
            };
            self.screens.iter().map(line).collect()
        }

        /// The state the driver reads.
        fn publish(&self) {
            let Some(window) = &self.window else {
                return;
            };
            let (now, button) = (window_now(window), zoom_button(window));
            let ns_window = ns_window(window);
            let key = ns_window.as_ref().is_some_and(|w| w.isKeyWindow());
            let full_screen =
                ns_window.is_some_and(|w| w.styleMask().contains(NSWindowStyleMask::FullScreen));
            let active = MainThreadMarker::new()
                .is_some_and(|mtm| NSApplication::sharedApplication(mtm).isActive());
            let mut snap = self.snap.lock().expect("snap");
            snap.frame = now.map(|now| now.frame);
            snap.zoom_button = button;
            snap.key = key;
            snap.active = active;
            snap.full_screen = full_screen;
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
            let inset = placement::title_bar_inset(true).expect("the main thread");
            let mut attributes = Window::default_attributes()
                .with_title("placement recorder")
                .with_inner_size(winit::dpi::LogicalSize::new(900.0, 600.0))
                .with_resizable(true);
            if self.displays {
                // On the main display, whichever display is in use.
                attributes = attributes.with_position(LogicalPosition::new(200.0, 130.0));
            }
            let window = event_loop.create_window(attributes).expect("a window");
            self.observer = PlacementObserver::for_window(&window);
            self.window = Some(window);
            self.snap.lock().expect("snap").inset = inset;
            self.read_screens();
            self.publish();
            let (screens, state) = (self.screens_line(), self.state());
            self.line(json!({
                "kind": "open", "macos": command("sw_vers", &["-productVersion"]),
                "double_click": command("defaults", &["read", "-g", "AppleActionOnDoubleClick"]),
                "post_access": CGPreflightPostEventAccess(),
                "displays_only": self.displays, "inset": inset, "screens": screens,
                "state": state,
            }));
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            self.take();
            if matches!(event, WindowEvent::Focused(true)) {
                self.snap.lock().expect("snap").focused_once = true;
            }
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
            if matches!(cue, Cue::Raise) {
                if let Some(ns_window) = self.window.as_ref().and_then(ns_window) {
                    ns_window.orderFrontRegardless();
                }
                return;
            }
            if let Cue::Look(number, at) = cue {
                self.publish();
                self.read_screens();
                let hit = match (&self.window, at) {
                    (Some(window), Some(at)) => hit(window, at),
                    _ => Hit::Unknown,
                };
                let mut snap = self.snap.lock().expect("snap");
                snap.hit = hit;
                snap.looks = number;
                return;
            }
            let state = self.state();
            let mut said = None;
            let line = match &cue {
                Cue::WaitingKey => {
                    let held = self
                        .window
                        .as_ref()
                        .and_then(window_now)
                        .map(|now| now.frame);
                    let middle = held.map(|f| (f.x + f.w / 2.0, f.y + f.h / 2.0));
                    let hit = match (&self.window, middle) {
                        (Some(window), Some(at)) => hit(window, at),
                        _ => Hit::Unknown,
                    };
                    let hit = match hit {
                        Hit::Ours => "ours".to_owned(),
                        Hit::Unknown => "unknown".to_owned(),
                        Hit::Other(what) => what,
                    };
                    let (held, middle) = (frame(held), json!(middle));
                    said = Some(format!("waiting-key frame={held} click={middle} hit={hit}"));
                    json!({
                        "kind": "waiting-key", "frame": held, "click": middle, "hit": hit,
                        "state": state,
                    })
                }
                Cue::NotKey => {
                    said = Some("not-key, the driven steps are skipped".to_owned());
                    json!({"kind": "not-key", "state": state})
                }
                Cue::Abort(step, reason) => {
                    said = Some(format!("abort-step {step} reason={reason}"));
                    json!({"kind": "abort-step", "step": step, "reason": reason, "state": state})
                }
                Cue::Step(name) => {
                    if *name == KEY {
                        said = Some("key: the drive starts, hands off".to_owned());
                    }
                    json!({"kind": "cue", "cue": format!("step {name}"), "state": state})
                }
                other => json!({"kind": "cue", "cue": format!("{other:?}"), "state": state}),
            };
            self.line(line);
            if let Some(text) = said {
                say(&text);
            }
            let Some(window) = &self.window else {
                return;
            };
            match cue {
                Cue::Step(_)
                | Cue::Look(..)
                | Cue::Raise
                | Cue::WaitingKey
                | Cue::NotKey
                | Cue::Abort(..) => {}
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
        if let Some(f) = window_now(window).map(|now| now.frame) {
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

    /// No press starts this long after the drive began. A step takes
    /// seconds, so the run script's 240 s watchdog never ends a process
    /// that holds the button down.
    const DRIVE: Duration = Duration::from_mins(3);

    /// The step logged once the window is key.
    const KEY: &str = "key";

    /// A point every check passed for, with the pointer on it: what a
    /// press takes, once. Only [`Driver::aim`] and [`Driver::again`] make
    /// one, right after their checks.
    struct Aim((f64, f64));

    /// The driver's view of the run.
    struct Driver<'a> {
        proxy: &'a EventLoopProxy<Cue>,
        snap: &'a Mutex<Snap>,
        /// Where the pointer was: it goes back there at the end.
        parked: CGPoint,
        /// No press starts once this file exists, or after this time.
        stop_file: &'a Path,
        until: Instant,
        /// The last [`Cue::Look`] sent.
        looks: Cell<u64>,
    }

    impl Driver<'_> {
        fn cue(&self, cue: Cue) {
            let _ = self.proxy.send_event(cue);
        }

        fn read(&self) -> Snap {
            self.snap.lock().expect("snap").clone()
        }

        /// The window as the main thread reads it now, and what a press at
        /// `at` would hit; an error when it does not answer within 2 s.
        fn look(&self, at: Option<(f64, f64)>) -> Result<Snap, String> {
            let number = self.looks.get() + 1;
            self.looks.set(number);
            self.cue(Cue::Look(number, at));
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                let snap = self.read();
                if snap.looks == number {
                    return Ok(snap);
                }
                sleep(Duration::from_millis(2));
            }
            Err("the main thread does not answer".to_owned())
        }

        /// A step begins: a line, and a main-loop turn that reads the
        /// window again.
        fn step(&self, name: &'static str) {
            self.cue(Cue::Step(name));
            sleep(Duration::from_millis(100));
        }

        /// Waits up to 30 s for the window's first focus, with the window
        /// key and the app active, then a second more, so the click that
        /// gave it the key is over. `false` (logged `not-key`) when it
        /// never is: nothing may be posted.
        fn wait_for_key(&self) -> bool {
            self.cue(Cue::Raise);
            sleep(Duration::from_millis(300));
            self.cue(Cue::WaitingKey);
            let until = Instant::now() + Duration::from_secs(30);
            while Instant::now() < until {
                if let Ok(snap) = self.look(None)
                    && snap.focused_once
                    && snap.key
                    && snap.active
                {
                    self.step(KEY);
                    sleep(Duration::from_secs(1));
                    return true;
                }
                sleep(Duration::from_millis(200));
            }
            self.cue(Cue::NotKey);
            false
        }

        /// The point `pick` names in the window as it is now, with the
        /// pointer moved there, when step `name` may press there; press at
        /// once. Otherwise the drive stops ([`Self::stop`]) and `None`.
        fn target(
            &self,
            name: &'static str,
            pick: impl Fn(&Snap) -> Option<(f64, f64)>,
        ) -> Option<Aim> {
            self.step(name);
            match self.aim(pick) {
                Ok(aim) => Some(aim),
                Err(reason) => {
                    self.stop(name, reason);
                    None
                }
            }
        }

        /// The second press of a double click, checked as the first was.
        fn again(&self, name: &'static str, at: (f64, f64)) -> Option<Aim> {
            sleep(Duration::from_millis(40));
            match self.check(at) {
                Ok(()) => Some(Aim(at)),
                Err(reason) => {
                    self.stop(name, reason);
                    None
                }
            }
        }

        /// Checks before the pointer moves and again just before the
        /// press.
        fn aim(&self, pick: impl Fn(&Snap) -> Option<(f64, f64)>) -> Result<Aim, String> {
            let at = pick(&self.look(None)?).ok_or_else(|| "no target".to_owned())?;
            self.check(at)?;
            let none = CGEventFlags::empty();
            post_mouse(CGEventType::MouseMoved, point(at), none, 0);
            sleep(Duration::from_millis(80));
            self.check(at)?;
            Ok(Aim(at))
        }

        fn check(&self, at: (f64, f64)) -> Result<(), String> {
            if self.stop_file.exists() {
                return Err("stopped by the stop file".to_owned());
            }
            if Instant::now() >= self.until {
                return Err(format!("{} s gone", DRIVE.as_secs()));
            }
            refused(&self.look(Some(at))?, at).map_or(Ok(()), Err)
        }

        /// A check failed: log it, put the pointer back, close.
        fn stop(&self, name: &'static str, reason: impl Into<String>) {
            self.cue(Cue::Abort(name, reason.into()));
            self.park();
            self.cue(Cue::Close);
        }

        fn park(&self) {
            post_mouse(
                CGEventType::MouseMoved,
                self.parked,
                CGEventFlags::empty(),
                0,
            );
        }
    }

    /// Why a step may not press at `at`, if it may not: the window is not
    /// key, the app not active, the window in full screen, the point
    /// outside the window's frame, or a press there would not hit the
    /// window.
    fn refused(snap: &Snap, at: (f64, f64)) -> Option<String> {
        let reason = if !snap.key {
            "the window is not key"
        } else if !snap.active {
            "the app is not active"
        } else if snap.full_screen {
            "the window is in full screen"
        } else if !snap.frame.is_some_and(|frame| inside(frame, at)) {
            "outside the window"
        } else {
            match &snap.hit {
                Hit::Ours => return None,
                Hit::Unknown => "no hit test",
                Hit::Other(what) => return Some(format!("a press would hit {what}")),
            }
        };
        Some(reason.to_owned())
    }

    fn inside(frame: Frame, (x, y): (f64, f64)) -> bool {
        x >= frame.x && x < frame.x + frame.w && y >= frame.y && y < frame.y + frame.h
    }

    fn pointer() -> CGPoint {
        CGEvent::location(CGEvent::new(None).as_deref())
    }

    fn drive(proxy: &EventLoopProxy<Cue>, snap: &Mutex<Snap>, stop_file: &Path, displays: bool) {
        let mut driver = Driver {
            proxy,
            snap,
            parked: pointer(),
            stop_file,
            until: Instant::now() + DRIVE,
            looks: Cell::new(0),
        };
        sleep(Duration::from_millis(1_500));
        let mut synthesized = CGPreflightPostEventAccess();
        if synthesized {
            synthesized = driver.wait_for_key();
            driver.parked = pointer();
        } else {
            driver.step("no-post-access");
        }
        if displays {
            if synthesized {
                if driven_displays(&driver).is_none() {
                    return;
                }
                driver.park();
            }
            driver.step("end");
            driver.cue(Cue::Close);
            return;
        }
        if synthesized && driven_first(&driver).is_none() {
            return;
        }
        driver.step("zoom-winit");
        driver.cue(Cue::Zoom(true));
        sleep(SETTLE);
        driver.step("unzoom-winit");
        driver.cue(Cue::Zoom(false));
        sleep(SETTLE);
        driver.step("full-screen-winit");
        driver.cue(Cue::FullScreen(true));
        sleep(SETTLE * 2);
        driver.step("exit-full-screen-winit");
        driver.cue(Cue::FullScreen(false));
        sleep(SETTLE * 2);
        if synthesized && driven_then(&driver).is_none() {
            return;
        }
        driver.step("move-winit");
        driver.cue(Cue::MoveBy(40.0, 0.0));
        sleep(SETTLE);
        if synthesized {
            driver.park();
        }
        driver.step("end");
        driver.cue(Cue::Close);
    }

    /// The zoom button and the title bar's double click. `None` once a
    /// step was refused (the drive has stopped).
    fn driven_first(driver: &Driver<'_>) -> Option<()> {
        for name in ["zoom-button", "unzoom-button"] {
            let aim = driver.target(name, |snap| snap.zoom_button)?;
            click(&aim, CGEventFlags::MaskAlternate, 1);
            sleep(SETTLE);
        }
        for name in ["dblclick-title", "dblclick-title-again"] {
            let aim = driver.target(name, title_bar)?;
            click(&aim, CGEventFlags::empty(), 1);
            let aim = driver.again(name, aim.0)?;
            click(&aim, CGEventFlags::empty(), 2);
            sleep(SETTLE);
        }
        Some(())
    }

    /// Full screen by the button, the drags, the live resize, the other
    /// display and the tile. `None` once a step was refused (the drive has
    /// stopped).
    fn driven_then(driver: &Driver<'_>) -> Option<()> {
        let aim = driver.target("full-screen-button", |snap| snap.zoom_button)?;
        click(&aim, CGEventFlags::empty(), 1);
        sleep(SETTLE * 2);
        driver.step("exit-full-screen-after-button");
        driver.cue(Cue::FullScreen(false));
        sleep(SETTLE * 2);

        let aim = driver.target("drag", title_bar)?;
        drag(
            &aim,
            &Drag::to(by(&aim, 120.0, 80.0)),
            &driver.read().screens,
        );
        sleep(SETTLE);

        let before = driver.read().live_resizes;
        let aim = driver.target("resize-left-edge", |snap| {
            snap.frame.map(|f| (f.x + 1.0, f.y + f.h / 2.0))
        })?;
        drag(
            &aim,
            &Drag::to(by(&aim, -100.0, 0.0)),
            &driver.read().screens,
        );
        sleep(SETTLE);
        if driver.read().live_resizes == before {
            driver.step("resize-left-edge-no-live-resize");
        }

        driver.step("zoom-then-drag");
        driver.cue(Cue::Zoom(true));
        sleep(SETTLE);
        let aim = driver.target("zoom-then-drag-press", title_bar)?;
        drag(
            &aim,
            &Drag::to(by(&aim, 150.0, 120.0)),
            &driver.read().screens,
        );
        sleep(SETTLE);

        driven_displays(driver)
    }

    /// A drag to another display, a full-screen round trip there, and a
    /// drag back, then a tile on the first one by a drag to its left edge
    /// and a drag out of it. `None` once a step was
    /// refused (the drive has stopped).
    fn driven_displays(driver: &Driver<'_>) -> Option<()> {
        let snap = driver.read();
        let here = snap.frame.and_then(|f| on(&snap, f));
        let there = here.and_then(|here| snap.screens.iter().copied().find(|s| *s != here));
        if let (Some(here), Some(there)) = (here, there) {
            let to = (there.x + there.w / 2.0, there.y + 60.0);
            let from = drag_onto(driver, "drag-to-other-display", there, to)?;
            driver.step("full-screen-on-other-display");
            driver.cue(Cue::FullScreen(true));
            sleep(SETTLE * 2);
            driver.step("exit-full-screen-on-other-display");
            driver.cue(Cue::FullScreen(false));
            sleep(SETTLE * 2);
            drag_onto(driver, "drag-back", here, from)?;
        } else {
            driver.step("no-other-display");
        }
        tile(driver)
    }

    /// Step `name`: a drag by the title bar to `to` on the display `there`.
    /// Where it pressed; `None` when it was refused, or the window did not
    /// end there (the drive has stopped).
    fn drag_onto(
        driver: &Driver<'_>,
        name: &'static str,
        there: Frame,
        to: (f64, f64),
    ) -> Option<(f64, f64)> {
        let aim = driver.target(name, title_bar)?;
        // The displays as read just now, not as they were before the step.
        let Snap { screens, inset, .. } = driver.read();
        if !screens.contains(&there) || !inside(there, to) {
            driver.stop(name, "the target is not in the display's visible frame");
            return None;
        }
        let still = Drag {
            hold: Duration::from_millis(300),
            ..Drag::to(to)
        };
        // Not so near the menu bar that the window is held below it.
        let clear: Vec<Frame> = screens
            .iter()
            .map(|s| Frame::new(s.x, s.y + inset, s.w, s.h - inset))
            .collect();
        drag(&aim, &still, &clear);
        sleep(SETTLE);
        let snap = driver.read();
        if snap.frame.and_then(|f| on(&snap, f)) != Some(there) {
            driver.stop(name, "the window did not end there");
            return None;
        }
        Some(aim.0)
    }

    /// A tile by a drag against the left edge of the window's display, then
    /// a drag out of it. When the window keeps its size it is not tiled: a
    /// second drag holds Option, which tiles from anywhere on the display.
    fn tile(driver: &Driver<'_>) -> Option<()> {
        let snap = driver.read();
        let Some((before, screen)) = snap.frame.and_then(|f| Some((f, on(&snap, f)?))) else {
            driver.stop("tile-left-by-drag", "the window is on no display");
            return None;
        };
        let middle = screen.y + screen.h / 2.0;
        for (name, option) in [
            ("tile-left-by-drag", false),
            ("tile-left-by-option-drag", true),
        ] {
            let aim = driver.target(name, title_bar)?;
            let pushed = if option {
                Drag {
                    hold: Duration::from_millis(1_500),
                    flags: CGEventFlags::MaskAlternate,
                    ..Drag::to((screen.x + screen.w / 4.0, middle))
                }
            } else {
                Drag {
                    hold: Duration::from_millis(1_500),
                    push: -3,
                    ..Drag::to((screen.x, middle))
                }
            };
            drag(&aim, &pushed, &driver.read().screens);
            sleep(SETTLE);
            if driver.read().frame.is_some_and(|f| resized(before, f)) {
                let aim = driver.target("drag-out-of-tile", title_bar)?;
                drag(
                    &aim,
                    &Drag::to(by(&aim, 200.0, 150.0)),
                    &driver.read().screens,
                );
                sleep(SETTLE);
                return Some(());
            }
        }
        driver.step("tile-did-not-tile");
        Some(())
    }

    /// A tile changes the window's size; a drag alone does not.
    fn resized(before: Frame, now: Frame) -> bool {
        (before.w - now.w).abs() > 1.0 || (before.h - now.h).abs() > 1.0
    }

    /// The visible frame of the screen holding `frame`'s centre.
    fn on(snap: &Snap, frame: Frame) -> Option<Frame> {
        let (cx, cy) = (frame.x + frame.w / 2.0, frame.y + frame.h / 2.0);
        snap.screens
            .iter()
            .copied()
            .find(|s| cx >= s.x && cx < s.x + s.w && cy >= s.y - 40.0 && cy < s.y + s.h)
    }

    /// A point on the title bar, in the middle of the part that one
    /// display shows (the widest part, if two do).
    fn title_bar(snap: &Snap) -> Option<(f64, f64)> {
        let f = snap.frame?;
        let y = f.y + (snap.inset / 2.0).max(6.0);
        let (left, right) = snap
            .screens
            .iter()
            .filter(|s| y >= s.y && y < s.y + s.h)
            .map(|s| (f.x.max(s.x), (f.x + f.w).min(s.x + s.w)))
            .filter(|(left, right)| left < right)
            .max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))?;
        Some((f64::midpoint(left, right), y))
    }

    /// Posts a mouse event.
    fn post_mouse(kind: CGEventType, at: CGPoint, flags: CGEventFlags, clicks: i64) {
        post_moved(kind, at, flags, clicks, (0, 0));
    }

    /// Posts a mouse event that says the pointer moved by `moved` points.
    /// The events of one press carry its number, as a device's do: a
    /// window drag can be dropped without it. An event that could not be
    /// made is tried again, so a press is not left without its release.
    fn post_moved(
        kind: CGEventType,
        at: CGPoint,
        flags: CGEventFlags,
        clicks: i64,
        moved: (i64, i64),
    ) {
        let make = |_| CGEvent::new_mouse_event(None, kind, at, CGMouseButton::Left);
        let Some(event) = (0..3).find_map(make) else {
            return;
        };
        let set = |field, value| CGEvent::set_integer_value_field(Some(&event), field, value);
        if kind == CGEventType::LeftMouseDown {
            PRESSES.fetch_add(1, Ordering::SeqCst);
        }
        if kind != CGEventType::MouseMoved {
            set(
                CGEventField::MouseEventNumber,
                PRESSES.load(Ordering::SeqCst),
            );
        }
        if clicks > 0 {
            set(CGEventField::MouseEventClickState, clicks);
        }
        set(CGEventField::MouseEventDeltaX, moved.0);
        set(CGEventField::MouseEventDeltaY, moved.1);
        CGEvent::set_flags(Some(&event), flags);
        if kind == CGEventType::LeftMouseDown {
            DOWN.store(true, Ordering::SeqCst);
        }
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        if kind == CGEventType::LeftMouseUp {
            DOWN.store(false, Ordering::SeqCst);
        }
    }

    fn point((x, y): (f64, f64)) -> CGPoint {
        CGPoint::new(x, y)
    }

    /// The point `(dx, dy)` from `aim`'s.
    fn by(aim: &Aim, dx: f64, dy: f64) -> (f64, f64) {
        (aim.0.0 + dx, aim.0.1 + dy)
    }

    /// A press and a release at `aim`.
    fn click(aim: &Aim, flags: CGEventFlags, clicks: i64) {
        post_mouse(CGEventType::LeftMouseDown, point(aim.0), flags, clicks);
        sleep(Duration::from_millis(40));
        post_mouse(CGEventType::LeftMouseUp, point(aim.0), flags, clicks);
    }

    /// Where a drag goes and how it ends.
    struct Drag {
        to: (f64, f64),
        /// Held there this long before the release, moving up and down a
        /// point, as a hand does.
        hold: Duration,
        /// While held, each event says the pointer moved this far sideways,
        /// too: a hand pushing it against the screen's edge.
        push: i64,
        /// The keys held from the first move to the release.
        flags: CGEventFlags,
    }

    impl Drag {
        fn to(to: (f64, f64)) -> Self {
            Self {
                to,
                hold: Duration::ZERO,
                push: 0,
                flags: CGEventFlags::empty(),
            }
        }
    }

    /// The time between two drag events.
    const TICK: Duration = Duration::from_millis(16);

    /// The points of a drag, about half a second of them: a straight line,
    /// less the points outside every visible frame. The last is `to`.
    fn path(from: (f64, f64), to: (f64, f64), screens: &[Frame]) -> Vec<(f64, f64)> {
        const STEPS: u32 = 30;
        let at = |i| {
            let t = f64::from(i) / f64::from(STEPS);
            (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
        };
        (1..STEPS)
            .map(at)
            .filter(|&p| screens.iter().any(|&screen| inside(screen, p)))
            .chain([to])
            .collect()
    }

    /// A press at `aim`, a drag, and a release. One press and one release,
    /// whatever lies between.
    fn drag(aim: &Aim, how: &Drag, screens: &[Frame]) {
        let mut last = aim.0;
        let mut to = |at: (f64, f64), push: i64| {
            let moved = (
                (at.0.round() - last.0.round()) as i64 + push,
                (at.1.round() - last.1.round()) as i64,
            );
            post_moved(
                CGEventType::LeftMouseDragged,
                point(at),
                how.flags,
                1,
                moved,
            );
            last = at;
            sleep(TICK);
        };
        let none = CGEventFlags::empty();
        post_mouse(CGEventType::LeftMouseDown, point(aim.0), none, 1);
        sleep(Duration::from_millis(150));
        for at in path(aim.0, how.to, screens) {
            to(at, 0);
        }
        let until = Instant::now() + how.hold;
        let mut down = false;
        while Instant::now() < until {
            down = !down;
            to((how.to.0, how.to.1 + f64::from(u8::from(down))), how.push);
        }
        sleep(Duration::from_millis(100));
        post_mouse(CGEventType::LeftMouseUp, point(last), how.flags, 1);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A press is allowed only with every check passed: each one
        /// failing alone refuses it, with its own reason.
        #[test]
        fn a_press_needs_every_check() {
            let clear = Snap {
                frame: Some(Frame::new(100.0, 50.0, 900.0, 628.0)),
                key: true,
                active: true,
                hit: Hit::Ours,
                ..Snap::default()
            };
            let at = (550.0, 64.0);
            assert_eq!(refused(&clear, at), None);

            let why = |snap: &Snap, at| refused(snap, at).expect("refused");
            let not_key = Snap {
                key: false,
                ..clear.clone()
            };
            assert_eq!(why(&not_key, at), "the window is not key");
            let not_active = Snap {
                active: false,
                ..clear.clone()
            };
            assert_eq!(why(&not_active, at), "the app is not active");
            let full_screen = Snap {
                full_screen: true,
                ..clear.clone()
            };
            assert_eq!(why(&full_screen, at), "the window is in full screen");
            let no_frame = Snap {
                frame: None,
                ..clear.clone()
            };
            assert_eq!(why(&no_frame, at), "outside the window");
            // Each edge: the last point inside and the first outside.
            assert_eq!(refused(&clear, (100.0, 50.0)), None);
            assert_eq!(refused(&clear, (999.0, 677.0)), None);
            for out in [(99.0, 64.0), (1000.0, 64.0), (550.0, 49.0), (550.0, 678.0)] {
                assert_eq!(why(&clear, out), "outside the window", "{out:?}");
            }
            let not_asked = Snap {
                hit: Hit::Unknown,
                ..clear.clone()
            };
            assert_eq!(why(&not_asked, at), "no hit test");
            let covered = Snap {
                hit: Hit::Other("window #7 of Other (pid 9, layer 0)".to_owned()),
                ..clear
            };
            assert_eq!(
                why(&covered, at),
                "a press would hit window #7 of Other (pid 9, layer 0)",
            );
        }

        /// The display a window is on, with one left of and above the
        /// main: by the window's middle, and none when no display holds it.
        #[test]
        fn the_display_is_the_one_holding_the_middle() {
            let main = Frame::new(0.0, 33.0, 1512.0, 888.0);
            let left = Frame::new(-1920.0, -400.0, 1920.0, 1080.0);
            let snap = Snap {
                screens: vec![main, left],
                ..Snap::default()
            };
            let at = |x, y| on(&snap, Frame::new(x, y, 900.0, 600.0));
            assert_eq!(at(100.0, 100.0), Some(main));
            assert_eq!(at(-451.0, 100.0), Some(left));
            assert_eq!(at(-449.0, 100.0), Some(main));
            assert_eq!(at(-1500.0, -390.0), Some(left));
            assert_eq!(at(3000.0, 100.0), None);
        }

        /// A drag between displays that touch at a corner goes through no
        /// point that is on neither, and ends at its target.
        #[test]
        fn a_drag_jumps_over_what_is_on_no_display() {
            let main = Frame::new(0.0, 33.0, 1512.0, 890.0);
            let above = Frame::new(1512.0, -1080.0, 1920.0, 1080.0);
            let (from, to) = ((650.0, 116.0), (2472.0, -1020.0));
            let there = path(from, to, &[main, above]);
            assert_eq!(there.last(), Some(&to));
            for &at in &there {
                assert!(inside(main, at) || inside(above, at), "{at:?}");
            }
            assert!(there.iter().any(|&at| inside(main, at)));
            assert!(there.len() < 30, "nothing was left out");
            assert_eq!(path(from, (770.0, 196.0), &[main, above]).len(), 30);
        }

        /// The title bar is pressed where a display shows it: a window half
        /// off the left edge is pressed in the half that is left.
        #[test]
        fn the_title_bar_is_pressed_where_it_shows() {
            let main = Frame::new(0.0, 33.0, 1512.0, 890.0);
            let at = |frame| {
                title_bar(&Snap {
                    frame: Some(frame),
                    inset: 32.0,
                    screens: vec![main],
                    ..Snap::default()
                })
            };
            assert_eq!(
                at(Frame::new(200.0, 98.0, 900.0, 632.0)),
                Some((650.0, 114.0))
            );
            assert_eq!(
                at(Frame::new(-452.0, 462.0, 900.0, 632.0)),
                Some((224.0, 478.0))
            );
            assert_eq!(at(Frame::new(-900.0, 462.0, 900.0, 632.0)), None);
        }
    }
}
