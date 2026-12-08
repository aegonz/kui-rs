//! The motion gallery's window watch and its tour (F-690).
//!
//! - **The watch** reads the gallery window's state on the AppKit main
//!   thread every [`WATCH_EVERY`]: the display it is on, named by its
//!   refresh as the pacer reads it (kui-frame's [`ScreenRates`]: the native
//!   rate, and whether that rate varies), whether the window is full
//!   screen, and whether any of it is visible (`NSWindow.occlusionState`).
//!   The readout prints the state on each line ([`field`]), with the times
//!   it changed in that second, so a window check's arms segment
//!   themselves.
//! - **The tour** (`--tour`) moves the window itself, so a window check
//!   runs with nobody at the screen ([`plan`], [`Tour`]): on its home
//!   display, then on each other display, back home, into full screen and
//!   out, then it closes the window. It picks displays by their refresh
//!   only, never by a system id: home is the display whose rate varies (the
//!   pacer's adaptive kind), the fastest of them if several, else the
//!   fastest display; the others follow, fastest first. Each arm holds
//!   [`HOLD`] from the moment the window is where the arm puts it, the last
//!   [`LAST_HOLD`]. An arm the window does not reach in [`SEEK_TIMEOUT`] is
//!   skipped. The tour prints a line at each step, on the readout's clock.
//!
//! Costs: one main-thread operation every [`WATCH_EVERY`] (a few reads of
//! the window and the screen list), and with `--tour` one every
//! [`TOUR_EVERY`] while it moves the window; nothing on the UI thread or
//! the frame path.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kui_frame::vsync::rate::ScreenRates;

/// How long each arm holds once the window is where the arm puts it.
pub const HOLD: Duration = Duration::from_secs(20);
/// The last arm's hold: windowed on the home display after full screen.
pub const LAST_HOLD: Duration = Duration::from_secs(15);
/// An arm the window has not reached this long after the arm began is
/// skipped.
pub const SEEK_TIMEOUT: Duration = Duration::from_secs(10);
/// The least time between two commands of one arm. A move is sent again
/// after it if the window has not arrived; a full-screen toggle never is.
pub const SETTLE: Duration = Duration::from_secs(2);
/// How often the watch reads the window.
pub const WATCH_EVERY: Duration = Duration::from_millis(250);
/// How often the tour looks at the watch.
pub const TOUR_EVERY: Duration = Duration::from_millis(100);

/// A display, named by its refresh as the pacer reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    /// Its native period T, in nanoseconds ([`ScreenRates::native_period`]).
    pub period_ns: u64,
    /// Its maximum rate, in whole Hz.
    pub hz: u16,
    /// Whether its rate varies (the pacer's `RefreshKind::Adaptive`).
    pub adaptive: bool,
}

impl Display {
    /// The display `rates` describes; `None` when its period is unknown.
    pub fn of(rates: ScreenRates) -> Option<Self> {
        let period_ns = u64::try_from(rates.native_period()?.as_nanos()).ok()?;
        let hz = rates
            .native_hz()
            .unwrap_or_else(|| (1e9 / period_ns as f64).round() as u16);
        Some(Self {
            period_ns,
            hz,
            adaptive: rates.is_variable_refresh(),
        })
    }
}

impl fmt::Display for Display {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.adaptive { "adaptive" } else { "fixed" };
        write!(f, "{} Hz {kind}", self.hz)
    }
}

/// The screen a window is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// Its place in `NSScreen.screens` when it was read: the tour's handle
    /// on a screen it planned for, never printed.
    pub index: u8,
    /// Its display's maximum rate, in whole Hz.
    pub hz: u16,
    /// Whether its display's rate varies.
    pub adaptive: bool,
}

/// The window's state, as the watch read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowState {
    /// The screen it is on; `None` while it is on none, or that screen's
    /// refresh is unknown.
    pub screen: Option<Place>,
    /// Whether it is full screen (`NSWindowStyleMask::FullScreen`).
    pub full_screen: bool,
    /// Whether any of it is visible (`NSWindowOcclusionState::Visible`).
    pub visible: bool,
}

/// [`WindowState::pack`]'s bits: a read state has `KNOWN`, so 0 is "not
/// read yet".
const KNOWN: u64 = 1;
const ON_SCREEN: u64 = 1 << 1;
const FULL_SCREEN: u64 = 1 << 2;
const VISIBLE: u64 = 1 << 3;
const ADAPTIVE: u64 = 1 << 4;
const INDEX_SHIFT: u32 = 8;
const HZ_SHIFT: u32 = 16;

impl WindowState {
    /// One word for an atomic, never 0.
    pub const fn pack(self) -> u64 {
        let mut word = KNOWN;
        if let Some(place) = self.screen {
            word |=
                ON_SCREEN | ((place.index as u64) << INDEX_SHIFT) | ((place.hz as u64) << HZ_SHIFT);
            if place.adaptive {
                word |= ADAPTIVE;
            }
        }
        if self.full_screen {
            word |= FULL_SCREEN;
        }
        if self.visible {
            word |= VISIBLE;
        }
        word
    }

    /// The state `word` packs; `None` for 0 (not read yet).
    pub const fn unpack(word: u64) -> Option<Self> {
        if word & KNOWN == 0 {
            return None;
        }
        let screen = if word & ON_SCREEN != 0 {
            Some(Place {
                index: (word >> INDEX_SHIFT) as u8,
                hz: (word >> HZ_SHIFT) as u16,
                adaptive: word & ADAPTIVE != 0,
            })
        } else {
            None
        };
        Some(Self {
            screen,
            full_screen: word & FULL_SCREEN != 0,
            visible: word & VISIBLE != 0,
        })
    }
}

/// Where the tour is, for the readout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TourStatus {
    /// Moving the window into arm `.0`'s place.
    Seek(char),
    /// Holding arm `.0`.
    Hold(char),
    /// Past its last arm.
    Done,
}

impl TourStatus {
    const fn pack(self) -> u64 {
        match self {
            Self::Seek(label) => (1 << 8) | (label as u64),
            Self::Hold(label) => (2 << 8) | (label as u64),
            Self::Done => 3 << 8,
        }
    }

    fn unpack(word: u64) -> Option<Self> {
        let label = char::from((word & 0xff) as u8);
        match word >> 8 {
            1 => Some(Self::Seek(label)),
            2 => Some(Self::Hold(label)),
            3 => Some(Self::Done),
            _ => None,
        }
    }
}

/// The watch's store: the main thread writes the state, the tour its
/// status, and the readout reads both once a second.
#[derive(Debug, Default)]
pub struct Watch {
    state: AtomicU64,
    changes: AtomicU64,
    tour: AtomicU64,
}

impl Watch {
    /// Keep `state`, counting a change when a state was read before and
    /// this one differs. One writer (the main thread).
    pub fn note(&self, state: WindowState) {
        let word = state.pack();
        let before = self.state.swap(word, Ordering::AcqRel);
        if before != 0 && before != word {
            self.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The newest state; `None` before the first read.
    pub fn state(&self) -> Option<WindowState> {
        WindowState::unpack(self.state.load(Ordering::Acquire))
    }

    /// The times the state changed since the first read.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    /// Keep the tour's status.
    pub fn set_tour(&self, status: TourStatus) {
        self.tour.store(status.pack(), Ordering::Relaxed);
    }

    /// The tour's status; `None` without a tour.
    pub fn tour(&self) -> Option<TourStatus> {
        TourStatus::unpack(self.tour.load(Ordering::Relaxed))
    }
}

/// The readout's window field, appended to a line:
/// ` | window 120 Hz adaptive windowed visible changed 0`, then
/// ` | tour B hold` in a tour. `changed` is the times the state changed
/// since the line before. Before the first read the state reads `?`; off
/// every screen (or on one whose refresh is unknown), `no display`.
pub fn field(out: &mut String, state: Option<WindowState>, changed: u64, tour: Option<TourStatus>) {
    out.push_str(" | window ");
    match state {
        None => out.push('?'),
        Some(state) => {
            match state.screen {
                Some(place) => {
                    let kind = if place.adaptive { "adaptive" } else { "fixed" };
                    let _ = write!(out, "{} Hz {kind}", place.hz);
                }
                None => out.push_str("no display"),
            }
            out.push_str(if state.full_screen {
                " full-screen"
            } else {
                " windowed"
            });
            out.push_str(if state.visible {
                " visible"
            } else {
                " occluded"
            });
        }
    }
    let _ = write!(out, " changed {changed}");
    match tour {
        Some(TourStatus::Seek(label)) => {
            let _ = write!(out, " | tour {label} seek");
        }
        Some(TourStatus::Hold(label)) => {
            let _ = write!(out, " | tour {label} hold");
        }
        Some(TourStatus::Done) => out.push_str(" | tour done"),
        None => {}
    }
}

/// One arm of a tour: where the window goes, and how long it holds there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arm {
    /// `A`, `B`, ... in order.
    pub label: char,
    /// The screen's place in the list the plan was made from.
    pub screen: u8,
    /// That screen's display.
    pub display: Display,
    /// Whether the window is full screen there.
    pub full_screen: bool,
    /// How long it holds once there.
    pub hold: Duration,
}

/// The tour over `screens`: each screen's display, in `NSScreen.screens`'
/// order, `None` where its refresh is unknown (the tour leaves it out).
///
/// Home is the fastest display whose rate varies, else the fastest display;
/// the others follow fastest first. The order of the list only breaks ties
/// between displays of one period. The arms: home windowed, each other
/// display windowed, home windowed again (only after another display),
/// home full screen, then home windowed for [`LAST_HOLD`]. Empty when no
/// display's refresh is known.
pub fn plan(screens: &[Option<Display>]) -> Vec<Arm> {
    let known: Vec<(u8, Display)> = screens
        .iter()
        .enumerate()
        .filter_map(|(index, display)| Some((u8::try_from(index).ok()?, (*display)?)))
        .collect();
    let Some(home) = known
        .iter()
        .copied()
        .min_by_key(|&(index, display)| (!display.adaptive, display.period_ns, index))
    else {
        return Vec::new();
    };
    let mut others: Vec<(u8, Display)> = known
        .iter()
        .copied()
        .filter(|&(index, _)| index != home.0)
        .collect();
    others.sort_by_key(|&(index, display)| (display.period_ns, index));
    let mut arms = Vec::with_capacity(others.len() + 4);
    let mut push = |(screen, display): (u8, Display), full_screen: bool, hold: Duration| {
        let label = char::from(b'A' + arms.len() as u8);
        arms.push(Arm {
            label,
            screen,
            display,
            full_screen,
            hold,
        });
    };
    push(home, false, HOLD);
    for &other in &others {
        push(other, false, HOLD);
    }
    if !others.is_empty() {
        push(home, false, HOLD);
    }
    push(home, true, HOLD);
    push(home, false, LAST_HOLD);
    arms
}

/// The plan's line: `tour plan: A 120 Hz adaptive windowed 20 s, ..., then
/// close`.
pub fn describe(arms: &[Arm]) -> String {
    if arms.is_empty() {
        return "tour plan: no display with a known refresh; closing".to_owned();
    }
    let mut out = "tour plan:".to_owned();
    for (at, arm) in arms.iter().enumerate() {
        let _ = write!(
            out,
            "{} {} {} {} {} s",
            if at == 0 { "" } else { "," },
            arm.label,
            arm.display,
            if arm.full_screen {
                "full-screen"
            } else {
                "windowed"
            },
            arm.hold.as_secs()
        );
    }
    out.push_str(", then close");
    out
}

/// What the tour asks of the window, on the main thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Centre the window on the screen at this place in `NSScreen.screens`.
    Move(u8),
    /// Toggle into full screen, if it is not full screen.
    EnterFullScreen,
    /// Toggle out of full screen, if it is full screen.
    LeaveFullScreen,
    /// Close the window: the gallery prints its summary and exits.
    Close,
}

/// What one look at the window gives.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// A command to send to the window.
    pub command: Option<Command>,
    /// A line to print.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Moving into the arm's place since `since`; `sent` is the last
    /// command and when.
    Seek {
        since: Duration,
        sent: Option<(Command, Duration)>,
    },
    /// Holding until `until`; `left` once the window was seen elsewhere.
    Hold { until: Duration, left: bool },
    /// Past the last arm: the close is owed.
    Closing,
    /// Closed.
    Done,
}

/// The tour: its arms, the arm it is on, and what it is doing.
#[derive(Debug)]
pub struct Tour {
    arms: Vec<Arm>,
    at: usize,
    phase: Phase,
}

/// Whether `seen` is `arm`'s place.
fn reached(arm: &Arm, seen: Option<WindowState>) -> bool {
    seen.is_some_and(|seen| {
        seen.screen.map(|place| place.index) == Some(arm.screen)
            && seen.full_screen == arm.full_screen
    })
}

/// The command that brings the window from `seen` towards `arm`'s place:
/// out of full screen first, then to the screen, then into full screen.
fn need(arm: &Arm, seen: Option<WindowState>) -> Option<Command> {
    let seen = seen?;
    let here = seen.screen.map(|place| place.index) == Some(arm.screen);
    match (seen.full_screen, here, arm.full_screen) {
        (true, true, true) | (false, true, false) => None,
        (true, _, _) => Some(Command::LeaveFullScreen),
        (false, false, _) => Some(Command::Move(arm.screen)),
        (false, true, true) => Some(Command::EnterFullScreen),
    }
}

impl Tour {
    /// A tour over `arms`, starting at `now` on the readout's clock.
    pub fn new(arms: Vec<Arm>, now: Duration) -> Self {
        let phase = if arms.is_empty() {
            Phase::Closing
        } else {
            Phase::Seek {
                since: now,
                sent: None,
            }
        };
        Self { arms, at: 0, phase }
    }

    /// Whether the window was told to close.
    pub const fn done(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    /// Where the tour is, for the readout.
    pub fn status(&self) -> TourStatus {
        let label = self.arms.get(self.at).map_or('?', |arm| arm.label);
        match self.phase {
            Phase::Seek { .. } => TourStatus::Seek(label),
            Phase::Hold { .. } => TourStatus::Hold(label),
            Phase::Closing | Phase::Done => TourStatus::Done,
        }
    }

    /// The next arm, or the close after the last.
    fn advance(&mut self, now: Duration) {
        self.at += 1;
        self.phase = if self.at < self.arms.len() {
            Phase::Seek {
                since: now,
                sent: None,
            }
        } else {
            Phase::Closing
        };
    }

    /// Look at the window as the watch last read it (`seen`) at `now`.
    pub fn poll(&mut self, now: Duration, seen: Option<WindowState>) -> Step {
        match self.phase {
            Phase::Done => Step::default(),
            Phase::Closing => {
                self.phase = Phase::Done;
                Step {
                    command: Some(Command::Close),
                    note: Some("tour: done; closing the window".to_owned()),
                }
            }
            Phase::Hold { until, left } => {
                let arm = self.arms[self.at];
                if now >= until {
                    self.advance(now);
                    return Step::default();
                }
                if !left && !reached(&arm, seen) {
                    self.phase = Phase::Hold { until, left: true };
                    return Step {
                        command: None,
                        note: Some(format!(
                            "tour {}: the window left the arm's place ({}); holding on",
                            arm.label,
                            seen_text(seen)
                        )),
                    };
                }
                Step::default()
            }
            Phase::Seek { since, sent } => {
                let arm = self.arms[self.at];
                if reached(&arm, seen) {
                    self.phase = Phase::Hold {
                        until: now + arm.hold,
                        left: false,
                    };
                    return Step {
                        command: None,
                        note: Some(format!(
                            "tour {}: on the {} display, {}; holding {} s",
                            arm.label,
                            arm.display,
                            if arm.full_screen {
                                "full-screen"
                            } else {
                                "windowed"
                            },
                            arm.hold.as_secs()
                        )),
                    };
                }
                if now.saturating_sub(since) >= SEEK_TIMEOUT {
                    let note = format!(
                        "tour {}: not reached in {} s ({}); skipped",
                        arm.label,
                        SEEK_TIMEOUT.as_secs(),
                        seen_text(seen)
                    );
                    self.advance(now);
                    return Step {
                        command: None,
                        note: Some(note),
                    };
                }
                let Some(command) = need(&arm, seen) else {
                    return Step::default();
                };
                let send = sent.is_none_or(|(last, at)| {
                    now.saturating_sub(at) >= SETTLE
                        && (last != command || matches!(command, Command::Move(_)))
                });
                if !send {
                    return Step::default();
                }
                self.phase = Phase::Seek {
                    since,
                    sent: Some((command, now)),
                };
                let what = match command {
                    Command::Move(_) => format!("moving the window to the {} display", arm.display),
                    Command::EnterFullScreen => "entering full screen".to_owned(),
                    Command::LeaveFullScreen => "leaving full screen".to_owned(),
                    Command::Close => "closing".to_owned(),
                };
                Step {
                    command: Some(command),
                    note: Some(format!("tour {}: {what}", arm.label)),
                }
            }
        }
    }
}

/// `seen` for a tour line: `window 75 Hz fixed windowed visible`.
fn seen_text(seen: Option<WindowState>) -> String {
    let mut out = String::new();
    field(&mut out, seen, 0, None);
    let text = out.trim_start_matches(" | ");
    text.strip_suffix(" changed 0").unwrap_or(text).to_owned()
}

/// A frame of `size` (width, height) centred in `area` (x, y, width,
/// height, AppKit's bottom-left global coordinates), shrunk to fit it.
pub fn centred(size: (f64, f64), area: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    let (x, y, width, height) = area;
    let (w, h) = (size.0.min(width), size.1.min(height));
    (x + (width - w) / 2.0, y + (height - h) / 2.0, w, h)
}

#[cfg(target_os = "macos")]
pub use appkit::{spawn_tour, spawn_watch};

/// Off macOS the watch has no window to read.
#[cfg(not(target_os = "macos"))]
pub fn spawn_watch(
    _title: &'static str,
    _watch: std::sync::Arc<Watch>,
    _stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the window watch reads AppKit",
    ))
}

/// Off macOS there is no tour.
#[cfg(not(target_os = "macos"))]
pub fn spawn_tour(
    _title: &'static str,
    _watch: std::sync::Arc<Watch>,
    _stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _opened: std::time::Instant,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the tour moves an AppKit window",
    ))
}

/// The main-thread side: reading the window and the screens, and the tour's
/// commands. The window is found by its title, on the main queue.
#[cfg(target_os = "macos")]
mod appkit {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    use block2_06::RcBlock;
    use kui_frame::vsync::rate::ScreenRates;
    use objc2_06::MainThreadMarker;
    use objc2_app_kit_03::{
        NSApplication, NSScreen, NSWindow, NSWindowOcclusionState, NSWindowStyleMask,
    };
    use objc2_foundation_03::{NSOperationQueue, NSPoint, NSRect, NSSize};

    use super::{
        Command, Display, Place, SEEK_TIMEOUT, TOUR_EVERY, Tour, WATCH_EVERY, Watch, WindowState,
        centred, describe, plan,
    };

    /// Run `work` on the window titled `title` on the AppKit main thread,
    /// when the main thread next turns.
    fn on_main(title: &'static str, work: impl Fn(&NSWindow, MainThreadMarker) + Send + 'static) {
        let block = RcBlock::new(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            for window in NSApplication::sharedApplication(mtm).windows().iter() {
                if window.title().to_string() == title {
                    work(&window, mtm);
                    return;
                }
            }
        });
        // SAFETY: the main queue runs the block on the main thread, and it
        // captures only `title` and `work`, which are `Send`.
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
    }

    /// `screen`'s display, as the pacer reads it (kui-host's
    /// `DisplayInfo::for_window` reads the same three properties). These
    /// reads need macOS 12, as kui-host's do.
    fn display_of(screen: &NSScreen) -> Option<Display> {
        Display::of(ScreenRates {
            maximum_frames_per_second: screen.maximumFramesPerSecond(),
            minimum_refresh_interval_s: screen.minimumRefreshInterval(),
            maximum_refresh_interval_s: screen.maximumRefreshInterval(),
        })
    }

    /// The window's state, on the main thread.
    fn read(window: &NSWindow, mtm: MainThreadMarker) -> WindowState {
        let screens = NSScreen::screens(mtm);
        let screen = window.screen().and_then(|screen| {
            // `==` is `isEqual:`: AppKit does not promise the same object
            // for the same screen.
            let index = screens.iter().position(|listed| *listed == *screen)?;
            let display = display_of(&screen)?;
            Some(Place {
                index: u8::try_from(index).ok()?,
                hz: display.hz,
                adaptive: display.adaptive,
            })
        });
        WindowState {
            screen,
            full_screen: window.styleMask().contains(NSWindowStyleMask::FullScreen),
            visible: window
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible),
        }
    }

    /// Carry out `command` on the main thread. A move centres a window of
    /// `size` (the window's first, so every arm shows the same window) on
    /// its screen; a toggle is sent only when the window is not already
    /// where it leads.
    fn act(title: &'static str, command: Command, size: (f64, f64)) {
        on_main(title, move |window, mtm| {
            let full = window.styleMask().contains(NSWindowStyleMask::FullScreen);
            match command {
                Command::Move(index) => {
                    let Some(screen) = NSScreen::screens(mtm).iter().nth(usize::from(index)) else {
                        return;
                    };
                    let area = screen.visibleFrame();
                    let (x, y, width, height) = centred(
                        size,
                        (
                            area.origin.x,
                            area.origin.y,
                            area.size.width,
                            area.size.height,
                        ),
                    );
                    window.setFrame_display(
                        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)),
                        true,
                    );
                }
                Command::EnterFullScreen if !full => window.toggleFullScreen(None),
                Command::LeaveFullScreen if full => window.toggleFullScreen(None),
                Command::EnterFullScreen | Command::LeaveFullScreen => {}
                Command::Close => window.performClose(None),
            }
        });
    }

    /// The watch's thread: reads the window titled `title` into `watch`
    /// every [`WATCH_EVERY`] until `stop`.
    pub fn spawn_watch(
        title: &'static str,
        watch: Arc<Watch>,
        stop: Arc<AtomicBool>,
    ) -> std::io::Result<JoinHandle<()>> {
        thread::Builder::new()
            .name("motion-gallery-watch".to_owned())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let watch = Arc::clone(&watch);
                    on_main(title, move |window, mtm| watch.note(read(window, mtm)));
                    thread::park_timeout(WATCH_EVERY);
                }
            })
    }

    /// The tour's thread: once the window is seen visible, it plans the
    /// tour over the screens and runs it, printing its lines on the
    /// readout's clock (`opened` is its 0), until it closes the window or
    /// `stop`.
    pub fn spawn_tour(
        title: &'static str,
        watch: Arc<Watch>,
        stop: Arc<AtomicBool>,
        opened: Instant,
    ) -> std::io::Result<JoinHandle<()>> {
        thread::Builder::new()
            .name("motion-gallery-tour".to_owned())
            .spawn(move || {
                let say = |note: &str| {
                    println!(
                        "motion_gallery: {:.1} s | {note}",
                        opened.elapsed().as_secs_f64()
                    );
                };
                let looking = Instant::now();
                while !watch.state().is_some_and(|state| state.visible) {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    if looking.elapsed() >= SEEK_TIMEOUT {
                        say("tour: the window was not seen visible in 10 s; no tour, closing");
                        act(title, Command::Close, (0.0, 0.0));
                        return;
                    }
                    thread::park_timeout(TOUR_EVERY);
                }
                let (screens_tx, screens_rx) = mpsc::channel();
                on_main(title, move |window, mtm| {
                    let screens = NSScreen::screens(mtm)
                        .iter()
                        .map(|screen| display_of(&screen))
                        .collect::<Vec<_>>();
                    let size = window.frame().size;
                    let _ = screens_tx.send((screens, (size.width, size.height)));
                });
                // Polled, so a window that closes meanwhile ends the thread
                // within a tick.
                let asked = Instant::now();
                let (screens, size) = loop {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    match screens_rx.recv_timeout(TOUR_EVERY) {
                        Ok(found) => break found,
                        Err(mpsc::RecvTimeoutError::Timeout) if asked.elapsed() < SEEK_TIMEOUT => {}
                        Err(_) => {
                            say("tour: no screen list; no tour, closing");
                            act(title, Command::Close, (0.0, 0.0));
                            return;
                        }
                    }
                };
                let arms = plan(&screens);
                say(&describe(&arms));
                let mut tour = Tour::new(arms, opened.elapsed());
                while !tour.done() && !stop.load(Ordering::Acquire) {
                    let next = tour.poll(opened.elapsed(), watch.state());
                    watch.set_tour(tour.status());
                    if let Some(note) = next.note {
                        say(&note);
                    }
                    if let Some(command) = next.command {
                        act(title, command, size);
                    }
                    thread::park_timeout(TOUR_EVERY);
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui_frame::vsync::rate::ScreenRates;

    use super::{
        Arm, Command, Display, HOLD, LAST_HOLD, Place, SEEK_TIMEOUT, SETTLE, TOUR_EVERY, Tour,
        TourStatus, Watch, WindowState, centred, describe, field, plan,
    };

    /// NSScreen's readings for a fixed display at `hz`.
    fn fixed(hz: f64) -> ScreenRates {
        ScreenRates {
            maximum_frames_per_second: hz.round() as isize,
            minimum_refresh_interval_s: 1.0 / hz,
            maximum_refresh_interval_s: 1.0 / hz,
        }
    }

    /// A ProMotion panel: 120 Hz down to 24.
    fn promotion() -> ScreenRates {
        ScreenRates {
            maximum_frames_per_second: 120,
            minimum_refresh_interval_s: 1.0 / 120.0,
            maximum_refresh_interval_s: 1.0 / 24.0,
        }
    }

    fn display(rates: ScreenRates) -> Option<Display> {
        Display::of(rates)
    }

    /// A three-display rig: an adaptive 120 Hz panel, a fixed 165 Hz and a
    /// fixed 75 Hz display, listed in `order` (indices into that list).
    fn rig(order: [usize; 3]) -> Vec<Option<Display>> {
        let all = [
            display(promotion()),
            display(fixed(165.1)),
            display(fixed(74.97)),
        ];
        order.iter().map(|&at| all[at]).collect()
    }

    /// The arms as (display Hz, full screen, hold s).
    fn shape(arms: &[Arm]) -> Vec<(u16, bool, u64)> {
        arms.iter()
            .map(|arm| (arm.display.hz, arm.full_screen, arm.hold.as_secs()))
            .collect()
    }

    #[test]
    fn a_display_is_named_by_its_refresh_as_the_pacer_reads_it() {
        let panel = display(promotion()).expect("known");
        assert!(panel.adaptive);
        assert_eq!(panel.hz, 120);
        assert_eq!(panel.period_ns, 8_333_333);
        assert_eq!(panel.to_string(), "120 Hz adaptive");
        let slow = display(fixed(74.97)).expect("known");
        assert!(!slow.adaptive);
        assert_eq!(slow.hz, 75);
        assert_eq!(slow.to_string(), "75 Hz fixed");
        // Before macOS 12 there is no reading: no display.
        assert_eq!(
            display(ScreenRates {
                maximum_frames_per_second: 0,
                minimum_refresh_interval_s: 0.0,
                maximum_refresh_interval_s: 0.0,
            }),
            None
        );
    }

    /// A three-display rig, in every order the OS may list it: home is the
    /// adaptive panel, then 165 Hz, then 75 Hz, home, home full screen,
    /// home again for the shorter last hold.
    #[test]
    fn the_tour_goes_home_then_fastest_first_then_home_into_full_screen_and_out() {
        let want = vec![
            (120, false, 20),
            (165, false, 20),
            (75, false, 20),
            (120, false, 20),
            (120, true, 20),
            (120, false, 15),
        ];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let screens = rig(order);
            let arms = plan(&screens);
            assert_eq!(shape(&arms), want, "listed as {order:?}");
            let labels: String = arms.iter().map(|arm| arm.label).collect();
            assert_eq!(labels, "ABCDEF");
            // Each arm's screen is the listed screen with its display.
            for arm in &arms {
                assert_eq!(screens[usize::from(arm.screen)], Some(arm.display));
            }
        }
        assert_eq!(
            describe(&plan(&rig([2, 1, 0]))),
            "tour plan: A 120 Hz adaptive windowed 20 s, B 165 Hz fixed windowed 20 s, \
             C 75 Hz fixed windowed 20 s, D 120 Hz adaptive windowed 20 s, \
             E 120 Hz adaptive full-screen 20 s, F 120 Hz adaptive windowed 15 s, then close"
        );
    }

    #[test]
    fn home_is_the_fastest_adaptive_display_else_the_fastest() {
        // Two adaptive displays: the faster is home.
        let slow_adaptive = display(ScreenRates {
            maximum_frames_per_second: 60,
            minimum_refresh_interval_s: 1.0 / 60.0,
            maximum_refresh_interval_s: 1.0 / 48.0,
        });
        let arms = plan(&[slow_adaptive, display(fixed(144.0)), display(promotion())]);
        assert_eq!(arms[0].display.hz, 120);
        assert_eq!(
            shape(&arms)[1..3],
            [(144, false, 20), (60, false, 20)],
            "the others fastest first, adaptive or not"
        );
        // No adaptive display: the fastest is home.
        let arms = plan(&[display(fixed(60.0)), display(fixed(144.0))]);
        assert_eq!(
            shape(&arms),
            [
                (144, false, 20),
                (60, false, 20),
                (144, false, 20),
                (144, true, 20),
                (144, false, 15)
            ]
        );
        // Two displays of one period: the one listed first is home.
        let arms = plan(&[display(fixed(60.0)), display(fixed(60.0))]);
        assert_eq!((arms[0].screen, arms[1].screen), (0, 1));
    }

    #[test]
    fn one_display_tours_full_screen_only_and_unknown_displays_are_left_out() {
        let arms = plan(&[None, display(promotion()), None]);
        assert_eq!(
            shape(&arms),
            [(120, false, 20), (120, true, 20), (120, false, 15)]
        );
        assert!(arms.iter().all(|arm| arm.screen == 1));
        assert!(plan(&[None, None]).is_empty());
        assert!(plan(&[]).is_empty());
        assert_eq!(
            describe(&[]),
            "tour plan: no display with a known refresh; closing"
        );
    }

    #[test]
    fn the_window_state_packs_into_one_word_and_0_is_unread() {
        let states = [
            WindowState {
                screen: Some(Place {
                    index: 2,
                    hz: 165,
                    adaptive: false,
                }),
                full_screen: false,
                visible: true,
            },
            WindowState {
                screen: Some(Place {
                    index: 0,
                    hz: 120,
                    adaptive: true,
                }),
                full_screen: true,
                visible: false,
            },
            WindowState {
                screen: None,
                full_screen: false,
                visible: false,
            },
        ];
        for state in states {
            assert_ne!(state.pack(), 0);
            assert_eq!(WindowState::unpack(state.pack()), Some(state));
        }
        assert_eq!(WindowState::unpack(0), None);
    }

    #[test]
    fn the_watch_counts_changes_after_the_first_read() {
        let watch = Watch::default();
        assert_eq!(
            (watch.state(), watch.changes(), watch.tour()),
            (None, 0, None)
        );
        let home = WindowState {
            screen: Some(Place {
                index: 0,
                hz: 120,
                adaptive: true,
            }),
            full_screen: false,
            visible: true,
        };
        watch.note(home);
        watch.note(home);
        assert_eq!((watch.state(), watch.changes()), (Some(home), 0));
        watch.note(WindowState {
            visible: false,
            ..home
        });
        watch.note(home);
        assert_eq!(watch.changes(), 2);
        watch.set_tour(TourStatus::Hold('C'));
        assert_eq!(watch.tour(), Some(TourStatus::Hold('C')));
        watch.set_tour(TourStatus::Done);
        assert_eq!(watch.tour(), Some(TourStatus::Done));
    }

    #[test]
    fn the_window_field_names_display_full_screen_occlusion_and_the_tour() {
        let state = WindowState {
            screen: Some(Place {
                index: 1,
                hz: 165,
                adaptive: false,
            }),
            full_screen: false,
            visible: true,
        };
        let text = |state, changed, tour| {
            let mut out = String::new();
            field(&mut out, state, changed, tour);
            out
        };
        assert_eq!(
            text(Some(state), 0, None),
            " | window 165 Hz fixed windowed visible changed 0"
        );
        assert_eq!(
            text(
                Some(WindowState {
                    screen: Some(Place {
                        index: 0,
                        hz: 120,
                        adaptive: true,
                    }),
                    full_screen: true,
                    visible: false,
                }),
                2,
                Some(TourStatus::Hold('E'))
            ),
            " | window 120 Hz adaptive full-screen occluded changed 2 | tour E hold"
        );
        assert_eq!(
            text(
                Some(WindowState {
                    screen: None,
                    ..state
                }),
                1,
                Some(TourStatus::Seek('B'))
            ),
            " | window no display windowed visible changed 1 | tour B seek"
        );
        assert_eq!(
            text(None, 0, Some(TourStatus::Done)),
            " | window ? changed 0 | tour done"
        );
    }

    /// A window that carries out the tour's commands a while after each
    /// arrives, as AppKit does: a move in 0.3 s, a full-screen toggle in
    /// 1 s (the animation).
    struct FakeWindow {
        screens: Vec<Option<Display>>,
        state: WindowState,
        /// The command in flight and when it lands.
        pending: Option<(Command, Duration)>,
        /// Whether full-screen toggles take effect.
        full_screen_works: bool,
        closed: bool,
        log: Vec<(Duration, Command)>,
    }

    impl FakeWindow {
        fn new(screens: Vec<Option<Display>>, on: u8) -> Self {
            let mut window = Self {
                screens,
                state: WindowState {
                    screen: None,
                    full_screen: false,
                    visible: true,
                },
                pending: None,
                full_screen_works: true,
                closed: false,
                log: Vec::new(),
            };
            window.put(on);
            window
        }

        fn put(&mut self, index: u8) {
            let display = self.screens[usize::from(index)].expect("known");
            self.state.screen = Some(Place {
                index,
                hz: display.hz,
                adaptive: display.adaptive,
            });
        }

        fn send(&mut self, now: Duration, command: Command) {
            self.log.push((now, command));
            let lands = match command {
                Command::Move(_) => Duration::from_millis(300),
                Command::EnterFullScreen | Command::LeaveFullScreen => Duration::from_secs(1),
                Command::Close => Duration::ZERO,
            };
            self.pending = Some((command, now + lands));
        }

        fn tick(&mut self, now: Duration) {
            let Some((command, lands)) = self.pending else {
                return;
            };
            if now < lands {
                return;
            }
            self.pending = None;
            match command {
                Command::Move(index) if !self.state.full_screen => self.put(index),
                Command::EnterFullScreen if self.full_screen_works => {
                    self.state.full_screen = true;
                }
                Command::LeaveFullScreen if self.full_screen_works => {
                    self.state.full_screen = false;
                }
                Command::Close => self.closed = true,
                _ => {}
            }
        }
    }

    /// Run `tour` against `window` on a 100 ms poll, as the tour's thread
    /// does, from `start` until it is done (or 10 minutes). Each note with
    /// its time.
    fn drive(tour: &mut Tour, window: &mut FakeWindow, start: Duration) -> Vec<(Duration, String)> {
        let mut notes = Vec::new();
        let mut now = start;
        while !tour.done() && now < Duration::from_mins(10) {
            window.tick(now);
            let step = tour.poll(now, Some(window.state));
            if let Some(note) = step.note {
                notes.push((now, note));
            }
            if let Some(command) = step.command {
                window.send(now, command);
            }
            now += TOUR_EVERY;
        }
        window.tick(now);
        notes
    }

    /// The time of the first note that starts with `prefix`.
    fn at(notes: &[(Duration, String)], prefix: &str) -> Duration {
        notes
            .iter()
            .find(|(_, note)| note.starts_with(prefix))
            .unwrap_or_else(|| panic!("no note `{prefix}` in {notes:#?}"))
            .0
    }

    /// The window opens on the 75 Hz display (a run that opened on the
    /// slowest display): the tour moves it home first, holds each arm its full
    /// time from arrival, sends each command once, and closes the window.
    #[test]
    fn the_tour_takes_the_window_through_every_arm_and_closes_it() {
        let screens = rig([2, 0, 1]); // 75 Hz, the panel, 165 Hz
        let arms = plan(&screens);
        let mut window = FakeWindow::new(screens, 0);
        let start = Duration::from_millis(400);
        let mut tour = Tour::new(arms, start);
        assert_eq!(tour.status(), TourStatus::Seek('A'));
        let notes = drive(&mut tour, &mut window, start);
        assert!(window.closed, "{notes:#?}");
        assert_eq!(tour.status(), TourStatus::Done);
        let commands: Vec<Command> = window.log.iter().map(|&(_, command)| command).collect();
        assert_eq!(
            commands,
            [
                Command::Move(1),
                Command::Move(2),
                Command::Move(0),
                Command::Move(1),
                Command::EnterFullScreen,
                Command::LeaveFullScreen,
                Command::Close,
            ],
            "{notes:#?}"
        );
        // Each arm holds its full time from the moment it was reached.
        for (arm, next, hold) in [
            ("tour A: on", "tour B: moving", HOLD),
            ("tour B: on", "tour C: moving", HOLD),
            ("tour C: on", "tour D: moving", HOLD),
            ("tour D: on", "tour E: entering", HOLD),
            ("tour E: on", "tour F: leaving", HOLD),
            ("tour F: on", "tour: done", LAST_HOLD),
        ] {
            let held = at(&notes, next) - at(&notes, arm);
            assert!(
                held >= hold && held <= hold + 2 * TOUR_EVERY,
                "{arm}: held {held:?}"
            );
        }
        assert!(
            at(&notes, "tour E: on") - at(&notes, "tour E: entering") >= Duration::from_secs(1)
        );
        assert!(notes.iter().all(|(_, note)| !note.contains("skipped")));
        // About two minutes in all: five 20 s holds, one 15 s, the moves.
        let total = at(&notes, "tour: done") - start;
        assert!(
            total > Duration::from_secs(115) && total < Duration::from_secs(125),
            "{total:?}"
        );
    }

    /// A toggle that never takes is sent once, and the arm is skipped after
    /// [`SEEK_TIMEOUT`]; the tour goes on. A move that does not land is sent
    /// again after [`SETTLE`].
    #[test]
    fn an_arm_not_reached_is_skipped_and_a_toggle_is_never_sent_twice() {
        let screens = rig([0, 1, 2]);
        let arms = plan(&screens);
        let mut window = FakeWindow::new(screens, 0);
        window.full_screen_works = false;
        let mut tour = Tour::new(arms, Duration::ZERO);
        let notes = drive(&mut tour, &mut window, Duration::ZERO);
        assert!(window.closed);
        let toggles = window
            .log
            .iter()
            .filter(|(_, command)| *command == Command::EnterFullScreen)
            .count();
        assert_eq!(toggles, 1, "{notes:#?}");
        let skipped = at(
            &notes,
            "tour E: not reached in 10 s (window 120 Hz adaptive windowed visible); skipped",
        );
        assert!(skipped - at(&notes, "tour E: entering") >= SEEK_TIMEOUT - TOUR_EVERY);
        // F is home windowed: already there once E is skipped.
        assert!(at(&notes, "tour F: on") <= skipped + TOUR_EVERY);

        // A window that stays put: the move goes again every SETTLE, then
        // the arm is skipped.
        let screens = rig([0, 1, 2]);
        let mut stuck = FakeWindow::new(screens.clone(), 0);
        let mut tour = Tour::new(plan(&screens), Duration::ZERO);
        let mut now = Duration::ZERO;
        let mut moves = Vec::new();
        while now < Duration::from_secs(40) {
            // The window never moves: drop what is pending.
            stuck.pending = None;
            let step = tour.poll(now, Some(stuck.state));
            if let Some(Command::Move(index)) = step.command {
                moves.push((now, index));
            }
            now += TOUR_EVERY;
        }
        let to_b: Vec<Duration> = moves
            .iter()
            .filter(|&&(_, index)| index == 1)
            .map(|&(at, _)| at)
            .collect();
        assert!(to_b.len() >= 4, "{moves:?}");
        assert!(to_b.windows(2).all(|pair| pair[1] - pair[0] >= SETTLE));
    }

    /// A window someone moves during a hold is noted once; the hold goes
    /// on. An unread window gets no command.
    #[test]
    fn a_window_that_leaves_its_place_is_noted_and_an_unread_one_gets_no_command() {
        let screens = rig([0, 1, 2]);
        let mut tour = Tour::new(plan(&screens), Duration::ZERO);
        assert_eq!(tour.poll(Duration::ZERO, None), Default::default());
        let mut window = FakeWindow::new(screens, 0);
        let step = tour.poll(Duration::from_millis(100), Some(window.state));
        assert_eq!(step.command, None);
        assert_eq!(tour.status(), TourStatus::Hold('A'));
        window.put(2);
        let moved = tour.poll(Duration::from_secs(5), Some(window.state));
        assert_eq!(
            moved.note.as_deref(),
            Some(
                "tour A: the window left the arm's place (window 75 Hz fixed windowed visible); holding on"
            )
        );
        assert_eq!(moved.command, None);
        assert_eq!(
            tour.poll(Duration::from_secs(6), Some(window.state)),
            Default::default()
        );
        assert_eq!(tour.status(), TourStatus::Hold('A'));
        // The hold ends on time; the next arm starts.
        tour.poll(Duration::from_millis(20_100), Some(window.state));
        assert_eq!(tour.status(), TourStatus::Seek('B'));
    }

    #[test]
    fn a_frame_is_centred_and_shrunk_to_fit() {
        assert_eq!(
            centred((1_280.0, 800.0), (100.0, 50.0, 1_920.0, 1_050.0)),
            (420.0, 175.0, 1_280.0, 800.0)
        );
        assert_eq!(
            centred((1_280.0, 800.0), (-1_000.0, 0.0, 1_000.0, 600.0)),
            (-1_000.0, 0.0, 1_000.0, 600.0)
        );
    }
}
