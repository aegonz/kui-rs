//! The in-memory source's persistent row store.
//!
//! Snapshots share one store: a clone copies five root pointers, and a write
//! copies one path of each trie it touches, so an older snapshot keeps
//! reading the rows it published. `rpds` keeps every element behind its own
//! shared pointer, so the store never clones a `CellInput`.

use std::sync::atomic::{AtomicU64, Ordering};

use rpds::{HashTrieMapSync, StackSync, VectorSync};
use rustc_hash::FxBuildHasher;

use crate::source::{TableDataError, TableKey};

/// The error a row set with a repeated key settles with.
pub(super) const DUPLICATE_ROW_KEYS: &str =
    "replacement rows require one unique stable key per value";

/// One process-wide counter, so two stores share a version only when one is
/// an unmodified clone of the other (`rpds` vectors have no `ptr_eq`).
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

fn next_version() -> u64 {
    NEXT_VERSION.fetch_add(1, Ordering::Relaxed)
}

/// Rows in storage order. A removed row leaves a tombstone and its slot goes
/// on the free stack; a later insert reuses the slot, so no row ever moves.
pub(super) struct RowStore<CellInput, RowKey: TableKey> {
    values: VectorSync<Option<CellInput>>,
    keys: VectorSync<Option<RowKey>>,
    key_to_storage: HashTrieMapSync<RowKey, usize, FxBuildHasher>,
    free: StackSync<usize>,
    live: usize,
    version: u64,
}

/// Where [`RowStore::upsert`] put a row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Upserted {
    /// The key was resident: its value was overwritten in place.
    Updated { storage: usize },
    /// A new key: it took a free slot, else a new slot at the end.
    Inserted { storage: usize },
}

impl<CellInput, RowKey: TableKey> Clone for RowStore<CellInput, RowKey> {
    /// O(1): five root pointers and two counters.
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            keys: self.keys.clone(),
            key_to_storage: self.key_to_storage.clone(),
            free: self.free.clone(),
            live: self.live,
            version: self.version,
        }
    }
}

impl<CellInput, RowKey: TableKey> RowStore<CellInput, RowKey> {
    fn empty() -> Self {
        Self {
            values: VectorSync::new_sync(),
            keys: VectorSync::new_sync(),
            key_to_storage: HashTrieMapSync::new_with_hasher_and_ptr_kind(FxBuildHasher),
            free: StackSync::new_sync(),
            live: 0,
            version: next_version(),
        }
    }

    /// A compact store of `rows` in their order. A repeated key fails with
    /// [`DUPLICATE_ROW_KEYS`]. O(n log n); the constructors (on the caller's
    /// thread) and the worker call it.
    pub(super) fn from_rows(
        rows: impl IntoIterator<Item = (RowKey, CellInput)>,
    ) -> Result<Self, TableDataError> {
        let mut store = Self::empty();
        for (storage, (key, value)) in rows.into_iter().enumerate() {
            let before = store.key_to_storage.size();
            store.key_to_storage.insert_mut(key.clone(), storage);
            if store.key_to_storage.size() == before {
                return Err(TableDataError::invalid(DUPLICATE_ROW_KEYS));
            }
            store.keys.push_back_mut(Some(key));
            store.values.push_back_mut(Some(value));
        }
        store.live = store.values.len();
        Ok(store)
    }

    pub(super) fn get(&self, storage: usize) -> Option<&CellInput> {
        self.values.get(storage).and_then(Option::as_ref)
    }

    pub(super) fn key(&self, storage: usize) -> Option<&RowKey> {
        self.keys.get(storage).and_then(Option::as_ref)
    }

    pub(super) fn storage_of(&self, key: &RowKey) -> Option<usize> {
        self.key_to_storage.get(key).copied()
    }

    pub(super) const fn live_len(&self) -> usize {
        self.live
    }

    pub(super) fn slot_len(&self) -> usize {
        self.values.len()
    }

    /// Whether `other` holds the same rows: one is an unmodified clone of
    /// the other.
    pub(super) const fn same_version(&self, other: &Self) -> bool {
        self.version == other.version
    }

    /// Overwrite a resident row in place, or insert a new key into a free
    /// slot (else a new slot at the end). A row that already holds `value`
    /// is left as it is: nothing is written, the version stays, and it
    /// returns `None`. One key lookup; O(log n).
    pub(super) fn upsert(&mut self, key: RowKey, value: CellInput) -> Option<Upserted>
    where
        CellInput: PartialEq,
    {
        if let Some(storage) = self.storage_of(&key) {
            if self.get(storage) == Some(&value) {
                return None;
            }
            self.version = next_version();
            let written = self.values.set_mut(storage, Some(value));
            debug_assert!(written, "an indexed slot is in bounds");
            return Some(Upserted::Updated { storage });
        }
        self.version = next_version();
        self.live += 1;
        if let Some(&storage) = self.free.peek() {
            self.free.pop_mut();
            let written = self.values.set_mut(storage, Some(value))
                && self.keys.set_mut(storage, Some(key.clone()));
            debug_assert!(written, "a free slot is in bounds");
            self.key_to_storage.insert_mut(key, storage);
            return Some(Upserted::Inserted { storage });
        }
        let storage = self.values.len();
        self.values.push_back_mut(Some(value));
        self.keys.push_back_mut(Some(key.clone()));
        self.key_to_storage.insert_mut(key, storage);
        Some(Upserted::Inserted { storage })
    }

    /// Remove a resident row: its slot becomes a tombstone on the free
    /// stack. Returns the slot, or `None` for a key that is not resident.
    pub(super) fn remove(&mut self, key: &RowKey) -> Option<usize> {
        let storage = self.storage_of(key)?;
        self.version = next_version();
        self.key_to_storage.remove_mut(key);
        let written = self.values.set_mut(storage, None) && self.keys.set_mut(storage, None);
        debug_assert!(written, "an indexed slot is in bounds");
        self.free.push_mut(storage);
        self.live -= 1;
        Some(storage)
    }

    /// Live rows in storage order: slot, key and value.
    pub(super) fn live_rows(&self) -> impl Iterator<Item = (usize, &RowKey, &CellInput)> + '_ {
        self.keys
            .iter()
            .zip(self.values.iter())
            .enumerate()
            .filter_map(|(storage, (key, value))| Some((storage, key.as_ref()?, value.as_ref()?)))
    }

    /// Live slots in storage order (the input to a full recompute).
    pub(super) fn live_slots(&self) -> impl Iterator<Item = usize> + '_ {
        self.live_rows().map(|(storage, _, _)| storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::TableErrorKind;

    fn store(rows: &[(u64, &'static str)]) -> RowStore<&'static str, u64> {
        RowStore::from_rows(rows.iter().copied()).expect("unique keys")
    }

    #[test]
    fn from_rows_rejects_duplicate_keys() {
        let Err(error) = RowStore::<&str, u64>::from_rows([(1, "a"), (2, "b"), (1, "c")]) else {
            panic!("a repeated key must be rejected");
        };
        assert_eq!(error.kind, TableErrorKind::InvalidSource);
        assert_eq!(&*error.message, DUPLICATE_ROW_KEYS);
    }

    #[test]
    fn upsert_overwrites_in_place_and_keeps_storage() {
        let mut rows = store(&[(1, "a"), (2, "b")]);
        let before = rows.clone();
        assert_eq!(rows.upsert(2, "b2"), Some(Upserted::Updated { storage: 1 }));
        assert_eq!(rows.storage_of(&2), Some(1));
        assert_eq!(rows.get(1), Some(&"b2"));
        assert_eq!(before.get(1), Some(&"b"), "the older clone keeps its value");
        assert_eq!((rows.live_len(), rows.slot_len()), (2, 2));
        assert!(!rows.same_version(&before));
    }

    #[test]
    fn an_upsert_of_the_resident_value_writes_nothing() {
        let mut rows = store(&[(1, "a"), (2, "b")]);
        let before = rows.clone();
        assert_eq!(rows.upsert(1, "a"), None);
        assert!(rows.same_version(&before), "nothing was written");
        assert_eq!(rows.upsert(1, "a2"), Some(Upserted::Updated { storage: 0 }));
        assert!(!rows.same_version(&before));
    }

    #[test]
    fn remove_tombstones_and_the_next_insert_reuses_the_slot() {
        let mut rows = store(&[(1, "a"), (2, "b"), (3, "c")]);
        assert_eq!(rows.remove(&2), Some(1));
        assert_eq!(rows.remove(&2), None, "a second remove finds nothing");
        assert_eq!(
            (rows.get(1), rows.key(1), rows.storage_of(&2)),
            (None, None, None)
        );
        assert_eq!((rows.live_len(), rows.slot_len()), (2, 3));
        assert_eq!(rows.upsert(4, "d"), Some(Upserted::Inserted { storage: 1 }));
        assert_eq!(
            rows.upsert(5, "e"),
            Some(Upserted::Inserted { storage: 3 }),
            "no free slot is left, so the insert appends"
        );
        assert_eq!((rows.live_len(), rows.slot_len()), (4, 4));
        assert_eq!((rows.key(1), rows.get(1)), (Some(&4), Some(&"d")));
    }

    #[test]
    fn live_slots_skip_tombstones() {
        let mut rows = store(&[(1, "a"), (2, "b"), (3, "c")]);
        assert_eq!(rows.remove(&1), Some(0));
        assert_eq!(rows.live_slots().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(
            rows.live_rows()
                .map(|(_, key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            [(2, "b"), (3, "c")]
        );
    }

    #[test]
    fn a_clone_is_independent_of_later_upserts() {
        let rows = store(&[(1, "a")]);
        let mut later = rows.clone();
        assert!(later.same_version(&rows));
        assert_eq!(
            later.upsert(1, "a2"),
            Some(Upserted::Updated { storage: 0 })
        );
        assert_eq!(
            later.upsert(2, "b"),
            Some(Upserted::Inserted { storage: 1 })
        );
        assert_eq!(later.remove(&1), Some(0));
        assert_eq!(
            (rows.get(0), rows.storage_of(&1), rows.storage_of(&2)),
            (Some(&"a"), Some(0), None)
        );
        assert_eq!((rows.live_len(), rows.slot_len()), (1, 1));
        assert!(!later.same_version(&rows));
    }
}
