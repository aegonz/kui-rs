//! `WakeSlot`: the one wake transport into a window's frame loop (KUI v2 V1).
//!
//! Everything that needs the window loop to run sets a [`WakeReason`] bit and
//! unparks the window's UI thread:
//! - a lane request (a lane bit);
//! - a feed's data waiting (`WAITING`), which a covered window ingests on its
//!   4 Hz timer, and an inbox filling up (`FILLING`), which it ingests at
//!   once;
//! - the link thread, on every link tick ([`LinkSink::tick`]) and armed
//!   deadline ([`LinkSink::deadline`], which keeps the deadline's instant);
//! - the window's event channel, on every admitted event and when its last
//!   sender drops (`EVENT`), and the host when the window closes or the app
//!   exits (`SHUTDOWN`, which stays set).
//!   The loop takes `EVENT` at the top of an iteration, before it drains
//!   what it announces ([`WakeSlot::take_channels`]), and the other bits
//!   after it handled events ([`WakeSlot::take`]).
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
//! The link tick and the fired deadline are sequence-locked (DLH-d), in
//! kui-frame's [`SeqWords`]: the link thread stores them without a lock,
//! so a window whose thread is descheduled while it takes one never parks
//! the thread that delivers every window's ticks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kui_frame::{FrameDemand, Lane, LinkSink, LinkTick, SeqWords, WakeBits};

/// Why a window's frame loop was woken. A set of bits.
///
/// The bits are bits 0 to 30 of kui-frame's [`WakeBits`] word. Bit 31 is
/// reserved: the word keeps its waiter's registration there, so no reason
/// may take it, and a signal that names it fails a debug assertion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeReason(u32);

impl WakeReason {
    /// A link tick is waiting in [`WakeSlot::take_link`].
    pub const LINK: Self = Self(1 << 0);
    /// A deadline armed on the link thread came due. The last one to come
    /// due is waiting in the slot for the window loop, which clears the
    /// deadline it armed only when that instant matches it.
    pub const DEADLINE: Self = Self(1 << 1);
    /// A Paint-lane frame request.
    pub const PAINT: Self = Self(1 << 4);
    /// A Layout-lane frame request.
    pub const LAYOUT: Self = Self(1 << 5);
    /// A Rebuild-lane frame request.
    pub const REBUILD: Self = Self(1 << 6);
    /// An inbox's producers filled it to half its capacity (kui-core's
    /// feed waker, `Feed::Filling`): a covered window ingests at once.
    pub const FILLING: Self = Self(1 << 7);
    /// A feed (an inbox or a latest map) has data waiting since the window
    /// last took it (kui-core's feed waker, `Feed::Waiting`): a covered
    /// window ingests it on its 4 Hz timer.
    pub const WAITING: Self = Self(1 << 8);
    /// The window's event channel admitted an event, or its last sender
    /// dropped (the window closed). The loop takes it with
    /// [`WakeSlot::take_channels`] before it drains the channel.
    pub const EVENT: Self = Self(1 << 9);
    /// The host asks the loop to end, at the top of its next iteration: the
    /// window closed or the app is exiting. Once signalled it stays set.
    pub const SHUTDOWN: Self = Self(1 << 11);

    /// Both sets of reasons (the tests' way to name several).
    #[cfg(test)]
    #[must_use]
    const fn union(self, other: Self) -> Self {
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

/// The bits [`WakeSlot::take`] leaves for [`WakeSlot::take_channels`].
const CHANNEL_BITS: u32 = WakeReason::EVENT.0 | WakeReason::SHUTDOWN.0;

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

/// A window's wake slot: reason bits, the newest link tick and the last
/// deadline to come due.
#[derive(Debug)]
pub struct WakeSlot {
    /// The reason bits and the window's UI thread, registered by its first
    /// wait as their one waiter.
    reasons: WakeBits,
    /// Origin of the tick and deadline offsets. Any instant serves.
    origin: Instant,
    /// The newest link tick ([`tick_words`]); the link thread stores it
    /// without a lock (DLH-d).
    link: SeqWords<4>,
    /// A tick is stored but wakes nothing: the window loop sets it while
    /// its pacer times the frames, and while its link is stopped
    /// ([`Self::set_link_quiet`]).
    link_quiet: AtomicBool,
    /// The last deadline to come due, as one offset from `origin`.
    deadline: SeqWords<1>,
    /// The waits that returned: each one a wake of the window's loop
    /// (`metrics`).
    #[cfg(feature = "metrics")]
    wakes: std::sync::atomic::AtomicU64,
    /// Signals that set a new bit (each unparks the waiter), for tests.
    #[cfg(test)]
    notifies: std::sync::atomic::AtomicUsize,
    /// Runs inside the next signal that would unpark the waiter (tests).
    #[cfg(test)]
    signal_hook: SignalHook,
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
            link_quiet: AtomicBool::new(false),
            deadline: SeqWords::new(),
            #[cfg(feature = "metrics")]
            wakes: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            notifies: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            signal_hook: SignalHook::default(),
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
    /// With `metrics`, each return is counted (`Self::wakes`): one
    /// relaxed add on the waiting thread.
    pub fn wait(&self) {
        self.reasons.wait();
        #[cfg(feature = "metrics")]
        self.wakes.fetch_add(1, Ordering::Relaxed);
    }

    /// The waits that have returned so far: the window loop's wakes, each
    /// a round of its loop that a reason began (`metrics`). Readable from
    /// any thread.
    #[cfg(feature = "metrics")]
    pub fn wakes(&self) -> u64 {
        self.wakes.load(Ordering::Relaxed)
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

    /// Drain the pending reasons, except `EVENT` and `SHUTDOWN`, which
    /// [`Self::take_channels`] reads.
    pub fn take(&self) -> WakeReason {
        WakeReason(self.reasons.clear(!CHANNEL_BITS) & !CHANNEL_BITS)
    }

    /// Drain `EVENT`, and report `SHUTDOWN`, which stays set.
    ///
    /// The loop calls it at the top of an iteration, before it drains the
    /// channel the bit announces: a send after this take sets its bit
    /// again, so the loop never waits with an event queued.
    pub fn take_channels(&self) -> WakeReason {
        WakeReason(self.reasons.clear(WakeReason::EVENT.0) & CHANNEL_BITS)
    }

    /// The pending reasons, without taking them (`testing`).
    #[cfg(any(test, feature = "testing"))]
    pub fn pending(&self) -> WakeReason {
        WakeReason(self.reasons.pending())
    }

    /// Whether a link tick wakes the window's UI thread. The window loop
    /// turns the wake off while its pacer times the frames (the ticks
    /// time nothing then) and while its link is stopped (a tick then is a
    /// stray the stopping link sent), and on again before it starts the
    /// link on its slots. A quiet tick is still stored. Window loop only;
    /// the link thread reads it once per tick (one relaxed load, in place
    /// of a wake).
    pub fn set_link_quiet(&self, quiet: bool) {
        self.link_quiet.store(quiet, Ordering::Relaxed);
    }

    /// The newest link tick since the last call, if a whole one can be read
    /// now. Only the window's UI thread calls it. It never waits for the
    /// link thread: a call that a store races returns `None`, and that
    /// store's own `LINK` signal wakes the next iteration, which takes it.
    pub fn take_link(&self) -> Option<LinkTick> {
        self.link
            .take()
            .map(|words| tick_from_words(self.origin, words))
    }

    /// The instant of the last deadline to come due since the last call, if
    /// any. The window loop clears the deadline it armed only when this
    /// matches it: an earlier deadline that came due before a re-arm
    /// replaced it leaves the new one armed. Only the window's UI thread
    /// reads it, and, like [`Self::take_link`], it never waits.
    pub fn take_deadline(&self) -> Option<Instant> {
        self.deadline
            .take()
            .map(|[at]| instant_at(self.origin, at.cast_signed()))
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
        self.link.store(tick_words(self.origin, tick));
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

    use kui_frame::{Lane, LinkSink, LinkTick};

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
            !taken.contains(WakeReason::default()),
            "the empty set is never contained"
        );
        assert!(wake.take().is_empty(), "take drains the slot");
    }

    /// A signal whose bits are all pending skips the unpark: the signal
    /// that set them unparked after its own `fetch_or`, and the bits stay
    /// set until the window loop takes them.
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

    /// How long a store or a take on another thread may take before it
    /// counts as blocked. Neither ever waits, so only a failing run spends
    /// it: a minute of wall time, as the waits run on their own clocks,
    /// which a stop of the test process rarely outlasts.
    const BLOCKED: Duration = Duration::from_mins(1);

    /// Run `op` on another thread. `None` when it has not returned within
    /// [`BLOCKED`].
    fn returns_at_once<T: Send + 'static>(op: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(op());
        });
        done_rx.recv_timeout(BLOCKED).ok()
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

    /// A signal before the first wait (no waiter registered yet) is not
    /// lost: the wait sees the bit and never parks.
    #[test]
    fn a_pending_signal_never_parks_the_waiter() {
        let wake = WakeSlot::new();
        wake.signal(WakeReason::PAINT);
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

    /// DLH-d: a take finds a store in progress and returns at once.
    #[test]
    fn a_take_never_waits_for_a_tick_store_in_progress() {
        let wake = WakeSlot::new();
        let tick = tick_at(Instant::now(), REFRESH, REFRESH);
        wake.link.store_with(tick_words(wake.origin, tick), || {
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
                .union(WakeReason::SHUTDOWN)
                .union(WakeReason::PAINT),
        );
        let frame = wake.take();
        assert!(frame.contains(WakeReason::PAINT));
        for bit in [WakeReason::EVENT, WakeReason::SHUTDOWN] {
            assert!(!frame.contains(bit), "take leaves {bit:?}");
        }
        let channels = wake.take_channels();
        assert!(channels.contains(WakeReason::EVENT.union(WakeReason::SHUTDOWN)));
        assert!(!channels.contains(WakeReason::PAINT));
        let again = wake.take_channels();
        assert!(again.contains(WakeReason::SHUTDOWN), "SHUTDOWN stays set");
        assert!(!again.contains(WakeReason::EVENT), "EVENT was taken");
        assert!(wake.take().is_empty());
    }

    /// With `metrics`, each `wait` that returns counts one wake, however
    /// many signals it answers: one with two reasons already pending, and
    /// one parked until a signal.
    #[cfg(feature = "metrics")]
    #[test]
    fn each_wait_that_returns_counts_one_wake() {
        let wake = WakeSlot::new();
        assert_eq!(wake.wakes(), 0);
        wake.signal(WakeReason::PAINT);
        wake.signal(WakeReason::REBUILD);
        assert_eq!(wake.wakes(), 0, "a signal is not a wake");
        wake.wait();
        assert_eq!(wake.wakes(), 1);
        assert!(wake.take().contains(WakeReason::PAINT));
        let signaller = Arc::clone(&wake);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            signaller.signal(WakeReason::LAYOUT);
        });
        wake.wait();
        thread.join().expect("the signaller");
        assert_eq!(wake.wakes(), 2);
    }

    #[test]
    fn the_new_bits_are_distinct_and_request_no_lane() {
        let all = [
            WakeReason::LINK,
            WakeReason::DEADLINE,
            WakeReason::PAINT,
            WakeReason::LAYOUT,
            WakeReason::REBUILD,
            WakeReason::FILLING,
            WakeReason::WAITING,
            WakeReason::EVENT,
            WakeReason::SHUTDOWN,
        ];
        for (index, a) in all.iter().enumerate() {
            assert_eq!(a.0 & (1 << 31), 0, "{a:?} takes the reserved bit 31");
            for b in &all[index + 1..] {
                assert!(!a.contains(*b) && !b.contains(*a), "{a:?} overlaps {b:?}");
            }
        }
        for bit in [
            WakeReason::FILLING,
            WakeReason::WAITING,
            WakeReason::EVENT,
            WakeReason::SHUTDOWN,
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
}
