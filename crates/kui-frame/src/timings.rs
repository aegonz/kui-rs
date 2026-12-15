//! Per-frame stage stamps.
//!
//! kui-host's `metrics` owns the ring and the per-window hub; this module
//! owns the record types, so the window loop, the perf harnesses and the
//! first-light demo share one definition.
//!
//! Every stamp is nanoseconds since the process-wide [`timing_epoch`], so
//! records from different windows and threads share one clock domain. A
//! stamp of `0` means "stage not reached"; real stamps are at least 1 ns.

use std::num::NonZeroU32;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::demand::{FrameDemand, Lane};
use crate::info::FrameKind;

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
pub const FRAME_STAGE_COUNT: usize = 6;

/// Stages stamped per frame, in the order the window loop reaches them.
///
/// One thread builds, encodes and presents a frame (kui-host's
/// `WindowLoop`), so there is no hand-off between them: the loop stamps
/// the build's two ends from its own clock, then the acquire, then the
/// three instants the surface returns from its present.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[repr(u8)]
pub enum FrameStage {
    /// The loop's clock sample for the frame, at the top of its iteration.
    /// The frame's link slot is in `slot_index`, `link_timestamp` and
    /// `link_target`.
    ProduceStart = 0,
    /// The core's build returned: the frame is built, laid out and
    /// recorded.
    Published = 1,
    /// The surface returned a drawable. `Published` → `Acquired` is the
    /// acquire's wait: Fifo blocks there until the swapchain frees one.
    Acquired = 2,
    /// `CommandEncoder::finish` returned for the frame's commands. wgpu-core
    /// does the real encode inside `finish`, so `Encoded`→`Submitted` is
    /// `Queue::submit` alone.
    Encoded = 3,
    /// `Queue::submit` returned.
    Submitted = 4,
    /// `Queue::present` returned.
    PresentCalled = 5,
}

impl FrameStage {
    /// Every stage, in the loop's order.
    pub const ALL: [Self; FRAME_STAGE_COUNT] = [
        Self::ProduceStart,
        Self::Published,
        Self::Acquired,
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
            Self::Published => "published",
            Self::Acquired => "acquired",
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
    /// refreshes after the present call, when the window loop drains the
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
    /// It asked the renderer to redraw the whole frame (a resize, an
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

/// Why a frame redrew its retained target whole rather than in damaged rects
/// ([`RenderOutcome::Full`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[repr(u8)]
pub enum FullRenderReason {
    /// No narrower cause was reported (for example a renderer that has not
    /// split its full-redraw causes yet).
    #[default]
    Unspecified = 0,
    /// First frame on the target, or the target, size, scale, clear colour or
    /// dash table changed.
    TargetChanged = 1,
    /// A FULL delta, resync rebuild after content loss, or palette/glyph/
    /// texture update that invalidates the whole target.
    FullDelta = 2,
    /// A whole-table row update invalidated incremental damage.
    RowsWhole = 3,
    /// Damaged rects exceeded the half-target area bound.
    DamageLarge = 4,
    /// A damage buffer or reservation overflowed.
    DamageOverflow = 5,
    /// A damaged box had non-finite bounds.
    DamageUnbounded = 6,
    /// Caller explicitly requested a full redraw or disabled layered damage.
    Forced = 7,
}

/// What a frame's build drew into the retained target, recorded on
/// [`FrameTimings::render_outcome`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum RenderOutcome {
    /// The retained target was redrawn whole, with why.
    Full(FullRenderReason),
    /// Only this many disjoint damaged rects were filled and redrawn.
    Damaged(u32),
    /// Nothing changed in the retained target; presenting this frame only
    /// composites the existing target (for example for an owed repaint).
    Identical,
}

/// The pacer's reading of a frame, as its record carries it
/// ([`FrameTimings::pace`], F-451): what a readout judges the frame's
/// lateness against.
///
/// A paced frame reaches the glass floor·T after its target, and the
/// pacer counts it late only past its floor (`crate::pacing`, rule 4). A
/// readout that took a floor from the records' own depths could not see
/// every frame of a run land a refresh deeper than the pacer's floor; this
/// carries the pacer's own. Three bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize)]
pub enum PaceSample {
    /// Not paced: the scheduler's slots (a display with no period, or a
    /// loop built without the pacer). A readout judges it against floor 0.
    #[default]
    Unpaced,
    /// Paced, with no reading of the pacer's: not yet presented, planned
    /// before the pacer's grid had an anchor (a window's first frames, and
    /// those after a display or rate change, `Pacer::on_reading`), a
    /// reading the pacer gave up on, or one that came after the record left
    /// the ring's amend scan. A readout does not judge it.
    Unread,
    /// The pacer's reading ([`crate::PaceReading`]), each count clamped to
    /// `i8`.
    Read {
        /// Whole refreshes after its target the frame reached the glass
        /// ([`crate::PaceReading::late`]). For a frame the pacer moved after
        /// its build (rule 7), after the moved target: a readout that
        /// judges from the target the build planned counts the move itself.
        late: i8,
        /// The pacer's floor after this reading
        /// ([`crate::PaceReading::floor`]): the lowest glass − target, in
        /// whole refreshes, over the last second. On the reading that
        /// raises it, the pacer counted the frame late against the floor
        /// before; a readout judging against this one reads that frame on
        /// time, as `f165_read` does (`pace_late > pace_floor`).
        floor: i8,
    },
}

impl PaceSample {
    /// The pacer's `reading`, each count clamped to `i8`.
    pub fn read(reading: &crate::PaceReading) -> Self {
        let clamp =
            |count: i64| i8::try_from(count).unwrap_or(if count < 0 { i8::MIN } else { i8::MAX });
        Self::Read {
            late: clamp(reading.late),
            floor: clamp(reading.floor),
        }
    }

    /// The floor a readout judges the frame against: the pacer's after its
    /// reading, 0 for an unpaced frame, `None` for an unread one (not
    /// judged).
    pub const fn judge_floor(self) -> Option<i8> {
        match self {
            Self::Unpaced => Some(0),
            Self::Unread => None,
            Self::Read { floor, .. } => Some(floor),
        }
    }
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
    /// A paced frame's glass estimate as a stamp (`0` = none): when the
    /// pacer expects it on the glass ([`crate::PaceStart::glass_ns`]). Its
    /// animations sampled there, unless a rule-7 move moved it with
    /// `link_target` after the build: the frame sampled at the unmoved
    /// estimate (the build's own stamp is `kui_app::FrameProbe::before`'s
    /// sample) and shows that sample the move's refreshes early. 0 off the
    /// pacer, where a frame samples at `link_target`.
    pub glass_ns: u64,
    /// The display's native refresh period T, in ns (`0` = none): the unit
    /// a presented time is compared with the target in. The link's slot,
    /// `link_target - link_timestamp`, can be longer (a link the OS runs
    /// below the display's rate).
    pub native_period_ns: u64,
    /// Stage stamps indexed by [`FrameStage::index`]; 0 means not reached.
    pub stamps_ns: [u64; FRAME_STAGE_COUNT],
    /// Redraw-requesting input events consumed since the previous frame.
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
    /// The window loop's dequeue of the newest consumed input (0 if none):
    /// the loop-top clock read of the iteration that took it off the
    /// channel.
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
    /// When the frame step began, after the iteration's event batch was
    /// dispatched (0 if not stamped): `ProduceStart` is the iteration's
    /// loop-top read, before the batch.
    pub step_start_ns: u64,
    /// The start a paced frame's loop waited for, as a stamp (`metrics`;
    /// `0` = none): the pacer's start the loop last planned to wait for
    /// before the frame, set only when the frame started at or after it
    /// (F-961).
    /// [`Self::start_late_ns`] reads how late the frame started.
    #[cfg(feature = "metrics")]
    pub start_waited_ns: u64,
    /// Presented time (0 if unknown); see `presented_source`.
    pub presented_ns: u64,
    /// Provenance of `presented_ns`.
    pub presented_source: PresentedSource,
    /// The pacer's reading of the frame: [`PaceSample::Unread`] when a
    /// paced frame's record is made, amended with its presented time when
    /// the pacer reads it; [`PaceSample::Unpaced`] off the pacer.
    pub pace: PaceSample,
    /// Terminal outcome.
    pub outcome: FrameOutcome,
    /// What the UI core's build drew into its retained target (`Full` and its
    /// reason, `Damaged` rect count, or `Identical`), or `None` when the core
    /// did not classify a render outcome.
    pub render_outcome: Option<RenderOutcome>,
    /// Work items this frame's rebuild and layout deferred to a later frame
    /// (FW1'). Accessibility, built after publish, is not counted here; the
    /// window's running total is `FrameStep::deferrals_total` in kui.
    pub deferred_items: u32,
    /// What the frame was for and what its step did. Nothing in v2 writes
    /// it yet: it reads empty (F-683).
    pub class: FrameClass,
    /// Why the scheduler asked for the frame (`FrameInfo::kind`), as
    /// kui-host writes it for each frame it builds. `None` for a record no
    /// step wrote.
    pub kind: Option<FrameKind>,
    /// The frame's render cost r, in ns, as the window's late latch takes
    /// it: the render thread's check plus the end of its selection to the
    /// present call's return, acquire wait left out. `None` for a frame
    /// that was not presented or still carried a surface rider.
    pub render_cost_ns: Option<u64>,
    /// The frame's GPU cost g, in ns: its submit's return to its GPU end
    /// (kui-host's `gpu_completion`: by default its own command buffers'
    /// latest end, else a sentinel's). It arrives with a later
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
    /// The frame's GPU late start, in ns: its submit's return to the
    /// earliest GPU start of its own command buffers (F-841 D6), at least 1
    /// (a GPU that started inside the submit reads 1) and saturating at
    /// `u32::MAX` (4.3 s), so the field fits in the record's padding.
    /// Amended with [`Self::gpu_cost_ns`]; read only with kui-host's
    /// `metrics` feature from a frame's own buffers, `None` otherwise.
    pub gpu_late_start_ns: Option<NonZeroU32>,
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
    /// takes it: the window loop gives it the frame's start to the build's
    /// return, the span [`Self::ui_ns`] reads from the stamps. `None` for a
    /// frame that was not built.
    pub latch_ui_ns: Option<u64>,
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

    /// How late the frame started after the start its loop waited for, in
    /// ns (`metrics`, F-961): its `ProduceStart` stamp less
    /// [`Self::start_waited_ns`]. `None` for a frame that recorded no
    /// start (the first, an unpaced one, one whose wait went, or one that
    /// started before it) or has no `ProduceStart` stamp.
    #[cfg(feature = "metrics")]
    pub fn start_late_ns(&self) -> Option<u64> {
        if self.start_waited_ns == 0 {
            return None;
        }
        Some(
            self.stamp(FrameStage::ProduceStart)?
                .saturating_sub(self.start_waited_ns),
        )
    }

    /// UI produce cost: `ProduceStart` → `Published`, the span the window
    /// loop gives the late latch as u ([`Self::latch_ui_ns`] is the figure
    /// the latch joined).
    pub fn ui_ns(&self) -> Option<u64> {
        self.span_ns(FrameStage::ProduceStart, FrameStage::Published)
    }

    /// From the build's end through the present call: `Published` →
    /// `PresentCalled`. It includes the acquire's wait and, for a paced
    /// frame, the hold to the pacer's call instant, so it is not CPU time
    /// alone.
    pub fn render_cpu_ns(&self) -> Option<u64> {
        self.span_ns(FrameStage::Published, FrameStage::PresentCalled)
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
        record.set_stamp(FrameStage::PresentCalled, at(Duration::from_micros(900)));
        assert_eq!(record.ui_ns(), Some(90_000));
        assert_eq!(record.render_cpu_ns(), Some(710_000));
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

    /// F-961: a frame that waited for its start reads how late it started;
    /// one that waited for none reads nothing, as does a record with no
    /// `ProduceStart` stamp.
    #[cfg(feature = "metrics")]
    #[test]
    fn start_lateness_reads_from_the_start_the_loop_waited_for() {
        let mut record = FrameTimings::new(2);
        record.set_stamp(FrameStage::ProduceStart, at(Duration::from_micros(16_340)));
        assert_eq!(record.start_late_ns(), None, "it waited for no start");
        record.start_waited_ns = 16_333_000;
        assert_eq!(record.start_late_ns(), Some(7_000));
        let mut unstamped = FrameTimings::new(3);
        unstamped.start_waited_ns = 16_333_000;
        assert_eq!(unstamped.start_late_ns(), None, "no ProduceStart stamp");
    }

    /// The stages are the six the window loop stamps, in its order.
    #[test]
    fn the_stages_are_the_window_loops_in_its_order() {
        let names: Vec<&str> = FrameStage::ALL.iter().map(|stage| stage.name()).collect();
        assert_eq!(
            names,
            [
                "produce_start",
                "published",
                "acquired",
                "encoded",
                "submitted",
                "present_called"
            ]
        );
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

    #[test]
    fn a_new_record_is_pending() {
        let record = FrameTimings::new(3);
        assert_eq!(record.outcome, FrameOutcome::Pending);
        assert_eq!(record.render_outcome, None);
    }

    #[test]
    fn render_outcome_records_full_reason_damaged_rects_and_identical() {
        let mut record = FrameTimings::new(9);
        assert_eq!(record.render_outcome, None);
        for outcome in [
            RenderOutcome::Full(FullRenderReason::Unspecified),
            RenderOutcome::Full(FullRenderReason::TargetChanged),
            RenderOutcome::Full(FullRenderReason::FullDelta),
            RenderOutcome::Full(FullRenderReason::RowsWhole),
            RenderOutcome::Full(FullRenderReason::DamageLarge),
            RenderOutcome::Full(FullRenderReason::DamageOverflow),
            RenderOutcome::Full(FullRenderReason::DamageUnbounded),
            RenderOutcome::Full(FullRenderReason::Forced),
            RenderOutcome::Damaged(4),
            RenderOutcome::Identical,
        ] {
            record.render_outcome = Some(outcome);
            assert_eq!(record.render_outcome, Some(outcome));
        }
        assert!(
            size_of::<Option<RenderOutcome>>() <= 8,
            "Option<RenderOutcome> should stay compact on FrameTimings"
        );
    }

    /// The record is made and copied on every frame, metrics or not: its
    /// size is pinned, so a field that grows it is seen. F-451's 3-byte
    /// `pace` took it from 288 to 296 bytes (padding to its 8-byte
    /// alignment), F-449's `glass_ns` to 304; F-841's `gpu_late_start_ns`
    /// (an `Option<NonZeroU32>`, 4 bytes) fits in its padding. F-961's
    /// `start_waited_ns` takes it to 312 with `metrics` only.
    #[test]
    fn a_frame_record_keeps_its_pinned_size() {
        #[cfg(not(feature = "metrics"))]
        assert_eq!(size_of::<FrameTimings>(), 304);
        #[cfg(feature = "metrics")]
        assert_eq!(size_of::<FrameTimings>(), 312);
    }

    /// F-451: a record carries the pacer's reading, each count clamped to
    /// `i8`; a readout judges an unpaced frame against floor 0 and does not
    /// judge an unread one.
    #[test]
    fn a_pace_sample_carries_the_pacers_reading_and_what_it_is_judged_against() {
        let record = FrameTimings::new(3);
        assert_eq!(record.pace, PaceSample::Unpaced, "off the pacer by default");
        let reading = |late, floor| crate::PaceReading {
            late,
            floor,
            landing: crate::Landing::Clean,
            ..crate::PaceReading::default()
        };
        assert_eq!(
            PaceSample::read(&reading(3, 2)),
            PaceSample::Read { late: 3, floor: 2 }
        );
        assert_eq!(
            PaceSample::read(&reading(-1, 0)),
            PaceSample::Read { late: -1, floor: 0 }
        );
        assert_eq!(
            PaceSample::read(&reading(1_000, -1_000)),
            PaceSample::Read {
                late: i8::MAX,
                floor: i8::MIN
            },
            "clamped"
        );
        assert_eq!(PaceSample::Unpaced.judge_floor(), Some(0));
        assert_eq!(PaceSample::Unread.judge_floor(), None);
        assert_eq!(
            PaceSample::Read { late: 4, floor: 2 }.judge_floor(),
            Some(2)
        );
        assert!(size_of::<PaceSample>() <= 3, "three bytes on FrameTimings");
    }
}
