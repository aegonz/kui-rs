//! A table's selected set (design 1.5 §3.7.4): the rows a multi-select
//! table has selected, by key, beside its cursor.
//!
//! The set is a bitset over the keys below a bound the app names once, at
//! setup ([`crate::TableState::multi_select`]): it is allocated there, and no
//! gesture or writer allocates after. A key at or past the bound is never
//! selected (a debug build stops at it).

use crate::state::{By, Cursor, NO_KEY, RowKey};

/// Whether a table selects one row or many.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Selection {
    /// One row: the cursor (the default).
    #[default]
    Single,
    /// The cursor and a set of rows ([`crate::TableState::multi_select`]):
    /// a click selects one row, a Command-click adds or drops one, a
    /// Shift-click or Shift and an arrow selects the rows from the anchor
    /// to it, and Command-A every row the table shows.
    Multi,
}

/// Argument delivered to [`crate::Table::on_select`] after a change the
/// table itself made to its selected set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selected {
    /// The cursor after the change.
    pub cursor: Cursor,
    /// What made it: [`By::Key`] for Command-A and for the Edit menu's
    /// Select All, however the menu was chosen.
    pub by: By,
}

/// The selected keys: one bit a key below `keys`, their count, and the
/// anchor a range starts from.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct KeySet {
    bits: Box<[u64]>,
    keys: u32,
    count: u32,
    anchor: RowKey,
}

impl std::fmt::Debug for KeySet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeySet")
            .field("keys", &self.keys)
            .field("count", &self.count)
            .field("anchor", &self.anchor)
            .finish_non_exhaustive()
    }
}

impl KeySet {
    /// A single-select table's: no bits.
    pub(crate) fn none() -> Self {
        Self {
            bits: Box::default(),
            keys: 0,
            count: 0,
            anchor: NO_KEY,
        }
    }

    /// Room for the keys below `keys`, none selected.
    pub(crate) fn with_keys(keys: u32) -> Self {
        let words = keys.div_ceil(64) as usize;
        Self {
            bits: vec![0; words].into_boxed_slice(),
            keys,
            count: 0,
            anchor: NO_KEY,
        }
    }

    pub(crate) const fn mode(&self) -> Selection {
        if self.keys == 0 {
            Selection::Single
        } else {
            Selection::Multi
        }
    }

    pub(crate) const fn count(&self) -> u32 {
        self.count
    }

    pub(crate) const fn anchor(&self) -> RowKey {
        self.anchor
    }

    /// Whether `key` may be selected: below the bound. A debug build stops
    /// at a key past it, which a release build never selects.
    fn takes(&self, key: RowKey) -> bool {
        if key == NO_KEY {
            return false;
        }
        debug_assert!(
            key < self.keys,
            "a multi-select table selected key {key}, past its bound {} (TableState::multi_select)",
            self.keys
        );
        key < self.keys
    }

    pub(crate) fn contains(&self, key: RowKey) -> bool {
        key < self.keys && self.bits[(key / 64) as usize] & (1 << (key % 64)) != 0
    }

    /// Select `key`; whether it was not.
    fn insert(&mut self, key: RowKey) -> bool {
        if !self.takes(key) {
            return false;
        }
        let (word, bit) = ((key / 64) as usize, 1_u64 << (key % 64));
        let fresh = self.bits[word] & bit == 0;
        self.bits[word] |= bit;
        self.count += u32::from(fresh);
        fresh
    }

    /// Drop `key`; whether it was selected.
    pub(crate) fn remove(&mut self, key: RowKey) -> bool {
        if !self.contains(key) {
            return false;
        }
        self.bits[(key / 64) as usize] &= !(1 << (key % 64));
        self.count -= 1;
        true
    }

    /// Drop every key; whether any was selected.
    fn clear(&mut self) -> bool {
        if self.count == 0 {
            return false;
        }
        self.bits.fill(0);
        self.count = 0;
        true
    }

    /// The set becomes `key` alone, the anchor `key`; whether the set
    /// changed.
    pub(crate) fn only(&mut self, key: RowKey) -> bool {
        self.anchor = key;
        if self.count == 1 && self.contains(key) {
            return false;
        }
        let cleared = self.clear();
        self.insert(key) || cleared
    }

    /// Make `key` the anchor (the set is unchanged).
    pub(crate) const fn anchor_on(&mut self, key: RowKey) {
        self.anchor = key;
    }

    /// Add `key` or drop it, and make it the anchor; whether the set
    /// changed (always, for a key below the bound).
    pub(crate) fn toggle(&mut self, key: RowKey) -> bool {
        self.anchor = key;
        self.remove(key) || self.insert(key)
    }

    /// The keys `range` yields join the set (a key yielded twice, once),
    /// which first drops every key unless `add`; the anchor stays. Whether
    /// the set changed. Nothing allocates: a replacing range reads the
    /// keys twice, once to tell whether every one is selected already.
    pub(crate) fn range(&mut self, range: impl Iterator<Item = RowKey> + Clone, add: bool) -> bool {
        if add {
            let mut changed = false;
            for key in range {
                changed |= self.insert(key);
            }
            return changed;
        }
        // The same set again: every key the range takes was selected, and
        // as many keys are (a key yielded twice counts once in the set,
        // so a count of the range's keys would not tell).
        let held = range
            .clone()
            .all(|key| !self.takes(key) || self.contains(key));
        let was = self.count;
        self.bits.fill(0);
        self.count = 0;
        for key in range {
            self.insert(key);
        }
        !(held && self.count == was)
    }

    /// Every key `keys` yields, and no other; the anchor is dropped.
    /// Whether the set changed.
    pub(crate) fn every(&mut self, keys: impl Iterator<Item = RowKey> + Clone) -> bool {
        self.anchor = NO_KEY;
        self.range(keys, false)
    }

    /// Drop each of `keys` (released for good), and the anchor if it is
    /// one; whether the set changed.
    pub(crate) fn release(&mut self, keys: &[RowKey]) -> bool {
        // Nothing to drop (a single-select table's set always): no walk.
        if self.count == 0 && self.anchor == NO_KEY {
            return false;
        }
        let mut changed = false;
        for &key in keys {
            changed |= self.remove(key);
            if key == self.anchor {
                self.anchor = NO_KEY;
            }
        }
        changed
    }

    /// Every selected key, in key order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = RowKey> + '_ {
        self.bits.iter().enumerate().flat_map(|(word, &bits)| {
            let base = (word as u32) * 64;
            BitIter(bits).map(move |bit| base + bit)
        })
    }
}

/// The set bits of a word, lowest first.
struct BitIter(u64);

impl Iterator for BitIter {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if self.0 == 0 {
            return None;
        }
        let bit = self.0.trailing_zeros();
        self.0 &= self.0 - 1;
        Some(bit)
    }
}
