//! Single-writer, multi-reader word-group seqlock (1 to 4 `u64` words).
//!
//! [`WordGroup`] is the lock-free, mark-free storage shared by [`super::Latest`]
//! (a window-tracked cell in `kui-core`) and multi-reader latest tables in
//! `kui-tokio`.
//!
//! One writer stores whole values without blocking; any number of readers copy
//! the newest whole value and never see half of two stores. Neither side takes
//! a lock or allocates, and a reader never waits for a writer that stopped in
//! the middle of a store.
//!
//! The value travels as 1 to 4 atomic words, so a read overlapping a store
//! races on atomics rather than plain memory. A group of two or more words
//! keeps two copies of its words, and a monotone sequence word (`seq`) names
//! the copy that holds the newest whole store:
//! - bit 0 (`COPY`): the copy readers read;
//! - bit 1 (`PRESENT`): set while the group holds a value, clear when empty;
//! - bits 2..64: generation counter, advanced on every multi-word write and
//!   every presence transition.
//!
//! A multi-word store writes each active word of the other copy (`Release`),
//! then publishes it with one store of `seq` (`Release`): the next generation,
//! `PRESENT`, and the other copy's bit. A reader loads `seq` (`Acquire`),
//! checks `PRESENT` for [`WordGroup::try_read`], loads each active word of the
//! copy `seq` names (`Acquire`), then loads `seq` again (`Relaxed`) and keeps
//! the words if it has not moved.
//!
//! The writer writes the copy readers read only after it has published the
//! other one, so a store in progress never touches the words a reader loads.
//! A writer preempted in the middle of a store (a thread at a lower priority
//! than the UI's, say) holds no reader up: readers keep reading the last
//! published copy (F-798e). A read retries only when the writer published
//! during it, that is, when the writer made progress. It is never two stores'
//! words: a word the reader loaded from a later store synchronizes-with that
//! store, which the writer made after a publish, so the second `seq` load sees
//! the publish and the read retries. This is the double-buffered ("latch")
//! seqlock with one publish a store, as a store writes one copy.
//!
//! A writer that finishes a store during every try can still hold a reader in
//! its retries, so [`WordGroup::read_within`] and [`WordGroup::read_within_into`]
//! bound them: a window's drain (which uses `read_within_into`) gives up after
//! its tries (`latest::CAPTURE_TRIES`) and keeps the value it captured before.
//!
//! Every ordering is needed: a word load must be `Acquire` (it stands in for
//! the fence a Boehm-style reader puts before its re-check), and so must the
//! first `seq` load; a word store must be `Release` (a reader that loads the
//! word then sees the publish the writer made before it). The second `seq`
//! load may be `Relaxed`. On AArch64 that is `ldapr`/`ldar` for the loads and
//! `stlr` for the stores, with no barrier instruction.
//!
//! A one-word group needs no copies: once `PRESENT`, steady writes perform a
//! single `Release` store on word 0 without touching `seq`, and
//! [`WordGroup::read`] performs a single `Acquire` load on word 0.
//! [`WordGroup::try_read`] checks `seq` before and after the word load so a
//! concurrent `clear` followed by a rewrite remains linearizable while steady
//! writes still retry zero times. Its `COPY` bit stays clear, and its
//! empty-to-present write sets `PRESENT` without a new generation (the
//! `clear` before it made one).

use super::sync::{AtomicU64, Ordering, spin_loop};

/// Bit 0 of `seq`: the copy that holds the newest whole store (0 or 1).
const COPY: u64 = 1;
/// Bit 1 of `seq`: set while the group holds a value (clear when empty).
const PRESENT: u64 = 2;
/// Generation step (bits 2..64).
const STEP: u64 = 4;

/// The sequence value that publishes the other copy after `seq`: one
/// generation on, `PRESENT`.
#[inline]
const fn next_present(seq: u64) -> u64 {
    (seq & !3).wrapping_add(STEP) | PRESENT | ((seq & COPY) ^ COPY)
}

/// Next empty sequence value after a `PRESENT` `seq`: one generation on,
/// with the same copy.
#[inline]
const fn next_empty(seq: u64) -> u64 {
    seq.wrapping_add(PRESENT)
}

/// A read try that saw the writer publish during it.
struct Raced;

/// A single-writer, multi-reader seqlock over 1 to 4 `u64` words.
///
/// **Single writer.** [`Self::write`] and [`Self::clear`] require external
/// single-writer serialization (for example, one owning writer handle whose
/// methods take `&mut self`). Calling them concurrently from two threads is
/// memory-safe (every field is atomic) but breaks the sequence protocol and
/// may yield torn reads. Nothing detects it: a store has no in-progress
/// state another store could see.
///
/// Laid out `seq`, `n`, then the copies, so a one-word read (`n`, then
/// `words[0][0]`) stays within the group's first 24 bytes.
#[derive(Debug)]
#[repr(C)]
pub struct WordGroup {
    /// Monotone sequence state: the copy readers read, whether a value is
    /// stored (`PRESENT`), and the generation.
    seq: AtomicU64,
    /// Active word count, 1 to 4.
    n: usize,
    /// The two copies of the words; a one-word group uses `words[0][0]`.
    words: [[AtomicU64; 4]; 2],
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
            n,
            words: [words.map(AtomicU64::new), [0; 4].map(AtomicU64::new)],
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
            n,
            words: [[0; 4].map(AtomicU64::new), [0; 4].map(AtomicU64::new)],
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
    /// touches `seq`. A multi-word read never waits for a store in progress;
    /// it retries only while the writer finishes a store during each try.
    #[must_use]
    #[inline]
    pub fn read(&self) -> [u64; 4] {
        if self.n == 1 {
            return [self.words[0][0].load(Ordering::Acquire), 0, 0, 0];
        }
        loop {
            if let Ok(Some(words)) = self.try_once(false) {
                return words;
            }
            spin_loop();
        }
    }

    /// [`Self::read`] in at most `tries` tries (at least one): `None` when
    /// the writer finished a store during every try, for a reader that keeps
    /// an earlier value rather than wait (a window's drain).
    ///
    /// A one-word group always returns its word.
    #[must_use]
    #[inline]
    pub fn read_within(&self, tries: u32) -> Option<[u64; 4]> {
        let mut words = [0; 4];
        self.read_within_into(tries, &mut words).then_some(words)
    }

    /// [`Self::read_within`] into `out`: `false`, leaving `out` as it was,
    /// when the writer finished a store during every try.
    ///
    /// The retries stay inline, so a caller that inlines this calls
    /// nothing: a window's capture stays a leaf function, with no stack
    /// frame and no copy of the words through the stack. An out-of-line
    /// retry cost each capture about 4 instructions, one-word cells
    /// included (F-798e's step trace).
    #[must_use]
    #[inline]
    pub fn read_within_into(&self, tries: u32, out: &mut [u64; 4]) -> bool {
        if self.n == 1 {
            *out = [self.words[0][0].load(Ordering::Acquire), 0, 0, 0];
            return true;
        }
        let mut left = tries.max(1);
        loop {
            if let Ok(Some(words)) = self.try_once(false) {
                *out = words;
                return true;
            }
            left -= 1;
            if left == 0 {
                return false;
            }
            spin_loop();
        }
    }

    /// The newest whole store's words, or `None` if the group is empty (never
    /// written or cleared by [`Self::clear`]).
    ///
    /// Never blocks on a quiet writer or on a store in progress, and never
    /// returns a torn read across active words. Retries only while the
    /// writer finishes a store (or a `clear` and a rewrite) during each try.
    #[must_use]
    #[inline]
    pub fn try_read(&self) -> Option<[u64; 4]> {
        loop {
            if let Ok(words) = self.try_once(true) {
                return words;
            }
            spin_loop();
        }
    }

    /// One read try: the published copy's words, `Ok(None)` for an empty
    /// group when `check_present`, or `Err(Raced)` when `seq` moved during
    /// the try.
    #[inline]
    fn try_once(&self, check_present: bool) -> Result<Option<[u64; 4]>, Raced> {
        let seq = self.seq.load(Ordering::Acquire);
        if check_present && seq & PRESENT == 0 {
            return Ok(None);
        }
        let copy = &self.words[(seq & COPY) as usize];
        let mut words = [0; 4];
        for (word, cell) in words.iter_mut().zip(copy).take(self.n) {
            *word = cell.load(Ordering::Acquire);
        }
        #[cfg(all(test, not(loom), debug_assertions))]
        hooks::mid_read();
        if self.seq.load(Ordering::Relaxed) == seq {
            Ok(Some(words))
        } else {
            Err(Raced)
        }
    }

    /// Store `words` and mark the group present (single writer only).
    ///
    /// For a one-word group that is already present, this stores only word 0
    /// (`Release`) and leaves `seq` untouched. A multi-word group writes the
    /// copy readers do not read, then publishes it.
    #[inline]
    pub fn write(&self, words: [u64; 4]) {
        let n = self.n;
        let seq = self.writer_seq();
        if n == 1 {
            self.words[0][0].store(words[0], Ordering::Release);
            if seq & PRESENT == 0 {
                self.seq.store(seq.wrapping_add(PRESENT), Ordering::Release);
            }
            return;
        }
        let next = next_present(seq);
        let copy = &self.words[(next & COPY) as usize];
        for (cell, word) in copy.iter().zip(words).take(n) {
            cell.store(word, Ordering::Release);
        }
        #[cfg(all(test, not(loom), debug_assertions))]
        hooks::mid_write();
        self.seq.store(next, Ordering::Release);
    }

    /// Mark the group empty (single writer only).
    ///
    /// Returns `true` if a value was cleared, or `false` if the group was
    /// already empty (performing no atomic store in that case).
    #[inline]
    pub fn clear(&self) -> bool {
        let seq = self.writer_seq();
        if seq & PRESENT == 0 {
            return false;
        }
        self.seq.store(next_empty(seq), Ordering::Release);
        true
    }

    /// `seq` as the writer reads it before a store or a clear. Only the
    /// writer stores `seq`, so a `Relaxed` load.
    #[cfg(not(all(test, loom)))]
    #[inline]
    fn writer_seq(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }

    /// Under loom, the writer's read of `seq` is an unsync load. Loom then
    /// checks that no other store races it (the single writer), and the
    /// readers' `seq` loads stay the last access it sees when the publish
    /// comes. Loom keeps one last access per atomic for its partial-order
    /// reduction, so a plain load here would hide them, and a model whose
    /// reader runs first would explore one schedule.
    #[cfg(all(test, loom))]
    fn writer_seq(&self) -> u64 {
        // SAFETY: only the single writer stores `seq`, and the writer is
        // the caller, so no store races this load. `write` and `clear` are
        // safe, and one writer is the caller's contract: a second writer
        // breaking it makes loom panic on the race, not undefined behaviour.
        unsafe { self.seq.unsync_load() }
    }

    /// Current sequence word, for unit tests verifying the one-word fast path.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn seq_relaxed(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }
}

/// Test hooks, run on the calling thread: inside a multi-word store, after
/// its words and before its publish, and inside each read try, after its
/// word loads and before its second `seq` load. A test parks a writer in
/// the middle of a store, or lands stores in the middle of a read. Debug
/// test builds only, so a release measurement's code is the product's.
#[cfg(all(test, not(loom), debug_assertions))]
pub(crate) mod hooks {
    use std::cell::Cell;
    use std::thread::LocalKey;

    type Hook = Cell<Option<Box<dyn FnMut()>>>;

    thread_local! {
        static MID_WRITE: Hook = const { Cell::new(None) };
        static MID_READ: Hook = const { Cell::new(None) };
    }

    /// Run `hook` inside each multi-word store on this thread, just before
    /// its publish (`None`: stop).
    pub(crate) fn set_mid_write(hook: Option<Box<dyn FnMut()>>) {
        MID_WRITE.set(hook);
    }

    /// Run `hook` inside each read try on this thread, between its word
    /// loads and its second `seq` load (`None`: stop).
    pub(crate) fn set_mid_read(hook: Option<Box<dyn FnMut()>>) {
        MID_READ.set(hook);
    }

    pub(super) fn mid_write() {
        run(&MID_WRITE);
    }

    pub(super) fn mid_read() {
        run(&MID_READ);
    }

    /// Run the hook, taken out while it runs: a store it makes inside a read
    /// try runs no second read hook.
    fn run(key: &'static LocalKey<Hook>) {
        if let Some(mut hook) = key.take() {
            hook();
            key.set(Some(hook));
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    /// `words`' first `n` words, the rest zero: what an `n`-word read returns.
    fn active(n: usize, words: [u64; 4]) -> [u64; 4] {
        let mut want = [0; 4];
        want[..n].copy_from_slice(&words[..n]);
        want
    }

    #[test]
    fn empty_write_clear_and_rewrite_round_trip_for_every_width() {
        for n in 1..=4 {
            let group = WordGroup::empty(n);
            assert_eq!(group.word_count(), n);
            assert_eq!(group.try_read(), None);
            assert!(!group.clear(), "clearing an empty group is a no-op");

            let first = [10, 20, 30, 40];
            group.write(first);
            let want = active(n, first);
            assert_eq!(group.try_read(), Some(want));
            assert_eq!(group.read(), want);
            assert_eq!(group.read_within(1), Some(want));

            assert!(group.clear());
            assert_eq!(group.try_read(), None);
            assert!(!group.clear());

            let second = [11, 22, 33, 44];
            group.write(second);
            assert_eq!(group.try_read(), Some(active(n, second)));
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

    /// Each multi-word store publishes the other copy, one generation on; a
    /// one-word group keeps copy 0 through stores, a clear and a rewrite.
    #[test]
    fn a_store_publishes_the_other_copy() {
        for n in 2..=4 {
            let group = WordGroup::new(n, [1; 4]);
            assert_eq!(group.seq_relaxed() & COPY, 0);
            for k in 2..6 {
                let before = group.seq_relaxed();
                group.write([k; 4]);
                let after = group.seq_relaxed();
                assert_eq!(after & COPY, (before & COPY) ^ COPY, "store {k}, {n} words");
                assert_eq!(after & !3, (before & !3) + STEP, "one generation a store");
                assert_eq!(group.read(), active(n, [k; 4]));
            }
            assert!(group.clear());
            group.write([9; 4]);
            assert_eq!(group.try_read(), Some(active(n, [9; 4])));
        }
        let one = WordGroup::empty(1);
        one.write([5, 0, 0, 0]);
        assert!(one.clear());
        one.write([6, 0, 0, 0]);
        assert_eq!(one.seq_relaxed() & COPY, 0);
        assert_eq!(one.read(), [6, 0, 0, 0]);
    }

    /// A writer stopped in the middle of a store, after its words and before
    /// its publish, holds no reader up (F-798e): every read returns the last
    /// published store at once, and the stopped store lands whole once the
    /// writer runs again. The protocol with one copy and an odd `seq` spins
    /// here until the writer runs.
    #[cfg(debug_assertions)]
    #[test]
    fn a_reader_never_waits_for_a_writer_stopped_inside_a_store() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;

        for n in 2..=4 {
            let group = Arc::new(WordGroup::new(n, [1; 4]));
            let (stopped, at_stop) = mpsc::channel();
            let (go, resume) = mpsc::channel::<()>();
            let writer = {
                let group = Arc::clone(&group);
                std::thread::spawn(move || {
                    hooks::set_mid_write(Some(Box::new(move || {
                        stopped.send(()).unwrap();
                        resume.recv().unwrap();
                    })));
                    group.write([2; 4]);
                })
            };
            at_stop.recv().unwrap();
            let (done, reads) = mpsc::channel();
            let reader = {
                let group = Arc::clone(&group);
                std::thread::spawn(move || {
                    done.send((group.read(), group.try_read(), group.read_within(1)))
                        .unwrap();
                })
            };
            let got = reads.recv_timeout(Duration::from_secs(5));
            go.send(()).unwrap();
            writer.join().unwrap();
            reader.join().unwrap();
            let old = active(n, [1; 4]);
            assert_eq!(
                got.expect("a read waited for the stopped writer"),
                (old, Some(old), Some(old)),
                "{n} words"
            );
            assert_eq!(group.read(), active(n, [2; 4]));
        }
    }

    /// Two stores that finish inside one read try (the second writes the
    /// copy the try read): the try sees `seq` moved, and the read retries
    /// and returns the second store whole.
    #[cfg(debug_assertions)]
    #[test]
    fn a_read_two_stores_finish_inside_retries_and_returns_one_store() {
        use std::cell::Cell;
        use std::rc::Rc;

        for n in 2..=4 {
            let group = Rc::new(WordGroup::new(n, [1; 4]));
            let tries = Rc::new(Cell::new(0_u32));
            {
                let (group, tries) = (Rc::clone(&group), Rc::clone(&tries));
                hooks::set_mid_read(Some(Box::new(move || {
                    tries.set(tries.get() + 1);
                    if tries.get() == 1 {
                        group.write([2; 4]);
                        group.write([3; 4]);
                    }
                })));
            }
            let got = group.read();
            hooks::set_mid_read(None);
            assert_eq!(got, active(n, [3; 4]), "{n} words");
            assert_eq!(
                tries.get(),
                2,
                "the try the stores raced, then one that held"
            );
        }
    }

    /// `read_within` gives up after `tries` tries when a store finishes inside
    /// each, and otherwise returns the store the first quiet try read. A
    /// one-word group never tries twice.
    #[cfg(debug_assertions)]
    #[test]
    fn a_read_within_gives_up_after_its_tries() {
        use std::cell::Cell;
        use std::rc::Rc;

        for (racing, tries) in [(0, 1), (1, 1), (1, 2), (63, 64), (64, 64), (200, 64)] {
            let group = Rc::new(WordGroup::new(4, [0; 4]));
            let count = Rc::new(Cell::new(0_u32));
            {
                let (group, count) = (Rc::clone(&group), Rc::clone(&count));
                hooks::set_mid_read(Some(Box::new(move || {
                    let k = count.get() + 1;
                    count.set(k);
                    if k <= racing {
                        group.write([u64::from(k); 4]);
                    }
                })));
            }
            let got = group.read_within(tries);
            hooks::set_mid_read(None);
            if racing >= tries {
                assert_eq!(got, None, "{racing} racing stores, {tries} tries");
                assert_eq!(count.get(), tries);
            } else {
                assert_eq!(got, Some([u64::from(racing); 4]));
                assert_eq!(count.get(), racing + 1);
            }
        }
        let one = WordGroup::new(1, [7, 0, 0, 0]);
        hooks::set_mid_read(Some(Box::new(|| panic!("a one-word read made a try"))));
        assert_eq!(one.read_within(1), Some([7, 0, 0, 0]));
        hooks::set_mid_read(None);
    }

    #[test]
    fn sequence_transitions_preserve_bits_across_u64_wraparound() {
        // The last generation: empty, with copy 0 or copy 1 published.
        let (empty_0, empty_1) = (u64::MAX - 3, u64::MAX - 2);
        assert_eq!(empty_0 & (COPY | PRESENT), 0);
        assert_eq!(empty_1 & (COPY | PRESENT), COPY);
        assert_eq!(
            next_present(empty_0),
            PRESENT | COPY,
            "generation 0, the other copy"
        );
        assert_eq!(next_present(empty_1), PRESENT);
        // The last generation, present.
        let (present_0, present_1) = (u64::MAX - 1, u64::MAX);
        assert_eq!(next_present(present_0), PRESENT | COPY);
        assert_eq!(next_present(present_1), PRESENT);
        assert_eq!(
            next_empty(present_0),
            0,
            "generation 0, empty, the same copy"
        );
        assert_eq!(next_empty(present_1), COPY);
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
