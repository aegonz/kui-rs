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
    AtomicU32, AtomicU64, OnceLock, Ordering, Thread, current, park, spin_loop, zeroed_words,
};

/// Bit 31 of a wake word, the word's own: set by the waiter's first
/// registration and never cleared. No value a caller reads carries it, and
/// callers' bits are 0 to 30.
const REGISTERED: u32 = 1 << 31;

/// How a signal sets its bits. The release half publishes what the caller
/// stored before signalling to the waiter, which reads the bit with
/// `Acquire`. The acquire half, when the signal reads bit 31, makes the
/// registered waiter's `Thread` visible. `SeqCst` would add nothing: the
/// pairing needs no order beyond the word's own modification order. One
/// mutant drops the acquire half, another the release half.
const SIGNAL: Ordering = if cfg!(loom_mutant = "signal_skips_acquire") {
    Ordering::Release
} else if cfg!(loom_mutant = "signal_skips_release") {
    Ordering::Acquire
} else {
    Ordering::AcqRel
};

/// How the waiter's first registration sets bit 31. The release half makes
/// the waiter's `Thread` visible to a signal that reads the bit. The acquire
/// half makes visible what a signaller published before a bit this reads,
/// because the first wait checks the word as this read it. A mutant sets the
/// bit `Relaxed`, so a signal that reads it need not see the `Thread`.
const REGISTER: Ordering = if cfg!(loom_mutant = "relaxed_registration") {
    Ordering::Relaxed
} else {
    Ordering::AcqRel
};

/// A word of wake bits with one parked waiter.
///
/// Any thread sets bits ([`Self::signal`]). One thread, registered by its
/// first [`Self::wait`], parks until a bit is set, then clears the bits it
/// handles ([`Self::clear`]). What each of bits 0 to 30 means is the
/// owner's. Bit 31 is reserved: the word keeps the waiter's registration
/// there, and no value a caller reads carries it.
///
/// Bits coalesce, so a burst of signals costs one wake, and only a signal
/// that sets a clear bit unparks. The rule is per bit, not per word: a
/// signal that sets a clear bit unparks even when other bits are set. A
/// signaller descheduled between its `fetch_or` and its unpark therefore
/// delays only later signals of the bits it set, which skip their unpark,
/// and never a signal of another bit. The price is a second unpark when two
/// bits race onto an empty word.
///
/// A signal and the waiter's registration pair through the word itself.
/// The waiter's first registration publishes its `Thread`, then sets bit 31
/// with an `AcqRel` `fetch_or`. A signal sets its bits with an `AcqRel`
/// `fetch_or`, and unparks the waiter only when the word it replaced has
/// bit 31. Both are read-modify-writes of one location, so the word's
/// modification order orders them, and each reads the last value before it
/// in that order:
/// - A signal after the registration reads bit 31, which synchronizes it
///   with the registration, so it sees the waiter's `Thread` and unparks it.
/// - A signal before the registration leaves its bit in the value the
///   registration reads, so the waiter's next read of the word sees the bit
///   (coherence: a thread never reads a value older than one it wrote) and
///   it does not park.
///
/// A later wait reads the word once. A signal that read missed comes after
/// the registration in the word's order, so it unparks the thread, whose
/// park then returns at once. No fence takes part, so ThreadSanitizer sees
/// the pairing and loom checks it exactly.
///
/// A signal raised while the waiter runs leaves a park token behind; `wait`
/// re-checks the bits after every unpark, so it absorbs that token and
/// returns only when a bit is set. A signal never takes a lock and never
/// blocks, whatever the waiter is doing.
#[derive(Debug)]
pub struct WakeBits {
    /// The caller bits, and bit 31 once the waiter has registered.
    bits: AtomicU32,
    /// The waiting thread, published by its first wait before bit 31 is set.
    /// One thread waits.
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
    /// any thread; never blocks and takes no lock. `bits` names bits 0 to 30
    /// only: bit 31 is the word's own, which a debug assertion checks.
    #[inline]
    pub fn signal(&self, bits: u32) {
        self.signal_with(bits, || {});
    }

    /// [`Self::signal`], with `before_unpark` run when the signal set a clear
    /// bit, just before it unparks the waiter, whether or not a waiter has
    /// registered yet: where a test can stand in for a waiter that handles
    /// the wake at once.
    ///
    /// A signal whose bits were all set skips the unpark. That is safe: only
    /// a signal sets bits, and they stay set until the waiter clears them.
    /// The signal that set them either found the waiter registered and
    /// unparked it after its own `fetch_or`, or came before the
    /// registration, which then read them. A waiter that saw no bit is
    /// therefore unparked by that setter, and one that sees a bit returns
    /// without parking.
    #[inline]
    pub fn signal_with(&self, bits: u32, before_unpark: impl FnOnce()) {
        debug_assert_eq!(bits & REGISTERED, 0, "bit 31 of a wake word is reserved");
        let prev = self.bits.fetch_or(bits, SIGNAL);
        // A mutant unparks even when every bit was set already.
        if prev & bits == bits && !cfg!(loom_mutant = "signal_always_unparks") {
            return;
        }
        before_unpark();
        // With bit 31 in the word this replaced, the registration came
        // first in the word's modification order, and this `fetch_or`, by
        // reading the bit, synchronized with it: the waiter's `Thread` is
        // visible here. Without it, the registration comes after this
        // `fetch_or` and reads these bits, so the waiter does not park on
        // them and needs no unpark.
        #[cfg(not(loom_mutant = "signal_skips_unpark"))]
        if prev & REGISTERED != 0
            && let Some(waiter) = self.waiter.get()
        {
            waiter.unpark();
        }
    }

    /// Park the calling thread, the waiter, until a bit is set. Returns at
    /// once when one already is. The first wait registers the thread
    /// ([`Self::register_waiter`]).
    ///
    /// A park token left by a signal that found the thread running is
    /// absorbed: `wait` re-checks the bits after every unpark and returns
    /// only when a bit is set.
    #[inline]
    pub fn wait(&self) {
        // One read serves both checks: bit 31 says whether this thread has
        // registered, the other bits whether it parks.
        let mut word = self.bits.load(Ordering::Acquire);
        if word & REGISTERED == 0 {
            // The first wait checks the word as its registration read it,
            // not as this earlier read did: a signal between the two found
            // no waiter to unpark, and the registration reads its bit. A
            // mutant checks the earlier read.
            let registered = self.register();
            word = if cfg!(loom_mutant = "wait_checks_before_registering") {
                word
            } else {
                registered
            };
        } else {
            debug_assert!(self.is_waiter(), "one thread waits on a wake word");
        }
        #[cfg(not(loom_mutant = "wait_skips_recheck"))]
        while word & !REGISTERED == 0 {
            park();
            word = self.bits.load(Ordering::Acquire);
        }
        #[cfg(loom_mutant = "wait_skips_recheck")]
        if word & !REGISTERED == 0 {
            park();
        }
    }

    /// Register the calling thread as the waiter, unless it has registered
    /// already (the first wait does). A timed wait built on
    /// [`Self::pending`] calls it before its first read, so every signal
    /// that read misses unparks the thread.
    ///
    /// Only the first registration writes the word. A later one reads bit
    /// 31, which this thread's own registration set and nothing clears; a
    /// thread never reads a value older than one it wrote, so it finds the
    /// bit set and does nothing more, with no read-modify-write and no
    /// fence. It reads the word rather than the registered `Thread` because
    /// a wait reads the word anyway: there the check costs no extra read.
    #[inline]
    pub fn register_waiter(&self) {
        if self.bits.load(Ordering::Relaxed) & REGISTERED == 0 {
            self.register();
        } else {
            debug_assert!(self.is_waiter(), "one thread waits on a wake word");
        }
    }

    /// The first registration: publish the calling thread as the waiter,
    /// then set bit 31 ([`REGISTER`] says why it is `AcqRel`). Returns the
    /// word as the registration left it.
    #[cold]
    fn register(&self) -> u32 {
        let waiter = self.waiter.get_or_init(current);
        debug_assert_eq!(
            waiter.id(),
            current().id(),
            "one thread waits on a wake word"
        );
        // A signal whose `fetch_or` comes after this one in the word's
        // modification order reads bit 31, sees `waiter` and unparks it. One
        // that came before left its bits in the value this reads, which the
        // first wait checks and no later read by this thread predates, so
        // the waiter does not park on them.
        self.bits.fetch_or(REGISTERED, REGISTER) | REGISTERED
    }

    /// Whether the calling thread is the registered waiter (debug checks).
    fn is_waiter(&self) -> bool {
        self.waiter
            .get()
            .is_some_and(|waiter| waiter.id() == current().id())
    }

    /// The bits set now, without clearing them. Never bit 31.
    #[inline]
    pub fn pending(&self) -> u32 {
        self.bits.load(Ordering::Acquire) & !REGISTERED
    }

    /// Clear `bits` and return the word as it was before, without bit 31,
    /// which stays set whatever `bits` names. Only the waiter clears: a bit
    /// it leaves set stays set, and keeps every later wait from parking.
    #[inline]
    pub fn clear(&self, bits: u32) -> u32 {
        self.bits.fetch_and(!bits | REGISTERED, Ordering::AcqRel) & !REGISTERED
    }
}

/// A sequence lock over `N` words, taken by one thread and stored by any,
/// where neither side ever parks.
///
/// `seq` only grows. It is odd while a store is in progress and even
/// otherwise, and an even `seq` names the store that finished last. A store
/// claims the odd `seq` with a compare-exchange before it writes, so two
/// storing threads never interleave their words. In production one thread
/// stores into a window: its link source's, the view link's `kui-link-rl`
/// run-loop thread or the grid's `kui-link` thread, chosen once when the
/// window is created. `store` takes `&self`, so the claim keeps a second
/// writer sound all the same, as when a test ticks a window by hand beside
/// the process link thread. A losing store spins for the length of the
/// other, a few word stores.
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

// Under `--cfg loom` this module's atomics are loom's, which only run inside
// `loom::model`; the loom models check the hand-offs there.
#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::{REGISTERED, WakeBits};
    use crate::counted;

    /// The longest park the tests ask for, twice [`LATE`]: only a failing
    /// run (a park a signal did not end, or a lost unpark) spends it.
    const PARK: Duration = Duration::from_secs(10);

    /// The bound a park's return is judged by, in time counted over the
    /// call ([`counted`]): the 5 s the test held on the wall before it
    /// counted. A stop of the test process counts at most a poll gap's
    /// cap, so only a park nothing ended in time reaches it. A try a stop
    /// spoiled (5 s on the wall, less counted, where a park that ran out
    /// could hide) is made again. The tests judge each park before they
    /// read the word again, as a lost unpark leaves the signal's bit set
    /// by the time the park runs out.
    const LATE: Duration = Duration::from_secs(5);

    /// The registration bit never reaches a caller. Once a wait has
    /// registered the thread, `pending` and the word `clear` returns leave
    /// bit 31 out, and a full `clear` leaves the registration in place: a
    /// later signal still unparks the thread, which parks without
    /// registering again, as a timed wait built on `pending` does between
    /// its reads.
    #[test]
    fn the_registration_bit_never_reaches_a_caller() {
        counted::unspoiled(registration_try);
    }

    /// One try of [`the_registration_bit_never_reaches_a_caller`]; `None`
    /// when a stop spoiled it.
    fn registration_try() -> Option<()> {
        const LOW: u32 = 1 << 0;
        const HIGH: u32 = 1 << 30;
        let wake = Arc::new(WakeBits::new());
        let registered = |wake: &WakeBits| wake.bits.load(Ordering::Relaxed) & REGISTERED != 0;
        wake.signal(LOW);
        // Returns at once on the pending bit, and registers this thread.
        wake.wait();
        assert!(registered(&wake), "the first wait sets bit 31");
        assert_eq!(wake.pending(), LOW, "pending leaves bit 31 out");
        assert_eq!(wake.clear(!0), LOW, "clear returns the word without bit 31");
        assert_eq!(wake.pending(), 0, "a full clear clears every caller bit");
        assert_eq!(wake.clear(!0), 0, "an empty word reads as empty");
        assert!(registered(&wake), "a full clear leaves bit 31 set");
        let signaller = {
            let wake = Arc::clone(&wake);
            std::thread::spawn(move || {
                // Most runs signal while this thread is parked below.
                std::thread::sleep(Duration::from_millis(20));
                wake.signal(HIGH);
            })
        };
        while wake.pending() == 0 {
            let ((), took) = counted::while_running(|| std::thread::park_timeout(PARK));
            if took.spoiled(LATE) {
                signaller.join().expect("signaller");
                return None;
            }
            assert!(
                took.counted < LATE,
                "a signal after a full clear did not unpark the registered waiter"
            );
        }
        assert_eq!(wake.clear(!0), HIGH, "the later signal's bit, alone");
        signaller.join().expect("signaller");
        Some(())
    }

    /// Bit 31 is the word's own, so a signal that names it is a caller's
    /// bug, which a debug assertion catches.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "bit 31 of a wake word is reserved")]
    fn a_signal_of_the_reserved_bit_fails_a_debug_assertion() {
        WakeBits::new().signal(REGISTERED);
    }
}
