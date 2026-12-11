//! The inbox: ordered feed events, drained whole once a frame (S2).
//!
//! A simple blocking queue, not a lock-free one (ADR-049, "Other rulings
//! adopted with the plan"): the state-model proof drained bursts of
//! thousands of ticks through a mutex ring with nothing dropped and 1 visit
//! per tick, and that was ruled enough.
//!
//! - **Ordered.** Events are applied in the order they were pushed (per
//!   producer, with several).
//! - **One wake per burst.** The first push after a drain sets the inbox's
//!   bit in the window's [`Changes`]; later pushes write no atomic (each
//!   reads one: whether the UI end waits for the lock).
//! - **Drained whole.** The UI thread swaps the producers' buffer for its
//!   own under the lock (O(1)), then applies events outside it, so a
//!   producer never waits on the UI thread's work.
//! - **Pooled payloads.** Both buffers keep their slots: a push moves its
//!   event into a slot and gets the slot's last, applied event back, whose
//!   buffers [`InboxTx::push_with`] fills again. A steady burst allocates
//!   nothing, and the UI thread never frees a payload.
//! - **Merged at every push** (ADR-054 D1, D6). With a folding [`Merge`]
//!   ([`Tail`], or a type of the caller's), every push first offers its
//!   event to the fold with the newest event waiting in the producers'
//!   buffer, full or not; the fold takes it in (latest values win) or
//!   refuses, and the event takes a slot. Merges fold into the tail only,
//!   so order is kept, and the policy (which events merge) is the fold's:
//!   the inbox only offers. **The fold runs under the inbox's lock**,
//!   which a drain's swap also takes, so it must be O(1): a field copy and
//!   a flag OR, never an allocation, a loop over a payload or a call that
//!   blocks. The merge is a type parameter of the producers' end
//!   ([`InboxTx<T, M>`]), so an inbox that never merges ([`Never`], the
//!   default) has no offer in its push at all.
//! - **Push pages, not tight loops of events** (F-128). A producer that
//!   pushes as fast as it can (a backfill or a replay decoded flat out)
//!   holds the lock most of the time. When the scheduler takes it off its
//!   CPU inside the lock, the drain waits for it: up to 20 ms measured, with
//!   the UI thread above the producer's priority. Producers paced by their
//!   feed never stalled it (six at 2,000 pushes a second each, under load:
//!   3 µs at most). Send bulk data as one event holding a pooled buffer
//!   (ADR-054 D6: snapshots, revises, pages; see "Pooled payloads"), and
//!   keyed state through a [`crate::latest_map::LatestMap`].
//! - **Full.** A full buffer holds `capacity` events. A push into it whose
//!   event the merge refuses waits for the next drain ([`InboxTx::push`]),
//!   or comes back at once with [`TryPushError::Full`]
//!   ([`InboxTx::try_push`]); an async producer then waits without a
//!   thread through [`InboxTx::poll_space`], whose waker the next drain
//!   wakes. No event is ever dropped.
//! - **Feed wakes.** Past the lock, the first push since the last drain
//!   calls the window's feed waker ([`Changes::with_feed`]) with
//!   [`Feed::Waiting`], and the push that fills the producers' buffer to
//!   half its capacity (rounded up) with [`Feed::Filling`] instead. A merge
//!   adds no event, and a full buffer has passed half, so that is once a
//!   buffer. A covered window ingests on the first at most at 4 Hz, and on
//!   the second at once, so its producers do not wait; a visible window's
//!   frames drain anyway, and its waker ignores both.
//! - **Ingest budget.** [`Inbox::drain`] stops at its [`Budget`]; what is
//!   left is applied first by the next drain, and the inbox marks itself
//!   changed so that drain happens. A timed budget ([`Budget::until`])
//!   reads the clock every [`Budget::CLOCK_EVERY`] (16) events, so it
//!   overruns its deadline by up to 16 events: an inbox of snapshot pages,
//!   where one event is a large apply, uses [`Budget::events`].
//! - **Owned by a state.** A window's frame drains each inbox a state
//!   owns (`phase::Lease::own_inbox`) in its ingest, within the window's
//!   `Config::ingest`, each frame starting past the inbox that went first
//!   in the last frame with two or more due. Removing the state drops its
//!   inboxes.
//! - **Closed by its drop.** Dropping the UI thread's end closes the
//!   inbox: a later push gets its event back ([`Closed`]), a producer
//!   waiting for space (parked, or through its waker) is woken, and the
//!   inbox's id is freed at once, whatever producers still hold. A push
//!   that was already past the closed check may still mark the freed id:
//!   one spurious change, which a [`CellId`] allows.
//! - **The UI end lends its priority and goes first** (F-798a). The lock
//!   is a `kui_sync::Lock`: on Apple targets an `os_unfair_lock`, so a
//!   drain blocked on it lends the producer holding it its priority (std's
//!   mutex there lends none while its owner hint is unwritten). The lock
//!   is not fair (a producer that lets it go would take it straight back),
//!   so the UI end counts itself in while it blocks, and a push stands
//!   aside before the lock while it is counted: the UI end waits for the
//!   push in hand of each producer that passed its check, not for a run of
//!   pushes. Rows, not time: a holder preempted inside its push adds its
//!   scheduling delay, shortened by the priority lent it. A blocking push
//!   parks its thread on a full buffer, off the lock; only
//!   [`InboxTx::try_push`] and [`InboxTx::try_push_with`] may push from
//!   the UI thread.
//!
//! Keys that interleave (a table's rows, a chart's series, written
//! in turn) never meet at the tail, so a tail merge never catches them:
//! those go through a [`crate::latest_map::LatestMap`].

use std::task::{Context, Poll, Waker};
use std::time::Instant;

use kui_types::FramePath;

use crate::cells::sync::{
    Arc, AtomicBool, AtomicU64, Lock, LockGuard, Ordering, Thread, current, park, yield_now,
};
use crate::cells::{CellId, Changes, Feed, Mark};

/// How a push folds into the newest waiting event: the producers' end's
/// type parameter ([`InboxTx<T, M>`]), so the choice costs a push nothing
/// at run time.
///
/// [`Never`] takes no fold. [`Tail`] calls a fn pointer; a type of the
/// caller's (a unit struct whose `fold` is the policy) lets the compiler
/// inline it into the push.
pub trait Merge<T>: Copy + Send + Sync {
    /// Whether a push offers its event to the tail at all. When false, the
    /// push has neither the offer nor its closed check, and [`Self::fold`]
    /// is never called.
    const FOLDS: bool;

    /// Offered every push's event `new`, with `tail` the newest event
    /// waiting in the producers' buffer (when one waits: a drain takes them
    /// all): either fold `new` into `tail` and return true (an update
    /// replacing the last update of the same bar, latest values winning and
    /// flags OR'd; a snapshot page replacing the last page), or return
    /// false and leave both as they were, and the event takes a slot.
    /// Whatever a fold leaves in `new` goes back to the producer for reuse.
    ///
    /// Runs under the inbox's lock, which the drain's swap takes too: it
    /// must be O(1) (see the module doc).
    fn fold(self, tail: &mut T, new: &mut T) -> bool;
}

/// Never merge: every event takes a slot of its own. The default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Never;

impl<T> Merge<T> for Never {
    const FOLDS: bool = false;

    fn fold(self, _tail: &mut T, _new: &mut T) -> bool {
        false
    }
}

// The default merge compiles its push's offer out.
const _: () = assert!(!<Never as Merge<()>>::FOLDS);

/// Merge through a fn: `Tail(fold)` folds as [`Merge::fold`] says, through
/// one indirect call a push.
pub struct Tail<T>(pub fn(tail: &mut T, new: &mut T) -> bool);

impl<T> Clone for Tail<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Tail<T> {}

impl<T> std::fmt::Debug for Tail<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tail(..)")
    }
}

impl<T> Merge<T> for Tail<T> {
    const FOLDS: bool = true;

    fn fold(self, tail: &mut T, new: &mut T) -> bool {
        (self.0)(tail, new)
    }
}

/// Async producers that may wait at once before a registration allocates
/// (under the inbox's lock): each waker list starts with this capacity.
const WAITERS: usize = 4;

/// The inbox (or the latest map) was dropped: the event comes back.
#[derive(Debug, PartialEq, Eq)]
pub struct Closed<T>(pub T);

impl<T> std::fmt::Display for Closed<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the window's end was dropped")
    }
}

impl<T: std::fmt::Debug> std::error::Error for Closed<T> {}

/// Why a [`InboxTx::try_push`] did not land: the event comes back.
#[derive(Debug, PartialEq, Eq)]
pub enum TryPushError<T> {
    /// The inbox is full and the merge refused the event: wait for space
    /// ([`InboxTx::poll_space`]) and push again.
    Full(T),
    /// The inbox was dropped.
    Closed(T),
}

impl<T> std::fmt::Display for TryPushError<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Full(_) => "the inbox is full",
            Self::Closed(_) => "the inbox was dropped",
        })
    }
}

impl<T: std::fmt::Debug> std::error::Error for TryPushError<T> {}

/// How much one drain may apply.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    events: usize,
    until: Option<Instant>,
}

impl Budget {
    /// No limit.
    pub const UNLIMITED: Self = Self {
        events: usize::MAX,
        until: None,
    };

    /// At most `events` events.
    #[must_use]
    pub const fn events(events: usize) -> Self {
        Self {
            events,
            until: None,
        }
    }

    /// Events until `deadline`, read every [`Self::CLOCK_EVERY`] events,
    /// so a drain applies at least that many.
    #[must_use]
    pub const fn until(deadline: Instant) -> Self {
        Self {
            events: usize::MAX,
            until: Some(deadline),
        }
    }

    /// How many events a timed drain applies between clock reads, and so
    /// the most it overruns its deadline by.
    pub const CLOCK_EVERY: usize = 16;

    /// What is left of this budget after `applied` events.
    pub(crate) const fn after(self, applied: usize) -> Self {
        Self {
            events: self.events.saturating_sub(applied),
            until: self.until,
        }
    }

    /// The most events this budget allows ([`usize::MAX`] for a timed or
    /// unlimited one): a drain that copies before it applies copies no
    /// more.
    pub(crate) const fn event_cap(&self) -> usize {
        self.events
    }

    pub(crate) fn spent(&self, applied: usize) -> bool {
        applied >= self.events
            || self.until.is_some_and(|deadline| {
                applied > 0
                    && applied.is_multiple_of(Self::CLOCK_EVERY)
                    && Instant::now() >= deadline
            })
    }
}

/// What one drain did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drained {
    /// Events applied (a latest map's keys).
    pub applied: usize,
    /// Events the budget left for the next drain: taken and not applied,
    /// or still in the producers' buffer when the budget was spent before
    /// the drain took it (a latest map's dirty keys; a row table's owed
    /// slots, as `RowFeed::drain` says).
    pub left: usize,
}

/// One buffer: `slots[..len]` are events; the slots past `len` keep old
/// events' payloads for reuse.
struct Buffer<T> {
    slots: Vec<T>,
    len: usize,
}

impl<T> Buffer<T> {
    fn new(capacity: usize) -> Self {
        Self {
            slots: Vec::with_capacity(capacity),
            len: 0,
        }
    }

    /// Append `event`; returns the old payload its slot held, if any.
    fn put(&mut self, event: T) -> Option<T> {
        let old = if self.len < self.slots.len() {
            Some(std::mem::replace(&mut self.slots[self.len], event))
        } else {
            self.slots.push(event);
            None
        };
        self.len += 1;
        old
    }
}

struct Queue<T> {
    fill: Buffer<T>,
    /// The inbox's bit was set since the last drain.
    marked: bool,
    closed: bool,
    /// The bound below which a push puts with no other check: one short of
    /// half until the put that fills the buffer to half (the feed waker's
    /// `Filling`), then the capacity, and 0 once the inbox is closed. So
    /// one compare checks the close, a free slot and the half fill; each
    /// drain sets it back to one short of half.
    room: usize,
    /// The wakers of async producers waiting for space
    /// ([`InboxTx::poll_space`]), woken by the next drain or the close.
    wakers: Vec<Waker>,
    /// The threads of blocking producers parked on a full buffer
    /// ([`InboxTx::push`]), unparked by the next drain or the close.
    parked: Vec<Thread>,
    /// Moved by each drain's swap and by the close: a parked producer
    /// waits for it to move, so a wake it slept through is never lost and
    /// a spurious one only parks it again.
    space_epoch: u64,
}

struct Shared<T> {
    /// A [`Lock`]: the UI thread's drain takes it, and a producer at a
    /// lower priority that holds it gets the UI thread's priority while it
    /// does (F-798a; std's pthread mutex lends none while its owner hint is
    /// unwritten). It has no condition variable: blocking producers park.
    queue: Lock<Queue<T>>,
    /// `Queue::closed`, mirrored for the lock-free reads
    /// ([`InboxTx::is_closed`], `Debug`). Stored under the lock at the
    /// close, after which it never changes.
    closed: AtomicBool,
    /// The UI end's calls blocked on the lock ([`Shared::lock_ui`]): a
    /// push stands aside before the lock while it is not zero. A count,
    /// and a hint only (the lock orders the data): a stale read lets one
    /// more push in.
    ui_waiting: AtomicU64,
    /// How many times the UI end found the lock held and counted in (the
    /// unit tests).
    #[cfg(all(test, not(loom)))]
    ui_counted: std::sync::atomic::AtomicUsize,
    capacity: usize,
    /// Half the capacity, rounded up: the fill that calls the feed waker
    /// with `Filling`.
    half: usize,
    /// The window's change set and the inbox's id there, for the
    /// producers' marks. The id's lifetime is the UI end's [`Mark`].
    changes: Changes,
    id: CellId,
}

impl<T> Shared<T> {
    /// A producer's lock: first stand aside while the UI end waits for it,
    /// since the lock is not fair and a producer between two pushes would
    /// take it straight back. The spin has no cap: the UI end counts itself
    /// out once it has the lock, which its holder lets go after one push,
    /// and nothing panics between its count's in and out.
    fn lock(&self) -> LockGuard<'_, Queue<T>> {
        while self.ui_waiting.load(Ordering::Acquire) != 0 {
            yield_now();
        }
        self.queue.lock()
    }

    /// The UI end's lock: a `try_lock` first, and only if the lock is held
    /// counted in while it blocks. Uncontended, it costs a `try_lock`.
    fn lock_ui(&self) -> LockGuard<'_, Queue<T>> {
        if let Some(queue) = self.queue.try_lock() {
            return queue;
        }
        #[cfg(all(test, not(loom)))]
        self.ui_counted.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting::count_in(&self.ui_waiting);
        self.queue.lock()
    }
}

/// The UI end counted in while it blocks on the lock, and out again as
/// it drops.
struct Waiting<'a>(&'a AtomicU64);

impl<'a> Waiting<'a> {
    fn count_in(count: &'a AtomicU64) -> Self {
        count.fetch_add(1, Ordering::Release);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// The UI thread's end of an inbox. Its drop closes the inbox and frees
/// its id.
pub struct Inbox<T> {
    shared: Arc<Shared<T>>,
    /// The buffer the last drain took; `taken.slots[next..taken.len]` wait.
    taken: Buffer<T>,
    next: usize,
    /// The waiting producers' wakers a drain took, woken past the lock;
    /// swapped with the queue's list so neither allocates once grown.
    woken: Vec<Waker>,
    /// The parked producers' threads a drain took, unparked past the lock;
    /// swapped as `woken` is.
    unparked: Vec<Thread>,
    /// The inbox's bit, freed with this end.
    mark: Mark,
}

/// A producer's end of an inbox, merging by `M`. Clones push into the
/// same inbox.
pub struct InboxTx<T, M = Never> {
    shared: Arc<Shared<T>>,
    merge: M,
    /// The payload the last [`Self::push_with`] got back, filled next.
    spare: Option<T>,
}

impl<T: Send> Inbox<T> {
    /// An inbox of `capacity` events with its bit in `changes`, and its
    /// first producer.
    ///
    /// # Panics
    ///
    /// If `capacity` is 0.
    pub fn new<M: Merge<T>>(changes: &Changes, capacity: usize, merge: M) -> (Self, InboxTx<T, M>) {
        assert!(capacity > 0, "an inbox holds at least one event");
        let mark = changes.register();
        let half = capacity.div_ceil(2);
        let shared = Arc::new(Shared {
            queue: Lock::new(Queue {
                fill: Buffer::new(capacity),
                marked: false,
                closed: false,
                room: half - 1,
                wakers: Vec::with_capacity(WAITERS),
                parked: Vec::with_capacity(WAITERS),
                space_epoch: 0,
            }),
            closed: AtomicBool::new(false),
            ui_waiting: AtomicU64::new(0),
            #[cfg(all(test, not(loom)))]
            ui_counted: std::sync::atomic::AtomicUsize::new(0),
            capacity,
            half,
            changes: changes.clone(),
            id: mark.id(),
        });
        let tx = InboxTx {
            shared: Arc::clone(&shared),
            merge,
            spare: None,
        };
        let inbox = Self {
            shared,
            taken: Buffer::new(capacity),
            next: 0,
            woken: Vec::with_capacity(WAITERS),
            unparked: Vec::with_capacity(WAITERS),
            mark,
        };
        (inbox, tx)
    }

    /// The inbox's bit in its window's [`Changes`].
    #[must_use]
    pub fn id(&self) -> CellId {
        self.mark.id()
    }

    /// Whether its bit is in `changes`.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn is_in(&self, changes: &Changes) -> bool {
        self.mark.is_in(changes)
    }

    /// Apply waiting events in order, within `budget`: first those an
    /// earlier drain left, then the producers' whole buffer, taken once.
    /// `apply` gets each event in place; its payload stays in the inbox for
    /// reuse. When events are left, the inbox marks itself changed, so the
    /// next frame drains again.
    ///
    /// A budget spent before the producers' buffer is taken leaves it
    /// with them: its tail still takes merges, and a full inbox still
    /// holds its producers back (no wake for space nothing will apply).
    pub fn drain(&mut self, budget: Budget, mut apply: impl FnMut(&mut T)) -> Drained {
        let mut swapped = false;
        let mut applied = 0;
        loop {
            if self.next == self.taken.len {
                if swapped {
                    break;
                }
                if budget.spent(applied) {
                    let waiting = self.shared.lock_ui().fill.len;
                    if waiting > 0 {
                        self.mark.set();
                    }
                    return Drained {
                        applied,
                        left: waiting,
                    };
                }
                self.swap();
                swapped = true;
                if self.taken.len == 0 {
                    break;
                }
            }
            if budget.spent(applied) {
                break;
            }
            apply(&mut self.taken.slots[self.next]);
            self.next += 1;
            applied += 1;
        }
        let left = self.taken.len - self.next;
        if left > 0 {
            self.mark.set();
        }
        Drained { applied, left }
    }

    /// Take the producers' buffer whole, giving them this one (applied),
    /// and wake the producers waiting for space.
    ///
    /// The waiting producers add two checks to it, under the lock it holds
    /// anyway: whether a waker waits and whether a thread is parked (a
    /// length load and a branch each), plus the space epoch's add. Only
    /// when one waits (the buffer was full) does it swap that list with
    /// its own (three words) and, past the lock, wake or unpark each.
    fn swap(&mut self) {
        self.taken.len = 0;
        self.next = 0;
        let mut queue = self.shared.lock_ui();
        std::mem::swap(&mut queue.fill, &mut self.taken);
        queue.marked = false;
        queue.room = self.shared.half - 1;
        queue.space_epoch = queue.space_epoch.wrapping_add(1);
        let wake = !queue.wakers.is_empty();
        if wake {
            std::mem::swap(&mut queue.wakers, &mut self.woken);
        }
        let unpark = !queue.parked.is_empty();
        if unpark {
            std::mem::swap(&mut queue.parked, &mut self.unparked);
        }
        drop(queue);
        if unpark {
            for thread in self.unparked.drain(..) {
                thread.unpark();
            }
        }
        if wake {
            for waker in self.woken.drain(..) {
                waker.wake();
            }
        }
    }
}

impl<T> Drop for Inbox<T> {
    /// Close the inbox, wake the producers waiting on it (blocked or
    /// async), then (with the fields) free its id.
    fn drop(&mut self) {
        let (parked, wakers) = {
            let mut queue = self.shared.lock_ui();
            queue.closed = true;
            self.shared.closed.store(true, Ordering::Release);
            queue.room = 0;
            queue.space_epoch = queue.space_epoch.wrapping_add(1);
            (
                std::mem::take(&mut queue.parked),
                std::mem::take(&mut queue.wakers),
            )
        };
        for thread in parked {
            thread.unpark();
        }
        for waker in wakers {
            waker.wake();
        }
    }
}

impl<T: Send, M: Merge<T>> InboxTx<T, M> {
    /// Whether the inbox has closed (its owner dropped it): a push now
    /// returns its event. One atomic load, no lock; it can turn true just
    /// after a false read, never back.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    /// Push `event`, first offering it to the merge. The payload it
    /// displaces from its slot (an event the UI thread applied earlier, or
    /// what a merge left) is dropped here, on this thread. Waits while the
    /// inbox is full, unless the merge folds the event in: a stated bound
    /// of `capacity` events waiting, plus those the UI thread has taken and
    /// not applied.
    ///
    /// Push from producer threads only: a push from the UI thread into a
    /// full inbox waits for a drain only that thread can run, for ever, so
    /// a debug build stops a `push` from a thread marked
    /// [`FramePath::Ui`]. [`Self::try_push`] and [`Self::try_push_with`],
    /// which never wait, are the only pushes for the UI thread; an async
    /// producer uses them too.
    ///
    /// A waiting producer parks its thread (no condition variable: the
    /// inbox's lock is a `kui_sync::Lock`, which has none) until a drain or
    /// the close moves the inbox's space epoch. So a push may use up the
    /// thread's park token or leave one: a caller's own `park` loop must
    /// check its condition again, as any must.
    pub fn push(&self, event: T) -> Result<(), Closed<T>> {
        debug_assert_ne!(
            FramePath::current(),
            Some(FramePath::Ui),
            "a blocking push on the UI thread can wait for ever: use try_push"
        );
        match self.send(event, true) {
            Ok(_) => Ok(()),
            Err(TryPushError::Closed(event)) => Err(Closed(event)),
            Err(TryPushError::Full(_)) => unreachable!("a push that waits is never refused"),
        }
    }

    /// Push `event` without waiting: as [`Self::push`], but a full inbox
    /// whose merge refuses the event gives it back at once
    /// ([`TryPushError::Full`]). To wait for space without a thread, poll
    /// [`Self::poll_space`] (in a task, `std::future::poll_fn(|cx|
    /// tx.poll_space(cx)).await`) and push again.
    pub fn try_push(&self, event: T) -> Result<(), TryPushError<T>> {
        self.send(event, false).map(drop)
    }

    /// Whether a push would find space, registering `cx`'s waker when it
    /// would not: the next drain wakes it (or the inbox's drop, after which
    /// this returns `Ready(Err(Closed))`). Ready means a slot was free at
    /// the call; another producer may take it first, so push with
    /// [`Self::try_push`] and poll again on `Full`.
    ///
    /// Call it only after a `Full`: it looks at the space alone, so
    /// `Pending` does not mean a push would fail (a merge may still take
    /// the event into the tail). Push first, as `poll_ready`-style code
    /// would not.
    ///
    /// The waker is woken on the UI thread, past the inbox's lock, during
    /// the frame's drain: it must not block. A tokio waker called from
    /// outside its runtime takes the runtime's injection lock and may
    /// unpark a worker (a syscall); that cost falls on the frame after a
    /// full inbox, and on no other.
    ///
    /// A task polling twice before a drain registers once
    /// ([`Waker::will_wake`], best effort: an executor that makes a new
    /// waker each poll registers each time). The list empties at each
    /// drain, so its length is bounded by the distinct wakers registered
    /// between two drains, not by the producers. A waker whose task has
    /// gone is woken at the next drain, harmlessly. Past four waiting at
    /// once, a registration grows the list (an allocation, under the
    /// lock).
    pub fn poll_space(&self, cx: &mut Context<'_>) -> Poll<Result<(), Closed<()>>> {
        let mut queue = self.shared.lock();
        if queue.closed {
            return Poll::Ready(Err(Closed(())));
        }
        if queue.fill.len < self.shared.capacity {
            return Poll::Ready(Ok(()));
        }
        if !queue.wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
            queue.wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }

    /// Push an event filled in place: `fill` gets the payload an earlier
    /// push got back (an applied event, or what a merge left in the new
    /// event, buffers intact) or `T::default()`.
    /// A steady stream of pushes allocates nothing once payloads have
    /// reached their working size. It waits as [`Self::push`] does, so it
    /// too is for producer threads only.
    pub fn push_with(&mut self, fill: impl FnOnce(&mut T)) -> Result<(), Closed<()>>
    where
        T: Default,
    {
        debug_assert_ne!(
            FramePath::current(),
            Some(FramePath::Ui),
            "a blocking push on the UI thread can wait for ever: use try_push_with"
        );
        self.fill_and_send(fill, true).map_err(|_| Closed(()))
    }

    /// [`Self::push_with`] without waiting. On [`TryPushError::Full`] (or
    /// `Closed`) the filled event stays the producer's spare, so the next
    /// `*_with` call's `fill` gets it as filled: `try_push_with(|_| {})`
    /// pushes it again unchanged (`fill` is `FnOnce`, so the retry is a new
    /// closure), and a fill that sets every field it uses (as any fill
    /// must, since it is otherwise handed an applied event) may simply run
    /// again. The producer still owes the refused event: a later call with
    /// another fill overwrites it.
    pub fn try_push_with(&mut self, fill: impl FnOnce(&mut T)) -> Result<(), TryPushError<()>>
    where
        T: Default,
    {
        self.fill_and_send(fill, false)
    }

    fn fill_and_send(
        &mut self,
        fill: impl FnOnce(&mut T),
        wait: bool,
    ) -> Result<(), TryPushError<()>>
    where
        T: Default,
    {
        let mut event = self.spare.take().unwrap_or_default();
        fill(&mut event);
        match self.send(event, wait) {
            Ok(spare) => {
                self.spare = spare;
                Ok(())
            }
            Err(TryPushError::Full(event)) => {
                self.spare = Some(event);
                Err(TryPushError::Full(()))
            }
            Err(TryPushError::Closed(event)) => {
                self.spare = Some(event);
                Err(TryPushError::Closed(()))
            }
        }
    }

    /// Push `event`, offering it to the merge first; returns the payload
    /// it displaced. A full inbox waits for a drain when `wait`, and is
    /// refused otherwise. Past the lock, the first push since the last
    /// drain calls the feed waker with `Waiting`, and the push that fills
    /// the buffer to half with `Filling` instead.
    fn send(&self, mut event: T, wait: bool) -> Result<Option<T>, TryPushError<T>> {
        let shared = &*self.shared;
        let mut queue = shared.lock();
        loop {
            // A merging inbox offers the event to its tail first (after a
            // wait the tail may be a newer event: offered again), once it
            // knows the inbox is open. A constant: `Never` compiles it out.
            if M::FOLDS {
                if queue.closed {
                    return Err(TryPushError::Closed(event));
                }
                if let Some(tail) = queue.fill.len.checked_sub(1)
                    && self.merge.fold(&mut queue.fill.slots[tail], &mut event)
                {
                    return Ok(self.sent(queue, Some(event), false));
                }
            }
            // One compare: a free slot in an open inbox, short of half.
            if queue.fill.len < queue.room {
                let displaced = queue.fill.put(event);
                return Ok(self.sent(queue, displaced, false));
            }
            if queue.closed {
                return Err(TryPushError::Closed(event));
            }
            if queue.fill.len < shared.capacity {
                // The put that fills the buffer to half; later puts take
                // the compare above until the next drain.
                let displaced = queue.fill.put(event);
                debug_assert_eq!(queue.fill.len, shared.half, "only the half put gets here");
                queue.room = shared.capacity;
                return Ok(self.sent(queue, displaced, true));
            }
            if !wait {
                return Err(TryPushError::Full(event));
            }
            // Full: park until a drain or the close moves the epoch. The
            // thread is listed under the lock, so the next swap or close
            // unparks it; an unpark that comes before the park is kept by
            // the thread's token, and a spurious wake finds the epoch
            // unmoved and parks again (still listed). The listing is the
            // full path's only cost under the lock: an `Arc` count (and,
            // on a thread std did not start, its handle's first
            // allocation), and past four parked at once the list grows.
            let epoch = queue.space_epoch;
            queue.parked.push(current());
            drop(queue);
            queue = loop {
                park();
                let queue = shared.lock();
                if queue.space_epoch != epoch {
                    break queue;
                }
            };
        }
    }

    /// A push's end, past its put or fold: the first push since the last
    /// drain marks the inbox, then the feed waker hears `Filling` for the
    /// put that filled the buffer to half, else `Waiting` for the first
    /// push. Returns `displaced`. Always inline: the plain put passes a
    /// constant `half`, so its path keeps no branch for it.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn sent(
        &self,
        mut queue: LockGuard<'_, Queue<T>>,
        displaced: Option<T>,
        half: bool,
    ) -> Option<T> {
        let shared = &*self.shared;
        let first = !std::mem::replace(&mut queue.marked, true);
        drop(queue);
        if first {
            // Past the lock, the UI end may have closed the inbox and
            // freed the id: a spurious change at most.
            shared.changes.mark(shared.id);
        }
        if half {
            shared.changes.feed(Feed::Filling);
        } else if first {
            shared.changes.feed(Feed::Waiting);
        }
        displaced
    }
}

impl<T, M: Copy> Clone for InboxTx<T, M> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            merge: self.merge,
            spare: None,
        }
    }
}

impl<T> std::fmt::Debug for Inbox<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("id", &self.mark.id())
            .field("left", &(self.taken.len - self.next))
            .finish()
    }
}

impl<T, M> std::fmt::Debug for InboxTx<T, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A closed inbox's id is free, or another cell's. Reads the closed
        // mirror: no lock.
        if self.shared.closed.load(Ordering::Acquire) {
            return f.debug_struct("InboxTx").field("closed", &true).finish();
        }
        f.debug_struct("InboxTx")
            .field("id", &self.shared.id)
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    fn counted() -> (Changes, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let changes = Changes::new(8, move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        (changes, wakes)
    }

    fn drain_all<T: Send + Copy>(inbox: &mut Inbox<T>, budget: Budget) -> (Vec<T>, Drained) {
        let mut seen = Vec::new();
        let drained = inbox.drain(budget, |event| seen.push(*event));
        (seen, drained)
    }

    /// A chart feed's event (ADR-054 D6), the shape the merge policy is
    /// written for.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    enum Kind {
        #[default]
        Update,
        Final,
        Revise,
        Boundary,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    struct Bar {
        kind: Kind,
        /// The bar's key (its `open_ns`).
        key: i64,
        close: f64,
        volume: f64,
        hits: u64,
        event_flags: u32,
    }

    impl Bar {
        const fn update(key: i64, close: f64, hits: u64, event_flags: u32) -> Self {
            Self {
                kind: Kind::Update,
                key,
                close,
                volume: close * 2.0,
                hits,
                event_flags,
            }
        }

        const fn of(kind: Kind, key: i64) -> Self {
            Self {
                kind,
                ..Self::update(key, 1.0, 0, 0)
            }
        }
    }

    /// The chart's policy: an update of bar k folds into a waiting update
    /// of bar k, its values winning and `hits` and `event_flags` OR'd;
    /// never across a `Final`, `Revise` or `Boundary`, nor another key.
    /// O(1): a copy and two ORs.
    fn merge_bar(tail: &mut Bar, new: &mut Bar) -> bool {
        if tail.kind != Kind::Update || new.kind != Kind::Update || tail.key != new.key {
            return false;
        }
        let (hits, event_flags) = (tail.hits | new.hits, tail.event_flags | new.event_flags);
        std::mem::swap(tail, new);
        tail.hits = hits;
        tail.event_flags = event_flags;
        true
    }

    /// Every push offers the merge, long before the inbox is full: two
    /// updates of one bar arrive as one, latest values and OR'd flags.
    /// Each refusal keeps both events, in order.
    #[test]
    fn every_push_merges_an_update_into_the_waiting_update_of_its_bar() {
        let (changes, wakes) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 64, Tail(merge_bar));
        tx.push(Bar::update(7, 10.0, 0b01, 0b001)).unwrap();
        tx.push(Bar::update(7, 11.0, 0b10, 0b100)).unwrap();
        tx.push(Bar::update(7, 12.0, 0, 0b010)).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(
            seen,
            [Bar {
                hits: 0b11,
                event_flags: 0b111,
                ..Bar::update(7, 12.0, 0, 0)
            }],
            "one event: the latest values, the flags OR'd"
        );
        // Refused: another key, and a Final, Revise or Boundary on either
        // side, of the same key.
        let mut refusals = vec![(Bar::update(7, 1.0, 1, 1), Bar::update(8, 2.0, 2, 2))];
        for kind in [Kind::Final, Kind::Revise, Kind::Boundary] {
            refusals.push((Bar::update(7, 1.0, 1, 1), Bar::of(kind, 7)));
            refusals.push((Bar::of(kind, 7), Bar::update(7, 1.0, 1, 1)));
        }
        for (tail, new) in refusals {
            tx.push(tail).unwrap();
            tx.push(new).unwrap();
            let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
            assert_eq!(seen, [tail, new], "refused: both kept, in order");
        }
        // Never across: an update after a Final does not reach the update
        // before it, and a merge folds into the tail only.
        for kind in [Kind::Final, Kind::Revise, Kind::Boundary] {
            let events = [
                Bar::update(7, 1.0, 1, 0),
                Bar::of(kind, 7),
                Bar::update(7, 2.0, 2, 0),
            ];
            for event in events {
                tx.push(event).unwrap();
            }
            let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
            assert_eq!(seen, events, "nothing merges across a {kind:?}");
        }
        for event in [
            Bar::update(1, 1.0, 0, 0),
            Bar::update(2, 2.0, 0, 0),
            Bar::update(2, 3.0, 0, 0),
            Bar::update(1, 4.0, 0, 0),
        ] {
            tx.push(event).unwrap();
        }
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(
            seen,
            [
                Bar::update(1, 1.0, 0, 0),
                Bar::update(2, 3.0, 0, 0),
                Bar::update(1, 4.0, 0, 0)
            ],
            "the tail only: order is kept"
        );
        // A drain takes every waiting event: the next push has no tail.
        tx.push(Bar::update(7, 1.0, 0, 0)).unwrap();
        drain_all(&mut inbox, Budget::UNLIMITED);
        tx.push(Bar::update(7, 2.0, 0, 0)).unwrap();
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [Bar::update(7, 2.0, 0, 0)]);
    }

    /// The chart's policy as a type of its own, whose fold the compiler
    /// can inline into the push.
    #[derive(Clone, Copy)]
    struct MergeBar;

    impl Merge<Bar> for MergeBar {
        const FOLDS: bool = true;

        fn fold(self, tail: &mut Bar, new: &mut Bar) -> bool {
            merge_bar(tail, new)
        }
    }

    /// A merge whose `FOLDS` is false, with a fold that would take every
    /// event.
    #[derive(Clone, Copy)]
    struct Unoffered;

    impl Merge<Bar> for Unoffered {
        const FOLDS: bool = false;

        fn fold(self, _tail: &mut Bar, _new: &mut Bar) -> bool {
            panic!("a merge that does not fold was offered an event")
        }
    }

    /// A push never offers its event to a merge whose `FOLDS` is false:
    /// every event takes a slot.
    #[test]
    fn a_merge_that_does_not_fold_is_never_offered_an_event() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 4, Unoffered);
        tx.push(Bar::update(7, 10.0, 0, 0)).unwrap();
        tx.push(Bar::update(7, 11.0, 0, 0)).unwrap();
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(
            seen,
            [Bar::update(7, 10.0, 0, 0), Bar::update(7, 11.0, 0, 0)]
        );
    }

    /// A merge of the caller's own type folds as a `Tail` fn does, through
    /// every clone of its producer; the default merge, `Never`, keeps every
    /// event.
    #[test]
    fn a_merge_type_of_the_callers_own_folds_like_a_tail_fn() {
        let (changes, wakes) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 8, MergeBar);
        let clone = tx.clone();
        tx.push(Bar::update(7, 10.0, 0b01, 0)).unwrap();
        clone.push(Bar::update(7, 11.0, 0b10, 0)).unwrap();
        clone.push(Bar::update(8, 12.0, 0, 0)).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(
            seen,
            [
                Bar {
                    hits: 0b11,
                    ..Bar::update(7, 11.0, 0, 0)
                },
                Bar::update(8, 12.0, 0, 0)
            ]
        );

        let (mut never, never_tx): (_, InboxTx<Bar>) = Inbox::new(&changes, 8, Never);
        never_tx.push(Bar::update(7, 10.0, 0, 0)).unwrap();
        never_tx.push(Bar::update(7, 11.0, 0, 0)).unwrap();
        let (seen, _) = drain_all(&mut never, Budget::UNLIMITED);
        assert_eq!(
            seen,
            [Bar::update(7, 10.0, 0, 0), Bar::update(7, 11.0, 0, 0)],
            "never merged"
        );
    }

    /// Counts its wakes.
    #[derive(Default)]
    struct CountWakes(AtomicUsize);

    impl std::task::Wake for CountWakes {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn count_wakes() -> (std::sync::Arc<CountWakes>, Waker) {
        let count = std::sync::Arc::new(CountWakes::default());
        let waker = Waker::from(std::sync::Arc::clone(&count));
        (count, waker)
    }

    /// A non-blocking push into a full inbox comes back `Full` (a merge
    /// still takes what it can); the waiting producer's waker is woken by
    /// the next drain, once, and by the inbox's drop.
    #[test]
    fn try_push_refuses_when_full_and_a_drain_wakes_the_waiting_producer() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 2, Tail(merge_bar));
        tx.try_push(Bar::update(1, 1.0, 0, 0)).unwrap();
        tx.try_push(Bar::update(2, 1.0, 0, 0)).unwrap();
        let refused = Bar::update(3, 1.0, 0, 0);
        assert_eq!(tx.try_push(refused), Err(TryPushError::Full(refused)));
        tx.try_push(Bar::update(2, 2.0, 0, 0))
            .expect("full, but the merge takes it");
        let (count, waker) = count_wakes();
        let mut cx = Context::from_waker(&waker);
        assert_eq!(tx.poll_space(&mut cx), Poll::Pending);
        assert_eq!(tx.poll_space(&mut cx), Poll::Pending, "registered once");
        assert_eq!(count.0.load(Ordering::Relaxed), 0);
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [Bar::update(1, 1.0, 0, 0), Bar::update(2, 2.0, 0, 0)]);
        assert_eq!(count.0.load(Ordering::Relaxed), 1, "the drain woke it once");
        assert_eq!(tx.poll_space(&mut cx), Poll::Ready(Ok(())));
        tx.try_push(refused).unwrap();
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [refused]);
        // A drain with no producer waiting wakes nobody.
        drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(count.0.load(Ordering::Relaxed), 1);
        // The drop wakes a waiting producer, which then sees it closed.
        tx.try_push(Bar::update(1, 1.0, 0, 0)).unwrap();
        tx.try_push(Bar::update(2, 1.0, 0, 0)).unwrap();
        assert_eq!(tx.poll_space(&mut cx), Poll::Pending);
        drop(inbox);
        assert_eq!(count.0.load(Ordering::Relaxed), 2, "the drop woke it");
        assert_eq!(tx.poll_space(&mut cx), Poll::Ready(Err(Closed(()))));
        assert_eq!(tx.try_push(refused), Err(TryPushError::Closed(refused)));
    }

    /// The feed waker: the first push since a drain calls it with
    /// `Waiting`, and the push that fills the producers' buffer to half its
    /// capacity (rounded up) with `Filling` instead, once a buffer. Merges
    /// add no event and call nothing, the pushes past half and a refused
    /// push into the full buffer call nothing more, nor does a spent
    /// budget's drain, which leaves the buffer with its producers. The
    /// buffer a drain takes fills from empty and calls it again.
    #[test]
    fn a_push_tells_the_feed_waker_that_data_waits_and_when_half_is_filled() {
        let fed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&fed);
        let changes = Changes::with_feed(
            8,
            "a test's cells",
            || {},
            move |feed| log.lock().unwrap().push(feed),
        );
        let calls = || std::mem::take(&mut *fed.lock().unwrap());
        let (mut inbox, tx) = Inbox::new(&changes, 5, Tail(merge_bar));
        tx.try_push(Bar::update(1, 1.0, 0, 0)).unwrap();
        assert_eq!(calls(), [Feed::Waiting], "the first push");
        tx.try_push(Bar::update(1, 2.0, 0, 0)).unwrap();
        tx.try_push(Bar::update(1, 3.0, 0, 0)).unwrap();
        tx.try_push(Bar::update(2, 1.0, 0, 0)).unwrap();
        assert_eq!(calls(), [], "two events of five, the merges add none");
        tx.try_push(Bar::update(3, 1.0, 0, 0)).unwrap();
        assert_eq!(calls(), [Feed::Filling], "three of five");
        tx.try_push(Bar::update(4, 1.0, 0, 0)).unwrap();
        tx.try_push(Bar::update(5, 1.0, 0, 0)).unwrap();
        let refused = Bar::update(6, 1.0, 0, 0);
        assert_eq!(tx.try_push(refused), Err(TryPushError::Full(refused)));
        inbox.drain(Budget::events(0), |_| {});
        assert_eq!(tx.try_push(refused), Err(TryPushError::Full(refused)));
        assert_eq!(calls(), [], "once a buffer");
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen.len(), 5);
        for key in 6..9 {
            tx.try_push(Bar::update(key, 1.0, 0, 0)).unwrap();
        }
        assert_eq!(calls(), [Feed::Waiting, Feed::Filling], "the next buffer");
        // A blocking push calls it the same way.
        drain_all(&mut inbox, Budget::UNLIMITED);
        for key in 9..12 {
            tx.push(Bar::update(key, 1.0, 0, 0)).unwrap();
        }
        assert_eq!(calls(), [Feed::Waiting, Feed::Filling]);
        // An inbox of one: its first push fills half.
        let (_one, one_tx) = Inbox::new(&changes, 1, Never);
        one_tx.try_push(1_u8).unwrap();
        assert_eq!(calls(), [Feed::Filling]);
        // An inbox of four that never merges: its second push fills half,
        // and again after a drain.
        let (mut four, four_tx) = Inbox::new(&changes, 4, Never);
        for k in 0..4_u8 {
            four_tx.try_push(k).unwrap();
        }
        assert_eq!(calls(), [Feed::Waiting, Feed::Filling]);
        four.drain(Budget::UNLIMITED, |_| {});
        for k in 0..2_u8 {
            four_tx.try_push(k).unwrap();
        }
        assert_eq!(calls(), [Feed::Waiting, Feed::Filling], "after a drain");
    }

    /// A budget spent before the drain takes the producers' buffer leaves
    /// it with them: a later update still merges into its tail, and a
    /// producer waiting for space is not woken until a drain takes it.
    #[test]
    fn a_spent_budget_leaves_the_buffer_to_its_producers() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 2, Tail(merge_bar));
        tx.push(Bar::update(7, 1.0, 0, 0)).unwrap();
        tx.push(Bar::update(8, 1.0, 0b1, 0)).unwrap();
        let (count, waker) = count_wakes();
        let refused = Bar::update(9, 1.0, 0, 0);
        assert_eq!(tx.try_push(refused), Err(TryPushError::Full(refused)));
        assert!(tx.poll_space(&mut Context::from_waker(&waker)).is_pending());
        changes.take(|_| {});
        let (seen, drained) = drain_all(&mut inbox, Budget::events(0));
        assert_eq!((seen.len(), drained.left), (0, 2));
        assert!(changes.is_changed(), "told to run");
        assert_eq!(count.0.load(Ordering::Relaxed), 0, "no space was made");
        tx.try_push(Bar::update(8, 2.0, 0b10, 0))
            .expect("the tail still merges");
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(
            seen,
            [
                Bar::update(7, 1.0, 0, 0),
                Bar {
                    hits: 0b11,
                    ..Bar::update(8, 2.0, 0, 0)
                }
            ]
        );
        assert_eq!(count.0.load(Ordering::Relaxed), 1);
    }

    /// Two async producers waiting at once are both woken.
    #[test]
    fn a_drain_wakes_every_waiting_producer() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 1, Never);
        let second = tx.clone();
        tx.try_push(1_u32).unwrap();
        let (a, a_waker) = count_wakes();
        let (b, b_waker) = count_wakes();
        assert_eq!(tx.try_push(2), Err(TryPushError::Full(2)));
        assert_eq!(second.try_push(3), Err(TryPushError::Full(3)));
        assert!(
            tx.poll_space(&mut Context::from_waker(&a_waker))
                .is_pending()
        );
        assert!(
            second
                .poll_space(&mut Context::from_waker(&b_waker))
                .is_pending()
        );
        drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(
            (a.0.load(Ordering::Relaxed), b.0.load(Ordering::Relaxed)),
            (1, 1)
        );
    }

    /// A refused `try_push_with` keeps the filled event as the spare: an
    /// empty fill pushes it again unchanged.
    #[test]
    fn a_refused_try_push_with_keeps_its_event_for_the_retry() {
        let (changes, _) = counted();
        let (mut inbox, mut tx) = Inbox::new(&changes, 1, Never);
        let fill = |k: u32| {
            move |page: &mut Vec<u32>| {
                page.clear();
                page.extend([k, k + 1]);
            }
        };
        tx.try_push_with(fill(1)).unwrap();
        assert_eq!(tx.try_push_with(fill(5)), Err(TryPushError::Full(())));
        let mut seen = Vec::new();
        inbox.drain(Budget::UNLIMITED, |page| seen.push(page.clone()));
        tx.try_push_with(|_| {}).unwrap();
        inbox.drain(Budget::UNLIMITED, |page| seen.push(page.clone()));
        assert_eq!(seen, [vec![1, 2], vec![5, 6]]);
        drop(inbox);
        assert_eq!(tx.try_push_with(fill(9)), Err(TryPushError::Closed(())));
        // With a merge: one that takes the event, then one that refuses
        // it, which leaves it whole for the retry.
        fn same_head(tail: &mut Vec<u32>, new: &mut Vec<u32>) -> bool {
            if tail.first() != new.first() {
                return false;
            }
            std::mem::swap(tail, new);
            true
        }
        let (mut inbox, mut tx) = Inbox::new(&changes, 1, Tail(same_head));
        tx.try_push_with(fill(1)).unwrap();
        tx.try_push_with(|page| {
            page.clear();
            page.extend([1, 7]);
        })
        .expect("full, but merged");
        assert_eq!(tx.try_push_with(fill(5)), Err(TryPushError::Full(())));
        let mut seen = Vec::new();
        inbox.drain(Budget::UNLIMITED, |page| seen.push(page.clone()));
        tx.try_push_with(|_| {}).unwrap();
        inbox.drain(Budget::UNLIMITED, |page| seen.push(page.clone()));
        assert_eq!(seen, [vec![1, 7], vec![5, 6]]);
    }

    #[test]
    fn a_burst_wakes_once_and_drains_whole_in_order() {
        let (changes, wakes) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 64, Never);
        for k in 0..50 {
            tx.push(k).unwrap();
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "one wake per burst");
        assert!(changes.take(|id| assert_eq!(id, inbox.id())));
        let (seen, drained) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, (0..50).collect::<Vec<_>>());
        assert_eq!(
            drained,
            Drained {
                applied: 50,
                left: 0
            }
        );
        assert!(!changes.is_changed());
        tx.push(50).unwrap();
        assert_eq!(
            wakes.load(Ordering::Relaxed),
            2,
            "the next burst wakes again"
        );
    }

    #[test]
    fn the_budget_leaves_the_rest_first_in_line_and_marks_again() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 64, Never);
        for k in 0..10 {
            tx.push(k).unwrap();
        }
        changes.take(|_| {});
        let (seen, drained) = drain_all(&mut inbox, Budget::events(4));
        assert_eq!(
            (seen, drained),
            (
                vec![0, 1, 2, 3],
                Drained {
                    applied: 4,
                    left: 6
                }
            )
        );
        assert!(
            changes.take(|id| assert_eq!(id, inbox.id())),
            "marked again"
        );
        tx.push(10).unwrap();
        // The leftovers come before the new event, and the budget is per
        // drain.
        let (seen, _) = drain_all(&mut inbox, Budget::events(6));
        assert_eq!(seen, [4, 5, 6, 7, 8, 9]);
        // The last leftover ran out exactly on the budget: the producers'
        // buffer stays with them, and the next drain is told to run.
        assert!(changes.is_changed());
        let (seen, drained) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!((seen, drained.left), (vec![10], 0));
        // A deadline already past still applies one clock interval.
        for k in 0..40 {
            tx.push(k).unwrap();
        }
        let (seen, drained) = drain_all(&mut inbox, Budget::until(Instant::now()));
        assert_eq!(
            (seen.len(), drained.left),
            (Budget::CLOCK_EVERY, 40 - Budget::CLOCK_EVERY)
        );
        // A deadline still ahead applies everything.
        let later = Instant::now() + Duration::from_secs(30);
        let (seen, drained) = drain_all(&mut inbox, Budget::until(later));
        assert_eq!(
            (seen, drained.left),
            ((Budget::CLOCK_EVERY as u32..40).collect(), 0)
        );
    }

    /// Push `event` from a thread of its own and wait at most 2 s for it to
    /// land, so a push that should merge or find room, and blocks instead,
    /// fails its test rather than hanging it.
    fn push_within<T: Send + 'static, M: Merge<T> + 'static>(tx: &InboxTx<T, M>, event: T) {
        let tx = tx.clone();
        let (landed, waiting) = std::sync::mpsc::channel();
        std::thread::spawn(move || landed.send(tx.push(event).is_ok()));
        let open = waiting
            .recv_timeout(Duration::from_secs(2))
            .expect("a push that should merge or find room waited 2 s");
        assert!(open, "the push found the inbox closed");
    }

    #[test]
    fn pages_merge_and_a_refused_push_into_a_full_inbox_waits() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Feed {
            Tick(u32),
            Page(u32),
        }
        // Pages replace the newest page; ticks never merge.
        let merge: fn(&mut Feed, &mut Feed) -> bool = |tail, new| match (tail, new) {
            (tail @ Feed::Page(_), new @ Feed::Page(_)) => {
                std::mem::swap(tail, new);
                true
            }
            _ => false,
        };
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 2, Tail(merge));
        // The inbox is full after the first page: the later pages land
        // only by merging.
        push_within(&tx, Feed::Tick(1));
        push_within(&tx, Feed::Page(1));
        push_within(&tx, Feed::Page(2));
        push_within(&tx, Feed::Page(3));
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [Feed::Tick(1), Feed::Page(3)]);
        // When the merge refuses and the inbox is full, the push waits for
        // a drain.
        push_within(&tx, Feed::Tick(4));
        push_within(&tx, Feed::Tick(5));
        let producer = std::thread::spawn(move || tx.push(Feed::Page(6)));
        std::thread::sleep(Duration::from_millis(30));
        assert!(!producer.is_finished(), "a declined merge blocks");
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [Feed::Tick(4), Feed::Tick(5)]);
        let seen = drain_until(&mut inbox, 1, || producer.is_finished());
        drop(inbox);
        assert_eq!(seen, [Feed::Page(6)]);
        assert_eq!(producer.join().unwrap(), Ok(()));
    }

    /// The full rule's proof: a producer far faster than the drains
    /// loses nothing and reorders nothing; it waits.
    #[test]
    fn a_full_inbox_blocks_and_drops_nothing() {
        const EVENTS: u32 = 3 * 16;
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 16, Never);
        let producer =
            std::thread::spawn(move || (0..EVENTS).take_while(|&k| tx.push(k).is_ok()).count());
        // The producer fills the inbox and waits long before the first drain.
        std::thread::sleep(Duration::from_millis(50));
        let seen = drain_until(&mut inbox, EVENTS as usize, || producer.is_finished());
        // Closing frees a producer still waiting, so a failure fails here
        // instead of hanging on the join.
        drop(inbox);
        assert_eq!(seen, (0..EVENTS).collect::<Vec<_>>());
        assert_eq!(
            producer.join().unwrap(),
            EVENTS as usize,
            "every push landed"
        );
    }

    /// Drain until `want` events are seen, or the producers are done and a
    /// drain finds nothing, or 10 s pass.
    fn drain_until<T: Send + Copy>(
        inbox: &mut Inbox<T>,
        want: usize,
        done: impl Fn() -> bool,
    ) -> Vec<T> {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let finished = done();
            let drained = inbox.drain(Budget::UNLIMITED, |event| seen.push(*event));
            let quiet = finished && drained.applied == 0;
            if seen.len() >= want || quiet || Instant::now() > deadline {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn two_producers_keep_their_own_order_and_lose_nothing() {
        const EACH: u32 = 2_000;
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 8, Never);
        let producers: Vec<_> = (0..2_u32)
            .map(|who| {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    (0..EACH).take_while(|&k| tx.push((who, k)).is_ok()).count()
                })
            })
            .collect();
        drop(tx);
        let seen = drain_until(&mut inbox, 2 * EACH as usize, || {
            producers.iter().all(std::thread::JoinHandle::is_finished)
        });
        drop(inbox);
        for who in 0..2 {
            let mine: Vec<u32> = seen.iter().filter(|e| e.0 == who).map(|e| e.1).collect();
            assert_eq!(mine, (0..EACH).collect::<Vec<_>>(), "producer {who}");
        }
        for producer in producers {
            assert_eq!(producer.join().unwrap(), EACH as usize);
        }
    }

    #[test]
    fn a_dropped_inbox_hands_the_event_back_and_frees_a_waiting_producer() {
        let (changes, _) = counted();
        let (inbox, tx) = Inbox::new(&changes, 1, Never);
        tx.push(1).unwrap();
        let waiting = std::thread::spawn(move || tx.push(2));
        std::thread::sleep(Duration::from_millis(20));
        drop(inbox);
        assert_eq!(waiting.join().unwrap(), Err(Closed(2)));
    }

    /// The UI end's drop frees the inbox's id at once, while a producer
    /// still holds its end: the pending mark goes with it, a later push
    /// gets its event back, and the next cell made takes the id.
    #[test]
    fn a_dropped_inbox_frees_its_id_while_a_producer_holds_on() {
        let (changes, _) = counted();
        let (inbox, tx) = Inbox::new(&changes, 4, Never);
        let id = inbox.id();
        tx.push(1_u32).unwrap();
        drop(inbox);
        let mut seen = Vec::new();
        changes.take(|id| seen.push(id));
        assert!(seen.is_empty(), "the freed id's mark is cleared");
        assert_eq!(tx.push(2), Err(Closed(2)));
        assert!(!changes.is_changed(), "a closed push marks nothing");
        let (again, _again_tx) = Inbox::<u32>::new(&changes, 4, Never);
        assert_eq!(again.id(), id, "the id is free at once");
    }

    /// A closed inbox takes no event: not into a free slot, and not into
    /// its tail through a merge that would fold it in.
    #[test]
    fn a_closed_inbox_takes_no_event_into_a_slot_or_its_tail() {
        let (changes, _) = counted();
        let (inbox, tx) = Inbox::new(&changes, 4, Tail(merge_bar));
        tx.push(Bar::update(7, 10.0, 0, 0)).unwrap();
        drop(inbox);
        let folds = Bar::update(7, 11.0, 0, 0);
        assert_eq!(tx.push(folds), Err(Closed(folds)));
        assert_eq!(tx.try_push(folds), Err(TryPushError::Closed(folds)));
        let other = Bar::update(8, 12.0, 0, 0);
        assert_eq!(tx.try_push(other), Err(TryPushError::Closed(other)));
    }

    #[test]
    fn push_with_refills_the_payloads_the_ui_thread_applied() {
        let (changes, _) = counted();
        let (mut inbox, mut tx) = Inbox::new(&changes, 4, Never);
        let mut buffers = std::collections::HashSet::new();
        for round in 0..20_u32 {
            for k in 0..4 {
                tx.push_with(|page: &mut Vec<u32>| {
                    page.clear();
                    page.extend([round, k]);
                })
                .unwrap();
            }
            inbox.drain(Budget::UNLIMITED, |page| {
                assert_eq!(page[0], round);
                buffers.insert(page.as_ptr() as usize);
            });
        }
        // Two buffers of four slots, plus the producer's spare.
        assert!(
            buffers.len() <= 9,
            "{} distinct payload buffers",
            buffers.len()
        );
    }

    /// F-798a: the closed mirror. `is_closed` reads no lock (it answers
    /// while another thread holds the queue's lock), and turns true at the
    /// drop.
    #[test]
    fn is_closed_reads_no_lock_and_turns_true_at_the_drop() {
        let (changes, _) = counted();
        let (inbox, tx) = Inbox::<u32>::new(&changes, 2, Never);
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let shared = Arc::clone(&tx.shared);
        let holder = std::thread::spawn(move || {
            let guard = shared.lock();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(guard);
        });
        held_rx.recv().unwrap();
        let (answer_tx, answer_rx) = std::sync::mpsc::channel();
        let reader = {
            let tx = tx.clone();
            std::thread::spawn(move || answer_tx.send(tx.is_closed()).unwrap())
        };
        let answer = answer_rx.recv_timeout(Duration::from_secs(2));
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        reader.join().unwrap();
        assert_eq!(answer, Ok(false), "is_closed waited on the queue's lock");
        drop(inbox);
        assert!(tx.is_closed());
        assert_eq!(format!("{tx:?}"), "InboxTx { closed: true }");
    }

    /// F-798a: a blocking push stops a debug build on a thread marked as a
    /// UI thread, even into an inbox with room.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a blocking push on the UI thread can wait for ever: use try_push")]
    fn a_blocking_push_on_the_ui_thread_stops_a_debug_build() {
        let (changes, _) = counted();
        let (_inbox, tx) = Inbox::new(&changes, 4, Never);
        let _ui = FramePath::Ui.enter();
        let _ = tx.push(1_u32);
    }

    /// F-798a: the same for `push_with`.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(
        expected = "a blocking push on the UI thread can wait for ever: use try_push_with"
    )]
    fn a_blocking_push_with_on_the_ui_thread_stops_a_debug_build() {
        let (changes, _) = counted();
        let (_inbox, mut tx) = Inbox::new(&changes, 4, Never);
        let _ui = FramePath::Ui.enter();
        let _ = tx.push_with(|page: &mut Vec<u32>| page.push(1));
    }

    /// F-798a: producers parked on a full inbox are all unparked by one
    /// drain, and each push lands (the drain freed room for both).
    #[test]
    fn one_drain_unparks_every_parked_producer() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 2, Never);
        tx.push(1_u32).unwrap();
        tx.push(2).unwrap();
        let producers: Vec<_> = [3, 4]
            .into_iter()
            .map(|event| {
                let tx = tx.clone();
                std::thread::spawn(move || tx.push(event))
            })
            .collect();
        let start = Instant::now();
        while inbox.shared.lock().parked.len() < 2 {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "the producers never parked"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [1, 2]);
        let start = Instant::now();
        while !producers.iter().all(std::thread::JoinHandle::is_finished) {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "a parked producer was never unparked"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        for producer in producers {
            assert_eq!(producer.join().unwrap(), Ok(()));
        }
        let (mut seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        seen.sort_unstable();
        assert_eq!(seen, [3, 4]);
    }

    /// F-798a: while the UI end is counted in (blocked on the lock), a
    /// push takes no lock; once it is counted out, the push lands.
    #[test]
    fn a_push_stands_aside_while_the_ui_end_waits() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 4, Never);
        let waiting = Waiting::count_in(&inbox.shared.ui_waiting);
        let producer = std::thread::spawn(move || tx.push(1_u32));
        std::thread::sleep(Duration::from_millis(30));
        assert!(
            !producer.is_finished(),
            "the push went in past a waiting UI end"
        );
        drop(waiting);
        assert_eq!(producer.join().unwrap(), Ok(()));
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [1]);
    }

    /// F-798a: the UI end's lock counts itself in only when it finds the
    /// lock held, and out again once it has it.
    #[test]
    fn the_ui_end_counts_in_only_while_it_blocks() {
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 4, Never);
        for round in 0..3 {
            tx.push(round).unwrap();
            drain_all(&mut inbox, Budget::UNLIMITED);
        }
        assert_eq!(
            inbox.shared.ui_counted.load(Ordering::Relaxed),
            0,
            "an uncontended drain counted in"
        );
        let shared = Arc::clone(&inbox.shared);
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let queue = shared.lock();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(queue);
        });
        held_rx.recv().unwrap();
        let shared = Arc::clone(&inbox.shared);
        let ui = std::thread::spawn(move || shared.lock_ui().closed);
        let start = Instant::now();
        while inbox.shared.ui_waiting.load(Ordering::Acquire) == 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "never counted in");
            std::thread::yield_now();
        }
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(!ui.join().unwrap());
        assert_eq!(inbox.shared.ui_counted.load(Ordering::Relaxed), 1);
        assert_eq!(
            inbox.shared.ui_waiting.load(Ordering::Relaxed),
            0,
            "counted out"
        );
    }
}
