//! `WindowLoop<U>`: a window's frame loop, on the window's frame thread.
//!
//! The loop owns the window's frame scheduler ([`FrameScheduler`]), its
//! link to the display ([`LinkControl`]), its surface ([`Present`]) and the
//! frame records ([`FrameTimings`]). A UI core ([`UiCore`]) owns what the
//! window shows: the loop hands it the window's events, asks it to build a
//! frame when the scheduler says to produce one, and has it draw that frame
//! onto the drawable it acquired.
//!
//! One iteration, on one clock sample:
//! 1. take the channel bits ([`WakeSlot::take_channels`]); `SHUTDOWN`, or a
//!    channel whose senders all dropped, ends the loop;
//! 2. when the channel announced events, drain a bounded batch of them,
//!    coalesced, into the core and the scheduler;
//! 3. read the presented times that arrived and join each to its frame: the
//!    exact presented time goes to the scheduler, the display depth and the
//!    learned latch reserve (L5) follow from them;
//! 4. take the other wake bits (link tick, armed deadline, lane requests);
//! 5. post the re-produce a transient present failure owes, once due (H-3);
//! 6. read the core's own next wake ([`UiCore::next_wake`]);
//! 7. step the scheduler: produce a frame now, or arm the deadline it waits
//!    for, or go idle; start or stop the link as the scheduler wants. A
//!    covered window produces nothing: when the scheduler asks, the core
//!    ingests what its producers sent ([`UiCore::ingest`]) with no frame,
//!    once at the cover, at once after an inbox filled up
//!    ([`WakeReason::FILLING`]) and else at most at 4 Hz while a feed has
//!    data ([`WakeReason::WAITING`]), and its first frame after exposure
//!    shows it;
//! 8. after a frame or an ingest, iterate again at once
//!    ([`Iteration::Again`]); else park on the wake slot.
//!
//! One frame per iteration: a frame that outlasts its slot (Fifo's acquire
//! blocks) is followed by a full iteration, so the next frame carries the
//! events that arrived meanwhile, and `SHUTDOWN` or a closed channel ends
//! even a loop whose core asks for every slot.
//!
//! **Held wakes (F-497).** A task wake the core's app code makes (a send
//! that finds its consumer parked) is held on this thread while the
//! iteration's scope is open (`kui_types::wake_defer`), and woken off the
//! frame. The UI thread never wakes a consumer inside a send, a reducer or a
//! frame's work (`ProduceStart` to the frame's readiness); it makes the wake
//! off the frame, inside the hold or after the present call. Held wakes go
//! out:
//! - inside the paced present's hold, when it has room for them
//!   (`PaceWait::until`);
//! - right after the present call returns;
//! - when the scope ends with the iteration: before a park, on both early
//!   ends, and on an unwind.
//!
//! The scope is a guard on `iterate`'s stack, passed down to the steps. It
//! opens at the first step that runs app code: the event drain, a frame or
//! an ingest. So an iteration with events pays for one whether or not its
//! handlers sent, and an idle tick opens none. One region is left out: the
//! core's own wake check (step 6), on an iteration with no events. The hover
//! it re-checks there runs app handlers, and a wake they make is made at once
//! (on a `FramePath::Ui` thread it is counted,
//! `kui_types::wake_defer::Counts::direct_on_ui`). Wrapping the check would
//! put a thread-local access on every idle tick. A handle made with
//! `direct_wake` (kui-tokio) wakes at once wherever it sends.
//!
//! With `metrics`, each iteration names how it ended as it returns: its
//! frame built clean, failed its acquire, failed its present call or
//! presented; it ingested; or it did neither. The scope counts what it
//! still held under that end, and the hold and the call count theirs, so
//! every held wake is counted at one exit
//! (`kui_types::wake_defer::exits`, F-584). Each frame ends once (debug
//! builds assert it). Without `metrics` none of this is compiled.
//!
//! A frame: stamp `ProduceStart`; the core builds it; stamp `Published`;
//! acquire the drawable (Fifo blocks here until the swapchain frees one)
//! and stamp `Acquired`; the core encodes onto it; the surface finishes,
//! submits and presents it, stamped `Encoded`, `Submitted` and
//! `PresentCalled`. The frame's costs (u, then r and the GPU's g) go to the
//! scheduler's late-latch estimator through [`StageCostJoin`].
//!
//! The produce and the present run on one thread: there is no mailbox
//! between them, so the acquire's wait is `Published` to `Acquired`.
//!
//! **Paced**: a loop that knows its window's display
//! ([`WindowLoopParts::display`], [`WindowEvent::DisplayChanged`]) times
//! every frame by its [`Pacer`] (KUI never tears). Step 7 then asks the
//! scheduler only whether a frame is wanted ([`FrameScheduler::paced_due`])
//! and the pacer when it starts: at once, or at the instant the loop arms on
//! the link thread (a stretch-aware park, then at most
//! [`kui_frame::link_thread::SPIN_TAIL`] of spin). The frame aims at the
//! pacer's target refresh, and the surface holds its present call to the
//! pacer's instant ([`crate::app::pace_wait::PaceWait`]: `mach_wait_until`,
//! then at most [`kui_frame::PACE_MAX_SPIN`] of spin). Each presented
//! reading of a frame feeds the pacer, which learns the refresh grid, the
//! floor and its margin E from them (ADR-050: each frame is called E plus
//! its predicted GPU time before its target; each paced present hands the
//! pacer the G-times its GPU-end poll found done, [`Present::gpu_done`]),
//! and the core may read the pacer after
//! each ([`UiCore::paced`]); the slot path's display depth and reserve are
//! not fed. The link runs while a frame is due or waits for its timed read
//! (so the display link asks for its rate while frames flow) and its ticks
//! wake nothing: the pacer times the frames. On the slots a tick wakes the
//! loop only while its link runs. The layer holds the drawables the pacer
//! wants on the display; a display move or a rate change (beyond the
//! scheduler's T/1024 hold) resets the pacer's grid. A window that is not
//! full screen, on a display that wants three, holds two after a rest, for
//! the burst's first eight frames ([`crate::app::rest_drawables`]: the drop
//! is configured before the burst's first frame is planned, the rise
//! straight after its eighth present call). A full-screen window holds
//! three on every display, with no drop (F-166). The pacer's work
//! estimate is the p95 of each frame's start to its readiness for the
//! present call (after the submit and the GPU-end ring's take or commit,
//! [`Presentation::ready`]; the ring's reads come after the present call);
//! it includes the acquire's
//! wait for a drawable, which starting earlier cannot shorten when a
//! refresh frees the drawable. A sample above 4 times the window's median
//! that arrives alone is left out (`WorkEstimate`). Cost per frame over
//! the slot path: one decide, one reading (a scan of eight slots), one p95
//! update of a 64-sample window (an insert into its sorted copy: a binary
//! search and a shift of at most 64 integers; with a sample above the
//! spike limit, a copy and a sort of at most 64 on the stack), the rest
//! check (an instant compare and a count), and per G-time
//! (about one a frame) one GPU prediction (a selection over at most 64
//! integers and one over 8, on the stack); no lock, no allocation. Per rest on a display that wants three: two configures and
//! one more clock read.
//!
//! A registration's present deadline (`ControlFlow::PresentAt`, F-446:
//! the first frame on the glass at or after it, on the frames' sample
//! clock) is solved by the pacer ([`Pacer::present_start`]) at every
//! iteration while it is all the demand, with no write, before the rest
//! check and the link see a frame due: the loop parks on the solved start
//! with the link stopped, and the frame is decided for the deadline
//! ([`Pacer::decide_for`]) once it starts. After a rest whose drawable
//! drop is due, it wakes a configure's allowance early and takes the drop
//! outside the frame's lead. Its cost: one solve an iteration while it
//! waits (the park's; the link takes from it that no frame is due,
//! F-721), three on the early wake (the park's, `decide_for`'s check, the
//! link's), and four on the iteration that starts it (the park's,
//! `decide_for`'s check and its plan, the link's), each a plan with no
//! write, at most drawables + floor glass solves to the after-idle edge
//! and a step or two past it, and a few reads of the floor; no lock, no
//! allocation, no clock read.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_frame::link_thread::LinkControl;
use kui_frame::timings::{
    FrameOutcome, FrameStage, FrameTimings, PaceSample, instant_from_stamp_ns, stamp_ns,
};
pub use kui_frame::timings::{FullRenderReason, RenderOutcome};
use kui_frame::{
    ActivityState, Clock, ControlFlow, Decision, FrameDemand, FrameScheduler, GpuPrewarm, GpuTerm,
    JoinedCosts, LATCH_RESERVE, Lane, MIN_STAGE_COST_SAMPLES, PaceCounts, PaceDecision,
    PaceDisplay, PacePath, PacePlan, PaceReading, PaceStart, PacedDue, PacedFrame, Pacer,
    Presented, Produce, RenderCost, STAGE_COST_WINDOW, SchedulerConfig, SchedulerEvent,
    SlotOutcome, SortedWindow, StageCostJoin, SystemClock, Warmth,
};
use kui_types::wake_defer;

use super::rest_drawables::RestDrawables;
use super::wake::{WakeReason, WakeSlot};
use crate::event::{CoalescedWindowEventDrain, TryRecvError, WindowEvent, WindowEventRx};
use crate::graphics::prewarm::{HOOK_LEAD, KEEP_WARM, StartMark, Started, Told, WindowPrewarm};
#[cfg(feature = "metrics")]
use crate::graphics::prewarm::{PrewarmCounts, Unwarmed};
use crate::graphics::surface::{DrawablePresented, Presentation, SurfaceFrame, WindowSurface};
use crate::graphics::{FrameGpuCost, GpuCostSample};
use crate::input::InputEvent;
use crate::window::WindowPresentation;

/// What a window shows, and how it answers its events: the UI core a
/// [`WindowLoop`] drives. `T` is what a frame draws onto: the surface's
/// drawable and encoder ([`SurfaceFrame`]) for a window.
pub trait UiCore<T = SurfaceFrame>: Send + 'static {
    /// One window event, at the loop's clock sample `now`. Returns whether
    /// it changed what the window shows. Input is scheduled whatever this
    /// returns (the scheduler times pointer input); other events (a theme)
    /// ask for a frame only when this returns `true`.
    fn event(&mut self, event: &WindowEvent, now: Instant) -> bool;

    /// When the core next needs a frame of its own accord (an animation, a
    /// timer): `Continue` for every slot, `WaitUntil(t)` for the first frame
    /// that starts at or after `t`, `PresentAt(t)` for the first frame on
    /// the glass at or after `t` (on its sample clock: [`FrameContext`]),
    /// both as `Either`, `Break` for none. Read on every iteration.
    fn next_wake(&mut self, now: Instant) -> ControlFlow {
        let _ = now;
        ControlFlow::Break
    }

    /// Build the frame the scheduler asked for.
    ///
    /// Returns whether the loop should acquire and present it, together with
    /// what the core's renderer drew into its retained target
    /// ([`BuildOutcome`], stored in [`FrameTimings::render_outcome`]). When
    /// `present` is `false`, the loop presents nothing and abandons any paced
    /// target.
    fn build(&mut self, frame: &FrameContext) -> BuildOutcome;

    /// The window is covered and builds no frame: take what the core's
    /// producers sent into its state at the loop's clock sample `now`,
    /// with no build, layout, paint or publication. The work it marks is
    /// owed by the frame after exposure. By default it takes nothing.
    fn ingest(&mut self, now: Instant) {
        let _ = now;
    }

    /// Draw the frame just built onto the drawable.
    fn encode(&mut self, target: &mut T);

    /// The frame's draw commands were submitted to the GPU queue under `index`
    /// (R4 ask 3 / F-89), strictly after [`Self::encode`] ran and strictly
    /// before [`Self::presented_call`].
    ///
    /// Called only when [`Present::take_submission`] yields `Some(index)` (a
    /// real `wgpu` submission from an indexed submitter, never on clean builds
    /// or failed acquires). A core whose surface pass reads GPU slabs directly
    /// (overlay band) forwards `index` to its renderer's fence here; by
    /// default it notes nothing.
    fn submitted(&mut self, frame_id: u64, index: wgpu::SubmissionIndex) {
        let _ = (frame_id, index);
    }

    /// The frame's present call returned. `record` holds every stamp the
    /// loop took for it, and its present-call lower bound as its presented
    /// time.
    fn presented_call(&mut self, record: &FrameTimings) {
        let _ = record;
    }

    /// The frame's drawable reported its presented time (macOS), or that it
    /// was never shown (`None`).
    fn presented(&mut self, frame_id: u64, at: Option<Instant>) {
        let _ = (frame_id, at);
    }

    /// The frame was built but not presented: its drawable acquire failed.
    fn skipped(&mut self, frame_id: u64, outcome: SlotOutcome) {
        let _ = (frame_id, outcome);
    }

    /// The pacer moved paced frame `frame_id` to a later target after its
    /// build, before its present call: its drawable came after the planned
    /// call (kui-frame's pacing rule 7). `pace` is the plan it is called
    /// with. The frame was built at its planned glass estimate
    /// (`PaceStart::glass_ns`), so what it sampled there shows a refresh or
    /// more later. By default the core keeps nothing of it.
    fn replanned(&mut self, frame_id: u64, pace: PaceStart) {
        let _ = (frame_id, pace);
    }

    /// A paced loop's pacer read frame `frame_id`'s presented reading as
    /// `reading`, or (`None`) the loop is about to end. The core may read
    /// the pacer's state after it ([`PaceNote::of`]); by default it reads
    /// nothing.
    fn paced(&mut self, frame_id: Option<u64>, pacer: &Pacer, reading: Option<PaceReading>) {
        let _ = (frame_id, pacer, reading);
    }

    /// The loop ends: the window closed or the host shut it down.
    fn finish(&mut self) {}

    /// The catch-all hand-off of the host requests app code started
    /// (host-seam note §3.2, the hand-off's step 3): the loop calls it at
    /// the end of every iteration, all of which call into app code (the
    /// wake check at least), inside the iteration's held-wake scope. A
    /// core hands off its window's outbox to its host here, so a request
    /// started where no frame follows (a covered window's ingest, a
    /// non-input event's handler) leaves at once, and host calls written
    /// there with it. With nothing started or written it must allocate,
    /// lock and read a clock never: a few flag loads. By default there is
    /// no outbox.
    #[inline]
    fn hand_off(&mut self) {}

    /// Take a pending runtime surface background colour change (`F-219`),
    /// clearing it: the loop hands it to [`Present::set_background`] after
    /// each event and after each frame's present call (or its build, when
    /// it presents nothing). By default there is none.
    #[inline]
    fn take_background(&mut self) -> Option<kui_types::Color> {
        None
    }
}

/// What [`UiCore::build`] did for a frame and whether the loop should acquire
/// and present it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildOutcome {
    /// `true` when the loop should acquire a drawable, call [`UiCore::encode`]
    /// and present; `false` when nothing new needs to reach the glass.
    pub present: bool,
    /// What the core's renderer drew into its retained target, stored in
    /// [`FrameTimings::render_outcome`], or `None` when the core does not
    /// classify render outcomes.
    pub render_outcome: Option<RenderOutcome>,
}

impl BuildOutcome {
    /// Nothing to present, with no classified render outcome.
    pub const SKIP: Self = Self {
        present: false,
        render_outcome: None,
    };

    /// Present the frame, with no classified render outcome.
    pub const PRESENT: Self = Self {
        present: true,
        render_outcome: None,
    };

    /// Build outcome from `present` and `render_outcome`.
    #[must_use]
    pub const fn new(present: bool, render_outcome: Option<RenderOutcome>) -> Self {
        Self {
            present,
            render_outcome,
        }
    }

    /// Acquire and present this frame, recording `render_outcome` on
    /// [`FrameTimings`].
    #[must_use]
    pub const fn present(render_outcome: Option<RenderOutcome>) -> Self {
        Self {
            present: true,
            render_outcome,
        }
    }

    /// Skip acquiring and presenting this frame, noting `render_outcome`.
    #[must_use]
    pub const fn skip(render_outcome: Option<RenderOutcome>) -> Self {
        Self {
            present: false,
            render_outcome,
        }
    }
}

/// The frame the scheduler asked a core to build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameContext {
    /// The frame's id: one more than the last frame's.
    pub frame_id: u64,
    /// The scheduler's decision: the frame's slot, its target refresh, its
    /// budget and its latch point.
    pub produce: Produce,
    /// A paced frame's plan: its target, its glass estimate (which the
    /// core samples at, F-449), present call and m on the stamp clock.
    /// `None` on the scheduler's slots.
    pub pace: Option<PaceStart>,
}

/// What a paced loop's pacer knows after a reading ([`UiCore::paced`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaceNote {
    /// How it read the frame; `None` for a frame with no presented time or
    /// planned before the presented grid had an anchor.
    pub reading: Option<PaceReading>,
    /// Its counts so far: skips, probes, floor changes, replans.
    pub counts: PaceCounts,
    /// The floor, in refreshes after target.
    pub floor: Option<i64>,
    /// The reserve it schedules with, ns: m on the call-lead plans; on the
    /// GPU-end plan E (ADR-050), the call lead less the predicted G-time,
    /// which reads [`kui_frame::PACED_RESERVE_START`] until the key's first
    /// warm frame anchors it. The ceiling before the phase is learned.
    pub reserve_ns: Option<i64>,
    /// The presented grid's period and the gaps it learned it from.
    pub grid_period_ns: u64,
    /// See `grid_period_ns`.
    pub grid_samples: usize,
    /// The drawables it wants on its display.
    pub drawables: u32,
}

impl PaceNote {
    /// The pacer's state after `reading` (a scan of the floor's window).
    pub fn of(pacer: &Pacer, reading: Option<PaceReading>) -> Self {
        Self {
            reading,
            counts: pacer.counts(),
            floor: pacer.floor(),
            reserve_ns: pacer.reserve().reserve_to_schedule_ns(),
            grid_period_ns: pacer.grid().period_ns(),
            grid_samples: pacer.grid().samples(),
            drawables: pacer.display().map_or(0, |display| display.drawables()),
        }
    }
}

/// A window's swapchain, as the loop drives it. [`WindowSurface`] is the
/// window's; a test drives the loop with a fake one.
pub trait Present: Send + 'static {
    /// What a frame draws onto.
    type Target;

    /// Acquire the next drawable and hold it.
    fn acquire(&mut self) -> Result<(), SlotOutcome>;

    /// Draw the held drawable through `encode`, then finish and submit it,
    /// hold the present call until `call_at` (a paced frame's), and present
    /// it.
    ///
    /// **Submission guarantee (R4 ask 3 / F-89):** once `encode` has run, the
    /// frame's commands are submitted to the queue (never dropped silently),
    /// and when [`Self::take_submission`] returns `Some(index)`, [`WindowLoop`]
    /// delivers `(frame_id, index)` to [`UiCore::submitted`] strictly before
    /// [`UiCore::presented_call`].
    fn present(
        &mut self,
        frame_id: Option<u64>,
        call_at: Option<Instant>,
        encode: impl FnOnce(&mut Self::Target),
    ) -> Result<Presentation, SlotOutcome>;

    /// Take the [`wgpu::SubmissionIndex`] produced by the most recent
    /// [`Self::present`] call, if the presenter submitted to a real
    /// `wgpu::Queue` (`None` for fake/headless surfaces or unindexed submits).
    ///
    /// Called by [`WindowLoop`] right after [`Self::present`] returns `Ok` and
    /// strictly before [`UiCore::presented_call`].
    fn take_submission(&mut self) -> Option<wgpu::SubmissionIndex> {
        None
    }

    /// Drop a held drawable without presenting it.
    fn drop_acquired(&mut self);

    /// Resize to `width` by `height` device pixels. A configure that leaves
    /// display sync off refuses later acquires ([`SlotOutcome::NotVsynced`]).
    fn resize(&mut self, width: u32, height: u32);

    /// Configure again with `drawables`: the pacer's count when the window
    /// gets a display or moves, fewer after a rest and the count again
    /// after the burst's eighth call, three on entering full screen and the
    /// pacer's count on leaving it ([`crate::app::rest_drawables`]);
    /// refused as `resize` is.
    fn set_drawables(&mut self, drawables: u32) {
        let _ = drawables;
    }

    /// The swapchain's frame latency.
    fn frame_latency(&self) -> u32;

    /// Every frame whose GPU end the last present found, oldest first,
    /// with its GPU time; empty where nothing is measured.
    fn gpu_done(&self) -> &[FrameGpuCost];

    /// Hand each presented reading that arrived to `each`.
    fn drain_presented(&mut self, each: impl FnMut(DrawablePresented));

    /// Update the surface layer's runtime background colour (`F-219`). By
    /// default the surface has no layer to paint.
    fn set_background(&mut self, color: kui_types::Color) {
        let _ = color;
    }
}

impl Present for WindowSurface {
    type Target = SurfaceFrame;

    fn acquire(&mut self) -> Result<(), SlotOutcome> {
        Self::acquire(self)
    }

    fn present(
        &mut self,
        frame_id: Option<u64>,
        call_at: Option<Instant>,
        encode: impl FnOnce(&mut SurfaceFrame),
    ) -> Result<Presentation, SlotOutcome> {
        Self::present(self, frame_id, call_at, encode)
    }

    fn take_submission(&mut self) -> Option<wgpu::SubmissionIndex> {
        Self::take_submission(self)
    }

    fn drop_acquired(&mut self) {
        Self::drop_acquired(self);
    }

    fn resize(&mut self, width: u32, height: u32) {
        // A refusal is logged, and stands in the next acquire's outcome.
        let _refused = Self::resize(self, width, height);
    }

    fn set_drawables(&mut self, drawables: u32) {
        let _refused = Self::set_drawables(self, drawables);
    }

    fn frame_latency(&self) -> u32 {
        Self::frame_latency(self)
    }

    fn gpu_done(&self) -> &[FrameGpuCost] {
        Self::gpu_done(self)
    }

    fn drain_presented(&mut self, each: impl FnMut(DrawablePresented)) {
        Self::drain_presented(self, each);
    }

    fn set_background(&mut self, color: kui_types::Color) {
        let _ = Self::set_background(self, color);
    }
}

/// What a [`WindowLoop`] is made from.
pub struct WindowLoopParts<U, P> {
    /// The UI core.
    pub core: U,
    /// The window's surface.
    pub presenter: P,
    /// The slot the loop parks on. The link's sink and the event channel's
    /// waker are this slot.
    pub wake: Arc<WakeSlot>,
    /// The window's event channel.
    pub events: WindowEventRx,
    /// The window's link, registered with this slot as its sink.
    pub link: Box<dyn LinkControl>,
    /// The display's refresh period, which seeds the scheduler.
    pub period: Duration,
    /// Whether the window is covered when the loop starts: a new window is,
    /// until the system reports it visible (macOS refuses a drawable until
    /// then).
    pub occluded: bool,
    /// The window's display: `Some` paces every frame (module doc), `None`
    /// keeps the scheduler's slots until a [`WindowEvent::DisplayChanged`].
    pub display: Option<PaceDisplay>,
    /// The screen's maximum drawable size in device pixels at window open,
    /// when known; updated by [`WindowEvent::DisplayChanged`].
    pub max_drawable_px: Option<(u32, u32)>,
    /// Whether the host may wake the GPU just before each paced frame
    /// (F-841): [`GpuPrewarm::Off`] by default. Off, the loop never arms a
    /// pre-warm given by [`WindowLoop::with_prewarm`], and tells its pacer
    /// every frame is warm.
    pub gpu_prewarm: GpuPrewarm,
}

/// The pacer's work estimate until frames are measured.
///
/// A frame's start to its submit's return, before
/// [`kui_frame::MIN_STAGE_COST_SAMPLES`] frames give their p95: generous
/// for a small scene (a frame planned with too little misses its target).
pub const PACED_WORK_SEED: Duration = Duration::from_millis(2);

/// Events drained per iteration before a frame (the rest wait for the next
/// iteration, which a full batch wakes).
pub const MAX_EVENTS_PER_FRAME: usize = 64;

/// What [`WindowLoop::iterate`] asks of the loop next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Iteration {
    /// Nothing is due: park on the wake slot.
    Park,
    /// A frame was produced, or a covered window ingested: iterate again
    /// at once, without parking.
    Again,
    /// The window closed or the host shut the loop down.
    End,
}

/// One iteration's scope for held wakes (module doc): opened by the first
/// step that runs app code, closed (waking what it held) when the iteration
/// drops it. With `metrics`, also how the iteration's frame or ingest
/// ended: set once, and named to the scope as the iteration returns.
#[derive(Debug, Default)]
struct HeldWakes(
    Option<wake_defer::Scope>,
    #[cfg(feature = "metrics")] std::cell::Cell<Option<wake_defer::Exit>>,
);

#[cfg(feature = "metrics")]
impl HeldWakes {
    /// The iteration's frame or ingest ended as `end` (F-584). Each ends
    /// once: debug builds assert that no end comes twice here, and
    /// [`WindowLoop::produce`] that a frame has one.
    fn ended(&self, end: wake_defer::Exit) {
        let was = self.1.replace(Some(end));
        debug_assert!(
            was.is_none(),
            "an iteration's frame or ingest ended twice: {was:?}, then {end:?}"
        );
    }

    /// Whether the iteration's frame or ingest ended.
    fn has_ended(&self) -> bool {
        self.1.get().is_some()
    }

    /// The iteration returns: the scope counts what it still holds under
    /// the frame's or the ingest's end, else under
    /// [`wake_defer::Exit::NoFrame`]. An iteration that unwinds never calls
    /// this, and its scope counts under [`wake_defer::Exit::Unwind`].
    fn close(&self) {
        if let Some(scope) = &self.0 {
            scope.end_as(self.1.get().unwrap_or(wake_defer::Exit::NoFrame));
        }
    }
}

impl HeldWakes {
    /// Open the scope, unless it is open or nothing in the process defers
    /// (one relaxed load).
    fn open(&mut self) {
        if self.0.is_none() && wake_defer::enabled() {
            self.0 = Some(wake_defer::scope());
        }
    }

    /// Wake what the scope holds now, keeping it open.
    fn flush(&self) {
        if let Some(scope) = &self.0 {
            scope.flush();
        }
    }
}

/// A window's frame loop. See the module doc.
pub struct WindowLoop<U, P = WindowSurface>
where
    P: Present,
    U: UiCore<P::Target>,
{
    core: U,
    presenter: P,
    wake: Arc<WakeSlot>,
    events: WindowEventRx,
    event_batch: Vec<WindowEvent>,
    link: Box<dyn LinkControl>,
    link_running: bool,
    /// The wake slot's quiet-link flag as the loop last set it.
    link_quiet: bool,
    /// Whether the paced step, in the iteration it last ran, parked on its
    /// solve of the frame's start with no frame due at that iteration's
    /// `now` (nothing pending, or a start ahead). Between that solve and
    /// [`Self::sync_link`], which reads it in the same iteration instead of
    /// solving again (F-721), nothing the solve reads is written; `wait`
    /// only arms or disarms the link. The paced step runs on every
    /// iteration of an uncovered paced window and sets it first; the link
    /// reads it only there (on a covered window nothing is due, whatever it
    /// holds).
    none_due: bool,
    clock: Box<dyn Clock>,
    scheduler: FrameScheduler,
    activity: ActivityState,
    /// The deadline armed on the link, and the name of the paced frame's
    /// start it is, if it is one's ([`LinkControl::arm_frame_start`]): with
    /// a pre-warm, its ticket.
    armed: Option<(Instant, Option<u64>)>,
    retry: RetryBackoff,
    /// A frame was presented: a later failure is not a first frame's.
    presented_any: bool,
    /// Runs once, as the first frame's present call returns
    /// ([`Self::with_first_present`]); taken there.
    first_present: Option<Box<dyn FnOnce() + Send>>,
    next_frame_id: u64,
    /// The start the paced loop last planned to wait for (`metrics`,
    /// F-961): set by [`Self::wait_start`], dropped by any step that is
    /// neither that wait nor a frame, and taken by the next frame, whose
    /// record carries it when the frame started at or after it.
    #[cfg(feature = "metrics")]
    waited_start: Option<Instant>,
    cost_join: StageCostJoin,
    presented: PresentedTimes,
    /// Times every frame while it has a display (module doc).
    pacer: Pacer,
    /// The layer's drawables across rests and full screen (F-142).
    rest: RestDrawables,
    /// The pacer's work estimate: each paced frame's start to its
    /// readiness for the present call.
    work: WorkEstimate,
    max_drawable_px: Option<(u32, u32)>,
    gpu_prewarm: GpuPrewarm,
    /// The window's GPU pre-warm, when it has one (F-841,
    /// [`Self::with_prewarm`]); with none, every frame is planned warm, the
    /// GPU's late start in its G-time.
    prewarm: Option<WindowPrewarm>,
    /// The pacer's pre-warm switch as the loop last set it
    /// ([`Pacer::set_prewarm`], [`Self::sync_prewarm`]).
    prewarm_allowed: bool,
    /// The last paced frame's submit, on the stamp clock, and whether
    /// that frame started without a pre-warm (F-841 D3).
    last_submit_ns: u64,
    last_submit_unwarmed: bool,
    /// Whether the frame under way started without a pre-warm, its
    /// pre-warm armed and not committed (F-841 D3).
    starting_unwarmed: bool,
    /// The last decide told the next frame unwarmed though its pre-warm was
    /// committed: for a start it left [`KEEP_WARM`] or more before
    /// ([`Told::Gone`]).
    went_cold: bool,
    /// The next frame's start was marked, as it was last planned
    /// (`metrics`): started unwarmed, it was lost to the frame, and not for
    /// want of a mark.
    #[cfg(feature = "metrics")]
    start_marked: bool,
    /// The frame and start last counted kept warm (`metrics`), so a kept
    /// start is counted once however often it is planned again.
    #[cfg(feature = "metrics")]
    kept_counted: Option<(u64, Instant)>,
    /// The hook was committing the last frame's pre-warm when it started:
    /// its first submit waits for the commit (F-841 D8).
    commit_wait: bool,
    /// The frame thread's pre-warm counts (F-841 D6).
    #[cfg(feature = "metrics")]
    prewarm_counts: PrewarmCounts,
    #[cfg(feature = "metrics")]
    timings: Option<Arc<crate::metrics::window_timings::WindowTimings>>,
}

impl<U, P> WindowLoop<U, P>
where
    P: Present,
    U: UiCore<P::Target>,
{
    /// Make the loop on the system clock.
    pub fn new(parts: WindowLoopParts<U, P>) -> Self {
        Self::with_clock(parts, Box::new(SystemClock))
    }

    /// Make the loop on `clock` (tests drive it on a manual clock).
    pub fn with_clock(parts: WindowLoopParts<U, P>, clock: Box<dyn Clock>) -> Self {
        let mut scheduler = FrameScheduler::new(SchedulerConfig {
            period: parts.period,
            idle_slots_before_stop: 2,
            latch_reserve: LATCH_RESERVE,
        });
        let activity = ActivityState {
            occluded: parts.occluded,
            ..ActivityState::ACTIVE
        };
        scheduler.observe(SchedulerEvent::Activity(activity));
        scheduler.observe(SchedulerEvent::Geometry);
        let mut this = Self {
            core: parts.core,
            presenter: parts.presenter,
            wake: parts.wake,
            events: parts.events,
            event_batch: Vec::with_capacity(MAX_EVENTS_PER_FRAME),
            link: parts.link,
            link_running: false,
            link_quiet: false,
            none_due: false,
            clock,
            scheduler,
            activity,
            armed: None,
            retry: RetryBackoff::default(),
            presented_any: false,
            first_present: None,
            next_frame_id: 1,
            #[cfg(feature = "metrics")]
            waited_start: None,
            cost_join: StageCostJoin::new(),
            presented: PresentedTimes::new(),
            pacer: Pacer::new(),
            rest: RestDrawables::new(),
            work: WorkEstimate::new(PACED_WORK_SEED),
            max_drawable_px: parts.max_drawable_px,
            gpu_prewarm: parts.gpu_prewarm,
            prewarm: None,
            // The pacer's switch starts on.
            prewarm_allowed: true,
            last_submit_ns: 0,
            last_submit_unwarmed: false,
            starting_unwarmed: false,
            went_cold: false,
            #[cfg(feature = "metrics")]
            start_marked: false,
            #[cfg(feature = "metrics")]
            kept_counted: None,
            commit_wait: false,
            #[cfg(feature = "metrics")]
            prewarm_counts: PrewarmCounts::default(),
            #[cfg(feature = "metrics")]
            timings: None,
        };
        // No pre-warm yet: the switch goes off.
        this.sync_prewarm();
        if let Some(display) = parts.display {
            this.follow(display);
        }
        this
    }

    /// Wake the GPU just before each paced frame through `prewarm`, whose
    /// hook is registered on this loop's link (F-841): while the window's
    /// [`GpuPrewarm`] is on and the system is not in Low Power Mode.
    #[must_use]
    pub fn with_prewarm(mut self, prewarm: WindowPrewarm) -> Self {
        self.prewarm = Some(prewarm);
        self.sync_prewarm();
        self
    }

    /// What the pre-warm did (F-841 D6): the hook's, the feed's and the
    /// frame thread's counts together; 0 with none.
    #[cfg(feature = "metrics")]
    #[must_use]
    pub fn prewarm_counts(&self) -> PrewarmCounts {
        self.prewarm
            .as_ref()
            .map_or_else(PrewarmCounts::default, WindowPrewarm::counts)
            + self.prewarm_counts
    }

    /// A measurement arm, not the product (F-841 P2): the hook commits
    /// nothing for frames but one in `warm_one_in` (0: off), as a hook that
    /// mostly misses would. See [`WindowPrewarm::set_forced_miss`].
    #[cfg(feature = "metrics")]
    pub fn set_prewarm_forced_miss(&self, warm_one_in: u64) {
        if let Some(prewarm) = &self.prewarm {
            prewarm.set_forced_miss(warm_one_in);
        }
    }

    /// Whether the host may wake the GPU just before each paced frame
    /// ([`WindowLoopParts::gpu_prewarm`]).
    pub const fn gpu_prewarm(&self) -> GpuPrewarm {
        self.gpu_prewarm
    }

    /// Set the screen's opening maximum drawable size in device pixels.
    #[must_use]
    pub const fn with_max_drawable_px(mut self, max_drawable_px: Option<(u32, u32)>) -> Self {
        self.max_drawable_px = max_drawable_px;
        self
    }

    /// The screen's maximum drawable size in device pixels as reported at open
    /// or by the most recent [`WindowEvent::DisplayChanged`].
    pub const fn max_drawable_px(&self) -> Option<(u32, u32)> {
        self.max_drawable_px
    }

    /// Run `hook` once, on the UI thread, as the window's first frame's
    /// present call returns: the runner's sign that the restored state
    /// is on screen (design 1.12 §3.7, the restore marker). Its check is
    /// the first-present branch the loop already takes; past the first
    /// present the hook is gone and the branch is never taken again.
    #[must_use]
    pub fn with_first_present(mut self, hook: impl FnOnce() + Send + 'static) -> Self {
        self.first_present = Some(Box::new(hook));
        self
    }

    /// A frame was presented: the first runs the hook. The check is the
    /// one branch on a flag the loop keeps anyway.
    #[inline]
    fn mark_presented(&mut self) {
        if !self.presented_any {
            self.first_presented();
        }
    }

    /// The first present: runs the hook, once. Out of line, as it runs at
    /// most once per window.
    #[cold]
    #[inline(never)]
    fn first_presented(&mut self) {
        self.presented_any = true;
        if let Some(hook) = self.first_present.take() {
            hook();
        }
    }

    /// Seed the loop's opening OS motion and power flags (`F-219`): no
    /// event reports them before the first change.
    #[must_use]
    pub fn with_activity_flags(mut self, reduce_motion: bool, low_power: bool) -> Self {
        self.set_activity(ActivityState {
            reduce_motion,
            low_power,
            ..self.activity
        });
        self
    }

    /// The loop's current [`ActivityState`].
    pub const fn activity(&self) -> ActivityState {
        self.activity
    }

    /// Record the loop's frames in `timings` (`metrics`).
    #[cfg(feature = "metrics")]
    #[must_use]
    pub fn with_timings(
        mut self,
        timings: Arc<crate::metrics::window_timings::WindowTimings>,
    ) -> Self {
        self.timings = Some(timings);
        self
    }

    /// Measurement arms, not the product: the pacer plans its call lead by
    /// `plan` (the GPU-end plan by default), and with `fixed_lead` holds the
    /// plan's learned quantity there, m on the call-lead plans and E on the
    /// GPU-end plan (kui-frame's [`Pacer::set_plan`],
    /// [`Pacer::set_fixed_lead`]). A negative `fixed_lead` is a negative E.
    #[must_use]
    pub fn with_pace_arms(mut self, plan: PacePlan, fixed_lead: Option<i64>) -> Self {
        self.pacer.set_plan(plan);
        self.pacer.set_fixed_lead(fixed_lead);
        self
    }

    /// A measurement arm (F-281), not the product: the GPU-end plan's judge
    /// compares a late frame with the `rank`-th least clean GPU end lead of
    /// the lead window on every display (kui-frame's
    /// [`Pacer::set_judge_rank`]). Without it each display's rank holds
    /// (kui-frame's `PaceDisplay::judge_rank`: 1 up to 120 Hz adaptive or
    /// 75 Hz fixed, 6 above).
    #[must_use]
    pub fn with_pace_judge_rank(mut self, rank: u8) -> Self {
        self.pacer.set_judge_rank(rank);
        self
    }

    /// The UI core.
    pub const fn core(&self) -> &U {
        &self.core
    }

    /// The UI core, to change between iterations (a loop driven by hand).
    pub const fn core_mut(&mut self) -> &mut U {
        &mut self.core
    }

    /// The slot the loop parks on.
    pub const fn wake(&self) -> &Arc<WakeSlot> {
        &self.wake
    }

    /// The surface: a fake one's counts (a loop driven by hand).
    pub const fn presenter(&self) -> &P {
        &self.presenter
    }

    /// The surface, to change between iterations (a fake one's knobs, on a
    /// loop driven by hand).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) const fn presenter_mut(&mut self) -> &mut P {
        &mut self.presenter
    }

    /// Run the loop on `thread`, a frame thread of its own at
    /// user-interactive QoS.
    pub fn spawn(
        self,
        thread: super::ui_thread::UiThread,
    ) -> std::io::Result<super::ui_thread::UiThreadHandle> {
        let wake = Arc::clone(&self.wake);
        thread.spawn_with(wake, move || self.run())
    }

    /// Run until the window closes or the host signals `SHUTDOWN`.
    pub fn run(mut self) {
        loop {
            match self.iterate() {
                Iteration::Park => self.wake.wait(),
                Iteration::Again => {}
                Iteration::End => break,
            }
        }
        self.finish();
    }

    /// One iteration on one clock sample, up to the park or after one
    /// frame (module doc).
    pub fn iterate(&mut self) -> Iteration {
        let now = self.clock.now();
        // The channel bits first: a send after this take sets its bit
        // again, so no park misses a queued event. Every admitted send,
        // the last sender's drop and a batch that left events set `EVENT`,
        // so without it there is nothing to drain (and no lock to take).
        let channels = self.wake.take_channels();
        if channels.contains(WakeReason::SHUTDOWN) {
            return Iteration::End;
        }
        // Dropped when the iteration returns, on every path: the wakes it
        // held go out then (module doc).
        let mut held = HeldWakes::default();
        if channels.contains(WakeReason::EVENT) {
            held.open();
            if !self.drain_events(now) {
                #[cfg(feature = "metrics")]
                held.close();
                return Iteration::End;
            }
        }
        self.settle_presented(now);
        self.observe_wake();
        if self.retry.take_due(now) {
            self.demand(Lane::Paint);
        }
        let flow = self.core.next_wake(now);
        self.scheduler.set_registrations(flow);
        // A covered window's steps are the scheduler's alone: no pacer.
        let next = if self.paced() && !self.scheduler.activity().occluded {
            self.paced_step(now, &mut held)
        } else {
            self.slot_step(now, &mut held)
        };
        self.sync_link(now);
        // Inside the scope: a worker job's wake waits for the iteration's
        // end, after the frame's present call.
        self.core.hand_off();
        #[cfg(feature = "metrics")]
        held.close();
        next
    }

    /// Step 7 on the scheduler's slots.
    fn slot_step(&mut self, now: Instant, held: &mut HeldWakes) -> Iteration {
        match self.scheduler.step(now) {
            Decision::Produce(produce) => {
                self.start_unpaced();
                held.open();
                self.produce(&produce, now, None, held);
                Iteration::Again
            }
            Decision::WaitUntil(at) => {
                self.wait(Some(at));
                Iteration::Park
            }
            Decision::Idle => {
                self.wait(None);
                Iteration::Park
            }
            Decision::Ingest => {
                held.open();
                self.core.ingest(now);
                #[cfg(feature = "metrics")]
                held.ended(wake_defer::Exit::Ingest);
                // A covered step: a start waited for before it is gone.
                #[cfg(feature = "metrics")]
                {
                    self.waited_start = None;
                }
                Iteration::Again
            }
        }
    }

    /// Step 7 under the pacer: the frame the pending demand wants starts
    /// when the pacer says, aimed at its target refresh. A present deadline
    /// is solved to its start first, with no write: the loop parks on it
    /// before the rest check and the link see a frame due. Whether it
    /// parks on that solve with no frame due at `now` (nothing pending, or
    /// a start ahead) is left in [`Self::none_due`] for the link (F-721).
    fn paced_step(&mut self, now: Instant, held: &mut HeldWakes) -> Iteration {
        self.none_due = false;
        let Some((due, present_ns)) = self.paced_start(now) else {
            self.wait(None);
            self.none_due = true;
            return Iteration::Park;
        };
        // A present deadline's frame after a rest wakes the configure's
        // allowance early when the rest's drawable drop is due, and takes
        // the drop then: solved again on the clock read after it, it waits
        // for its own start, as a plain frame is planned after the drop.
        let wake = match present_ns {
            Some(_) => due
                .checked_sub(REST_CONFIGURE_ALLOWANCE)
                .filter(|&early| self.rest.drop_due(early))
                .unwrap_or(due),
            None => due,
        };
        if wake > now {
            // A present deadline's solved start is its frame's start; the
            // scheduler's own due and the rest's early wake are not.
            if present_ns.is_some() && wake == due {
                self.wait_start(wake);
            } else {
                self.wait(Some(wake));
            }
            self.none_due = true;
            return Iteration::Park;
        }
        // After a rest the layer takes fewer drawables (F-142). It is
        // configured before the frame is planned, on a clock read after it:
        // the configure's time is in no frame's lead, nor in the acquire
        // wait that pacing rule 7 reads as a held drawable.
        let now = match self.rest.before_frame(now) {
            Some(drawables) => {
                self.presenter.set_drawables(drawables);
                self.clock.now()
            }
            None => now,
        };
        let work = self.work.p95();
        let work_ns = u64::try_from(work.as_nanos()).unwrap_or(u64::MAX);
        // One conversion of `now` for the decide and the pre-warm's reads.
        let now_ns = stamp_ns(now);
        let (warmth, busy) = self.decide_warmth(now, now_ns);
        match self.pacer.decide_with(now_ns, work_ns, present_ns, warmth) {
            PaceDecision::Start(start) => {
                self.start_prewarm(warmth, busy);
                let at = |ns| instant_from_stamp_ns(ns).unwrap_or(now);
                let produce = self.scheduler.produce_paced(
                    now,
                    PacedFrame {
                        target: at(start.target_ns),
                        call: at(start.call_ns),
                        period: Duration::from_nanos(start.period_ns),
                        work,
                        reserve: Duration::from_nanos(start.reserve_ns.max(0).unsigned_abs()),
                    },
                );
                held.open();
                self.produce(&produce, now, Some(start), held);
                Iteration::Again
            }
            PaceDecision::WaitUntil(ns) => {
                // An unwarmed frame planned again: the decide may have
                // switched the pre-warm off (F-856), and then the frame is
                // told warm from here.
                if warmth == Warmth::Unwarmed && !self.pacer.prewarm(now_ns) {
                    self.disarm_prewarm();
                }
                self.wait_start(instant_from_stamp_ns(ns).unwrap_or(now));
                Iteration::Park
            }
            // Every frame the pacer starts is called or abandoned before
            // `produce` returns, so this is not reached; were it, the gate
            // opens and the next iteration decides again.
            PaceDecision::WaitForPresent => {
                self.pacer.abandon();
                #[cfg(feature = "metrics")]
                {
                    self.waited_start = None;
                }
                Iteration::Again
            }
            // `paced` saw a display with a period.
            PaceDecision::NoDisplay => self.slot_step(now, held),
        }
    }

    /// When the frame the pending demand wants starts on a paced loop, and
    /// the present deadline the pacer decides it for (F-446): `now` for
    /// immediate demand, a start deadline as it is, and a present deadline
    /// as the pacer solves it ([`Pacer::present_start`]: no write),
    /// unless a start deadline beside it comes first. `None` when nothing
    /// is pending.
    #[inline]
    fn paced_start(&self, now: Instant) -> Option<(Instant, Option<u64>)> {
        match self.scheduler.paced_due(now)? {
            PacedDue::Start(at) => Some((at, None)),
            PacedDue::Present { present, start } => Some(self.present_due(now, present, start)),
        }
    }

    /// [`Self::paced_start`] for a present deadline `present`, with a
    /// start deadline `start` beside it or not. Out of line: the steady
    /// frames (input, content, `Continue`) never come here, and their path
    /// stays small.
    #[inline(never)]
    fn present_due(
        &self,
        now: Instant,
        present: Instant,
        start: Option<Instant>,
    ) -> (Instant, Option<u64>) {
        let present_ns = stamp_ns(present);
        let work_ns = u64::try_from(self.work.p95().as_nanos()).unwrap_or(u64::MAX);
        let solved = self
            .pacer
            .present_start(stamp_ns(now), work_ns, present_ns)
            .map_or(now, |ns| instant_from_stamp_ns(ns).unwrap_or(now));
        match start {
            Some(start) if start <= solved => (start, None),
            _ => (solved, Some(present_ns)),
        }
    }

    /// Park until `at`, or until a re-produce or a presented reading owed
    /// before it is due; with neither, park until a wake. With `metrics`,
    /// the start waited for goes.
    #[inline]
    fn wait(&mut self, at: Option<Instant>) {
        #[cfg(feature = "metrics")]
        {
            self.waited_start = None;
        }
        let due = [at, self.retry.due(), self.presented.reading_due()]
            .into_iter()
            .flatten()
            .min();
        match due {
            Some(due) => self.arm(due, None),
            None => self.disarm(),
        }
    }

    /// [`Self::wait`] for the pacer's `WaitUntil` (`at`): the earliest the
    /// next frame can start. Armed as that frame's start when a re-produce
    /// or reading owed comes no sooner, so the host can wake the GPU just
    /// before it (F-841); the scheduler's own due, the rest's early wake and
    /// those owed wakes are not starts.
    #[inline]
    fn wait_start(&mut self, at: Instant) {
        // Kept when an owed wake is armed first: the frame still starts
        // at `at`, planned again after that wake.
        #[cfg(feature = "metrics")]
        {
            self.waited_start = Some(at);
        }
        let owed = [self.retry.due(), self.presented.reading_due()]
            .into_iter()
            .flatten()
            .min();
        match owed {
            Some(owed) if owed < at => self.arm(owed, None),
            _ if self.prewarm.is_some() => self.arm_prewarmed_start(at),
            // With no pre-warm every start is marked: a link with no hook
            // only arms it.
            _ => self.arm(at, Some(self.next_frame_id)),
        }
    }

    /// [`Self::wait_start`]'s arm with a pre-warm: marked as the frame's
    /// start when the hook is to wake the GPU for it.
    #[inline(never)]
    fn arm_prewarmed_start(&mut self, at: Instant) {
        match self.start_mark(at) {
            StartMark::Marked(ticket) => self.arm(at, Some(ticket)),
            StartMark::Plain | StartMark::Kept => self.arm(at, None),
            // The decide at that wake still says `at`, and marks it then.
            // It may be past already: the link fires it on its next pass,
            // after the hook.
            StartMark::Rewake(old) => self.arm(old, None),
        }
    }

    /// The pacer, as of now (tests; the core's note of it lags a frame).
    #[cfg(test)]
    pub(crate) const fn pacer(&self) -> &Pacer {
        &self.pacer
    }

    /// How the next frame reaches the GPU, for the pacer's decide at `now`
    /// (`now_ns` on the stamp clock; F-841): unwarmed while its pre-warm is
    /// armed and not committed, or committed for a start it left
    /// [`KEEP_WARM`] or more before ([`Told::Gone`]: a start that fired with
    /// nothing to do, then a wake that was not a start); warm otherwise, and
    /// with no pre-warm (the GPU's late start then in its G-time). Such a
    /// frame is told warm while the window's previous frame is predicted to
    /// have left the GPU less than [`KEEP_WARM`] before (D3: the GPU is
    /// awake), and the second value says so: started now, its pre-warm is
    /// skipped. Its build, start to first submit, comes out of that span,
    /// as out of a pre-warm's ([`KEEP_WARM`]). While the pacer holds the
    /// pre-warm off (a trip, F-856), an armed frame is disarmed and told
    /// warm: the pacer planned it so.
    ///
    /// A window with no pre-warm, the default, only tests for one here, as
    /// in [`Self::wait_start`], [`Self::start_prewarm`] and
    /// [`Self::cool_prewarm`]. The rest of each is a function of its own,
    /// not inlined, to keep the loop's step and its waits small: with
    /// [`Self::cool_prewarm`]'s inlined, [`Self::wait`] was too big to be
    /// inlined in turn, a cost at every park.
    #[inline]
    fn decide_warmth(&mut self, now: Instant, now_ns: u64) -> (Warmth, bool) {
        if self.prewarm.is_none() {
            return (Warmth::Warm, false);
        }
        self.decide_prewarmed(now, now_ns)
    }

    /// [`Self::decide_warmth`] with a pre-warm.
    #[inline(never)]
    fn decide_prewarmed(&mut self, now: Instant, now_ns: u64) -> (Warmth, bool) {
        self.went_cold = false;
        let told = match &self.prewarm {
            Some(prewarm) => prewarm.told(now),
            None => Told::Warm,
        };
        if told == Told::Warm {
            return (Warmth::Warm, false);
        }
        if !self.pacer.prewarm(now_ns) {
            self.disarm_prewarm();
            return (Warmth::Warm, false);
        }
        if self.gpu_busy_at(now_ns, KEEP_WARM) {
            (Warmth::Warm, true)
        } else {
            self.went_cold = told == Told::Gone;
            (Warmth::Unwarmed, false)
        }
    }

    /// Whether the window's previous frame is predicted still on the GPU
    /// `within` before `at_ns` (F-841 D3): its submit and its predicted
    /// G-time, the unwarmed one when it started without a pre-warm while
    /// the pre-warm is on (off, the warmed prediction is already the
    /// sleeping frames'). [`HOOK_LEAD`] for a start to mark, where the hook
    /// would commit; [`KEEP_WARM`] at a decide, the GPU awake that long
    /// after its last work.
    #[inline]
    fn gpu_busy_at(&self, at_ns: u64, within: Duration) -> bool {
        let last = (self.last_submit_ns, self.last_submit_unwarmed);
        gpu_busy(&self.pacer, last, at_ns, within)
    }

    /// How the next frame reaches the GPU, the GPU's own state aside
    /// (tests).
    #[cfg(test)]
    fn warmth(&self) -> Warmth {
        let now = self.clock.now();
        match self.prewarm.as_ref().map(|prewarm| prewarm.told(now)) {
            Some(Told::Unwarmed) => Warmth::Unwarmed,
            _ => Warmth::Warm,
        }
    }

    /// What to arm on the link for the next frame's start `at` (F-841 D1,
    /// F-877), in a window with a pre-warm ([`Self::arm_prewarmed_start`]):
    /// the start, marked for the hook
    /// ([`StartMarks::plan`](crate::graphics::prewarm::StartMarks::plan)).
    ///
    /// Plain while the pacer holds the pre-warm off when the start is planned
    /// with nothing armed or moves (a start the frame end armed is marked
    /// without asking again, so a gate that closes in between costs one
    /// blit), when the frame keeps the one committed for a start less than
    /// [`KEEP_WARM`] earlier, and while the window's previous frame is
    /// predicted still on the GPU [`HOOK_LEAD`] before `at` (D3): the GPU is
    /// awake, and the frame stays armed, to be told warm at its decide if the
    /// GPU is awake then.
    #[inline]
    fn start_mark(&mut self, at: Instant) -> StartMark {
        let frame = self.next_frame_id;
        let last = (self.last_submit_ns, self.last_submit_unwarmed);
        let Self { prewarm, pacer, .. } = self;
        let Some(prewarm) = prewarm else {
            return StartMark::Plain;
        };
        let mark = prewarm.plan(
            frame,
            at,
            || pacer.prewarm(stamp_ns(at)),
            || gpu_busy(pacer, last, stamp_ns(at), HOOK_LEAD),
        );
        #[cfg(feature = "metrics")]
        {
            self.start_marked = matches!(mark, StartMark::Marked(_));
            if mark == StartMark::Kept && self.kept_counted != Some((frame, at)) {
                self.kept_counted = Some((frame, at));
                self.prewarm_counts.kept_warm += 1;
            }
        }
        mark
    }

    /// The next frame's pre-warm skipped as it starts: the window's previous
    /// frame is predicted still on the GPU (F-841 D3), so it was told warm;
    /// counted (`metrics`) when it was armed and the hook had not missed
    /// it.
    fn skip_busy(&mut self) {
        let Some(prewarm) = &self.prewarm else {
            return;
        };
        let skipped = prewarm.disarm();
        #[cfg(feature = "metrics")]
        {
            self.prewarm_counts.busy_skips += u64::from(skipped);
        }
        #[cfg(not(feature = "metrics"))]
        let _ = skipped;
    }

    /// The next frame's pre-warm is not wanted any more (F-856's gate, or
    /// the host's switch): it is told warm from here. A mark of its start
    /// left on the link does nothing: its ticket is not armed again.
    #[cold]
    fn disarm_prewarm(&self) {
        if let Some(prewarm) = &self.prewarm {
            prewarm.disarm();
        }
    }

    /// The pacer started the next frame, decided `warmth`: its pre-warm
    /// can no longer be claimed (F-841 D8), and is skipped when the frame
    /// was told warm for a `busy` GPU (D3). A commit under way is waited
    /// for before the frame's first submit. With `metrics`, why an armed
    /// frame went without one is counted, unless the hook counted it, and
    /// so is a frame decided unwarmed whose pre-warm was claimed before it
    /// started (planned with a longer lead than it needed). With no
    /// pre-warm, nothing.
    #[inline]
    fn start_prewarm(&mut self, warmth: Warmth, busy: bool) {
        if self.prewarm.is_some() {
            self.start_prewarmed(warmth, busy);
        }
    }

    /// [`Self::start_prewarm`] for a frame on the scheduler's slots, which
    /// no decide told anything (F-884): one armed while the window was
    /// paced, its display since gone to one with no period, has started for
    /// the hook too, so the hook commits nothing among its buffers. It is
    /// taken back first: no start is marked on the slots, so going without
    /// a pre-warm there is nothing to count.
    #[inline]
    fn start_unpaced(&mut self) {
        if let Some(prewarm) = &self.prewarm {
            prewarm.disarm();
            self.went_cold = false;
            self.start_prewarmed(Warmth::Warm, false);
        }
    }

    /// [`Self::start_prewarm`] with a pre-warm.
    #[inline(never)]
    fn start_prewarmed(&mut self, warmth: Warmth, busy: bool) {
        if busy {
            self.skip_busy();
        }
        let Some(prewarm) = &self.prewarm else {
            return;
        };
        let started = prewarm.start();
        self.starting_unwarmed = self.went_cold || matches!(started, Started::Unwarmed { .. });
        // Only this frame's commit is waited for, before its first submit
        // or, built clean, at its end (F-914): it leaves nothing to the
        // next.
        self.commit_wait = matches!(started, Started::Committing);
        #[cfg(feature = "metrics")]
        if warmth == Warmth::Unwarmed
            && !self.went_cold
            && matches!(started, Started::Committing | Started::Warmed)
        {
            self.prewarm_counts.claimed_late += 1;
        }
        #[cfg(not(feature = "metrics"))]
        let _ = warmth;
        #[cfg(feature = "metrics")]
        match started {
            Started::Committing => self.prewarm_counts.start_waits += 1,
            Started::Unwarmed { counted: false } => {
                self.prewarm_counts.unwarmed.note(if self.start_marked {
                    Unwarmed::LostToFrame
                } else {
                    Unwarmed::NoMark
                });
            }
            _ => {}
        }
        // Committed for a start it left (`Told::Gone`): it started from an
        // instant not its marked start. A commit that ran past the keep and
        // then found no buffer is also the hook's NoBuffer, so that frame
        // counts twice (it needs the commit preempted for 650 us).
        #[cfg(feature = "metrics")]
        if self.went_cold && matches!(started, Started::Committing | Started::Warmed) {
            self.prewarm_counts.unwarmed.note(Unwarmed::NoMark);
        }
    }

    /// A paced frame's present call returned (`presentation`; the frame
    /// started at `now`): the pacer, the work estimate and the rest
    /// tracker read it, and its submit is kept for the next frame's D3
    /// (F-841). The rest tracker's rise, if any, and the call's stamp.
    #[inline]
    fn paced_present_called(
        &mut self,
        frame_id: u64,
        presentation: &Presentation,
        now: Instant,
    ) -> (Option<u32>, Option<u64>) {
        // Each converted once, for the pacer and the pre-warm.
        let (submitted_ns, called_ns) = (
            stamp_ns(presentation.submitted),
            stamp_ns(presentation.present_called),
        );
        self.pacer
            .on_present_called(frame_id, submitted_ns, called_ns);
        self.work
            .record(presentation.ready.saturating_duration_since(now));
        let rise = self.rest.called(presentation.present_called);
        self.last_submit_ns = submitted_ns;
        self.last_submit_unwarmed = self.starting_unwarmed;
        (rise, Some(called_ns))
    }

    /// At the end of every frame, presented or not (`called_ns`: a paced
    /// frame's present call, else the frame's start `now`): arm the next
    /// frame's pre-warm when the pacer wants one and a buffer is ready
    /// (F-841 D1, D4, D8), once a commit the frame started under has ended
    /// (F-914). The buffer is encoded here, after the frame's call and its
    /// bookkeeping (manager ruling 2026-12-13).
    #[inline]
    fn arm_prewarm(&mut self, called_ns: Option<u64>, now: Instant) {
        let Some(prewarm) = &mut self.prewarm else {
            return;
        };
        // A frame that started mid-commit and built nothing to present has
        // not waited for the commit: it does here, before the next frame is
        // armed, so a hook still on its way to the cell takes this frame's
        // buffer, not the next one's, and its commit ends before the next
        // frame can start (F-914). Whether it warmed matters to no submit.
        if self.commit_wait {
            self.commit_wait = false;
            let ended = prewarm.wait_ended();
            #[cfg(feature = "metrics")]
            if ended.is_none() {
                self.prewarm_counts.wait_timeouts += 1;
            }
            #[cfg(not(feature = "metrics"))]
            let _ = ended;
        }
        if !self
            .pacer
            .prewarm(called_ns.unwrap_or_else(|| stamp_ns(now)))
        {
            return;
        }
        let armed = prewarm.arm(self.next_frame_id);
        #[cfg(feature = "metrics")]
        {
            self.start_marked = false;
            if !armed {
                self.prewarm_counts.unwarmed.note(Unwarmed::NoBuffer);
            }
        }
        #[cfg(not(feature = "metrics"))]
        let _ = armed;
    }

    /// Before the frame's first buffer: the pre-warm's commit under way
    /// when it started has ended (F-841 D8), or the wait gave up after
    /// [`COMMIT_WAIT_MAX`](crate::graphics::prewarm::COMMIT_WAIT_MAX). The
    /// build almost always covered it. A commit that did not warm, or one
    /// not waited out, leaves the frame unwarmed for D3, counted
    /// (`metrics`), and so does one for a start it left long before.
    #[inline]
    fn wait_prewarm_commit(&mut self) {
        if std::mem::take(&mut self.commit_wait)
            && let Some(prewarm) = &self.prewarm
        {
            let ended = prewarm.wait_ended();
            self.starting_unwarmed = self.went_cold || ended != Some(true);
            #[cfg(feature = "metrics")]
            match ended {
                None => self.prewarm_counts.wait_timeouts += 1,
                Some(false) => self.prewarm_counts.waited_cold += 1,
                Some(true) => {}
            }
        }
    }

    /// The loop parked with nothing due: a pre-warm committed or missed for
    /// a start that did not come has gone cold (F-841 D8).
    #[inline]
    fn cool_prewarm(&mut self) {
        if self.prewarm.is_some() {
            self.cool_prewarmed();
        }
    }

    /// [`Self::cool_prewarm`] with a pre-warm: one load when it is neither
    /// committed nor missed, and otherwise the frame is armed again while
    /// the pacer wants a pre-warm, or told warm from here
    /// ([`StartMarks::park`](crate::graphics::prewarm::StartMarks::park)).
    #[inline(never)]
    fn cool_prewarmed(&mut self) {
        let frame = self.next_frame_id;
        let Self {
            prewarm,
            pacer,
            clock,
            ..
        } = self;
        if let Some(prewarm) = prewarm {
            prewarm.park(frame, || pacer.prewarm(stamp_ns(clock.now())));
        }
        // The park dropped the link's mark.
        #[cfg(feature = "metrics")]
        {
            self.start_marked = false;
        }
    }

    /// Tell the pacer whether this window wakes the GPU before its frames
    /// (F-841 D1, D5): it has a pre-warm, its window allows one, and the
    /// system is not in Low Power Mode. Set on a change of any, never by
    /// a display. Switched off, an armed frame is told warm from here.
    fn sync_prewarm(&mut self) {
        let allowed = self.prewarm.is_some()
            && self.gpu_prewarm == GpuPrewarm::On
            && !self.activity.low_power;
        if allowed != self.prewarm_allowed {
            self.prewarm_allowed = allowed;
            self.pacer.set_prewarm(allowed, stamp_ns(self.clock.now()));
            if !allowed {
                self.disarm_prewarm();
            }
        }
    }

    /// End the loop: stop the link, drop a held drawable, give a paced
    /// core the pacer's last state, tell the core. Returns the core.
    pub fn finish(mut self) -> U {
        self.link.stop();
        self.presenter.drop_acquired();
        if self.paced() {
            self.core.paced(None, &self.pacer, None);
        }
        self.core.finish();
        self.core
    }

    /// The pacer times the frames: the window has a display with a period.
    fn paced(&self) -> bool {
        self.pacer
            .display()
            .is_some_and(|display| display.period_ns > 0)
    }

    /// The window is on `display`: the pacer follows it (a new display or
    /// rate resets its grid), the layer is configured with its drawables
    /// (full screen, three: [`crate::app::rest_drawables`]),
    /// and the scheduler's period, the link's, and the presented depth and
    /// reserve follow it too; the scheduler's slots are unconfirmed until
    /// the link ticks again (one that reports no period too: its grid is
    /// unknown). The core is told nothing: a wake it parked on
    /// is a present deadline the loop solves again on this iteration, on the
    /// pacer's first plan there or on the scheduler's slots (F-446; it
    /// replaces F-629's and F-635's grid reset). The same display at a period
    /// within the scheduler's T/1024 hold (the link's interval against the
    /// screen's) is the same rate: nothing changes.
    fn follow(&mut self, display: PaceDisplay) {
        if self.pacer.display().is_some_and(|now| {
            now.id == display.id
                && now.kind == display.kind
                && now.period_ns.abs_diff(display.period_ns) <= now.period_ns / 1024
        }) {
            return;
        }
        let steady = self.pacer.follow(display);
        let drawables = self
            .rest
            .follow(steady, Duration::from_nanos(display.period_ns));
        self.presenter.set_drawables(drawables);
        self.scheduler.display_changed();
        if display.period_ns > 0 {
            let period = Duration::from_nanos(display.period_ns);
            // Paced from here, on a quiet link: the scheduler's last tick
            // no longer carries the periods, this reading does (F-666).
            self.scheduler.link_detached();
            self.scheduler.observe(SchedulerEvent::Period(period));
            self.link.set_period(period);
        }
        self.presented.restart();
    }

    /// Drain a bounded, coalesced batch of window events. `false` when every
    /// sender dropped (the window closed).
    ///
    /// Out of line: an iteration with no `EVENT` bit never comes here, and
    /// inlined into [`Self::iterate`] the batch's code (every event's
    /// arms and drop glue, an app event's string and path list among them)
    /// cost the idle iteration instructions it never runs.
    #[allow(
        clippy::iter_with_drain,
        reason = "`drain(..)` keeps the batch's storage for the next batch; \
                  `into_iter()` would free it and the next batch would allocate"
    )]
    #[inline(never)]
    fn drain_events(&mut self, now: Instant) -> bool {
        let first = match self.events.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        };
        let mut drain =
            CoalescedWindowEventDrain::with_output(std::mem::take(&mut self.event_batch));
        drain.push(first);
        let mut drained = 1;
        while drained < MAX_EVENTS_PER_FRAME {
            match self.events.try_recv() {
                Ok(event) => {
                    drain.push(event);
                    drained += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The last sender's `EVENT` bit was taken with this
                    // batch's: set it again, so the next wait returns at
                    // once and the next iteration sees the disconnect.
                    self.wake.signal(WakeReason::EVENT);
                    break;
                }
            }
        }
        if drained == MAX_EVENTS_PER_FRAME
            && (!self.events.is_empty() || self.events.is_disconnected())
        {
            // The budget left events queued: wake the next iteration.
            self.wake.signal(WakeReason::EVENT);
        }
        let (mut events, _stats) = drain.finish();
        for event in events.drain(..) {
            self.process_event(&event, now);
        }
        self.event_batch = events;
        true
    }

    /// Tell the core and the scheduler what one event means.
    fn process_event(&mut self, event: &WindowEvent, now: Instant) {
        let changed = self.core.event(event, now);
        match event {
            WindowEvent::Resized { geometry } | WindowEvent::ScaleFactorChanged { geometry } => {
                let (width, height) = geometry.physical_size();
                self.presenter.resize(width, height);
                self.scheduler.observe(SchedulerEvent::Geometry);
            }
            WindowEvent::RedrawRequested => self.demand(Lane::Paint),
            WindowEvent::Occluded { occluded } => {
                if self.activity.occluded == *occluded {
                    return;
                }
                self.set_activity(ActivityState {
                    occluded: *occluded,
                    ..self.activity
                });
                if !*occluded {
                    // The swapchain's back buffer is stale: a geometry
                    // frame repaints it.
                    self.scheduler.observe(SchedulerEvent::Geometry);
                }
            }
            // The app's handlers ran in the core's `event`: a frame only
            // for what they left the phases (a covered window takes it as
            // an ingest, with no frame). An input setting asks for none of
            // its own: only input it dispatched first may. New locale facts
            // ask for one only when a node reads what changed.
            WindowEvent::ThemeChanged { .. }
            | WindowEvent::App(_)
            | WindowEvent::InputPreferencesChanged(_)
            | WindowEvent::LocaleChanged(_)
            | WindowEvent::AppActiveChanged { .. } => {
                if changed {
                    self.demand(Lane::Rebuild);
                }
            }
            WindowEvent::SystemPreferencesChanged {
                reduce_motion,
                low_power,
            } => {
                // The scheduler keeps the flags, and paces on neither: only
                // the core's answer asks for a frame.
                self.activity = ActivityState {
                    reduce_motion: *reduce_motion,
                    low_power: *low_power,
                    ..self.activity
                };
                self.scheduler
                    .observe(SchedulerEvent::Activity(self.activity));
                self.sync_prewarm();
                if changed {
                    self.demand(Lane::Rebuild);
                }
            }
            WindowEvent::FrameIntervalChanged { interval } => {
                let period_ns = u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX);
                match self.pacer.display() {
                    // Another refresh rate is another display, or a mode
                    // change on this one: the pacer's grid belongs to the
                    // old one (`follow` holds a rate within T/1024). A zero
                    // interval means the display reports no period: the
                    // loop leaves the pacer for the scheduler's slots, as on
                    // a display with none, rather than keep pacing the last
                    // period's grid, whose stale vsyncs a paced present
                    // would miss (as ruled for F-650).
                    Some(display) => self.follow(PaceDisplay {
                        period_ns,
                        ..display
                    }),
                    // So do the depth and the reserve learned so far. A
                    // parked wake is solved again on the new slots this
                    // iteration (F-446); while the link ticks the reading
                    // waits for the tick that carries it (F-650). A zero
                    // interval is no reading (no period, as on the pacer's
                    // arm): the slots keep their period and phase.
                    None if interval.is_zero() => {}
                    None => {
                        self.scheduler.observe(SchedulerEvent::Period(*interval));
                        self.link.set_period(*interval);
                        self.presented.restart();
                    }
                }
            }
            WindowEvent::DisplayChanged {
                display,
                max_drawable_px,
            } => {
                self.max_drawable_px = *max_drawable_px;
                self.follow(*display);
            }
            WindowEvent::PresentationChanged { presentation } => {
                let full_screen = *presentation == WindowPresentation::Fullscreen;
                if let Some(drawables) = self.rest.set_full_screen(full_screen) {
                    self.presenter.set_drawables(drawables);
                }
                // Full screen is another surface: the pacer keeps its
                // GPU-end margin (ADR-050) and its lowest floor (F-708) per
                // path.
                self.pacer.set_path(PacePath {
                    full_screen,
                    ..PacePath::WINDOWED
                });
            }
            WindowEvent::Input(input) => {
                match input {
                    InputEvent::WindowFocusGained { .. } => self.set_key(true),
                    InputEvent::WindowFocusLost { .. } => self.set_key(false),
                    _ => {}
                }
                let pointer = matches!(
                    input,
                    InputEvent::MouseMoved { .. }
                        | InputEvent::MouseLeft { .. }
                        | InputEvent::WindowPointerEntered { .. }
                );
                let timestamp = input.timestamp();
                self.input(timestamp.instant, timestamp.received, pointer);
            }
            WindowEvent::PointerSignal(signal) => {
                let timestamp = signal.timestamp();
                self.input(timestamp.instant, timestamp.received, true);
            }
            WindowEvent::WheelSequence(sequence) => {
                let timestamp = sequence.timestamp();
                self.input(timestamp.instant, timestamp.received, true);
            }
        }
        self.sync_background();
    }

    /// Hand a runtime background colour the core changed to the surface
    /// (`F-219`): nothing when the core keeps
    /// [`UiCore::take_background`]'s default.
    #[inline]
    fn sync_background(&mut self) {
        if let Some(color) = self.core.take_background() {
            self.presenter.set_background(color);
        }
    }

    /// Input the OS saw at `at` and the main thread received at `received`.
    fn input(&mut self, at: Instant, received: Instant, pointer: bool) {
        self.scheduler.observe(SchedulerEvent::Input {
            at,
            received,
            pointer,
        });
    }

    /// The window became key, or stopped being key.
    fn set_key(&mut self, key: bool) {
        self.set_activity(ActivityState {
            key,
            ..self.activity
        });
    }

    /// Update the activity state; a change asks for one produce attempt.
    fn set_activity(&mut self, activity: ActivityState) {
        let changed = activity != self.activity;
        self.activity = activity;
        if activity.occluded {
            // Occlusion hands recovery to the un-occlude repaint (H-3).
            self.retry.reset();
        }
        self.scheduler.observe(SchedulerEvent::Activity(activity));
        self.sync_prewarm();
        if changed {
            self.demand(Lane::Paint);
        }
    }

    /// Content demand for `lane`.
    fn demand(&mut self, lane: Lane) {
        let mut demand = FrameDemand::EMPTY;
        demand.insert(lane);
        self.scheduler.observe(SchedulerEvent::Demand(demand));
    }

    /// Drain the wake bits into scheduler events.
    fn observe_wake(&mut self) {
        let reasons = self.wake.take();
        if reasons.is_empty() {
            return;
        }
        // Only the armed deadline's own wake clears it: one armed earlier
        // can come due after a take and before its `arm` replaced it.
        if reasons.contains(WakeReason::DEADLINE)
            && let Some(fired) = self.wake.take_deadline()
            && self.armed.is_some_and(|(at, _)| at == fired)
        {
            self.armed = None;
        }
        // A paced loop takes no tick (its link is quiet and times nothing):
        // one the slots' link stored before the wake slot went quiet would
        // mark the link the display change detached as ticking again, with
        // the old display's periods (F-666). The take still drops it.
        if reasons.contains(WakeReason::LINK)
            && let Some(tick) = self.wake.take_link()
            && !self.paced()
        {
            self.scheduler.observe(SchedulerEvent::Link(tick));
        }
        let lanes = reasons.lanes();
        if !lanes.is_empty() {
            self.scheduler.observe(SchedulerEvent::Demand(lanes));
        }
        if reasons.contains(WakeReason::WAITING) {
            self.scheduler.observe(SchedulerEvent::FeedWaiting);
        }
        if reasons.contains(WakeReason::FILLING) {
            self.scheduler.observe(SchedulerEvent::InboxFilling);
        }
    }

    /// Build, acquire, encode and present one frame; a paced one (`pace`)
    /// has its present call held to the pacer's instant, and its call or
    /// its failure goes back to the pacer. A background colour the build
    /// changed reaches the surface's layer after the present call, off the
    /// frame's path, whether the frame presented or not.
    fn produce(
        &mut self,
        produce: &Produce,
        now: Instant,
        pace: Option<PaceStart>,
        held: &HeldWakes,
    ) {
        let called_ns = self.produce_frame(produce, now, pace, held);
        #[cfg(feature = "metrics")]
        debug_assert!(held.has_ended(), "a frame returned with no end");
        self.arm_prewarm(called_ns, now);
        self.sync_background();
    }

    /// The frame's encode and present call. Once the call is made, what the
    /// hold did not wake goes out (F-497), before the frame's bookkeeping.
    /// With `metrics` it names the frame's end: presented, or its call
    /// failed (F-584).
    fn present_call(
        &mut self,
        frame_id: u64,
        call_at: Option<Instant>,
        held: &HeldWakes,
    ) -> Result<Presentation, SlotOutcome> {
        let core = &mut self.core;
        let presented = self
            .presenter
            .present(Some(frame_id), call_at, |target| core.encode(target));
        if presented.is_ok() {
            held.flush();
        }
        #[cfg(feature = "metrics")]
        held.ended(if presented.is_ok() {
            wake_defer::Exit::Presented
        } else {
            wake_defer::Exit::PresentFailed
        });
        presented
    }

    /// With `metrics` (F-961): the frame starting at `now` takes the start
    /// the loop waited for, so no later frame reads it, and records it when
    /// it is `paced` and started at or after it; one started before it
    /// (planned again sooner) records none.
    #[cfg(feature = "metrics")]
    fn take_waited_start(&mut self, record: &mut FrameTimings, paced: bool, now: Instant) {
        if let Some(waited) = self.waited_start.take()
            && paced
            && waited <= now
        {
            record.start_waited_ns = stamp_ns(waited);
        }
    }

    /// [`Self::produce`]'s frame. A paced frame that presented returns its
    /// present call's stamp.
    fn produce_frame(
        &mut self,
        produce: &Produce,
        now: Instant,
        pace: Option<PaceStart>,
        held: &HeldWakes,
    ) -> Option<u64> {
        let frame_id = self.next_frame_id;
        self.next_frame_id += 1;
        let mut info = produce.info;
        let mut record = FrameTimings::new(frame_id);
        if let Some(pace) = pace {
            // Read when the pacer reads its presented time (F-451).
            (record.pace, record.glass_ns) = (PaceSample::Unread, pace.glass_ns);
        }
        record.set_stamp(FrameStage::ProduceStart, now);
        #[cfg(feature = "metrics")]
        self.take_waited_start(&mut record, pace.is_some(), now);
        record.set_link(info.begin, info.target, info.native_period);
        record.slot_index = info.slot.0;
        // Why the scheduler asked for it, which a readout tells an
        // animation's step from content and input by (F-671).
        record.kind = Some(info.kind);
        record.set_latch(produce.latch);
        let context = FrameContext {
            frame_id,
            produce: *produce,
            pace,
        };
        let built = self.core.build(&context);
        record.render_outcome = built.render_outcome;
        if !built.present {
            // The pacer's target goes unused, and is not planned again.
            self.pacer.abandon();
            #[cfg(feature = "metrics")]
            held.ended(wake_defer::Exit::Clean);
            // A clean frame reports no `Completed`: the scheduler counts it
            // as published, so it keeps its slot and cannot spin.
            return None;
        }
        let published = self.clock.now();
        record.set_stamp(FrameStage::Published, published);
        let ui = published.saturating_duration_since(now);
        self.cost_join.note_ui(frame_id, ui);
        self.scheduler.observe(SchedulerEvent::Completed {
            published: Some(frame_id),
        });
        self.wait_prewarm_commit();
        if let Err(outcome) = self.presenter.acquire() {
            #[cfg(feature = "metrics")]
            held.ended(wake_defer::Exit::AcquireFailed);
            self.skipped(frame_id, outcome, &mut record);
            return None;
        }
        let acquired = self.clock.now();
        record.set_stamp(FrameStage::Acquired, acquired);
        // A drawable held past the planned call (a miss held both): the
        // pacer moves the frame to the next target it can make, rather than
        // call it late into the next latch (kui-frame's pacing rule 7). The
        // acquire's own wait, from `published`, tells a held drawable from a
        // build that overran.
        let pace = pace.map(|planned| {
            self.acquired_paced(frame_id, (published, acquired), &mut info, &mut record)
                .unwrap_or(planned)
        });
        let call_at = pace.and_then(|pace| instant_from_stamp_ns(pace.call_ns));
        let presentation = match self.present_call(frame_id, call_at, held) {
            Ok(presentation) => presentation,
            Err(outcome) => {
                self.skipped(frame_id, outcome, &mut record);
                return None;
            }
        };
        if let Some(index) = self.presenter.take_submission() {
            self.core.submitted(frame_id, index);
        }
        record.set_stamp(FrameStage::Encoded, presentation.encoded);
        record.set_stamp(FrameStage::Submitted, presentation.submitted);
        record.set_stamp(FrameStage::PresentCalled, presentation.present_called);
        record.outcome = FrameOutcome::Submitted;
        record.set_presented_lower_bound();
        let (rise, called_ns) = if pace.is_some() {
            self.paced_present_called(frame_id, &presentation, now)
        } else {
            (None, None)
        };
        // Each earlier frame whose GPU end this present found: the pacer
        // plans the next frame from their G-times (ADR-050).
        if self.paced() {
            for done in self.presenter.gpu_done() {
                let gpu_ns = u64::try_from(done.cost.as_nanos()).unwrap_or(u64::MAX);
                self.pacer.on_gpu_time(done.frame_id, gpu_ns);
            }
        }
        // A present succeeded: the screen is current, so a retry still owed
        // is moot and the failure run is over (H-3).
        self.retry.reset();
        self.mark_presented();
        let called = presentation.present_called;
        let render_cost = RenderCost {
            render: called.saturating_duration_since(acquired),
            present_call: called.saturating_duration_since(presentation.submitted),
        };
        let term = gpu_term(presentation.gpu_cost, self.scheduler.budgets().gpu);
        let joined = self
            .cost_join
            .note_render(frame_id, Some(render_cost), term);
        self.scheduler.observe(SchedulerEvent::Presented(Presented {
            frame_id,
            at: presentation.present_called,
            exact: false,
            render_cost: Some(render_cost),
        }));
        self.feed_joined(joined);
        if let Some(newest) = presentation.gpu_newest {
            let cap = self.scheduler.config().period;
            let joined = self.cost_join.note_gpu(newest.frame_id, newest.cost, cap);
            self.feed_joined(joined);
        }
        if let Some(drawable_id) = presentation.drawable_id {
            self.presented.note(
                frame_id,
                drawable_id,
                &info,
                presentation.present_called,
                self.presenter.frame_latency(),
                self.pacer.display().map_or(0, |display| display.id),
            );
        }
        self.core.presented_call(&record);
        #[cfg(feature = "metrics")]
        if let Some(timings) = &self.timings {
            timings.commit_frame_with_gpu(record, self.presenter.gpu_done());
        }
        // The burst's eighth present call: the display's drawables come
        // back, after the call and before the next frame is planned (no
        // drawable is held here).
        if let Some(drawables) = rise {
            self.presenter.set_drawables(drawables);
        }
        called_ns
    }

    /// Paced frame `frame_id` asked for its drawable and got it at
    /// `(asked, acquired)`: the pacer's move, if it moved the frame (pacing
    /// rule 7). The core is told, and the frame's `info` and timing `record`
    /// read the moved target.
    fn acquired_paced(
        &mut self,
        frame_id: u64,
        (asked, acquired): (Instant, Instant),
        info: &mut kui_frame::FrameInfo,
        record: &mut FrameTimings,
    ) -> Option<PaceStart> {
        let moved = self
            .pacer
            .on_acquired(stamp_ns(asked), stamp_ns(acquired))?;
        if let (Some(target), Some(call)) = (
            instant_from_stamp_ns(moved.target_ns),
            instant_from_stamp_ns(moved.call_ns),
        ) {
            info.begin = target
                .checked_sub(Duration::from_nanos(moved.period_ns))
                .unwrap_or(info.begin);
            info.target = target;
            info.deadline = call;
            record.set_link(info.begin, info.target, info.native_period);
            // The moved estimate: the frame sampled at the unmoved one.
            record.glass_ns = moved.glass_ns;
        }
        self.core.replanned(frame_id, moved);
        Some(moved)
    }

    /// A frame built but not presented. Its pacer target goes unused.
    fn skipped(&mut self, frame_id: u64, outcome: SlotOutcome, record: &mut FrameTimings) {
        self.pacer.abandon();
        record.outcome = if outcome == SlotOutcome::Occluded {
            FrameOutcome::SkippedOccluded
        } else {
            FrameOutcome::SkippedTransient
        };
        self.core.skipped(frame_id, outcome);
        // Before the first present, an acquire can still find the window
        // occluded: the loop produces the first frame only after the host
        // relayed the window's visible report, but the window can be
        // covered again before the acquire, and nothing else would
        // re-produce the frame. (wgpu-hal 30 refused every acquire while
        // the window was not visible; wgpu-hal 31 refuses only a window
        // that was visible and is covered now, so before the window's
        // first visible report it hands a drawable over.)
        let retry =
            outcome.is_transient() || (outcome == SlotOutcome::Occluded && !self.presented_any);
        // A window known to be covered owes no re-produce: its un-occlusion
        // repaints.
        if retry && !self.activity.occluded {
            let now = self.clock.now();
            let period = self.scheduler.config().period;
            if self.presented_any {
                self.retry.fail(now, period);
            } else {
                self.retry.fail_first_frame(now, period);
            }
        }
        #[cfg(feature = "metrics")]
        if let Some(timings) = &self.timings {
            timings.commit_frame(*record);
        }
    }

    /// Feed a frame the join completed to the late latch's estimator.
    fn feed_joined(&mut self, joined: Option<JoinedCosts>) {
        if let Some(joined) = joined {
            self.scheduler.observe(SchedulerEvent::StageCosts {
                u: joined.ui,
                r: joined.render,
                g: joined.gpu,
            });
        }
    }

    /// Join every presented reading that arrived to its frame; feed the
    /// newest exact one, and a new learned reserve, to the scheduler. The
    /// burst's timed read, once due at `now`, is spent.
    fn settle_presented(&mut self, now: Instant) {
        let paced = self.paced();
        let Self {
            presenter,
            presented,
            core,
            scheduler,
            pacer,
            ..
        } = self;
        #[cfg(feature = "metrics")]
        let timings = self.timings.as_deref();
        presenter.drain_presented(|reading| {
            if reading.discarded {
                return;
            }
            let Some(frame_id) = presented.take(reading, scheduler, !paced) else {
                return;
            };
            core.presented(frame_id, reading.at);
            let read = if paced {
                let read = pacer.on_reading(frame_id, reading.at.map(stamp_ns));
                core.paced(Some(frame_id), pacer, read);
                read
            } else {
                None
            };
            #[cfg(not(feature = "metrics"))]
            let _ = read;
            #[cfg(feature = "metrics")]
            if let Some(timings) = timings {
                use kui_frame::timings::DrawableReading;
                let drawable = reading.at.map_or(DrawableReading::Missing, |at| {
                    DrawableReading::Presented(stamp_ns(at))
                });
                // The pacer's reading, under the same lock (F-451).
                let pace = read.as_ref().map(PaceSample::read);
                if let Some(record) = timings.ring().amend_presented(frame_id, drawable, pace) {
                    timings.note_presented_glass(&record);
                }
            }
        });
        if let Some(reserve) = self.presented.settle(now) {
            self.scheduler
                .observe(SchedulerEvent::LatchReserve(reserve));
        }
    }

    /// Arm the deadline on the link thread, as paced frame `start`'s start
    /// if it is one's; re-arming replaces it there.
    #[inline]
    fn arm(&mut self, at: Instant, start: Option<u64>) {
        if self.armed != Some((at, start)) {
            match start {
                Some(frame) => self.link.arm_frame_start(at, frame),
                None => self.link.arm_deadline(at),
            }
            self.armed = Some((at, start));
        }
    }

    /// Drop the deadline armed on the link.
    fn disarm(&mut self) {
        if self.armed.take().is_some() {
            self.link.disarm_deadline();
        }
        // Whether or not a deadline was armed: one that fired and found
        // nothing to do left its pre-warm committed for a start gone.
        self.cool_prewarm();
    }

    /// Start or stop the link: on the scheduler's slots as the scheduler
    /// wants it; under the pacer while a frame is due or a presented frame
    /// waits for its timed read, so the display link asks for its rate
    /// while frames flow and stops after a burst's last reading. Its ticks
    /// wake the loop only while it runs for the slots: the pacer
    /// times its frames without them, and a stopped link's ticks are
    /// strays. The wake is turned on before a start, so the first tick
    /// wakes, and off after a stop. When the paced step has just parked
    /// with no frame due at `now` ([`Self::none_due`]), the frame's start
    /// is not solved again (F-721).
    fn sync_link(&mut self, now: Instant) {
        let paced = self.paced();
        let want = if paced {
            // The paced step ran in this iteration unless the window is
            // covered, so `none_due` is read after that check (F-721).
            debug_assert!(
                self.activity.occluded
                    || !self.none_due
                    || self.paced_start(now).is_none_or(|(due, _)| due > now),
                "the paced step parked with a frame due"
            );
            !self.activity.occluded
                && ((!self.none_due && self.paced_start(now).is_some_and(|(due, _)| due <= now))
                    || self.presented.reading_due().is_some())
        } else {
            self.scheduler.wants_link()
        };
        let quiet = paced || !want;
        if want != self.link_running {
            if want {
                self.set_link_quiet(quiet);
                self.link.start();
            } else {
                self.link.stop();
            }
            self.link_running = want;
        }
        self.set_link_quiet(quiet);
    }

    /// Set the wake slot's quiet-link flag when it changes.
    fn set_link_quiet(&mut self, quiet: bool) {
        if quiet != self.link_quiet {
            self.wake.set_link_quiet(quiet);
            self.link_quiet = quiet;
        }
    }
}

/// The GPU's time assumed for a frame when nothing was measured yet: an
/// estimate for a real frame, well under the GPU budget from 60 to 240 Hz.
const UNMEASURED_GPU_COST: Duration = Duration::from_micros(500);

/// How much before a present deadline's start the loop wakes when a rest's
/// drawable drop is due, to configure it outside the frame's lead (F-446):
/// the drops before a build ran 0.120-0.124 ms at p50, at most 0.135 ms
/// (`rest_drawables`).
const REST_CONFIGURE_ALLOWANCE: Duration = Duration::from_micros(250);

/// Whether the window's previous frame, `last` its submit on the stamp
/// clock and whether it started without a pre-warm, is predicted still on
/// the GPU `within` before `at_ns` ([`WindowLoop::gpu_busy_at`]).
#[inline]
fn gpu_busy(pacer: &Pacer, last: (u64, bool), at_ns: u64, within: Duration) -> bool {
    let (submit_ns, unwarmed) = last;
    let within_ns = u64::try_from(within.as_nanos()).unwrap_or(u64::MAX);
    let gpu = if unwarmed && pacer.prewarm(at_ns) {
        pacer.unwarmed_gpu_prediction()
    } else {
        pacer.gpu_prediction()
    };
    gpu.is_some_and(|gpu_ns| submit_ns.saturating_add(gpu_ns).saturating_add(within_ns) >= at_ns)
}

/// Where the late latch takes a presented frame's GPU term g from
/// (G-time), by the sample at its present.
/// - A fresh ring: the frame's own measured GPU time, which arrives one to
///   four frames later; the join caps it at one period.
/// - A stale ring (an entry waiting without a sample): the GPU budget.
/// - Nothing measured: [`UNMEASURED_GPU_COST`], never above the budget.
fn gpu_term(sample: GpuCostSample, budget: Duration) -> GpuTerm {
    match sample {
        GpuCostSample::Fresh(_) => GpuTerm::Measured,
        GpuCostSample::Stale => GpuTerm::Fixed(budget),
        GpuCostSample::Unmeasured => GpuTerm::Fixed(UNMEASURED_GPU_COST.min(budget)),
    }
}

/// A work sample above this many times the window's median is a spike.
const WORK_SPIKE_RATIO: u64 = 4;

/// Spikes in a row that make a real cost step; a shorter run is a stall.
const WORK_STEP_RUN: usize = 4;

/// The pacer's work estimate: the nearest-rank p95 of the last
/// [`STAGE_COST_WINDOW`] paced frames' start to readiness for the present
/// call, the seed until [`MIN_STAGE_COST_SAMPLES`] exist.
///
/// The pacer starts a frame this long before its call, and the frame holds
/// its call for whatever it did not use: each ms over is a ms of input
/// latency on every frame. So a run of fewer than [`WORK_STEP_RUN`] samples
/// above [`WORK_SPIKE_RATIO`] times the window's median (a stall: the
/// smoke runs' came as one to three slow frames; the window's first build)
/// is left out of the p95, and a stall moves no later frame. A run of
/// [`WORK_STEP_RUN`] or more is a real cost step (a heavier scene): all of
/// it counts, so the estimate takes the step at its fourth slow frame,
/// which in a full window is where the p95 of 64 would move anyway; in the
/// first 20 to 40 frames that is two frames later than a plain p95. A
/// spike that repeats every 3 to 16 frames, in runs under four, is left
/// out every time, and those frames call late while it lasts. Cost per
/// sample: an insert into the window's sorted copy (a binary search and a
/// shift of at most 64 integers); when a sample is above the spike limit,
/// also a copy and a sort of at most 64 on the stack; no allocation.
#[derive(Clone, Debug)]
struct WorkEstimate {
    window: SortedWindow<STAGE_COST_WINDOW>,
    seed: Duration,
    p95: Duration,
}

impl WorkEstimate {
    const fn new(seed: Duration) -> Self {
        Self {
            window: SortedWindow::new(),
            seed,
            p95: seed,
        }
    }

    const fn p95(&self) -> Duration {
        self.p95
    }

    fn record(&mut self, work: Duration) {
        self.window
            .push(u64::try_from(work.as_nanos()).unwrap_or(u64::MAX));
        self.p95 = self.estimate().unwrap_or(self.seed);
    }

    /// The p95 of the window without its stalls; `None` while seeded.
    fn estimate(&self) -> Option<Duration> {
        let len = self.window.len();
        if len < MIN_STAGE_COST_SAMPLES {
            return None;
        }
        // Nearest rank: the ceil(0.95 n)-th smallest.
        let rank = |n: usize| (95 * n).div_ceil(100).max(1);
        let limit = self.window.nth(len / 2).saturating_mul(WORK_SPIKE_RATIO);
        // No sample above the limit (the common case): none is left out,
        // and the window's own order gives the p95.
        if self.window.nth(len - 1) <= limit {
            return Some(Duration::from_nanos(self.window.nth(rank(len) - 1)));
        }
        let mut ordered = [0_u64; STAGE_COST_WINDOW];
        for (slot, sample) in ordered.iter_mut().zip(self.window.oldest_first()) {
            *slot = sample;
        }
        let mut kept = [0_u64; STAGE_COST_WINDOW];
        let (mut n, mut i) = (0, 0);
        while i < len {
            let spike = ordered[i] > limit;
            let run = ordered[i..len]
                .iter()
                .take_while(|sample| (**sample > limit) == spike)
                .count();
            if !spike || run >= WORK_STEP_RUN {
                kept[n..n + run].copy_from_slice(&ordered[i..i + run]);
                n += run;
            }
            i += run;
        }
        let kept = &mut kept[..n];
        kept.sort_unstable();
        // Half the window at least is at or under its median, so `n` is
        // never 0.
        kept.get(rank(n) - 1).map(|ns| Duration::from_nanos(*ns))
    }
}

/// Refreshes the loop waits, with frames still waiting for their presented
/// readings, before it reads them with no frame: a reading comes one to
/// three refreshes after its present.
const READING_WAIT_REFRESHES: u32 = 4;

/// Presented frames waiting for their drawables' readings, the display
/// depth they give, and the learned latch reserve m (L5,
/// [`kui_frame::ReserveController`]), kept per (display, frame latency).
/// The controller takes a key at its first exact reading, so a window with
/// none (no Metal layer) keeps the scheduler's m.
///
/// Cost per presented frame: one table write when it is noted; per
/// reading, a scan of the 16-entry table, a depth sample and one reserve
/// outcome. No lock, no allocation.
struct PresentedTimes {
    join: kui_frame::PresentedJoin,
    depth: kui_frame::DisplayDepth,
    /// Boxed, as the pacer's is: the controller's 4.7 KB or so stay out of
    /// the window loop's own struct, so that the fields after it stay
    /// closer to its start, where the loop builds fewer field addresses
    /// (measured on the timing check when it held 2.5 KB: host/idle_tick
    /// +1.6 % with it inline, +0.1 % boxed). Read only once armed, so a
    /// paced loop, which never arms it, never follows the pointer. One
    /// allocation, in [`Self::new`].
    reserve: Box<kui_frame::ReserveController>,
    key: kui_frame::ReserveKey,
    reserve_armed: bool,
    depth_estimate: Option<i64>,
    published_reserve: Option<Duration>,
    /// The newest frame noted, and the newest noted before the last
    /// restart: its reading, and every older one, belongs to the previous
    /// display, and joins its frame without feeding the depth or the
    /// reserve.
    newest_noted: u64,
    reset_at_frame: u64,
    /// The newest frame whose exact presented time went to the scheduler.
    newest_exact: u64,
    /// When the loop reads the readings with no frame: owed once per burst
    /// (a frame noted since the last timed read).
    reading_due: Option<Instant>,
}

impl PresentedTimes {
    fn new() -> Self {
        Self {
            join: kui_frame::PresentedJoin::new(),
            depth: kui_frame::DisplayDepth::new(),
            reserve: Box::new(kui_frame::ReserveController::new()),
            key: kui_frame::ReserveKey {
                display: 0,
                frame_latency: 0,
                path: kui_frame::PacePath::WINDOWED,
            },
            reserve_armed: false,
            depth_estimate: None,
            published_reserve: None,
            newest_noted: 0,
            reset_at_frame: 0,
            newest_exact: 0,
            reading_due: None,
        }
    }

    /// When the loop must wake to read the readings of frames that wait
    /// for them.
    fn reading_due(&self) -> Option<Instant> {
        self.reading_due.filter(|_| !self.join.is_empty())
    }

    /// The display changed: restart the depth, and have the reserve follow
    /// its key afresh at the next exact reading. Frames noted so far feed
    /// neither.
    fn restart(&mut self) {
        self.depth.reset();
        self.depth_estimate = None;
        self.reserve_armed = false;
        self.reset_at_frame = self.newest_noted;
    }

    /// Remember a presented frame's drawable, with the refresh it aimed at
    /// and its present call's return. A change of frame latency or of
    /// display (its system id, 0 when unknown) restarts the depth and the
    /// reserve under the new key.
    fn note(
        &mut self,
        frame_id: u64,
        drawable_id: u64,
        info: &kui_frame::FrameInfo,
        present_called: Instant,
        frame_latency: u32,
        display: u32,
    ) {
        let key = kui_frame::ReserveKey {
            display,
            frame_latency,
            path: kui_frame::PacePath::WINDOWED,
        };
        if key != self.key {
            self.key = key;
            self.restart();
        }
        self.newest_noted = frame_id;
        let period_ns = u64::try_from(info.native_period.as_nanos()).unwrap_or(u64::MAX);
        // Refreshes of the grid the frame presents on: the pacer's on a
        // paced frame, the slots' otherwise. Waited on an old display's
        // refreshes, a drop's first reading (120 -> 75 Hz) would come after
        // the wait (F-446).
        self.reading_due = Some(present_called + info.period * READING_WAIT_REFRESHES);
        let _given_up = self.join.note(kui_frame::PendingPresent {
            frame_id,
            drawable_id,
            target_ns: stamp_ns(info.target),
            period_ns,
            deadline_ns: stamp_ns(info.deadline),
            present_returned_ns: stamp_ns(present_called),
        });
    }

    /// Join one reading to its frame: feed the newest exact one to
    /// `scheduler`, and, when `learn` (the scheduler's slots time the
    /// frames, not the pacer), an exact one to the depth and the reserve.
    /// Returns the frame's id, or `None` for a drawable no frame waits for.
    fn take(
        &mut self,
        reading: DrawablePresented,
        scheduler: &mut FrameScheduler,
        learn: bool,
    ) -> Option<u64> {
        let pending = self.join.take(reading.drawable_id)?;
        let Some(at) = reading.at else {
            return Some(pending.frame_id);
        };
        if pending.frame_id > self.newest_exact {
            self.newest_exact = pending.frame_id;
            scheduler.observe(SchedulerEvent::Presented(Presented {
                frame_id: pending.frame_id,
                at,
                exact: true,
                render_cost: None,
            }));
        }
        if !learn || pending.frame_id <= self.reset_at_frame {
            return Some(pending.frame_id);
        }
        let presented_ns = stamp_ns(at);
        // Read once, for the depth and the reserve (F-340).
        let refreshes =
            kui_frame::refreshes_after_target(presented_ns, pending.target_ns, pending.period_ns);
        if let Some(refreshes) = refreshes {
            self.depth.sample(refreshes);
        }
        if !self.reserve_armed && pending.period_ns > 0 {
            self.reserve_armed = true;
            self.reserve
                .follow(self.key, Duration::from_nanos(pending.period_ns), None);
        }
        if self.reserve_armed
            && let Some(refreshes) = refreshes
        {
            self.reserve.observe_refreshes(
                &kui_frame::PresentedOutcome {
                    presented_ns,
                    exact: true,
                    target_ns: pending.target_ns,
                    deadline_ns: pending.deadline_ns,
                    present_returned_ns: pending.present_returned_ns,
                    period_ns: pending.period_ns,
                    gpu_end: None,
                },
                self.depth_estimate,
                refreshes,
            );
        }
        Some(pending.frame_id)
    }

    /// After a drain at `now`: refresh the depth estimate, end the burst's
    /// timed read once nothing waits or once it was taken (a reading that
    /// never comes costs one timed wake, not one per iteration), and return
    /// a new m to schedule with.
    fn settle(&mut self, now: Instant) -> Option<Duration> {
        self.depth_estimate = self.depth.estimate();
        if self.join.is_empty() || self.reading_due.is_some_and(|due| due <= now) {
            self.reading_due = None;
        }
        // The armed test first: a paced loop never arms the slot path's
        // reserve, and then never reads through its box.
        if !self.reserve_armed {
            return None;
        }
        let m = self.reserve.reserve_to_schedule()?;
        (self.published_reserve != Some(m)).then(|| {
            self.published_reserve = Some(m);
            m
        })
    }
}

/// The longest wait between two re-produce requests of one failure run,
/// in native periods (H-3). An estimate: a present failure that outlasts
/// it costs one extra frame per this many periods.
const RETRY_BACKOFF_CAP_SLOTS: u32 = 32;

/// A failure run ends after this many native periods without a failure
/// (an estimate).
const RETRY_FORGET_SLOTS: u32 = 64;

/// How long a window's first frame is retried every native period before
/// its failures back off as any other's: wgpu refuses a drawable until the
/// system reports the window visible, which took 12.5 ms for an opaque
/// window and about 158 ms for a transparent one (one machine, measured).
const FIRST_FRAME_FLAT_RETRY: Duration = Duration::from_millis(250);

/// When the re-produce a transient present failure owes is due (H-3).
///
/// The first failure of a run is retried at once; each further one waits
/// 1, 2, 4, 8, 16, then 32 native periods. A present or occlusion ends the
/// run, and so do 64 periods without a failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RetryBackoff {
    /// Failures in the current run.
    failures: u32,
    /// When the run's last failure arrived.
    last: Option<Instant>,
    /// When the owed re-produce is due, if one is owed.
    due: Option<Instant>,
    /// When the run's first failure of a window's first frame arrived.
    flat_since: Option<Instant>,
}

impl RetryBackoff {
    /// A transient failure arrived at `now`; `period` is the native period.
    /// Returns when the owed re-produce is due.
    fn fail(&mut self, now: Instant, period: Duration) -> Instant {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) >= period * RETRY_FORGET_SLOTS)
        {
            self.failures = 0;
        }
        let slots = match self.failures {
            0 => 0,
            n => (1_u32 << (n - 1).min(31)).min(RETRY_BACKOFF_CAP_SLOTS),
        };
        self.failures = self.failures.saturating_add(1);
        self.last = Some(now);
        let due = now + period * slots;
        let due = self.due.map_or(due, |owed| owed.min(due));
        self.due = Some(due);
        due
    }

    /// A failure of the window's first frame: retried at once, then one
    /// native period after each repeat, for [`FIRST_FRAME_FLAT_RETRY`] from
    /// the run's first such failure; after that, as [`Self::fail`].
    fn fail_first_frame(&mut self, now: Instant, period: Duration) -> Instant {
        let since = *self.flat_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= FIRST_FRAME_FLAT_RETRY {
            return self.fail(now, period);
        }
        let due = if self.last.is_some() {
            now + period
        } else {
            now
        };
        self.last = Some(now);
        let due = self.due.map_or(due, |owed| owed.min(due));
        self.due = Some(due);
        due
    }

    /// Whether the owed re-produce is due at `now`. It is owed once.
    fn take_due(&mut self, now: Instant) -> bool {
        if self.due.is_some_and(|due| due <= now) {
            self.due = None;
            return true;
        }
        false
    }

    /// When the owed re-produce is due, for the loop's deadline.
    const fn due(&self) -> Option<Instant> {
        self.due
    }

    /// A present succeeded, or the window was covered: nothing is owed.
    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kui_frame::counted;
    use kui_frame::link_thread::LinkControl;
    use kui_frame::{
        COVERED_INGEST_PERIOD, Clock, LinkSink, LinkTick, ManualClock, RefreshKind, SlotOutcome,
    };
    use parking_lot::Mutex;

    use super::*;
    use crate::app::stub_core::StubCore;
    use crate::event::{WindowEventTx, create_window_channel};
    use crate::graphics::prewarm::{PrewarmLatch, StartMarks, ticket_frame};
    use crate::graphics::{GpuCostSample, GpuDone};
    use crate::input::{EventTimestamp, FocusLossCause};

    const PERIOD: Duration = Duration::from_micros(8_333);

    /// The 165 Hz DELL: fixed and fast, three drawables.
    const DELL: PaceDisplay = PaceDisplay {
        id: 2,
        period_ns: 6_060_606,
        kind: RefreshKind::Fixed,
    };

    /// The 75 Hz LG: fixed, two drawables.
    const LG: PaceDisplay = PaceDisplay {
        id: 3,
        period_ns: 13_333_333,
        kind: RefreshKind::Fixed,
    };

    /// A stamp as an instant.
    fn at(ns: u64) -> Instant {
        instant_from_stamp_ns(ns).expect("a stamp")
    }

    /// What the loop asked of its link.
    #[derive(Debug, Default)]
    struct LinkLog {
        running: bool,
        starts: u32,
        stops: u32,
        armed: Option<Instant>,
        /// What names the armed deadline as a paced frame's start, if it is
        /// one's: the ticket, with a pre-warm.
        start: Option<u64>,
        /// Arms of either kind.
        arms: u32,
    }

    struct FakeLink(Arc<Mutex<LinkLog>>);

    impl LinkControl for FakeLink {
        fn start(&self) {
            let mut log = self.0.lock();
            log.running = true;
            log.starts += 1;
        }
        fn stop(&self) {
            let mut log = self.0.lock();
            log.running = false;
            log.stops += 1;
        }
        fn arm_deadline(&self, at: Instant) {
            let mut log = self.0.lock();
            log.armed = Some(at);
            log.start = None;
            log.arms += 1;
        }
        fn arm_frame_start(&self, at: Instant, frame: u64) {
            let mut log = self.0.lock();
            log.armed = Some(at);
            log.start = Some(frame);
            log.arms += 1;
        }
        fn disarm_deadline(&self) {
            let mut log = self.0.lock();
            log.armed = None;
            log.start = None;
        }
        fn set_period(&self, _period: Duration) {}
    }

    /// A surface whose drawables are numbered from 1 and whose steps read
    /// the test's clock. `fail` makes the next acquires fail; each of the
    /// next `slow_acquires` acquires blocks a period and a half, as Fifo's
    /// does when both drawables are queued, so the frame outlasts its slot.
    /// A paced frame's present call is held to its instant: the clock moves
    /// there, after `sentinel` (the GPU-end ring's take or commit, before
    /// the hold).
    /// `calls` holds each present's instant, `drawables` each count the
    /// loop configured (each configure takes `configure`, and `configured`
    /// holds how many presents came before it), `leads` each paced frame's
    /// start to its call and its own work (start to ready; the steps before
    /// the submit take no time). `gpu_done` is what the next present's poll
    /// finds done.
    struct FakePresenter {
        clock: Arc<ManualClock>,
        next_drawable: u64,
        fail: Vec<SlotOutcome>,
        slow_acquires: u32,
        sentinel: Duration,
        configure: Duration,
        configured: Vec<usize>,
        leads: Vec<(Duration, Duration)>,
        presented: Vec<u64>,
        readings: Vec<DrawablePresented>,
        calls: Vec<Option<Instant>>,
        drawables: Vec<u32>,
        gpu_done: GpuDone,
        /// What the last present's poll found done.
        gpu_done_now: GpuDone,
        /// Each present's submit, in present order (beside `presented`).
        submits: Vec<Instant>,
        /// A pre-warm latch and a ticket, and whether that one's commit had
        /// ended at each acquire (F-841 D8).
        ended_at_acquire: Option<(Arc<PrewarmLatch>, u64, Vec<bool>)>,
    }

    impl Present for FakePresenter {
        type Target = ();

        fn acquire(&mut self) -> Result<(), SlotOutcome> {
            if let Some((latch, ticket, seen)) = &mut self.ended_at_acquire {
                seen.push(latch.ended_warm(*ticket));
            }
            if self.slow_acquires > 0 {
                self.slow_acquires -= 1;
                self.clock.advance(PERIOD + PERIOD / 2);
            }
            match self.fail.pop() {
                Some(outcome) => Err(outcome),
                None => Ok(()),
            }
        }

        fn present(
            &mut self,
            frame_id: Option<u64>,
            call_at: Option<Instant>,
            encode: impl FnOnce(&mut ()),
        ) -> Result<Presentation, SlotOutcome> {
            encode(&mut ());
            self.gpu_done_now = std::mem::take(&mut self.gpu_done);
            let submitted = self.clock.now();
            self.submits.push(submitted);
            let mut ready = submitted;
            if let Some(call) = call_at {
                self.clock.advance(self.sentinel);
                ready = self.clock.now();
                self.leads
                    .push((call.saturating_duration_since(submitted), ready - submitted));
                self.clock.set(call.max(ready));
            }
            self.calls.push(call_at);
            let at = self.clock.now();
            self.presented.push(frame_id.unwrap_or(0));
            let drawable_id = self.next_drawable;
            self.next_drawable += 1;
            Ok(Presentation {
                encoded: submitted,
                submitted,
                ready,
                present_called: at,
                drawable_id: Some(drawable_id),
                gpu_cost: GpuCostSample::Unmeasured,
                gpu_newest: None,
            })
        }

        fn drop_acquired(&mut self) {}

        fn resize(&mut self, _width: u32, _height: u32) {}

        fn set_drawables(&mut self, drawables: u32) {
            self.drawables.push(drawables);
            self.configured.push(self.presented.len());
            self.clock.advance(self.configure);
        }

        fn frame_latency(&self) -> u32 {
            1
        }

        fn gpu_done(&self) -> &[FrameGpuCost] {
            self.gpu_done_now.costs()
        }

        fn drain_presented(&mut self, mut each: impl FnMut(DrawablePresented)) {
            for reading in self.readings.drain(..) {
                each(reading);
            }
        }
    }

    struct Rig {
        clock: Arc<ManualClock>,
        link: Arc<Mutex<LinkLog>>,
        events: WindowEventTx,
        wake: Arc<WakeSlot>,
        window_loop: WindowLoop<StubCore, FakePresenter>,
    }

    impl Rig {
        fn new(occluded: bool) -> Self {
            Self::with(occluded, None, |window_loop| window_loop)
        }

        /// A visible window on `display`: its frames are paced.
        fn paced(display: PaceDisplay) -> Self {
            Self::with(false, Some(display), |window_loop| window_loop)
        }

        /// A rig whose loop `wrap` finishes making (`with_timings`).
        fn with(
            occluded: bool,
            display: Option<PaceDisplay>,
            wrap: impl FnOnce(
                WindowLoop<StubCore, FakePresenter>,
            ) -> WindowLoop<StubCore, FakePresenter>,
        ) -> Self {
            // The pacer's stamps count from the epoch: take it first.
            kui_frame::timings::timing_epoch();
            let clock = Arc::new(ManualClock::new(Instant::now()));
            let link = Arc::new(Mutex::new(LinkLog::default()));
            let wake = WakeSlot::new();
            let (events, events_rx) =
                create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
            let window_loop = WindowLoop::with_clock(
                WindowLoopParts {
                    core: StubCore::new(),
                    presenter: FakePresenter {
                        clock: Arc::clone(&clock),
                        next_drawable: 1,
                        fail: Vec::new(),
                        slow_acquires: 0,
                        sentinel: Duration::ZERO,
                        configure: Duration::ZERO,
                        configured: Vec::new(),
                        leads: Vec::new(),
                        presented: Vec::new(),
                        readings: Vec::new(),
                        calls: Vec::new(),
                        drawables: Vec::new(),
                        gpu_done: GpuDone::EMPTY,
                        gpu_done_now: GpuDone::EMPTY,
                        submits: Vec::new(),
                        ended_at_acquire: None,
                    },
                    wake: Arc::clone(&wake),
                    events: events_rx,
                    link: Box::new(FakeLink(Arc::clone(&link))),
                    period: PERIOD,
                    occluded,
                    display,
                    max_drawable_px: None,
                    gpu_prewarm: kui_frame::GpuPrewarm::default(),
                },
                Box::new(SharedClock(Arc::clone(&clock))),
            );
            Self {
                clock,
                link,
                events,
                wake,
                window_loop: wrap(window_loop),
            }
        }

        /// Iterate until the loop parks, as `run` does between two waits.
        fn settle(&mut self) {
            for _ in 0..16 {
                match self.window_loop.iterate() {
                    Iteration::Park => return,
                    Iteration::Again => {}
                    Iteration::End => panic!("the loop ended"),
                }
            }
            panic!("the loop never parked");
        }

        fn presented(&self) -> &[u64] {
            &self.window_loop.presenter.presented
        }

        /// Iterate until the loop presents one more frame, asserting that
        /// it does not park first (F-961: what the frame itself does).
        #[cfg(feature = "metrics")]
        fn frame_with_no_park(&mut self) {
            let before = self.presented().len();
            for _ in 0..16 {
                if self.presented().len() > before {
                    return;
                }
                assert_eq!(
                    self.window_loop.iterate(),
                    Iteration::Again,
                    "no park before the frame"
                );
            }
            panic!("no frame");
        }

        /// Under the pacer: a pointer move, and the frame the loop makes for
        /// it, firing the instants it arms. Returns the frame's plan.
        fn paced_frame(&mut self, x: f32) -> PaceStart {
            let before = self.presented().len();
            self.pointer(x);
            self.settle();
            for _ in 0..4 {
                if self.presented().len() > before {
                    break;
                }
                self.fire_armed();
                self.settle();
            }
            assert_eq!(self.presented().len(), before + 1, "one paced frame");
            self.window_loop.core().last_pace().expect("a paced frame")
        }

        /// Whether the pacer still holds a started frame that was neither
        /// called nor abandoned. Asks it to decide, so a test's last word.
        fn pacer_waits_for_a_present(&mut self) -> bool {
            let now = stamp_ns(self.clock.now());
            matches!(
                self.window_loop.pacer.decide(now, 0),
                PaceDecision::WaitForPresent
            )
        }

        fn reading(&mut self, drawable_id: u64, at: Instant) {
            self.window_loop.presenter.readings.push(DrawablePresented {
                drawable_id,
                at: Some(at),
                discarded: false,
            });
        }

        fn tick(&mut self) {
            let now = self.clock.now();
            self.wake.tick(LinkTick {
                timestamp: now,
                target: now + PERIOD,
                period: PERIOD,
                native_period: PERIOD,
            });
        }

        /// Move the clock to the deadline the loop armed and deliver it; the
        /// link thread drops a deadline it fires.
        fn fire_armed(&mut self) {
            let at = self.link.lock().armed.take().expect("a deadline is armed");
            self.clock.set(at.max(self.clock.now()));
            self.wake.deadline(at);
        }

        fn pointer(&self, x: f32) {
            let now = self.clock.now();
            let timestamp = EventTimestamp::new(now, now, 0);
            self.events
                .send(WindowEvent::Input(InputEvent::MouseMoved {
                    x,
                    y: 0.0,
                    timestamp,
                }))
                .expect("queued");
        }
    }

    struct SharedClock(Arc<ManualClock>);

    impl Clock for SharedClock {
        fn now(&self) -> Instant {
            self.0.now()
        }
    }

    /// A new visible window presents its first frame at once, and the core
    /// builds and encodes it.
    #[test]
    fn a_visible_window_presents_its_first_frame() {
        let mut rig = Rig::new(false);
        rig.settle();
        assert_eq!(rig.presented(), &[1]);
        let core = rig.window_loop.core();
        assert_eq!(
            (core.built(), core.encoded(), core.presented_calls()),
            (1, 1, 1)
        );
        assert_eq!(core.last_pace(), None, "no display: the scheduler's slots");
        assert_eq!(rig.window_loop.presenter.calls, [None], "and no held call");
    }

    /// Under the pacer, a frame starts when the pacer says, aims at its
    /// target refresh, and its present call is held to the pacer's
    /// instant: the first frame at once, the next at the start the loop
    /// armed on the link, its work estimate before its call, and more than
    /// half a period after the previous target.
    #[test]
    fn a_paced_frame_starts_and_is_called_when_the_pacer_says() {
        let mut rig = Rig::paced(DELL);
        let opened = rig.clock.now();
        rig.settle();
        assert_eq!(rig.presented(), &[1]);
        let first = rig.window_loop.core().last_pace().expect("a paced frame");
        let call = at(first.call_ns);
        assert_eq!(call, opened + PACED_WORK_SEED, "called its work after it");
        assert_eq!(rig.window_loop.presenter.calls, [Some(call)]);
        assert_eq!(rig.clock.now(), call, "the call was held to its instant");
        let second_at = rig.clock.now();
        rig.pointer(10.0);
        rig.settle();
        assert_eq!(rig.presented(), &[1], "the next frame waits for its start");
        let start = rig.link.lock().armed.expect("its start is armed");
        assert!(start > second_at);
        assert_eq!(rig.link.lock().start, Some(2), "as frame 2's start (F-841)");
        rig.fire_armed();
        rig.settle();
        assert_eq!(rig.presented(), &[1, 2]);
        let second = rig.window_loop.core().last_pace().expect("a paced frame");
        assert_eq!(
            stamp_ns(start),
            second.call_ns - 2_000_000,
            "start = call - work"
        );
        assert!(second.target_ns > first.target_ns + DELL.period_ns / 2);
        assert_eq!(rig.window_loop.presenter.calls[1], Some(at(second.call_ns)));
        assert_eq!(rig.window_loop.core().events(), 1, "the move was taken");
    }

    /// `window_loop` with its window's pre-warm switched on (off is the
    /// default, F-841), and given one whose hook never runs.
    fn never_warming(
        mut window_loop: WindowLoop<StubCore, FakePresenter>,
    ) -> WindowLoop<StubCore, FakePresenter> {
        window_loop.gpu_prewarm = GpuPrewarm::On;
        window_loop.with_prewarm(WindowPrewarm::never_warming())
    }

    /// A paced rig whose window has a pre-warm whose hook never runs: the
    /// tests play the hook on its latch.
    fn prewarmed() -> Rig {
        let mut rig = Rig::with(false, Some(DELL), never_warming);
        rig.settle();
        rig.pointer(10.0);
        rig.settle();
        rig
    }

    /// F-841: a window left at its default has its pre-warm off. Given one
    /// all the same, its loop arms no frame, marks no start and tells every
    /// frame warm. The same window asking for it (the control) arms and
    /// marks its next frame, told unwarmed.
    #[test]
    fn a_window_that_does_not_ask_for_the_prewarm_arms_no_frame() {
        let mut off = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_prewarm(WindowPrewarm::never_warming())
        });
        off.settle();
        off.pointer(10.0);
        off.settle();
        let on = prewarmed();
        for (rig, asks) in [(&off, false), (&on, true)] {
            let frame = rig.window_loop.next_frame_id;
            assert!(frame > 1, "a frame ran");
            assert_eq!(rig.window_loop.gpu_prewarm() == GpuPrewarm::On, asks);
            assert_eq!(marks(rig).armed(), asks, "armed");
            assert!(rig.link.lock().armed.is_some(), "its start is armed");
            let start = rig.link.lock().start;
            assert_eq!(start, asks.then(|| ticket(rig)), "marked");
            assert_eq!(start.map(ticket_frame), asks.then_some(frame));
            let warmth = if asks { Warmth::Unwarmed } else { Warmth::Warm };
            assert_eq!(rig.window_loop.warmth(), warmth);
        }
    }

    /// The loop's side of the rig's latch.
    fn marks(rig: &Rig) -> &StartMarks {
        rig.window_loop
            .prewarm
            .as_ref()
            .expect("a pre-warm")
            .marks()
    }

    /// The latch, on which the tests play the hook.
    fn latch(rig: &Rig) -> &PrewarmLatch {
        marks(rig).latch()
    }

    /// The ticket the next frame's start is marked with.
    fn ticket(rig: &Rig) -> u64 {
        marks(rig).ticket()
    }

    /// The hook's commit for the start the latch names, from end to end.
    fn commit(rig: &Rig) {
        assert!(latch(rig).commit(ticket(rig), || true), "claimed");
    }

    /// What the next frame's decide is told at `now`.
    fn decide(rig: &mut Rig, now: Instant) -> (Warmth, bool) {
        rig.window_loop.decide_warmth(now, stamp_ns(now))
    }

    /// F-841 D8: after a paced frame's call the next frame's pre-warm is
    /// armed and its start marked. Committed (here by the test, as the
    /// hook would) it reads warm, and the same start marked again leaves it
    /// so, as does one later by less than [`KEEP_WARM`] (kept, armed
    /// plain); a start the keep or more past the one it was committed for
    /// arms it again, and so does an idle park, the commit having gone
    /// cold.
    #[test]
    fn a_committed_prewarm_is_armed_again_for_a_new_start_or_after_idle() {
        let mut rig = prewarmed();
        let start = rig.link.lock().armed.expect("its start is armed");
        let first = ticket(&rig);
        assert_eq!(rig.link.lock().start, Some(first), "marked");
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed);
        commit(&rig);
        assert_eq!(rig.window_loop.warmth(), Warmth::Warm);
        rig.window_loop.wait_start(start);
        assert_eq!(rig.window_loop.warmth(), Warmth::Warm, "the same start");
        let kept = start + KEEP_WARM - Duration::from_micros(1);
        rig.window_loop.wait_start(kept);
        assert_eq!(rig.window_loop.warmth(), Warmth::Warm, "kept");
        assert_eq!(rig.link.lock().start, None, "armed plain");
        // An owed deadline armed between two plans of the kept start.
        rig.window_loop.arm(kept - Duration::from_micros(1), None);
        rig.window_loop.wait_start(kept);
        #[cfg(feature = "metrics")]
        assert_eq!(
            rig.window_loop.prewarm_counts().kept_warm,
            1,
            "once a start"
        );
        rig.window_loop.wait_start(start + KEEP_WARM);
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed, "a new start");
        assert!(ticket(&rig) > first, "with a ticket of its own");
        assert_eq!(rig.link.lock().start, Some(ticket(&rig)));
        commit(&rig);
        assert_eq!(rig.window_loop.warmth(), Warmth::Warm);
        rig.window_loop.disarm();
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed, "after idle");
    }

    /// F-841 D8: a start that fired and found nothing to do leaves its
    /// pre-warm committed for a start gone, with no deadline armed: parked
    /// with nothing due, the frame is armed again, or, while the pacer holds
    /// the pre-warm off, told warm with nothing armed.
    #[test]
    fn a_prewarm_cools_after_its_start_fired_with_nothing_to_do() {
        let mut rig = prewarmed();
        commit(&rig);
        rig.window_loop.armed = None;
        rig.window_loop.disarm();
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed, "armed again");
        commit(&rig);
        let now = stamp_ns(rig.clock.now());
        rig.window_loop.pacer.set_prewarm(false, now);
        rig.window_loop.disarm();
        assert_eq!(rig.window_loop.warmth(), Warmth::Warm, "told warm");
        assert!(!marks(&rig).armed(), "nothing armed");
    }

    /// F-841: a pre-warm committed for a start that fired with nothing to
    /// do, then a wake that is not a start, counts for nothing once
    /// [`KEEP_WARM`] has passed since that start: the frame is told
    /// unwarmed and starts so (counted with no mark), unless the GPU is
    /// awake; planned again instead, it is armed again and marked.
    #[test]
    fn a_prewarm_committed_for_a_start_long_gone_is_not_told_warm() {
        let mut rig = prewarmed();
        #[cfg(feature = "metrics")]
        let before = rig.window_loop.prewarm_counts();
        for id in 1_000..1_064 {
            rig.window_loop.pacer.on_gpu_time(id, 4_000_000);
        }
        let start = rig.link.lock().armed.expect("its start is armed");
        commit(&rig);
        let recent = start + KEEP_WARM - Duration::from_micros(1);
        let gone = start + KEEP_WARM;
        assert_eq!(decide(&mut rig, recent), (Warmth::Warm, false));
        assert!(!rig.window_loop.went_cold);
        rig.window_loop.last_submit_ns = stamp_ns(gone);
        assert_eq!(
            decide(&mut rig, gone),
            (Warmth::Warm, true),
            "the GPU awake"
        );
        // The previous frame long off the GPU.
        rig.window_loop.last_submit_ns = stamp_ns(start);
        let later = start + Duration::from_secs(1);
        assert_eq!(decide(&mut rig, later), (Warmth::Unwarmed, false));
        assert!(rig.window_loop.went_cold);
        let marked = rig.window_loop.start_mark(later);
        assert_eq!(marked, StartMark::Marked(ticket(&rig)));
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed, "armed again");
        commit(&rig);
        assert_eq!(
            decide(&mut rig, later + Duration::from_secs(1)),
            (Warmth::Unwarmed, false)
        );
        rig.window_loop.start_prewarm(Warmth::Unwarmed, false);
        assert!(rig.window_loop.starting_unwarmed, "started unwarmed");
        #[cfg(feature = "metrics")]
        {
            let counts = rig.window_loop.prewarm_counts();
            let no_mark = before.unwarmed.get(Unwarmed::NoMark) + 1;
            assert_eq!(counts.unwarmed.get(Unwarmed::NoMark), no_mark, "{counts:?}");
            assert_eq!(counts.claimed_late, before.claimed_late, "{counts:?}");
        }
    }

    /// F-841: a frame left unarmed at its frame's end (here disarmed, as a
    /// trip or the host's switch would) is armed when its start is marked
    /// while the pacer wants a pre-warm then, and not while it does not.
    #[test]
    fn a_frame_not_armed_at_its_frames_end_is_armed_at_its_start() {
        let mut rig = prewarmed();
        let start = rig.link.lock().armed.expect("its start is armed");
        assert!(marks(&rig).disarm());
        let now = stamp_ns(rig.clock.now());
        rig.window_loop.pacer.set_prewarm(false, now);
        let later = start + Duration::from_micros(50);
        let mark = rig.window_loop.start_mark(later);
        assert_eq!(mark, StartMark::Plain, "not wanted");
        assert!(!marks(&rig).armed());
        rig.window_loop.pacer.set_prewarm(true, now);
        let marked = rig.window_loop.start_mark(later);
        assert_eq!(marked, StartMark::Marked(ticket(&rig)));
        assert!(marks(&rig).armed(), "and armed");
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed);
    }

    /// F-841 D3, D6: a frame the hook had not claimed, planned again to a
    /// start inside the previous frame's busy span, is armed plain: started
    /// unwarmed, it is counted with no mark, not as lost to the frame. Its
    /// ticket is still the old start's, whose hook may be on its way.
    #[test]
    fn a_marked_frame_planned_into_the_busy_span_is_armed_plain() {
        let mut rig = prewarmed();
        #[cfg(feature = "metrics")]
        let before = rig.window_loop.prewarm_counts();
        for id in 1_000..1_064 {
            rig.window_loop.pacer.on_gpu_time(id, 8_000_000);
        }
        let start = rig.link.lock().armed.expect("its start is armed");
        assert_eq!(marks(&rig).given(), Some(start));
        rig.window_loop.last_submit_ns = stamp_ns(start);
        let inside = start + Duration::from_millis(1);
        assert_eq!(rig.window_loop.start_mark(inside), StartMark::Plain);
        assert_eq!(marks(&rig).given(), Some(start), "the ticket's still");
        rig.window_loop.start_prewarm(Warmth::Unwarmed, false);
        #[cfg(feature = "metrics")]
        {
            let counts = rig.window_loop.prewarm_counts();
            let (no_mark, lost) = (
                before.unwarmed.get(Unwarmed::NoMark) + 1,
                before.unwarmed.get(Unwarmed::LostToFrame),
            );
            assert_eq!(counts.unwarmed.get(Unwarmed::NoMark), no_mark, "{counts:?}");
            assert_eq!(
                counts.unwarmed.get(Unwarmed::LostToFrame),
                lost,
                "{counts:?}"
            );
        }
    }

    /// A [`prewarmed`] rig whose GPU takes 8 ms a frame, its last frame's
    /// long done at the next one's start, which is marked. Nothing is owed
    /// before it: the first frame's presented reading, due 4 refreshes after
    /// its present, would come first and be armed plain.
    fn marked_far_off() -> (Rig, Instant) {
        let mut rig = prewarmed();
        for id in 1_000..1_064 {
            rig.window_loop.pacer.on_gpu_time(id, 8_000_000);
        }
        rig.window_loop.last_submit_ns = 0;
        rig.window_loop.presented.reading_due = None;
        assert_eq!(rig.window_loop.retry.due(), None, "no retry owed");
        let start = rig.clock.now() + Duration::from_millis(100);
        rig.window_loop.wait_start(start);
        assert_eq!(rig.link.lock().start, Some(ticket(&rig)), "marked");
        (rig, start)
    }

    /// F-877: the hook of a start the frame has left finds its ticket gone,
    /// whichever way the frame left it, and the new start's hook warms the
    /// frame. The link had taken the old start's mark before the loop moved
    /// on, and runs its hook after.
    #[test]
    fn a_hook_for_a_start_the_frame_left_claims_nothing() {
        type Leave = fn(&mut Rig, Instant);
        let ways: [(&str, Leave); 5] = [
            ("planned again", |_, _| {}),
            ("into the busy span, then past it", |rig, start| {
                rig.window_loop.last_submit_ns = stamp_ns(start);
                let inside = start + Duration::from_millis(1);
                assert_eq!(rig.window_loop.start_mark(inside), StartMark::Plain);
                rig.window_loop.last_submit_ns = 0;
            }),
            ("the pre-warm switched off and on", |rig, _| {
                rig.window_loop.disarm_prewarm();
                assert_eq!(rig.window_loop.warmth(), Warmth::Warm);
            }),
            ("an idle park", |rig, _| rig.window_loop.disarm()),
            ("the same start again, and its first hook", |rig, start| {
                let owed = start - Duration::from_micros(500);
                rig.window_loop.arm(owed, None);
                rig.window_loop.wait_start(start);
                assert_eq!(rig.link.lock().start, Some(ticket(rig)));
                commit(rig);
            }),
        ];
        for (way, leave) in ways {
            let (mut rig, start) = marked_far_off();
            let left = ticket(&rig);
            assert_eq!(rig.link.lock().start, Some(left), "{way}: marked");
            leave(&mut rig, start);
            let moved = start + Duration::from_millis(20);
            rig.window_loop.wait_start(moved);
            let now = ticket(&rig);
            assert!(now > left, "{way}: a ticket of its own");
            let log = rig.link.lock();
            assert_eq!((log.armed, log.start), (Some(moved), Some(now)), "{way}");
            drop(log);
            assert!(!latch(&rig).commit(left, || panic!("{way}: committed")));
            assert!(!latch(&rig).miss(left), "{way}: nor missed");
            assert_eq!(
                decide(&mut rig, moved),
                (Warmth::Unwarmed, false),
                "{way}: armed for the new start"
            );
            commit(&rig);
            assert_eq!(decide(&mut rig, moved), (Warmth::Warm, false), "{way}");
        }
    }

    /// F-877: a hook that claims its start before the loop moves it, or
    /// while the link's mark of it is gone, has committed for that start,
    /// and the loop reckons it from there: gone [`KEEP_WARM`] later, though
    /// the frame was planned for a start in between.
    #[test]
    fn a_commit_is_reckoned_from_the_start_its_hook_was_given() {
        type Leave = fn(&mut Rig, Instant);
        let ways: [(&str, Leave); 3] = [
            ("planned again", |rig, start| {
                commit(rig);
                let near = start + KEEP_WARM / 2;
                assert_eq!(rig.window_loop.start_mark(near), StartMark::Kept);
            }),
            ("into the busy span", |rig, start| {
                rig.window_loop.last_submit_ns = stamp_ns(start);
                let inside = start + Duration::from_millis(1);
                assert_eq!(rig.window_loop.start_mark(inside), StartMark::Plain);
                rig.window_loop.last_submit_ns = 0;
                commit(rig);
            }),
            ("an idle park", |rig, _| {
                rig.window_loop.disarm();
                commit(rig);
            }),
        ];
        for (way, leave) in ways {
            let (mut rig, start) = marked_far_off();
            leave(&mut rig, start);
            let gone = start + KEEP_WARM;
            assert_eq!(
                decide(&mut rig, gone - Duration::from_nanos(1)),
                (Warmth::Warm, false),
                "{way}"
            );
            assert_eq!(decide(&mut rig, gone), (Warmth::Unwarmed, false), "{way}");
            assert!(rig.window_loop.went_cold, "{way}");
            let left = ticket(&rig);
            let marked = rig.window_loop.start_mark(gone);
            assert_eq!(marked, StartMark::Marked(ticket(&rig)), "{way}");
            assert!(ticket(&rig) > left, "{way}: armed again");
            assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed, "{way}");
        }
    }

    /// F-841 D8: a park with nothing due while the hook is committing
    /// keeps the frame's marked start, so the commit, ended after it, is
    /// reckoned from that start: warm at a decide just after it.
    #[test]
    fn a_commit_ending_after_an_idle_park_is_reckoned_from_its_start() {
        let mut rig = prewarmed();
        let start = rig.link.lock().armed.expect("its start is armed");
        let ticket = ticket(&rig);
        assert!(latch(&rig).claim(ticket));
        rig.window_loop.disarm();
        latch(&rig).release(ticket, true);
        assert_eq!(
            decide(&mut rig, start + Duration::from_nanos(1)),
            (Warmth::Warm, false)
        );
    }

    /// F-877: a frame planned again while the hook commits for the start it
    /// left, for one that commit does not cover, asks for a wake at the
    /// start it left: the link thread fires it once the hook has returned.
    /// Woken, the loop marks the new start, whose hook warms it. Any other
    /// wake before then asks for the same one, which is armed once.
    #[test]
    fn a_start_that_moves_under_its_commit_is_marked_after_it() {
        let (mut rig, start) = marked_far_off();
        let left = ticket(&rig);
        assert!(latch(&rig).claim(left));
        let moved = start + Duration::from_millis(20);
        rig.window_loop.wait_start(moved);
        let armed = |rig: &Rig| {
            let log = rig.link.lock();
            (log.armed, log.start, log.arms)
        };
        let (at, mark, arms) = armed(&rig);
        assert_eq!((at, mark), (Some(start), None), "the start it left, plain");
        assert_eq!(marks(&rig).given(), Some(start), "the ticket's still");
        assert_eq!(
            decide(&mut rig, start),
            (Warmth::Warm, false),
            "the GPU is being woken"
        );
        rig.window_loop.wait_start(moved);
        assert_eq!(armed(&rig), (at, mark, arms), "armed once");
        latch(&rig).release(left, true);
        // The link's wake.
        rig.link.lock().armed = None;
        rig.window_loop.armed = None;
        rig.window_loop.wait_start(moved);
        let (at, mark, _) = armed(&rig);
        assert_eq!((at, mark), (Some(moved), Some(ticket(&rig))), "marked");
        assert!(ticket(&rig) > left, "a ticket of its own");
        assert_eq!(decide(&mut rig, moved), (Warmth::Unwarmed, false));
        commit(&rig);
        assert_eq!(decide(&mut rig, moved), (Warmth::Warm, false));
        #[cfg(feature = "metrics")]
        {
            let counts = rig.window_loop.prewarm_counts();
            assert_eq!(counts.moves_lost, 1, "planned three times: {counts:?}");
            assert_eq!(counts.rewakes, 1, "armed once: {counts:?}");
            assert_eq!(counts.starts_moved, 1, "to the far start: {counts:?}");
        }
    }

    /// F-841 D8: a frame planned again while the hook commits for the start
    /// it left keeps that start, armed plain at a new one that the commit
    /// covers: gone [`KEEP_WARM`] past the one it was for.
    #[test]
    fn a_commit_under_way_is_reckoned_from_the_start_it_is_for() {
        let mut rig = prewarmed();
        let start = rig.link.lock().armed.expect("its start is armed");
        let ticket = ticket(&rig);
        assert!(latch(&rig).claim(ticket));
        let moved = start + KEEP_WARM - Duration::from_nanos(1);
        assert_eq!(rig.window_loop.start_mark(moved), StartMark::Plain);
        assert_eq!(marks(&rig).given(), Some(start), "its start");
        let gone = start + KEEP_WARM;
        for under_way in [true, false] {
            if !under_way {
                latch(&rig).release(ticket, true);
            }
            assert_eq!(decide(&mut rig, moved), (Warmth::Warm, false));
            let late = decide(&mut rig, gone);
            assert_eq!(late, (Warmth::Unwarmed, false), "gone, {under_way}");
            assert!(rig.window_loop.went_cold);
        }
    }

    /// A frame started past what its commit covers, the commit still under
    /// way, waits for its end and reads unwarmed for D3 all the same.
    #[test]
    fn a_frame_gone_past_a_commit_under_way_starts_unwarmed() {
        let mut rig = prewarmed();
        let start = rig.link.lock().armed.expect("its start is armed");
        let ticket = ticket(&rig);
        assert!(latch(&rig).claim(ticket));
        let late = decide(&mut rig, start + KEEP_WARM);
        assert_eq!(late, (Warmth::Unwarmed, false));
        #[cfg(feature = "metrics")]
        let before = rig.window_loop.prewarm_counts();
        rig.window_loop.start_prewarm(Warmth::Unwarmed, false);
        assert!(rig.window_loop.commit_wait, "before its first submit");
        latch(&rig).release(ticket, true);
        rig.window_loop.wait_prewarm_commit();
        assert!(rig.window_loop.starting_unwarmed);
        #[cfg(feature = "metrics")]
        {
            let counts = rig.window_loop.prewarm_counts();
            let no_mark = before.unwarmed.get(Unwarmed::NoMark) + 1;
            assert_eq!(counts.unwarmed.get(Unwarmed::NoMark), no_mark, "{counts:?}");
        }
    }

    /// F-841 D6: an idle park drops the link's mark of a frame the hook
    /// has not claimed: started with no wait, the frame is counted with no
    /// mark, not as lost to the frame.
    #[test]
    fn an_idle_park_drops_the_mark_of_a_frame_not_claimed() {
        let mut rig = prewarmed();
        assert!(rig.link.lock().start.is_some(), "marked");
        #[cfg(feature = "metrics")]
        let before = rig.window_loop.prewarm_counts();
        rig.window_loop.disarm();
        assert_eq!(rig.link.lock().start, None, "the mark went");
        assert!(marks(&rig).pending(), "still armed");
        rig.window_loop.start_prewarm(Warmth::Unwarmed, false);
        #[cfg(feature = "metrics")]
        {
            let counts = rig.window_loop.prewarm_counts();
            let (no_mark, lost) = (
                before.unwarmed.get(Unwarmed::NoMark) + 1,
                before.unwarmed.get(Unwarmed::LostToFrame),
            );
            assert_eq!(counts.unwarmed.get(Unwarmed::NoMark), no_mark, "{counts:?}");
            assert_eq!(
                counts.unwarmed.get(Unwarmed::LostToFrame),
                lost,
                "{counts:?}"
            );
        }
    }

    /// F-841 D3: a frame armed at a start inside the previous frame's busy
    /// span is not marked: its new ticket is given out for no start.
    #[test]
    fn a_frame_armed_at_a_busy_start_is_not_marked() {
        let mut rig = prewarmed();
        for id in 1_000..1_064 {
            rig.window_loop.pacer.on_gpu_time(id, 8_000_000);
        }
        let start = rig.link.lock().armed.expect("its start is armed");
        assert_eq!(marks(&rig).given(), Some(start));
        assert!(marks(&rig).disarm());
        rig.window_loop.last_submit_ns = stamp_ns(start);
        let inside = start + Duration::from_millis(1);
        let mark = rig.window_loop.start_mark(inside);
        assert_eq!(mark, StartMark::Plain, "busy");
        assert!(marks(&rig).pending(), "armed");
        assert_eq!(marks(&rig).given(), None, "for no start");
    }

    /// F-914: a frame that started mid-commit and built nothing to present
    /// waits for the commit at its end, before the next frame is armed: a
    /// hook still between its claim and the cell would otherwise take the
    /// next frame's buffer, and its commit could land among that frame's.
    /// The next frame starts on its own pre-warm, with no wait left over.
    #[test]
    fn a_clean_frame_waits_out_its_commit_before_the_next_is_armed() {
        clean_frame_mid_commit(true);
    }

    /// F-914: the same with the pacer holding the pre-warm off at the
    /// frame's end: nothing is armed then, but the next frame's start could
    /// arm one, so the commit is waited out all the same.
    #[test]
    fn a_clean_frame_waits_out_its_commit_with_the_prewarm_held_off() {
        clean_frame_mid_commit(false);
    }

    /// A feed with a buffer always ready that notes, at each fill, whether
    /// the commit under way had ended: the order of a frame end's fill and
    /// its wait (F-914).
    struct NotingFeed {
        ended: Arc<std::sync::atomic::AtomicBool>,
        fills: Arc<Mutex<Vec<bool>>>,
    }

    impl crate::graphics::prewarm::PrewarmFeed for NotingFeed {
        fn fill(&mut self) -> bool {
            let ended = self.ended.load(std::sync::atomic::Ordering::SeqCst);
            self.fills.lock().push(ended);
            true
        }
        fn counts(&self) -> crate::graphics::prewarm::PrewarmCounts {
            crate::graphics::prewarm::PrewarmCounts::default()
        }
        #[cfg(feature = "metrics")]
        fn set_forced_miss(&self, _warm_one_in: u64) {}
    }

    /// A rig as [`prewarmed`] gives, its feed a [`NotingFeed`] on `ended`,
    /// with a 10 s wait for a commit; and the fills it noted.
    fn noting(ended: &Arc<std::sync::atomic::AtomicBool>) -> (Rig, Arc<Mutex<Vec<bool>>>) {
        let fills = Arc::new(Mutex::new(Vec::new()));
        let feed = NotingFeed {
            ended: Arc::clone(ended),
            fills: Arc::clone(&fills),
        };
        let mut rig = Rig::with(false, Some(DELL), move |mut window_loop| {
            window_loop.gpu_prewarm = GpuPrewarm::On;
            let latch = Arc::new(PrewarmLatch::new());
            window_loop.with_prewarm(WindowPrewarm::new(latch, Box::new(feed)))
        });
        rig.settle();
        rig.pointer(10.0);
        rig.settle();
        rig.window_loop
            .prewarm
            .as_mut()
            .expect("a pre-warm")
            .set_wait_max(COMMIT_WAIT);
        (rig, fills)
    }

    /// How long a test's frame waits for a commit another thread ends, and
    /// how long that thread waits, counted ([`counted`]), for the frame to
    /// start: only a failing run spends it. The frame's wait runs on its
    /// own clock, so a minute, which a stop of the test process rarely
    /// outlasts.
    const COMMIT_WAIT: Duration = Duration::from_mins(1);

    /// The hook's release of `ticket`'s commit, from another thread, 5 ms
    /// after its frame started: it sets `ended` first, and returns whether
    /// the frame was still on `ticket` then, its end not yet past its wait.
    fn release_once_started(
        shared: &Arc<PrewarmLatch>,
        ticket: u64,
        ended: &Arc<std::sync::atomic::AtomicBool>,
    ) -> std::thread::JoinHandle<bool> {
        let (shared, ended) = (Arc::clone(shared), Arc::clone(ended));
        std::thread::spawn(move || {
            counted::until(COMMIT_WAIT, || shared.started(ticket));
            std::thread::sleep(Duration::from_millis(5));
            let on_it = shared.started(ticket);
            ended.store(true, std::sync::atomic::Ordering::SeqCst);
            shared.release(ticket, true);
            on_it
        })
    }

    /// A frame starts while its commit is under way, builds nothing to
    /// present, and ends, the pacer wanting a pre-warm or not; the commit
    /// is released 5 ms after the frame started.
    fn clean_frame_mid_commit(wanted: bool) {
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (mut rig, fills) = noting(&ended);
        let ticket = ticket(&rig);
        let shared = Arc::clone(marks(&rig).latch());
        assert!(shared.claim(ticket));
        rig.window_loop.start_prewarm(Warmth::Warm, false);
        assert!(rig.window_loop.commit_wait);
        #[cfg(feature = "metrics")]
        let timeouts = rig.window_loop.prewarm_counts().wait_timeouts;
        fills.lock().clear();
        let releaser = release_once_started(&shared, ticket, &ended);
        rig.window_loop.next_frame_id += 1;
        let now = rig.clock.now();
        if !wanted {
            rig.window_loop.pacer.set_prewarm(false, stamp_ns(now));
        }
        rig.window_loop.arm_prewarm(None, now);
        assert!(
            ended.load(std::sync::atomic::Ordering::SeqCst),
            "the frame's end went on with the commit under way"
        );
        assert!(
            releaser.join().expect("the releaser"),
            "the frame's end went past its wait with the commit under way"
        );
        assert_eq!(
            *fills.lock(),
            if wanted { vec![true] } else { vec![] },
            "the next frame's buffer filled once, after the commit ended"
        );
        #[cfg(feature = "metrics")]
        assert_eq!(
            rig.window_loop.prewarm_counts().wait_timeouts,
            timeouts,
            "waited out, not given up"
        );
        assert!(!rig.window_loop.commit_wait, "the wait is spent");
        assert_eq!(marks(&rig).pending(), wanted, "the next frame armed");
        if wanted {
            assert_ne!(marks(&rig).ticket(), ticket, "on a ticket of its own");
        }
        rig.window_loop.start_prewarm(Warmth::Unwarmed, false);
        assert!(!rig.window_loop.commit_wait);
    }

    /// F-914 through the loop: a frame that starts mid-commit and builds
    /// nothing to present waits the commit out at its end, before it fills
    /// and arms the next frame, by whatever way `produce` reaches its end.
    #[test]
    fn a_clean_frame_started_mid_commit_waits_through_the_loop() {
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (mut rig, fills) = noting(&ended);
        rig.window_loop.core_mut().set_clean(true);
        let ticket = ticket(&rig);
        let shared = Arc::clone(marks(&rig).latch());
        assert!(shared.claim(ticket));
        #[cfg(feature = "metrics")]
        let timeouts = rig.window_loop.prewarm_counts().wait_timeouts;
        fills.lock().clear();
        let releaser = release_once_started(&shared, ticket, &ended);
        let built = rig.window_loop.core().built();
        for _ in 0..4 {
            if rig.window_loop.core().built() > built {
                break;
            }
            rig.fire_armed();
            rig.settle();
        }
        assert!(rig.window_loop.core().built() > built, "a clean frame ran");
        assert!(
            releaser.join().expect("the releaser"),
            "the frame's end went past its wait with the commit under way"
        );
        assert_eq!(
            fills.lock().last(),
            Some(&true),
            "the next frame's buffer filled after the commit ended"
        );
        #[cfg(feature = "metrics")]
        assert_eq!(
            rig.window_loop.prewarm_counts().wait_timeouts,
            timeouts,
            "waited out, not given up"
        );
        assert!(!rig.window_loop.commit_wait, "the wait is spent");
    }

    /// F-914: a clean frame's wait at its end gives up as a submitting
    /// frame's does, and is counted the same (`metrics`).
    #[test]
    fn a_clean_frames_wait_gives_up_on_a_commit_that_does_not_end() {
        let mut rig = prewarmed();
        rig.window_loop
            .prewarm
            .as_mut()
            .expect("a pre-warm")
            .set_wait_max(Duration::ZERO);
        let ticket = ticket(&rig);
        assert!(latch(&rig).claim(ticket));
        rig.window_loop.start_prewarm(Warmth::Warm, false);
        #[cfg(feature = "metrics")]
        let before = rig.window_loop.prewarm_counts().wait_timeouts;
        rig.window_loop.next_frame_id += 1;
        let now = rig.clock.now();
        rig.window_loop.arm_prewarm(None, now);
        assert!(!rig.window_loop.commit_wait, "given up");
        #[cfg(feature = "metrics")]
        assert_eq!(rig.window_loop.prewarm_counts().wait_timeouts, before + 1);
        latch(&rig).release(ticket, true);
    }

    /// F-841: a frame that does not present (a clean build, a failed
    /// acquire) still arms the next frame's pre-warm, so the frame after
    /// it can be warmed.
    #[test]
    fn a_frame_not_presented_arms_the_next_frames_prewarm() {
        for fail in [None, Some(SlotOutcome::AcquireTimeout)] {
            let mut rig = Rig::with(false, Some(DELL), never_warming);
            match fail {
                None => rig.window_loop.core_mut().set_clean(true),
                Some(outcome) => rig.window_loop.presenter.fail = vec![outcome],
            }
            let first = rig.window_loop.next_frame_id;
            assert_eq!(rig.window_loop.iterate(), Iteration::Again);
            assert_eq!(rig.window_loop.core().built(), 1, "{fail:?}");
            assert!(rig.presented().is_empty(), "{fail:?}");
            assert_eq!(rig.window_loop.next_frame_id, first + 1, "{fail:?}");
            assert!(marks(&rig).armed(), "{fail:?}: the next frame armed");
            assert_eq!(ticket_frame(ticket(&rig)), first + 1, "{fail:?}");
        }
    }

    /// F-841, F-856: while the pacer holds the pre-warm off (a trip), an
    /// armed frame is told warm at its decide and disarmed, not skipped as
    /// busy.
    #[test]
    fn an_armed_frame_is_told_warm_while_the_pacer_holds_the_prewarm_off() {
        let mut rig = prewarmed();
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed, "armed");
        let now = rig.clock.now();
        rig.window_loop.pacer.set_prewarm(false, stamp_ns(now));
        assert_eq!(decide(&mut rig, now), (Warmth::Warm, false));
        assert!(!marks(&rig).armed(), "disarmed");
        #[cfg(feature = "metrics")]
        assert_eq!(rig.window_loop.prewarm_counts().busy_skips, 0);
    }

    /// F-841 D3: a start within the previous frame's predicted G-time and
    /// [`HOOK_LEAD`] of that frame's submit is not marked, and the frame
    /// stays armed: a start planned again past it is marked. At a decide
    /// within that G-time and [`KEEP_WARM`], the GPU awake, an armed frame
    /// is told warm, and its pre-warm is skipped (counted) when it starts
    /// then; past it, unwarmed.
    #[test]
    fn a_start_while_the_gpu_is_still_busy_is_not_prewarmed() {
        let mut rig = prewarmed();
        for id in 1_000..1_064 {
            rig.window_loop.pacer.on_gpu_time(id, 8_000_000);
        }
        let gpu = rig.window_loop.pacer.gpu_prediction().expect("a G-time");
        let lead = u64::try_from(HOOK_LEAD.as_nanos()).expect("a short lead");
        let start = rig.link.lock().armed.expect("its start is armed");
        assert_eq!(rig.window_loop.warmth(), Warmth::Unwarmed, "armed");
        // The previous frame submitted at the armed start: its busy span
        // ends its G-time and the hook's lead later.
        rig.window_loop.last_submit_ns = stamp_ns(start);
        let past = start + Duration::from_nanos(gpu + lead + 1_000);
        let inside = start + Duration::from_nanos(gpu + lead);
        let asleep = start + Duration::from_nanos(gpu) + KEEP_WARM + Duration::from_micros(1);
        assert_eq!(
            rig.window_loop.start_mark(inside),
            StartMark::Plain,
            "inside the busy span: not marked"
        );
        assert_eq!(
            rig.window_loop.warmth(),
            Warmth::Unwarmed,
            "left armed for a later start"
        );
        let marked = rig.window_loop.start_mark(past);
        assert_eq!(
            marked,
            StartMark::Marked(ticket(&rig)),
            "past the busy span"
        );
        assert_eq!(decide(&mut rig, asleep), (Warmth::Unwarmed, false));
        assert_eq!(
            decide(&mut rig, past),
            (Warmth::Warm, true),
            "awake past the hook's lead"
        );
        assert_eq!(decide(&mut rig, inside), (Warmth::Warm, true));
        assert_eq!(
            rig.window_loop.warmth(),
            Warmth::Unwarmed,
            "a decide disarms nothing"
        );
        rig.window_loop.start_prewarm(Warmth::Warm, true);
        assert_eq!(rig.window_loop.warmth(), Warmth::Warm, "skipped");
        #[cfg(feature = "metrics")]
        assert_eq!(rig.window_loop.prewarm_counts().busy_skips, 1);
    }

    /// F-841 D3: after a frame that started without its pre-warm, the GPU
    /// is predicted busy for the unwarmed G-time, longer than the warmed.
    #[test]
    fn a_frame_after_an_unwarmed_one_reads_the_unwarmed_g_time() {
        let mut rig = prewarmed();
        for id in 1_000..1_064 {
            rig.window_loop.pacer.on_gpu_time(id, 4_000_000);
        }
        let warm = rig.window_loop.pacer.gpu_prediction().expect("a G-time");
        let cold = rig
            .window_loop
            .pacer
            .unwarmed_gpu_prediction()
            .expect("an unwarmed G-time");
        assert!(cold > warm, "{cold} against {warm}");
        let lead = u64::try_from(HOOK_LEAD.as_nanos()).expect("a short lead");
        let submit = stamp_ns(rig.clock.now());
        rig.window_loop.last_submit_ns = submit;
        let between = submit + warm + lead + 1;
        assert!(!rig.window_loop.gpu_busy_at(between, HOOK_LEAD), "warm");
        rig.window_loop.last_submit_unwarmed = true;
        assert!(rig.window_loop.gpu_busy_at(between, HOOK_LEAD), "unwarmed");
        // Switched off, the warmed prediction is the sleeping frames'
        // already: the unwarmed one would add their excess again.
        rig.window_loop.pacer.set_prewarm(false, submit);
        let off = rig.window_loop.pacer.gpu_prediction().expect("a G-time");
        let twice = rig
            .window_loop
            .pacer
            .unwarmed_gpu_prediction()
            .expect("an unwarmed G-time");
        assert!(twice > off, "{twice} against {off}");
        let edge = submit + off + lead + 1;
        assert!(
            !rig.window_loop.gpu_busy_at(edge, HOOK_LEAD),
            "off: the warmed prediction"
        );
    }

    /// F-841 D8: a frame that starts while its pre-warm's commit is under
    /// way waits for the commit to end before its first buffer (the
    /// acquire finds it ended); the wait is counted (`metrics`).
    #[test]
    fn a_frame_starting_mid_commit_waits_for_the_commit() {
        let mut rig = prewarmed();
        let ticket = ticket(&rig);
        let shared = Arc::clone(marks(&rig).latch());
        rig.window_loop.presenter.ended_at_acquire =
            Some((Arc::clone(&shared), ticket, Vec::new()));
        rig.window_loop
            .prewarm
            .as_mut()
            .expect("a pre-warm")
            .set_wait_max(COMMIT_WAIT);
        assert!(shared.claim(ticket));
        // Released once the frame has started on it, so the frame waits.
        let releaser = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                counted::until(COMMIT_WAIT, || shared.started(ticket));
                shared.release(ticket, true);
            })
        };
        let presented = rig.presented().len();
        for _ in 0..4 {
            if rig.presented().len() > presented {
                break;
            }
            rig.fire_armed();
            rig.settle();
        }
        releaser.join().expect("the releaser");
        assert_eq!(rig.presented().len(), presented + 1, "the frame ran");
        let (_, _, seen) = rig
            .window_loop
            .presenter
            .ended_at_acquire
            .as_ref()
            .expect("watched");
        assert_eq!(
            seen.first(),
            Some(&true),
            "its acquire came after the commit"
        );
        #[cfg(feature = "metrics")]
        {
            let counts = rig.window_loop.prewarm_counts();
            assert_eq!(counts.start_waits, 1, "{counts:?}");
            assert_eq!(counts.wait_timeouts, 0, "{counts:?}");
        }
    }

    /// F-841 D8: a commit that outlasts `COMMIT_WAIT_MAX` is given up on:
    /// the frame goes on, counted, and reads unwarmed for D3.
    #[test]
    fn a_frame_gives_up_on_a_commit_that_does_not_end() {
        let mut rig = prewarmed();
        let ticket = ticket(&rig);
        assert!(latch(&rig).claim(ticket));
        let presented = rig.presented().len();
        for _ in 0..4 {
            if rig.presented().len() > presented {
                break;
            }
            rig.fire_armed();
            rig.settle();
        }
        assert_eq!(rig.presented().len(), presented + 1, "the frame ran");
        assert!(rig.window_loop.last_submit_unwarmed, "unwarmed for D3");
        #[cfg(feature = "metrics")]
        assert_eq!(rig.window_loop.prewarm_counts().wait_timeouts, 1);
        latch(&rig).release(ticket, true);
    }

    /// The window's next frame, on a display with no period: on the
    /// scheduler's slots.
    fn slot_frame(rig: &mut Rig, x: f32) {
        let presented = rig.presented().len();
        rig.pointer(x);
        rig.settle();
        // The slots space a window's frames apart: in this rig the third of
        // three pointer frames in a row ran six ticks after its move, with
        // the pre-warm on or off.
        for _ in 0..12 {
            if rig.presented().len() > presented {
                break;
            }
            rig.clock.advance(PERIOD);
            rig.tick();
            rig.settle();
        }
        assert_eq!(rig.presented().len(), presented + 1, "the frame ran");
        let call = rig.window_loop.presenter.calls.last();
        assert_eq!(call, Some(&None), "on the slots");
    }

    /// F-884: frames on the slots, armed at each one's end while the
    /// pre-warm is on, are told nothing and count nowhere: no start is
    /// marked there.
    #[cfg(feature = "metrics")]
    #[test]
    fn frames_on_the_slots_are_not_counted_unwarmed() {
        let mut rig = prewarmed();
        let unknown = PaceDisplay {
            period_ns: 0,
            ..DELL
        };
        send_settled(&mut rig, display(unknown));
        let before = rig.window_loop.prewarm_counts();
        for x in [20.0, 30.0, 40.0] {
            assert!(marks(&rig).pending(), "armed");
            slot_frame(&mut rig, x);
        }
        assert_eq!(rig.window_loop.prewarm_counts().unwarmed, before.unwarmed);
    }

    /// F-884: a frame armed while its window was paced and started on the
    /// scheduler's slots (the window moved to a display with no period) has
    /// started for the hook too: a hook that comes during the frame claims
    /// nothing. One the hook was committing as it started waits for that
    /// commit before its first buffer.
    #[test]
    fn a_frame_on_the_slots_starts_for_the_hook_too() {
        for committing in [false, true] {
            let mut rig = prewarmed();
            let ticket = ticket(&rig);
            assert!(marks(&rig).armed(), "armed while paced");
            if committing {
                assert!(latch(&rig).claim(ticket));
            }
            // No arm of the next frame's, so the latch still names this one.
            let now = stamp_ns(rig.clock.now());
            rig.window_loop.pacer.set_prewarm(false, now);
            let unknown = PaceDisplay {
                period_ns: 0,
                ..DELL
            };
            send_settled(&mut rig, display(unknown));
            slot_frame(&mut rig, 20.0);
            assert!(latch(&rig).started(ticket), "started for the hook");
            assert!(!latch(&rig).claim(ticket));
            #[cfg(feature = "metrics")]
            {
                let counts = rig.window_loop.prewarm_counts();
                assert_eq!(
                    (counts.start_waits, counts.wait_timeouts),
                    (u64::from(committing), u64::from(committing)),
                    "{counts:?}"
                );
            }
        }
    }

    /// F-841: the pacer's wait is armed as the next frame's start only
    /// when nothing owed comes sooner: a re-produce owed before it is armed
    /// plain, and the start is armed again, marked, once that is gone. The
    /// same instant armed plain and then as a start reaches the link twice.
    #[test]
    fn only_the_pacers_wait_is_armed_as_a_frame_start() {
        // One lock at a time: the link's log is not reentrant.
        let armed = |rig: &Rig| {
            let log = rig.link.lock();
            (log.armed, log.start, log.arms)
        };
        let mut rig = Rig::paced(DELL);
        rig.settle();
        rig.pointer(10.0);
        rig.settle();
        let (start, frame, _) = armed(&rig);
        let start = start.expect("its start is armed");
        assert_eq!(frame, Some(2));
        let owed = start - Duration::from_micros(500);
        rig.window_loop.retry.due = Some(owed);
        rig.window_loop.wait_start(start);
        assert_eq!(armed(&rig).0, Some(owed));
        assert_eq!(armed(&rig).1, None, "armed plain");
        rig.window_loop.retry.due = None;
        rig.window_loop.wait_start(start);
        assert_eq!(armed(&rig).0, Some(start));
        assert_eq!(armed(&rig).1, Some(2), "as frame 2's start");
        let arms = armed(&rig).2;
        rig.window_loop.wait(Some(start));
        assert_eq!(armed(&rig).1, None, "armed plain");
        rig.window_loop.wait_start(start);
        assert_eq!(armed(&rig).1, Some(2), "and as the start again");
        assert_eq!(armed(&rig).2, arms + 2);
        rig.window_loop.wait_start(start);
        assert_eq!(armed(&rig).2, arms + 2, "the same arm, once");
    }

    /// Each presented reading of a paced frame feeds its pacer: the grid
    /// anchors and learns its period from the gaps, the frames planned on
    /// it are judged (the floor, the startup probe), and the core sees each
    /// note. The slot path's depth and reserve are not fed.
    #[test]
    fn presented_readings_feed_the_pacer() {
        let mut rig = Rig::paced(DELL);
        rig.settle();
        let first = rig.window_loop.core().last_pace().expect("a paced frame");
        rig.reading(1, at(first.target_ns));
        for drawable in 2..=8_u64 {
            let pace = rig.paced_frame(drawable as f32);
            // Each lands on its target.
            rig.reading(drawable, at(pace.target_ns));
        }
        rig.settle();
        let (frame, note) = rig.window_loop.core().last_note().expect("a note");
        assert_eq!(frame, Some(8));
        assert_eq!(note.floor, Some(0), "{note:?}");
        assert!(note.grid_samples > 0, "{note:?}");
        assert_eq!(note.reading.map(|read| read.late), Some(0));
        assert!(note.counts.startup_probes >= 1, "{note:?}");
        assert_eq!(note.drawables, 3);
        assert!(
            !rig.window_loop.presented.reserve_armed,
            "the slot path's reserve is not fed under the pacer"
        );
        assert_eq!(rig.window_loop.presented.published_reserve, None);
        assert_eq!(
            rig.window_loop.scheduler.config().latch_reserve,
            LATCH_RESERVE,
            "nor published"
        );
        let core = rig.window_loop.finish();
        assert_eq!(
            core.last_note().map(|(frame, _)| frame),
            Some(None),
            "the end"
        );
    }

    /// Each G-time a present's poll found done reaches the pacer under its
    /// frame (ADR-050): the frames planned after eight carry the prediction
    /// and are called E + g_hat before their target, and a frame read after
    /// its G-time carries it in its reading. An unpaced loop feeds none.
    #[test]
    fn the_gpu_times_a_present_found_done_feed_the_pacer() {
        let gpu = Duration::from_micros(900);
        let done = |frame_id| {
            let mut done = GpuDone::EMPTY;
            done.push(FrameGpuCost {
                frame_id,
                cost: gpu,
                late_start: None,
            });
            done
        };
        let mut rig = Rig::paced(DELL);
        rig.window_loop.presenter.sentinel = Duration::from_micros(300);
        rig.settle();
        let mut target = rig
            .window_loop
            .core()
            .last_pace()
            .expect("a paced frame")
            .target_ns;
        let mut paces = Vec::new();
        for frame in 2..=16_u64 {
            rig.window_loop.presenter.gpu_done = done(frame - 1);
            let pace = rig.paced_frame(frame as f32);
            // The frame before is read after its G-time came.
            rig.reading(frame - 1, at(target));
            target = pace.target_ns;
            paces.push(pace);
        }
        rig.settle();
        assert_eq!(rig.window_loop.pacer.gpu_prediction(), Some(900_000));
        assert!(
            paces[..8]
                .iter()
                .all(|pace| pace.gpu_predicted_ns.is_none())
        );
        let last = paces.last().expect("frames");
        assert_eq!(last.gpu_predicted_ns, Some(900_000), "{last:?}");
        let margin = last.margin_ns.expect("E");
        assert!(!last.lead_held, "{last:?}");
        assert_eq!(
            i64::try_from(last.target_ns - last.call_ns).expect("a lead"),
            margin + 900_000,
            "{last:?}"
        );
        let (read_id, note) = rig.window_loop.core().last_note().expect("a note");
        assert_eq!(note.reading.and_then(|read| read.gpu_ns), Some(900_000));
        // Its GPU end is its submit's return plus the G-time, not its
        // present call's, which the sentinel holds 0.3 ms after the submit.
        let presenter = &rig.window_loop.presenter;
        let at_present = presenter
            .presented
            .iter()
            .position(|&id| Some(id) == read_id)
            .expect("the read frame was presented");
        assert_eq!(
            note.reading.and_then(|read| read.gpu_end_ns),
            Some(stamp_ns(presenter.submits[at_present]) + 900_000),
            "{note:?}"
        );

        let mut unpaced = Rig::new(false);
        unpaced.settle();
        for frame in 1..=12_u64 {
            unpaced.window_loop.presenter.gpu_done = done(frame);
            unpaced.clock.advance(PERIOD);
            unpaced.pointer(frame as f32);
            unpaced.tick();
            unpaced.settle();
        }
        assert!(unpaced.presented().len() >= 12, "{:?}", unpaced.presented());
        assert_eq!(unpaced.window_loop.pacer.gpu_prediction(), None);
    }

    /// The layer takes the drawables the pacer wants on the window's
    /// display (three on the 165 Hz DELL, two on the 75 Hz LG), configured
    /// again on every move or rate change; a move or a rate change resets
    /// the pacer's grid and gives the scheduler the new period.
    #[test]
    fn a_display_move_or_rate_change_resets_the_pacer_and_the_drawables() {
        let mut rig = Rig::paced(DELL);
        assert_eq!(rig.window_loop.presenter.drawables, [3]);
        rig.settle();
        let first = rig.window_loop.core().last_pace().expect("a paced frame");
        rig.reading(1, at(first.target_ns));
        rig.paced_frame(1.0);
        assert!(rig.window_loop.pacer.grid().anchor_ns().is_some());
        rig.events
            .send(WindowEvent::DisplayChanged {
                display: LG,
                max_drawable_px: Some((3840, 2160)),
            })
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables, [3, 2]);
        assert_eq!(rig.window_loop.pacer.display(), Some(LG));
        assert_eq!(rig.window_loop.pacer.grid().anchor_ns(), None, "a new grid");
        assert_eq!(
            rig.window_loop.scheduler.config().period,
            Duration::from_nanos(LG.period_ns)
        );
        // The same display, its period 5 ns off (another reading of it):
        // within the T/1024 hold, nothing changes.
        rig.events
            .send(WindowEvent::DisplayChanged {
                display: PaceDisplay {
                    period_ns: LG.period_ns + 5,
                    ..LG
                },
                max_drawable_px: Some((3840, 2160)),
            })
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables.len(), 2, "no change");
        let sixty = Duration::from_nanos(16_666_667);
        rig.events
            .send(WindowEvent::FrameIntervalChanged { interval: sixty })
            .expect("queued");
        rig.settle();
        assert_eq!(
            rig.window_loop
                .pacer
                .display()
                .map(|display| display.period_ns),
            Some(16_666_667)
        );
        assert_eq!(rig.window_loop.presenter.drawables, [3, 2, 2]);
        let pace = rig.paced_frame(2.0);
        assert_eq!(pace.period_ns, 16_666_667, "planned on the new rate");
        // The link's interval 10 us off the screen's is within the T/1024
        // hold: the same rate, nothing reset.
        rig.events
            .send(WindowEvent::FrameIntervalChanged {
                interval: Duration::from_nanos(16_676_667),
            })
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables, [3, 2, 2], "held");
        assert_eq!(
            rig.window_loop.pacer.display().map(|d| d.period_ns),
            Some(16_666_667)
        );
    }

    /// A paced frame the loop starts but does not present goes back to the
    /// pacer, which then holds no frame: a failed acquire (retried), a
    /// refusal for display sync off (not retried: nothing is armed), and
    /// a clean build.
    #[test]
    fn a_paced_frame_that_is_not_presented_goes_back_to_the_pacer() {
        let mut rig = Rig::paced(DELL);
        rig.window_loop.presenter.fail = vec![SlotOutcome::AcquireTimeout];
        assert_eq!(rig.window_loop.iterate(), Iteration::Again);
        assert!(rig.presented().is_empty());
        assert!(rig.window_loop.retry.due().is_some(), "a retry is owed");
        assert!(!rig.pacer_waits_for_a_present(), "acquire failure");

        let mut rig = Rig::paced(DELL);
        rig.window_loop.presenter.fail = vec![SlotOutcome::NotVsynced];
        rig.settle();
        assert!(rig.presented().is_empty());
        assert_eq!(rig.window_loop.retry.due(), None, "no retry");
        assert_eq!(rig.link.lock().armed, None, "nothing armed");
        assert!(!rig.pacer_waits_for_a_present(), "not vsynced");

        let mut rig = Rig::paced(DELL);
        rig.window_loop.core_mut().set_clean(true);
        rig.settle();
        assert_eq!(rig.window_loop.core().built(), 1);
        assert!(rig.presented().is_empty());
        assert!(!rig.pacer_waits_for_a_present(), "clean build");
    }

    /// A paced frame whose drawable comes after its planned call (a miss
    /// kept every drawable) is moved by the pacer to the first target whose
    /// call is still ahead: the core sees the moved plan, and the present
    /// call is held to the moved instant rather than made late (kui-frame's
    /// pacing rule 7, F-155). A drawable in time moves nothing.
    #[test]
    fn a_drawable_after_the_call_moves_the_frame_to_a_target_it_can_make() {
        let mut rig = Rig::paced(DELL);
        rig.settle();
        let first = rig.window_loop.core().last_pace().expect("a paced frame");
        rig.reading(1, at(first.target_ns));
        let before = rig.paced_frame(1.0);
        assert_eq!(rig.window_loop.core().replanned(), 0, "in time");
        // The next frame is planned a refresh after it, its call its work
        // estimate (the 2 ms seed) after its start. Its acquire blocks 1.5
        // of the rig's periods (12.5 ms), 10.5 ms past the call: the first
        // call still ahead is 2 DELL refreshes on.
        rig.window_loop.presenter.slow_acquires = 1;
        let moved = rig.paced_frame(2.0);
        let t = DELL.period_ns;
        assert_eq!(rig.window_loop.core().replanned(), 1);
        assert_eq!(moved.target_ns, before.target_ns + 3 * t);
        assert_eq!(
            moved.call_ns,
            moved.target_ns - moved.reserve_ns.unsigned_abs()
        );
        assert_eq!(
            rig.window_loop.presenter.calls.last(),
            Some(&Some(at(moved.call_ns))),
            "held to the moved instant"
        );
        assert_eq!(rig.clock.now(), at(moved.call_ns), "and called there");
        assert_eq!(
            rig.window_loop.core().last_link_target(),
            Some(stamp_ns(at(moved.target_ns))),
            "the host's record reads the moved target"
        );
        assert_eq!(rig.window_loop.pacer.counts().acquire_moves, 2);
    }

    /// Longer than any gap the pacer's grid bridges: a rest.
    const REST_GAP: Duration = Duration::from_secs(2);

    /// `n` paced frames from pointer position `from`.
    fn paced_frames(rig: &mut Rig, from: u8, n: u8) {
        for x in from..from + n {
            rig.paced_frame(f32::from(x));
        }
    }

    /// After a rest the DELL's layer (three drawables) holds two, configured
    /// before the burst's first frame, and three again straight after the
    /// burst's eighth present call, so its ninth frame is the first acquired
    /// with three (F-142). The LG, which wants two, never moves.
    #[test]
    fn after_a_rest_the_dells_layer_holds_two_for_the_bursts_first_eight_frames() {
        let mut rig = Rig::paced(DELL);
        rig.settle();
        paced_frames(&mut rig, 0, 12);
        assert_eq!(rig.window_loop.presenter.drawables, [3], "no rest yet");
        for _ in 0..2 {
            rig.clock.advance(REST_GAP);
            let before = rig.presented().len();
            let configured = rig.window_loop.presenter.drawables.len();
            paced_frames(&mut rig, 0, 20);
            let presenter = &rig.window_loop.presenter;
            assert_eq!(presenter.drawables[configured..], [2, 3]);
            assert_eq!(
                presenter.configured[configured..],
                [before, before + 8],
                "before the burst's first present, straight after its eighth"
            );
        }

        let mut rig = Rig::paced(LG);
        rig.settle();
        for _ in 0..3 {
            paced_frames(&mut rig, 0, 12);
            rig.clock.advance(REST_GAP);
        }
        assert_eq!(rig.window_loop.presenter.drawables, [2]);
    }

    /// A full-screen window on a display that wants two (the LG) gets three
    /// at once (F-166: on the direct path two wait for every flip), keeps
    /// them through rests, and gets two again at once back in a window.
    /// The pacer keeps the display's count.
    #[test]
    fn a_full_screen_window_gets_three_where_its_display_wants_two() {
        let mut rig = Rig::paced(LG);
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables, [2]);
        let presentation = |presentation| WindowEvent::PresentationChanged { presentation };
        rig.events
            .send(presentation(WindowPresentation::Fullscreen))
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables, [2, 3], "at once");
        let path = |rig: &Rig| {
            rig.window_loop
                .pacer
                .reserve()
                .report()
                .current
                .map(|key| key.path.full_screen)
        };
        assert_eq!(path(&rig), Some(true), "the pacer's key is full screen's");
        for _ in 0..3 {
            paced_frames(&mut rig, 0, 12);
            rig.clock.advance(REST_GAP);
        }
        assert_eq!(rig.window_loop.presenter.drawables, [2, 3]);
        assert_eq!(
            rig.window_loop.pacer.display().map(|d| d.drawables()),
            Some(2)
        );
        rig.events
            .send(presentation(WindowPresentation::Windowed))
            .expect("queued");
        rig.settle();
        assert_eq!(
            rig.window_loop.presenter.drawables,
            [2, 3, 2],
            "back at once"
        );
        assert_eq!(path(&rig), Some(false), "and the desktop's");
    }

    /// The measurement arms reach the pacer as named: the call-lead plan
    /// with m held at 1.2 ms calls every paced frame 1.2 ms before its
    /// target and plans no E. The default, the GPU-end plan with no G-time
    /// known, holds its frames (the positive control). The judge rank
    /// reaches the reserve: the DELL's 6 by default, the LG's 1 after a
    /// move and 6 after its mode is set to 120 Hz, an arm's over the
    /// display's through both.
    #[test]
    fn the_pace_arms_reach_the_pacer() {
        let mut rig = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_pace_arms(PacePlan::Call, Some(1_200_000))
        });
        rig.settle();
        let paces: Vec<PaceStart> = (1..=6_u8).map(|x| rig.paced_frame(f32::from(x))).collect();
        assert_eq!(rig.window_loop.pacer.plan(), PacePlan::Call);
        assert!(
            paces
                .iter()
                .all(|pace| pace.reserve_ns == 1_200_000 && pace.margin_ns.is_none()),
            "{paces:?}"
        );

        let mut control = Rig::paced(DELL);
        control.settle();
        let pace = control.paced_frame(1.0);
        assert_eq!(control.window_loop.pacer.plan(), PacePlan::GpuEnd);
        assert!(pace.lead_held && pace.reserve_ns != 1_200_000, "{pace:?}");
        // F-281: the DELL, a fixed 165 Hz display, takes rank 6; moved to
        // the 75 Hz LG, it takes the LG's 1.
        assert_eq!(control.window_loop.pacer.reserve().judge_rank(), 6);
        control
            .events
            .send(WindowEvent::DisplayChanged {
                display: LG,
                max_drawable_px: None,
            })
            .expect("queued");
        control.settle();
        assert_eq!(control.window_loop.pacer.display(), Some(LG));
        assert_eq!(control.window_loop.pacer.reserve().judge_rank(), 1);
        // The LG's mode set to 120 Hz, still fixed: rank 6.
        let fixed_120 = Duration::from_nanos(8_333_333);
        control
            .events
            .send(WindowEvent::FrameIntervalChanged {
                interval: fixed_120,
            })
            .expect("queued");
        control.settle();
        assert_eq!(control.window_loop.pacer.reserve().judge_rank(), 6);

        // F-281's arm reaches the reserve and holds over the display's rank,
        // across a move and a mode change (the LG at 120 Hz would be 6).
        let mut ranked = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_pace_judge_rank(1)
        });
        assert_eq!(ranked.window_loop.pacer.reserve().judge_rank(), 1);
        ranked
            .events
            .send(WindowEvent::DisplayChanged {
                display: LG,
                max_drawable_px: None,
            })
            .expect("queued");
        ranked
            .events
            .send(WindowEvent::FrameIntervalChanged {
                interval: fixed_120,
            })
            .expect("queued");
        ranked.settle();
        assert_eq!(
            ranked
                .window_loop
                .pacer
                .display()
                .map(|display| display.period_ns),
            Some(8_333_333)
        );
        assert_eq!(ranked.window_loop.pacer.reserve().judge_rank(), 1);
    }

    /// A full-screen window on the DELL keeps its three (F-166: on the
    /// direct path two wait for every flip): entering full screen at two
    /// configures three at once, and no rest drops them while it lasts.
    /// Back in a window, leaving configures nothing and the next rest drops.
    #[test]
    fn a_full_screen_window_keeps_its_displays_drawables() {
        let mut rig = Rig::paced(DELL);
        rig.settle();
        rig.clock.advance(REST_GAP);
        paced_frames(&mut rig, 0, 3);
        assert_eq!(rig.window_loop.presenter.drawables, [3, 2]);
        let presentation = |presentation| WindowEvent::PresentationChanged { presentation };
        rig.events
            .send(presentation(WindowPresentation::Fullscreen))
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables, [3, 2, 3], "at once");
        paced_frames(&mut rig, 0, 10);
        rig.clock.advance(REST_GAP);
        paced_frames(&mut rig, 0, 10);
        assert_eq!(
            rig.window_loop.presenter.drawables,
            [3, 2, 3],
            "no rest in full screen drops them"
        );
        rig.events
            .send(presentation(WindowPresentation::Windowed))
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables.len(), 3, "leaving");
        rig.clock.advance(REST_GAP);
        paced_frames(&mut rig, 0, 10);
        assert_eq!(rig.window_loop.presenter.drawables, [3, 2, 3, 2, 3]);
    }

    /// The drop's configure, however slow (wgpu's waits for the GPU work
    /// already submitted), is in no frame's lead or acquire wait: the
    /// burst's first frame is planned on a clock read after it, so the
    /// pacer neither moves it as a frame whose drawable was held (pacing
    /// rule 7) nor plans it again, and its present call is made at its
    /// instant. The plan itself starts the configure's time later.
    #[test]
    fn a_slow_drop_neither_moves_nor_delays_the_bursts_first_frame() {
        let mut rig = Rig::paced(DELL);
        rig.settle();
        paced_frames(&mut rig, 0, 3);
        rig.window_loop.presenter.configure = Duration::from_millis(10);
        rig.clock.advance(REST_GAP);
        let counts = rig.window_loop.pacer.counts();
        let pace = rig.paced_frame(0.0);
        assert_eq!(rig.window_loop.presenter.drawables, [3, 2]);
        assert_eq!(rig.window_loop.core().replanned(), 0, "not moved");
        let after = rig.window_loop.pacer.counts();
        assert_eq!(
            (after.acquire_moves, after.acquire_overruns, after.replans),
            (
                counts.acquire_moves,
                counts.acquire_overruns,
                counts.replans
            ),
            "not moved, not overrun, not planned again"
        );
        assert_eq!(
            rig.window_loop.presenter.calls.last(),
            Some(&Some(at(pace.call_ns)))
        );
        assert_eq!(rig.clock.now(), at(pace.call_ns), "called at its instant");
    }

    /// The pacer's work estimate is each frame's start to its readiness for
    /// the present call: after the submit and the GPU-end ring's take or
    /// commit, where the hold starts. Here the frames take no time to the
    /// submit and the commit 0.3 ms, so the estimate leaves its seed for
    /// 0.3 ms.
    #[test]
    fn the_work_estimate_ends_where_the_hold_starts() {
        let mut rig = Rig::paced(DELL);
        rig.window_loop.presenter.sentinel = Duration::from_micros(300);
        rig.settle();
        for x in 0..kui_frame::MIN_STAGE_COST_SAMPLES {
            rig.paced_frame(x as f32);
        }
        assert_eq!(rig.window_loop.work.p95(), Duration::from_micros(300));
    }

    /// The work estimate's test rig: a paced DELL loop with 11 frames of
    /// 0.3 ms work (the first and 10 more), then `slow` frames of 4 ms in a
    /// row, then `after` frames of 0.3 ms. Returns the after frames'
    /// (start-to-call lead, own work) and the estimate after the slow ones.
    fn after_slow_frames(slow: u8, after: u8) -> (Vec<(Duration, Duration)>, Duration) {
        let mut rig = Rig::paced(DELL);
        rig.window_loop.presenter.sentinel = STALL_WORK;
        rig.settle();
        for x in 0..10_u8 {
            rig.paced_frame(f32::from(x));
        }
        assert_eq!(rig.window_loop.work.p95(), STALL_WORK);
        rig.window_loop.presenter.sentinel = STALL_SLOW;
        for x in 0..slow {
            rig.paced_frame(f32::from(x));
        }
        let estimate = rig.window_loop.work.p95();
        rig.window_loop.presenter.sentinel = STALL_WORK;
        let from = rig.window_loop.presenter.leads.len();
        for x in 0..after {
            rig.paced_frame(f32::from(x));
        }
        (rig.window_loop.presenter.leads[from..].to_vec(), estimate)
    }

    const STALL_WORK: Duration = Duration::from_micros(300);
    const STALL_SLOW: Duration = Duration::from_millis(4);

    /// After a stall, from the very next frame (K = 1: the estimate never
    /// takes a stall), each frame's start-to-call lead is within twice its
    /// own work.
    fn assert_back_within_twice_the_work(leads: &[(Duration, Duration)]) {
        assert!(!leads.is_empty());
        for &(lead, own) in leads {
            assert!(lead <= own * 2, "lead {lead:?} for {own:?} of work");
        }
    }

    /// One slow frame moves no later frame: its sample, above 4 times the
    /// window's median, is left out of the work estimate.
    #[test]
    fn one_slow_frame_is_left_out_of_the_work_estimate() {
        let (leads, estimate) = after_slow_frames(1, 5);
        assert_eq!(estimate, STALL_WORK);
        assert_back_within_twice_the_work(&leads);
    }

    /// A stall of two slow frames in a row is left out too.
    #[test]
    fn a_two_frame_stall_is_left_out_of_the_work_estimate() {
        let (leads, estimate) = after_slow_frames(2, 5);
        assert_eq!(estimate, STALL_WORK);
        assert_back_within_twice_the_work(&leads);
    }

    /// And one of three.
    #[test]
    fn a_three_frame_stall_is_left_out_of_the_work_estimate() {
        let (leads, estimate) = after_slow_frames(3, 5);
        assert_eq!(estimate, STALL_WORK);
        assert_back_within_twice_the_work(&leads);
    }

    /// Four slow frames in a row are a real cost step: the estimate takes
    /// it at the fourth, and the frame after it plans on it.
    #[test]
    fn four_slow_frames_in_a_row_are_a_step_the_estimate_takes() {
        let (leads, estimate) = after_slow_frames(4, 1);
        assert_eq!(estimate, STALL_SLOW, "a step is taken");
        assert_eq!(leads, [(STALL_SLOW, STALL_WORK)], "planned on the step");
    }

    /// The estimate over its sorted window against the full algorithm
    /// (copy the ring, sort for the median, leave out the short spike runs,
    /// sort again) at every sample of a stream with lone stalls, short and
    /// long spike runs, repeats and extremes.
    #[test]
    fn the_work_estimate_matches_a_full_sort_at_every_sample() {
        fn reference(ring: &[u64]) -> Option<Duration> {
            let len = ring.len();
            if len < MIN_STAGE_COST_SAMPLES {
                return None;
            }
            let mut sorted = ring.to_vec();
            sorted.sort_unstable();
            let limit = sorted[len / 2].saturating_mul(WORK_SPIKE_RATIO);
            let mut kept = Vec::new();
            let mut i = 0;
            while i < len {
                let spike = ring[i] > limit;
                let run = ring[i..]
                    .iter()
                    .take_while(|s| (**s > limit) == spike)
                    .count();
                if !spike || run >= WORK_STEP_RUN {
                    kept.extend_from_slice(&ring[i..i + run]);
                }
                i += run;
            }
            kept.sort_unstable();
            let rank = (95 * kept.len()).div_ceil(100).max(1);
            kept.get(rank - 1).map(|ns| Duration::from_nanos(*ns))
        }
        let mut work = WorkEstimate::new(PACED_WORK_SEED);
        let mut ring: Vec<u64> = Vec::new();
        let mut x: u64 = 0x5851_f42d_4c95_7f2d;
        for step in 0..1_000_usize {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let sample = match step % 97 {
                // A lone stall, a run of three, and a step of five.
                10 | 40..=42 | 70..=74 => 30_000_000,
                20 => u64::MAX,
                30 => 0,
                _ if step % 5 == 0 && ring.len() == STAGE_COST_WINDOW => ring[0],
                _ => 1_000_000 + (x >> 44) % 400_000,
            };
            work.record(Duration::from_nanos(sample));
            if ring.len() == STAGE_COST_WINDOW {
                ring.remove(0);
            }
            ring.push(sample);
            assert_eq!(
                work.p95(),
                reference(&ring).unwrap_or(PACED_WORK_SEED),
                "step {step}"
            );
        }
    }

    /// The window's first build, however slow, is a lone spike: once the
    /// estimate leaves its seed it leaves that sample out.
    #[test]
    fn a_slow_first_build_is_left_out_once_the_estimate_is_measured() {
        let mut work = WorkEstimate::new(PACED_WORK_SEED);
        work.record(Duration::from_millis(30));
        for _ in 1..MIN_STAGE_COST_SAMPLES {
            work.record(Duration::from_micros(200));
        }
        assert_eq!(work.p95(), Duration::from_micros(200));
    }

    /// A loop made with no display keeps the scheduler's slots until a
    /// display arrives, then paces its frames on it.
    #[test]
    fn a_window_that_gets_a_display_later_is_paced_from_then_on() {
        let mut rig = Rig::new(false);
        rig.settle();
        assert_eq!(rig.window_loop.presenter.calls, [None]);
        rig.events
            .send(WindowEvent::DisplayChanged {
                display: DELL,
                max_drawable_px: None,
            })
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.presenter.drawables, [3]);
        let pace = rig.paced_frame(1.0);
        assert_eq!(pace.period_ns, DELL.period_ns);
        assert_eq!(rig.window_loop.presenter.calls[1], Some(at(pace.call_ns)));
    }

    /// A covered window (ADR-054 D7), paced or not: covering runs the
    /// core's ingest once, at once, with no frame. A Paint request (a
    /// cell's mark), a redraw request or a focus change is no feed data: it
    /// runs nothing and arms nothing. A feed's data (`WAITING`) a period after the last
    /// ingest runs one at once; the next waits for the 4 Hz timer the loop
    /// arms, unless an inbox fills up (`FILLING`), which ingests at once;
    /// with nothing more it arms nothing. The link stays stopped. Exposure
    /// presents one frame.
    #[test]
    fn a_covered_window_ingests_with_no_frame_until_it_is_exposed() {
        for paced in [false, true] {
            let mut rig = if paced {
                Rig::paced(DELL)
            } else {
                Rig::new(false)
            };
            rig.settle();
            // The first frame's timed read; then the link stops through
            // idle.
            for _ in 0..4 {
                if rig.link.lock().armed.is_none() {
                    break;
                }
                rig.fire_armed();
                rig.settle();
            }
            assert_eq!(rig.link.lock().armed, None, "paced {paced}");
            let ingests = rig.window_loop.core().ingests();
            let ingested = |rig: &Rig| rig.window_loop.core().ingests() - ingests;
            rig.events
                .send(WindowEvent::Occluded { occluded: true })
                .expect("queued");
            rig.settle();
            assert_eq!(ingested(&rig), 1, "the cover's, at once");
            assert_eq!(rig.link.lock().armed, None);
            let presented = rig.presented().len();
            rig.wake.signal(WakeReason::PAINT);
            rig.events
                .send(WindowEvent::RedrawRequested)
                .expect("queued");
            let now = rig.clock.now();
            rig.events
                .send(WindowEvent::Input(InputEvent::WindowFocusLost {
                    cause: FocusLossCause::Elsewhere,
                    timestamp: EventTimestamp::new(now, now, 0),
                }))
                .expect("queued");
            rig.settle();
            assert_eq!(ingested(&rig), 1, "no feed data, no ingest");
            assert_eq!(rig.link.lock().armed, None, "nor a timer");
            rig.clock.advance(Duration::from_millis(300));
            rig.wake.signal(WakeReason::WAITING);
            rig.settle();
            assert_eq!(ingested(&rig), 2, "at once");
            assert_eq!(rig.link.lock().armed, None, "nothing more to wait for");
            rig.clock.advance(Duration::from_millis(10));
            rig.wake.signal(WakeReason::WAITING);
            rig.settle();
            let due = rig.link.lock().armed.expect("the 4 Hz timer");
            assert_eq!(
                due,
                rig.clock.now() - Duration::from_millis(10) + COVERED_INGEST_PERIOD
            );
            assert_eq!(ingested(&rig), 2);
            rig.wake.signal(WakeReason::FILLING);
            rig.settle();
            assert_eq!(ingested(&rig), 3, "filling up");
            assert_eq!(rig.link.lock().armed, None, "its timer went with it");
            rig.wake.signal(WakeReason::WAITING);
            rig.settle();
            rig.fire_armed();
            rig.settle();
            assert_eq!(ingested(&rig), 4, "the timer");
            assert_eq!(rig.link.lock().armed, None);
            assert!(!rig.link.lock().running, "no link while covered");
            assert_eq!(rig.presented().len(), presented, "no frame while covered");
            assert_eq!(rig.window_loop.core().built(), 1, "nor a build");
            rig.events
                .send(WindowEvent::Occluded { occluded: false })
                .expect("queued");
            rig.settle();
            for _ in 0..4 {
                if rig.presented().len() > presented || rig.link.lock().armed.is_none() {
                    break;
                }
                rig.fire_armed();
                rig.settle();
            }
            assert_eq!(rig.presented().len(), presented + 1, "one frame");
        }
    }

    /// Every iteration ends with one catch-all hand-off (host-seam note
    /// §3.2): the frame's, and a covered window's ingest's, which builds
    /// no frame.
    #[test]
    fn every_iteration_ends_with_one_hand_off() {
        let mut rig = Rig::new(false);
        let run = |rig: &mut Rig| {
            let mut iterations = 0;
            for _ in 0..16 {
                iterations += 1;
                if matches!(rig.window_loop.iterate(), Iteration::Park) {
                    return iterations;
                }
            }
            panic!("the loop never parked");
        };
        let mut iterations = run(&mut rig);
        assert_eq!(
            rig.window_loop.core().hand_offs(),
            iterations,
            "the first frame's"
        );
        rig.events
            .send(WindowEvent::Occluded { occluded: true })
            .expect("queued");
        iterations += run(&mut rig);
        let ingests = rig.window_loop.core().ingests();
        rig.clock.advance(Duration::from_millis(300));
        rig.wake.signal(WakeReason::WAITING);
        iterations += run(&mut rig);
        assert_eq!(
            rig.window_loop.core().ingests(),
            ingests + 1,
            "a covered ingest"
        );
        assert_eq!(rig.window_loop.core().hand_offs(), iterations);
    }

    /// A covered window builds nothing until it is reported visible; the
    /// report repaints it.
    #[test]
    fn a_covered_window_waits_for_its_visibility_report() {
        let mut rig = Rig::new(true);
        rig.settle();
        assert!(rig.presented().is_empty());
        rig.events
            .send(WindowEvent::Occluded { occluded: false })
            .expect("queued");
        rig.settle();
        assert_eq!(rig.presented(), &[1]);
    }

    /// A pointer move is a frame: the scheduler produces one for it, and
    /// the core sees the event first.
    #[test]
    fn a_pointer_move_presents_a_frame() {
        let mut rig = Rig::new(false);
        rig.settle();
        rig.clock.advance(PERIOD);
        rig.tick();
        rig.settle();
        let before = rig.presented().len();
        rig.clock.advance(PERIOD);
        rig.pointer(10.0);
        rig.tick();
        rig.settle();
        assert_eq!(rig.window_loop.core().events(), 1);
        assert_eq!(rig.presented().len(), before + 1, "the move was presented");
    }

    /// One frame per iteration: a frame that outlasts its slot (its acquire
    /// blocked) is followed by a whole iteration, so the next frame carries
    /// the events that arrived meanwhile, and `SHUTDOWN` ends a core that
    /// asks for every slot.
    #[test]
    fn a_frame_that_outlasts_its_slot_is_followed_by_a_whole_iteration() {
        let mut rig = Rig::new(false);
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::Continue);
        rig.window_loop.presenter.slow_acquires = 4;
        assert_eq!(rig.window_loop.iterate(), Iteration::Again);
        assert_eq!(rig.presented(), &[1], "one frame, then back to the top");
        rig.pointer(10.0);
        assert_eq!(rig.window_loop.iterate(), Iteration::Again);
        assert_eq!(rig.presented(), &[1, 2]);
        assert_eq!(
            rig.window_loop.core().events(),
            1,
            "the move reached the core before the second frame"
        );
        rig.wake.signal(WakeReason::SHUTDOWN);
        assert_eq!(rig.window_loop.iterate(), Iteration::End);
        assert_eq!(rig.presented(), &[1, 2], "no frame after the shutdown");
    }

    /// With nothing to show, the loop stops the link: an idle window takes
    /// no ticks.
    #[test]
    fn an_idle_window_stops_its_link() {
        let mut rig = Rig::new(false);
        rig.settle();
        for _ in 0..6 {
            rig.clock.advance(PERIOD);
            rig.tick();
            rig.settle();
        }
        let log = rig.link.lock();
        assert!(!log.running, "the link is stopped: {log:?}");
    }

    /// A paced loop's link ticks wake nothing (the pacer times its frames),
    /// an unpaced loop's still do while its link runs, and a stopped link's
    /// stray tick wakes nothing either.
    #[test]
    fn a_paced_loop_gets_no_link_wakes_and_an_unpaced_one_still_does() {
        let mut rig = Rig::paced(DELL);
        rig.settle();
        assert_eq!(rig.presented(), &[1]);
        assert!(rig.link.lock().running, "the link runs for the frame");
        for _ in 0..3 {
            rig.clock.advance(PERIOD);
            rig.tick();
        }
        assert!(!rig.wake.pending().contains(WakeReason::LINK));
        let mut rig = Rig::new(false);
        rig.settle();
        assert!(rig.link.lock().running);
        rig.clock.advance(PERIOD);
        rig.tick();
        assert!(rig.wake.pending().contains(WakeReason::LINK));
        for _ in 0..6 {
            rig.clock.advance(PERIOD);
            rig.tick();
            rig.settle();
        }
        assert!(!rig.link.lock().running, "stopped for idle");
        rig.tick();
        assert!(!rig.wake.pending().contains(WakeReason::LINK));
        // Started again for a frame, its ticks wake the loop again.
        rig.pointer(1.0);
        rig.settle();
        assert!(rig.link.lock().running);
        rig.clock.advance(PERIOD);
        rig.tick();
        assert!(rig.wake.pending().contains(WakeReason::LINK));
    }

    /// Under the pacer the link runs while a frame is due or waits for its
    /// timed read, and stops at that read: no tick keeps it, and it does
    /// not run through idle.
    #[test]
    fn a_paced_link_runs_while_frames_flow_and_stops_after_the_last_read() {
        let mut rig = Rig::paced(LG);
        rig.settle();
        assert!(rig.link.lock().running);
        rig.fire_armed();
        rig.settle();
        {
            let log = rig.link.lock();
            assert!(!log.running, "stopped at the timed read: {log:?}");
            assert_eq!((log.starts, log.stops, log.armed), (1, 1, None));
        }
        rig.paced_frame(5.0);
        assert!(rig.link.lock().running, "started for the next frame");
        assert_eq!(rig.link.lock().starts, 2);
        // A covered window stops it at once.
        rig.events
            .send(WindowEvent::Occluded { occluded: true })
            .expect("queued");
        rig.settle();
        assert!(!rig.link.lock().running);
    }

    /// The start the pacer solves for the present deadline `deadline` now
    /// (F-446), with the loop's work estimate.
    fn solved_start(rig: &Rig, deadline: Instant) -> Instant {
        let now = stamp_ns(rig.clock.now());
        let work = u64::try_from(rig.window_loop.work.p95().as_nanos()).expect("work");
        at(rig
            .window_loop
            .pacer
            .present_start(now, work, stamp_ns(deadline))
            .expect("a start"))
    }

    /// Where the loop parks for a present deadline: its solved start, or,
    /// when a rest's drawable drop is due by then, the configure's
    /// allowance before it.
    fn parked_on(rig: &Rig, deadline: Instant) -> Instant {
        let solved = solved_start(rig, deadline);
        let early = solved - REST_CONFIGURE_ALLOWANCE;
        if rig.window_loop.rest.drop_due(early) {
            early
        } else {
            solved
        }
    }

    /// The DELL's loop after a burst and a rest, its core asking for a
    /// frame on the glass at or after `tenths` tenths of a refresh past
    /// the 20th refresh from now. Returns the deadline.
    fn rested_with_a_deadline(rig: &mut Rig, tenths: u32) -> Instant {
        rig.settle();
        paced_frames(rig, 0, 12);
        rig.clock.advance(REST_GAP);
        rig.settle();
        let t = Duration::from_nanos(DELL.period_ns);
        let deadline = rig.clock.now() + t * 20 + t * tenths / 10;
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::PresentAt(deadline));
        rig.settle();
        deadline
    }

    /// F-446: a far present deadline after a rest parks the loop on the
    /// start the pacer solves for it, with nothing else done: no frame, no
    /// configure of the rest's drawable drop, the link stopped, armed the
    /// configure's allowance before that start (the drop is due). Fired,
    /// the drop is configured (here in 0.12 ms, as measured) and the loop
    /// parks on the start itself; fired again, the frame starts there, on
    /// time, and it is the first frame on the glass at or after the
    /// deadline.
    #[test]
    fn a_far_present_deadline_parks_on_its_solved_start() {
        let t = Duration::from_nanos(DELL.period_ns);
        for tenths in [3, 7] {
            let mut rig = Rig::paced(DELL);
            rig.window_loop.presenter.configure = Duration::from_micros(120);
            rig.settle();
            let presented = rig.presented().len() + 12;
            let deadline = rested_with_a_deadline(&mut rig, tenths);
            let configured = rig.window_loop.presenter.drawables.len();
            assert_eq!(rig.window_loop.presenter.drawables, [3], "no drop yet");
            assert_eq!(rig.presented().len(), presented, "no frame");
            let solved = solved_start(&rig, deadline);
            assert!(solved > rig.clock.now() + t * 10, "far");
            {
                let log = rig.link.lock();
                assert!(!log.running, "the link sleeps in the wait: {log:?}");
                assert_eq!(log.armed, Some(solved - REST_CONFIGURE_ALLOWANCE));
                assert_eq!(log.start, None, "the configure's wake is no start");
            }
            rig.fire_armed();
            rig.settle();
            assert_eq!(rig.window_loop.presenter.drawables[configured..], [2]);
            assert_eq!(rig.presented().len(), presented, "no frame yet");
            {
                let log = rig.link.lock();
                assert!(!log.running, "the link sleeps through the configure");
                assert_eq!(log.armed, Some(solved), "{tenths}");
                let next = Some(rig.window_loop.next_frame_id);
                assert_eq!(log.start, next, "the frame's start (F-841)");
            }
            rig.fire_armed();
            rig.settle();
            rig.window_loop.core_mut().set_next_wake(ControlFlow::Break);
            assert_eq!(rig.presented().len(), presented + 1, "{tenths}");
            assert_eq!(
                rig.window_loop.presenter.submits.last(),
                Some(&solved),
                "on time"
            );
            let pace = rig.window_loop.core().last_pace().expect("a paced frame");
            let glass = at(pace.glass_ns);
            assert!(glass >= deadline && glass < deadline + t, "{tenths}");
        }
    }

    /// F-446: input in a present deadline's wait starts its frame at once,
    /// as input always does; the deadline, still pending, parks the loop on
    /// its start again (after the input frame's timed read). A start
    /// deadline beside it parks the loop on whichever comes first, and
    /// fired, each starts its own frame: the present deadline's on the
    /// first glass at or after it, the start deadline's a plain frame,
    /// after which the present deadline parks the loop again.
    #[test]
    fn input_or_an_earlier_start_deadline_comes_before_a_present_deadline() {
        let t = Duration::from_nanos(DELL.period_ns);
        let mut rig = Rig::paced(DELL);
        let deadline = rested_with_a_deadline(&mut rig, 7);
        let parked = parked_on(&rig, deadline);
        assert_eq!(rig.link.lock().armed, Some(parked));
        let presented = rig.presented().len();
        let pace = rig.paced_frame(1.0);
        assert!(at(pace.target_ns) < parked, "input's frame at once");
        for _ in 0..4 {
            if rig.link.lock().armed == Some(solved_start(&rig, deadline)) {
                break;
            }
            rig.fire_armed();
            rig.settle();
        }
        assert_eq!(rig.presented().len(), presented + 1);
        assert_eq!(rig.link.lock().armed, Some(solved_start(&rig, deadline)));
        let next = Some(rig.window_loop.next_frame_id);
        assert_eq!(rig.link.lock().start, next, "the deadline's start (F-841)");
        let early = rig.clock.now() + t * 2;
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::Either {
                start: early,
                present: deadline,
            });
        rig.settle();
        assert_eq!(rig.link.lock().armed, Some(early), "the start first");
        let late = solved_start(&rig, deadline) + t;
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::Either {
                start: late,
                present: deadline,
            });
        rig.settle();
        assert_eq!(
            rig.link.lock().armed,
            Some(solved_start(&rig, deadline)),
            "the present first"
        );
        assert_eq!(rig.presented().len(), presented + 1, "no frame yet");
        // Fired, the present deadline's frame: the first on the glass at or
        // after it.
        rig.fire_armed();
        rig.settle();
        assert_eq!(rig.presented().len(), presented + 2);
        let pace = rig.window_loop.core().last_pace().expect("a paced frame");
        let glass = at(pace.glass_ns);
        assert!(glass >= deadline && glass < deadline + t, "the present's");
        // An earlier start deadline fired: a plain frame, aimed from its
        // start; the present deadline, still pending, parks the loop again.
        let soon = rig.clock.now() + t * 2;
        let far = rig.clock.now() + t * 30;
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::Either {
                start: soon,
                present: far,
            });
        rig.settle();
        assert_eq!(rig.link.lock().armed, Some(soon));
        rig.fire_armed();
        rig.settle();
        assert_eq!(rig.presented().len(), presented + 3);
        let pace = rig.window_loop.core().last_pace().expect("a paced frame");
        assert!(
            at(pace.glass_ns) < soon + t * 4,
            "the start's, aimed from it"
        );
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::PresentAt(far));
        rig.settle();
        // The frame's readings first (as after the input frame above).
        for _ in 0..4 {
            if rig.link.lock().armed == Some(parked_on(&rig, far)) {
                break;
            }
            rig.fire_armed();
            rig.settle();
        }
        assert_eq!(rig.presented().len(), presented + 3, "no frame in the wait");
        assert_eq!(rig.link.lock().armed, Some(parked_on(&rig, far)));
    }

    /// A loop that stops being paced (its display reports no fixed period)
    /// gets its link wakes back, whether its link was running for a frame
    /// or stopped through idle.
    #[test]
    fn a_loop_no_longer_paced_gets_its_link_wakes_back() {
        for idle in [false, true] {
            let mut rig = Rig::paced(DELL);
            rig.settle();
            if idle {
                rig.fire_armed();
                rig.settle();
                assert!(!rig.link.lock().running, "stopped through idle");
            }
            rig.events
                .send(WindowEvent::FrameIntervalChanged {
                    interval: Duration::ZERO,
                })
                .expect("queued");
            rig.pointer(3.0);
            rig.settle();
            assert!(!rig.window_loop.paced(), "idle {idle}");
            assert!(rig.link.lock().running, "idle {idle}");
            rig.clock.advance(PERIOD);
            rig.tick();
            assert!(
                rig.wake.pending().contains(WakeReason::LINK),
                "idle {idle}: the tick wakes the loop"
            );
        }
    }

    /// A window that took a running tick on the scheduler's slots and then
    /// went paced has a quiet link (F-666): the paced display's rate, and a
    /// later rate change on it (120 -> 75 Hz), move the scheduler's period
    /// and budgets, which the last tick of a link counted as ticking would
    /// otherwise hold at the old display's rate.
    #[test]
    fn a_paced_rate_change_after_a_running_tick_moves_the_schedulers_period() {
        const PANEL: PaceDisplay = PaceDisplay {
            id: 1,
            period_ns: 8_333_333,
            kind: RefreshKind::Adaptive,
        };
        let mut rig = Rig::new(false);
        rig.settle();
        assert!(rig.link.lock().running, "the first frame runs the link");
        rig.clock.advance(PERIOD);
        rig.tick();
        rig.settle();
        assert!(!rig.window_loop.paced(), "the slots took a running tick");
        rig.events
            .send(WindowEvent::DisplayChanged {
                display: PANEL,
                max_drawable_px: None,
            })
            .expect("queued");
        rig.settle();
        assert!(rig.window_loop.paced(), "paced on the panel");
        let slow = Duration::from_nanos(13_333_333);
        rig.events
            .send(WindowEvent::FrameIntervalChanged { interval: slow })
            .expect("queued");
        rig.settle();
        assert_eq!(rig.window_loop.scheduler.config().period, slow, "75 Hz");
        assert_eq!(
            rig.window_loop.scheduler.budgets().ui,
            kui_frame::StageBudgets::for_period(slow, LATCH_RESERVE).ui,
            "the 75 Hz UI budget"
        );
    }

    /// A tick the slots' link stored before the window went paced, taken
    /// in the iteration that follows the display, does not mark the
    /// detached link as ticking again: the 75 Hz display's period and
    /// budgets stand (F-666).
    #[test]
    fn a_tick_in_flight_at_a_paced_display_change_keeps_the_displays_period() {
        tick_in_flight(false);
    }

    /// As above, for a tick stored during that iteration's frame, before
    /// the wake slot went quiet, and taken in the next one.
    #[test]
    fn a_tick_in_flight_after_a_paced_display_change_keeps_the_displays_period() {
        tick_in_flight(true);
    }

    /// A slots window that ticked, a tick in flight (stored before the
    /// display change, or `after` it) and a paced 75 Hz display.
    fn tick_in_flight(after: bool) {
        const LG: PaceDisplay = PaceDisplay {
            id: 3,
            period_ns: 13_333_333,
            kind: RefreshKind::Fixed,
        };
        let slow = Duration::from_nanos(LG.period_ns);
        let mut rig = Rig::new(false);
        rig.settle();
        rig.clock.advance(PERIOD);
        rig.tick();
        rig.settle();
        assert!(rig.link.lock().running, "the slots' link runs");
        rig.clock.advance(PERIOD);
        if !after {
            rig.tick();
        }
        rig.events
            .send(WindowEvent::DisplayChanged {
                display: LG,
                max_drawable_px: None,
            })
            .expect("queued");
        rig.settle();
        assert!(rig.window_loop.paced(), "paced on the LG");
        if after {
            // Stored while the slot still woke on ticks.
            rig.tick();
            rig.wake.signal(WakeReason::LINK);
            rig.settle();
        }
        let scheduler = &rig.window_loop.scheduler;
        assert_eq!(scheduler.config().period, slow, "75 Hz (after {after})");
        assert_eq!(
            scheduler.budgets().ui,
            kui_frame::StageBudgets::for_period(slow, LATCH_RESERVE).ui,
            "the 75 Hz UI budget (after {after})"
        );
    }

    /// A drawable's presented time reaches the core under its frame's id.
    #[test]
    fn a_presented_reading_reaches_the_core_under_its_frame() {
        let mut rig = Rig::new(false);
        rig.settle();
        let at = rig.clock.now() + PERIOD;
        rig.reading(1, at);
        rig.settle();
        assert_eq!(rig.window_loop.core().last_presented(), Some((1, Some(at))));
    }

    /// A presented reading that never comes costs one timed wake, a few
    /// refreshes after its present, not a wake per iteration: after it the
    /// idle window arms nothing.
    #[test]
    fn a_reading_that_never_comes_costs_one_timed_wake() {
        let mut rig = Rig::new(false);
        let due = rig.clock.now() + PERIOD * READING_WAIT_REFRESHES;
        rig.settle();
        assert_eq!(rig.presented(), &[1]);
        // Wake through the deadlines the scheduler arms before it.
        for _ in 0..8 {
            let armed = rig.link.lock().armed;
            if armed.is_none_or(|at| at >= due) {
                break;
            }
            rig.fire_armed();
            rig.settle();
        }
        assert_eq!(rig.link.lock().armed, Some(due), "the timed read is armed");
        rig.fire_armed();
        rig.settle();
        assert_eq!(rig.link.lock().armed, None, "no second timed wake");
        rig.settle();
        assert_eq!(rig.link.lock().armed, None, "nor on a later iteration");
    }

    /// A transient acquire failure is retried; the retry presents.
    #[test]
    fn a_failed_acquire_is_retried() {
        let mut rig = Rig::new(false);
        rig.window_loop
            .presenter
            .fail
            .push(SlotOutcome::SurfaceOutdated);
        rig.settle();
        assert!(rig.presented().is_empty());
        assert_eq!(rig.window_loop.core().skipped(), 1);
        rig.clock.advance(PERIOD);
        rig.tick();
        rig.settle();
        // The re-produce is content demand: it waits for the slot's latch
        // point, which the loop armed as its deadline.
        rig.fire_armed();
        rig.settle();
        assert_eq!(rig.presented().len(), 1, "the retry presented");
    }

    /// The first-present hook runs once, at the first frame that is
    /// presented: not at a frame refused before it, and not again.
    #[test]
    fn the_first_present_hook_runs_once_at_the_first_present() {
        use std::sync::atomic::{AtomicU32, Ordering};

        let runs = Arc::new(AtomicU32::new(0));
        let counted = Arc::clone(&runs);
        let mut rig = Rig::with(false, None, |window_loop| {
            window_loop.with_first_present(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            })
        });
        rig.window_loop.presenter.fail.push(SlotOutcome::Occluded);
        rig.settle();
        assert!(rig.presented().is_empty());
        assert_eq!(runs.load(Ordering::SeqCst), 0, "ran before a present");
        rig.clock.advance(PERIOD);
        rig.tick();
        rig.settle();
        rig.fire_armed();
        rig.settle();
        assert_eq!(rig.presented().len(), 1);
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the first present");
        for _ in 0..3 {
            rig.clock.advance(PERIOD);
            rig.pointer(10.0);
            rig.tick();
            rig.settle();
        }
        assert!(rig.presented().len() > 1, "{:?}", rig.presented());
        assert_eq!(runs.load(Ordering::SeqCst), 1, "it ran again");
    }

    /// An acquire refused as occluded before the window's first present is
    /// retried: the system's visibility report can race the first acquire,
    /// and nothing else would re-produce the frame.
    #[test]
    fn an_occluded_skip_before_the_first_present_is_retried() {
        let mut rig = Rig::new(false);
        rig.window_loop.presenter.fail.push(SlotOutcome::Occluded);
        rig.settle();
        assert!(rig.presented().is_empty());
        assert_eq!(rig.window_loop.core().skipped(), 1);
        rig.clock.advance(PERIOD);
        rig.tick();
        rig.settle();
        rig.fire_armed();
        rig.settle();
        assert_eq!(rig.presented().len(), 1, "the retry presented");
    }

    /// A display change restarts the display depth and the learned reserve:
    /// a new refresh rate (`FrameIntervalChanged`), or a new display (the
    /// window moved, `DisplayChanged`), whose id then keys the reserve.
    #[test]
    fn a_display_change_restarts_the_depth_and_the_reserve() {
        let mut rig = Rig::new(false);
        rig.settle();
        let at = rig.clock.now() + PERIOD;
        rig.reading(1, at);
        rig.settle();
        assert!(
            rig.window_loop.presented.reserve_armed,
            "the first exact reading arms the reserve"
        );
        rig.events
            .send(WindowEvent::FrameIntervalChanged {
                interval: PERIOD * 2,
            })
            .expect("queued");
        rig.settle();
        let presented = &rig.window_loop.presented;
        assert!(!presented.reserve_armed, "the reserve follows afresh");
        assert_eq!(presented.depth_estimate, None);
        assert_eq!(presented.reset_at_frame, 1, "frame 1 feeds neither");

        // Frame 2's exact reading arms the reserve again, on the slots.
        rig.pointer(1.0);
        rig.settle();
        for _ in 0..4 {
            if rig.presented().len() == 2 {
                break;
            }
            if rig.link.lock().armed.is_some() {
                rig.fire_armed();
            } else {
                rig.tick();
            }
            rig.settle();
        }
        assert_eq!(rig.presented(), &[1, 2]);
        let at = rig.clock.now() + PERIOD * 2;
        rig.reading(2, at);
        rig.settle();
        assert!(
            rig.window_loop.presented.reserve_armed,
            "an exact reading after the restart arms the reserve"
        );

        rig.events
            .send(WindowEvent::DisplayChanged {
                display: DELL,
                max_drawable_px: None,
            })
            .expect("queued");
        rig.settle();
        let presented = &rig.window_loop.presented;
        assert!(!presented.reserve_armed, "the new display restarts it");
        assert_eq!(presented.reset_at_frame, 2, "frame 2 feeds neither");
        rig.paced_frame(10.0);
        assert_eq!(rig.presented().len(), 3);
        assert_eq!(rig.window_loop.presented.key.display, DELL.id);
    }

    /// The deadline the loop arms for its parked present deadline on the
    /// scheduler's slots: the start of the first slot whose target is at or
    /// after it, as the scheduler steps now (on a copy).
    fn slots_start(rig: &Rig) -> Option<Instant> {
        match rig.window_loop.scheduler.clone().step(rig.clock.now()) {
            Decision::WaitUntil(at) => Some(at),
            _ => None,
        }
    }

    /// Sends `event` to the rig's loop and settles it.
    fn send_settled(rig: &mut Rig, event: WindowEvent) {
        rig.events.send(event).expect("queued");
        rig.settle();
    }

    /// A frame-interval reading of `period_ns`.
    fn rate(period_ns: u64) -> WindowEvent {
        WindowEvent::FrameIntervalChanged {
            interval: Duration::from_nanos(period_ns),
        }
    }

    /// A move to `display`.
    fn display(display: PaceDisplay) -> WindowEvent {
        WindowEvent::DisplayChanged {
            display,
            max_drawable_px: None,
        }
    }

    /// F-446, replacing F-629's, F-635's and F-650's grid reset: a core
    /// parked on a present deadline is told nothing when the display, its
    /// rate or the scheduler's slots move; the loop solves the deadline
    /// again on that iteration, so the armed deadline is the new one at
    /// once. Paced: the pacer's first plan on a new display, rate or kind,
    /// and the scheduler's slots on a display with no period. A duplicate
    /// display and another period-less display move nothing. Each move's
    /// armed deadline differs from the one before it (the positive control:
    /// a deadline kept from the old grid would fail it).
    #[test]
    fn a_parked_present_deadline_follows_every_paced_display_and_rate_move() {
        let send = send_settled;
        let armed = |rig: &Rig| rig.link.lock().armed;
        // The LG, then its mode at twice the rate, the
        // DELL's kind alone, and a display with no period.
        let mut rig = Rig::paced(LG);
        rig.settle();
        paced_frames(&mut rig, 0, 4);
        rig.clock.advance(REST_GAP);
        rig.settle();
        let deadline = rig.clock.now() + Duration::from_millis(900);
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::PresentAt(deadline));
        rig.settle();
        let built = rig.window_loop.core().built();
        let mut last = armed(&rig);
        assert_eq!(last, Some(parked_on(&rig, deadline)), "the LG");
        let half = LG.period_ns / 2;
        let adaptive = PaceDisplay {
            kind: RefreshKind::Adaptive,
            ..DELL
        };
        for (name, event) in [
            ("a new rate", rate(half)),
            ("another display", display(DELL)),
            ("another kind", display(adaptive)),
        ] {
            send(&mut rig, event);
            let now = armed(&rig);
            assert_eq!(now, Some(parked_on(&rig, deadline)), "{name}");
            assert_ne!(now, last, "{name}: moved");
            last = now;
        }
        send(&mut rig, display(adaptive));
        assert_eq!(armed(&rig), last, "a duplicate display moves nothing");
        let unknown = PaceDisplay {
            period_ns: 0,
            ..DELL
        };
        send(&mut rig, display(unknown));
        assert!(!rig.window_loop.paced(), "no period: the slots");
        let now = armed(&rig);
        assert_eq!(now, slots_start(&rig), "no period: the slots' start");
        assert_ne!(now, last, "no period: moved");
        last = now;
        let other = PaceDisplay {
            id: 9,
            period_ns: 0,
            kind: RefreshKind::Adaptive,
        };
        send(&mut rig, display(other));
        assert_eq!(armed(&rig), last, "another period-less display");
        assert_eq!(
            rig.window_loop.core().built(),
            built,
            "no frame for any of it"
        );
    }

    /// F-446, the unpaced half of the test above: a core parked on a
    /// present deadline follows the scheduler's slots after a tick that
    /// moves them to another phase or period, and at a new unpaced rate (a
    /// reading within T/1024 is their period too). Ticks on the grid and a
    /// zero interval move nothing; each move differs from the one before.
    #[test]
    fn a_parked_present_deadline_follows_every_slot_move() {
        let send = send_settled;
        let armed = |rig: &Rig| rig.link.lock().armed;
        // Ticks on the grid, at another phase and at another period, then a
        // rate change, a duplicate within T/1024 and a zero interval (no
        // reading).
        let mut rig = Rig::new(false);
        rig.settle();
        // The first frame's anchor is the open's clock reading: `v` is the
        // first boundary of its grid after its reading, owed, is read.
        let open = rig.clock.now();
        rig.fire_armed();
        rig.settle();
        let mut v = open + PERIOD;
        while v <= rig.clock.now() {
            v += PERIOD;
        }
        let deadline = rig.clock.now() + Duration::from_millis(900);
        rig.window_loop
            .core_mut()
            .set_next_wake(ControlFlow::PresentAt(deadline));
        rig.settle();
        let built = rig.window_loop.core().built();
        let mut last = armed(&rig);
        assert!(last.is_some(), "parked");
        assert_eq!(last, slots_start(&rig), "parked on the slots");
        let lg = Duration::from_nanos(LG.period_ns);
        let tick = |rig: &mut Rig, at: Instant, period: Duration| {
            rig.clock.set(at.max(rig.clock.now()));
            rig.wake.set_link_quiet(false);
            rig.wake.tick(LinkTick {
                timestamp: at,
                target: at + period,
                period,
                native_period: period,
            });
            rig.settle();
        };
        // The link's first tick moves the entry delay alone (T/4 while it
        // ticks, the jitter tolerance before): the next, on the grid too,
        // moves nothing.
        tick(&mut rig, v, PERIOD);
        let now = armed(&rig);
        assert_eq!(now, slots_start(&rig), "the first tick");
        last = now;
        tick(&mut rig, v + PERIOD, PERIOD);
        assert_eq!(armed(&rig), last, "a tick on the grid");
        let w = v + PERIOD * 2 + Duration::from_millis(3);
        tick(&mut rig, w, PERIOD);
        let now = armed(&rig);
        assert_eq!(now, slots_start(&rig), "another phase");
        assert_ne!(now, last, "another phase: moved");
        last = now;
        tick(&mut rig, w + lg, lg);
        let now = armed(&rig);
        assert_eq!(now, slots_start(&rig), "another period");
        assert_ne!(now, last, "another period: moved");
        last = now;
        send(&mut rig, rate(DELL.period_ns));
        let now = armed(&rig);
        assert_eq!(now, slots_start(&rig), "a new rate");
        assert_ne!(now, last, "a new rate: moved");
        last = now;
        // A reading within T/1024 is the slots' period all the same (the
        // native period holds; the grid's cadence takes it).
        send(&mut rig, rate(DELL.period_ns + DELL.period_ns / 2048));
        let now = armed(&rig);
        assert_eq!(now, slots_start(&rig), "within T/1024");
        assert_ne!(now, last, "within T/1024: moved");
        last = now;
        send(&mut rig, rate(0));
        assert_eq!(armed(&rig), last, "no reading");
        assert_eq!(
            rig.window_loop.core().built(),
            built,
            "no frame for any of it"
        );
    }

    /// The slot path's learned reserve reaches the scheduler only while it
    /// is armed: before the first exact reading the scheduler keeps
    /// [`LATCH_RESERVE`]; that reading arms it and the key's m reaches the
    /// scheduler, once; a display change disarms it, and the old key's m,
    /// which the controller still holds, is not published again.
    #[test]
    fn the_slot_reserve_reaches_the_scheduler_only_while_armed() {
        let latch = |rig: &Rig| rig.window_loop.scheduler.config().latch_reserve;
        let mut rig = Rig::new(false);
        rig.settle();
        assert_eq!(rig.window_loop.presented.published_reserve, None);
        assert_eq!(latch(&rig), LATCH_RESERVE);

        let at = rig.clock.now() + PERIOD;
        rig.reading(1, at);
        rig.settle();
        let m = rig
            .window_loop
            .presented
            .reserve
            .reserve_to_schedule()
            .expect("the key's m");
        assert_ne!(m, LATCH_RESERVE, "the key's ceiling, not the default");
        assert_eq!(rig.window_loop.presented.published_reserve, Some(m));
        assert_eq!(latch(&rig), m);
        let now = rig.clock.now();
        assert_eq!(rig.window_loop.presented.settle(now), None, "once");

        rig.events
            .send(WindowEvent::FrameIntervalChanged {
                interval: PERIOD * 2,
            })
            .expect("queued");
        rig.settle();
        let presented = &mut rig.window_loop.presented;
        assert!(!presented.reserve_armed);
        assert_eq!(presented.reserve.reserve_to_schedule(), Some(m));
        presented.published_reserve = None;
        assert_eq!(presented.settle(now), None, "disarmed, not deduplicated");
    }

    /// With `metrics`, each frame's record carries its scheduler slot.
    #[cfg(feature = "metrics")]
    #[test]
    fn each_frame_record_carries_its_slot() {
        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 16));
        let mut rig = Rig::with(false, None, |window_loop| {
            window_loop.with_timings(Arc::clone(&timings))
        });
        rig.settle();
        for x in [1.0, 2.0] {
            rig.clock.advance(PERIOD);
            rig.pointer(x);
            rig.tick();
            rig.settle();
        }
        assert_eq!(rig.presented(), &[1, 2, 3]);
        let mut records = Vec::new();
        timings.ring().latest(8, &mut records);
        let mut slots: Vec<u64> = records.iter().map(|record| record.slot_index).collect();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), 3, "three frames, three slots: {records:?}");
    }

    /// With `metrics`, a paced frame's record reaches the hub's ring.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_paced_frames_record_reaches_the_hub() {
        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 16));
        let mut rig = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_timings(Arc::clone(&timings))
        });
        rig.settle();
        rig.paced_frame(1.0);
        rig.paced_frame(2.0);
        assert_eq!(rig.presented(), &[1, 2, 3]);
        let mut records = Vec::new();
        timings.ring().latest(8, &mut records);
        let ids: Vec<u64> = records.iter().map(|record| record.frame_id).collect();
        assert_eq!(ids, [1, 2, 3]);
    }

    /// With `metrics`, F-961: a paced frame's record carries the start its
    /// loop waited for, and reads how late it started after it; the first
    /// frame, started at once, waited for none.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_paced_frames_record_carries_the_start_it_waited_for() {
        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 16));
        let mut rig = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_timings(Arc::clone(&timings))
        });
        rig.settle();
        rig.pointer(10.0);
        rig.settle();
        let (start, frame) = {
            let log = rig.link.lock();
            (log.armed, log.start)
        };
        let start = start.expect("its start is armed");
        assert_eq!(frame, Some(2), "armed as frame 2's start");
        // The link fires it, and the loop wakes 7 us after it.
        rig.link.lock().armed = None;
        rig.clock.set(start + Duration::from_micros(7));
        rig.wake.deadline(start);
        rig.frame_with_no_park();
        assert_eq!(rig.presented(), &[1, 2]);
        assert_eq!(rig.window_loop.waited_start, None, "taken by the frame");
        rig.settle();
        let mut records = Vec::new();
        timings.ring().latest(8, &mut records);
        let record = |id| {
            *records
                .iter()
                .find(|record| record.frame_id == id)
                .expect("recorded")
        };
        assert_eq!(record(1).start_late_ns(), None, "the first waited for none");
        assert_eq!(record(2).start_waited_ns, stamp_ns(start));
        assert_eq!(record(2).start_late_ns(), Some(7_000));
    }

    /// With `metrics`, F-961: a start whose wait went (the loop parked on
    /// something else after it) is dropped, and a frame that started before
    /// the start last waited for carries none; either way the frame takes
    /// the wait, so no later frame reads it.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_frame_reads_no_start_whose_wait_went_or_had_not_come() {
        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 16));
        let mut rig = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_timings(Arc::clone(&timings))
        });
        rig.settle();
        rig.pointer(10.0);
        rig.settle();
        let start = rig.link.lock().armed.expect("its start is armed");
        assert_eq!(rig.window_loop.waited_start, Some(start));
        rig.window_loop.wait(None);
        assert_eq!(rig.window_loop.waited_start, None, "the wait went");
        // An owed wake armed first keeps the start: the frame still starts
        // there, planned again after that wake.
        let owed = start - Duration::from_micros(500);
        rig.window_loop.retry.due = Some(owed);
        rig.window_loop.wait_start(start);
        assert_eq!(rig.link.lock().armed, Some(owed));
        assert_eq!(rig.window_loop.waited_start, Some(start));
        rig.window_loop.retry.due = None;
        rig.window_loop.wait_start(start);
        // A start planned later than the frame comes.
        rig.window_loop.waited_start = Some(start + Duration::from_millis(5));
        rig.fire_armed();
        rig.frame_with_no_park();
        assert_eq!(rig.presented(), &[1, 2]);
        let mut records = Vec::new();
        timings.ring().latest(8, &mut records);
        let second = records
            .iter()
            .find(|record| record.frame_id == 2)
            .expect("recorded");
        assert_eq!(second.start_waited_ns, 0, "it started before that start");
        assert_eq!(rig.window_loop.waited_start, None, "taken by the frame");
        rig.settle();
    }

    /// With `metrics`, F-961: a frame on the scheduler's slots carries no
    /// waited start, and takes one left from a paced wait.
    #[cfg(feature = "metrics")]
    #[test]
    fn an_unpaced_frame_carries_no_waited_start() {
        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 16));
        let mut rig = Rig::with(false, None, |window_loop| {
            window_loop.with_timings(Arc::clone(&timings))
        });
        rig.window_loop.waited_start = Some(rig.clock.now());
        rig.frame_with_no_park();
        assert_eq!(rig.presented(), &[1]);
        assert_eq!(rig.window_loop.waited_start, None, "taken by the frame");
        rig.settle();
        let mut records = Vec::new();
        timings.ring().latest(8, &mut records);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].start_waited_ns, 0);
    }

    /// With `metrics`, F-961: a covered window's ingest drops a start
    /// waited for before it, so no frame after the cover reads it.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_covered_ingest_drops_the_waited_start() {
        let mut rig = Rig::new(false);
        rig.settle();
        rig.events
            .send(WindowEvent::Occluded { occluded: true })
            .expect("queued");
        rig.settle();
        let ingests = rig.window_loop.core().ingests();
        rig.clock.advance(Duration::from_millis(300));
        rig.wake.signal(WakeReason::WAITING);
        let waited = rig.clock.now();
        for _ in 0..16 {
            // Set before each step, so a park cannot be what drops it.
            rig.window_loop.waited_start = Some(waited);
            let step = rig.window_loop.iterate();
            if rig.window_loop.core().ingests() > ingests {
                assert_eq!(step, Iteration::Again);
                assert_eq!(rig.window_loop.waited_start, None, "dropped by the ingest");
                return;
            }
            assert_ne!(step, Iteration::End);
        }
        panic!("no covered ingest");
    }

    /// With `metrics`, a paced frame's record carries the pacer's reading
    /// (F-451): the first frame, planned before the grid had an anchor, is
    /// unread; a frame the pacer moved after its build (rule 7) reads late
    /// against its moved target.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_paced_frames_record_carries_the_pacers_reading_of_it() {
        use kui_frame::timings::PresentedSource;

        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 16));
        let mut rig = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_timings(Arc::clone(&timings))
        });
        rig.settle();
        let first = rig.window_loop.core().last_pace().expect("a paced frame");
        rig.reading(1, at(first.target_ns));
        let before = rig.paced_frame(1.0);
        let t = DELL.period_ns;
        rig.reading(2, at(before.target_ns + t));
        rig.window_loop.presenter.slow_acquires = 1;
        let moved = rig.paced_frame(2.0);
        assert_eq!(rig.window_loop.core().replanned(), 1, "moved");
        rig.reading(3, at(moved.target_ns + t));
        rig.paced_frame(3.0);
        let mut records = Vec::new();
        timings.ring().latest(8, &mut records);
        let pace = |frame_id| {
            let record = records
                .iter()
                .find(|record| record.frame_id == frame_id)
                .expect("committed");
            assert_eq!(
                record.presented_source,
                PresentedSource::DrawablePresentedTime,
                "frame {frame_id}"
            );
            record.pace
        };
        assert_eq!(pace(1), PaceSample::Unread, "planned off the grid");
        assert_eq!(pace(2), PaceSample::Read { late: 1, floor: 1 });
        assert_eq!(
            pace(3),
            PaceSample::Read { late: 1, floor: 1 },
            "late against its moved target, 3 refreshes after its build's"
        );
        assert_eq!(
            records.last().map(|record| record.pace),
            Some(PaceSample::Unread),
            "frame 4 is not read yet"
        );
        // F-449: each record carries its frame's glass estimate, the moved
        // frame's moved with its target.
        let glass = |frame_id| {
            records
                .iter()
                .find(|record| record.frame_id == frame_id)
                .map(|record| record.glass_ns)
        };
        assert_eq!(glass(1), Some(first.glass_ns));
        assert_eq!(glass(2), Some(before.glass_ns));
        assert_eq!(glass(3), Some(moved.glass_ns), "moved");
        // Frame 2's reading gave the floor: frame 3 slews toward it.
        assert_eq!(before.glass_ns, before.target_ns, "no floor yet");
        assert!(moved.glass_ns > moved.target_ns, "{moved:?}");
    }

    /// With `metrics`, GPU completion timings reported by a later present
    /// amend the earlier frame's [`FrameTimings::gpu_cost_ns`] in the hub.
    #[cfg(feature = "metrics")]
    #[test]
    fn gpu_done_amends_earlier_frame_gpu_cost_in_window_timings() {
        use crate::metrics::window_timings::WindowTimings;
        use crate::window::WindowId;

        let timings = Arc::new(WindowTimings::new(WindowId::next(), PERIOD, 16));
        let mut rig = Rig::with(false, Some(DELL), |window_loop| {
            window_loop.with_timings(Arc::clone(&timings))
        });
        rig.settle();
        let mut done = GpuDone::EMPTY;
        done.push(FrameGpuCost {
            frame_id: 1,
            cost: Duration::from_micros(450),
            late_start: None,
        });
        rig.window_loop.presenter.gpu_done = done;
        rig.paced_frame(1.0);
        let mut records = Vec::new();
        timings.ring().latest(8, &mut records);
        let frame_one = records
            .iter()
            .find(|r| r.frame_id == 1)
            .expect("frame 1 committed");
        assert_eq!(frame_one.gpu_cost_ns, Some(450_000));
        let frame_two = records
            .iter()
            .find(|r| r.frame_id == 2)
            .expect("frame 2 committed");
        assert_eq!(frame_two.gpu_cost_ns, None);
    }

    /// The loop ends when the window's channel closes, or on `SHUTDOWN`,
    /// and tells the core.
    #[test]
    fn the_loop_ends_when_its_channel_closes_or_on_shutdown() {
        let mut rig = Rig::new(false);
        rig.settle();
        drop(rig.events);
        assert_eq!(rig.window_loop.iterate(), Iteration::End);
        let core = rig.window_loop.finish();
        assert!(core.finished());
        assert!(rig.link.lock().stops >= 1);

        let rig = Rig::new(false);
        rig.wake.signal(WakeReason::SHUTDOWN);
        let mut window_loop = rig.window_loop;
        assert_eq!(window_loop.iterate(), Iteration::End);
        assert!(window_loop.finish().finished());
    }

    /// G-time and the join: a fresh ring waits for the frame's own measured
    /// GPU time (the join caps it at a period); a stale ring takes the GPU
    /// budget; nothing measured takes a constant well under the budget,
    /// never above it.
    #[test]
    fn the_gpu_term_follows_the_sample_and_its_cause() {
        // The GPU budget at 120 Hz (2.5 ms) and at 400 Hz (269,232 ns),
        // both computed with m = 1.5 ms.
        let budget = Duration::from_micros(2_500);
        assert_eq!(
            gpu_term(GpuCostSample::Fresh(Duration::from_micros(640)), budget),
            GpuTerm::Measured,
            "the frame's own GPU time, not the newest one's"
        );
        assert_eq!(
            gpu_term(GpuCostSample::Stale, budget),
            GpuTerm::Fixed(budget),
            "a GPU four frames behind keeps the budget"
        );
        assert_eq!(
            gpu_term(GpuCostSample::Unmeasured, budget),
            GpuTerm::Fixed(UNMEASURED_GPU_COST),
            "nothing measured: a constant well under the budget"
        );
        assert!(
            UNMEASURED_GPU_COST * 4 < budget,
            "well under: a fifth at 120 Hz"
        );
        let budget_400 = Duration::from_nanos(269_232);
        assert_eq!(
            gpu_term(GpuCostSample::Unmeasured, budget_400),
            GpuTerm::Fixed(budget_400),
            "never above the budget"
        );
    }

    /// H-3: the first failure of a run is retried at once, a repeat waits
    /// 1, 2, 4, 8, 16, then 32 native periods; 64 quiet periods or a
    /// present end the run.
    #[test]
    fn a_retry_backs_off_to_its_cap_and_a_quiet_run_or_a_present_ends_it() {
        let period = Duration::from_millis(8);
        let mut backoff = RetryBackoff::default();
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..8 {
            let due = backoff.fail(now, period);
            assert!(backoff.take_due(due), "owed until taken");
            waits.push((due - now).as_nanos() / period.as_nanos());
            now = due;
        }
        assert_eq!(waits, [0, 1, 2, 4, 8, 16, 32, 32]);
        now += period * RETRY_FORGET_SLOTS;
        assert_eq!(
            backoff.fail(now, period),
            now,
            "64 quiet periods end the run"
        );
        assert!(backoff.take_due(now));
        assert_eq!(backoff.fail(now, period), now + period, "the run goes on");
        backoff.reset();
        assert_eq!(backoff.due(), None, "a present owes nothing");
        assert_eq!(backoff.fail(now, period), now, "and starts a new run");
    }

    /// H-3: a re-produce is owed once, from its due instant; a failure
    /// while one is owed keeps the earlier one.
    #[test]
    fn a_retry_is_owed_once_from_its_due_instant() {
        let period = Duration::from_millis(8);
        let now = Instant::now();
        let mut backoff = RetryBackoff::default();
        assert_eq!(backoff.fail(now, period), now);
        assert_eq!(backoff.fail(now, period), now, "the earlier one is kept");
        assert!(backoff.take_due(now));
        assert!(!backoff.take_due(now), "owed once");
        let due = backoff.fail(now, period);
        assert_eq!(due, now + period * 2);
        assert!(!backoff.take_due(due - Duration::from_nanos(1)));
        assert!(backoff.take_due(due));
        assert_eq!(backoff.due(), None);
    }

    /// A window's first frame: a failure is retried at once, each repeat
    /// one native period after it, until `FIRST_FRAME_FLAT_RETRY` after the
    /// run's first failure; then the run backs off as any other.
    #[test]
    fn a_first_frame_failure_is_retried_every_period_until_its_flat_window_ends() {
        let period = Duration::from_millis(8);
        let mut backoff = RetryBackoff::default();
        let start = Instant::now();
        let mut now = start;
        let mut flat = Vec::new();
        while now < start + FIRST_FRAME_FLAT_RETRY {
            let due = backoff.fail_first_frame(now, period);
            assert!(backoff.take_due(due), "owed until taken");
            flat.push((due - now).as_nanos() / period.as_nanos());
            now = due;
        }
        assert_eq!(flat[0], 0, "the first failure is retried at once");
        assert!(flat.len() > 30, "{flat:?}");
        assert!(
            flat[1..].iter().all(|&wait| wait == 1),
            "every repeat waits one period: {flat:?}"
        );
        let mut waits = Vec::new();
        for _ in 0..4 {
            let due = backoff.fail_first_frame(now, period);
            assert!(backoff.take_due(due));
            waits.push((due - now).as_nanos() / period.as_nanos());
            now = due;
        }
        assert_eq!(waits, [0, 1, 2, 4], "past the window, the run backs off");
        backoff.reset();
        assert_eq!(
            backoff.fail_first_frame(now, period),
            now,
            "a reset opens a new window"
        );
        assert_eq!(backoff.fail_first_frame(now, period), now, "owed once");
        assert!(backoff.take_due(now));
        assert_eq!(backoff.fail_first_frame(now, period), now + period);
    }

    fn fake_presenter(clock: Arc<ManualClock>) -> FakePresenter {
        FakePresenter {
            clock,
            next_drawable: 1,
            fail: Vec::new(),
            slow_acquires: 0,
            sentinel: Duration::ZERO,
            configure: Duration::ZERO,
            configured: Vec::new(),
            leads: Vec::new(),
            presented: Vec::new(),
            readings: Vec::new(),
            calls: Vec::new(),
            drawables: Vec::new(),
            gpu_done: GpuDone::EMPTY,
            gpu_done_now: GpuDone::EMPTY,
            submits: Vec::new(),
            ended_at_acquire: None,
        }
    }

    fn step_pointer_on<U: UiCore<()>>(
        clock: &ManualClock,
        events: &WindowEventTx,
        wake: &WakeSlot,
        window_loop: &mut WindowLoop<U, FakePresenter>,
        x: f32,
    ) {
        clock.advance(PERIOD);
        let now = clock.now();
        events
            .send(WindowEvent::Input(InputEvent::MouseMoved {
                x,
                y: 0.0,
                timestamp: crate::input::EventTimestamp::new(now, now, 0),
            }))
            .expect("queued");
        wake.tick(kui_frame::LinkTick {
            timestamp: now,
            target: now + PERIOD,
            period: PERIOD,
            native_period: PERIOD,
        });
        while window_loop.iterate() == Iteration::Again {}
    }

    /// A `DisplayChanged` event whose display id, kind and rate stay the same
    /// while `max_drawable_px` changes updates the loop's and core's screen
    /// size without resetting the pacer's learned grid or reconfiguring
    /// drawables (R4 ask 2).
    #[test]
    fn display_changed_at_same_rate_updates_max_drawable_px_without_resetting_pacer() {
        struct RecordingCore {
            inner: StubCore,
            seen_max: Vec<Option<(u32, u32)>>,
        }

        impl UiCore<()> for RecordingCore {
            fn event(&mut self, event: &WindowEvent, now: Instant) -> bool {
                if let WindowEvent::DisplayChanged {
                    max_drawable_px, ..
                } = event
                {
                    self.seen_max.push(*max_drawable_px);
                }
                UiCore::<()>::event(&mut self.inner, event, now)
            }

            fn next_wake(&mut self, now: Instant) -> ControlFlow {
                UiCore::<()>::next_wake(&mut self.inner, now)
            }

            fn build(&mut self, frame: &FrameContext) -> BuildOutcome {
                UiCore::<()>::build(&mut self.inner, frame)
            }

            fn encode(&mut self, target: &mut ()) {
                UiCore::<()>::encode(&mut self.inner, target);
            }

            fn presented_call(&mut self, record: &FrameTimings) {
                UiCore::<()>::presented_call(&mut self.inner, record);
            }
        }

        kui_frame::timings::timing_epoch();
        let clock = Arc::new(ManualClock::new(Instant::now()));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::new();
        let (events, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
        let mut window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core: RecordingCore {
                    inner: StubCore::new(),
                    seen_max: Vec::new(),
                },
                presenter: fake_presenter(Arc::clone(&clock)),
                wake: Arc::clone(&wake),
                events: events_rx,
                link: Box::new(FakeLink(Arc::clone(&link))),
                period: PERIOD,
                occluded: false,
                display: Some(DELL),
                max_drawable_px: Some((3840, 2160)),
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        );
        assert_eq!(window_loop.max_drawable_px(), Some((3840, 2160)));
        while window_loop.iterate() == Iteration::Again {}
        let first = window_loop.core().inner.last_pace().expect("a paced frame");
        window_loop.presenter.readings.push(DrawablePresented {
            drawable_id: 1,
            at: Some(at(first.target_ns)),
            discarded: false,
        });
        while window_loop.iterate() == Iteration::Again {}
        let anchor_before = window_loop.pacer.grid().anchor_ns();
        assert!(anchor_before.is_some(), "pacer grid anchored");
        assert_eq!(window_loop.presenter.drawables, [3]);

        // Resolution/mode change at the same DELL rate: updates max_drawable_px
        // on the loop and core without resetting the pacer grid or drawables.
        events
            .send(WindowEvent::DisplayChanged {
                display: DELL,
                max_drawable_px: Some((5120, 2880)),
            })
            .expect("queued");
        while window_loop.iterate() == Iteration::Again {}
        assert_eq!(window_loop.max_drawable_px(), Some((5120, 2880)));
        assert_eq!(window_loop.core().seen_max, [Some((5120, 2880))]);
        assert_eq!(
            window_loop.pacer.grid().anchor_ns(),
            anchor_before,
            "same-rate mode change keeps the pacer grid"
        );
        assert_eq!(window_loop.presenter.drawables, [3], "no reconfigure");

        // Moving to LG updates max_drawable_px and resets the pacer.
        events
            .send(WindowEvent::DisplayChanged {
                display: LG,
                max_drawable_px: Some((2560, 1440)),
            })
            .expect("queued");
        while window_loop.iterate() == Iteration::Again {}
        assert_eq!(window_loop.max_drawable_px(), Some((2560, 1440)));
        assert_eq!(
            window_loop.core().seen_max,
            [Some((5120, 2880)), Some((2560, 1440))]
        );
        assert_eq!(window_loop.pacer.grid().anchor_ns(), None, "new display");
        assert_eq!(window_loop.presenter.drawables, [3, 2]);
    }

    /// `UiCore::build`'s `RenderOutcome` is stored on `FrameTimings` and
    /// reaches both `UiCore::presented_call` and (with `metrics`) the
    /// `WindowTimings` ring, including skipped acquires, while `present: false`
    /// presents and commits nothing (R4 ask 6).
    #[test]
    fn build_render_outcome_reaches_frame_timings_records() {
        struct OutcomeCore {
            scripted: Vec<BuildOutcome>,
            seen: Vec<(u64, Option<RenderOutcome>)>,
        }

        impl UiCore<()> for OutcomeCore {
            fn event(&mut self, _event: &WindowEvent, _now: Instant) -> bool {
                true
            }

            fn build(&mut self, _frame: &FrameContext) -> BuildOutcome {
                self.scripted.remove(0)
            }

            fn encode(&mut self, _target: &mut ()) {}

            fn presented_call(&mut self, record: &FrameTimings) {
                self.seen.push((record.frame_id, record.render_outcome));
            }
        }

        kui_frame::timings::timing_epoch();
        let clock = Arc::new(ManualClock::new(Instant::now()));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::new();
        let (events, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
        let scripted = vec![
            BuildOutcome::present(Some(RenderOutcome::Full(FullRenderReason::TargetChanged))),
            BuildOutcome::present(Some(RenderOutcome::Damaged(3))),
            BuildOutcome::present(Some(RenderOutcome::Identical)),
            BuildOutcome::skip(Some(RenderOutcome::Identical)),
            BuildOutcome::present(Some(RenderOutcome::Full(FullRenderReason::DamageOverflow))),
        ];
        #[cfg(feature = "metrics")]
        let timings = Arc::new(crate::metrics::window_timings::WindowTimings::new(
            crate::window::WindowId::next(),
            PERIOD,
            16,
        ));
        let window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core: OutcomeCore {
                    scripted,
                    seen: Vec::new(),
                },
                presenter: fake_presenter(Arc::clone(&clock)),
                wake: Arc::clone(&wake),
                events: events_rx,
                link: Box::new(FakeLink(Arc::clone(&link))),
                period: PERIOD,
                occluded: false,
                display: None,
                max_drawable_px: None,
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        );
        #[cfg(feature = "metrics")]
        let mut window_loop = window_loop.with_timings(Arc::clone(&timings));
        #[cfg(not(feature = "metrics"))]
        let mut window_loop = window_loop;

        // Frame 1: opening Full(TargetChanged).
        while window_loop.iterate() == Iteration::Again {}
        // Frame 2: Damaged(3).
        step_pointer_on(&clock, &events, &wake, &mut window_loop, 1.0);
        // Frame 3: Identical with present=true (composite-only owed repaint).
        step_pointer_on(&clock, &events, &wake, &mut window_loop, 2.0);
        // Frame 4: Identical with present=false (skipped build, no present).
        step_pointer_on(&clock, &events, &wake, &mut window_loop, 3.0);
        // Frame 5: Full(DamageOverflow) whose acquire fails transiently.
        window_loop.presenter.fail = vec![SlotOutcome::AcquireTimeout];
        step_pointer_on(&clock, &events, &wake, &mut window_loop, 4.0);

        assert_eq!(
            window_loop.core().seen,
            [
                (
                    1,
                    Some(RenderOutcome::Full(FullRenderReason::TargetChanged))
                ),
                (2, Some(RenderOutcome::Damaged(3))),
                (3, Some(RenderOutcome::Identical)),
            ],
            "presented_call sees each presented frame's render_outcome"
        );
        #[cfg(feature = "metrics")]
        {
            let mut records = Vec::new();
            timings.ring().latest(8, &mut records);
            let summary: Vec<(u64, FrameOutcome, Option<RenderOutcome>)> = records
                .iter()
                .map(|r| (r.frame_id, r.outcome, r.render_outcome))
                .collect();
            assert_eq!(
                summary,
                [
                    (
                        1,
                        FrameOutcome::Submitted,
                        Some(RenderOutcome::Full(FullRenderReason::TargetChanged)),
                    ),
                    (2, FrameOutcome::Submitted, Some(RenderOutcome::Damaged(3))),
                    (3, FrameOutcome::Submitted, Some(RenderOutcome::Identical)),
                    (
                        5,
                        FrameOutcome::SkippedTransient,
                        Some(RenderOutcome::Full(FullRenderReason::DamageOverflow)),
                    ),
                ],
                "metrics ring keeps render_outcome for submitted and skipped frames, omitting frame 4"
            );
        }
    }

    /// Ask 3 (`F-89`) negative control: a presenter whose `take_submission`
    /// returns `None` never invokes `UiCore::submitted`.
    #[test]
    fn unindexed_present_never_calls_ui_core_submitted() {
        let mut rig = Rig::new(false);
        rig.settle();
        rig.clock.advance(PERIOD);
        rig.pointer(1.0);
        rig.tick();
        rig.settle();
        assert_eq!(rig.window_loop.core().presented_calls(), 2);
        assert_eq!(rig.window_loop.core().submitted(), 0);
    }

    #[derive(Debug, PartialEq, Eq)]
    enum SubmitTrace {
        Build(u64),
        Encode(u64),
        Submitted(u64),
        PresentedCall(u64),
        Skipped(u64),
    }

    struct OrderCore {
        outcomes: std::collections::VecDeque<BuildOutcome>,
        active_frame: u64,
        trace: Vec<SubmitTrace>,
        indices: Vec<(u64, String)>,
        record_trace: bool,
    }

    impl UiCore<()> for OrderCore {
        fn event(&mut self, _event: &WindowEvent, _now: Instant) -> bool {
            true
        }
        fn build(&mut self, frame: &FrameContext) -> BuildOutcome {
            self.active_frame = frame.frame_id;
            if self.record_trace {
                self.trace.push(SubmitTrace::Build(frame.frame_id));
            }
            self.outcomes.pop_front().unwrap_or(BuildOutcome::PRESENT)
        }
        fn encode(&mut self, _target: &mut ()) {
            if self.record_trace {
                self.trace.push(SubmitTrace::Encode(self.active_frame));
            }
        }
        fn submitted(&mut self, frame_id: u64, index: wgpu::SubmissionIndex) {
            if self.record_trace {
                self.trace.push(SubmitTrace::Submitted(frame_id));
                self.indices.push((frame_id, format!("{index:?}")));
            }
        }
        fn presented_call(&mut self, record: &FrameTimings) {
            if self.record_trace {
                self.trace.push(SubmitTrace::PresentedCall(record.frame_id));
            }
        }
        fn skipped(&mut self, frame_id: u64, _outcome: SlotOutcome) {
            if self.record_trace {
                self.trace.push(SubmitTrace::Skipped(frame_id));
            }
        }
    }

    struct IndexedFakePresenter {
        clock: Arc<ManualClock>,
        next_drawable: u64,
        fail: Vec<SlotOutcome>,
        queued_indices: std::collections::VecDeque<wgpu::SubmissionIndex>,
        last_submission: Option<wgpu::SubmissionIndex>,
    }

    impl Present for IndexedFakePresenter {
        type Target = ();
        fn acquire(&mut self) -> Result<(), SlotOutcome> {
            match self.fail.pop() {
                Some(outcome) => Err(outcome),
                None => Ok(()),
            }
        }
        fn present(
            &mut self,
            _frame_id: Option<u64>,
            _call_at: Option<Instant>,
            encode: impl FnOnce(&mut ()),
        ) -> Result<Presentation, SlotOutcome> {
            self.last_submission = None;
            encode(&mut ());
            self.last_submission = self.queued_indices.pop_front();
            let now = self.clock.now();
            let drawable_id = self.next_drawable;
            self.next_drawable += 1;
            Ok(Presentation {
                encoded: now,
                submitted: now,
                ready: now,
                present_called: now,
                drawable_id: Some(drawable_id),
                gpu_cost: GpuCostSample::Unmeasured,
                gpu_newest: None,
            })
        }
        fn take_submission(&mut self) -> Option<wgpu::SubmissionIndex> {
            self.last_submission.take()
        }
        fn drop_acquired(&mut self) {}
        fn resize(&mut self, _width: u32, _height: u32) {}
        fn frame_latency(&self) -> u32 {
            1
        }
        fn gpu_done(&self) -> &[FrameGpuCost] {
            &[]
        }
        fn drain_presented(&mut self, _each: impl FnMut(DrawablePresented)) {}
    }

    fn headless_submission_indices() -> Option<[wgpu::SubmissionIndex; 3]> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        else {
            assert!(
                std::env::var_os("KUI_SKIP_METAL_TESTS").is_some_and(|skip| skip == "1"),
                "no GPU adapter: set KUI_SKIP_METAL_TESTS=1 to skip this test"
            );
            return None;
        };
        let (_device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("headless device for submission indices");
        let submit = || {
            queue
                .submit(std::iter::empty())
                .expect("a live device submits")
        };
        Some([submit(), submit(), submit()])
    }

    /// Ask 3 (`F-89`) & Ask 7a: `UiCore::submitted` receives the exact
    /// `(frame_id, SubmissionIndex)` strictly after `encode`/`present` and
    /// strictly before `presented_call`, is never called for clean builds or
    /// skipped acquires, and adds zero steady-frame heap allocations.
    #[test]
    fn ui_core_submitted_receives_exact_index_strictly_between_encode_and_presented_call() {
        #[cfg(target_os = "macos")]
        let _device_lock = crate::graphics::METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some([idx1, idx2, idx_alloc]) = headless_submission_indices() else {
            return;
        };
        let idx1_dbg = format!("{idx1:?}");
        let idx2_dbg = format!("{idx2:?}");
        assert_ne!(idx1_dbg, idx2_dbg);

        kui_frame::timings::timing_epoch();
        let clock = Arc::new(ManualClock::new(Instant::now()));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::new();
        let (events, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
        let mut window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core: OrderCore {
                    outcomes: std::collections::VecDeque::from([
                        BuildOutcome::PRESENT,
                        BuildOutcome::SKIP,
                        BuildOutcome::PRESENT,
                        BuildOutcome::PRESENT,
                    ]),
                    active_frame: 0,
                    trace: Vec::with_capacity(16),
                    indices: Vec::with_capacity(4),
                    record_trace: true,
                },
                presenter: IndexedFakePresenter {
                    clock: Arc::clone(&clock),
                    next_drawable: 1,
                    fail: Vec::new(),
                    queued_indices: std::collections::VecDeque::from([idx1, idx2, idx_alloc]),
                    last_submission: None,
                },
                wake: Arc::clone(&wake),
                events: events_rx,
                link: Box::new(FakeLink(Arc::clone(&link))),
                period: PERIOD,
                occluded: false,
                display: None,
                max_drawable_px: None,
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        );

        let drive_slot = |wloop: &mut WindowLoop<OrderCore, IndexedFakePresenter>, x: f32| {
            clock.advance(PERIOD);
            let now = clock.now();
            events
                .send(WindowEvent::Input(InputEvent::MouseMoved {
                    x,
                    y: 0.0,
                    timestamp: EventTimestamp::new(now, now, 0),
                }))
                .expect("queued");
            wake.tick(LinkTick {
                timestamp: now,
                target: now + PERIOD,
                period: PERIOD,
                native_period: PERIOD,
            });
            while wloop.iterate() == Iteration::Again {}
        };

        while window_loop.iterate() == Iteration::Again {}
        drive_slot(&mut window_loop, 1.0);
        window_loop.presenter.fail.push(SlotOutcome::AcquireTimeout);
        drive_slot(&mut window_loop, 2.0);
        drive_slot(&mut window_loop, 3.0);

        assert_eq!(
            window_loop.core().trace,
            [
                SubmitTrace::Build(1),
                SubmitTrace::Encode(1),
                SubmitTrace::Submitted(1),
                SubmitTrace::PresentedCall(1),
                SubmitTrace::Build(2),
                SubmitTrace::Build(3),
                SubmitTrace::Skipped(3),
                SubmitTrace::Build(4),
                SubmitTrace::Encode(4),
                SubmitTrace::Submitted(4),
                SubmitTrace::PresentedCall(4),
            ],
            "submitted runs strictly after encode and strictly before presented_call, and never on clean/skipped frames"
        );
        assert_eq!(window_loop.core().indices, [(1, idx1_dbg), (4, idx2_dbg)]);
        assert!(window_loop.presenter.last_submission.is_none());

        // Zero-allocation check for steady-frame submission handoff.
        window_loop.core_mut().record_trace = false;
        clock.advance(PERIOD);
        let now = clock.now();
        events
            .send(WindowEvent::Input(InputEvent::MouseMoved {
                x: 4.0,
                y: 0.0,
                timestamp: EventTimestamp::new(now, now, 0),
            }))
            .expect("queued");
        wake.tick(LinkTick {
            timestamp: now,
            target: now + PERIOD,
            period: PERIOD,
            native_period: PERIOD,
        });
        let before = crate::alloc_counter::thread_snapshot();
        while window_loop.iterate() == Iteration::Again {}
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(
            delta.is_zero(),
            "delivering SubmissionIndex to UiCore::submitted must not allocate: {delta:?}"
        );
    }

    struct SlotTrackingCore {
        next_wake: ControlFlow,
        presented: Vec<(u64, u64, u64)>,
    }

    impl UiCore<()> for SlotTrackingCore {
        fn event(&mut self, _event: &WindowEvent, _now: Instant) -> bool {
            true
        }
        fn next_wake(&mut self, _now: Instant) -> ControlFlow {
            self.next_wake
        }
        fn build(&mut self, _frame: &FrameContext) -> BuildOutcome {
            BuildOutcome::PRESENT
        }
        fn encode(&mut self, _target: &mut ()) {}
        fn presented_call(&mut self, record: &FrameTimings) {
            self.presented
                .push((record.frame_id, record.slot_index, record.link_target));
        }
    }

    fn empty_fake_presenter(clock: &Arc<ManualClock>) -> FakePresenter {
        FakePresenter {
            clock: Arc::clone(clock),
            next_drawable: 1,
            fail: Vec::new(),
            slow_acquires: 0,
            sentinel: Duration::ZERO,
            configure: Duration::ZERO,
            configured: Vec::new(),
            leads: Vec::new(),
            presented: Vec::new(),
            readings: Vec::new(),
            calls: Vec::new(),
            drawables: Vec::new(),
            gpu_done: GpuDone::EMPTY,
            gpu_done_now: GpuDone::EMPTY,
            submits: Vec::new(),
            ended_at_acquire: None,
        }
    }

    fn settle_loop<U: UiCore<()>>(wloop: &mut WindowLoop<U, FakePresenter>) {
        for _ in 0..32 {
            match wloop.iterate() {
                Iteration::Park => return,
                Iteration::Again => {}
                Iteration::End => panic!("loop ended"),
            }
        }
        panic!("loop never parked");
    }

    /// Ask 7 (`0` double presents per slot under a scripted latch): across
    /// burst pointer moves before and after armed latch deadlines, mid-slot
    /// demand wakes after a present, transient acquire failures, and
    /// continuous animation slots, no refresh slot ever receives two presents.
    #[test]
    fn zero_double_presents_per_slot_under_scripted_latch() {
        kui_frame::timings::timing_epoch();
        let clock = Arc::new(ManualClock::new(Instant::now()));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::new();
        let (events, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
        let mut window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core: SlotTrackingCore {
                    next_wake: ControlFlow::Break,
                    presented: Vec::new(),
                },
                presenter: empty_fake_presenter(&clock),
                wake: Arc::clone(&wake),
                events: events_rx,
                link: Box::new(FakeLink(Arc::clone(&link))),
                period: PERIOD,
                occluded: false,
                display: None,
                max_drawable_px: None,
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        );

        settle_loop(&mut window_loop);
        let send_move = |x: f32| {
            let now = clock.now();
            events
                .send(WindowEvent::Input(InputEvent::MouseMoved {
                    x,
                    y: 0.0,
                    timestamp: EventTimestamp::new(now, now, 0),
                }))
                .expect("queued");
        };

        for slot in 1..=24_u32 {
            let slot_start = clock.now() + PERIOD;
            clock.set(slot_start);
            wake.tick(LinkTick {
                timestamp: slot_start,
                target: slot_start + PERIOD,
                period: PERIOD,
                native_period: PERIOD,
            });
            if slot == 12 {
                window_loop.presenter.fail.push(SlotOutcome::AcquireTimeout);
            }
            if slot == 14 {
                window_loop.core_mut().next_wake = ControlFlow::Continue;
            }
            if slot <= 13 {
                for j in 0..5 {
                    send_move((slot * 10 + j) as f32);
                }
            }
            settle_loop(&mut window_loop);

            for sub in 0..3 {
                let armed = {
                    let mut log = link.lock();
                    if log.armed.is_some_and(|at| at < slot_start + PERIOD) {
                        log.armed.take()
                    } else {
                        None
                    }
                };
                if let Some(at) = armed {
                    clock.set(at.max(clock.now()));
                    wake.deadline(at);
                    settle_loop(&mut window_loop);
                }
                let mid = (slot_start + PERIOD / 4 * (sub + 1))
                    .min(slot_start + PERIOD - Duration::from_micros(50));
                if mid > clock.now() {
                    clock.set(mid);
                }
                wake.signal(WakeReason::REBUILD);
                wake.signal(WakeReason::PAINT);
                send_move((slot * 100 + sub) as f32);
                settle_loop(&mut window_loop);
            }
        }

        let presented = &window_loop.core().presented;
        assert!(
            presented.len() >= 15,
            "positive control: scripted latch must present across slots (got {})",
            presented.len()
        );
        let mut seen_slots = std::collections::BTreeSet::new();
        let mut seen_targets = std::collections::BTreeSet::new();
        let mut prev_target = 0_u64;
        for &(frame_id, slot_index, link_target) in presented {
            assert!(
                seen_slots.insert(slot_index),
                "double present on slot_index {slot_index} (frame {frame_id}): {presented:?}"
            );
            assert!(link_target > 0);
            assert!(
                seen_targets.insert(link_target),
                "double present on link_target {link_target} (frame {frame_id}): {presented:?}"
            );
            assert!(
                link_target > prev_target,
                "link_target must strictly advance (prev {prev_target}, frame {frame_id} {link_target})"
            );
            prev_target = link_target;
        }
    }

    struct PacedTargetCore {
        replanned: u64,
        presented_targets: Vec<(u64, u64)>,
    }

    impl UiCore<()> for PacedTargetCore {
        fn event(&mut self, _event: &WindowEvent, _now: Instant) -> bool {
            true
        }
        fn build(&mut self, _frame: &FrameContext) -> BuildOutcome {
            BuildOutcome::PRESENT
        }
        fn encode(&mut self, _target: &mut ()) {}
        fn replanned(&mut self, _frame_id: u64, _pace: PaceStart) {
            self.replanned += 1;
        }
        fn presented_call(&mut self, record: &FrameTimings) {
            self.presented_targets
                .push((record.frame_id, record.link_target));
        }
    }

    /// Ask 7 (`0` double presents per target refresh under paced bursts, late
    /// completions, and missed-target replans): drives the paced loop on DELL
    /// with burst inputs and slow acquires that trigger `acquired_paced`
    /// replans, asserting strictly increasing `link_target` with zero duplicate
    /// target refreshes.
    #[test]
    fn zero_double_presents_per_target_refresh_under_paced_bursts_and_replans() {
        kui_frame::timings::timing_epoch();
        let clock = Arc::new(ManualClock::new(Instant::now()));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::new();
        let (events, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
        let mut window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core: PacedTargetCore {
                    replanned: 0,
                    presented_targets: Vec::new(),
                },
                presenter: empty_fake_presenter(&clock),
                wake: Arc::clone(&wake),
                events: events_rx,
                link: Box::new(FakeLink(Arc::clone(&link))),
                period: PERIOD,
                occluded: false,
                display: Some(DELL),
                max_drawable_px: None,
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        );

        settle_loop(&mut window_loop);

        for step in 1..=20_u32 {
            if step % 5 == 0 {
                window_loop.presenter.slow_acquires = 1;
            }
            for j in 0..4 {
                let now = clock.now();
                events
                    .send(WindowEvent::Input(InputEvent::MouseMoved {
                        x: (step * 10 + j) as f32,
                        y: 0.0,
                        timestamp: EventTimestamp::new(now, now, 0),
                    }))
                    .expect("queued");
            }
            wake.signal(WakeReason::REBUILD);
            wake.signal(WakeReason::PAINT);
            let before = window_loop.core().presented_targets.len();
            settle_loop(&mut window_loop);
            for _ in 0..6 {
                if window_loop.core().presented_targets.len() > before {
                    break;
                }
                let at = link.lock().armed.take().expect("pacer armed deadline");
                clock.set(at.max(clock.now()));
                wake.deadline(at);
                settle_loop(&mut window_loop);
            }
            assert_eq!(
                window_loop.core().presented_targets.len(),
                before + 1,
                "step {step} presented exactly one frame"
            );
            let drawable_id = window_loop.presenter.next_drawable - 1;
            let presented_at = clock.now() + Duration::from_nanos(DELL.period_ns);
            window_loop.presenter.readings.push(DrawablePresented {
                drawable_id,
                at: Some(presented_at),
                discarded: false,
            });
            wake.signal(WakeReason::PAINT);
            settle_loop(&mut window_loop);
        }

        let core = window_loop.core();
        assert!(
            core.presented_targets.len() >= 15,
            "positive control: paced loop presented {} frames",
            core.presented_targets.len()
        );
        assert!(
            core.replanned >= 2,
            "positive control: slow acquires must trigger missed-target replans (got {})",
            core.replanned
        );
        let mut prev_target = 0_u64;
        for &(frame_id, link_target) in &core.presented_targets {
            assert!(
                link_target > prev_target,
                "double or backwards target refresh (prev {prev_target}, frame {frame_id} target {link_target}): {:?}",
                core.presented_targets
            );
            prev_target = link_target;
        }
    }

    struct AppearanceCore {
        pending_bg: Option<kui_types::Color>,
        themes: Vec<crate::window::SystemColorScheme>,
        preferences: Vec<(bool, bool)>,
        actives: Vec<bool>,
        builds: u32,
    }

    impl UiCore<()> for AppearanceCore {
        fn event(&mut self, event: &WindowEvent, _now: Instant) -> bool {
            match event {
                WindowEvent::ThemeChanged { scheme } => {
                    self.themes.push(*scheme);
                    self.pending_bg = Some(match scheme {
                        crate::window::SystemColorScheme::Light => {
                            kui_types::Color::rgb(244, 240, 232)
                        }
                        crate::window::SystemColorScheme::Dark => kui_types::Color::rgb(18, 20, 24),
                    });
                    true
                }
                WindowEvent::SystemPreferencesChanged {
                    reduce_motion,
                    low_power,
                } => {
                    self.preferences.push((*reduce_motion, *low_power));
                    true
                }
                // Work left on a resign only.
                WindowEvent::AppActiveChanged { active } => {
                    self.actives.push(*active);
                    !active
                }
                _ => false,
            }
        }

        fn build(&mut self, _frame: &FrameContext) -> BuildOutcome {
            self.builds += 1;
            BuildOutcome::PRESENT
        }

        fn encode(&mut self, _target: &mut ()) {}

        fn take_background(&mut self) -> Option<kui_types::Color> {
            self.pending_bg.take()
        }
    }

    struct BgPresenter {
        inner: FakePresenter,
        backgrounds: Vec<kui_types::Color>,
    }

    impl Present for BgPresenter {
        type Target = ();

        fn acquire(&mut self) -> Result<(), SlotOutcome> {
            self.inner.acquire()
        }

        fn present(
            &mut self,
            frame_id: Option<u64>,
            call_at: Option<Instant>,
            encode: impl FnOnce(&mut ()),
        ) -> Result<Presentation, SlotOutcome> {
            self.inner.present(frame_id, call_at, encode)
        }

        fn drop_acquired(&mut self) {
            self.inner.drop_acquired();
        }

        fn resize(&mut self, width: u32, height: u32) {
            self.inner.resize(width, height);
        }

        fn frame_latency(&self) -> u32 {
            self.inner.frame_latency()
        }

        fn gpu_done(&self) -> &[FrameGpuCost] {
            self.inner.gpu_done()
        }

        fn drain_presented(&mut self, each: impl FnMut(DrawablePresented)) {
            self.inner.drain_presented(each);
        }

        fn set_background(&mut self, color: kui_types::Color) {
            self.backgrounds.push(color);
        }
    }

    /// `F-219`: `with_activity_flags` seeds the loop's motion and power
    /// flags, `SystemPreferencesChanged` updates them, and a background the
    /// core changed on an event reaches `Present::set_background` once.
    #[test]
    fn system_preferences_update_the_loop_activity_and_the_background_reaches_the_presenter() {
        kui_frame::timings::timing_epoch();
        let clock = Arc::new(ManualClock::new(Instant::now()));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::new();
        let (events, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
        let mut window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core: AppearanceCore {
                    pending_bg: None,
                    themes: Vec::new(),
                    preferences: Vec::new(),
                    actives: Vec::new(),
                    builds: 0,
                },
                presenter: BgPresenter {
                    inner: empty_fake_presenter(&clock),
                    backgrounds: Vec::new(),
                },
                wake: Arc::clone(&wake),
                events: events_rx,
                link: Box::new(FakeLink(Arc::clone(&link))),
                period: PERIOD,
                occluded: false,
                display: None,
                max_drawable_px: None,
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        )
        .with_activity_flags(true, false);

        assert!(window_loop.activity().reduce_motion);
        assert!(!window_loop.activity().low_power);
        while window_loop.iterate() == Iteration::Again {}
        assert!(
            window_loop.presenter().backgrounds.is_empty(),
            "control: no background before the core changes one"
        );

        events
            .send(WindowEvent::ThemeChanged {
                scheme: crate::window::SystemColorScheme::Light,
            })
            .expect("queued");
        events
            .send(WindowEvent::SystemPreferencesChanged {
                reduce_motion: false,
                low_power: true,
            })
            .expect("queued");
        clock.advance(PERIOD);
        while window_loop.iterate() == Iteration::Again {}

        assert_eq!(
            window_loop.core().themes,
            [crate::window::SystemColorScheme::Light]
        );
        assert_eq!(window_loop.core().preferences, [(false, true)]);
        assert!(!window_loop.activity().reduce_motion);
        assert!(window_loop.activity().low_power);
        assert_eq!(
            window_loop.presenter().backgrounds,
            [kui_types::Color::rgb(244, 240, 232)]
        );
    }

    /// F-1085: the app's state reaches the core in order, and a frame runs
    /// only when the core's handlers left work (its `event` returned true).
    #[test]
    fn the_app_s_active_state_reaches_the_core_and_runs_a_frame_only_for_work_left() {
        kui_frame::timings::timing_epoch();
        let clock = Arc::new(ManualClock::new(Instant::now()));
        let link = Arc::new(Mutex::new(LinkLog::default()));
        let wake = WakeSlot::new();
        let (events, events_rx) =
            create_window_channel(Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>);
        let mut window_loop = WindowLoop::with_clock(
            WindowLoopParts {
                core: AppearanceCore {
                    pending_bg: None,
                    themes: Vec::new(),
                    preferences: Vec::new(),
                    actives: Vec::new(),
                    builds: 0,
                },
                presenter: BgPresenter {
                    inner: empty_fake_presenter(&clock),
                    backgrounds: Vec::new(),
                },
                wake: Arc::clone(&wake),
                events: events_rx,
                link: Box::new(FakeLink(Arc::clone(&link))),
                period: PERIOD,
                occluded: false,
                display: None,
                max_drawable_px: None,
                gpu_prewarm: kui_frame::GpuPrewarm::default(),
            },
            Box::new(SharedClock(Arc::clone(&clock))),
        );
        while window_loop.iterate() == Iteration::Again {}
        let settled = window_loop.core().builds;

        events
            .send(WindowEvent::AppActiveChanged { active: true })
            .expect("queued");
        clock.advance(PERIOD);
        while window_loop.iterate() == Iteration::Again {}
        assert_eq!(window_loop.core().actives, [true]);
        assert_eq!(window_loop.core().builds, settled, "no work left, no frame");

        events
            .send(WindowEvent::AppActiveChanged { active: false })
            .expect("queued");
        clock.advance(PERIOD);
        while window_loop.iterate() == Iteration::Again {}
        assert_eq!(window_loop.core().actives, [true, false]);
        assert_eq!(
            window_loop.core().builds,
            settled + 1,
            "the work the resign left, one frame"
        );
    }
}
