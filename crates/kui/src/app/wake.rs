//! `WakeSlot`: the one wake transport into a window's frame loop (KUI v2 V1).
//!
//! Everything that needs the window task to run sets a [`WakeReason`] bit and
//! notifies one tokio [`Notify`]:
//! - the scheduler binding, on a lane request's clear-to-pending edge (a
//!   lane bit), on registration changes (except additions covered by the
//!   current frame), or on a dirty-registry edge
//!   (`STATE`), and on a cancelled callback's coalesced maintenance edge
//!   (`RECLAIM`, which carries no render demand);
//! - the link thread, on every link tick ([`LinkSink::tick`]) and armed
//!   deadline ([`LinkSink::deadline`], which keeps the deadline's instant);
//! - the render thread, on a transient present skip (`RETRY`), and with
//!   present-path on every presented frame (`PRESENTED`).
//!
//! Bits coalesce, so a burst of requests costs one wake, and only a signal
//! that sets a new bit notifies. `wait` returns at once while any bit is
//! pending; otherwise it awaits the notify, whose stored permit makes a
//! signal between the check and the await impossible to lose. A signal
//! raised while the task is not parked leaves such a permit behind; `wait`
//! re-checks the bits after every notification, so it absorbs that permit
//! and returns only when a reason is pending: no empty iterations. The
//! window task drains the bits with `take` at the top of each iteration.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_frame::{FrameDemand, Lane, LinkSink, LinkTick, Presented};
use parking_lot::Mutex;
use tokio::sync::Notify;

/// Why a window's frame loop was woken. A set of bits.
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
    /// Presented feedback is waiting in [`WakeSlot::take_presented`].
    pub const PRESENTED: Self = Self(1 << 2);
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

/// A window's wake slot: reason bits, the newest link tick, the last
/// deadline to come due, the newest presented feedback and the render
/// thread's last render cost.
#[derive(Debug)]
pub struct WakeSlot {
    reasons: AtomicU32,
    link: Mutex<Option<LinkTick>>,
    deadline: Mutex<Option<Instant>>,
    presented: Mutex<Option<Presented>>,
    render_cost_ns: AtomicU64,
    notify: Notify,
    /// `notify_one` calls, for tests.
    #[cfg(test)]
    notifies: std::sync::atomic::AtomicUsize,
}

impl WakeSlot {
    /// An empty slot.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            reasons: AtomicU32::new(0),
            link: Mutex::new(None),
            deadline: Mutex::new(None),
            presented: Mutex::new(None),
            render_cost_ns: AtomicU64::new(0),
            notify: Notify::new(),
            #[cfg(test)]
            notifies: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// Set `reason` and wake the window task. Safe from any thread; never
    /// awaits.
    ///
    /// A signal whose bits were all pending skips the notify. That is safe:
    /// only `signal` sets bits, so the signal that set them notifies after
    /// its own `fetch_or`, and they stay set until the window task takes
    /// them. A waiter that saw no bit is therefore notified by that setter,
    /// and one that sees a bit returns without waiting.
    pub fn signal(&self, reason: WakeReason) {
        let prev = self.reasons.fetch_or(reason.0, Ordering::AcqRel);
        if prev & reason.0 == reason.0 {
            return;
        }
        #[cfg(test)]
        self.notifies.fetch_add(1, Ordering::Relaxed);
        self.notify.notify_one();
    }

    /// Wait until a reason is pending. Returns at once when one already is.
    /// A notify permit left by a signal that found no waiter is absorbed:
    /// `wait` returns only when a reason is pending.
    pub async fn wait(&self) {
        while self.reasons.load(Ordering::Acquire) == 0 {
            self.notify.notified().await;
        }
    }

    /// Drain the pending reasons.
    pub fn take(&self) -> WakeReason {
        WakeReason(self.reasons.swap(0, Ordering::AcqRel))
    }

    /// The newest link tick since the last call, if any.
    pub fn take_link(&self) -> Option<LinkTick> {
        self.link.lock().take()
    }

    /// The instant of the last deadline to come due since the last call, if
    /// any. The window task clears the deadline it armed only when this
    /// matches it: an earlier deadline that came due before a re-arm
    /// replaced it leaves the new one armed. Only the window task reads it.
    pub(crate) fn take_deadline(&self) -> Option<Instant> {
        self.deadline.lock().take()
    }

    /// Presented feedback from the render thread (present-path).
    pub fn presented(&self, presented: Presented) {
        *self.presented.lock() = Some(presented);
        self.signal(WakeReason::PRESENTED);
    }

    /// The newest presented feedback since the last call, if any.
    pub fn take_presented(&self) -> Option<Presented> {
        self.presented.lock().take()
    }

    /// The render thread's dequeue→present-return time for its last
    /// submitted frame. It does not wake the window.
    pub fn note_render_cost(&self, cost: Duration) {
        let nanos = u64::try_from(cost.as_nanos()).unwrap_or(u64::MAX).max(1);
        self.render_cost_ns.store(nanos, Ordering::Relaxed);
    }

    /// The last [`Self::note_render_cost`], if any.
    pub fn render_cost(&self) -> Option<Duration> {
        let nanos = self.render_cost_ns.load(Ordering::Relaxed);
        (nanos != 0).then(|| Duration::from_nanos(nanos))
    }
}

impl LinkSink for WakeSlot {
    fn tick(&self, tick: LinkTick) {
        *self.link.lock() = Some(tick);
        self.signal(WakeReason::LINK);
    }

    fn deadline(&self, at: Instant) {
        *self.deadline.lock() = Some(at);
        self.signal(WakeReason::DEADLINE);
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Waker};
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

    /// A signal whose bits are all pending skips the notify: the signal
    /// that set them notified after its own `fetch_or`, and the bits stay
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
        });
        wake.tick(LinkTick {
            timestamp: now + period,
            target: now + period * 2,
            period,
        });
        assert!(wake.take().contains(WakeReason::LINK));
        assert_eq!(
            wake.take_link().map(|tick| tick.timestamp),
            Some(now + period)
        );
        assert!(wake.take_link().is_none());
    }

    #[test]
    fn deadlines_and_presents_set_their_reasons() {
        let wake = WakeSlot::new();
        let now = Instant::now();
        wake.deadline(now);
        wake.presented(Presented {
            frame_id: 7,
            at: now,
            exact: false,
        });
        let taken = wake.take();
        assert!(taken.contains(WakeReason::DEADLINE) && taken.contains(WakeReason::PRESENTED));
        assert_eq!(
            wake.take_presented().map(|presented| presented.frame_id),
            Some(7)
        );
        assert!(wake.take_presented().is_none(), "take_presented drains");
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
    fn render_cost_round_trips() {
        let wake = WakeSlot::new();
        assert_eq!(wake.render_cost(), None);
        wake.note_render_cost(Duration::from_micros(630));
        assert_eq!(wake.render_cost(), Some(Duration::from_micros(630)));
        wake.note_render_cost(Duration::ZERO);
        assert_eq!(
            wake.render_cost(),
            Some(Duration::from_nanos(1)),
            "a zero cost still reads as noted"
        );
    }

    #[test]
    fn a_pending_signal_never_parks_the_waiter() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let wake = WakeSlot::new();
        wake.signal(WakeReason::RETRY);
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), wake.wait())
                .await
                .expect("a pending signal must not park");
        });
    }

    #[test]
    fn a_pending_signal_satisfies_every_wait_until_taken() {
        let wake = WakeSlot::new();
        let mut cx = Context::from_waker(Waker::noop());
        wake.signal(WakeReason::PAINT);
        assert!(pin!(wake.wait()).poll(&mut cx).is_ready());
        assert!(
            pin!(wake.wait()).poll(&mut cx).is_ready(),
            "the bit, not the notify permit, is what satisfies a wait"
        );
    }

    #[test]
    fn a_leftover_permit_never_returns_an_empty_wait() {
        let wake = WakeSlot::new();
        let mut cx = Context::from_waker(Waker::noop());
        // No waiter is registered, so the notify stores a permit that the
        // fast path leaves behind.
        wake.signal(WakeReason::PAINT);
        assert!(pin!(wake.wait()).poll(&mut cx).is_ready());
        assert!(wake.take().contains(WakeReason::PAINT));
        let mut waiting = pin!(wake.wait());
        assert!(
            waiting.as_mut().poll(&mut cx).is_pending(),
            "a wait with no reason pending must park, whatever permit is left"
        );
        wake.signal(WakeReason::LAYOUT);
        assert!(waiting.as_mut().poll(&mut cx).is_ready());
        assert!(wake.take().contains(WakeReason::LAYOUT));
    }

    #[test]
    fn a_signal_from_another_thread_wakes_a_parked_waiter() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let wake = WakeSlot::new();
        let signaller = Arc::clone(&wake);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            signaller.signal(WakeReason::PAINT);
        });
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), wake.wait())
                .await
                .expect("the signal must wake the waiter");
        });
        thread.join().expect("signaller");
        assert!(wake.take().contains(WakeReason::PAINT));
    }
}
