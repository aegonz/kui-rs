//! Newest mode: one writer, one reader, and only the newest value is read
//! (k-design R6, R13.5).
//!
//! **A triple buffer.** Three slots: the writer's back slot, the reader's front
//! slot, and the middle one, named by an index word that also holds `FRESH`
//! (the middle holds a value the reader has not taken), `CLOSED` (the reader's
//! end closed) and `GONE` (the writer dropped).
//!
//! **A set** fills the back slot, then swaps it in as the middle with a
//! compare-and-swap that keeps `CLOSED` and refuses once it is set; the old
//! middle becomes the back slot. A failed compare only retries, and seeing
//! `CLOSED` is never wrong (the bit is never cleared), so the refusal can rest
//! on it. It cannot be a swap: a swap would erase `CLOSED`, and a set after the
//! reader's close would then vanish, neither refused nor seen by the close.
//!
//! **A read** swaps the front slot in as the middle when `FRESH` is set, with a
//! compare-and-swap that keeps `CLOSED` and `GONE`. **The reader's close** sets
//! `CLOSED` with one read-modify-write; if the word it replaced had `FRESH`, the
//! middle slot's unread value is handed to the closer: a set racing the close
//! is refused, or the close sees its value, never both and never neither.
//!
//! The reader's waker works as the queue's ([`super::waker`]).
//!
//! Under `cfg(loom_mutant = "...")` this file carries one deliberate bug, which
//! the loom models (`tests/loom_outbox.rs`) must catch; no other build sets it.

use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use super::Closed;
use super::waker::WakeCell;
use crate::sync::{Arc, AtomicU64, Branch, Ordering, UnsafeCell, reach};

const INDEX: u64 = 0b11;
const FRESH: u64 = 1 << 2;
const CLOSED: u64 = 1 << 3;
const GONE: u64 = 1 << 4;

/// A slot the reader takes or the writer fills holds `Some`.
const FILLED: &str = "a published slot holds its value";

struct Slots<T> {
    index: AtomicU64,
    slots: [UnsafeCell<Option<T>>; 3],
    wake: WakeCell,
}

// SAFETY: the writer reaches only its back slot and the reader only its
// front slot; the middle slot changes hands only through the index word's
// read-modify-writes, each `AcqRel`, so whoever takes a slot has seen every
// write to it. After the reader's close no swap succeeds, so the closer may
// read the middle slot. Values move between the two threads, so `T: Send`
// is enough here; the reader lends `&T` out of `&self`
// ([`NewestRx::current`]), so each end carries a `PhantomData<T>` and is
// `Sync` only when `T` is.
unsafe impl<T: Send> Send for Slots<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Slots<T> {}

impl<T> Slots<T> {
    const fn slot(&self, index: u64) -> &UnsafeCell<Option<T>> {
        &self.slots[(index & INDEX) as usize]
    }
}

/// The writer's end: one writer, never waits, never full.
///
/// A set overwrites a value the reader has not taken ([`Self::overwritten`]
/// counts them). No lock and no allocation: [`Self::set_with`] fills the back
/// slot in place, then one compare-and-swap of the index word and one
/// read-modify-write of the reader's waker word. When the reader is parked,
/// the set also hands its waker to the UI thread's deferral, which wakes it
/// off the frame; [`Self::direct_wake`] wakes it at once instead.
pub struct Newest<T> {
    shared: Arc<Slots<T>>,
    /// This writer wakes a parked reader at once ([`Self::direct_wake`]).
    direct: bool,
    back: u64,
    overwritten: u64,
    /// `Sync` only when `T` is (see `Slots`).
    _value: PhantomData<T>,
}

/// The reader's end: one task. `Send` when `T` is, and `Sync` only when `T`
/// is too, since [`Self::current`] lends a `&T` out of `&self`:
///
/// ```compile_fail,E0277
/// fn shared<T: Sync>() {}
/// shared::<kui_tokio::outbox::NewestRx<std::cell::Cell<u8>>>();
/// ```
///
/// ```
/// fn sent<T: Send>() {}
/// sent::<kui_tokio::outbox::NewestRx<std::cell::Cell<u8>>>();
/// ```
pub struct NewestRx<T> {
    shared: Arc<Slots<T>>,
    front: u64,
    closed: bool,
    mine: Option<Waker>,
    /// `Sync` only when `T` is (see `Slots`).
    _value: PhantomData<T>,
}

/// A newest-mode slot holding `initial` as the value already read: the
/// writer's end and the reader's.
pub fn newest<T: Send>(initial: T) -> (Newest<T>, NewestRx<T>) {
    let shared = Arc::new(Slots {
        // The middle slot is 1, the writer's back slot 2, the reader's
        // front slot 0.
        index: AtomicU64::new(1),
        slots: [
            UnsafeCell::new(Some(initial)),
            UnsafeCell::new(None),
            UnsafeCell::new(None),
        ],
        wake: WakeCell::new(),
    });
    kui_types::wake_defer::enable();
    let writer = Newest {
        shared: Arc::clone(&shared),
        direct: false,
        back: 2,
        overwritten: 0,
        _value: PhantomData,
    };
    let reader = NewestRx {
        shared,
        front: 0,
        closed: false,
        mine: None,
        _value: PhantomData,
    };
    (writer, reader)
}

impl<T> Newest<T> {
    /// Make `value` the newest. The value it overwrites in the back slot
    /// (one the reader left, or one it never took) drops here. Refused,
    /// with `value` back, once the reader's end has closed.
    pub fn set(&mut self, value: T) -> Result<(), Closed<T>> {
        // SAFETY: the back slot is the writer's.
        let older = self
            .shared
            .slot(self.back)
            .with_mut(|slot| unsafe { (*slot).replace(value) });
        drop(older);
        if self.publish() {
            return Ok(());
        }
        // SAFETY: refused, so the back slot is still the writer's.
        let value = self
            .shared
            .slot(self.back)
            .with_mut(|slot| unsafe { (*slot).take() });
        Err(Closed(value.expect(FILLED)))
    }

    /// Make the newest a value filled in place: `fill` gets the back slot's
    /// value (one the reader has finished with, buffers intact, or one it
    /// never took, or `T::default()`) and sets every field it uses. Refused
    /// once the reader's end has closed; the filled value then stays the
    /// back slot's.
    pub fn set_with(&mut self, fill: impl FnOnce(&mut T)) -> Result<(), Closed<()>>
    where
        T: Default,
    {
        // SAFETY: the back slot is the writer's.
        self.shared
            .slot(self.back)
            .with_mut(|slot| unsafe { fill((*slot).get_or_insert_with(T::default)) });
        if self.publish() {
            Ok(())
        } else {
            Err(Closed(()))
        }
    }

    /// Swap the filled back slot in as the middle; false once the reader
    /// has closed.
    fn publish(&mut self) -> bool {
        let index = &self.shared.index;
        let mut word = index.load(Ordering::Relaxed);
        loop {
            if word & CLOSED != 0 {
                reach(Branch::SetRefusedClosed);
                return false;
            }
            let new = self.back | FRESH;
            // AcqRel: the release half hands the reader the back slot's
            // writes, the acquire half hands this writer the reader's last
            // reads of the slot it gets back. A mutant swaps, erasing CLOSED.
            let swapped = if cfg!(loom_mutant = "newest_set_swaps") {
                Ok(index.swap(new, Ordering::AcqRel))
            } else {
                index.compare_exchange(word, new, Ordering::AcqRel, Ordering::Relaxed)
            };
            match swapped {
                Ok(old) => {
                    if old & FRESH != 0 {
                        self.overwritten += 1;
                    }
                    self.back = old & INDEX;
                    break;
                }
                Err(now) => word = now,
            }
        }
        let _ = self.shared.wake.notify(self.direct);
        true
    }

    /// This writer's sets wake a parked reader at once, inside the setting
    /// frame, instead of off it: for a user-initiated request whose start is
    /// the latency that matters. The cost and the default are as for
    /// [`crate::outbox::Queue::direct_wake`].
    #[must_use]
    pub const fn direct_wake(mut self) -> Self {
        self.direct = true;
        self
    }

    /// Values set over one the reader had not taken.
    pub const fn overwritten(&self) -> u64 {
        self.overwritten
    }

    /// Whether the reader's end has closed: every later set is refused.
    /// Advisory (a load).
    pub fn is_closed(&self) -> bool {
        self.shared.index.load(Ordering::Relaxed) & CLOSED != 0
    }
}

impl<T> Drop for Newest<T> {
    /// The reader's `changed` returns `None` once it has taken the last
    /// value.
    fn drop(&mut self) {
        self.shared.index.fetch_or(GONE, Ordering::AcqRel);
        let _ = self.shared.wake.notify(self.direct);
    }
}

impl<T> NewestRx<T> {
    /// Take the middle slot if it is fresh: it becomes the front. `Err`
    /// holds the word read, with no `FRESH`.
    fn take_fresh(&mut self) -> Result<(), u64> {
        let index = &self.shared.index;
        let mut word = index.load(Ordering::Acquire);
        loop {
            if word & FRESH == 0 {
                return Err(word);
            }
            let new = self.front | (word & (CLOSED | GONE));
            match index.compare_exchange(word, new, Ordering::AcqRel, Ordering::Acquire) {
                Ok(old) => {
                    self.front = old & INDEX;
                    return Ok(());
                }
                Err(now) => word = now,
            }
        }
    }

    /// Ready(true) with a fresh value taken, Ready(false) once the writer
    /// has dropped with nothing fresh, else `Pending` with the waker armed.
    fn poll_fresh(&mut self, cx: &mut Context<'_>) -> Poll<bool> {
        crate::off_frame_path();
        if self.closed {
            return Poll::Ready(false);
        }
        if let Some(ready) = self.fresh_or_gone() {
            return Poll::Ready(ready);
        }
        self.shared.wake.arm(cx.waker(), &mut self.mine);
        match self.fresh_or_gone() {
            Some(ready) => Poll::Ready(ready),
            None => Poll::Pending,
        }
    }

    /// `Some(true)` with a fresh value taken, `Some(false)` once the writer
    /// has dropped with nothing fresh, `None` while it may still set. One
    /// read decides both: the writer's drop sets `GONE` after its last set
    /// and only this end clears `FRESH`, so a word with `GONE` and no
    /// `FRESH` has nothing left. (A second read for `GONE` could see a set
    /// the first missed, and then has to take it, not drop it.)
    fn fresh_or_gone(&mut self) -> Option<bool> {
        match self.take_fresh() {
            Ok(()) => Some(true),
            Err(word) if word & GONE != 0 => Some(false),
            Err(_) => None,
        }
    }

    fn front_mut(&mut self) -> &mut T {
        // SAFETY: the front slot is the reader's, and `&mut self` keeps it
        // so for the borrow's life.
        let value = self
            .shared
            .slot(self.front)
            .with_mut(|slot| unsafe { (*slot).as_mut() });
        value.expect(FILLED)
    }

    /// The newest value once one has been set since the last read, in
    /// place (a server may take a body out of it); `None` once the writer
    /// has dropped and its last value was read. Cancel-safe.
    pub fn poll_changed(&mut self, cx: &mut Context<'_>) -> Poll<Option<&mut T>> {
        match self.poll_fresh(cx) {
            Poll::Ready(true) => Poll::Ready(Some(self.front_mut())),
            Poll::Ready(false) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    /// [`Self::poll_changed`] as a future.
    pub const fn changed(&mut self) -> Changed<'_, T> {
        Changed { reader: Some(self) }
    }

    /// The fresh value if one waits, else the last value read: what a link
    /// resends after a reconnect, so a value set while it was down is sent
    /// once, not after the older one.
    pub fn take_latest(&mut self) -> &T {
        if !self.closed {
            let _ = self.take_fresh();
        }
        self.current()
    }

    /// The last value read.
    pub fn current(&self) -> &T {
        // SAFETY: the front slot is the reader's.
        let value = self
            .shared
            .slot(self.front)
            .with(|slot| unsafe { (*slot).as_ref() });
        value.expect(FILLED)
    }

    /// Close this end: every later set is refused. Returns the value set and
    /// not yet taken, if one waits: a set racing the close is either refused
    /// or returned here, exactly once. The waker this end stored drops here,
    /// and the writer's drop wakes nobody.
    pub fn close(&mut self) -> Option<&mut T> {
        if self.closed {
            return None;
        }
        self.closed = true;
        let old = self.shared.index.fetch_or(CLOSED, Ordering::AcqRel);
        self.shared.wake.close();
        self.mine = None;
        if old & FRESH == 0 {
            return None;
        }
        reach(Branch::CloseFoundUnread);
        // SAFETY: with CLOSED set no set swaps the middle slot out again, and
        // this read-modify-write acquired the one that swapped it in.
        let value = self
            .shared
            .slot(old & INDEX)
            .with_mut(|slot| unsafe { (*slot).as_mut() });
        Some(value.expect(FILLED))
    }

    /// Whether this end has closed.
    pub const fn is_closed(&self) -> bool {
        self.closed
    }
}

impl<T> Drop for NewestRx<T> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// [`NewestRx::changed`]'s future.
#[must_use = "futures do nothing unless polled"]
pub struct Changed<'a, T> {
    reader: Option<&'a mut NewestRx<T>>,
}

impl<'a, T> Future for Changed<'a, T> {
    type Output = Option<&'a mut T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let reader = self
            .reader
            .take()
            .expect("`Changed` polled after it completed");
        match reader.poll_fresh(cx) {
            Poll::Ready(true) => Poll::Ready(Some(reader.front_mut())),
            Poll::Ready(false) => Poll::Ready(None),
            Poll::Pending => {
                self.reader = Some(reader);
                Poll::Pending
            }
        }
    }
}

impl<T> fmt::Debug for Newest<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Newest")
            .field("overwritten", &self.overwritten)
            .finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for NewestRx<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewestRx")
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for Changed<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changed").finish_non_exhaustive()
    }
}
