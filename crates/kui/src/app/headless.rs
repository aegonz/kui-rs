//! A window's frame loop on a manual clock (KUI v2 V2 HA1; `testing`).
//!
//! [`HeadlessLoop`] runs a window's production [`FrameStep`] under the
//! scheduler a window runs (`window_scheduler`), with no thread, no GPU
//! and no wait. Frames publish into the step's
//! [`CaptureSink`](super::frame_step::CaptureSink), and the caller moves
//! the loop's [`ManualClock`]. Each iteration feeds the scheduler what
//! `WindowTask::run` feeds it, in the same order: link ticks, wake bits
//! (lane requests, state marks), the registrations' next wake, then
//! `FrameScheduler::step`. A `Produce` runs [`FrameStep::run`] and reports
//! the completion the window task reports. Input, geometry and activity
//! (occlusion included) take the window task's event paths.
//!
//! The late latch's stage costs go through the window task's per-frame join
//! ([`StageCostJoin`]): a published frame enters it with its u, and the
//! estimator takes its u + r + g only once the frame's r and g are in. A
//! headless window has no render thread to report r, so the loop stands in
//! for it at the publish: r is the render budget, the scheduler's rule for a
//! stage that cannot be measured, and the GPU term is the one the wake
//! slot's GPU sample names (`gpu_term`; unmeasured unless a test notes one).
//! A frame whose GPU term waits for a measured time waits for the
//! frame-tagged time a test notes on the wake slot, taken each iteration as
//! the window task takes it.
//!
//! Not mirrored: the event channel (the caller hands each event over),
//! devtools, a render thread (no presented feedback, and no render cost),
//! present retries, link-slot accounting and the occlusion record on the
//! window's timings (`metrics`), and deadlines armed on a link thread (the
//! loop wakes itself at a `WaitUntil` instant).
//!
//! `the_headless_loop_produces_the_window_tasks_frames`
//! (`crates/kui/tests/headless_loop.rs`) runs one script through this loop
//! and through `LoopHarness`, which runs the real window task, and compares
//! the frames they produce.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::vsync::sanitize_period;
use kui_frame::{
    ActivityState, Clock, ControlFlow, Decision, FrameDemand, FrameScheduler, JoinedCosts, Lane,
    LinkScript, LinkSink, LinkTick, ManualClock, Produce, RenderCost, SchedulerEvent, ScriptedLink,
    StageCostJoin, TickArrival, VsyncSource,
};

use crate::component::{
    EventOutcome, EventTimestamp, InputEvent, PointerGestureEvent, PointerSignalEvent,
};
use crate::damage::FullDamageReason;
use crate::environment::Environment;
use crate::event::{WheelSequenceEvent, WindowGeometry};
use crate::layout::Size;
use crate::reactive::DirtyRegistry;
use crate::render::FrameSnapshot;
use crate::scheduler::SchedulerBinding;
use crate::text::TextMeasurer;
use crate::view_host::{ViewContainer, ViewFactory};

use super::frame_step::{CaptureSink, FrameStep, StepOutcome};
use super::testing::ProducedFrame;
use super::wake::{WakeReason, WakeSlot};
use super::window_task::{
    RegistryShutdownGuard, gpu_term, install_window_environment, needs_frame, window_scheduler,
};

/// How many iterations may run at one instant before the loop calls it a
/// spin. A window task iterates at most a few times per wake (a frame,
/// then the wait its slot leaves); an estimate with a wide margin. Reclaim
/// passes are counted apart ([`MAX_RECLAIM_PASSES_PER_INSTANT`]).
const MAX_ITERATIONS_PER_INSTANT: u32 = 64;

/// How many reclaim passes may run at one instant before the loop calls
/// it a spin. A pass destroys at most 256 cancelled captures and signals
/// `RECLAIM` again while any are left, so an idle window drains a backlog
/// in one pass per 256, with no frame and no clock movement; a creating
/// chain parks after 16 passes. 16,384 passes cover 4.2 million captures,
/// past the 776,036 the K3 reclaim audit saw retained under free-running
/// producers.
const MAX_RECLAIM_PASSES_PER_INSTANT: u32 = 16_384;

/// The link a [`HeadlessLoop`] runs.
#[derive(Clone, Copy, Debug)]
pub enum HeadlessLink {
    /// A punctual link ticking every `period` on the grid that starts at
    /// the loop's start, with no jitter and no end. Its ticks are made as
    /// the clock passes them: nothing is allocated however long a test runs.
    Steady(Duration),
    /// kui-frame's scripted link: jitter, late callbacks, skips and period
    /// changes. Its ticks are built up front (`ScriptedLink::new`), so a
    /// script covers a bounded span. A pump ends on the script's nominal
    /// vsyncs, which follow its period change.
    Script(LinkScript),
}

impl HeadlessLink {
    /// 120 Hz steady (map D3).
    pub const DEFAULT: Self = Self::Steady(Duration::from_nanos(8_333_333));

    /// The link's starting period, which the window's scheduler and
    /// FrameTimings start on. A script's period change reaches the
    /// scheduler through its ticks.
    #[must_use]
    pub const fn period(&self) -> Duration {
        match self {
            Self::Steady(period) => *period,
            Self::Script(script) => script.period,
        }
    }
}

/// How to build a [`HeadlessLoop`].
pub struct HeadlessConfig {
    /// The window's logical size; the first frame applies it.
    pub size: Size,
    /// The window's link.
    pub link: HeadlessLink,
    /// The clock's start, and the origin of a steady link's grid. It must
    /// not precede `kui_frame::timings::timing_epoch()`: FrameTimings stamps
    /// and input receipts are measured from that process-wide epoch, and
    /// with `metrics` a receipt before it fails `InputSpan::note`'s debug
    /// assertion. The epoch is pinned on its first read, so a caller reads
    /// it before it reads the instant it starts from.
    pub start: Instant,
    /// The runtime the container spawns on. The loop enters it around
    /// every iteration and every event, as the window's UI thread does.
    pub runtime: tokio::runtime::Handle,
    /// The window's wake slot.
    pub wake: Arc<WakeSlot>,
    /// The environment the container starts from (`None`: the default).
    pub environment: Option<Environment>,
    /// The measurer the window installs (`None`: text uses the estimate).
    pub text_measurer: Option<TextMeasurer>,
}

/// The link's state inside the loop.
enum Link {
    /// `next` is the next tick while the link runs.
    Steady {
        period: Duration,
        origin: Instant,
        next: Option<Instant>,
    },
    /// The script and its nominal vsyncs (for the end of a pump): `period`
    /// apart from `first_vsync`, and from the vsync a period change starts
    /// at, that change's period apart.
    Script {
        link: ScriptedLink,
        first_vsync: Instant,
        period: Duration,
        change: Option<(Instant, Duration)>,
    },
}

impl Link {
    fn running(&self) -> bool {
        match self {
            Self::Steady { next, .. } => next.is_some(),
            Self::Script { link, .. } => link.is_running(),
        }
    }

    /// Start at `now`. A steady link's first tick is the grid's next one
    /// after `now` (`LinkControl::start`'s contract). A script resumes at
    /// its first tick whose timestamp is not before `now`
    /// (`ScriptedLink::start`), so a scripted vsync at `now` still ticks.
    fn start(&mut self, now: Instant) {
        match self {
            Self::Steady {
                period,
                origin,
                next,
            } => *next = Some(grid_after(*origin, *period, now)),
            Self::Script { link, .. } => link.start(),
        }
    }

    fn stop(&mut self) {
        match self {
            Self::Steady { next, .. } => *next = None,
            Self::Script { link, .. } => link.stop(),
        }
    }

    /// When the next tick arrives, while the link runs.
    fn next_delivery(&self) -> Option<Instant> {
        match self {
            Self::Steady { next, .. } => *next,
            Self::Script { link, .. } => link.next_delivery(),
        }
    }

    /// Deliver every tick due by `now` to the window's wake slot, which
    /// keeps the newest, as a link thread does for a late window task.
    fn deliver_due(&mut self, now: Instant, wake: &WakeSlot) {
        match self {
            Self::Steady { period, next, .. } => {
                while let Some(at) = *next
                    && at <= now
                {
                    wake.tick(LinkTick {
                        timestamp: at,
                        target: at + *period,
                        period: *period,
                        native_period: *period,
                    });
                    *next = Some(at + *period);
                }
            }
            Self::Script { link, .. } => {
                let _ = link.deliver_due();
            }
        }
    }

    /// The first vsync of the link's nominal grid after `now`.
    fn next_vsync_after(&self, now: Instant) -> Instant {
        match self {
            Self::Steady { period, origin, .. } => grid_after(*origin, *period, now),
            Self::Script {
                first_vsync,
                period,
                change,
                ..
            } => match *change {
                Some((at, changed)) if now >= at => grid_after(at, changed, now),
                _ => grid_after(*first_vsync, *period, now),
            },
        }
    }
}

/// Why a window task would iterate at an instant.
enum Due {
    /// An event, a wake bit other than `RECLAIM`, a tick or a passed
    /// `WaitUntil`.
    Work,
    /// Only `RECLAIM`: the registry's next pass over cancelled captures.
    Reclaim,
}

/// Where a script's vsyncs change period, and the period from there on, as
/// `ScriptedLink` lays them out: `None` when the script ends before the
/// change.
fn script_period_change(script: &LinkScript) -> Option<(Instant, Duration)> {
    let (vsync, changed) = script.period_change?;
    if vsync >= script.vsyncs {
        return None;
    }
    let offset = sanitize_period(script.period).as_nanos() * u128::from(vsync);
    let offset = u64::try_from(offset).expect("a script shorter than 584 years");
    Some((
        script.first_vsync + Duration::from_nanos(offset),
        sanitize_period(changed),
    ))
}

/// The first instant of the grid `origin + k * period` (k ≥ 0) after `at`.
fn grid_after(origin: Instant, period: Duration, at: Instant) -> Instant {
    if at < origin {
        return origin;
    }
    let period_ns = period.as_nanos().max(1);
    let k = at.duration_since(origin).as_nanos() / period_ns + 1;
    let offset = u64::try_from(k * period_ns).expect("a headless run shorter than 584 years");
    origin + Duration::from_nanos(offset)
}

/// A window's frame loop on a manual clock. See the module docs.
pub struct HeadlessLoop {
    /// Declared first: the container drops before the registry guard
    /// drains the registry, as in the window task.
    step: FrameStep,
    scheduler: FrameScheduler,
    /// The late latch's per-frame join, as the window task keeps it.
    cost_join: StageCostJoin,
    /// The last frame the join completed and fed to the estimator.
    last_joined: Option<JoinedCosts>,
    clock: Arc<ManualClock>,
    wake: Arc<WakeSlot>,
    link: Link,
    runtime: tokio::runtime::Handle,
    activity: ActivityState,
    /// The caller handed over something that wakes a window task (an
    /// event, a geometry or activity change) since the last iteration.
    woken: bool,
    /// The clock moved with no run since the last iteration
    /// ([`Self::advance`]): the loop was busy, not parked, as it passed
    /// any tick.
    stalled: bool,
    last_decision: Option<Decision>,
    produced: Vec<ProducedFrame>,
    fired: FrameDemand,
    registry: RegistryShutdownGuard,
}

impl HeadlessLoop {
    /// Build the window for `view`. The first iteration produces its first
    /// frame, with the initial geometry, at `config.start`.
    ///
    /// # Panics
    ///
    /// If `config.start` precedes the FrameTimings epoch
    /// (`kui_frame::timings::timing_epoch`): the loop's clock would stamp
    /// frames and inputs before the instant every stamp is measured from.
    #[must_use]
    pub fn new(config: HeadlessConfig, view: ViewFactory) -> Self {
        let HeadlessConfig {
            size,
            link,
            start,
            runtime,
            wake,
            environment,
            text_measurer,
        } = config;
        let epoch = kui_frame::timings::timing_epoch();
        assert!(
            start >= epoch,
            "HeadlessLoop: HeadlessConfig::start {start:?} precedes the FrameTimings epoch \
             {epoch:?}; read kui_frame::timings::timing_epoch() before the clock it starts from"
        );
        let clock = Arc::new(ManualClock::new(start));
        let mut container = match environment {
            Some(environment) => ViewContainer::with_environment(
                view,
                environment,
                runtime.clone(),
                Arc::clone(&wake),
            ),
            None => ViewContainer::new(view, runtime.clone(), Arc::clone(&wake)),
        };
        install_window_environment(&mut container, text_measurer, None);
        let registry = RegistryShutdownGuard(Arc::clone(container.scheduler()));
        let period = link.period();
        let loop_clock: Arc<dyn Clock> = Arc::clone(&clock) as Arc<dyn Clock>;
        let step = FrameStep::headless(container, size, period, Arc::clone(&loop_clock));
        let link = match link {
            HeadlessLink::Steady(period) => Link::Steady {
                period,
                origin: start,
                next: None,
            },
            HeadlessLink::Script(script) => Link::Script {
                link: ScriptedLink::new(
                    &script,
                    loop_clock,
                    Arc::clone(&wake) as Arc<dyn LinkSink>,
                ),
                first_vsync: script.first_vsync,
                period: sanitize_period(script.period),
                change: script_period_change(&script),
            },
        };
        Self {
            step,
            scheduler: window_scheduler(period, TickArrival::Punctual),
            cost_join: StageCostJoin::new(),
            last_joined: None,
            clock,
            wake,
            link,
            runtime,
            activity: ActivityState::ACTIVE,
            woken: true,
            stalled: false,
            last_decision: None,
            produced: Vec::new(),
            fired: FrameDemand::EMPTY,
            registry,
        }
    }

    /// Run the loop to `until`, then leave the clock there.
    ///
    /// The loop iterates where a window task would wake: at the clock's
    /// reading if something is due there (an event, a pending wake bit, a
    /// tick, a passed `WaitUntil`), then at each tick and each `WaitUntil`
    /// instant before `until`. It does not iterate at `until`: the next
    /// call starts there. `on_advance` receives each forward step of the
    /// clock before the iteration at the new instant, and the final step
    /// to `until`; kui-test moves tokio's paused clock with it, so a timer
    /// due by an instant has run before the loop iterates there. A timer
    /// due between two wakes is seen at the later one.
    ///
    /// # Panics
    ///
    /// If more than `MAX_ITERATIONS_PER_INSTANT` iterations, not counting
    /// reclaim passes, or more than `MAX_RECLAIM_PASSES_PER_INSTANT`
    /// reclaim passes run at one instant, or the scheduler waits for an
    /// instant that is not ahead.
    pub fn run_until(&mut self, until: Instant, mut on_advance: impl FnMut(Duration)) {
        let mut at_instant = 0_u32;
        let mut reclaim_passes = 0_u32;
        loop {
            let now = self.clock.now();
            match self.due(now) {
                Some(Due::Work) => {
                    at_instant += 1;
                    assert!(
                        at_instant <= MAX_ITERATIONS_PER_INSTANT,
                        "HeadlessLoop: {at_instant} iterations at {now:?}; a wake bit is set on \
                         every iteration"
                    );
                    self.iterate(now);
                    continue;
                }
                Some(Due::Reclaim) => {
                    reclaim_passes += 1;
                    assert!(
                        reclaim_passes <= MAX_RECLAIM_PASSES_PER_INSTANT,
                        "HeadlessLoop: {reclaim_passes} reclaim passes at {now:?}; RECLAIM is \
                         signalled again after every pass"
                    );
                    self.iterate(now);
                    continue;
                }
                None => {}
            }
            match self.next_wake() {
                Some(at) if at < until => {
                    self.move_clock(at, &mut on_advance);
                    at_instant = 0;
                    reclaim_passes = 0;
                }
                _ => break,
            }
        }
        self.move_clock(until, &mut on_advance);
    }

    /// Run one native slot: from the clock's reading to the next vsync
    /// (map D2 (a)). A slot with no demand produces nothing.
    pub fn pump(&mut self, on_advance: impl FnMut(Duration)) {
        let until = self.next_vsync();
        self.run_until(until, on_advance);
    }

    /// Move the clock by `dt` and run nothing: the next run iterates at the
    /// new instant first, with every tick it passed delivered there.
    pub fn advance(&mut self, dt: Duration) {
        self.clock.advance(dt);
        // A loop that ran nothing while ticks landed was busy: the next
        // iteration takes them as a running loop does.
        self.stalled = true;
    }

    /// Hand an input event to the window, as the window task's `Input`
    /// arm does. Its timestamp carries both of its times, as the host's
    /// event clock stamps them: the scheduler schedules on the receive time
    /// ([`EventTimestamp::received`]), and the input-latency record measures
    /// from the event time ([`EventTimestamp::instant`]: the OS event time,
    /// or the receive time when there is none). Read the receive time from
    /// the loop's clock ([`Self::now`]); an event time at or before it, and
    /// never before the FrameTimings epoch, stands for the OS event time.
    pub fn input(&mut self, event: InputEvent) -> EventOutcome {
        let runtime = self.runtime.clone();
        let _runtime = runtime.enter();
        self.registry.0.resume_reclaim();
        match &event {
            InputEvent::WindowFocusGained { .. } => self.set_key(true),
            InputEvent::WindowFocusLost { .. } => self.set_key(false),
            _ => {}
        }
        let timestamp = event.timestamp();
        let pointer = matches!(
            event,
            InputEvent::MouseMoved { .. }
                | InputEvent::MouseLeft { .. }
                | InputEvent::WindowPointerEntered { .. }
        );
        let outcome = self.step.container.handle_input_outcome(event);
        self.note_input(timestamp, pointer, &outcome);
        outcome
    }

    /// A pointer signal (wheel, precision scroll), as `WindowEvent::PointerSignal`.
    pub fn pointer_signal(&mut self, event: PointerSignalEvent) -> EventOutcome {
        let runtime = self.runtime.clone();
        let _runtime = runtime.enter();
        self.registry.0.resume_reclaim();
        let timestamp = event.timestamp();
        let outcome = self.step.container.handle_pointer_signal_input(event);
        self.note_input(timestamp, true, &outcome);
        outcome
    }

    /// A pointer gesture, as `WindowEvent::PointerGesture`.
    pub fn pointer_gesture(&mut self, event: PointerGestureEvent) -> EventOutcome {
        let runtime = self.runtime.clone();
        let _runtime = runtime.enter();
        self.registry.0.resume_reclaim();
        let timestamp = event.timestamp();
        let outcome = self.step.container.handle_pointer_gesture_input(event);
        self.note_input(timestamp, true, &outcome);
        outcome
    }

    /// A wheel sequence phase, as `WindowEvent::WheelSequence`.
    pub fn wheel_sequence(&mut self, event: WheelSequenceEvent) -> EventOutcome {
        let runtime = self.runtime.clone();
        let _runtime = runtime.enter();
        self.registry.0.resume_reclaim();
        let timestamp = event.timestamp();
        let outcome = self.step.container.handle_wheel_sequence_input(event);
        self.note_input(timestamp, true, &outcome);
        outcome
    }

    /// Resize the window, as `WindowEvent::Resized`: the geometry rides
    /// the next frame.
    pub fn resize(&mut self, size: Size) {
        self.registry.0.resume_reclaim();
        self.step.stage_geometry(
            WindowGeometry::new(size, self.step.scale_factor),
            FullDamageReason::Resize,
        );
        self.scheduler.observe(SchedulerEvent::Geometry);
        self.woken = true;
    }

    /// Change the window's activity, as the window task's `set_activity`
    /// does (focus, the OS flags). A change asks for one produce attempt.
    /// A change of `occluded` is also the window task's `Occluded` arm:
    /// covering the window drops the input it consumed, and showing it
    /// again stages a full repaint (its back buffer is stale), which the
    /// next frame publishes.
    pub fn set_activity(&mut self, activity: ActivityState) {
        self.registry.0.resume_reclaim();
        let changed = activity != self.activity;
        let occlusion = activity.occluded != self.activity.occluded;
        self.activity = activity;
        self.step.set_activity(activity);
        self.scheduler.observe(SchedulerEvent::Activity(activity));
        if changed {
            self.scheduler
                .observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        }
        if occlusion {
            if activity.occluded {
                self.step.clear_consumed_input();
            } else {
                self.step.stage_full_damage(FullDamageReason::InitialFrame);
                self.scheduler.observe(SchedulerEvent::Geometry);
            }
        }
        self.woken = true;
    }

    /// The window's activity.
    #[must_use]
    pub const fn activity(&self) -> ActivityState {
        self.activity
    }

    /// The newest captured frame; `None` before the first.
    #[must_use]
    pub fn frame(&self) -> Option<&FrameSnapshot> {
        self.step.captured().and_then(CaptureSink::latest)
    }

    /// Frames published so far.
    #[must_use]
    pub fn published(&self) -> u64 {
        self.step.captured().map_or(0, CaptureSink::published)
    }

    /// Every step the loop produced (published or clean) since the last
    /// [`Self::clear_produced`].
    #[must_use]
    pub fn produced(&self) -> &[ProducedFrame] {
        &self.produced
    }

    /// Forget the produced steps (the buffer keeps its capacity).
    pub fn clear_produced(&mut self) {
        self.produced.clear();
    }

    /// The union of the lanes fired since the last take.
    pub fn take_fired(&mut self) -> FrameDemand {
        std::mem::replace(&mut self.fired, FrameDemand::EMPTY)
    }

    /// The decision the last iteration ended on.
    #[must_use]
    pub const fn last_decision(&self) -> Option<Decision> {
        self.last_decision
    }

    /// Whether the next frame has something to do that no registration
    /// asked for: requested lanes, consumed input, pending marks, staged
    /// geometry or riders, or lanes waiting on the wake slot.
    #[must_use]
    pub fn has_staged_work(&self) -> bool {
        !self.step.is_clean(FrameDemand::EMPTY)
            || !self.registry.0.requested_lanes().is_empty()
            || !self.wake.pending().lanes().is_empty()
    }

    /// Call `observer` with the dirty registry before each produced frame's
    /// rebuild drains it.
    pub fn set_rebuild_observer(&mut self, observer: impl FnMut(&DirtyRegistry) + Send + 'static) {
        self.step.set_rebuild_observer(observer);
    }

    /// The window's container.
    #[must_use]
    pub const fn container(&self) -> &ViewContainer {
        &self.step.container
    }

    /// The window's container, mutably (queries and test hooks; a change
    /// that needs a frame must also ask for one).
    pub const fn container_mut(&mut self) -> &mut ViewContainer {
        &mut self.step.container
    }

    /// The window's scheduler binding.
    #[must_use]
    pub const fn binding(&self) -> &Arc<SchedulerBinding> {
        &self.registry.0
    }

    /// The loop's clock.
    #[must_use]
    pub const fn clock(&self) -> &Arc<ManualClock> {
        &self.clock
    }

    /// The clock's reading.
    #[must_use]
    pub fn now(&self) -> Instant {
        self.clock.now()
    }

    /// The window's wake slot.
    #[must_use]
    pub const fn wake(&self) -> &Arc<WakeSlot> {
        &self.wake
    }

    /// The window's scheduler.
    #[must_use]
    pub const fn scheduler(&self) -> &FrameScheduler {
        &self.scheduler
    }

    /// The window's frame step.
    #[must_use]
    pub const fn step(&self) -> &FrameStep {
        &self.step
    }

    /// The window's late-latch join.
    #[must_use]
    pub const fn cost_join(&self) -> &StageCostJoin {
        &self.cost_join
    }

    /// The last frame whose costs the join completed and fed to the late
    /// latch's estimator: its u, r and GPU term, as the estimator summed
    /// them.
    #[must_use]
    pub const fn last_joined(&self) -> Option<JoinedCosts> {
        self.last_joined
    }

    /// The first vsync of the link's grid after the clock's reading: where
    /// [`Self::pump`] stops.
    #[must_use]
    pub fn next_vsync(&self) -> Instant {
        self.link.next_vsync_after(self.clock.now())
    }

    /// Whether the link runs (the scheduler wants it).
    #[must_use]
    pub fn link_running(&self) -> bool {
        self.link.running()
    }

    /// The window's link lateness as its timings hub holds it: the copy
    /// the loop makes after each tick or deadline it takes.
    #[cfg(feature = "metrics")]
    #[must_use]
    pub fn link_lateness(&self) -> kui_frame::LinkLateness {
        self.step.timings().link_lateness()
    }

    /// Whether a window task would iterate at `now`, and whether for a
    /// reclaim pass alone.
    fn due(&self, now: Instant) -> Option<Due> {
        let pending = self.wake.pending();
        if self.woken
            || (!pending.is_empty() && pending != WakeReason::RECLAIM)
            || self.link.next_delivery().is_some_and(|at| at <= now)
            || matches!(self.last_decision, Some(Decision::WaitUntil(at)) if at <= now)
        {
            Some(Due::Work)
        } else if pending.is_empty() {
            None
        } else {
            Some(Due::Reclaim)
        }
    }

    /// The next instant a window task would wake at with no event: a tick,
    /// or the instant its last `WaitUntil` named.
    fn next_wake(&self) -> Option<Instant> {
        let deadline = match self.last_decision {
            Some(Decision::WaitUntil(at)) => Some(at),
            _ => None,
        };
        match (self.link.next_delivery(), deadline) {
            (Some(tick), Some(deadline)) => Some(tick.min(deadline)),
            (tick, deadline) => tick.or(deadline),
        }
    }

    fn move_clock(&mut self, to: Instant, on_advance: &mut impl FnMut(Duration)) {
        let now = self.clock.now();
        if to > now {
            self.clock.set(to);
            on_advance(to - now);
        }
    }

    /// One window-task iteration at `now`, and the iterations a `Produce`
    /// leads to at the same instant (the window task's `continue`).
    fn iterate(&mut self, now: Instant) {
        let runtime = self.runtime.clone();
        let _runtime = runtime.enter();
        self.woken = false;
        // The first pass follows a park, unless the clock moved under a
        // stalled loop; the passes a `Produce` leads to follow work.
        let mut parked = !std::mem::take(&mut self.stalled);
        loop {
            self.link.deliver_due(now, &self.wake);
            #[cfg(feature = "metrics")]
            if parked
                && let Some(Decision::WaitUntil(at)) = self.last_decision
                && at <= now
            {
                self.step.note_timed_wake(at, now);
            }
            self.observe_gpu_costs();
            self.observe_wake(now, parked);
            parked = false;
            self.observe_registrations();
            let decision = self.scheduler.step(now);
            match decision {
                Decision::Produce(produce) => self.produce(&produce, now),
                decision => {
                    self.after_decision(decision, now);
                    return;
                }
            }
        }
    }

    /// `WindowTask::observe_wake`, for the bits a headless window gets.
    /// Every tick lands by the clock sample: the link delivers the ticks
    /// due by `now` before the take.
    fn observe_wake(&mut self, now: Instant, parked: bool) {
        #[cfg(not(feature = "metrics"))]
        let _ = (now, parked);
        let reasons = self.wake.take();
        if reasons.is_empty() {
            return;
        }
        if reasons.contains(WakeReason::LINK) {
            self.registry.0.resume_reclaim();
            if let Some((tick, delivered)) = self.wake.take_link_counted() {
                #[cfg(feature = "metrics")]
                if self.link.running() {
                    let taken = if parked {
                        kui_frame::TickTaken::Parked
                    } else {
                        kui_frame::TickTaken::Busy
                    };
                    self.step.note_link_tick(&tick, delivered, taken, now);
                }
                #[cfg(not(feature = "metrics"))]
                let _ = delivered;
                self.step.note_native_period(tick.native_period);
                self.scheduler.observe(SchedulerEvent::Link(tick));
            }
        }
        let lanes = reasons.lanes();
        if !lanes.is_empty() {
            self.step.request_lanes(lanes);
            self.scheduler.observe(SchedulerEvent::Demand(lanes));
        }
        if reasons.contains(WakeReason::STATE) && self.step.has_deferred_work() {
            self.scheduler
                .observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Rebuild)));
        }
    }

    /// The GPU half of `WindowTask::observe_presented`: the newest
    /// frame-tagged GPU time on the wake slot, to the join. A headless
    /// window has no render thread, so only a test stores one.
    fn observe_gpu_costs(&mut self) {
        if let Some((frame_id, from_submit)) = self.wake.take_gpu_frame_cost() {
            let cap = self.scheduler.config().period;
            let joined = self.cost_join.note_gpu(frame_id, from_submit, cap);
            self.feed_joined(joined);
        }
        #[cfg(feature = "metrics")]
        self.step
            .note_latch_join_losses(self.cost_join.lapped(), self.cost_join.abandoned());
    }

    /// `WindowTask::feed_joined`.
    fn feed_joined(&mut self, joined: Option<JoinedCosts>) {
        let Some(joined) = joined else {
            return;
        };
        self.scheduler.observe(SchedulerEvent::StageCosts {
            u: joined.ui,
            r: joined.render,
            g: joined.gpu,
        });
        self.last_joined = Some(joined);
        #[cfg(feature = "metrics")]
        self.step.note_latch_joined(joined);
    }

    /// `WindowTask::observe_registrations`.
    fn observe_registrations(&mut self) {
        let binding = &self.registry.0;
        let requested = binding.requested_lanes();
        let flow = match binding.next_registration_wake() {
            None => ControlFlow::Break,
            Some((_, true)) => ControlFlow::Continue,
            Some((at, false)) => ControlFlow::WaitUntil(at),
        };
        if !requested.is_empty() {
            self.scheduler.observe(SchedulerEvent::Demand(requested));
        }
        self.scheduler.observe(SchedulerEvent::Registrations(flow));
    }

    /// `WindowTask::produce`, and the render cost a window with no render
    /// thread reports for its frame (see the module docs).
    fn produce(&mut self, produce: &Produce, now: Instant) {
        if self.activity.occluded {
            return;
        }
        let outcome = {
            let _reclaim = self.registry.0.defer_reclaim();
            self.step.run(produce, now)
        };
        self.fired = self.fired.union(self.step.last_fired());
        self.produced.push(ProducedFrame {
            slot: produce.info.slot.0,
            kind: produce.info.kind,
            at: now,
            period: produce.info.period,
            published: matches!(outcome, StepOutcome::Published { .. }),
            deferrals_total: self.step.deferrals_total(),
            stalled_deferrals: self.step.stalled_deferrals(),
        });
        if let StepOutcome::Published { frame_id, ui } = outcome {
            self.cost_join.note_ui(frame_id, ui);
            // The render thread's stand-in: r is the render budget, and no
            // present call overlaps a GPU time measured from the submit.
            let budgets = self.scheduler.budgets();
            let render = RenderCost {
                render: budgets.render,
                present_call: Duration::ZERO,
            };
            let term = gpu_term(self.wake.gpu_cost(), budgets.gpu);
            let joined = self.cost_join.note_render(frame_id, Some(render), term);
            self.feed_joined(joined);
            #[cfg(feature = "metrics")]
            self.step
                .note_latch_join_losses(self.cost_join.lapped(), self.cost_join.abandoned());
            self.scheduler.observe(SchedulerEvent::Completed {
                published: Some(frame_id),
            });
        }
    }

    /// The window task's `WaitUntil` and `Idle` arms, then `sync_link`.
    fn after_decision(&mut self, decision: Decision, now: Instant) {
        let binding = &self.registry.0;
        match decision {
            Decision::WaitUntil(at) => {
                assert!(
                    at > now,
                    "HeadlessLoop: the scheduler waits for {at:?}, not after {now:?}"
                );
                binding.reclaim();
                if !self.scheduler.wants_link() {
                    binding.shrink_idle_capacity(now);
                    self.step.container.shrink_idle_capacity(now);
                }
            }
            Decision::Idle => {
                binding.reclaim();
                binding.shrink_idle_capacity(now);
                self.step.container.shrink_idle_capacity(now);
            }
            Decision::Produce(_) => unreachable!("a Produce runs the step"),
        }
        self.last_decision = Some(decision);
        let want = self.scheduler.wants_link();
        if want != self.link.running() {
            if want {
                self.link.start(now);
                #[cfg(feature = "metrics")]
                self.step.restart_link_lateness();
            } else {
                self.link.stop();
            }
        }
    }

    /// `WindowTask::input` and the `sync_after_input` that follows it.
    fn note_input(&mut self, timestamp: EventTimestamp, pointer: bool, outcome: &EventOutcome) {
        let now = self.clock.now();
        self.scheduler.observe(SchedulerEvent::Input {
            at: timestamp.instant,
            received: timestamp.received,
            pointer,
        });
        if needs_frame(outcome) {
            self.step.note_input(
                timestamp.instant,
                timestamp.received,
                now,
                self.activity.occluded,
            );
        }
        self.step.sync_after_input();
        self.woken = true;
    }

    fn set_key(&mut self, key: bool) {
        self.set_activity(ActivityState {
            key,
            ..self.activity
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use kui_frame::SchedulerEvent;

    use super::{HeadlessConfig, HeadlessLink, HeadlessLoop};
    use crate::app::wake::WakeSlot;
    use crate::component::{AnyView, EventTimestamp, InputEvent, RectView};
    use crate::layout::Size;
    use crate::style::Color;

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
    }

    /// A white window whose clock starts after the FrameTimings epoch.
    fn white_window(runtime: &tokio::runtime::Runtime) -> HeadlessLoop {
        let start = {
            let _ = kui_frame::timings::timing_epoch();
            Instant::now()
        };
        HeadlessLoop::new(
            HeadlessConfig {
                size: Size::new(400.0, 300.0),
                link: HeadlessLink::DEFAULT,
                start,
                runtime: runtime.handle().clone(),
                wake: WakeSlot::new(),
                environment: None,
                text_measurer: None,
            },
            Box::new(|| -> Box<dyn AnyView> { Box::new(RectView::filled(Color::WHITE)) }),
        )
    }

    /// A pointer event the OS saw 3 ms before the main thread received it
    /// reaches the scheduler through `input` as its receipt, as the window
    /// task's `Input` arm passes it.
    #[test]
    fn input_is_scheduled_on_its_receipt() {
        let runtime = test_runtime();
        let mut frame_loop = white_window(&runtime);
        frame_loop.pump(|_| {});
        frame_loop.advance(Duration::from_millis(50));
        let received = frame_loop.now();
        let at = received - Duration::from_millis(3);
        // A scheduler fed only the receipt, and one fed the OS time as the
        // receipt, from the window's state before the input.
        let mut by_receipt = frame_loop.scheduler.clone();
        by_receipt.observe(SchedulerEvent::Input {
            at: received,
            received,
            pointer: true,
        });
        let mut by_os_time = frame_loop.scheduler.clone();
        by_os_time.observe(SchedulerEvent::Input {
            at,
            received: at,
            pointer: true,
        });
        frame_loop.input(InputEvent::MouseLeft {
            timestamp: EventTimestamp {
                instant: at,
                received,
                tick: 0,
            },
        });
        let scheduled = format!("{:?}", frame_loop.scheduler);
        assert_eq!(scheduled, format!("{by_receipt:?}"));
        assert_ne!(
            scheduled,
            format!("{by_os_time:?}"),
            "the OS time would change the scheduler's state"
        );
    }

    /// The input-latency halves, which read the step's `InputSpan` and so
    /// need the `metrics` feature. The scheduling check above runs under
    /// `testing` alone.
    #[cfg(feature = "metrics")]
    mod latency {
        use std::time::Duration;

        use kui_frame::{ActivityState, SchedulerEvent};

        use super::{test_runtime, white_window};
        use crate::component::{EventOutcome, EventTimestamp};
        use crate::metrics::InputSpan;

        /// Input that asks for a frame, seen by the OS 3 ms before the main
        /// thread received it: `note_input`, the window task's `input`
        /// mirror, schedules it on its receipt and adds its OS time to the
        /// frame's input-latency span.
        #[test]
        fn input_is_scheduled_on_its_receipt_and_measured_from_its_os_time() {
            let runtime = test_runtime();
            let mut frame_loop = white_window(&runtime);
            frame_loop.pump(|_| {});
            frame_loop.advance(Duration::from_millis(50));
            let received = frame_loop.now();
            let at = received - Duration::from_millis(3);
            let mut by_receipt = frame_loop.scheduler.clone();
            by_receipt.observe(SchedulerEvent::Input {
                at: received,
                received,
                pointer: true,
            });
            frame_loop.note_input(
                EventTimestamp {
                    instant: at,
                    received,
                    tick: 0,
                },
                true,
                &EventOutcome::redraw(),
            );
            assert_eq!(
                format!("{:?}", frame_loop.scheduler),
                format!("{by_receipt:?}"),
                "scheduled on the receipt"
            );
            let mut measured = InputSpan::default();
            measured.note_received(at, received, received);
            assert_eq!(
                frame_loop.step.pending_input, measured,
                "measured from the OS time, with the receipt beside it"
            );
        }

        /// Covering the window drops the input it consumed before, as the
        /// window task's `Occluded` arm does: the span must not reach the
        /// frame that shows the window again, whose latency would then
        /// include the time the window was covered.
        #[test]
        fn occlusion_drops_the_consumed_input_span() {
            let runtime = test_runtime();
            let mut frame_loop = white_window(&runtime);
            frame_loop.pump(|_| {});
            // An input that asked for a frame, consumed while the window
            // shows.
            let now = frame_loop.now();
            frame_loop.step.note_input(now, now, now, false);
            assert!(!frame_loop.step.pending_input.is_empty());
            let shown = frame_loop.activity();
            frame_loop.set_activity(ActivityState {
                occluded: true,
                ..shown
            });
            assert!(
                frame_loop.step.pending_input.is_empty(),
                "occlusion dropped the consumed input"
            );
        }
    }
}
