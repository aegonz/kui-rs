//! Lock-free hand-offs into a window's UI thread.
//!
//! - [`WakeBits`]: the word of wake bits the UI thread parks on. Any thread
//!   sets bits and unparks it; it clears the bits it handles. kui's
//!   `WakeSlot` names the bits (`WakeReason`) and decides which ones a take
//!   leaves set.
//! - [`SeqWords`]: a sequence lock over `N` words, stored by any thread and
//!   taken by one, where neither side ever parks. The link tick and the
//!   fired deadline travel in it, so a UI thread descheduled inside a take
//!   never parks the thread that delivers every window's ticks.
//!
//! Both are written against the crate's `sync` shim, and the loom models in
//! `tests/loom_handoffs.rs` include this file by path: loom checks this
//! source, not a copy of it. Under `cfg(loom_mutant = "...")` the source
//! carries one deliberate bug, which those models must catch; no other build
//! sets that cfg, so every other build compiles the code as written.

use crate::sync::{
    AtomicU32, AtomicU64, OnceLock, Ordering, Thread, current, fence, park, spin_loop, zeroed_words,
};

/// A word of wake bits with one parked waiter.
///
/// Any thread sets bits ([`Self::signal`]). One thread, registered by its
/// first [`Self::wait`], parks until a bit is set, then clears the bits it
/// handles ([`Self::clear`]). What each bit means is the owner's.
///
/// Bits coalesce, so a burst of signals costs one wake, and only a signal
/// that sets a clear bit unparks. The rule is per bit, not per word: a
/// signal that sets a clear bit unparks even when other bits are set. A
/// signaller descheduled between its `fetch_or` and its unpark therefore
/// delays only later signals of the bits it set, which skip their unpark,
/// and never a signal of another bit. The price is a second unpark when two
/// bits race onto an empty word.
///
/// A signal pairs its `fetch_or` with the waiter's registration through two
/// `SeqCst` fences, so a signal between the waiter's check and its park
/// unparks the thread, whose park then returns at once. A signal raised
/// while the waiter runs leaves a park token behind; `wait` re-checks the
/// bits after every unpark, so it absorbs that token and returns only when
/// a bit is set. A signal never takes a lock and never blocks, whatever the
/// waiter is doing.
#[derive(Debug)]
pub struct WakeBits {
    bits: AtomicU32,
    /// The waiting thread, registered by its first wait. One thread waits.
    waiter: OnceLock<Thread>,
}

impl Default for WakeBits {
    fn default() -> Self {
        Self::new()
    }
}

impl WakeBits {
    /// No bit set and no waiter.
    pub fn new() -> Self {
        Self {
            bits: AtomicU32::new(0),
            waiter: OnceLock::new(),
        }
    }

    /// Set `bits` and unpark the waiter if this set a clear bit. Safe from
    /// any thread; never blocks and takes no lock.
    #[inline]
    pub fn signal(&self, bits: u32) {
        self.signal_with(bits, || {});
    }

    /// [`Self::signal`], with `before_unpark` run when the signal set a clear
    /// bit, just before it unparks the waiter: where a test can stand in for
    /// a waiter that handles the wake at once.
    ///
    /// A signal whose bits were all set skips the unpark. That is safe: only
    /// a signal sets bits, so the signal that set them unparked after its
    /// own `fetch_or`, and they stay set until the waiter clears them. A
    /// waiter that saw no bit is therefore unparked by that setter, and one
    /// that sees a bit returns without parking.
    #[inline]
    pub fn signal_with(&self, bits: u32, before_unpark: impl FnOnce()) {
        let prev = self.bits.fetch_or(bits, Ordering::SeqCst);
        // A mutant unparks even when every bit was set already.
        if prev & bits == bits && !cfg!(loom_mutant = "signal_always_unparks") {
            return;
        }
        before_unpark();
        // Pairs with the fence in `register_waiter`: either the waiter's
        // next read of the bits sees this `fetch_or`, or this read sees the
        // waiter registered.
        #[cfg(not(loom_mutant = "signal_skips_fence"))]
        fence(Ordering::SeqCst);
        #[cfg(not(loom_mutant = "signal_skips_unpark"))]
        if let Some(waiter) = self.waiter.get() {
            waiter.unpark();
        }
    }

    /// Park the calling thread, the waiter, until a bit is set. Returns at
    /// once when one already is.
    ///
    /// A park token left by a signal that found the thread running is
    /// absorbed: `wait` re-checks the bits after every unpark and returns
    /// only when a bit is set.
    #[inline]
    pub fn wait(&self) {
        self.register_waiter();
        #[cfg(not(loom_mutant = "wait_skips_recheck"))]
        while self.bits.load(Ordering::Acquire) == 0 {
            park();
        }
        #[cfg(loom_mutant = "wait_skips_recheck")]
        if self.bits.load(Ordering::Acquire) == 0 {
            park();
        }
    }

    /// Register the calling thread as the waiter (the first wait does), then
    /// order that before this thread's next reads of the bits. A timed wait
    /// built on [`Self::pending`] calls it before its first read.
    #[inline]
    pub fn register_waiter(&self) {
        let waiter = self.waiter.get_or_init(current);
        debug_assert_eq!(
            waiter.id(),
            current().id(),
            "one thread waits on a wake word"
        );
        fence(Ordering::SeqCst);
    }

    /// The bits set now, without clearing them.
    #[inline]
    pub fn pending(&self) -> u32 {
        self.bits.load(Ordering::Acquire)
    }

    /// Clear `bits` and return the word as it was before. Only the waiter
    /// clears: a bit it leaves set stays set, and keeps every later wait
    /// from parking.
    #[inline]
    pub fn clear(&self, bits: u32) -> u32 {
        self.bits.fetch_and(!bits, Ordering::AcqRel)
    }
}

/// A sequence lock over `N` words, taken by one thread and stored by any,
/// where neither side ever parks.
///
/// `seq` only grows. It is odd while a store is in progress and even
/// otherwise, and an even `seq` names the store that finished last. A store
/// claims the odd `seq` with a compare-exchange before it writes, so two
/// storing threads never interleave their words. In production the stores
/// come from a window's current link source, on whichever thread delivers
/// its ticks: the view link's `kui-link-rl` run-loop thread, CoreVideo's
/// callback thread on the CVDisplayLink fallback, or the grid's `kui-link`
/// thread. Around a source switch two of them can briefly store into the
/// same window, and the claim makes that overlap safe; a test that ticks a
/// window by hand beside the process link thread does the same. A losing
/// store spins for the length of the other, a few word stores.
///
/// A take never waits: it reads `seq`, the words and `seq` again, and keeps
/// what it read only when `seq` was even, has not moved, and names a store
/// it has not taken. Otherwise it returns nothing; the owner signals after
/// every store, so the next take delivers it.
///
/// Orderings. The words are stored with `Release` and loaded with
/// `Acquire`, so a take that reads a word of a later store has observed
/// that store's odd `seq`, and its second read of `seq` differs from its
/// first. The closing `seq` is stored with `Release` and first read with
/// `Acquire`, so a take that reads an even `seq` reads the words of that
/// store or of a later one.
#[derive(Debug)]
pub struct SeqWords<const N: usize> {
    seq: AtomicU64,
    words: [AtomicU64; N],
    /// `seq` of the store the reader took last. Only the reader touches it.
    taken: AtomicU64,
}

impl<const N: usize> Default for SeqWords<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// How a store writes each word. A mutant stores them `Relaxed`, which lets
/// a take read a later store's word without seeing its odd `seq`.
const WORD_STORE: Ordering = if cfg!(loom_mutant = "relaxed_word_stores") {
    Ordering::Relaxed
} else {
    Ordering::Release
};

impl<const N: usize> SeqWords<N> {
    /// Nothing stored yet: a take returns nothing.
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            words: zeroed_words(),
            taken: AtomicU64::new(0),
        }
    }

    /// Store `words` over the last store. Never parks.
    #[inline]
    pub fn store(&self, words: [u64; N]) {
        self.store_with(words, || {});
    }

    /// [`Self::store`], with `mid_store` run after the first word, while
    /// this store holds the claim: where a take can find a store in
    /// progress. Tests take there.
    #[inline]
    pub fn store_with(&self, words: [u64; N], mid_store: impl FnOnce()) {
        let mut seq = self.seq.load(Ordering::Relaxed);
        loop {
            if seq & 1 == 1 {
                // Another store holds the claim.
                spin_loop();
                seq = self.seq.load(Ordering::Relaxed);
                continue;
            }
            match self.seq.compare_exchange_weak(
                seq,
                seq.wrapping_add(1),
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => seq = current,
            }
        }
        let mut mid_store = Some(mid_store);
        for (cell, word) in self.words.iter().zip(words) {
            cell.store(word, WORD_STORE);
            if let Some(mid_store) = mid_store.take() {
                mid_store();
            }
        }
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    /// The words stored since the last take, if a whole store can be read
    /// now. One thread takes. Never waits.
    #[inline]
    pub fn take(&self) -> Option<[u64; N]> {
        self.take_with(|| {})
    }

    /// [`Self::take`], with `mid_take` run after the first word: where a
    /// store can race it. Tests store there.
    #[inline]
    pub fn take_with(&self, mid_take: impl FnOnce()) -> Option<[u64; N]> {
        let seq = self.seq.load(Ordering::Acquire);
        if seq & 1 == 1 || seq == self.taken.load(Ordering::Relaxed) {
            // A store is in progress, or nothing was stored since the last
            // take.
            return None;
        }
        let mut mid_take = Some(mid_take);
        let mut words = [0; N];
        for (word, cell) in words.iter_mut().zip(&self.words) {
            *word = cell.load(Ordering::Acquire);
            if let Some(mid_take) = mid_take.take() {
                mid_take();
            }
        }
        #[cfg(not(loom_mutant = "take_skips_seq_recheck"))]
        if self.seq.load(Ordering::Relaxed) != seq {
            // A store began since the first read.
            return None;
        }
        self.taken.store(seq, Ordering::Relaxed);
        Some(words)
    }
}
