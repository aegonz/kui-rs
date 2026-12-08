//! Multi-reader lock-free latest table (MT-34, HT item 21).
//!
//! A fixed-capacity table of small `Copy` values (`1..=4` `u64` words via
//! [`Words`]) indexed by dense keys ([`DenseKey`]), written by one thread
//! ([`LatestTableTx`]) and read concurrently from any number of threads
//! ([`LatestTable`]) — worker tasks and/or the UI thread — with no locks,
//! no window marks, and no allocations on steady writes or reads.
//!
//! Where `kui-core`'s `LatestMap` has one consumer (a window's drain under a
//! mutex), [`LatestTable`] serves any number of independent readers (for
//! example, a checkout task reading a live price table written by a stream
//! link task). Each key owns its own [`WordGroup`] seqlock reused directly from
//! `kui-core`, padded to a 128-byte Apple Silicon cache line so writes to one
//! key do not invalidate neighbouring keys' cache lines on reader cores.
//!
//! **Fixed-capacity contract (no silent truncation):**
//! - Capacity is fixed at construction (`1..=u32::MAX` slots).
//! - Unwritten or cleared slots read as `None`.
//! - Unknown (out-of-range) keys with `key.index() >= capacity` read as
//!   `None` and return [`Err(OutOfRange)`](OutOfRange) on writes (`set`,
//!   `set_all`, `clear`), without panicking, wrapping, or truncating.
//! - [`LatestTableTx::set_all`] validates every key before writing any slot,
//!   so an out-of-range key in a batch leaves the table untouched.

use std::fmt;
use std::marker::PhantomData;

#[cfg(not(all(test, loom)))]
use kui_core::cells::WordGroup;
use kui_core::cells::Words;
use kui_core::latest_map::DenseKey;

#[cfg(all(test, loom))]
use crate::seqlock::WordGroup;
use crate::sync::Arc;

/// One key's seqlock slot, isolated onto its own 128-byte cache line (Apple
/// Silicon line size) to eliminate false sharing between neighbouring keys.
#[repr(align(128))]
#[derive(Debug)]
struct Slot {
    group: WordGroup,
}

#[cfg(not(all(test, loom)))]
const _: () = {
    assert!(std::mem::align_of::<Slot>() == 128);
    assert!(std::mem::size_of::<Slot>() == 128);
};

#[cfg(all(test, loom))]
const _: () = {
    assert!(std::mem::align_of::<Slot>() == 128);
};

#[derive(Debug)]
struct Table {
    slots: Box<[Slot]>,
}

/// A write or clear targeted a key whose index lay at or past the table's
/// fixed capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfRange {
    /// The rejected key's index (`DenseKey::index`).
    pub index: usize,
    /// The table's fixed slot capacity.
    pub capacity: usize,
}

impl fmt::Display for OutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "key index {} is out of range for latest table capacity {}",
            self.index, self.capacity
        )
    }
}

impl std::error::Error for OutOfRange {}

/// A lock-free reader handle to a fixed-capacity multi-reader latest table.
///
/// Cheap to clone (`Arc`) and freely shared across any number of reader
/// threads (tokio worker tasks and/or the UI thread). Reads take no lock,
/// allocate nothing, and never observe torn values across multi-word
/// [`Words`] payloads.
pub struct LatestTable<K, V> {
    table: Arc<Table>,
    marker: PhantomData<fn(K) -> V>,
}

/// The single writer handle to a [`LatestTable`].
///
/// `!Clone` and takes `&mut self` on mutating operations, enforcing the
/// single-writer invariant of [`WordGroup`] at compile time. Writes never
/// block and never allocate.
pub struct LatestTableTx<K, V> {
    table: Arc<Table>,
    marker: PhantomData<fn(K, V)>,
}

fn check_capacity(capacity: usize) {
    assert!(
        capacity > 0
            && u32::try_from(capacity).is_ok()
            && capacity
                .checked_mul(std::mem::size_of::<Slot>())
                .is_some_and(|bytes| isize::try_from(bytes).is_ok()),
        "a latest table holds 1 to u32::MAX keys"
    );
}

impl<K: DenseKey, V: Words> LatestTable<K, V> {
    /// Create a fixed-capacity table of `capacity` empty slots and its single
    /// writer. Every slot reads `None` until written.
    ///
    /// # Panics
    ///
    /// If `capacity` is 0 or exceeds `u32::MAX` (or if `V::WORDS` is outside
    /// `1..=4`, checked at compile time).
    #[must_use]
    pub fn new(capacity: usize) -> (Self, LatestTableTx<K, V>) {
        const {
            assert!(
                V::WORDS >= 1 && V::WORDS <= 4,
                "a LatestTable carries one to four words"
            );
        }
        check_capacity(capacity);
        let slots = (0..capacity)
            .map(|_| Slot {
                group: WordGroup::empty(V::WORDS),
            })
            .collect();
        Self::from_slots(slots)
    }

    /// Create a fixed-capacity table of `capacity` slots, each initialized to
    /// `initial`, and its single writer.
    ///
    /// # Panics
    ///
    /// If `capacity` is 0 or exceeds `u32::MAX` (or if `V::WORDS` is outside
    /// `1..=4`, checked at compile time).
    #[must_use]
    pub fn with_initial(capacity: usize, initial: V) -> (Self, LatestTableTx<K, V>) {
        const {
            assert!(
                V::WORDS >= 1 && V::WORDS <= 4,
                "a LatestTable carries one to four words"
            );
        }
        check_capacity(capacity);
        let words = initial.to_words();
        let slots = (0..capacity)
            .map(|_| Slot {
                group: WordGroup::new(V::WORDS, words),
            })
            .collect();
        Self::from_slots(slots)
    }

    fn from_slots(slots: Box<[Slot]>) -> (Self, LatestTableTx<K, V>) {
        let table = Arc::new(Table { slots });
        let tx = LatestTableTx {
            table: Arc::clone(&table),
            marker: PhantomData,
        };
        let reader = Self {
            table,
            marker: PhantomData,
        };
        (reader, tx)
    }

    /// Read the newest whole value stored for `key`, or `None` if `key` is
    /// out of range (`key.index() >= capacity`) or its slot is empty.
    #[must_use]
    #[inline]
    pub fn get(&self, key: K) -> Option<V> {
        let slot = self.table.slots.get(key.index())?;
        slot.group.try_read().map(V::from_words)
    }
}

impl<K, V> LatestTable<K, V> {
    /// Fixed slot capacity of the table.
    #[must_use]
    #[inline]
    pub fn capacity(&self) -> usize {
        self.table.slots.len()
    }
}

impl<K, V> Clone for LatestTable<K, V> {
    fn clone(&self) -> Self {
        Self {
            table: Arc::clone(&self.table),
            marker: PhantomData,
        }
    }
}

impl<K, V> fmt::Debug for LatestTable<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LatestTable")
            .field("capacity", &self.capacity())
            .finish()
    }
}

impl<K, V> LatestTableTx<K, V> {
    /// Fixed slot capacity of the table.
    #[must_use]
    #[inline]
    pub fn capacity(&self) -> usize {
        self.table.slots.len()
    }

    /// Mint an additional lock-free reader handle to this table.
    #[must_use]
    pub fn reader(&self) -> LatestTable<K, V> {
        LatestTable {
            table: Arc::clone(&self.table),
            marker: PhantomData,
        }
    }

    /// Clear every populated slot back to empty (for example, on reconnect or
    /// key-space change). Already-empty slots perform no atomic store.
    pub fn clear_all(&mut self) {
        for slot in &self.table.slots {
            slot.group.clear();
        }
    }
}

impl<K: DenseKey, V> LatestTableTx<K, V> {
    /// Clear `key`'s slot back to empty so subsequent reads return `None`.
    ///
    /// Returns `Ok(true)` if the slot held a value, `Ok(false)` if it was
    /// already empty, or `Err(OutOfRange)` if `key.index() >= capacity`.
    #[inline]
    pub fn clear(&mut self, key: K) -> Result<bool, OutOfRange> {
        let index = key.index();
        let Some(slot) = self.table.slots.get(index) else {
            return Err(OutOfRange {
                index,
                capacity: self.capacity(),
            });
        };
        Ok(slot.group.clear())
    }
}

impl<K: DenseKey, V: Words> LatestTableTx<K, V> {
    /// Read the newest whole value stored for `key`, or `None` if `key` is
    /// out of range or empty.
    #[must_use]
    #[inline]
    pub fn get(&self, key: K) -> Option<V> {
        let slot = self.table.slots.get(key.index())?;
        slot.group.try_read().map(V::from_words)
    }

    /// Store `value` at `key` without blocking or allocating.
    ///
    /// # Errors
    ///
    /// Returns [`OutOfRange`] without writing anything if
    /// `key.index() >= capacity`.
    #[inline]
    pub fn set(&mut self, key: K, value: V) -> Result<(), OutOfRange> {
        let index = key.index();
        let Some(slot) = self.table.slots.get(index) else {
            return Err(OutOfRange {
                index,
                capacity: self.capacity(),
            });
        };
        slot.group.write(value.to_words());
        Ok(())
    }

    /// Store every `(key, value)` pair in order.
    ///
    /// All keys are validated before any slot is written: if any key has
    /// `key.index() >= capacity`, nothing is written and [`OutOfRange`] is
    /// returned.
    ///
    /// # Errors
    ///
    /// Returns [`OutOfRange`] for the first out-of-range key in `pairs`.
    pub fn set_all(&mut self, pairs: &[(K, V)]) -> Result<(), OutOfRange> {
        let capacity = self.capacity();
        for &(key, _) in pairs {
            let index = key.index();
            if index >= capacity {
                return Err(OutOfRange { index, capacity });
            }
        }
        for &(key, value) in pairs {
            self.table.slots[key.index()].group.write(value.to_words());
        }
        Ok(())
    }
}

impl<K, V> fmt::Debug for LatestTableTx<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LatestTableTx")
            .field("capacity", &self.capacity())
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn slots_are_128_byte_cache_line_aligned_and_strided() {
        let (table, _tx) = LatestTable::<u16, [u64; 4]>::new(4);
        assert_eq!(std::mem::size_of::<Slot>(), 128);
        assert_eq!(std::mem::align_of::<Slot>(), 128);
        let a0 = (&raw const table.table.slots[0]).addr();
        let a1 = (&raw const table.table.slots[1]).addr();
        let a2 = (&raw const table.table.slots[2]).addr();
        assert_eq!(a0 % 128, 0, "slot 0 must be 128-byte aligned");
        assert_eq!(a1 - a0, 128, "slot stride must be 128 bytes");
        assert_eq!(a2 - a1, 128, "slot stride must be 128 bytes");
    }

    #[test]
    fn handles_have_expected_send_and_sync_traits() {
        fn assert_reader<T: Clone + Send + Sync>() {}
        fn assert_writer<T: Send>() {}

        assert_reader::<LatestTable<u16, [u64; 4]>>();
        assert_writer::<LatestTableTx<u16, [u64; 4]>>();
    }
}
