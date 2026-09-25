//! KUI v2 V1 T0 integration: the window task's frame loop under an injected
//! clock and a scripted link (loop-input plan). These are the agent-runnable
//! halves of the H08 gates:
//! - at most one published frame per slot at 1000 Hz synthetic pointer input;
//! - a wake with a free slot renders at once (within 1 ms);
//! - Resized frames are link-driven and uncapped (MR-15 step 1);
//! - 0 parked iterations with pending demand under an injected 1 ms delay.
//!
//! Run: `cargo test -p kui --features testing --test loop_t0_integration`.
//! With `KUI_T0_SEQUENCE_OUT=<path>` the scripted 1000 Hz scenario writes its
//! produce sequence there; the plan's neutrality check diffs it between
//! `metrics` on and off.
#![cfg(feature = "testing")]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kui::app::testing::{LoopHarness, LoopHarnessConfig, ProbeState, ProducedFrame};
use kui::app::wake::WakeSlot;
use kui::component::{AnyView, Empty, EventTimestamp, InputEvent};
use kui::composites::Spinner;
use kui::event::{WindowEvent, WindowGeometry};
use kui::layout::Size;
use kui_frame::link_thread::{LinkControl, LinkThread};
use kui_frame::{Clock, DeadlineGrid, LinkSink, LinkTick, ManualClock, SystemClock};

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
        self.lock().armed = Some(at);
    }

    fn set_period(&self, _period: Duration) {}
}

/// A scripted scenario: manual time in 1 ms steps, grid ticks every
/// `PERIOD` while the loop runs its link, armed deadlines fired when due.
struct Manual {
    clock: Arc<ManualClock>,
    link: ScriptedLink,
    harness: LoopHarness,
    base: Instant,
    next_tick: u32,
}

impl Manual {
    fn start(view: fn() -> Box<dyn AnyView>) -> Self {
        let base = Instant::now();
        let clock = Arc::new(ManualClock::new(base));
        let link = ScriptedLink::default();
        let harness = LoopHarness::start(
            LoopHarnessConfig {
                clock: clock.clone(),
                wake: WakeSlot::new(),
                link: Box::new(link.clone()),
                period: PERIOD,
                size: size(),
                park_delay: Duration::ZERO,
            },
            Box::new(view),
        );
        harness.settle(SETTLE);
        Self {
            clock,
            link,
            harness,
            base,
            next_tick: 1,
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
        let tick_at = self.base + PERIOD * self.next_tick;
        if tick_at <= now {
            self.next_tick += 1;
            if self.link.lock().running {
                self.harness.tick(LinkTick {
                    timestamp: tick_at,
                    target: tick_at + PERIOD,
                    period: PERIOD,
                });
                self.harness.settle(SETTLE);
            }
        }
    }

    fn send(&mut self, event: WindowEvent) {
        self.harness.send(event);
        self.harness.settle(SETTLE);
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
    let mut run = Manual::start(empty);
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
    let mut run = Manual::start(empty);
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
    let mut run = Manual::start(empty);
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
