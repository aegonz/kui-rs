//! KUI v2 V1 T0 integration: the window task's frame loop under an injected
//! clock and a scripted link (loop-input plan). These are the agent-runnable
//! halves of the H08 gates:
//! - at most one published frame per slot at 1000 Hz synthetic pointer input;
//! - a wake with a free slot renders at once (within 1 ms);
//! - Resized frames are link-driven and uncapped (MR-15 step 1);
//! - 0 parked iterations with pending demand under an injected 1 ms delay.
//!
//! They also pin the loop's own mechanisms (V1-D09 and decisions 3, 7, 8):
//! - a registration deadline inside a free slot fires at the deadline, in
//!   that slot (`FrameInfo::now` is the deadline, `begin` stays V(k)), a
//!   pointer frame early in a slot fires one due earlier in it, and a frame
//!   labelled into the next slot rebuilds on its start, V(k+1), so a long
//!   press due before V(k+1) fires in it (F-1);
//! - a pointer at the refresh rate renders at once, while a pointer faster
//!   than it (2 or more distinct receipts in the previous slot) and content demand (a
//!   lane request, a state write through the `STATE` wake) produce at the
//!   L(k) deadline the loop arms on its link;
//! - a state write that moves a different button under a still pointer
//!   renders one frame, which already shows the hover;
//! - input is scheduled on its receive time, not on the OS event time it
//!   carries for latency attribution;
//! - L(k) reserves the GPU cost the render thread last reported on the
//!   wake slot, not the GPU budget (G-time);
//! - while the pointer is active (an event in the previous two slots, or
//!   its next event may land before L(k)) an animation waits for L(k), so a
//!   pointer event at the tick renders at once in a frame that fires the
//!   animation; an idle pointer leaves the animation at its tick;
//! - an idle window disarms the deadline it armed, also one it re-armed
//!   while an earlier deadline came due, so after its last frame only the
//!   link's idle-stop ticks wake it;
//! - a presented frame costs the window task no wake: the render thread
//!   stores its presented feedback, and the loop feeds it to the scheduler
//!   on its next iteration, whatever woke it (present-path decision 11);
//! - occlusion stops frames and the link, and exposure produces one frame;
//! - `FrameIntervalChanged` reaches the link and the next frame's period;
//! - a published frame carries the render-stage budget r(T) of its own
//!   refresh period (present-path V1-D18, native-rate amendment);
//! - a transient present skip re-produces (`RETRY`);
//! - a lane request signals only on its clear-to-pending edge, so a notify
//!   storm costs one demand wake per slot, none while occluded, and the
//!   registry's pending request is demand on the next wake of any kind;
//! - window focus reaches the frame step's activity, also through a devtools
//!   `window_focus` command, and so do the OS flags (Low Power, Reduce
//!   Motion; V1-D17), which the loop reads from the host's cell at the top
//!   of every iteration, with no window event: a flag stored with no wake
//!   applies at the next iteration, whatever wakes it (DLH-i);
//! - with `metrics`, every link tick the loop takes and every occlusion
//!   change reaches the window's hub (V1-D21), and a frame that waited for
//!   L(k) counts one `WaitedForLatch` slot outcome, a frame rendered at once
//!   none;
//! - an overrunning loop (every step longer than its slot) still sees
//!   `SHUTDOWN` and a closed event channel;
//! - a closed window's UI thread fires its exit notice once as it ends,
//!   before anything joins it;
//! - a panicking loop's UI thread sends one death notice, after its event
//!   receiver dropped, so the window takes no input (H07 cut 1);
//! - the loop runs on its window's own UI thread, at user-interactive QoS,
//!   inside the app's runtime (MOD-01).
//!
//! Run: `cargo test -p kui --features testing --test loop_t0_integration`.
//! With `KUI_T0_SEQUENCE_OUT=<path>` the scripted 1000 Hz scenario writes its
//! produce sequence there; the plan's neutrality check diffs it between
//! `metrics` on and off.
#![cfg(feature = "testing")]

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use kui::app::testing::{
    LoopHarness, LoopHarnessConfig, PresentedFrame, ProbeState, ProducedFrame,
};
use kui::app::wake::{WakeReason, WakeSlot};
use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, Empty, EventTimestamp, InputEvent,
    InteractionModifiers, LayoutCtx, LayoutModifiers, RectView, TextField, VStack, View,
    VisualModifiers, ZStack,
};
use kui::composites::{Button, PulseOpacity, Spinner};
use kui::event::{WindowEvent, WindowGeometry};
use kui::graphics::GpuCostSample;
use kui::input::{CursorStyle, Modifiers, MouseButton};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Rect, Size};
use kui::render::RenderContext;
use kui::scheduler::{FrameRegistration, SchedulerBinding};
use kui::state::Observable;
use kui::view_host::ViewFactory;
use kui::{DynView, Reactive, ReactiveContext};
use kui_frame::link_thread::{LinkControl, LinkThread};
use kui_frame::{
    Activity, Clock, ControlFlow, DeadlineGrid, FrameKind, LATCH_RESERVE, Lane, LinkSink, LinkTick,
    MIN_STAGE_COST_SAMPLES, ManualClock, Presented, RenderCost, StageBudgets, SystemClock,
    TickArrival, latch_reserve,
};
use tokio::sync::mpsc::error::TrySendError;

const PERIOD: Duration = Duration::from_millis(8);
/// How long after its vsync a late link's tick reaches the loop: 0.625 of
/// `PERIOD`, inside the 0.50 to 0.74 of a period that a CVDisplayLink's
/// callbacks take (macOS 27).
const LATE_TICK: Duration = Duration::from_millis(5);
const REFRESH: Duration = Duration::from_micros(8_333);
const SETTLE: Duration = Duration::from_secs(5);
/// Long enough, once the render thread has stored a frame's presented
/// feedback, for the loop to handle a wake if the store raised one. The
/// tests wait for the store itself (`LoopHarness::feedback_stored`), but
/// nothing can report that no wake is coming, so this wait is wall-clock.
///
/// A build that raises no such wake passes however long the loop takes: the
/// pause only gives a wake that should not exist the time to be counted.
/// Nothing else in these tests waits by the wall clock for the render
/// thread: a baseline is taken once it has caught up with the loop
/// ([`Manual::presented_count`]).
const FEEDBACK_PAUSE: Duration = Duration::from_millis(5);

fn size() -> Size {
    Size::new(400.0, 300.0)
}

fn empty() -> Box<dyn AnyView> {
    Box::new(Empty)
}

/// Whether no reason is pending on the slot, read without taking one; pair
/// it with the probe's locked parked snapshot.
fn wake_slot_is_empty(wake: &WakeSlot) -> bool {
    wake.pending().is_empty()
}

/// Even `n`: a pointer move. Odd `n`: the pointer leaves the window, which
/// always requests a redraw (hover teardown), so the stream carries
/// redraw-requesting pointer input at every other event.
fn pointer(at: Instant, n: u64) -> WindowEvent {
    let timestamp = EventTimestamp::new(at, at, n);
    if n.is_multiple_of(2) {
        WindowEvent::Input(InputEvent::MouseMoved {
            x: 20.0,
            y: 20.0,
            timestamp,
        })
    } else {
        WindowEvent::Input(InputEvent::MouseLeft { timestamp })
    }
}

fn assert_one_per_slot(frames: &[ProducedFrame]) {
    let slots: BTreeSet<u64> = frames.iter().map(|frame| frame.slot).collect();
    assert_eq!(
        slots.len(),
        frames.len(),
        "two published frames shared a slot: {frames:?}"
    );
}

fn published(state: &ProbeState) -> Vec<ProducedFrame> {
    state
        .frames
        .iter()
        .copied()
        .filter(|frame| frame.published)
        .collect()
}

#[derive(Default)]
struct ScriptState {
    /// The link reports late ticks (`TickArrival::Late`), as a
    /// CVDisplayLink's registration does. Read once, when the loop starts.
    late: bool,
    running: bool,
    starts: u64,
    deadline_arms: u64,
    armed: Option<Instant>,
    period: Option<Duration>,
    /// Holds the loop inside its next `arm_deadline`, before the new
    /// deadline replaces the armed one.
    gate: Option<Gate>,
}

/// A held `arm_deadline`: it reports the deadline being armed, then waits
/// for the test's release.
struct Gate {
    entered: mpsc::Sender<Instant>,
    release: mpsc::Receiver<()>,
}

/// The test's link: it records what the loop drives and fires nothing by
/// itself. The scenario delivers ticks and armed deadlines.
#[derive(Clone, Default)]
struct ScriptedLink(Arc<Mutex<ScriptState>>);

impl ScriptedLink {
    fn lock(&self) -> MutexGuard<'_, ScriptState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LinkControl for ScriptedLink {
    fn start(&self) {
        let mut state = self.lock();
        state.running = true;
        state.starts += 1;
    }

    fn stop(&self) {
        self.lock().running = false;
    }

    fn arm_deadline(&self, at: Instant) {
        let gate = self.lock().gate.take();
        if let Some(gate) = gate {
            gate.entered
                .send(at)
                .expect("the test waits for the re-arm");
            gate.release.recv().expect("the test releases the re-arm");
        }
        let mut state = self.lock();
        state.deadline_arms += 1;
        state.armed = Some(at);
    }

    fn disarm_deadline(&self) {
        self.lock().armed = None;
    }

    fn set_period(&self, period: Duration) {
        self.lock().period = Some(period);
    }

    fn tick_arrival(&self) -> TickArrival {
        if self.lock().late {
            TickArrival::Late
        } else {
            TickArrival::Punctual
        }
    }
}

/// A scripted scenario: manual time in 1 ms steps, grid ticks every
/// `PERIOD` while the loop runs its link, armed deadlines fired when due.
struct Manual {
    clock: Arc<ManualClock>,
    wake: Arc<WakeSlot>,
    link: ScriptedLink,
    harness: LoopHarness,
    base: Instant,
    next_tick: u32,
    period: Duration,
    /// How long after its vsync each tick is delivered: zero, or
    /// `LATE_TICK` on a late link.
    tick_delay: Duration,
}

impl Manual {
    fn start(view: ViewFactory) -> Self {
        Self::start_with(view, WakeSlot::new(), Duration::ZERO)
    }

    /// [`Self::start`] on the caller's wake slot, with each park delayed by
    /// `park_delay`.
    fn start_with(view: ViewFactory, wake: Arc<WakeSlot>, park_delay: Duration) -> Self {
        Self::start_with_period(view, wake, park_delay, PERIOD)
    }

    fn start_with_period(
        view: ViewFactory,
        wake: Arc<WakeSlot>,
        park_delay: Duration,
        period: Duration,
    ) -> Self {
        Self::start_on(view, wake, park_delay, period, ScriptedLink::default())
    }

    /// [`Self::start`] on a link whose ticks arrive late (CVDisplayLink):
    /// each is delivered `LATE_TICK` after the vsync it reports.
    fn start_late(view: ViewFactory) -> Self {
        let link = ScriptedLink::default();
        link.lock().late = true;
        Self::start_on(view, WakeSlot::new(), Duration::ZERO, PERIOD, link)
    }

    /// [`Self::start`] for a new window as the host opens one
    /// ([`LoopHarness::start_before_visible`]).
    fn start_before_visible(view: ViewFactory) -> Self {
        Self::launch(
            view,
            WakeSlot::new(),
            Duration::ZERO,
            PERIOD,
            ScriptedLink::default(),
            LoopHarness::start_before_visible,
        )
    }

    /// [`Self::start_with_period`] on `link`.
    fn start_on(
        view: ViewFactory,
        wake: Arc<WakeSlot>,
        park_delay: Duration,
        period: Duration,
        link: ScriptedLink,
    ) -> Self {
        Self::launch(view, wake, park_delay, period, link, LoopHarness::start)
    }

    /// [`Self::start_on`], with the harness started by `start`.
    fn launch(
        view: ViewFactory,
        wake: Arc<WakeSlot>,
        park_delay: Duration,
        period: Duration,
        link: ScriptedLink,
        start: fn(LoopHarnessConfig, ViewFactory) -> LoopHarness,
    ) -> Self {
        let base = Instant::now();
        let clock = Arc::new(ManualClock::new(base));
        let harness = start(
            LoopHarnessConfig {
                clock: clock.clone(),
                wake: Arc::clone(&wake),
                link: Box::new(link.clone()),
                period,
                size: size(),
                park_delay,
            },
            view,
        );
        let tick_delay = if link.lock().late {
            LATE_TICK
        } else {
            Duration::ZERO
        };
        let run = Self {
            clock,
            wake,
            link,
            harness,
            base,
            next_tick: 1,
            period,
            tick_delay,
        };
        run.settle();
        run
    }

    /// Wait for sent inputs and pending wake reasons to drain. The locked
    /// predicate pairs the parked probe with the wake-slot observation.
    fn settle(&self) -> ProbeState {
        self.harness.settle(SETTLE);
        self.harness.wait_until(SETTLE, |state| {
            state.parked && wake_slot_is_empty(&self.wake)
        })
    }

    fn now(&self) -> Instant {
        self.clock.now()
    }

    fn step_ms(&mut self) {
        self.clock.advance(Duration::from_millis(1));
        let now = self.clock.now();
        let due = {
            let mut state = self.link.lock();
            match state.armed {
                Some(at) if at <= now => {
                    state.armed = None;
                    Some(at)
                }
                _ => None,
            }
        };
        if let Some(at) = due {
            self.harness.fire_deadline(at);
            self.settle();
        }
        let tick_at = self.base + self.period * self.next_tick;
        if tick_at + self.tick_delay <= now {
            self.next_tick += 1;
            if self.link.lock().running {
                self.harness.tick(LinkTick {
                    timestamp: tick_at,
                    target: tick_at + self.period,
                    period: self.period,
                    native_period: self.period,
                });
                self.settle();
            }
        }
    }

    fn steps(&mut self, ms: u32) {
        for _ in 0..ms {
            self.step_ms();
        }
    }

    /// Step onto the next tick's delivery exactly and deliver it, also
    /// from off the millisecond grid (after `fire_armed`). No deadline may
    /// be armed before it: the jump would skip it.
    fn step_to_next_tick(&mut self) {
        let delivered = self.base + self.period * self.next_tick + self.tick_delay;
        let armed = self.link.lock().armed;
        assert!(armed.is_none_or(|at| at >= delivered), "{armed:?}");
        self.clock.set(delivered - Duration::from_millis(1));
        self.step_ms();
        assert_eq!(self.now(), delivered);
    }

    fn send(&mut self, event: WindowEvent) {
        self.harness.send(event);
        self.settle();
    }

    /// Wait for the loop to handle a wake the test raised outside `send`,
    /// `tick` and `fire_deadline`: its next wait after `parks` waits.
    fn parked_after(&self, parks: u64) -> ProbeState {
        self.harness
            .wait_until(SETTLE, |state| state.parks > parks && state.parked)
    }

    /// Publish the OS flags and wake the loop, as the host does after an OS
    /// notification changed them, and wait for the loop to handle the wake.
    fn set_os_activity(&mut self, low_power: bool, reduce_motion: bool) {
        let parks = self.harness.probe().parks;
        self.harness.set_os_activity(low_power, reduce_motion);
        self.parked_after(parks);
    }

    /// How many frames the presenter has received, once the render thread
    /// has caught up with the loop: the newest frame the loop published has
    /// reached the presenter, and the presented feedback of every frame it
    /// received is stored (PF-21). The loop is parked and the test holds
    /// the clock, so nothing publishes meanwhile.
    ///
    /// Every baseline of presented frames is taken here. The render thread
    /// presents on its own schedule, so the newest publication may still be
    /// on its way when the loop has parked: counted before it arrives, it
    /// shows up after the baseline as one frame too many.
    fn presented_count(&self) -> usize {
        self.harness.presented_through_published(SETTLE).len()
    }

    /// Wait until the presenter has received exactly `count` frames and the
    /// render thread has stored the last one's presented feedback, then for
    /// the loop to handle a wake if that store raised one
    /// ([`FEEDBACK_PAUSE`]).
    fn wait_presented(&self, count: usize) -> Vec<PresentedFrame> {
        let frames = self
            .harness
            .presented_until(SETTLE, |frames| frames.len() >= count);
        assert_eq!(
            frames.len(),
            count,
            "each published frame reaches the presenter once: {frames:?}"
        );
        self.harness.feedback_stored(SETTLE);
        std::thread::sleep(FEEDBACK_PAUSE);
        frames
    }

    /// Move the clock to exactly the deadline the loop armed on its link,
    /// fire it, and settle. Returns the deadline.
    fn fire_armed(&mut self) -> Instant {
        let at = self
            .link
            .lock()
            .armed
            .take()
            .expect("the loop armed a deadline on its link");
        self.clock.set(at);
        self.harness.fire_deadline(at);
        self.settle();
        at
    }

    /// Warm the stage-cost estimator with one published resize per slot,
    /// starting at slot 2 after mount work. The seed at PERIOD puts the
    /// latch at the tick; warm, it is 3.8 to 5.7 ms after it, since the
    /// counting presenter measures no GPU cost and g is the 0.5 ms
    /// unmeasured constant (G-time, decision 12). Each frame's sample waits
    /// for its presented feedback, which carries its render cost, so
    /// each resize waits for that feedback to be stored; the loop joins it
    /// on its next iteration, before it decides.
    /// Call immediately after `Manual::start`; returns at slot 9's tick.
    fn warm_stage_costs(&mut self) {
        self.warm_stage_costs_with(|run, _| {
            run.presented_count();
        });
    }

    /// [`Self::warm_stage_costs`], running `after` with each warm frame's
    /// id once the loop has published it, in place of the wait for its
    /// presented feedback.
    fn warm_stage_costs_with(&mut self, mut after: impl FnMut(&mut Self, u64)) {
        self.steps(16);
        let before = published(&self.harness.probe()).len();
        let mut width = 400_u32;
        for n in 0..MIN_STAGE_COST_SAMPLES {
            if n > 0 {
                self.steps(8);
            }
            width += 1;
            self.send(WindowEvent::Resized {
                geometry: WindowGeometry::from_logical_pixels(width, 300, 1.0),
            });
            let frame = *self.harness.probe().frames.last().expect("a frame");
            assert_eq!(
                (frame.at, frame.kind, frame.published),
                (self.now(), FrameKind::Resize, true),
                "a resize in a free slot renders at once"
            );
            let frame_id = self
                .harness
                .probe()
                .published_through
                .expect("the resize published");
            after(self, frame_id);
        }
        let state = self.harness.probe();
        assert_eq!(
            published(&state).len(),
            before + MIN_STAGE_COST_SAMPLES,
            "{state:?}"
        );
    }
}

fn write_sequence(state: &ProbeState) {
    let Ok(path) = std::env::var("KUI_T0_SEQUENCE_OUT") else {
        return;
    };
    let mut lines = String::new();
    for frame in &state.frames {
        let _ = writeln!(lines, "{} {:?} {}", frame.slot, frame.kind, frame.published);
    }
    std::fs::write(&path, lines).expect("write the T0 sequence");
}

#[test]
fn at_most_one_published_frame_per_slot_under_1000_hz_pointer_input() {
    let mut run = Manual::start(Box::new(empty));
    let start = run.harness.probe().frames.len();
    for n in 0..240_u64 {
        run.step_ms();
        let at = run.now();
        run.send(pointer(at, n));
    }
    let state = run.harness.settle(SETTLE);
    write_sequence(&state);
    let frames = published(&ProbeState {
        frames: state.frames[start..].to_vec(),
        ..state.clone()
    });
    assert_one_per_slot(&frames);
    assert!(
        frames.len() >= 26,
        "30 slots of redraw-requesting pointer input published {} frames",
        frames.len()
    );
    run.harness.shutdown();
}

#[test]
fn a_pointer_in_a_quiet_slot_renders_at_once() {
    let mut run = Manual::start(Box::new(empty));
    for _ in 0..40 {
        run.step_ms();
    }
    assert!(
        !run.link.lock().running,
        "an idle window stops its link after 2 idle slots"
    );
    let at = run.now();
    run.send(pointer(at, 1));
    let state = run.harness.settle(SETTLE);
    let frame = *state.frames.last().expect("a frame");
    assert!(
        frame.published,
        "the redraw-requesting pointer frame publishes"
    );
    assert_eq!(
        frame.at, at,
        "a free slot renders in the same iteration, before any tick"
    );
    run.harness.shutdown();
}

/// The loop hands cursor changes to the host through the window's
/// host-call cell and never waits for the host. The harness is a host that
/// takes nothing until the test does: a change wakes it once, the changes
/// after it wait in the cell while the loop keeps producing, the take gets
/// the newest, and the first change after the take wakes it again.
#[test]
fn a_cursor_change_wakes_the_host_once_until_it_takes_the_calls() {
    let mut run = Manual::start(Box::new(|| {
        Box::new(
            RectView::new()
                .size(120.0, 40.0)
                .cursor(CursorStyle::Pointer),
        ) as Box<dyn AnyView>
    }));
    run.steps(40);
    let first = run.harness.take_host_calls();
    assert_eq!(
        first.ime_allowed,
        Some(false),
        "the first frame tells the host that IME is off: {first:?}"
    );
    let woken = run.harness.host_call_wakes();
    assert_eq!(woken, 1, "the first frame's calls woke the host once");

    let moved = |run: &Manual, x: f32, tick: u64| {
        let at = run.now();
        WindowEvent::Input(InputEvent::MouseMoved {
            x,
            y: 20.0,
            timestamp: EventTimestamp::new(at, at, tick),
        })
    };
    let into_rect = moved(&run, 20.0, 1);
    run.send(into_rect);
    run.steps(16);
    assert_eq!(
        run.harness.host_call_wakes(),
        woken + 1,
        "entering the rect changed the cursor"
    );
    let produced = run.harness.probe().frames.len();
    let out_of_rect = moved(&run, 300.0, 2);
    run.send(out_of_rect);
    run.steps(16);
    assert!(
        run.harness.probe().frames.len() > produced,
        "the loop produces while the host has taken nothing"
    );
    assert_eq!(
        run.harness.host_call_wakes(),
        woken + 1,
        "a change before the host's take owes no wake"
    );
    assert_eq!(
        run.harness.take_host_calls().cursor,
        Some(CursorStyle::Default.to_winit()),
        "the take gets the newest cursor"
    );

    let back = moved(&run, 20.0, 3);
    run.send(back);
    run.steps(16);
    assert_eq!(
        run.harness.host_call_wakes(),
        woken + 2,
        "a change after the take wakes the host again"
    );
    assert_eq!(
        run.harness.take_host_calls().cursor,
        Some(CursorStyle::Pointer.to_winit())
    );
    run.harness.shutdown();
}

/// A focused text field hands the host IME and its caret's area. The area
/// follows the caret, and an unchanged IME state is not sent again.
#[test]
fn a_focused_text_field_hands_the_host_ime_and_its_caret_area() {
    let mut run = Manual::start(Box::new(|| {
        Box::new(Reactive::scope(|ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(TextField::new(value).placeholder("Name"))
            })
        })) as Box<dyn AnyView>
    }));
    run.steps(40);
    let first = run.harness.take_host_calls();
    assert_eq!(first.ime_allowed, Some(false), "{first:?}");
    assert_eq!(first.ime_area, None, "no text input is focused");

    let stamp = |run: &Manual, tick: u64| {
        let at = run.now();
        EventTimestamp::new(at, at, tick)
    };
    let focus = WindowEvent::Input(InputEvent::WindowFocusGained {
        timestamp: stamp(&run, 1),
    });
    run.send(focus);
    let click = WindowEvent::Input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 50.0,
        y: 20.0,
        modifiers: Modifiers::default(),
        timestamp: stamp(&run, 2),
    });
    run.send(click);
    run.steps(16);
    let focused = run.harness.take_host_calls();
    assert_eq!(
        focused.ime_allowed,
        Some(true),
        "a focused text field allows IME: {focused:?}"
    );
    let before = focused.ime_area.expect("and hands the host its caret");
    assert_eq!(before.width, 1, "the caret is one logical pixel wide");

    let commit = WindowEvent::Input(InputEvent::ImeCommit {
        text: "abc".to_owned(),
        timestamp: stamp(&run, 3),
    });
    run.send(commit);
    run.steps(16);
    let typed = run.harness.take_host_calls();
    assert_eq!(
        typed.ime_allowed, None,
        "IME stays allowed, and is not sent again"
    );
    let after = typed.ime_area.expect("the caret moved");
    assert!(
        after.x > before.x,
        "the area follows the caret: {before:?}, then {after:?}"
    );
    run.harness.shutdown();
}

#[test]
fn resized_frames_are_link_driven_and_uncapped() {
    let mut run = Manual::start(Box::new(empty));
    let start = run.harness.probe().frames.len();
    let mut width = 400_u32;
    for _ in 0..80 {
        run.step_ms();
        width += 1;
        run.send(WindowEvent::Resized {
            geometry: WindowGeometry::from_logical_pixels(width, 300, 1.0),
        });
    }
    for _ in 0..16 {
        run.step_ms();
    }
    let state = run.harness.settle(SETTLE);
    let frames = published(&ProbeState {
        frames: state.frames[start..].to_vec(),
        ..state.clone()
    });
    assert_one_per_slot(&frames);
    assert!(
        frames.len() >= 9,
        "10 slots of resizing published {} frames",
        frames.len()
    );
    let presented = run.harness.presented_until(SETTLE, |frames| {
        frames
            .last()
            .is_some_and(|frame| frame.viewport.width == width as f32)
    });
    assert_eq!(
        presented.last().map(|frame| frame.viewport.width),
        Some(width as f32)
    );
    run.harness.shutdown();
}

fn real_link(wake: &Arc<WakeSlot>) -> Box<dyn LinkControl> {
    let sink: Arc<dyn LinkSink> = wake.clone();
    Box::new(LinkThread::global().register(
        Box::new(DeadlineGrid::new(REFRESH, Arc::clone(&sink))),
        sink,
    ))
}

#[test]
fn no_park_with_pending_demand_under_a_1ms_delay() {
    let wake = WakeSlot::new();
    let link = real_link(&wake);
    let harness = LoopHarness::start(
        LoopHarnessConfig {
            clock: Arc::new(SystemClock),
            wake,
            link,
            period: REFRESH,
            size: size(),
            park_delay: Duration::from_millis(1),
        },
        Box::new(|| Box::new(Spinner::new()) as Box<dyn AnyView>),
    );
    std::thread::sleep(Duration::from_secs(1));
    let state = harness.probe();
    harness.shutdown();
    let frames = published(&state);
    eprintln!(
        "1 ms park delay over 1 s: {} iterations, {} parks, {} parks with pending demand unarmed, {} published",
        state.iterations,
        state.parks,
        state.parks_with_pending_unarmed,
        frames.len()
    );
    assert_eq!(
        state.parks_with_pending_unarmed, 0,
        "HOST-15: parked with demand and no wake armed"
    );
    assert_one_per_slot(&frames);
    assert!(
        frames.len() >= 90,
        "a spinner at 120 Hz published {} frames in 1 s",
        frames.len()
    );
}

#[test]
fn a_wake_with_a_free_slot_renders_within_1ms() {
    let wake = WakeSlot::new();
    let link = real_link(&wake);
    let mut harness = LoopHarness::start(
        LoopHarnessConfig {
            clock: Arc::new(SystemClock),
            wake,
            link,
            period: REFRESH,
            size: size(),
            park_delay: Duration::ZERO,
        },
        Box::new(empty),
    );
    let mut latencies = Vec::with_capacity(30);
    for trial in 0..30_u64 {
        std::thread::sleep(Duration::from_millis(40));
        let before = harness.probe().frames.len();
        let sent_at = Instant::now();
        harness.send(pointer(sent_at, 2 * trial + 1));
        let state = harness.wait_for_frames(before + 1, SETTLE);
        latencies.push(state.frames[before].at.saturating_duration_since(sent_at));
    }
    harness.shutdown();
    latencies.sort();
    let (p50, p90, max) = (latencies[15], latencies[27], latencies[29]);
    eprintln!("wake-to-produce over 30 trials: p50 {p50:?}, p90 {p90:?}, max {max:?}");
    assert!(
        p50 <= Duration::from_millis(1),
        "wake-to-produce p50 {p50:?}"
    );
}

/// Content demand that `raise` raises waits for the deadline the loop arms
/// on its link: nothing produces before it, the deadline lies inside the
/// slot after its start, and the frame starts exactly there.
fn assert_content_waits_for_the_armed_latch(run: &mut Manual, raise: impl FnOnce()) {
    // Warm the estimator, then slot 10's tick: the link runs, the slot is
    // free, the pointer is quiet, and the view's mount work is done. The
    // presents are held and the test stores each warm frame's feedback
    // with r = 1 ms, so a real present the machine's load slowed cannot
    // push the estimate past the slot: the warm samples are 1.5 ms
    // (g is the 0.5 ms unmeasured constant), and only the startup frame's
    // real sample stays among them. L(k) lies after the raise while the
    // largest sample is under 6.2 ms (PERIOD less the reserve).
    run.presented_count();
    let _hold = run.harness.hold_presents();
    run.warm_stage_costs_with(|run, frame_id| {
        run.wake.presented(Presented {
            frame_id,
            at: run.now(),
            exact: false,
            render_cost: Some(RenderCost {
                render: Duration::from_millis(1),
                present_call: Duration::ZERO,
            }),
        });
    });
    run.steps(8);
    assert!(run.link.lock().running);
    assert_eq!(run.link.lock().armed, None, "no demand before the raise");
    let before = run.harness.probe();
    let raised = run.now();
    #[cfg(feature = "metrics")]
    let waited = hub(run)
        .slot_outcomes(raised)
        .get(kui_frame::SlotOutcome::WaitedForLatch);
    raise();
    let state = run.parked_after(before.parks);
    assert_eq!(
        state.frames.len(),
        before.frames.len(),
        "content demand waits for L(k), not the slot start (V1-D09); a frame at \
         the raise means L(k) was at or before it, so the startup frame's real \
         sample was over 6.2 ms: {state:?}"
    );
    let armed = run
        .link
        .lock()
        .armed
        .expect("the loop armed L(k) on its link");
    assert!(
        armed > raised && armed < raised + PERIOD,
        "L(k) lies inside the slot, after its start: {:?}",
        armed.saturating_duration_since(raised)
    );
    let fired = run.fire_armed();
    let state = run.harness.probe();
    assert_eq!(state.frames.len(), before.frames.len() + 1, "{state:?}");
    let frame = state.frames[before.frames.len()];
    assert_eq!(frame.at, fired, "the frame starts at the armed deadline");
    assert_eq!(frame.kind, FrameKind::Content);
    assert!(frame.published);
    // The frame begins at V(k) and waited for L(k), inside its slot.
    #[cfg(feature = "metrics")]
    assert_eq!(
        hub(run)
            .slot_outcomes(fired)
            .get(kui_frame::SlotOutcome::WaitedForLatch),
        waited + 1,
        "the frame that waited for L(k) counts once"
    );
}

#[test]
fn a_pointer_at_the_refresh_rate_renders_at_once() {
    // At 60 Hz the cold latch is 1.867 ms after the tick, so "at once" and
    // "at L(k)" are different instants. At PERIOD (125 Hz) the exact cold
    // seed puts L(k) on the tick, and this test could not tell them apart.
    let period = Duration::from_nanos(16_666_667);
    let mut run =
        Manual::start_with_period(Box::new(empty), WakeSlot::new(), Duration::ZERO, period);
    run.step_to_next_tick(); // slot 1's tick
    let at = run.now();
    run.send(pointer(at, 1));
    let first = *run.harness.probe().frames.last().expect("a frame");
    assert_eq!(
        first.at, at,
        "the first pointer after a quiet slot renders at once"
    );
    run.step_to_next_tick(); // slot 2's tick: one event in slot 1, the refresh rate
    let before = run.harness.probe().frames.len();
    let received = run.now();
    run.send(pointer(received, 3));
    let state = run.harness.probe();
    assert_eq!(
        state.frames.len(),
        before + 1,
        "a pointer at the refresh rate does not wait for L(k): {state:?}"
    );
    let frame = state.frames[before];
    assert_eq!(frame.at, received);
    assert_eq!(frame.kind, FrameKind::Input);
    assert!(frame.published);
    // Neither pointer frame waited inside its slot.
    #[cfg(feature = "metrics")]
    assert_eq!(
        hub(&run)
            .slot_outcomes(received)
            .get(kui_frame::SlotOutcome::WaitedForLatch),
        0,
        "a frame rendered at once waited for no latch"
    );
    run.harness.shutdown();
}

#[test]
fn a_fast_pointer_frame_produces_at_the_armed_latch() {
    let mut run = Manual::start(Box::new(empty));
    run.warm_stage_costs();
    run.steps(8); // slot 10's tick
    let at = run.now();
    run.send(pointer(at, 1));
    let state = run.harness.probe();
    let first = *state.frames.last().expect("a frame");
    assert_eq!(
        first.at, at,
        "the first pointer after a quiet slot renders at once"
    );
    // A second event in slot 10 rides slot 11's frame, and makes the pointer
    // faster than the refresh rate there.
    let rendered = state.frames.len();
    run.steps(1);
    let second = run.now();
    run.send(pointer(second, 3));
    assert_eq!(
        run.harness.probe().frames.len(),
        rendered,
        "slot 10 already rendered"
    );
    run.steps(7); // slot 11's tick
    let before = run.harness.probe().frames.len();
    let received = run.now();
    run.send(pointer(received, 5));
    assert_eq!(
        run.harness.probe().frames.len(),
        before,
        "a fast pointer frame waits for L(k)"
    );
    let armed = run
        .link
        .lock()
        .armed
        .expect("the loop armed L(k) on its link");
    assert!(
        armed > received && armed < received + PERIOD,
        "L(k) lies inside the slot, after its start: {:?}",
        armed.saturating_duration_since(received)
    );
    // No further event: the armed deadline alone produces the frame.
    let fired = run.fire_armed();
    let state = run.harness.probe();
    assert_eq!(state.frames.len(), before + 1, "{state:?}");
    let frame = state.frames[before];
    assert_eq!(frame.at, fired, "the frame starts at the armed deadline");
    assert_eq!(frame.kind, FrameKind::Input);
    assert!(frame.published);
    run.harness.shutdown();
}

#[test]
fn a_pointer_is_scheduled_on_its_receipt_not_its_os_time() {
    // The OS saw the pointer in slot 10, 7 ms before the main thread
    // received it 1 ms into slot 11, which is free. Its receipt makes it the
    // first event after a quiet slot, in its own slot, so it renders at
    // once. Scheduled on its OS time it would wait for its successor, due a
    // period after the OS time and before the warm L(11), 3.8 to 5.7 ms
    // after the tick.
    let mut run = Manual::start(Box::new(empty));
    run.warm_stage_costs();
    run.steps(17); // slot 11's tick + 1 ms
    let received = run.now();
    let at = received - Duration::from_millis(7);
    let before = run.harness.probe().frames.len();
    run.send(WindowEvent::Input(InputEvent::MouseLeft {
        timestamp: EventTimestamp::new(at, received, 1),
    }));
    let state = run.harness.probe();
    assert_eq!(state.frames.len(), before + 1, "{state:?}");
    let frame = state.frames[before];
    assert_eq!(frame.at, received, "the frame renders at the receipt");
    assert_eq!(frame.kind, FrameKind::Input);
    assert!(frame.published);
    run.harness.shutdown();
}

/// With `metrics`: a frame's input-latency record measures from its input's
/// OS time, while the frame is scheduled on the receipt.
#[cfg(feature = "metrics")]
mod os_time_latency {
    use kui::component::{
        BuildContext, Element, EventContext, EventHandler, EventOutcome, LayoutCtx, View,
    };
    use kui::interaction::ElementId;
    use kui::layout::{BoxConstraints, Rect};
    use kui::render::RenderContext;

    use super::*;

    /// A leaf that asks for a redraw on every input event it receives, so
    /// each one rides the next frame's input-latency record.
    #[derive(Clone)]
    struct RedrawOnInput;

    struct RedrawOnInputElement {
        id: ElementId,
    }

    impl View for RedrawOnInput {
        type Element = RedrawOnInputElement;

        fn build(&self, _: &mut BuildContext) -> Self::Element {
            RedrawOnInputElement {
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _: &mut Self::Element, _: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for RedrawOnInputElement {
        fn element_id(&self) -> ElementId {
            self.id
        }

        fn layout(&mut self, constraints: BoxConstraints, _: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::new(100.0, 100.0))
        }

        fn render(&self, _: &mut RenderContext, _: Size) {}

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }

        fn participates_in_hit_testing(&self) -> bool {
            true
        }
    }

    impl EventHandler for RedrawOnInputElement {
        fn on_event(&mut self, _: &InputEvent, _: &EventContext, _: Rect) -> EventOutcome {
            EventOutcome::redraw()
        }
    }

    /// The pointer of `a_pointer_is_scheduled_on_its_receipt_not_its_os_time`,
    /// moving over a leaf that redraws for it: its frame still renders at
    /// the receipt, and the frame's record carries the OS time as its input
    /// stamps.
    #[test]
    fn a_pointer_frame_s_input_latency_is_measured_from_the_os_time() {
        let mut run = Manual::start(Box::new(|| Box::new(RedrawOnInput) as Box<dyn AnyView>));
        run.warm_stage_costs();
        run.steps(17); // slot 11's tick + 1 ms
        let received = run.now();
        let at = received - Duration::from_millis(7);
        let before = run.harness.probe().frames.len();
        run.send(WindowEvent::Input(InputEvent::MouseMoved {
            x: 50.0,
            y: 50.0,
            timestamp: EventTimestamp::new(at, received, 1),
        }));
        let state = run.harness.probe();
        assert_eq!(state.frames.len(), before + 1, "{state:?}");
        let frame = state.frames[before];
        assert_eq!(frame.at, received, "the frame renders at the receipt");
        assert!(frame.published);
        // The render thread commits the frame's record after it stores the
        // presented feedback, so wait for the record itself.
        let hub = hub(&run);
        let mut records = Vec::with_capacity(hub.ring().capacity());
        let end = Instant::now() + SETTLE;
        let record = loop {
            records.clear();
            hub.ring().latest(hub.ring().capacity(), &mut records);
            if let Some(record) = records.iter().find(|record| record.input_count > 0) {
                break *record;
            }
            assert!(
                Instant::now() < end,
                "the pointer frame's record is committed: {:?}",
                records
                    .iter()
                    .map(|record| (record.frame_id, record.input_count, record.outcome))
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        let os_time = kui_frame::timings::stamp_ns(at);
        assert_eq!(
            (
                record.input_count,
                record.input_oldest_ns,
                record.input_newest_ns
            ),
            (1, os_time, os_time),
            "the input-latency record measures from the OS time, not the receipt"
        );
        run.harness.shutdown();
    }
}

#[test]
fn a_pointer_at_the_refresh_rate_rides_the_animation_frame() {
    // A live chart under a crosshair: an endless animation that logs the
    // kind of every frame that fires it.
    let mut run = Manual::start(Box::new(empty));
    let fired = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&fired);
    let parks = run.harness.probe().parks;
    let _animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |info| {
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(info.kind);
                ControlFlow::Continue
            });
    run.parked_after(parks);
    let fired_kinds = || fired.lock().unwrap_or_else(PoisonError::into_inner).clone();

    // An idle pointer: the animation takes each slot at its tick, from
    // slot 1 on. Nine slots publish enough frames to warm the estimator:
    // L(k) is 3.8 to 5.7 ms after the tick. A frame's sample waits for its
    // presented feedback, so each slot waits for that feedback to be
    // stored, and the loop joins it at the next tick whatever the render
    // thread's pace.
    for _ in 0..9 {
        run.steps(8);
        run.presented_count();
    }
    // Slot 9's tick.
    let tick = run.now();
    let state = run.harness.probe();
    assert!(
        published(&state).len() >= MIN_STAGE_COST_SAMPLES,
        "{state:?}"
    );
    let frame = *state.frames.last().expect("a frame");
    assert_eq!((frame.at, frame.kind), (tick, FrameKind::Animation));
    // The pointer starts after that frame: its event rides slot 10's frame.
    run.send(pointer(tick, 2));
    let mut frames = run.harness.probe().frames.len();
    assert_eq!(frames, state.frames.len(), "slot 9 already rendered");

    // While the pointer is active each tick leaves the animation waiting
    // for L(k), and the pointer event at the tick produces at once, in a
    // frame that also fires the animation.
    for n in [4, 6, 8] {
        run.steps(8);
        let tick = run.now();
        assert_eq!(
            run.harness.probe().frames.len(),
            frames,
            "the animation waits for L(k) while the pointer is active"
        );
        let armed = run
            .link
            .lock()
            .armed
            .expect("the loop armed L(k) on its link");
        assert!(armed > tick && armed < tick + PERIOD, "{armed:?}");
        let firings = fired_kinds().len();
        run.send(pointer(tick, n));
        let state = run.harness.probe();
        assert_eq!(state.frames.len(), frames + 1, "{state:?}");
        let frame = state.frames[frames];
        assert_eq!((frame.at, frame.kind), (tick, FrameKind::Input));
        assert!(frame.published);
        let kinds = fired_kinds();
        assert_eq!(kinds.len(), firings + 1, "{kinds:?}");
        assert_eq!(
            kinds.last(),
            Some(&FrameKind::Input),
            "the pointer's frame fires the animation"
        );
        frames += 1;
    }

    // The pointer stops. The two slots after its last event still wait for
    // L(k), for an event that could come; the one after them is back at
    // its tick.
    for waited in 0..2 {
        run.step_to_next_tick();
        let tick = run.now();
        assert_eq!(run.harness.probe().frames.len(), frames + waited);
        let fired_at = run.fire_armed();
        assert!(fired_at > tick, "{fired_at:?}");
        let state = run.harness.probe();
        assert_eq!(state.frames.len(), frames + waited + 1, "{state:?}");
        let frame = state.frames[frames + waited];
        assert_eq!((frame.at, frame.kind), (fired_at, FrameKind::Animation));
    }
    run.step_to_next_tick();
    let state = run.harness.probe();
    assert_eq!(state.frames.len(), frames + 3, "{state:?}");
    let frame = state.frames[frames + 2];
    assert_eq!((frame.at, frame.kind), (run.now(), FrameKind::Animation));
    assert_eq!(
        fired_kinds().last(),
        Some(&FrameKind::Animation),
        "an idle pointer leaves the animation at its tick"
    );
    run.harness.shutdown();
}

/// The window passes its link's tick arrival to its scheduler. An endless
/// animation on a punctual link arms each next slot a quarter period after
/// its vsync, as a backup for the tick; on a late link (CVDisplayLink) it
/// arms the vsync itself.
#[test]
fn a_window_on_a_late_link_arms_each_slot_at_its_vsync() {
    for late in [false, true] {
        let mut run = if late {
            Manual::start_late(Box::new(empty))
        } else {
            Manual::start(Box::new(empty))
        };
        let parks = run.harness.probe().parks;
        let _animation =
            run.harness
                .scheduler()
                .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                    ControlFlow::Continue
                });
        run.parked_after(parks);
        run.steps(16);
        let tick = run.now();
        let frame = *run.harness.probe().frames.last().expect("a frame");
        assert_eq!(
            (frame.at, frame.kind),
            (tick, FrameKind::Animation),
            "late {late}"
        );
        let armed = run.link.lock().armed.expect("the next slot is armed");
        let expected = if late {
            tick + PERIOD
        } else {
            tick + PERIOD + PERIOD / 4
        };
        assert_eq!(armed, expected, "late {late}");
        run.harness.shutdown();
    }
}

/// On a late link, whose ticks reach the loop `LATE_TICK` after the vsync
/// they report, an endless animation renders each slot's frame at its
/// vsync, on the deadline the window armed there. The tick that follows
/// claims that frame and opens no second one.
#[test]
fn a_window_whose_ticks_arrive_late_renders_each_slot_at_its_vsync() {
    let mut run = Manual::start_late(Box::new(empty));
    let parks = run.harness.probe().parks;
    let _animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    // Through slot 3's vsync; slot 1's tick, the first, came at 13 ms.
    run.steps(24);
    let before = run.harness.probe().frames.len();
    run.steps(160);
    let state = run.harness.probe();
    let frames: Vec<(u64, Instant, FrameKind, bool)> = state.frames[before..]
        .iter()
        .map(|frame| (frame.slot, frame.at, frame.kind, frame.published))
        .collect();
    let expected: Vec<(u64, Instant, FrameKind, bool)> = (4..24)
        .map(|k| {
            let vsync = run.base + PERIOD * u32::try_from(k).unwrap();
            (k, vsync, FrameKind::Animation, true)
        })
        .collect();
    assert_eq!(frames, expected, "one frame per slot, at its vsync");
    run.harness.shutdown();
}

/// One firing of a test registration: the frame's slot, kind, V(k) and
/// start (`FrameInfo::now`), and the loop's clock when the closure ran.
#[derive(Clone, Copy, Debug)]
struct Firing {
    slot: u64,
    kind: FrameKind,
    begin: Instant,
    now: Instant,
    at: Instant,
}

/// A Paint registration that logs each firing and pauses itself (`Break`).
/// Its first firing takes the slot after `run`'s startup frame: it runs at
/// slot 1's tick, after which it rests until a `resume_at`.
fn logging_registration(run: &mut Manual) -> (FrameRegistration, Arc<Mutex<Vec<Firing>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (sink, clock) = (Arc::clone(&log), Arc::clone(&run.clock));
    let parks = run.harness.probe().parks;
    let registration =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |info| {
                sink.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(Firing {
                        slot: info.slot.0,
                        kind: info.kind,
                        begin: info.begin,
                        now: info.now,
                        at: clock.now(),
                    });
                ControlFlow::Break
            });
    run.parked_after(parks);
    run.steps(8); // slot 1's tick
    let firings = log.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(firings.len(), 1, "the first firing, at slot 1: {firings:?}");
    assert!(!registration.is_active(), "its Break pauses it");
    (registration, log)
}

fn firings(log: &Mutex<Vec<Firing>>) -> Vec<Firing> {
    log.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// F-1: a registration deadline inside a free slot (`resume_at`, or
/// `ControlFlow::WaitUntil`) fires at that deadline, in that slot, and its
/// frame publishes there. The frame's `begin` is V(k), before the deadline:
/// the registry admits the registration by the loop's clock sample, not by
/// V(k), so the step is not clean and the registration does not wait for
/// the next slot.
#[test]
fn a_registration_deadline_inside_a_free_slot_fires_in_that_slot() {
    let mut run = Manual::start(Box::new(empty));
    let (registration, log) = logging_registration(&mut run);
    run.steps(32);
    assert!(
        !run.link.lock().running,
        "an idle window stops its link after 2 idle slots"
    );
    let presented = run.presented_count();
    let before = run.harness.probe();
    let slot = 7_u32;
    let begin = run.base + PERIOD * slot;
    let deadline = begin + Duration::from_millis(3);
    assert!(run.now() < begin, "slot {slot} lies ahead");
    registration.resume_at(deadline);
    run.parked_after(before.parks);
    assert_eq!(
        run.link.lock().armed,
        Some(deadline),
        "the loop arms the registration's deadline on its link"
    );
    assert_eq!(run.fire_armed(), deadline);

    let fired = firings(&log);
    assert_eq!(fired.len(), 2, "it fired at its deadline: {fired:?}");
    let firing = fired[1];
    assert_eq!(firing.at, deadline, "{firing:?}");
    assert_eq!(firing.now, deadline, "the frame starts at it: {firing:?}");
    assert_eq!(firing.slot, u64::from(slot), "{firing:?}");
    assert_eq!(firing.begin, begin, "the frame keeps V(k): {firing:?}");
    assert_eq!(firing.kind, FrameKind::Animation);
    let state = run.harness.probe();
    let frames = &state.frames[before.frames.len()..];
    assert_eq!(frames.len(), 1, "one step, at the deadline: {frames:?}");
    assert_eq!(
        (frames[0].at, frames[0].slot, frames[0].published),
        (deadline, u64::from(slot), true),
        "the deadline's frame publishes in its free slot: {frames:?}"
    );
    let after = run
        .harness
        .presented_until(SETTLE, |frames| frames.len() > presented);
    assert_eq!(
        after.len(),
        presented + 1,
        "the frame reaches the presenter"
    );
    assert_eq!(run.link.lock().armed, None, "the idle loop arms nothing");
    run.steps(8 * 3);
    let after = run.harness.settle(SETTLE);
    assert_eq!(
        after.frames.len(),
        state.frames.len(),
        "nothing waits for the next slot"
    );
    assert_eq!(
        after.deadlines,
        before.deadlines + 1,
        "one deadline wake: the registration's own"
    );
    run.harness.shutdown();
}

/// F-1, the pointer's half: a pointer event early in a slot produces at
/// once, and its frame fires a registration whose deadline passed earlier
/// in that slot. The pointer is active, so the registration waits for L(k)
/// instead of producing at its deadline; the pointer frame, not the next
/// slot, then runs it.
#[test]
fn an_early_pointer_frame_fires_a_registration_due_earlier_in_its_slot() {
    let mut run = Manual::start(Box::new(empty));
    let (registration, log) = logging_registration(&mut run);
    // A pointer at the refresh rate, one redraw-requesting event at each
    // tick from slot 2 to 11: it publishes a frame per slot, which warms the
    // stage-cost estimate, and keeps the pointer active.
    for n in 0..10_u64 {
        run.steps(8);
        let at = run.now();
        run.send(pointer(at, 2 * n + 1));
    }
    let k = 12_u32;
    let begin = run.base + PERIOD * k;
    assert_eq!(
        run.now(),
        begin - PERIOD,
        "the last event was at slot 11's tick"
    );
    let due = begin + Duration::from_micros(500);
    let before = run.harness.probe();
    registration.resume_at(due);
    run.parked_after(before.parks);
    let latch = run
        .link
        .lock()
        .armed
        .expect("the registration waits for L(k) while the pointer is active");
    assert!(
        latch > begin + Duration::from_millis(1),
        "L(12) lies after the pointer event: {:?}",
        latch.saturating_duration_since(begin)
    );
    run.steps(8); // slot 12's tick
    run.step_ms();
    let pointer_at = run.now();
    assert_eq!(pointer_at, begin + Duration::from_millis(1));
    let before = run.harness.probe();
    assert_eq!(firings(&log).len(), 1, "nothing ran it before the pointer");
    run.send(pointer(pointer_at, 21));

    let state = run.harness.probe();
    let frames = &state.frames[before.frames.len()..];
    assert_eq!(frames.len(), 1, "{frames:?}");
    let frame = frames[0];
    assert_eq!(
        (frame.at, frame.slot),
        (pointer_at, u64::from(k)),
        "{frame:?}"
    );
    assert_eq!(frame.kind, FrameKind::Input);
    assert!(
        frame.published,
        "the pointer renders at once in its free slot"
    );
    let fired = firings(&log);
    assert_eq!(fired.len(), 2, "the pointer frame runs it: {fired:?}");
    let firing = fired[1];
    assert_eq!(
        (firing.at, firing.now),
        (pointer_at, pointer_at),
        "{firing:?}"
    );
    assert_eq!(
        (firing.slot, firing.begin),
        (u64::from(k), begin),
        "{firing:?}"
    );
    assert_eq!(firing.kind, FrameKind::Input, "the pointer's frame runs it");
    run.harness.shutdown();
}

/// F-1, the rebuild's half: a frame whose sample lies within the jitter
/// tolerance before V(k+1) is labelled into slot k+1 and starts at V(k+1)
/// (`FrameInfo::now`), so it fires a registration due between its sample and
/// V(k+1). Its rebuild reads the same clock. A stationary hold's long-press
/// deadline in that window fires the Rebuild-lane deadline registration,
/// which pauses itself; a rebuild on the earlier sample would find the long
/// press not yet due and lose it until the next input.
#[test]
fn a_frame_labelled_into_the_next_slot_fires_a_long_press_due_before_its_slot() {
    // 50 us short of 100 ms, so a press on the millisecond grid comes due
    // 50 us before a slot boundary.
    const HOLD: Duration = Duration::from_micros(99_950);
    let long_presses = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&long_presses);
    let mut run = Manual::start(Box::new(move || {
        let counter = Arc::clone(&counter);
        Box::new(
            RectView::new()
                .frame_size(100.0, 100.0)
                .on_long_press(HOLD, move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                }),
        ) as Box<dyn AnyView>
    }));
    let (registration, log) = logging_registration(&mut run);
    let k = 20_u32;
    let begin = run.base + PERIOD * k;
    let press_at = run.base + Duration::from_millis(60);
    let due = press_at + HOLD;
    let sample = begin - Duration::from_micros(100);
    assert!(
        sample < due && due < begin,
        "the long press comes due between the sample and V(k)"
    );

    run.steps(52);
    assert_eq!(run.now(), press_at);
    run.send(WindowEvent::Input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 50.0,
        y: 50.0,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::new(press_at, press_at, 1),
    }));
    run.steps(92); // V(19)
    assert_eq!(run.now(), begin - PERIOD);
    assert!(
        !run.link.lock().running,
        "an idle window stops its link after 2 idle slots"
    );
    assert_eq!(
        run.link.lock().armed,
        Some(due),
        "the loop arms the long press's deadline on its link"
    );
    assert_eq!(long_presses.load(Ordering::SeqCst), 0);

    // Another registration comes due 100 us before V(20), inside the jitter
    // tolerance: the step at its deadline is labelled into slot 20.
    let before = run.harness.probe();
    registration.resume_at(sample);
    run.parked_after(before.parks);
    assert_eq!(run.fire_armed(), sample);

    let state = run.harness.probe();
    let frames = &state.frames[before.frames.len()..];
    assert_eq!(frames.len(), 1, "one step, at the sample: {frames:?}");
    assert_eq!(
        (frames[0].at, frames[0].slot, frames[0].published),
        (sample, u64::from(k), true),
        "the step is labelled into slot {k} and publishes: {frames:?}"
    );
    let fired = firings(&log);
    assert_eq!(fired.len(), 2, "{fired:?}");
    assert_eq!(
        (fired[1].at, fired[1].begin, fired[1].now),
        (sample, begin, begin),
        "the frame starts at V({k}), after its sample: {:?}",
        fired[1]
    );
    assert_eq!(
        long_presses.load(Ordering::SeqCst),
        1,
        "the frame that fired the long press's deadline registration fires \
         the long press: its rebuild reads the frame's start, V({k}), not \
         the earlier sample"
    );
    assert_eq!(run.link.lock().armed, None, "the consumed deadline disarms");
    run.steps(8 * 3);
    assert_eq!(
        long_presses.load(Ordering::SeqCst),
        1,
        "it fires once per press"
    );
    run.harness.shutdown();
}

#[test]
fn a_lane_request_in_a_free_slot_produces_at_the_armed_latch() {
    let mut run = Manual::start(Box::new(empty));
    let scheduler = Arc::clone(run.harness.scheduler());
    assert_content_waits_for_the_armed_latch(&mut run, || {
        scheduler.request_frame(Lane::Paint);
    });
    run.harness.shutdown();
}

#[test]
fn a_state_write_produces_through_the_state_wake() {
    let value = Observable::new(0_u32);
    let read = value.clone();
    let mut run = Manual::start(Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(&read);
            Empty
        })) as Box<dyn AnyView>
    }));
    // The write marks the scope on the dirty registry, which wakes the loop
    // with `STATE` and no lane: only the pending marks make it demand.
    assert_content_waits_for_the_armed_latch(&mut run, || value.set(1));
    run.harness.shutdown();
}

/// A state write that moves a different button under a still pointer renders
/// one frame. That frame's post-layout hover refresh hovers the button, whose
/// hover binding write marks it for rebuild; the frame runs that rebuild
/// before it renders. So the hover shows in the frame that moved the button,
/// and no frame follows it to draw the same frame again.
#[test]
fn a_button_moved_under_a_still_pointer_renders_one_frame() {
    let lifted = Observable::new(false);
    let view_lifted = lifted.clone();
    let mut run = Manual::start(Box::new(move || {
        let lifted = view_lifted.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            // Each button is 56 tall (40 of content and its padding): A spans
            // y 40..96 below the 40-tall spacer, and B 56..112 once the
            // spacer is gone, so a pointer at y 80 rests on A, then on B.
            let spacer = if ctx.read(&lifted) { 0.0 } else { 40.0 };
            VStack::new((
                RectView::new().size(100.0, spacer),
                Button::new(RectView::new().size(100.0, 40.0)),
                Button::new(RectView::new().size(100.0, 40.0)),
            ))
            .spacing(0.0)
        })) as Box<dyn AnyView>
    }));
    run.steps(8);
    let now = run.now();
    run.send(WindowEvent::Input(InputEvent::MouseMoved {
        x: 50.0,
        y: 80.0,
        timestamp: EventTimestamp::new(now, now, 1),
    }));
    // Until the link stops: the pointer's frames are done.
    let mut periods = 0;
    while run.link.lock().running {
        assert!(periods < 8, "the link still runs {periods} periods on");
        run.steps(8);
        periods += 1;
    }
    let before = run.harness.settle(SETTLE);

    lifted.set(true);
    run.parked_after(before.parks);
    run.steps(8 * 8);
    let state = run.harness.settle(SETTLE);

    let frames = published(&state).len() - published(&before).len();
    assert_eq!(
        frames, 1,
        "the frame that moved B under the pointer shows its hover, and no frame \
         follows it: {state:?}"
    );
    run.harness.shutdown();
}

/// G-time (decision 12) and the join: the late latch takes each published
/// frame's own render cost and GPU time, the GPU time from the present
/// call's return, not the GPU budget. The presents are held while the
/// estimator warms, so the render thread stores nothing over the test's
/// feedback: for each warm frame the test stores what the render thread
/// would, in its order (the GPU sample, the frame-tagged GPU time, then
/// the presented feedback with r = 1 ms and a 0.3 ms present call inside
/// it), and the GPU time is 4 ms from the submit's return. Every warm
/// sample is u + r + (g - present call) = 0 + 1 + 3.7 ms (the loop's clock
/// stands still inside a step). That is above the startup frame's sample,
/// so the p95 is 4.7 ms and L(k) lies 1.5 ms after the tick. Counting the
/// present call twice (5 ms) would put it at 1.2 ms, and g at its budget
/// (2.38 ms at `PERIOD`) at 2.8 ms.
#[test]
fn the_late_latch_reserves_the_gpu_cost_the_render_thread_reported() {
    let mut run = Manual::start(Box::new(empty));
    // The startup frame's feedback is stored, and nothing else is on its
    // way.
    run.presented_count();
    let _hold = run.harness.hold_presents();
    let (render, present_call, gpu) = (
        Duration::from_millis(1),
        Duration::from_micros(300),
        Duration::from_millis(4),
    );
    run.warm_stage_costs_with(|run, frame_id| {
        run.wake.note_gpu_cost(GpuCostSample::Fresh(gpu));
        run.wake.note_gpu_frame_cost(frame_id, gpu);
        run.wake.presented(Presented {
            frame_id,
            at: run.now(),
            exact: false,
            render_cost: Some(RenderCost {
                render,
                present_call,
            }),
        });
    });
    run.steps(8); // slot 10's tick
    let tick = run.now();
    assert_eq!(run.link.lock().armed, None, "no demand before the request");
    let before = run.harness.probe();
    run.harness.scheduler().request_frame(Lane::Paint);
    run.parked_after(before.parks);
    let armed = run
        .link
        .lock()
        .armed
        .expect("the loop armed L(k) on its link");
    assert_eq!(
        armed.saturating_duration_since(tick),
        PERIOD - (render + (gpu - present_call) + latch_reserve(LATCH_RESERVE)),
        "L(k) = V(k+1) - (p95(u + r + g) + m + h + a), g from the present call's return"
    );
    run.harness.shutdown();
}

/// The frame records carry every term the late latch
/// summed, and the latch they produced, so a sitting can attribute a gap.
/// Each joined frame's record holds its u, r and GPU term (the counting
/// presenter measures no GPU time, so g is the 0.5 ms unmeasured
/// constant), and the next frame's record holds the estimate its slot's
/// L(k) came from: the p95 of those samples (with nine, the largest), the
/// reserve after it, and L(k) itself, the deadline the loop armed.
#[cfg(feature = "metrics")]
#[test]
fn every_term_the_late_latch_sums_reaches_the_frame_records() {
    use kui_frame::timings::stamp_ns;

    let mut run = Manual::start(Box::new(empty));
    run.warm_stage_costs();
    run.steps(8); // slot 10's tick
    let tick = run.now();
    let before = run.harness.probe();
    run.harness.scheduler().request_frame(Lane::Paint);
    run.parked_after(before.parks);
    let latch = run.fire_armed();
    let frame_id = run
        .harness
        .probe()
        .published_through
        .expect("the paint frame published");
    let hub = hub(&run);
    let mut records = Vec::with_capacity(hub.ring().capacity());
    let end = Instant::now() + SETTLE;
    let paint = loop {
        records.clear();
        hub.ring().latest(hub.ring().capacity(), &mut records);
        if let Some(record) = records.iter().find(|record| record.frame_id == frame_id) {
            break *record;
        }
        assert!(
            Instant::now() < end,
            "the paint frame's record is committed"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    // The paint frame's commit carried the last warm frame's terms.
    let samples: Vec<(u64, u64)> = records
        .iter()
        .filter(|record| record.frame_id < frame_id && record.latch_gpu_ns.is_some())
        .map(|record| {
            assert_eq!(
                record.latch_gpu_ns,
                Some(500_000),
                "frame {}: the unmeasured constant",
                record.frame_id
            );
            let sample = record
                .latch_sample_ns()
                .expect("u, r and g are all on the record");
            (record.frame_id, sample)
        })
        .collect();
    assert_eq!(
        samples.len(),
        1 + MIN_STAGE_COST_SAMPLES,
        "the startup frame and the warm frames were joined: {samples:?}"
    );
    let largest = samples.iter().map(|&(_, sample)| sample).max();
    assert_eq!(
        paint.latch_estimate_ns, largest,
        "the estimate is the p95 of the exported samples"
    );
    let reserve = latch_reserve(LATCH_RESERVE);
    assert_eq!(
        paint.latch_reserve_ns,
        Some(u64::try_from(reserve.as_nanos()).expect("ns"))
    );
    assert_eq!(paint.latch_point_ns, Some(stamp_ns(latch)), "L(k) as armed");
    let estimate = Duration::from_nanos(paint.latch_estimate_ns.expect("an estimate"));
    assert_eq!(
        latch,
        tick + PERIOD - (estimate + reserve),
        "L(k) = V(k+1) - (estimate + reserve), both read from the record"
    );
    run.harness.shutdown();
}

/// The window's timings count the frames the join drops, apart. The
/// presents are held and the test stores each frame's feedback. The first
/// frame's carries no render cost (as a rider configure's does), so it is
/// abandoned. The next seven are presented while the GPU sample is fresh,
/// so each waits for its own GPU time, which never comes; eight frames
/// later the next frames take their entries, and each counts as lapped.
#[cfg(feature = "metrics")]
#[test]
fn the_window_timings_count_the_frames_the_join_drops() {
    let mut run = Manual::start(Box::new(empty));
    run.presented_count();
    let _hold = run.harness.hold_presents();
    let mut frames = Vec::with_capacity(2 * MIN_STAGE_COST_SAMPLES);
    for _ in 0..2 {
        run.warm_stage_costs_with(|run, frame_id| {
            run.wake
                .note_gpu_cost(GpuCostSample::Fresh(Duration::from_millis(1)));
            run.wake.presented(Presented {
                frame_id,
                at: run.now(),
                exact: false,
                render_cost: (!frames.is_empty()).then_some(RenderCost {
                    render: Duration::from_millis(1),
                    present_call: Duration::ZERO,
                }),
            });
            frames.push(frame_id);
        });
    }
    run.steps(8);
    assert!(
        frames.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "consecutive ids, so the second round maps onto the first: {frames:?}"
    );
    let hub = hub(&run);
    assert_eq!(
        (hub.latch_joins_abandoned(), hub.latch_joins_lapped()),
        (1, MIN_STAGE_COST_SAMPLES as u64 - 1)
    );
    run.harness.shutdown();
}

/// PF-21: a baseline of presented frames counts a publication that is still
/// on its way to the presenter. The render thread is held inside its present
/// here, as a descheduled one is, while the loop publishes a frame and
/// parks. A baseline that only gave the render thread some time (20 ms)
/// returned without that frame; released later, it arrived after the
/// baseline, and a test that then waited for "one more frame" saw two.
#[test]
fn a_presented_baseline_counts_a_frame_still_on_its_way_to_the_presenter() {
    let mut run = Manual::start(Box::new(empty));
    // Slot 2's tick, a free slot: after the startup frame nothing takes
    // slot 1 or slot 2.
    run.steps(16);
    let before = run.presented_count();
    let hold = run.harness.hold_presents();
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(401, 300, 1.0),
    }); // renders at once in slot 2
    let state = run.harness.probe();
    let frame = *state.frames.last().expect("a frame");
    assert_eq!(
        (frame.at, frame.kind, frame.published),
        (run.now(), FrameKind::Resize, true),
        "the resize publishes a frame: {:?}",
        state.frames
    );
    assert_eq!(
        run.harness.presented_until(Duration::ZERO, |_| true).len(),
        before,
        "the held presenter has not received it"
    );
    // Long after a baseline that does not wait for the frame has returned.
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        drop(hold);
    });
    assert_eq!(
        run.presented_count(),
        before + 1,
        "the baseline waits for the published frame"
    );
    release.join().expect("the release thread");
    let presented = run.harness.presented_until(Duration::ZERO, |_| true);
    assert_eq!(
        presented.last().map(|frame| frame.frame_id),
        state.published_through,
        "the last frame the presenter received is the newest the loop published"
    );
    run.harness.shutdown();
}

/// PPD-4: the presenter stays held until every hold is dropped. Two holds
/// are taken, a frame is published into the held presenter, and the first
/// hold is dropped: the frame waits for the second. A gate that keeps one
/// flag clears it at the first drop, while the second hold is alive, and
/// lets the frame through.
#[test]
fn a_presenter_held_twice_stays_held_until_both_holds_drop() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(16); // slot 2's tick: a free slot
    let before = run.presented_count();
    let first = run.harness.hold_presents();
    let second = run.harness.hold_presents();
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(401, 300, 1.0),
    }); // renders at once in slot 2
    let state = run.harness.probe();
    let frame = *state.frames.last().expect("a frame");
    assert_eq!(
        (frame.kind, frame.published),
        (FrameKind::Resize, true),
        "the resize publishes a frame into the held presenter: {:?}",
        state.frames
    );

    drop(first);
    assert_eq!(
        run.harness
            .presented_until(Duration::from_millis(250), |frames| frames.len() > before)
            .len(),
        before,
        "one hold is still alive, so the presenter has not received the frame"
    );

    drop(second);
    assert_eq!(
        run.presented_count(),
        before + 1,
        "both holds are dropped, so the frame is presented"
    );
    run.harness.shutdown();
}

/// A harness joined after its loop panicked while a test still holds the
/// presenter. The loop's unwind joins the render thread, which sits in the
/// held present, so the teardown releases the hold first.
fn teardown_releases_a_held_present(teardown: Teardown) {
    let mut run = Manual::start(Box::new(empty));
    run.steps(16); // slot 2's tick: a free slot
    let hold = run.harness.hold_presents();
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(401, 300, 1.0),
    });
    let state = run.harness.probe();
    let frame = *state.frames.last().expect("a frame");
    assert_eq!(
        (frame.kind, frame.published),
        (FrameKind::Resize, true),
        "the resize publishes a frame into the held presenter: {:?}",
        state.frames
    );
    let (done, finished) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        teardown.finish(run);
        let _ = done.send(());
    });
    assert!(
        finished.recv_timeout(SETTLE).is_ok(),
        "the teardown waited on the held present"
    );
    worker.join().expect("the teardown thread");
    drop(hold);
}

#[test]
fn a_panicked_harness_releases_a_held_present() {
    teardown_releases_a_held_present(Teardown::Panic);
}

/// PF-14 (present-path decision 11): the render thread stores each presented
/// frame's feedback on the wake slot without a wake. A steady animation
/// therefore wakes the window task once per slot, on its link tick, and never
/// for a presented frame. The feedback alone does not advance the loop; the
/// next iteration, whatever woke it, feeds it to the scheduler.
#[test]
fn a_presented_frame_costs_the_window_task_no_wake() {
    const FRAMES: usize = 12;
    let mut run = Manual::start(Box::new(empty));
    let parks = run.harness.probe().parks;
    let _animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    // Slots 1 and 2: the animation holds each slot at its tick before the
    // count starts.
    run.steps(16);
    let base = run.presented_count();
    let before = run.harness.settle(SETTLE);
    let mut quiet = before.clone();
    let mut last = None;
    for n in 1..=FRAMES {
        run.steps(8); // the slot's tick produces its frame, and the loop waits
        quiet = run.harness.probe();
        last = run.wait_presented(base + n).last().copied();
    }
    let last = last.expect("the animation presented frames");
    let state = run.harness.probe();
    let wakes = state.wakes - before.wakes;
    let ticks = state.link_ticks - before.link_ticks;
    let deadlines = state.deadlines - before.deadlines;
    let fed = state.presented_feedback - before.presented_feedback;
    eprintln!(
        "{FRAMES} presented animation frames: {wakes} wakes ({ticks} link, {deadlines} deadline), \
         {} wakes besides ticks and deadlines, {fed} presented feedback fed to the scheduler, \
         {} iterations after the last frame was presented",
        wakes.saturating_sub(ticks + deadlines),
        state.iterations - quiet.iterations
    );
    assert_eq!(ticks, FRAMES as u64, "one link tick per slot");
    assert_eq!(
        published(&state).len() - published(&before).len(),
        FRAMES,
        "one published frame per slot"
    );
    assert!(
        wakes <= ticks + deadlines,
        "{wakes} wakes for {ticks} link ticks and {deadlines} deadlines: a presented frame woke \
         the window task"
    );
    assert_eq!(
        state.iterations, quiet.iterations,
        "presented feedback alone does not advance the loop"
    );
    // Each frame's feedback is fed once, on an iteration something else
    // woke. That is the next tick's, or the second iteration of the frame's
    // own tick (the loop iterates once more after a `Produce`) when the
    // render thread has stored it by then. The two threads race for that,
    // so the frame before the first tick and the last frame may each fall
    // on either side of the count.
    let frames = FRAMES as u64;
    assert!(
        (frames - 1..=frames + 1).contains(&fed),
        "each presented frame's feedback is fed once: {fed} for {FRAMES} frames"
    );
    // Any iteration takes what is still stored: an event with no demand
    // produces nothing.
    run.send(WindowEvent::FrameIntervalChanged { interval: PERIOD });
    let state = run.harness.probe();
    assert_eq!(
        state.presented_through,
        Some(last.frame_id),
        "the next iteration feeds the stored feedback to the scheduler"
    );
    assert_eq!(
        state.frames.len(),
        quiet.frames.len(),
        "presented feedback is not demand"
    );
    run.harness.shutdown();
}

/// MOD-01: the loop runs on its window's own UI thread, named for the
/// window, at user-interactive QoS (ADR-047 rule 6), inside the app's
/// runtime.
#[test]
fn the_loop_runs_on_its_ui_thread_at_user_interactive_qos() {
    let run = Manual::start(Box::new(empty));
    // A fresh unused slot lets the registration's wake produce at once.
    run.clock.advance(Duration::from_secs(1));
    let (tx, rx) = mpsc::channel();
    let _registration =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                let _ = tx.send((
                    std::thread::current().name().map(str::to_owned),
                    kui_frame::qos::current_thread_is_user_interactive(),
                    tokio::runtime::Handle::try_current().is_ok(),
                ));
                ControlFlow::Break
            });
    let (name, interactive, in_runtime) = rx.recv_timeout(SETTLE).expect("the registration fired");
    let name = name.expect("the UI thread is named");
    assert!(
        name.starts_with("kui-ui-"),
        "the loop runs on its UI thread, not on {name}"
    );
    assert_eq!(
        interactive,
        cfg!(target_os = "macos"),
        "the UI thread runs at user-interactive QoS"
    );
    assert!(in_runtime, "the UI thread enters the app's runtime");
    run.harness.shutdown();
}

/// The last sender drops while an event is still queued, before the
/// iteration that drains it takes its `EVENT` bit. The batch drains the
/// event and then meets the disconnect; the loop must still end at once,
/// not park on a closed channel with no bit set. (The parked loop wakes
/// only on bits, so the batch's `Disconnected` arm must set one.)
#[test]
fn a_disconnect_drained_inside_an_event_batch_ends_the_loop() {
    let mut run = Manual::start(Box::new(empty));
    // A fresh unused slot lets the registration's wake produce at once.
    run.clock.advance(Duration::from_secs(1));
    let (inside_tx, inside) = mpsc::channel();
    let (go, go_rx) = mpsc::channel::<()>();
    let _held =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                let _ = inside_tx.send(());
                // Holds the UI thread inside this frame while the test queues an
                // event and drops the sender behind it.
                let _ = go_rx.recv_timeout(SETTLE);
                ControlFlow::Break
            });
    inside
        .recv_timeout(SETTLE)
        .expect("the loop is inside the frame");
    // Occlusion stops frames, so after the batch the scheduler answers
    // `Idle` and the loop waits: the case that parked.
    run.harness.send(WindowEvent::Occluded { occluded: true });
    run.harness.close_channel();
    go.send(()).expect("the frame waits for the go");
    let (done, joined) = mpsc::channel();
    let harness = run.harness;
    std::thread::spawn(move || {
        harness.close();
        let _ = done.send(());
    });
    joined
        .recv_timeout(SETTLE)
        .expect("the loop ended on the disconnect its batch drained");
}

/// PF-14: the last frame of an animation leaves no wake behind. Its
/// presented feedback is stored, not signalled, so after the animation ends
/// only the link's idle-stop ticks wake the window.
#[test]
fn the_last_frame_of_an_animation_leaves_no_wake_behind() {
    const FRAMES: u32 = 4;
    let mut run = Manual::start(Box::new(empty));
    let fired = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&fired);
    let parks = run.harness.probe().parks;
    let animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                if count.fetch_add(1, Ordering::SeqCst) + 1 == FRAMES {
                    ControlFlow::Break
                } else {
                    ControlFlow::Continue
                }
            });
    run.parked_after(parks);
    // Tick by tick until one firing is left.
    let mut slots = 0;
    while fired.load(Ordering::SeqCst) < FRAMES - 1 {
        assert!(slots < 8, "the animation fires once per slot");
        run.steps(8);
        slots += 1;
    }
    let base = run.presented_count();
    let before = run.harness.settle(SETTLE);
    run.steps(8); // the last firing: its `Break` ends the animation
    assert_eq!(fired.load(Ordering::SeqCst), FRAMES);
    assert!(!animation.is_active(), "its Break pauses it");
    let last = run.harness.probe();
    assert!(
        last.frames.last().is_some_and(|frame| frame.published),
        "the last firing publishes its frame"
    );
    run.wait_presented(base + 1);
    // Period by period until the link stops, then ten more.
    let mut periods = 0;
    while run.link.lock().running {
        assert!(
            periods < 4,
            "the link still runs {periods} periods after the last frame"
        );
        run.steps(8);
        periods += 1;
    }
    run.steps(8 * 10);
    let state = run.harness.settle(SETTLE);
    let wakes = state.wakes - before.wakes;
    let ticks = state.link_ticks - before.link_ticks;
    let deadlines = state.deadlines - before.deadlines;
    eprintln!(
        "the last animation frame and {} periods after it: {wakes} wakes ({ticks} link, \
         {deadlines} deadline), {} wakes besides ticks and deadlines",
        periods + 10,
        wakes.saturating_sub(ticks + deadlines)
    );
    assert_eq!(
        state.frames.len(),
        last.frames.len(),
        "an ended animation produces nothing"
    );
    assert_eq!(deadlines, 0, "a deadline woke the idle window");
    assert_eq!(
        wakes, ticks,
        "0 wakes for the last frame and after it besides the link's ticks: its presented \
         feedback must not wake the window"
    );
    run.harness.shutdown();
}

/// A frame the link tick produces leaves behind the deadline the loop armed
/// as that tick's backup (the slot start plus the tick grace). Once nothing
/// is pending the loop disarms it: after the last frame only the link's
/// idle-stop ticks wake the window, never that stale deadline, and nothing
/// wakes it once the link stops. The harness presenter returns a
/// present-return instant, so the render thread stores presented feedback for
/// that last frame as production does: it wakes nothing either (PF-14).
#[test]
fn an_idle_window_takes_no_wake_after_its_last_frame() {
    let resize = |width| WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(width, 300, 1.0),
    };
    let mut run = Manual::start(Box::new(empty));
    run.steps(8); // slot 1's tick
    run.send(resize(401)); // renders at once in slot 1
    run.steps(1);
    run.send(resize(402)); // slot 1 is taken: this frame waits for slot 2
    let backup = run
        .link
        .lock()
        .armed
        .expect("the loop armed slot 2's backup deadline");
    run.steps(7); // slot 2's tick
    let last = run.harness.probe();
    let frame = *last.frames.last().expect("a frame");
    assert_eq!(
        (frame.at, frame.kind),
        (run.now(), FrameKind::Resize),
        "the tick produces slot 2's frame"
    );
    assert!(frame.published);
    assert!(
        backup > frame.at,
        "the backup lies after the tick: {:?}",
        backup.saturating_duration_since(frame.at)
    );
    assert_eq!(
        run.link.lock().armed,
        None,
        "the idle loop disarmed the stale backup"
    );
    // Period by period until the link stops.
    let mut periods = 0;
    while run.link.lock().running {
        assert!(
            periods < 4,
            "the link still runs {periods} periods after the last frame"
        );
        run.steps(8);
        periods += 1;
    }
    let stopped = run.harness.settle(SETTLE);
    // Ten more periods: nothing wakes the window once the link stopped.
    run.steps(8 * 10);
    let state = run.harness.settle(SETTLE);
    assert!(!run.link.lock().running, "the link stays stopped");
    assert_eq!(
        state.wakes - stopped.wakes,
        0,
        "nothing wakes the window once its link stopped"
    );
    let wakes = state.wakes - last.wakes;
    let ticks = state.link_ticks - last.link_ticks;
    let deadlines = state.deadlines - last.deadlines;
    eprintln!(
        "{} periods after the last frame (the link stopped after {periods}): {wakes} wakes \
         ({ticks} link, {deadlines} deadline)",
        periods + 10
    );
    assert_eq!(
        state.frames.len(),
        last.frames.len(),
        "an idle window produces nothing"
    );
    assert_eq!(deadlines, 0, "a deadline woke the idle window");
    assert_eq!(
        wakes, ticks,
        "0 wakes after the last frame besides the link's idle-stop ticks"
    );
    assert!(
        ticks <= 3,
        "the link stops after the frame's slot and 2 idle slots: {ticks} ticks"
    );
    run.harness.shutdown();
}

/// A deadline armed earlier can come due after the loop took its wake bits
/// and before `arm` replaced it, so its wake arrives with the new deadline
/// armed on the link. That wake must not count as the new deadline's:
/// the idle loop that follows must still disarm it, or it wakes the window
/// once more.
#[test]
fn a_deadline_that_comes_due_during_a_re_arm_leaves_the_new_one_to_disarm() {
    let resize = |width| WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(width, 300, 1.0),
    };
    // A 60 Hz cold seed has a latch strictly after the tick. At PERIOD
    // (125 Hz), the exact seed produces at the tick and never re-arms.
    let period = Duration::from_nanos(16_666_667);
    let mut run =
        Manual::start_with_period(Box::new(empty), WakeSlot::new(), Duration::ZERO, period);
    run.step_to_next_tick(); // slot 1's tick
    run.send(resize(401)); // renders at once in slot 1
    run.steps(1);
    // A lane request in the taken slot 1 waits for slot 2: the loop arms
    // slot 2's backup deadline (its start plus the tick grace).
    let before = run.harness.probe();
    run.harness.scheduler().request_frame(Lane::Paint);
    run.parked_after(before.parks);
    let backup = run
        .link
        .lock()
        .armed
        .expect("the loop armed slot 2's backup deadline");
    // Slot 2's tick: the request now waits for L(2), so the loop re-arms.
    // Hold the loop inside that re-arm and fire the backup there, as the
    // link thread does when it comes due between the loop's take of its
    // wake bits and the re-arm. A resize joins the wake that follows.
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    run.link.lock().gate = Some(Gate {
        entered: entered_tx,
        release: release_rx,
    });
    let tick_at = run.base + period * run.next_tick;
    run.next_tick += 1;
    run.clock.set(tick_at);
    run.harness.tick(LinkTick {
        timestamp: tick_at,
        target: tick_at + period,
        period,
        native_period: period,
    });
    let latch = entered
        .recv_timeout(SETTLE)
        .expect("the loop re-arms at slot 2's tick");
    assert_ne!(latch, backup, "L(2) replaces the backup");
    run.harness.fire_deadline(backup);
    run.harness.send(resize(403));
    release.send(()).expect("the loop waits in its re-arm");
    let state = run.harness.settle(SETTLE);
    let frame = *state.frames.last().expect("a frame");
    assert_eq!(
        (frame.at, frame.kind),
        (tick_at, FrameKind::Resize),
        "the resize renders at once in slot 2, and takes the request"
    );
    assert_eq!(
        run.link.lock().armed,
        None,
        "the idle loop disarmed L(2), which the backup's wake left armed"
    );
    run.steps(8 * 3);
    let after = run.harness.settle(SETTLE);
    assert_eq!(
        after.deadlines, state.deadlines,
        "no deadline wakes the idle window"
    );
    run.harness.shutdown();
}

#[test]
fn occlusion_stops_frames_and_the_link_and_exposure_produces_one_frame() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(8); // slot 1's tick: the link is running
    assert!(run.link.lock().running);
    let before = run.harness.probe().frames.len();
    run.send(WindowEvent::Occluded { occluded: true });
    assert!(!run.link.lock().running, "occlusion stops the link");
    let at = run.now();
    run.send(pointer(at, 1));
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(500, 300, 1.0),
    });
    run.send(WindowEvent::RedrawRequested);
    run.steps(40);
    let state = run.harness.probe();
    assert_eq!(
        state.frames.len(),
        before,
        "an occluded window produces nothing: {:?}",
        &state.frames[before..]
    );
    assert!(!run.link.lock().running, "the link stays stopped");
    assert_eq!(
        state.parks_with_pending_unarmed, 0,
        "an occluded wait is not a HOST-15 park"
    );
    let exposed = run.now();
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(40);
    let state = run.harness.probe();
    let frames = &state.frames[before..];
    assert_eq!(frames.len(), 1, "exposure produces one frame: {frames:?}");
    assert_eq!(frames[0].at, exposed, "at once");
    assert!(frames[0].published);
    let presented = run.harness.presented_until(SETTLE, |frames| {
        frames
            .last()
            .is_some_and(|frame| frame.viewport.width == 500.0)
    });
    assert_eq!(
        presented.last().map(|frame| frame.viewport.width),
        Some(500.0),
        "the exposure frame carries the geometry staged while occluded"
    );
    run.harness.shutdown();
}

/// L1 (B-1): a lane request signals only on its clear-to-pending edge. An
/// occluded window fires nothing, so its first request stays pending and a
/// notify storm from another thread cannot wake it again. The first frame
/// after exposure fires the pending lane.
#[test]
fn an_occluded_window_is_not_rewoken_by_a_notify_storm() {
    let mut run = Manual::start(Box::new(empty));
    // Slot 2's tick: after the startup frame nothing takes slot 1 or 2, so
    // slot 2 is free for the exposure frame, and the link is still running.
    run.steps(16);
    run.send(WindowEvent::Occluded { occluded: true });
    let scheduler = Arc::clone(run.harness.scheduler());
    let before = run.harness.probe();
    let signal = scheduler.redraw_signal();
    std::thread::spawn(move || {
        for _ in 0..1_000 {
            signal.notify(Lane::Paint);
            // Paced so the loop could handle each wake and wait again.
            std::thread::sleep(Duration::from_micros(20));
        }
    })
    .join()
    .expect("notifier thread");
    // The first request wakes the loop. Give any later wake time to land.
    run.parked_after(before.parks);
    std::thread::sleep(Duration::from_millis(50));
    let state = run.harness.settle(SETTLE);
    let wakes = state.wakes - before.wakes;
    eprintln!("1000 notifies while occluded: {wakes} wakes");
    assert!(
        wakes <= 2,
        "1000 notifies woke an occluded window {wakes} times"
    );
    assert_eq!(
        state.frames.len(),
        before.frames.len(),
        "an occluded window produces nothing"
    );
    assert!(
        scheduler.next_wake().is_some(),
        "the request stays pending while occluded"
    );
    let exposed = run.now();
    run.send(WindowEvent::Occluded { occluded: false });
    let state = run.harness.probe();
    let frames = &state.frames[before.frames.len()..];
    assert_eq!(frames.len(), 1, "exposure produces one frame: {frames:?}");
    assert_eq!(frames[0].at, exposed, "at once");
    assert!(frames[0].published);
    assert_eq!(
        scheduler.next_wake(),
        None,
        "the first frame after exposure fires the pending lane"
    );
    run.harness.shutdown();
}

/// L1 (B-1): in a visible window, a notify storm costs at most one demand
/// wake per slot (the first request after each fire), plus the link and
/// deadline wakes, and still produces one frame per slot.
#[test]
fn a_notify_storm_costs_one_demand_wake_per_slot() {
    const SLOTS: u32 = 6;
    const NOTIFIES_PER_MS: u32 = 8;
    let mut run = Manual::start(Box::new(empty));
    run.steps(16); // slot 2's tick: the link runs and the slot is free
    let scheduler = Arc::clone(run.harness.scheduler());
    let signal = scheduler.redraw_signal();
    let before = run.harness.probe();
    for _ in 0..SLOTS * 8 {
        for _ in 0..NOTIFIES_PER_MS {
            signal.notify(Lane::Paint);
            // Long enough for the loop to handle a wake and wait again.
            std::thread::sleep(Duration::from_micros(200));
        }
        run.step_ms();
    }
    std::thread::sleep(Duration::from_millis(50));
    let state = run.harness.settle(SETTLE);
    let wakes = state.wakes - before.wakes;
    let link_ticks = state.link_ticks - before.link_ticks;
    let deadlines = state.deadlines - before.deadlines;
    let frames = published(&ProbeState {
        frames: state.frames[before.frames.len()..].to_vec(),
        ..state.clone()
    });
    eprintln!(
        "{} notifies over {SLOTS} slots: {wakes} wakes ({link_ticks} link, {deadlines} deadline), {} frames",
        SLOTS * 8 * NOTIFIES_PER_MS,
        frames.len()
    );
    // Only the first request after each fire signals. The `+ 1` is the
    // request after the storm's last fire: demand for the slot after it.
    assert!(
        wakes <= u64::from(SLOTS) + 1 + link_ticks + deadlines,
        "{wakes} wakes: more than one demand wake per slot plus {link_ticks} link and {deadlines} deadline wakes"
    );
    assert_one_per_slot(&frames);
    assert!(
        frames.len() >= SLOTS as usize - 1,
        "the storm still produces one frame per slot: {}",
        frames.len()
    );
    // The storm's last request is pending until its slot fires.
    run.steps(16);
    assert_eq!(
        scheduler.next_wake(),
        None,
        "no request is left pending once its slot produced"
    );
    run.harness.shutdown();
}

/// The registry is the source of truth for lane requests: a pending request
/// is demand on the loop's next wake of any kind, even when the wake its
/// edge sent was taken without a produce. The test takes that wake itself
/// while the loop is held between its decision and its wait.
#[test]
fn a_pending_request_whose_wake_was_taken_produces_on_the_next_wake() {
    const HOLD: Duration = Duration::from_millis(50);
    let wake = WakeSlot::new();
    let mut run = Manual::start_with(Box::new(empty), Arc::clone(&wake), HOLD);
    let scheduler = Arc::clone(run.harness.scheduler());
    run.steps(16); // slot 2's tick: the slot is free and the window quiet
    assert_eq!(run.link.lock().armed, None, "no demand before the request");
    // An event with no demand: the loop decides, reports its park, and is
    // then held for `HOLD` before it waits.
    run.send(WindowEvent::FrameIntervalChanged { interval: PERIOD });
    scheduler.request_frame(Lane::Paint);
    assert_eq!(
        wake.take(),
        kui::app::wake::WakeReason::PAINT,
        "the request's wake, taken before the loop saw it"
    );
    let before = run.harness.probe().frames.len();
    // Any wake: the loop reads the pending request from the registry.
    run.send(WindowEvent::FrameIntervalChanged { interval: PERIOD });
    // The exact seed at PERIOD puts L(k) at the tick, so this cold
    // request produces on the wake itself instead of arming a 1 ns timer.
    let fired = run.now();
    let state = run.harness.probe();
    assert_eq!(state.frames.len(), before + 1, "{state:?}");
    assert_eq!(state.frames[before].at, fired);
    assert!(state.frames[before].published);
    assert_eq!(scheduler.next_wake(), None, "the frame fired the request");
    run.harness.shutdown();
}

#[test]
fn a_frame_interval_change_reaches_the_link_and_the_next_frame() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    assert!(!run.link.lock().running, "idle: no tick carries a period");
    let period = Duration::from_millis(16);
    run.send(WindowEvent::FrameIntervalChanged { interval: period });
    assert_eq!(
        run.link.lock().period,
        Some(period),
        "the link's grid follows"
    );
    let at = run.now();
    run.send(pointer(at, 1));
    let frame = *run.harness.probe().frames.last().expect("a frame");
    assert_eq!(frame.at, at);
    assert_eq!(
        frame.period, period,
        "the next frame runs on the new period"
    );
    run.harness.shutdown();
}

/// V1-D18, native-rate amendment (ADR-046 decisions 28-34): a published
/// frame carries the render-stage budget r(T) of its own refresh period,
/// which bounds boundary population on the render thread.
#[test]
fn a_published_frame_carries_the_render_budget_of_its_refresh_period() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    // 240 Hz: a shorter period, so r(T) is below the 120 Hz default.
    let period = Duration::from_nanos(4_166_666);
    let budget = StageBudgets::for_period(period, LATCH_RESERVE).render;
    assert!(budget < Duration::from_millis(2), "{budget:?}");
    run.send(WindowEvent::FrameIntervalChanged { interval: period });
    let at = run.now();
    run.send(pointer(at, 1));
    let presented = run.harness.presented_until(SETTLE, |frames| {
        frames
            .last()
            .is_some_and(|frame| frame.render_budget == budget)
    });
    assert_eq!(
        presented.last().map(|frame| frame.render_budget),
        Some(budget),
        "the frame's budget follows its period: {presented:?}"
    );
    run.harness.shutdown();
}

/// L5: a learned m the render thread stores on the wake slot reaches the
/// scheduler at the loop's next iteration, and the next frame's stages
/// reserve it.
#[test]
fn a_learned_reserve_reaches_the_next_frames_budgets() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let reserve = Duration::from_millis(3);
    let budget = StageBudgets::for_period(PERIOD, reserve).render;
    assert_ne!(
        budget,
        StageBudgets::for_period(PERIOD, LATCH_RESERVE).render
    );
    run.harness.store_latch_reserve(reserve);
    let at = run.now();
    run.send(pointer(at, 1));
    let presented = run.harness.presented_until(SETTLE, |frames| {
        frames
            .last()
            .is_some_and(|frame| frame.render_budget == budget)
    });
    assert_eq!(
        presented.last().map(|frame| frame.render_budget),
        Some(budget),
        "the frame's stages reserve the learned m: {presented:?}"
    );
    run.harness.shutdown();
}

/// S-02 and S-12: a link the OS runs below the display's rate (here a
/// cadence of 2 × PERIOD on a PERIOD display) paces the frame on its
/// cadence, while the render budget stays the native period's: an
/// underclocked link must not loosen boundary population.
#[test]
fn an_underclocked_link_keeps_the_native_render_budget() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let cadence = PERIOD * 2;
    let budget = StageBudgets::for_period(PERIOD, LATCH_RESERVE).render;
    assert!(budget < StageBudgets::for_period(cadence, LATCH_RESERVE).render);
    let at = run.now();
    run.harness.tick(LinkTick {
        timestamp: at,
        target: at + cadence,
        period: cadence,
        native_period: PERIOD,
    });
    run.settle();
    // Earlier frames already carry r(PERIOD): count from here, so only the
    // pointer's frame can satisfy the check.
    let before = run.presented_count();
    run.send(pointer(at, 1));
    let frame = *run.harness.probe().frames.last().expect("a frame");
    assert_eq!(
        (frame.at, frame.period, frame.published),
        (at, cadence, true),
        "the pointer's frame runs on the cadence"
    );
    let presented = run.wait_presented(before + 1);
    assert_eq!(
        presented[before].render_budget, budget,
        "the budget follows the native period: {presented:?}"
    );
    // The display depth counts the display's refreshes, so the frame
    // carries the native period too, and the refresh it aims at.
    assert_eq!(presented[before].native_period, PERIOD);
    assert!(presented[before].target.is_some_and(|target| target > at));
    run.harness.shutdown();
}

#[test]
fn a_transient_present_skip_re_produces() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    // Also so that the present skipped below is the pointer frame's, not
    // one of a frame still on its way.
    let presented = run.presented_count();
    let before = run.harness.probe().frames.len();
    run.harness.skip_presents(1);
    let at = run.now();
    run.send(pointer(at, 1));
    // The render thread skips that present and asks for a re-produce.
    run.harness
        .wait_until(SETTLE, |state| state.retries == 1 && state.parked);
    for _ in 0..3 * 8 {
        if run.harness.probe().frames.len() > before + 1 {
            break;
        }
        run.step_ms();
    }
    let state = run.harness.probe();
    let frames = &state.frames[before..];
    assert_eq!(
        frames.len(),
        2,
        "the skipped frame and its retry: {frames:?}"
    );
    assert!(
        frames.iter().all(|frame| frame.published),
        "the retry publishes, though nothing in the tree changed: {frames:?}"
    );
    let after = run
        .harness
        .presented_until(SETTLE, |frames| frames.len() > presented);
    assert_eq!(
        after.len(),
        presented + 1,
        "the retry reaches the presenter"
    );
    run.harness.shutdown();
}

/// H-3: a retry whose present fails too is retried, and the content
/// reaches the presenter with no other input. The second failure's retry
/// waits one native period, which ends at the start of the slot after the
/// first retry's: the slot the scheduler's one frame per slot leaves it
/// anyway, so this test pins only that the wait is not longer than that.
/// The longer waits of a run are pinned by the link-stopped tests below
/// and by the `RetryBackoff` unit tests.
#[test]
fn a_retry_that_fails_again_retries_until_a_present_succeeds() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let presented = run.presented_count();
    let before = run.harness.probe().frames.len();
    run.harness.skip_presents(2);
    let at = run.now();
    run.send(pointer(at, 1));
    // The pointer frame's present fails. Its retry is owed at once, and the
    // pointer frame has spent the slot, so the retry waits for the next
    // one. The loop stays parked on that until the test steps.
    run.harness
        .wait_until(SETTLE, |state| state.retries == 1 && state.parked);
    for _ in 0..3 * 8 {
        if run.harness.probe().frames.len() > before + 1 {
            break;
        }
        run.step_ms();
    }
    // That retry's present fails too, and the second retry is due a native
    // period later on the manual clock, which holds still until the test
    // steps again.
    run.harness
        .wait_until(SETTLE, |state| state.retries == 2 && state.parked);
    for _ in 0..6 * 8 {
        if run.harness.probe().frames.len() > before + 2 {
            break;
        }
        run.step_ms();
    }
    let state = run.harness.probe();
    let frames = &state.frames[before..];
    assert_eq!(
        frames.len(),
        3,
        "the skipped frame and two retries: {frames:?}"
    );
    assert!(
        frames.iter().all(|frame| frame.published),
        "every retry publishes, though nothing in the tree changed: {frames:?}"
    );
    assert_eq!(state.retries, 2, "both failures asked for a re-produce");
    assert_eq!(
        frames[2].slot,
        frames[1].slot + 1,
        "the second retry is produced in the slot after the first: {frames:?}"
    );
    let after = run
        .harness
        .presented_until(SETTLE, |frames| frames.len() > presented);
    assert_eq!(
        after.len(),
        presented + 1,
        "the second retry reaches the presenter"
    );
    run.harness.shutdown();
}

/// Step the manual clock until the loop has produced more than `count`
/// frames, at most `max_ms` steps.
fn step_until_frames(run: &mut Manual, count: usize, max_ms: u32) {
    for _ in 0..max_ms {
        if run.harness.probe().frames.len() > count {
            return;
        }
        run.step_ms();
    }
}

/// H-3: a retry owed after the link has stopped wakes the loop on its own
/// deadline, and a present ends the failure run, so the next failure is
/// retried at once. While the link still ticks, its ticks wake the loop
/// when an owed retry comes due and hide a deadline that was never armed.
#[test]
fn a_retry_owed_after_the_link_stops_wakes_the_loop_and_a_present_ends_the_run() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let presented = run.presented_count();
    let before = run.harness.probe().frames.len();
    run.harness.skip_presents(4);
    let at = run.now();
    run.send(pointer(at, 1));
    // The pointer frame's present fails, then the first two retries'. Each
    // failure is observed before the clock moves on, and each retry is due
    // at once, then 1 and 2 native periods after its failure.
    for retries in 1..=3 {
        run.harness
            .wait_until(SETTLE, |state| state.retries == retries && state.parked);
        step_until_frames(&mut run, before + usize::try_from(retries).unwrap(), 4 * 8);
    }
    // The third retry fails too: the fourth is due 4 native periods later,
    // after the link has stopped.
    run.harness
        .wait_until(SETTLE, |state| state.retries == 4 && state.parked);
    let due = run.now() + PERIOD * 4;
    while run.now() + Duration::from_millis(1) < due {
        run.step_ms();
    }
    assert!(
        !run.link.lock().running,
        "the link stopped before the retry is due"
    );
    assert_eq!(
        run.harness.probe().frames.len(),
        before + 4,
        "the fourth retry waits for its due instant"
    );
    step_until_frames(&mut run, before + 4, 2 * 8);
    let state = run.harness.probe();
    let frames = &state.frames[before..];
    assert_eq!(
        frames.len(),
        5,
        "the retry's own deadline wakes the loop: {frames:?}"
    );
    assert!(frames[4].at >= due, "{frames:?}");
    assert!(frames.iter().all(|frame| frame.published), "{frames:?}");
    let after = run
        .harness
        .presented_until(SETTLE, |frames| frames.len() > presented);
    assert_eq!(
        after.len(),
        presented + 1,
        "the fourth retry reaches the presenter"
    );
    run.harness.feedback_stored(SETTLE);
    // The present ended the run: the next failure, well inside the 64
    // periods that would also end it, is retried in the next slot instead of
    // 8 native periods later.
    run.steps(16);
    let before = run.harness.probe().frames.len();
    run.harness.skip_presents(1);
    let at = run.now();
    run.send(pointer(at, 3));
    step_until_frames(&mut run, before, 2 * 8);
    run.harness
        .wait_until(SETTLE, |state| state.retries == 5 && state.parked);
    step_until_frames(&mut run, before + 1, 10 * 8);
    let state = run.harness.probe();
    let frames = &state.frames[before..];
    assert_eq!(
        frames.len(),
        2,
        "the pointer frame and its retry: {frames:?}"
    );
    assert!(
        frames[1].at < frames[0].at + PERIOD * 2,
        "a present ended the run, so the retry is not backed off: {frames:?}"
    );
    run.harness.shutdown();
}

/// H-3: a retry owed after the link has stopped wakes the loop at its own
/// due instant while a registration waits on a later deadline: the loop
/// arms the earlier of the two, not the registration's alone.
#[test]
fn a_retry_owed_before_a_registration_deadline_is_armed_first() {
    let mut run = Manual::start(Box::new(empty));
    let parks = run.harness.probe().parks;
    let registration =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |info| {
                ControlFlow::WaitUntil(info.now + Duration::from_secs(1))
            });
    registration.resume_at(run.now() + Duration::from_secs(1));
    run.parked_after(parks);
    run.steps(40);
    let later = run
        .link
        .lock()
        .armed
        .expect("the loop waits on the registration's deadline");
    assert!(later > run.now() + Duration::from_millis(500), "{later:?}");
    let before = run.harness.probe().frames.len();
    run.harness.skip_presents(4);
    let at = run.now();
    run.send(pointer(at, 1));
    // As in the link-stopped test: the pointer frame and the first two
    // retries fail, and the third retry's failure owes the fourth 4 native
    // periods later, after the link has stopped.
    for retries in 1..=3 {
        run.harness
            .wait_until(SETTLE, |state| state.retries == retries && state.parked);
        step_until_frames(&mut run, before + usize::try_from(retries).unwrap(), 4 * 8);
    }
    run.harness
        .wait_until(SETTLE, |state| state.retries == 4 && state.parked);
    let due = run.now() + PERIOD * 4;
    while run.now() + Duration::from_millis(1) < due {
        run.step_ms();
    }
    assert!(
        !run.link.lock().running,
        "the link stopped before the retry is due"
    );
    assert_eq!(
        run.link.lock().armed,
        Some(due),
        "the loop arms the retry's due instant, not the registration's later deadline"
    );
    step_until_frames(&mut run, before + 4, 2 * 8);
    let state = run.harness.probe();
    let frames = &state.frames[before..];
    assert_eq!(
        frames.len(),
        5,
        "the retry's own deadline wakes the loop: {frames:?}"
    );
    assert!(
        frames[4].at >= due && frames[4].at < due + PERIOD,
        "the fourth retry is produced at its due instant: {frames:?}"
    );
    drop(registration);
    run.harness.shutdown();
}

/// How long a test that expects the render thread to present nothing waits
/// for a present that should not come (wall clock: nothing can report that
/// none is coming).
const NO_PRESENT_PAUSE: Duration = Duration::from_millis(30);

/// A new window is shown before the system reports it visible, and wgpu
/// refuses a drawable until then. Its loop builds and publishes the first
/// frame at once, at creation, without waiting for the report.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_new_window_builds_its_first_frame_before_it_is_reported_visible() {
    let created = Instant::now();
    let run = Manual::start_before_visible(Box::new(empty));
    let state = run.harness.probe();
    assert_eq!(
        state.frames.len(),
        1,
        "the first frame is built before the report: {:?}",
        state.frames
    );
    assert!(state.frames[0].published, "and published");
    assert!(
        state.frames[0].at >= created && state.frames[0].at <= run.now(),
        "at creation, on the loop's clock"
    );
    assert_eq!(
        state.parks_with_pending_unarmed, 0,
        "a wait for the visibility report is not a HOST-15 park"
    );
    run.harness.shutdown();
}

/// The drawable is the only thing held back: until the window is reported
/// visible the render thread requests none, also for frames published while
/// it waits. The report releases one acquire.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn no_drawable_is_requested_before_the_visible_report() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    run.steps(8);
    run.send(WindowEvent::RedrawRequested);
    run.steps(32);
    let state = run.harness.probe();
    assert!(
        state.published_through.is_some(),
        "frames were published while the window waits: {:?}",
        state.frames
    );
    std::thread::sleep(NO_PRESENT_PAUSE);
    assert_eq!(run.harness.acquires(), 0, "no drawable before the report");
    assert!(
        run.harness
            .presented_until(Duration::ZERO, |_| false)
            .is_empty(),
        "and no present"
    );
    run.send(WindowEvent::Occluded { occluded: false });
    run.wait_presented(1);
    assert_eq!(run.harness.acquires(), 1, "the report releases one acquire");
    run.harness.shutdown();
}

/// The visibility report presents the frame already built: the loop builds
/// nothing for it, and the frame presented is the one published before it.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn the_visible_report_presents_the_held_frame_with_no_new_build() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    run.steps(8);
    let before = run.harness.probe();
    let built = before.published_through.expect("the first frame was built");
    run.send(WindowEvent::Occluded { occluded: false });
    let frames = run.wait_presented(1);
    assert_eq!(
        frames[0].frame_id, built,
        "the frame built before the report"
    );
    run.steps(40);
    let state = run.harness.probe();
    assert_eq!(
        state.frames.len(),
        before.frames.len(),
        "the report builds nothing: {:?}",
        &state.frames[before.frames.len()..]
    );
    run.harness.shutdown();
}

/// Content that changes while the first frame waits is built and published
/// as usual; the mailbox keeps only the newest, and the report presents it
/// alone, with one acquire.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn the_newest_frame_published_while_waiting_is_the_one_presented() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    run.steps(8);
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(420, 300, 1.0),
    });
    run.steps(8);
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(440, 300, 1.0),
    });
    run.steps(8);
    let state = run.harness.probe();
    let published = published(&state);
    assert_eq!(
        published.len(),
        3,
        "the first frame and two resizes: {published:?}"
    );
    let newest = state.published_through.expect("a published frame");
    run.send(WindowEvent::Occluded { occluded: false });
    let frames = run.wait_presented(1);
    assert_eq!(frames[0].frame_id, newest, "the newest frame wins");
    assert_eq!(frames[0].viewport.width, 440.0, "with the newest geometry");
    std::thread::sleep(NO_PRESENT_PAUSE);
    assert_eq!(
        run.harness.presented_until(Duration::ZERO, |_| false).len(),
        1,
        "nothing queued behind it"
    );
    assert_eq!(run.harness.acquires(), 1);
    run.harness.shutdown();
}

/// Run an endless animation until the presenter has received `frames`
/// more frames, one slot at a time: each slot's frame is presented before
/// the next tick, so none is displaced however slow the render thread
/// runs. Returns every frame the presenter received once the render thread
/// has caught up.
fn animate(run: &mut Manual, frames: usize) -> Vec<PresentedFrame> {
    let parks = run.harness.probe().parks;
    let animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    // Slots 1 and 2: the animation holds each slot at its tick before the
    // count starts.
    run.steps(16);
    let base = run.presented_count();
    for n in 1..=frames {
        run.steps(8); // the slot's tick produces its frame
        run.wait_presented(base + n);
    }
    animation.pause();
    run.steps(32);
    run.harness.presented_through_published(SETTLE)
}

/// The first-present hold costs the steady state nothing: the render thread
/// of a window that never waited never consults it, a new window's consults
/// it once however many frames follow, and each presented frame takes one
/// drawable in both.
#[test]
fn the_first_present_hold_is_consulted_once_per_window_at_most() {
    const FRAMES: usize = 20;
    let mut shown = Manual::start(Box::new(empty));
    let presented = animate(&mut shown, FRAMES);
    assert!(presented.len() >= FRAMES, "{}", presented.len());
    assert_eq!(
        shown.harness.first_present_waits(),
        0,
        "never for a shown window"
    );
    assert_eq!(
        shown.harness.acquires() as usize,
        presented.len(),
        "one drawable per presented frame"
    );
    shown.harness.shutdown();

    let mut new = Manual::start_before_visible(Box::new(empty));
    // The report comes once the render thread waits for it; sent earlier,
    // it finds the window shown and the hold is never consulted.
    let started = Instant::now();
    while cfg!(target_os = "macos")
        && new.harness.first_present_waits() == 0
        && started.elapsed() < Duration::from_secs(2)
    {
        std::thread::sleep(Duration::from_millis(1));
    }
    new.send(WindowEvent::Occluded { occluded: false });
    let presented = animate(&mut new, FRAMES);
    assert!(presented.len() >= FRAMES, "{}", presented.len());
    assert_eq!(
        new.harness.first_present_waits(),
        u32::from(cfg!(target_os = "macos")),
        "once for a new macOS window, before its first present"
    );
    assert_eq!(new.harness.acquires() as usize, presented.len());
    new.harness.shutdown();
}

/// A window whose visibility report never comes (another Space, minimised
/// at creation, the app hidden) does not spin. The render thread waits on
/// its mailbox with no timeout and requests no drawable. The loop builds
/// what the first `FIRST_FRAME_FLAT_RETRY` (250 ms) of demand asks for, as
/// long as the flat retry would have retried, then treats the window as
/// occluded: an endless animation stops, the link stops, no deadline is
/// armed, and nothing wakes it afterwards.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_window_never_reported_visible_stops_building_after_the_flat_retry() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    let created = run.now();
    assert_eq!(
        run.harness.probe().frames.len(),
        1,
        "the first frame is built at creation"
    );
    let parks = run.harness.probe().parks;
    let _animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    run.steps(300);
    let state = run.harness.probe();
    let last = state.frames.last().expect("frames").at;
    assert!(
        state.frames.len() > 10,
        "the animation ran while the window might still be shown: {}",
        state.frames.len()
    );
    assert!(
        last < created + Duration::from_millis(250),
        "no frame from 250 ms on: the last at {:?}",
        last - created
    );
    assert!(!run.link.lock().running, "the link stopped");
    assert_eq!(run.link.lock().armed, None, "no deadline is armed");
    let before = run.harness.settle(SETTLE);
    run.steps(1000);
    let state = run.harness.settle(SETTLE);
    assert_eq!(state.frames.len(), before.frames.len(), "no frame");
    assert_eq!(state.wakes, before.wakes, "no wake over the next second");
    std::thread::sleep(NO_PRESENT_PAUSE);
    assert_eq!(run.harness.acquires(), 0, "and no drawable, ever");
    // A late report is an ordinary exposure: one full-damage frame.
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(8);
    let after = run.harness.probe();
    assert!(
        after.frames.len() > state.frames.len(),
        "a late report exposes the window"
    );
    assert!(
        !run.harness
            .presented_until(SETTLE, |frames| !frames.is_empty())
            .is_empty(),
        "and presents"
    );
    run.harness.shutdown();
}

/// Wait until the render thread has taken every present skip the test
/// asked for, then long enough for the loop to handle a retry signal if a
/// skip raised one ([`FEEDBACK_PAUSE`]), and for the loop to park.
fn wait_skips_taken(run: &Manual) {
    let end = Instant::now() + SETTLE;
    while run.harness.pending_skips() > 0 {
        assert!(Instant::now() < end, "the render thread took no skip");
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(FEEDBACK_PAUSE);
    run.settle();
}

/// The visibility report and the first acquire can race: a drawable wgpu
/// refuses after the report is retried every refresh, not backed off,
/// until a present succeeds.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn an_occluded_first_acquire_while_visible_is_retried_until_presented() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    run.steps(8);
    run.harness.skip_presents_occluded(4);
    run.send(WindowEvent::Occluded { occluded: false });
    for retries in 1..=4 {
        // At least: the first frame waits in the mailbox, so the release
        // can refuse it and refuse its immediate retry before this reads.
        run.harness
            .wait_until(SETTLE, |state| state.retries >= retries && state.parked);
        step_until_frames(&mut run, usize::try_from(retries).unwrap(), 4 * 8);
    }
    let state = run.harness.probe();
    let frames = &state.frames;
    assert_eq!(
        frames.len(),
        5,
        "the first frame and four retries: {frames:?}"
    );
    assert!(frames.iter().all(|frame| frame.published), "{frames:?}");
    let gaps: Vec<Duration> = frames
        .windows(2)
        .map(|pair| pair[1].at - pair[0].at)
        .collect();
    assert!(
        gaps.iter().all(|gap| *gap < PERIOD * 2),
        "each retry comes within a refresh of the failure before it: {gaps:?}"
    );
    run.wait_presented(1);
    run.harness.shutdown();
}

/// An occluded skip of the first frame owes no retry once the window is
/// known to be covered: the exposure frame repaints.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn an_occluded_window_owes_no_retry_for_an_occluded_skip() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    run.steps(8);
    let hold = run.harness.hold_presents();
    run.harness.skip_presents_occluded(1);
    run.send(WindowEvent::Occluded { occluded: false });
    assert_eq!(run.harness.probe().frames.len(), 1, "the first frame");
    run.send(WindowEvent::Occluded { occluded: true });
    drop(hold);
    wait_skips_taken(&run);
    run.steps(40);
    let state = run.harness.probe();
    assert_eq!(
        state.frames.len(),
        1,
        "a covered window re-produces nothing: {:?}",
        state.frames
    );
    assert_eq!(run.link.lock().armed, None, "and arms nothing for it");
    run.harness.shutdown();
}

/// After a window's first present, an occluded skip owes no retry, as
/// before: the occlusion report that follows it hands recovery to the
/// exposure frame.
#[test]
fn an_occluded_skip_after_the_first_present_owes_no_retry() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let before = run.harness.probe();
    run.harness.skip_presents_occluded(1);
    let at = run.now();
    run.send(pointer(at, 1));
    wait_skips_taken(&run);
    run.steps(40);
    let state = run.harness.probe();
    assert_eq!(state.retries, before.retries, "no retry is signalled");
    assert_eq!(
        state.frames.len(),
        before.frames.len() + 1,
        "the pointer frame alone: {:?}",
        &state.frames[before.frames.len()..]
    );
    run.harness.shutdown();
}

/// H-3: occlusion drops a retry still owed, so the occluded window takes no
/// wake for it, and a present that was already on its way and fails after
/// the window was covered owes none either. The exposure frame repaints
/// with full damage.
#[test]
fn occlusion_drops_a_retry_still_owed() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let before = run.harness.probe().frames.len();
    run.harness.skip_presents(2);
    let at = run.now();
    run.send(pointer(at, 1));
    run.harness
        .wait_until(SETTLE, |state| state.retries == 1 && state.parked);
    step_until_frames(&mut run, before + 1, 3 * 8);
    // The retry fails too: the next one is owed a native period from now.
    run.harness
        .wait_until(SETTLE, |state| state.retries == 2 && state.parked);
    run.send(WindowEvent::Occluded { occluded: true });
    let wakes = run.harness.probe().wakes;
    run.steps(4 * 8);
    let state = run.harness.probe();
    assert_eq!(
        state.wakes, wakes,
        "an occluded window takes no wake for a retry it no longer owes"
    );
    // Two presents still on their way fail after the window was covered,
    // as the render thread reports them: each failure's own signal wakes
    // the loop, and nothing else does.
    for retries in 3..=4 {
        run.wake.signal(WakeReason::RETRY);
        run.harness
            .wait_until(SETTLE, |state| state.retries == retries && state.parked);
    }
    let wakes = run.harness.probe().wakes;
    assert_eq!(wakes, state.wakes + 2, "one wake per failure");
    run.steps(4 * 8);
    let state = run.harness.probe();
    assert_eq!(
        state.wakes, wakes,
        "an occluded window takes no wake for a failure it does not owe"
    );
    assert_eq!(
        state.frames.len(),
        before + 2,
        "{:?}",
        &state.frames[before..]
    );
    run.harness.shutdown();
}

fn focus(gained: bool) -> WindowEvent {
    let now = Instant::now();
    let timestamp = EventTimestamp::new(now, now, 0);
    WindowEvent::Input(if gained {
        InputEvent::WindowFocusGained { timestamp }
    } else {
        InputEvent::WindowFocusLost { timestamp }
    })
}

fn published_over(harness: &LoopHarness, window: Duration) -> usize {
    let before = published(&harness.probe()).len();
    std::thread::sleep(window);
    published(&harness.probe()).len() - before
}

#[test]
fn window_focus_reaches_the_frame_step() {
    let wake = WakeSlot::new();
    let link = real_link(&wake);
    let mut harness = LoopHarness::start(
        LoopHarnessConfig {
            clock: Arc::new(SystemClock),
            wake,
            link,
            period: REFRESH,
            size: size(),
            park_delay: Duration::ZERO,
        },
        Box::new(|| Box::new(PulseOpacity::new(Empty)) as Box<dyn AnyView>),
    );
    let window = Duration::from_millis(300);
    std::thread::sleep(Duration::from_millis(100));
    let key = published_over(&harness, window);
    harness.send(focus(false));
    // The attempt under the new activity pauses the ambient pulse.
    std::thread::sleep(Duration::from_millis(100));
    let not_key = published_over(&harness, window);
    harness.send(focus(true));
    let key_again = published_over(&harness, window);
    harness.shutdown();
    eprintln!("ambient pulse over {window:?}: key {key}, not key {not_key}, key again {key_again}");
    assert!(key >= 4, "an ambient pulse runs in the key window: {key}");
    assert_eq!(
        not_key, 0,
        "the frame step fires under the window's activity: an ambient pulse pauses outside the key window"
    );
    assert!(key_again >= 4, "focus resumes the pulse: {key_again}");
}

/// An Ambient Paint registration that logs the loop's clock at each firing
/// and keeps running (`Continue`), so only the activity policy paces it.
fn ambient_registration(run: &Manual) -> (FrameRegistration, Arc<Mutex<Vec<Instant>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (sink, clock) = (Arc::clone(&log), Arc::clone(&run.clock));
    let parks = run.harness.probe().parks;
    let registration =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Ambient, None, move |_| {
                sink.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(clock.now());
                ControlFlow::Continue
            });
    run.parked_after(parks);
    (registration, log)
}

/// How often the registration behind `log` fires while `run` steps `ms`.
fn firings_over(run: &mut Manual, log: &Mutex<Vec<Instant>>, ms: u32) -> usize {
    let count = || log.lock().unwrap_or_else(PoisonError::into_inner).len();
    let before = count();
    run.steps(ms);
    count() - before
}

/// V1-D17: Low Power and Reduce Motion reach the frame step as the host
/// publishes them (its cell, then `EVENT`), with no other demand. Low Power
/// halves an ambient registration's rate and Reduce Motion pauses it
/// (ADR-047 O1, ADR-046 decision 20(b)); clearing both restores the rate.
#[test]
fn the_os_activity_flags_reach_the_frame_step() {
    const WINDOW_MS: u32 = 720;
    let mut run = Manual::start(Box::new(empty));
    let (_registration, log) = ambient_registration(&run);
    let full = firings_over(&mut run, &log, WINDOW_MS);
    run.set_os_activity(true, false);
    let low_power = firings_over(&mut run, &log, WINDOW_MS);
    run.set_os_activity(true, true);
    let reduced = firings_over(&mut run, &log, WINDOW_MS);
    run.set_os_activity(false, false);
    let restored = firings_over(&mut run, &log, WINDOW_MS);
    run.harness.shutdown();
    eprintln!(
        "ambient firings over {WINDOW_MS} ms: {full}, Low Power {low_power}, \
         Reduce Motion {reduced}, restored {restored}"
    );
    assert!(
        full >= 12,
        "an ambient registration runs in the key window: {full}"
    );
    assert!(
        low_power >= 6 && low_power * 3 <= full * 2,
        "Low Power halves the ambient rate: {low_power} of {full}"
    );
    assert_eq!(reduced, 0, "Reduce Motion pauses an ambient registration");
    assert!(restored >= 12, "clearing the flags restores it: {restored}");
}

/// DLH-i: the OS flags reach the loop with no window event, so a full
/// window queue cannot refuse them: the host's signal wakes the loop, which
/// reads the cell, and the loop processes no event for it.
#[test]
fn os_flags_reach_the_loop_without_a_window_event() {
    const WINDOW_MS: u32 = 720;
    let mut run = Manual::start(Box::new(empty));
    let (_registration, log) = ambient_registration(&run);
    let full = firings_over(&mut run, &log, WINDOW_MS);
    let events = run.harness.probe().events_processed;
    run.set_os_activity(true, false);
    let low_power = firings_over(&mut run, &log, WINDOW_MS);
    let processed = run.harness.probe().events_processed - events;
    run.harness.shutdown();
    eprintln!("ambient firings over {WINDOW_MS} ms: {full}, Low Power {low_power}");
    assert_eq!(processed, 0, "no window event carried the flags");
    assert!(
        full >= 12,
        "an ambient registration runs in the key window: {full}"
    );
    assert!(
        low_power >= 6 && low_power * 3 <= full * 2,
        "Low Power halves the ambient rate: {low_power} of {full}"
    );
}

/// DLH-i: a flag the host stored with no wake, the shape a full queue used to
/// leave when it refused the flags' event, applies at the loop's next
/// iteration, whatever wakes it: here the next link tick or the deadline
/// the loop armed.
#[test]
fn a_stored_os_flag_applies_at_the_next_iteration() {
    const WINDOW_MS: u32 = 720;
    let mut run = Manual::start(Box::new(empty));
    let (_registration, log) = ambient_registration(&run);
    let full = firings_over(&mut run, &log, WINDOW_MS);
    run.harness.store_os_activity(true, false);
    assert!(
        wake_slot_is_empty(&run.wake),
        "a store alone raises no wake: {:?}",
        run.wake.pending()
    );
    let low_power = firings_over(&mut run, &log, WINDOW_MS);
    run.harness.shutdown();
    eprintln!("ambient firings over {WINDOW_MS} ms: {full}, Low Power {low_power}");
    assert!(
        full >= 12,
        "an ambient registration runs in the key window: {full}"
    );
    assert!(
        low_power >= 6 && low_power * 3 <= full * 2,
        "the stored Low Power flag halves the ambient rate from the next \
         iteration on: {low_power} of {full}"
    );
}

/// A devtools `window_focus` changes the window's key state as a focus
/// event does, so an ambient registration pauses outside the key window and
/// resumes in it. Were the command to reach only the container, the pulse
/// would run on outside the key window.
#[cfg(feature = "devtools")]
#[test]
fn a_devtools_focus_change_reaches_the_window_activity() {
    use kui::devtools::DevtoolsCommand;

    const WINDOW_MS: u32 = 720;
    let mut run = Manual::start(Box::new(empty));
    let (_registration, log) = ambient_registration(&run);
    let key = firings_over(&mut run, &log, WINDOW_MS);
    let parks = run.harness.probe().parks;
    let _ = run
        .harness
        .devtools(DevtoolsCommand::WindowFocus { focused: false });
    run.parked_after(parks);
    let not_key = firings_over(&mut run, &log, WINDOW_MS);
    let parks = run.harness.probe().parks;
    let _ = run
        .harness
        .devtools(DevtoolsCommand::WindowFocus { focused: true });
    run.parked_after(parks);
    let key_again = firings_over(&mut run, &log, WINDOW_MS);
    run.harness.shutdown();
    eprintln!(
        "ambient firings over {WINDOW_MS} ms: key {key}, not key {not_key}, key again {key_again}"
    );
    assert!(
        key >= 12,
        "an ambient registration runs in the key window: {key}"
    );
    assert_eq!(not_key, 0, "a devtools focus loss pauses it");
    assert!(
        key_again >= 12,
        "a devtools focus gain resumes it: {key_again}"
    );
}

/// The window's `metrics` hub.
#[cfg(feature = "metrics")]
fn hub(run: &Manual) -> Arc<kui::metrics::WindowTimings> {
    kui::metrics::window_timings(run.harness.session_id())
        .expect("the window task registers its hub")
}

/// V1-D21: every link tick the loop takes reaches the link-slot accountant,
/// also one that produces no frame. An idle window's next produce would
/// otherwise be the first to carry a new display's period. The hub's one
/// link-tick recorder feeds the accountant and keeps the tick's period,
/// which `link_period` reads back here.
#[cfg(feature = "metrics")]
#[test]
fn a_link_tick_without_a_produce_reaches_the_metrics_hub() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let hub = hub(&run);
    assert_eq!(hub.link_period(), Some(PERIOD), "the startup ticks' period");
    let frames = run.harness.probe().frames.len();
    let moved = Duration::from_micros(13_338);
    let at = run.now();
    run.harness.tick(LinkTick {
        timestamp: at,
        target: at + moved,
        period: moved,
        native_period: moved,
    });
    let state = run.harness.settle(SETTLE);
    assert_eq!(
        state.frames.len(),
        frames,
        "an idle window produces nothing for a tick: {:?}",
        &state.frames[frames..]
    );
    assert_eq!(
        hub.link_period(),
        Some(moved),
        "the tick, not a produce, carried the period"
    );
    run.harness.shutdown();
}

/// A parked loop woken late lands in the summary of what woke it, in the
/// bucket of how late: a tick taken 300 µs after its vsync counts in the
/// tick summary, a deadline taken 300 µs after it in the timed one, each in
/// the (275, 300] µs bucket of the hub's copy, and nothing else moves.
#[cfg(feature = "metrics")]
#[test]
fn a_parked_loop_woken_late_lands_in_its_summarys_bucket() {
    const LATE: Duration = Duration::from_micros(300);
    let bucket = kui_frame::lateness_bucket(300_000);
    // A tick, on a link an endless animation keeps running.
    let mut run = Manual::start(Box::new(empty));
    let parks = run.harness.probe().parks;
    let _animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    run.steps(16);
    let timings = hub(&run);
    let before = timings.link_lateness();
    let vsync = run.base + run.period * run.next_tick;
    run.next_tick += 1;
    let armed = run.link.lock().armed;
    assert!(armed.is_none_or(|at| at > vsync + LATE), "{armed:?}");
    run.clock.set(vsync + LATE);
    run.harness.tick(LinkTick {
        timestamp: vsync,
        target: vsync + run.period,
        period: run.period,
        native_period: run.period,
    });
    run.settle();
    let late = timings.link_lateness().since(&before);
    assert_eq!(late.tick().samples(), 1, "{late:?}");
    assert_eq!(late.tick().buckets()[bucket], 1, "{late:?}");
    assert_eq!(late.tick().max(), Some(LATE));
    assert_eq!(late.timed().samples(), 0, "{late:?}");
    assert_eq!(late.busy().samples(), 0, "{late:?}");
    assert_eq!(
        (
            late.coalesced(),
            late.undelivered(),
            late.landed_while_busy()
        ),
        (0, 0, 0)
    );
    run.harness.shutdown();

    // A deadline: content demand arms L(k), which a warm estimator puts
    // a few ms after the tick.
    let mut run = Manual::start(Box::new(empty));
    run.warm_stage_costs();
    run.steps(8);
    let timings = hub(&run);
    let before = timings.link_lateness();
    let parks = run.harness.probe().parks;
    run.harness.scheduler().request_frame(Lane::Paint);
    run.parked_after(parks);
    let at = run
        .link
        .lock()
        .armed
        .take()
        .expect("the loop armed L(k) on its link");
    run.clock.set(at + LATE);
    run.harness.fire_deadline(at);
    run.settle();
    let late = timings.link_lateness().since(&before);
    assert_eq!(late.timed().samples(), 1, "{late:?}");
    assert_eq!(late.timed().buckets()[bucket], 1, "{late:?}");
    assert_eq!(late.tick().samples(), 0, "{late:?}");
    assert_eq!(late.busy().samples(), 0, "{late:?}");
    run.harness.shutdown();
}

/// A frame's start is filed under the wake that started it at its planned
/// instant: the timed wake at L(k), or the slot's tick. A frame an event
/// started is not filed.
#[cfg(feature = "metrics")]
#[test]
fn a_frame_start_is_filed_under_the_wake_that_started_it() {
    use kui_frame::FrameStart;

    const LATE: Duration = Duration::from_micros(300);
    let bucket = kui_frame::lateness_bucket(300_000);
    let starts = |late: &kui_frame::LinkLateness| {
        [FrameStart::Latch, FrameStart::Tick, FrameStart::Backup]
            .map(|start| late.frame_start(start).samples())
    };

    // The slot's tick starts an animation's frame.
    let mut run = Manual::start(Box::new(empty));
    let parks = run.harness.probe().parks;
    let _animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    run.steps(16);
    let timings = hub(&run);
    let before = timings.link_lateness();
    let produced = run.harness.probe().frames.len();
    let vsync = run.base + run.period * run.next_tick;
    run.next_tick += 1;
    run.clock.set(vsync + LATE);
    run.harness.tick(LinkTick {
        timestamp: vsync,
        target: vsync + run.period,
        period: run.period,
        native_period: run.period,
    });
    run.settle();
    assert!(
        run.harness.probe().frames.len() > produced,
        "the tick produced"
    );
    let late = timings.link_lateness().since(&before);
    assert_eq!(starts(&late), [0, 1, 0], "{late:?}");
    assert_eq!(late.frame_start(FrameStart::Tick).buckets()[bucket], 1);
    run.harness.shutdown();

    // The timed wake at L(k) starts a content frame; a resize, which an
    // event starts at once, is not filed.
    let mut run = Manual::start(Box::new(empty));
    run.warm_stage_costs();
    run.steps(8);
    let timings = hub(&run);
    let before = timings.link_lateness();
    let parks = run.harness.probe().parks;
    run.harness.scheduler().request_frame(Lane::Paint);
    run.parked_after(parks);
    let at = run
        .link
        .lock()
        .armed
        .take()
        .expect("the loop armed L(k) on its link");
    run.clock.set(at + LATE);
    run.harness.fire_deadline(at);
    run.settle();
    let late = timings.link_lateness().since(&before);
    assert_eq!(starts(&late), [1, 0, 0], "{late:?}");
    assert_eq!(late.frame_start(FrameStart::Latch).buckets()[bucket], 1);
    let before = timings.link_lateness();
    run.steps(8);
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(640, 300, 1.0),
    });
    let late = timings.link_lateness().since(&before);
    assert_eq!(starts(&late), [0, 0, 0], "{late:?}");

    // An event the same wake takes beside L(k)'s deadline started the
    // frame too: it is not filed.
    let parks = run.harness.probe().parks;
    run.harness.scheduler().request_frame(Lane::Paint);
    run.parked_after(parks);
    let at = run
        .link
        .lock()
        .armed
        .take()
        .expect("the loop armed L(k) on its link");
    let before = timings.link_lateness();
    let produced = run.harness.probe().frames.len();
    run.clock.set(at + LATE);
    let wake = Arc::clone(&run.wake);
    run.harness.on_next_iteration(move || wake.deadline(at));
    let parks = run.harness.probe().parks;
    let now = run.now();
    run.harness
        .send(WindowEvent::Input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::new(now, now, 1),
        }));
    // The hook's deadline is the link's, not one the harness sent.
    run.harness.wait_until(SETTLE, |state| {
        state.parks > parks && state.parked && wake_slot_is_empty(&run.wake)
    });
    assert!(
        run.harness.probe().frames.len() > produced,
        "the wake produced"
    );
    let late = timings.link_lateness().since(&before);
    assert_eq!(
        late.timed().samples(),
        1,
        "the deadline was taken: {late:?}"
    );
    assert_eq!(starts(&late), [0, 0, 0], "{late:?}");
    run.harness.shutdown();
}

/// A wait that returns at once did not park. A tick that lands during an
/// iteration's work, beside an event's bit the batch left set, makes the
/// next wait return without blocking: the next iteration takes it as busy
/// time, never as a parked tick.
#[cfg(feature = "metrics")]
#[test]
fn a_tick_that_lands_before_the_wait_gives_no_parked_sample() {
    let mut run = Manual::start(Box::new(empty));
    let parks = run.harness.probe().parks;
    let _animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    run.steps(16);
    let timings = hub(&run);
    let before = timings.link_lateness();
    let vsync = run.base + run.period * run.next_tick;
    run.next_tick += 1;
    run.clock.set(vsync + Duration::from_micros(300));
    let tick = LinkTick {
        timestamp: vsync,
        target: vsync + run.period,
        period: run.period,
        native_period: run.period,
    };
    let wake = Arc::clone(&run.wake);
    run.harness.on_next_park(move || {
        wake.signal(WakeReason::EVENT);
        wake.tick(tick);
    });
    // One iteration to reach that park: a wake that carries no demand.
    let parks = run.harness.probe().parks;
    run.wake.signal(WakeReason::RECLAIM);
    run.harness.wait_until(SETTLE, |state| {
        state.parks > parks + 1 && state.parked && wake_slot_is_empty(&run.wake)
    });
    let late = timings.link_lateness().since(&before);
    assert_eq!(late.tick().samples(), 0, "{late:?}");
    assert_eq!(late.timed().samples(), 0, "{late:?}");
    assert_eq!(late.busy().samples(), 1, "{late:?}");
    run.harness.shutdown();
}

/// A deadline that fires between an iteration's clock sample and its take
/// landed while the loop was working: it counts as landed while busy, not
/// as a timed wake of zero.
#[cfg(feature = "metrics")]
#[test]
fn a_deadline_that_fires_after_the_clock_sample_is_no_timed_wake() {
    let mut run = Manual::start(Box::new(empty));
    run.warm_stage_costs();
    run.steps(8);
    let timings = hub(&run);
    let parks = run.harness.probe().parks;
    run.harness.scheduler().request_frame(Lane::Paint);
    run.parked_after(parks);
    let at = run
        .link
        .lock()
        .armed
        .expect("the loop armed L(k) on its link");
    let before = timings.link_lateness();
    // The next iteration samples the clock 100 µs before L(k), and L(k)
    // fires just after that sample.
    run.clock.set(at - Duration::from_micros(100));
    let wake = Arc::clone(&run.wake);
    run.harness.on_next_iteration(move || wake.deadline(at));
    let parks = run.harness.probe().parks;
    run.wake.signal(WakeReason::RECLAIM);
    run.harness.wait_until(SETTLE, |state| {
        state.parks > parks && state.parked && wake_slot_is_empty(&run.wake)
    });
    let late = timings.link_lateness().since(&before);
    assert_eq!(late.timed().samples(), 0, "{late:?}");
    assert_eq!(late.landed_while_busy(), 1, "{late:?}");
    run.harness.shutdown();
}

/// The window task reports OS occlusion to its hub on the loop's clock,
/// because an occluded window produces no frame that could (the canary's
/// T3 fail-fast reads it).
#[cfg(feature = "metrics")]
#[test]
fn occlusion_reaches_the_metrics_hub() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(8);
    let hub = hub(&run);
    let limit = Duration::from_secs(5);
    let occluded_at = run.now();
    assert!(!hub.occluded_for(occluded_at + limit, limit), "visible");
    run.send(WindowEvent::Occluded { occluded: true });
    run.steps(40);
    assert!(
        !hub.occluded_for(occluded_at + limit - Duration::from_millis(1), limit),
        "not yet for the whole limit"
    );
    assert!(
        hub.occluded_for(occluded_at + limit, limit),
        "measured from the event, on the loop's clock"
    );
    run.send(WindowEvent::Occluded { occluded: false });
    assert!(
        !hub.occluded_for(occluded_at + Duration::from_mins(1), limit),
        "exposure clears it"
    );
    run.harness.shutdown();
}

/// A new window that waits for its visibility report is recorded occluded
/// from its creation, so a canary window that is never reported visible
/// fails fast instead of running its whole duration with no frame.
#[cfg(feature = "metrics")]
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_new_window_is_occluded_in_the_metrics_hub_until_reported_visible() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    let created = run.now();
    let hub = hub(&run);
    let limit = Duration::from_secs(5);
    run.steps(40);
    assert!(
        hub.occluded_for(created + limit, limit),
        "occluded from creation, on the loop's clock"
    );
    run.send(WindowEvent::Occluded { occluded: false });
    assert!(
        !hub.occluded_for(created + Duration::from_mins(1), limit),
        "the visibility report clears it"
    );
    run.harness.shutdown();
}

/// Every sample reads 12 ms after the previous one, so every frame step
/// overruns its 8 ms slot and the loop never waits.
struct OverrunClock {
    base: Instant,
    samples: AtomicU64,
}

impl Clock for OverrunClock {
    fn now(&self) -> Instant {
        let n = self.samples.fetch_add(1, Ordering::Relaxed);
        self.base + Duration::from_millis(12 * n)
    }
}

struct NullLink;

impl LinkControl for NullLink {
    fn start(&self) {}

    fn stop(&self) {}

    fn arm_deadline(&self, _at: Instant) {}

    fn disarm_deadline(&self) {}

    fn set_period(&self, _period: Duration) {}
}

fn overrunning() -> LoopHarness {
    let harness = LoopHarness::start(
        LoopHarnessConfig {
            clock: Arc::new(OverrunClock {
                base: Instant::now(),
                samples: AtomicU64::new(0),
            }),
            wake: WakeSlot::new(),
            link: Box::new(NullLink),
            period: PERIOD,
            size: size(),
            park_delay: Duration::ZERO,
        },
        Box::new(|| Box::new(Spinner::new()) as Box<dyn AnyView>),
    );
    let state = harness.wait_for_frames(1_000, SETTLE);
    assert_eq!(state.parks, 0, "every step overran: the loop never waited");
    harness
}

fn joins_within(timeout: Duration, join: impl FnOnce() + Send + 'static) {
    let (done, joined) = mpsc::channel();
    std::thread::spawn(move || {
        join();
        let _ = done.send(());
    });
    joined
        .recv_timeout(timeout)
        .expect("the overrunning loop exited and joined");
}

#[test]
fn an_overrunning_loop_still_sees_shutdown() {
    let harness = overrunning();
    joins_within(Duration::from_secs(5), move || harness.shutdown());
}

#[test]
fn an_overrunning_loop_still_sees_its_window_close() {
    let harness = overrunning();
    joins_within(Duration::from_secs(5), move || harness.close());
}

/// A closed window's loop ends on its disconnected channel alone, and its
/// UI thread then fires its exit notice once, by itself: nothing signals
/// `SHUTDOWN` and nothing has joined the thread yet. The host wakes on that
/// notice and drops the window.
#[test]
fn a_closed_window_s_ui_thread_fires_its_exit_notice_before_any_join() {
    let wake = WakeSlot::new();
    let (notice_tx, notice) = mpsc::channel();
    let mut harness = LoopHarness::start_with_exit_notice(
        LoopHarnessConfig {
            clock: Arc::new(SystemClock),
            wake: Arc::clone(&wake),
            link: Box::new(NullLink),
            period: PERIOD,
            size: size(),
            park_delay: Duration::ZERO,
        },
        Box::new(empty),
        Box::new(move || {
            let _ = notice_tx.send(());
        }),
    );
    harness.settle(SETTLE);
    assert_eq!(
        notice.try_recv(),
        Err(mpsc::TryRecvError::Empty),
        "no notice while the window is open"
    );
    harness.close_channel();
    notice
        .recv_timeout(SETTLE)
        .expect("the loop ended on its disconnect and the thread sent its exit notice");
    assert!(
        !wake.pending().contains(WakeReason::SHUTDOWN),
        "the loop ended without SHUTDOWN"
    );
    harness.close();
    assert_eq!(
        notice.try_recv(),
        Err(mpsc::TryRecvError::Disconnected),
        "the notice fired once"
    );
}

/// H07 cut 1: a panic on the window's UI thread sends one death notice,
/// after the loop's state dropped. Its event receiver is gone by then, so a
/// send is refused as `Closed` and the window takes no input. The join
/// still reports the panic and finds the one notice.
#[test]
fn a_panicking_loop_sends_one_death_notice_and_takes_no_input() {
    let mut run = Manual::start(Box::new(empty));
    // As `Teardown::Panic`: a fresh unused slot lets the registration's
    // wake produce at once.
    run.clock.advance(Duration::from_secs(1));
    let _panic = run
        .harness
        .scheduler()
        .on_frame(Lane::Paint, Activity::Essential, None, |_| {
            panic!("intentional window-task panic for death-notice coverage")
        });
    assert!(
        run.harness.wait_for_death(SETTLE),
        "the loop's UI thread sent its death notice"
    );
    let refused = run.harness.try_send(WindowEvent::RedrawRequested);
    assert!(
        matches!(refused, Err(TrySendError::Closed(_))),
        "a dead loop's channel refuses every event: {refused:?}"
    );
    run.harness.join_panicked();
}

#[derive(Clone, Copy)]
enum Teardown {
    Shutdown,
    Close,
    Panic,
}

impl Teardown {
    fn finish(self, run: Manual) {
        match self {
            Self::Shutdown => run.harness.shutdown(),
            Self::Close => run.harness.close(),
            Self::Panic => {
                // A fresh unused slot lets the registration's wake produce
                // immediately, without a deadline supplied by this test.
                run.clock.advance(Duration::from_secs(1));
                let _panic = run.harness.scheduler().on_frame(
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    |_| panic!("intentional window-task panic for teardown coverage"),
                );
                run.harness.join_panicked();
            }
        }
    }
}

/// The callback owns its binding, so dropping the container alone cannot
/// destroy it. Every window exit path must explicitly clear registrations.
fn self_binding_capture_drops_on_teardown(teardown: Teardown) {
    struct Capture {
        _binding: Arc<kui::scheduler::SchedulerBinding>,
        dropped: Arc<AtomicBool>,
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    let run = Manual::start(Box::new(empty));
    let dropped = Arc::new(AtomicBool::new(false));
    let capture = Capture {
        _binding: Arc::clone(run.harness.scheduler()),
        dropped: Arc::clone(&dropped),
    };
    let registration =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            });
    registration.pause();
    assert!(!dropped.load(Ordering::SeqCst));
    teardown.finish(run);
    assert!(
        dropped.load(Ordering::SeqCst),
        "window teardown destroys a callback owning its binding, even while its handle lives"
    );
    drop(registration);
}

#[test]
fn shutdown_drops_a_registration_that_owns_its_binding() {
    self_binding_capture_drops_on_teardown(Teardown::Shutdown);
}

#[test]
fn window_close_drops_a_registration_that_owns_its_binding() {
    self_binding_capture_drops_on_teardown(Teardown::Close);
}

/// Element unmount callbacks run while the container drops. Their captures
/// must also be gone before the window task finishes its registry drain.
fn unmount_registration_drops_on_teardown(teardown: Teardown) {
    struct Capture {
        _binding: Arc<kui::scheduler::SchedulerBinding>,
        dropped: Arc<AtomicBool>,
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    let binding_slot = Arc::new(Mutex::new(None::<Arc<kui::scheduler::SchedulerBinding>>));
    let dropped = Arc::new(AtomicBool::new(false));
    let unmounted = Arc::new(AtomicBool::new(false));
    let (slot, flag, unmount_flag) = (
        Arc::clone(&binding_slot),
        Arc::clone(&dropped),
        Arc::clone(&unmounted),
    );
    let run = Manual::start(Box::new(move || {
        let (slot, flag, unmount_flag) = (
            Arc::clone(&slot),
            Arc::clone(&flag),
            Arc::clone(&unmount_flag),
        );
        Box::new(Empty.on_unmount(move |_| {
            unmount_flag.store(true, Ordering::SeqCst);
            let binding = slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("binding installed before teardown");
            let capture = Capture {
                _binding: Arc::clone(&binding),
                dropped: Arc::clone(&flag),
            };
            let registration =
                binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    std::hint::black_box(&capture);
                    ControlFlow::Continue
                });
            drop(registration);
        }))
    }));
    *binding_slot.lock().unwrap_or_else(PoisonError::into_inner) =
        Some(Arc::clone(run.harness.scheduler()));
    teardown.finish(run);
    assert!(unmounted.load(Ordering::SeqCst));
    assert!(
        dropped.load(Ordering::SeqCst),
        "teardown drains self-owning callbacks registered during element unmount"
    );
}

#[test]
fn shutdown_drops_a_registration_created_during_unmount() {
    unmount_registration_drops_on_teardown(Teardown::Shutdown);
}

#[test]
fn window_close_drops_a_registration_created_during_unmount() {
    unmount_registration_drops_on_teardown(Teardown::Close);
}

#[test]
fn panicked_window_task_drops_a_registration_that_owns_its_binding() {
    self_binding_capture_drops_on_teardown(Teardown::Panic);
}

#[test]
fn panicked_window_task_drops_a_registration_created_during_unmount() {
    unmount_registration_drops_on_teardown(Teardown::Panic);
}

/// Tick the link whenever the real loop starts it, as the production link
/// would. This catches accidental link activation at a parked deadline.
fn ambient_deadlines_follow_admitted_slots(hz: u32, slots_per_fire: u32) {
    let mut run = Manual::start_with_period(
        Box::new(empty),
        WakeSlot::new(),
        Duration::ZERO,
        Duration::from_secs(1) / hz,
    );
    let parks = run.harness.probe().parks;
    let calls = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&calls);
    let _registration = run
        .harness
        .scheduler()
        .on_frame(Lane::Paint, Activity::Ambient, None, move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            ControlFlow::Continue
        })
        .endless();
    run.parked_after(parks);
    // Startup geometry and first-registration demand can already be running
    // the link. Measure only the steady capped pulse after startup settles.
    run.steps(200);
    let before = run.harness.probe();
    let calls_before = calls.load(Ordering::SeqCst);
    run.steps(1_000);
    let after = run.harness.probe();
    let firings = calls.load(Ordering::SeqCst) - calls_before;
    let frames = &after.frames[before.frames.len()..];
    assert!(firings >= 20, "{hz} Hz: the Ambient pulse is running");
    assert_eq!(
        after.parks - before.parks,
        u64::from(firings),
        "{hz} Hz: exactly one park/wake per Ambient firing"
    );
    assert_eq!(after.link_ticks - before.link_ticks, 0, "{hz} Hz");
    assert_eq!(after.deadlines - before.deadlines, u64::from(firings));
    assert_eq!(frames.len(), firings as usize);
    assert!(
        frames.iter().all(|frame| frame.published),
        "every Ambient deadline fires and publishes; no clean produces: {frames:?}"
    );
    assert!(
        frames
            .windows(2)
            .all(|pair| pair[1].slot - pair[0].slot == u64::from(slots_per_fire)),
        "Ambient firings stay on the display slots: {frames:?}"
    );
    assert!(!run.link.lock().running);
    run.harness.shutdown();
}

#[test]
fn ambient_30fps_has_one_deadline_and_fire_per_four_120hz_slots() {
    ambient_deadlines_follow_admitted_slots(120, 4);
}

#[test]
fn ambient_30fps_has_one_deadline_and_fire_per_two_60hz_slots() {
    ambient_deadlines_follow_admitted_slots(60, 2);
}

#[test]
fn ambient_30fps_has_one_deadline_and_fire_per_five_144hz_slots() {
    ambient_deadlines_follow_admitted_slots(144, 5);
}

#[test]
fn an_essential_parked_deadline_publishes_once_without_starting_the_link() {
    let mut run = Manual::start(Box::new(empty));
    let parks = run.harness.probe().parks;
    let calls = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&calls);
    let registration =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |info| {
                counter.fetch_add(1, Ordering::SeqCst);
                ControlFlow::WaitUntil(info.now + Duration::from_millis(500))
            });
    registration.resume_at(run.now() + Duration::from_millis(500));
    run.parked_after(parks);
    run.steps(100);
    let before = run.harness.probe();
    let calls_before = calls.load(Ordering::SeqCst);
    run.steps(600);
    let after = run.harness.probe();
    let frames = &after.frames[before.frames.len()..];
    assert_eq!(calls.load(Ordering::SeqCst) - calls_before, 1);
    assert_eq!(
        frames.len(),
        1,
        "the caret deadline produces just one frame"
    );
    assert!(frames[0].published);
    assert_eq!(after.parks - before.parks, 1);
    assert_eq!(after.link_ticks - before.link_ticks, 0);
    assert!(!run.link.lock().running);
    run.harness.shutdown();
}

/// Cancelled callbacks are host maintenance, including after the last frame
/// and while hidden. The clock and link never advance during cancellation.
fn k3_reclaim_without_frames(occluded: bool) {
    const REGISTRATIONS: usize = 100_000;
    const BATCH: usize = 256;
    type Release = Arc<(Mutex<bool>, std::sync::Condvar)>;
    struct ReleaseOnExit(Release);
    impl Drop for ReleaseOnExit {
        fn drop(&mut self) {
            *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
            self.0.1.notify_all();
        }
    }
    struct CountDrop {
        dropped: Arc<std::sync::atomic::AtomicUsize>,
        first_batch: Option<Release>,
    }
    impl Drop for CountDrop {
        fn drop(&mut self) {
            if let Some(release) = &self.first_batch {
                let (ready, changed) = &**release;
                let guard = ready.lock().unwrap_or_else(PoisonError::into_inner);
                drop(
                    changed
                        .wait_while(guard, |ready| !*ready)
                        .unwrap_or_else(PoisonError::into_inner),
                );
            }
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
    let mut run = Manual::start(Box::new(empty));
    run.send(WindowEvent::Occluded { occluded: true });
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let binding = Arc::clone(run.harness.scheduler());
    // Hold the first host destruction until the whole first burst is dead.
    // This establishes the measured 256 high-water mark independently of
    // thread scheduling, without changing subsequent host service.
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let _release_on_exit = ReleaseOnExit(Arc::clone(&release));
    // Prepare live paused callbacks with the task free to process registration
    // wakes. Cancelling an old paused handle must itself request maintenance.
    let handles: Vec<_> = (0..REGISTRATIONS)
        .map(|index| {
            let capture = CountDrop {
                dropped: Arc::clone(&dropped),
                first_batch: (index < BATCH).then(|| Arc::clone(&release)),
            };
            let handle = binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&capture);
                panic!("a paused callback must never fire");
            });
            handle.pause();
            handle
        })
        .collect();
    if !occluded {
        run.send(WindowEvent::Occluded { occluded: false });
        run.steps(40);
    }
    let before = run.harness.settle(SETTLE);
    assert!(!run.link.lock().running);
    let link_starts = run.link.lock().starts;
    let deadline_arms = run.link.lock().deadline_arms;
    let mut cancelled = 0;
    let mut high_water = 0;
    let mut batch = Vec::with_capacity(BATCH);
    for handle in handles {
        batch.push(handle);
        if batch.len() == BATCH || cancelled + batch.len() == REGISTRATIONS {
            cancelled += batch.len();
            batch.clear();
            high_water = high_water.max(cancelled - dropped.load(Ordering::SeqCst));
            if cancelled == BATCH {
                *release.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
                release.1.notify_all();
            }
            run.harness.wait_until(SETTLE, |state| {
                state.parked && dropped.load(Ordering::SeqCst) == cancelled
            });
            assert_eq!(dropped.load(Ordering::SeqCst), cancelled);
            assert!(!run.link.lock().running, "reclaim started the display link");
            assert_eq!(
                run.link.lock().armed,
                None,
                "reclaim armed a deadline during the run"
            );
        }
    }
    let after = run.harness.settle(SETTLE);
    assert_eq!(
        after.frames.len(),
        before.frames.len(),
        "reclaim produced a frame"
    );
    assert_eq!(dropped.load(Ordering::SeqCst), REGISTRATIONS);
    assert_eq!(
        high_water, BATCH,
        "measured peak of cancelled, still-retained captures"
    );
    assert_eq!(
        run.link.lock().starts,
        link_starts,
        "reclaim must never start the link"
    );
    assert_eq!(run.link.lock().armed, None, "reclaim armed a deadline");
    assert_eq!(
        run.link.lock().deadline_arms,
        deadline_arms,
        "reclaim transiently armed a deadline"
    );
    run.harness.shutdown();
}

#[test]
fn k3_idle_window_reclaims_cancelled_callbacks_without_frames() {
    k3_reclaim_without_frames(false);
}

#[test]
fn k3_occluded_window_reclaims_cancelled_callbacks_without_frames() {
    k3_reclaim_without_frames(true);
}

/// An input handler's cancellation must be destroyed after the input frame.
#[test]
fn k3_input_frame_precedes_cancelled_capture_destruction() {
    struct AtDrop {
        builds: Arc<AtomicU32>,
        seen: Arc<AtomicU32>,
    }
    impl Drop for AtDrop {
        fn drop(&mut self) {
            self.seen
                .store(self.builds.load(Ordering::SeqCst), Ordering::SeqCst);
        }
    }
    let value = Observable::new(0_u32);
    let read = value.clone();
    let builds = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&builds);
    let held = Arc::new(Mutex::new(None::<FrameRegistration>));
    let handler_held = Arc::clone(&held);
    let mut run = Manual::start(Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(&read);
            counter.fetch_add(1, Ordering::SeqCst);
            let held = Arc::clone(&handler_held);
            let value = value.clone();
            RectView::new()
                .frame_size(100.0, 100.0)
                .on_hover(move |inside| {
                    if inside {
                        drop(held.lock().unwrap_or_else(PoisonError::into_inner).take());
                        value.set(1);
                    }
                })
        })) as Box<dyn AnyView>
    }));
    // Registration is initially active: hide the window until the handle is
    // paused and installed, so a setup frame cannot consume the input's slot.
    run.send(WindowEvent::Occluded { occluded: true });
    let seen = Arc::new(AtomicU32::new(0));
    let capture = AtDrop {
        builds: Arc::clone(&builds),
        seen: Arc::clone(&seen),
    };
    let handle =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Break
            });
    handle.pause();
    *held.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(40);
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "the paused capture survives until the input handler cancels it"
    );
    let before = builds.load(Ordering::SeqCst);
    run.send(pointer(run.now(), 0));
    run.harness.wait_until(SETTLE, |state| {
        state.parked && seen.load(Ordering::SeqCst) > 0
    });
    assert_eq!(builds.load(Ordering::SeqCst), before + 1);
    assert_eq!(
        seen.load(Ordering::SeqCst),
        before + 1,
        "reclaim delayed the due input frame"
    );
    run.harness.shutdown();
}

/// This uses the actual WindowTask::produce guard, not a hand-built scope.
fn k3_rebuild_churn_counts(churn: bool, stale_reclaim: bool) -> (u64, u64, usize) {
    const FRAMES: u32 = 16;
    let value = Observable::new(0_u32);
    let read = value.clone();
    let binding = Arc::new(Mutex::new(std::sync::Weak::<SchedulerBinding>::new()));
    let in_view = Arc::clone(&binding);
    let dropped = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&dropped);
    struct Count(Arc<AtomicU32>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let wake = WakeSlot::new();
    let view_wake = Arc::clone(&wake);
    let mut run = Manual::start_with(
        Box::new(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let _ = ctx.read(&read);
                if stale_reclaim {
                    view_wake.signal(WakeReason::RECLAIM);
                }
                if churn
                    && let Some(binding) = in_view
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .upgrade()
                {
                    let capture = Count(Arc::clone(&counter));
                    drop(
                        binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                            std::hint::black_box(&capture);
                            ControlFlow::Break
                        }),
                    );
                }
                Empty
            })) as Box<dyn AnyView>
        }),
        wake,
        Duration::ZERO,
    );
    *binding.lock().unwrap_or_else(PoisonError::into_inner) =
        Arc::downgrade(run.harness.scheduler());
    run.steps(40);
    // Each frame's feedback is stored before the loop's next iteration, so
    // both runs feed the late latch's estimator at the same iterations
    // and arm the same deadlines.
    run.presented_count();
    let before = run.harness.probe();
    for frame in 1..=FRAMES {
        let parks = run.harness.probe().parks;
        value.set(frame);
        run.parked_after(parks);
        run.steps(16);
        run.presented_count();
        if churn {
            assert_eq!(dropped.load(Ordering::SeqCst), frame);
        }
    }
    let after = run.harness.probe();
    let counts = (
        after.wakes - before.wakes,
        after.iterations - before.iterations,
        after.frames.len() - before.frames.len(),
    );
    assert_eq!(counts.2, FRAMES as usize);
    run.harness.shutdown();
    counts
}

#[test]
fn k3_rebuild_churn_has_baseline_wakes_and_iterations() {
    assert_eq!(
        k3_rebuild_churn_counts(true, false),
        k3_rebuild_churn_counts(false, false)
    );
}

#[test]
fn k3_destructor_registration_chain_parks_after_bounded_generations() {
    struct Chain {
        binding: std::sync::Weak<SchedulerBinding>,
        dropped: Arc<AtomicU32>,
        enabled: Arc<AtomicBool>,
    }
    impl Drop for Chain {
        fn drop(&mut self) {
            let count = self.dropped.fetch_add(1, Ordering::SeqCst) + 1;
            if !self.enabled.load(Ordering::SeqCst) || count >= 100 {
                return;
            }
            let Some(binding) = self.binding.upgrade() else {
                return;
            };
            let next = Self {
                binding: self.binding.clone(),
                dropped: Arc::clone(&self.dropped),
                enabled: Arc::clone(&self.enabled),
            };
            drop(
                binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    std::hint::black_box(&next);
                    ControlFlow::Break
                }),
            );
        }
    }
    let wake = WakeSlot::new();
    let mut run = Manual::start_with(Box::new(empty), Arc::clone(&wake), Duration::ZERO);
    // Hide the initially active head until it is paused, so registration's
    // STATE wake cannot produce a setup frame and reset the generation count.
    run.send(WindowEvent::Occluded { occluded: true });
    let dropped = Arc::new(AtomicU32::new(0));
    let enabled = Arc::new(AtomicBool::new(true));
    let capture = Chain {
        binding: Arc::downgrade(run.harness.scheduler()),
        dropped: Arc::clone(&dropped),
        enabled: Arc::clone(&enabled),
    };
    let head =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Break
            });
    head.pause();
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(40);
    let before = run.settle();
    // Dropping the paused head sends only RECLAIM after setup has settled.
    drop(head);
    let observed = Cell::new(0);
    let after = run.harness.wait_until(SETTLE, |state| {
        let count = dropped.load(Ordering::SeqCst);
        if state.parked && count >= 16 && wake_slot_is_empty(&wake) {
            // The probe lock prevents the next loop iteration from starting
            // between the measured count and disabling further replication.
            observed.set(count);
            enabled.store(false, Ordering::SeqCst);
            true
        } else {
            false
        }
    });
    assert_eq!(
        observed.get(),
        16,
        "destructor generations kept the idle task hot"
    );
    assert!(after.parked);
    assert_eq!(after.frames.len(), before.frames.len());
    assert!(after.iterations - before.iterations <= 18);
    assert!(!run.link.lock().running);
    assert_eq!(run.link.lock().armed, None);
    run.harness.shutdown();
}

#[test]
fn k3f2_a_preexisting_40_chain_drains_in_an_idle_window() {
    struct Capture {
        next: Option<FrameRegistration>,
        dropped: Arc<AtomicU32>,
    }
    impl Drop for Capture {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
            drop(self.next.take());
        }
    }
    let wake = WakeSlot::new();
    let mut run = Manual::start_with(Box::new(empty), Arc::clone(&wake), Duration::ZERO);
    run.send(WindowEvent::Occluded { occluded: true });
    let dropped = Arc::new(AtomicU32::new(0));
    let mut head = None;
    for _ in 0..40 {
        let capture = Capture {
            next: head.take(),
            dropped: Arc::clone(&dropped),
        };
        let handle =
            run.harness
                .scheduler()
                .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    std::hint::black_box(&capture);
                    panic!("paused registration fired")
                });
        handle.pause();
        head = Some(handle);
    }
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(40);
    let before = run.settle();
    let starts = run.link.lock().starts;
    let arms = run.link.lock().deadline_arms;
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(run.link.lock().armed, None);
    drop(head);
    let observed = Cell::new(0);
    let after = run.harness.wait_until(SETTLE, |state| {
        let count = dropped.load(Ordering::SeqCst);
        if state.parked
            && wake_slot_is_empty(&wake)
            && (count == 40 || state.iterations > before.iterations)
        {
            observed.set(count);
            true
        } else {
            false
        }
    });
    assert_eq!(
        observed.get(),
        40,
        "an idle ownership chain must drain completely"
    );
    assert!(after.iterations - before.iterations <= 41);
    assert_eq!(after.events_processed, before.events_processed);
    assert_eq!(after.frames.len(), before.frames.len());
    assert_eq!(run.link.lock().starts, starts);
    assert_eq!(run.link.lock().deadline_arms, arms);
    assert_eq!(run.link.lock().armed, None);
    assert!(!run.link.lock().running);
    eprintln!(
        "K3F2 pre-existing real-loop chain: {} passes",
        after.iterations - before.iterations
    );
    run.harness.shutdown();
}

#[test]
fn k3f2_wait_until_arms_before_reclaim_and_reobserves_destructor_registrations() {
    struct Block {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }
    impl Drop for Block {
        fn drop(&mut self) {
            let _ = self.entered.send(());
            let _ = self.release.recv_timeout(SETTLE);
        }
    }
    struct Register {
        binding: std::sync::Weak<SchedulerBinding>,
        link: ScriptedLink,
        armed_when_dropped: Arc<Mutex<Option<Instant>>>,
        handle: Arc<Mutex<Option<FrameRegistration>>>,
        fired: Arc<Mutex<Vec<Instant>>>,
    }
    impl Drop for Register {
        fn drop(&mut self) {
            *self.armed_when_dropped.lock().unwrap() = self.link.lock().armed;
            let Some(binding) = self.binding.upgrade() else {
                return;
            };
            let fired = Arc::clone(&self.fired);
            *self.handle.lock().unwrap() =
                Some(
                    binding.on_frame(Lane::Paint, Activity::Essential, None, move |info| {
                        fired.lock().unwrap().push(info.now);
                        ControlFlow::Continue
                    }),
                );
        }
    }
    let wake = WakeSlot::new();
    let mut run = Manual::start_with(Box::new(empty), Arc::clone(&wake), Duration::ZERO);
    run.send(WindowEvent::Occluded { occluded: true });
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let block = Block {
        entered: entered_tx,
        release: release_rx,
    };
    let blocker =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&block);
                ControlFlow::Break
            });
    blocker.pause();
    let armed_when_dropped = Arc::new(Mutex::new(None));
    let handle = Arc::new(Mutex::new(None));
    let fired = Arc::new(Mutex::new(Vec::new()));
    let register = Register {
        binding: Arc::downgrade(run.harness.scheduler()),
        link: run.link.clone(),
        armed_when_dropped: Arc::clone(&armed_when_dropped),
        handle: Arc::clone(&handle),
        fired: Arc::clone(&fired),
    };
    let doomed =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&register);
                ControlFlow::Break
            });
    doomed.pause();
    let deadline_registration =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Break
            });
    deadline_registration.pause();
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(40);
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(401, 300, 1.0),
    });
    let before = run.harness.probe();
    let deadline = run.now() + Duration::from_millis(100);
    // Hold the idle pass after its snapshot, so both the new deadline and
    // the second cancellation are visible together on its next iteration.
    drop(blocker);
    entered_rx
        .recv_timeout(SETTLE)
        .expect("idle reclaim entered");
    deadline_registration.resume_at(deadline);
    drop(doomed);
    release_tx.send(()).unwrap();
    run.harness.wait_until(SETTLE, |state| {
        state.parked && handle.lock().unwrap().is_some() && wake_slot_is_empty(&wake)
    });
    assert_eq!(
        *armed_when_dropped.lock().unwrap(),
        Some(deadline),
        "the WaitUntil deadline must be armed before any user destructor runs"
    );
    assert_eq!(run.harness.probe().frames.len(), before.frames.len());
    assert!(
        fired.lock().unwrap().is_empty(),
        "the current slot is already taken"
    );
    // Restarting the stopped link first waits out this extrapolated slot's
    // 250 us entry tolerance, then observes that the resize consumed it.
    assert_eq!(
        run.fire_armed(),
        run.base + PERIOD * 5 + Duration::from_micros(250)
    );
    assert!(fired.lock().unwrap().is_empty());
    assert_eq!(
        run.link.lock().armed,
        Some(run.base + PERIOD * 6 + Duration::from_micros(250))
    );
    run.step_to_next_tick();
    assert_eq!(*fired.lock().unwrap(), vec![run.now()]);
    assert_eq!(run.harness.probe().frames.len(), before.frames.len() + 1);
    assert_eq!(
        run.link.lock().armed,
        Some(run.now() + PERIOD + PERIOD / 4),
        "STATE replaced the distant deadline with the continuing registration's next-slot backup"
    );
    run.harness.shutdown();
}

#[test]
fn k3_one_cancellation_under_100000_live_paused_registrations_takes_one_iteration() {
    let mut run = Manual::start(Box::new(empty));
    run.send(WindowEvent::Occluded { occluded: true });
    let dropped = Arc::new(AtomicBool::new(false));
    struct Flag(Arc<AtomicBool>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let capture = Flag(Arc::clone(&dropped));
    let cancelled =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&capture);
                panic!("paused registration fired");
            });
    cancelled.pause();
    let live: Vec<_> = (0..100_000)
        .map(|_| {
            let handle =
                run.harness
                    .scheduler()
                    .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                        panic!("paused registration fired");
                    });
            handle.pause();
            handle
        })
        .collect();
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(40);
    let before = run.harness.probe();
    drop(cancelled);
    let after = run.harness.wait_until(SETTLE, |state| {
        state.parked && dropped.load(Ordering::SeqCst)
    });
    assert_eq!(after.iterations - before.iterations, 1);
    assert_eq!(after.wakes - before.wakes, 1);
    assert_eq!(after.parks - before.parks, 1);
    assert_eq!(after.frames.len(), before.frames.len());
    assert_eq!(run.link.lock().armed, None);
    assert!(!run.link.lock().running);
    // Teardown owns these still-live registrations; cancellation is not part
    // of the counted maintenance interval.
    run.harness.shutdown();
    drop(live);
}

#[test]
fn k3_reclaim_bit_left_by_a_frame_is_consumed_in_its_postproduce_iteration() {
    let baseline = k3_rebuild_churn_counts(false, false);
    let leftover = k3_rebuild_churn_counts(false, true);
    assert_eq!(leftover.2, baseline.2);
    assert_eq!(
        leftover.1, baseline.1,
        "one ordinary post-produce iteration drains the bit"
    );
    assert_eq!(leftover.0, baseline.0 + baseline.2 as u64);
}

/// A burst of B cancellations beneath L live paused registrations on the real loop.
/// Each of the ceil(B/256) continuation iterations also walks the slab in
/// `next_registration_wake`, so the host
/// cost is O(B*L/256) even though the DIRTY scan runs once. Reports
/// iterations, wakes and wall time for (B, L) in {(100k, 0), (100k, 16k),
/// (100k, 100k)}.
///
/// Run: `cargo test --offline --locked -p kui --features testing
/// --test loop_t0_integration large_cancellation_backlog_beneath_live_registrations
/// -- --ignored --nocapture`.
#[test]
#[ignore = "explicit real-loop cancellation backlog timing study"]
fn large_cancellation_backlog_beneath_live_registrations() {
    struct BacklogDropCount(Arc<AtomicUsize>);
    impl Drop for BacklogDropCount {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    for (burst, live) in [
        (100_000usize, 0usize),
        (100_000, 16_384),
        (100_000, 100_000),
    ] {
        let mut run = Manual::start(Box::new(empty));
        run.send(WindowEvent::Occluded { occluded: true });
        let binding = Arc::clone(run.harness.scheduler());
        let live_handles: Vec<_> = (0..live)
            .map(|_| {
                let h = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
                    panic!("paused fired")
                });
                h.pause();
                h
            })
            .collect();
        let dropped = Arc::new(AtomicUsize::new(0));
        let doomed: Vec<_> = (0..burst)
            .map(|_| {
                let flag = BacklogDropCount(Arc::clone(&dropped));
                let h = binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    std::hint::black_box(&flag);
                    panic!("paused fired")
                });
                h.pause();
                h
            })
            .collect();
        let before = run.settle();
        let t = Instant::now();
        drop(doomed);
        let after = run.harness.wait_until(SETTLE, |s: &ProbeState| {
            s.parked && dropped.load(Ordering::SeqCst) == burst && wake_slot_is_empty(&run.wake)
        });
        let wall = t.elapsed();
        let (starts, arms) = {
            let state = run.link.lock();
            (state.starts, state.deadline_arms)
        };
        eprintln!(
            concat!(
                "cancellation backlog burst={} live={}: iterations={} wakes={} parks={} ",
                "wall={:?} frames={} link_starts={} arms={}"
            ),
            burst,
            live,
            after.iterations - before.iterations,
            after.wakes - before.wakes,
            after.parks - before.parks,
            wall,
            after.frames.len() - before.frames.len(),
            starts,
            arms,
        );
        assert_eq!(after.frames.len(), before.frames.len());
        run.harness.shutdown();
        drop(live_handles);
    }
}

/// A capture whose destructor counts itself and, while `enabled`, registers
/// the next one: a destructor chain that never ends by itself.
struct ReplicatingChain {
    binding: std::sync::Weak<SchedulerBinding>,
    generations: Arc<AtomicU32>,
    enabled: Arc<AtomicBool>,
}
impl Drop for ReplicatingChain {
    fn drop(&mut self) {
        self.generations.fetch_add(1, Ordering::SeqCst);
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        let Some(binding) = self.binding.upgrade() else {
            return;
        };
        let next = Self {
            binding: self.binding.clone(),
            generations: Arc::clone(&self.generations),
            enabled: Arc::clone(&self.enabled),
        };
        drop(
            binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                std::hint::black_box(&next);
                ControlFlow::Break
            }),
        );
    }
}

/// The probe once the loop is parked with nothing pending and the chain has
/// counted at least `minimum`, and the count then. The count is read while
/// holding the same probe lock as the parked state, before a later wake can
/// begin the next iteration; `disable` stops the replication under that
/// lock too.
fn parked_chain_snapshot(
    run: &Manual,
    generations: &AtomicU32,
    minimum: u32,
    disable: Option<&AtomicBool>,
) -> (ProbeState, u32) {
    let observed = Cell::new(0);
    let state = run.harness.wait_until(SETTLE, |state| {
        let count = generations.load(Ordering::SeqCst);
        if state.parked && count >= minimum && wake_slot_is_empty(&run.wake) {
            observed.set(count);
            if let Some(enabled) = disable {
                enabled.store(false, Ordering::SeqCst);
            }
            true
        } else {
            false
        }
    });
    (state, observed.get())
}

/// Outside activity grants a parked self-replicating chain a fresh budget:
/// an input event, a frame request and cancellation from another thread.
#[test]
fn a_parked_destructor_chain_rearms_on_input_request_and_external_cancellation() {
    let mut run = Manual::start(Box::new(empty));
    // Pause both handles while hidden: an initially active head must not
    // produce a setup frame before its cancellation reaches the host.
    run.send(WindowEvent::Occluded { occluded: true });
    let binding = Arc::clone(run.harness.scheduler());
    let victim = binding.on_frame(Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Break
    });
    victim.pause();
    let generations = Arc::new(AtomicU32::new(0));
    let enabled = Arc::new(AtomicBool::new(true));
    let capture = ReplicatingChain {
        binding: Arc::downgrade(&binding),
        generations: Arc::clone(&generations),
        enabled: Arc::clone(&enabled),
    };
    let head = binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
        std::hint::black_box(&capture);
        ControlFlow::Break
    });
    head.pause();
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(40);
    let before = run.settle();
    // Dropping the paused head sends only RECLAIM, preserving the free slot.
    drop(head);
    let (parked, initial) = parked_chain_snapshot(&run, &generations, 16, None);
    assert_eq!(initial, 16, "parked at the cap");
    assert_eq!(parked.frames.len(), before.frames.len());

    run.send(pointer(run.now(), 0));
    let (after_input, input_generations) =
        parked_chain_snapshot(&run, &generations, initial + 16, None);
    assert_eq!(
        input_generations,
        initial + 1 + 16,
        "the input frame sweeps once, then grants 16 creating passes"
    );

    std::thread::spawn(move || binding.request_frame(Lane::Paint))
        .join()
        .unwrap();
    let (request, request_generations) =
        parked_chain_snapshot(&run, &generations, input_generations + 16, None);
    assert_eq!(request_generations, input_generations + 16);
    // A lane wake alone grants nothing: the request resumed the chain where
    // it was made, once. Resumed again on the loop, a request whose thread
    // was descheduled between its resume and its wake got 9 + 16 passes.
    run.wake.signal(WakeReason::PAINT);
    let lane_alone = parked_chain_snapshot(&run, &generations, request_generations, None).1;
    assert_eq!(lane_alone, request_generations);
    // The request is content demand: fire its latch, then stop the idle link.
    // Every delivered tick/deadline grants 16 passes; a full-frame sweep adds one.
    run.steps(40);
    let (after_frame, frame_generations) =
        parked_chain_snapshot(&run, &generations, request_generations, None);
    let subsequent_activity =
        after_frame.link_ticks - request.link_ticks + after_frame.deadlines - request.deadlines;
    assert_eq!(
        u64::from(frame_generations - request_generations),
        subsequent_activity * 16
            + u64::try_from(after_frame.frames.len() - request.frames.len()).unwrap()
    );

    // A pre-existing paused registration avoids a registration STATE wake
    // granting another budget before the cancellation being measured.
    std::thread::spawn(move || drop(victim)).join().unwrap();
    let (after_cancel, cancel_generations) =
        parked_chain_snapshot(&run, &generations, frame_generations + 16, Some(&enabled));
    assert_eq!(cancel_generations, frame_generations + 16);
    eprintln!(
        concat!(
            "parked chain rearm: input -> {} (iters {}), request -> {} ",
            "(iters {}, frames {}), external cancel -> {} (iters {})"
        ),
        input_generations,
        after_input.iterations - parked.iterations,
        frame_generations,
        after_frame.iterations - after_input.iterations,
        after_frame.frames.len() - after_input.frames.len(),
        cancel_generations,
        after_cancel.iterations - after_frame.iterations,
    );
    assert!(after_cancel.parked);
    assert_eq!(run.link.lock().armed, None);
    assert!(!run.link.lock().running);
    run.harness.shutdown();
}

/// A devtools request is outside activity for a parked destructor chain. It
/// posts its Rebuild lane on the window's wake slot itself, not through the
/// binding, and an occluded window produces no frame that would reset the
/// chain, so the request resumes it where it is served.
#[cfg(feature = "devtools")]
#[test]
fn a_devtools_request_resumes_a_parked_destructor_chain_in_an_occluded_window() {
    let mut run = Manual::start(Box::new(empty));
    run.send(WindowEvent::Occluded { occluded: true });
    let binding = Arc::clone(run.harness.scheduler());
    let generations = Arc::new(AtomicU32::new(0));
    let enabled = Arc::new(AtomicBool::new(true));
    let capture = ReplicatingChain {
        binding: Arc::downgrade(&binding),
        generations: Arc::clone(&generations),
        enabled: Arc::clone(&enabled),
    };
    let head = binding.on_frame(Lane::Paint, Activity::Essential, None, move |_| {
        std::hint::black_box(&capture);
        ControlFlow::Break
    });
    head.pause();
    let before = run.settle();
    let starts = run.link.lock().starts;
    drop(head);
    let (_, initial) = parked_chain_snapshot(&run, &generations, 16, None);
    assert_eq!(initial, 16, "parked at the cap");

    let _tree = run.harness.devtools(kui::devtools::DevtoolsCommand::Tree);
    let (after, resumed) = parked_chain_snapshot(&run, &generations, initial + 16, Some(&enabled));
    assert_eq!(resumed, initial + 16, "the request grants one budget");
    assert_eq!(
        (after.frames.len(), run.link.lock().starts),
        (before.frames.len(), starts),
        "an occluded window produces no frame and starts no link"
    );
    run.harness.shutdown();
}

/// FW1': the loop's clock, handed to a test view after `Manual::start`
/// created it.
type ClockSlot = Arc<Mutex<Option<Arc<ManualClock>>>>;

fn clock_of(slot: &ClockSlot) -> Option<Arc<ManualClock>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

const CHUNK: Duration = Duration::from_millis(1);

/// A leaf whose layout runs `chunks` pieces of 1 ms of work on the loop's
/// clock while the step's budget has room, and defers the rest. It keeps
/// `defer`'s progress contract (decision 19): one piece before the first
/// budget check.
struct ChunkedLayout {
    id: ElementId,
    chunks: Arc<AtomicU32>,
    clock: ClockSlot,
}

struct ChunkedLayoutElement {
    id: ElementId,
    chunks: Arc<AtomicU32>,
    clock: ClockSlot,
    dirty: DirtyFlags,
}

impl View for ChunkedLayout {
    type Element = ChunkedLayoutElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ChunkedLayoutElement {
            id: self.id,
            chunks: Arc::clone(&self.chunks),
            clock: Arc::clone(&self.clock),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for ChunkedLayoutElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if let Some(clock) = clock_of(&self.clock) {
            while self.chunks.load(Ordering::SeqCst) > 0 {
                clock.advance(CHUNK);
                self.chunks.fetch_sub(1, Ordering::SeqCst);
                if !ctx.budget().has(CHUNK) {
                    break;
                }
            }
        }
        if self.chunks.load(Ordering::SeqCst) > 0 {
            ctx.defer(Lane::Layout);
        }
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// FW1' (ADR-047 rules 2 and 5): three 1 ms chunks against u(T) =
/// 1.91 ms at `PERIOD` (computed) run one per frame: the first runs, and
/// the check for a second fails. Each deferral re-arms demand, so the
/// window produces three frames in three slots with no other demand, and
/// then idles.
#[test]
fn a_layout_deferral_produces_one_frame_per_slot_until_done() {
    let chunks = Arc::new(AtomicU32::new(0));
    let slot: ClockSlot = Arc::default();
    let view = {
        let chunks = Arc::clone(&chunks);
        let slot = Arc::clone(&slot);
        move || {
            Box::new(ChunkedLayout {
                id: ElementId::new(),
                chunks,
                clock: slot,
            }) as Box<dyn AnyView>
        }
    };
    let mut run = Manual::start(Box::new(view));
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&run.clock));
    run.steps(40);
    let before = run.harness.probe();
    let base = before
        .frames
        .last()
        .map_or(0, |frame| frame.deferrals_total);
    chunks.store(3, Ordering::SeqCst);
    // A resize re-lays the tree, the chunked leaf with it.
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(401, 300, 1.0),
    });
    run.steps(80);
    let state = run.harness.probe();
    let frames = published(&state)[published(&before).len()..].to_vec();
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert_one_per_slot(&frames);
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame.deferrals_total - base)
            .collect::<Vec<_>>(),
        [1, 2, 2],
        "the first two frames defer once each"
    );
    assert_eq!(chunks.load(Ordering::SeqCst), 0);
    run.steps(40);
    assert_eq!(
        run.harness.probe().frames.len(),
        state.frames.len(),
        "then idle"
    );
    run.harness.shutdown();
}

/// A leaf whose layout, while armed, defers its layout without doing any
/// work: it breaks `defer`'s progress contract (decision 19).
struct DeferWithoutWork {
    armed: Arc<AtomicBool>,
}

struct DeferWithoutWorkElement {
    id: ElementId,
    armed: Arc<AtomicBool>,
    dirty: DirtyFlags,
}

impl View for DeferWithoutWork {
    type Element = DeferWithoutWorkElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        DeferWithoutWorkElement {
            id: ElementId::new(),
            armed: Arc::clone(&self.armed),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for DeferWithoutWorkElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.armed.load(Ordering::SeqCst) {
            ctx.defer(Lane::Layout);
        }
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// FW1' decision 19: a leaf that defers without working breaks the
/// progress contract, so the window produces a frame per slot, as the
/// contract warns. The step reports the target in the step its run of
/// re-arms reaches 120 (kui's `STALLED_DEFERRAL_RUN`), and only once.
/// Disarming the leaf ends the run, and the window idles.
#[test]
fn a_leaf_that_defers_without_working_is_reported_after_120_steps() {
    /// kui's private `STALLED_DEFERRAL_RUN` (frame_step.rs).
    const STALL_RUN: usize = 120;
    let armed = Arc::new(AtomicBool::new(false));
    let view = {
        let armed = Arc::clone(&armed);
        move || Box::new(DeferWithoutWork { armed }) as Box<dyn AnyView>
    };
    let mut run = Manual::start(Box::new(view));
    run.steps(40);
    let before = run.harness.probe();
    assert_eq!(
        before.frames.last().map(|frame| frame.stalled_deferrals),
        Some(0)
    );
    armed.store(true, Ordering::SeqCst);
    // A resize re-lays the tree, the leaf with it.
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(401, 300, 1.0),
    });
    // 140 slots at `PERIOD` (8 ms each): past the threshold.
    run.steps(140 * 8);
    let state = run.harness.probe();
    let frames = published(&state)[published(&before).len()..].to_vec();
    assert_one_per_slot(&frames);
    assert!(
        frames.len() > STALL_RUN,
        "a frame per slot: {}",
        frames.len()
    );
    let reported = frames
        .iter()
        .position(|frame| frame.stalled_deferrals == 1)
        .expect("the run was reported");
    assert_eq!(
        reported + 1,
        STALL_RUN,
        "reported in the 120th re-arming step"
    );
    assert!(
        frames.iter().all(|frame| frame.stalled_deferrals <= 1),
        "reported once per run"
    );
    armed.store(false, Ordering::SeqCst);
    run.steps(40);
    let settled = run.harness.probe();
    run.steps(40);
    assert_eq!(
        run.harness.probe().frames.len(),
        settled.frames.len(),
        "then idle"
    );
    run.harness.shutdown();
}

/// How long `StallOnce`'s layout takes when armed: past u(T) = 1.91 ms at
/// `PERIOD` (computed), so the step's budget is spent when accessibility is
/// built after publish.
const STALL: Duration = Duration::from_millis(3);

/// A leaf whose layout takes `STALL` of the loop's clock, once, when armed.
struct StallOnce {
    armed: Arc<AtomicBool>,
    clock: ClockSlot,
}

struct StallOnceElement {
    id: ElementId,
    armed: Arc<AtomicBool>,
    clock: ClockSlot,
    dirty: DirtyFlags,
}

impl View for StallOnce {
    type Element = StallOnceElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        StallOnceElement {
            id: ElementId::new(),
            armed: Arc::clone(&self.armed),
            clock: Arc::clone(&self.clock),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for StallOnceElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        if self.armed.swap(false, Ordering::SeqCst)
            && let Some(clock) = clock_of(&self.clock)
        {
            clock.advance(STALL);
        }
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// FW1' (design §1 step 12; ADR-047 rules 2 and 5): a frame whose layout
/// spent the step's budget publishes, then builds the focused and the
/// oldest pending accessibility subtrees and defers the rest. The deferral
/// wakes the window with `STATE`; its next step, in a later slot, is clean:
/// it builds the rest and publishes nothing. Then the window idles.
#[test]
fn an_accessibility_build_left_over_continues_in_one_clean_step() {
    let armed = Arc::new(AtomicBool::new(false));
    let slot: ClockSlot = Arc::default();
    let view = {
        let (armed, slot) = (Arc::clone(&armed), Arc::clone(&slot));
        // Each modal's content fills the window, so a resize leaves it at
        // the window's origin: a centred modal moves, and the overlay layer
        // eases a moved overlay to its new origin over 150 ms of frames.
        move || {
            Box::new(ZStack::new((
                StallOnce { armed, clock: slot },
                Empty.with_modal(true, || Button::text("Lower").fill_width().fill_height()),
                Empty.with_modal(true, || Button::text("Upper").fill_width().fill_height()),
            ))) as Box<dyn AnyView>
        }
    };
    let mut run = Manual::start(Box::new(view));
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&run.clock));
    run.steps(40);
    let before = run.harness.probe();
    let base = before
        .frames
        .last()
        .map_or(0, |frame| frame.deferrals_total);
    armed.store(true, Ordering::SeqCst);
    // A resize within the size class (Expanded) re-lays the tree and moves
    // bounds, so every subtree is pending.
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(401, 300, 1.0),
    });
    run.steps(80);
    let state = run.harness.probe();
    let frames = &state.frames[before.frames.len()..];
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame.published)
            .collect::<Vec<_>>(),
        [true, false],
        "one published frame, then one clean continuation: {frames:?}"
    );
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame.deferrals_total - base)
            .collect::<Vec<_>>(),
        [1, 1],
        "one accessibility deferral, and none from the continuation"
    );
    assert!(
        frames[1].slot > frames[0].slot,
        "the continuation takes a later slot"
    );
    assert!(!armed.load(Ordering::SeqCst), "the stall ran");
    run.steps(40);
    assert_eq!(
        run.harness.probe().frames.len(),
        state.frames.len(),
        "then idle"
    );
    run.harness.shutdown();
}

/// PPD-7: an empty view publishes its startup frame and nothing else. That
/// frame applies the window's geometry, which moves the size class (the
/// default metrics are for a zero size, Compact; 400 by 300 is Expanded);
/// the same step reconciles for it, so it asks for no second frame.
#[test]
fn an_empty_view_publishes_one_frame_at_start_and_then_idles() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let state = run.harness.probe();
    let frames = published(&state);
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0].kind, FrameKind::Initial);
    run.harness.shutdown();
}

/// PPD-7: a resize across a size class (Expanded at 400 to Regular at 399)
/// produces exactly one frame.
#[test]
fn a_resize_across_a_size_class_produces_one_frame() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let before = run.harness.probe();
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(399, 300, 1.0),
    });
    run.steps(40);
    let state = run.harness.probe();
    let frames = state.frames[before.frames.len()..].to_vec();
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert!(frames[0].published);
    run.harness.shutdown();
}

/// ADR-047 rule 2: render work a renderer deferred that fits a later frame
/// re-arms one frame through `WakeReason::DEFERRED`, in the next slot, and
/// then the window idles.
#[test]
fn a_fitting_render_deferral_rearms_one_frame() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let before = run.settle();
    let presented = run.presented_count();
    run.harness
        .defer_next_render(Rect::from_xywh(0.0, 0.0, 40.0, 40.0), false);
    let at = run.now();
    run.send(pointer(at, 1)); // the pointer leaves: a redraw, rendered at once
    run.harness.wait_until(SETTLE, |state| {
        state.deferred_wakes == before.deferred_wakes + 1 && state.parked
    });
    run.steps(16);
    let state = run.settle();
    let frames = published(&state)[published(&before).len()..].to_vec();
    assert_eq!(
        frames.len(),
        2,
        "the pointer frame and the re-armed one: {frames:?}"
    );
    assert_one_per_slot(&frames);
    assert_eq!(frames[1].slot, frames[0].slot + 1, "{frames:?}");
    assert_eq!(run.presented_count(), presented + 2);
    run.steps(40);
    assert_eq!(
        run.harness.probe().frames.len(),
        state.frames.len(),
        "then idle"
    );
    run.harness.shutdown();
}

/// Render work that can never fit r(T) is counted on the wake slot and
/// re-arms nothing, so the window does not produce a frame per slot that
/// defers it again.
#[test]
fn a_render_deferral_that_never_fits_is_counted_and_not_rearmed() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let before = run.settle();
    let presented = run.presented_count();
    let suppressed = run.wake.deferrals_suppressed();
    run.harness
        .defer_next_render(Rect::from_xywh(0.0, 0.0, 40.0, 40.0), true);
    let at = run.now();
    run.send(pointer(at, 1));
    // The render thread counts the suppression before it stores the
    // frame's presented feedback, which this waits for, and then gives the
    // loop the time to handle a wake if one were raised.
    run.wait_presented(presented + 1);
    assert_eq!(run.wake.deferrals_suppressed(), suppressed + 1);
    run.steps(40);
    let state = run.settle();
    assert_eq!(
        published(&state).len(),
        published(&before).len() + 1,
        "the pointer frame only: {:?}",
        state.frames
    );
    assert_eq!(state.deferred_wakes, before.deferred_wakes);
    run.harness.shutdown();
}

/// A run-time background change repaints exactly one frame, carrying the
/// colour and forced full damage, and then nothing more.
#[test]
fn a_background_change_repaints_one_full_damage_frame() {
    use kui::damage::FullDamageReason;
    use kui::style::Color;

    let mut run = Manual::start(Box::new(empty));
    run.steps(8);
    let before = run.wait_presented(1);
    run.send(WindowEvent::Background {
        color: Color::rgb(12, 34, 56),
    });
    run.steps(8);
    let frames = run.wait_presented(before.len() + 1);
    let repaint = frames.last().expect("the repaint");
    assert_eq!(repaint.background, Some(Color::rgb(12, 34, 56)));
    assert_eq!(
        repaint.force_full_damage,
        Some(FullDamageReason::Background)
    );
    run.steps(40);
    std::thread::sleep(NO_PRESENT_PAUSE);
    let after = run.harness.presented_until(Duration::ZERO, |_| true);
    assert_eq!(
        after.len(),
        frames.len(),
        "one repaint and no more: {after:?}"
    );
    run.harness.shutdown();
}

/// A background change that lands in one frame with a resize keeps its
/// colour and the full damage it rides: the resize does not drop them. The
/// window is occluded meanwhile, so both wait for the same frame.
#[test]
fn a_background_change_with_a_resize_keeps_its_colour() {
    use kui::style::Color;

    let mut run = Manual::start(Box::new(empty));
    run.steps(8);
    let before = run.wait_presented(1);
    run.send(WindowEvent::Occluded { occluded: true });
    run.steps(8);
    run.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(420, 300, 1.0),
    });
    run.send(WindowEvent::Background {
        color: Color::rgb(200, 100, 0),
    });
    run.steps(8);
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(8);
    let frames = run.wait_presented(before.len() + 1);
    let repaint = frames.last().expect("the repaint");
    assert_eq!(repaint.viewport, Size::new(420.0, 300.0));
    assert_eq!(repaint.background, Some(Color::rgb(200, 100, 0)));
    assert!(
        repaint.force_full_damage.is_some(),
        "the colour rides forced full damage: {repaint:?}"
    );
    run.harness.shutdown();
}

/// The frame a new window built before its task stopped waiting (the flat
/// retry ran out) is stale when the report finally comes: the report
/// presents exactly one frame, newer than the held one, with one drawable.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_late_visible_report_presents_one_frame_newer_than_the_held_one() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    let parks = run.harness.probe().parks;
    // Demand past the flat retry, so the task gives up waiting.
    let animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    run.steps(300);
    drop(animation);
    let held = run
        .harness
        .probe()
        .published_through
        .expect("frames were built while waiting");
    std::thread::sleep(NO_PRESENT_PAUSE);
    assert_eq!(run.harness.acquires(), 0, "nothing presented while waiting");
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(8);
    let frames = run.wait_presented(1);
    assert!(
        frames[0].frame_id > held,
        "the exposure frame, not the stale one: {frames:?}"
    );
    run.steps(40);
    std::thread::sleep(NO_PRESENT_PAUSE);
    assert_eq!(
        run.harness.presented_until(Duration::ZERO, |_| true).len(),
        1,
        "one present"
    );
    assert_eq!(run.harness.acquires(), 1, "one drawable");
    run.harness.shutdown();
}

/// A visible report the host took but the window's queue lost, after the
/// task stopped waiting: the window is not left blank. Past the backstop
/// the stale frame, the newest built, is presented.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_lost_visible_report_after_the_cutoff_still_presents() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    let parks = run.harness.probe().parks;
    let animation =
        run.harness
            .scheduler()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    run.parked_after(parks);
    run.steps(300);
    drop(animation);
    let held = run
        .harness
        .probe()
        .published_through
        .expect("frames were built while waiting");
    run.harness.lose_visible_report();
    let frames = run
        .harness
        .presented_until(Duration::from_secs(2), |frames| !frames.is_empty());
    assert_eq!(frames.len(), 1, "the window is not left blank: {frames:?}");
    assert_eq!(frames[0].frame_id, held, "the newest frame built");
    run.harness.shutdown();
}

/// A resize event that repeats the size and scale the held frame was built
/// at does not hold the first present back for a rebuild: the held frame
/// is presented on the report, while the UI thread is still busy.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_same_size_resize_before_the_visible_report_does_not_delay_the_first_present() {
    let gate = Arc::new(AtomicBool::new(false));
    let view = {
        let gate = Arc::clone(&gate);
        move || {
            Box::new(GatedLayout {
                id: ElementId::new(),
                gate,
            }) as Box<dyn AnyView>
        }
    };
    let mut run = Manual::start_before_visible(Box::new(view));
    run.steps(8);
    gate.store(true, Ordering::SeqCst);
    run.harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(400, 300, 1.0),
    });
    run.harness.send(WindowEvent::Occluded { occluded: false });
    let reported = Instant::now();
    let frames = run
        .harness
        .presented_until(Duration::from_secs(2), |frames| !frames.is_empty());
    let waited = reported.elapsed();
    gate.store(false, Ordering::SeqCst);
    assert_eq!(frames.len(), 1, "the held frame is presented: {frames:?}");
    assert_eq!(frames[0].viewport, Size::new(400.0, 300.0));
    assert!(
        waited < Duration::from_millis(200),
        "before the backstop, with no rebuild: {waited:?}"
    );
    run.harness.shutdown();
}

/// A first report that says occluded also makes the held frame stale: the
/// later visible report presents one newer frame.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_window_first_reported_occluded_presents_a_frame_newer_than_the_held_one() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    run.steps(8);
    let held = run
        .harness
        .probe()
        .published_through
        .expect("the first frame was built");
    run.send(WindowEvent::Occluded { occluded: true });
    run.steps(8);
    run.send(WindowEvent::Occluded { occluded: false });
    run.steps(8);
    let frames = run.wait_presented(1);
    assert!(frames[0].frame_id > held, "{frames:?}");
    run.steps(40);
    std::thread::sleep(NO_PRESENT_PAUSE);
    assert_eq!(run.harness.acquires(), 1, "one drawable");
    run.harness.shutdown();
}

/// A resize that reaches the host while the first frame is held, and the
/// report right after it: the report shows no frame at an old geometry.
/// The UI thread is held in a layout meanwhile, so both events reach it
/// before it can publish the new size, which is the race the host closes.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_resize_before_the_visible_report_shows_no_frame_at_the_old_size() {
    let gate = Arc::new(AtomicBool::new(false));
    let view = {
        let gate = Arc::clone(&gate);
        move || {
            Box::new(GatedLayout {
                id: ElementId::new(),
                gate,
            }) as Box<dyn AnyView>
        }
    };
    let mut run = Manual::start_before_visible(Box::new(view));
    run.steps(8);
    gate.store(true, Ordering::SeqCst);
    run.harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(410, 300, 1.0),
    });
    // Let the UI thread enter the gated layout of the 410 frame.
    std::thread::sleep(Duration::from_millis(20));
    run.harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(420, 300, 1.0),
    });
    run.harness.send(WindowEvent::Occluded { occluded: false });
    std::thread::sleep(Duration::from_millis(20));
    gate.store(false, Ordering::SeqCst);
    run.settle();
    run.steps(8);
    let frames = run.wait_presented(1);
    assert_eq!(
        frames[0].viewport,
        Size::new(420.0, 300.0),
        "the first present is at the newest size: {frames:?}"
    );
    run.harness.shutdown();
}

/// A leaf whose layout and paint wait while `gate` is set: a stalled UI
/// thread.
struct GatedLayout {
    id: ElementId,
    gate: Arc<AtomicBool>,
}

struct GatedLayoutElement {
    id: ElementId,
    gate: Arc<AtomicBool>,
    dirty: DirtyFlags,
}

impl View for GatedLayout {
    type Element = GatedLayoutElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        GatedLayoutElement {
            id: self.id,
            gate: Arc::clone(&self.gate),
            dirty: DirtyFlags::default(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for GatedLayoutElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        while self.gate.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        constraints.constrain(Size::new(40.0, 40.0))
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        while self.gate.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// The backstop: after a report the host held back for a resize, a UI
/// thread that publishes nothing still lets the window present, within
/// the flat retry.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_held_report_is_released_by_the_backstop_when_nothing_is_published() {
    let gate = Arc::new(AtomicBool::new(false));
    let view = {
        let gate = Arc::clone(&gate);
        move || {
            Box::new(GatedLayout {
                id: ElementId::new(),
                gate,
            }) as Box<dyn AnyView>
        }
    };
    let mut run = Manual::start_before_visible(Box::new(view));
    run.steps(8);
    gate.store(true, Ordering::SeqCst);
    // The harness's own send: the stalled loop cannot settle.
    run.harness.send(WindowEvent::Resized {
        geometry: WindowGeometry::from_logical_pixels(420, 300, 1.0),
    });
    run.harness.send(WindowEvent::Occluded { occluded: false });
    let reported = Instant::now();
    let frames = run
        .harness
        .presented_until(Duration::from_secs(2), |frames| !frames.is_empty());
    let waited = reported.elapsed();
    gate.store(false, Ordering::SeqCst);
    assert_eq!(frames.len(), 1, "the held frame is presented: {frames:?}");
    assert!(
        waited >= Duration::from_millis(200),
        "only after the backstop: {waited:?}"
    );
    run.harness.shutdown();
}

/// A window closed before it was ever reported visible requests no
/// drawable and asks its going task for no retry; its loop ends.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "only a macOS window waits for its visibility report"
)]
fn a_window_closed_before_its_report_requests_no_drawable() {
    let mut run = Manual::start_before_visible(Box::new(empty));
    run.steps(8);
    let acquires = run.harness.acquire_counter();
    let wake = Arc::clone(&run.wake);
    run.harness.shutdown();
    assert_eq!(acquires.load(Ordering::SeqCst), 0, "no drawable");
    assert!(
        !wake.pending().contains(WakeReason::RETRY),
        "no retry for a task going away"
    );
}
