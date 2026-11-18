//! Per-frame stage stamps (KUI v2; moved from `kui::metrics` in V1).
//!
//! `kui::metrics` owns the ring, the per-window hub and the link-slot
//! accountant; this module owns the record types, so the frame loop, the
//! perf harness and kui-canary share one definition.
//!
//! Every stamp is nanoseconds since the process-wide [`timing_epoch`], so
//! records from different windows and threads share one clock domain. A
//! stamp of `0` means "stage not reached"; real stamps are at least 1 ns.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::demand::{FrameDemand, Lane};
use crate::info::FrameKind;

/// One frame's main-pass GPU timing, from pass-level timestamp writes.
///
/// Durations only: wgpu-profiler reports times in an undefined origin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GpuFrameTiming {
    /// The frame these passes belong to.
    pub frame_id: u64,
    /// Timed passes in the frame.
    pub pass_count: u32,
    /// Passes whose timestamps were missing or had `end <= begin`. On Apple
    /// Metal, resolving a frame's queries before the GPU has completed it
    /// reads a stale end value (`end < begin`). `gpu-timing` resolves only
    /// completed frames, so a nonzero count points at the driver.
    pub degenerate_pass_count: u32,
    /// Sum of valid pass durations.
    pub busy_ns: u64,
    /// First valid pass begin → last valid pass end.
    pub span_ns: u64,
}

impl GpuFrameTiming {
    /// True when at least one pass was timed and none was degenerate.
    pub const fn is_valid(&self) -> bool {
        self.pass_count > 0 && self.degenerate_pass_count == 0
    }
}

static TIMING_EPOCH: OnceLock<Instant> = OnceLock::new();

/// Process-wide origin of every FrameTimings stamp.
///
/// Initialised on first use. `EventTimestamp::now` calls it before it reads
/// the clock and `EventTimestamp::from_os` raises an earlier OS event time
/// to it, so every event instant is at or after the epoch, and
/// `WindowTimings::new` calls it, so the epoch precedes the first stamp of
/// every window. After initialisation it is a single `OnceLock` read that
/// never allocates.
#[inline]
pub fn timing_epoch() -> Instant {
    *TIMING_EPOCH.get_or_init(Instant::now)
}

/// Convert an instant into a FrameTimings stamp (ns since [`timing_epoch`]).
///
/// Instants at or before the epoch map to 1, so they stay distinguishable
/// from the "not reached" sentinel 0.
pub fn stamp_ns(at: Instant) -> u64 {
    let nanos = at.saturating_duration_since(timing_epoch()).as_nanos();
    u64::try_from(nanos).unwrap_or(u64::MAX).max(1)
}

/// `duration` in whole ns, saturating.
fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Inverse of [`stamp_ns`]: `None` for the "not reached" sentinel 0.
pub fn instant_from_stamp_ns(stamp: u64) -> Option<Instant> {
    (stamp != 0).then(|| timing_epoch() + Duration::from_nanos(stamp))
}

/// Number of stamped stages per frame.
pub const FRAME_STAGE_COUNT: usize = 13;

/// Pipeline stages stamped per frame, in pipeline order.
///
/// UI stages are stamped by the window task, `Published` by
/// `RenderThread::publish`, and the render stages by the render thread from
/// the instants the surface returns in `SurfaceFrameOutcome`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[repr(u8)]
pub enum FrameStage {
    /// UI: `FrameStep::run` entry, the loop's clock sample for the frame. The
    /// frame's link slot is in `slot_index`, `link_timestamp` and `link_target`.
    ProduceStart = 0,
    /// UI: `ViewContainer::rebuild` returned.
    Rebuilt = 1,
    /// UI: layout plus cursor, focus and scene sync finished.
    LaidOut = 2,
    /// Kept for the record layout. Since FW1' accessibility is built after
    /// publish, off the frame's path, so the step stamps this at `LaidOut`:
    /// `a11y_ns` reads 0 and `record_ns` still spans the record.
    A11yDone = 3,
    /// UI: primitives recorded into the snapshot.
    Recorded = 4,
    /// UI: snapshot handed to the render-thread mailbox.
    Published = 5,
    /// Render: the render thread woke for a pending publication. The render
    /// thread then takes the newest publication, checks it and acquires
    /// (A9). This is the wake for the slot, not for the frame taken: on a
    /// frame taken in place of the one the thread woke for
    /// ([`FrameTimings::swapped_after_acquire`]) it precedes that frame's
    /// own `Published`. A replaced frame's acquire wait is measured from it
    /// (`Dequeued` → `Acquired`), which is why it stays at the wake.
    Dequeued = 6,
    /// Render: `Surface::get_current_texture` returned a drawable. After the
    /// check (A9); a frame replaced after the acquire keeps the acquire's
    /// stamp. A frame taken after the acquire with a rider still on it
    /// reconfigures the surface in its check and acquires again after
    /// `DamageDiffed`, and this stamp is that later acquire.
    Acquired = 7,
    /// Render: `FrameMailbox::take_latest` returned the newest publication,
    /// the take of the frame presented: before the check, or after the
    /// acquire when it replaced the frame first taken.
    TakeLatest = 8,
    /// Render: the check's damage diff finished: before the acquire (A9),
    /// or after it on a frame that replaced the one first taken.
    DamageDiffed = 9,
    /// Render: `CommandEncoder::finish` returned for the frame's commands
    /// (prep, encode and the retained-frame copy). wgpu-core does the real
    /// encode inside `finish`, so `Encoded`→`Submitted` is `Queue::submit`
    /// alone.
    Encoded = 10,
    /// Render: `Queue::submit` returned.
    Submitted = 11,
    /// Render: `Queue::present` returned.
    PresentCalled = 12,
}

impl FrameStage {
    /// Every stage, in pipeline order.
    pub const ALL: [Self; FRAME_STAGE_COUNT] = [
        Self::ProduceStart,
        Self::Rebuilt,
        Self::LaidOut,
        Self::A11yDone,
        Self::Recorded,
        Self::Published,
        Self::Dequeued,
        Self::Acquired,
        Self::TakeLatest,
        Self::DamageDiffed,
        Self::Encoded,
        Self::Submitted,
        Self::PresentCalled,
    ];

    /// Index into [`FrameTimings::stamps_ns`].
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Stable snake_case name for reports.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ProduceStart => "produce_start",
            Self::Rebuilt => "rebuilt",
            Self::LaidOut => "laid_out",
            Self::A11yDone => "a11y_done",
            Self::Recorded => "recorded",
            Self::Published => "published",
            Self::Dequeued => "dequeued",
            Self::DamageDiffed => "damage_diffed",
            Self::Acquired => "acquired",
            Self::TakeLatest => "take_latest",
            Self::Encoded => "encoded",
            Self::Submitted => "submitted",
            Self::PresentCalled => "present_called",
        }
    }
}

/// Terminal outcome of a published frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub enum FrameOutcome {
    /// Not yet terminal. Records are never committed in this state.
    #[default]
    Pending,
    /// `Queue::present` returned.
    Submitted,
    /// The surface acquire failed transiently (lost, outdated, timeout or
    /// validation).
    SkippedTransient,
    /// The window was occluded, so there was no present.
    SkippedOccluded,
    /// Its damage was empty: nothing changed on screen, so it was neither
    /// rendered nor presented (V1-D14). Not a failure; no retry is owed.
    SkippedEmptyDamage,
    /// Displaced in the latest-wins mailbox before the render thread
    /// dequeued it. Its consumed input is also carried by the frame that
    /// displaced it.
    Overwritten,
}

/// Where [`FrameTimings::presented_ns`] came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub enum PresentedSource {
    /// No presented time recorded.
    #[default]
    None,
    /// Lower bound: the `Queue::present` return. This is V0's fallback;
    /// the display latched later.
    PresentCallLowerBound,
    /// Exact: the drawable's own `presentedTime`, from its presented
    /// handler on Metal. It replaces the lower bound one to three
    /// refreshes after the present call, when the render thread drains the
    /// reading.
    DrawablePresentedTime,
    /// The drawable's presented handler reported no time (`presentedTime`
    /// 0): the reading is missing, for a drawable Metal did not show or
    /// could not time. `presented_ns` keeps the present-call lower bound.
    DrawableMissing,
}

/// What the host knew of the newest input's OS event time, for a frame
/// record (`metrics`).
///
/// The host's event clock decides it beside the time it hands the
/// framework (`EventTimestamp::instant`), which this never changes: a stamp
/// the clock could not trust still reaches the framework as the receipt.
/// This keeps why, and for a stale or rejected stamp the OS time itself
/// ([`FrameTimings::input_newest_os_ns`]), so a report can tell a main
/// thread that held an event from one that had no OS time to give.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub enum OsEventTime {
    /// Input the program made (injected, synthesized): no OS event.
    #[default]
    Injected,
    /// The host had an OS event of a type that can back the input, within
    /// its bounds: the event time is the OS time.
    Os,
    /// The host had no OS event of a type that can back the input, or its
    /// time was not finite.
    Unmatched,
    /// The OS time came after the receipt by at most
    /// [`MAX_OS_FUTURE_SKEW`]: the clock conversion's skew, so the receipt
    /// stands for it.
    FutureSkew,
    /// The OS time came after the receipt by more than
    /// [`MAX_OS_FUTURE_SKEW`]: no time the event could have had.
    Rejected,
    /// The OS time came before the receipt by more than the host's age
    /// bound: a main thread that held the event that long. The host
    /// schedules on the receipt; the record keeps the OS time.
    Stale,
}

/// How far after its receipt an OS event time may come and still be taken
/// for clock skew ([`OsEventTime::FutureSkew`]) rather than rejected.
pub const MAX_OS_FUTURE_SKEW: Duration = Duration::from_millis(1);

/// What a drawable's presented handler reported for a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawableReading {
    /// The drawable reached the glass at this stamp.
    Presented(u64),
    /// The handler had no time for it.
    Missing,
}

/// Latency from the newest and the oldest input a frame consumed.
///
/// Each is measured from the input's event time (`EventTimestamp::instant`):
/// the OS event time the host stamped, or the receive time when the host had
/// none it could trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct InputLatency {
    /// From the newest consumed input's event time.
    pub newest_ns: u64,
    /// From the oldest consumed input's event time.
    pub oldest_ns: u64,
}

/// What a produced frame was for and what its step did.
///
/// What was asked, the lanes its demand named, and what happened: whether
/// its rebuild ran the tree's reconcile and whether that changed the tree,
/// whether its layout pass ran, it consumed input, it applied new geometry
/// or it forced a full redraw. A copy of bits the frame step already
/// holds, so a reader can split costs by kind of frame. It serializes as
/// its bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct FrameClass(u16);

impl FrameClass {
    /// The frame's demand (fired registrations and requests) named Paint.
    pub const PAINT: Self = Self(1);
    /// Its demand named Layout.
    pub const LAYOUT: Self = Self(1 << 1);
    /// Its demand named Rebuild.
    pub const REBUILD: Self = Self(1 << 2);
    /// Its rebuild changed the tree or an overlay.
    pub const REBUILT: Self = Self(1 << 3);
    /// Its layout pass ran past the clean early-out.
    pub const LAID_OUT: Self = Self(1 << 4);
    /// It consumed input.
    pub const INPUT: Self = Self(1 << 5);
    /// It applied a new size or scale factor.
    pub const GEOMETRY: Self = Self(1 << 6);
    /// It asked the render thread to redraw the whole frame (a resize, an
    /// exposure, the devtools cursor), whatever its damage.
    pub const FULL_DAMAGE: Self = Self(1 << 7);
    /// Its rebuild ran the tree's reconcile, whether or not that changed
    /// anything; [`Self::REBUILT`] says whether it did. An overlay sync
    /// alone does not set it.
    pub const RECONCILED: Self = Self(1 << 8);

    /// The lanes of `demand`.
    pub const fn from_demand(demand: FrameDemand) -> Self {
        let mut class = Self(0);
        if demand.contains(Lane::Paint) {
            class.0 |= Self::PAINT.0;
        }
        if demand.contains(Lane::Layout) {
            class.0 |= Self::LAYOUT.0;
        }
        if demand.contains(Lane::Rebuild) {
            class.0 |= Self::REBUILD.0;
        }
        class
    }

    /// This class with `other`'s bits too.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// This class with `other`'s bits when `on`.
    #[must_use]
    pub const fn with_if(self, other: Self, on: bool) -> Self {
        if on { self.with(other) } else { self }
    }

    /// Whether every bit of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// The raw bits.
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// The group of frames whose costs this one's predicts, the one split
    /// every reader uses: a frame that reconciled, changed the tree or
    /// laid out is [`FrameGroup::Reconciled`]; of the rest, one that
    /// forced a full redraw is [`FrameGroup::FullDamage`], and the others
    /// are [`FrameGroup::PaintOnly`].
    pub const fn group(self) -> FrameGroup {
        if self.0 & (Self::REBUILT.0 | Self::RECONCILED.0 | Self::LAID_OUT.0) != 0 {
            FrameGroup::Reconciled
        } else if self.0 & Self::FULL_DAMAGE.0 != 0 {
            FrameGroup::FullDamage
        } else {
            FrameGroup::PaintOnly
        }
    }

    /// A frame that only repainted its damage: [`FrameGroup::PaintOnly`].
    pub const fn is_paint_only(self) -> bool {
        matches!(self.group(), FrameGroup::PaintOnly)
    }
}

/// The three groups [`FrameClass::group`] splits frames into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum FrameGroup {
    /// It repainted its damage only: no reconcile, no tree change, no
    /// layout, no full redraw.
    PaintOnly,
    /// It reconciled, changed the tree or an overlay, or laid out.
    Reconciled,
    /// It did none of that but redrew the whole frame.
    FullDamage,
}

/// One frame's stage stamps, consumed input and outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FrameTimings {
    /// The window's frame counter for this snapshot.
    pub frame_id: u64,
    /// The scheduler's `SlotIndex` of the slot this frame was produced for.
    pub slot_index: u64,
    /// The frame's link slot start, V(k), as a stamp (`0` = none): the
    /// display link's timestamp, or the grid tick for a grid-driven window.
    pub link_timestamp: u64,
    /// The frame's link target, V(k+1), as a stamp (`0` = none).
    pub link_target: u64,
    /// The display's native refresh period T, in ns (`0` = none): the unit
    /// a presented time is compared with the target in. The link's slot,
    /// `link_target - link_timestamp`, can be longer (a link the OS runs
    /// below the display's rate).
    pub native_period_ns: u64,
    /// Stage stamps indexed by [`FrameStage::index`]; 0 means not reached.
    pub stamps_ns: [u64; FRAME_STAGE_COUNT],
    /// Redraw-requesting input events consumed since the previous frame.
    ///
    /// The four `input_*` fields also cover input from frames this one
    /// displaced in the latest-wins mailbox, because this frame is the one
    /// that shows it. A displaced frame's `Overwritten` record keeps the
    /// input it carried too, so a consumer that totals input over a batch
    /// should skip `Overwritten` records.
    pub input_count: u32,
    /// Event time of the oldest consumed input (0 if none): the OS event
    /// time, or the receive time (see [`InputLatency`]).
    pub input_oldest_ns: u64,
    /// Event time of the newest consumed input (0 if none; see
    /// [`InputLatency`]).
    pub input_newest_ns: u64,
    /// When the host's main thread received the newest consumed input
    /// (`EventTimestamp::received`; 0 if none). It equals
    /// `input_newest_ns` for input without an OS event time, injected input
    /// among it. The host takes it for the scheduler, so carrying it here
    /// costs no clock read.
    pub input_newest_received_ns: u64,
    /// Window-task dequeue of the newest consumed input (0 if none): the
    /// loop-top clock read of the iteration that took it off the channel.
    pub input_newest_dequeued_ns: u64,
    /// When the host's main thread received the oldest consumed input (0 if
    /// none). A fold keeps the one beside the older oldest.
    pub input_oldest_received_ns: u64,
    /// What the host knew of the newest input's OS event time.
    pub input_newest_os: OsEventTime,
    /// The newest input's OS event time, converted, when the host had one
    /// it did not use ([`OsEventTime::Stale`], [`OsEventTime::Rejected`],
    /// [`OsEventTime::FutureSkew`]); 0 otherwise, `input_newest_ns` being
    /// that time.
    pub input_newest_os_ns: u64,
    /// The newest input came from a frame this one displaced: this frame
    /// consumed no input of its own.
    pub input_newest_carried: bool,
    /// Frames with input this one displaced, directly or through a frame it
    /// displaced, whose input it now carries.
    pub input_folded_frames: u32,
    /// When the frame step began, after the iteration's event batch was
    /// dispatched (0 if not stamped): `ProduceStart` is the iteration's
    /// loop-top read, before the batch.
    pub step_start_ns: u64,
    /// Presented time (0 if unknown); see `presented_source`.
    pub presented_ns: u64,
    /// Provenance of `presented_ns`.
    pub presented_source: PresentedSource,
    /// Terminal outcome.
    pub outcome: FrameOutcome,
    /// A newer publication displaced the one the render thread woke for,
    /// while the thread configured the surface before its take or acquired
    /// the drawable after its check, so this frame was taken in its place
    /// (V1-D12, MR-05, A9). Its `Dequeued` stamp is that earlier wake and
    /// precedes its `Published` stamp: [`Self::handoff_ns`] reads 0, and
    /// [`Self::render_cpu_ns`] starts before the frame was published.
    pub swapped_after_acquire: bool,
    /// Work items this frame's rebuild and layout deferred to a later frame
    /// (FW1'). Accessibility, built after publish, is not counted here; the
    /// window's running total is `FrameStep::deferrals_total` in kui.
    pub deferred_items: u32,
    /// What the frame was for and what its step did.
    pub class: FrameClass,
    /// Why the scheduler asked for the frame (`FrameInfo::kind`). `None`
    /// for a record no step wrote.
    pub kind: Option<FrameKind>,
    /// The frame's render cost r, in ns, as the window's late latch takes
    /// it: the render thread's check plus the end of its selection to the
    /// present call's return, acquire wait left out. `None` for a frame
    /// that was not presented or still carried a surface rider.
    pub render_cost_ns: Option<u64>,
    /// The frame's GPU cost g, in ns: its submit's return to the end of the
    /// sentinel committed after its present. It arrives with a later
    /// frame's present, one to four frames on, and is amended onto this
    /// record by frame id; until then, and off Metal, it is `None`. The
    /// frame's UI cost is [`Self::ui_ns`].
    ///
    /// g starts at the submit's return, before the present call, while
    /// [`Self::render_cost_ns`] ends when the present call returns: the two
    /// overlap by the present call, the `Submitted` stamp to the
    /// `PresentCalled` stamp, so u + r + g counts that span twice. The
    /// late latch sums [`Self::latch_gpu_ns`] instead.
    pub gpu_cost_ns: Option<u64>,
    /// The late latch's GPU term for this frame, in ns, exactly as its
    /// estimator summed it: the GPU's end after the present call's return
    /// ([`Self::gpu_cost_ns`] less the present call, at most one native
    /// period), or the fixed cost it took when nothing was measured or the
    /// GPU was behind. `Some` only for a frame whose three costs the latch
    /// joined, whose sample is then [`Self::latch_ui_ns`] +
    /// [`Self::render_cost_ns`] + this. The loop joins a frame one to four
    /// frames after its present, and its next published frame carries the
    /// term to this record.
    pub latch_gpu_ns: Option<u64>,
    /// L(k) of the frame's slot, as a stamp: its V(k+1) less
    /// [`Self::latch_estimate_ns`] and [`Self::latch_reserve_ns`], never
    /// before V(k). A frame that input, a tick or a window's first frame
    /// started can start before it. `None` for a record no step wrote.
    pub latch_point_ns: Option<u64>,
    /// The estimator's p95 of u + r + g, in ns, when the frame was
    /// produced: what its slot's L(k) was computed from.
    pub latch_estimate_ns: Option<u64>,
    /// The reserve L(k) left after the estimate, m + h + a, in ns.
    pub latch_reserve_ns: Option<u64>,
    /// The frame's UI cost u, in ns, exactly as the late latch's estimator
    /// takes it: the loop's clock sample that started the step to its first
    /// reading after the publish call returned. It is written by the path
    /// that feeds the estimator, once the publish has returned, so it
    /// includes the publish call (the mailbox hand-off and the drawing
    /// thread's wake), which [`Self::ui_ns`] leaves out. `None` for a frame
    /// that was not published.
    pub latch_ui_ns: Option<u64>,
    /// Main-pass GPU timing, amended frames later (`gpu-timing`). Frames are
    /// sampled, with at most one timed frame in flight: 1 frame in 2 is
    /// timed when frames are paced, roughly 1 in 3 when a swapchain bounds
    /// the frames in flight, and fewer when frames outrun the GPU. `None`
    /// therefore also means "not timed", so compute GPU percentiles over the
    /// records that have it.
    pub gpu: Option<GpuFrameTiming>,
}

impl FrameTimings {
    /// An empty record for `frame_id`.
    pub fn new(frame_id: u64) -> Self {
        Self {
            frame_id,
            ..Self::default()
        }
    }

    /// Stamp `stage` at `at`.
    pub fn set_stamp(&mut self, stage: FrameStage, at: Instant) {
        self.stamps_ns[stage.index()] = stamp_ns(at);
    }

    /// Record the frame's link slot boundaries, `begin` = V(k) and
    /// `target` = V(k+1), and the display's native period.
    pub fn set_link(&mut self, begin: Instant, target: Instant, native_period: Duration) {
        self.link_timestamp = stamp_ns(begin);
        self.link_target = stamp_ns(target);
        self.native_period_ns = u64::try_from(native_period.as_nanos()).unwrap_or(u64::MAX);
    }

    /// The stamp of `stage`, if reached.
    pub const fn stamp(&self, stage: FrameStage) -> Option<u64> {
        let stamp = self.stamps_ns[stage.index()];
        if stamp == 0 { None } else { Some(stamp) }
    }

    /// Nanoseconds from `from` to `to`, if both were reached.
    pub fn span_ns(&self, from: FrameStage, to: FrameStage) -> Option<u64> {
        Some(self.stamp(to)?.saturating_sub(self.stamp(from)?))
    }

    /// Record the latch point of the frame's slot and what it was computed
    /// from.
    pub fn set_latch(&mut self, latch: crate::LatchPoint) {
        self.latch_point_ns = Some(stamp_ns(latch.at));
        self.latch_estimate_ns = Some(duration_ns(latch.estimate));
        self.latch_reserve_ns = Some(duration_ns(latch.reserve));
    }

    /// The sample the late latch's estimator recorded for this frame, in
    /// ns: u + r + g as it joined them. `None` until the frame was joined.
    pub fn latch_sample_ns(&self) -> Option<u64> {
        Some(
            self.latch_ui_ns?
                .saturating_add(self.render_cost_ns?)
                .saturating_add(self.latch_gpu_ns?),
        )
    }

    /// UI produce cost: `ProduceStart` → `Published`. The `Published`
    /// stamp is taken inside the publish call, before the mailbox
    /// hand-off, so this is shorter than the late latch's u by the rest of
    /// that call: [`Self::latch_ui_ns`] is the latch's own figure.
    pub fn ui_ns(&self) -> Option<u64> {
        self.span_ns(FrameStage::ProduceStart, FrameStage::Published)
    }

    /// Mailbox handoff, until the render thread wakes: `Published` →
    /// `Dequeued`. It is 0 on a `swapped_after_acquire` frame: the thread
    /// was already awake, acquiring, when the frame was published.
    pub fn handoff_ns(&self) -> Option<u64> {
        self.span_ns(FrameStage::Published, FrameStage::Dequeued)
    }

    /// Render thread from its wake for the slot through the present call,
    /// acquire wait included: `Dequeued` → `PresentCalled`. On a
    /// `swapped_after_acquire` frame that wake precedes the frame's publish.
    pub fn render_cpu_ns(&self) -> Option<u64> {
        self.span_ns(FrameStage::Dequeued, FrameStage::PresentCalled)
    }

    /// Input → present-call latency for the newest and the oldest consumed
    /// input.
    pub fn input_to_present_call(&self) -> Option<InputLatency> {
        self.input_latency_to(self.stamp(FrameStage::PresentCalled)?)
    }

    /// Input → presented latency. It is a lower bound unless
    /// `presented_source` is `DrawablePresentedTime`.
    pub fn input_to_presented(&self) -> Option<InputLatency> {
        if self.presented_ns == 0 {
            return None;
        }
        self.input_latency_to(self.presented_ns)
    }

    /// Input pickup: newest input's event time → window-task dequeue. For
    /// an OS-stamped input the span starts before the main thread received
    /// it, so it includes AppKit's dispatch delay.
    pub const fn input_pickup_ns(&self) -> Option<u64> {
        if self.input_count == 0 {
            None
        } else {
            Some(
                self.input_newest_dequeued_ns
                    .saturating_sub(self.input_newest_ns),
            )
        }
    }

    /// The boundary of the probe removed in 11535e84: newest input's
    /// window-task dequeue → `Queue::present` return.
    pub fn input_dequeued_to_present_call_ns(&self) -> Option<u64> {
        if self.input_count == 0 {
            return None;
        }
        Some(
            self.stamp(FrameStage::PresentCalled)?
                .saturating_sub(self.input_newest_dequeued_ns),
        )
    }

    /// V0 presentedTime fallback: record the present-call stamp as a
    /// labelled lower bound.
    pub fn set_presented_lower_bound(&mut self) {
        if let Some(present_called) = self.stamp(FrameStage::PresentCalled) {
            self.presented_ns = present_called;
            self.presented_source = PresentedSource::PresentCallLowerBound;
        }
    }

    /// Record what the frame's drawable reported: its presented time,
    /// which replaces the lower bound, or no reading, which keeps it and
    /// marks the source [`PresentedSource::DrawableMissing`].
    pub const fn apply_drawable_reading(&mut self, reading: DrawableReading) {
        match reading {
            DrawableReading::Presented(presented_ns) => {
                self.presented_ns = presented_ns;
                self.presented_source = PresentedSource::DrawablePresentedTime;
            }
            DrawableReading::Missing => {
                self.presented_source = PresentedSource::DrawableMissing;
            }
        }
    }

    const fn input_latency_to(&self, end_ns: u64) -> Option<InputLatency> {
        if self.input_count == 0 {
            return None;
        }
        Some(InputLatency {
            newest_ns: end_ns.saturating_sub(self.input_newest_ns),
            oldest_ns: end_ns.saturating_sub(self.input_oldest_ns),
        })
    }
}

/// The late latch's figures for earlier frames, which a published frame
/// carries to its commit.
///
/// The drawing thread holds the record lock there already. The carry holds
/// the previous frame's u, measured once its publish returned
/// ([`FrameTimings::latch_ui_ns`]), and the GPU term of each frame the
/// latch joined since the last publish ([`FrameTimings::latch_gpu_ns`]).
///
/// It holds [`JOIN_PENDING`](crate::JOIN_PENDING) GPU terms, which is
/// never too few: the join holds at most that many frames, a frame enters it
/// only when it is published, and every publish takes the carry, so no
/// more frames can complete between two publishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatchCarry {
    ui: Option<(u64, u64)>,
    gpu: [(u64, u64); crate::JOIN_PENDING],
    gpu_len: usize,
}

impl LatchCarry {
    /// Carry frame `frame_id`'s latch u, in ns.
    pub const fn set_ui(&mut self, frame_id: u64, ui_ns: u64) {
        self.ui = Some((frame_id, ui_ns));
    }

    /// Carry frame `frame_id`'s latch GPU term, in ns.
    pub fn push_gpu(&mut self, frame_id: u64, gpu_ns: u64) {
        debug_assert!(
            self.gpu_len < self.gpu.len(),
            "more frames joined than the join holds"
        );
        if let Some(slot) = self.gpu.get_mut(self.gpu_len) {
            *slot = (frame_id, gpu_ns);
            self.gpu_len += 1;
        }
    }

    /// The carried `(frame id, latch u in ns)`.
    pub const fn ui(&self) -> Option<(u64, u64)> {
        self.ui
    }

    /// The carried `(frame id, latch GPU term in ns)`, in join order.
    pub fn gpu(&self) -> &[(u64, u64)] {
        &self.gpu[..self.gpu_len]
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn at(offset: Duration) -> Instant {
        timing_epoch() + offset
    }

    #[test]
    fn a_frame_class_copies_the_demand_lanes_and_what_the_step_did() {
        let mut demand = FrameDemand::from(Lane::Paint);
        let paint = FrameClass::from_demand(demand);
        assert_eq!(paint, FrameClass::PAINT);
        assert!(paint.is_paint_only());
        demand.insert(Lane::Rebuild);
        let rebuild = FrameClass::from_demand(demand)
            .with_if(FrameClass::REBUILT, true)
            .with_if(FrameClass::LAID_OUT, true)
            .with_if(FrameClass::INPUT, false);
        assert!(rebuild.contains(FrameClass::PAINT.with(FrameClass::REBUILD)));
        assert!(!rebuild.contains(FrameClass::INPUT));
        assert!(!rebuild.is_paint_only());
        assert!(!FrameClass::LAID_OUT.is_paint_only());
        assert_eq!(rebuild.bits(), 1 | 1 << 2 | 1 << 3 | 1 << 4);
    }

    #[test]
    fn one_function_splits_frames_into_three_groups() {
        let full = FrameClass::PAINT.with(FrameClass::FULL_DAMAGE);
        assert_eq!(FrameClass::PAINT.group(), FrameGroup::PaintOnly);
        assert_eq!(full.group(), FrameGroup::FullDamage);
        assert!(!full.is_paint_only(), "a full redraw is not paint-only");
        assert_eq!(
            full.with(FrameClass::LAID_OUT).group(),
            FrameGroup::Reconciled
        );
        assert_eq!(FrameClass::RECONCILED.group(), FrameGroup::Reconciled);
        assert_eq!(FrameClass::REBUILT.group(), FrameGroup::Reconciled);
    }

    #[test]
    fn stamps_are_nanoseconds_since_the_process_epoch() {
        assert_eq!(stamp_ns(at(Duration::from_micros(1_500))), 1_500_000);
        assert_eq!(
            instant_from_stamp_ns(1_500_000),
            Some(at(Duration::from_micros(1_500)))
        );
    }

    #[test]
    fn zero_is_reserved_for_unreached_stages() {
        assert_eq!(stamp_ns(timing_epoch()), 1, "the epoch itself maps to 1 ns");
        assert_eq!(instant_from_stamp_ns(0), None);
        let record = FrameTimings::new(7);
        assert!(
            FrameStage::ALL
                .iter()
                .all(|stage| record.stamp(*stage).is_none())
        );
        assert_eq!(record.outcome, FrameOutcome::Pending);
        assert_eq!(record.presented_source, PresentedSource::None);
    }

    #[test]
    fn stage_indices_follow_pipeline_order() {
        for (expected, stage) in FrameStage::ALL.iter().enumerate() {
            assert_eq!(stage.index(), expected);
        }
        assert_eq!(FrameStage::ALL.len(), FRAME_STAGE_COUNT);
        assert_eq!(FrameStage::PresentCalled.name(), "present_called");
    }

    #[test]
    fn spans_and_cpu_totals_derive_from_stamps() {
        let mut record = FrameTimings::new(1);
        record.set_stamp(FrameStage::ProduceStart, at(Duration::from_micros(100)));
        record.set_stamp(FrameStage::Published, at(Duration::from_micros(190)));
        record.set_stamp(FrameStage::Dequeued, at(Duration::from_micros(200)));
        record.set_stamp(FrameStage::PresentCalled, at(Duration::from_micros(900)));
        assert_eq!(record.ui_ns(), Some(90_000));
        assert_eq!(record.handoff_ns(), Some(10_000));
        assert_eq!(record.render_cpu_ns(), Some(700_000));
        assert_eq!(
            record.span_ns(FrameStage::Acquired, FrameStage::Encoded),
            None,
            "unreached stages yield no span"
        );
    }

    #[test]
    fn input_latency_reports_newest_and_oldest_consumed_input() {
        let mut record = FrameTimings::new(1);
        record.input_count = 3;
        record.input_oldest_ns = stamp_ns(at(Duration::from_millis(1)));
        record.input_newest_ns = stamp_ns(at(Duration::from_millis(7)));
        record.input_newest_dequeued_ns = stamp_ns(at(Duration::from_micros(7_400)));
        record.set_stamp(FrameStage::PresentCalled, at(Duration::from_millis(10)));
        assert_eq!(
            record.input_to_present_call(),
            Some(InputLatency {
                newest_ns: 3_000_000,
                oldest_ns: 9_000_000,
            })
        );
        assert_eq!(record.input_pickup_ns(), Some(400_000));
        assert_eq!(
            record.input_dequeued_to_present_call_ns(),
            Some(2_600_000),
            "the 11535e84 probe boundary: window-task receipt to present return"
        );
        assert_eq!(record.input_to_presented(), None, "no presented time yet");
        record.set_presented_lower_bound();
        assert_eq!(
            record.presented_source,
            PresentedSource::PresentCallLowerBound
        );
        assert_eq!(record.input_to_presented(), record.input_to_present_call());
    }

    #[test]
    fn a_drawable_reading_replaces_the_lower_bound() {
        let mut record = FrameTimings::new(1);
        record.input_count = 1;
        record.input_oldest_ns = stamp_ns(at(Duration::from_millis(1)));
        record.input_newest_ns = record.input_oldest_ns;
        record.set_stamp(FrameStage::PresentCalled, at(Duration::from_millis(10)));
        record.set_presented_lower_bound();
        let glass = stamp_ns(at(Duration::from_millis(25)));
        record.apply_drawable_reading(DrawableReading::Presented(glass));
        assert_eq!(
            record.presented_source,
            PresentedSource::DrawablePresentedTime
        );
        assert_eq!(record.presented_ns, glass);
        assert_eq!(
            record.input_to_presented().map(|latency| latency.newest_ns),
            Some(24_000_000)
        );
    }

    #[test]
    fn a_missing_reading_keeps_the_lower_bound_and_says_so() {
        let mut record = FrameTimings::new(1);
        record.set_stamp(FrameStage::PresentCalled, at(Duration::from_millis(10)));
        record.set_presented_lower_bound();
        let lower_bound = record.presented_ns;
        record.apply_drawable_reading(DrawableReading::Missing);
        assert_eq!(record.presented_source, PresentedSource::DrawableMissing);
        assert_eq!(record.presented_ns, lower_bound, "0 is never a time");
    }

    #[test]
    fn frames_without_input_report_no_input_latency() {
        let mut record = FrameTimings::new(1);
        record.set_stamp(FrameStage::PresentCalled, at(Duration::from_millis(10)));
        assert_eq!(record.input_to_present_call(), None);
        assert_eq!(record.input_pickup_ns(), None);
        assert_eq!(record.input_dequeued_to_present_call_ns(), None);
    }

    #[test]
    fn link_stamps_record_the_frame_slot_boundaries() {
        let mut record = FrameTimings::new(3);
        assert_eq!(
            (record.link_timestamp, record.link_target),
            (0, 0),
            "no link stamps until the frame step sets them"
        );
        record.set_link(
            at(Duration::from_millis(8)),
            at(Duration::from_micros(16_333)),
            Duration::from_micros(8_333),
        );
        assert_eq!(record.link_timestamp, 8_000_000);
        assert_eq!(record.link_target, 16_333_000);
        assert_eq!(record.native_period_ns, 8_333_000);
    }

    #[test]
    fn gpu_frame_timing_is_valid_only_with_clean_passes() {
        let mut gpu = GpuFrameTiming {
            frame_id: 1,
            pass_count: 2,
            ..GpuFrameTiming::default()
        };
        assert!(gpu.is_valid());
        gpu.degenerate_pass_count = 1;
        assert!(!gpu.is_valid());
    }

    #[test]
    fn take_latest_sits_between_the_acquire_and_the_damage_diff() {
        let render: Vec<&str> = FrameStage::ALL[FrameStage::Dequeued.index()..]
            .iter()
            .map(|stage| stage.name())
            .collect();
        assert_eq!(
            render,
            [
                "dequeued",
                "acquired",
                "take_latest",
                "damage_diffed",
                "encoded",
                "submitted",
                "present_called"
            ],
            "V1-D12: the render thread acquires before it takes the newest publication"
        );
        assert_eq!(FRAME_STAGE_COUNT, 13);
    }

    /// The record names its slot's latch, and the sample the estimator
    /// took for it is the sum of its three joined terms, only once all
    /// three are in.
    #[test]
    fn a_record_keeps_its_latch_and_the_sample_the_estimator_took() {
        let mut record = FrameTimings::default();
        assert_eq!(record.latch_sample_ns(), None);
        let latch_at = at(Duration::from_millis(40));
        record.set_latch(crate::LatchPoint {
            at: latch_at,
            estimate: Duration::from_micros(4_700),
            reserve: Duration::from_micros(1_800),
        });
        assert_eq!(
            (
                record.latch_point_ns,
                record.latch_estimate_ns,
                record.latch_reserve_ns
            ),
            (Some(stamp_ns(latch_at)), Some(4_700_000), Some(1_800_000))
        );
        record.latch_ui_ns = Some(300_000);
        record.render_cost_ns = Some(1_200_000);
        assert_eq!(record.latch_sample_ns(), None, "the GPU term is not in yet");
        record.gpu_cost_ns = Some(1_000_000);
        assert_eq!(
            record.latch_sample_ns(),
            None,
            "the recorded GPU cost overlaps r: it is not the latch's term"
        );
        record.latch_gpu_ns = Some(600_000);
        assert_eq!(record.latch_sample_ns(), Some(2_100_000));
    }

    /// The carry holds one u and up to [`crate::JOIN_PENDING`] GPU terms, in
    /// join order.
    #[test]
    fn a_latch_carry_holds_a_u_and_the_joined_gpu_terms() {
        let mut carry = LatchCarry::default();
        assert_eq!((carry.ui(), carry.gpu()), (None, &[][..]));
        carry.set_ui(9, 400_000);
        for frame_id in 1..=crate::JOIN_PENDING as u64 {
            carry.push_gpu(frame_id, frame_id * 1_000);
        }
        assert_eq!(carry.ui(), Some((9, 400_000)));
        assert_eq!(carry.gpu().len(), crate::JOIN_PENDING);
        assert_eq!(carry.gpu()[0], (1, 1_000));
        let taken = std::mem::take(&mut carry);
        assert_eq!(taken.gpu().len(), crate::JOIN_PENDING);
        assert_eq!(
            carry,
            LatchCarry::default(),
            "a publish takes the carry whole"
        );
    }

    #[test]
    fn a_new_record_is_pending_and_not_swapped() {
        let record = FrameTimings::new(3);
        assert!(!record.swapped_after_acquire);
        assert_eq!(record.outcome, FrameOutcome::Pending);
        assert_ne!(
            FrameOutcome::SkippedEmptyDamage,
            FrameOutcome::SkippedOccluded
        );
    }
}
