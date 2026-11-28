//! Queue mode: a bounded multi-producer, single-consumer ring the UI sends
//! into without waiting, and a task drains (k-design R2, R13.1-R13.4).
//!
//! **The ring** is Vyukov's: each slot carries a sequence word, and a slot at
//! position `pos` is free for a producer while its sequence is `pos`,
//! published while it is `pos + 1`, and released by the consumer (free for the
//! next lap) at `pos + capacity`. The capacity is a power of two, at least
//! two, so `pos + 1` and `pos + capacity` never meet.
//!
//! **The tail word** holds the next position in its low 62 bits and two flags,
//! `PAUSED` and `CLOSED`, in its top two. A send loads the word, refuses at
//! once on a flag, checks the slot's sequence, and claims the position with a
//! compare-and-swap of the whole word, so a claim succeeds only while the queue
//! is open at that instant: a pause or a close between the load and the claim
//! fails the claim, and the send sees the flag on its retry.
//!
//! **Fill before claim.** A send fills its payload before it claims (the
//! handle's spare, like `InboxTx`'s). Between the claim and the publish there is
//! only a swap of the payload with the slot's old one, which becomes the next
//! spare: no user code runs there, and a pause drain waits on a swap at most.
//!
//! **The pause** sets `PAUSED` with one read-modify-write and keeps the position
//! it replaced as the watermark: every claim below it came before the pause, and
//! none comes after. [`QueueRx::drain_paused`] hands over every item below the
//! watermark, waiting for a claimed slot not yet published, so when it returns
//! the paused queue holds nothing.
//!
//! **The close** ([`QueueRx::close`], and the drop) sets the tail word's `CLOSED`,
//! keeping the final tail `T`; then the waker word's `CLOSED`; then hands over
//! the published slots below `T`. A send that published after the claim but
//! whose notice finds `CLOSED` takes its item back, unless the close took it
//! first: each side retires the slot's sequence (`pos + 1` to `pos + capacity`)
//! with a compare-and-swap before it touches the payload, so exactly one owns
//! it. A send whose item the close took returns `Ok`, as for an item accepted
//! just before the close.
//!
//! Under `cfg(loom_mutant = "...")` this file carries one deliberate bug, which
//! the loom models (`tests/loom_outbox.rs`) must catch; no other build sets it.

use std::fmt;
use std::marker::PhantomData;
use std::task::{Context, Poll, Waker};

use super::Rejected;
use super::waker::{Notice, WakeCell};
use crate::sync::{Arc, AtomicU64, AtomicUsize, Branch, Ordering, UnsafeCell, reach};

const PAUSED: u64 = 1 << 63;
const CLOSED: u64 = 1 << 62;
const POS: u64 = CLOSED - 1;

/// The publish: a release, so the consumer that acquires the sequence sees
/// the payload. A mutant makes it relaxed.
const PUBLISH: Ordering = if cfg!(loom_mutant = "relaxed_seq_store") {
    Ordering::Relaxed
} else {
    Ordering::Release
};

/// The consumer's read of a slot's sequence before it reads the payload. A
/// mutant makes it relaxed.
const SEQ_READ: Ordering = if cfg!(loom_mutant = "read_before_acquire") {
    Ordering::Relaxed
} else {
    Ordering::Acquire
};

/// A published slot holds `Some`.
const PUBLISHED: &str = "a published slot holds its item";

/// Why a send did not land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    Full,
    Paused,
    Closed,
}

impl Refusal {
    const fn with<T>(self, item: T) -> Rejected<T> {
        match self {
            Self::Full => Rejected::Full(item),
            Self::Paused => Rejected::Paused(item),
            Self::Closed => Rejected::Closed(item),
        }
    }
}

struct Slot<T> {
    seq: AtomicU64,
    value: UnsafeCell<Option<T>>,
}

struct Ring<T> {
    tail: AtomicU64,
    mask: u64,
    slots: Box<[Slot<T>]>,
    wake: WakeCell,
    /// The UI handles alive: the last one's drop ends the queue for `recv`.
    senders: AtomicUsize,
    /// Sends refused, for the overlay.
    rejected: AtomicU64,
}

// SAFETY: a slot's payload is reached only by the one party its sequence
// names: the producer that claimed it, until its release store of `pos + 1`;
// then the consumer, or the one side that retires it on the close path, each
// after an acquire of that store; then the next lap's producer, after an
// acquire of the consumer's release of `pos + capacity`. Payloads move
// between threads and are never shared, so `T: Send` is enough. (`Queue`'s
// spare ties its `Sync` to `T`'s; `QueueRx` carries a `PhantomData<T>` so a
// later `&self` accessor cannot make it `Sync` for a `!Sync` item.)
unsafe impl<T: Send> Send for Ring<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Ring<T> {}

impl<T> Ring<T> {
    fn slot(&self, pos: u64) -> &Slot<T> {
        &self.slots[(pos & self.mask) as usize]
    }

    const fn capacity(&self) -> u64 {
        self.mask + 1
    }

    /// Claim the next position, or say why not.
    fn claim(&self) -> Result<u64, Refusal> {
        let mut word = self.tail.load(Ordering::Relaxed);
        loop {
            // The gate: a flag refuses at once. The claim's compare below
            // takes the whole word, flags included, so a flag set after this
            // load fails it.
            if word & CLOSED != 0 {
                return Err(Refusal::Closed);
            }
            if word & PAUSED != 0 {
                return Err(Refusal::Paused);
            }
            let pos = word & POS;
            let seq = self.slot(pos).seq.load(Ordering::Acquire);
            // A lap behind: the consumer has not released last lap's item.
            let lag = seq.wrapping_sub(pos) as i64;
            if lag < 0 {
                return Err(Refusal::Full);
            }
            if lag > 0 {
                // Another producer claimed `pos` since the load.
                word = self.tail.load(Ordering::Relaxed);
                continue;
            }
            let mut expected = word;
            loop {
                match self.tail.compare_exchange(
                    expected,
                    expected + 1,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return Ok(pos),
                    // A mutant claims through a flag set since the gate: the
                    // gate is then a load apart from the claim.
                    Err(now) if cfg!(loom_mutant = "gate_load_separate") && now & POS == pos => {
                        expected = now;
                    }
                    Err(now) => {
                        word = now;
                        break;
                    }
                }
            }
        }
    }

    /// Send `payload` (an item in `Some`): claim, swap it into the slot,
    /// publish, notify (waking a parked consumer at once when `direct`). On
    /// `Ok`, `payload` holds the slot's old payload (the next spare); on a
    /// refusal it holds the item again.
    fn send(&self, payload: &mut Option<T>, direct: bool) -> Result<(), Refusal> {
        let pos = self.claim()?;
        let slot = self.slot(pos);
        // SAFETY: the claim made this producer the slot's only party until
        // its publish. A swap runs no user code: no panic between the claim
        // and the publish.
        slot.value
            .with_mut(|value| unsafe { std::ptr::swap(value, payload) });
        let notice = if cfg!(loom_mutant = "wake_before_publish") {
            let notice = self.wake.notify(direct);
            slot.seq.store(pos + 1, PUBLISH);
            notice
        } else {
            slot.seq.store(pos + 1, PUBLISH);
            self.wake.notify(direct)
        };
        match notice {
            Notice::Open => Ok(()),
            Notice::Closed => {
                // The consumer closed after the claim. Whoever retires the
                // slot first owns the item: this send, or the close. A mutant
                // takes the item back without asking (the path before R13.1).
                let won = cfg!(loom_mutant = "close_skips_retract")
                    || slot
                        .seq
                        .compare_exchange(
                            pos + 1,
                            pos + self.capacity(),
                            Ordering::Acquire,
                            Ordering::Relaxed,
                        )
                        .is_ok();
                if won {
                    reach(Branch::RetractWon);
                    // SAFETY: the retire made this producer the slot's party
                    // again; the closed tail word lets nobody claim it.
                    slot.value
                        .with_mut(|value| unsafe { std::ptr::swap(value, payload) });
                    Err(Refusal::Closed)
                } else {
                    reach(Branch::RetractLost);
                    Ok(())
                }
            }
        }
    }
}

/// The UI's end of a queue: bounded, in order, never waits. `Clone`: each
/// clone sends into the same queue and owns its own spare payload.
///
/// Every send returns at once. A refused send gives its item back
/// ([`Rejected::Full`], [`Rejected::Paused`], [`Rejected::Closed`]) and is
/// counted ([`Self::rejected`]). No lock, no allocation once payloads have
/// reached their working size: a send is a load and a compare-and-swap of the
/// tail word, a load and a release store of the slot's sequence, a swap of the
/// payload, and one read-modify-write of the consumer's waker word. When the
/// consumer is parked, the send also hands its waker to the UI thread's
/// deferral, which wakes it off the frame. A handle made with
/// [`Self::direct_wake`] wakes it at once instead.
pub struct Queue<T> {
    ring: Arc<Ring<T>>,
    /// This handle wakes a parked consumer at once ([`Self::direct_wake`]).
    direct: bool,
    /// The payload the last send got back, filled by the next
    /// [`Self::try_send_with`]; after a refusal, the refused item.
    spare: Option<T>,
    /// Whether `spare` holds an item a send refused ([`Self::retry`]).
    refused: bool,
}

/// A task's end of a queue: one consumer.
pub struct QueueRx<T> {
    ring: Arc<Ring<T>>,
    /// The next position to read.
    head: u64,
    /// The watermark of the pause in force.
    paused_at: Option<u64>,
    /// The final tail of the close.
    closed_at: Option<u64>,
    /// Items a pause drain handed over so far.
    drained: usize,
    /// The waker this end last stored.
    mine: Option<Waker>,
    /// `Sync` only when `T` is (see `Ring`).
    _value: PhantomData<T>,
}

/// A queue of at least `capacity` items (rounded up to a power of two, and
/// to at least 2): the UI's end and the task's.
///
/// # Panics
///
/// If `capacity` rounds past 2^60.
pub fn queue<T: Send>(capacity: usize) -> (Queue<T>, QueueRx<T>) {
    // Checked: an unchecked round-up past `usize`'s top bit wraps to 0 in
    // release.
    let capacity = capacity
        .max(2)
        .checked_next_power_of_two()
        .map(|rounded| rounded as u64)
        .filter(|&rounded| rounded <= POS / 2)
        .unwrap_or_else(|| panic!("a queue of {capacity} items"));
    let slots = (0..capacity)
        .map(|pos| Slot {
            seq: AtomicU64::new(pos),
            value: UnsafeCell::new(None),
        })
        .collect();
    let ring = Arc::new(Ring {
        tail: AtomicU64::new(0),
        mask: capacity - 1,
        slots,
        wake: WakeCell::new(),
        senders: AtomicUsize::new(1),
        rejected: AtomicU64::new(0),
    });
    kui_types::wake_defer::enable();
    let tx = Queue {
        ring: Arc::clone(&ring),
        direct: false,
        spare: None,
        refused: false,
    };
    let rx = QueueRx {
        ring,
        head: 0,
        paused_at: None,
        closed_at: None,
        drained: 0,
        mine: None,
        _value: PhantomData,
    };
    (tx, rx)
}

impl<T> Queue<T> {
    /// Send `item`, or give it back at once. On success the payload it
    /// displaces becomes the spare, and the spare it replaces (an applied
    /// payload, or an item refused earlier) drops here: one free for a heap
    /// payload. [`Self::try_send_with`] reuses payloads instead.
    pub fn try_send(&mut self, item: T) -> Result<(), Rejected<T>> {
        let mut payload = Some(item);
        match self.ring.send(&mut payload, self.direct) {
            Ok(()) => {
                let older = std::mem::replace(&mut self.spare, payload);
                self.refused = false;
                drop(older);
                Ok(())
            }
            Err(refusal) => {
                self.ring.rejected.fetch_add(1, Ordering::Relaxed);
                Err(refusal.with(payload.expect("a refused send keeps its item")))
            }
        }
    }

    /// Send an item filled in place: `fill` gets the spare (the payload an
    /// earlier send got back, with the buffers the consumer's
    /// [`QueueRx::recv_with`] left in it, or `T::default()`), and fills
    /// every field it uses. The fill runs before the claim, so a panic in
    /// it leaves the queue untouched, and nothing refused for
    /// [`Self::retry`] (the spare it was filling is gone).
    ///
    /// On a refusal the filled item stays the spare: [`Self::retry`] sends
    /// it again unchanged, and a later `try_send_with` fills it again (a
    /// later [`Self::try_send`] drops it).
    pub fn try_send_with(&mut self, fill: impl FnOnce(&mut T)) -> Result<(), Rejected<()>>
    where
        T: Default,
    {
        let mut item = self.spare.take().unwrap_or_default();
        // Cleared before the fill: a fill that panics has used up the
        // refused item, and a retry must not send the empty spare.
        self.refused = false;
        fill(&mut item);
        self.send_spare(Some(item))
    }

    /// Send again the item the last refused send kept, unchanged. With no
    /// refused item, nothing is sent and this returns `Ok`.
    pub fn retry(&mut self) -> Result<(), Rejected<()>> {
        if !self.refused {
            return Ok(());
        }
        let payload = self.spare.take();
        self.send_spare(payload)
    }

    fn send_spare(&mut self, mut payload: Option<T>) -> Result<(), Rejected<()>> {
        let result = self.ring.send(&mut payload, self.direct);
        self.spare = payload;
        self.refused = result.is_err();
        result.map_err(|refusal| {
            self.ring.rejected.fetch_add(1, Ordering::Relaxed);
            refusal.with(())
        })
    }

    /// This handle's sends wake a parked consumer at once, inside the
    /// sending frame, instead of off it. Use it for a user-initiated request
    /// whose start is the latency that matters, such as an order or a cancel.
    ///
    /// The default is the deferral: on the UI thread, while the host's loop
    /// is in a frame, the wake waits until the frame is out of the way. That
    /// is inside the paced present's hold, or after the present call. It
    /// keeps the wake out of the frame's work, but the consumer starts later
    /// by the rest of that work (`kui_types::wake_defer`).
    ///
    /// A direct wake costs the frame that sends it one tokio wake: the
    /// runtime's injection lock, plus an unpark when every worker sleeps. On a
    /// quiet machine that read p99 3.5 to 5.3 µs and at most 48.5 µs (K1's
    /// window `k1-wake/w-1`), and the frame pays it once per parked consumer.
    /// Clones of this handle keep the choice.
    #[must_use]
    pub const fn direct_wake(mut self) -> Self {
        self.direct = true;
        self
    }

    /// The queue's capacity: the request rounded up to a power of two.
    pub fn capacity(&self) -> usize {
        self.ring.capacity() as usize
    }

    /// Sends refused so far, by every handle.
    pub fn rejected(&self) -> u64 {
        self.ring.rejected.load(Ordering::Relaxed)
    }

    /// Whether the task's end has closed: every later send is refused with
    /// [`Rejected::Closed`]. Advisory (a load): a send decides by its own
    /// claim.
    pub fn is_closed(&self) -> bool {
        self.ring.tail.load(Ordering::Relaxed) & CLOSED != 0
    }
}

#[cfg(all(feature = "readings", not(loom)))]
impl<T> Queue<T> {
    /// Where this queue's words sit, for the readings' layout line (F-497
    /// bar 1; feature `readings` only). It reads no word: call it outside
    /// any timed span all the same.
    #[doc(hidden)]
    pub fn layout(&self) -> crate::readings::Layout {
        let (state, waker) = self.ring.wake.addresses();
        crate::readings::Layout {
            tail: std::ptr::from_ref(&self.ring.tail).addr(),
            state,
            waker,
            slot0: std::ptr::from_ref(&self.ring.slots[0].seq).addr(),
            slot_size: std::mem::size_of::<Slot<T>>(),
        }
    }
}

impl<T> Clone for Queue<T> {
    /// Another handle on the same queue, with no spare.
    fn clone(&self) -> Self {
        self.ring.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            ring: Arc::clone(&self.ring),
            direct: self.direct,
            spare: None,
            refused: false,
        }
    }
}

impl<T> Drop for Queue<T> {
    /// The last handle's drop wakes the consumer, whose `recv` then ends
    /// once the queue is empty.
    fn drop(&mut self) {
        if self.ring.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = self.ring.wake.notify(self.direct);
        }
    }
}

impl<T> QueueRx<T> {
    /// Take the item at the head with `take`, when it is published.
    ///
    /// Before a close, the consumer owns a published slot outright. After
    /// it, a slot below the final tail is published, retired by its sender
    /// (taken back), or claimed and not yet published (its sender will find
    /// the close and take it back): the consumer retires a published one
    /// with a compare-and-swap, as the sender would, and skips the others.
    fn pop<R>(&mut self, take: &mut Option<impl FnOnce(&mut Option<T>) -> R>) -> Option<R> {
        let capacity = self.ring.capacity();
        if let Some(end) = self.closed_at {
            while self.head < end {
                let pos = self.head;
                self.head += 1;
                let slot = self.ring.slot(pos);
                if slot.seq.load(Ordering::Acquire) != pos + 1 {
                    reach(Branch::CloseSkippedUnpublished);
                    continue;
                }
                if slot
                    .seq
                    .compare_exchange(
                        pos + 1,
                        pos + capacity,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    let take = take.take().expect("one take a pop");
                    // SAFETY: retired by this end, so its sender's own
                    // retire fails and it leaves the slot alone; the closed
                    // tail word lets nobody claim it again.
                    return Some(slot.value.with_mut(|value| unsafe { take(&mut *value) }));
                }
            }
            return None;
        }
        let pos = self.head;
        let slot = self.ring.slot(pos);
        if slot.seq.load(SEQ_READ) != pos + 1 {
            return None;
        }
        let take = take.take().expect("one take a pop");
        // SAFETY: published at `pos`: the consumer's alone until it releases
        // the slot below.
        let result = slot.value.with_mut(|value| unsafe { take(&mut *value) });
        slot.seq.store(pos + capacity, Ordering::Release);
        self.head += 1;
        Some(result)
    }

    /// The receive's poll: an item, `None` once every sender has dropped
    /// and the queue is empty (or, after a close, once the close's items
    /// are handed over), or `Pending` with the waker armed.
    fn poll_pop<R>(
        &mut self,
        cx: &mut Context<'_>,
        take: &mut Option<impl FnOnce(&mut Option<T>) -> R>,
    ) -> Poll<Option<R>> {
        crate::off_frame_path();
        if self.closed_at.is_some() {
            return Poll::Ready(self.pop(take));
        }
        // The sender count before the slots: a last sender's publish comes
        // before its drop, so a count of zero read first means its items
        // are visible to the pop after it. A mutant reads it after the pop.
        let early = !cfg!(loom_mutant = "empty_check_before_senders");
        let mut gone = early && self.ring.senders.load(Ordering::Acquire) == 0;
        if let Some(result) = self.pop(take) {
            return Poll::Ready(Some(result));
        }
        if !early {
            gone = self.ring.senders.load(Ordering::Acquire) == 0;
        }
        if gone {
            reach(Branch::SendersGone);
            return Poll::Ready(None);
        }
        self.ring.wake.arm(cx.waker(), &mut self.mine);
        // A mutant parks on what it saw before arming.
        if cfg!(loom_mutant = "skipped_recheck") {
            return Poll::Pending;
        }
        let gone = self.ring.senders.load(Ordering::Acquire) == 0;
        if let Some(result) = self.pop(take) {
            return Poll::Ready(Some(result));
        }
        if gone {
            reach(Branch::SendersGone);
            return Poll::Ready(None);
        }
        Poll::Pending
    }

    /// The next item, moved out of its slot; `None` once every sender has
    /// dropped and the queue is empty, or once a closed queue has handed
    /// over its last item. Cancel-safe: an item is taken only by the poll
    /// that returns it.
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        self.poll_pop(cx, &mut Some(Option::take))
            .map(|item| item.map(|item| item.expect(PUBLISHED)))
    }

    /// The next item, handed to `f` in its slot: the payload stays there,
    /// buffers and all, for a later send's fill to reuse. Otherwise as
    /// [`Self::poll_recv`].
    pub fn poll_recv_with<R>(
        &mut self,
        cx: &mut Context<'_>,
        f: impl FnOnce(&mut T) -> R,
    ) -> Poll<Option<R>> {
        let mut take = Some(move |value: &mut Option<T>| f(value.as_mut().expect(PUBLISHED)));
        self.poll_pop(cx, &mut take)
    }

    /// [`Self::poll_recv`] as a future.
    pub async fn recv(&mut self) -> Option<T> {
        std::future::poll_fn(|cx| self.poll_recv(cx)).await
    }

    /// [`Self::poll_recv_with`] as a future. Cancel-safe: `f` runs only on
    /// the item it is handed.
    pub async fn recv_with<R>(&mut self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut take = Some(move |value: &mut Option<T>| f(value.as_mut().expect(PUBLISHED)));
        std::future::poll_fn(|cx| self.poll_pop(cx, &mut take)).await
    }

    /// The next item if one is published now, never waiting.
    pub fn try_recv(&mut self) -> Option<T> {
        self.pop(&mut Some(Option::take))
            .map(|item| item.expect(PUBLISHED))
    }

    /// Refuse new sends with [`Rejected::Paused`] from now on, and keep the
    /// watermark: every item claimed before the pause sits below it. A
    /// second pause keeps the first watermark.
    pub fn pause(&mut self) {
        let old = self.ring.tail.fetch_or(PAUSED, Ordering::AcqRel);
        if self.paused_at.is_none() {
            self.paused_at = Some(old & POS);
        }
    }

    /// Accept sends again.
    pub fn resume(&mut self) {
        self.ring.tail.fetch_and(!PAUSED, Ordering::AcqRel);
        self.paused_at = None;
        // A drain left part way counts nothing into the next pause's.
        self.drained = 0;
    }

    /// Whether the queue is paused.
    pub const fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Hand every item below the pause's watermark to `f`, in order, waiting
    /// for a slot claimed before the pause and not yet published (its sender
    /// is one swap from its publish). Ready with the count handed over since
    /// the drain began; the paused queue then holds nothing.
    ///
    /// Only on a paused queue: in debug it panics otherwise, and in release
    /// it hands over nothing.
    pub fn poll_drain_paused(&mut self, cx: &mut Context<'_>, mut f: impl FnMut(T)) -> Poll<usize> {
        crate::off_frame_path();
        let Some(mark) = self.paused_at else {
            debug_assert!(false, "drain_paused on a queue that is not paused");
            return Poll::Ready(0);
        };
        while self.head < mark {
            if let Some(item) = self.try_recv() {
                f(item);
                self.drained += 1;
                continue;
            }
            // A closed queue hands over only what is published; a mutant
            // stops at the first unpublished slot.
            if self.closed_at.is_some() || cfg!(loom_mutant = "drain_skips_wait") {
                break;
            }
            reach(Branch::DrainWaited);
            self.ring.wake.arm(cx.waker(), &mut self.mine);
            if let Some(item) = self.try_recv() {
                f(item);
                self.drained += 1;
                continue;
            }
            return Poll::Pending;
        }
        Poll::Ready(std::mem::take(&mut self.drained))
    }

    /// [`Self::poll_drain_paused`] as a future.
    pub async fn drain_paused(&mut self, mut f: impl FnMut(T)) -> usize {
        std::future::poll_fn(|cx| self.poll_drain_paused(cx, &mut f)).await
    }

    /// Close this end: every later send is refused with
    /// [`Rejected::Closed`], and a send racing the close gets its item back
    /// unless this end takes it. Afterwards [`Self::try_recv`] hands over
    /// the items accepted before the close, each exactly once, then `None`.
    /// The drop closes and drops them; a link that must fail them visibly
    /// closes first and drains.
    pub fn close(&mut self) {
        if self.closed_at.is_some() {
            return;
        }
        // A mutant reads the tail without closing it: sends keep claiming
        // past the final tail this end scans to.
        let old = if cfg!(loom_mutant = "close_skips_tail_bit") {
            self.ring.tail.load(Ordering::Acquire)
        } else {
            self.ring.tail.fetch_or(CLOSED, Ordering::AcqRel)
        };
        self.closed_at = Some(old & POS);
        self.ring.wake.close();
        self.mine = None;
    }

    /// Whether this end has closed.
    pub const fn is_closed(&self) -> bool {
        self.closed_at.is_some()
    }

    /// The queue's capacity.
    pub fn capacity(&self) -> usize {
        self.ring.capacity() as usize
    }
}

impl<T> Drop for QueueRx<T> {
    /// Close, then drop every item accepted before the close here, on the
    /// task's thread. (The payloads the slots keep for reuse drop with the
    /// last handle, on its thread.)
    fn drop(&mut self) {
        self.close();
        while self
            .pop(&mut Some(|value: &mut Option<T>| drop(value.take())))
            .is_some()
        {}
    }
}

impl<T> fmt::Debug for Queue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Queue")
            .field("capacity", &self.ring.capacity())
            .field("rejected", &self.ring.rejected.load(Ordering::Relaxed))
            .field("refused", &self.refused)
            .finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for QueueRx<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueRx")
            .field("head", &self.head)
            .field("paused_at", &self.paused_at)
            .field("closed_at", &self.closed_at)
            .finish_non_exhaustive()
    }
}
