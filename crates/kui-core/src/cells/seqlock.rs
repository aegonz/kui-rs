//! Single-writer, multi-reader word-group seqlock (1 to 4 `u64` words).
//!
//! [`WordGroup`] is the lock-free, mark-free storage shared by [`super::Latest`]
//! (a window-tracked cell in `kui-core`) and multi-reader latest tables in
//! `kui-tokio`.
//!
//! One writer stores whole values without blocking; any number of readers copy
//! the newest whole value and never see half of two stores. Neither side takes
//! a lock or allocates.
//!
//! The value travels as 1 to 4 atomic words, so a read overlapping a store
//! races on atomics rather than plain memory. Each slot carries a monotone
//! sequence word (`seq`):
//! - bit 0 (`WRITING`): set while a multi-word store is in progress;
//! - bit 1 (`PRESENT`): set while the group holds a value, clear when empty;
//! - bits 2..64: generation counter, advanced on every multi-word write and
//!   every presence transition.
//!
//! A multi-word store sets `seq` odd (`Relaxed`), stores each active word
//! (`Release`), then sets `seq` to the next even `PRESENT` value (`Release`).
//! A reader loads `seq` (`Acquire`), checks it is even (and `PRESENT` for
//! [`WordGroup::try_read`]), loads each active word (`Acquire`), then loads
//! `seq` (`Relaxed`): any word read from a newer store synchronizes-with that
//! store and makes the odd `seq` visible to the second load, so the reader
//! sees `seq` move and retries.
//!
//! A one-word group skips the write-in-progress spin: once `PRESENT`, steady
//! writes perform a single `Release` store on word 0 without touching `seq`,
//! and [`WordGroup::read`] performs a single `Acquire` load on word 0.
//! [`WordGroup::try_read`] checks `seq` before and after the word load so a
//! concurrent `clear` followed by a rewrite remains linearizable while steady
//! writes still retry zero times.

use super::sync::{AtomicU64, Ordering, spin_loop};

/// Bit 0 of `seq`: set while a multi-word store is in progress.
const WRITING: u64 = 1;
/// Bit 1 of `seq`: set while the group holds a value (clear when empty).
const PRESENT: u64 = 2;
/// Generation step (bits 2..64).
const STEP: u64 = 4;

/// Next even `PRESENT` sequence value after a stable even `seq`.
#[inline]
const fn next_present(seq: u64) -> u64 {
    (seq & !3).wrapping_add(STEP) | PRESENT
}

/// Next even empty sequence value after a `PRESENT` even `seq`.
#[inline]
const fn next_empty(seq: u64) -> u64 {
    seq.wrapping_add(PRESENT)
}

/// A single-writer, multi-reader seqlock over 1 to 4 `u64` words.
///
/// **Single writer.** [`Self::write`] and [`Self::clear`] require external
/// single-writer serialization (for example, one owning writer handle whose
/// methods take `&mut self`). Calling them concurrently from two threads is
/// memory-safe (every field is atomic) but breaks the sequence protocol and
/// may yield torn reads.
#[derive(Debug)]
pub struct WordGroup {
    /// Monotone sequence state; even when idle, odd while a multi-word write
    /// is in progress, with bit 1 (`PRESENT`) recording whether a value is
    /// stored.
    seq: AtomicU64,
    words: [AtomicU64; 4],
    /// Active word count, 1 to 4.
    n: usize,
}

impl WordGroup {
    /// A group holding `words` (`n` active words, 1 to 4), marked present.
    ///
    /// # Panics
    ///
    /// If `n` is not in `1..=4`.
    #[must_use]
    pub fn new(n: usize, words: [u64; 4]) -> Self {
        assert!(
            (1..=4).contains(&n),
            "a WordGroup carries one to four words"
        );
        Self {
            seq: AtomicU64::new(PRESENT),
            words: words.map(AtomicU64::new),
            n,
        }
    }

    /// An empty group of `n` active words (1 to 4): [`Self::try_read`] returns
    /// `None` until the first [`Self::write`].
    ///
    /// # Panics
    ///
    /// If `n` is not in `1..=4`.
    #[must_use]
    pub fn empty(n: usize) -> Self {
        assert!(
            (1..=4).contains(&n),
            "a WordGroup carries one to four words"
        );
        Self {
            seq: AtomicU64::new(0),
            words: [0; 4].map(AtomicU64::new),
            n,
        }
    }

    /// How many words this group stores and loads (1 to 4).
    #[must_use]
    pub const fn word_count(&self) -> usize {
        self.n
    }

    /// The newest whole store's words, for a group that is always populated
    /// (created with [`Self::new`] and never cleared, such as [`super::Latest`]).
    ///
    /// A one-word group reads word 0 with a single `Acquire` load and never
    /// touches `seq`. Multi-word groups spin while a store is in progress.
    #[must_use]
    #[inline]
    pub fn read(&self) -> [u64; 4] {
        if self.n == 1 {
            return [self.words[0].load(Ordering::Acquire), 0, 0, 0];
        }
        self.read_loop(false)
            .expect("read_loop(false) always returns Some")
    }

    /// The newest whole store's words, or `None` if the group is empty (never
    /// written or cleared by [`Self::clear`]).
    ///
    /// Never blocks on a quiet writer and never returns a torn read across
    /// active words. Spins only while a concurrent multi-word store (or a
    /// concurrent `clear` + rewrite transition) is in progress.
    #[must_use]
    #[inline]
    pub fn try_read(&self) -> Option<[u64; 4]> {
        self.read_loop(true)
    }

    #[inline]
    fn read_loop(&self, check_present: bool) -> Option<[u64; 4]> {
        let n = self.n;
        loop {
            let seq = self.seq.load(Ordering::Acquire);
            if seq & WRITING == 0 {
                if check_present && seq & PRESENT == 0 {
                    return None;
                }
                let mut words = [0; 4];
                for (word, cell) in words.iter_mut().zip(&self.words).take(n) {
                    *word = cell.load(Ordering::Acquire);
                }
                if self.seq.load(Ordering::Relaxed) == seq {
                    return Some(words);
                }
            }
            spin_loop();
        }
    }

    /// Store `words` and mark the group present (single writer only).
    ///
    /// For a one-word group that is already present, this stores only word 0
    /// (`Release`) and leaves `seq` untouched.
    #[inline]
    pub fn write(&self, words: [u64; 4]) {
        let n = self.n;
        let seq = self.seq.load(Ordering::Relaxed);
        debug_assert_eq!(
            seq & WRITING,
            0,
            "WordGroup::write requires single-writer serialization"
        );
        if n == 1 {
            self.words[0].store(words[0], Ordering::Release);
            if seq & PRESENT == 0 {
                self.seq.store(seq.wrapping_add(PRESENT), Ordering::Release);
            }
            return;
        }
        let odd = seq.wrapping_add(WRITING);
        let done = next_present(seq);
        self.seq.store(odd, Ordering::Relaxed);
        for (cell, word) in self.words.iter().zip(words).take(n) {
            cell.store(word, Ordering::Release);
        }
        self.seq.store(done, Ordering::Release);
    }

    /// Mark the group empty (single writer only).
    ///
    /// Returns `true` if a value was cleared, or `false` if the group was
    /// already empty (performing no atomic store in that case).
    #[inline]
    pub fn clear(&self) -> bool {
        let seq = self.seq.load(Ordering::Relaxed);
        debug_assert_eq!(
            seq & WRITING,
            0,
            "WordGroup::clear requires single-writer serialization"
        );
        if seq & PRESENT == 0 {
            return false;
        }
        self.seq.store(next_empty(seq), Ordering::Release);
        true
    }

    /// Current sequence word, for unit tests verifying the one-word fast path.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn seq_relaxed(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn empty_write_clear_and_rewrite_round_trip_for_every_width() {
        for n in 1..=4 {
            let group = WordGroup::empty(n);
            assert_eq!(group.word_count(), n);
            assert_eq!(group.try_read(), None);
            assert!(!group.clear(), "clearing an empty group is a no-op");

            let first = [10, 20, 30, 40];
            group.write(first);
            let mut want = [0; 4];
            want[..n].copy_from_slice(&first[..n]);
            assert_eq!(group.try_read(), Some(want));
            assert_eq!(group.read(), want);

            assert!(group.clear());
            assert_eq!(group.try_read(), None);
            assert!(!group.clear());

            let second = [11, 22, 33, 44];
            group.write(second);
            want = [0; 4];
            want[..n].copy_from_slice(&second[..n]);
            assert_eq!(group.try_read(), Some(want));
        }
    }

    #[test]
    fn one_word_steady_writes_leave_seq_unchanged() {
        let group = WordGroup::new(1, [1, 0, 0, 0]);
        let before = group.seq_relaxed();
        group.write([2, 0, 0, 0]);
        group.write([3, 0, 0, 0]);
        assert_eq!(group.read(), [3, 0, 0, 0]);
        assert_eq!(group.try_read(), Some([3, 0, 0, 0]));
        assert_eq!(group.seq_relaxed(), before);
    }

    #[test]
    fn sequence_transitions_preserve_bits_across_u64_wraparound() {
        let empty_max = u64::MAX - 3; // 0xffff_ffff_ffff_fffc (% 4 == 0)
        assert_eq!(empty_max & WRITING, 0);
        assert_eq!(empty_max & PRESENT, 0);
        let odd_from_empty = empty_max.wrapping_add(WRITING);
        assert_eq!(odd_from_empty & WRITING, WRITING);
        let present_after_empty = next_present(empty_max);
        assert_eq!(present_after_empty, PRESENT);
        assert_eq!(present_after_empty & WRITING, 0);
        assert_eq!(present_after_empty & PRESENT, PRESENT);

        let present_max = u64::MAX - 1; // 0xffff_ffff_ffff_fffe (% 4 == 2)
        assert_eq!(present_max & WRITING, 0);
        assert_eq!(present_max & PRESENT, PRESENT);
        let odd_from_present = present_max.wrapping_add(WRITING);
        assert_eq!(odd_from_present & WRITING, WRITING);
        let present_after_present = next_present(present_max);
        assert_eq!(present_after_present, PRESENT);
        let empty_after_present = next_empty(present_max);
        assert_eq!(empty_after_present, 0);
        assert_eq!(empty_after_present & WRITING, 0);
        assert_eq!(empty_after_present & PRESENT, 0);
    }

    #[test]
    #[should_panic(expected = "a WordGroup carries one to four words")]
    fn zero_words_panics() {
        let _ = WordGroup::empty(0);
    }

    #[test]
    #[should_panic(expected = "a WordGroup carries one to four words")]
    fn five_words_panics() {
        let _ = WordGroup::new(5, [0; 4]);
    }
}
