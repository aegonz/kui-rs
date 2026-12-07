//! `Latest<T: Copy>`: a value written off the UI thread, read as a copy
//! through a sequence lock (design.md §4, Am-5).
//!
//! One writer ([`LatestTx`]) stores whole values; any number of readers
//! copy the newest whole one and never see half of two. Neither side
//! blocks the other: a read that overlaps a store retries.
//!
//! The value travels as up to four atomic words ([`Words`]), so a read that
//! overlaps a store is a race on atomics, not on plain memory. A store makes
//! `seq` odd, stores each word `Release`, then makes `seq` even again,
//! `Release`. A read loads `seq` (`Acquire`), the words (`Acquire`), then
//! `seq` again: a word from a store in progress makes that store's odd
//! `seq` visible to the second load, so the read sees `seq` move and
//! retries. kui-frame's `SeqWords` is the same lock for many writers.
//!
//! A one-word value (a price) skips the lock: one `Release` store and one
//! `Acquire` load, so its read never waits on a store in progress.
//!
//! A window reads the cell through its row table (`Rows`): the value its
//! last drain captured. A cell made for several windows
//! ([`Latest::with_windows`]) marks each window that subscribed to it
//! ([`Latest::subscribe`], see `marks`).

use std::marker::PhantomData;

use super::changed::{CellId, Changes, InWindow};
use super::marks::{CellMarks, Sub, SubscribeError, new_marks};
use super::seqlock::WordGroup;
use super::sync::Arc;

/// A `Copy` value that fits one 64-bit word.
pub trait Word: Copy + Send + 'static {
    /// The value as a word.
    fn to_word(self) -> u64;
    /// The value [`Self::to_word`] made `word` from.
    fn from_word(word: u64) -> Self;
}

macro_rules! integer_words {
    ($($t:ty),*) => {$(
        impl Word for $t {
            fn to_word(self) -> u64 {
                self as u64
            }
            fn from_word(word: u64) -> Self {
                word as Self
            }
        }
    )*};
}

integer_words!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);

impl Word for f32 {
    fn to_word(self) -> u64 {
        u64::from(self.to_bits())
    }
    fn from_word(word: u64) -> Self {
        Self::from_bits(word as u32)
    }
}

impl Word for f64 {
    fn to_word(self) -> u64 {
        self.to_bits()
    }
    fn from_word(word: u64) -> Self {
        Self::from_bits(word)
    }
}

impl Word for bool {
    fn to_word(self) -> u64 {
        u64::from(self)
    }
    fn from_word(word: u64) -> Self {
        word != 0
    }
}

impl Word for crate::input::Modifiers {
    fn to_word(self) -> u64 {
        let mut bits = 0_u64;
        if self.contains(Self::SHIFT) {
            bits |= 1;
        }
        if self.contains(Self::CONTROL) {
            bits |= 1 << 1;
        }
        if self.contains(Self::ALT) {
            bits |= 1 << 2;
        }
        if self.contains(Self::SUPER) {
            bits |= 1 << 3;
        }
        bits
    }

    fn from_word(word: u64) -> Self {
        let mut out = Self::NONE;
        if (word & 1) != 0 {
            out |= Self::SHIFT;
        }
        if (word & (1 << 1)) != 0 {
            out |= Self::CONTROL;
        }
        if (word & (1 << 2)) != 0 {
            out |= Self::ALT;
        }
        if (word & (1 << 3)) != 0 {
            out |= Self::SUPER;
        }
        out
    }
}

/// A `Copy` value a [`Latest`] carries: up to four words. Implemented for
/// every [`Word`], for tuples of two to four of them and for arrays of one
/// to four; implement it for a small struct by hand.
pub trait Words: Copy + Send + 'static {
    /// How many words the value uses, 1 to 4. Only these are stored and
    /// read.
    const WORDS: usize;
    /// The value as words; those past [`Self::WORDS`] are ignored.
    fn to_words(self) -> [u64; 4];
    /// The value [`Self::to_words`] made `words` from.
    fn from_words(words: [u64; 4]) -> Self;
}

impl<T: Word> Words for T {
    const WORDS: usize = 1;
    fn to_words(self) -> [u64; 4] {
        [self.to_word(), 0, 0, 0]
    }
    fn from_words(words: [u64; 4]) -> Self {
        T::from_word(words[0])
    }
}

impl<A: Word, B: Word> Words for (A, B) {
    const WORDS: usize = 2;
    fn to_words(self) -> [u64; 4] {
        [self.0.to_word(), self.1.to_word(), 0, 0]
    }
    fn from_words(w: [u64; 4]) -> Self {
        (A::from_word(w[0]), B::from_word(w[1]))
    }
}

impl<A: Word, B: Word, C: Word> Words for (A, B, C) {
    const WORDS: usize = 3;
    fn to_words(self) -> [u64; 4] {
        [self.0.to_word(), self.1.to_word(), self.2.to_word(), 0]
    }
    fn from_words(w: [u64; 4]) -> Self {
        (A::from_word(w[0]), B::from_word(w[1]), C::from_word(w[2]))
    }
}

impl<A: Word, B: Word, C: Word, D: Word> Words for (A, B, C, D) {
    const WORDS: usize = 4;
    fn to_words(self) -> [u64; 4] {
        [
            self.0.to_word(),
            self.1.to_word(),
            self.2.to_word(),
            self.3.to_word(),
        ]
    }
    fn from_words(w: [u64; 4]) -> Self {
        (
            A::from_word(w[0]),
            B::from_word(w[1]),
            C::from_word(w[2]),
            D::from_word(w[3]),
        )
    }
}

impl<T: Word, const N: usize> Words for [T; N] {
    const WORDS: usize = {
        assert!(N >= 1 && N <= 4, "a Latest carries one to four words");
        N
    };
    fn to_words(self) -> [u64; 4] {
        let mut words = [0; 4];
        for (word, value) in words.iter_mut().zip(self) {
            *word = value.to_word();
        }
        words
    }
    fn from_words(words: [u64; 4]) -> Self {
        std::array::from_fn(|i| T::from_word(words[i]))
    }
}

pub(crate) struct Inner {
    slot: WordGroup,
    pub(crate) marks: CellMarks,
}

impl Inner {
    /// The newest whole store's words. Spins while a store of more than
    /// one word is in progress.
    pub(crate) fn read(&self) -> [u64; 4] {
        self.slot.read()
    }

    /// Store the value's words through the shared word-group seqlock.
    fn write(&self, words: [u64; 4]) {
        self.slot.write(words);
    }
}

/// The read side of a latest-value cell, in one window.
///
/// A window reads it in its phases (`Rd::latest`) or, outside them, with
/// [`Self::get`]: the value its last drain captured. Clones read the same
/// cell in the same window. Cloning or dropping the handle of a cell made
/// for several windows takes the cell's lock, briefly; a one-window
/// handle's takes none.
pub struct Latest<T: Words> {
    pub(crate) inner: Arc<Inner>,
    /// The window's subscription, for a cell made for several windows.
    sub: Option<Sub>,
    at: InWindow,
    value: PhantomData<fn() -> T>,
}

/// The one writer of a [`Latest`].
pub struct LatestTx<T: Words> {
    inner: Arc<Inner>,
    last: [u64; 4],
    value: PhantomData<fn(T)>,
}

impl<T: Words> Latest<T> {
    /// A cell holding `value` for one window, its bit in `changes`, and its
    /// writer. A store sets that one bit; no other window can subscribe.
    ///
    /// # Panics
    ///
    /// If `changes` is full (the message names the setting that sizes it).
    pub fn new(changes: &Changes, value: T) -> (Self, LatestTx<T>) {
        Self::with_windows(changes, 1, value)
    }

    /// A cell holding `value` that up to `windows` windows may read, read
    /// here by `changes`' window, and its writer. Other windows subscribe
    /// later ([`Self::subscribe`]). With two or more, a store also does
    /// two uncontended read-modify-writes on the cell's slot word, on the
    /// writer's thread.
    ///
    /// # Panics
    ///
    /// If `windows` is not 1 to [`super::MAX_WINDOWS`], or `changes` is
    /// full (the message names the setting that sizes it).
    pub fn with_windows(changes: &Changes, windows: usize, value: T) -> (Self, LatestTx<T>) {
        let (marks, sub) = new_marks(changes, windows);
        // A hand-written `Words` past four words fails here, at build time.
        const {
            assert!(
                T::WORDS >= 1 && T::WORDS <= 4,
                "a Latest carries one to four words"
            )
        };
        let words = value.to_words();
        let inner = Arc::new(Inner {
            slot: WordGroup::new(T::WORDS, words),
            marks,
        });
        let tx = LatestTx {
            inner: Arc::clone(&inner),
            last: words,
            value: PhantomData,
        };
        let at = InWindow::new(inner.marks.window(sub.as_ref()), Arc::as_ptr(&inner).addr());
        (
            Self {
                inner,
                sub,
                at,
                value: PhantomData,
            },
            tx,
        )
    }

    /// This cell in `changes`' window: its own handle, with its own id
    /// there. The window is marked, so its next drain captures the value.
    /// A window that already subscribed gets another handle on the same
    /// subscription.
    ///
    /// # Errors
    ///
    /// When the cell was made for one window, every slot is taken, or the
    /// window's change set is full.
    pub fn subscribe(&self, changes: &Changes) -> Result<Self, SubscribeError> {
        let sub = self.inner.marks.subscribe(changes)?;
        Ok(Self {
            inner: Arc::clone(&self.inner),
            at: InWindow::new((sub.changes(), sub.id()), self.at.cell),
            sub: Some(sub),
            value: PhantomData,
        })
    }

    /// The newest stored value, read now: for the cells' own tests and
    /// models. A window reads the value its drain captured.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn read_now(&self) -> T {
        T::from_words(self.inner.read())
    }

    /// The cell's bit in this handle's window's [`Changes`].
    #[must_use]
    pub fn id(&self) -> CellId {
        self.at.id
    }

    /// This handle's window and the cell's id there.
    pub(crate) const fn at(&self) -> InWindow {
        self.at
    }

    /// The value this window's last drain captured (on the cell's first
    /// read in the window, its value now): an untracked read, outside the
    /// phases.
    ///
    /// # Panics
    ///
    /// If this handle is another window's.
    #[cfg(not(all(test, loom)))]
    #[must_use]
    pub fn get(&self, lease: &crate::phase::Lease<'_>) -> T {
        lease.rows().latest(self)
    }
}

impl<T: Words> Clone for Latest<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            sub: self.sub.clone(),
            at: self.at,
            value: PhantomData,
        }
    }
}

impl<T: Words> LatestTx<T> {
    /// Store `value` and mark the cell changed. A value whose words equal
    /// the last store's is skipped (returns false): it neither stores nor
    /// wakes.
    pub fn store(&mut self, value: T) -> bool {
        let words = value.to_words();
        if words[..T::WORDS] == self.last[..T::WORDS] {
            return false;
        }
        self.last = words;
        self.inner.write(words);
        self.inner.marks.set();
        true
    }
}

impl<T: Words> std::fmt::Debug for Latest<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Latest").field("id", &self.id()).finish()
    }
}

impl<T: Words> std::fmt::Debug for LatestTx<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatestTx").finish_non_exhaustive()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn words_round_trip() {
        assert_eq!(i32::from_words((-7_i32).to_words()), -7);
        assert_eq!(f32::from_words(1.5_f32.to_words()), 1.5);
        assert!(bool::from_words(true.to_words()));
        let tuple = (1_u8, -2_i64, 0.25_f64, false);
        assert_eq!(<(u8, i64, f64, bool)>::from_words(tuple.to_words()), tuple);
        assert_eq!(<[u16; 3]>::from_words([9_u16, 8, 7].to_words()), [9, 8, 7]);
        assert_eq!(<(u32, u32)>::WORDS, 2);
    }

    #[test]
    fn a_store_is_read_and_marks_and_an_equal_store_is_skipped() {
        let changes = Changes::new(8, || {});
        let (cell, mut tx) = Latest::new(&changes, (1.0_f64, 2.0_f64));
        assert_eq!(cell.read_now(), (1.0, 2.0));
        assert!(!tx.store((1.0, 2.0)), "equal to the initial value");
        assert!(!changes.is_changed());
        assert!(tx.store((3.0, 4.0)));
        assert_eq!(cell.clone().read_now(), (3.0, 4.0));
        let mut ids = Vec::new();
        changes.take(|id| ids.push(id));
        assert_eq!(ids, [cell.id()]);
        // One word goes without the lock.
        let (price, mut tick) = Latest::new(&changes, 1.5_f64);
        let seq_before = price.inner.slot.seq_relaxed();
        assert!(tick.store(2.5));
        assert_eq!(
            (price.read_now(), price.inner.slot.seq_relaxed()),
            (2.5, seq_before)
        );
    }

    /// The maker is the first of 31 windows: 30 more subscribe, and the
    /// next window gets `NoSlot`, an error and not a panic. A window that
    /// subscribed gets another handle on its slot, and a store marks the
    /// 31 windows and no other.
    #[test]
    fn a_cell_for_31_windows_refuses_the_32nd_with_an_error() {
        let windows: Vec<Changes> = (0..=super::super::MAX_WINDOWS)
            .map(|_| Changes::new(8, || {}))
            .collect();
        let (last, first) = windows.split_last().expect("32 windows");
        let (cell, mut tx) = Latest::with_windows(&first[0], super::super::MAX_WINDOWS, 0_u64);
        let subs: Vec<_> = first[1..]
            .iter()
            .map(|window| cell.subscribe(window).expect("a free slot"))
            .collect();
        assert_eq!(subs.len(), 30);
        assert_eq!(cell.subscribe(last).err(), Some(SubscribeError::NoSlot));
        let again = cell.subscribe(&first[30]).expect("its own slot");
        assert_eq!(again.id(), subs[29].id());
        for window in &windows {
            window.take(|_| {});
        }
        assert!(tx.store(1));
        for (k, window) in first.iter().enumerate() {
            assert!(window.take(|_| {}), "window {k} is marked");
        }
        assert!(!last.is_changed(), "the refused window is not");
        assert_eq!(subs[29].read_now(), 1);
    }

    /// A reader on another thread never sees half of two stores.
    #[test]
    fn reads_racing_stores_are_whole() {
        let changes = Changes::new(8, || {});
        let (cell, mut tx) = Latest::new(&changes, [0_u64; 4]);
        let writer = std::thread::spawn(move || {
            for k in 1..=200_000_u64 {
                tx.store([k; 4]);
            }
        });
        let mut last = 0;
        while last < 200_000 {
            let words = cell.read_now();
            assert!(words.iter().all(|w| *w == words[0]), "torn: {words:?}");
            assert!(words[0] >= last, "went back from {last} to {}", words[0]);
            last = words[0];
        }
        writer.join().unwrap();
    }

    #[test]
    fn modifiers_word_round_trips_all_combinations() {
        use crate::input::Modifiers;

        for bits in 0_u64..16 {
            let mut m = Modifiers::NONE;
            if (bits & 1) != 0 {
                m |= Modifiers::SHIFT;
            }
            if (bits & 2) != 0 {
                m |= Modifiers::CONTROL;
            }
            if (bits & 4) != 0 {
                m |= Modifiers::ALT;
            }
            if (bits & 8) != 0 {
                m |= Modifiers::SUPER;
            }
            assert_eq!(m.to_word(), bits);
            assert_eq!(Modifiers::from_word(bits), m);
            assert_eq!(Modifiers::from_word(bits | 0xff00), m);
        }
    }
}
