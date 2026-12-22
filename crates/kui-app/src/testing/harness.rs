//! [`Harness`]: a kui-core window stepped one refresh at a time, and
//! [`CompositeHarness`]: one that composites each frame on the GPU.

use std::borrow::Cow;
use std::collections::BTreeMap;
#[cfg(feature = "session")]
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kui_core::cells::{Latest, LatestTx, Shared, SharedTx, Words};
use kui_core::host::{HostJob, HostOutbox};
use kui_core::input::{BlurCause, KeyCode, Modifiers as CoreModifiers, NamedKey};
use kui_core::node::{LaneBits, NodeId};
use kui_core::phase::{Body, Config, Lease, RememberChange, RememberHandOff};
use kui_core::time::{FrameInstant, WallAnchor, WallSource};
use kui_core::visits::Visits;
use kui_counters::alloc::Snapshot;
use kui_frame::counted::Counted;
use kui_frame::link_thread::LinkControl;
use kui_frame::{Clock, LinkSink, LinkTick, ManualClock, PaceDisplay, RefreshKind, SlotOutcome};
use kui_host::app::app_events::AppEvent;
use kui_host::app::headless::HeadlessLoop;
use kui_host::app::host_calls::{HostCallCell, HostCalls, JobRoute};
use kui_host::app::host_seam::FakeHost;
use kui_host::app::locale_route::LocaleRoute;
use kui_host::app::menu::CommandWords;
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_host::app::window_loop::{Iteration, Present, UiCore, WindowLoop, WindowLoopParts};
use kui_host::event::{
    PointerMomentumEvent, PointerMomentumPhase, QueueWaker, WheelSequenceEvent, WheelSequenceId,
    WheelSequenceKind, WindowEvent, WindowEventTx, WindowGeometry, create_window_channel,
};
use kui_host::graphics::surface::{DrawablePresented, Presentation, SurfaceFrame};
use kui_host::graphics::{FrameGpuCost, GpuCostSample};
use kui_host::input::{
    EventTimestamp, FocusLossCause, InputEvent, Key, KeyText, KeyboardEvent, Modifiers,
    MouseButton, PhysicalKey, PointerGestureEvent, PointerSignalEvent, ScrollDelta,
};
use kui_host::window::{InputPreferences, SystemAppearance, SystemColorScheme};
use kui_locale::LocaleFacts;
use kui_records::FrameDelta;
use kui_render::regions::AllocRegion;
use kui_render::{DeviceShared, RetainedTarget};
use kui_text::FontLibrary;
use kui_types::{Color, Command, RememberKey, Remembered, Size};

use crate::drawing::clear_colour;
use crate::glyphs::{self, GlyphWorker};
#[cfg(feature = "session")]
use crate::session::SessionRun;
use crate::window::{RememberShare, Restored, Tap};
use crate::{CoreWindow, Drawing, SetupCx, Viewport, WindowOptions};

/// Refreshes a new or busy harness may take to settle: its frame, two
/// idle slots to stop the link, and the reading's arrival.
const SETTLE: u32 = 16;

/// Frame records the harness's own timings hub keeps (`metrics`).
#[cfg(feature = "metrics")]
const TIMINGS_RING: usize = 256;

/// Default wall-clock origin for [`Env::PANEL`]: `2023-11-14T22:13:20Z`
/// (an exact whole UTC second, in signed nanoseconds since the Unix epoch).
const DEFAULT_WALL_NS: i64 = 1_700_000_000_000_000_000;
/// Edge of a physical key event sent through [`Harness::key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEdge {
    /// `true` for a key press (fresh or repeat), `false` for a release.
    pub pressed: bool,
    /// `true` for an auto-repeat press (`pressed` should also be `true`).
    pub repeat: bool,
}

impl KeyEdge {
    /// Fresh key down (`pressed: true, repeat: false`).
    pub const PRESS: Self = Self {
        pressed: true,
        repeat: false,
    };
    /// Auto-repeat key down (`pressed: true, repeat: true`).
    pub const REPEAT: Self = Self {
        pressed: true,
        repeat: true,
    };
    /// Key release (`pressed: false, repeat: false`).
    pub const RELEASE: Self = Self {
        pressed: false,
        repeat: false,
    };
}

/// Default logical key and typed text for a physical [`KeyCode`] sent through
/// [`Harness::key`].
fn key_for_code(code: KeyCode, modifiers: CoreModifiers) -> (Key, Option<KeyText>) {
    let shift = modifiers.contains(CoreModifiers::SHIFT);
    let plain =
        !modifiers.contains(CoreModifiers::SUPER) && !modifiers.contains(CoreModifiers::CONTROL);
    let char_key = |lower: char, upper: char| -> (Key, Option<KeyText>) {
        let ch = if shift { upper } else { lower };
        let mut utf8 = [0_u8; 4];
        let text = plain.then(|| KeyText::new(ch.encode_utf8(&mut utf8)));
        (Key::Character(ch), text)
    };
    match code {
        KeyCode::KEY_A => char_key('a', 'A'),
        KeyCode::KEY_B => char_key('b', 'B'),
        KeyCode::KEY_C => char_key('c', 'C'),
        KeyCode::KEY_D => char_key('d', 'D'),
        KeyCode::KEY_E => char_key('e', 'E'),
        KeyCode::KEY_F => char_key('f', 'F'),
        KeyCode::KEY_G => char_key('g', 'G'),
        KeyCode::KEY_H => char_key('h', 'H'),
        KeyCode::KEY_I => char_key('i', 'I'),
        KeyCode::KEY_J => char_key('j', 'J'),
        KeyCode::KEY_K => char_key('k', 'K'),
        KeyCode::KEY_L => char_key('l', 'L'),
        KeyCode::KEY_M => char_key('m', 'M'),
        KeyCode::KEY_N => char_key('n', 'N'),
        KeyCode::KEY_O => char_key('o', 'O'),
        KeyCode::KEY_P => char_key('p', 'P'),
        KeyCode::KEY_Q => char_key('q', 'Q'),
        KeyCode::KEY_R => char_key('r', 'R'),
        KeyCode::KEY_S => char_key('s', 'S'),
        KeyCode::KEY_T => char_key('t', 'T'),
        KeyCode::KEY_U => char_key('u', 'U'),
        KeyCode::KEY_V => char_key('v', 'V'),
        KeyCode::KEY_W => char_key('w', 'W'),
        KeyCode::KEY_X => char_key('x', 'X'),
        KeyCode::KEY_Y => char_key('y', 'Y'),
        KeyCode::KEY_Z => char_key('z', 'Z'),
        KeyCode::DIGIT_1 => char_key('1', '!'),
        KeyCode::DIGIT_2 => char_key('2', '@'),
        KeyCode::DIGIT_3 => char_key('3', '#'),
        KeyCode::DIGIT_4 => char_key('4', '$'),
        KeyCode::DIGIT_5 => char_key('5', '%'),
        KeyCode::DIGIT_6 => char_key('6', '^'),
        KeyCode::DIGIT_7 => char_key('7', '&'),
        KeyCode::DIGIT_8 => char_key('8', '*'),
        KeyCode::DIGIT_9 => char_key('9', '('),
        KeyCode::DIGIT_0 => char_key('0', ')'),
        KeyCode::NUMPAD_0 => char_key('0', '0'),
        KeyCode::NUMPAD_1 => char_key('1', '1'),
        KeyCode::NUMPAD_2 => char_key('2', '2'),
        KeyCode::NUMPAD_3 => char_key('3', '3'),
        KeyCode::NUMPAD_4 => char_key('4', '4'),
        KeyCode::NUMPAD_5 => char_key('5', '5'),
        KeyCode::NUMPAD_6 => char_key('6', '6'),
        KeyCode::NUMPAD_7 => char_key('7', '7'),
        KeyCode::NUMPAD_8 => char_key('8', '8'),
        KeyCode::NUMPAD_9 => char_key('9', '9'),
        KeyCode::ENTER | KeyCode::NUMPAD_ENTER => (Key::Named(NamedKey::Enter), None),
        KeyCode::ESCAPE => (Key::Named(NamedKey::Escape), None),
        KeyCode::BACKSPACE => (Key::Named(NamedKey::Backspace), None),
        KeyCode::TAB => (Key::Named(NamedKey::Tab), None),
        KeyCode::SPACE => (
            Key::Named(NamedKey::Space),
            plain.then(|| KeyText::new(" ")),
        ),
        KeyCode::DELETE => (Key::Named(NamedKey::Delete), None),
        KeyCode::HOME => (Key::Named(NamedKey::Home), None),
        KeyCode::END => (Key::Named(NamedKey::End), None),
        KeyCode::PAGE_UP => (Key::Named(NamedKey::PageUp), None),
        KeyCode::PAGE_DOWN => (Key::Named(NamedKey::PageDown), None),
        KeyCode::ARROW_RIGHT => (Key::Named(NamedKey::ArrowRight), None),
        KeyCode::ARROW_LEFT => (Key::Named(NamedKey::ArrowLeft), None),
        KeyCode::ARROW_DOWN => (Key::Named(NamedKey::ArrowDown), None),
        KeyCode::ARROW_UP => (Key::Named(NamedKey::ArrowUp), None),
        KeyCode::F1 => (Key::Named(NamedKey::F1), None),
        KeyCode::F2 => (Key::Named(NamedKey::F2), None),
        KeyCode::F3 => (Key::Named(NamedKey::F3), None),
        KeyCode::F4 => (Key::Named(NamedKey::F4), None),
        KeyCode::F5 => (Key::Named(NamedKey::F5), None),
        KeyCode::F6 => (Key::Named(NamedKey::F6), None),
        KeyCode::F7 => (Key::Named(NamedKey::F7), None),
        KeyCode::F8 => (Key::Named(NamedKey::F8), None),
        KeyCode::F9 => (Key::Named(NamedKey::F9), None),
        KeyCode::F10 => (Key::Named(NamedKey::F10), None),
        KeyCode::F11 => (Key::Named(NamedKey::F11), None),
        KeyCode::F12 => (Key::Named(NamedKey::F12), None),
        KeyCode::SHIFT_LEFT | KeyCode::SHIFT_RIGHT => (Key::Named(NamedKey::Shift), None),
        KeyCode::CONTROL_LEFT | KeyCode::CONTROL_RIGHT => (Key::Named(NamedKey::Control), None),
        KeyCode::ALT_LEFT | KeyCode::ALT_RIGHT => (Key::Named(NamedKey::Alt), None),
        KeyCode::SUPER_LEFT | KeyCode::SUPER_RIGHT => (Key::Named(NamedKey::Super), None),
        _ => (Key::Unidentified, None),
    }
}

/// The window a harness runs: its size, its display's refresh, its screen's
/// maximum drawable size, and whether it draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Env {
    /// The window's size.
    pub viewport: Viewport,
    /// The display's refresh period.
    pub period: Duration,
    /// The screen's maximum drawable size in device pixels (R4 ask 2).
    pub max_drawable_px: Option<(u32, u32)>,
    /// Optional window background colour, converted to `WindowConfig::clear`
    /// through the same path as [`crate::WindowOptions::background`].
    pub background: Option<Color>,
    /// The palette slot the background follows
    /// ([`crate::WindowOptions::clear_slot`], `F-350`).
    pub clear_slot: Option<u16>,
    /// The OS appearance and motion and power preferences the window opens
    /// with (`F-219`).
    pub appearance: SystemAppearance,
    /// Whether the window draws with kui-render ([`Harness::pixels`]).
    pub pixels: bool,
    /// The display the pacer paces the window on ([`Self::paced`]); `None`
    /// steps the scheduler's slots.
    pub paced: Option<PacedSurface>,
    /// Initial UTC wall time at the harness clock's origin, in signed
    /// nanoseconds since the Unix epoch ([`Self::with_wall`], MT-7b).
    pub wall: i64,
}

/// A paced harness's display and its fake surface ([`Env::paced`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacedSurface {
    /// How the display refreshes: the built-in panel's rate is adaptive,
    /// the DELL's and the LG's fixed.
    pub kind: RefreshKind,
    /// Each frame's GPU time.
    pub gpu: Duration,
    /// The refreshes after the first vsync after its present call a frame
    /// reaches the glass ([`HeadlessLoop::with_glass_depth`]): the
    /// display's floor (the panel's 2, the DELL's and the LG's 1).
    pub depth: u32,
}

impl Env {
    /// The owner's panel: 3024 × 1964 device pixels at scale 2, 120 Hz,
    /// drawing nothing.
    pub const PANEL: Self = Self {
        viewport: Viewport {
            width: 3024,
            height: 1964,
            scale: 2.0,
        },
        period: Duration::from_nanos(8_333_333),
        max_drawable_px: Some((3024, 1964)),
        background: None,
        clear_slot: None,
        appearance: SystemAppearance {
            color_scheme: SystemColorScheme::Dark,
            reduce_motion: false,
            low_power: false,
        },
        pixels: false,
        paced: None,
        wall: DEFAULT_WALL_NS,
    };

    /// This window with initial UTC wall time `utc_ns` (signed nanoseconds
    /// since the Unix epoch) at the harness clock's origin (MT-D4 §2.1).
    #[must_use]
    pub const fn with_wall(self, utc_ns: i64) -> Self {
        Self {
            wall: utc_ns,
            ..self
        }
    }

    /// This window, drawing with kui-render on the process's device.
    #[must_use]
    pub const fn with_pixels(self) -> Self {
        Self {
            pixels: true,
            ..self
        }
    }

    /// This window paced by the window loop's pacer on a display of `kind`
    /// refreshing every [`Self::period`], each frame taking `gpu` on the
    /// GPU and reaching the glass `depth` refreshes after the first vsync
    /// after its present call (at most
    /// [`kui_host::app::headless::MAX_GLASS_DEPTH`]), as the real displays'
    /// frames do. A paced window samples each frame at the pacer's glass
    /// estimate (F-449). A [`CompositeHarness`] paces it too, with no GPU
    /// times (F-446).
    #[must_use]
    pub const fn paced(self, kind: RefreshKind, gpu: Duration, depth: u32) -> Self {
        Self {
            paced: Some(PacedSurface { kind, gpu, depth }),
            ..self
        }
    }

    /// This window on a display refreshing every `period`.
    #[must_use]
    pub const fn with_period(self, period: Duration) -> Self {
        Self { period, ..self }
    }

    /// This window at another size.
    #[must_use]
    pub const fn with_viewport(self, viewport: Viewport) -> Self {
        Self { viewport, ..self }
    }

    /// This window on a screen of `max_drawable_px` maximum drawable pixels.
    #[must_use]
    pub const fn with_max_drawable_px(self, max_drawable_px: Option<(u32, u32)>) -> Self {
        Self {
            max_drawable_px,
            ..self
        }
    }

    /// This window with `background` as its clear and composite edge colour.
    #[must_use]
    pub const fn with_background(self, background: Color) -> Self {
        Self {
            background: Some(background),
            ..self
        }
    }

    /// This window with `options`' background and clear slot.
    const fn for_options(self, options: &WindowOptions) -> Self {
        Self {
            background: Some(options.background),
            clear_slot: options.clear_slot,
            ..self
        }
    }

    /// This window's background following palette slot `slot` (`F-350`).
    #[must_use]
    pub const fn with_clear_slot(self, slot: u16) -> Self {
        Self {
            clear_slot: Some(slot),
            ..self
        }
    }

    /// This window opening with `appearance` (`F-219`).
    #[must_use]
    pub const fn with_appearance(self, appearance: SystemAppearance) -> Self {
        Self { appearance, ..self }
    }

    /// This window opening in the OS colour scheme `color_scheme`.
    #[must_use]
    pub const fn with_system_color_scheme(self, color_scheme: SystemColorScheme) -> Self {
        self.with_appearance(SystemAppearance {
            color_scheme,
            ..self.appearance
        })
    }

    /// This window opening with OS Reduce Motion on or off.
    #[must_use]
    pub const fn with_reduce_motion(self, reduce_motion: bool) -> Self {
        self.with_appearance(SystemAppearance {
            reduce_motion,
            ..self.appearance
        })
    }

    /// This window opening with OS Low Power Mode on or off.
    #[must_use]
    pub const fn with_low_power(self, low_power: bool) -> Self {
        self.with_appearance(SystemAppearance {
            low_power,
            ..self.appearance
        })
    }
}

/// What one or more refreshes did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Step {
    /// Frames presented. The fake surface acquires a drawable only to
    /// present it, so this is its acquires too.
    pub frames: u64,
    /// Frames the window built.
    pub builds: u64,
    /// Builds with no retained pass: nothing new was drawn. One presents
    /// only for an owed repaint or a band emitter's step
    /// ([`CoreWindow::clean`]).
    pub clean: u64,
    /// The work the builds counted.
    pub visits: Visits,
    /// Allocations on the stepping thread, the step's own driving
    /// included (counted when the test binary's global allocator is
    /// `kui_counters::alloc::Counting`; zeros otherwise).
    pub allocs: Snapshot,
}

impl Step {
    /// Add `other`'s counts to these.
    pub fn add(&mut self, other: Self) {
        self.frames += other.frames;
        self.builds += other.builds;
        self.clean += other.clean;
        self.visits = self.visits.plus(other.visits);
        self.allocs.add(other.allocs);
    }
}

/// Piecewise-linear scripted wall clock paired against a [`ManualClock`]
/// (MT-D4 §2.1): supports steps, absolute resets, continuous slew (in ppm),
/// and counts every [`WallSource::pair`] call.
#[derive(Debug)]
struct ManualWallState {
    base_at: Instant,
    base_utc_ns: i64,
    slew_ppm: i32,
    reads: u64,
}

impl ManualWallState {
    fn utc_at(&self, now: Instant) -> i64 {
        let dt_ns: i128 = if now >= self.base_at {
            i128::try_from(now.duration_since(self.base_at).as_nanos()).unwrap_or(i128::MAX)
        } else {
            -i128::try_from(self.base_at.duration_since(now).as_nanos()).unwrap_or(i128::MAX)
        };
        let slew_ns = dt_ns.saturating_mul(i128::from(self.slew_ppm)) / 1_000_000;
        let sum = i128::from(self.base_utc_ns)
            .saturating_add(dt_ns)
            .saturating_add(slew_ns);
        i64::try_from(sum.clamp(i128::from(i64::MIN), i128::from(i64::MAX))).unwrap_or(i64::MAX)
    }
}

#[derive(Debug, Clone)]
struct ManualWall {
    clock: Arc<ManualClock>,
    state: Arc<Mutex<ManualWallState>>,
}

impl ManualWall {
    fn new(clock: Arc<ManualClock>, initial_utc_ns: i64) -> Self {
        let base_at = clock.origin();
        Self {
            clock,
            state: Arc::new(Mutex::new(ManualWallState {
                base_at,
                base_utc_ns: initial_utc_ns,
                slew_ppm: 0,
                reads: 0,
            })),
        }
    }

    fn set(&self, now: Instant, utc_ns: i64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.base_at = now;
        state.base_utc_ns = utc_ns;
    }

    fn step(&self, now: Instant, by_ns: i64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let cur = state.utc_at(now);
        state.base_at = now;
        state.base_utc_ns = cur.saturating_add(by_ns);
    }

    fn slew(&self, now: Instant, ppm: i32) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let cur = state.utc_at(now);
        state.base_at = now;
        state.base_utc_ns = cur;
        state.slew_ppm = ppm;
    }

    fn reads(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reads
    }
}

impl WallSource for ManualWall {
    fn pair(&mut self) -> WallAnchor {
        let now = self.clock.now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.reads += 1;
        WallAnchor {
            at: FrameInstant::from_input(now),
            utc_ns: state.utc_at(now),
        }
    }
}

/// A kui-core window stepped one refresh at a time. See the module doc.
pub struct Harness {
    driver: HeadlessLoop<CoreWindow>,
    env: Env,
    /// Scripted wall clock paired against `driver`'s [`ManualClock`] (MT-7b).
    wall: ManualWall,
    /// The host calls the window writes, as a runner's cell takes them
    /// ([`Self::take_host_calls`]).
    host_calls: Arc<HostCallCell>,
    /// The window's host outbox ([`Self::host_outbox`]).
    host_outbox: Arc<HostOutbox>,
    /// The fake host its requests go to ([`Self::host`]): the route of the
    /// harness's host-call cell, so the window's own hand-off feeds it.
    host: Arc<FakeHost>,
    /// The background the window opened on ([`Self::opened_on`]).
    opened_on: Option<Color>,
    /// The device's raster worker, once started ([`Self::start_glyphs`]):
    /// stopped and joined after the window drops.
    glyphs: Option<GlyphWorker>,
    #[cfg(feature = "metrics")]
    timings: std::sync::Arc<kui_host::metrics::window_timings::WindowTimings>,
    /// The window's remembered values as it hands them over, as a
    /// runner's session takes them ([`Self::session_snapshot`]).
    remembered: Arc<Mutex<RememberHandOff>>,
    /// The session change marks the window gave ([`Self::session_marks`]).
    remember_marks: Arc<AtomicU32>,
    /// The values a session would hold, by key and sub-index.
    session: BTreeMap<(String, u16), Remembered>,
    /// The session on disk ([`Self::with_session`]), saved at
    /// [`Self::end_run`].
    #[cfg(feature = "session")]
    disk: Option<SessionRun>,
}

/// Where a harness window hands its remembered values over.
enum Hands {
    /// To the harness's own hand-off ([`Harness::session_snapshot`]).
    Harness,
    /// To a session on disk (`Harness::with_session`).
    #[cfg(feature = "session")]
    Disk(RememberShare),
    /// To no one, as a runner's window whose session is off
    /// (`Harness::with_session_off`).
    #[cfg(feature = "session")]
    Nowhere,
}

/// Where a harness window hands its remembered values: to `disk`, a
/// session on disk (`Harness::with_session`), when given, else to the
/// harness's own hand-off, `remembered` ([`Harness::session_snapshot`]).
/// `marks` counts the window's change marks either way.
fn remember_share(
    remembered: &Arc<Mutex<RememberHandOff>>,
    marks: &Arc<AtomicU32>,
    disk: Option<RememberShare>,
) -> RememberShare {
    let (hand_off, saves) = match disk {
        Some(disk) => (disk.hand_off, Some(disk.changed)),
        None => (Arc::clone(remembered), None),
    };
    let marks = Arc::clone(marks);
    RememberShare {
        hand_off,
        changed: Box::new(move || {
            marks.fetch_add(1, Ordering::Relaxed);
            if let Some(saves) = &saves {
                saves();
            }
        }),
    }
}

impl Harness {
    /// A window of `env` with the default [`Config`] whose root node shows
    /// `root`, settled: its first frame built and presented (it is FULL),
    /// its link stopped and nothing armed.
    ///
    /// # Panics
    ///
    /// When the window does not settle within 16 refreshes, or `env`
    /// draws and the machine has no adapter.
    pub fn new(env: Env, root: impl Body) -> Self {
        Self::with_config(env, Config::default(), root)
    }

    /// [`Self::new`] with `config`.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn with_config(env: Env, config: Config, root: impl Body) -> Self {
        Self::make(env, config, move |_| root, None)
    }

    /// [`Self::with_config`], with the window passed through `attach`
    /// before its first frame (a host's slot or cell, as a runner attaches
    /// them). A host-call cell attached here replaces the harness's own,
    /// which then takes nothing ([`Self::take_host_calls`]).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn with_attached(
        env: Env,
        config: Config,
        root: impl Body,
        attach: impl FnOnce(CoreWindow) -> CoreWindow,
    ) -> Self {
        Self::make_attached(
            env,
            config,
            move |_| root,
            None,
            attach,
            Vec::new(),
            Hands::Harness,
            None,
        )
    }

    /// [`Self::with_config`], building the root body through `root` with a
    /// [`SetupCx`] before the window's first frame settles (as [`crate::run`]
    /// runs its root closure).
    ///
    /// Under `metrics`, any hub attached inside `root` via
    /// `SetupCx::attach_timings` (a `metrics` method) is handed to the
    /// headless loop instead of creating a fresh default hub.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn with_root<B: Body>(
        env: Env,
        config: Config,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        Self::make(env, config, root, None)
    }

    /// [`Self::with_root`], opened as a link or files launched the app
    /// (host-seam note §3.4): `events` wait for the window's setup, as the
    /// app event route's launch buffer holds them, and then go down its
    /// channel before its first frame, in order, as the runner sends them,
    /// so its `on_app_event` handlers ([`SetupCx::on_app_event`]) run before
    /// the first frame and it shows what they wrote. With no handler by the
    /// end of setup they are dropped, as the route drops them. The route's
    /// own limits (its bound, the URL and file caps) are kui-host's and are
    /// not applied here.
    ///
    /// # Panics
    ///
    /// As [`Self::new`], or when the window's channel refuses an event
    /// (more than its 1024).
    pub fn with_launch_events<B: Body>(
        env: Env,
        config: Config,
        events: impl IntoIterator<Item = AppEvent>,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        Self::make_attached(
            env,
            config,
            root,
            None,
            |core| core,
            events.into_iter().collect(),
            Hands::Harness,
            None,
        )
    }

    /// [`Self::with_root`], opening with the OS's locale facts as the runner
    /// takes them from `route` (a test's own reader): once, before setup,
    /// waiting at most `bound` for a start read not yet ended
    /// ([`LocaleRoute::wait_start`]).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn with_locale_route<B: Body>(
        env: Env,
        route: &LocaleRoute,
        bound: Duration,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        Self::make_attached(
            env,
            Config::default(),
            root,
            None,
            |core| core,
            Vec::new(),
            Hands::Harness,
            route.wait_start(bound).facts,
        )
    }

    /// [`Self::with_config`], with `tap` called with every frame's delta
    /// from the first ([`CoreWindow::tap`]).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn tapped(
        env: Env,
        config: Config,
        root: impl Body,
        tap: impl FnMut(&FrameDelta) + Send + 'static,
    ) -> Self {
        Self::make(env, config, move |_| root, Some(Box::new(tap)))
    }

    /// [`Self::tapped`], building the root body through `root` with a
    /// [`SetupCx`] before the first frame settles (and before `tap` sees
    /// frame 1's delta).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn tapped_with_root<B: Body>(
        env: Env,
        config: Config,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
        tap: impl FnMut(&FrameDelta) + Send + 'static,
    ) -> Self {
        Self::make(env, config, root, Some(Box::new(tap)))
    }

    /// The window [`crate::run`] would open with `options`, at `env`'s
    /// size: its phases' settings and its background (the renderer's clear
    /// colour), with the root built through `root` as [`Self::with_root`]
    /// builds it. The title, size and resizability are a native window's
    /// and are not read; nor are the renderer's capacities: a drawing
    /// harness keeps its own smaller ones ([`super::window_config`]).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn with_options<B: Body>(
        env: Env,
        options: WindowOptions,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        Self::make(env.for_options(&options), options.config, root, None)
    }

    /// [`Self::with_options`], the window's session holding `values` (key,
    /// sub-index, value) from a last run, as a runner restores them before
    /// the app's setup ([`Lease::restored`]). The harness never opens the
    /// disk: what the window then remembers reads back through
    /// [`Self::session_snapshot`].
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn with_restored<B: Body>(
        env: Env,
        options: WindowOptions,
        values: impl IntoIterator<Item = (RememberKey, u16, Remembered)>,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        let values: Vec<_> = values.into_iter().collect();
        let restored = Restored {
            values: values
                .iter()
                .map(|&(key, sub, value)| (Cow::Borrowed(key.name()), sub, value, 1))
                .collect(),
        };
        let mut harness = Self::with_options(env, options, move |setup| {
            restored.restore(setup);
            root(setup)
        });
        // The session holds every value the last run saved, claimed or not.
        harness.session.extend(
            values
                .into_iter()
                .map(|(key, sub, value)| ((key.name().to_owned(), sub), value)),
        );
        harness
    }

    /// [`Self::with_options`], with the window's remembered values kept on
    /// disk in `data_dir`'s `kui` folder, as a runner's session keeps them,
    /// when `options` ask for a session ([`WindowOptions::session`]): the
    /// values the last run there remembered are restored before the app's
    /// setup claims any (none saved under another epoch), the window hands
    /// what it remembers to that session, and [`Self::end_run`] saves it,
    /// so the next harness on `data_dir` is the app's next launch. Call
    /// [`Self::end_run`] before that next one: a harness dropped without it
    /// leaves the session's store closing on the save thread. With no
    /// session asked for, this is [`Self::with_options`].
    ///
    /// Not a runner's whole session: the placement is not kept (the harness
    /// shows no window), no launch marker is made (so a launch that dies
    /// while restoring is not modelled), and `KUI_SESSION` is not read (the
    /// test names the folder). The values go to the file, so
    /// [`Self::session_snapshot`] stays empty; [`Self::session_marks`]
    /// counts as it does there.
    ///
    /// # Panics
    ///
    /// As [`Self::new`], or when the session cannot be read.
    #[cfg(feature = "session")]
    pub fn with_session<B: Body>(
        env: Env,
        options: WindowOptions,
        data_dir: &Path,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        let disk = options.session.as_ref().map(|session| {
            let dir = data_dir.join("kui");
            let (run, _) = SessionRun::open_in(&dir, session, options.resizable);
            let run = run.unwrap_or_else(|| panic!("the session in {} is read", dir.display()));
            // As the runner's resolve: another instance's session (read
            // only) is left as it is.
            if run.saves() {
                run.drop_another_epoch();
            }
            run
        });
        let restored = (disk.as_ref())
            .map(SessionRun::restored_values)
            .unwrap_or_default();
        let share = disk.as_ref().and_then(SessionRun::remember_share);
        let mut harness = Self::make_attached(
            env.for_options(&options),
            options.config,
            move |setup| {
                restored.restore(setup);
                root(setup)
            },
            None,
            |core| core,
            Vec::new(),
            share.map_or(Hands::Harness, Hands::Disk),
            None,
        );
        harness.disk = disk;
        harness
    }

    /// End the run as a runner does at exit: the window's core finishes, so
    /// its close handlers run and it hands its last remembered values over
    /// ([`SetupCx::on_close`]); then a session on disk (`with_session`, with
    /// kui-app's `session` feature) finishes its launch and is saved, within
    /// two minutes rather than a run's 500 ms, so a test the machine freezes
    /// part way still saves. Only that session's store is saved, not every
    /// store in the process as a run's end does.
    ///
    /// # Panics
    ///
    /// When the session on disk is not saved.
    pub fn end_run(mut self) {
        <CoreWindow as UiCore<()>>::finish(self.core_mut());
        #[cfg(feature = "session")]
        if let Some(disk) = self.disk.take() {
            disk.at_exit(true);
            let flushed = disk.flush_within(Duration::from_mins(2));
            disk.after_exit_flush();
            assert!(
                matches!(
                    flushed,
                    kui_persist::Flushed::Saved | kui_persist::Flushed::Clean
                ),
                "the session on disk was not saved: {flushed:?}"
            );
        }
    }

    /// [`Self::with_options`], with `tap` called with every frame's delta
    /// from the first ([`CoreWindow::tap`]).
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub fn tapped_with_options<B: Body>(
        env: Env,
        options: WindowOptions,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
        tap: impl FnMut(&FrameDelta) + Send + 'static,
    ) -> Self {
        Self::make(
            env.for_options(&options),
            options.config,
            root,
            Some(Box::new(tap)),
        )
    }

    fn make<B: Body>(
        env: Env,
        config: Config,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
        tap: Option<Box<Tap>>,
    ) -> Self {
        Self::make_attached(
            env,
            config,
            root,
            tap,
            |core| core,
            Vec::new(),
            Hands::Harness,
            None,
        )
    }

    /// [`Self::with_options`] for a window whose session is off, as a
    /// runner makes it: it hands its remembered values over to no one, so
    /// [`Self::session_snapshot`] holds none and [`Self::session_marks`]
    /// stays 0. The session rows' control (`testing::session_load`).
    #[cfg(feature = "session")]
    pub(crate) fn with_session_off<B: Body>(
        env: Env,
        options: WindowOptions,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        Self::make_attached(
            env.for_options(&options),
            options.config,
            root,
            None,
            |core| core,
            Vec::new(),
            Hands::Nowhere,
            None,
        )
    }

    /// The harness's own hand-off: the window's, unless it hands its values
    /// to a session on disk ([`Self::with_session`]) or to no one. The pull
    /// load drains it (`testing::session_load`).
    #[cfg(feature = "session")]
    pub(crate) fn hand_off(&self) -> Arc<Mutex<RememberHandOff>> {
        Arc::clone(&self.remembered)
    }

    /// The window, opened with the OS's locale `facts` if any
    /// ([`Self::with_locale_route`]), its `launch` events sent after its
    /// setup and before its first frame ([`Self::with_launch_events`]),
    /// handing its remembered values over where `hands` says.
    #[expect(
        clippy::too_many_arguments,
        reason = "the one private maker: each argument is what a constructor above sets"
    )]
    fn make_attached<B: Body>(
        env: Env,
        config: Config,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
        tap: Option<Box<Tap>>,
        attach: impl FnOnce(CoreWindow) -> CoreWindow,
        launch: Vec<AppEvent>,
        hands: Hands,
        facts: Option<LocaleFacts>,
    ) -> Self {
        let drawing = env.pixels.then(|| {
            let mut renderer = crate::renderer_config(&config, super::window_config());
            if let Some(bg) = env.background {
                renderer.clear = clear_colour(bg);
            }
            renderer.clear_slot = env.clear_slot;
            Drawing::with_max_size(
                &super::device(),
                renderer,
                env.viewport,
                env.max_drawable_px,
            )
        });
        #[cfg(feature = "metrics")]
        let mut attached_timings = None;
        let mut opened_on = env.background;
        let host = Arc::new(FakeHost::new());
        let remembered = Arc::new(Mutex::new(RememberHandOff::default()));
        let remember_marks = Arc::new(AtomicU32::new(0));
        let share = match hands {
            Hands::Harness => Some(remember_share(&remembered, &remember_marks, None)),
            #[cfg(feature = "session")]
            Hands::Disk(disk) => Some(remember_share(&remembered, &remember_marks, Some(disk))),
            #[cfg(feature = "session")]
            Hands::Nowhere => None,
        };
        let (host_calls, _wakes) = HostCallCell::counting_routed(
            kui_host::window::WindowId::next(),
            Arc::clone(&host) as Arc<dyn JobRoute>,
        );
        let make_core = |wake: &Arc<WakeSlot>| {
            let mut drawing = drawing;
            if let Some(drawing) = &mut drawing {
                glyphs::wire(drawing, wake);
                // Its glyph runs drawn off the scale's path, and stale
                // records, counted (`GlyphStats`).
                drawing.renderer.set_count_glyphs(true);
            }
            let mut core = CoreWindow::open(
                env.viewport,
                wake,
                config,
                env.appearance,
                facts.as_ref(),
                root,
                drawing,
            )
            .with_max_drawable_px(env.max_drawable_px)
            .with_host_calls(Arc::clone(&host_calls));
            if let Some(share) = share {
                core = core.with_remembered(share);
            }
            if let Some(bg) = env.background {
                core = core.with_background(bg);
            }
            // The runner paints it before the window shows.
            if let Some(color) = core.take_setup_background() {
                opened_on = Some(color);
            }
            if let Some(tap) = tap {
                core.tap(tap);
            }
            #[cfg(feature = "metrics")]
            {
                attached_timings = core.take_timings();
            }
            attach(core)
        };
        let driver = match env.paced {
            Some(paced) => {
                HeadlessLoop::paced_display_with_core(env.period, paced.kind, paced.gpu, make_core)
                    .with_glass_depth(paced.depth)
            }
            None => HeadlessLoop::with_core(env.period, make_core),
        };
        let driver = driver
            .with_max_drawable_px(env.max_drawable_px)
            .with_activity_flags(env.appearance.reduce_motion, env.appearance.low_power);
        // The harness's own hub (or one attached in `root`), never registered:
        // no report reads it.
        #[cfg(feature = "metrics")]
        let timings = attached_timings.unwrap_or_else(|| {
            std::sync::Arc::new(kui_host::metrics::window_timings::WindowTimings::new(
                kui_host::window::WindowId::next(),
                env.period,
                TIMINGS_RING,
            ))
        });
        #[cfg(feature = "metrics")]
        let mut driver = driver.with_timings(std::sync::Arc::clone(&timings));
        #[cfg(not(feature = "metrics"))]
        let mut driver = driver;
        let wall = ManualWall::new(Arc::clone(driver.clock()), env.wall);
        driver
            .core_mut()
            .phases_mut()
            .set_wall_source(Box::new(wall.clone()));
        let host_outbox = Arc::clone(driver.core().phases().host_outbox());
        // As the runner hands the route's launch buffer over once setup has
        // run, before the UI thread starts: to a window that takes them.
        if driver.core().takes_app_events() {
            for event in launch {
                driver.send(WindowEvent::App(event));
            }
        }
        let mut harness = Self {
            driver,
            env,
            wall,
            host_calls,
            host_outbox,
            host,
            opened_on,
            glyphs: None,
            #[cfg(feature = "metrics")]
            timings,
            remembered,
            remember_marks,
            session: BTreeMap::new(),
            #[cfg(feature = "session")]
            disk: None,
        };
        harness.settle();
        harness
    }

    /// Start the device's raster worker over `fonts` and queue the window
    /// engine's prewarm keys behind every first use, as a window with text
    /// does as it opens: glyph rasters its slots wait for land from then
    /// on, each wait past a frame with a `WakeReason::PAINT` signal. Until
    /// then the window waits for no raster and its slots stay pending, so
    /// a test sees a frame before the landing and one after. False when another holds
    /// the device's worker (the device is the process's; a harness's
    /// worker is stopped and joined as the harness drops).
    pub fn start_glyphs(&mut self, fonts: &Arc<FontLibrary>) -> bool {
        if self.glyphs.is_none() {
            let device = super::device();
            self.glyphs = GlyphWorker::start(&device, fonts);
            if self.glyphs.is_some() {
                let scale = self.env.viewport.scale;
                glyphs::prewarm(&device, self.core_mut().phases_mut(), scale);
            }
        }
        self.glyphs.is_some()
    }

    /// The window it runs.
    pub const fn env(&self) -> Env {
        self.env
    }

    /// The window's core.
    pub const fn core(&self) -> &CoreWindow {
        self.driver.core()
    }

    /// The window's core, to change without asking for a frame (a test's
    /// setup); [`Self::edit`] asks for one.
    pub const fn core_mut(&mut self) -> &mut CoreWindow {
        self.driver.core_mut()
    }

    /// The root node.
    pub fn root(&self) -> NodeId {
        self.core().root()
    }

    /// `node`'s body, if it is a `B`.
    pub fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        self.core().body(node)
    }

    /// The clock's reading: the last refresh's vsync, or a deadline inside
    /// it.
    pub fn now(&self) -> Instant {
        self.driver.now()
    }

    /// Set the scripted wall clock to `utc_ns` at [`Self::now`] and re-anchor
    /// the window's phases, as a host clock-changed fact would report
    /// (MT-D4 §2.1, A3). Signals the window loop only if the re-anchor marked
    /// work.
    pub fn set_wall(&mut self, utc_ns: i64) {
        let now = self.now();
        self.wall.set(now, utc_ns);
        self.driver.core_mut().phases_mut().reanchor_wall();
        if self.core().phases().wants_frame() {
            self.driver.wake().signal(WakeReason::PAINT);
        }
    }

    /// Silently step the scripted wall clock by `by_ns` at [`Self::now`]
    /// (models an unnotified NTP or user step; MT-D4 §2.1, A6).
    pub fn step_wall(&mut self, by_ns: i64) {
        let now = self.now();
        self.wall.step(now, by_ns);
    }

    /// Set the scripted wall clock's slew rate to `ppm` parts per million
    /// continuously from [`Self::now`] (MT-D4 §2.1, A4).
    pub fn slew_wall(&mut self, ppm: i32) {
        let now = self.now();
        self.wall.slew(now, ppm);
    }

    /// Total [`WallSource::pair`] readings taken by this window so far
    /// (MT-D4 §2.1, test 21).
    #[must_use]
    pub fn wall_reads(&self) -> u64 {
        self.wall.reads()
    }

    /// Nodes in view whose Paint wake is due within this window's refresh
    /// period of the last sampled frame (MT-D4 §2.1, idle-gate diagnostics).
    #[must_use]
    pub fn every_frame_wakers(&self) -> Vec<NodeId> {
        self.core().phases().every_frame_wakers(self.period())
    }

    /// Lose the renderer's slab contents (`Env::with_pixels`; MT-D4 §2.1).
    /// No-op when the window does not draw.
    pub fn lose_content(&mut self) {
        self.core_mut().lose_content();
    }

    /// Mark the device as lost for wake scheduling, as a renderer report with
    /// `device_lost` does (MT-D4 §2.1).
    pub fn lose_device(&mut self) {
        self.core_mut().plant_device_lost();
    }

    /// Jump the harness's manual clock forward by `by` without delivering
    /// intermediate ticks or deadlines (models sleep on platforms where the
    /// monotonic clock keeps advancing across sleep; MT-D4 §5.2 test 20).
    pub fn advance_clock(&mut self, by: Duration) {
        self.driver.advance_clock(by);
    }

    /// The display's refresh period: the window's, or the last
    /// [`Self::change_period`]'s.
    pub const fn period(&self) -> Duration {
        self.driver.period()
    }

    /// Whether the loop keeps its link running.
    pub fn link_running(&self) -> bool {
        self.driver.link_running()
    }

    /// The deadline the loop armed on its link, if any.
    pub fn armed(&self) -> Option<Instant> {
        self.driver.armed()
    }

    /// Deadlines the loop armed on its link so far
    /// ([`HeadlessLoop::arms`]).
    pub fn arms(&self) -> u64 {
        self.driver.arms()
    }

    /// Calls the loop made on its link so far: starts, stops, arms,
    /// disarms and period changes ([`HeadlessLoop::link_calls`]).
    pub fn link_calls(&self) -> u64 {
        self.driver.link_calls()
    }

    /// The harness's own frame-timings hub (`metrics`). It is never
    /// registered, so no process-wide report reads it.
    #[cfg(feature = "metrics")]
    pub const fn timings(
        &self,
    ) -> &std::sync::Arc<kui_host::metrics::window_timings::WindowTimings> {
        &self.timings
    }

    /// A new `Latest` cell of the window holding `value`, and its writer.
    pub fn latest<T: Words>(&self, value: T) -> (Latest<T>, LatestTx<T>) {
        Latest::new(self.core().changes(), value)
    }

    /// A new `Shared` cell of the window holding `value`, and its writer.
    pub fn shared<T: Send + Sync>(&self, value: T) -> (Shared<T>, SharedTx<T>) {
        Shared::new(self.core().changes(), value)
    }

    /// Change the window outside a frame through a lease, then ask for a
    /// frame.
    pub fn edit<R>(&mut self, edit: impl FnOnce(&mut Lease<'_>) -> R) -> R {
        let result = edit(&mut self.driver.core_mut().lease());
        // As the loop's iteration ends after app code: the host calls and
        // requests it started leave.
        self.driver.core_mut().hand_off_host();
        self.driver.wake().signal(WakeReason::REBUILD);
        result
    }

    /// Change `node`'s body outside a frame, mark `lanes` of it to run,
    /// and ask for a frame.
    ///
    /// # Panics
    ///
    /// When `node` is not mounted with a `B`.
    pub fn edit_body<B: Body, R>(
        &mut self,
        node: NodeId,
        lanes: LaneBits,
        edit: impl FnOnce(&mut B) -> R,
    ) -> R {
        self.edit(|lease| {
            let result = edit(
                lease
                    .body_mut::<B>(node)
                    .expect("a mounted body of that type"),
            );
            lease.dirty(node, lanes);
            result
        })
    }

    /// Send the window a pointer move to (`x`, `y`) points, stamped with
    /// the clock's reading; the next step delivers it.
    pub fn pointer_move(&self, x: f32, y: f32) {
        self.driver.pointer_move(x, y);
    }

    /// Send the window a press (`pressed`) or release of the primary
    /// button at (`x`, `y`) points, stamped with the clock's reading; the
    /// next step delivers it.
    pub fn pointer_button(&self, pressed: bool, x: f32, y: f32) {
        let now = self.now();
        self.send(WindowEvent::Input(InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed,
            modifiers: Modifiers::default(),
            x,
            y,
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    }

    /// Move to (`x`, `y`) points and click (press + release) the primary
    /// mouse button; the next step delivers the click.
    pub fn pointer_click(&self, x: f32, y: f32) {
        self.pointer_move(x, y);
        self.pointer_button(true, x, y);
        self.pointer_button(false, x, y);
    }

    /// Send a discrete line-stepped wheel scroll (`ScrollDelta::Lines`) at
    /// (`x`, `y`) points.
    pub fn wheel_lines(&self, x: f32, y: f32, dx: f32, dy: f32) {
        let now = self.now();
        self.send(WindowEvent::PointerSignal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Lines { x: dx, y: dy },
            x,
            y,
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    }

    /// Send a discrete pixel-stepped wheel scroll (`ScrollDelta::Pixels`) at
    /// (`x`, `y`) points.
    pub fn wheel_pixels(&self, x: f32, y: f32, dx: f64, dy: f64) {
        let now = self.now();
        self.send(WindowEvent::PointerSignal(PointerSignalEvent::Scroll {
            delta: ScrollDelta::Pixels { x: dx, y: dy },
            x,
            y,
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    }

    /// Send a trackpad pan (`direct` pan-delta steps in logical points)
    /// followed by optional `momentum` steps (`ScrollDelta::Pixels`) as one
    /// [`WheelSequenceEvent`] stream (`id`) at (`x`, `y`) points.
    pub fn wheel_sequence(
        &self,
        id: u64,
        x: f32,
        y: f32,
        direct: &[(f32, f32)],
        momentum: &[(f64, f64)],
    ) {
        let now = self.now();
        let timestamp = EventTimestamp::new(now, now, 0);
        let seq = WheelSequenceId(id);
        self.send(WindowEvent::WheelSequence(WheelSequenceEvent {
            id: seq,
            kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomStart { x, y, timestamp }),
        }));
        for &pan_delta in direct {
            self.send(WindowEvent::WheelSequence(WheelSequenceEvent {
                id: seq,
                kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomUpdate {
                    pan_delta,
                    scale_delta: 0.0,
                    x,
                    y,
                    timestamp,
                }),
            }));
        }
        self.send(WindowEvent::WheelSequence(WheelSequenceEvent {
            id: seq,
            kind: WheelSequenceKind::Direct(PointerGestureEvent::PanZoomEnd { x, y, timestamp }),
        }));
        if let Some((&(first_dx, first_dy), rest)) = momentum.split_first() {
            self.send(WindowEvent::WheelSequence(WheelSequenceEvent {
                id: seq,
                kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                    signal: PointerSignalEvent::Scroll {
                        delta: ScrollDelta::Pixels {
                            x: first_dx,
                            y: first_dy,
                        },
                        x,
                        y,
                        timestamp,
                    },
                    phase: PointerMomentumPhase::Start,
                }),
            }));
            for &(mx, my) in rest {
                self.send(WindowEvent::WheelSequence(WheelSequenceEvent {
                    id: seq,
                    kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                        signal: PointerSignalEvent::Scroll {
                            delta: ScrollDelta::Pixels { x: mx, y: my },
                            x,
                            y,
                            timestamp,
                        },
                        phase: PointerMomentumPhase::Update,
                    }),
                }));
            }
            self.send(WindowEvent::WheelSequence(WheelSequenceEvent {
                id: seq,
                kind: WheelSequenceKind::Momentum(PointerMomentumEvent {
                    signal: PointerSignalEvent::Scroll {
                        delta: ScrollDelta::Pixels { x: 0.0, y: 0.0 },
                        x,
                        y,
                        timestamp,
                    },
                    phase: PointerMomentumPhase::End,
                }),
            }));
        }
    }

    /// Send a character key press and release with `modifiers` (e.g. printable
    /// Latin input or `Cmd+A`). Uses an inline stack buffer for UTF-8 encoding
    /// so steady typing allocates nothing on the heap.
    pub fn key_char(&self, ch: char, modifiers: CoreModifiers) {
        let now = self.now();
        let timestamp = EventTimestamp::new(now, now, 0);
        let host_mods = host_modifiers(modifiers);
        let mut utf8 = [0_u8; 4];
        let text = (!modifiers.contains(CoreModifiers::SUPER)
            && !modifiers.contains(CoreModifiers::CONTROL))
        .then(|| KeyText::new(ch.encode_utf8(&mut utf8)));
        self.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Character(ch),
                physical_key: PhysicalKey::Unidentified,
                modifiers: host_mods,
                repeat: false,
                text,
                command: None,
            },
            timestamp,
        }));
        self.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Released {
                key: Key::Character(ch),
                physical_key: PhysicalKey::Unidentified,
                modifiers: host_mods,
            },
            timestamp,
        }));
    }

    /// Send each character of `text` as an unmodified key press + release.
    pub fn key_text(&self, text: &str) {
        for ch in text.chars() {
            self.key_char(ch, CoreModifiers::NONE);
        }
    }

    /// Send a named key press and release with `modifiers` (Tab, Enter, arrows,
    /// Backspace, Delete, Home, End, Escape, etc.).
    pub fn key_named(&self, key: NamedKey, modifiers: CoreModifiers) {
        let now = self.now();
        let timestamp = EventTimestamp::new(now, now, 0);
        let host_key = Key::Named(key);
        let host_mods = host_modifiers(modifiers);
        self.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: host_key.clone(),
                physical_key: PhysicalKey::Unidentified,
                modifiers: host_mods,
                repeat: false,
                text: None,
                command: None,
            },
            timestamp,
        }));
        self.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::Released {
                key: host_key,
                physical_key: PhysicalKey::Unidentified,
                modifiers: host_mods,
            },
            timestamp,
        }));
    }

    /// Send a physical key edge (`code`, `modifiers`, `edge`) stamped
    /// `earlier_by` before `self.now()` (received at `self.now()`).
    pub fn key(
        &self,
        code: KeyCode,
        modifiers: CoreModifiers,
        edge: KeyEdge,
        earlier_by: Duration,
    ) {
        let now = self.now();
        let os = now.checked_sub(earlier_by).unwrap_or(now);
        let timestamp = EventTimestamp::new(os, now, 0);
        let (key, text) = key_for_code(code, modifiers);
        let physical_key = PhysicalKey::from_key_code(code);
        let host_mods = host_modifiers(modifiers);
        let event = if edge.pressed {
            KeyboardEvent::Pressed {
                key,
                physical_key,
                modifiers: host_mods,
                repeat: edge.repeat,
                text,
                command: None,
            }
        } else {
            KeyboardEvent::Released {
                key,
                physical_key,
                modifiers: host_mods,
            }
        };
        self.send(WindowEvent::Input(InputEvent::Keyboard {
            event,
            timestamp,
        }));
    }

    /// Send a modifier state change (`InputEvent::Keyboard(ModifiersChanged)`)
    /// stamped `earlier_by` before `self.now()`.
    pub fn modifiers(&self, modifiers: CoreModifiers, earlier_by: Duration) {
        let now = self.now();
        let os = now.checked_sub(earlier_by).unwrap_or(now);
        let timestamp = EventTimestamp::new(os, now, 0);
        self.send(WindowEvent::Input(InputEvent::Keyboard {
            event: KeyboardEvent::ModifiersChanged {
                modifiers: host_modifiers(modifiers),
            },
            timestamp,
        }));
    }

    /// Send a window blur (`InputEvent::WindowFocusLost`) stamped at
    /// `self.now()`, key gone elsewhere (another app or window).
    pub fn blur(&self) {
        self.blur_to(BlurCause::Elsewhere);
    }

    /// Send a window blur stamped at `self.now()`, key gone where `cause`
    /// says: the window's own sheet (the host's tag), one of the app's
    /// panels (`OwnPanel`, which no host reports yet, F-840) or elsewhere
    /// (the default).
    pub fn blur_to(&self, cause: BlurCause) {
        let now = self.now();
        let cause = match cause {
            BlurCause::OwnSheet => FocusLossCause::OwnSheet,
            BlurCause::OwnPanel => FocusLossCause::OwnPanel,
            BlurCause::Elsewhere => FocusLossCause::Elsewhere,
        };
        self.send(WindowEvent::Input(InputEvent::WindowFocusLost {
            cause,
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    }

    /// Send a menu-taken notice (`InputEvent::MenuTook`, F-552) stamped
    /// `earlier_by` before `self.now()`.
    pub fn menu_took(&self, earlier_by: Duration) {
        let now = self.now();
        let os = now.checked_sub(earlier_by).unwrap_or(now);
        self.send(WindowEvent::Input(InputEvent::MenuTook {
            timestamp: EventTimestamp::new(os, now, 0),
        }));
    }

    /// Send a menu's `command` with explicit `repeat` flag, stamped at
    /// `self.now()`.
    pub fn command_repeat(&self, command: Command, repeat: bool) {
        self.command_at(command, repeat, Duration::ZERO);
    }

    /// Send a menu's `command` with explicit `repeat` flag, stamped
    /// `earlier_by` before `self.now()`.
    pub fn command_at(&self, command: Command, repeat: bool, earlier_by: Duration) {
        let now = self.now();
        let os = now.checked_sub(earlier_by).unwrap_or(now);
        self.send(WindowEvent::Input(InputEvent::Command {
            command,
            text: String::new(),
            seen: 0,
            repeat,
            timestamp: EventTimestamp::new(os, now, 0),
        }));
    }

    /// Send a menu's `command`, as the host's view sends one when an item
    /// or its shortcut raises it (a click: no repeat), so a test drives
    /// Undo, Copy or an app's item with no menu. A Paste sent here carries
    /// no text and the mark 0: while the window keeps the text of a
    /// clipboard write (from the write until a Paste that saw it), it
    /// pastes that text, as a read made before any write was taken would,
    /// and else nothing. [`Self::paste`] sends one as the host does.
    pub fn command(&self, command: Command) {
        self.command_with(command, String::new(), 0);
    }

    /// Send a Paste of `text`, as the host's view sends one after it read
    /// `text` from the pasteboard on the main thread: its mark is the
    /// number of the window's last clipboard write dispatched so far
    /// (`kui_core::phase::Phases::clipboard_writes`), as from a host that
    /// had taken every write the window handed over before its read. A Cut
    /// or a Copy sent before it and not yet stepped is newer than the
    /// mark, so the window pastes the cut or copied text, as it does for a
    /// read that came before the write reached the pasteboard.
    pub fn paste(&self, text: &str) {
        let seen = self.core().phases().clipboard_writes();
        self.paste_seen(text, seen);
    }

    /// Send a Paste of `text` whose host had taken the window's clipboard
    /// writes up to number `seen` when it read the pasteboard
    /// ([`kui_host::input::InputEvent::Command`]'s `seen`).
    pub fn paste_seen(&self, text: &str, seen: u32) {
        self.command_with(Command::Paste, text.to_owned(), seen);
    }

    /// Send `command` with `text` and the mark `seen`, stamped now; no
    /// repeat.
    fn command_with(&self, command: Command, text: String, seen: u32) {
        let now = self.now();
        self.send(WindowEvent::Input(InputEvent::Command {
            command,
            text,
            seen,
            repeat: false,
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    }

    /// The host calls the window wrote since the last take, as a runner's
    /// main thread takes them: its cursor and background, the text a Copy
    /// or a Cut puts on the pasteboard, and the beep a command nothing
    /// answered owes. Empty when a test attached its own cell
    /// ([`Self::with_attached`]).
    pub fn take_host_calls(&self) -> HostCalls {
        self.host_calls.take()
    }

    /// The fake host the window's requests go to (host-seam note §3.5): it
    /// holds each for the test to answer, fail or drop, and takes out the
    /// one a cancel names; or it runs each in order
    /// ([`FakeHost::run_in_order`]).
    ///
    /// It is the route of the window's host-call cell: the window's own
    /// hand-off feeds it, at the end of each step and each
    /// [`Self::edit`], in the order the requests were started. A request
    /// still in the window's outbox has not reached it.
    pub fn host(&self) -> &FakeHost {
        &self.host
    }

    /// The app's identity in this harness: its fake host's, a scratch one
    /// ([`AppIdentity::scratch`](kui_host::app::identity::AppIdentity::scratch)).
    /// Its data folder is a path under the temporary folder that the
    /// harness never reads or makes: a harness run touches no app data.
    pub fn identity(&self) -> &kui_host::app::identity::AppIdentity {
        self.host.identity()
    }

    /// The requests the window started and the fake host holds, taken out,
    /// beside [`Self::take_host_calls`]: answer each
    /// ([`HostJob::answer`]), or drop it, which answers `Lost`.
    #[must_use]
    pub fn take_host_jobs(&self) -> Vec<HostJob> {
        self.host.take()
    }

    /// The window's host outbox ([`kui_core::phase::Phases::host_outbox`]):
    /// close it to end the window's host, as a runner does at exit.
    pub fn host_outbox(&self) -> &Arc<HostOutbox> {
        &self.host_outbox
    }

    /// The window's menu words as the host's menu reads them: the app's
    /// items it enables and checks, published at the end of each step
    /// that changed them ([`kui_core::phase::Lease::set_command_enabled`]).
    /// The defaults when a test attached its own cell
    /// ([`Self::with_attached`]).
    pub fn menu_words(&self) -> &CommandWords {
        self.host_calls.commands()
    }

    /// The remembered values a runner's session would hold now, by key and
    /// sub-index: the restored ones ([`Self::with_restored`]), and each
    /// value the window handed over since, as the session's pull takes them
    /// (a dropped key is gone). The window hands a step's changes over at
    /// the step's end; a claim alone hands nothing.
    pub fn session_snapshot(&mut self) -> &BTreeMap<(String, u16), Remembered> {
        let session = &mut self.session;
        self.remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(|change| match change {
                RememberChange::Drop { key, sub } => {
                    session.remove(&(key.to_owned(), sub));
                }
                RememberChange::Set { key, sub, value } => match value {
                    Some(value) => {
                        session.insert((key.to_owned(), sub), value);
                    }
                    None => {
                        session.remove(&(key.to_owned(), sub));
                    }
                },
            });
        &self.session
    }

    /// How many times the window told its session a remembered value
    /// changed (a runner's session then saves after its debounce): once per
    /// step that changed any, none for a step that changed none.
    pub fn session_marks(&self) -> u32 {
        self.remember_marks.load(Ordering::Relaxed)
    }

    /// Save the session on disk ([`Self::with_session`]) now, within two
    /// minutes, as [`Self::end_run`] does, and go on with the run: the
    /// session rows call it between their samples, so no save runs inside
    /// one. `None` with no session on disk.
    #[cfg(feature = "session")]
    pub fn session_flush(&self) -> Option<kui_persist::Flushed> {
        (self.disk.as_ref()).map(|disk| disk.flush_within(Duration::from_mins(2)))
    }

    /// The saves the session on disk ([`Self::with_session`]) has started
    /// so far: its store's pulls, one at the start of each. 0 with no
    /// session on disk.
    #[cfg(feature = "session")]
    pub fn session_saves(&self) -> u64 {
        self.disk.as_ref().map_or(0, SessionRun::pulls)
    }

    /// Resize the window to `(width_px, height_px)` device pixels at the
    /// window's current scale factor.
    pub fn resize(&self, width_px: u32, height_px: u32) {
        let scale = self.core().viewport().scale;
        #[expect(
            clippy::cast_precision_loss,
            reason = "window pixel dimensions are well below 2^24"
        )]
        self.resize_logical(width_px as f32 / scale, height_px as f32 / scale, scale);
    }

    /// Resize the window to `(width_pt, height_pt)` logical points at `scale`.
    pub fn resize_logical(&self, width_pt: f32, height_pt: f32, scale: f32) {
        self.send(WindowEvent::Resized {
            geometry: WindowGeometry::new(Size::new(width_pt, height_pt), f64::from(scale)),
        });
    }

    /// Step until every pending glyph raster on this drawing window has landed
    /// and the window has settled, waiting up to `timeout` of counted time
    /// (kui-frame's [`Counted`]: a stop of the test run counts at most one
    /// poll gap). Returns `true` when no glyph slots remain pending (or when
    /// the window does not draw).
    pub fn wait_for_glyphs(&mut self, timeout: Duration) -> bool {
        let is_settled = |h: &Self| {
            let pending = h
                .core()
                .drawing()
                .map_or(0, |d| d.renderer().counters().glyphs.pending);
            let wants = h
                .core()
                .drawing()
                .is_some_and(|d| d.renderer().wants_glyph_landing());
            pending == 0 && !wants && !h.link_running() && h.armed().is_none()
        };
        let mut waited = Counted::start();
        loop {
            if is_settled(self) {
                return true;
            }
            self.step();
            if is_settled(self) {
                return true;
            }
            if waited.read() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Send the window `event`; the next step delivers it.
    pub fn send(&self, event: WindowEvent) {
        self.driver.send(event);
    }

    /// The display's refresh period changes to `period`: the window gets
    /// `FrameIntervalChanged` at the next step, and the steps from the
    /// last vsync on are `period` apart. Returns that vsync, the new grid's
    /// origin ([`HeadlessLoop::change_period`]).
    pub fn change_period(&mut self, period: Duration) -> Instant {
        self.driver.change_period(period)
    }

    /// The window moves to `display`: it gets `DisplayChanged` at the next
    /// step, and the steps from the last vsync on are its period apart.
    /// Returns that vsync ([`HeadlessLoop::change_display`]).
    pub fn change_display(
        &mut self,
        display: kui_frame::PaceDisplay,
        max_drawable_px: Option<(u32, u32)>,
    ) -> Instant {
        self.driver.change_display(display, max_drawable_px)
    }

    /// The window moves to `display`, whose vsyncs run every `period` from
    /// `phase` after the clock on, whatever `display` reports: a display
    /// with no period hides its grid from the loop until its link ticks. It
    /// gets `DisplayChanged` at the next step. Returns the new grid's first
    /// vsync ([`HeadlessLoop::change_display_on_grid`]).
    ///
    /// # Panics
    ///
    /// When `phase` is zero or over `period`.
    pub fn change_display_on_grid(
        &mut self,
        display: kui_frame::PaceDisplay,
        max_drawable_px: Option<(u32, u32)>,
        period: Duration,
        phase: Duration,
    ) -> Instant {
        self.driver
            .change_display_on_grid(display, max_drawable_px, period, phase)
    }

    /// A paced window's display reaches the glass `depth` refreshes after
    /// the first vsync after a present call from the next frame on
    /// ([`HeadlessLoop::set_glass_depth`]).
    pub fn set_glass_depth(&mut self, depth: u32) {
        self.driver.set_glass_depth(depth);
    }

    /// The glass time of the newest frame presented under a glass depth
    /// ([`Self::set_glass_depth`]: at 0, the first vsync after its present
    /// call), or `None` ([`HeadlessLoop::last_glass`]).
    pub const fn last_glass(&self) -> Option<Instant> {
        self.driver.last_glass()
    }

    /// From the next frame on, each build takes `cost` on the window's
    /// clock: the clock moves on by `cost` after its phases sampled, before
    /// its present call, as the UI and render work of a real frame does,
    /// and the loop measures it as the frame's stage cost. It takes the
    /// window's delta tap ([`CoreWindow::tap`]).
    pub fn charge_builds(&mut self, cost: Duration) {
        let clock = Arc::clone(self.driver.clock());
        self.core_mut().tap(move |_| clock.advance(cost));
    }

    /// A paced window's frames take `gpu` on the GPU from the next present
    /// on ([`HeadlessLoop::set_gpu_time`]).
    pub fn set_gpu_time(&mut self, gpu: Duration) {
        self.driver.set_gpu_time(gpu);
    }

    /// The window loop's reads of its clock so far
    /// ([`HeadlessLoop::clock_reads`], `metrics`).
    #[cfg(feature = "metrics")]
    pub fn clock_reads(&self) -> u64 {
        self.driver.clock_reads()
    }

    /// The OS colour scheme changes to `scheme`, as the main thread
    /// reports it (`F-219`); the next step delivers it.
    pub fn color_scheme(&self, scheme: SystemColorScheme) {
        self.send(WindowEvent::ThemeChanged { scheme });
    }

    /// The OS sends the app `event` (a link with one of its URL schemes,
    /// files to open), as the runner hands it to the owner window after
    /// the host executor's pass; the next step runs the window's
    /// `on_app_event` handlers ([`SetupCx::on_app_event`]) with it, in
    /// order with the input sent before and after it. A window whose setup
    /// registered none runs nothing.
    pub fn app_event(&self, event: AppEvent) {
        self.send(WindowEvent::App(event));
    }

    /// The OS Reduce Motion and Low Power Mode settings change, as the main
    /// thread reports them (`F-219`); the next step delivers them.
    pub fn system_preferences(&self, reduce_motion: bool, low_power: bool) {
        self.send(WindowEvent::SystemPreferencesChanged {
            reduce_motion,
            low_power,
        });
    }

    /// The host read the user's locale facts again and found them changed
    /// (a region, a midnight, a time zone): the next step delivers them, in
    /// order with the input sent before and after. The window applies
    /// `facts` only when its `seq` is past the newest it applied.
    pub fn locale(&self, facts: LocaleFacts) {
        self.send(WindowEvent::LocaleChanged(facts));
    }

    /// The app resigns active (`false`) or becomes active (`true`), as the
    /// main thread reports it; the next step runs the window's
    /// `on_app_active` handlers ([`SetupCx::on_app_active`]) with it, in
    /// order with the input sent before and after. The window starts
    /// taking the app as active, and a state equal to the last runs none.
    pub fn app_active(&self, active: bool) {
        self.send(WindowEvent::AppActiveChanged { active });
    }

    /// The OS input settings change, as the main thread reports them when
    /// the track-click choice's observer reports a change (F-978) or, for
    /// Full Keyboard Access, after a Tab is sent (B-pop2); the next step
    /// delivers them, in order with the input sent before and after.
    pub fn input_preferences(&self, preferences: InputPreferences) {
        self.send(WindowEvent::InputPreferencesChanged(preferences));
    }

    /// One refresh: move the clock to the next vsync, deliver the link's
    /// tick and every deadline the loop arms before the vsync after, and
    /// iterate the loop until it parks after each.
    ///
    /// # Panics
    ///
    /// When the loop ends, does not park, or arms deadlines without end.
    pub fn step(&mut self) -> Step {
        let before = self.counts();
        let allocs = Snapshot::now();
        self.driver.next_refresh();
        self.driver.refresh();
        let allocs = Snapshot::now().since(allocs);
        let after = self.counts();
        Step {
            frames: after.frames - before.frames,
            builds: after.builds - before.builds,
            clean: after.clean - before.clean,
            visits: after.visits.since(before.visits),
            allocs,
        }
    }

    /// The next wake of the window's parked thread by `at`, on a clock
    /// with no refresh ticks (its link is stopped: a covered window, or a
    /// visible one parked on a deadline), and
    /// the loop's iterations until it parks: the reasons pending at it, or
    /// `None` with the clock at `at` ([`HeadlessLoop::wake_once`]).
    ///
    /// # Panics
    ///
    /// When the loop ends or does not park.
    pub fn wake_once(&mut self, at: Instant) -> Option<WakeReason> {
        self.driver.wake_once(at)
    }

    /// [`Self::wake_once`] until nothing wakes the thread by `at`. Returns
    /// the wakes.
    ///
    /// # Panics
    ///
    /// As [`Self::wake_once`], or after a million wakes.
    pub fn run_until(&mut self, at: Instant) -> u32 {
        self.driver.run_until(at)
    }

    /// Frames presented so far. The fake surface acquires a drawable only
    /// to present it, so this is its acquires too.
    pub const fn presents(&self) -> u64 {
        self.driver.presents()
    }

    /// `refreshes` steps, added up.
    pub fn steps(&mut self, refreshes: u32) -> Step {
        let mut sum = Step::default();
        for _ in 0..refreshes {
            sum.add(self.step());
        }
        sum
    }

    /// The window's pixels (B, G, R, A: sRGB-encoded, rows packed) once
    /// every frame so far has drawn. Measurement only: it allocates and
    /// blocks.
    ///
    /// # Panics
    ///
    /// When the window does not draw ([`Env::with_pixels`]).
    pub fn pixels(&self) -> Vec<u8> {
        self.core()
            .drawing()
            .expect("the harness draws only with `Env::with_pixels`")
            .read_pixels()
    }

    /// Step until the window is idle (built at least once, its link
    /// stopped and nothing armed), for at most 16 refreshes. Returns
    /// whether it is.
    pub(super) fn settled(&mut self) -> bool {
        for _ in 0..SETTLE {
            self.step();
            if self.core().builds() > 0 && !self.link_running() && self.armed().is_none() {
                return true;
            }
        }
        false
    }

    fn settle(&mut self) {
        assert!(
            self.settled(),
            "the window did not settle in {SETTLE} refreshes"
        );
    }

    /// The loop's activity state: its focus, cover and OS motion and power
    /// flags.
    pub const fn activity(&self) -> kui_frame::ActivityState {
        self.driver.activity()
    }

    /// The background the window opened on, before its first frame: the
    /// one setup chose ([`SetupCx::set_background`]), which the runner
    /// paints before the window shows, else the env's.
    pub const fn opened_on(&self) -> Option<Color> {
        self.opened_on
    }

    /// The counts a step reads, so far.
    fn counts(&self) -> Step {
        let core = self.core();
        Step {
            frames: self.driver.presents(),
            builds: core.builds(),
            clean: core.clean(),
            visits: core.visits(),
            allocs: Snapshot::default(),
        }
    }
}

impl std::fmt::Debug for Harness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Harness")
            .field("env", &self.env)
            .field("core", self.core())
            .field("presents", &self.driver.presents())
            .finish()
    }
}

fn host_modifiers(mods: CoreModifiers) -> Modifiers {
    Modifiers {
        shift: mods.contains(CoreModifiers::SHIFT),
        control: mods.contains(CoreModifiers::CONTROL),
        alt: mods.contains(CoreModifiers::ALT),
        super_key: mods.contains(CoreModifiers::SUPER),
    }
}

/// What [`CompositeHarness`]'s link was asked.
#[derive(Debug, Default)]
struct CompositeLinkLog {
    running: bool,
    armed: Option<Instant>,
}

/// [`CompositeHarness`]'s link: it records what the loop asks of it.
struct CompositeLink(Arc<Mutex<CompositeLinkLog>>);

impl CompositeLink {
    fn log(&self) -> std::sync::MutexGuard<'_, CompositeLinkLog> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LinkControl for CompositeLink {
    fn start(&self) {
        self.log().running = true;
    }

    fn stop(&self) {
        self.log().running = false;
    }

    fn arm_deadline(&self, at: Instant) {
        self.log().armed = Some(at);
    }

    /// The harness has no link thread, so no hook to run: a paced start is
    /// recorded as its deadline, and the mark is dropped.
    fn arm_frame_start(&self, at: Instant, _start: u64) {
        self.arm_deadline(at);
    }

    fn disarm_deadline(&self) {
        self.log().armed = None;
    }

    fn set_period(&self, _period: Duration) {}
}

/// [`CompositeHarness`]'s clock, the manual one it moves.
struct CompositeClock(Arc<ManualClock>);

impl Clock for CompositeClock {
    fn now(&self) -> Instant {
        self.0.now()
    }
}

/// An offscreen drawable of the retained target's format.
fn offscreen_drawable(shared: &DeviceShared, width: u32, height: u32) -> wgpu::Texture {
    shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kui-app composite harness drawable"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RetainedTarget::FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

/// The readings [`OffscreenSurface`] keeps: a display's depth of frames
/// and more, so a paced window up to depth 6 drops none.
const OFFSCREEN_READINGS: usize = 8;

/// How long an offscreen composite's readback waits, in counted time
/// (kui-frame's `Counted`).
const READBACK_MOST: Duration = Duration::from_mins(1);

/// [`CompositeHarness`]'s surface: each frame is composited onto an
/// offscreen texture through the window's own encode (`Drawable for
/// SurfaceFrame`), submitted through [`DeviceShared::submit`], and its
/// [`wgpu::SubmissionIndex`] handed back ([`Present::take_submission`]), as
/// the window surface does. Each drawable's presented reading arrives one
/// refresh after its present, oldest first; the backgrounds the loop
/// gives it are kept. On a paced window ([`Env::paced`]) a present call is
/// held to its instant and its frame reaches the glass the display's depth
/// of refreshes after the first vsync after it, a refresh after the frame
/// before at the soonest (one frame a refresh, in order), and an acquire
/// can be held ([`CompositeHarness::hold_next_acquire`]).
struct OffscreenSurface {
    shared: Arc<DeviceShared>,
    clock: Arc<ManualClock>,
    period: Duration,
    drawable: wgpu::Texture,
    last_submission: Option<wgpu::SubmissionIndex>,
    next_drawable: u64,
    /// The readings not yet due, a ring from `head`, oldest first.
    readings: [Option<DrawablePresented>; OFFSCREEN_READINGS],
    head: usize,
    len: usize,
    /// The last paced frame's glass.
    last_glass: Option<Instant>,
    backgrounds: Vec<Color>,
    /// On a paced window: the vsyncs' origin and the display's depth.
    paced: Option<(Instant, u32)>,
    /// How long the next acquire waits, in ns, as one does while the
    /// compositor holds every drawable (set from the harness).
    acquire_hold: Arc<AtomicU64>,
}

impl OffscreenSurface {
    fn new(
        shared: Arc<DeviceShared>,
        clock: Arc<ManualClock>,
        period: Duration,
        width: u32,
        height: u32,
    ) -> Self {
        let drawable = offscreen_drawable(&shared, width, height);
        Self {
            shared,
            clock,
            period,
            drawable,
            last_submission: None,
            next_drawable: 1,
            readings: [None; OFFSCREEN_READINGS],
            head: 0,
            len: 0,
            last_glass: None,
            backgrounds: Vec::with_capacity(64),
            paced: None,
            acquire_hold: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Where a frame whose present call was made at `at` is on the glass:
    /// paced, the display's depth of refreshes after the first vsync after
    /// it (a call on a vsync latches at the next), and a refresh after the
    /// frame before at the soonest; else a refresh after it.
    fn glass(&mut self, at: Instant) -> Instant {
        let Some((origin, depth)) = self.paced else {
            return at + self.period;
        };
        let nanos = |span: Duration| u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        let period = nanos(self.period).max(1);
        let vsyncs = nanos(at.saturating_duration_since(origin)) / period + 1;
        let mut glass =
            origin + Duration::from_nanos(vsyncs.saturating_mul(period)) + self.period * depth;
        if let Some(last) = self.last_glass {
            glass = glass.max(last + self.period);
        }
        self.last_glass = Some(glass);
        glass
    }

    /// The drawable's pixels (B, G, R, A, rows packed), once every frame so
    /// far has drawn. It allocates and blocks.
    fn read_pixels(&self) -> Vec<u8> {
        let (width, height) = (self.drawable.width(), self.drawable.height());
        let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.shared.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui-app composite harness readback"),
            size: u64::from(row) * u64::from(height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .shared
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            self.drawable.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            self.drawable.size(),
        );
        let index = self
            .shared
            .submit(encoder.finish())
            .expect("the readback copy is submitted (wgpu submits nothing on a lost device)");
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        // Up to a minute of counted time (kui-frame's `Counted`): a stop of
        // the test run while the copy is in flight counts at most one poll
        // gap, and a copy that never completes still runs it out.
        let mut waited = Counted::start();
        loop {
            match self.shared.wait(&index, Duration::ZERO) {
                Ok(()) => break,
                Err(wgpu::PollError::Timeout) if waited.read() < READBACK_MOST => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("the composite's readback completes: {error}"),
            }
        }
        slice
            .get_mapped_range()
            .expect("the readback is mapped")
            .chunks(row as usize)
            .take(height as usize)
            .flat_map(|line| line[..(width * 4) as usize].iter().copied())
            .collect()
    }
}

impl Present for OffscreenSurface {
    type Target = SurfaceFrame;

    fn acquire(&mut self) -> Result<(), SlotOutcome> {
        let hold = self.acquire_hold.swap(0, Ordering::Relaxed);
        if hold > 0 {
            self.clock.advance(Duration::from_nanos(hold));
        }
        Ok(())
    }

    fn present(
        &mut self,
        _frame_id: Option<u64>,
        call_at: Option<Instant>,
        encode: impl FnOnce(&mut SurfaceFrame),
    ) -> Result<Presentation, SlotOutcome> {
        self.last_submission = None;
        let mut frame = {
            let _wgpu = AllocRegion::Wgpu.enter();
            let encoder =
                self.shared
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kui-app composite harness frame"),
                    });
            SurfaceFrame {
                texture: self.drawable.clone(),
                encoder,
            }
        };
        encode(&mut frame);
        let index = {
            let _wgpu = AllocRegion::Wgpu.enter();
            self.shared.submit(frame.encoder.finish())
        };
        // `None` on a lost device, as the window's own submit (`Submit`).
        self.last_submission = index;
        let submitted = self.clock.now();
        if let Some(call) = call_at.filter(|_| self.paced.is_some()) {
            self.clock.set(call.max(submitted));
        }
        let at = self.clock.now();
        let drawable_id = self.next_drawable;
        self.next_drawable += 1;
        let glass = self.glass(at);
        if self.len < OFFSCREEN_READINGS {
            self.readings[(self.head + self.len) % OFFSCREEN_READINGS] = Some(DrawablePresented {
                drawable_id,
                at: Some(glass),
                discarded: false,
            });
            self.len += 1;
        }
        Ok(Presentation {
            encoded: submitted,
            submitted,
            ready: submitted,
            present_called: at,
            drawable_id: Some(drawable_id),
            gpu_cost: GpuCostSample::Unmeasured,
            gpu_newest: None,
        })
    }

    fn take_submission(&mut self) -> Option<wgpu::SubmissionIndex> {
        self.last_submission.take()
    }

    fn drop_acquired(&mut self) {}

    fn resize(&mut self, width: u32, height: u32) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.drawable = offscreen_drawable(&self.shared, width, height);
    }

    fn frame_latency(&self) -> u32 {
        1
    }

    fn gpu_done(&self) -> &[FrameGpuCost] {
        &[]
    }

    /// The readings due by now, oldest first: the pacer's grid ignores a
    /// presented time older than the last it read.
    fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) {
        let now = self.clock.now();
        while self.len > 0 {
            let slot = &mut self.readings[self.head];
            let Some(reading) = slot.filter(|r| r.at.is_some_and(|at| at <= now)) else {
                return;
            };
            *slot = None;
            self.head = (self.head + 1) % OFFSCREEN_READINGS;
            self.len -= 1;
            each(reading);
        }
    }

    fn set_background(&mut self, color: Color) {
        self.backgrounds.push(color);
    }
}

/// A kui-core window stepped one refresh at a time, as [`Harness`], that
/// draws and composites every frame on the GPU, onto an offscreen texture.
///
/// It runs the product's `WindowLoop<CoreWindow, SurfaceFrame>`: the
/// composite of the retained target and the overlay band
/// ([`UiCore::encode`]), its submission, the index handed to
/// [`UiCore::submitted`] (which fences the band), and the background the
/// loop gives the surface. Only the surface, the link and the clock are
/// fakes, and no window opens. The scheduler's slots time it, as an
/// unpaced window's, or on a paced [`Env`] the pacer (with no GPU times).
///
/// [`UiCore::encode`]: kui_host::app::window_loop::UiCore::encode
/// [`UiCore::submitted`]: kui_host::app::window_loop::UiCore::submitted
pub struct CompositeHarness {
    clock: Arc<ManualClock>,
    link: Arc<Mutex<CompositeLinkLog>>,
    events: WindowEventTx,
    window_loop: WindowLoop<CoreWindow, OffscreenSurface>,
    period: Duration,
    /// The vsync the clock moved to last.
    vsync: Instant,
    /// The surface's next acquire hold, in ns.
    acquire_hold: Arc<AtomicU64>,
}

impl CompositeHarness {
    /// A window of `env` (it always draws: [`Env::pixels`] is not read) on
    /// `config`, its root made by `root`, stepped until it settles after
    /// its first frame.
    ///
    /// # Panics
    ///
    /// When the window does not settle in 16 refreshes.
    pub fn with_root<B: Body>(
        env: Env,
        config: Config,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
    ) -> Self {
        // The frames' stamps count from the timing epoch: take it before
        // the clock's origin.
        kui_frame::timings::timing_epoch();
        let origin = Instant::now();
        let clock = Arc::new(ManualClock::new(origin));
        let link = Arc::new(Mutex::new(CompositeLinkLog::default()));
        let wake = WakeSlot::with_origin(origin);
        let (events, events_rx) = create_window_channel(Arc::clone(&wake) as Arc<dyn QueueWaker>);
        let shared = super::device();
        let mut renderer = crate::renderer_config(&config, super::window_config());
        if let Some(bg) = env.background {
            renderer.clear = clear_colour(bg);
        }
        renderer.clear_slot = env.clear_slot;
        let mut drawing =
            Drawing::with_max_size(&shared, renderer, env.viewport, env.max_drawable_px);
        glyphs::wire(&mut drawing, &wake);
        let mut core = CoreWindow::new_with_appearance(
            env.viewport,
            &wake,
            config,
            env.appearance,
            root,
            Some(drawing),
        )
        .with_max_drawable_px(env.max_drawable_px);
        if let Some(bg) = env.background {
            core = core.with_background(bg);
        }
        let wall = ManualWall::new(Arc::clone(&clock), env.wall);
        core.phases_mut().set_wall_source(Box::new(wall));
        let mut presenter = OffscreenSurface::new(
            shared,
            Arc::clone(&clock),
            env.period,
            env.viewport.width,
            env.viewport.height,
        );
        presenter.paced = env.paced.map(|paced| (origin, paced.depth));
        let acquire_hold = Arc::clone(&presenter.acquire_hold);
        let display = env.paced.map(|paced| PaceDisplay {
            id: 1,
            period_ns: u64::try_from(env.period.as_nanos()).unwrap_or(u64::MAX),
            kind: paced.kind,
        });
        // The runner paints it before the window shows.
        if let Some(color) = core.take_setup_background() {
            presenter.set_background(color);
        }
        let window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core,
                presenter,
                wake,
                events: events_rx,
                link: Box::new(CompositeLink(Arc::clone(&link))),
                period: env.period,
                occluded: false,
                display,
                max_drawable_px: env.max_drawable_px,
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(CompositeClock(Arc::clone(&clock))),
        )
        .with_activity_flags(env.appearance.reduce_motion, env.appearance.low_power);
        let mut harness = Self {
            clock,
            link,
            events,
            window_loop,
            period: env.period,
            vsync: origin,
            acquire_hold,
        };
        harness.settle();
        harness
    }

    /// The window's core.
    pub const fn core(&self) -> &CoreWindow {
        self.window_loop.core()
    }

    /// The window's core, to change.
    pub const fn core_mut(&mut self) -> &mut CoreWindow {
        self.window_loop.core_mut()
    }

    /// The root node.
    pub fn root(&self) -> NodeId {
        self.core().root()
    }

    /// On a paced window, the next acquire waits `hold`, as one does while
    /// the compositor holds every drawable: held past its frame's present
    /// call, the pacer moves the frame (pacing rule 7).
    pub fn hold_next_acquire(&self, hold: Duration) {
        let hold = u64::try_from(hold.as_nanos()).unwrap_or(u64::MAX);
        self.acquire_hold.store(hold, Ordering::Relaxed);
    }

    /// Frames presented onto the offscreen drawable so far.
    pub const fn presents(&self) -> u64 {
        self.window_loop.presenter().next_drawable - 1
    }

    /// The clock's reading.
    pub fn now(&self) -> Instant {
        self.clock.now()
    }

    /// The display's refresh period.
    pub const fn period(&self) -> Duration {
        self.period
    }

    /// The planned present time of a frame the next [`Self::step`] builds
    /// on its tick: the vsync after the one it moves the clock to.
    pub fn next_target(&self) -> Instant {
        self.vsync + self.period * 2
    }

    /// Whether the loop keeps its link running.
    pub fn link_running(&self) -> bool {
        self.link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .running
    }

    /// The deadline the loop armed on its link, if any.
    pub fn armed(&self) -> Option<Instant> {
        self.link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .armed
    }

    /// The loop's activity state: its focus, cover and OS motion and power
    /// flags.
    pub const fn activity(&self) -> kui_frame::ActivityState {
        self.window_loop.activity()
    }

    /// The backgrounds the loop gave the surface so far.
    pub fn surface_backgrounds(&self) -> &[Color] {
        &self.window_loop.presenter().backgrounds
    }

    /// The offscreen drawable's pixels (B, G, R, A, rows packed): the last
    /// composite. Measurement only: it allocates and blocks.
    pub fn composited_pixels(&self) -> Vec<u8> {
        self.window_loop.presenter().read_pixels()
    }

    /// Send the window `event`, as the main thread does.
    ///
    /// # Panics
    ///
    /// When the window's channel refuses it.
    pub fn send(&self, event: WindowEvent) {
        assert!(
            self.events.send(event).is_ok(),
            "the window's channel refused an event"
        );
    }

    /// The OS sends the app `event`, as [`Harness::app_event`] does.
    ///
    /// # Panics
    ///
    /// When the window's channel refuses it.
    pub fn app_event(&self, event: AppEvent) {
        self.send(WindowEvent::App(event));
    }

    /// Send a pointer move to (`x`, `y`), stamped with the clock's reading.
    pub fn pointer_move(&self, x: f32, y: f32) {
        let now = self.clock.now();
        self.send(WindowEvent::Input(InputEvent::MouseMoved {
            x,
            y,
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    }

    /// Change the window outside a frame through a lease, then wake the
    /// loop, as a lease taken on its thread does.
    pub fn edit<R>(&mut self, edit: impl FnOnce(&mut Lease<'_>) -> R) -> R {
        let result = edit(&mut self.window_loop.core_mut().lease());
        self.window_loop.wake().signal(WakeReason::REBUILD);
        result
    }

    /// One refresh: move the clock to the next vsync, deliver the link's
    /// tick and every deadline the loop arms before the vsync after, and
    /// iterate the loop until it parks after each.
    ///
    /// # Panics
    ///
    /// When the loop ends, does not park, or arms deadlines without end.
    pub fn step(&mut self) -> Step {
        let before = self.counts();
        let allocs = Snapshot::now();
        self.vsync += self.period;
        // A paced present call held past the vsync keeps the clock there.
        self.clock.set(self.vsync.max(self.clock.now()));
        self.window_loop.wake().tick(LinkTick {
            timestamp: self.vsync,
            target: self.vsync + self.period,
            period: self.period,
            native_period: self.period,
        });
        self.drain_loop();
        let next = self.vsync + self.period;
        for _ in 0..8 {
            let due = {
                let mut log = self.link.lock().unwrap_or_else(PoisonError::into_inner);
                let at = log.armed.filter(|at| *at < next);
                if at.is_some() {
                    log.armed = None;
                }
                at
            };
            let Some(at) = due else {
                break;
            };
            self.clock.set(at.max(self.clock.now()));
            self.window_loop.wake().deadline(at);
            self.drain_loop();
        }
        let allocs = Snapshot::now().since(allocs);
        let after = self.counts();
        Step {
            frames: after.frames - before.frames,
            builds: after.builds - before.builds,
            clean: after.clean - before.clean,
            visits: after.visits.since(before.visits),
            allocs,
        }
    }

    /// `refreshes` steps, added up.
    pub fn steps(&mut self, refreshes: u32) -> Step {
        let mut sum = Step::default();
        for _ in 0..refreshes {
            sum.add(self.step());
        }
        sum
    }

    /// Iterate until the loop parks.
    fn drain_loop(&mut self) {
        for _ in 0..16 {
            match self.window_loop.iterate() {
                Iteration::Park => return,
                Iteration::Again => {}
                Iteration::End => panic!("the window loop ended"),
            }
        }
        panic!("the window loop did not park");
    }

    /// Step until the window is idle: built at least once, its link stopped
    /// and nothing armed.
    fn settle(&mut self) {
        for _ in 0..SETTLE {
            self.step();
            if self.core().builds() > 0 && !self.link_running() && self.armed().is_none() {
                return;
            }
        }
        panic!("the window did not settle in {SETTLE} refreshes");
    }

    /// The counts a step reads, so far.
    fn counts(&self) -> Step {
        let core = self.core();
        Step {
            frames: self.presents(),
            builds: core.builds(),
            clean: core.clean(),
            visits: core.visits(),
            allocs: Snapshot::default(),
        }
    }
}

impl std::fmt::Debug for CompositeHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompositeHarness")
            .field("core", self.core())
            .field("presents", &self.presents())
            .finish()
    }
}
