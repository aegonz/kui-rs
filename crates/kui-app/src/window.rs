//! The UI core of a kui-core window: [`CoreWindow`].

use std::borrow::Cow;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kui_core::anim::MotionMode;
use kui_core::cells::{Changes, Feed};
use kui_core::host::HostJob;
use kui_core::input::{self, BlurCause, Input, Pending, Point, Stamp, Text, TextInput, WheelPhase};
use kui_core::node::{NodeId, NodeTable};
use kui_core::phase::{Body, Config, Lease, Phases, RememberHandOff};
use kui_core::visits::Visits;
#[cfg(feature = "metrics")]
use kui_frame::PaceCounts;
use kui_frame::timings::{FrameTimings, FullRenderReason, RenderOutcome, timing_epoch};
use kui_frame::{ControlFlow, PaceReading, PaceStart, Pacer, SlotOutcome, SystemClock};
use kui_host::app::app_events::AppEvent;
use kui_host::app::host_calls::{HostCallCell, HostCalls};
use kui_host::app::ime_slot::ImeSlotTx;
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_host::app::window_loop::{BuildOutcome, FrameContext, UiCore};
use kui_host::event::{PointerMomentumPhase, WheelSequenceId, WheelSequenceKind, WindowEvent};
use kui_host::input::{
    EventTimestamp, FocusLossCause, InputEvent, KeyboardEvent, MouseButton, PointerGestureEvent,
    PointerSignalEvent, ScrollDelta, TextInputEvent,
};
use kui_host::window::{SystemAppearance, SystemColorScheme};
use kui_locale::LocaleChange;
use kui_records::{DeltaCapacity, FrameDelta, PresentTime};
use kui_render::WindowConfig;
use kui_types::{Color, Remembered};
use winit::window::CursorIcon;

use crate::drawing::{Drawable, Drawing, Drawn, Present};
use crate::wall::SystemWall;

/// Frames in a row a window asks for while its renderer asks for FULL.
///
/// Past them it asks for none until a frame applies with no request, so a
/// renderer that never settles costs no frame every refresh.
pub const RESYNC_ASKS: u32 = 3;

/// The frame's records, sized from `config`.
///
/// A frame of the nodes and rows it holds writes into them without
/// growing: a segment write and two runs a node (FULL writes every
/// segment), a row write a row and an origin row a node, an order edit or
/// removal a node, and an index past every node and row. The arena starts
/// at 64 KiB and keeps what a frame grows it to.
pub fn delta_capacity(config: &Config) -> DeltaCapacity {
    DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: config.nodes,
        runs: 2 * config.nodes,
        edits: config.nodes + config.rows,
        ids: config.nodes + config.rows,
    }
}

/// `base` with room for `config`'s window.
///
/// A segment index a node, and a resolved row each of the table's rows
/// and origin rows (kui-render drops a row past `max_rows`).
pub fn renderer_config(config: &Config, base: WindowConfig) -> WindowConfig {
    let nodes = u32::try_from(config.nodes).unwrap_or(u32::MAX);
    let rows = u32::try_from(config.rows).unwrap_or(u32::MAX);
    WindowConfig {
        max_segments: base.max_segments.max(nodes),
        max_rows: base.max_rows.max(rows.saturating_add(nodes)),
        ..base
    }
}

/// A window's drawable size in device pixels, and its device pixels per
/// point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Device pixels across.
    pub width: u32,
    /// Device pixels down.
    pub height: u32,
    /// Device pixels per point.
    pub scale: f32,
}

/// Where a window's remembered values go for its session to save: the
/// hand-off its session's pull drains on the save thread, and the session
/// store's change mark (it saves after its debounce). The window copies
/// into the hand-off at the end of each step that changed a value.
#[cfg_attr(
    not(any(feature = "session", feature = "testing")),
    allow(
        dead_code,
        reason = "made by the session's run and the harness only: without either, no window has one"
    )
)]
pub(crate) struct RememberShare {
    pub(crate) hand_off: Arc<Mutex<RememberHandOff>>,
    pub(crate) changed: Box<dyn Fn() + Send>,
}

impl std::fmt::Debug for RememberShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RememberShare").finish_non_exhaustive()
    }
}

/// The remembered values the last run saved for a window, given to its
/// table before its setup claims any ([`Lease::restore_remembered`]): each
/// value's key, sub-index, value and last claim.
#[derive(Clone, Debug, Default)]
pub(crate) struct Restored {
    pub(crate) values: Vec<(Cow<'static, str>, u16, Remembered, u32)>,
}

impl Restored {
    /// The values into `lease`'s window: before its setup's first claim.
    /// None makes no table.
    pub(crate) fn restore(self, lease: &mut Lease<'_>) {
        lease.restore_remembered(self.values);
    }
}

/// A kui-core window's UI core. See the crate doc.
pub struct CoreWindow {
    phases: Phases,
    delta: FrameDelta,
    viewport: Viewport,
    /// The screen's maximum drawable size in device pixels, supplied at open
    /// and updated on [`WindowEvent::DisplayChanged`].
    max_drawable_px: Option<(u32, u32)>,
    drawing: Option<Drawing>,
    /// The next frame writes everything: no shown frame yet, or the
    /// renderer asked for a FULL delta and no shown frame has answered.
    full: bool,
    /// The renderer asked for a FULL delta: the loop is asked for one
    /// frame ([`UiCore::next_wake`]).
    resync: bool,
    /// Frames in a row whose apply or render asked for a FULL delta.
    resync_run: u32,
    /// The loop asked for a frame the phases know nothing of (a redraw, a
    /// resize, an un-occlusion, a failed acquire's retry): the next build
    /// presents the retained target even when it shows nothing new.
    repaint_owed: bool,
    /// The input waiting for the next produce point.
    pending: Pending,
    /// The trackpad sequence kui-core holds open: the last wheel it was
    /// given of that sequence did not end it ([`WheelPhase::ends`]).
    wheel_open: Option<WheelSequenceId>,
    /// The window is covered: the loop builds no frame, so input is
    /// dispatched as it arrives.
    occluded: bool,
    /// The cover as the wakers on the writers' threads see it
    /// ([`Self::new`]).
    cover: Arc<Cover>,
    /// The last build's clock sample: the hover re-test after its present
    /// runs at it.
    now: Instant,
    /// The process's timing epoch ([`timing_epoch`]), read once at open: a
    /// frame's planned present time in host nanoseconds is its offset from
    /// it, with no `OnceLock` load a frame.
    epoch: Instant,
    /// The last build's sample time: when it is expected on the glass, the
    /// pacer's glass estimate when paced (F-449), else the scheduler slot's
    /// target, never earlier than the one before, and raised to the moved
    /// estimate when the pacer moves the frame after its build
    /// ([`UiCore::replanned`]). The build samples every animation at it and
    /// stamps its delta with it.
    target: Instant,
    /// The device was lost, as the last frame read it:
    /// [`UiCore::next_wake`] reads this, not the device's atomic flag. A loss
    /// while idle costs one build, which finds it.
    device_lost: bool,
    builds: u64,
    clean: u64,
    /// Composite-only presents emitted for an overflowed delta that carried a
    /// resize (`r4-design.md:62`): the last drawn extent stayed at the top left
    /// and the new edge strips were filled with the window's background.
    overflow_resize_presents: u64,
    /// Ingest-only steps while covered, and the events and keys they
    /// applied.
    ingests: u64,
    ingested: u64,
    /// Where the cursor and the runtime background go to the host, when
    /// it has one, and the host requests app code started (the hand-off,
    /// [`Self::hand_off_jobs`]).
    host_calls: Option<Arc<HostCallCell>>,
    /// Where the window's remembered values go for its session to save,
    /// when it has one ([`Self::with_remembered`]).
    remembered: Option<RememberShare>,
    /// The hand-off's buffer: the outbox's take swaps into it and the
    /// cell's hand-off drains it, so both keep their capacity and a steady
    /// stream of requests allocates nothing here.
    host_jobs: Vec<HostJob>,
    /// The OS appearance and motion and power preferences, as the host last
    /// reported them (`F-219`).
    appearance: SystemAppearance,
    /// The app's handlers for a change of [`Self::appearance`], composed in
    /// registration order ([`SetupCx::on_appearance`]).
    on_appearance: Option<AppearanceHandler>,
    /// The app's handlers for a change of the window's locale facts,
    /// composed in registration order ([`SetupCx::on_locale`]).
    on_locale: Option<LocaleHandler>,
    /// The app's close handlers, in registration order, run once as the
    /// loop ends ([`SetupCx::on_close`]).
    on_close: Vec<CloseHandler>,
    /// The app's handlers for an app event, composed in registration order
    /// ([`SetupCx::on_app_event`]).
    on_app_event: Option<AppEventHandler>,
    /// Whether the app is active, as the host last reported it; active
    /// until it reports otherwise.
    app_active: bool,
    /// The app's handlers for a change of [`Self::app_active`], composed in
    /// registration order ([`SetupCx::on_app_active`]).
    on_app_active: Option<AppActiveHandler>,
    /// The window's background colour as the host shows it (`F-219`), kept
    /// so an unchanged one makes no call.
    background: Option<Color>,
    /// A background colour the host has not been given yet: the native
    /// window's and the surface layer's ([`UiCore::take_background`]).
    pending_surface_background: Option<Color>,
    /// The clear slot's newest colour (`F-350`), held while a palette fade
    /// moves it: the host gets it once, when the palette stops moving. It
    /// waits for every live fade, the clear slot's or not
    /// ([`Phases::palette_fading`]).
    clear_background: Option<Color>,
    /// The background setup chose ([`SetupCx::set_background`]), until the
    /// runner takes it ([`Self::take_setup_background`]).
    setup_background: Option<Color>,
    /// The text inputs the core had dropped at the last dispatch
    /// ([`Phases::text_dropped`]).
    text_dropped: u64,
    /// Where the host's text client reads the focused text's state, when
    /// the host has one ([`Phases::take_ime`]).
    ime: Option<ImeSlotTx>,
    /// The last store was made covered, with no measured rects: the
    /// uncover owes one with them.
    ime_unmeasured: bool,
    /// Whether the last store had a text focus, and its barrier: what the
    /// next store's wake is judged by.
    ime_was: (bool, u64),
    /// A store's wake is owed to the host ([`Self::wake_ime`]).
    ime_wake_owed: bool,
    /// Present calls made (`metrics`).
    #[cfg(feature = "metrics")]
    presents: u64,
    /// Pacer replans received (`metrics`).
    #[cfg(feature = "metrics")]
    replans: u64,
    /// Most recent frame id moved by the pacer (`metrics`).
    #[cfg(feature = "metrics")]
    last_replanned_frame: Option<u64>,
    /// The counts other threads read (`metrics`).
    #[cfg(feature = "metrics")]
    counts: Arc<WindowCounts>,
    /// Per-frame timings hub handed to `WindowLoop::with_timings` (`metrics`).
    #[cfg(feature = "metrics")]
    timings: Option<Arc<kui_host::metrics::window_timings::WindowTimings>>,
    /// UI-thread hooks around [`UiCore::build`] and [`UiCore::presented_call`] (`metrics`).
    #[cfg(feature = "metrics")]
    probe: Option<FrameProbe>,
    /// Frames whose delta is marked overflowed after publish, as a fold
    /// past its budget marks it (a test plants them).
    #[cfg(feature = "testing")]
    overflows: u32,
    /// Called with each frame's delta after publish (a test's drawing
    /// side).
    #[cfg(feature = "testing")]
    tap: Option<Box<Tap>>,
    /// Composites whose band draws were fenced on their submission
    /// ([`UiCore::submitted`]).
    #[cfg(feature = "testing")]
    band_submissions: u64,
}

/// A window's counts, read from any thread while it runs (`metrics`).
///
/// Its loop's wakes, builds, frames, ingest steps and pacer replans, for a
/// probe or an example that watches a window on screen, with `metrics` only.
/// The builds, frames, ingests and replans are relaxed stores of the UI
/// thread's own counts (it is their one writer); the wakes, a relaxed add.
#[cfg(feature = "metrics")]
#[derive(Debug)]
pub struct WindowCounts {
    wake: Arc<WakeSlot>,
    builds: std::sync::atomic::AtomicU64,
    frames: std::sync::atomic::AtomicU64,
    ingests: std::sync::atomic::AtomicU64,
    replans: std::sync::atomic::AtomicU64,
    staged: std::sync::atomic::AtomicU64,
    upload_waits: std::sync::atomic::AtomicU64,
}

#[cfg(feature = "metrics")]
impl WindowCounts {
    /// A window's counts, all zero, beside its loop's `wake` slot.
    fn shared(wake: &Arc<WakeSlot>) -> Arc<Self> {
        Arc::new(Self {
            wake: Arc::clone(wake),
            builds: std::sync::atomic::AtomicU64::new(0),
            frames: std::sync::atomic::AtomicU64::new(0),
            ingests: std::sync::atomic::AtomicU64::new(0),
            replans: std::sync::atomic::AtomicU64::new(0),
            staged: std::sync::atomic::AtomicU64::new(0),
            upload_waits: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// The window loop's wakes so far ([`WakeSlot::wakes`]).
    pub fn wakes(&self) -> u64 {
        self.wake.wakes()
    }

    /// Frames built so far ([`CoreWindow::builds`]).
    pub fn builds(&self) -> u64 {
        self.builds.load(Ordering::Relaxed)
    }

    /// Frames presented: present calls the loop made, after a drawable was
    /// acquired. A build that presents nothing (a clean one) or whose
    /// acquire or present failed is not one.
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Ingest-only steps while covered ([`CoreWindow::ingests`]).
    pub fn ingests(&self) -> u64 {
        self.ingests.load(Ordering::Relaxed)
    }

    /// Frames moved by the pacer to a later refresh target after build
    /// ([`UiCore::replanned`]).
    pub fn replans(&self) -> u64 {
        self.replans.load(Ordering::Relaxed)
    }

    /// Frames whose writes were staged, the frame before them still on the
    /// GPU, and not made in place ([`kui_render::UploadStats::frames_staged`]).
    pub fn staged(&self) -> u64 {
        self.staged.load(Ordering::Relaxed)
    }

    /// Times a write waited for the GPU, for its staging region or for
    /// room ([`kui_render::UploadStats`]'s `ring_waits` and `upload_waits`).
    pub fn upload_waits(&self) -> u64 {
        self.upload_waits.load(Ordering::Relaxed)
    }
}

/// Callback run on the UI thread at the start of each frame build (`metrics`).
///
/// Arguments are `(lease, frame_id, initial_target_ns, sample_ns, visits)`: a
/// mutable lease on the window, the frame id, the frame's initial planned
/// target refresh stamp in nanoseconds (before any pacer replan: the refresh
/// a paced frame's present call is aimed at), the stamp its animations sample
/// at (a paced frame's glass estimate, F-449; the target elsewhere; never
/// before the last build's), and the cumulative visits before the build.
///
/// Intended for measurement examples and harnesses only, not application logic.
#[cfg(feature = "metrics")]
pub type BeforeBuildFn = Box<dyn FnMut(&mut Lease<'_>, u64, u64, u64, Visits) + Send>;

/// Callback run on the UI thread right after each frame build finishes (`metrics`).
///
/// Arguments are `(frame_id, visits, present)`.
#[cfg(feature = "metrics")]
pub type AfterBuildFn = Box<dyn FnMut(u64, Visits, bool) + Send>;

/// Callback run on the UI thread right after a frame's present call returns
/// and hover re-testing finishes (`metrics`).
///
/// Arguments are `(frame_id, replanned)`, where `replanned` is `true` if the
/// pacer moved this frame to a later refresh target after build.
#[cfg(feature = "metrics")]
pub type AfterPresentFn = Box<dyn FnMut(u64, bool) + Send>;

/// Callback run on the UI thread right after [`AfterPresentFn`] (`metrics`).
///
/// Its argument is the frame's records up to its present call: the stage
/// stamps from `ProduceStart` to `PresentCalled`, the link slot and the
/// target.
#[cfg(feature = "metrics")]
pub type FrameRecordFn = Box<dyn FnMut(&FrameTimings) + Send>;

/// Callback run on the UI thread each time a paced window's pacer reads a
/// frame's presented time (`metrics`; kui-host's [`UiCore::paced`]).
///
/// Arguments are `(frame_id, reading, counts)`: the frame the pacer read, its
/// reading (`None` for a frame with no presented time, or planned before the
/// pacer's grid had an anchor), and the pacer's counts after it
/// ([`PaceCounts`]). What the counts gained since the last call is what that
/// reading decided (a skip, a probe, a floor rise or its check), plus what
/// the frames started since did (late-wake replans, drawables kept or
/// overrun).
#[cfg(feature = "metrics")]
pub type PacedFn = Box<dyn FnMut(u64, Option<PaceReading>, PaceCounts) + Send>;

/// UI-thread callbacks invoked around [`CoreWindow`]'s frame build and present
/// (`metrics`).
///
/// Installed before the UI thread starts ([`CoreWindow::set_frame_probe`]), so
/// an on-screen measurement example or harness can drive a lease action and
/// read per-thread counters across the full UI-thread frame path without
/// affecting non-`metrics` builds. Intended for measurement examples and
/// harnesses only.
#[cfg(feature = "metrics")]
pub struct FrameProbe {
    /// Runs on the UI thread at the start of each build, before input dispatch
    /// and `Phases::frame`, with a lease on the window (for measurement
    /// examples and harnesses only), the frame id, the initial planned target
    /// refresh stamp in ns, the stamp the build samples at, and the
    /// cumulative visits before the build.
    pub before: BeforeBuildFn,
    /// Runs on the UI thread right after `CoreWindow::frame` finishes (phases,
    /// renderer apply and render, and delta reset), with the frame id, the
    /// cumulative visits after the build and whether the frame will present.
    pub after: AfterBuildFn,
    /// Optional callback run on the UI thread at the end of
    /// [`UiCore::presented_call`] (after `acquire`, `encode`, `present`, and
    /// hover re-testing finish), with the frame id and whether the pacer
    /// replanned the frame.
    pub presented: Option<AfterPresentFn>,
    /// Optional callback run on the UI thread right after `presented`, with
    /// the frame's records (a measurement's stage split).
    pub timings: Option<FrameRecordFn>,
    /// Optional callback run on the UI thread each time the pacer reads a
    /// paced frame's presented time ([`UiCore::paced`]), with the frame id,
    /// the pacer's reading and its counts after it.
    pub paced: Option<PacedFn>,
}

/// kui-core's cursor in winit's names.
const fn cursor(icon: input::CursorIcon) -> CursorIcon {
    match icon {
        input::CursorIcon::Default => CursorIcon::Default,
        input::CursorIcon::Pointer => CursorIcon::Pointer,
        input::CursorIcon::Text => CursorIcon::Text,
        input::CursorIcon::Crosshair => CursorIcon::Crosshair,
        input::CursorIcon::Move => CursorIcon::Move,
        input::CursorIcon::Grab => CursorIcon::Grab,
        input::CursorIcon::Grabbing => CursorIcon::Grabbing,
        input::CursorIcon::NotAllowed => CursorIcon::NotAllowed,
        input::CursorIcon::Wait => CursorIcon::Wait,
        input::CursorIcon::Progress => CursorIcon::Progress,
        input::CursorIcon::ColResize => CursorIcon::ColResize,
        input::CursorIcon::RowResize => CursorIcon::RowResize,
        input::CursorIcon::EwResize => CursorIcon::EwResize,
        input::CursorIcon::NsResize => CursorIcon::NsResize,
        input::CursorIcon::NeswResize => CursorIcon::NeswResize,
        input::CursorIcon::NwseResize => CursorIcon::NwseResize,
        input::CursorIcon::ZoomIn => CursorIcon::ZoomIn,
        input::CursorIcon::ZoomOut => CursorIcon::ZoomOut,
    }
}

/// A host button in kui-core's vocabulary.
const fn button(button: MouseButton) -> input::Button {
    match button {
        MouseButton::Left => input::Button::Primary,
        MouseButton::Right => input::Button::Secondary,
        MouseButton::Middle => input::Button::Middle,
        MouseButton::Back => input::Button::Back,
        MouseButton::Forward => input::Button::Forward,
        MouseButton::Other(id) => input::Button::Other(id),
    }
}

/// Host modifiers in kui-core's vocabulary.
fn modifiers(held: kui_host::input::Modifiers) -> input::Modifiers {
    let mut out = input::Modifiers::NONE;
    for (on, modifier) in [
        (held.shift, input::Modifiers::SHIFT),
        (held.control, input::Modifiers::CONTROL),
        (held.alt, input::Modifiers::ALT),
        (held.super_key, input::Modifiers::SUPER),
    ] {
        if on {
            out |= modifier;
        }
    }
    out
}

/// A host key in kui-core's vocabulary: a named key is kui-types' one in
/// both.
const fn key(key: &kui_host::input::Key) -> input::Key {
    match *key {
        kui_host::input::Key::Character(c) => input::Key::Character(c),
        kui_host::input::Key::Named(named) => input::Key::Named(named),
        kui_host::input::Key::Unidentified => input::Key::Unidentified,
    }
}

const fn stamp(timestamp: &EventTimestamp) -> Stamp {
    Stamp {
        os: timestamp.instant,
        received: timestamp.received,
    }
}

/// Points the content moves for one line of a wheel's scroll.
const LINE: f32 = 40.0;

/// A scroll's delta in points: lines by [`LINE`], pixels as they are
/// (logical already).
fn scrolled(delta: ScrollDelta) -> Point {
    match delta {
        ScrollDelta::Lines { x, y } => Point::new(x * LINE, y * LINE),
        #[allow(clippy::cast_possible_truncation)]
        ScrollDelta::Pixels { x, y } => Point::new(x as f32, y as f32),
    }
}

/// A trackpad's direct scroll in kui-core's vocabulary: its pan, by its
/// phase. Its zoom is not a scroll and is left out.
fn panned(gesture: &PointerGestureEvent) -> Option<Input> {
    let (delta, phase, timestamp) = match gesture {
        PointerGestureEvent::PanZoomStart { timestamp, .. } => {
            (Point::ZERO, WheelPhase::Began, timestamp)
        }
        PointerGestureEvent::PanZoomUpdate {
            pan_delta: (x, y),
            timestamp,
            ..
        } => (Point::new(*x, *y), WheelPhase::Changed, timestamp),
        PointerGestureEvent::PanZoomEnd { timestamp, .. } => {
            (Point::ZERO, WheelPhase::Ended, timestamp)
        }
        PointerGestureEvent::PanZoomCancel { timestamp, .. } => {
            (Point::ZERO, WheelPhase::Cancelled, timestamp)
        }
        _ => return None,
    };
    Some(Input::Wheel {
        delta,
        phase,
        stamp: stamp(timestamp),
    })
}

/// A wheel click, a trackpad scroll or its momentum, in kui-core's
/// vocabulary.
fn wheel(event: &WindowEvent) -> Option<Input> {
    let (signal, phase) = match event {
        WindowEvent::PointerSignal(signal) => (signal, WheelPhase::None),
        WindowEvent::WheelSequence(sequence) => match &sequence.kind {
            WheelSequenceKind::Direct(gesture) => return panned(gesture),
            WheelSequenceKind::Momentum(momentum) => {
                let phase = match momentum.phase {
                    PointerMomentumPhase::Start => WheelPhase::MomentumBegan,
                    PointerMomentumPhase::Update => WheelPhase::Momentum,
                    PointerMomentumPhase::End => WheelPhase::MomentumEnded,
                    PointerMomentumPhase::Cancel => WheelPhase::Cancelled,
                };
                (&momentum.signal, phase)
            }
        },
        _ => return None,
    };
    match signal {
        PointerSignalEvent::Scroll {
            delta, timestamp, ..
        } => Some(Input::Wheel {
            delta: scrolled(*delta),
            phase,
            stamp: stamp(timestamp),
        }),
        _ => None,
    }
}

/// Where key went when the window lost it, in kui-core's vocabulary. The
/// host tags a loss to the window's own sheet; the app's panels are not
/// told apart yet (F-840), so a pop-up that stays open for them closes
/// too often, never too rarely.
const fn blur_cause(cause: FocusLossCause) -> BlurCause {
    match cause {
        FocusLossCause::OwnSheet => BlurCause::OwnSheet,
        FocusLossCause::OwnPanel => BlurCause::OwnPanel,
        FocusLossCause::Elsewhere => BlurCause::Elsewhere,
    }
}

/// Push the pointer or key input `event` carries into `pending`, in
/// kui-core's vocabulary; false for any other event (the wheel's are
/// [`wheel`]'s).
#[expect(
    clippy::too_many_lines,
    reason = "one arm per host input, each in the core's vocabulary"
)]
fn translate(event: &InputEvent, pending: &mut Pending) -> bool {
    let input = match event {
        InputEvent::MouseMoved { x, y, timestamp } => Input::Move {
            at: Point::new(*x, *y),
            stamp: stamp(timestamp),
        },
        &InputEvent::MouseButton {
            button: which,
            pressed,
            modifiers: held,
            x,
            y,
            ref timestamp,
        } => {
            let (button, at, modifiers, stamp) = (
                button(which),
                Point::new(x, y),
                modifiers(held),
                stamp(timestamp),
            );
            if pressed {
                Input::Down {
                    button,
                    at,
                    modifiers,
                    stamp,
                }
            } else {
                Input::Up {
                    button,
                    at,
                    modifiers,
                    stamp,
                }
            }
        }
        InputEvent::MouseLeft { timestamp } => Input::Leave {
            stamp: stamp(timestamp),
        },
        InputEvent::PointerCaptureLost { timestamp } => Input::Cancel {
            stamp: stamp(timestamp),
        },
        InputEvent::WindowFocusLost { cause, timestamp } => Input::Blur {
            stamp: stamp(timestamp),
            cause: blur_cause(*cause),
        },
        InputEvent::Command {
            command,
            text,
            seen,
            repeat,
            timestamp,
        } => Input::Command {
            command: *command,
            text: pending.text(text),
            seen: *seen,
            repeat: *repeat,
            stamp: stamp(timestamp),
        },
        InputEvent::MenuTook { timestamp } => Input::MenuTook {
            stamp: stamp(timestamp),
        },
        InputEvent::Text {
            input,
            entry,
            typed,
            timestamp,
        } => Input::Text {
            input: match input {
                TextInputEvent::Insert { text, replace } => TextInput::Insert {
                    text: pending.text(text),
                    typed: typed.map(modifiers),
                    replace: *replace,
                },
                TextInputEvent::Mark {
                    text,
                    selected,
                    replace,
                } => TextInput::Mark {
                    text: pending.text(text),
                    selected: *selected,
                    replace: *replace,
                },
                TextInputEvent::Unmark => TextInput::Unmark,
                TextInputEvent::Command(command) => TextInput::Command(*command),
                _ => return false,
            },
            entry: {
                debug_assert_ne!(entry.seq, 0, "a text input reached the core unnumbered");
                *entry
            },
            stamp: stamp(timestamp),
        },
        InputEvent::Keyboard { event, timestamp } => match event {
            KeyboardEvent::Pressed {
                key: which,
                physical_key,
                modifiers: held,
                repeat,
                text,
                command,
            } => Input::Key {
                key: key(which),
                code: physical_key.key_code(),
                pressed: true,
                repeat: *repeat,
                modifiers: modifiers(*held),
                text: pending.text(text.as_deref().unwrap_or_default()),
                command: *command,
                stamp: stamp(timestamp),
            },
            KeyboardEvent::Released {
                key: which,
                physical_key,
                modifiers: held,
            } => Input::Key {
                key: key(which),
                code: physical_key.key_code(),
                pressed: false,
                repeat: false,
                modifiers: modifiers(*held),
                text: Text::EMPTY,
                command: None,
                stamp: stamp(timestamp),
            },
            KeyboardEvent::ModifiersChanged { modifiers: held } => Input::Modifiers {
                modifiers: modifiers(*held),
                stamp: stamp(timestamp),
            },
        },
        _ => return false,
    };
    pending.push(input);
    true
}

/// [`unrooted_for_window`] at the window's opening viewport and motion cap,
/// holding the OS's locale facts the window opens with (`facts`), so setup
/// reads them.
fn unrooted_opening(
    config: Config,
    wake: &Arc<WakeSlot>,
    cover: &Arc<Cover>,
    viewport: Viewport,
    appearance: SystemAppearance,
    facts: Option<&kui_locale::LocaleFacts>,
) -> kui_core::phase::Unrooted {
    let mut unrooted = unrooted_for_window(config, wake, cover);
    unrooted.set_viewport(viewport.width, viewport.height, viewport.scale);
    unrooted.set_motion_cap(os_motion_cap(appearance));
    if let Some(facts) = facts {
        unrooted.set_facts(facts);
    }
    unrooted
}

/// Build the window's unrooted phases wired to its paint/feed wake closures.
fn unrooted_for_window(
    config: Config,
    wake: &Arc<WakeSlot>,
    cover: &Arc<Cover>,
) -> kui_core::phase::Unrooted {
    let (paint_wake, feed_wake) = (Arc::clone(wake), Arc::clone(wake));
    let (paint_cover, feed_cover) = (Arc::clone(cover), Arc::clone(cover));
    // Visible, a cell write is new paint until the scheduler reads the
    // demand class (`Phases::pending_class`), and a feed's wakes add
    // nothing: the frames take it. Covered, the scheduler ingests feed
    // data alone: a cell's write wakes nothing (the exposure frame
    // reads its value), the first feed data since the last ingest, from
    // any feed, wakes the window once (`WAITING`), and an inbox filling up
    // at once (`FILLING`). The loads are relaxed. A write that races the
    // cover may wake for nothing, or skip a `WAITING` for data the cover's
    // ingest takes: that ingest follows the store and takes each
    // feed's lock, so every write after it sees the cover. Exposure
    // clears the flag through `Changes::uncover`, so a write that races
    // it and still sees the cover set the summary before the exposure
    // frame's drain, which takes it (`set_occluded`).
    Phases::unrooted(
        config,
        move || {
            if !paint_cover.covered.load(Ordering::Relaxed) {
                paint_wake.signal(WakeReason::PAINT);
            }
        },
        move |data| {
            if !feed_cover.covered.load(Ordering::Relaxed) {
                return;
            }
            match data {
                Feed::Waiting => {
                    if !feed_cover.fed.swap(true, Ordering::AcqRel) {
                        feed_wake.signal(WakeReason::WAITING);
                    }
                }
                Feed::Filling => feed_wake.signal(WakeReason::FILLING),
            }
        },
    )
}

/// A window's cover, as its writers' wakers see it (`CoreWindow::new`).
#[derive(Default)]
struct Cover {
    /// The window is covered.
    covered: AtomicBool,
    /// Covered: a feed's data has woken the window since its last ingest,
    /// so no other feed's does.
    fed: AtomicBool,
}

/// A frame's delta, seen after publish ([`CoreWindow::tap`]).
#[cfg(feature = "testing")]
pub(crate) type Tap = dyn FnMut(&FrameDelta) + Send;

/// The OS cap on a window's [`MotionMode`] (`F-219`):
/// Reduce Motion caps it at [`MotionMode::Off`]; Low Power Mode is the same
/// rule as mains power, no cap (the OS may lower the display's own rate).
/// The core keeps the app's own request beside it and runs the stricter
/// ([`Phases::set_motion_cap`]).
const fn os_motion_cap(appearance: SystemAppearance) -> MotionMode {
    if appearance.reduce_motion {
        MotionMode::Off
    } else {
        MotionMode::Full
    }
}

/// An app's handler for a change of the window's OS appearance (`F-219`).
type AppearanceHandler = Box<dyn FnMut(&mut AppearanceCx<'_>) + Send>;

/// An app's handler for a change of the window's locale facts
/// ([`SetupCx::on_locale`]).
type LocaleHandler = Box<dyn FnMut(&mut LocaleCx<'_>) + Send>;

/// How many times a settle runs the app's locale handlers for pins they
/// make themselves ([`CoreWindow::settle_locale`]).
const LOCALE_ROUNDS: u32 = 4;

/// An app's handler for the window's close ([`SetupCx::on_close`]).
type CloseHandler = Box<dyn FnOnce(&mut Lease<'_>) + Send>;

/// An app's handler for an app event ([`SetupCx::on_app_event`]).
type AppEventHandler = Box<dyn FnMut(&mut AppEventCx<'_>, &AppEvent) + Send>;

/// An app's handler for the app's active state ([`SetupCx::on_app_active`]).
type AppActiveHandler = Box<dyn FnMut(&mut Lease<'_>, bool) + Send>;

/// The handlers a window's setup registered ([`SetupCx`]), which the
/// window then keeps.
#[derive(Default)]
struct Handlers {
    on_appearance: Option<AppearanceHandler>,
    on_locale: Option<LocaleHandler>,
    on_close: Vec<CloseHandler>,
    on_app_event: Option<AppEventHandler>,
    on_app_active: Option<AppActiveHandler>,
}

/// Add `handler` after those `slot` holds, as [`compose_appearance`]
/// does.
fn compose_app_active(
    slot: &mut Option<AppActiveHandler>,
    mut handler: impl FnMut(&mut Lease<'_>, bool) + Send + 'static,
) {
    *slot = Some(match slot.take() {
        Some(mut first) => Box::new(move |lease, active| {
            first(lease, active);
            handler(lease, active);
        }),
        None => Box::new(handler),
    });
}

/// Add `handler` after those `slot` holds, as [`compose_appearance`]
/// does.
fn compose_app_event(
    slot: &mut Option<AppEventHandler>,
    mut handler: impl FnMut(&mut AppEventCx<'_>, &AppEvent) + Send + 'static,
) {
    *slot = Some(match slot.take() {
        Some(mut first) => Box::new(move |cx, event| {
            first(cx, event);
            handler(cx, event);
        }),
        None => Box::new(handler),
    });
}

/// Add `handler` after those `slot` holds: every handler registered runs,
/// in registration order, so a helper never replaces the app's own.
fn compose_appearance(
    slot: &mut Option<AppearanceHandler>,
    mut handler: impl FnMut(&mut AppearanceCx<'_>) + Send + 'static,
) {
    *slot = Some(match slot.take() {
        Some(mut first) => Box::new(move |cx| {
            first(cx);
            handler(cx);
        }),
        None => Box::new(handler),
    });
}

/// Add `handler` after those `slot` holds, as [`compose_appearance`]
/// does.
fn compose_locale(
    slot: &mut Option<LocaleHandler>,
    mut handler: impl FnMut(&mut LocaleCx<'_>) + Send + 'static,
) {
    *slot = Some(match slot.take() {
        Some(mut first) => Box::new(move |cx| {
            first(cx);
            handler(cx);
        }),
        None => Box::new(handler),
    });
}

/// What an app's appearance handler works with ([`SetupCx::on_appearance`]):
/// the window's [`Lease`] (by [`Deref`] / [`DerefMut`]), the new
/// appearance, and the window's background to change with it.
///
/// It runs on the UI thread when the OS colour scheme
/// ([`WindowEvent::ThemeChanged`]) or a motion or power preference
/// ([`WindowEvent::SystemPreferencesChanged`]) changed, never on a steady
/// frame.
pub struct AppearanceCx<'w> {
    lease: Lease<'w>,
    appearance: SystemAppearance,
    color_scheme_changed: bool,
    background: Option<Color>,
}

impl<'w> Deref for AppearanceCx<'w> {
    type Target = Lease<'w>;

    fn deref(&self) -> &Self::Target {
        &self.lease
    }
}

impl DerefMut for AppearanceCx<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.lease
    }
}

impl<'w> AppearanceCx<'w> {
    /// The window's lease, for a helper that takes one.
    pub const fn lease(&mut self) -> &mut Lease<'w> {
        &mut self.lease
    }

    /// The new OS appearance and motion and power preferences.
    pub const fn appearance(&self) -> SystemAppearance {
        self.appearance
    }

    /// The OS light or dark colour scheme.
    pub const fn system_color_scheme(&self) -> SystemColorScheme {
        self.appearance.color_scheme
    }

    /// Whether the colour scheme changed (`ThemeChanged`), rather than a
    /// motion or power preference (`SystemPreferencesChanged`).
    pub const fn color_scheme_changed(&self) -> bool {
        self.color_scheme_changed
    }

    /// Whether the OS asks for reduced motion.
    pub const fn reduce_motion(&self) -> bool {
        self.appearance.reduce_motion
    }

    /// Whether the OS is in Low Power Mode.
    pub const fn low_power(&self) -> bool {
        self.appearance.low_power
    }

    /// Change the window's background colour (`F-219`) once the handler
    /// returns: the native window's, and its surface layer's, not the
    /// renderer's clear colour ([`CoreWindow::set_background`]).
    pub const fn set_background(&mut self, color: Color) {
        self.background = Some(color);
    }
}

/// What an app's locale handler works with ([`SetupCx::on_locale`]).
///
/// The window's [`Lease`] (by [`Deref`] / [`DerefMut`]), whose
/// [`Lease::locale`] and [`Lease::today`] are the new facts, and which of
/// them moved.
///
/// It runs on the UI thread when the window's facts changed: the OS's
/// (`WindowEvent::LocaleChanged`), after the input that came before it, or
/// a pin's ([`Lease::pin_locale`]), after the app code that pinned and
/// before the frame that shows the pin, wherever it ran (an input or click
/// handler, an undo command, an app event's or a locale handler). It
/// redoes what the facts fed outside a phase: text formatted in setup, in a
/// handler, in a state or on another thread, a size kept for a row that is
/// not mounted, a column fitted to its text. A node that formats in a
/// phase follows the facts with no handler. A covered window runs it too,
/// with no frame until it shows.
///
/// Setup already reads the user's locale and today, so nothing runs it as
/// the window opens; except when the OS did not answer within a second of
/// the window's opening: setup then read the ASCII locale, and the answer
/// runs the handlers when it comes. Text setup formatted and kept is right
/// after that only if a handler formats it again.
pub struct LocaleCx<'w> {
    lease: Lease<'w>,
    change: LocaleChange,
}

impl<'w> Deref for LocaleCx<'w> {
    type Target = Lease<'w>;

    fn deref(&self) -> &Self::Target {
        &self.lease
    }
}

impl DerefMut for LocaleCx<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.lease
    }
}

impl<'w> LocaleCx<'w> {
    /// The window's lease, for a helper that takes one.
    pub const fn lease(&mut self) -> &mut Lease<'w> {
        &mut self.lease
    }

    /// Which facts moved: the locale, today, the time zone.
    pub const fn change(&self) -> LocaleChange {
        self.change
    }
}

/// What an app's handler for an app event works with
/// ([`SetupCx::on_app_event`]): the owner window's [`Lease`] (by
/// [`Deref`] / [`DerefMut`]).
///
/// It runs on the UI thread, in order with the window's input: a link that
/// arrives after a click is handled after it. A covered window runs it
/// too, with no frame until it shows.
pub struct AppEventCx<'w> {
    lease: Lease<'w>,
}

impl<'w> Deref for AppEventCx<'w> {
    type Target = Lease<'w>;

    fn deref(&self) -> &Self::Target {
        &self.lease
    }
}

impl DerefMut for AppEventCx<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.lease
    }
}

impl<'w> AppEventCx<'w> {
    /// The window's lease, for a helper that takes one.
    pub const fn lease(&mut self) -> &mut Lease<'w> {
        &mut self.lease
    }
}

/// What a window's setup closure works with before the first frame: its
/// [`Lease`] (via [`Deref`] / [`DerefMut`]) and its first [`Viewport`].
///
/// The window's viewport is set before the closure runs, so [`Lease::scale`]
/// and [`Lease::text_mut`] already see the window's initial scale.
///
/// The window's undo bounds are the lease's too: `cx.set_undo_limits(..)`
/// ([`Lease::set_undo_limits`]) sets how many groups and heap bytes its app
/// undo hub keeps; set here, they hold from the first push.
///
/// The runner opens a window covered, until the window server reports it
/// visible, and a covered core snaps staged eases and palette fades and
/// drops band one-shots not yet stamped: an animation started here does not
/// play, and the first frame shows its end.
pub struct SetupCx<'w> {
    lease: Lease<'w>,
    viewport: Viewport,
    appearance: SystemAppearance,
    handlers: Handlers,
    background: Option<Color>,
    #[cfg(feature = "metrics")]
    counts: Arc<WindowCounts>,
    #[cfg(feature = "metrics")]
    timings: Option<Arc<kui_host::metrics::window_timings::WindowTimings>>,
    #[cfg(feature = "metrics")]
    probe: Option<FrameProbe>,
}

impl<'w> Deref for SetupCx<'w> {
    type Target = Lease<'w>;

    fn deref(&self) -> &Self::Target {
        &self.lease
    }
}

impl DerefMut for SetupCx<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.lease
    }
}

impl<'w> SetupCx<'w> {
    /// The window's lease, for a helper that takes one.
    pub const fn lease(&mut self) -> &mut Lease<'w> {
        &mut self.lease
    }

    /// Open the window on `color` rather than its options' background
    /// (`F-219`): the runner paints the native window and the surface's
    /// layer with it before the window shows, so a scheme chosen here (the
    /// OS's, say) shows from the first instant, not from the first frame.
    /// The renderer's clear colour stays its options' until a clear slot
    /// (`WindowOptions::clear_slot`) the setup's palette writes moves it.
    pub const fn set_background(&mut self, color: Color) {
        self.background = Some(color);
    }

    /// The window's initial viewport in device pixels and scale factor.
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// The OS appearance and motion and power preferences the window opens
    /// with (`F-219`).
    pub const fn appearance(&self) -> SystemAppearance {
        self.appearance
    }

    /// The OS light or dark colour scheme the window opens with.
    pub const fn system_color_scheme(&self) -> SystemColorScheme {
        self.appearance.color_scheme
    }

    /// Run `handler` on the UI thread each time the OS colour scheme or a
    /// motion or power preference changes (`F-219`). Handlers compose: each
    /// one registered runs, in registration order. None runs on a steady
    /// frame.
    pub fn on_appearance(&mut self, handler: impl FnMut(&mut AppearanceCx<'_>) + Send + 'static) {
        compose_appearance(&mut self.handlers.on_appearance, handler);
    }

    /// Run `handler` on the UI thread each time the OS light or dark colour
    /// scheme changes (`ThemeChanged`), and not for a motion or power
    /// preference: a scheme the app chose by hand stays through those. It
    /// composes with [`Self::on_appearance`]'s handlers.
    pub fn on_color_scheme(
        &mut self,
        mut handler: impl FnMut(&mut AppearanceCx<'_>) + Send + 'static,
    ) {
        self.on_appearance(move |cx| {
            if cx.color_scheme_changed() {
                handler(cx);
            }
        });
    }

    /// Run `handler` on the UI thread each time the window's locale facts
    /// change: the OS's locale, today, or the time zone
    /// ([`LocaleCx::change`] says which), or the locale a pin shows
    /// ([`Lease::pin_locale`], before the frame that shows it; a pin in
    /// setup runs none). Handlers compose:
    /// each one registered runs, in registration order. None runs on a
    /// steady frame, and none for facts that moved nothing.
    ///
    /// Only what the facts fed outside a phase needs one: a node that
    /// formats in a phase (reading [`kui_core::phase::Rd::locale`]) follows
    /// them with no handler.
    pub fn on_locale(&mut self, handler: impl FnMut(&mut LocaleCx<'_>) + Send + 'static) {
        compose_locale(&mut self.handlers.on_locale, handler);
    }

    /// Run `handler` once on the UI thread as the window's loop ends (its
    /// close or the app's quit, by any route KUI sees), with the window's
    /// lease, before the window's last hand-off. Handlers run in
    /// registration order. A UI thread that died (a panic) runs none, and
    /// a handler that panics ends the thread: the handlers after it and
    /// the last hand-off do not run (the exit hook reads `Died`).
    ///
    /// **Hand data over, nothing more:** a snapshot into the app scope (a
    /// lock), no I/O and no wait. The main thread waits for the whole UI
    /// thread at most the exit bound ([`crate::run_scoped`]: 250 ms), then
    /// detaches it, and the exit hook may then run while a handler still
    /// runs ([`crate::ExitCx::closed_cleanly`] says so). A request started
    /// here leaves with the last hand-off, but a `HostCall`'s state drops
    /// next, and its executor drops the request unrun if it reaches it
    /// after that; at quit, a request still queued when its executor stops
    /// answers `Lost`. Work that must finish belongs in the exit hook,
    /// which can wait for it ([`crate::ExitCx::wait`]).
    pub fn on_close(&mut self, handler: impl FnOnce(&mut Lease<'_>) + Send + 'static) {
        self.handlers.on_close.push(Box::new(handler));
    }

    /// Run `handler` on the UI thread for each app event the OS sends: a
    /// link with one of the app's URL schemes ([`AppEvent::OpenUrl`]),
    /// files opened from the Finder or dropped on the Dock icon
    /// ([`AppEvent::OpenFiles`]). Handlers compose: each one registered
    /// runs, in registration order. The app's one window takes them (the
    /// owner window).
    ///
    /// Register it here, in setup: what the window's setup registered by
    /// its end decides whether the app takes app events at all. A link
    /// that launched the app waited for that point and is handled before
    /// the window's first frame; with no handler by then, the launch's
    /// events and every later one are dropped (with a warning).
    ///
    /// **A link is untrusted input:** any app or web page can open one.
    /// Check what it carries (an OAuth `state` value) and accept only the
    /// paths you expect. The route's limits: at most
    /// [`EVENT_BOUND`](kui_host::app::app_events::EVENT_BOUND) events wait
    /// in the route at once, in the launch buffer and then for the host
    /// executor's pass (after that pass they queue with the window's
    /// input, where an app event is never dropped while the window runs and
    /// nothing caps how many wait while the UI thread is behind; those not
    /// yet handled when it ends are dropped, counted, with a warning), a URL
    /// over
    /// [`MAX_URL_BYTES`](kui_host::app::app_events::MAX_URL_BYTES) is
    /// dropped, and a file list keeps its first
    /// [`MAX_FILES`](kui_host::app::app_events::MAX_FILES) files and counts
    /// the rest as refused.
    pub fn on_app_event(
        &mut self,
        handler: impl FnMut(&mut AppEventCx<'_>, &AppEvent) + Send + 'static,
    ) {
        compose_app_event(&mut self.handlers.on_app_event, handler);
    }

    /// Run `handler` on the UI thread, with the window's lease and the new
    /// state, each time the app resigns active (`false`) or becomes active
    /// again (`true`), in order with the window's input: the input that
    /// came before it is dispatched first. The window opens taking the app
    /// as active; when the app is not active yet as the window opens (an
    /// app launched in the background, or a launch whose activation lands
    /// just after the window shows) the handlers run with `false` before
    /// any input, and with `true` once it is active. Handlers
    /// compose: each one registered runs, in registration order. None runs
    /// on a steady frame. `kui::App` closes the window's tooltips on a
    /// resign, and opens none while the app is inactive, as AppKit's
    /// windows do.
    pub fn on_app_active(&mut self, handler: impl FnMut(&mut Lease<'_>, bool) + Send + 'static) {
        compose_app_active(&mut self.handlers.on_app_active, handler);
    }

    /// The window's counts, to read from another thread (`metrics`).
    #[cfg(feature = "metrics")]
    pub fn counts(&self) -> Arc<WindowCounts> {
        Arc::clone(&self.counts)
    }

    /// Create and attach a frame-timings hub of `capacity` records for this
    /// window (`metrics`), handed to the window loop before frame 1
    /// ([`CoreWindow::attach_timings`]).
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is zero.
    #[cfg(feature = "metrics")]
    pub fn attach_timings(
        &mut self,
        capacity: usize,
    ) -> Arc<kui_host::metrics::window_timings::WindowTimings> {
        let timings = Arc::new(kui_host::metrics::window_timings::WindowTimings::new(
            kui_host::window::WindowId::next(),
            std::time::Duration::ZERO,
            capacity,
        ));
        self.timings = Some(Arc::clone(&timings));
        timings
    }

    /// Install UI-thread callbacks around each frame build and present
    /// (`metrics`; [`CoreWindow::set_frame_probe`]).
    #[cfg(feature = "metrics")]
    pub fn set_frame_probe(&mut self, probe: FrameProbe) {
        self.probe = Some(probe);
    }
}

impl CoreWindow {
    /// A window of `viewport`'s size with `config`, whose root node shows the
    /// body returned by `root`, whose cell writes wake `wake` (the window
    /// loop's slot) while it is visible, and whose feeds wake it to ingest
    /// while it is covered: an inbox's or latest map's data waiting
    /// ([`WakeReason::WAITING`]) and an inbox filling up
    /// ([`WakeReason::FILLING`]). It draws with `drawing` when it has one. Its
    /// first frame writes everything.
    ///
    /// The initial viewport is set before `root` runs, so `cx.scale()` and
    /// `cx.text_mut()` see the real scale during setup. It opens with the
    /// default appearance ([`Self::new_with_appearance`]).
    pub fn new<B: Body>(
        viewport: Viewport,
        wake: &Arc<WakeSlot>,
        config: Config,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
        drawing: Option<Drawing>,
    ) -> Self {
        Self::new_with_appearance(
            viewport,
            wake,
            config,
            SystemAppearance::default(),
            root,
            drawing,
        )
    }

    /// [`Self::new`], opening with the OS `appearance` (`F-219`): setup
    /// reads it ([`SetupCx::appearance`]), and Reduce Motion caps the
    /// window's motion before setup runs, so no call in it lifts the cap.
    pub fn new_with_appearance<B: Body>(
        viewport: Viewport,
        wake: &Arc<WakeSlot>,
        config: Config,
        appearance: SystemAppearance,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
        drawing: Option<Drawing>,
    ) -> Self {
        Self::open(viewport, wake, config, appearance, None, root, drawing)
    }

    /// [`Self::new_with_appearance`], opening with the OS's locale facts
    /// (`facts`): setup and the first frame both read them. `None` leaves
    /// the ASCII locale and no date until an event brings the facts.
    pub(crate) fn open<B: Body>(
        viewport: Viewport,
        wake: &Arc<WakeSlot>,
        config: Config,
        appearance: SystemAppearance,
        facts: Option<&kui_locale::LocaleFacts>,
        root: impl FnOnce(&mut SetupCx<'_>) -> B,
        drawing: Option<Drawing>,
    ) -> Self {
        let delta = FrameDelta::with_capacity(delta_capacity(&config));
        let cover = Arc::new(Cover::default());
        #[cfg(feature = "metrics")]
        let counts = WindowCounts::shared(wake);
        let mut unrooted = unrooted_opening(config, wake, &cover, viewport, appearance, facts);
        #[cfg(feature = "metrics")]
        let (body, handlers, setup_bg, timings, probe) = {
            let mut cx = SetupCx {
                lease: unrooted.lease(),
                viewport,
                appearance,
                handlers: Handlers::default(),
                background: None,
                counts: Arc::clone(&counts),
                timings: None,
                probe: None,
            };
            let body = root(&mut cx);
            (body, cx.handlers, cx.background, cx.timings, cx.probe)
        };
        #[cfg(not(feature = "metrics"))]
        let (body, handlers, setup_bg) = {
            let mut cx = SetupCx {
                lease: unrooted.lease(),
                viewport,
                appearance,
                handlers: Handlers::default(),
                background: None,
            };
            let body = root(&mut cx);
            (body, cx.handlers, cx.background)
        };
        let mut phases = unrooted.root(body);
        // A pin in setup runs no locale handler: the setup formatted with it.
        let _ = phases.take_locale_change();
        phases.set_wall_source(Box::new(SystemWall::new(Arc::new(SystemClock))));
        let epoch = timing_epoch();
        Self {
            phases,
            delta,
            viewport,
            max_drawable_px: None,
            drawing,
            full: true,
            resync: false,
            resync_run: 0,
            repaint_owed: false,
            pending: Pending::new(),
            wheel_open: None,
            occluded: false,
            cover,
            now: Instant::now(),
            epoch,
            target: epoch,
            device_lost: false,
            builds: 0,
            clean: 0,
            overflow_resize_presents: 0,
            ingests: 0,
            ingested: 0,
            host_calls: None,
            remembered: None,
            host_jobs: Vec::new(),
            appearance,
            on_appearance: handlers.on_appearance,
            on_locale: handlers.on_locale,
            on_close: handlers.on_close,
            on_app_event: handlers.on_app_event,
            app_active: true,
            on_app_active: handlers.on_app_active,
            background: None,
            pending_surface_background: None,
            clear_background: None,
            setup_background: setup_bg,
            text_dropped: 0,
            ime: None,
            ime_unmeasured: false,
            ime_was: (false, 0),
            ime_wake_owed: false,
            #[cfg(feature = "metrics")]
            presents: 0,
            #[cfg(feature = "metrics")]
            replans: 0,
            #[cfg(feature = "metrics")]
            last_replanned_frame: None,
            #[cfg(feature = "metrics")]
            counts,
            #[cfg(feature = "metrics")]
            timings,
            #[cfg(feature = "metrics")]
            probe,
            #[cfg(feature = "testing")]
            overflows: 0,
            #[cfg(feature = "testing")]
            tap: None,
            #[cfg(feature = "testing")]
            band_submissions: 0,
        }
    }

    /// The window's counts, to read from another thread (`metrics`).
    #[cfg(feature = "metrics")]
    pub fn counts(&self) -> Arc<WindowCounts> {
        Arc::clone(&self.counts)
    }

    /// Create and attach a frame-timings hub of `capacity` records for this
    /// window (`metrics`).
    ///
    /// Only [`crate::run`] (and `testing::Harness::with_root` under
    /// `testing`) consumes the hub attached via [`SetupCx::attach_timings`]
    /// (or this method) before starting the window loop; calling
    /// `attach_timings` after the loop has already started returns a detached
    /// hub that receives no commits.
    ///
    /// Recording allocates nothing after construction, and takes the hub's
    /// ring and histogram `parking_lot::Mutex` locks on each frame commit (with
    /// any completed GPU timing amendments folded under that same ring lock)
    /// and each drawable presentation amendment.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is zero.
    #[cfg(feature = "metrics")]
    pub fn attach_timings(
        &mut self,
        capacity: usize,
    ) -> Arc<kui_host::metrics::window_timings::WindowTimings> {
        let timings = Arc::new(kui_host::metrics::window_timings::WindowTimings::new(
            kui_host::window::WindowId::next(),
            std::time::Duration::ZERO,
            capacity,
        ));
        self.timings = Some(Arc::clone(&timings));
        timings
    }

    /// Take the attached timings hub for [`crate::run`] or the headless harness (`metrics`).
    #[cfg(feature = "metrics")]
    pub(crate) fn take_timings(
        &mut self,
    ) -> Option<Arc<kui_host::metrics::window_timings::WindowTimings>> {
        self.timings.take()
    }

    /// Install UI-thread callbacks around each frame build and present (`metrics`).
    ///
    /// Intended for measurement examples and harnesses only.
    #[cfg(feature = "metrics")]
    pub fn set_frame_probe(&mut self, probe: FrameProbe) {
        self.probe = Some(probe);
    }

    /// The remembered values the step changed, copied into the session's
    /// hand-off, and the session told it changed (it saves after its
    /// debounce): one compare of an inline byte when none changed, and no
    /// lock.
    fn hand_remembered(&mut self) {
        if let Some(share) = &self.remembered
            && self.phases.remembered_changed()
        {
            let copied = {
                let mut hand_off = share
                    .hand_off
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                self.phases.take_remembered(&mut hand_off)
            };
            if copied {
                (share.changed)();
            }
        }
    }

    /// This window, handing the remembered values that change
    /// ([`Lease::remember`]) to its session: those its setup wrote now,
    /// then each step's at the step's end, and the last at the close,
    /// after the close handlers.
    #[must_use]
    pub(crate) fn with_remembered(mut self, share: RememberShare) -> Self {
        self.remembered = Some(share);
        self.hand_remembered();
        self
    }

    /// This window, sending its cursor to the host through `calls` each
    /// time it changes (after a dispatch, a frame and a hover re-test), and
    /// its background colour after the frame's present call. A runner
    /// passes its window's cell; without one the cursor stays with the
    /// phases ([`Phases::take_cursor`]). The window's menu words (the app's
    /// items it enables and checks, [`Lease::set_command_enabled`]) go to
    /// the cell's [`HostCallCell::commands`] here, as they stand
    /// ([`Phases::command_words`]), so the host's menu shows the setup's
    /// before the window's first step (a runner attaches its cell after the
    /// app's setup and before the UI thread starts), then at the end of
    /// each step that changed them, a covered window's too. Its run-time
    /// menu titles ([`Lease::set_command_title`]) go to the cell's
    /// [`HostCallCell::titles`] the same way: here those the setup set,
    /// then each step's changes, with no wake; the Edit menu's Undo and
    /// Redo, composed from the setup's undo history, with them. The IME mode
    /// (whether the focus takes text) is no host call: it rides in the text
    /// client's snapshot ([`Self::with_ime_slot`]).
    #[must_use]
    pub fn with_host_calls(mut self, calls: Arc<HostCallCell>) -> Self {
        let (enabled, checked) = self.phases.command_words();
        calls.commands().publish(enabled, checked);
        self.phases.compose_edit_menu();
        if let Some((edit, changed)) = self.phases.take_menu_titles() {
            calls.publish_titles(edit, changed);
        }
        self.host_calls = Some(calls);
        self
    }

    /// This window, with its opening screen's maximum drawable size in device
    /// pixels (R4 ask 2). Ensures the retained target's backing texture holds
    /// at least that size when a [`Drawing`] is attached.
    #[must_use]
    pub fn with_max_drawable_px(mut self, max_drawable_px: Option<(u32, u32)>) -> Self {
        self.max_drawable_px = max_drawable_px;
        if let (Some((mw, mh)), Some(drawing)) = (max_drawable_px, &mut self.drawing) {
            drawing.ensure_capacity(mw, mh);
        }
        self
    }

    /// The screen's maximum drawable size in device pixels, as supplied at
    /// open or updated by [`WindowEvent::DisplayChanged`].
    pub const fn max_drawable_px(&self) -> Option<(u32, u32)> {
        self.max_drawable_px
    }

    /// This window, opening on `color` as its background (`F-219`): the
    /// colour its surface and native window were made with, so setting it
    /// again makes no call.
    #[must_use]
    pub const fn with_background(mut self, color: Color) -> Self {
        self.background = Some(color);
        self
    }

    /// The window's background colour as the host shows it, if known.
    pub const fn background(&self) -> Option<Color> {
        self.background
    }

    /// The background setup chose ([`SetupCx::set_background`]), once, when
    /// it is not the one the window was made with
    /// ([`Self::with_background`]): a runner paints the native window and
    /// the surface's layer with it before the window shows, and it is the
    /// window's background from then on.
    pub fn take_setup_background(&mut self) -> Option<Color> {
        let color = self.setup_background.take()?;
        if self.background == Some(color) {
            return None;
        }
        self.background = Some(color);
        Some(color)
    }

    /// Change the window's background colour (`F-219`): when the loop next
    /// takes it ([`UiCore::take_background`], after the frame's present call
    /// or the event), the main thread paints the native window and its
    /// view's layer ([`kui_host::app::host_calls::HostCall::Background`]),
    /// and the loop the surface's layer. An unchanged colour makes no call.
    /// The renderer's clear colour stays: a window whose clear follows a
    /// palette slot (`WindowOptions::clear_slot`) changes both through the
    /// palette. A clear-slot colour still held for a fade's end is dropped:
    /// the newest write wins.
    pub fn set_background(&mut self, color: Color) {
        self.clear_background = None;
        if self.background == Some(color) {
            return;
        }
        self.background = Some(color);
        self.pending_surface_background = Some(color);
    }

    /// Hand the clear slot's held colour to the host once no palette fade
    /// moves it ([`Self::set_background`]).
    fn flush_clear_background(&mut self) {
        if !self.phases.palette_fading()
            && let Some(color) = self.clear_background
        {
            self.set_background(color);
        }
    }

    /// Whether an appearance event's handlers and motion cap left the
    /// phases work. With none left, a fade they ended (cancelled, or
    /// snapped onto the value it showed) writes no palette again, so the
    /// clear slot's held colour goes to the host now; a snap that left its
    /// end to write hands it over after that frame.
    fn appearance_frame(&mut self) -> bool {
        let wants = self.phases.wants_frame();
        if !wants {
            self.flush_clear_background();
        }
        wants
    }

    /// The OS appearance and motion and power preferences, as the host last
    /// reported them (`F-219`).
    pub const fn appearance(&self) -> SystemAppearance {
        self.appearance
    }

    /// The window's effective [`MotionMode`]: the app's request under the
    /// OS cap.
    pub const fn motion_mode(&self) -> MotionMode {
        self.phases.motion_mode()
    }

    /// Run `handler` on each appearance change, after those registered
    /// before ([`SetupCx::on_appearance`]).
    pub fn on_appearance(&mut self, handler: impl FnMut(&mut AppearanceCx<'_>) + Send + 'static) {
        compose_appearance(&mut self.on_appearance, handler);
    }

    /// Run `handler` once as the loop ends, after those registered before
    /// ([`SetupCx::on_close`]).
    pub fn on_close(&mut self, handler: impl FnOnce(&mut Lease<'_>) + Send + 'static) {
        self.on_close.push(Box::new(handler));
    }

    /// Run `handler` on each colour-scheme change only
    /// ([`SetupCx::on_color_scheme`]).
    pub fn on_color_scheme(
        &mut self,
        mut handler: impl FnMut(&mut AppearanceCx<'_>) + Send + 'static,
    ) {
        self.on_appearance(move |cx| {
            if cx.color_scheme_changed() {
                handler(cx);
            }
        });
    }

    /// Run `handler` on each change of the window's locale facts, after
    /// those registered before ([`SetupCx::on_locale`]).
    pub fn on_locale(&mut self, handler: impl FnMut(&mut LocaleCx<'_>) + Send + 'static) {
        compose_locale(&mut self.on_locale, handler);
    }

    /// Whether the window's setup registered a handler for app events
    /// ([`SetupCx::on_app_event`]): the runner reads it once setup has run,
    /// before the window shows, to tell the app event route whether the
    /// app takes them.
    pub const fn takes_app_events(&self) -> bool {
        self.on_app_event.is_some()
    }

    /// Whether the app is active, as the host last reported it
    /// ([`SetupCx::on_app_active`]).
    pub const fn app_active(&self) -> bool {
        self.app_active
    }

    /// Run `handler` on each change of the app's active state, after those
    /// registered before ([`SetupCx::on_app_active`]).
    pub fn on_app_active(&mut self, handler: impl FnMut(&mut Lease<'_>, bool) + Send + 'static) {
        compose_app_active(&mut self.on_app_active, handler);
    }

    /// Run the app's handlers for the app's active state, in registration
    /// order.
    #[cold]
    #[inline(never)]
    fn notify_app_active(&mut self) {
        let Some(mut handler) = self.on_app_active.take() else {
            return;
        };
        handler(&mut self.phases.lease(), self.app_active);
        self.on_app_active = Some(handler);
    }

    /// Run the app's handlers for an app event, in registration order.
    #[cold]
    #[inline(never)]
    fn notify_app_event(&mut self, event: &AppEvent) {
        let Some(mut handler) = self.on_app_event.take() else {
            return;
        };
        handler(
            &mut AppEventCx {
                lease: self.phases.lease(),
            },
            event,
        );
        self.on_app_event = Some(handler);
    }

    /// Run the app's locale handlers for `change` and what a pin moved
    /// since they last ran ([`Phases::take_locale_change`]), if anything
    /// did; again for a pin one of them makes, [`LOCALE_ROUNDS`] runs at
    /// most (past those, the pin stays owed to the next settle).
    #[cold]
    #[inline(never)]
    fn settle_locale(&mut self, mut change: LocaleChange) {
        for _ in 0..LOCALE_ROUNDS {
            change = change.union(self.phases.take_locale_change());
            if change.is_empty() {
                return;
            }
            self.notify_locale(change);
            change = LocaleChange::NONE;
        }
    }

    /// Set the host's facts, with the app's locale handlers run before
    /// their readers are marked ([`Phases::set_facts_then`]), so a write of
    /// theirs that no node reads asks for no frame either. A pin one of
    /// them made runs them again here: its mark went with the facts', so
    /// no frame may come to settle it.
    #[cold]
    #[inline(never)]
    fn apply_locale(&mut self, facts: &kui_locale::LocaleFacts) {
        let Some(mut handler) = self.on_locale.take() else {
            let _ = self.phases.set_facts(facts);
            let _ = self.phases.take_locale_change();
            return;
        };
        let _ = self.phases.set_facts_then(facts, |lease, change| {
            handler(&mut LocaleCx { lease, change });
        });
        self.on_locale = Some(handler);
        self.settle_locale(LocaleChange::NONE);
    }

    #[cold]
    #[inline(never)]
    fn notify_locale(&mut self, change: LocaleChange) {
        let Some(mut handler) = self.on_locale.take() else {
            return;
        };
        handler(&mut LocaleCx {
            lease: self.phases.lease(),
            change,
        });
        self.on_locale = Some(handler);
    }

    /// Run the app's appearance handlers on the new appearance, then
    /// change the background one of them asked for.
    #[cold]
    #[inline(never)]
    fn notify_appearance(&mut self, color_scheme_changed: bool) {
        let Some(mut handler) = self.on_appearance.take() else {
            return;
        };
        let background = {
            let mut cx = AppearanceCx {
                lease: self.phases.lease(),
                appearance: self.appearance,
                color_scheme_changed,
                background: None,
            };
            handler(&mut cx);
            cx.background
        };
        self.on_appearance = Some(handler);
        if let Some(color) = background {
            self.set_background(color);
        }
    }

    /// This window, storing what the host's text client answers from into
    /// `slot` after each frame, and after each dispatch while covered,
    /// when it changed ([`Phases::take_ime`]). A runner passes its text
    /// view's; without one the phases keep it.
    #[must_use]
    pub fn with_ime_slot(mut self, slot: ImeSlotTx) -> Self {
        self.ime = Some(slot);
        self
    }

    /// This window, made while covered (`occluded`) or not: the loop's
    /// starting occlusion, which no event reports. A runner passes its
    /// loop's (`WindowLoopParts::occluded`); otherwise a window made
    /// covered keeps its keys waiting until it is uncovered. It also sets
    /// the wakers' cover: a window made covered wakes for its feeds' data,
    /// not for its cells' writes.
    #[must_use]
    pub fn with_occluded(mut self, occluded: bool) -> Self {
        self.set_occluded(occluded);
        self
    }

    /// Covered or not, for the dispatch, for the wakers and for the core:
    /// a covered core stops its loops and its band and asks for no
    /// one-shot frame, and an uncovered one resumes them at the next frame's
    /// planned time ([`Phases::set_occluded`]). Exposure clears the wakers'
    /// flag ordered against the writers' first marks ([`Changes::uncover`],
    /// loom's exposure model): a write that still sees the cover set the
    /// summary first, and the exposure frame's drain reads it. Covering
    /// needs no order: a write that misses it wakes the window once for
    /// nothing.
    fn set_occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
        self.phases.set_occluded(occluded);
        if occluded {
            self.cover.covered.store(true, Ordering::Relaxed);
        } else {
            self.phases.changes().uncover(&self.cover.covered);
        }
    }

    /// The input waiting for the next produce point (a test pushes input
    /// the host does not translate yet).
    #[cfg(feature = "testing")]
    pub const fn pending_mut(&mut self) -> &mut Pending {
        &mut self.pending
    }

    /// Call `tap` with each frame's delta after publish, before it is
    /// applied (a test's model of the drawing side; an empty delta is
    /// passed too).
    #[cfg(feature = "testing")]
    pub fn tap(&mut self, tap: impl FnMut(&FrameDelta) + Send + 'static) {
        self.tap = Some(Box::new(tap));
    }

    /// Mark the next `frames` frames' deltas overflowed after publish, as
    /// a fold past its budget marks them: the renderer draws nothing of
    /// them and asks for a FULL delta.
    #[cfg(feature = "testing")]
    pub const fn plant_overflows(&mut self, frames: u32) {
        self.overflows = frames;
    }

    /// Make the next frame FULL, as a renderer's resync does (a test's
    /// FULL frame, with or without a renderer).
    #[cfg(feature = "testing")]
    pub const fn ask_full(&mut self) {
        self.full = true;
    }

    /// Take the device as lost until the next build reads it again, as a
    /// frame that found it lost keeps it for the loop's wakes (a test's
    /// lost device: the device is the process's, so a test cannot lose
    /// it).
    #[cfg(feature = "testing")]
    pub const fn plant_device_lost(&mut self) {
        self.device_lost = true;
    }

    /// Lose the renderer's slab contents
    /// ([`kui_render::WindowRenderer::simulate_content_loss`]): its next
    /// frame asks for a FULL delta and draws nothing until one comes.
    /// Waits for the GPU. Nothing when the window does not draw.
    #[cfg(feature = "testing")]
    pub fn lose_content(&mut self) {
        if let Some(drawing) = &mut self.drawing {
            drawing.renderer.simulate_content_loss();
        }
    }

    /// The window's change set: its off-thread cells are made against it
    /// (`Latest::new(window.changes(), ..)`).
    pub fn changes(&self) -> &Changes {
        self.phases.changes()
    }

    /// The window's phases.
    pub const fn phases(&self) -> &Phases {
        &self.phases
    }

    /// The window's phases, to change without a frame (a test plants a
    /// bug there).
    pub const fn phases_mut(&mut self) -> &mut Phases {
        &mut self.phases
    }

    /// Edit the window outside a frame. Whoever edits also asks the loop
    /// for a frame (a lease's own marks ask through [`UiCore::next_wake`]).
    pub const fn lease(&mut self) -> Lease<'_> {
        self.phases.lease()
    }

    /// The root node.
    pub const fn root(&self) -> NodeId {
        self.phases.root()
    }

    /// `node`'s body, if it is a `B`.
    pub fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        self.phases.body(node)
    }

    /// The window's node table.
    pub const fn nodes(&self) -> &NodeTable {
        self.phases.nodes()
    }

    /// The window's visit counts since it was made.
    pub const fn visits(&self) -> Visits {
        self.phases.visits()
    }

    /// The window's size: the last resize's or scale change's.
    pub const fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// Lay out in `viewport` from the next frame (a resize or a scale
    /// change).
    pub(crate) fn resize(&mut self, viewport: Viewport) {
        self.viewport = viewport;
        self.phases
            .set_viewport(viewport.width, viewport.height, viewport.scale);
        if let Some(drawing) = &mut self.drawing {
            drawing.renderer.set_scale(viewport.scale);
        }
    }

    /// The renderer and its target, when the window draws.
    pub const fn drawing(&self) -> Option<&Drawing> {
        self.drawing.as_ref()
    }

    /// Frames built so far.
    pub const fn builds(&self) -> u64 {
        self.builds
    }

    /// Frames built that showed nothing new: no retained pass, so at most
    /// a composite, of an owed repaint or of the overlay band alone (a band
    /// emitter's step presents with no retained pass, and counts here).
    pub const fn clean(&self) -> u64 {
        self.clean
    }

    /// Composite-only presents emitted for an overflowed delta that carried a
    /// resize: the last drawn extent stayed at the top left and the exposed
    /// edges were filled with the window's background until the next FULL
    /// resync frame drew the new layout.
    pub const fn overflow_resize_presents(&self) -> u64 {
        self.overflow_resize_presents
    }

    /// Ingest-only steps the loop ran while the window was covered.
    pub const fn ingests(&self) -> u64 {
        self.ingests
    }

    /// The events and latest-map keys those steps applied.
    pub const fn ingested(&self) -> u64 {
        self.ingested
    }

    /// Before `input`, a wheel of trackpad sequence `id`: when kui-core
    /// still holds another sequence open, end it with a `Cancelled` wheel
    /// at `input`'s stamps. A lift with no momentum after it is its
    /// sequence's last event, and kui-core's latch, which keeps a sequence
    /// on the node that took its first moving wheel, would otherwise take
    /// momentum that opens a sequence of its own. kui-core passes an end with no
    /// latch to no node, a captor neither, so a sequence it never latched
    /// hears nothing. A pointer cancel or a capture does not clear the open
    /// sequence: it leaves kui-core's latch dropped until an end, and this
    /// cancel is that end.
    fn follow(&mut self, id: WheelSequenceId, input: Input) {
        let Input::Wheel { phase, stamp, .. } = input else {
            return;
        };
        if self.wheel_open.is_some_and(|open| open != id) {
            self.pending.push(Input::Wheel {
                delta: Point::ZERO,
                phase: WheelPhase::Cancelled,
                stamp,
            });
        }
        self.wheel_open = (!phase.ends()).then_some(id);
    }

    /// Dispatch the waiting input at `now`, after keeping the hover chain
    /// against the last frame when its present never came (a clean build,
    /// a failed acquire or present).
    fn dispatch(&mut self, now: Instant) {
        self.phases.rehover(now);
        self.phases.dispatch(&mut self.pending, now);
        // A pin an input handler or an undo command made: the app's locale
        // handlers run before the frame that shows it, and their writes
        // join its marks. One load from the marks when none was made.
        if self.phases.locale_owed() {
            self.settle_locale(LocaleChange::NONE);
        }
        let dropped = self.phases.text_dropped();
        if dropped != self.text_dropped {
            // A composition, a command or a typed insert of more than one
            // character the host routed while the focus moved to a node
            // that takes no text (a typed character goes as its key).
            tracing::warn!(
                dropped = dropped - self.text_dropped,
                "text input reached a focus that takes no text and was dropped"
            );
            self.text_dropped = dropped;
        }
        // Covered, no frame follows to store the slot: it is stored here.
        // Uncovered, the frame stores it.
        if self.occluded {
            self.publish_ime();
            self.wake_ime();
        }
        self.send_host_calls();
    }

    /// What the host's text client answers from, into its slot when it
    /// changed: after a frame, and after a dispatch while covered, whose
    /// rects nothing measured. The host acts on a store with a text focus
    /// (rects the input method shows its windows by) and on one that ends
    /// a text focus or raises the barrier (a composition to discard), so
    /// those owe it a wake ([`Self::wake_ime`]); a store with neither waits
    /// for its next turn.
    fn publish_ime(&mut self) {
        if let Some(mut snapshot) = self.phases.take_ime() {
            snapshot.geometry_ok = !self.occluded;
            if let Some(slot) = &mut self.ime {
                let text = snapshot.owner != 0;
                let was = std::mem::replace(&mut self.ime_was, (text, snapshot.barrier));
                let wake = text || was.0 || snapshot.barrier != was.1;
                slot.store(snapshot);
                self.ime_wake_owed |= wake;
                self.ime_unmeasured = self.occluded;
            }
        }
    }

    /// Wake the host for the stores that owe it one. After a frame that
    /// presents, the wake waits for the present call to return, so its
    /// signal stays off the path to the glass.
    fn wake_ime(&mut self) {
        if std::mem::take(&mut self.ime_wake_owed)
            && let Some(slot) = &self.ime
        {
            slot.wake();
        }
    }

    /// Keep the hover chain against the last frame, at `now`. Its focus
    /// fallback, or a lease's focus or flags, may change the text owner
    /// with no frame to follow: then the slot is stored here, and with it
    /// the IME mode. With no frame waiting, the last frame's layout is
    /// current, so its rects are measured (at an uncover too). With one
    /// waiting, that frame stores it. A covered window never gets here
    /// ([`Self::next_wake`] stops first): a change while covered waits for
    /// the uncover.
    fn rehover(&mut self, now: Instant) {
        self.phases.rehover(now);
        let store = !(self.resync || self.phases.wants_frame());
        if store {
            self.publish_ime();
        }
        self.wake_ime();
        self.send_host_calls();
    }

    /// The first frame at the input's next deadline (an armed long press
    /// or a node's deadline), or none.
    fn input_wake(&self) -> ControlFlow {
        self.phases
            .next_deadline()
            .map_or(ControlFlow::Break, ControlFlow::WaitUntil)
    }

    /// Composites whose band draws were fenced on their submission so far
    /// ([`UiCore::submitted`]).
    #[cfg(feature = "testing")]
    pub const fn band_submissions(&self) -> u64 {
        self.band_submissions
    }

    /// The last build's sample time: its planned present time, the pacer's
    /// glass estimate on a paced window (a test's check that the frame
    /// sampled there).
    #[cfg(feature = "testing")]
    pub const fn planned_target(&self) -> Instant {
        self.target
    }

    /// The cursor to the host, when it changed, the text a Copy or a Cut
    /// puts on the pasteboard with its write's number (shared with the
    /// window, which keeps it for a Paste read before it reached the host,
    /// not copied), and the beep a command nothing handled owes: a lock and
    /// a wake only then. The pasteboard is written on the main thread, so
    /// this thread never waits on it. Then the menu words, when they
    /// changed ([`Self::publish_commands`]).
    fn send_host_calls(&mut self) {
        let calls = HostCalls {
            cursor: self.phases.take_cursor().map(cursor),
            clipboard: self.phases.take_clipboard(),
            beep: self.phases.take_beep(),
            ..HostCalls::default()
        };
        if let Some(cell) = &self.host_calls {
            cell.write(calls);
        }
        self.publish_commands();
        self.hand_off_jobs();
    }

    /// The loop's catch-all hand-off, outside it: the host calls and the
    /// requests app code started leave now (the harness's edit, which runs
    /// app code between steps).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn hand_off_host(&mut self) {
        self.settle_locale(LocaleChange::NONE);
        self.phases.compose_edit_menu();
        self.send_host_calls();
    }

    /// The hand-off (host-seam note §3.2): the host requests app code
    /// started since the last, after the host calls written before them,
    /// from the window's outbox to its host's cell, which stamps and routes
    /// them. With none started it costs one relaxed load. Without a
    /// host-call cell they wait in the outbox (a test's harness takes them
    /// there).
    fn hand_off_jobs(&mut self) {
        let Some(cell) = &self.host_calls else {
            return;
        };
        let outbox = self.phases.host_outbox();
        if !outbox.is_waiting() {
            return;
        }
        outbox.take_into(&mut self.host_jobs);
        cell.hand_off(&mut self.host_jobs);
    }

    /// The window's menu words to the host's menu when a write changed
    /// them ([`Phases::take_command_words`]): one compare, then two relaxed
    /// stores. No wake: the menu reads them as it opens and as it matches a
    /// chord. Its run-time menu titles go the same way when a write
    /// changed them ([`Phases::take_menu_titles`]: one compare of an inline
    /// byte; a change takes one lock and copies the changed entries,
    /// [`HostCallCell::publish_titles`]), and the menu reads them only as
    /// it opens. Without a host-call cell both stay with the phases.
    fn publish_commands(&mut self) {
        let Some(cell) = &self.host_calls else {
            return;
        };
        if let Some((enabled, checked)) = self.phases.take_command_words() {
            cell.commands().publish(enabled, checked);
        }
        if let Some((edit, changed)) = self.phases.take_menu_titles() {
            cell.publish_titles(edit, changed);
        }
    }

    /// One frame on the UI thread at its sample time `target` (`target_ns`,
    /// host nanoseconds; see [`Self::build`]): the phases, then apply and render
    /// (only what changed is drawn again).
    ///
    /// The phases sample every ease, palette fade and loop at `target`
    /// ([`Phases::frame_sampled`]), and the delta carries it
    /// ([`FrameDelta::target`]), so the overlay band's emitters draw at the
    /// time the animations sampled. A frame that shows nothing still applies
    /// and renders its empty delta when glyph rasters its slots wait for have
    /// landed (the glyph waker's `WakeReason::PAINT` asks for it), and when a
    /// band emitter is due at its time or an owed repaint presents it: an
    /// emitter moves with no delta, so the empty one carries the frame's time
    /// to the renderer, which redraws the band alone. A clean build between a slow
    /// loop's steps draws no band and presents nothing.
    /// Returns whether the loop acquires and presents it
    /// ([`Present::decide`]) together with the classified render outcome
    /// ([`BuildOutcome`]): the renderer drew it (with no renderer: its delta
    /// changed something, or the frame was FULL), the band owes a composite,
    /// or a repaint was owed, and the device is not lost. A target that took
    /// a new size is drawn in this frame whatever the delta holds (F-170): a
    /// new target is all damage to the renderer, so the frame is drawn whole
    /// and presents; the resize's event owed that repaint too.
    fn frame(&mut self, target: Instant, target_ns: u64) -> BuildOutcome {
        self.delta.target = PresentTime { host_ns: target_ns };
        // The band draws on an empty delta when an emitter is due at this
        // frame's time (the band's own demand before the phases sample it,
        // not other work's), or when the frame presents an owed repaint
        // anyway: a clean build between a slow loop's steps presents
        // nothing, whatever else built it.
        let band_due = self
            .drawing
            .as_ref()
            .is_some_and(|drawing| drawing.renderer.has_band_emitters())
            && (self.repaint_owed || self.phases.band_wants_frame_at(target));
        let shown = self
            .phases
            .frame_sampled(self.full, target, &mut self.delta)
            .shown;
        #[cfg(feature = "testing")]
        if let Some(tap) = &mut self.tap {
            tap(&self.delta);
        }
        #[cfg(feature = "testing")]
        if shown && self.overflows > 0 {
            self.overflows -= 1;
            self.delta.flags.insert(kui_records::DeltaFlags::OVERFLOWED);
        }
        let overflowed = self
            .delta
            .flags
            .contains(kui_records::DeltaFlags::OVERFLOWED);
        let mut resync = false;
        let mut rendered = None;
        let mut resized = false;
        if let Some(drawing) = &mut self.drawing {
            let want = (self.viewport.width.max(1), self.viewport.height.max(1));
            resized = drawing.target.size() != want;
            // Rasters this window's slots wait for have landed: its empty
            // delta is applied so they show.
            let landing = drawing.renderer.wants_glyph_landing();
            // The band draws: its empty delta carries the frame's time.
            let band = !shown && band_due;
            debug_assert!(
                shown || self.delta.is_empty(),
                "a frame not shown wrote nothing: a landing or the band applies an empty delta"
            );
            if shown || landing || band {
                let applied = drawing.renderer.apply(&self.delta);
                resync = applied.resync_requested;
                if applied.palette_bytes > 0 {
                    if let Some(color) = drawing.renderer.take_clear_color_changed() {
                        self.clear_background = Some(color);
                    }
                    if let Some((slot, alpha)) = drawing.renderer.take_clear_slot_non_opaque() {
                        tracing::warn!(
                            slot,
                            alpha,
                            "a translucent clear slot entry: the background keeps its colour"
                        );
                    }
                }
            }
            // An overflowed delta skips `fit` and `render`: the retained target
            // stays at its last drawn extent so the composite scissors to valid
            // texels and fills any exposed edge with the window's background,
            // while the next FULL resync frame draws the new layout.
            if !overflowed {
                let refit = drawing.fit(self.viewport) | drawing.take_reallocated();
                if shown || landing || refit || band {
                    let drawn = drawing.renderer.render(&drawing.target);
                    resync |= drawn.awaiting_resync;
                    rendered = Some(drawn);
                }
            }
        }
        // The clear slot's colour is the window's background too (`F-350`),
        // handed to the host once the palette stops moving: the native
        // background shows only where no drawable covers the window, so a
        // fade's in-between colours are never seen there. A delta the
        // renderer did not take (overflowed, or awaiting its FULL resync)
        // hands nothing over: its palette reached no one, and the resync's
        // writes the slot again.
        if !overflowed && !resync {
            self.flush_clear_background();
        }
        // A shown frame answers the FULL duty, unless the renderer asked
        // for another; a clean one leaves it owed, and a refit or landing
        // one's renderer may ask for it.
        if shown {
            self.full = resync;
        } else {
            self.full |= resync;
        }
        self.resync_run = if resync { self.resync_run + 1 } else { 0 };
        self.resync = resync && self.resync_run <= RESYNC_ASKS;
        self.delta.reset();
        self.builds += 1;
        // An owed repaint presents the target as it is; a new frame pays it
        // too. A lost device presents nothing, and the repaint stays owed.
        let lost = self.drawing.as_ref().is_some_and(Drawing::lost);
        self.device_lost = lost || rendered.as_ref().is_some_and(|report| report.device_lost);
        // The band changed, or emptied after a composite drew it: the
        // retained target is composited again under it.
        let band_work = !overflowed
            && self
                .drawing
                .as_ref()
                .is_some_and(|drawing| drawing.renderer.has_band_work());
        let drawn = match (&self.drawing, rendered.as_ref()) {
            (None, _) => Drawn::NoRenderer,
            (Some(_), None) => Drawn::Skipped,
            (Some(_), Some(report)) => Drawn::Rendered(report),
        };
        let present = Present::decide(shown, drawn, self.repaint_owed, band_work, lost);
        if overflowed && resized && present == Present::Composite {
            self.overflow_resize_presents += 1;
        }
        let outcome = classify_render_outcome(drawn);
        if present != Present::Nothing {
            self.repaint_owed = false;
        }
        if present != Present::RetainedAndComposite {
            self.clean += 1;
        }
        #[cfg(feature = "metrics")]
        {
            let counts = &self.counts;
            counts.builds.store(self.builds, Ordering::Relaxed);
            if let Some(drawing) = &self.drawing {
                let upload = drawing.renderer.counters().upload;
                counts.staged.store(upload.frames_staged, Ordering::Relaxed);
                let waits = upload.ring_waits + upload.upload_waits;
                counts.upload_waits.store(waits, Ordering::Relaxed);
            }
        }
        BuildOutcome::new(present != Present::Nothing, outcome)
    }
}

/// Classify what the renderer drew into the retained target for
/// [`FrameTimings::render_outcome`] (R4 ask 6).
const fn classify_render_outcome(drawn: Drawn<'_>) -> Option<RenderOutcome> {
    let report = match drawn {
        Drawn::NoRenderer => return None,
        Drawn::Skipped => return Some(RenderOutcome::Identical),
        Drawn::Rendered(report) => report,
    };
    if report.device_lost || report.awaiting_resync {
        return None;
    }
    Some(match report.outcome {
        kui_render::Outcome::IdenticalComposite => RenderOutcome::Identical,
        kui_render::Outcome::Damaged(rects) => RenderOutcome::Damaged(rects),
        kui_render::Outcome::Full => {
            let reason = match report.full_reason {
                Some(kui_render::FullReason::TargetChanged) => FullRenderReason::TargetChanged,
                Some(kui_render::FullReason::FullDelta) => FullRenderReason::FullDelta,
                Some(kui_render::FullReason::RowsWhole) => FullRenderReason::RowsWhole,
                Some(kui_render::FullReason::DamageLarge) => FullRenderReason::DamageLarge,
                Some(kui_render::FullReason::DamageOverflow) => FullRenderReason::DamageOverflow,
                Some(kui_render::FullReason::DamageUnbounded) => FullRenderReason::DamageUnbounded,
                Some(kui_render::FullReason::Forced) => FullRenderReason::Forced,
                None => FullRenderReason::Unspecified,
            };
            RenderOutcome::Full(reason)
        }
    })
}

impl<T: Drawable> UiCore<T> for CoreWindow {
    /// Pointer and key input waits in the window's [`Pending`], coalesced,
    /// for the next produce point; the scheduler times it itself. A
    /// trackpad sequence kui-core still holds open when another starts (a
    /// lift with no momentum) is ended first with a `Cancelled` wheel. While
    /// the window is covered the loop builds no frame, so input is
    /// dispatched as it arrives, and covering it flushes what waits and
    /// cancels any press. A resize or a scale change lays the window out
    /// in its new geometry (its device pixels and scale) from the next
    /// frame. The events the loop answers with a frame (a redraw, a
    /// resize, an un-occlusion) owe a repaint of the retained target. Every
    /// un-occlusion owes one, whatever the window knew of its cover: one
    /// the loop already knew of asks for no frame, and the next frame
    /// presents once more than it needed to.
    fn event(&mut self, event: &WindowEvent, now: Instant) -> bool {
        match event {
            WindowEvent::Input(input) => {
                if translate(input, &mut self.pending) && self.occluded {
                    self.dispatch(now);
                }
            }
            WindowEvent::PointerSignal(_) | WindowEvent::WheelSequence(_) => {
                if let Some(input) = wheel(event) {
                    if let WindowEvent::WheelSequence(sequence) = event {
                        self.follow(sequence.id, input);
                    }
                    self.pending.push(input);
                    if self.occluded {
                        self.dispatch(now);
                    }
                }
            }
            WindowEvent::Resized { geometry } | WindowEvent::ScaleFactorChanged { geometry } => {
                let (width, height) = geometry.physical_size();
                self.resize(Viewport {
                    width,
                    height,
                    scale: geometry.scale_factor as f32,
                });
                self.repaint_owed = true;
            }
            WindowEvent::Occluded { occluded: true } => {
                // No frame comes while covered: what waits is dispatched
                // now, and a held press ends.
                self.set_occluded(true);
                self.pending.push(Input::Cancel {
                    stamp: Stamp::at(now),
                });
                self.dispatch(now);
            }
            WindowEvent::Occluded { occluded: false } => {
                self.set_occluded(false);
                self.repaint_owed = true;
                self.phases.reanchor_wall();
                if std::mem::take(&mut self.ime_unmeasured) {
                    // The exposure frame stores the answer with its rects.
                    self.phases.owe_ime();
                }
            }
            WindowEvent::RedrawRequested => self.repaint_owed = true,
            WindowEvent::DisplayChanged {
                max_drawable_px, ..
            } => {
                self.max_drawable_px = *max_drawable_px;
                if let (Some((mw, mh)), Some(drawing)) = (*max_drawable_px, &mut self.drawing)
                    && drawing.ensure_capacity(mw, mh)
                {
                    self.repaint_owed = true;
                }
            }
            // A frame only for what the handlers or the motion cap left the
            // phases (a scheme's fade, a snapped or resumed motion); a
            // background alone reaches the host with no frame, as does a held
            // clear colour whose fade they ended with nothing left to draw.
            WindowEvent::ThemeChanged { scheme } if self.appearance.color_scheme != *scheme => {
                self.appearance.color_scheme = *scheme;
                self.notify_appearance(true);
                self.settle_locale(LocaleChange::NONE);
                return self.appearance_frame();
            }
            WindowEvent::SystemPreferencesChanged {
                reduce_motion,
                low_power,
            } if self.appearance.reduce_motion != *reduce_motion
                || self.appearance.low_power != *low_power =>
            {
                self.appearance.reduce_motion = *reduce_motion;
                self.appearance.low_power = *low_power;
                self.phases.set_motion_cap(os_motion_cap(self.appearance));
                self.notify_appearance(false);
                self.settle_locale(LocaleChange::NONE);
                return self.appearance_frame();
            }
            // In order with input: the input that came before it is
            // dispatched first (it would wait for the frame's produce
            // point, after the handlers). Then a frame only for what they
            // left the phases; covered, the loop takes none (the window
            // shows it when it uncovers). What a handler started leaves at
            // the iteration's hand-off.
            WindowEvent::App(event) => {
                if !self.pending.is_empty() {
                    self.dispatch(now);
                }
                self.notify_app_event(event);
                self.settle_locale(LocaleChange::NONE);
                return self.phases.wants_frame();
            }
            // In order with input, as an app event: the input that came
            // before it is dispatched under the old facts. The facts that
            // differ are set, the app's locale handlers run, and the
            // readers of both are marked at once, so a change no node
            // reads asks for no frame; a frame follows only for the
            // readers reached (covered, none until it shows).
            WindowEvent::LocaleChanged(facts) => {
                if !self.pending.is_empty() {
                    self.dispatch(now);
                }
                self.apply_locale(facts);
                return self.phases.wants_frame();
            }
            // In order with input, as an app event: a tip the input before
            // it showed is closed by the handlers before a frame declares it.
            WindowEvent::AppActiveChanged { active } if self.app_active != *active => {
                if !self.pending.is_empty() {
                    self.dispatch(now);
                }
                self.app_active = *active;
                self.notify_app_active();
                self.settle_locale(LocaleChange::NONE);
                return self.phases.wants_frame();
            }
            // In order with input, as an app event: the input that came
            // before it was made under the old settings, so it is dispatched
            // first, and a press after it reads the new ones. A frame only
            // for what that input left the phases.
            WindowEvent::InputPreferencesChanged(preferences)
                if self.phases.scroll_track_jumps() != preferences.scroll_track_jumps
                    || self.phases.full_keyboard_access() != preferences.full_keyboard_access =>
            {
                let dispatched = !self.pending.is_empty();
                if dispatched {
                    self.dispatch(now);
                }
                self.phases
                    .set_scroll_track_jumps(preferences.scroll_track_jumps);
                self.phases
                    .set_full_keyboard_access(preferences.full_keyboard_access);
                return dispatched && self.phases.wants_frame();
            }
            _ => {}
        }
        false
    }

    /// None while covered: a covered window does no work, and its core has
    /// stopped its loops and its band ([`Phases::set_occluded`]). With the
    /// device lost or the resync asks spent, only the input's next deadline:
    /// a lost device draws nothing again and each frame past the asks would
    /// overflow again, so no animation, no phase work and no reallocated
    /// target asks for one (a write, an input or an event still wakes the
    /// window, and its frame runs what waits). Otherwise one frame while the
    /// renderer waits for a FULL delta, for at most [`RESYNC_ASKS`] frames
    /// in a row, or while the target awaits its redraw.
    ///
    /// Otherwise one at every refresh while the phases have work at the last
    /// frame's planned time: a write deferred to the next frame, a lease's
    /// marks, a hover handler's, a live ease or palette fade, a band
    /// one-shot, a Paint wake due by then. Else the first frame on the glass
    /// at or after the next animation deadline or Paint wake (a loop's next
    /// perceptible step, a delayed start, a clock's next tick), on the
    /// frames' sample clock (`PresentAt`, F-446): the loop solves it against
    /// the live grid, work and lead (the pacer's, or the slots'), so the
    /// frame that shows the step is the first that samples at or after it,
    /// never one a refresh early that shows nothing, and a display, rate or
    /// grid change while it waits moves it with no word to the core. Else,
    /// or as well, the first frame at the input's next deadline (an armed
    /// long press or a node's deadline, which that frame's dispatch fires),
    /// whichever comes first, or none: an idle window asks for nothing.
    ///
    /// The hover chain is kept here too, after a frame with no present (a
    /// clean build) and after a flags change that asks for no frame, so a
    /// still pointer does not wait for the next input to leave what moved
    /// away. It reads plain fields: no clock, and no atomic but the menu
    /// words' two stores after a step that changed them.
    ///
    /// Covered, the step that ran before (an ingest's apply, an event's
    /// handler) builds no frame: its menu words go out here
    /// (`publish_commands`). Uncovered, the hover's re-test sends
    /// them.
    fn next_wake(&mut self, now: Instant) -> ControlFlow {
        if self.occluded {
            self.publish_commands();
            return ControlFlow::Break;
        }
        self.rehover(now);
        if self.device_lost || self.resync_run > RESYNC_ASKS {
            return self.input_wake();
        }
        let needs_redraw = self.drawing.as_ref().is_some_and(Drawing::needs_redraw);
        if self.resync || needs_redraw {
            return ControlFlow::Continue;
        }
        // Work at the last frame's sample: the next frame (how a live ease
        // or a node that repaints every frame gets every refresh). A step or
        // wake due only after it stays a present deadline once its time
        // has passed (F-446): the loop woke at the start it solved for
        // the first frame on the glass at or after it, which can come after
        // the deadline itself (a frame whose glass offset is short), and as
        // plain demand the pacer would plan that frame again from the clock,
        // a refresh or two later (the 1 Hz clock's second tick after a rate
        // change, kui-app's `paint_wakes`).
        let probe = self.target;
        if self.phases.wants_frame_at(probe) {
            return ControlFlow::Continue;
        }
        let paint = self.phases.next_paint_wake();
        if paint.is_some_and(|at| at <= probe) {
            return ControlFlow::Continue;
        }
        let anim = match (paint, self.phases.next_anim_deadline(probe)) {
            (Some(paint), Some(anim)) => Some(paint.min(anim)),
            (paint, anim) => paint.or(anim),
        }
        .map_or(ControlFlow::Break, ControlFlow::PresentAt);
        anim.merge(self.input_wake())
    }

    /// The waiting input is dispatched at the frame's clock sample, then
    /// the frame runs at the time it is expected on the glass, never `now`:
    /// on a paced window the pacer's glass estimate (`PaceStart::glass_ns`,
    /// F-449: its target, the latch its present call is aimed at, plus the
    /// display's floor of refreshes), else the scheduler slot's target;
    /// never earlier than the last frame's. A handler's writes show in it.
    /// Then the text client's slot is stored, with its IME mode, and the
    /// cursor goes out.
    ///
    /// A paced window moved onto the slots (its display lost its period)
    /// samples at the slot's target, with no floor: held at the last paced
    /// sample, the frames stand still for up to that floor (two refreshes
    /// on the 120 Hz panel) rather than jump back (ruling R3, 2026-11-28).
    fn build(&mut self, frame: &FrameContext) -> BuildOutcome {
        let info = &frame.produce.info;
        self.now = info.now;
        // From the target by addition: no clock read.
        let sample = frame.pace.map_or(info.target, |pace| {
            info.target + Duration::from_nanos(pace.glass_ns.saturating_sub(pace.target_ns))
        });
        let target = sample.max(self.target);
        self.target = target;
        // `stamp_ns`'s count, from the epoch read at open: a paced sample is
        // the pacer's own stamp back.
        let epoch = self.epoch;
        let stamp = move |at: Instant| {
            u64::try_from(at.saturating_duration_since(epoch).as_nanos())
                .unwrap_or(u64::MAX)
                .max(1)
        };
        let target_ns = stamp(target);
        #[cfg(feature = "metrics")]
        let mut probe = self.probe.take();
        #[cfg(feature = "metrics")]
        if let Some(p) = &mut probe {
            let visits = self.phases.visits();
            let planned_ns = stamp(info.target);
            let mut lease = self.phases.lease();
            (p.before)(&mut lease, frame.frame_id, planned_ns, target_ns, visits);
        }
        self.dispatch(self.now);
        let built = self.frame(target, target_ns);
        self.publish_ime();
        self.send_host_calls();
        if !built.present {
            self.wake_ime();
        }
        #[cfg(feature = "metrics")]
        if let Some(mut p) = probe {
            let visits = self.phases.visits();
            (p.after)(frame.frame_id, visits, built.present);
            self.probe = Some(p);
        }
        built
    }

    /// Covered: every owned inbox and latest map is drained whole into its
    /// state and its readers are marked, with no lane run; the frame after
    /// exposure shows it.
    fn ingest(&mut self, _now: Instant) {
        self.ingests += 1;
        // Before the drain takes each feed's lock: data a feed holds after
        // it wakes the window again; data before it, the drain takes.
        self.cover.fed.swap(false, Ordering::AcqRel);
        self.ingested += self.phases.ingest() as u64;
        // Published once the step is done.
        #[cfg(feature = "metrics")]
        self.counts.ingests.store(self.ingests, Ordering::Relaxed);
    }

    /// The text client's owed wake goes now, and the hover chain is kept
    /// against the frame just presented, outside the frame's work.
    fn presented_call(&mut self, record: &FrameTimings) {
        #[cfg(feature = "metrics")]
        {
            self.presents += 1;
            self.counts.frames.store(self.presents, Ordering::Relaxed);
        }
        self.wake_ime();
        self.rehover(self.now);
        #[cfg(feature = "metrics")]
        if let Some(p) = &mut self.probe
            && let Some(presented) = &mut p.presented
        {
            let replanned = self.last_replanned_frame == Some(record.frame_id);
            presented(record.frame_id, replanned);
        }
        #[cfg(feature = "metrics")]
        if let Some(p) = &mut self.probe
            && let Some(timings) = &mut p.timings
        {
            timings(record);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = record;
    }

    /// The pacer moved this frame to a later refresh target after its
    /// build, before its composite (pacing rule 7): it reaches the glass at
    /// the moved estimate (`pace.glass_ns`), except a move that drains a
    /// refresh of queue, which lands at the glass the frame had (rule 8's
    /// fall, [`PaceStart::glass_ns`]); the raised sample floor then puts
    /// live band emitters a refresh ahead of that frame's picture (F-800).
    /// The next frame samples on from `pace.glass_ns`, never before it, and
    /// live band emitters, which draw at composite time, are drawn at it
    /// ([`kui_render::WindowRenderer::note_replanned_target`], in the
    /// order it asks: render, replan, composite). The retained picture
    /// keeps what the build sampled (anim-core §1.3).
    fn replanned(&mut self, frame_id: u64, pace: PaceStart) {
        #[cfg(feature = "metrics")]
        {
            self.replans += 1;
            self.last_replanned_frame = Some(frame_id);
            self.counts.replans.store(self.replans, Ordering::Relaxed);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = frame_id;
        // The stamp's instant, by addition: no clock read.
        self.target = self
            .target
            .max(self.epoch + Duration::from_nanos(pace.glass_ns));
        if let Some(drawing) = &mut self.drawing
            && drawing.renderer.has_band_emitters()
        {
            let host_ns =
                u64::try_from(self.target.saturating_duration_since(self.epoch).as_nanos())
                    .unwrap_or(u64::MAX)
                    .max(1);
            drawing
                .renderer
                .note_replanned_target(PresentTime { host_ns });
        }
    }

    /// The pacer read paced frame `frame_id`'s presented time: the frame
    /// probe's `paced` hook is told, with the reading and the pacer's counts
    /// (`metrics`). Without `metrics` nothing is read.
    fn paced(&mut self, frame_id: Option<u64>, pacer: &Pacer, reading: Option<PaceReading>) {
        #[cfg(feature = "metrics")]
        if let Some(frame_id) = frame_id
            && let Some(p) = &mut self.probe
            && let Some(paced) = &mut p.paced
        {
            paced(frame_id, reading, pacer.counts());
        }
        #[cfg(not(feature = "metrics"))]
        let _ = (frame_id, pacer, reading);
    }

    /// The frame was drawn into the retained target but never reached the
    /// glass: the loop's retry frame must present it. The text client's
    /// owed wake goes now.
    fn skipped(&mut self, _frame_id: u64, _outcome: SlotOutcome) {
        self.repaint_owed = true;
        self.wake_ime();
    }

    /// The retained target, and the overlay band over it, are composited
    /// onto the drawable.
    fn encode(&mut self, target: &mut T) {
        if let Some(drawing) = &self.drawing {
            target.composite(drawing);
        }
    }

    /// The composite's submission fences the band's next slab writes when
    /// it drew the band (F-89); a composite with no band draw notes
    /// nothing ([`kui_render::WindowRenderer::note_band_submission`]).
    fn submitted(&mut self, _frame_id: u64, index: wgpu::SubmissionIndex) {
        if let Some(drawing) = &mut self.drawing
            && drawing.renderer.note_band_submission(index)
        {
            #[cfg(feature = "testing")]
            {
                self.band_submissions += 1;
            }
        }
    }

    /// The loop's catch-all hand-off, at the end of every iteration: the
    /// requests started where no frame or dispatch sends host calls after
    /// them (a covered window's ingest, a non-input event's handlers) leave
    /// here, at once. Also the host calls written there.
    ///
    /// The Edit menu's Undo and Redo are composed here, after the frame's
    /// present call, from the app undo hub and the focused field's report
    /// when either changed or the focus moved
    /// ([`Phases::compose_edit_menu`]): the menu reads them only as it
    /// opens, so no input's path to the glass pays the compose or its
    /// publish. Then what the hub's drops left waiting is freed and its
    /// over-grown lists shrunk ([`Phases::free_undo_drops`]: a redo list
    /// past 256 KiB a push dropped, groups past the limits, a clear),
    /// outside any input's handler, a covered window's too. Each is one
    /// compare of an inline byte when idle. The free runs inside the
    /// iteration's held-wake scope: an iteration that frees holds its wakes,
    /// and on `Again` its next frame, until it is done.
    fn hand_off(&mut self) {
        self.phases.compose_edit_menu();
        self.send_host_calls();
        self.hand_remembered();
        self.phases.free_undo_drops();
    }

    /// The loop ends: the app's close handlers run with the lease
    /// ([`SetupCx::on_close`]), then what app code started last leaves,
    /// theirs included. The window's outbox closes after this, as the
    /// phases drop (`kui_core::host::HostOutbox::close`): a request started
    /// later is refused (`HostRefused`).
    fn finish(&mut self) {
        for handler in std::mem::take(&mut self.on_close) {
            handler(&mut self.phases.lease());
        }
        self.send_host_calls();
        self.hand_remembered();
    }

    /// A background colour the host has not been given yet (`F-219`): the
    /// native window's goes to the main thread through the host-call cell
    /// here, after the frame's present call (or the event), and the
    /// surface's layer takes the colour returned.
    fn take_background(&mut self) -> Option<Color> {
        let color = self.pending_surface_background.take()?;
        if let Some(calls) = &self.host_calls {
            let mut next = HostCalls::default();
            next.set_background(color);
            calls.write(next);
        }
        Some(color)
    }
}

impl std::fmt::Debug for CoreWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreWindow")
            .field("phases", &self.phases)
            .field("viewport", &self.viewport)
            .field("builds", &self.builds)
            .field("clean", &self.clean)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use kui_render::{FrameReport, FullReason, Outcome};

    use super::*;

    fn report(
        outcome: Outcome,
        full_reason: Option<FullReason>,
        device_lost: bool,
        awaiting_resync: bool,
    ) -> FrameReport {
        FrameReport {
            frame: 1,
            outcome,
            full_reason,
            device_lost,
            awaiting_resync,
            ..FrameReport::default()
        }
    }

    /// A focus loss reaches the core as a blur with the same cause and
    /// the host's stamps.
    #[test]
    fn translate_keeps_a_focus_loss_s_cause() {
        let os = Instant::now();
        let received = os + Duration::from_millis(1);
        let timestamp = EventTimestamp::new(os, received, 0);
        let stamp = Stamp { os, received };
        for (cause, blur) in [
            (FocusLossCause::OwnSheet, BlurCause::OwnSheet),
            (FocusLossCause::OwnPanel, BlurCause::OwnPanel),
            (FocusLossCause::Elsewhere, BlurCause::Elsewhere),
        ] {
            let mut pending = Pending::new();
            let lost = InputEvent::WindowFocusLost { cause, timestamp };
            assert!(translate(&lost, &mut pending), "{cause:?}");
            let mut got = Vec::new();
            pending.drain(|input, _| got.push(*input));
            assert_eq!(got, [Input::Blur { stamp, cause: blur }], "{cause:?}");
        }
    }

    /// A press the menu took reaches the core's queue with the stamps the
    /// host gave it, the key-down's OS time first, in order after the
    /// command its item sent.
    #[test]
    fn translate_keeps_a_press_the_menu_took() {
        let mut pending = Pending::new();
        let os = Instant::now();
        let received = os + Duration::from_millis(2);
        let timestamp = EventTimestamp::new(os, received, 0);
        let command = InputEvent::Command {
            command: kui_types::Command::Undo,
            text: String::new(),
            seen: 0,
            repeat: false,
            timestamp,
        };
        assert!(translate(&command, &mut pending), "the control");
        assert!(translate(&InputEvent::MenuTook { timestamp }, &mut pending));
        let mut got = Vec::new();
        pending.drain(|input, _| got.push(*input));
        let stamp = Stamp { os, received };
        assert!(matches!(got[0], Input::Command { stamp: at, .. } if at == stamp));
        assert_eq!(got[1..], [Input::MenuTook { stamp }]);
    }

    /// A function key's press, F13 to F20 as a macro pad sends them,
    /// reaches the core named as the menu's shortcut with its number names
    /// it: winit's key, the host's key event and the core's name one key,
    /// kui-types' `NamedKey`, which the shortcut names too. The control:
    /// F1 to F12, which were named before. The menu's named keys and the
    /// space bar pair the same way.
    #[test]
    fn a_function_key_event_names_its_menu_shortcut_key() {
        use winit::keyboard::{Key as WinitKey, NamedKey as W};

        let winit = [
            W::F1,
            W::F2,
            W::F3,
            W::F4,
            W::F5,
            W::F6,
            W::F7,
            W::F8,
            W::F9,
            W::F10,
            W::F11,
            W::F12,
            W::F13,
            W::F14,
            W::F15,
            W::F16,
            W::F17,
            W::F18,
            W::F19,
            W::F20,
        ];
        for (n, winit) in (1..=20).zip(winit) {
            let event = kui_host::input::Key::from(WinitKey::Named(winit));
            let shortcut = kui_types::ShortcutKey::Function(n).named_key();
            assert_eq!(Some(key(&event)), shortcut.map(input::Key::Named), "F{n}");
        }
        use kui_types::{NamedKey as N, ShortcutKey};
        for (winit, shortcut) in [
            (W::Enter, ShortcutKey::Named(N::Enter)),
            (W::Backspace, ShortcutKey::Named(N::Backspace)),
            (W::Delete, ShortcutKey::Named(N::Delete)),
            (W::ArrowLeft, ShortcutKey::Named(N::ArrowLeft)),
            (W::ArrowRight, ShortcutKey::Named(N::ArrowRight)),
            (W::ArrowUp, ShortcutKey::Named(N::ArrowUp)),
            (W::ArrowDown, ShortcutKey::Named(N::ArrowDown)),
            (W::Home, ShortcutKey::Named(N::Home)),
            (W::End, ShortcutKey::Named(N::End)),
            (W::PageUp, ShortcutKey::Named(N::PageUp)),
            (W::PageDown, ShortcutKey::Named(N::PageDown)),
            (W::Space, ShortcutKey::Char(' ')),
        ] {
            let event = kui_host::input::Key::from(WinitKey::Named(winit));
            let named = shortcut.named_key().map(input::Key::Named);
            assert_eq!(Some(key(&event)), named, "{winit:?}");
        }
    }

    #[test]
    fn classify_render_outcome_covers_every_renderer_and_headless_case() {
        let damaged = report(Outcome::Damaged(5), None, false, false);
        let identical = report(Outcome::IdenticalComposite, None, false, false);
        let lost = report(Outcome::Full, Some(FullReason::FullDelta), true, false);
        let resync = report(Outcome::Full, Some(FullReason::FullDelta), false, true);

        assert_eq!(classify_render_outcome(Drawn::NoRenderer), None);
        assert_eq!(
            classify_render_outcome(Drawn::Skipped),
            Some(RenderOutcome::Identical)
        );
        assert_eq!(classify_render_outcome(Drawn::Rendered(&lost)), None);
        assert_eq!(classify_render_outcome(Drawn::Rendered(&resync)), None);
        assert_eq!(
            classify_render_outcome(Drawn::Rendered(&identical)),
            Some(RenderOutcome::Identical)
        );
        assert_eq!(
            classify_render_outcome(Drawn::Rendered(&damaged)),
            Some(RenderOutcome::Damaged(5))
        );
        let full_cases = [
            (
                Some(FullReason::TargetChanged),
                FullRenderReason::TargetChanged,
            ),
            (Some(FullReason::FullDelta), FullRenderReason::FullDelta),
            (Some(FullReason::RowsWhole), FullRenderReason::RowsWhole),
            (Some(FullReason::DamageLarge), FullRenderReason::DamageLarge),
            (
                Some(FullReason::DamageOverflow),
                FullRenderReason::DamageOverflow,
            ),
            (
                Some(FullReason::DamageUnbounded),
                FullRenderReason::DamageUnbounded,
            ),
            (Some(FullReason::Forced), FullRenderReason::Forced),
            (None, FullRenderReason::Unspecified),
        ];
        for (reason, expected) in full_cases {
            let full = report(Outcome::Full, reason, false, false);
            assert_eq!(
                classify_render_outcome(Drawn::Rendered(&full)),
                Some(RenderOutcome::Full(expected)),
                "full_reason {reason:?}"
            );
        }
    }

    #[cfg(feature = "metrics")]
    #[test]
    fn replanned_sets_counts_and_notifies_frame_probe_for_matching_frame_only() {
        use std::sync::atomic::{AtomicBool, AtomicU64};

        struct EmptyBody;
        impl Body for EmptyBody {}

        let wake = WakeSlot::new();
        let mut core = CoreWindow::new(
            Viewport {
                width: 800,
                height: 600,
                scale: 1.0,
            },
            &wake,
            Config::default(),
            |_| EmptyBody,
            None,
        );
        let counts = core.counts();
        let seen_frame = Arc::new(AtomicU64::new(0));
        let seen_replanned = Arc::new(AtomicBool::new(false));
        let hook_frame = Arc::clone(&seen_frame);
        let hook_replanned = Arc::clone(&seen_replanned);

        core.set_frame_probe(FrameProbe {
            before: Box::new(|_, _, _, _, _| {}),
            after: Box::new(|_, _, _| {}),
            presented: Some(Box::new(move |frame_id, replanned| {
                hook_frame.store(frame_id, Ordering::Relaxed);
                hook_replanned.store(replanned, Ordering::Relaxed);
            })),
            timings: None,
            paced: None,
        });

        let pace = PaceStart {
            target_ns: 16_666_666,
            glass_ns: 33_333_332,
            call_ns: 14_000_000,
            reserve_ns: 2_666_666,
            period_ns: 8_333_333,
            margin_ns: None,
            gpu_predicted_ns: None,
            lead_held: false,
        };
        UiCore::<()>::replanned(&mut core, 7, pace);
        assert_eq!(counts.replans(), 1);

        UiCore::<()>::presented_call(&mut core, &FrameTimings::new(7));
        assert_eq!(seen_frame.load(Ordering::Relaxed), 7);
        assert!(
            seen_replanned.load(Ordering::Relaxed),
            "frame 7 was replanned and must notify the probe with true"
        );
        assert_eq!(counts.replans(), 1);

        UiCore::<()>::presented_call(&mut core, &FrameTimings::new(8));
        assert_eq!(seen_frame.load(Ordering::Relaxed), 8);
        assert!(
            !seen_replanned.load(Ordering::Relaxed),
            "frame 8 was not replanned and must notify the probe with false"
        );
        assert_eq!(counts.replans(), 1);
    }

    /// The pacer's reading reaches the frame probe's `paced` hook with the
    /// frame id, the reading and the pacer's counts after it; a call with no
    /// frame (the loop's end) does not.
    #[cfg(feature = "metrics")]
    #[test]
    fn paced_hands_the_probe_the_reading_and_the_pacers_counts() {
        use std::sync::Mutex;

        use kui_frame::{PaceCounts, PaceDecision, PaceDisplay, RefreshKind};

        struct EmptyBody;
        impl Body for EmptyBody {}

        let wake = WakeSlot::new();
        let mut core = CoreWindow::new(
            Viewport {
                width: 800,
                height: 600,
                scale: 1.0,
            },
            &wake,
            Config::default(),
            |_| EmptyBody,
            None,
        );
        type Seen = Vec<(u64, Option<PaceReading>, PaceCounts)>;
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let hook = Arc::clone(&seen);
        core.set_frame_probe(FrameProbe {
            before: Box::new(|_, _, _, _, _| {}),
            after: Box::new(|_, _, _| {}),
            presented: None,
            timings: None,
            paced: Some(Box::new(move |frame_id, reading, counts| {
                hook.lock().expect("hook").push((frame_id, reading, counts));
            })),
        });
        // A pacer on a 120 Hz panel, its frames landing two refreshes after
        // their targets: the first judged reading probes the startup queue.
        const T: u64 = 8_333_333;
        let mut pacer = Pacer::new();
        pacer.follow(PaceDisplay {
            id: 1,
            period_ns: T,
            kind: RefreshKind::Adaptive,
        });
        let mut now = 1_000_000_000;
        let mut readings = Vec::new();
        for frame_id in 0..6 {
            let start = loop {
                match pacer.decide(now, 1_000_000) {
                    PaceDecision::Start(start) => break start,
                    PaceDecision::WaitUntil(at) => now = at,
                    other => panic!("{other:?}"),
                }
            };
            now = start.call_ns;
            pacer.on_present_called(frame_id, now, now);
            let reading = pacer.on_reading(frame_id, Some(start.target_ns + 2 * T));
            UiCore::<()>::paced(&mut core, Some(frame_id), &pacer, reading);
            readings.push((frame_id, reading, pacer.counts()));
        }
        assert!(pacer.counts().probes > 0, "{:?}", pacer.counts());
        UiCore::<()>::paced(&mut core, None, &pacer, None);
        assert_eq!(*seen.lock().expect("seen"), readings);
    }
}
