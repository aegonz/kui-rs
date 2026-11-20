//! `WakeSlot`: the one wake transport into a window's frame loop (KUI v2 V1).
//!
//! Everything that needs the window task to run sets a [`WakeReason`] bit and
//! unparks the window's UI thread:
//! - the scheduler binding, on a lane request's clear-to-pending edge (a
//!   lane bit), on registration changes (except additions covered by the
//!   current frame), or on a dirty-registry edge
//!   (`STATE`), and on a cancelled callback's coalesced maintenance edge
//!   (`RECLAIM`, which carries no render demand);
//! - the link thread, on every link tick ([`LinkSink::tick`]) and armed
//!   deadline ([`LinkSink::deadline`], which keeps the deadline's instant);
//! - the render thread, on a transient present skip (`RETRY`);
//! - the window's event channel, on every admitted event and when its last
//!   sender drops (`EVENT`), the devtools channel on every request
//!   (`DEVTOOLS`), and the host when the window closes or the app exits
//!   (`SHUTDOWN`, which stays set).
//!   The loop takes `EVENT` and `DEVTOOLS` at the top of an iteration,
//!   before it drains what they announce ([`WakeSlot::take_channels`]), and
//!   the other bits after it handled events ([`WakeSlot::take`]).
//!
//! Bits coalesce, so a burst of requests costs one wake, and only a signal
//! that sets a new bit unparks. The window's UI thread is the slot's one
//! waiter, registered by its first [`WakeSlot::wait`]. `wait` returns at
//! once while any bit is pending; otherwise it parks. A signal pairs its
//! `fetch_or` with the waiter's registration through the word itself. The
//! first wait publishes the thread, then sets bit 31 (kui-frame reserves it
//! for this) with a `fetch_or` of its own, and a signal unparks only when
//! the word it replaced has bit 31. The word's modification order puts one
//! of the two first: either the signal reads the registration and unparks
//! the thread, or the registration reads the signal's bit and the thread
//! does not park. A signal between the check and the park therefore
//! unparks the thread, whose park then returns at once. A signal raised
//! while the thread runs leaves a park token behind; `wait` re-checks the
//! bits after every unpark, so it absorbs that token and returns only when
//! a reason is pending: no empty iterations. A signal never takes a lock
//! and never blocks, whatever the waiter is doing (PF-14). The loop drains
//! the bits at the top of each iteration. The word, its waiter and that
//! protocol are kui-frame's [`WakeBits`]; this slot names the bits and
//! decides which ones a take leaves set. kui-frame's loom models check the
//! protocol under every interleaving
//! (`crates/kui-frame/tests/loom_handoffs.rs`).
//!
//! The slot also carries values the render thread stores without a wake,
//! because no decision waits on them: its newest presented feedback
//! ([`WakeSlot::presented`]), which carries the frame's render cost, and
//! its measured GPU cost ([`WakeSlot::note_gpu_cost`],
//! [`WakeSlot::note_gpu_frame_cost`]). The window task reads them at the
//! top of every iteration, whatever woke it. A presented frame therefore costs the
//! window task no wake, and an idle window takes none after its last frame
//! (present-path decision 11). They are atomics, not locks: the render
//! thread never waits for the window task to store them, and the window
//! task never waits for the render thread to read them.
//!
//! The link tick and the fired deadline are sequence-locked too (DLH-d),
//! in kui-frame's [`SeqWords`]: the link thread stores them without a lock,
//! so a window whose thread is descheduled while it takes one never parks
//! the thread that delivers every window's ticks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_frame::{FrameDemand, Lane, LinkSink, LinkTick, Presented, RenderCost, SeqWords, WakeBits};

use crate::graphics::GpuCostSample;

/// Why a window's frame loop was woken. A set of bits.
///
/// The bits are bits 0 to 30 of kui-frame's [`WakeBits`] word. Bit 31 is
/// reserved: the word keeps its waiter's registration there, so no reason
/// may take it, and a signal that names it fails a debug assertion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeReason(u32);

impl WakeReason {
    /// No reason.
    pub const NONE: Self = Self(0);
    /// A link tick is waiting in [`WakeSlot::take_link`].
    pub const LINK: Self = Self(1 << 0);
    /// A deadline armed on the link thread came due. The last one to come
    /// due is waiting in the slot for the window task, which clears the
    /// deadline it armed only when that instant matches it.
    pub const DEADLINE: Self = Self(1 << 1);
    // Bit 2 is unassigned. It was the presented-feedback reason until
    // that feedback stopped waking the window ([`WakeSlot::presented`]).
    /// The render thread skipped a present transiently and asks for a
    /// re-produce; the retry frame must not be skipped as clean.
    pub const RETRY: Self = Self(1 << 3);
    /// A Paint-lane frame request.
    pub const PAINT: Self = Self(1 << 4);
    /// A Layout-lane frame request.
    pub const LAYOUT: Self = Self(1 << 5);
    /// A Rebuild-lane frame request.
    pub const REBUILD: Self = Self(1 << 6);
    /// A wake with no lane (`SchedulerBinding::wake`): a registration was
    /// added, resumed or re-timed, or the dirty registry went dirty. The
    /// loop reads the registrations' next wake (`next_registration_wake`)
    /// and the pending lane requests on every iteration anyway; only on
    /// `STATE` does it read the pending marks.
    pub const STATE: Self = Self(1 << 7);

    /// Cancelled frame callbacks need host-owned reclamation, without demand.
    pub const RECLAIM: Self = Self(1 << 8);

    /// The window's event channel admitted an event, or its last sender
    /// dropped (the window closed). The loop takes it with
    /// [`WakeSlot::take_channels`] before it drains the channel. The host
    /// also signals it after it publishes new OS activity flags, which the
    /// loop reads at the top of every iteration (DLH-i).
    pub const EVENT: Self = Self(1 << 9);
    /// A devtools request is queued for the window (`devtools`). Taken with
    /// [`WakeSlot::take_channels`].
    pub const DEVTOOLS: Self = Self(1 << 10);
    /// The host asks the loop to end, at the top of its next iteration: the
    /// window closed (`UiThreads::release`) or the app is exiting. Once
    /// signalled it stays set.
    pub const SHUTDOWN: Self = Self(1 << 11);
    /// The render thread submitted a frame whose renderer deferred render
    /// work that fits a later frame, and left the work's region in the
    /// window's damage. The window task requests a Paint frame for
    /// it. A frame bit: [`WakeSlot::take`] returns it. Work that can never
    /// fit is not signalled; [`WakeSlot::deferrals_suppressed`] counts it.
    pub const DEFERRED: Self = Self(1 << 12);

    /// The reason bit of `lane`.
    pub const fn from_lane(lane: Lane) -> Self {
        match lane {
            Lane::Paint => Self::PAINT,
            Lane::Layout => Self::LAYOUT,
            Lane::Rebuild => Self::REBUILD,
        }
    }

    /// Both sets of reasons.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether every bit of `other` (a non-empty set) is set.
    pub const fn contains(self, other: Self) -> bool {
        other.0 != 0 && self.0 & other.0 == other.0
    }

    /// Whether no bit is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The lanes requested, as frame demand.
    pub fn lanes(self) -> FrameDemand {
        let mut demand = FrameDemand::EMPTY;
        for (bit, lane) in [
            (Self::PAINT, Lane::Paint),
            (Self::LAYOUT, Lane::Layout),
            (Self::REBUILD, Lane::Rebuild),
        ] {
            if self.contains(bit) {
                demand.insert(lane);
            }
        }
        demand
    }
}

/// [`WakeSlot::display_depth`]'s "no depth".
const NO_DEPTH: i64 = i64::MIN;

/// The display's system id in a [`WakeSlot::display_generation`] word.
pub fn display_of(generation: u64) -> u32 {
    u32::try_from(generation >> 32).unwrap_or(0)
}

/// The bits [`WakeSlot::take`] leaves for [`WakeSlot::take_channels`].
const CHANNEL_BITS: u32 = WakeReason::EVENT.0 | WakeReason::DEVTOOLS.0 | WakeReason::SHUTDOWN.0;

/// The newest presented feedback, handed from the render thread to the
/// window task without a lock (PF-14).
///
/// The render thread stores at user-interactive QoS. The window task takes
/// on the window's UI thread, at the top of every loop iteration. A lock
/// between them would park the render thread, on the frame path, whenever
/// the system preempted the UI thread inside its take: a `parking_lot`
/// lock names no owner the system could lend the render thread's priority
/// to. So this is a sequence lock over atomics, for one writer and one
/// reader, and neither side ever waits.
///
/// `seq` only grows. It is odd while a store is in progress and even
/// otherwise, and an even `seq` names the store that finished last. A take
/// reads `seq`, the fields, and `seq` again, and keeps what it read only
/// when `seq` was even and has not moved. Otherwise it returns nothing, and
/// a later take delivers the present: nothing waits on this feedback, so a
/// take never retries.
///
/// Orderings. The fields are stored with `Release` and loaded with
/// `Acquire`, so a take that reads a field of a later store has also
/// observed that store's odd `seq`, and its second read of `seq` differs
/// from its first. The closing `seq` is stored with `Release` and first
/// read with `Acquire`, so a take that reads an even `seq` reads the fields
/// of that store or of a later one.
#[derive(Debug)]
struct PresentedCell {
    /// Origin of `at_ns`. Any instant serves: the offset is signed.
    origin: Instant,
    seq: AtomicU64,
    frame_id: AtomicU64,
    /// [`Presented::at`] in nanoseconds from `origin`.
    at_ns: AtomicI64,
    exact: AtomicBool,
    /// [`RenderCost::render`] of [`Presented::render_cost`] in ns, or
    /// [`NO_RENDER_COST`] when the feedback carries none.
    render_ns: AtomicU64,
    /// [`RenderCost::present_call`] in ns.
    present_call_ns: AtomicU64,
    /// `seq` of the store the reader took last. Only the reader touches it.
    taken: AtomicU64,
}

impl PresentedCell {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            seq: AtomicU64::new(0),
            frame_id: AtomicU64::new(0),
            at_ns: AtomicI64::new(0),
            exact: AtomicBool::new(false),
            render_ns: AtomicU64::new(NO_RENDER_COST),
            present_call_ns: AtomicU64::new(0),
            taken: AtomicU64::new(0),
        }
    }

    /// Store `presented` over the last present. One thread stores (the
    /// window's render thread). Never waits.
    fn store(&self, presented: Presented) {
        self.store_with(presented, || {});
    }

    /// [`Self::store`], with `mid_store` run half-way through it: where a
    /// take can find a store in progress. Tests take there.
    #[inline]
    fn store_with(&self, presented: Presented, mid_store: impl FnOnce()) {
        let at_ns = offset_ns(self.origin, presented.at);
        let (render_ns, present_call_ns) =
            presented.render_cost.map_or((NO_RENDER_COST, 0), |cost| {
                (
                    duration_ns(cost.render).min(NO_RENDER_COST - 1),
                    duration_ns(cost.present_call),
                )
            });
        // One writer: `seq` cannot move between this load and the stores.
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        self.frame_id.store(presented.frame_id, Ordering::Release);
        mid_store();
        self.at_ns.store(at_ns, Ordering::Release);
        self.exact.store(presented.exact, Ordering::Release);
        self.render_ns.store(render_ns, Ordering::Release);
        self.present_call_ns
            .store(present_call_ns, Ordering::Release);
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    /// The present stored since the last take, if a whole one can be read
    /// now. One thread takes (the window task). Never waits.
    fn take(&self) -> Option<Presented> {
        self.take_with(|| {})
    }

    /// [`Self::take`], with `mid_take` run between its reads of the fields:
    /// where a store can race it. Tests store there.
    #[inline]
    fn take_with(&self, mid_take: impl FnOnce()) -> Option<Presented> {
        let seq = self.seq.load(Ordering::Acquire);
        if seq & 1 == 1 || seq == self.taken.load(Ordering::Relaxed) {
            // A store is in progress, or nothing was stored since the last
            // take.
            return None;
        }
        let frame_id = self.frame_id.load(Ordering::Acquire);
        mid_take();
        let at_ns = self.at_ns.load(Ordering::Acquire);
        let exact = self.exact.load(Ordering::Acquire);
        let render_ns = self.render_ns.load(Ordering::Acquire);
        let present_call_ns = self.present_call_ns.load(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != seq {
            // A store began since the first read: the fields read may
            // belong to two presents.
            return None;
        }
        self.taken.store(seq, Ordering::Relaxed);
        Some(Presented {
            frame_id,
            at: instant_at(self.origin, at_ns),
            exact,
            render_cost: (render_ns != NO_RENDER_COST).then(|| RenderCost {
                render: Duration::from_nanos(render_ns),
                present_call: Duration::from_nanos(present_call_ns),
            }),
        })
    }
}

/// [`PresentedCell::render_ns`]'s "no render cost".
const NO_RENDER_COST: u64 = u64::MAX;

/// `duration` in whole nanoseconds, saturating.
fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// `at` in nanoseconds from `origin`, negative when it precedes it.
fn offset_ns(origin: Instant, at: Instant) -> i64 {
    at.checked_duration_since(origin).map_or_else(
        || i64::try_from(origin.duration_since(at).as_nanos()).map_or(i64::MIN, |nanos| -nanos),
        |after| i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
    )
}

/// Inverse of [`offset_ns`].
fn instant_at(origin: Instant, offset_ns: i64) -> Instant {
    let offset = Duration::from_nanos(offset_ns.unsigned_abs());
    if offset_ns < 0 {
        origin.checked_sub(offset)
    } else {
        origin.checked_add(offset)
    }
    .unwrap_or(origin)
}

/// A link tick as [`SeqWords`]: V(k) and V(k+1) as signed nanoseconds from
/// `origin`, then the cadence and the native period in nanoseconds. The
/// pattern names every field, so a field added to `LinkTick` fails to
/// compile here until the cell carries it.
fn tick_words(origin: Instant, tick: LinkTick) -> [u64; 4] {
    let LinkTick {
        timestamp,
        target,
        period,
        native_period,
    } = tick;
    [
        offset_ns(origin, timestamp).cast_unsigned(),
        offset_ns(origin, target).cast_unsigned(),
        nanos(period),
        nanos(native_period),
    ]
}

/// Inverse of [`tick_words`].
fn tick_from_words(origin: Instant, words: [u64; 4]) -> LinkTick {
    let [timestamp, target, period, native_period] = words;
    LinkTick {
        timestamp: instant_at(origin, timestamp.cast_signed()),
        target: instant_at(origin, target.cast_signed()),
        period: Duration::from_nanos(period),
        native_period: Duration::from_nanos(native_period),
    }
}

/// `duration` in nanoseconds, saturating.
fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// [`WakeSlot`]'s encoding of [`GpuCostSample::Unmeasured`].
const GPU_COST_UNMEASURED: u64 = 0;
/// [`WakeSlot`]'s encoding of [`GpuCostSample::Stale`].
const GPU_COST_STALE: u64 = u64::MAX;

/// A closure that [`WakeSlot::take`] runs once, with the slot, just before
/// it drains the bits: where another thread's store and signal can land
/// after the window task's earlier steps of an iteration. Tests arm it.
#[cfg(test)]
type BeforeTake = Box<dyn FnOnce(&WakeSlot) + Send>;

/// The [`BeforeTake`] armed for the next [`WakeSlot::take`], if any.
#[cfg(test)]
#[derive(Default)]
struct TakeHook(parking_lot::Mutex<Option<BeforeTake>>);

#[cfg(test)]
impl TakeHook {
    fn take(&self) -> Option<BeforeTake> {
        self.0.lock().take()
    }
}

#[cfg(test)]
impl std::fmt::Debug for TakeHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TakeHook")
    }
}

/// A window's wake slot: reason bits, the newest link tick, the last
/// deadline to come due, the newest presented feedback and the render
/// thread's last render cost and GPU cost sample.
#[derive(Debug)]
pub struct WakeSlot {
    /// The reason bits and the window's UI thread, registered by its first
    /// wait as their one waiter.
    reasons: WakeBits,
    /// Origin of the tick and deadline offsets. Any instant serves.
    origin: Instant,
    /// The newest link tick ([`tick_words`]) and, beside it, the count of
    /// ticks delivered so far; the link thread stores them without a lock
    /// (DLH-d).
    link: SeqWords<5>,
    /// Ticks delivered so far: a taker tells the ticks a newer one
    /// overwrote from refreshes the link never delivered.
    ticks_delivered: AtomicU64,
    /// A tick is stored and counted but wakes nothing (F-117): the window
    /// loop sets it while its pacer times the frames, and while its link
    /// is stopped ([`Self::set_link_quiet`]).
    link_quiet: AtomicBool,
    /// The last deadline to come due, as one offset from `origin`.
    deadline: SeqWords<1>,
    presented: PresentedCell,
    /// The newest exact presented time, from a drawable's reading.
    presented_exact: PresentedCell,
    /// The window's display depth in refreshes ([`NO_DEPTH`]: none yet).
    display_depth: AtomicI64,
    /// The window's display: its system id in the high half, and in the
    /// low half a count bumped each time the window moves to another one.
    display_generation: AtomicU64,
    /// The learned latch reserve m in ns, 0 before the render thread
    /// learns one.
    latch_reserve_ns: AtomicU64,
    /// The learned reserve's floor in ns (`metrics`: frame-start lateness
    /// is measured only there), 0 before the window task measures one.
    #[cfg(feature = "metrics")]
    reserve_floor_ns: AtomicU64,
    /// The render thread's last [`GpuCostSample`], encoded: 0 is
    /// `Unmeasured`, `u64::MAX` is `Stale`, anything else a fresh cost in
    /// ns.
    gpu_cost_ns: AtomicU64,
    /// The newest frame-tagged GPU cost: the frame's id and its cost in
    /// ns, stored together by the render thread.
    gpu_frame_cost: SeqWords<2>,
    /// Submitted frames whose renderer deferred work that can never fit the
    /// render-stage budget. Counted, never re-armed.
    deferrals_suppressed: AtomicU64,
    /// Signals that set a new bit (each unparks the waiter), for tests.
    #[cfg(test)]
    notifies: std::sync::atomic::AtomicUsize,
    /// Runs inside the next signal that would unpark the waiter (tests).
    #[cfg(test)]
    signal_hook: SignalHook,
    /// `signal` calls that carried `WakeReason::RETRY`, for tests: two
    /// signals whose bits merged before a take still count twice.
    #[cfg(test)]
    retry_signals: std::sync::atomic::AtomicUsize,
    /// Run by the next `take`, for tests.
    #[cfg(test)]
    before_take: TakeHook,
}

impl WakeSlot {
    /// An empty slot.
    pub fn new() -> Arc<Self> {
        Self::make(Instant::now())
    }

    /// An empty slot whose tick and deadline offsets count from `origin`
    /// (`testing`): the headless driver passes its clock's origin, so the
    /// slot's time arithmetic does not depend on when the run started.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_origin(origin: Instant) -> Arc<Self> {
        Self::make(origin)
    }

    fn make(origin: Instant) -> Arc<Self> {
        Arc::new(Self {
            reasons: WakeBits::new(),
            origin,
            link: SeqWords::new(),
            ticks_delivered: AtomicU64::new(0),
            link_quiet: AtomicBool::new(false),
            deadline: SeqWords::new(),
            presented: PresentedCell::new(),
            presented_exact: PresentedCell::new(),
            display_depth: AtomicI64::new(NO_DEPTH),
            display_generation: AtomicU64::new(0),
            latch_reserve_ns: AtomicU64::new(0),
            #[cfg(feature = "metrics")]
            reserve_floor_ns: AtomicU64::new(0),
            gpu_cost_ns: AtomicU64::new(GPU_COST_UNMEASURED),
            gpu_frame_cost: SeqWords::new(),
            deferrals_suppressed: AtomicU64::new(0),
            #[cfg(test)]
            notifies: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            signal_hook: SignalHook::default(),
            #[cfg(test)]
            retry_signals: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            before_take: TakeHook::default(),
        })
    }

    /// Set `reason` and unpark the window's UI thread. Safe from any
    /// thread; never blocks and takes no lock (PF-14).
    ///
    /// A signal whose bits were all pending skips the unpark. That is safe:
    /// only `signal` sets bits, and they stay set until the loop takes them.
    /// The signal that set them either found the UI thread registered and
    /// unparked it after its own `fetch_or`, or came before the
    /// registration, which then read them. A waiter that saw no bit is
    /// therefore unparked by that setter, and one that sees a bit returns
    /// without parking.
    pub fn signal(&self, reason: WakeReason) {
        // Every call that carries RETRY counts, before the early return, so
        // merged bits still count twice (tests).
        #[cfg(test)]
        if reason.contains(WakeReason::RETRY) {
            self.retry_signals.fetch_add(1, Ordering::Relaxed);
        }
        self.reasons.signal_with(reason.0, || {
            #[cfg(test)]
            {
                self.notifies.fetch_add(1, Ordering::Relaxed);
                self.run_signal_hook();
            }
        });
    }

    /// Park the calling thread, the window's UI thread, until a reason is
    /// pending. Returns at once when one already is.
    ///
    /// A park token left by a signal that found the thread running is
    /// absorbed: `wait` re-checks the bits after every unpark and returns
    /// only when a reason is pending, so the loop runs no empty iteration.
    pub fn wait(&self) {
        self.reasons.wait();
    }

    /// [`Self::wait`], giving up after `timeout`. Whether a reason is
    /// pending (tests).
    #[cfg(test)]
    pub fn wait_for(&self, timeout: Duration) -> bool {
        self.reasons.register_waiter();
        let end = Instant::now() + timeout;
        loop {
            if self.reasons.pending() != 0 {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::park_timeout(left);
        }
    }

    /// Run `hook` once, inside the next signal that would unpark the
    /// waiter: a test's stand-in for a parked thread that handles the wake
    /// at once (tests).
    #[cfg(test)]
    pub fn on_next_signal(&self, hook: impl FnOnce(&Self) + Send + 'static) {
        *self.signal_hook.0.lock() = Some(Box::new(hook));
    }

    #[cfg(test)]
    fn run_signal_hook(&self) {
        // Taken in a statement of its own: the hook may signal again.
        let hook = self.signal_hook.0.lock().take();
        if let Some(hook) = hook {
            hook(self);
        }
    }

    /// Drain the pending reasons, except the channel bits (`EVENT`,
    /// `DEVTOOLS`) and `SHUTDOWN`, which [`Self::take_channels`] reads.
    pub fn take(&self) -> WakeReason {
        #[cfg(test)]
        if let Some(hook) = self.before_take.take() {
            hook(self);
        }
        WakeReason(self.reasons.clear(!CHANNEL_BITS) & !CHANNEL_BITS)
    }

    /// Drain `EVENT` and `DEVTOOLS`, and report `SHUTDOWN`, which stays set.
    ///
    /// The loop calls it at the top of an iteration, before it drains the
    /// channels these bits announce: a send after this take sets its bit
    /// again, so the loop never waits with an event or a request queued.
    pub fn take_channels(&self) -> WakeReason {
        self.take_channels_seen().0
    }

    /// [`Self::take_channels`], and every reason pending at the take, the
    /// others left set: the loop takes it just after its clock sample, so a
    /// tick or deadline it does not name landed after that sample.
    pub fn take_channels_seen(&self) -> (WakeReason, WakeReason) {
        const TAKEN: u32 = WakeReason::EVENT.0 | WakeReason::DEVTOOLS.0;
        let before = self.reasons.clear(TAKEN);
        (WakeReason(before & CHANNEL_BITS), WakeReason(before))
    }

    /// The pending reasons, without taking them (`testing`, and the
    /// window task's park with `metrics`).
    #[cfg(any(test, feature = "testing", feature = "metrics"))]
    pub fn pending(&self) -> WakeReason {
        WakeReason(self.reasons.pending())
    }

    /// Run `hook` once, inside the next [`Self::take`], just before it
    /// drains the bits.
    #[cfg(test)]
    pub fn before_next_take(&self, hook: impl FnOnce(&Self) + Send + 'static) {
        *self.before_take.0.lock() = Some(Box::new(hook));
    }

    /// Whether a link tick wakes the window's UI thread (F-117). The window
    /// loop turns the wake off while its pacer times the frames (the ticks
    /// time nothing then) and while its link is stopped (a tick then is a
    /// stray the stopping link sent), and on again before it starts the
    /// link on its slots. A quiet tick is still stored and counted. Window
    /// loop only; the link thread reads it once per tick (one relaxed load,
    /// in place of a wake).
    pub fn set_link_quiet(&self, quiet: bool) {
        self.link_quiet.store(quiet, Ordering::Relaxed);
    }

    /// The newest link tick since the last call, if a whole one can be read
    /// now. Only the window's UI thread calls it. It never waits for the
    /// link thread: a call that a store races returns `None`, and that
    /// store's own `LINK` signal wakes the next iteration, which takes it.
    pub fn take_link(&self) -> Option<LinkTick> {
        self.take_link_counted().map(|(tick, _)| tick)
    }

    /// [`Self::take_link`], with the count of ticks the link had delivered
    /// when it stored this one: the ticks since the previous take, less
    /// one, are ones a newer tick overwrote before the loop took them.
    pub fn take_link_counted(&self) -> Option<(LinkTick, u64)> {
        self.link
            .take()
            .map(|[t, target, period, native, delivered]| {
                (
                    tick_from_words(self.origin, [t, target, period, native]),
                    delivered,
                )
            })
    }

    /// The instant of the last deadline to come due since the last call, if
    /// any. The window task clears the deadline it armed only when this
    /// matches it: an earlier deadline that came due before a re-arm
    /// replaced it leaves the new one armed. Only the window's UI thread
    /// reads it, and, like [`Self::take_link`], it never waits.
    pub fn take_deadline(&self) -> Option<Instant> {
        self.deadline
            .take()
            .map(|[at]| instant_at(self.origin, at.cast_signed()))
    }

    /// Store presented feedback from the render thread: `Queue::present`
    /// returned for frame `presented.frame_id` at `presented.at`. With
    /// `exact: false` that instant is the present call's return, a lower
    /// bound on when the frame reaches the screen, not a display time.
    /// `presented.render_cost` is that frame's render cost, the late
    /// latch's stage cost `r`, when it has one: the window task joins
    /// it with the same frame's app-thread and GPU costs.
    ///
    /// It does not wake the window. The scheduler reads the feedback only
    /// when it next decides, and it decides on an iteration that a tick, a
    /// deadline, an event or a request woke; the window task takes the
    /// stored value at the top of every iteration
    /// ([`Self::take_presented`]). A wake here would cost one loop
    /// iteration per presented frame, and one after the last frame of every
    /// animation, for nothing. The slot keeps the newest present only.
    ///
    /// It takes no lock either, so the render thread never waits here for
    /// the window task. Only that thread may call it: the slot has one
    /// writer.
    pub fn presented(&self, presented: Presented) {
        self.presented.store(presented);
    }

    /// The newest presented feedback since the last call, if any. Only the
    /// window task reads it.
    ///
    /// It never waits for the render thread. A call that a store races
    /// returns `None`, and a later call returns that present.
    pub fn take_presented(&self) -> Option<Presented> {
        self.presented.take()
    }

    /// Store a frame's exact presented time, from its drawable's reading:
    /// `presented.exact` is true and `presented.at` is when the frame
    /// reached the glass. It comes one to three refreshes after the
    /// commit-time feedback of [`Self::presented`], and does not replace
    /// it. Like that store it raises no wake, takes no lock and keeps the
    /// newest only; only the render thread may call it. Nothing consumes it
    /// yet: the scheduler's decisions still read the commit-time feedback.
    pub fn presented_exact(&self, presented: Presented) {
        self.presented_exact.store(presented);
    }

    /// The newest exact presented time since the last call, if any. Only
    /// the window task reads it; it never waits for the render thread.
    pub fn take_presented_exact(&self) -> Option<Presented> {
        self.presented_exact.take()
    }

    /// Store the window's display depth: the usual number of refreshes
    /// between the one a frame aims at and the one that shows it, or `None`
    /// before enough frames reported. Render thread only.
    pub fn note_display_depth(&self, depth: Option<i64>) {
        self.display_depth
            .store(depth.unwrap_or(NO_DEPTH), Ordering::Relaxed);
    }

    /// The window's display depth, as the render thread last stored it.
    pub fn display_depth(&self) -> Option<i64> {
        let depth = self.display_depth.load(Ordering::Relaxed);
        (depth != NO_DEPTH).then_some(depth)
    }

    /// The window is on display `display` (its system id, 0 when unknown),
    /// after a move or when it opens: the display depth and the learned
    /// reserve the render thread reads belong to one display. Main thread,
    /// the one writer.
    pub fn note_display_changed(&self, display: u32) {
        let count = self
            .display_generation
            .load(Ordering::Relaxed)
            .wrapping_add(1);
        let word = (u64::from(display) << 32) | (count & u64::from(u32::MAX));
        self.display_generation.store(word, Ordering::Relaxed);
    }

    /// The window's display and how many times it moved: the display's id
    /// in the high half ([`display_of`]), the count in the low half.
    pub fn display_generation(&self) -> u64 {
        self.display_generation.load(Ordering::Relaxed)
    }

    /// Store the learned latch reserve m (render thread, on a change).
    pub fn note_latch_reserve(&self, reserve: Duration) {
        let ns = u64::try_from(reserve.as_nanos()).unwrap_or(u64::MAX);
        self.latch_reserve_ns.store(ns.max(1), Ordering::Relaxed);
    }

    /// The learned latch reserve m, `None` before the render thread learns
    /// one. The window task reads it every iteration.
    pub fn latch_reserve(&self) -> Option<Duration> {
        let ns = self.latch_reserve_ns.load(Ordering::Relaxed);
        (ns != 0).then(|| Duration::from_nanos(ns))
    }

    /// Store the learned reserve's floor (window task, `metrics`).
    #[cfg(feature = "metrics")]
    pub fn note_reserve_floor(&self, floor: Duration) {
        let ns = u64::try_from(floor.as_nanos()).unwrap_or(u64::MAX);
        self.reserve_floor_ns.store(ns.max(1), Ordering::Relaxed);
    }

    /// The learned reserve's floor, `None` before the window task stores
    /// one (`metrics`).
    #[cfg(feature = "metrics")]
    pub fn reserve_floor(&self) -> Option<Duration> {
        let ns = self.reserve_floor_ns.load(Ordering::Relaxed);
        (ns != 0).then(|| Duration::from_nanos(ns))
    }

    /// How many times the render thread has stored presented feedback. A
    /// store raises no wake and nothing else reports one, so a test that
    /// must wait for a store polls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn presented_stores(&self) -> u64 {
        self.presented.seq.load(Ordering::Acquire) / 2
    }

    /// How many `signal` calls carried `WakeReason::RETRY`.
    #[cfg(test)]
    pub fn retry_signals(&self) -> usize {
        self.retry_signals.load(Ordering::Relaxed)
    }

    /// What the render thread's sentinel ring knew of the GPU's time at
    /// its last submitted frame (G-time). The window task maps it to the
    /// late latch's GPU stage cost. It does not wake the window.
    pub fn note_gpu_cost(&self, sample: GpuCostSample) {
        let encoded = match sample {
            GpuCostSample::Unmeasured => GPU_COST_UNMEASURED,
            GpuCostSample::Stale => GPU_COST_STALE,
            // A fresh cost never reads as one of the two markers.
            GpuCostSample::Fresh(cost) => u64::try_from(cost.as_nanos())
                .unwrap_or(u64::MAX)
                .clamp(1, GPU_COST_STALE - 1),
        };
        self.gpu_cost_ns.store(encoded, Ordering::Relaxed);
    }

    /// The newest GPU cost the render thread's sentinel ring read with the
    /// id of its frame: one present's poll can read the costs of up to four
    /// earlier frames, and this is the newest of them. It does not wake the
    /// window.
    pub fn note_gpu_frame_cost(&self, frame_id: u64, cost: Duration) {
        self.gpu_frame_cost.store([frame_id, nanos(cost)]);
    }

    /// The newest frame-tagged GPU cost stored since the last call, as
    /// (frame id, cost). Only the window's UI thread takes it; it never
    /// waits.
    pub fn take_gpu_frame_cost(&self) -> Option<(u64, Duration)> {
        self.gpu_frame_cost
            .take()
            .map(|[frame_id, cost]| (frame_id, Duration::from_nanos(cost)))
    }

    /// Count a submitted frame whose renderer deferred work that can never
    /// fit the render-stage budget r(T). Re-arming it would produce a
    /// frame per slot that defers it again, so it wakes nothing.
    pub fn note_deferral_suppressed(&self) {
        self.deferrals_suppressed.fetch_add(1, Ordering::Relaxed);
    }

    /// Submitted frames so far whose renderer deferred work that can never
    /// fit. The render thread counts each before it stores the
    /// frame's presented feedback.
    pub fn deferrals_suppressed(&self) -> u64 {
        self.deferrals_suppressed.load(Ordering::Relaxed)
    }

    /// The last [`Self::note_gpu_cost`].
    pub fn gpu_cost(&self) -> GpuCostSample {
        match self.gpu_cost_ns.load(Ordering::Relaxed) {
            GPU_COST_UNMEASURED => GpuCostSample::Unmeasured,
            GPU_COST_STALE => GpuCostSample::Stale,
            nanos => GpuCostSample::Fresh(Duration::from_nanos(nanos)),
        }
    }
}

/// A closure that [`WakeSlot::signal`] runs once, with the slot, where it
/// would unpark the waiter. Tests arm it.
#[cfg(test)]
type OnSignal = Box<dyn FnOnce(&WakeSlot) + Send>;

/// The hook [`WakeSlot::on_next_signal`] stores (tests).
#[cfg(test)]
#[derive(Default)]
struct SignalHook(parking_lot::Mutex<Option<OnSignal>>);

#[cfg(test)]
impl std::fmt::Debug for SignalHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignalHook")
    }
}

impl LinkSink for WakeSlot {
    fn tick(&self, tick: LinkTick) {
        let delivered = self.ticks_delivered.fetch_add(1, Ordering::Relaxed) + 1;
        let [t, target, period, native] = tick_words(self.origin, tick);
        self.link.store([t, target, period, native, delivered]);
        if !self.link_quiet.load(Ordering::Relaxed) {
            self.signal(WakeReason::LINK);
        }
    }

    fn deadline(&self, at: Instant) {
        self.deadline
            .store([offset_ns(self.origin, at).cast_unsigned()]);
        self.signal(WakeReason::DEADLINE);
    }
}

impl crate::event::QueueWaker for WakeSlot {
    fn wake(&self) {
        self.signal(WakeReason::EVENT);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kui_frame::{Lane, LinkSink, LinkTick, Presented};

    use super::*;

    #[test]
    fn signals_coalesce_into_one_take() {
        let wake = WakeSlot::new();
        wake.signal(WakeReason::PAINT);
        wake.signal(WakeReason::LAYOUT);
        wake.signal(WakeReason::PAINT);
        let taken = wake.take();
        assert!(taken.contains(WakeReason::PAINT) && taken.contains(WakeReason::LAYOUT));
        assert!(!taken.contains(WakeReason::LINK));
        assert!(taken.contains(WakeReason::PAINT.union(WakeReason::LAYOUT)));
        assert!(
            !WakeReason::PAINT.contains(WakeReason::PAINT.union(WakeReason::LAYOUT)),
            "contains needs every bit, not any"
        );
        assert!(
            !taken.contains(WakeReason::NONE),
            "the empty set is never contained"
        );
        assert!(wake.take().is_empty(), "take drains the slot");
    }

    /// A signal whose bits are all pending skips the unpark: the signal
    /// that set them unparked after its own `fetch_or`, and the bits stay
    /// set until the window task takes them.
    #[test]
    fn a_reason_already_pending_does_not_notify_again() {
        let wake = WakeSlot::new();
        let notifies = || wake.notifies.load(Ordering::Relaxed);
        wake.signal(WakeReason::PAINT);
        assert_eq!(notifies(), 1);
        wake.signal(WakeReason::PAINT);
        assert_eq!(notifies(), 1, "a pending bit does not notify again");
        wake.signal(WakeReason::PAINT.union(WakeReason::LAYOUT));
        assert_eq!(notifies(), 2, "a signal that sets a new bit notifies");
        wake.signal(WakeReason::LAYOUT);
        assert_eq!(notifies(), 2);
        assert!(
            wake.take()
                .contains(WakeReason::PAINT.union(WakeReason::LAYOUT))
        );
        wake.signal(WakeReason::PAINT);
        assert_eq!(notifies(), 3, "a bit taken since notifies again");
    }

    #[test]
    fn lane_reasons_map_to_frame_demand() {
        let demand = WakeReason::PAINT
            .union(WakeReason::REBUILD)
            .union(WakeReason::LINK)
            .lanes();
        assert!(demand.contains(Lane::Paint) && demand.contains(Lane::Rebuild));
        assert!(!demand.contains(Lane::Layout));
        assert!(WakeReason::LINK.lanes().is_empty());
        assert!(
            WakeReason::STATE.lanes().is_empty(),
            "a no-lane wake is not a lane request"
        );
        assert_eq!(WakeReason::from_lane(Lane::Paint), WakeReason::PAINT);
        assert_eq!(WakeReason::from_lane(Lane::Layout), WakeReason::LAYOUT);
        assert_eq!(WakeReason::from_lane(Lane::Rebuild), WakeReason::REBUILD);
    }

    #[test]
    fn a_link_tick_keeps_the_newest_tick() {
        let wake = WakeSlot::new();
        let now = Instant::now();
        let period = Duration::from_micros(8_333);
        wake.tick(LinkTick {
            timestamp: now,
            target: now + period,
            period,
            native_period: period,
        });
        wake.tick(LinkTick {
            timestamp: now + period,
            target: now + period * 2,
            period,
            native_period: period,
        });
        assert!(wake.take().contains(WakeReason::LINK));
        assert_eq!(
            wake.take_link().map(|tick| tick.timestamp),
            Some(now + period)
        );
        assert!(wake.take_link().is_none());
    }

    /// PF-14 (present-path decision 11): presented feedback has no consumer
    /// that waits on it, so storing it must not unpark the window's UI
    /// thread.
    #[test]
    fn presented_feedback_is_stored_without_a_wake() {
        let wake = WakeSlot::new();
        let presented = Presented {
            frame_id: 7,
            at: Instant::now(),
            exact: false,
            render_cost: None,
        };
        wake.presented(presented);
        assert_eq!(
            wake.notifies.load(Ordering::Relaxed),
            0,
            "presented feedback unparks nobody"
        );
        assert!(wake.pending().is_empty(), "it sets no reason");
        assert_eq!(wake.take_presented(), Some(presented));
        assert!(wake.take_presented().is_none(), "take_presented drains");
    }

    /// The exact presented time is its own store: it neither replaces nor
    /// wakes for the commit-time feedback.
    #[test]
    fn an_exact_presented_time_is_stored_beside_the_commit_time_feedback() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        let commit = Presented {
            frame_id: 4,
            at,
            exact: false,
            render_cost: Some(RenderCost {
                render: Duration::from_micros(900),
                present_call: Duration::from_micros(300),
            }),
        };
        let exact = Presented {
            frame_id: 4,
            at: at + Duration::from_millis(9),
            exact: true,
            render_cost: None,
        };
        wake.presented(commit);
        wake.presented_exact(exact);
        assert_eq!(wake.notifies.load(Ordering::Relaxed), 0, "no wake");
        assert_eq!(wake.take_presented(), Some(commit));
        assert_eq!(wake.take_presented_exact(), Some(exact));
        assert_eq!(wake.take_presented_exact(), None, "delivered once");
    }

    #[test]
    fn the_display_depth_and_generation_start_empty() {
        let wake = WakeSlot::new();
        assert_eq!(wake.display_depth(), None);
        wake.note_display_depth(Some(2));
        assert_eq!(wake.display_depth(), Some(2));
        wake.note_display_depth(None);
        assert_eq!(wake.display_depth(), None);
        assert_eq!(wake.display_generation(), 0);
        wake.note_display_changed(7);
        assert_eq!(wake.display_generation(), (7 << 32) | 1);
        assert_eq!(super::display_of(wake.display_generation()), 7);
        // Back to the same display: a new generation all the same.
        wake.note_display_changed(7);
        assert_eq!(wake.display_generation(), (7 << 32) | 2);
    }

    #[test]
    fn the_learned_reserve_starts_unknown() {
        let wake = WakeSlot::new();
        assert_eq!(wake.latch_reserve(), None);
        wake.note_latch_reserve(Duration::from_micros(2_250));
        assert_eq!(wake.latch_reserve(), Some(Duration::from_micros(2_250)));
    }

    #[test]
    fn presented_feedback_keeps_the_newest_present() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        for frame_id in [7, 8] {
            wake.presented(Presented {
                frame_id,
                at,
                exact: false,
                render_cost: None,
            });
        }
        assert_eq!(
            wake.take_presented().map(|presented| presented.frame_id),
            Some(8)
        );
    }

    /// How long a store or a take on another thread may take before it
    /// counts as blocked. Neither ever waits, so only a failing run spends
    /// it.
    const BLOCKED: Duration = Duration::from_secs(5);

    /// Run `op` on another thread. `None` when it has not returned within
    /// [`BLOCKED`].
    fn returns_at_once<T: Send + 'static>(op: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(op());
        });
        done_rx.recv_timeout(BLOCKED).ok()
    }

    /// Frame `frame_id`'s feedback, presented at `at`, with a render cost
    /// of its own: a take that mixed two stores mixes their costs too.
    fn presented_frame(frame_id: u64, at: Instant) -> Presented {
        Presented {
            frame_id,
            at,
            exact: false,
            render_cost: Some(RenderCost {
                render: Duration::from_nanos(3 * frame_id),
                present_call: Duration::from_nanos(frame_id),
            }),
        }
    }

    /// PF-14 (a): the render thread stores at user-interactive QoS, and the
    /// window task takes on its UI thread, which the system can preempt in
    /// the middle of a take. The store must return regardless: a lock here
    /// would park the render thread, on the frame path, until the UI thread
    /// runs again. The take that the store raced reads nothing, never half
    /// of each present, and the next take delivers the new present once.
    #[test]
    fn a_store_never_waits_for_a_take_in_progress() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        let (older, newer) = (
            presented_frame(7, at),
            presented_frame(8, at + Duration::from_millis(8)),
        );
        wake.presented(older);
        let render_thread = Arc::clone(&wake);
        let mut stored = false;
        let raced = wake.presented.take_with(|| {
            // The window task is preempted here, in the middle of its take.
            stored = returns_at_once(move || render_thread.presented(newer)).is_some();
        });
        assert!(
            stored,
            "the render thread's store waited for the window task's take"
        );
        assert_eq!(
            raced, None,
            "a take that a store raced reads nothing, not half of each present"
        );
        assert_eq!(wake.take_presented(), Some(newer));
        assert_eq!(wake.take_presented(), None, "delivered once");
    }

    /// PF-14 (a), the other direction: the window task never waits for the
    /// render thread. A take that finds a store in progress returns nothing
    /// at once, and the next take delivers the stored present.
    #[test]
    fn a_take_never_waits_for_a_store_in_progress() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        let (older, newer) = (
            presented_frame(7, at),
            presented_frame(8, at + Duration::from_millis(8)),
        );
        wake.presented(older);
        let window_task = Arc::clone(&wake);
        let mut taken = None;
        wake.presented.store_with(newer, || {
            // The render thread is preempted here, half-way through its store.
            taken = returns_at_once(move || window_task.take_presented());
        });
        assert_eq!(
            taken,
            Some(None),
            "a take during a store returns at once (`Some`) and reads nothing (`None`): `None` \
             here is a take that waited for the store"
        );
        assert_eq!(wake.take_presented(), Some(newer));
        assert_eq!(wake.take_presented(), None, "delivered once");
    }

    #[test]
    fn a_store_between_two_takes_is_delivered_once() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        assert_eq!(wake.take_presented(), None, "nothing was stored yet");
        for frame_id in 1..=3 {
            let presented = presented_frame(frame_id, at + Duration::from_millis(frame_id));
            wake.presented(presented);
            assert_eq!(wake.take_presented(), Some(presented));
            assert_eq!(
                wake.take_presented(),
                None,
                "frame {frame_id} is delivered once"
            );
        }
    }

    /// A test that must wait for the render thread's store polls this count:
    /// nothing else reports a store. A store in progress does not count.
    #[test]
    fn presented_stores_counts_finished_stores() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        assert_eq!(wake.presented_stores(), 0);
        wake.presented(presented_frame(1, at));
        assert_eq!(wake.presented_stores(), 1);
        assert_eq!(wake.take_presented(), Some(presented_frame(1, at)));
        assert_eq!(wake.presented_stores(), 1, "a take is not a store");
        let mut during = None;
        wake.presented.store_with(presented_frame(2, at), || {
            during = Some(wake.presented_stores());
        });
        assert_eq!(during, Some(1), "a store in progress does not count yet");
        assert_eq!(wake.presented_stores(), 2);
    }

    /// The slot keeps the instant as an offset from its own origin. The
    /// offset is signed and in nanoseconds, so an instant from before the
    /// slot existed (a scripted presenter's) comes back unchanged, and so
    /// do `exact` and the render cost, a zero one included.
    #[test]
    fn presented_feedback_comes_back_unchanged() {
        let before = Instant::now();
        let earlier = before.checked_sub(Duration::from_secs(3)).unwrap_or(before);
        let wake = WakeSlot::new();
        let after = Instant::now() + Duration::from_nanos(8_333_333);
        let cost = |render_us, present_call_us| {
            Some(RenderCost {
                render: Duration::from_micros(render_us),
                present_call: Duration::from_micros(present_call_us),
            })
        };
        for (frame_id, at, exact, render_cost) in [
            (1, before, false, cost(1_200, 400)),
            (u64::MAX, earlier, true, None),
            (0, after, false, cost(0, 0)),
            (2, after, false, None),
        ] {
            let presented = Presented {
                frame_id,
                at,
                exact,
                render_cost,
            };
            wake.presented(presented);
            assert_eq!(wake.take_presented(), Some(presented));
        }
    }

    /// A render thread storing as fast as it can against a window task
    /// taking as fast as it can: every present taken is whole (its instant
    /// is its own frame's), none is delivered twice or out of order, and the
    /// newest one is never lost.
    #[test]
    fn presented_feedback_is_whole_under_a_racing_store() {
        const PRESENTS: u64 = 200_000;
        let wake = WakeSlot::new();
        let origin = Instant::now();
        let render_thread = Arc::clone(&wake);
        let writer = std::thread::spawn(move || {
            for frame_id in 1..=PRESENTS {
                render_thread.presented(presented_frame(
                    frame_id,
                    origin + Duration::from_nanos(frame_id),
                ));
            }
        });
        let mut newest = 0;
        let mut check = |presented: Presented| {
            assert!(
                presented.frame_id > newest,
                "frame {} taken after frame {newest}",
                presented.frame_id
            );
            assert_eq!(
                presented.at,
                origin + Duration::from_nanos(presented.frame_id),
                "frame {} came with another frame's instant",
                presented.frame_id
            );
            assert_eq!(
                presented.render_cost,
                presented_frame(presented.frame_id, origin).render_cost,
                "frame {} came with another frame's render cost",
                presented.frame_id
            );
            newest = presented.frame_id;
        };
        while !writer.is_finished() {
            if let Some(presented) = wake.take_presented() {
                check(presented);
            }
        }
        writer.join().expect("writer");
        if let Some(presented) = wake.take_presented() {
            check(presented);
        }
        assert_eq!(newest, PRESENTS, "the newest present is never lost");
        assert_eq!(wake.take_presented(), None);
    }

    #[test]
    fn a_deadline_keeps_the_instant_that_came_due_last() {
        let wake = WakeSlot::new();
        let now = Instant::now();
        assert_eq!(wake.take_deadline(), None);
        wake.deadline(now);
        wake.deadline(now + Duration::from_millis(2));
        assert!(wake.take().contains(WakeReason::DEADLINE));
        assert_eq!(
            wake.take_deadline(),
            Some(now + Duration::from_millis(2)),
            "the deadline that came due last"
        );
        assert_eq!(wake.take_deadline(), None, "take_deadline drains");
    }

    #[test]
    fn gpu_cost_round_trips_each_sample() {
        let wake = WakeSlot::new();
        assert_eq!(wake.gpu_cost(), GpuCostSample::Unmeasured);
        let cost = Duration::from_micros(870);
        wake.note_gpu_cost(GpuCostSample::Fresh(cost));
        assert_eq!(wake.gpu_cost(), GpuCostSample::Fresh(cost));
        wake.note_gpu_cost(GpuCostSample::Fresh(Duration::ZERO));
        assert_eq!(
            wake.gpu_cost(),
            GpuCostSample::Fresh(Duration::from_nanos(1)),
            "a zero cost stays a sample"
        );
        wake.note_gpu_cost(GpuCostSample::Fresh(Duration::MAX));
        assert_eq!(
            wake.gpu_cost(),
            GpuCostSample::Fresh(Duration::from_nanos(u64::MAX - 1)),
            "a huge cost stays a sample, not a stale ring"
        );
        wake.note_gpu_cost(GpuCostSample::Stale);
        assert_eq!(wake.gpu_cost(), GpuCostSample::Stale);
        wake.note_gpu_cost(GpuCostSample::Unmeasured);
        assert_eq!(wake.gpu_cost(), GpuCostSample::Unmeasured);
    }

    /// A signal before the first wait (no waiter registered yet) is not
    /// lost: the wait sees the bit and never parks.
    #[test]
    fn a_pending_signal_never_parks_the_waiter() {
        let wake = WakeSlot::new();
        wake.signal(WakeReason::RETRY);
        let waiter = Arc::clone(&wake);
        assert!(
            returns_at_once(move || waiter.wait()).is_some(),
            "a pending signal must not park"
        );
    }

    #[test]
    fn a_pending_signal_satisfies_every_wait_until_taken() {
        let wake = WakeSlot::new();
        wake.signal(WakeReason::PAINT);
        let waiter = Arc::clone(&wake);
        assert!(
            returns_at_once(move || {
                waiter.wait();
                waiter.wait();
            })
            .is_some(),
            "the bit, not a park token, is what satisfies a wait"
        );
        assert!(wake.take().contains(WakeReason::PAINT));
    }

    /// A signal while the waiter runs leaves a park token behind. The next
    /// wait absorbs it and parks again: no empty iteration.
    #[test]
    fn a_stale_park_token_never_returns_an_empty_wait() {
        let wake = WakeSlot::new();
        assert!(!wake.wait_for(Duration::ZERO), "registers this thread");
        wake.signal(WakeReason::PAINT);
        assert!(wake.take().contains(WakeReason::PAINT));
        assert!(
            !wake.wait_for(Duration::from_millis(50)),
            "a wait with no reason pending parks, whatever token is left"
        );
        let signaller = Arc::clone(&wake);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            signaller.signal(WakeReason::LAYOUT);
        });
        assert!(wake.wait_for(BLOCKED), "the signal unparks the waiter");
        assert!(wake.take().contains(WakeReason::LAYOUT));
        thread.join().expect("signaller");
    }

    #[test]
    fn a_signal_from_another_thread_unparks_a_parked_waiter() {
        let wake = WakeSlot::new();
        let waiter = Arc::clone(&wake);
        let (taken_tx, taken_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            waiter.wait();
            let _ = taken_tx.send(waiter.take());
        });
        std::thread::sleep(Duration::from_millis(20));
        wake.signal(WakeReason::PAINT);
        let taken = taken_rx
            .recv_timeout(BLOCKED)
            .expect("the signal unparked the waiter");
        assert!(taken.contains(WakeReason::PAINT));
        thread.join().expect("waiter");
    }

    /// The test seam that stands in for a parked thread: the hook runs once,
    /// inside the next signal that would unpark the waiter.
    #[test]
    fn a_signal_hook_runs_once_where_the_waiter_would_be_unparked() {
        let wake = WakeSlot::new();
        let (tx, rx) = std::sync::mpsc::channel();
        wake.on_next_signal(move |slot| {
            let _ = tx.send(slot.take());
        });
        wake.signal(WakeReason::PAINT);
        assert_eq!(
            rx.try_recv().map(|taken| taken.contains(WakeReason::PAINT)),
            Ok(true),
            "the hook ran inside signal"
        );
        wake.signal(WakeReason::PAINT);
        assert!(rx.try_recv().is_err(), "the hook runs once");
    }

    const REFRESH: Duration = Duration::from_micros(8_333);

    fn tick_at(timestamp: Instant, period: Duration, native_period: Duration) -> LinkTick {
        LinkTick {
            timestamp,
            target: timestamp + period,
            period,
            native_period,
        }
    }

    /// DLH-d: the tick cell carries every field, instants before the slot's
    /// origin included.
    #[test]
    fn a_link_tick_round_trips_every_field() {
        let wake = WakeSlot::new();
        let early = wake
            .origin
            .checked_sub(Duration::from_millis(3))
            .unwrap_or(wake.origin);
        let tick = tick_at(early, Duration::from_micros(16_667), REFRESH);
        wake.tick(tick);
        assert_eq!(wake.take_link(), Some(tick));
        assert_eq!(wake.take_link(), None, "take_link drains");
        let late = tick_at(wake.origin + Duration::from_secs(5), REFRESH, REFRESH);
        wake.tick(late);
        assert_eq!(wake.take_link(), Some(late));
    }

    /// The tick cell carries the count of ticks delivered so far, so a
    /// taker tells overwritten ticks from refreshes never delivered.
    #[test]
    fn a_take_carries_the_count_of_ticks_delivered() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        for k in 0..3 {
            wake.tick(tick_at(at + REFRESH * k, REFRESH, REFRESH));
        }
        let newest = tick_at(at + REFRESH * 2, REFRESH, REFRESH);
        assert_eq!(
            wake.take_link_counted(),
            Some((newest, 3)),
            "two overwritten"
        );
        wake.tick(tick_at(at + REFRESH * 3, REFRESH, REFRESH));
        assert_eq!(wake.take_link_counted().map(|(_, n)| n), Some(4));
    }

    /// DLH-d: a take finds a store in progress and returns at once.
    #[test]
    fn a_take_never_waits_for_a_tick_store_in_progress() {
        let wake = WakeSlot::new();
        let tick = tick_at(Instant::now(), REFRESH, REFRESH);
        let [t, target, period, native] = tick_words(wake.origin, tick);
        wake.link.store_with([t, target, period, native, 1], || {
            assert_eq!(
                wake.take_link(),
                None,
                "a store in progress reads as nothing"
            );
        });
        assert_eq!(wake.take_link(), Some(tick));
    }

    /// A take that a store races returns nothing; the store's own `LINK`
    /// signal wakes the next iteration, which takes the newer tick.
    #[test]
    fn a_tick_stored_during_a_take_is_taken_next() {
        let wake = WakeSlot::new();
        let at = Instant::now();
        let first = tick_at(at, REFRESH, REFRESH);
        let second = tick_at(at + REFRESH, REFRESH, REFRESH);
        wake.tick(first);
        assert!(wake.take().contains(WakeReason::LINK));
        let raced = wake.link.take_with(|| wake.tick(second));
        assert_eq!(raced, None, "a take that a store raced returns nothing");
        assert!(
            wake.take().contains(WakeReason::LINK),
            "the racing store signalled LINK again"
        );
        assert_eq!(wake.take_link(), Some(second));
    }

    /// The claim keeps two storing threads (a test's hand-fed ticks beside
    /// the process link thread) from interleaving their words.
    #[test]
    fn two_tick_writers_never_tear_a_tick() {
        fn whole(base: Instant, n: u64) -> LinkTick {
            let period = Duration::from_nanos(1_000_000 + n);
            tick_at(base + Duration::from_micros(n), period, period)
        }
        fn check(base: Instant, tick: LinkTick) {
            let n = u64::try_from(tick.period.as_nanos() - 1_000_000).expect("n fits");
            assert_eq!(tick, whole(base, n), "a torn tick");
        }
        let wake = WakeSlot::new();
        let base = Instant::now();
        let writers: Vec<_> = (0..2_u64)
            .map(|writer| {
                let wake = Arc::clone(&wake);
                std::thread::spawn(move || {
                    for n in 0..20_000_u64 {
                        wake.tick(whole(base, n * 2 + writer));
                    }
                })
            })
            .collect();
        while writers.iter().any(|writer| !writer.is_finished()) {
            if let Some(tick) = wake.take_link() {
                check(base, tick);
            }
        }
        for writer in writers {
            writer.join().expect("writer");
        }
        if let Some(tick) = wake.take_link() {
            check(base, tick);
        }
    }

    #[test]
    fn a_deadline_before_the_origin_round_trips() {
        let wake = WakeSlot::new();
        let early = wake
            .origin
            .checked_sub(Duration::from_millis(1))
            .unwrap_or(wake.origin);
        wake.deadline(early);
        assert!(wake.take().contains(WakeReason::DEADLINE));
        assert_eq!(wake.take_deadline(), Some(early));
        assert_eq!(wake.take_deadline(), None, "take_deadline drains");
    }

    #[test]
    fn the_channel_bits_survive_a_frame_take() {
        let wake = WakeSlot::new();
        wake.signal(
            WakeReason::EVENT
                .union(WakeReason::DEVTOOLS)
                .union(WakeReason::SHUTDOWN)
                .union(WakeReason::PAINT),
        );
        let frame = wake.take();
        assert!(frame.contains(WakeReason::PAINT));
        for bit in [
            WakeReason::EVENT,
            WakeReason::DEVTOOLS,
            WakeReason::SHUTDOWN,
        ] {
            assert!(!frame.contains(bit), "take leaves {bit:?}");
        }
        let channels = wake.take_channels();
        assert!(
            channels.contains(
                WakeReason::EVENT
                    .union(WakeReason::DEVTOOLS)
                    .union(WakeReason::SHUTDOWN)
            )
        );
        assert!(!channels.contains(WakeReason::PAINT));
        let again = wake.take_channels();
        assert!(again.contains(WakeReason::SHUTDOWN), "SHUTDOWN stays set");
        assert!(
            !again.contains(WakeReason::EVENT) && !again.contains(WakeReason::DEVTOOLS),
            "EVENT and DEVTOOLS were taken"
        );
        assert!(wake.take().is_empty());
    }

    #[test]
    fn the_new_bits_are_distinct_and_request_no_lane() {
        let all = [
            WakeReason::LINK,
            WakeReason::DEADLINE,
            WakeReason::RETRY,
            WakeReason::PAINT,
            WakeReason::LAYOUT,
            WakeReason::REBUILD,
            WakeReason::STATE,
            WakeReason::RECLAIM,
            WakeReason::EVENT,
            WakeReason::DEVTOOLS,
            WakeReason::SHUTDOWN,
            WakeReason::DEFERRED,
        ];
        for (index, a) in all.iter().enumerate() {
            assert_eq!(a.0 & (1 << 31), 0, "{a:?} takes the reserved bit 31");
            for b in &all[index + 1..] {
                assert!(!a.contains(*b) && !b.contains(*a), "{a:?} overlaps {b:?}");
            }
        }
        for bit in [
            WakeReason::EVENT,
            WakeReason::DEVTOOLS,
            WakeReason::SHUTDOWN,
            WakeReason::DEFERRED,
        ] {
            assert!(bit.lanes().is_empty(), "{bit:?} requests no lane");
        }
    }

    #[test]
    fn pending_reads_without_taking() {
        let wake = WakeSlot::new();
        assert!(wake.pending().is_empty());
        wake.signal(WakeReason::PAINT);
        assert!(wake.pending().contains(WakeReason::PAINT));
        assert!(
            wake.take().contains(WakeReason::PAINT),
            "pending took nothing"
        );
    }

    /// The window channel wakes the slot on every admitted event and when
    /// its last sender drops (the window closed).
    #[test]
    fn a_window_channel_send_signals_event() {
        let wake = WakeSlot::new();
        let (events, mut receiver) = crate::event::create_window_channel(
            Arc::clone(&wake) as Arc<dyn crate::event::QueueWaker>
        );
        events
            .send(crate::event::WindowEvent::RedrawRequested)
            .expect("admitted");
        assert!(wake.take_channels().contains(WakeReason::EVENT));
        drop(events);
        assert!(
            wake.take_channels().contains(WakeReason::EVENT),
            "the last sender's drop signals EVENT"
        );
        assert!(receiver.try_recv().is_ok());
    }

    /// `DEFERRED` is a frame bit. `take` returns it, and `take_channels`
    /// neither returns nor clears it.
    #[test]
    fn deferred_is_a_frame_bit_that_take_returns() {
        assert_eq!(WakeReason::DEFERRED.0 & CHANNEL_BITS, 0);
        let slot = WakeSlot::new();
        slot.signal(WakeReason::DEFERRED);
        assert!(slot.take_channels().is_empty());
        assert!(slot.take().contains(WakeReason::DEFERRED));
        assert!(slot.take().is_empty());
    }

    /// The render thread's count of submitted frames that deferred work
    /// which can never fit.
    #[test]
    fn deferrals_suppressed_counts_each_note() {
        let slot = WakeSlot::new();
        assert_eq!(slot.deferrals_suppressed(), 0);
        slot.note_deferral_suppressed();
        slot.note_deferral_suppressed();
        assert_eq!(slot.deferrals_suppressed(), 2);
        assert!(slot.take().is_empty(), "a suppression wakes nothing");
    }
}
