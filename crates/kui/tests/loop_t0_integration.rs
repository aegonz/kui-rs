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
//!   than it (2 or more events in the previous slot) and content demand (a
//!   lane request, a state write through the `STATE` wake) produce at the
//!   L(k) deadline the loop arms on its link;
//! - while the pointer is active (an event in the previous two slots, or
//!   its next event may land before L(k)) an animation waits for L(k), so a
//!   pointer event at the tick renders at once in a frame that fires the
//!   animation; an idle pointer leaves the animation at its tick;
//! - an idle window disarms the deadline it armed, also one it re-armed
//!   while an earlier deadline came due, so after its last frame only the
//!   link's idle-stop ticks wake it;
//! - occlusion stops frames and the link, and exposure produces one frame;
//! - `FrameIntervalChanged` reaches the link and the next frame's period;
//! - a transient present skip re-produces (`RETRY`);
//! - a lane request signals only on its clear-to-pending edge, so a notify
//!   storm costs one demand wake per slot, none while occluded, and the
//!   registry's pending request is demand on the next wake of any kind;
//! - window focus reaches the frame step's activity;
//! - an overrunning loop (every step longer than its slot) still sees
//!   shutdown and a closed event channel.
//!
//! Run: `cargo test -p kui --features testing --test loop_t0_integration`.
//! With `KUI_T0_SEQUENCE_OUT=<path>` the scripted 1000 Hz scenario writes its
//! produce sequence there; the plan's neutrality check diffs it between
//! `metrics` on and off.
#![cfg(feature = "testing")]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use kui::app::testing::{LoopHarness, LoopHarnessConfig, ProbeState, ProducedFrame};
use kui::app::wake::WakeSlot;
use kui::component::{
    AnyView, Empty, EventTimestamp, InputEvent, InteractionModifiers, LayoutModifiers, RectView,
};
use kui::composites::{PulseOpacity, Spinner};
use kui::event::{WindowEvent, WindowGeometry};
use kui::input::{Modifiers, MouseButton};
use kui::layout::Size;
use kui::scheduler::FrameRegistration;
use kui::state::Observable;
use kui::view_host::ViewFactory;
use kui::{Reactive, ReactiveContext};
use kui_frame::link_thread::{LinkControl, LinkThread};
use kui_frame::{
    Activity, Clock, ControlFlow, DeadlineGrid, FrameKind, Lane, LinkSink, LinkTick,
    MIN_STAGE_COST_SAMPLES, ManualClock, SystemClock,
};

const PERIOD: Duration = Duration::from_millis(8);
const REFRESH: Duration = Duration::from_micros(8_333);
const SETTLE: Duration = Duration::from_secs(5);

fn size() -> Size {
    Size::new(400.0, 300.0)
}

fn empty() -> Box<dyn AnyView> {
    Box::new(Empty)
}

/// Even `n`: a pointer move. Odd `n`: the pointer leaves the window, which
/// always requests a redraw (hover teardown), so the stream carries
/// redraw-requesting pointer input at every other event.
fn pointer(at: Instant, n: u64) -> WindowEvent {
    let timestamp = EventTimestamp {
        instant: at,
        tick: n,
    };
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
    running: bool,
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
        self.lock().running = true;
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
        self.lock().armed = Some(at);
    }

    fn disarm_deadline(&self) {
        self.lock().armed = None;
    }

    fn set_period(&self, period: Duration) {
        self.lock().period = Some(period);
    }
}

/// A scripted scenario: manual time in 1 ms steps, grid ticks every
/// `PERIOD` while the loop runs its link, armed deadlines fired when due.
struct Manual {
    clock: Arc<ManualClock>,
    link: ScriptedLink,
    harness: LoopHarness,
    base: Instant,
    next_tick: u32,
    period: Duration,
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
        let base = Instant::now();
        let clock = Arc::new(ManualClock::new(base));
        let link = ScriptedLink::default();
        let harness = LoopHarness::start(
            LoopHarnessConfig {
                clock: clock.clone(),
                wake,
                link: Box::new(link.clone()),
                period,
                size: size(),
                park_delay,
            },
            view,
        );
        harness.settle(SETTLE);
        Self {
            clock,
            link,
            harness,
            base,
            next_tick: 1,
            period,
        }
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
            self.harness.settle(SETTLE);
        }
        let tick_at = self.base + self.period * self.next_tick;
        if tick_at <= now {
            self.next_tick += 1;
            if self.link.lock().running {
                self.harness.tick(LinkTick {
                    timestamp: tick_at,
                    target: tick_at + self.period,
                    period: self.period,
                });
                self.harness.settle(SETTLE);
            }
        }
    }

    fn steps(&mut self, ms: u32) {
        for _ in 0..ms {
            self.step_ms();
        }
    }

    /// Step onto the next tick exactly and deliver it, also from off the
    /// millisecond grid (after `fire_armed`). No deadline may be armed
    /// before it: the jump would skip it.
    fn step_to_next_tick(&mut self) {
        let tick_at = self.base + self.period * self.next_tick;
        let armed = self.link.lock().armed;
        assert!(armed.is_none_or(|at| at >= tick_at), "{armed:?}");
        self.clock.set(tick_at - Duration::from_millis(1));
        self.step_ms();
        assert_eq!(self.now(), tick_at);
    }

    fn send(&mut self, event: WindowEvent) {
        self.harness.send(event);
        self.harness.settle(SETTLE);
    }

    /// Wait for the loop to handle a wake the test raised outside `send`,
    /// `tick` and `fire_deadline`: its next wait after `parks` waits.
    fn parked_after(&self, parks: u64) -> ProbeState {
        self.harness
            .wait_until(SETTLE, |state| state.parks > parks && state.parked)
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
        self.harness.settle(SETTLE);
        at
    }

    /// Warm the stage-cost estimator with one published resize per slot,
    /// starting at slot 2 after mount work. The seed at PERIOD puts the
    /// latch at the tick; warm, it is 1.9 to 3.8 ms after it.
    /// Call immediately after `Manual::start`; returns at slot 9's tick.
    fn warm_stage_costs(&mut self) {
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
    // free, the pointer is quiet, and the view's mount work is done.
    run.warm_stage_costs();
    run.steps(8);
    assert!(run.link.lock().running);
    assert_eq!(run.link.lock().armed, None, "no demand before the raise");
    let before = run.harness.probe();
    let raised = run.now();
    raise();
    let state = run.parked_after(before.parks);
    assert_eq!(
        state.frames.len(),
        before.frames.len(),
        "content demand waits for L(k), not the slot start (V1-D09)"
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

    // An idle pointer: the animation takes each slot at its tick (slot 1's
    // frame also carries the window's startup demand). Nine slots publish
    // enough frames to warm the estimator: L(k) is 1.9 to 3.8 ms after the tick.
    run.steps(8 * 9); // slot 9's tick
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
    let presented = run.harness.presented_until(SETTLE, |_| true).len();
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
        timestamp: EventTimestamp {
            instant: press_at,
            tick: 1,
        },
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

/// A frame the link tick produces leaves behind the deadline the loop armed
/// as that tick's backup (the slot start plus the tick grace). Once nothing
/// is pending the loop disarms it: after the last frame only the link's
/// idle-stop ticks wake the window, never that stale deadline, and nothing
/// wakes it once the link stops.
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
    // Slot 1's exact seed consumes mount content. Slot 2 is free for the
    // exposure frame, and the link is still running.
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

#[test]
fn a_transient_present_skip_re_produces() {
    let mut run = Manual::start(Box::new(empty));
    run.steps(40);
    let presented = run.harness.presented_until(SETTLE, |_| true).len();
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

fn focus(gained: bool) -> WindowEvent {
    let timestamp = EventTimestamp {
        instant: Instant::now(),
        tick: 0,
    };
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

#[derive(Clone, Copy)]
enum Teardown {
    Shutdown,
    Close,
    Abort,
    Panic,
}

impl Teardown {
    fn finish(self, run: Manual) {
        match self {
            Self::Shutdown => run.harness.shutdown(),
            Self::Close => run.harness.close(),
            Self::Abort => run.harness.abort(),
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
fn aborted_window_task_drops_a_registration_that_owns_its_binding() {
    self_binding_capture_drops_on_teardown(Teardown::Abort);
}

#[test]
fn panicked_window_task_drops_a_registration_that_owns_its_binding() {
    self_binding_capture_drops_on_teardown(Teardown::Panic);
}

#[test]
fn aborted_window_task_drops_a_registration_created_during_unmount() {
    unmount_registration_drops_on_teardown(Teardown::Abort);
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
