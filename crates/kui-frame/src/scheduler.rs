//! The FrameScheduler (V1-D04, V1-D09): a pure state machine that the host
//! steps once per loop iteration with one `Instant`.
//!
//! Rules:
//! - One frame per slot. A clean frame (nothing published) gives its slot
//!   back.
//! - Missed slots are skipped, never queued: the next frame goes in the slot
//!   containing `now`.
//! - Produce at the top of the loop when due. With work pending the answer
//!   is `Produce` or `WaitUntil(t)` with `t > now`, never `Idle` (no park).
//! - While the link ticks, a slot whose tick has not come starts a quarter
//!   period after its extrapolated V(k): a tick, which arrives just after
//!   its vsync, starts its own frame, and the timer only backs it up.
//! - The link stops after `idle_slots_before_stop` idle slots. Input while
//!   it is stopped produces at once from the extrapolated slot (MR-22).
//!   Capped Ambient and caret registrations can produce with the link
//!   stopped, on slots extrapolated from its last tick. Phase drift is
//!   harmless at these rates (at most 30 fps); input restarts the link,
//!   whose next tick re-anchors the slots.
//! - Input is scheduled on its main-thread receive time, never on the OS
//!   event time the host also passes, which precedes it by the OS's
//!   dispatch delay and serves latency attribution only. Key input
//!   produces at once. A pointer event produces at once when its slot is
//!   free, and at the next slot's start when another frame took it,
//!   unless its successor may land before
//!   L(k) = V(k+1) − (p95(u+r+g) + m + h + a) in the slot its frame would take.
//!   Then the frame waits for the successor, which takes both, and
//!   produces at L(k) if none comes, which makes the same vsync. The
//!   successor produces at once, unless under LateLatch it waits in turn
//!   (for its own successor, or for L(k) while the pointer is fast), as an
//!   event in its own slot may. An event whose slot another frame took may
//!   wait under either input rule; one in its own free slot only under
//!   LateLatch, after a non-quiet slot, and only while the cadence is faster than
//!   the refresh rate (a smoothed gap under 7/8 T). The successor is
//!   predicted from that cadence: one smoothed gap after the event, give or
//!   take three envelopes of its recent jitter, and the window opens no
//!   later than T after the event, since the pointer may speed up. Under
//!   LateLatch, while the pointer is faster than the refresh rate (2 or
//!   more distinct receipts in the previous slot), the slot's frame waits for
//!   L(k) and takes the newest event; Bypass never late-latches. Content-only
//!   demand also produces at L(k). Registration-driven frames produce at the tick,
//!   and at L(k) while the pointer is active (an event in the previous two
//!   slots, or its next event may land before L(k)), under either input
//!   rule: a pointer event before L(k) then produces at once, in a frame
//!   that also fires the due registrations.
//! - Every frame targets the next refresh, V(k+1). A serial chain longer
//!   than the slot latches at V(k) and may miss that refresh; it never adds
//!   a refresh of content age.
//! - A covered window (occluded or minimized) produces no frame and runs no
//!   link, but keeps taking what its producers send, so they never wait on
//!   it (ADR-054 D7). Covering takes one ingest-only step,
//!   [`Decision::Ingest`], at once. After it, a feed's data waiting
//!   ([`SchedulerEvent::FeedWaiting`]: an inbox's or latest map's first
//!   write since the last step) asks for one at most every
//!   [`COVERED_INGEST_PERIOD`] (4 Hz) from the last, and an inbox filling
//!   up ([`SchedulerEvent::InboxFilling`]) for one at once. Other content
//!   demand (a cell's write, an edit) and registrations wait for the
//!   exposure frame: their values are in place already. With no feed data
//!   it asks for nothing: the timer is armed by a feed, never free-running.
//!   Exposure produces one frame from the state as it is.

use std::time::{Duration, Instant};

use crate::activity::ActivityState;
use crate::cost_join::RenderCost;
use crate::demand::{ControlFlow, FrameDemand, Lane};
use crate::info::{FrameInfo, FrameKind, SlotIndex};
use crate::latch::{LATCH_RESERVE, StageBudgets, StageCostEstimator, latch_point, latch_reserve};
use crate::slot::{Anchor, Slot, times};
use crate::vsync::rate::NATIVE_PERIOD_PRECISION_DIVISOR;
use crate::vsync::{LinkTick, sanitize_period};

/// While the link ticks, a slot starts at its tick, or this fraction of the
/// period after its extrapolated V(k) if the tick is late or skipped. A
/// tick therefore drives production, and the timer only backs it up.
const TICK_GRACE_DIVISOR: u32 = 4;

/// Tolerance for link timestamp jitter in nanoseconds (`TICK_JITTER_TOLERANCE`).
const TICK_JITTER_TOLERANCE_NS: u64 = 250_000;

/// Tolerance for link timestamp jitter, far below any stage budget. A
/// frame produced no earlier than this before a tick's timestamp belongs to
/// that tick's slot, and without ticks an extrapolated slot starts this long
/// after its extrapolated V(k).
const TICK_JITTER_TOLERANCE: Duration = Duration::from_nanos(TICK_JITTER_TOLERANCE_NS);

/// How long the slots may extrapolate a stopped link's last tick before a
/// timed registration's frame restarts the link to anchor them again. A
/// tick's period differs from the display's by the two clocks' drift, tens
/// of ppm, while a clock parked for minutes would see its labels slide a
/// refresh. The restart comes at the first timed frame past the bound, so
/// the slots extrapolate up to the bound plus the gap between timed frames
/// (a 1 Hz clock: about 2 s, 100 us at 50 ppm), well under
/// [`TICK_JITTER_TOLERANCE`]; at most one restart a second while only timed
/// frames run (a 1 Hz clock: one every other second).
const STALE_SLOTS_AFTER: Duration = Duration::from_secs(1);

/// Pointer receipts in one slot from which the pointer counts as faster than
/// the refresh rate, so the next slot's frame late-latches at L(k). Reports
/// that share the newest receipt (a pan's start and first update) count once.
const FAST_POINTER_EVENTS: u32 = 2;

/// Slots after a pointer event in which the pointer is active: their
/// registration frames wait for L(k), so its next event rides them. Two
/// cover a pointer at half the refresh rate before its cadence is known;
/// after that, the predicted successor paces them too.
const ACTIVE_POINTER_SLOTS: u64 = 2;

/// The newest gap's weight in the pointer's smoothed cadence: 1/4.
const CADENCE_SMOOTHING: u32 = 4;

/// Gaps enter the cadence capped at this many periods, which still
/// measures a pointer at a quarter of the refresh rate, jitter included.
const CADENCE_MAX_PERIODS: u32 = 4;

/// The pointer's jitter envelope keeps 7/8 of itself per event.
const JITTER_DECAY: (u32, u32) = (7, 8);

/// Jitter envelopes on each side of the predicted successor. With fewer, a
/// jittered pointer's successor can land before L(k) outside the window.
const JITTER_MARGIN: u32 = 3;

/// Under `LateLatch`, an event in its own free slot waits for its successor
/// only while the pointer's smoothed gap is under this fraction of T: 7/8.
/// From there the successor lands in that slot before
/// L(k) = V(k+1) − (p95 + m + h + a) only when jitter pulls it early, so a 125 Hz
/// mouse, or a 120 Hz one whose jitter moves its smoothed gap around T,
/// would hold its events for nothing: they reach the same vsync, only
/// older. A pointer well faster than the refresh rate (240 Hz: T/2) still
/// waits, since its events share slots.
///
/// The cost of not waiting: a successor that jitter does pull into the slot
/// before L(k) finds it already taken by the event's frame, and lands one
/// vsync late. That is rare at up to ±1 ms of jitter: the T0 sweeps of 120
/// and 125 Hz pointers see no such event over their fixed sequence of
/// offsets.
const OWN_SLOT_GAP: (u32, u32) = (7, 8);

/// A gap longer than T and than this many smoothed gaps is a pause: the
/// cadence starts over, so a stale envelope does not hold the next event.
/// The first gap after a start-over has no smoothed gap to test: it seeds
/// the cadence whatever its length (capped at `CADENCE_MAX_PERIODS`
/// periods), so a pointer slower than half the refresh rate is measured
/// too. When it is the end of a pause instead (a press, then a drag), the
/// jitter envelope widens as the stream starts and decays over it.
const PAUSE_GAPS: u32 = 2;

/// A covered window's shortest gap between two ingest-only steps on its
/// timer: 4 Hz. An inbox that fills up does not wait for it.
pub const COVERED_INGEST_PERIOD: Duration = Duration::from_millis(250);

/// How pointer input is scheduled (`FrameScheduler::set_input_rule`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputRule {
    /// ADR-047 rule 3: late-latch at L(k) only while the pointer is faster
    /// than the refresh rate (2 or more distinct receipts in the previous slot).
    /// Otherwise a pointer event produces at once when its slot is free,
    /// since waiting for L(k) would only age it. It waits there only after a
    /// non-quiet slot and while the pointer's cadence is well faster than the
    /// refresh rate too (a smoothed gap under 7/8 T) and its successor may
    /// land in that slot
    /// before L(k), which the successor would otherwise find taken. As under
    /// `Bypass`, an event whose slot another frame took waits for such a
    /// successor.
    LateLatch,
    /// The K-latency fallback: every pointer event produces at once when
    /// its slot is free (still one frame per slot), however fast the
    /// pointer. An event whose slot another frame took still waits for a
    /// successor that may land before L(k), and registration frames still
    /// wait for L(k) while the pointer is active, which keeps its slot free.
    Bypass,
}

/// Scheduler parameters. [`SchedulerConfig::for_period`] gives the ADR-047
/// defaults; [`FrameScheduler::new`] sanitizes the period and derives the
/// stage budgets from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerConfig {
    /// The display's native refresh period T, seeded from the monitor; it
    /// sizes the stage budgets. The slot grid runs on the link's cadence
    /// (`LinkTick::period`), which equals T unless the OS runs the link
    /// below the display's maximum.
    pub period: Duration,
    /// Idle slots after which `wants_link` turns false (ADR-047: 2).
    pub idle_slots_before_stop: u32,
    /// The WindowServer latch reserve m, as the scheduler starts; the
    /// window's learned reserve moves it ([`SchedulerEvent::LatchReserve`],
    /// ADR-047 amendment, L5 (2026-11-19)), within its floor and ceiling.
    /// L(k) adds h + a to it ([`latch_reserve`], rule R1).
    /// The stage budgets reserve it too ([`StageBudgets::for_period`]): a
    /// larger m shrinks the stages.
    pub latch_reserve: Duration,
}

impl SchedulerConfig {
    /// The ADR-047 defaults for refresh period `period`.
    pub const fn for_period(period: Duration) -> Self {
        Self {
            period: sanitize_period(period),
            idle_slots_before_stop: 2,
            latch_reserve: LATCH_RESERVE,
        }
    }
}

/// Presented feedback from the render thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Presented {
    /// The frame id the host published.
    pub frame_id: u64,
    /// `presentedTime` when `exact`, else the present-call lower bound.
    pub at: Instant,
    /// Whether `at` is the drawable's `presentedTime` (owner decision 7).
    pub exact: bool,
    /// The frame's render cost, on the present call's feedback (`exact`
    /// false): what the host's [`crate::StageCostJoin`] sums as r. `None`
    /// on an exact reading, and for a frame whose render cost was not
    /// measured. The scheduler does not read it.
    pub render_cost: Option<RenderCost>,
}

/// Everything the scheduler observes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerEvent {
    /// A link tick.
    Link(LinkTick),
    /// External content demand that fired (a mark, a publish, a notify).
    Demand(FrameDemand),
    /// Input the OS saw at `at` and the main thread received at `received`.
    /// The scheduler schedules on `received` alone: the same receipts give
    /// the same frames whatever `at` is.
    Input {
        /// When the input happened: the OS event time the host stamped, or
        /// the receive time when it had none it could trust. It precedes
        /// `received` by the OS's dispatch delay, so it can lie in an
        /// earlier slot. Latency attribution measures from it; the
        /// scheduler does not read it.
        at: Instant,
        /// Main-thread receipt time, on which every scheduling decision is
        /// made. Equal to `at` for input with no OS event time.
        received: Instant,
        /// Pointer motion or pointer button (false: key, IME, a11y action).
        pointer: bool,
    },
    /// The window's geometry changed (resize or scale factor).
    Geometry,
    /// The render thread presented a frame. A host may feed only the newest
    /// feedback it holds when it next runs (kui reads a latest-wins slot once
    /// per loop iteration), so not every presented frame is observed.
    Presented(Presented),
    /// The window's activity changed.
    Activity(ActivityState),
    /// A feed (an inbox or a latest map) has data waiting: its first write
    /// since the window last took it. A covered window ingests it on its
    /// timer. A visible window's frames take it anyway, so it changes
    /// nothing there.
    FeedWaiting,
    /// An inbox's producers filled it to half its capacity: a covered
    /// window ingests at once instead of on its timer. A visible
    /// window's frames drain it anyway, so it changes nothing there.
    InboxFilling,
    /// A host's reading of the display's period (its frame interval).
    /// Ignored while the link ticks, whose ticks carry the cadence and the
    /// native period; on a link that has not ticked since it started, or
    /// that is stopped (idle or occluded), it sets both. A tick taken after
    /// it while `wants_link` is false (sent before the host stopped the
    /// link) then moves the slot phase only, until the link ticks again
    /// while it runs.
    Period(Duration),
    /// Stage costs of one published frame, all three of the same frame (a
    /// host joins them by frame id: [`crate::StageCostJoin`]). The
    /// estimator records u + r + g, so g must not overlap r: it starts at
    /// the present call's return, where r ends. Pass a stage's budget for a
    /// stage you cannot measure. Handoff (h) and drawable acquire (a) are
    /// not reported: L(k) reserves their budgets ([`latch_reserve`]), so a
    /// measured value here would count them twice.
    StageCosts {
        /// UI produce.
        u: Duration,
        /// Render-thread CPU: the check of the publication presented, and
        /// its render after the acquire.
        r: Duration,
        /// GPU execution.
        g: Duration,
    },
    /// The outcome of the last `Produce`: the published frame id, or `None`
    /// when the frame was clean and published nothing.
    Completed {
        /// The published frame id.
        published: Option<u64>,
    },
    /// The combined `ControlFlow` of every active registration (after a
    /// frame fired them, or when one is added, paused or resumed).
    Registrations(ControlFlow),
    /// The latch reserve m the window's learned reserve
    /// ([`crate::ReserveController`]) holds now. It moves L(k), the stage
    /// budgets and the cost estimator's seed; the estimator's samples stay.
    LatchReserve(Duration),
}

/// Produce a frame now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Produce {
    /// What the frame is for.
    pub info: FrameInfo,
    /// The UI produce budget u for this period (steady p99).
    pub budget: Duration,
    /// The latch point of the frame's slot, and what it was computed from
    /// when the frame was produced. A frame can start before it (input, a
    /// tick, the initial frame); a host records it with the frame.
    pub latch: LatchPoint,
}

/// L(k) = V(k+1) − (estimate + reserve), never before V(k), and its two
/// inputs, for one slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatchPoint {
    /// L(k).
    pub at: Instant,
    /// The estimator's p95(u + r + g) in force.
    pub estimate: Duration,
    /// The reserve after the estimate: m + h + a ([`latch_reserve`]).
    pub reserve: Duration,
}

/// A frame a pacer ([`crate::Pacer`]) started, for
/// [`FrameScheduler::produce_paced`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacedFrame {
    /// The refresh it targets.
    pub target: Instant,
    /// When its present call goes: the target less the reserve m.
    pub call: Instant,
    /// The pacer's refresh period.
    pub period: Duration,
    /// The host's estimate of its work from its start to its present call.
    pub work: Duration,
    /// The reserve m it is called with (a negative m reads as zero).
    pub reserve: Duration,
}

/// What a paced window's pending demand wants
/// ([`FrameScheduler::paced_due`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacedDue {
    /// A frame that starts at or after this instant.
    Start(Instant),
    /// A frame on the glass at or after `present` (a registration's
    /// `ControlFlow::PresentAt`), which the pacer solves to a start; with
    /// `start`, or one that starts at or after that, whichever comes first.
    Present {
        /// The present deadline, on the frame's sample clock.
        present: Instant,
        /// A start deadline pending with it.
        start: Option<Instant>,
    },
}

/// What a [`Decision::WaitUntil`] waits for ([`FrameScheduler::wait_cause`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitCause {
    /// L(k), the latch point of the slot it waits in.
    Latch,
    /// The next slot's start plus the entry delay: the backup for a tick
    /// that has not come.
    Backup,
    /// A registration's own deadline: a `ControlFlow::WaitUntil`, or the
    /// slot a `ControlFlow::PresentAt` (or `Either`'s) takes.
    Registration,
    /// A covered window's next ingest-only step, on its timer.
    Ingest,
}

/// What the host does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Produce a frame, then report `Completed` (and `Registrations`).
    Produce(Produce),
    /// Wait for an event or this instant, whichever comes first.
    WaitUntil(Instant),
    /// Nothing is pending (for a covered window: no feed data since its
    /// last ingest): wait for an event.
    Idle,
    /// The window is covered: take what its producers sent into its state,
    /// with no frame (no build, no publication), then step again.
    Ingest,
}

/// A covered window's ingest-only steps.
#[derive(Clone, Copy, Debug, Default)]
struct CoveredIngest {
    /// A feed's data came while covered, since the last step, or the
    /// window was just covered.
    wanted: bool,
    /// An inbox filled up since the last step: one at once.
    urgent: bool,
    /// When the wanted step is due: the timer, armed by the first feed
    /// data after a step.
    due: Option<Instant>,
    /// The last step.
    last: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Default)]
struct PendingInput {
    key: bool,
    /// Receipt of the newest pending pointer event.
    pointer: Option<Instant>,
}

/// Distinct pointer receipts in one slot (V1-D09's rate test).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PointerSlot {
    index: u64,
    events: u32,
}

/// The pointer's cadence, from which the scheduler predicts when its next
/// event arrives, plus the preceding receipt for the quiet-slot rule; no allocation.
#[derive(Clone, Copy, Debug, Default)]
struct PointerCadence {
    /// Receipt of the newest pointer event.
    last: Option<Instant>,
    /// Receipt immediately before `last`, kept independently of smoothing
    /// so a quiet slot cannot be hidden by a surviving cadence estimate.
    previous: Option<Instant>,
    /// The smoothed gap between events (each capped at
    /// `CADENCE_MAX_PERIODS` periods). `None` before two events, and again
    /// after a pause.
    gap: Option<Duration>,
    /// A decaying peak of how far each gap strayed from the smoothed one:
    /// receipt jitter, or a change of rate.
    jitter: Duration,
}

impl PointerCadence {
    /// Record a receipt without moving the newest event or cadence back
    /// for out-of-order delivery. An older event can still fill the quiet
    /// slot before the newest one.
    fn record(&mut self, received: Instant, period: Duration) {
        let Some(last) = self.last else {
            self.last = Some(received);
            return;
        };
        if received <= last {
            if received < last {
                self.previous = self.previous.max(Some(received));
            }
            return;
        }
        self.previous = Some(last);
        self.last = Some(received);
        let raw = received - last;
        let gap = raw.min(period * CADENCE_MAX_PERIODS);
        self.gap = match self.gap {
            Some(smoothed) if raw <= period || raw <= smoothed * PAUSE_GAPS => {
                let (keep, of) = JITTER_DECAY;
                self.jitter = gap.abs_diff(smoothed).max(self.jitter * keep / of);
                Some(if gap >= smoothed {
                    smoothed + (gap - smoothed) / CADENCE_SMOOTHING
                } else {
                    smoothed - (smoothed - gap) / CADENCE_SMOOTHING
                })
            }
            Some(_) => {
                self.jitter = Duration::ZERO;
                None
            }
            None => Some(gap),
        };
    }

    /// The newest event is the first after a quiet predecessor slot,
    /// regardless of the cadence the earlier burst left behind.
    fn follows_quiet_slot(&self, slot: Slot) -> bool {
        self.previous
            .is_none_or(|previous| slot.begin.saturating_duration_since(previous) > slot.period)
    }

    /// Whether the successor of the pointer event received at `received`
    /// may land in `slot` before L(k) = `latch`.
    ///
    /// It is due one smoothed gap later (T before the cadence is known, and
    /// while the pointer is `fast`), give or take `JITTER_MARGIN` jitter
    /// envelopes. The window opens no later than T after the event, whatever
    /// the cadence, since the pointer may speed up to the refresh rate; it
    /// closes one smoothed gap and the margin after it.
    fn successor_may_land(
        &self,
        received: Instant,
        slot: Slot,
        latch: Instant,
        fast: bool,
    ) -> bool {
        let gap = match self.gap {
            Some(gap) if !fast => gap,
            _ => slot.period,
        };
        let margin = self.jitter * JITTER_MARGIN;
        let earliest = received + gap.saturating_sub(margin).min(slot.period);
        let latest = received + gap + margin;
        latest >= slot.begin && earliest <= latch
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProducedSlot {
    index: u64,
    at: Instant,
    /// Deadline-only registrations run on a stopped link and must not
    /// prolong a link already running for earlier input or content demand.
    keeps_link_alive: bool,
}

#[derive(Clone, Copy, Debug)]
struct Outstanding {
    previous: Option<ProducedSlot>,
    previous_since_tick: bool,
}

/// The per-window frame scheduler. Pure: it never reads a clock.
#[derive(Clone, Debug)]
pub struct FrameScheduler {
    config: SchedulerConfig,
    input_rule: InputRule,
    budgets: StageBudgets,
    costs: StageCostEstimator,
    anchor: Option<Anchor>,
    last_tick: Option<u64>,
    link_active: bool,
    /// The host runs the link (`wants_link`) and it has ticked since it
    /// last started, and has not detached it since ([`Self::link_detached`]).
    ticking: bool,
    /// A host's period reading set the periods after the last tick taken
    /// while the link ran. A tick taken while it is stopped then moves the
    /// phase only.
    reading_since_tick: bool,
    /// A period reading or a display change came since the link last
    /// ticked while it ran: the slots extrapolate a grid the display may
    /// have left (another phase, or a display that reports no period), so
    /// the next timed registration's frame restarts the link
    /// ([`Self::display_changed`]). Slots extrapolated for longer than
    /// [`STALE_SLOTS_AFTER`] restart it too.
    unconfirmed: bool,
    idle_slots: u32,
    produced_since_tick: bool,
    produced: Option<ProducedSlot>,
    outstanding: Option<Outstanding>,
    initial: bool,
    geometry: bool,
    input: Option<PendingInput>,
    content: FrameDemand,
    registrations: ControlFlow,
    /// The latest two slots that received pointer input, newest first.
    pointer_slots: [Option<PointerSlot>; 2],
    pointer_cadence: PointerCadence,
    activity: ActivityState,
    covered: CoveredIngest,
    last_presented: Option<Presented>,
}

impl FrameScheduler {
    /// A scheduler with the initial frame pending and the link wanted. The
    /// period is sanitized; the latch reserve is taken as configured (the
    /// window's learned reserve moves it, ADR-047 amendment, L5
    /// (2026-11-19)).
    pub fn new(config: SchedulerConfig) -> Self {
        let config = SchedulerConfig {
            period: sanitize_period(config.period),
            ..config
        };
        let budgets = StageBudgets::for_period(config.period, config.latch_reserve);
        Self {
            config,
            input_rule: InputRule::LateLatch,
            budgets,
            costs: StageCostEstimator::new(budgets.serial()),
            anchor: None,
            last_tick: None,
            link_active: true,
            ticking: false,
            reading_since_tick: false,
            unconfirmed: false,
            idle_slots: 0,
            produced_since_tick: false,
            produced: None,
            outstanding: None,
            initial: true,
            geometry: false,
            input: None,
            content: FrameDemand::EMPTY,
            registrations: ControlFlow::Break,
            pointer_slots: [None; 2],
            pointer_cadence: PointerCadence::default(),
            activity: ActivityState::ACTIVE,
            covered: CoveredIngest::default(),
            last_presented: None,
        }
    }

    /// Feed one event.
    pub fn observe(&mut self, event: SchedulerEvent) {
        match event {
            SchedulerEvent::Link(tick) => self.on_tick(tick),
            SchedulerEvent::Demand(demand) => {
                if !demand.is_empty() {
                    self.content = self.content.union(demand);
                    self.activate_link();
                }
            }
            SchedulerEvent::FeedWaiting => self.covered.wanted |= self.activity.occluded,
            SchedulerEvent::InboxFilling => self.covered.urgent |= self.activity.occluded,
            SchedulerEvent::Input {
                at: _,
                received,
                pointer,
            } => self.on_input(received, pointer),
            SchedulerEvent::Geometry => {
                self.geometry = true;
                self.activate_link();
            }
            SchedulerEvent::Presented(presented) => self.last_presented = Some(presented),
            SchedulerEvent::Activity(state) => self.on_activity(state),
            SchedulerEvent::Period(period) => self.on_period(period),
            SchedulerEvent::StageCosts {
                u: ui,
                r: render,
                g: gpu,
            } => self.costs.record(ui + render + gpu),
            SchedulerEvent::Completed { published } => self.on_completed(published),
            SchedulerEvent::Registrations(flow) => self.set_registrations(flow),
            SchedulerEvent::LatchReserve(m) => self.set_latch_reserve(m),
        }
    }

    /// A learned m: the stage budgets follow it, and the cost window keeps
    /// its samples (they are measured costs, which m does not change); only
    /// the seed it reports before it has enough moves.
    fn set_latch_reserve(&mut self, m: Duration) {
        if m == self.config.latch_reserve {
            return;
        }
        self.config.latch_reserve = m;
        self.budgets = StageBudgets::for_period(self.config.period, m);
        self.costs.reseed(self.budgets.serial());
    }

    /// Decide what to do at `now`, the host's one clock sample for this
    /// loop iteration. A `Produce` not followed by `Completed` before the
    /// next step counts as published. Its `info.now` is `now`, or `begin`
    /// for a frame labelled into a slot that begins just after `now`.
    pub fn step(&mut self, now: Instant) -> Decision {
        self.outstanding = None;
        if self.activity.occluded {
            return self.covered_step(now);
        }
        if !self.has_pending() {
            return Decision::Idle;
        }
        let current = self.current_slot(now);
        let free = !self.is_consumed(current.index);
        let slot = if free { current } else { current.next() };
        let Some(due) = self.due_in(slot, free) else {
            return Decision::Idle;
        };
        if !free || due > now {
            return Decision::WaitUntil(due);
        }
        // A timed registration's frame (a start or present deadline, all
        // that is pending) leaves a stopped link stopped, unless the slots
        // are unconfirmed (a display change or a period reading since the
        // link last ticked while it ran) or stale (extrapolated from a tick
        // over STALE_SLOTS_AFTER ago): then it restarts it, so its ticks
        // anchor the slots on the display's grid before the next deadline
        // is solved on them (F-446, F-650). The frame keeps no slot busy and
        // the idle count is already past the bound, so the link stops at
        // its first tick, which anchors the slots; a tick that confirms
        // them after a change keeps it for its idle slots (`on_tick`).
        if !self.needs_link() && (self.unconfirmed || self.slots_stale(current.index)) {
            self.activate_link();
        }
        // Inside the tick grace window (or within the jitter tolerance of an
        // extrapolated boundary) the physical slot is already the next one:
        // label the frame by the vsync it can actually make.
        let physical = self.slot_at(now + TICK_JITTER_TOLERANCE);
        let slot = if physical.index > current.index {
            physical
        } else {
            current
        };
        Decision::Produce(self.produce(slot, now))
    }

    /// A covered window's step: an ingest at once after an inbox filled
    /// up; else, once a feed's data came (or the cover), the timer, due a
    /// period after the last ingest (at once when that is past); else
    /// nothing.
    fn covered_step(&mut self, now: Instant) -> Decision {
        let covered = &mut self.covered;
        if std::mem::take(&mut covered.wanted) && covered.due.is_none() {
            covered.due = Some(
                covered
                    .last
                    .map_or(now, |last| now.max(last + COVERED_INGEST_PERIOD)),
            );
        }
        match covered.due {
            _ if covered.urgent => {}
            Some(due) if due <= now => {}
            Some(due) => return Decision::WaitUntil(due),
            None => return Decision::Idle,
        }
        *covered = CoveredIngest {
            last: Some(now),
            ..CoveredIngest::default()
        };
        Decision::Ingest
    }

    /// Switch the pointer input rule (`LateLatch` by default). `Bypass` is
    /// the K-latency fallback.
    pub fn set_input_rule(&mut self, rule: InputRule) {
        self.input_rule = rule;
    }

    /// The pointer input rule in force.
    pub const fn input_rule(&self) -> InputRule {
        self.input_rule
    }

    /// Whether the host should keep the vsync source running.
    pub const fn wants_link(&self) -> bool {
        self.link_active && !self.activity.occluded
    }

    /// Whether any demand is pending (occlusion aside).
    pub fn has_pending(&self) -> bool {
        self.initial
            || self.geometry
            || self.input.is_some()
            || !self.content.is_empty()
            || self.registrations != ControlFlow::Break
    }

    /// The latest activity state (the host passes it to the binding).
    pub const fn activity(&self) -> ActivityState {
        self.activity
    }

    /// The configuration in force. `period` is the display's native period,
    /// which follows the ticks' `native_period` within T/1024; the slots run
    /// on the link's cadence (`FrameInfo::period`).
    pub const fn config(&self) -> SchedulerConfig {
        self.config
    }

    /// The stage budgets for the native period and the configured m.
    pub const fn budgets(&self) -> StageBudgets {
        self.budgets
    }

    /// p95(u + r + g), which L(k) adds m + h + a to.
    pub const fn serial_estimate(&self) -> Duration {
        self.costs.p95()
    }

    /// The latest presented feedback.
    pub const fn last_presented(&self) -> Option<Presented> {
        self.last_presented
    }

    /// [`SchedulerEvent::Registrations`]: what the registrations want, read
    /// on every iteration. Inline, so the loop's own copy of the
    /// [`ControlFlow`] is the only one.
    #[inline]
    pub fn set_registrations(&mut self, flow: ControlFlow) {
        self.registrations = flow;
        if flow == ControlFlow::Continue {
            self.activate_link();
        }
    }

    /// The window moved to another display or mode (one that reports no
    /// period too): until the link ticks again the slots extrapolate the
    /// old grid, so the next timed registration's frame restarts the link,
    /// whose ticks anchor them on the new one (F-446, F-650). A period
    /// reading does the same on its own.
    pub const fn display_changed(&mut self) {
        self.unconfirmed = true;
    }

    /// The host stopped handing the scheduler its link's ticks: the window
    /// went paced (its display reports a period), and under the pacer the
    /// link is quiet. Until the link ticks again a host's period reading is
    /// the only source, so it moves the slot grid and the native period, as
    /// on a stopped link (F-666). Without it a window that took one running
    /// tick before it went paced kept that tick's periods: its paced UI
    /// budget, GPU cap, retry backoff and `FrameInfo::native_period` stayed
    /// at the old display's rate. A link that still ticks keeps ignoring
    /// main-thread readings (DLH-c).
    pub const fn link_detached(&mut self) {
        self.ticking = false;
    }

    /// The slots at `index` extrapolate a tick over [`STALE_SLOTS_AFTER`]
    /// old, or no tick at all.
    fn slots_stale(&self, index: u64) -> bool {
        self.last_tick.is_none_or(|last| {
            times(self.slot_period(), index.saturating_sub(last)) > STALE_SLOTS_AFTER
        })
    }

    fn activate_link(&mut self) {
        if !self.link_active {
            self.link_active = true;
            self.ticking = false;
        }
    }

    /// How long after its extrapolated V(k) a slot starts when its tick has
    /// not arrived: the tick grace while ticks flow; before the first tick,
    /// and on a stopped link, the jitter tolerance.
    fn entry_delay(&self, period: Duration) -> Duration {
        if self.ticking {
            period / TICK_GRACE_DIVISOR
        } else {
            TICK_JITTER_TOLERANCE
        }
    }

    /// The slot the scheduler is in: the latest tick's slot, or a later
    /// extrapolated slot once `entry_delay` past its start.
    fn current_slot(&mut self, now: Instant) -> Slot {
        let anchor = self.anchor_for(now);
        let delay = self.entry_delay(anchor.0.period);
        let probe = now
            .checked_sub(delay)
            .map_or(anchor.0.begin, |at| at.max(anchor.0.begin));
        anchor.slot_containing(probe)
    }

    fn anchor_for(&mut self, at: Instant) -> Anchor {
        let period = self.config.period;
        *self.anchor.get_or_insert(Anchor(Slot {
            index: 0,
            begin: at,
            period,
        }))
    }

    /// The slot containing `at` by pure extrapolation.
    fn slot_at(&mut self, at: Instant) -> Slot {
        self.anchor_for(at).slot_containing(at)
    }

    fn is_consumed(&self, index: u64) -> bool {
        self.produced.is_some_and(|p| p.index >= index)
    }

    fn needs_link(&self) -> bool {
        self.initial
            || self.geometry
            || self.input.is_some()
            || !self.content.is_empty()
            || self.registrations == ControlFlow::Continue
    }

    /// Distinct pointer receipts in the slot before slot `index`, which the
    /// rate test reads: at least `FAST_POINTER_EVENTS` make the pointer fast
    /// there.
    fn pointer_events_before(&self, index: u64) -> u32 {
        let Some(previous) = index.checked_sub(1) else {
            return 0;
        };
        self.pointer_slots
            .iter()
            .flatten()
            .find(|slot| slot.index == previous)
            .map_or(0, |slot| slot.events)
    }

    /// Whether the pointer is active in slot `index`: it had an event in
    /// one of the `ACTIVE_POINTER_SLOTS` slots before it (or since).
    fn pointer_active_in(&self, index: u64) -> bool {
        self.pointer_slots
            .iter()
            .flatten()
            .any(|slot| slot.index.saturating_add(ACTIVE_POINTER_SLOTS) >= index)
    }

    /// Whether the pending pointer event received at `received` waits in
    /// `slot` for its successor rather than produce at once (at the slot's
    /// start if another frame took its own slot).
    ///
    /// It does when the successor may land in `slot` before L(k) = `latch`.
    /// That successor then takes both, and produces at once unless it waits
    /// in turn (under `LateLatch`, by this same test in its own slot, or for
    /// L(k) while the pointer is fast); if it never comes, the frame
    /// produces at L(k), which makes the same vsync.
    /// Produced first, the frame would take the slot from the successor,
    /// which would land one vsync late, and at the refresh rate every event
    /// after it too. A successor due after L(k) could not make this slot's
    /// vsync anyway.
    ///
    /// The first event after a quiet slot produces at once in its own free
    /// slot, even when the cadence estimate survives the pause. Other own-slot
    /// events wait only under `LateLatch` and while the pointer's smoothed
    /// gap is under `OWN_SLOT_GAP` (7/8 T), when its
    /// events share slots. From 7/8 T on, a successor lands in the event's
    /// slot before L(k) only when jitter pulls it early, and the jitter
    /// envelope, which dropped reports and changes of speed widen, would
    /// hold most events for nothing: they reach the same vsync, only older.
    fn waits_for_successor(
        &self,
        received: Instant,
        slot: Slot,
        latch: Instant,
        fast: bool,
    ) -> bool {
        let (under, of) = OWN_SLOT_GAP;
        if received >= slot.begin
            && (self.input_rule == InputRule::Bypass
                || self.pointer_cadence.follows_quiet_slot(slot)
                || self
                    .pointer_cadence
                    .gap
                    .is_none_or(|gap| gap >= slot.period * under / of))
        {
            return false;
        }
        self.pointer_cadence
            .successor_may_land(received, slot, latch, fast)
    }

    /// Whether registrations in `slot` wait for L(k) = `latch` for the
    /// pointer: it had an event in the previous `ACTIVE_POINTER_SLOTS`
    /// slots, or its next event may land in `slot` before L(k). That event
    /// then produces at once and fires them in the same frame, instead of
    /// riding the next slot's.
    fn paces_registrations(&self, slot: Slot, latch: Instant, fast: bool) -> bool {
        self.pointer_active_in(slot.index)
            || self.pointer_cadence.last.is_some_and(|last| {
                self.pointer_cadence
                    .successor_may_land(last, slot, latch, fast)
            })
    }

    /// What the `WaitUntil` that [`Self::step`] returned at `now` waits
    /// for, read before anything else changes the scheduler: L(k), the
    /// next slot's start (a backup for its tick), a registration's own
    /// deadline, or a covered window's ingest timer. `None` when that step
    /// did not wait. It repeats the
    /// step's choice of slot; the host asks only to file its wakes, so
    /// the step's own path is unchanged.
    pub fn wait_cause(&mut self, now: Instant) -> Option<WaitCause> {
        if self.activity.occluded {
            return self
                .covered
                .due
                .filter(|due| *due > now && !self.covered.urgent)
                .map(|_| WaitCause::Ingest);
        }
        if !self.has_pending() {
            return None;
        }
        let current = self.current_slot(now);
        let free = !self.is_consumed(current.index);
        let slot = if free { current } else { current.next() };
        let due = self.due_in(slot, free)?;
        if free && due <= now {
            return None;
        }
        let (start, latch) = self.start_and_latch(slot, free);
        Some(if due == start {
            WaitCause::Backup
        } else if due == latch {
            WaitCause::Latch
        } else {
            WaitCause::Registration
        })
    }

    /// When `slot` may start (its V(k), or for a slot not yet current its
    /// V(k) plus the entry delay) and its latch point L(k), never before
    /// that start.
    fn start_and_latch(&self, slot: Slot, current: bool) -> (Instant, Instant) {
        let start = if current {
            slot.begin
        } else {
            slot.begin + self.entry_delay(slot.period)
        };
        (start, self.latch_of(slot).at.max(start))
    }

    /// `slot`'s latch point L(k) and its two inputs: the estimate and the
    /// reserve after it. Every latch the scheduler computes comes from here.
    fn latch_of(&self, slot: Slot) -> LatchPoint {
        let estimate = self.costs.p95();
        let reserve = latch_reserve(self.config.latch_reserve);
        LatchPoint {
            at: latch_point(slot.begin, slot.target(), estimate, reserve),
            estimate,
            reserve,
        }
    }

    fn due_in(&self, slot: Slot, current: bool) -> Option<Instant> {
        let (start, latch) = self.start_and_latch(slot, current);
        let fast = self.pointer_events_before(slot.index) >= FAST_POINTER_EVENTS;
        let late_latch = fast && self.input_rule == InputRule::LateLatch;
        let mut due: Option<Instant> = None;
        let mut consider = |at: Instant| due = Some(due.map_or(at, |d| d.min(at)));
        if self.initial || self.geometry {
            consider(start);
        }
        if let Some(input) = self.input {
            let waits = !input.key
                && (late_latch
                    || input.pointer.is_some_and(|received| {
                        self.waits_for_successor(received, slot, latch, fast)
                    }));
            consider(if waits { latch } else { start });
        }
        if !self.content.is_empty() {
            consider(latch);
        }
        let paced = if self.paces_registrations(slot, latch, fast) {
            latch
        } else {
            start
        };
        match self.registrations {
            ControlFlow::Continue => consider(paced),
            ControlFlow::Break => {}
            flow => {
                if let Some(at) = flow.start() {
                    consider(at.max(paced));
                }
                if let Some(at) = flow.present() {
                    consider(self.present_due(slot, at, paced));
                }
            }
        }
        due
    }

    /// When a registration's `PresentAt(at)` is due, looking from `slot`,
    /// where registrations are due at `paced`: the first slot whose target
    /// is at or after `at` takes it, found from the period (it may lie
    /// slots ahead). That is `slot` itself, at `paced`, or a later slot,
    /// from its start (its V(k) plus the entry delay), where it is the
    /// current slot and due at its usual start or latch.
    fn present_due(&self, slot: Slot, at: Instant, paced: Instant) -> Instant {
        if slot.target() >= at {
            return paced;
        }
        // `at` is past the slot's target, so a period before it is past
        // the slot's begin.
        let mut later = Anchor(slot).slot_containing(at - slot.period);
        if later.target() < at {
            later = later.next();
        }
        self.start_and_latch(later, false).0
    }

    fn kind(&self) -> FrameKind {
        if self.initial {
            FrameKind::Initial
        } else if self.geometry {
            FrameKind::Resize
        } else if self.input.is_some() {
            FrameKind::Input
        } else if !self.content.is_empty() {
            FrameKind::Content
        } else {
            FrameKind::Animation
        }
    }

    /// Under a pacer ([`crate::Pacer`]), which times every frame: when the
    /// pending demand wants one. `None` when nothing is pending or the
    /// window is occluded (the host steps it on [`Self::step`]: ingests,
    /// no frame); a start at `now` for the initial frame, a
    /// geometry change, input, content demand and a registration that
    /// continues; the registrations' own deadlines when they are all that
    /// is pending: a start deadline, or a present deadline (with the start
    /// deadline when there are both), which the pacer solves
    /// ([`crate::Pacer::present_start`]). The slot grid, L(k) and the
    /// input rule play no part: the pacer starts a frame as late as its
    /// target refresh allows, so every frame takes the newest input there
    /// is.
    #[inline]
    pub fn paced_due(&self, now: Instant) -> Option<PacedDue> {
        if self.activity.occluded || !self.has_pending() {
            return None;
        }
        if self.initial || self.geometry || self.input.is_some() || !self.content.is_empty() {
            return Some(PacedDue::Start(now));
        }
        let flow = self.registrations;
        if flow == ControlFlow::Continue {
            return Some(PacedDue::Start(now));
        }
        match flow.present() {
            Some(present) => Some(PacedDue::Present {
                present,
                start: flow.start(),
            }),
            None => flow.start().map(PacedDue::Start),
        }
    }

    /// Produce the frame a pacer started at `now`: it takes every pending
    /// demand, as a frame from [`Self::step`] does, and is labelled with
    /// the slot containing `now`. Its target and deadline are the pacer's
    /// target refresh and present call, its period the pacer's, and its
    /// latch point the start the pacer planned (the call less the work
    /// estimate); its `begin` is the target less the pacer's period, so
    /// `now` can lie before it ([`crate::FrameInfo`]'s docs). Report
    /// `Completed` after it as after any `Produce`.
    pub fn produce_paced(&mut self, now: Instant, frame: PacedFrame) -> Produce {
        self.outstanding = None;
        let mut slot = self.slot_at(now);
        slot.period = frame.period;
        let latch = LatchPoint {
            at: frame.call.checked_sub(frame.work).unwrap_or(now),
            estimate: frame.work,
            reserve: frame.reserve,
        };
        let begin = frame.target.checked_sub(frame.period).unwrap_or(now);
        let mut produce = self.produce_into(slot, now, frame.target, frame.call, latch);
        produce.info.begin = begin;
        produce.info.now = now;
        produce
    }

    fn produce(&mut self, slot: Slot, now: Instant) -> Produce {
        let target = slot.target();
        let deadline = target
            .checked_sub(self.config.latch_reserve)
            .map_or(slot.begin, |d| d.max(slot.begin));
        let latch = self.latch_of(slot);
        self.produce_into(slot, now, target, deadline, latch)
    }

    /// Take the pending demand into a frame of `slot`, aimed at `target`
    /// with its present deadline `deadline`.
    fn produce_into(
        &mut self,
        slot: Slot,
        now: Instant,
        target: Instant,
        deadline: Instant,
        latch: LatchPoint,
    ) -> Produce {
        let kind = self.kind();
        let period = slot.period;
        self.outstanding = Some(Outstanding {
            previous: self.produced,
            previous_since_tick: self.produced_since_tick,
        });
        let keeps_link_alive = self.needs_link();
        self.produced = Some(ProducedSlot {
            index: slot.index,
            at: now,
            keeps_link_alive,
        });
        if keeps_link_alive {
            self.produced_since_tick = true;
            self.idle_slots = 0;
        }
        self.initial = false;
        self.geometry = false;
        self.input = None;
        self.content = FrameDemand::EMPTY;
        Produce {
            info: FrameInfo {
                slot: SlotIndex(slot.index),
                begin: slot.begin,
                // The step's sample is the frame's start. A frame labelled
                // into a slot that begins just after it starts at V(k).
                now: now.max(slot.begin),
                target,
                deadline,
                period,
                native_period: self.config.period,
                kind,
            },
            budget: self.budgets.ui,
            latch,
        }
    }

    fn on_completed(&mut self, published: Option<u64>) {
        let Some(outstanding) = self.outstanding.take() else {
            return;
        };
        if published.is_none() {
            self.produced = outstanding.previous;
            self.produced_since_tick = outstanding.previous_since_tick;
        }
    }

    fn on_input(&mut self, received: Instant, pointer: bool) {
        let slot = self.slot_at(received).index;
        let pending = self.input.get_or_insert_default();
        if pointer {
            pending.pointer = pending.pointer.max(Some(received));
            // A pan start and update can share one receipt. Count that
            // receipt once so the pair cannot make the next slot fast.
            if self.pointer_cadence.last != Some(received) {
                self.count_pointer_event(slot);
            }
            self.pointer_cadence.record(received, self.slot_period());
        } else {
            pending.key = true;
        }
        self.activate_link();
    }

    /// Count a pointer event toward slot `index`, also when it arrives
    /// after an event of a later slot. One older than both tracked slots
    /// changes nothing: the rate test reads only the slot before the one
    /// producing.
    fn count_pointer_event(&mut self, index: u64) {
        let latest = self.pointer_slots[0];
        let entry = match latest {
            Some(slot) if index < slot.index => &mut self.pointer_slots[1],
            Some(slot) if index == slot.index => &mut self.pointer_slots[0],
            _ => {
                self.pointer_slots = [None, latest];
                &mut self.pointer_slots[0]
            }
        };
        match entry {
            Some(slot) if slot.index == index => slot.events = slot.events.saturating_add(1),
            Some(slot) if slot.index > index => {}
            _ => *entry = Some(PointerSlot { index, events: 1 }),
        }
    }

    fn on_activity(&mut self, state: ActivityState) {
        let exposed = self.activity.occluded && !state.occluded;
        if state.occluded && !self.activity.occluded {
            // One ingest at once: what waits at the cover (a push no frame
            // took, the rest of a frame the budget cut short) sends no
            // later feed wake, and the host's waker may have dropped a
            // feed's wake that raced the cover.
            self.covered = CoveredIngest {
                wanted: true,
                ..CoveredIngest::default()
            };
        }
        self.activity = state;
        if state.occluded {
            // The host stops an occluded window's link (`wants_link`): until
            // the restarted link ticks, its slots are extrapolated.
            self.ticking = false;
        }
        if exposed {
            self.content.insert(Lane::Paint);
            self.activate_link();
        }
    }

    /// Before a period change: move the anchor forward, on the old period,
    /// to the last produced slot. Frames produced on extrapolated slots
    /// (a stopped link) can run far past the last tick, and rescaling from
    /// that tick would map `now` below them, so every slot up to the last
    /// produced label would read as taken.
    fn rebase_anchor_on_produced(&mut self) {
        if let (Some(anchor), Some(produced)) = (&mut self.anchor, self.produced) {
            *anchor = anchor.advanced_to(produced.index);
        }
    }

    /// A host's period reading (`SchedulerEvent::Period`). While the link
    /// ticks it changes nothing: each tick carries the cadence and the
    /// native period, and a main-thread reading (winit's whole-Hz rate, a
    /// stale monitor) would flip both between ticks (DLH-c). On a link that
    /// has not ticked since it started, that is stopped (idle or occluded),
    /// or that the host detached (a paced window's, F-666), it is the only
    /// source, so it moves the slot grid (after rebasing on the last
    /// produced slot) and the native period.
    fn on_period(&mut self, period: Duration) {
        if self.ticking {
            return;
        }
        self.reading_since_tick = true;
        self.unconfirmed = true;
        let period = sanitize_period(period);
        if self.anchor.is_some_and(|anchor| anchor.0.period != period) {
            self.rebase_anchor_on_produced();
        }
        self.set_anchor_period(period);
        self.set_native_period(period);
    }

    /// The slot grid's period: the anchor's (the link's cadence once a tick
    /// anchored it, or a host reading while the link does not tick), the
    /// native period before any anchor.
    fn slot_period(&self) -> Duration {
        self.anchor
            .map_or(self.config.period, |anchor| anchor.0.period)
    }

    const fn set_anchor_period(&mut self, period: Duration) {
        if let Some(Anchor(slot)) = &mut self.anchor {
            slot.period = period;
        }
    }

    /// Hold the native period T within T/[`NATIVE_PERIOD_PRECISION_DIVISOR`]
    /// of the one in force: readings of one display mode differ at the ppm
    /// level, and a recompute per tick would cost a budget derivation and a
    /// window sort for nothing (S-period-hold). A real change (another
    /// display, another mode) rescales the budgets and starts the cost
    /// window over: samples taken against the old budgets do not predict
    /// the new ones.
    fn set_native_period(&mut self, period: Duration) {
        let period = sanitize_period(period);
        let held = self.config.period.as_nanos();
        if period.as_nanos().abs_diff(held) <= held / NATIVE_PERIOD_PRECISION_DIVISOR {
            return;
        }
        self.config.period = period;
        self.budgets = StageBudgets::for_period(period, self.config.latch_reserve);
        self.costs.reset(self.budgets.serial());
    }

    fn tick_index(&self, tick: &LinkTick) -> Option<u64> {
        let Some(anchor) = self.anchor else {
            return Some(0);
        };
        let mut index = anchor.index_of_tick(tick.timestamp)?;
        if let Some(p) = self.produced
            && p.at + anchor.0.period / 2 < tick.timestamp
        {
            // The last frame came well before this vsync (after a long stop
            // the extrapolated labels may have drifted): its slot is an
            // earlier one, whatever the rounding said.
            index = index.max(p.index + 1);
        }
        Some(index)
    }

    fn on_tick(&mut self, tick: LinkTick) {
        let Some(index) = self.tick_index(&tick) else {
            return;
        };
        if self.last_tick.is_some_and(|last| index <= last) {
            return;
        }
        let claimed_for_link = if let Some(p) = &mut self.produced
            && p.at + TICK_JITTER_TOLERANCE >= tick.timestamp
        {
            // The frame was produced at or after this vsync (from an
            // extrapolated slot): it is this slot's frame.
            p.index = p.index.max(index);
            p.keeps_link_alive
        } else {
            false
        };
        // A tick the link sent before the host stopped it (for idling or
        // occlusion) does not mark the stopped link as ticking. Nor does it
        // undo a period reading taken since the link last ticked while it
        // ran (a display change while hidden): it then moves the phase
        // only, until the restarted link's first tick carries both periods.
        let running = self.wants_link();
        let periods = running || !self.reading_since_tick;
        // The tick that confirms the slots after a change may be one the
        // old display sent before it, taken after it: the link then runs
        // its idle slots after this tick, so the display's next ticks
        // anchor the slots, and a stale tick cannot be the one that stops
        // it on the old grid.
        let confirms = running && self.unconfirmed;
        self.ticking = running;
        if running {
            self.reading_since_tick = false;
            self.unconfirmed = false;
        }
        let advanced = self.last_tick.map_or(1, |last| index - last);
        self.last_tick = Some(index);
        let period = if periods {
            sanitize_period(tick.period)
        } else {
            self.slot_period()
        };
        self.anchor = Some(Anchor(Slot {
            index,
            begin: tick.timestamp,
            period,
        }));
        if periods {
            self.set_native_period(tick.native_period);
        }
        if self.needs_link() || self.produced_since_tick || confirms {
            self.idle_slots = 0;
        } else {
            let advanced = u32::try_from(advanced).unwrap_or(u32::MAX);
            self.idle_slots = self.idle_slots.saturating_add(advanced);
        }
        // A claimed frame belongs to the slot this tick opens. Only a frame
        // that needed the link makes that slot busy at the next tick;
        // parked deadlines must let the existing idle-stop count advance.
        self.produced_since_tick = claimed_for_link;
        if self.idle_slots >= self.config.idle_slots_before_stop {
            self.link_active = false;
            self.ticking = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        COVERED_INGEST_PERIOD, Decision, FrameScheduler, InputRule, PacedDue, PointerCadence,
        SchedulerConfig, SchedulerEvent, TICK_GRACE_DIVISOR, TICK_JITTER_TOLERANCE, WaitCause,
    };
    use crate::activity::ActivityState;
    use crate::demand::{ControlFlow, FrameDemand, Lane};
    use crate::info::FrameKind;
    use crate::latch::{LATCH_RESERVE, StageBudgets};
    use crate::vsync::LinkTick;

    const T: Duration = Duration::from_nanos(8_333_333);

    fn scheduler() -> FrameScheduler {
        FrameScheduler::new(SchedulerConfig::for_period(T))
    }

    fn tick(at: Instant) -> SchedulerEvent {
        SchedulerEvent::Link(LinkTick {
            timestamp: at,
            target: at + T,
            period: T,
            native_period: T,
        })
    }

    fn produce(decision: Decision) -> super::Produce {
        match decision {
            Decision::Produce(produce) => produce,
            other => panic!("expected Produce, got {other:?}"),
        }
    }

    #[test]
    fn the_first_step_produces_the_initial_frame_then_idles() {
        let mut s = scheduler();
        let t0 = Instant::now();
        assert!(s.has_pending() && s.wants_link());
        let first = produce(s.step(t0));
        assert_eq!(first.info.kind, FrameKind::Initial);
        assert_eq!(first.info.begin, t0);
        assert_eq!(first.info.target, t0 + T);
        assert_eq!(first.budget, Duration::from_millis(2));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        assert_eq!(s.step(t0 + Duration::from_millis(1)), Decision::Idle);
        assert!(!s.has_pending());
    }

    /// A produced frame carries its slot's L(k) and both its inputs, the
    /// estimate and the reserve after it, as the latch the scheduler waits
    /// for computes them; a frame that started before L(k) still names it.
    #[test]
    fn a_produced_frame_names_its_slots_latch_and_its_inputs() {
        let mut s = scheduler();
        for _ in 0..crate::latch::MIN_STAGE_COST_SAMPLES {
            s.observe(SchedulerEvent::StageCosts {
                u: Duration::from_millis(1),
                r: Duration::from_millis(2),
                g: Duration::from_micros(700),
            });
        }
        let v = Instant::now();
        s.observe(tick(v));
        let first = produce(s.step(v));
        let reserve = crate::latch::latch_reserve(crate::latch::LATCH_RESERVE);
        assert_eq!(
            first.latch,
            super::LatchPoint {
                at: v + T - (Duration::from_micros(3_700) + reserve),
                estimate: Duration::from_micros(3_700),
                reserve,
            },
            "the initial frame starts at once, before its slot's L(k)"
        );
        assert!(first.info.now < first.latch.at);
    }

    /// `FrameInfo::now` is the step's sample, never before `begin`: a frame
    /// that starts mid-slot keeps V(k) as its `begin`, and one labelled into
    /// the slot that begins just after the sample starts at that V(k).
    #[test]
    fn a_produced_frame_starts_at_the_step_sample_never_before_its_slot() {
        let mut s = scheduler();
        let t0 = Instant::now();
        let first = produce(s.step(t0));
        assert_eq!(first.info.now, t0);
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(tick(t0 + T));
        let mid = t0 + T + Duration::from_millis(3);
        s.observe(SchedulerEvent::Input {
            at: mid,
            received: mid,
            pointer: false,
        });
        let frame = produce(s.step(mid));
        assert_eq!((frame.info.begin, frame.info.now), (t0 + T, mid));
        s.observe(SchedulerEvent::Completed { published: Some(2) });
        s.observe(tick(t0 + T * 2));
        let edge = t0 + T * 3 - Duration::from_micros(100);
        s.observe(SchedulerEvent::Input {
            at: edge,
            received: edge,
            pointer: false,
        });
        let frame = produce(s.step(edge));
        assert_eq!(frame.info.begin, t0 + T * 3, "labelled by its vsync");
        assert_eq!(frame.info.now, frame.info.begin);
    }

    #[test]
    fn a_clean_completion_frees_the_slot_and_a_missing_one_does_not() {
        let mut s = scheduler();
        let t0 = Instant::now();
        produce(s.step(t0));
        s.observe(SchedulerEvent::Completed { published: None });
        s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        let later = t0 + Duration::from_millis(2);
        assert!(
            matches!(s.step(later), Decision::Produce(_)),
            "slot given back"
        );
        // No Completed: the next step treats the frame as published.
        s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        let wait = s.step(later + Duration::from_millis(1));
        assert!(
            matches!(wait, Decision::WaitUntil(at) if at > t0 + T),
            "{wait:?}"
        );
    }

    #[test]
    fn a_period_change_rescales_the_budgets_and_the_seed() {
        let mut s = scheduler();
        s.observe(SchedulerEvent::Period(T * 2));
        assert_eq!(s.config().period, T * 2);
        assert_eq!(s.budgets().ui, Duration::from_millis(4));
        assert!(s.serial_estimate() > Duration::from_millis(12));
        s.observe(SchedulerEvent::Period(Duration::ZERO));
        assert_eq!(s.config().period, crate::vsync::DEFAULT_PERIOD);
    }

    /// The learned reserve may go below 1.5 ms: a configured or
    /// learned m reaches the latch point and the stage budgets as it is.
    /// A learned m keeps the cost window's samples; only its seed moves.
    #[test]
    fn a_reserve_below_1_5_ms_reaches_the_latch_and_the_budgets() {
        let small = Duration::from_micros(800);
        let s = FrameScheduler::new(SchedulerConfig {
            latch_reserve: small,
            ..SchedulerConfig::for_period(T)
        });
        assert_eq!(s.config().latch_reserve, small);
        assert_eq!(
            s.budgets(),
            StageBudgets::for_period(T, small),
            "the stages reserve the configured m"
        );
        let v = Instant::now();
        let mut s = scheduler();
        s.observe(tick(v));
        s.observe(SchedulerEvent::LatchReserve(small));
        assert_eq!(s.config().latch_reserve, small);
        assert_eq!(s.budgets(), StageBudgets::for_period(T, small));
        assert_eq!(s.serial_estimate(), s.budgets().serial(), "the new seed");
        let first = produce(s.step(v));
        assert_eq!(first.info.deadline, v + T - small);
        assert_eq!(first.latch.reserve, crate::latch::latch_reserve(small));
        // Warm samples stay through a change of m.
        for _ in 0..crate::latch::MIN_STAGE_COST_SAMPLES {
            s.observe(SchedulerEvent::StageCosts {
                u: Duration::from_micros(900),
                r: Duration::ZERO,
                g: Duration::ZERO,
            });
        }
        s.observe(SchedulerEvent::LatchReserve(Duration::from_millis(3)));
        assert_eq!(s.serial_estimate(), Duration::from_micros(900));
        assert_eq!(
            s.budgets(),
            StageBudgets::for_period(T, Duration::from_millis(3))
        );
    }

    /// The stage budgets reserve the configured m, not only L(k). Computed
    /// with m = 2 ms: S = T − 2.3 ms at 120 Hz and at 240 Hz, where the
    /// default m leaves 6,500,000 and 2,366,666 ns.
    #[test]
    fn a_configured_latch_reserve_shrinks_the_stage_budgets() {
        let mut s = FrameScheduler::new(SchedulerConfig {
            latch_reserve: Duration::from_millis(2),
            ..SchedulerConfig::for_period(T)
        });
        assert_eq!(s.budgets().serial(), Duration::from_nanos(6_033_333));
        assert_eq!(s.serial_estimate(), s.budgets().serial());
        s.observe(SchedulerEvent::Period(Duration::from_nanos(4_166_666)));
        assert_eq!(s.budgets().serial(), Duration::from_nanos(1_866_666));
    }

    /// Samples taken against one period's budgets do not predict another's:
    /// a period change starts the cost window over on the new seed.
    #[test]
    fn a_period_change_starts_the_cost_window_over() {
        let mut s = scheduler();
        for _ in 0..crate::latch::MIN_STAGE_COST_SAMPLES {
            s.observe(SchedulerEvent::StageCosts {
                u: Duration::from_micros(900),
                r: Duration::ZERO,
                g: Duration::ZERO,
            });
        }
        assert_eq!(s.serial_estimate(), Duration::from_micros(900));
        s.observe(SchedulerEvent::Period(T * 2));
        assert_eq!(s.serial_estimate(), Duration::from_millis(13));
        assert_eq!(s.serial_estimate(), s.budgets().serial());
    }

    /// S-02: a 60 Hz cadence on a 120 Hz display. The slot follows the
    /// cadence; the budgets stay the display's.
    #[test]
    fn an_underclocked_tick_keeps_the_native_budgets() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(SchedulerEvent::Link(LinkTick {
            timestamp: v,
            target: v + T * 2,
            period: T * 2,
            native_period: T,
        }));
        assert_eq!(s.config().period, T);
        assert_eq!(s.budgets(), StageBudgets::for_period(T, LATCH_RESERVE));
        let frame = produce(s.step(v));
        assert_eq!((frame.info.period, frame.info.native_period), (T * 2, T));
        assert_eq!(frame.info.target, v + T * 2);
        assert_eq!(frame.budget, Duration::from_millis(2));
    }

    /// S-period-hold: a native reading within T/1024 (8,138 ns at 120 Hz)
    /// is the same mode and keeps the cost window. Another display's period
    /// rescales the budgets and starts the window over on the new seed.
    #[test]
    fn a_native_period_wobble_keeps_the_window_and_a_change_clears_it() {
        use crate::latch::MIN_STAGE_COST_SAMPLES;
        let mut s = scheduler();
        for _ in 0..MIN_STAGE_COST_SAMPLES {
            s.observe(SchedulerEvent::StageCosts {
                u: Duration::from_micros(900),
                r: Duration::ZERO,
                g: Duration::ZERO,
            });
        }
        assert_eq!(s.serial_estimate(), Duration::from_micros(900));
        let v = Instant::now();
        let wobble = T + Duration::from_micros(8);
        s.observe(SchedulerEvent::Link(LinkTick {
            timestamp: v,
            target: v + wobble,
            period: wobble,
            native_period: wobble,
        }));
        assert_eq!(s.config().period, T, "held within T/1024");
        assert_eq!(s.serial_estimate(), Duration::from_micros(900));
        let external = Duration::from_nanos(13_338_208);
        s.observe(SchedulerEvent::Link(LinkTick {
            timestamp: v + T,
            target: v + T + external,
            period: external,
            native_period: external,
        }));
        assert_eq!(s.config().period, external);
        assert_eq!(
            s.budgets(),
            StageBudgets::for_period(external, LATCH_RESERVE)
        );
        assert_eq!(
            s.serial_estimate(),
            s.budgets().serial(),
            "the window starts over on the new seed"
        );
    }

    /// S-02: the pointer's cadence is measured on the slot grid. On a 60 Hz
    /// link of a 120 Hz display a 20 Hz pointer's 50 ms gap enters whole,
    /// under the cap of four slots (66.7 ms), where four native periods
    /// (33.3 ms) would clip it and predict its successor a slot early.
    #[test]
    fn an_underclocked_link_measures_the_pointer_on_its_cadence() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(SchedulerEvent::Link(LinkTick {
            timestamp: v,
            target: v + T * 2,
            period: T * 2,
            native_period: T,
        }));
        let gap = Duration::from_millis(50);
        for n in 0..3 {
            s.observe(SchedulerEvent::Input {
                at: v + gap * n,
                received: v + gap * n,
                pointer: true,
            });
        }
        assert_eq!(s.pointer_cadence.gap, Some(gap));
    }

    /// DLH-c: while the link ticks, its ticks carry both periods, and a
    /// host's period reading changes nothing.
    #[test]
    fn a_period_reading_while_the_link_ticks_changes_nothing() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        s.observe(SchedulerEvent::Period(T * 2));
        assert_eq!(s.config().period, T);
        assert_eq!(s.budgets(), StageBudgets::for_period(T, LATCH_RESERVE));
        s.observe(tick(v + T));
        let frame = produce(s.step(v + T));
        assert_eq!(
            (frame.info.slot.0, frame.info.begin, frame.info.period),
            (1, v + T, T)
        );
    }

    /// Only an occlusion stops a visible window's link: after a focus
    /// change (kui sends an activity event on each one) the link still
    /// ticks, and a host's period reading changes nothing (DLH-c).
    #[test]
    fn a_period_reading_after_a_focus_change_changes_nothing() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(ActivityState {
            key: false,
            ..ActivityState::ACTIVE
        }));
        s.observe(SchedulerEvent::Period(T * 2));
        assert_eq!(s.config().period, T);
        assert_eq!(s.budgets(), StageBudgets::for_period(T, LATCH_RESERVE));
    }

    /// A key, Low Power or Reduce Motion change keeps a ticking link's
    /// grace: a slot whose tick has not come starts T/4 after its V(k), not
    /// at a stopped link's jitter tolerance.
    #[test]
    fn an_activity_change_without_occlusion_keeps_the_tick_grace() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(ActivityState {
            key: false,
            low_power: true,
            reduce_motion: true,
            ..ActivityState::ACTIVE
        }));
        s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        // 1 ms into slot 1, its tick not taken: past the jitter tolerance
        // (250 µs) and the slot's latch (V(1) + 33 µs on the seed).
        assert_eq!(
            s.step(v + T + Duration::from_millis(1)),
            Decision::WaitUntil(v + T + T / 4)
        );
    }

    /// DLH-c: the host stops an occluded window's link (`wants_link` is
    /// false), so a period reading then is the only source, as on a link
    /// stopped for idling. It moves the grid and the budgets, and the
    /// exposure frame runs on them.
    #[test]
    fn a_period_reading_while_occluded_moves_the_grid_and_the_budgets() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        }));
        assert!(!s.wants_link());
        s.observe(SchedulerEvent::Period(T * 2));
        assert_eq!(s.config().period, T * 2);
        let budgets = StageBudgets::for_period(T * 2, LATCH_RESERVE);
        assert_eq!(s.budgets(), budgets);
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        // Past slot 2's latch on the 2T grid (V(2) + 1.87 ms on the seed).
        let exposed = v + T * 4 + Duration::from_millis(5);
        let frame = produce(s.step(exposed));
        assert_eq!(
            (frame.info.slot.0, frame.info.begin),
            (2, v + T * 4),
            "the exposure frame runs on the new grid"
        );
        assert_eq!(
            (frame.info.period, frame.info.native_period, frame.budget),
            (T * 2, T * 2, budgets.ui)
        );
    }

    /// A tick the link sent before the host stopped it for occlusion can
    /// reach the scheduler after the occlusion (kui's window task takes
    /// window events before wake bits). It re-anchors the grid, but the
    /// link stays stopped: a period reading still moves both periods.
    #[test]
    fn a_tick_taken_after_the_occlusion_keeps_the_link_stopped() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        }));
        s.observe(tick(v + T));
        s.observe(SchedulerEvent::Period(T * 2));
        assert_eq!(s.config().period, T * 2);
        assert_eq!(s.budgets(), StageBudgets::for_period(T * 2, LATCH_RESERVE));
    }

    /// One event batch carries the occlusion and a display change (a move
    /// to another display while hidden), and the tick the old display's
    /// link sent before its stop is taken after both (kui's window task
    /// takes window events before wake bits). That tick moves the phase,
    /// not the periods: the exposure frame runs on the reading's grid and
    /// budgets.
    #[test]
    fn a_tick_taken_after_an_occluded_period_reading_keeps_the_reading() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        }));
        s.observe(SchedulerEvent::Period(T * 2));
        s.observe(tick(v + T));
        assert_eq!(s.config().period, T * 2);
        let budgets = StageBudgets::for_period(T * 2, LATCH_RESERVE);
        assert_eq!(s.budgets(), budgets);
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        // The tick is slot 1 on the 2T grid. Past slot 3's latch on that
        // grid from the tick (V(3) + 1.87 ms on the seed).
        let frame = produce(s.step(v + T * 5 + Duration::from_millis(5)));
        assert_eq!(
            (frame.info.slot.0, frame.info.begin),
            (3, v + T * 5),
            "the exposure frame runs on the reading's grid, phased by the tick"
        );
        assert_eq!(
            (frame.info.period, frame.info.native_period, frame.budget),
            (T * 2, T * 2, budgets.ui)
        );
    }

    /// With no reading since the last tick, a tick the stopped link sent
    /// before its stop is the latest report of the display: it carries the
    /// cadence and the native period, as a running link's tick does.
    #[test]
    fn a_tick_taken_on_a_stopped_link_without_a_reading_carries_its_periods() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        }));
        s.observe(SchedulerEvent::Link(LinkTick {
            timestamp: v + T,
            target: v + T * 3,
            period: T * 2,
            native_period: T * 2,
        }));
        assert_eq!(s.config().period, T * 2);
        assert_eq!(s.budgets(), StageBudgets::for_period(T * 2, LATCH_RESERVE));
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        let frame = produce(s.step(v + T * 5 + Duration::from_millis(5)));
        assert_eq!(
            (frame.info.slot.0, frame.info.begin, frame.info.period),
            (3, v + T * 5, T * 2)
        );
    }

    /// A reading holds against the ticks a stopped link sent before its
    /// stop only until the link ticks while it runs. After that, a tick the
    /// link sends before its next stop carries its periods again.
    #[test]
    fn a_reading_holds_until_the_link_ticks_while_it_runs() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        let occluded = ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        };
        s.observe(SchedulerEvent::Activity(occluded));
        s.observe(SchedulerEvent::Period(T * 2));
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        // The restarted link's first tick, slot 2 on the 2T grid.
        s.observe(SchedulerEvent::Link(LinkTick {
            timestamp: v + T * 4,
            target: v + T * 6,
            period: T * 2,
            native_period: T * 2,
        }));
        s.observe(SchedulerEvent::Activity(occluded));
        s.observe(tick(v + T * 6));
        assert_eq!(s.config().period, T);
        assert_eq!(s.budgets(), StageBudgets::for_period(T, LATCH_RESERVE));
    }

    /// Until the restarted link's first tick, an exposed window's slots
    /// start as a stopped link's do: at the extrapolated V(k) plus the
    /// jitter tolerance, not after a ticking link's T/4 grace.
    #[test]
    fn an_exposed_window_starts_its_slots_as_a_stopped_link_until_it_ticks() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        }));
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        let exposure = s.step(v + T * 3 + Duration::from_millis(1));
        assert!(
            matches!(exposure, Decision::Produce(p) if p.info.slot.0 == 3),
            "the exposure frame: {exposure:?}"
        );
        s.observe(SchedulerEvent::Completed { published: Some(2) });
        s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        // 1 ms into slot 4: inside a ticking link's grace (2.08 ms), past
        // the jitter tolerance (250 µs) and slot 4's latch (V(4) + 33 µs).
        let frame = produce(s.step(v + T * 4 + Duration::from_millis(1)));
        assert_eq!((frame.info.slot.0, frame.info.begin), (4, v + T * 4));
    }

    #[test]
    fn stale_and_duplicate_ticks_are_ignored() {
        let mut s = scheduler();
        let v = Instant::now() + T * 10;
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        // More than T/2 before the first step's synthetic slot: stale.
        // Taking it would pull the phase back and open a second frame in
        // the physical slot 0.
        s.observe(tick(v - T * 3));
        let wait = s.step(v + Duration::from_millis(1));
        assert_eq!(wait, Decision::WaitUntil(v + T + TICK_JITTER_TOLERANCE));
        s.observe(tick(v + T));
        produce(s.step(v + T));
        s.observe(SchedulerEvent::Completed { published: Some(2) });
        // A jittered duplicate of tick 1: taking it would move the phase.
        s.observe(tick(v + T + Duration::from_micros(100)));
        let wait = s.step(v + T + Duration::from_millis(1));
        assert_eq!(wait, Decision::WaitUntil(v + T * 2 + T / 4));
    }

    #[test]
    fn a_frame_claimed_by_a_late_tick_keeps_its_slot_busy() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(tick(v + T));
        // Tick 2 is late: a key press takes the extrapolated slot 2 first.
        let key = v + T * 2 + T / 4 + Duration::from_micros(100);
        s.observe(SchedulerEvent::Input {
            at: key,
            received: key,
            pointer: false,
        });
        assert_eq!(produce(s.step(key)).info.slot.0, 2);
        s.observe(SchedulerEvent::Completed { published: Some(2) });
        s.observe(tick(v + T * 2));
        // Slot 2 had that frame: slots 3 and 4 are the 2 idle slots.
        for n in 3..=4 {
            s.observe(tick(v + T * n));
            assert!(s.wants_link(), "stopped at tick {n}");
        }
        s.observe(tick(v + T * 5));
        assert!(!s.wants_link());
    }

    #[test]
    fn parked_deadline_frames_do_not_extend_the_links_idle_lifetime() {
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(
            v + T * 2,
        )));
        s.observe(tick(v + T));
        assert!(s.wants_link());

        // A 30 fps pulse at 60 Hz fires every two slots. Its deadline can
        // beat the tick and be claimed by it without keeping the link busy.
        let frame = produce(s.step(v + T * 2));
        assert_eq!(frame.info.slot.0, 2);
        s.observe(SchedulerEvent::Completed { published: Some(2) });
        s.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(
            v + T * 4,
        )));
        s.observe(tick(v + T * 2));
        s.observe(tick(v + T * 3));
        assert!(
            !s.wants_link(),
            "parked deadlines must not prolong the link"
        );

        produce(s.step(v + T * 4));
        s.observe(SchedulerEvent::Completed { published: Some(3) });
        assert!(
            !s.wants_link(),
            "the next parked deadline also leaves it stopped"
        );
    }

    /// On the slots a present deadline is the first slot's whose target is
    /// at or after it, found from the period also slots ahead (F-446): the
    /// step waits for that slot's start, as a slot not yet current starts,
    /// and its frame targets the first refresh at or after the deadline.
    /// 0.3 T and 0.7 T into a refresh and on one (the slot's target
    /// itself), slots ahead, in the next slot and inside the current one,
    /// and past a current slot already consumed; a start deadline beside
    /// it, earlier or later, keeps its own frame.
    #[test]
    fn a_present_deadline_takes_the_first_slot_whose_target_is_at_or_after_it() {
        for tenths in [3, 7, 10] {
            for (ahead, slot) in [(5_u32, 6_u32), (1, 2), (0, 1)] {
                let mut s = scheduler();
                let v = Instant::now();
                s.observe(tick(v));
                produce(s.step(v));
                s.observe(SchedulerEvent::Completed { published: Some(1) });
                s.observe(tick(v + T));
                let at = v + T * (ahead + 1) + T * tenths / 10;
                s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(at)));
                let begin = v + T * slot;
                let now = if ahead == 0 {
                    v + T
                } else {
                    // The link ticks (its grace is T/4): the frame's slot
                    // starts that long after its V(k).
                    let wake = begin + T / 4;
                    assert_eq!(s.step(v + T), Decision::WaitUntil(wake), "{tenths} {ahead}");
                    assert_eq!(s.wait_cause(v + T), Some(WaitCause::Registration));
                    wake
                };
                let info = produce(s.step(now)).info;
                assert_eq!(info.slot.0, u64::from(slot), "{tenths} {ahead}");
                assert!(
                    info.target >= at && info.target - info.period < at,
                    "the first target at or after the deadline ({tenths} {ahead})"
                );
            }
        }
        // The current slot consumed by a frame: a deadline past its target
        // takes the next slot, from its start.
        for tenths in [3, 7, 10] {
            let mut s = scheduler();
            let v = Instant::now();
            s.observe(tick(v));
            produce(s.step(v));
            s.observe(SchedulerEvent::Completed { published: Some(1) });
            s.observe(tick(v + T));
            s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
            assert_eq!(produce(s.step(v + T)).info.slot.0, 1);
            s.observe(SchedulerEvent::Completed { published: Some(2) });
            let at = v + T * 2 + T * tenths / 10;
            s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(at)));
            let wake = v + T * 2 + T / 4;
            assert_eq!(s.step(v + T + T / 8), Decision::WaitUntil(wake), "{tenths}");
            let info = produce(s.step(wake)).info;
            assert_eq!(info.slot.0, 2, "{tenths}");
            assert!(
                info.target >= at && info.target - info.period < at,
                "{tenths}"
            );
        }
        // With a start deadline beside it, the earlier of the two frames
        // comes first: a start deadline before the present one's slot.
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(tick(v + T));
        let present = v + T * 6 + T * 3 / 10;
        let start = v + T * 2 + T / 2;
        s.observe(SchedulerEvent::Registrations(ControlFlow::Either {
            start,
            present,
        }));
        assert_eq!(s.step(v + T), Decision::WaitUntil(start));
        s.observe(SchedulerEvent::Registrations(ControlFlow::Either {
            start: present + T * 3,
            present,
        }));
        assert_eq!(s.step(v + T), Decision::WaitUntil(v + T * 6 + T / 4));
    }

    #[test]
    fn a_tick_after_the_link_stopped_does_not_restart_it() {
        // A source that ticks from an OS callback can deliver a tick after
        // the host stopped it (`VsyncSource::stop`). Only demand asks for
        // the link: the late tick must not, and it must leave nothing to
        // produce or to wait for.
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        for n in 1..=3 {
            s.observe(tick(v + T * n));
        }
        assert!(!s.wants_link(), "2 idle slots stop the link");
        for n in 4..=5 {
            s.observe(tick(v + T * n));
            assert!(!s.wants_link(), "tick {n} restarted the stopped link");
            assert_eq!(s.step(v + T * n), Decision::Idle);
        }
        // Demand still restarts it, as it does with no late tick.
        s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        assert!(s.wants_link());
    }

    #[test]
    fn a_continue_registration_restarts_a_stopped_link() {
        // An animation that starts with no write (the registrations' own
        // wish turning to `Continue`) restarts the link, through the loop's
        // setter and through the event alike; a deadline does not.
        for by_event in [false, true] {
            let mut s = scheduler();
            let v = Instant::now();
            s.observe(tick(v));
            produce(s.step(v));
            s.observe(SchedulerEvent::Completed { published: Some(1) });
            for n in 1..=3 {
                s.observe(tick(v + T * n));
            }
            assert!(!s.wants_link(), "2 idle slots stop the link");
            let set = |s: &mut FrameScheduler, flow: ControlFlow| {
                if by_event {
                    s.observe(SchedulerEvent::Registrations(flow));
                } else {
                    s.set_registrations(flow);
                }
            };
            set(&mut s, ControlFlow::WaitUntil(v + T * 9));
            assert!(
                !s.wants_link(),
                "a deadline restarted it (event: {by_event})"
            );
            set(&mut s, ControlFlow::Continue);
            assert!(
                s.wants_link(),
                "`Continue` left it stopped (event: {by_event})"
            );
        }
    }

    #[test]
    fn a_period_change_on_a_stopped_link_keeps_the_produced_slot() {
        // A caret blinks on a stopped link, so its frames take extrapolated
        // slots (WaitUntil registrations restart it only once the slots are
        // over STALE_SLOTS_AFTER old, and no tick comes here). A new period
        // must not map `now` below the last of them: every slot up to it
        // would read as taken and the window would stall.
        let mut s = scheduler();
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        for n in 1..=3 {
            s.observe(tick(v + T * n));
        }
        assert!(!s.wants_link());
        let blink = Duration::from_millis(500);
        let mut at = v + T * 3;
        let mut last = 0;
        for id in 2..22 {
            at += blink;
            s.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(at)));
            let frame = produce(s.step(at));
            assert!(frame.info.slot.0 > last);
            last = frame.info.slot.0;
            s.observe(SchedulerEvent::Completed {
                published: Some(id),
            });
        }
        assert!(s.wants_link(), "stale slots restarted it");
        s.observe(SchedulerEvent::Period(T * 2));
        at += blink;
        s.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(at)));
        let frame = produce(s.step(at));
        assert!(frame.info.slot.0 > last);
        assert_eq!(frame.info.period, T * 2);
        last = frame.info.slot.0;
        s.observe(SchedulerEvent::Completed {
            published: Some(22),
        });
        let key = at + Duration::from_millis(100);
        s.observe(SchedulerEvent::Input {
            at: key,
            received: key,
            pointer: false,
        });
        let frame = produce(s.step(key));
        assert_eq!(frame.info.kind, FrameKind::Input);
        assert!(frame.info.slot.0 > last);
    }

    #[test]
    fn a_pointer_event_counts_toward_its_own_slot_even_out_of_order() {
        // The rate test reads the previous slot's pointer events. A tick
        // with a jittered timestamp can map an event to an earlier slot
        // than the one before it: it still counts there.
        let mut s = scheduler();
        // Keep L(k) at V(k) + 0.333 ms: 6.2 ms of u plus m + h + a is 8 ms.
        for _ in 0..crate::latch::MIN_STAGE_COST_SAMPLES {
            s.observe(SchedulerEvent::StageCosts {
                u: Duration::from_micros(6_200),
                r: Duration::ZERO,
                g: Duration::ZERO,
            });
        }

        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        for n in 1..=3 {
            s.observe(tick(v + T * n));
        }
        let pointer = |received| SchedulerEvent::Input {
            at: received,
            received,
            pointer: true,
        };
        s.observe(pointer(v + T * 3 + Duration::from_millis(1)));
        s.observe(tick(v + T * 4));
        s.observe(pointer(v + T * 4 + Duration::from_micros(50)));
        let now = v + T * 4 + Duration::from_micros(100);
        // One event in slot 3: the refresh rate, so slot 4 produces at once.
        let mut once = s.clone();
        assert!(matches!(once.step(now), Decision::Produce(_)));
        // A second slot-3 event, observed after the slot-4 one: the pointer
        // is faster than the refresh rate, so slot 4 waits for L(4).
        s.observe(pointer(v + T * 3 + Duration::from_millis(2)));
        let latch = v + T * 5
            - (s.serial_estimate() + crate::latch::latch_reserve(crate::latch::LATCH_RESERVE));
        assert!(latch > now);
        assert_eq!(s.step(now), Decision::WaitUntil(latch));
        // An event older than both tracked slots changes nothing.
        s.observe(pointer(v + T + Duration::from_millis(1)));
        assert_eq!(s.step(now), Decision::WaitUntil(latch));
    }

    #[test]
    fn an_event_in_its_own_slot_waits_only_under_seven_eighths_of_the_period() {
        // A pointer event early in its own free slot, before L(1), with a
        // jitter envelope wide enough that its successor may land there
        // before L(1) at any smoothed gap under T. Under LateLatch it waits
        // for that successor only while the smoothed gap is under 7/8 T; at
        // 7/8 T and over, and under Bypass, it produces at once.
        let mut s = scheduler();
        // Keep L(k) at V(k) + 0.333 ms: 6.2 ms of u plus m + h + a is 8 ms.
        for _ in 0..crate::latch::MIN_STAGE_COST_SAMPLES {
            s.observe(SchedulerEvent::StageCosts {
                u: Duration::from_micros(6_200),
                r: Duration::ZERO,
                g: Duration::ZERO,
            });
        }

        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(tick(v + T));
        let received = v + T + Duration::from_micros(100);
        s.observe(SchedulerEvent::Input {
            at: received,
            received,
            pointer: true,
        });
        let latch = v + T * 2
            - (s.serial_estimate() + crate::latch::latch_reserve(crate::latch::LATCH_RESERVE));
        assert!(latch > received);
        let step = |gap: Duration, rule: InputRule| {
            let mut s = s.clone();
            s.set_input_rule(rule);
            s.pointer_cadence = PointerCadence {
                last: Some(received),
                previous: Some(received - gap),
                gap: Some(gap),
                jitter: Duration::from_millis(3),
            };
            s.step(received)
        };
        let threshold = T * 7 / 8;
        let under = threshold - Duration::from_micros(10);
        assert_eq!(
            step(under, InputRule::LateLatch),
            Decision::WaitUntil(latch)
        );
        assert!(matches!(
            step(under, InputRule::Bypass),
            Decision::Produce(_)
        ));
        for gap in [threshold, T - Duration::from_micros(10)] {
            let decision = step(gap, InputRule::LateLatch);
            assert!(
                matches!(decision, Decision::Produce(_)),
                "gap {gap:?}: {decision:?}"
            );
        }
    }

    const COVERED: ActivityState = ActivityState {
        occluded: true,
        ..ActivityState::ACTIVE
    };

    fn paint() -> SchedulerEvent {
        SchedulerEvent::Demand(FrameDemand::from(Lane::Paint))
    }

    /// Step from `now` through every wait to the frame.
    fn next_frame(s: &mut FrameScheduler, mut now: Instant) -> super::Produce {
        for _ in 0..4 {
            match s.step(now) {
                Decision::Produce(produce) => return produce,
                Decision::WaitUntil(at) => now = at,
                other => panic!("expected a frame, got {other:?}"),
            }
        }
        panic!("no frame after four waits");
    }

    /// A covered window (ADR-054 D7): covering takes one ingest-only step
    /// at once; then a feed's data waiting asks for one at most every
    /// 250 ms from the last, and an inbox filling up for one at once.
    /// Content demand and registrations ask for none: they wait for the
    /// exposure frame. With no feed data since the last step nothing is
    /// asked (no free-running timer), and feed data long after the last
    /// ingests at once. No link, no frame. Exposure produces one frame.
    #[test]
    fn a_covered_window_ingests_feed_data_at_most_at_4_hz() {
        let mut s = scheduler();
        let t0 = Instant::now();
        s.observe(tick(t0));
        produce(s.step(t0));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(SchedulerEvent::Activity(COVERED));
        let ms = Duration::from_millis;
        assert_eq!(s.step(t0 + ms(1)), Decision::Ingest, "the cover's");
        assert_eq!(s.step(t0 + ms(1)), Decision::Idle, "then nothing");
        assert!(!s.wants_link());
        s.observe(paint());
        s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        assert_eq!(
            s.step(t0 + ms(2)),
            Decision::Idle,
            "demand and registrations wait for the exposure"
        );
        assert_eq!(s.wait_cause(t0 + ms(2)), None);
        assert!(!s.wants_link());
        s.observe(SchedulerEvent::Registrations(ControlFlow::Break));
        s.observe(SchedulerEvent::FeedWaiting);
        let due = t0 + ms(1) + COVERED_INGEST_PERIOD;
        assert_eq!(s.step(t0 + ms(3)), Decision::WaitUntil(due));
        assert_eq!(s.wait_cause(t0 + ms(3)), Some(WaitCause::Ingest));
        s.observe(SchedulerEvent::FeedWaiting);
        assert_eq!(
            s.step(t0 + ms(4)),
            Decision::WaitUntil(due),
            "the timer stays"
        );
        assert_eq!(s.step(due), Decision::Ingest);
        assert_eq!(s.step(due), Decision::Idle, "nothing since: no timer");
        // An inbox filling up does not wait for the timer.
        s.observe(SchedulerEvent::FeedWaiting);
        assert!(matches!(s.step(due + ms(1)), Decision::WaitUntil(_)));
        s.observe(SchedulerEvent::InboxFilling);
        assert_eq!(s.step(due + ms(1)), Decision::Ingest);
        assert_eq!(
            s.step(due + ms(1)),
            Decision::Idle,
            "its feed data went with it"
        );
        s.observe(SchedulerEvent::InboxFilling);
        assert_eq!(s.step(due + ms(2)), Decision::Ingest, "filling up alone");
        // Long after the last, feed data ingests at once.
        s.observe(SchedulerEvent::FeedWaiting);
        assert_eq!(s.step(due + ms(5_000)), Decision::Ingest);
        assert!(!s.wants_link(), "no link while covered");
        assert_eq!(s.paced_due(due + ms(5_000)), None, "no paced frame");
        // Exposure: a frame from the state as it is, then nothing.
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        assert!(s.wants_link());
        let at = due + ms(5_001);
        let frame = next_frame(&mut s, at);
        s.observe(SchedulerEvent::Completed {
            published: Some(frame.info.slot.0),
        });
        assert!(!s.has_pending());
        // A visible window: feed data and filling up change nothing, and
        // ask for no ingest past the cover's once it is covered again.
        s.observe(SchedulerEvent::FeedWaiting);
        s.observe(SchedulerEvent::InboxFilling);
        assert!(!s.has_pending());
        s.observe(SchedulerEvent::Activity(COVERED));
        assert_eq!(s.step(at + ms(100)), Decision::Ingest, "the cover's");
        assert_eq!(s.step(at + ms(100)), Decision::Idle);
    }

    /// Covering ingests once at once, with demand pending or not (what
    /// waits at the cover sends no later feed wake), and the demand no
    /// frame took stays for the exposure frame.
    #[test]
    fn covering_ingests_once_at_once() {
        for pending in [false, true] {
            let mut s = scheduler();
            let t0 = Instant::now();
            s.observe(tick(t0));
            produce(s.step(t0));
            s.observe(SchedulerEvent::Completed { published: Some(1) });
            if pending {
                s.observe(paint());
            }
            s.observe(SchedulerEvent::Activity(COVERED));
            assert_eq!(s.step(t0 + T / 2), Decision::Ingest);
            assert_eq!(s.step(t0 + T / 2), Decision::Idle);
            assert_eq!(s.has_pending(), pending, "the exposure frame owes it");
        }
    }

    #[test]
    fn an_occluded_window_idles_with_demand_pending() {
        let mut s = scheduler();
        let t0 = Instant::now();
        s.observe(SchedulerEvent::Activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        }));
        assert_eq!(s.step(t0), Decision::Ingest, "the cover's ingest");
        assert_eq!(s.step(t0), Decision::Idle);
        assert!(s.has_pending());
        assert!(!s.wants_link());
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        assert!(s.wants_link());
        assert_eq!(produce(s.step(t0)).info.kind, FrameKind::Initial);
    }

    #[test]
    fn a_tick_well_after_the_last_frame_opens_a_new_slot() {
        let mut s = scheduler();
        let v = Instant::now();
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: None });
        // A key press 100 µs before the extrapolated boundary is labelled
        // with the next slot (it cannot make the current vsync).
        let key = v + T - Duration::from_micros(100);
        s.observe(SchedulerEvent::Input {
            at: key,
            received: key,
            pointer: false,
        });
        let frame = produce(s.step(key));
        assert_eq!(frame.info.slot.0, 1);
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        // The first tick comes more than T/2 after that frame, but rounds to
        // slot 1: it must still open a fresh slot for the animation.
        let first = v + T * 3 / 2 - Duration::from_micros(50);
        s.observe(tick(first));
        s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        let next = produce(s.step(first + Duration::from_micros(10)));
        assert_eq!(next.info.slot.0, 2);
        assert_eq!(next.info.begin, first);
    }

    fn tick_at(at: Instant, period: Duration) -> SchedulerEvent {
        SchedulerEvent::Link(LinkTick {
            timestamp: at,
            target: at + period,
            period,
            native_period: period,
        })
    }

    #[test]
    fn the_late_latch_reserves_handoff_and_acquire_at_native_rates() {
        use crate::latch::{HANDOFF_AND_ACQUIRE, LATCH_RESERVE, MIN_STAGE_COST_SAMPLES};
        for (nanos, seed_after_vk) in [
            (8_333_333, 33_333),
            (6_944_444, 0),
            (6_060_606, 0),
            (4_166_666, 0),
        ] {
            let period = Duration::from_nanos(nanos);
            let mut s = FrameScheduler::new(SchedulerConfig::for_period(period));
            let budgets = s.budgets();
            assert!(budgets.serial() + HANDOFF_AND_ACQUIRE + LATCH_RESERVE <= period);
            let v = Instant::now();
            s.observe(tick_at(v, period));
            produce(s.step(v));
            s.observe(SchedulerEvent::Completed { published: Some(1) });
            let v1 = v + period;
            s.observe(tick_at(v1, period));
            s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
            let seeded = v1 + Duration::from_nanos(seed_after_vk);
            // At 144, 165 and 240 Hz the seed fills the period exactly:
            // step(V(k)) produces now, with no nanosecond timer hop.
            let decision = s.step(v1);
            let frame = if seed_after_vk == 0 {
                let frame = produce(decision);
                assert_eq!(frame.info.now, v1);
                frame
            } else {
                assert_eq!(decision, Decision::WaitUntil(seeded), "{period:?}");
                produce(s.step(seeded))
            };
            let chain = budgets.serial() + HANDOFF_AND_ACQUIRE;
            assert!(seeded + chain + LATCH_RESERVE <= v1 + period, "{period:?}");
            assert_eq!(frame.info.target, v1 + period);
            assert_eq!(frame.info.target - frame.info.deadline, LATCH_RESERVE);
            s.observe(SchedulerEvent::Completed { published: Some(2) });
            for _ in 0..MIN_STAGE_COST_SAMPLES {
                s.observe(SchedulerEvent::StageCosts {
                    u: Duration::from_micros(500),
                    r: Duration::from_micros(400),
                    g: Duration::from_micros(600),
                });
            }
            let v2 = v1 + period;
            s.observe(tick_at(v2, period));
            s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
            let warm = v2 + period - Duration::from_micros(3_300);
            assert_eq!(s.step(v2), Decision::WaitUntil(warm), "{period:?}");
        }
    }

    #[test]
    fn a_chain_longer_than_the_period_still_targets_the_next_refresh() {
        use crate::latch::MIN_STAGE_COST_SAMPLES;
        let mut s = scheduler();
        // 6.6 + 1.5 fits T; 6.6 + 1.5 + 0.3 does not.
        for _ in 0..MIN_STAGE_COST_SAMPLES {
            s.observe(SchedulerEvent::StageCosts {
                u: Duration::from_micros(6_600),
                r: Duration::ZERO,
                g: Duration::ZERO,
            });
        }
        let v = Instant::now();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(tick(v + T));
        s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        let info = produce(s.step(v + T)).info;
        assert_eq!(info.target, v + T * 2);
        assert_eq!(info.target - info.begin, info.period);
    }

    /// Under a pacer: a frame is due at once for any demand but a waiting
    /// registration, at that registration's deadline for it alone, and
    /// never while nothing is pending or the window is occluded. The input
    /// rule's wait for a pointer's successor plays no part.
    #[test]
    fn a_paced_frame_is_due_at_once_for_demand_and_at_a_registrations_deadline() {
        let mut s = scheduler();
        let t0 = Instant::now();
        let start = |at| Some(PacedDue::Start(at));
        assert_eq!(s.paced_due(t0), start(t0), "the initial frame");
        let frame = s.produce_paced(t0, paced(t0));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        assert_eq!(frame.info.kind, FrameKind::Initial);
        assert_eq!(s.paced_due(t0), None, "nothing pending");
        let later = t0 + T * 4;
        s.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(later)));
        assert_eq!(s.paced_due(t0), start(later), "the registration's deadline");
        // A present deadline goes to the pacer as it is, with a start
        // deadline pending beside it.
        let glass = t0 + T * 6;
        s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(glass)));
        let present = |start| {
            Some(PacedDue::Present {
                present: glass,
                start,
            })
        };
        assert_eq!(s.paced_due(t0), present(None), "a present deadline");
        s.observe(SchedulerEvent::Registrations(ControlFlow::Either {
            start: later,
            present: glass,
        }));
        assert_eq!(s.paced_due(t0), present(Some(later)), "both deadlines");
        // A fast pointer would late-latch at L(k) under `step`; paced, its
        // frame is due at once.
        for i in 1..=3 {
            let at = t0 + T / 4 * i;
            s.observe(SchedulerEvent::Input {
                at,
                received: at,
                pointer: true,
            });
        }
        let now = t0 + T;
        assert_eq!(
            s.paced_due(now),
            start(now),
            "input wins over the deadlines"
        );
        s.observe(SchedulerEvent::Activity(ActivityState {
            occluded: true,
            ..ActivityState::ACTIVE
        }));
        assert_eq!(s.paced_due(now), None, "an occluded window idles");
        s.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
        s.observe(SchedulerEvent::Activity(ActivityState::ACTIVE));
        assert_eq!(
            s.paced_due(now),
            start(now),
            "a registration that continues"
        );
    }

    /// A paced frame takes every pending demand, carries the pacer's target,
    /// call and period, and its latch point is the start the pacer planned.
    #[test]
    fn a_paced_frame_carries_the_pacers_plan_and_takes_the_demand() {
        let mut s = scheduler();
        let t0 = Instant::now();
        s.produce_paced(t0, paced(t0));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        let at = t0 + T + T / 3;
        s.observe(SchedulerEvent::Input {
            at,
            received: at,
            pointer: true,
        });
        s.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        let plan = paced(at);
        let frame = s.produce_paced(at, plan);
        assert_eq!(
            (frame.info.target, frame.info.deadline, frame.info.period),
            (plan.target, plan.call, plan.period)
        );
        assert_eq!(frame.info.begin, plan.target - plan.period);
        assert_eq!(frame.info.now, at);
        assert_eq!(frame.info.kind, FrameKind::Input);
        assert_eq!(
            frame.latch,
            super::LatchPoint {
                at: plan.call - plan.work,
                estimate: plan.work,
                reserve: plan.reserve,
            }
        );
        s.observe(SchedulerEvent::Completed { published: Some(2) });
        assert_eq!(
            s.paced_due(at),
            None,
            "the frame took the input and the paint"
        );
        assert!(!s.has_pending());
    }

    /// F-650: a scheduler whose initial frame went out on a tick at `v`
    /// and whose link then stopped after its idle slots (ticks at `v + T`
    /// to `v + 3T`).
    fn stopped(v: Instant) -> FrameScheduler {
        let mut s = scheduler();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        for k in 1..=3_u32 {
            s.observe(tick(v + T * k));
        }
        assert!(!s.wants_link(), "link stopped");
        s
    }

    /// Where a scheduler parked on a present deadline `present` waits at
    /// `now` (on a copy), checked to be the start of the first slot whose
    /// target is at or after `present`, `delay` past a boundary of the grid
    /// from `origin` at `period`.
    fn parked_start(
        s: &FrameScheduler,
        now: Instant,
        present: Instant,
        (origin, period, delay): (Instant, Duration, Duration),
    ) -> Instant {
        let Decision::WaitUntil(due) = s.clone().step(now) else {
            panic!("parked");
        };
        let begin = due - delay;
        let off = (begin - origin).as_nanos() % period.as_nanos();
        assert_eq!(off, 0, "on the grid from {origin:?} at {period:?}");
        assert!(begin + period >= present, "its target is at or after it");
        assert!(begin < present, "the first such slot");
        due
    }

    /// F-446, replacing F-650's grid flag (the core held a copy of the slots
    /// and dropped it when they moved): a present deadline's start is solved
    /// on the slots the newest tick or reading anchors, so a parked wake
    /// follows every move at once. On a stopped link: a tick on the grid,
    /// with jitter, at another phase and at another rate each put it on
    /// that tick's grid; a stale or duplicate tick moves nothing; a period
    /// reading moves it onto the new period. While the link ticks a reading
    /// moves nothing, and the next tick, carrying the new period, does.
    #[test]
    fn a_present_deadlines_start_follows_the_slots_the_ticks_anchor() {
        let v = Instant::now();
        let us = Duration::from_micros;
        let stopped_delay = TICK_JITTER_TOLERANCE;
        let mut s = stopped(v);
        let present = v + T * 600 + T * 3 / 10;
        s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(
            present,
        )));
        let mut now = v + T * 3;
        let first = parked_start(&s, now, present, (v, T, stopped_delay));
        assert_eq!(first, v + T * 600 + stopped_delay, "the old grid");
        let mut last = first;
        let seventy_five = Duration::from_nanos(13_333_333);
        for (name, at, period, moved) in [
            ("on the grid", v + T * 4, T, false),
            ("jitter", v + T * 5 + us(200), T, true),
            ("another phase", v + T * 6 + us(3_200), T, true),
            ("another rate", v + T * 7 + us(3_200), seventy_five, true),
        ] {
            s.observe(tick_at(at, period));
            now = at;
            let due = parked_start(&s, now, present, (at, period, stopped_delay));
            assert_eq!(due != last, moved, "{name}");
            last = due;
        }
        s.observe(tick(v + T * 5));
        s.observe(tick_at(v + T * 7 + us(3_200), seventy_five));
        assert_eq!(
            s.clone().step(now),
            Decision::WaitUntil(last),
            "stale, duplicate"
        );
        let sixty = Duration::from_nanos(16_666_667);
        s.observe(SchedulerEvent::Period(sixty));
        let Decision::WaitUntil(due) = s.clone().step(now) else {
            panic!("parked");
        };
        assert_ne!(due, last, "a reading on a stopped link");
        let begin = due - stopped_delay;
        assert!(
            begin < present && begin + sixty >= present,
            "on the 60 Hz slots"
        );

        // While the link ticks (its idle slots after a frame), a reading
        // waits for the tick that carries it.
        let mut s = scheduler();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(tick(v + T));
        assert!(s.wants_link(), "the link still ticks its idle slots");
        let present = v + T * 40 + T * 3 / 10;
        s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(
            present,
        )));
        let ticking = (v, T, T / TICK_GRACE_DIVISOR);
        let before = parked_start(&s, v + T, present, ticking);
        s.observe(SchedulerEvent::Period(T * 2));
        assert_eq!(
            parked_start(&s, v + T, present, ticking),
            before,
            "ignored while the link ticks"
        );
        s.observe(tick_at(v + T * 2, T * 2));
        let carried = (v + T * 2, T * 2, T * 2 / TICK_GRACE_DIVISOR);
        let after = parked_start(&s, v + T * 2, present, carried);
        assert_ne!(after, before, "the next tick carries it");
    }

    /// F-446 with F-650: after a display change or a period reading on a
    /// stopped link, a timed registration's frame on the slots restarts the
    /// link, so its ticks anchor the slots on the display's grid before the
    /// next deadline is solved on them; the link then stops after its idle
    /// slots, and the next timed frame, the grid confirmed by a running
    /// tick, leaves it stopped. Without a change none restarts it while the
    /// slots extrapolate a tick under `STALE_SLOTS_AFTER` old
    /// (`parked_deadline_frames_do_not_extend_the_links_idle_lifetime`;
    /// `a_timed_frame_on_stale_slots_restarts_the_link_to_anchor_them`).
    #[test]
    fn a_timed_frame_after_a_display_change_restarts_the_link_once() {
        let v = Instant::now();
        for (name, flow) in [
            ("start", ControlFlow::WaitUntil(v + T * 20)),
            ("present", ControlFlow::PresentAt(v + T * 20)),
        ] {
            for change in ["display", "reading", "none"] {
                let mut s = stopped(v);
                match change {
                    "display" => s.display_changed(),
                    "reading" => s.observe(SchedulerEvent::Period(T * 2)),
                    _ => {}
                }
                s.observe(SchedulerEvent::Registrations(flow));
                let Decision::WaitUntil(due) = s.step(v + T * 3) else {
                    panic!("{name}, {change}: parked");
                };
                assert!(!s.wants_link(), "{name}, {change}: stopped while parked");
                produce(s.step(due));
                assert_eq!(
                    s.wants_link(),
                    change != "none",
                    "{name}, {change}: the fire restarts it after a change"
                );
                s.observe(SchedulerEvent::Completed { published: Some(1) });
                if change == "none" {
                    continue;
                }
                let period = s.slot_period();
                let mut at = due;
                for _ in 0..3 {
                    at += period;
                    s.observe(tick_at(at, period));
                }
                assert!(
                    !s.wants_link(),
                    "{name}, {change}: stopped after its idle slots"
                );
                let next = at + period * 10;
                s.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(next)));
                produce(s.step(next));
                assert!(!s.wants_link(), "{name}, {change}: confirmed, left stopped");
            }
        }
    }

    /// F-446, replacing F-650's first-lead sweep: on a stopped link a
    /// present deadline `at` at every phase across a slot (on a boundary,
    /// either side of the jitter band, mid-slot, a nanosecond short of the
    /// next) waits for the start of the first slot whose target is at or
    /// after it, and its timer firing late (by up to half a period: the
    /// slot's start plus the lateness and the jitter tolerance stays inside
    /// the slot) still produces that slot's frame: its target is at or
    /// after `at` and under a period after it.
    #[test]
    fn a_late_fire_keeps_a_present_deadlines_slot_at_every_phase() {
        let ns = Duration::from_nanos;
        let us = Duration::from_micros;
        let offsets = [
            Duration::ZERO,
            ns(1),
            us(100),
            TICK_JITTER_TOLERANCE - ns(1),
            TICK_JITTER_TOLERANCE,
            TICK_JITTER_TOLERANCE + ns(1),
            T / 2,
            T - TICK_JITTER_TOLERANCE - ns(1),
            T - TICK_JITTER_TOLERANCE,
            T - us(100),
            T - ns(1),
        ];
        let latenesses = [Duration::ZERO, ns(1), us(50), us(1_000), T / 2];
        let v = Instant::now();
        for offset in offsets {
            for late in latenesses {
                let mut s = stopped(v);
                let at = v + T * 20 + offset;
                s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(at)));
                let Decision::WaitUntil(due) = s.step(v + T * 4) else {
                    panic!("{offset:?}: parked");
                };
                let target = produce(s.step(due + late)).info.target;
                assert!(
                    target >= at && target - at < T,
                    "{offset:?} {late:?}: target {target:?} for {at:?}"
                );
            }
        }
    }

    /// A tick the old display sent before a display change, taken after it
    /// as the link's last idle slot ends, confirms the slots but cannot stop
    /// the link on the old grid: the link runs its idle slots after it, and
    /// the new display's ticks anchor the slots before it stops.
    #[test]
    fn a_stale_tick_after_a_display_change_cannot_stop_the_link_on_the_old_grid() {
        let v = Instant::now();
        let mut s = scheduler();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        s.observe(tick(v + T));
        s.observe(tick(v + T * 2));
        assert!(s.wants_link(), "one idle slot to go");
        s.display_changed();
        s.observe(tick(v + T * 3));
        assert!(s.wants_link(), "the stale tick does not stop it");
        // The new display: 120 Hz at another phase.
        let new = v + T * 4 + Duration::from_millis(3);
        s.observe(tick(new));
        assert!(s.wants_link(), "its idle slots after the confirming tick");
        s.observe(tick(new + T));
        assert!(!s.wants_link(), "stopped on the new grid");
        let present = new + T * 50 + T * 3 / 10;
        s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(
            present,
        )));
        parked_start(&s, new + T * 2, present, (new, T, TICK_JITTER_TOLERANCE));
    }

    /// A stopped link's slots extrapolate its last tick, whose period is
    /// the display's give or take the two clocks' drift. A timed frame on
    /// slots extrapolated for over `STALE_SLOTS_AFTER` restarts the link,
    /// and its next tick anchors them again, so a 1 Hz clock keeps every
    /// frame on the display's refresh: over 20 s on a display 50 ppm slower
    /// than its ticks say, each frame's target is within the jitter
    /// tolerance of a vsync, and the link restarts every other second.
    /// Extrapolated for the whole run the slots would drift 1 ms off it.
    #[test]
    fn a_timed_frame_on_stale_slots_restarts_the_link_to_anchor_them() {
        let v = Instant::now();
        let vsync = T + T / 20_000;
        let run = 20_u32;
        assert!(
            (vsync - T) * 120 * run > TICK_JITTER_TOLERANCE * 3,
            "the drift a run without restarts would reach"
        );
        let off_grid = |at: Instant| {
            let off = (at - v).as_nanos() % vsync.as_nanos();
            off.min(vsync.as_nanos() - off)
        };
        let mut s = scheduler();
        s.observe(tick(v));
        produce(s.step(v));
        s.observe(SchedulerEvent::Completed { published: Some(1) });
        let mut k = 1_u32;
        while s.wants_link() {
            s.observe(tick(v + vsync * k));
            k += 1;
        }
        let mut restarts = 0;
        for n in 1..=run {
            let at = v + Duration::from_secs(u64::from(n));
            s.observe(SchedulerEvent::Registrations(ControlFlow::PresentAt(at)));
            let Decision::WaitUntil(due) = s.step(v + vsync * k) else {
                panic!("{n}: parked");
            };
            let info = produce(s.step(due)).info;
            assert!(
                off_grid(info.target) <= TICK_JITTER_TOLERANCE.as_nanos(),
                "{n}: target {:?} off the display's refresh",
                Duration::from_nanos(u64::try_from(off_grid(info.target)).unwrap_or(0))
            );
            s.observe(SchedulerEvent::Completed {
                published: Some(u64::from(n) + 1),
            });
            s.observe(SchedulerEvent::Registrations(ControlFlow::Break));
            restarts += u32::from(s.wants_link());
            k = u32::try_from((due - v).as_nanos() / vsync.as_nanos()).unwrap_or(0) + 1;
            while s.wants_link() {
                s.observe(tick(v + vsync * k));
                k += 1;
            }
        }
        assert_eq!(restarts, run / 2, "every other second");
    }

    /// A pacer's plan for a frame started at `now`: two refreshes on, called
    /// 1.5 ms before, after 1 ms of work.
    fn paced(now: Instant) -> super::PacedFrame {
        let target = now + T * 2;
        super::PacedFrame {
            target,
            call: target - Duration::from_micros(1_500),
            period: Duration::from_nanos(6_060_606),
            work: Duration::from_millis(1),
            reserve: Duration::from_micros(1_500),
        }
    }
}
