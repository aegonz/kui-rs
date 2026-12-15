//! The motion gallery's window watch and its tour (F-690).
//!
//! - **The watch** reads the gallery window's state on the AppKit main
//!   thread every [`WATCH_EVERY`]: the display it is on, named by its
//!   refresh as the pacer reads it (kui-frame's [`ScreenRates`]: the native
//!   rate, and whether that rate varies), whether the window is full
//!   screen, whether it is part off its screen (under [`ON_SCREEN_SHARE`]
//!   of it on the screen's frame), whether any of it is visible
//!   (`NSWindow.occlusionState`), and (F-759 (5)) whether it is on the
//!   active Space (`NSWindow.isOnActiveSpace`) and the app is active
//!   (`NSApp.isActive`).
//!   The readout prints the state on each line ([`field`]), with the times
//!   it changed in that second, so a window check's arms segment
//!   themselves.
//! - **The tour** (`--tour`) moves the window itself, so a window check
//!   runs with nobody at the screen ([`plan`], [`Tour`]): on its home
//!   display, then on each other display, back home, into full screen and
//!   out, then half off an edge of home that no other screen lies beyond
//!   (when it has one), then it closes the window. It picks displays by
//!   their refresh only, never by a system id: home is the display whose
//!   rate varies (the pacer's adaptive kind), the fastest of them if
//!   several, else the fastest display; the others follow, fastest first.
//!   The tour's start and each move also activate the app and order the
//!   window front (F-759 (5)). Each arm holds [`HOLD`] from the moment the
//!   window is where the arm puts it and visible; full screen
//!   [`FULL_HOLD`], the arm after it [`AFTER_FULL_HOLD`], the part-off arm
//!   [`PART_OFF_HOLD`]. A window in the arm's place but occluded is noted
//!   `occluded at arrival` and is not there yet: [`SETTLE`] later it is
//!   brought front once more, and its hold starts when it is visible (the
//!   note alone does not void the arm; a `skipped` after it does). Before the
//!   full-screen entry the tour waits on the readout's clock until the
//!   entry's event ([`ENTRY_EVENT`] after it) lands [`ENTRY_MARGIN`] (plus
//!   [`ENTRY_PAD`] to spare) or more from [`ENTRY_AVOID`] modulo
//!   [`ENTRY_AVOID_PERIOD`] ([`entry_wait`], F-759 (6)). An arm the window does not reach in
//!   [`SEEK_TIMEOUT`] (counted from the end of that wait) is skipped. The
//!   tour prints a line at each step, on the readout's clock.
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
/// The full-screen arm's hold: long enough to see an event some 16 s after
/// the entry (F-691 c) and the floor settle after it (F-709).
pub const FULL_HOLD: Duration = Duration::from_secs(40);
/// When the full-screen event falls after the entry (F-691 c): run 2's first
/// floor change came 15.84-16.12 s after the `entering full screen` note in
/// all six runs.
pub const ENTRY_EVENT: Duration = Duration::from_secs(16);
/// The readout-clock phase the entry's event is kept away from (F-759 (6)).
/// Runs 2 and 3 entered at about 81 s, so the event fell near 97 s, 37 s
/// modulo 60, where a 60 s period of the gallery's clock would put an event
/// too: kept apart, the next run tells the two apart.
pub const ENTRY_AVOID: Duration = Duration::from_secs(37);
/// The period [`ENTRY_AVOID`] repeats with.
pub const ENTRY_AVOID_PERIOD: Duration = Duration::from_mins(1);
/// The least distance, either side, between the entry's event and
/// [`ENTRY_AVOID`] (modulo [`ENTRY_AVOID_PERIOD`]): the 2026-12-10 ruling's
/// bar (Q8).
pub const ENTRY_MARGIN: Duration = Duration::from_secs(10);
/// The spare the tour keeps beyond [`ENTRY_MARGIN`], on both sides of the
/// band (Fable's K2 finding 5): the event came 15.84-16.12 s after the
/// entry's note, and the toggle runs a main-thread turn after it, so the
/// bar holds for the measured event, not only the nominal one.
pub const ENTRY_PAD: Duration = Duration::from_millis(500);
/// The hold of the arm after full screen, windowed on the home display: long
/// enough for the pacer's floor probes to show (F-708, F-709).
pub const AFTER_FULL_HOLD: Duration = Duration::from_secs(35);
/// The part-off arm's hold: half off an edge of the home display (F-709).
pub const PART_OFF_HOLD: Duration = Duration::from_secs(15);
/// The part-off arm's label, whatever the number of arms before it.
pub const PART_OFF_LABEL: char = 'P';
/// A window with less than this share of its area on its screen's frame is
/// part off it.
pub const ON_SCREEN_SHARE: f64 = 0.9;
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
    /// Whether under [`ON_SCREEN_SHARE`] of it is on its screen's frame.
    pub part_off: bool,
    /// Whether any of it is visible (`NSWindowOcclusionState::Visible`).
    pub visible: bool,
    /// Whether it is on the active Space (`NSWindow.isOnActiveSpace`,
    /// F-759 (5)).
    pub on_active_space: bool,
    /// Whether the app is active (`NSApp.isActive`, F-759 (5)).
    pub app_active: bool,
}

/// [`WindowState::pack`]'s bits: a read state has `KNOWN`, so 0 is "not
/// read yet".
const KNOWN: u64 = 1;
const ON_SCREEN: u64 = 1 << 1;
const FULL_SCREEN: u64 = 1 << 2;
const VISIBLE: u64 = 1 << 3;
const ADAPTIVE: u64 = 1 << 4;
const PART_OFF: u64 = 1 << 5;
const ON_ACTIVE_SPACE: u64 = 1 << 6;
const APP_ACTIVE: u64 = 1 << 7;
const INDEX_SHIFT: u32 = 8;
const HZ_SHIFT: u32 = 16;
/// The bits [`Watch::changes`] counts: the state before F-759 (5) (screen,
/// mode, visibility), so the readout's `changed N` keeps its meaning; the
/// Space and app reads print beside it but are not changes of it.
const CHANGES: u64 = !(ON_ACTIVE_SPACE | APP_ACTIVE);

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
        if self.part_off {
            word |= PART_OFF;
        }
        if self.visible {
            word |= VISIBLE;
        }
        if self.on_active_space {
            word |= ON_ACTIVE_SPACE;
        }
        if self.app_active {
            word |= APP_ACTIVE;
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
            part_off: word & PART_OFF != 0,
            visible: word & VISIBLE != 0,
            on_active_space: word & ON_ACTIVE_SPACE != 0,
            app_active: word & APP_ACTIVE != 0,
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
    /// this one differs in its screen, mode or visibility (not in its Space
    /// or app reads). One writer (the main thread).
    pub fn note(&self, state: WindowState) {
        let word = state.pack();
        let before = self.state.swap(word, Ordering::AcqRel);
        if before != 0 && (before ^ word) & CHANGES != 0 {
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
/// ` | tour B hold` in a tour, then (F-759 (5), last, so the fields before
/// it keep their places) ` | space active app active`. The mode is
/// `windowed`, `full-screen` or `part-off` (windowed, part off its screen).
/// `changed` is the times the state changed since the line before (its
/// screen, mode or visibility, [`Watch::note`]). `space` is `active` when
/// the window is on the active Space, else `inactive`; `app`, `active` when
/// the app is. Before the first read the state reads `?` (and `space ? app
/// ?`); off every screen (or on one whose refresh is unknown),
/// `no display`.
pub fn field(out: &mut String, state: Option<WindowState>, changed: u64, tour: Option<TourStatus>) {
    window_text(out, state);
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
    out.push_str(" | ");
    activity_text(out, state);
}

/// `space active app active` (F-759 (5)), `?` for each before the first
/// read.
fn activity_text(out: &mut String, state: Option<WindowState>) {
    let word = |on: bool| if on { "active" } else { "inactive" };
    match state {
        Some(state) => {
            let _ = write!(
                out,
                "space {} app {}",
                word(state.on_active_space),
                word(state.app_active)
            );
        }
        None => out.push_str("space ? app ?"),
    }
}

/// ` | window 120 Hz adaptive windowed visible`: the window field up to its
/// `changed`.
fn window_text(out: &mut String, state: Option<WindowState>) {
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
            } else if state.part_off {
                " part-off"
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
}

/// An edge of a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Bottom,
}

impl fmt::Display for Edge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Bottom => "bottom",
        })
    }
}

/// How an arm puts the window on its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Windowed, centred, at its first size.
    Windowed,
    /// Full screen.
    FullScreen,
    /// Windowed at its first size, half off this edge, beyond which no
    /// other screen lies.
    PartOff(Edge),
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Windowed => "windowed",
            Self::FullScreen => "full-screen",
            Self::PartOff(_) => "part-off",
        })
    }
}

/// One arm of a tour: where the window goes, and how long it holds there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arm {
    /// `A`, `B`, ... in order; [`PART_OFF_LABEL`] for the part-off arm.
    pub label: char,
    /// The screen's place in the list the plan was made from.
    pub screen: u8,
    /// That screen's display.
    pub display: Display,
    /// How the window is put there.
    pub mode: Mode,
    /// How long it holds once there.
    pub hold: Duration,
}

/// The tour over `screens`: each screen's display, in `NSScreen.screens`'
/// order, `None` where its refresh is unknown (the tour leaves it out).
/// `free_edge` gives an edge of the screen at a place that no other screen
/// lies beyond ([`free_edge`]), if it has one.
///
/// Home is the fastest display whose rate varies, else the fastest display;
/// the others follow fastest first. The order of the list only breaks ties
/// between displays of one period. The arms: home windowed, each other
/// display windowed, home windowed again (only after another display),
/// home full screen for [`FULL_HOLD`], home windowed for
/// [`AFTER_FULL_HOLD`], then, when home has a free edge, home half off it
/// for [`PART_OFF_HOLD`]. Empty when no display's refresh is known.
pub fn plan(screens: &[Option<Display>], free_edge: impl Fn(u8) -> Option<Edge>) -> Vec<Arm> {
    let Some((home, others)) = home_and_others(screens) else {
        return Vec::new();
    };
    let mut arms = Vec::with_capacity(others.len() + 5);
    let mut push = |(screen, display): (u8, Display), mode: Mode, hold: Duration| {
        let label = match mode {
            Mode::PartOff(_) => PART_OFF_LABEL,
            Mode::Windowed | Mode::FullScreen => char::from(b'A' + arms.len() as u8),
        };
        arms.push(Arm {
            label,
            screen,
            display,
            mode,
            hold,
        });
    };
    push(home, Mode::Windowed, HOLD);
    for &other in &others {
        push(other, Mode::Windowed, HOLD);
    }
    if !others.is_empty() {
        push(home, Mode::Windowed, HOLD);
    }
    push(home, Mode::FullScreen, FULL_HOLD);
    push(home, Mode::Windowed, AFTER_FULL_HOLD);
    if let Some(edge) = free_edge(home.0) {
        push(home, Mode::PartOff(edge), PART_OFF_HOLD);
    }
    arms
}

/// A display, by its place in the screens' list.
pub type Screen = (u8, Display);

/// Home and the other displays of `screens`, each by its place in the
/// list, as [`plan`] orders them: home is the fastest display whose rate
/// varies, else the fastest display; the others follow fastest first. The
/// order of the list only breaks ties. `None` when no display's refresh is
/// known.
pub fn home_and_others(screens: &[Option<Display>]) -> Option<(Screen, Vec<Screen>)> {
    let known: Vec<Screen> = screens
        .iter()
        .enumerate()
        .filter_map(|(index, display)| Some((u8::try_from(index).ok()?, (*display)?)))
        .collect();
    let home = known
        .iter()
        .copied()
        .min_by_key(|&(index, display)| (!display.adaptive, display.period_ns, index))?;
    let mut others: Vec<Screen> = known
        .iter()
        .copied()
        .filter(|&(index, _)| index != home.0)
        .collect();
    others.sort_by_key(|&(index, display)| (display.period_ns, index));
    Some((home, others))
}

/// What plans a tour over the screens' displays, given each screen's free
/// edge ([`free_edge`]): [`standard`], or the lone tour's
/// (`crate::lone::plan`).
pub type Planner = fn(&[Option<Display>], &dyn Fn(u8) -> Option<Edge>) -> Vec<Arm>;

/// The standard tour ([`plan`]), as a [`Planner`].
pub fn standard(screens: &[Option<Display>], free_edge: &dyn Fn(u8) -> Option<Edge>) -> Vec<Arm> {
    plan(screens, free_edge)
}

/// A rectangle in AppKit's global coordinates (origin bottom left): x, y,
/// width, height.
pub type Rect = (f64, f64, f64, f64);

/// The area `a` and `b` share.
fn shared(a: Rect, b: Rect) -> f64 {
    let width = (a.0 + a.2).min(b.0 + b.2) - a.0.max(b.0);
    let height = (a.1 + a.3).min(b.1 + b.3) - a.1.max(b.1);
    width.max(0.0) * height.max(0.0)
}

/// The share of `window`'s area on `screen`; 1 for an empty window.
pub fn share_on(window: Rect, screen: Rect) -> f64 {
    let area = window.2 * window.3;
    if area <= 0.0 {
        return 1.0;
    }
    shared(window, screen) / area
}

/// A window of `size` (width, height) half off `edge` of the screen whose
/// frame is `frame` and visible frame `visible` (both AppKit's), shrunk to
/// fit the visible frame and centred along the edge within it.
pub fn part_off(size: (f64, f64), frame: Rect, visible: Rect, edge: Edge) -> Rect {
    let (x, y, w, h) = centred(size, visible);
    match edge {
        Edge::Left => (frame.0 - w / 2.0, y, w, h),
        Edge::Right => (frame.0 + frame.2 - w / 2.0, y, w, h),
        Edge::Bottom => (x, frame.1 - h / 2.0, w, h),
    }
}

/// The first of the left, right and bottom edges of `screens[home]` (each a
/// frame and a visible frame) that a window of `size` can lie half off
/// without touching another screen; `None` when every edge has a neighbour.
/// The top edge is never used: AppKit keeps a title bar below the menu bar.
pub fn free_edge(size: (f64, f64), screens: &[(Rect, Rect)], home: usize) -> Option<Edge> {
    let &(frame, visible) = screens.get(home)?;
    [Edge::Left, Edge::Right, Edge::Bottom]
        .into_iter()
        .find(|&edge| {
            let window = part_off(size, frame, visible, edge);
            screens
                .iter()
                .enumerate()
                .all(|(at, &(other, _))| at == home || shared(window, other) <= 0.0)
        })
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
            arm.mode,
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
    /// Put the window half off this edge of the screen at this place.
    PartOff(u8, Edge),
    /// Toggle into full screen, if it is not full screen.
    EnterFullScreen,
    /// Toggle out of full screen, if it is full screen.
    LeaveFullScreen,
    /// Activate the app and order the window front, with no move (F-759
    /// (5)): once at the tour's start, and for an occluded full-screen
    /// arrival.
    Front,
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

/// An arm's seek: moving the window into the arm's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seeking {
    /// When the arm began, or the last look that held the full-screen entry
    /// ([`entry_wait`]): [`SEEK_TIMEOUT`] counts from it.
    since: Duration,
    /// The last command sent, and when.
    sent: Option<(Command, Duration)>,
    /// When the window was noted `occluded at arrival` on this arm.
    occluded: Option<Duration>,
    /// Whether the occluded window was brought front again ([`refront`]).
    refronted: bool,
    /// Whether the entry's wait was noted on this arm.
    held: bool,
}

impl Seeking {
    const fn new(since: Duration) -> Self {
        Self {
            since,
            sent: None,
            occluded: None,
            refronted: false,
            held: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Moving into the arm's place.
    Seek(Seeking),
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
    /// Whether the start's [`Command::Front`] was sent.
    fronted: bool,
}

/// Whether `seen` is `arm`'s place (a part-off window on any edge).
fn reached(arm: &Arm, seen: Option<WindowState>) -> bool {
    need(arm, seen).is_none() && seen.is_some()
}

/// Whether the window has arrived at `arm`: in its place and visible
/// (F-759 (5)). A window in its place but occluded has not.
fn arrived(arm: &Arm, seen: Option<WindowState>) -> bool {
    reached(arm, seen) && seen.is_some_and(|state| state.visible)
}

/// The command that brings a window occluded in `arm`'s place to the front
/// again (F-759 (5)): the arm's move, to the frame it already has, so only
/// the move's activation and ordering front act; for the full-screen arm a
/// bare [`Command::Front`], never a toggle.
const fn refront(arm: &Arm) -> Command {
    match arm.mode {
        Mode::Windowed => Command::Move(arm.screen),
        Mode::PartOff(edge) => Command::PartOff(arm.screen, edge),
        Mode::FullScreen => Command::Front,
    }
}

/// The command that brings the window from `seen` towards `arm`'s place:
/// out of full screen first, then to the screen (centred, or half off the
/// arm's edge), then into full screen. `None` once there, or unread.
fn need(arm: &Arm, seen: Option<WindowState>) -> Option<Command> {
    let seen = seen?;
    let here = seen.screen.map(|place| place.index) == Some(arm.screen);
    if seen.full_screen {
        let there = here && arm.mode == Mode::FullScreen;
        return (!there).then_some(Command::LeaveFullScreen);
    }
    let centred_here = here && !seen.part_off;
    match arm.mode {
        Mode::Windowed if centred_here => None,
        Mode::FullScreen if centred_here => Some(Command::EnterFullScreen),
        Mode::Windowed | Mode::FullScreen => Some(Command::Move(arm.screen)),
        Mode::PartOff(_) if here && seen.part_off => None,
        Mode::PartOff(edge) => Some(Command::PartOff(arm.screen, edge)),
    }
}

impl Tour {
    /// A tour over `arms`, starting at `now` on the readout's clock.
    pub fn new(arms: Vec<Arm>, now: Duration) -> Self {
        let phase = if arms.is_empty() {
            Phase::Closing
        } else {
            Phase::Seek(Seeking::new(now))
        };
        Self {
            arms,
            at: 0,
            phase,
            fronted: false,
        }
    }

    /// Whether the window was told to close.
    pub const fn done(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    /// Where the tour is, for the readout.
    pub fn status(&self) -> TourStatus {
        let label = self.arms.get(self.at).map_or('?', |arm| arm.label);
        match self.phase {
            Phase::Seek(_) => TourStatus::Seek(label),
            Phase::Hold { .. } => TourStatus::Hold(label),
            Phase::Closing | Phase::Done => TourStatus::Done,
        }
    }

    /// The next arm, or the close after the last.
    fn advance(&mut self, now: Duration) {
        self.at += 1;
        self.phase = if self.at < self.arms.len() {
            Phase::Seek(Seeking::new(now))
        } else {
            Phase::Closing
        };
    }

    /// Look at the window as the watch last read it (`seen`) at `now`. The
    /// first look of a tour with arms brings the app and the window to the
    /// front ([`Command::Front`]), so an arm reached with no move holds in
    /// the same app state as one after a move.
    pub fn poll(&mut self, now: Duration, seen: Option<WindowState>) -> Step {
        if !self.fronted {
            self.fronted = true;
            if matches!(self.phase, Phase::Seek(_)) {
                return Step {
                    command: Some(Command::Front),
                    note: Some(format!("tour: {}", doing(Command::Front, None))),
                };
            }
        }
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
            Phase::Seek(seeking) => self.seek(now, seen, seeking),
        }
    }

    /// [`Tour::poll`] while the window moves into the arm's place: the hold
    /// starts once it is there and visible ([`arrived`]); an occluded
    /// arrival is noted once and, [`SETTLE`] later, brought front once
    /// more ([`refront`]); the full-screen entry waits for [`entry_wait`];
    /// an arm not reached in [`SEEK_TIMEOUT`] is skipped.
    fn seek(&mut self, now: Duration, seen: Option<WindowState>, mut seeking: Seeking) -> Step {
        let arm = self.arms[self.at];
        if arrived(&arm, seen) {
            self.phase = Phase::Hold {
                until: now + arm.hold,
                left: false,
            };
            return note(format!(
                "tour {}: on the {} display, {}; holding {} s",
                arm.label,
                arm.display,
                arm.mode,
                arm.hold.as_secs()
            ));
        }
        if now.saturating_sub(seeking.since) >= SEEK_TIMEOUT {
            let text = format!(
                "tour {}: not reached in {} s ({}); skipped",
                arm.label,
                SEEK_TIMEOUT.as_secs(),
                seen_text(seen)
            );
            self.advance(now);
            return note(text);
        }
        if reached(&arm, seen) {
            // In its place but occluded (F-759 (5)): not there yet.
            let Some(noted) = seeking.occluded else {
                seeking.occluded = Some(now);
                self.phase = Phase::Seek(seeking);
                let mut text = format!(
                    "tour {}: occluded at arrival ({}, ",
                    arm.label,
                    seen_text(seen)
                );
                activity_text(&mut text, seen);
                text.push_str("); the hold starts when it is visible");
                return note(text);
            };
            // Once per arm, SETTLE after the note; the timeout still counts
            // from the arm's start.
            if seeking.refronted || now.saturating_sub(noted) < SETTLE {
                return Step::default();
            }
            seeking.refronted = true;
            self.phase = Phase::Seek(seeking);
            let command = refront(&arm);
            return Step {
                command: Some(command),
                note: Some(format!(
                    "tour {}: still occluded; {} again",
                    arm.label,
                    doing(command, Some(&arm))
                )),
            };
        }
        let Some(command) = need(&arm, seen) else {
            return Step::default();
        };
        // F-759 (6): the entry waits on the readout's clock, until it is
        // sent; the seek's timeout counts from the end of the wait.
        let entry_sent = matches!(seeking.sent, Some((Command::EnterFullScreen, _)));
        if command == Command::EnterFullScreen && !entry_sent {
            let wait = entry_wait(now);
            if !wait.is_zero() {
                let first = !seeking.held;
                seeking.held = true;
                seeking.since = now;
                self.phase = Phase::Seek(seeking);
                return Step {
                    command: None,
                    note: first.then(|| {
                        format!(
                            "tour {}: holding the entry {:.1} s on the readout's clock, so \
                             entry + {} s lands {} s or more from {} s mod {}, with {:.1} s \
                             to spare",
                            arm.label,
                            wait.as_secs_f64(),
                            ENTRY_EVENT.as_secs(),
                            ENTRY_MARGIN.as_secs(),
                            ENTRY_AVOID.as_secs(),
                            ENTRY_AVOID_PERIOD.as_secs(),
                            ENTRY_PAD.as_secs_f64()
                        )
                    }),
                };
            }
        }
        let send = seeking.sent.is_none_or(|(last, at)| {
            now.saturating_sub(at) >= SETTLE
                && (last != command || matches!(command, Command::Move(_) | Command::PartOff(..)))
        });
        if !send {
            return Step::default();
        }
        seeking.sent = Some((command, now));
        self.phase = Phase::Seek(seeking);
        Step {
            command: Some(command),
            note: Some(format!(
                "tour {}: {}",
                arm.label,
                doing(command, Some(&arm))
            )),
        }
    }
}

/// What `command` does, for a tour line; `arm` names the display a move
/// goes to.
fn doing(command: Command, arm: Option<&Arm>) -> String {
    let display = arm.map_or_else(String::new, |arm| arm.display.to_string());
    match command {
        Command::Move(_) => format!("moving the window to the {display} display"),
        Command::PartOff(_, edge) => {
            format!("putting the window half off the {edge} edge of the {display} display")
        }
        Command::EnterFullScreen => "entering full screen".to_owned(),
        Command::LeaveFullScreen => "leaving full screen".to_owned(),
        Command::Front => "bringing the app and the window to the front".to_owned(),
        Command::Close => "closing".to_owned(),
    }
}

/// A step that only prints `text`.
fn note(text: String) -> Step {
    Step {
        command: None,
        note: Some(text),
    }
}

/// `seen` for a tour line: `window 75 Hz fixed windowed visible`.
fn seen_text(seen: Option<WindowState>) -> String {
    let mut out = String::new();
    window_text(&mut out, seen);
    out.trim_start_matches(" | ").to_owned()
}

/// How long the tour waits at `now` (the readout's clock) before the
/// full-screen entry, so the entry's event, [`ENTRY_EVENT`] after it, lands
/// [`ENTRY_MARGIN`] plus [`ENTRY_PAD`] or more from [`ENTRY_AVOID`] modulo
/// [`ENTRY_AVOID_PERIOD`] (F-759 (6)): 0 when it already does, else the
/// time to the first instant it does (at most twice that distance).
pub fn entry_wait(now: Duration) -> Duration {
    let period = ENTRY_AVOID_PERIOD.as_nanos();
    let event = (now + ENTRY_EVENT).as_nanos() % period;
    let avoid = ENTRY_AVOID.as_nanos() % period;
    let margin = (ENTRY_MARGIN + ENTRY_PAD).as_nanos();
    let apart = event.abs_diff(avoid);
    if apart.min(period - apart) >= margin {
        return Duration::ZERO;
    }
    // Inside the band: wait until the event is the margin past `avoid`.
    let wait = (avoid + margin + period - event) % period;
    Duration::from_nanos(u64::try_from(wait).unwrap_or(u64::MAX))
}

/// A frame of `size` (width, height) centred in `area` (x, y, width,
/// height, AppKit's bottom-left global coordinates), shrunk to fit it.
pub fn centred(size: (f64, f64), area: Rect) -> Rect {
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
    _planner: Planner,
    _arms_tx: Option<std::sync::mpsc::Sender<Vec<Arm>>>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the tour moves an AppKit window",
    ))
}

/// The main-thread side: reading the window and the screens, and the tour's
/// commands. The window is found by its title, on the main queue.
///
/// Not covered by a headless test: this glue needs a real window. Finding
/// the window, the screen match, the occlusion, Space (`isOnActiveSpace`)
/// and app (`NSApp.isActive`) reads, the moves and `Command::Front` with
/// their activation and ordering front (F-759 (5)), the toggles and the
/// close are proven only by a window run's first `tour` and watch lines.
/// Everything they feed (the state's word, the field, [`Tour::poll`]) is
/// tested headless.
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
        Arm, Command, Display, ON_SCREEN_SHARE, Place, Planner, Rect, SEEK_TIMEOUT, TOUR_EVERY,
        Tour, WATCH_EVERY, Watch, WindowState, centred, describe, free_edge, part_off, share_on,
    };

    /// `rect` as a [`Rect`].
    const fn rect(rect: NSRect) -> Rect {
        (
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        )
    }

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
        let full_screen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        let part_off = !full_screen
            && window.screen().is_some_and(|screen| {
                share_on(rect(window.frame()), rect(screen.frame())) < ON_SCREEN_SHARE
            });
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
            full_screen,
            part_off,
            visible: window
                .occlusionState()
                .contains(NSWindowOcclusionState::Visible),
            on_active_space: window.isOnActiveSpace(),
            app_active: NSApplication::sharedApplication(mtm).isActive(),
        }
    }

    /// Bring the app and `window` to the front after a move (F-759 (5)):
    /// ask AppKit to activate the app (macOS 14's activation is a request
    /// it may decline), then order the window to the front of its level
    /// even if the app stays inactive, so a moved window does not land
    /// behind another app's. Not covered headless.
    fn front(window: &NSWindow, mtm: MainThreadMarker) {
        NSApplication::sharedApplication(mtm).activate();
        window.orderFrontRegardless();
    }

    /// Carry out `command` on the main thread. A move centres a window of
    /// `size` (the window's first, so every arm shows the same window) on
    /// its screen, or puts it half off the screen's edge, then brings the
    /// app and the window to the front ([`front`]), as `Front` alone does;
    /// a toggle is sent only when the window is not already where it leads.
    fn act(title: &'static str, command: Command, size: (f64, f64)) {
        on_main(title, move |window, mtm| {
            let full = window.styleMask().contains(NSWindowStyleMask::FullScreen);
            let put = |index: u8, place: &dyn Fn(&NSScreen) -> Rect| {
                let Some(screen) = NSScreen::screens(mtm).iter().nth(usize::from(index)) else {
                    return;
                };
                let (x, y, width, height) = place(&screen);
                window.setFrame_display(
                    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)),
                    true,
                );
                front(window, mtm);
            };
            match command {
                Command::Move(index) => {
                    put(index, &|screen| centred(size, rect(screen.visibleFrame())));
                }
                Command::PartOff(index, edge) => put(index, &|screen| {
                    part_off(
                        size,
                        rect(screen.frame()),
                        rect(screen.visibleFrame()),
                        edge,
                    )
                }),
                Command::EnterFullScreen if !full => window.toggleFullScreen(None),
                Command::LeaveFullScreen if full => window.toggleFullScreen(None),
                Command::EnterFullScreen | Command::LeaveFullScreen => {}
                Command::Front => front(window, mtm),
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
    /// tour over the screens with `planner` (its arms sent on `arms_tx`
    /// first, when given) and runs it, printing its lines on the readout's
    /// clock (`opened` is its 0), until it closes the window or `stop`.
    pub fn spawn_tour(
        title: &'static str,
        watch: Arc<Watch>,
        stop: Arc<AtomicBool>,
        opened: Instant,
        planner: Planner,
        arms_tx: Option<mpsc::Sender<Vec<Arm>>>,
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
                    let listed = NSScreen::screens(mtm);
                    let screens = listed
                        .iter()
                        .map(|screen| display_of(&screen))
                        .collect::<Vec<_>>();
                    let frames = listed
                        .iter()
                        .map(|screen| (rect(screen.frame()), rect(screen.visibleFrame())))
                        .collect::<Vec<_>>();
                    let size = window.frame().size;
                    let _ = screens_tx.send((screens, frames, (size.width, size.height)));
                });
                // Polled, so a window that closes meanwhile ends the thread
                // within a tick.
                let asked = Instant::now();
                let (screens, frames, size) = loop {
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
                let arms = planner(&screens, &|home| {
                    free_edge(size, &frames, usize::from(home))
                });
                say(&describe(&arms));
                if let Some(arms_tx) = &arms_tx {
                    let _ = arms_tx.send(arms.clone());
                }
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
        AFTER_FULL_HOLD, Arm, Command, Display, ENTRY_AVOID, ENTRY_AVOID_PERIOD, ENTRY_EVENT,
        ENTRY_MARGIN, ENTRY_PAD, Edge, FULL_HOLD, HOLD, Mode, PART_OFF_HOLD, Place, Rect,
        SEEK_TIMEOUT, SETTLE, Step, TOUR_EVERY, Tour, TourStatus, Watch, WindowState, centred,
        describe, entry_wait, field, free_edge, part_off, plan, share_on,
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
            .map(|arm| {
                (
                    arm.display.hz,
                    arm.mode == Mode::FullScreen,
                    arm.hold.as_secs(),
                )
            })
            .collect()
    }

    /// No screen has a free edge.
    const fn walled(_: u8) -> Option<Edge> {
        None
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
    /// adaptive panel, then 165 Hz, then 75 Hz, home, home full screen for
    /// 40 s, home again for 35 s.
    #[test]
    fn the_tour_goes_home_then_fastest_first_then_home_into_full_screen_and_out() {
        let want = vec![
            (120, false, 20),
            (165, false, 20),
            (75, false, 20),
            (120, false, 20),
            (120, true, 40),
            (120, false, 35),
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
            let arms = plan(&screens, walled);
            assert_eq!(shape(&arms), want, "listed as {order:?}");
            let labels: String = arms.iter().map(|arm| arm.label).collect();
            assert_eq!(labels, "ABCDEF");
            // Each arm's screen is the listed screen with its display.
            for arm in &arms {
                assert_eq!(screens[usize::from(arm.screen)], Some(arm.display));
            }
        }
        assert_eq!(
            describe(&plan(&rig([2, 1, 0]), walled)),
            "tour plan: A 120 Hz adaptive windowed 20 s, B 165 Hz fixed windowed 20 s, \
             C 75 Hz fixed windowed 20 s, D 120 Hz adaptive windowed 20 s, \
             E 120 Hz adaptive full-screen 40 s, F 120 Hz adaptive windowed 35 s, then close"
        );
    }

    /// F-709: when home has a free edge, a last arm `P` puts the window half
    /// off it; the edge is asked of home's place only.
    #[test]
    fn a_free_edge_of_home_adds_the_part_off_arm_last() {
        let screens = rig([1, 2, 0]); // 165 Hz, 75 Hz, the panel
        let asked = std::cell::Cell::new(None);
        let arms = plan(&screens, |home| {
            asked.set(Some(home));
            Some(Edge::Bottom)
        });
        assert_eq!(asked.get(), Some(2), "home is the panel, listed third");
        let labels: String = arms.iter().map(|arm| arm.label).collect();
        assert_eq!(labels, "ABCDEFP");
        let last = arms[6];
        assert_eq!(
            (last.screen, last.mode, last.hold),
            (2, Mode::PartOff(Edge::Bottom), PART_OFF_HOLD)
        );
        assert_eq!(
            describe(&arms),
            "tour plan: A 120 Hz adaptive windowed 20 s, B 165 Hz fixed windowed 20 s, \
             C 75 Hz fixed windowed 20 s, D 120 Hz adaptive windowed 20 s, \
             E 120 Hz adaptive full-screen 40 s, F 120 Hz adaptive windowed 35 s, \
             P 120 Hz adaptive part-off 15 s, then close"
        );
        // One display: A, B full screen, C, then P.
        let arms = plan(&[display(promotion())], |_| Some(Edge::Left));
        let labels: String = arms.iter().map(|arm| arm.label).collect();
        assert_eq!(labels, "ABCP");
    }

    /// A screen's frame and visible frame (a menu bar on top).
    fn screen(x: f64, y: f64, width: f64, height: f64) -> (Rect, Rect) {
        ((x, y, width, height), (x, y, width, height - 25.0))
    }

    /// F-709: the window lies half off the edge, centred along it; an edge
    /// is free when that window touches no other screen, even one beside
    /// the edge but past the window's span.
    #[test]
    fn a_free_edge_is_one_the_half_off_window_touches_no_other_screen_past() {
        let size = (1_000.0, 600.0);
        let (frame, visible) = screen(0.0, 0.0, 1_600.0, 1_000.0);
        assert_eq!(
            part_off(size, frame, visible, Edge::Left),
            (-500.0, 187.5, 1_000.0, 600.0)
        );
        assert_eq!(
            part_off(size, frame, visible, Edge::Right),
            (1_100.0, 187.5, 1_000.0, 600.0)
        );
        assert_eq!(
            part_off(size, frame, visible, Edge::Bottom),
            (300.0, -300.0, 1_000.0, 600.0)
        );
        // Shrunk to the visible frame first.
        assert_eq!(
            part_off((2_000.0, 600.0), frame, visible, Edge::Bottom),
            (0.0, -300.0, 1_600.0, 600.0)
        );
        let home = screen(0.0, 0.0, 1_600.0, 1_000.0);
        // Alone: the left edge.
        assert_eq!(free_edge(size, &[home], 0), Some(Edge::Left));
        // A screen to the left: the right edge.
        let left = screen(-1_920.0, 0.0, 1_920.0, 1_080.0);
        assert_eq!(free_edge(size, &[left, home], 1), Some(Edge::Right));
        // Screens left and right: the bottom.
        let right = screen(1_600.0, -200.0, 2_560.0, 1_440.0);
        assert_eq!(free_edge(size, &[home, left, right], 0), Some(Edge::Bottom));
        // And one below: none.
        let below = screen(0.0, -1_080.0, 1_920.0, 1_080.0);
        assert_eq!(free_edge(size, &[home, left, right, below], 0), None);
        // A screen to the left but above the window's span leaves the left
        // edge free; one that only meets the edge's line does too.
        let high = screen(-1_920.0, 800.0, 1_920.0, 1_080.0);
        let touching = screen(-1_920.0, -1_080.0, 1_920.0, 1_267.5);
        assert_eq!(
            free_edge(size, &[high, touching, home], 2),
            Some(Edge::Left)
        );
        assert_eq!(free_edge(size, &[home], 3), None, "no such screen");
    }

    /// F-709: a window is part off its screen under 90 % on it.
    #[test]
    fn a_window_under_nine_tenths_on_its_screen_is_part_off() {
        let screen = (0.0, 0.0, 1_600.0, 1_000.0);
        assert_eq!(share_on((300.0, 200.0, 1_000.0, 600.0), screen), 1.0);
        assert_eq!(share_on((-500.0, 200.0, 1_000.0, 600.0), screen), 0.5);
        assert!(share_on((-99.0, 0.0, 1_000.0, 600.0), screen) > super::ON_SCREEN_SHARE);
        assert!(share_on((-101.0, 0.0, 1_000.0, 600.0), screen) < super::ON_SCREEN_SHARE);
        assert_eq!(share_on((5_000.0, 0.0, 10.0, 10.0), screen), 0.0);
        assert_eq!(share_on((0.0, 0.0, 0.0, 0.0), screen), 1.0);
    }

    #[test]
    fn home_is_the_fastest_adaptive_display_else_the_fastest() {
        // Two adaptive displays: the faster is home.
        let slow_adaptive = display(ScreenRates {
            maximum_frames_per_second: 60,
            minimum_refresh_interval_s: 1.0 / 60.0,
            maximum_refresh_interval_s: 1.0 / 48.0,
        });
        let arms = plan(
            &[slow_adaptive, display(fixed(144.0)), display(promotion())],
            walled,
        );
        assert_eq!(arms[0].display.hz, 120);
        assert_eq!(
            shape(&arms)[1..3],
            [(144, false, 20), (60, false, 20)],
            "the others fastest first, adaptive or not"
        );
        // No adaptive display: the fastest is home.
        let arms = plan(&[display(fixed(60.0)), display(fixed(144.0))], walled);
        assert_eq!(
            shape(&arms),
            [
                (144, false, 20),
                (60, false, 20),
                (144, false, 20),
                (144, true, 40),
                (144, false, 35)
            ]
        );
        // Two displays of one period: the one listed first is home.
        let arms = plan(&[display(fixed(60.0)), display(fixed(60.0))], walled);
        assert_eq!((arms[0].screen, arms[1].screen), (0, 1));
    }

    #[test]
    fn one_display_tours_full_screen_only_and_unknown_displays_are_left_out() {
        let arms = plan(&[None, display(promotion()), None], walled);
        assert_eq!(
            shape(&arms),
            [(120, false, 20), (120, true, 40), (120, false, 35)]
        );
        assert!(arms.iter().all(|arm| arm.screen == 1));
        assert!(plan(&[None, None], |_| Some(Edge::Left)).is_empty());
        assert!(plan(&[], |_| Some(Edge::Left)).is_empty());
        assert_eq!(
            describe(&[]),
            "tour plan: no display with a known refresh; closing"
        );
    }

    /// Every state round-trips through its word, the Space and app bits
    /// (F-759 (5)) each on its own; 0 is unread.
    #[test]
    fn the_window_state_packs_into_one_word_and_0_is_unread() {
        let screens = [
            Some(Place {
                index: 2,
                hz: 165,
                adaptive: false,
            }),
            Some(Place {
                index: 0,
                hz: 120,
                adaptive: true,
            }),
            None,
        ];
        let mut words = std::collections::HashSet::new();
        for screen in screens {
            for bits in 0..32_u8 {
                let state = WindowState {
                    screen,
                    full_screen: bits & 1 != 0,
                    part_off: bits & 2 != 0,
                    visible: bits & 4 != 0,
                    on_active_space: bits & 8 != 0,
                    app_active: bits & 16 != 0,
                };
                assert_ne!(state.pack(), 0);
                assert_eq!(WindowState::unpack(state.pack()), Some(state), "{state:?}");
                assert!(
                    words.insert(state.pack()),
                    "two states share a word: {state:?}"
                );
            }
        }
        assert_eq!(WindowState::unpack(0), None);
    }

    /// The window on the panel, centred, visible, on the active Space, the
    /// app active.
    const HOME: WindowState = WindowState {
        screen: Some(Place {
            index: 0,
            hz: 120,
            adaptive: true,
        }),
        full_screen: false,
        part_off: false,
        visible: true,
        on_active_space: true,
        app_active: true,
    };

    /// `changed` counts the screen, mode and visibility, as before F-759:
    /// a Space or app change alone is no change.
    #[test]
    fn the_watch_counts_changes_after_the_first_read() {
        let watch = Watch::default();
        assert_eq!(
            (watch.state(), watch.changes(), watch.tour()),
            (None, 0, None)
        );
        let home = HOME;
        watch.note(home);
        watch.note(home);
        assert_eq!((watch.state(), watch.changes()), (Some(home), 0));
        watch.note(WindowState {
            visible: false,
            ..home
        });
        watch.note(home);
        assert_eq!(watch.changes(), 2);
        let elsewhere = WindowState {
            on_active_space: false,
            app_active: false,
            ..home
        };
        watch.note(elsewhere);
        assert_eq!(
            (watch.state(), watch.changes()),
            (Some(elsewhere), 2),
            "kept and printed, not counted"
        );
        watch.note(WindowState {
            app_active: true,
            ..elsewhere
        });
        watch.note(home);
        assert_eq!(watch.changes(), 2);
        watch.note(WindowState {
            full_screen: true,
            app_active: false,
            ..home
        });
        assert_eq!(watch.changes(), 3, "a change of mode counts with it");
        watch.set_tour(TourStatus::Hold('C'));
        assert_eq!(watch.tour(), Some(TourStatus::Hold('C')));
        watch.set_tour(TourStatus::Done);
        assert_eq!(watch.tour(), Some(TourStatus::Done));
    }

    /// The old fields keep their text and order; the Space and app reads
    /// (F-759 (5)) come last, after the tour.
    #[test]
    fn the_window_field_names_display_full_screen_occlusion_and_the_tour() {
        let state = WindowState {
            screen: Some(Place {
                index: 1,
                hz: 165,
                adaptive: false,
            }),
            ..HOME
        };
        let text = |state, changed, tour| {
            let mut out = String::new();
            field(&mut out, state, changed, tour);
            out
        };
        assert_eq!(
            text(Some(state), 0, None),
            " | window 165 Hz fixed windowed visible changed 0 | space active app active"
        );
        assert_eq!(
            text(
                Some(WindowState {
                    full_screen: true,
                    visible: false,
                    on_active_space: false,
                    ..HOME
                }),
                2,
                Some(TourStatus::Hold('E'))
            ),
            " | window 120 Hz adaptive full-screen occluded changed 2 | tour E hold \
             | space inactive app active"
        );
        assert_eq!(
            text(
                Some(WindowState {
                    screen: None,
                    app_active: false,
                    ..state
                }),
                1,
                Some(TourStatus::Seek('B'))
            ),
            " | window no display windowed visible changed 1 | tour B seek \
             | space active app inactive"
        );
        assert_eq!(
            text(None, 0, Some(TourStatus::Done)),
            " | window ? changed 0 | tour done | space ? app ?"
        );
        assert_eq!(
            text(
                Some(WindowState {
                    part_off: true,
                    on_active_space: false,
                    app_active: false,
                    ..state
                }),
                0,
                Some(TourStatus::Hold('P'))
            ),
            " | window 165 Hz fixed part-off visible changed 0 | tour P hold \
             | space inactive app inactive"
        );
    }

    /// F-709: the part-off arm is reached only part off its screen, and a
    /// windowed arm only centred: a part-off window is moved back, a
    /// centred one put half off.
    #[test]
    fn a_part_off_arm_is_reached_only_part_off_and_a_windowed_one_only_centred() {
        let screens = rig([0, 1, 2]);
        let panel = plan(&screens, |_| Some(Edge::Left))[0];
        let part = Arm {
            label: 'P',
            mode: Mode::PartOff(Edge::Left),
            ..panel
        };
        let mut window = FakeWindow::new(screens, 0);
        let centred_on_panel = Some(window.state);
        window.state.part_off = true;
        let half_off = Some(window.state);
        assert!(super::reached(&panel, centred_on_panel) && !super::reached(&panel, half_off));
        assert!(super::reached(&part, half_off) && !super::reached(&part, centred_on_panel));
        assert_eq!(super::need(&panel, half_off), Some(Command::Move(0)));
        assert_eq!(
            super::need(&part, centred_on_panel),
            Some(Command::PartOff(0, Edge::Left))
        );
        let full = Arm {
            mode: Mode::FullScreen,
            ..panel
        };
        assert_eq!(super::need(&full, half_off), Some(Command::Move(0)));
        window.state.part_off = false;
        window.state.full_screen = true;
        assert_eq!(
            super::need(&part, Some(window.state)),
            Some(Command::LeaveFullScreen)
        );
        assert_eq!(super::need(&part, None), None);
        assert!(!super::reached(&part, None));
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
        /// How long a move takes to land.
        move_takes: Duration,
        closed: bool,
        log: Vec<(Duration, Command)>,
    }

    impl FakeWindow {
        fn new(screens: Vec<Option<Display>>, on: u8) -> Self {
            let mut window = Self {
                screens,
                state: WindowState {
                    screen: None,
                    ..HOME
                },
                pending: None,
                full_screen_works: true,
                move_takes: Duration::from_millis(300),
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
            self.state.part_off = false;
        }

        fn send(&mut self, now: Duration, command: Command) {
            self.log.push((now, command));
            let lands = match command {
                Command::Move(_) | Command::PartOff(..) => self.move_takes,
                Command::EnterFullScreen | Command::LeaveFullScreen => Duration::from_secs(1),
                Command::Front | Command::Close => Duration::ZERO,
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
                Command::PartOff(index, _) if !self.state.full_screen => {
                    self.put(index);
                    self.state.part_off = true;
                }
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
        let arms = plan(&screens, |_| Some(Edge::Right));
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
                Command::Front,
                Command::Move(1),
                Command::Move(2),
                Command::Move(0),
                Command::Move(1),
                Command::EnterFullScreen,
                Command::LeaveFullScreen,
                Command::PartOff(1, Edge::Right),
                Command::Close,
            ],
            "{notes:#?}"
        );
        // Each arm holds its full time from the moment it was reached.
        for (arm, next, hold) in [
            ("tour A: on", "tour B: moving", HOLD),
            ("tour B: on", "tour C: moving", HOLD),
            ("tour C: on", "tour D: moving", HOLD),
            ("tour D: on", "tour E: ", HOLD),
            ("tour E: on", "tour F: leaving", FULL_HOLD),
            ("tour F: on", "tour P: putting", AFTER_FULL_HOLD),
            ("tour P: on", "tour: done", PART_OFF_HOLD),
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
        assert_eq!(
            notes
                .iter()
                .find(|(_, note)| note.starts_with("tour P: "))
                .map(|(_, note)| note.as_str()),
            Some(
                "tour P: putting the window half off the right edge of the 120 Hz adaptive display"
            )
        );
        assert!(
            notes.iter().any(|(_, note)| note
                == "tour P: on the 120 Hz adaptive display, part-off; holding 15 s")
        );
        // F-759 (6): D's hold ends at 82.0 s; at E's first look, 82.1 s,
        // entry + 16 s would be 38.1 s mod 60. The entry waits 9.4 s, to
        // 47.5 s mod 60: 10 s past 37 s, with 0.5 s to spare.
        assert_eq!(
            notes
                .iter()
                .find(|(_, note)| note.starts_with("tour E: "))
                .map(|(at, note)| (at.as_millis(), note.as_str())),
            Some((
                82_100,
                "tour E: holding the entry 9.4 s on the readout's clock, so entry + 16 s \
                 lands 10 s or more from 37 s mod 60, with 0.5 s to spare"
            ))
        );
        let entering = at(&notes, "tour E: entering");
        let waited = entering - at(&notes, "tour E: ");
        assert_eq!(entering, Duration::from_millis(91_500), "{notes:#?}");
        assert_eq!(
            apart_from_avoid(entering + ENTRY_EVENT),
            ENTRY_MARGIN + ENTRY_PAD
        );
        // About three minutes in all, past the entry's wait: four 20 s holds,
        // 40 s, 35 s, 15 s, the moves.
        let total = at(&notes, "tour: done") - start - waited;
        assert!(
            total > Duration::from_secs(170) && total < Duration::from_mins(3),
            "{total:?}"
        );
    }

    /// A toggle that never takes is sent once, and the arm is skipped after
    /// [`SEEK_TIMEOUT`]; the tour goes on. A move that does not land is sent
    /// again after [`SETTLE`].
    #[test]
    fn an_arm_not_reached_is_skipped_and_a_toggle_is_never_sent_twice() {
        let screens = rig([0, 1, 2]);
        let arms = plan(&screens, walled);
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
        let mut tour = Tour::new(plan(&screens, walled), Duration::ZERO);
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
    /// on. An unread window gets no command (after the start's front).
    #[test]
    fn a_window_that_leaves_its_place_is_noted_and_an_unread_one_gets_no_command() {
        let screens = rig([0, 1, 2]);
        let mut tour = Tour::new(plan(&screens, walled), Duration::ZERO);
        assert_eq!(
            tour.poll(Duration::ZERO, None).command,
            Some(Command::Front)
        );
        assert_eq!(
            tour.poll(Duration::from_millis(50), None),
            Default::default()
        );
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

    /// F-759 (5): a window in the arm's place but occluded has not arrived.
    /// The tour notes it once and sends nothing (the window is in its
    /// place) until, SETTLE after the note, it sends the arm's move once
    /// more (the same frame: its activation and ordering front act). The
    /// hold starts when the window is visible, for its full time from then.
    /// An occlusion during a hold is the watch's to print, not a tour note.
    #[test]
    fn an_arrival_not_visible_is_noted_and_the_hold_starts_when_visible() {
        let screens = rig([0, 1, 2]);
        let mut tour = Tour::new(plan(&screens, walled), Duration::ZERO);
        let hidden = WindowState {
            visible: false,
            on_active_space: false,
            ..HOME
        };
        assert_eq!(
            tour.poll(Duration::ZERO, Some(hidden)).command,
            Some(Command::Front)
        );
        let ms = Duration::from_millis;
        let step = tour.poll(ms(100), Some(hidden));
        assert_eq!(step.command, None);
        assert_eq!(
            step.note.as_deref(),
            Some(
                "tour A: occluded at arrival (window 120 Hz adaptive windowed occluded, \
                 space inactive app active); the hold starts when it is visible"
            )
        );
        assert_eq!(tour.status(), TourStatus::Seek('A'));
        let mut sent = Vec::new();
        let mut now = ms(200);
        while now < Duration::from_secs(3) {
            let step = tour.poll(now, Some(hidden));
            if step != Step::default() {
                sent.push((now, step));
            }
            assert_eq!(tour.status(), TourStatus::Seek('A'));
            now += TOUR_EVERY;
        }
        assert_eq!(
            sent,
            [(
                ms(100) + SETTLE,
                Step {
                    command: Some(Command::Move(0)),
                    note: Some(
                        "tour A: still occluded; moving the window to the 120 Hz adaptive \
                         display again"
                            .to_owned()
                    ),
                }
            )],
            "one move, SETTLE after the note"
        );
        let step = tour.poll(Duration::from_secs(3), Some(HOME));
        assert_eq!(
            step.note.as_deref(),
            Some("tour A: on the 120 Hz adaptive display, windowed; holding 20 s")
        );
        assert_eq!(tour.status(), TourStatus::Hold('A'));
        assert_eq!(
            tour.poll(Duration::from_secs(10), Some(hidden)),
            Step::default()
        );
        tour.poll(ms(22_900), Some(HOME));
        assert_eq!(tour.status(), TourStatus::Hold('A'), "20 s from visible");
        tour.poll(Duration::from_secs(23), Some(HOME));
        assert_eq!(tour.status(), TourStatus::Seek('B'));

        // A window that stays occluded in its place is moved once more, then
        // skipped at the seek's timeout (from the arm's start), like one
        // that never got there.
        let mut tour = Tour::new(plan(&screens, walled), Duration::ZERO);
        tour.poll(Duration::ZERO, Some(hidden));
        assert!(tour.poll(ms(100), Some(hidden)).note.is_some());
        let mut commands = Vec::new();
        let mut now = ms(200);
        while now < SEEK_TIMEOUT {
            if let Some(command) = tour.poll(now, Some(hidden)).command {
                commands.push(command);
            }
            now += TOUR_EVERY;
        }
        assert_eq!(commands, [Command::Move(0)]);
        let step = tour.poll(SEEK_TIMEOUT, Some(hidden));
        assert_eq!(
            step.note.as_deref(),
            Some("tour A: not reached in 10 s (window 120 Hz adaptive windowed occluded); skipped")
        );
        assert_eq!(tour.status(), TourStatus::Seek('B'));
    }

    /// F-759 (5), Fable's K2 finding 3: the tour's first look brings the app
    /// and the window to the front, once, before any arm; an arm reached
    /// with no move (A, when the window opens on home) then holds in the
    /// same app state as one after a move. A tour with no arm sends none.
    #[test]
    fn the_tour_brings_the_app_and_window_front_once_at_its_start() {
        let screens = rig([0, 1, 2]);
        let mut window = FakeWindow::new(screens.clone(), 0);
        let mut tour = Tour::new(plan(&screens, walled), Duration::ZERO);
        let first = tour.poll(Duration::ZERO, Some(window.state));
        assert_eq!(
            first,
            Step {
                command: Some(Command::Front),
                note: Some("tour: bringing the app and the window to the front".to_owned()),
            }
        );
        assert_eq!(tour.status(), TourStatus::Seek('A'));
        let notes = drive(&mut tour, &mut window, TOUR_EVERY);
        assert!(window.closed, "{notes:#?}");
        assert!(
            window
                .log
                .iter()
                .all(|&(_, command)| command != Command::Front),
            "no other front: {:?}",
            window.log
        );
        assert_eq!(at(&notes, "tour A: on"), TOUR_EVERY, "A needs no move");
        let mut none = Tour::new(Vec::new(), Duration::ZERO);
        assert_eq!(
            none.poll(Duration::ZERO, None).command,
            Some(Command::Close)
        );
    }

    /// F-759 (5), Fable's K2 finding 4: an occluded full-screen arrival is
    /// brought front with a bare `Front`, never a toggle; a part-off arm
    /// gets its part-off move again.
    #[test]
    fn an_occluded_full_screen_arrival_is_fronted_and_never_toggled() {
        let screens = rig([0, 1, 2]);
        let arms = plan(&screens, |_| Some(Edge::Left));
        let full = *arms
            .iter()
            .find(|arm| arm.mode == Mode::FullScreen)
            .expect("a full-screen arm");
        let part = *arms
            .iter()
            .find(|arm| matches!(arm.mode, Mode::PartOff(_)))
            .expect("a part-off arm");
        assert_eq!(super::refront(&full), Command::Front);
        assert_eq!(super::refront(&part), Command::PartOff(0, Edge::Left));
        assert_eq!(super::refront(&arms[1]), Command::Move(1));
        let hidden = WindowState {
            full_screen: true,
            visible: false,
            ..HOME
        };
        let mut tour = Tour::new(vec![full], Duration::ZERO);
        let mut sent = Vec::new();
        let mut now = Duration::ZERO;
        while tour.status() == TourStatus::Seek('E') {
            let step = tour.poll(now, Some(hidden));
            if let Some(command) = step.command {
                sent.push((now, command, step.note));
            }
            now += TOUR_EVERY;
        }
        assert_eq!(
            sent,
            [
                (
                    Duration::ZERO,
                    Command::Front,
                    Some("tour: bringing the app and the window to the front".to_owned())
                ),
                (
                    TOUR_EVERY + SETTLE,
                    Command::Front,
                    Some(
                        "tour E: still occluded; bringing the app and the window to the front \
                         again"
                            .to_owned()
                    )
                ),
            ]
        );
    }

    /// F-759 (5), Fable's K2 re-read: the full-screen arm's re-front is no
    /// command of the seek's own, so a window that reads windowed for a while
    /// after it (a flap while the toggle's animation runs) gets no second
    /// toggle. The toggle is sent once; the arm holds when it is visible.
    #[test]
    fn a_refront_never_lets_a_second_toggle_out() {
        let screens = rig([0, 1, 2]);
        let arms = plan(&screens, |_| Some(Edge::Left));
        let full = *arms
            .iter()
            .find(|arm| arm.mode == Mode::FullScreen)
            .expect("a full-screen arm");
        let hidden = WindowState {
            full_screen: true,
            visible: false,
            ..HOME
        };
        let shown = WindowState {
            full_screen: true,
            ..HOME
        };
        let mut tour = Tour::new(vec![full], Duration::ZERO);
        let mut sent = Vec::new();
        let mut now = Duration::ZERO;
        let mut toggled = None;
        let mut refronted = None;
        while tour.status() == TourStatus::Seek('E') && now < SEEK_TIMEOUT {
            // Windowed until the toggle; full screen, hidden, until the
            // re-front; windowed again for SETTLE and two looks; then shown.
            let seen = match (toggled, refronted) {
                (None, _) => HOME,
                (Some(_), None) => hidden,
                (Some(_), Some(at)) if now < at + SETTLE + 2 * TOUR_EVERY => HOME,
                (Some(_), Some(_)) => shown,
            };
            let step = tour.poll(now, Some(seen));
            match step.command {
                Some(Command::EnterFullScreen) => toggled = toggled.or(Some(now)),
                Some(Command::Front) if toggled.is_some() => refronted = Some(now),
                _ => {}
            }
            if let Some(command) = step.command {
                sent.push(command);
            }
            now += TOUR_EVERY;
        }
        assert!(
            refronted.is_some(),
            "the positive control: a re-front {sent:?}"
        );
        assert_eq!(tour.status(), TourStatus::Hold('E'), "{sent:?}");
        assert_eq!(
            sent,
            [Command::Front, Command::EnterFullScreen, Command::Front],
            "one toggle"
        );
    }

    /// F-759 (5) through a whole tour: the window lands occluded on the
    /// 165 Hz display for 3 s; B's hold runs its full time from visible.
    #[test]
    fn a_tour_holds_an_occluded_arrival_from_when_it_is_visible() {
        let screens = rig([0, 1, 2]);
        let mut window = FakeWindow::new(screens.clone(), 0);
        let mut tour = Tour::new(plan(&screens, walled), Duration::ZERO);
        let mut notes = Vec::new();
        let mut now = Duration::ZERO;
        let mut hidden_until = None;
        while !tour.done() && now < Duration::from_mins(10) {
            window.tick(now);
            let on_b = window.state.screen.is_some_and(|place| place.index == 1);
            if on_b && hidden_until.is_none() {
                hidden_until = Some(now + Duration::from_secs(3));
            }
            window.state.visible = !(on_b && hidden_until.is_some_and(|until| now < until));
            let step = tour.poll(now, Some(window.state));
            if let Some(note) = step.note {
                notes.push((now, note));
            }
            if let Some(command) = step.command {
                window.send(now, command);
            }
            now += TOUR_EVERY;
        }
        let landed = at(&notes, "tour B: occluded at arrival");
        let visible = at(&notes, "tour B: on");
        assert_eq!(visible - landed, Duration::from_secs(3), "{notes:#?}");
        assert_eq!(
            at(&notes, "tour B: still occluded; moving"),
            landed + SETTLE
        );
        let to_b: Vec<Duration> = window
            .log
            .iter()
            .filter(|&&(_, command)| command == Command::Move(1))
            .map(|&(at, _)| at)
            .collect();
        assert_eq!(to_b.len(), 2, "the move and one more: {to_b:?}");
        let held = at(&notes, "tour C: moving") - visible;
        assert!(held >= HOLD && held <= HOLD + 2 * TOUR_EVERY, "{held:?}");
        assert_eq!(
            notes
                .iter()
                .filter(|(_, note)| note.contains("occluded at arrival"))
                .count(),
            1
        );
        assert!(notes.iter().all(|(_, note)| !note.contains("skipped")));
    }

    /// How far `event` lies from [`ENTRY_AVOID`] on the readout's clock,
    /// modulo [`ENTRY_AVOID_PERIOD`], either side: worked out apart from
    /// `entry_wait`'s arithmetic.
    fn apart_from_avoid(event: Duration) -> Duration {
        let period = ENTRY_AVOID_PERIOD.as_nanos() as i128;
        let from = (event.as_nanos() as i128 - ENTRY_AVOID.as_nanos() as i128).rem_euclid(period);
        Duration::from_nanos(from.min(period - from) as u64)
    }

    /// F-759 (6), the bar of the 2026-12-10 ruling (Q8): the entry waits
    /// until entry + 16 s lands at least 10 s from 37 s mod 60, and no
    /// longer.
    #[test]
    fn the_entry_waits_until_its_event_lands_ten_seconds_from_37_s_mod_60() {
        let s = Duration::from_secs;
        let ns = Duration::from_nanos;
        let ms = Duration::from_millis;
        // Runs 2 and 3 entered at about 81 s: the event at 97 s, 37 mod 60.
        // The tour waits to 47.5 s mod 60: 10 s, plus 0.5 s to spare.
        assert_eq!(entry_wait(s(81)), ms(10_500));
        assert_eq!(entry_wait(s(70)), Duration::ZERO, "26 s mod 60");
        assert_eq!(
            entry_wait(ms(70_500)),
            Duration::ZERO,
            "26.5 s: 10.5 s away"
        );
        assert_eq!(entry_wait(ms(70_500) + ns(1)), s(21) - ns(1));
        assert_eq!(
            entry_wait(s(71)),
            ms(20_500),
            "27 s: the bar, not the spare"
        );
        assert_eq!(entry_wait(ms(91_400)), ms(100));
        assert_eq!(
            entry_wait(ms(91_500)),
            Duration::ZERO,
            "47.5 s: 10.5 s away"
        );
        assert_eq!(entry_wait(s(21)), ms(10_500), "the first period too");
        // Every ms over three periods: the entry after the wait meets the
        // bar with the spare, so an event up to ENTRY_PAD early or late
        // still meets the bar; the instant before it does not; a met bar
        // waits 0.
        let step = Duration::from_millis(1);
        let mut now = Duration::ZERO;
        while now < s(180) {
            let wait = entry_wait(now);
            let entry = now + wait;
            let bar = ENTRY_MARGIN + ENTRY_PAD;
            assert!(apart_from_avoid(entry + ENTRY_EVENT) >= bar, "{now:?}");
            for event in [ENTRY_EVENT - ENTRY_PAD, ENTRY_EVENT + ENTRY_PAD] {
                assert!(apart_from_avoid(entry + event) >= ENTRY_MARGIN, "{now:?}");
            }
            assert!(wait <= 2 * bar, "{now:?}");
            if wait.is_zero() {
                assert!(apart_from_avoid(now + ENTRY_EVENT) >= bar);
            } else {
                assert!(
                    apart_from_avoid(entry - ns(1) + ENTRY_EVENT) < bar,
                    "{now:?}"
                );
            }
            now += step;
        }
    }

    /// F-759 (6) through `Tour::poll` on a synthetic clock: whatever the
    /// moment the tour starts and however long the moves take, the
    /// full-screen entry lands with entry + 16 s at least 10 s from 37 s
    /// mod 60; the wait is noted once, never counts against the seek's
    /// timeout (no arm is skipped, even after a wait near 20 s), and E still
    /// holds its full time from arrival.
    #[test]
    fn the_full_screen_entry_keeps_its_event_off_37_s_mod_60_whatever_the_seek_times() {
        let mut longest = Duration::ZERO;
        let mut held = 0;
        // Moves under SETTLE: a slower one is sent again before it lands.
        for move_ms in [100, 300, 1_700, 1_900] {
            for start_ds in (0..600).step_by(7) {
                let screens = rig([2, 0, 1]);
                let mut window = FakeWindow::new(screens.clone(), 0);
                window.move_takes = Duration::from_millis(move_ms);
                let start = Duration::from_millis(start_ds * 100);
                let mut tour = Tour::new(plan(&screens, walled), start);
                let notes = drive(&mut tour, &mut window, start);
                let case = format!("moves {move_ms} ms, start {start:?}: {notes:#?}");
                assert!(window.closed, "{case}");
                assert!(
                    notes.iter().all(|(_, note)| !note.contains("skipped")),
                    "{case}"
                );
                let entering = at(&notes, "tour E: entering");
                assert!(
                    apart_from_avoid(entering + ENTRY_EVENT) >= ENTRY_MARGIN + ENTRY_PAD,
                    "{case}"
                );
                let first = at(&notes, "tour E: ");
                let waits = notes
                    .iter()
                    .filter(|(_, note)| note.starts_with("tour E: holding the entry"))
                    .count();
                if first == entering {
                    assert_eq!(waits, 0, "{case}");
                } else {
                    // The wait ends on the first look past it.
                    assert_eq!(waits, 1, "{case}");
                    let wait = entry_wait(first);
                    assert!(
                        entering - first >= wait && entering - first < wait + TOUR_EVERY,
                        "{case}"
                    );
                    longest = longest.max(wait);
                    held += 1;
                }
                let full = at(&notes, "tour F: leaving") - at(&notes, "tour E: on");
                assert!(
                    full >= FULL_HOLD && full <= FULL_HOLD + 2 * TOUR_EVERY,
                    "{case}"
                );
            }
        }
        // The sweep reaches the long waits (past the 10 s seek timeout).
        assert!(held > 0 && longest > SEEK_TIMEOUT, "{longest:?}, {held}");
    }

    /// An entry sent just before the band is not held again while its
    /// toggle is in flight, though the clock has crossed into the band.
    #[test]
    fn an_entry_in_flight_is_not_held_again() {
        let screens = rig([0, 1, 2]);
        let full = plan(&screens, walled)
            .into_iter()
            .find(|arm| arm.mode == Mode::FullScreen)
            .expect("a full-screen arm");
        let mut window = FakeWindow::new(screens, 0);
        // The start's front at 10.4 s; the entry at 10.5 s: entry + 16 s is
        // 26.5 s mod 60, 10.5 s from 37 (the bar and its spare); the toggle
        // takes 1 s, into the band.
        let start = Duration::from_millis(10_400);
        let entry = start + TOUR_EVERY;
        assert_eq!(entry_wait(entry), Duration::ZERO);
        assert!(!entry_wait(entry + TOUR_EVERY).is_zero());
        let mut tour = Tour::new(vec![full], start);
        let notes = drive(&mut tour, &mut window, start);
        assert_eq!(at(&notes, "tour E: entering"), entry, "{notes:#?}");
        assert!(
            notes
                .iter()
                .all(|(_, note)| !note.contains("holding the entry")),
            "{notes:#?}"
        );
        assert_eq!(
            at(&notes, "tour E: on") - entry,
            Duration::from_secs(1),
            "{notes:#?}"
        );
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
