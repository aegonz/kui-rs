//! The session's window run (design 1.12 §3.7): one window with a session,
//! driven through one arm of the run per launch, with the placement
//! probe's lines in the file `KUI_PROBE_LOG` names.
//!
//! ```text
//! cargo build -p kui-app --release --features probe-placement --example session_probe
//! KUI_PROBE_LOG=<file> session_probe <arm>
//! ```
//!
//! macOS only. Its app id is an unbundled binary's (`dev.kui.session_probe`),
//! so its session (`<data>/kui/session.json`) and its own store
//! (`<data>/probe/probe.json`) live in a data folder no other app uses. A
//! run script launches it once per arm, in this order, each arm starting
//! from what the one before saved; `P` is the main display, `D` the one
//! whose refresh is 150 Hz or more:
//!
//! - `fresh`: opens at the default place, dragged right and back eight
//!   times, then to a corner of `P`.
//! - `normal-p`: reopens there; zoomed by the zoom button.
//! - `zoomed-p`: reopens zoomed; unzoomed by the button, then Globe-F.
//! - `full-p`: reopens in full screen; Globe-F out, then dragged onto `D`.
//! - `normal-d`, `zoomed-d`, `full-d`: the same three on `D`; `full-d`
//!   ends dragged back onto `P`, half off its left edge.
//! - `half-off`: saved half off the edge, reopens wholly inside it; another
//!   app takes the keyboard (Finder), the app comes back, hides and shows
//!   again, its own store changed before each; dragged across the edge `P`
//!   shares with `D` (most of it on `P`); closed by ⌘W.
//! - `slow-store`: reopens from across the two displays, wholly on `P`.
//!   Its own store's save takes 1.5 s, changed just before ⌘Q, so the
//!   exit's flush reaches its 500 ms bound.
//! - `abort`: the process ends (exit code 86, no exit work: as a crash
//!   ends it, without the crash report's dialog) after the placement was
//!   applied, before the first frame (no drive).
//! - `after-abort`: opens at the default place (the last launch died
//!   restoring); dragged onto `D` (with `PROBE_GONE=other`, onto another
//!   display that is not `P`).
//! - `display-gone`: run with that display unplugged or asleep; nothing
//!   driven.
//! - `display-back`: run with it back; nothing driven.
//!
//! Every arm but `half-off` (⌘W) and `abort` ends by ⌘Q. Each logs, besides
//! kui-app's probe lines, its own steps (`drive ...`): the screens with
//! their refresh, each step with the window's frame, whether the launch
//! marker is there once the window settled, and why a step stopped.
//!
//! The drive works the window as a person would, with posted mouse and key
//! events, as kui-host's `placement_recorder` does: they need the launching
//! app's permission to post events (checked first). The pointer moves on
//! its own: hands off the trackpad. Before each press, twice (before the
//! pointer moves there and just before the press), the main thread reads
//! the window: it must be key, its app active, not in full screen, the
//! point inside its frame, and a press there must hit it
//! (`+[NSWindow windowNumberAtPoint:belowWindowWithWindowNumber:]`). A key
//! is posted to this process only, and only while its window is a visible
//! key window of the active app. A check that fails stops the drive
//! (`drive abort-step`), puts the pointer back and quits by the app menu's
//! Quit item; so does a file named `<KUI_PROBE_LOG>.stop`, or 60 s gone,
//! before the next press or key.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    drive::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("session_probe: macOS only");
}

#[cfg(target_os = "macos")]
mod drive {
    use std::fmt::{self, Write as _};
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use block2_06::RcBlock;
    use kui_app::{LastLaunch, SessionOptions, WindowOptions, probe, run_scoped};
    use kui_core::phase::{Body, PaintCx, Rd, lane};
    use kui_host::window::placement::{self, Frame};
    use kui_persist::{Persisted, Store, StoreOptions};
    use kui_records::Paint;
    use kui_types::{Color, Size};
    use objc2_06::MainThreadMarker;
    use objc2_06::rc::Retained;
    use objc2_app_kit_03::{
        NSApplication, NSEventModifierFlags, NSScreen, NSWindow, NSWindowButton, NSWindowStyleMask,
    };
    use objc2_core_foundation_03::{CGPoint, CGRect};
    use objc2_core_graphics_03::{
        CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType,
        CGMainDisplayID, CGMouseButton, CGPreflightPostEventAccess,
    };
    use objc2_foundation_03::NSOperationQueue;
    use serde::{Deserialize, Serialize};

    /// The window's title: the drive finds its window by it.
    const TITLE: &str = "kui: session probe";

    /// The arms, in the order the run script launches them.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Arm {
        Fresh,
        NormalP,
        ZoomedP,
        FullP,
        NormalD,
        ZoomedD,
        FullD,
        HalfOff,
        SlowStore,
        Abort,
        AfterAbort,
        DisplayGone,
        DisplayBack,
    }

    const ARMS: [(&str, Arm); 13] = [
        ("fresh", Arm::Fresh),
        ("normal-p", Arm::NormalP),
        ("zoomed-p", Arm::ZoomedP),
        ("full-p", Arm::FullP),
        ("normal-d", Arm::NormalD),
        ("zoomed-d", Arm::ZoomedD),
        ("full-d", Arm::FullD),
        ("half-off", Arm::HalfOff),
        ("slow-store", Arm::SlowStore),
        ("abort", Arm::Abort),
        ("after-abort", Arm::AfterAbort),
        ("display-gone", Arm::DisplayGone),
        ("display-back", Arm::DisplayBack),
    ];

    impl Arm {
        fn parse(name: &str) -> Option<Self> {
            ARMS.iter()
                .find(|(arm, _)| *arm == name)
                .map(|&(_, arm)| arm)
        }

        /// The arm reopens in full screen.
        const fn full_screen(self) -> bool {
            matches!(self, Self::FullP | Self::FullD)
        }
    }

    /// The probe's own store: what the slow-store arm makes slow.
    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct ProbeState {
        launches: u64,
        arm: String,
        /// Changes made just before a step that should start the saves now.
        nudged: u64,
    }

    impl Persisted for ProbeState {
        const NAME: &'static str = "probe";
        const VERSION: u32 = 1;
    }

    /// The store, kept open until the process ends (past the exit's flush).
    static STORE: OnceLock<Store<ProbeState>> = OnceLock::new();

    /// How long the slow-store arm's save takes: past the exit's 500 ms
    /// bound, also when it starts a little before the flush.
    const SLOW_SAVE: Duration = Duration::from_millis(1_500);

    /// The `abort` arm's exit code.
    const ABORT_EXIT: i32 = 86;

    /// The window's body painted once: the first frame is on its way.
    static PAINTED: AtomicBool = AtomicBool::new(false);

    /// A drive line in the probe's log.
    fn say(text: fmt::Arguments<'_>) {
        probe::line(format_args!("drive {text}"));
    }

    /// The host's warnings and errors on stderr (the run script keeps them).
    struct Stderr;

    struct Fields(String);

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
            let _ = if field.name() == "message" {
                write!(self.0, " {value:?}")
            } else {
                write!(self.0, " {}={value:?}", field.name())
            };
        }
    }

    impl tracing::Subscriber for Stderr {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata.is_event()
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            let metadata = event.metadata();
            eprintln!("{} {}:{}", metadata.level(), metadata.target(), fields.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// Stripes over the whole window, so a full-screen move shows content,
    /// not the background.
    struct Stripes;

    impl Body for Stripes {
        fn paint(&mut self, _: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            for index in 0..48_u8 {
                let x = f32::from(index) * 80.0;
                let color = if index % 2 == 0 {
                    Color::rgb(70, 130, 230)
                } else {
                    Color::rgb(90, 200, 120)
                };
                cx.fill_rect([x, 0.0, x + 40.0, 3_000.0], Paint::Literal(color));
            }
            if !PAINTED.swap(true, Ordering::Relaxed) {
                probe::line(format_args!("body first-paint"));
            }
        }
    }

    pub fn main() -> ExitCode {
        release_on_panic();
        let _ = tracing::subscriber::set_global_default(Stderr);
        let name = std::env::args().nth(1).unwrap_or_default();
        let Some(arm) = Arm::parse(&name) else {
            let names: Vec<&str> = ARMS.iter().map(|(name, _)| *name).collect();
            eprintln!("usage: session_probe <{}>", names.join("|"));
            return ExitCode::from(2);
        };
        if !probe::on() {
            eprintln!("session_probe: KUI_PROBE_LOG names no file that opens");
            return ExitCode::from(2);
        }
        probe::line(format_args!(
            "probe-start arm={name} pid={} post_access={} kui_session={:?}",
            std::process::id(),
            CGPreflightPostEventAccess(),
            std::env::var("KUI_SESSION").ok(),
        ));
        let stop_file = PathBuf::from(format!(
            "{}.stop",
            std::env::var("KUI_PROBE_LOG").unwrap_or_default()
        ));
        let options = WindowOptions {
            title: TITLE.to_owned(),
            size: Size::new(900.0, 600.0),
            resizable: true,
            background: Color::rgb(24, 24, 28),
            session: Some(SessionOptions::default()),
            ..WindowOptions::default()
        };
        let ran = run_scoped(
            options,
            move |cx| {
                let last = cx.last_launch();
                let data = cx.identity().data_dir().map(Path::to_path_buf);
                probe::line(format_args!(
                    "scope last_launch={last:?} id={} data={}",
                    cx.identity().id(),
                    data.is_some(),
                ));
                if let Some(data) = &data {
                    open_store(data, arm);
                }
                if arm == Arm::Abort {
                    // No drive: if the plant is never reached, the stop
                    // file or 20 s quits the app.
                    let stop = stop_file.clone();
                    let _ = std::thread::Builder::new()
                        .name("probe-abort-watch".to_owned())
                        .spawn(move || {
                            let until = Instant::now() + Duration::from_secs(20);
                            while !stop.exists() && Instant::now() < until {
                                sleep(Duration::from_millis(100));
                            }
                            say(format_args!("abort-step reason=the plant was not reached"));
                            quit("the plant was not reached");
                        });
                } else {
                    let driver = Driver {
                        arm,
                        stop_file,
                        marker: data.map(|data| data.join("kui").join("session.restoring")),
                        until: Instant::now() + DRIVE,
                        parked: pointer(),
                    };
                    let spawned = std::thread::Builder::new()
                        .name("probe-driver".to_owned())
                        .spawn(move || driver.run(last));
                    if spawned.is_err() {
                        say(format_args!("no-driver-thread"));
                    }
                }
            },
            move |_, _| {
                if arm == Arm::Abort {
                    // The placement is applied and the marker made: the
                    // first frame never comes, and nothing of the run's
                    // end runs.
                    probe::line(format_args!("abort planted"));
                    probe::flush(Duration::from_secs(1));
                    std::process::exit(ABORT_EXIT);
                }
                Stripes
            },
            |_, _| {},
        );
        probe::line(format_args!("run returned {ran:?}"));
        probe::flush(Duration::from_secs(1));
        if ran.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    /// Opens the probe's own store in `<data>/probe`. Its save logs the
    /// save thread's time and scheduling class, and takes [`SLOW_SAVE`] in
    /// the slow-store arm. It is changed here (saved by the exit's flush,
    /// its quiet period being longer than a launch) except in that arm,
    /// whose drive changes it just before ⌘Q, so no earlier nudge saves it.
    fn open_store(data: &Path, arm: Arm) {
        let slow = arm == Arm::SlowStore;
        let options = StoreOptions {
            quiet: Duration::from_secs(30),
            ceiling: Duration::from_mins(1),
            ..StoreOptions::default()
        };
        let pull: kui_persist::Pull<ProbeState> = Box::new(move |_| {
            let started = Instant::now();
            probe::line(format_args!(
                "probe-store pull qos={} slow={slow}",
                probe::qos()
            ));
            if slow {
                sleep(SLOW_SAVE);
            }
            probe::line(format_args!(
                "probe-store pull-end ns={}",
                started.elapsed().as_nanos()
            ));
        });
        match Store::open_with_pull(&data.join("probe"), options, pull) {
            Ok((store, opened)) => {
                probe::line(format_args!("probe-store opened {opened:?}"));
                if !slow {
                    let name = format!("{arm:?}");
                    store.update(|state| {
                        state.launches += 1;
                        state.arm = name;
                    });
                }
                let _ = STORE.set(store);
            }
            Err(error) => probe::line(format_args!("probe-store error={error}")),
        }
    }

    /// A change to the probe's store, before the drive's step `before`.
    fn dirty_store(before: &str) {
        if let Some(store) = STORE.get() {
            store.update(|state| state.nudged += 1);
            probe::line(format_args!("probe-store dirtied before={before}"));
        }
    }

    /// No press or key is posted this long after the drive began.
    const DRIVE: Duration = Duration::from_mins(1);

    /// A settle: AppKit's animations end, the session's turn captures.
    const SETTLE: Duration = Duration::from_millis(1_500);

    /// Key codes (US layout positions, as the HID posts them).
    const KEY_F: u16 = 0x03;
    const KEY_Q: u16 = 0x0C;
    const KEY_W: u16 = 0x0D;

    /// A connected screen, with its refresh.
    #[derive(Debug, Clone, Copy, PartialEq)]
    struct Screen {
        id: u32,
        frame: Frame,
        visible: Frame,
        fps: isize,
        main: bool,
    }

    /// What a press at the point asked about would hit.
    #[derive(Debug, Clone, Default)]
    enum Hit {
        #[default]
        Unknown,
        Ours,
        Other(isize),
    }

    /// The window and its app, as the main thread read them.
    #[derive(Debug, Clone, Default)]
    struct Snap {
        frame: Option<Frame>,
        zoomed: bool,
        /// Its style mask, not winit's request.
        full_screen: bool,
        visible: bool,
        key: bool,
        active: bool,
        zoom_button: Option<(f64, f64)>,
        inset: f64,
        screens: Vec<Screen>,
        hit: Hit,
    }

    impl Snap {
        /// The screen of the main display, `P`.
        fn p(&self) -> Option<Screen> {
            self.screens.iter().copied().find(|screen| screen.main)
        }

        /// The fast display, `D`: 150 Hz or more, not `P`.
        fn d(&self) -> Option<Screen> {
            self.screens
                .iter()
                .copied()
                .find(|screen| !screen.main && screen.fps >= 150)
        }

        /// The display the `display-gone` arm unplugs, which `after-abort`
        /// drags the window onto: `D`, or with `PROBE_GONE=other` the first
        /// display that is neither `P` nor `D` (the run script's
        /// `--gone-other`).
        fn gone(&self) -> Option<Screen> {
            if std::env::var("PROBE_GONE").is_ok_and(|gone| gone == "other") {
                self.screens
                    .iter()
                    .copied()
                    .find(|screen| !screen.main && screen.fps < 150)
            } else {
                self.d()
            }
        }

        /// The visible frame of the screen holding the frame's middle.
        fn on(&self) -> Option<Screen> {
            let f = self.frame?;
            let (cx, cy) = (f.x + f.w / 2.0, f.y + f.h / 2.0);
            self.screens.iter().copied().find(|s| {
                let v = s.visible;
                cx >= v.x && cx < v.x + v.w && cy >= v.y - 40.0 && cy < v.y + v.h
            })
        }
    }

    fn frame_text(frame: Option<Frame>) -> String {
        frame.map_or_else(
            || "none".to_owned(),
            |f| format!("{},{},{},{}", f.x, f.y, f.w, f.h),
        )
    }

    /// Runs `read` on the main thread and waits at most 2 s for its
    /// answer. It goes through the main operation queue, which the main
    /// run loop serves in the modes a drag or a live resize runs in.
    fn on_main<R: Send + 'static>(
        read: impl FnOnce(MainThreadMarker) -> R + Send + 'static,
    ) -> Option<R> {
        let answer = Arc::new((Mutex::new(None::<R>), Condvar::new()));
        let filled = Arc::clone(&answer);
        let read = Mutex::new(Some(read));
        let block = RcBlock::new(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let read = read.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(read) = read {
                let value = read(mtm);
                *filled.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
                filled.1.notify_all();
            }
        });
        // SAFETY: the block holds only `Send` values (an `Arc` of a mutex
        // and a condition variable over a `Send` answer, and a mutex over a
        // `Send` closure), so the queue may run it, and release it, on the
        // main thread; the queue keeps its own copy.
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
        let (slot, ready) = &*answer;
        let until = Instant::now() + Duration::from_secs(2);
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(value) = held.take() {
                return Some(value);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            held = ready
                .wait_timeout(held, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The main display's height: AppKit's y-up frames flip against it.
    fn main_height() -> f64 {
        CGDisplayBounds(CGMainDisplayID()).size.height
    }

    fn flipped(rect: CGRect, height: f64) -> Frame {
        Frame::new(
            rect.origin.x,
            height - rect.origin.y - rect.size.height,
            rect.size.width,
            rect.size.height,
        )
    }

    /// The probe's window (main thread).
    fn our_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        NSApplication::sharedApplication(mtm)
            .windows()
            .iter()
            .find(|window| window.title().to_string() == TITLE)
    }

    /// The screens, with each one's refresh (main thread).
    fn screens(mtm: MainThreadMarker) -> Vec<Screen> {
        let ns = NSScreen::screens(mtm);
        placement::connected_screens()
            .into_iter()
            .zip(ns.iter())
            .map(|(screen, ns)| Screen {
                id: screen.id,
                frame: screen.frame,
                visible: screen.visible,
                fps: ns.maximumFramesPerSecond(),
                main: screen.main,
            })
            .collect()
    }

    /// The window and its app now, and what a press at `at` would hit
    /// (main thread).
    fn read_snap(mtm: MainThreadMarker, at: Option<(f64, f64)>) -> Snap {
        let height = main_height();
        let mut snap = Snap {
            active: NSApplication::sharedApplication(mtm).isActive(),
            inset: placement::title_bar_inset(true).unwrap_or(0.0),
            screens: screens(mtm),
            ..Snap::default()
        };
        let Some(window) = our_window(mtm) else {
            return snap;
        };
        snap.frame = Some(flipped(window.frame(), height));
        snap.zoomed = window.isZoomed();
        snap.full_screen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        snap.visible = window.isVisible();
        snap.key = window.isKeyWindow();
        snap.zoom_button = window
            .standardWindowButton(NSWindowButton::ZoomButton)
            .and_then(|button| {
                let in_window = button.convertRect_toView(button.bounds(), None);
                // The button's own window: full screen moves it to another.
                let rect = button.window()?.convertRectToScreen(in_window);
                Some((
                    rect.origin.x + rect.size.width / 2.0,
                    height - rect.origin.y - rect.size.height / 2.0,
                ))
            });
        if let Some((x, y)) = at {
            // Half a point down, into the row of points that starts at `y`.
            let point = CGPoint::new(x, height - y - 0.5);
            let number = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(point, 0, mtm);
            snap.hit = if number > 0 && number == window.windowNumber() {
                Hit::Ours
            } else {
                Hit::Other(number)
            };
        }
        snap
    }

    /// A point every check passed for, with the pointer on it.
    struct Aim((f64, f64));

    /// Where a drag goes and how it ends.
    struct Drag {
        to: (f64, f64),
        /// Held there this long before the release, moving a point up and
        /// down, as a hand does: a continuous drag past the session store's
        /// one-second ceiling saves while the window still moves.
        hold: Duration,
    }

    /// Why the drive stopped.
    type Stop = String;

    struct Driver {
        arm: Arm,
        stop_file: PathBuf,
        marker: Option<PathBuf>,
        until: Instant,
        /// Where the pointer was: it goes back there at the end.
        parked: CGPoint,
    }

    impl Driver {
        fn run(mut self, last: LastLaunch) {
            say(format_args!(
                "start arm={:?} last_launch={last:?} post_access={}",
                self.arm,
                CGPreflightPostEventAccess()
            ));
            // As a person's launch would, the app is made active as it
            // starts (one started from a shell opens behind the active one).
            activate_self();
            if let Err(reason) = self.drive() {
                say(format_args!("abort-step reason={reason}"));
                self.park();
                quit("after a stop");
            }
            // The run ends within this; if it has not, the key was lost.
            sleep(Duration::from_secs(3));
            say(format_args!("quit-key-missed"));
            quit("the key was lost");
        }

        fn drive(&mut self) -> Result<(), Stop> {
            self.start()?;
            self.parked = pointer();
            if !CGPreflightPostEventAccess() {
                return Err("no permission to post events".to_owned());
            }
            self.actions()?;
            self.park();
            self.step("quit", None)?;
            if self.arm == Arm::HalfOff {
                self.key("quit-cmd-w", KEY_W, CGEventFlags::MaskCommand)
            } else {
                self.key("quit-cmd-q", KEY_Q, CGEventFlags::MaskCommand)
            }
        }

        /// The window on screen and key, its app active, a saved full
        /// screen entered, then a settle: nothing moves it meanwhile.
        fn start(&self) -> Result<(), Stop> {
            let until = Instant::now() + Duration::from_secs(10);
            while !PAINTED.load(Ordering::Relaxed) {
                if Instant::now() >= until {
                    return Err("no first paint in 10 s".to_owned());
                }
                sleep(Duration::from_millis(20));
            }
            let snap = self.look(None)?;
            say(format_args!("screens{}", screens_text(&snap.screens)));
            // Asked again every 3 s: four waits in all.
            for tries in 1.. {
                let key = self.wait("key", Duration::from_secs(3), |snap| {
                    snap.key && snap.active && snap.visible
                });
                match key {
                    Ok(()) => break,
                    Err(reason) if tries >= 4 => return Err(reason),
                    Err(_) => activate_self(),
                }
            }
            if self.arm.full_screen() {
                self.wait("full-screen", Duration::from_secs(6), |snap| {
                    snap.full_screen
                })?;
            }
            self.settle("settled")?;
            let marker = self.marker.as_deref().map(Path::exists);
            say(format_args!("marker-present={marker:?}"));
            Ok(())
        }

        fn actions(&self) -> Result<(), Stop> {
            match self.arm {
                Arm::Fresh => {
                    let p = self.screen("p", Snap::p)?;
                    self.shuffle("shuffle", 8)?;
                    self.drag_to("drag-to-corner", (p.visible.x + 120.0, p.visible.y + 80.0))?;
                }
                Arm::NormalP | Arm::NormalD => self.zoom_click("zoom", true)?,
                Arm::ZoomedP | Arm::ZoomedD => {
                    self.zoom_click("unzoom", false)?;
                    self.full_screen_key("enter-full-screen", true)?;
                }
                Arm::FullP => {
                    self.full_screen_key("leave-full-screen", false)?;
                    let d = self.screen("d", Snap::d)?;
                    self.drag_onto("drag-onto-d", d)?;
                }
                Arm::FullD => {
                    self.full_screen_key("leave-full-screen", false)?;
                    let p = self.screen("p", Snap::p)?;
                    self.drag_onto("drag-onto-p", p)?;
                    self.half_off("half-off-left", p)?;
                }
                Arm::HalfOff => {
                    self.focus_and_cover()?;
                    let p = self.screen("p", Snap::p)?;
                    let d = self.screen("d", Snap::d)?;
                    self.across("across-p-d", p, d)?;
                }
                Arm::SlowStore => {
                    self.step("change-store", None)?;
                    if let Some(store) = STORE.get() {
                        store.update(|state| {
                            state.launches += 1;
                            state.arm = "SlowStore".to_owned();
                        });
                    }
                }
                Arm::AfterAbort => {
                    let gone = self.screen("to-go", Snap::gone)?;
                    self.drag_onto("drag-onto-to-go", gone)?;
                }
                Arm::Abort | Arm::DisplayGone | Arm::DisplayBack => {}
            }
            Ok(())
        }

        /// A drive line with the window's frame, and a check of the stop
        /// file and the time.
        fn step(&self, name: &str, snap: Option<&Snap>) -> Result<(), Stop> {
            let snap = match snap {
                Some(snap) => snap.clone(),
                None => self.look(None)?,
            };
            say(format_args!(
                "step {name} frame={} zoomed={} full_screen={} key={} active={}",
                frame_text(snap.frame),
                snap.zoomed,
                snap.full_screen,
                snap.key,
                snap.active,
            ));
            self.stopped()
        }

        fn stopped(&self) -> Result<(), Stop> {
            if self.stop_file.exists() {
                return Err("stopped by the stop file".to_owned());
            }
            if Instant::now() >= self.until {
                return Err(format!("{} s gone", DRIVE.as_secs()));
            }
            Ok(())
        }

        fn look(&self, at: Option<(f64, f64)>) -> Result<Snap, Stop> {
            on_main(move |mtm| read_snap(mtm, at))
                .ok_or_else(|| "the main thread does not answer".to_owned())
        }

        /// A settle, then a step line.
        fn settle(&self, name: &str) -> Result<(), Stop> {
            sleep(SETTLE);
            self.step(name, None)
        }

        /// Waits up to `within` for `ready`; a step line either way.
        fn wait(
            &self,
            name: &str,
            within: Duration,
            ready: impl Fn(&Snap) -> bool,
        ) -> Result<(), Stop> {
            let until = Instant::now() + within;
            loop {
                let snap = self.look(None)?;
                if ready(&snap) {
                    return self.step(&format!("{name} ok"), Some(&snap));
                }
                if Instant::now() >= until {
                    self.step(&format!("{name} timed-out"), Some(&snap))?;
                    return Err(format!("{name}: not within {} s", within.as_secs()));
                }
                self.stopped()?;
                sleep(Duration::from_millis(100));
            }
        }

        /// The screen `pick` names: `P` or `D`.
        fn screen(&self, name: &str, pick: fn(&Snap) -> Option<Screen>) -> Result<Screen, Stop> {
            pick(&self.look(None)?).ok_or_else(|| format!("no display {name}"))
        }

        /// Checks before the pointer moves and again just before the press:
        /// the point `pick` names in the window as it is now.
        fn aim(&self, name: &str, pick: impl Fn(&Snap) -> Option<(f64, f64)>) -> Result<Aim, Stop> {
            let snap = self.look(None)?;
            self.step(name, Some(&snap))?;
            let at = pick(&snap).ok_or_else(|| format!("{name}: no target"))?;
            self.check(at)?;
            post_mouse(CGEventType::MouseMoved, point(at), CGEventFlags::empty(), 0);
            sleep(Duration::from_millis(80));
            self.check(at)?;
            Ok(Aim(at))
        }

        fn check(&self, at: (f64, f64)) -> Result<(), Stop> {
            self.stopped()?;
            refused(&self.look(Some(at))?, at).map_or(Ok(()), Err)
        }

        /// A key, posted to this process only (never to the app in front
        /// if that changed), and only while its window is a visible key
        /// window of the active app.
        fn key(&self, name: &str, code: u16, flags: CGEventFlags) -> Result<(), Stop> {
            let snap = self.look(None)?;
            self.step(name, Some(&snap))?;
            if !(snap.key && snap.active && snap.visible) {
                return Err(format!(
                    "{name}: the window is not a visible key window of the active app"
                ));
            }
            post_key(code, flags);
            Ok(())
        }

        /// The zoom button, Option-clicked (zoom, not full screen); the
        /// window then is zoomed or not, as `zoomed` says.
        fn zoom_click(&self, name: &str, zoomed: bool) -> Result<(), Stop> {
            let aim = self.aim(name, |snap| snap.zoom_button)?;
            click(&aim, CGEventFlags::MaskAlternate);
            self.wait(&format!("{name}-done"), Duration::from_secs(4), |snap| {
                snap.zoomed == zoomed
            })?;
            self.settle(&format!("{name}-settled"))
        }

        /// Globe-F (`f` with the Fn flag, no Command: the key AppKit gives
        /// the Window menu's Enter Full Screen item on this macOS; ⌃⌘F does
        /// nothing there), and the window then is in full screen or not, as
        /// `on` says. If the key changed nothing in 6 s (a key posted to a
        /// process may not reach its menu), the menu item's action is sent
        /// instead (`toggleFullScreen:`), and the line says so.
        fn full_screen_key(&self, name: &str, on: bool) -> Result<(), Stop> {
            self.key(name, KEY_F, CGEventFlags::MaskSecondaryFn)?;
            let done = format!("{name}-done");
            if self
                .wait(&done, Duration::from_secs(6), |snap| snap.full_screen == on)
                .is_err()
            {
                self.stopped()?;
                say(format_args!("step {name} route=toggleFullScreen"));
                let _ = on_main(|mtm| {
                    if let Some(window) = our_window(mtm) {
                        window.toggleFullScreen(None);
                    }
                });
                self.wait(&done, Duration::from_secs(6), |snap| snap.full_screen == on)?;
            }
            self.settle(&format!("{name}-settled"))
        }

        /// `times` quick drags by the title bar, 200 points right and back
        /// by turns (an even count ends where it began), then one settle:
        /// more captures in drags for the run's capture read, which a drag
        /// gives only a few of.
        fn shuffle(&self, name: &str, times: u32) -> Result<(), Stop> {
            for turn in 0..times {
                let aim = self.aim(name, title_bar)?;
                let by = if turn % 2 == 0 { 200.0 } else { -200.0 };
                drag(
                    &aim,
                    &Drag {
                        to: (aim.0.0 + by, aim.0.1),
                        hold: Duration::ZERO,
                    },
                    &self.look(None)?.screens,
                );
                sleep(Duration::from_millis(200));
            }
            self.settle(&format!("{name}-settled"))
        }

        /// A drag that leaves the window across the edge `main` and `other`
        /// share, about 60% of it on `main` and 40% on `other`, so the screen
        /// AppKit gives it (the one with the larger part) is `main`. Along the edge it
        /// stays where it is, kept inside both displays' span.
        fn across(&self, name: &str, main: Screen, other: Screen) -> Result<(), Stop> {
            let snap = self.look(None)?;
            let window = snap.frame.ok_or_else(|| format!("{name}: no window"))?;
            let (near, far) = (main.frame, other.frame);
            let along = |lo: f64, hi: f64, at: f64, len: f64| at.min(hi - len).max(lo);
            let to = if (far.y + far.h - near.y).abs() < 1.0
                || (near.y + near.h - far.y).abs() < 1.0
            {
                // Above or below: the edge is a row.
                let (lo, hi) = (near.x.max(far.x), (near.x + near.w).min(far.x + far.w));
                let left = along(lo, hi, window.x, window.w);
                let top = if far.y < near.y {
                    near.y - 0.4 * window.h
                } else {
                    near.y + near.h - 0.6 * window.h
                };
                (left, top)
            } else if (far.x + far.w - near.x).abs() < 1.0 || (near.x + near.w - far.x).abs() < 1.0
            {
                // Beside: the edge is a column.
                let (lo, hi) = (near.y.max(far.y), (near.y + near.h).min(far.y + far.h));
                let top = along(lo, hi, window.y, window.h);
                let left = if far.x < near.x {
                    near.x - 0.4 * window.w
                } else {
                    near.x + near.w - 0.6 * window.w
                };
                (left, top)
            } else {
                return Err(format!("{name}: the displays share no edge"));
            };
            self.drag_to(name, to)
        }

        /// A drag by the title bar that brings the window's top-left to
        /// `to`, held there past the store's ceiling.
        fn drag_to(&self, name: &str, to: (f64, f64)) -> Result<(), Stop> {
            let snap = self.look(None)?;
            let frame = snap.frame.ok_or_else(|| format!("{name}: no window"))?;
            let aim = self.aim(name, title_bar)?;
            let target = (aim.0.0 + to.0 - frame.x, aim.0.1 + to.1 - frame.y);
            drag(
                &aim,
                &Drag {
                    to: target,
                    hold: Duration::from_millis(1_200),
                },
                &self.look(None)?.screens,
            );
            self.settle(&format!("{name}-settled"))
        }

        /// A drag by the title bar onto `there`, 60 points below the top of
        /// its visible frame, in its middle; the window must end there.
        fn drag_onto(&self, name: &str, there: Screen) -> Result<(), Stop> {
            let v = there.visible;
            let to = (v.x + v.w / 2.0, v.y + 60.0);
            let aim = self.aim(name, title_bar)?;
            let snap = self.look(None)?;
            // Not so near the menu bar that the window is held below it.
            let clear: Vec<Screen> = snap
                .screens
                .iter()
                .map(|s| Screen {
                    visible: Frame::new(
                        s.visible.x,
                        s.visible.y + snap.inset,
                        s.visible.w,
                        s.visible.h - snap.inset,
                    ),
                    ..*s
                })
                .collect();
            drag(
                &aim,
                &Drag {
                    to,
                    hold: Duration::from_millis(1_200),
                },
                &clear,
            );
            self.settle(&format!("{name}-settled"))?;
            let ended = self.look(None)?.on().map(|screen| screen.id);
            if ended != Some(there.id) {
                return Err(format!(
                    "{name}: the window did not end on display {}",
                    there.id
                ));
            }
            Ok(())
        }

        /// A drag by the title bar's middle to the left edge of `on`: the
        /// window ends about half off it.
        fn half_off(&self, name: &str, on: Screen) -> Result<(), Stop> {
            let aim = self.aim(name, title_bar)?;
            let to = (on.frame.x + 1.0, aim.0.1);
            drag(
                &aim,
                &Drag {
                    to,
                    hold: Duration::ZERO,
                },
                &self.look(None)?.screens,
            );
            self.settle(&format!("{name}-settled"))
        }

        /// Another app takes the keyboard (the window loses it), the app
        /// comes back, then hides (the window is covered) and shows again.
        /// The probe's store is changed before each, so each nudge of the
        /// saves has a save to start (its quiet period outlasts the arm).
        fn focus_and_cover(&self) -> Result<(), Stop> {
            dirty_store("focus-to-finder");
            self.step("focus-to-finder", None)?;
            osascript(
                "tell application \"System Events\" to set frontmost of process \"Finder\" to true",
            );
            self.wait("focus-lost", Duration::from_secs(5), |snap| !snap.active)?;
            sleep(SETTLE);
            self.step("focus-back", None)?;
            activate_self();
            self.wait("focus-back", Duration::from_secs(5), |snap| {
                snap.active && snap.key
            })?;
            sleep(SETTLE);
            dirty_store("hide");
            self.step("hide", None)?;
            let _ = on_main(|mtm| NSApplication::sharedApplication(mtm).hide(None));
            self.wait("hidden", Duration::from_secs(5), |snap| !snap.visible)?;
            sleep(SETTLE);
            self.step("unhide", None)?;
            let _ = on_main(|mtm| NSApplication::sharedApplication(mtm).unhide(None));
            activate_self();
            self.wait("shown-again", Duration::from_secs(5), |snap| {
                snap.visible && snap.active && snap.key
            })?;
            self.settle("cover-settled")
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

    fn screens_text(screens: &[Screen]) -> String {
        let mut text = String::new();
        for s in screens {
            let _ = write!(
                text,
                " [id={} frame={} visible={} fps={} main={}]",
                s.id,
                frame_text(Some(s.frame)),
                frame_text(Some(s.visible)),
                s.fps,
                s.main,
            );
        }
        text
    }

    /// Why a press at `at` is refused, if it is.
    fn refused(snap: &Snap, at: (f64, f64)) -> Option<Stop> {
        let reason = if !snap.key {
            "the window is not key"
        } else if !snap.active {
            "the app is not active"
        } else if snap.full_screen {
            "the window is in full screen"
        } else if !snap.frame.is_some_and(|frame| inside(frame, at)) {
            "outside the window"
        } else {
            match snap.hit {
                Hit::Ours => return None,
                Hit::Unknown => "no hit test",
                Hit::Other(number) => return Some(format!("a press would hit window #{number}")),
            }
        };
        Some(reason.to_owned())
    }

    fn inside(frame: Frame, (x, y): (f64, f64)) -> bool {
        x >= frame.x && x < frame.x + frame.w && y >= frame.y && y < frame.y + frame.h
    }

    /// A point on the title bar, in the middle of the part one display
    /// shows (the widest part, if two do).
    fn title_bar(snap: &Snap) -> Option<(f64, f64)> {
        let f = snap.frame?;
        let y = f.y + (snap.inset / 2.0).max(6.0);
        let (left, right) = snap
            .screens
            .iter()
            .map(|s| s.frame)
            .filter(|s| y >= s.y && y < s.y + s.h)
            .map(|s| (f.x.max(s.x), (f.x + f.w).min(s.x + s.w)))
            .filter(|(left, right)| left < right)
            .max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0)))?;
        Some((f64::midpoint(left, right), y))
    }

    /// Asks System Events to make this process frontmost (an app started
    /// from a shell may not activate itself).
    fn activate_self() {
        let script = format!(
            "tell application \"System Events\" to set frontmost of (first process whose \
             unix id is {}) to true",
            std::process::id()
        );
        let ok = osascript(&script);
        say(format_args!("activate-self ok={ok}"));
    }

    fn osascript(script: &str) -> bool {
        Command::new("/usr/bin/osascript")
            .args(["-e", script])
            .output()
            .is_ok_and(|out| out.status.success())
    }

    /// Quits by the app menu's Quit item, as a click on it does (KUI's
    /// route: the run ends and its exit work runs), with no event posted.
    /// Only if no such item is found, or the app is still running 5 s
    /// later, by `terminate:`, which ends the process inside AppKit,
    /// without the exit work: the lines so far are written first.
    fn quit(why: &str) {
        let found = on_main(|mtm| {
            let menu = NSApplication::sharedApplication(mtm).mainMenu()?;
            for item in menu.itemArray().iter() {
                let Some(sub) = item.submenu() else { continue };
                for (index, entry) in sub.itemArray().iter().enumerate() {
                    if entry.keyEquivalent().to_string() == "q"
                        && entry
                            .keyEquivalentModifierMask()
                            .contains(NSEventModifierFlags::Command)
                    {
                        sub.performActionForItemAtIndex(index.try_into().ok()?);
                        return Some(());
                    }
                }
            }
            None
        })
        .flatten()
        .is_some();
        say(format_args!("quit route=menu found={found} why={why}"));
        if found {
            sleep(Duration::from_secs(5));
        }
        say(format_args!("quit route=terminate why={why}"));
        probe::flush(Duration::from_secs(1));
        let _ = on_main(|mtm| NSApplication::sharedApplication(mtm).terminate(None));
    }

    /// The left button is down by a posted press.
    static DOWN: AtomicBool = AtomicBool::new(false);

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

    /// The presses posted so far.
    static PRESSES: AtomicI64 = AtomicI64::new(0);

    fn pointer() -> CGPoint {
        CGEvent::location(CGEvent::new(None).as_deref())
    }

    fn point((x, y): (f64, f64)) -> CGPoint {
        CGPoint::new(x, y)
    }

    fn post_mouse(kind: CGEventType, at: CGPoint, flags: CGEventFlags, clicks: i64) {
        post_moved(kind, at, flags, clicks, (0, 0));
    }

    /// Posts a mouse event that says the pointer moved by `moved` points;
    /// the events of one press carry its number, as a device's do.
    fn post_moved(
        kind: CGEventType,
        at: CGPoint,
        flags: CGEventFlags,
        clicks: i64,
        moved: (i64, i64),
    ) {
        let make = |_| CGEvent::new_mouse_event(None, kind, at, CGMouseButton::Left);
        let Some(event) = (0..3).find_map(make) else {
            say(format_args!(
                "event-not-made kind={kind:?} down={}",
                DOWN.load(Ordering::SeqCst)
            ));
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

    /// A key's press and release, with `flags`, to this process.
    fn post_key(code: u16, flags: CGEventFlags) {
        let Ok(pid) = i32::try_from(std::process::id()) else {
            return;
        };
        for down in [true, false] {
            if let Some(event) = CGEvent::new_keyboard_event(None, code, down) {
                CGEvent::set_flags(Some(&event), flags);
                CGEvent::post_to_pid(pid, Some(&event));
            }
            sleep(Duration::from_millis(40));
        }
    }

    /// A press and a release at `aim`.
    fn click(aim: &Aim, flags: CGEventFlags) {
        post_mouse(CGEventType::LeftMouseDown, point(aim.0), flags, 1);
        sleep(Duration::from_millis(40));
        post_mouse(CGEventType::LeftMouseUp, point(aim.0), flags, 1);
    }

    /// The time between two drag events.
    const TICK: Duration = Duration::from_millis(16);

    /// The points of a drag, about half a second of them: a straight line,
    /// less the points outside every visible frame. The last is `to`.
    fn path(from: (f64, f64), to: (f64, f64), screens: &[Screen]) -> Vec<(f64, f64)> {
        const STEPS: u32 = 30;
        let at = |i| {
            let t = f64::from(i) / f64::from(STEPS);
            (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
        };
        (1..STEPS)
            .map(at)
            .filter(|&p| screens.iter().any(|screen| inside(screen.visible, p)))
            .chain([to])
            .collect()
    }

    /// A press at `aim`, a drag, and a release: one press and one release,
    /// whatever lies between.
    fn drag(aim: &Aim, how: &Drag, screens: &[Screen]) {
        let mut last = aim.0;
        let mut to = |at: (f64, f64)| {
            let moved = (
                (at.0.round() - last.0.round()) as i64,
                (at.1.round() - last.1.round()) as i64,
            );
            post_moved(
                CGEventType::LeftMouseDragged,
                point(at),
                CGEventFlags::empty(),
                1,
                moved,
            );
            last = at;
            sleep(TICK);
        };
        post_mouse(
            CGEventType::LeftMouseDown,
            point(aim.0),
            CGEventFlags::empty(),
            1,
        );
        sleep(Duration::from_millis(150));
        for at in path(aim.0, how.to, screens) {
            to(at);
        }
        let until = Instant::now() + how.hold;
        let mut down = false;
        while Instant::now() < until {
            down = !down;
            to((how.to.0, how.to.1 + f64::from(u8::from(down))));
        }
        sleep(Duration::from_millis(100));
        post_mouse(
            CGEventType::LeftMouseUp,
            point(last),
            CGEventFlags::empty(),
            1,
        );
    }
}
