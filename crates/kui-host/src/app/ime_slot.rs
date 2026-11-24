//! The slot the text client answers from.
//!
//! The UI thread stores the latest [`ImeSnapshot`] ([`ImeSlotTx`]), and the
//! main thread copies it out ([`ImeSlot`]). Latest wins; a store and a load
//! never wait and never allocate, and a load copies one whole store.
//!
//! **Protocol.** A triple buffer, for one writer and one reader. Each side
//! owns one of three buffers; the third, the back buffer, is named by
//! `back`, with a fresh bit while it holds a store the reader has not
//! taken. The writer fills its own buffer, then swaps it in as the back
//! buffer, fresh, and takes the old back buffer as its own. The reader,
//! when it sees the fresh bit, swaps its own buffer in as the back buffer,
//! not fresh, takes the fresh one as its own, and copies from it. Each swap
//! hands one buffer over, so the three stay one per owner and no buffer is
//! written while it is read.
//!
//! Both swaps are `AcqRel`. The writer's releases its fill to the reader,
//! and acquires the reader's last copy out of the buffer it takes back;
//! the reader's acquires the fill and releases its copy. The reader checks
//! the fresh bit with a `Relaxed` load: a store that happens before the
//! load (the UI thread stores, then wakes the main thread) is seen, since a
//! load cannot read older than a write that happened before it, and the
//! swap that follows reads the newest store. A store the check misses is
//! the next load's.
//!
//! **One reader.** [`ImeSlot`] is neither `Sync` nor `Clone`: the buffer it
//! owns is read on one thread only.
//!
//! **Wake.** The reader takes a store at its thread's next turn. A store it
//! must act on sooner, with no event to bring that turn, the writer follows
//! with [`ImeSlotTx::wake`], which signals the reader's [`ImeWake`].
//!
//! loom models the protocol (`tests/loom_ime_slot.rs`), with this source
//! included by path; under `cfg(all(test, loom))` it takes loom's atomics,
//! `Arc` and `UnsafeCell`.

use std::cell::Cell;

use kui_types::ImeSnapshot;

#[cfg(all(test, loom))]
use loom::{
    cell::UnsafeCell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};
#[cfg(not(all(test, loom)))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

#[cfg(not(all(test, loom)))]
use self::plain::UnsafeCell;

/// `back`'s low bits: the back buffer.
const INDEX: u8 = 0b11;
/// `back`'s bit for a back buffer holding a store the reader has not taken.
const FRESH: u8 = 0b100;

struct Inner<T> {
    /// The back buffer, and [`FRESH`].
    back: AtomicU8,
    buffers: [UnsafeCell<T>; 3],
}

// SAFETY: each buffer has one owner at a time, the writer, the reader or
// `back`, and the `AcqRel` swaps that hand one over order its last use by
// one side before its first use by the other (see the module's
// "Protocol"), so no read overlaps a write. `T: Send` moves the values
// between the threads.
unsafe impl<T: Copy + Send> Sync for Inner<T> {}

/// The main thread's side: copies out the latest store. It is neither
/// `Sync` nor `Clone`, so the buffer it owns has one reader:
///
/// ```compile_fail
/// fn shared<T: Sync>() {}
/// shared::<kui_host::app::ime_slot::ImeSlot>();
/// ```
///
/// ```compile_fail
/// fn cloned<T: Clone>() {}
/// cloned::<kui_host::app::ime_slot::ImeSlot>();
/// ```
///
/// It moves to the reader's thread:
///
/// ```
/// fn moved<T: Send>() {}
/// moved::<kui_host::app::ime_slot::ImeSlot>();
/// ```
pub struct ImeSlot<T = ImeSnapshot> {
    inner: Arc<Inner<T>>,
    /// The buffer the reader owns.
    own: Cell<u8>,
}

/// Wakes the reader's thread to take the latest store: the main thread's
/// text view's, on macOS. A wake with one already pending does nothing more.
pub trait ImeWake: Send + Sync {
    /// Wake the reader's thread.
    fn wake(&self);
}

/// A wake's latch: armed by a wake, cleared by the reader's woken turn
/// before it takes the slot. A wake that finds it armed has nothing to do:
/// the pending turn takes that store too.
///
/// Both are `AcqRel` swaps. A wake arms after its store, and the turn
/// clears before its take, so a store whose wake found the latch armed is
/// seen by the take after the clear that disarmed it, and a store after
/// that clear arms it again.
#[derive(Debug, Default)]
pub struct WakeLatch(AtomicBool);

impl WakeLatch {
    /// Arm it; whether it was clear, so the caller signals the reader.
    pub fn arm(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }

    /// The reader's woken turn: clear it, then `take` the slot.
    pub fn woken<R>(&self, take: impl FnOnce() -> R) -> R {
        self.0.swap(false, Ordering::AcqRel);
        take()
    }
}

/// The UI thread's side: stores the latest value.
pub struct ImeSlotTx<T = ImeSnapshot> {
    inner: Arc<Inner<T>>,
    /// The buffer the writer owns.
    own: u8,
    /// The reader's wake, when it has one.
    wake: Option<std::sync::Arc<dyn ImeWake>>,
}

/// A slot holding `first`: its reader and its writer.
pub fn ime_slot<T: Copy + Send>(first: T) -> (ImeSlot<T>, ImeSlotTx<T>) {
    let inner = Arc::new(Inner {
        back: AtomicU8::new(1),
        buffers: [(); 3].map(|()| UnsafeCell::new(first)),
    });
    let tx = ImeSlotTx {
        inner: Arc::clone(&inner),
        own: 0,
        wake: None,
    };
    let rx = ImeSlot {
        inner,
        own: Cell::new(2),
    };
    (rx, tx)
}

impl<T: Copy + Send> ImeSlot<T> {
    /// The latest store (the first value before any): the fresh back
    /// buffer taken, if there is one, then a copy of the reader's own.
    pub fn load(&self) -> T {
        if self.inner.back.load(Ordering::Relaxed) & FRESH != 0 {
            let fresh = self.inner.back.swap(self.own.get(), Ordering::AcqRel);
            self.own.set(fresh & INDEX);
        }
        self.inner.buffers[usize::from(self.own.get())].with(|value| {
            // SAFETY: the reader owns this buffer until it swaps it back,
            // and the writer writes only the buffer it owns.
            unsafe { *value }
        })
    }

    /// The latest store when one came since the last load or take, else
    /// `None` for one atomic load.
    pub fn take(&self) -> Option<T> {
        (self.inner.back.load(Ordering::Relaxed) & FRESH != 0).then(|| self.load())
    }
}

impl<T: Copy + Send> ImeSlotTx<T> {
    /// Publish `value`: the reader's next load copies it, or a later one.
    pub fn store(&mut self, value: T) {
        self.inner.buffers[usize::from(self.own)].with_mut(|buffer| {
            // SAFETY: the writer owns this buffer: the reader's last copy
            // out of it came before the swap that handed it back.
            unsafe { *buffer = value };
        });
        let back = self.inner.back.swap(self.own | FRESH, Ordering::AcqRel);
        self.own = back & INDEX;
    }

    /// Wake the reader with `wake` ([`Self::wake`]).
    #[must_use]
    pub fn with_wake(mut self, wake: std::sync::Arc<dyn ImeWake>) -> Self {
        self.wake = Some(wake);
        self
    }

    /// Wake the reader to take the last store now, after one it must act
    /// on; nothing with no wake.
    pub fn wake(&self) {
        if let Some(wake) = &self.wake {
            wake.wake();
        }
    }
}

impl<T> std::fmt::Debug for ImeSlot<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImeSlot").finish_non_exhaustive()
    }
}

impl<T> std::fmt::Debug for ImeSlotTx<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImeSlotTx")
            .field("own", &self.own)
            .field("wakes", &self.wake.is_some())
            .finish()
    }
}

/// std's `UnsafeCell` with loom's shape.
#[cfg(not(all(test, loom)))]
mod plain {
    pub(super) struct UnsafeCell<T>(std::cell::UnsafeCell<T>);

    impl<T> UnsafeCell<T> {
        pub(super) const fn new(value: T) -> Self {
            Self(std::cell::UnsafeCell::new(value))
        }

        pub(super) fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
            f(self.0.get())
        }

        pub(super) fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
            f(self.0.get())
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{FRESH, INDEX, WakeLatch, ime_slot};

    /// Wakes before the reader's turn coalesce: only the first signals,
    /// and the turn's clear lets the next one through.
    #[test]
    fn the_latch_coalesces_wakes_until_the_turn_clears_it() {
        let latch = WakeLatch::default();
        assert!(latch.arm(), "the first signals");
        assert!(!latch.arm(), "a second waits on the first");
        assert!(
            latch.woken(|| latch.arm()),
            "cleared before the take: a wake during it signals again"
        );
        latch.woken(|| ());
        assert!(latch.arm(), "after the turn, one signals again");
    }

    /// A load copies the latest store, the first value before any.
    #[test]
    fn a_load_copies_the_latest_store() {
        let (rx, mut tx) = ime_slot([0_u64; 4]);
        assert_eq!(rx.load(), [0; 4]);
        for k in 1..=7 {
            tx.store([k; 4]);
            assert_eq!(rx.load(), [k; 4]);
        }
        tx.store([8; 4]);
        tx.store([9; 4]);
        assert_eq!(rx.load(), [9; 4], "latest wins");
        assert_eq!(rx.load(), [9; 4], "and stays");
        assert_eq!(rx.take(), None, "nothing new");
        tx.store([10; 4]);
        assert_eq!(rx.take(), Some([10; 4]));
        assert_eq!(rx.take(), None);
    }

    /// Each buffer has one owner after every store and load, and a load
    /// with nothing fresh takes no buffer.
    #[test]
    fn each_buffer_keeps_one_owner() {
        let (rx, mut tx) = ime_slot(0_u64);
        let owners = |tx: &super::ImeSlotTx<u64>| {
            let back = rx.inner.back.load(Ordering::Relaxed);
            let mut owners = [tx.own, back & INDEX, rx.own.get()];
            owners.sort_unstable();
            (owners, back & FRESH != 0)
        };
        assert_eq!(owners(&tx), ([0, 1, 2], false));
        for k in 1..=5 {
            tx.store(k);
            assert_eq!(owners(&tx), ([0, 1, 2], true));
            if k % 2 == 1 {
                let own = rx.own.get();
                assert_eq!(rx.load(), k);
                assert_ne!(rx.own.get(), own, "a fresh store is taken");
                assert_eq!(owners(&tx), ([0, 1, 2], false));
                let own = rx.own.get();
                assert_eq!(rx.load(), k);
                assert_eq!(rx.own.get(), own, "nothing fresh to take");
            }
        }
    }
}
