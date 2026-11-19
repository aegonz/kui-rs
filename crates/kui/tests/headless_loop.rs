//! KUI v2 V2 HA1: the headless frame loop (`kui::app::testing::HeadlessLoop`)
//! and its capture publisher.
//!
//! - A capture step publishes what the render thread would get: frame id,
//!   viewport, scale, the render budget of the native period, riders.
//! - A static tree publishes nothing over 60 slots and stops its link, and a
//!   clean slot keeps the captured frame.
//! - A lane request is content demand: it produces inside its slot.
//! - A request on an idle loop (link stopped, nothing pending) wakes it
//!   through the wake slot, at once.
//! - An endless registration publishes one frame per slot and fires its
//!   lane in each (STATE-13's probe).
//! - The rebuild observer sees a frame's marks before its rebuild drains
//!   them.
//! - An occluded loop publishes nothing, and showing it again publishes
//!   one full-damage frame.
//! - A scripted link: a steady script produces the steady link's steps,
//!   and a late callback starts its frame when it arrives.
//! - An idle loop drains a cancellation backlog at one instant, one
//!   reclaim pass per 256 captures, with no frame; a wake bit no iteration
//!   takes is a spin.
//! - A loop whose clock starts before the FrameTimings epoch is refused.
//! - The late latch's join (L4): a frame waiting for its GPU time leaves
//!   the estimate where the last complete frames put it.
//! - Parity: one script through `LoopHarness` (the real window task) and
//!   through `HeadlessLoop` produces the same steps. Only the instant of a
//!   step placed at the latch may differ: the counting presenter reports a
//!   render cost, and a capture reports none.
//!
//! Run: `cargo test -p kui --features testing --test headless_loop`.
#![cfg(feature = "testing")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kui::app::testing::{
    HeadlessConfig, HeadlessLink, HeadlessLoop, LoopHarness, LoopHarnessConfig, ProducedFrame,
};
use kui::app::wake::{WakeReason, WakeSlot};
use kui::component::{AnyView, EventTimestamp, InputEvent, RectView};
use kui::damage::FullDamageReason;
use kui::event::WindowEvent;
use kui::graphics::GpuCostSample;
use kui::interaction::ElementId;
use kui::layout::Size;
use kui::scheduler::{FrameRegistration, SchedulerBinding};
use kui::style::Color;
use kui::view_host::ViewFactory;
use kui_frame::link_thread::LinkControl;
use kui_frame::{
    Activity, ActivityState, Clock, ControlFlow, Decision, FrameKind, LATCH_RESERVE, Lane,
    LinkScript, LinkTick, ManualClock, StageBudgets,
};

/// 120 Hz (map D3).
const PERIOD: Duration = Duration::from_nanos(8_333_333);

fn size() -> Size {
    Size::new(400.0, 300.0)
}

fn filled_rect() -> ViewFactory {
    Box::new(|| -> Box<dyn AnyView> { Box::new(RectView::filled(Color::WHITE)) })
}

/// The wall clock's reading, taken after the FrameTimings epoch is pinned:
/// a loop's clock must not start before it (`HeadlessLoop::new`).
fn clock_origin() -> Instant {
    let _ = kui_frame::timings::timing_epoch();
    Instant::now()
}

/// A headless loop on its own current-thread runtime. The loop is declared
/// first, so it drops before the runtime it spawns on.
struct Headless {
    frame_loop: HeadlessLoop,
    _runtime: tokio::runtime::Runtime,
}

impl Headless {
    fn start(view: ViewFactory, start: Instant) -> Self {
        Self::with_link(view, start, HeadlessLink::Steady(PERIOD))
    }

    fn with_link(view: ViewFactory, start: Instant, link: HeadlessLink) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let frame_loop = HeadlessLoop::new(
            HeadlessConfig {
                size: size(),
                link,
                start,
                runtime: runtime.handle().clone(),
                wake: WakeSlot::new(),
                environment: None,
                text_measurer: None,
            },
            view,
        );
        Self {
            frame_loop,
            _runtime: runtime,
        }
    }

    fn pump(&mut self) {
        self.frame_loop.pump(|_| {});
    }

    fn pump_n(&mut self, n: usize) {
        for _ in 0..n {
            self.pump();
        }
    }

    /// The first frame, and the follow-up content frame PPD-7 leaves (its
    /// fix is FW1''s), then two idle slots.
    fn settle_start(&mut self) {
        self.pump_n(4);
        self.frame_loop.clear_produced();
        let _ = self.frame_loop.take_fired();
    }

    fn published(&self) -> Vec<ProducedFrame> {
        self.frame_loop
            .produced()
            .iter()
            .copied()
            .filter(|frame| frame.published)
            .collect()
    }
}

#[test]
fn a_capture_step_publishes_what_the_render_thread_would() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.pump();
    let frame = h
        .frame_loop
        .frame()
        .expect("the first slot publishes the initial frame");
    assert_eq!(frame.frame_id, 1);
    assert_eq!(frame.viewport, size());
    assert!((frame.scale_factor - 1.0).abs() < f64::EPSILON);
    assert_eq!(
        frame.render_budget,
        StageBudgets::for_period(PERIOD, LATCH_RESERVE).render,
        "the render budget of the native period"
    );
    let geometry = frame
        .pending_geometry
        .expect("the initial frame carries the window's geometry");
    assert_eq!(geometry.damage_reason, FullDamageReason::InitialFrame);
    assert!(!frame.primitives.is_empty(), "a filled rect records");
    assert_eq!(frame.primitives.len(), frame.primitive_ids.len());
    assert_eq!(h.frame_loop.published(), 1);
    assert_eq!(h.published()[0].kind, FrameKind::Initial);
}

#[test]
fn a_static_tree_publishes_nothing_over_sixty_slots_and_stops_its_link() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    // The scheduler starts with the link wanted (`link_active: true`, and
    // `window_scheduler` observes `Geometry`), so the initial frame's
    // decision starts the link; the idle slots below must stop it.
    h.pump();
    assert!(
        h.frame_loop.link_running(),
        "the initial frame starts the link"
    );
    h.settle_start();
    let kept = h.frame_loop.frame().map(|frame| frame.frame_id);
    h.pump_n(60);
    assert!(
        h.published().is_empty(),
        "a static tree publishes nothing: {:?}",
        h.frame_loop.produced()
    );
    assert_eq!(
        h.frame_loop.frame().map(|frame| frame.frame_id),
        kept,
        "a clean slot keeps the captured frame"
    );
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
}

#[test]
fn a_lane_request_produces_one_content_frame_inside_its_slot() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    // Each pump ends on a vsync.
    let slot_start = h.frame_loop.now();
    h.frame_loop.binding().request_frame(Lane::Paint);
    h.pump();
    let published = h.published();
    assert_eq!(published.len(), 1, "{published:?}");
    let frame = published[0];
    assert_eq!(frame.kind, FrameKind::Content);
    assert!(
        frame.at >= slot_start && frame.at < slot_start + PERIOD,
        "content demand produces inside its slot: {frame:?}"
    );
}

#[test]
fn a_request_wakes_an_idle_loop_at_once() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    h.pump_n(4);
    // Idle: the link stopped and no deadline pending, so only the bit the
    // request sets on the wake slot can start an iteration.
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
    assert_eq!(h.frame_loop.last_decision(), Some(Decision::Idle));
    h.frame_loop.clear_produced();
    let requested_at = h.frame_loop.now();
    h.frame_loop.binding().request_frame(Lane::Paint);
    h.pump();
    let published = h.published();
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(
        published[0].at, requested_at,
        "a wake on an idle loop runs at the clock's reading"
    );
}

#[test]
fn an_endless_registration_publishes_one_frame_per_slot() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    let registration =
        h.frame_loop
            .binding()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    let mut slots = Vec::new();
    for _ in 0..12 {
        h.pump();
        assert!(
            h.frame_loop.take_fired().contains(Lane::Paint),
            "each slot fires the registration's lane"
        );
        slots.extend(h.published().iter().map(|frame| frame.slot));
        h.frame_loop.clear_produced();
    }
    assert_eq!(slots.len(), 12, "one frame per slot: {slots:?}");
    assert!(
        slots.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "consecutive slots: {slots:?}"
    );
    assert!(
        h.frame_loop.link_running(),
        "an endless registration runs the link"
    );
    drop(registration);
    h.pump_n(4);
    h.frame_loop.clear_produced();
    h.pump_n(10);
    assert!(h.published().is_empty(), "{:?}", h.frame_loop.produced());
    // `idle_slots_before_stop` is 2 (`window_scheduler`, which the loop
    // builds its scheduler with), so 14 quiet slots are well past it.
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
}

#[test]
fn the_rebuild_observer_sees_marks_before_the_rebuild_drains_them() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    let seen: Arc<Mutex<Vec<ElementId>>> = Arc::default();
    let sink = Arc::clone(&seen);
    h.frame_loop.set_rebuild_observer(move |registry| {
        sink.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(registry.snapshot());
    });
    let marked = ElementId::new();
    // A mark signals STATE on the wake slot: the loop reads it as Rebuild
    // demand, as the window task does.
    h.frame_loop.container().dirty_registry().mark_dirty(marked);
    h.pump();
    // The mark names no element in the tree, so the frame may publish or
    // come out clean; either way one step ran.
    assert_eq!(
        h.frame_loop.produced().len(),
        1,
        "{:?}",
        h.frame_loop.produced()
    );
    assert!(
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&marked),
        "the observer ran before the rebuild drained the mark"
    );
    assert!(
        !h.frame_loop.container().dirty_registry().is_dirty(marked),
        "the frame's rebuild drained it"
    );
}

/// An occluded window publishes nothing, and showing it again publishes one
/// frame that repaints it whole, as the window task's `Occluded` arm does:
/// the swap chain's back buffer is stale, though nothing in the tree
/// changed.
#[test]
fn an_unoccluded_window_publishes_one_full_damage_frame() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    let shown = h.frame_loop.activity();
    h.frame_loop.set_activity(ActivityState {
        occluded: true,
        ..shown
    });
    h.pump_n(4);
    assert!(
        h.published().is_empty(),
        "an occluded window publishes nothing: {:?}",
        h.frame_loop.produced()
    );
    h.frame_loop.clear_produced();
    h.frame_loop.set_activity(shown);
    h.pump();
    assert_eq!(
        h.published().len(),
        1,
        "showing the window publishes one frame: {:?}",
        h.frame_loop.produced()
    );
    let frame = h.frame_loop.frame().expect("the frame just published");
    assert_eq!(
        frame.force_full_damage,
        Some(FullDamageReason::InitialFrame),
        "it repaints the stale back buffer whole"
    );
    h.pump_n(4);
    assert_eq!(h.published().len(), 1, "{:?}", h.frame_loop.produced());
}

/// Every step a loop on `link` produces from its start: four slots to
/// settle, twelve with an endless registration, and eight after it is
/// dropped, which stop the link.
fn endless_run(origin: Instant, link: HeadlessLink) -> Vec<ProducedFrame> {
    let mut h = Headless::with_link(filled_rect(), origin, link);
    h.pump_n(4);
    let registration =
        h.frame_loop
            .binding()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    h.pump_n(12);
    drop(registration);
    h.pump_n(8);
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
    h.frame_loop.produced().to_vec()
}

/// A steady script delivers the steady link's ticks, so a loop on it
/// produces the same steps: the scripted link starts, delivers its ticks,
/// ends each pump on its grid and stops as the steady link does.
#[test]
fn a_steady_script_produces_the_steady_links_steps() {
    let origin = clock_origin();
    let steady = endless_run(origin, HeadlessLink::Steady(PERIOD));
    let scripted = endless_run(
        origin,
        HeadlessLink::Script(LinkScript::steady(origin, PERIOD, 64)),
    );
    assert!(
        steady
            .iter()
            .filter(|frame| frame.kind == FrameKind::Animation)
            .count()
            >= 11,
        "the registration animates: {steady:?}"
    );
    assert_eq!(scripted, steady);
}

/// A late scripted callback starts its slot's frame when it arrives: while
/// a punctual link ticks, a slot waits a quarter period for its tick, and
/// the loop iterates at the instant the script delivers it, not at the
/// vsync the tick reports.
#[test]
fn a_late_scripted_tick_starts_its_frame_when_it_arrives() {
    let origin = clock_origin();
    let late_by = Duration::from_millis(1);
    // Every second callback (vsyncs 1, 3, 5, ...) arrives 1 ms late.
    let script = LinkScript {
        late_every: 2,
        late_by,
        ..LinkScript::steady(origin, PERIOD, 64)
    };
    let animated: Vec<Duration> = endless_run(origin, HeadlessLink::Script(script))
        .iter()
        .filter(|frame| frame.kind == FrameKind::Animation)
        .map(|frame| {
            let phase = (frame.at - origin).as_nanos() % PERIOD.as_nanos();
            Duration::from_nanos(u64::try_from(phase).expect("under one period"))
        })
        .collect();
    assert_eq!(animated.len(), 12, "one frame per slot: {animated:?}");
    // At the V(4) tick the scheduler's idle count deactivates the link, and
    // the registration re-activates it in the same iteration
    // (`activate_link`), so the loop does not stop it, but until its next
    // tick arrives the scheduler does not count it as ticking: slot 5 starts
    // at the jitter tolerance (250 µs), before its late tick (kui-frame's
    // `entry_delay`). From slot 6 on it does, and each frame starts with
    // its tick: at V(k), or 1 ms late in every odd slot.
    assert_eq!(
        animated[2..],
        [Duration::ZERO, late_by].repeat(5),
        "{animated:?}"
    );
}

/// A pump covers one slot after a scripted period change too: it ends on
/// the script's vsyncs, `PERIOD` apart up to the change and twice that
/// after it.
#[test]
fn a_pump_ends_on_the_vsyncs_after_a_scripted_period_change() {
    let origin = clock_origin();
    let script = LinkScript::steady(origin, PERIOD, 64).with_period_change(8, PERIOD * 2);
    let mut h = Headless::with_link(filled_rect(), origin, HeadlessLink::Script(script));
    let ends: Vec<Duration> = (0..12)
        .map(|_| {
            h.pump();
            h.frame_loop.now() - origin
        })
        .collect();
    let vsyncs: Vec<Duration> = (1..=12_u32)
        .map(|k| PERIOD * k.min(8) + PERIOD * 2 * k.saturating_sub(8))
        .collect();
    assert_eq!(ends, vsyncs);
}

/// Counts the captures a registry destroys.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// An idle window drains a cancellation backlog in passes of 256
/// captures, each pass waking the next through `RECLAIM`, at one instant
/// and without a frame, as the window task does. 66 passes is more than
/// the loop's cap on the other iterations it runs at one instant.
#[test]
fn a_cancellation_backlog_drains_at_one_instant_without_a_frame() {
    const CANCELLED: usize = 256 * 66;
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    h.pump_n(4);
    assert!(!h.frame_loop.link_running(), "idle slots stop the link");
    h.frame_loop.clear_produced();
    let dropped = Arc::new(AtomicUsize::new(0));
    let registrations: Vec<FrameRegistration> = (0..CANCELLED)
        .map(|_| {
            let counted = Counted(Arc::clone(&dropped));
            h.frame_loop
                .binding()
                .on_frame(Lane::Paint, Activity::Essential, None, move |_| {
                    let _ = &counted;
                    ControlFlow::Continue
                })
        })
        .collect();
    drop(registrations);
    let mut advances = 0_u32;
    h.frame_loop.pump(|_| advances += 1);
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        CANCELLED,
        "every cancelled capture is destroyed"
    );
    assert!(
        h.frame_loop.produced().is_empty(),
        "reclaim produces no frame: {:?}",
        h.frame_loop.produced()
    );
    assert!(!h.frame_loop.link_running(), "nor starts the link");
    assert_eq!(h.frame_loop.last_decision(), Some(Decision::Idle));
    assert_eq!(
        advances, 1,
        "every pass ran before the clock's one move, to the vsync"
    );
}

/// A wake bit no iteration takes keeps the loop due at one instant, and
/// the loop calls it a spin. `EVENT` is one: only the window task's
/// channel take clears it, and a headless loop has no channel.
/// L4: the late latch's estimator takes a frame's sample only once its
/// three costs are in. A headless frame joins at its publish while no GPU
/// time is measured (its term is the 0.5 ms constant). Once the wake
/// slot's sample is fresh, each frame waits for its own frame-tagged GPU
/// time, and while it waits the estimate stays where the last complete
/// frames left it. The newest frame's time then completes that frame and
/// drops the older ones still waiting, whose times will never come.
#[test]
fn an_incomplete_record_uses_the_last_complete_one() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    let _registration =
        h.frame_loop
            .binding()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    h.pump_n(8);
    let render = h.frame_loop.scheduler().budgets().render;
    let unmeasured = Duration::from_micros(500);
    // The loop's clock stands still inside a step, so u is 0.
    let warm = render + unmeasured;
    assert_eq!(h.frame_loop.scheduler().serial_estimate(), warm);
    let complete = h.frame_loop.last_joined().expect("warm frames joined");
    assert_eq!(complete.gpu, unmeasured);

    h.frame_loop
        .wake()
        .note_gpu_cost(GpuCostSample::Fresh(Duration::from_millis(3)));
    h.pump_n(3);
    let waiting = h.frame_loop.frame().expect("a frame").frame_id;
    assert_eq!(waiting, complete.frame_id + 3);
    assert_eq!(h.frame_loop.cost_join().pending(), 3);
    assert_eq!(
        h.frame_loop.last_joined(),
        Some(complete),
        "no frame waiting for its GPU time feeds the estimator"
    );
    assert_eq!(
        h.frame_loop.scheduler().serial_estimate(),
        warm,
        "the estimate keeps the last complete frames' samples"
    );

    // The newest waiting frame's GPU time, a stall: its term is capped at
    // the period.
    h.frame_loop
        .wake()
        .note_gpu_frame_cost(waiting, Duration::from_millis(30));
    h.pump();
    let joined = h.frame_loop.last_joined().expect("the frame completed");
    assert_eq!(
        (joined.frame_id, joined.ui, joined.render, joined.gpu),
        (waiting, Duration::ZERO, render, PERIOD)
    );
    assert_eq!(
        h.frame_loop.cost_join().abandoned(),
        2,
        "the two older frames' GPU times will never come"
    );
    assert_eq!(
        h.frame_loop.scheduler().serial_estimate(),
        render + PERIOD,
        "the p95 of a dozen samples is their largest"
    );
}

#[test]
#[should_panic(expected = "a wake bit is set on every iteration")]
fn a_wake_bit_no_iteration_takes_is_a_spin() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    h.frame_loop.wake().signal(WakeReason::EVENT);
    h.pump();
}

/// A 30 ms stall while the link keeps delivering: the four ticks that land
/// in it reach the wake slot, the newest overwrites the other three, and
/// the stalled loop takes it busy. The summary counts three coalesced
/// ticks and no undelivered refresh, and one busy sample from the oldest
/// of them, 30 ms; the parked summaries get nothing.
#[cfg(feature = "metrics")]
#[test]
fn a_stall_coalesces_its_ticks_into_one_busy_sample() {
    let mut h = Headless::start(filled_rect(), clock_origin());
    h.settle_start();
    let _registration =
        h.frame_loop
            .binding()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    // Each pump ends on a vsync whose tick is not yet delivered.
    h.pump_n(4);
    let before = h.frame_loop.link_lateness();
    assert!(before.tick().samples() > 0, "the running link's ticks");
    h.frame_loop.advance(Duration::from_millis(30));
    let stalled = h.frame_loop.now();
    h.frame_loop.run_until(stalled, |_| {});
    let stall = h.frame_loop.link_lateness().since(&before);
    assert_eq!(stall.coalesced(), 3, "{stall:?}");
    assert_eq!(stall.undelivered(), 0, "{stall:?}");
    assert_eq!(stall.busy().samples(), 1, "{stall:?}");
    assert_eq!(stall.busy().max(), Some(Duration::from_millis(30)));
    assert_eq!(stall.tick().samples(), 0, "{stall:?}");
    assert_eq!(stall.timed().samples(), 0, "{stall:?}");
}

/// A link that never delivers a refresh's tick: the loop counts one
/// undelivered refresh, and nothing coalesced.
#[cfg(feature = "metrics")]
#[test]
fn a_dropped_refresh_counts_one_undelivered() {
    let origin = clock_origin();
    // Vsync 11 delivers no callback; the run ends before vsync 23.
    let script = LinkScript {
        skip_every: 12,
        ..LinkScript::steady(origin, PERIOD, 64)
    };
    let mut h = Headless::with_link(filled_rect(), origin, HeadlessLink::Script(script));
    h.pump_n(4);
    let _registration =
        h.frame_loop
            .binding()
            .on_frame(Lane::Paint, Activity::Essential, None, |_| {
                ControlFlow::Continue
            });
    h.pump_n(14);
    let lateness = h.frame_loop.link_lateness();
    assert_eq!(lateness.undelivered(), 1, "{lateness:?}");
    assert_eq!(lateness.coalesced(), 0, "{lateness:?}");
    assert_eq!(lateness.busy().samples(), 0, "{lateness:?}");
    assert!(lateness.tick().samples() >= 12, "{lateness:?}");
}

/// Every FrameTimings stamp and input receipt is measured from the
/// process-wide timing epoch, and `InputSpan::note` (`metrics`) rejects a
/// receipt before it: a loop whose clock starts earlier is refused when it
/// is built, not at its first input that asks for a frame.
#[test]
#[should_panic(expected = "precedes the FrameTimings epoch")]
fn a_loop_clock_that_starts_before_the_timing_epoch_is_refused() {
    let before = kui_frame::timings::timing_epoch()
        .checked_sub(Duration::from_millis(1))
        .expect("the epoch is pinned well after boot");
    let _ = Headless::start(filled_rect(), before);
}

/// How long the windowed driver waits for the window task (wall clock).
const SETTLE: Duration = Duration::from_secs(5);

/// One script action, at an instant off the link grid.
#[derive(Clone, Copy, Debug)]
enum Action {
    /// The pointer leaves the window: hover teardown requests a frame.
    PointerLeft,
    /// `SchedulerBinding::request_frame(Lane::Paint)`: content demand.
    RequestPaint,
    /// An endless Paint registration starts.
    StartEndless,
    /// It is dropped.
    StopEndless,
    /// Nothing: the run ends here.
    End,
}

/// The script: `(offset from the start, action)`.
fn script() -> [(Duration, Action); 5] {
    let at = |slots: u32, ms: u64| PERIOD * slots + Duration::from_millis(ms);
    [
        (at(4, 2), Action::PointerLeft),
        (at(8, 1), Action::RequestPaint),
        (at(12, 3), Action::StartEndless),
        (at(20, 3), Action::StopEndless),
        (at(26, 1), Action::End),
    ]
}

/// What the two loops are compared on: every step's slot, kind and
/// outcome, and the instant of the steps whose instant does not depend on
/// the latch estimate.
fn comparable(frames: &[ProducedFrame]) -> Vec<(u64, FrameKind, bool, Option<Instant>)> {
    frames
        .iter()
        .map(|frame| {
            let at = matches!(
                frame.kind,
                FrameKind::Initial | FrameKind::Input | FrameKind::Animation
            )
            .then_some(frame.at);
            (frame.slot, frame.kind, frame.published, at)
        })
        .collect()
}

/// The first instant of `origin + k * PERIOD` (k ≥ 0) after `at`, as
/// `HeadlessLink::Steady` places its ticks.
fn grid_after(origin: Instant, at: Instant) -> Instant {
    let period = PERIOD.as_nanos();
    let k = at.duration_since(origin).as_nanos() / period + 1;
    origin + Duration::from_nanos(u64::try_from(k * period).expect("a short run"))
}

#[derive(Default)]
struct RecordingState {
    /// The next tick while the loop runs its link.
    next_tick: Option<Instant>,
    armed: Option<Instant>,
}

/// The windowed loop's link: it records what the window task drives, and
/// the driver delivers ticks on the grid `origin + k * PERIOD` and armed
/// deadlines at their instants.
#[derive(Clone)]
struct RecordingLink {
    state: Arc<Mutex<RecordingState>>,
    clock: Arc<ManualClock>,
    origin: Instant,
}

impl RecordingLink {
    fn lock(&self) -> MutexGuard<'_, RecordingState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LinkControl for RecordingLink {
    fn start(&self) {
        let now = self.clock.now();
        let mut state = self.lock();
        if state.next_tick.is_none() {
            state.next_tick = Some(grid_after(self.origin, now));
        }
    }

    fn stop(&self) {
        self.lock().next_tick = None;
    }

    fn arm_deadline(&self, at: Instant) {
        self.lock().armed = Some(at);
    }

    fn disarm_deadline(&self) {
        self.lock().armed = None;
    }

    fn set_period(&self, _period: Duration) {}
}

/// The two loops behind one script.
trait ScriptedLoop {
    /// Run to `at` (not iterating at `at`), then leave the clock there.
    fn run_to(&mut self, at: Instant);
    /// Apply `action` at the clock's reading and let the loop take it.
    fn act(&mut self, action: Action, tick: u64);
    fn produced(&self) -> Vec<ProducedFrame>;
}

struct Windowed {
    clock: Arc<ManualClock>,
    wake: Arc<WakeSlot>,
    link: RecordingLink,
    harness: LoopHarness,
    endless: Option<FrameRegistration>,
}

impl Windowed {
    fn start(view: ViewFactory, origin: Instant) -> Self {
        let clock = Arc::new(ManualClock::new(origin));
        let wake = WakeSlot::new();
        let link = RecordingLink {
            state: Arc::default(),
            clock: Arc::clone(&clock),
            origin,
        };
        let harness = LoopHarness::start(
            LoopHarnessConfig {
                clock: clock.clone(),
                wake: Arc::clone(&wake),
                link: Box::new(link.clone()),
                period: PERIOD,
                size: size(),
                park_delay: Duration::ZERO,
            },
            view,
        );
        let run = Self {
            clock,
            wake,
            link,
            harness,
            endless: None,
        };
        run.settle();
        run
    }

    /// Wait until the loop has handled everything sent and parked with no
    /// wake bit pending.
    fn settle(&self) {
        self.harness.settle(SETTLE);
        self.harness.wait_until(SETTLE, |state| {
            state.parked && self.wake.pending().is_empty()
        });
    }

    fn binding(&self) -> Arc<SchedulerBinding> {
        Arc::clone(self.harness.scheduler())
    }
}

impl ScriptedLoop for Windowed {
    fn run_to(&mut self, until: Instant) {
        loop {
            let (tick, armed) = {
                let state = self.link.lock();
                (state.next_tick, state.armed)
            };
            let next = match (tick, armed) {
                (Some(tick), Some(armed)) => Some(tick.min(armed)),
                (tick, armed) => tick.or(armed),
            };
            let Some(at) = next.filter(|at| *at < until) else {
                break;
            };
            if at > self.clock.now() {
                self.clock.set(at);
            }
            if armed == Some(at) {
                self.link.lock().armed = None;
                self.harness.fire_deadline(at);
            }
            if tick == Some(at) {
                self.link.lock().next_tick = Some(at + PERIOD);
                self.harness.tick(LinkTick {
                    timestamp: at,
                    target: at + PERIOD,
                    period: PERIOD,
                    native_period: PERIOD,
                });
            }
            self.settle();
        }
        if until > self.clock.now() {
            self.clock.set(until);
        }
    }

    fn act(&mut self, action: Action, tick: u64) {
        match action {
            Action::PointerLeft => {
                let now = self.clock.now();
                let timestamp = EventTimestamp {
                    instant: now,
                    received: now,
                    tick,
                };
                self.harness
                    .send(WindowEvent::Input(InputEvent::MouseLeft { timestamp }));
            }
            Action::RequestPaint => self.binding().request_frame(Lane::Paint),
            Action::StartEndless => {
                self.endless = Some(self.binding().on_frame(
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    |_| ControlFlow::Continue,
                ));
            }
            Action::StopEndless => self.endless = None,
            Action::End => {}
        }
        self.settle();
    }

    fn produced(&self) -> Vec<ProducedFrame> {
        self.harness.probe().frames
    }
}

/// The headless loop under the same script.
struct HeadlessRun {
    run: Headless,
    endless: Option<FrameRegistration>,
}

impl ScriptedLoop for HeadlessRun {
    fn run_to(&mut self, until: Instant) {
        self.run.frame_loop.run_until(until, |_| {});
    }

    fn act(&mut self, action: Action, tick: u64) {
        let frame_loop = &mut self.run.frame_loop;
        match action {
            Action::PointerLeft => {
                let now = frame_loop.now();
                let timestamp = EventTimestamp {
                    instant: now,
                    received: now,
                    tick,
                };
                frame_loop.input(InputEvent::MouseLeft { timestamp });
            }
            Action::RequestPaint => frame_loop.binding().request_frame(Lane::Paint),
            Action::StartEndless => {
                self.endless = Some(frame_loop.binding().on_frame(
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    |_| ControlFlow::Continue,
                ));
            }
            Action::StopEndless => self.endless = None,
            Action::End => {}
        }
    }

    fn produced(&self) -> Vec<ProducedFrame> {
        self.run.frame_loop.produced().to_vec()
    }
}

fn play(target: &mut impl ScriptedLoop, origin: Instant) -> Vec<ProducedFrame> {
    for (tick, (offset, action)) in (1_u64..).zip(script()) {
        target.run_to(origin + offset);
        target.act(action, tick);
    }
    target.produced()
}

#[test]
fn the_headless_loop_produces_the_window_tasks_frames() {
    let origin = clock_origin();
    let windowed = play(&mut Windowed::start(filled_rect(), origin), origin);
    let headless = play(
        &mut HeadlessRun {
            run: Headless::start(filled_rect(), origin),
            endless: None,
        },
        origin,
    );
    assert!(
        windowed
            .iter()
            .any(|frame| frame.kind == FrameKind::Animation),
        "the script exercises the endless registration: {windowed:?}"
    );
    assert_eq!(
        comparable(&headless),
        comparable(&windowed),
        "the headless loop mirrors the window task.\nheadless: {headless:#?}\nwindowed: {windowed:#?}"
    );
}
