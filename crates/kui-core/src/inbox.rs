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
//!   bit in the window's [`Changes`]; later pushes touch no atomic.
//! - **Drained whole.** The UI thread swaps the producers' buffer for its
//!   own under the lock (O(1)), then applies events outside it, so a
//!   producer never waits on the UI thread's work.
//! - **Pooled payloads.** Both buffers keep their slots: a push moves its
//!   event into a slot and gets the slot's last, applied event back, whose
//!   buffers [`InboxTx::push_with`] fills again. A steady burst allocates
//!   nothing, and the UI thread never frees a payload.
//! - **Overflow.** A full buffer holds `capacity` events. A push into it
//!   first offers the event to the [`Overflow::Coalesce`] merge, if any, and
//!   otherwise waits for the next drain. No event is ever dropped.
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
//!   inbox: a later push gets its event back ([`Closed`]), and the inbox's
//!   id is freed at once, whatever producers still hold. A push that was
//!   already past the closed check may still mark the freed id: one
//!   spurious change, which a [`CellId`] allows.

use std::time::Instant;

use crate::cells::sync::{Arc, Condvar, Mutex, MutexGuard};
use crate::cells::{CellId, Changes, Mark};

/// What a push into a full inbox does.
pub enum Overflow<T> {
    /// It waits until the UI thread drains: a stated bound of `capacity`
    /// events waiting, plus those the UI thread has taken and not applied.
    /// The UI thread itself must never push into a full inbox (for example
    /// from the `apply` of a drain): it would wait for a drain only it can
    /// run.
    Block,
    /// It offers the event to `merge(tail, new)` first, which may fold
    /// `new` into the newest waiting event and return true (a snapshot page
    /// replacing the last one, latest-wins). Whatever `merge` leaves in
    /// `new` goes back to the producer for reuse. When `merge` returns
    /// false, the push waits as [`Overflow::Block`].
    Coalesce(fn(tail: &mut T, new: &mut T) -> bool),
}

/// The inbox was dropped: the event comes back.
#[derive(Debug, PartialEq, Eq)]
pub struct Closed<T>(pub T);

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
    pub const fn events(events: usize) -> Self {
        Self {
            events,
            until: None,
        }
    }

    /// Events until `deadline`, read every [`Self::CLOCK_EVERY`] events,
    /// so a drain applies at least that many.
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

    fn spent(&self, applied: usize) -> bool {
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
    /// Events applied.
    pub applied: usize,
    /// Events taken and left for the next drain by the budget.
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
}

struct Shared<T> {
    queue: Mutex<Queue<T>>,
    space: Condvar,
    capacity: usize,
    overflow: Overflow<T>,
    /// The window's change set and the inbox's id there, for the
    /// producers' marks. The id's lifetime is the UI end's [`Mark`].
    changes: Changes,
    id: CellId,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, Queue<T>> {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The UI thread's end of an inbox. Its drop closes the inbox and frees
/// its id.
pub struct Inbox<T> {
    shared: Arc<Shared<T>>,
    /// The buffer the last drain took; `taken.slots[next..taken.len]` wait.
    taken: Buffer<T>,
    next: usize,
    /// The inbox's bit, freed with this end.
    mark: Mark,
}

/// A producer's end of an inbox. Clones push into the same inbox.
pub struct InboxTx<T> {
    shared: Arc<Shared<T>>,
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
    pub fn new(changes: &Changes, capacity: usize, overflow: Overflow<T>) -> (Self, InboxTx<T>) {
        assert!(capacity > 0, "an inbox holds at least one event");
        let mark = changes.register();
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                fill: Buffer::new(capacity),
                marked: false,
                closed: false,
            }),
            space: Condvar::new(),
            capacity,
            overflow,
            changes: changes.clone(),
            id: mark.id(),
        });
        let tx = InboxTx {
            shared: Arc::clone(&shared),
            spare: None,
        };
        let inbox = Self {
            shared,
            taken: Buffer::new(capacity),
            next: 0,
            mark,
        };
        (inbox, tx)
    }

    /// The inbox's bit in its window's [`Changes`].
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
    pub fn drain(&mut self, budget: Budget, mut apply: impl FnMut(&mut T)) -> Drained {
        let mut swapped = false;
        let mut applied = 0;
        loop {
            if self.next == self.taken.len {
                if swapped {
                    break;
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

    /// Take the producers' buffer whole, giving them this one (applied).
    fn swap(&mut self) {
        self.taken.len = 0;
        self.next = 0;
        let mut queue = self.shared.lock();
        let was_full = queue.fill.len == self.shared.capacity;
        std::mem::swap(&mut queue.fill, &mut self.taken);
        queue.marked = false;
        drop(queue);
        if was_full {
            self.shared.space.notify_all();
        }
    }
}

impl<T> Drop for Inbox<T> {
    /// Close the inbox, wake the producers waiting on it, then (with the
    /// fields) free its id.
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.space.notify_all();
    }
}

impl<T: Send> InboxTx<T> {
    /// Push `event`. The payload it displaces from its slot (an event the
    /// UI thread applied earlier) is dropped here, on this thread. Waits
    /// while the inbox is full, unless the overflow merge folds the event in.
    ///
    /// Push from producer threads only: a push from the UI thread into a
    /// full inbox waits for a drain only that thread can run, for ever.
    pub fn push(&self, event: T) -> Result<(), Closed<T>> {
        self.send(event).map(drop)
    }

    /// Push an event filled in place: `fill` gets the payload an earlier
    /// push got back (an applied event, buffers intact) or `T::default()`.
    /// A steady stream of pushes allocates nothing once payloads have
    /// reached their working size.
    pub fn push_with(&mut self, fill: impl FnOnce(&mut T)) -> Result<(), Closed<()>>
    where
        T: Default,
    {
        let mut event = self.spare.take().unwrap_or_default();
        fill(&mut event);
        match self.send(event) {
            Ok(spare) => {
                self.spare = spare;
                Ok(())
            }
            Err(Closed(event)) => {
                self.spare = Some(event);
                Err(Closed(()))
            }
        }
    }

    /// Push `event`; returns the payload it displaced.
    fn send(&self, mut event: T) -> Result<Option<T>, Closed<T>> {
        let shared = &*self.shared;
        let mut queue = shared.lock();
        let displaced = loop {
            if queue.closed {
                return Err(Closed(event));
            }
            if queue.fill.len < shared.capacity {
                break queue.fill.put(event);
            }
            if let Overflow::Coalesce(merge) = shared.overflow {
                let tail = queue.fill.len - 1;
                if merge(&mut queue.fill.slots[tail], &mut event) {
                    break Some(event);
                }
            }
            queue = shared
                .space
                .wait(queue)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        };
        let first = !std::mem::replace(&mut queue.marked, true);
        drop(queue);
        if first {
            // Past the lock, the UI end may have closed the inbox and
            // freed the id: a spurious change at most.
            shared.changes.mark(shared.id);
        }
        Ok(displaced)
    }
}

impl<T> Clone for InboxTx<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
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

impl<T> std::fmt::Debug for InboxTx<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A closed inbox's id is free, or another cell's. Takes the queue
        // lock, so a `{:?}` contends with pushes for a moment.
        if self.shared.lock().closed {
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

    #[test]
    fn a_burst_wakes_once_and_drains_whole_in_order() {
        let (changes, wakes) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 64, Overflow::Block);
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
        let (mut inbox, tx) = Inbox::new(&changes, 64, Overflow::Block);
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
        // The last leftover ran out exactly on the budget: the next drain
        // still takes the producers' buffer, and is told to run.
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

    #[test]
    fn a_full_inbox_coalesces_when_the_merge_takes_the_event() {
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
        let (mut inbox, tx) = Inbox::new(&changes, 2, Overflow::Coalesce(merge));
        tx.push(Feed::Tick(1)).unwrap();
        tx.push(Feed::Page(1)).unwrap();
        tx.push(Feed::Page(2)).unwrap();
        tx.push(Feed::Page(3)).unwrap();
        let (seen, _) = drain_all(&mut inbox, Budget::UNLIMITED);
        assert_eq!(seen, [Feed::Tick(1), Feed::Page(3)]);
        // When the merge declines, the push waits for a drain.
        tx.push(Feed::Tick(4)).unwrap();
        tx.push(Feed::Tick(5)).unwrap();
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

    /// The overflow rule's proof: a producer far faster than the drains
    /// loses nothing and reorders nothing; it waits.
    #[test]
    fn a_full_inbox_blocks_and_drops_nothing() {
        const EVENTS: u32 = 3 * 16;
        let (changes, _) = counted();
        let (mut inbox, tx) = Inbox::new(&changes, 16, Overflow::Block);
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
        let (mut inbox, tx) = Inbox::new(&changes, 8, Overflow::Block);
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
        let (inbox, tx) = Inbox::new(&changes, 1, Overflow::Block);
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
        let (inbox, tx) = Inbox::new(&changes, 4, Overflow::Block);
        let id = inbox.id();
        tx.push(1_u32).unwrap();
        drop(inbox);
        let mut seen = Vec::new();
        changes.take(|id| seen.push(id));
        assert!(seen.is_empty(), "the freed id's mark is cleared");
        assert_eq!(tx.push(2), Err(Closed(2)));
        assert!(!changes.is_changed(), "a closed push marks nothing");
        let (again, _again_tx) = Inbox::<u32>::new(&changes, 4, Overflow::Block);
        assert_eq!(again.id(), id, "the id is free at once");
    }

    #[test]
    fn push_with_refills_the_payloads_the_ui_thread_applied() {
        let (changes, _) = counted();
        let (mut inbox, mut tx) = Inbox::new(&changes, 4, Overflow::Block);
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
}
