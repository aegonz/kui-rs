//! The latest map: keyed latest-wins values, for keys that interleave
//! (ADR-054 D6).
//!
//! An order book's levels or an option chain's strikes update in turn, so
//! two updates of one key rarely meet at an inbox's tail and a tail merge
//! never catches them. A [`LatestMap`] keeps one value per key instead:
//!
//! - **Dense keys, fixed at construction.** Keys are `0..keys`
//!   ([`Key::index`]); the values, a dirty bit per key and the list of
//!   dirty keys are allocated once, so writes and drains allocate nothing.
//! - **Latest wins.** A write overwrites its key's value; a key written
//!   twice between drains is applied once, with the second value.
//! - **One wake per burst,** as the inbox: the first write after a drain
//!   sets the map's bit in the window's [`Changes`]; later writes touch no
//!   atomic.
//! - **Dirty keys only.** The drain copies the dirty keys' values out under
//!   the lock (O(dirty keys), `V: Copy`, in first-write order) and applies
//!   them outside it, so a writer never waits on the UI thread's work.
//! - **Ingest budget.** [`LatestMap::drain`] stops at its [`Budget`] as an
//!   inbox drain does: the copies left are applied first by the next
//!   drain (before any newer value of their keys), and the map marks
//!   itself changed so that drain happens.
//! - **Owned by a state,** as an inbox: a window's frame drains each map a
//!   state owns (`phase::Lease::own_latest_map`) in its ingest, within the
//!   window's `Config::ingest`.
//! - **Closed by its drop.** Dropping the UI thread's end closes the map:
//!   a later write gets its value back ([`Closed`]), and the map's id is
//!   freed at once.

use std::marker::PhantomData;

use crate::cells::sync::{Arc, Mutex, MutexGuard};
use crate::cells::{CellId, Changes, Mark};
use crate::inbox::{Budget, Closed, Drained};

/// A dense key: an index below the map's key count.
pub trait Key: Copy {
    /// The key's index.
    fn index(self) -> usize;
    /// The key at `index` (below the map's key count).
    fn from_index(index: usize) -> Self;
}

macro_rules! key {
    ($($int:ty),*) => {$(
        impl Key for $int {
            fn index(self) -> usize {
                self as usize
            }

            #[allow(clippy::cast_possible_truncation, reason = "below the key count, which fits")]
            fn from_index(index: usize) -> Self {
                index as Self
            }
        }
    )*};
}

key!(u8, u16, u32, usize);

/// The writers' side, under the lock.
struct Table<V> {
    values: Box<[V]>,
    /// A bit per key: written since the last drain.
    dirty: Box<[u64]>,
    /// The dirty keys, in first-write order (capacity: every key).
    list: Vec<u32>,
    /// The map's bit was set since the last drain.
    marked: bool,
    closed: bool,
}

struct Shared<V> {
    table: Mutex<Table<V>>,
    keys: usize,
    /// The window's change set and the map's id there, for the writers'
    /// marks. The id's lifetime is the UI end's [`Mark`].
    changes: Changes,
    id: CellId,
}

impl<V> Shared<V> {
    fn lock(&self) -> MutexGuard<'_, Table<V>> {
        self.table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The UI thread's end of a latest map. Its drop closes the map and frees
/// its id.
pub struct LatestMap<K, V> {
    shared: Arc<Shared<V>>,
    /// The copies the last drain took; `taken[next..]` wait.
    taken: Vec<(u32, V)>,
    next: usize,
    /// The map's bit, freed with this end.
    mark: Mark,
    key: PhantomData<fn() -> K>,
}

/// A writer's end of a latest map. Clones write into the same map.
pub struct LatestMapTx<K, V> {
    shared: Arc<Shared<V>>,
    key: PhantomData<fn(K)>,
}

impl<K: Key, V: Copy + Send> LatestMap<K, V> {
    /// A map of `keys` keys, each holding `initial` (not dirty), with its
    /// bit in `changes`, and its first writer.
    ///
    /// # Panics
    ///
    /// If `keys` is 0 or does not fit a `u32`.
    pub fn new(changes: &Changes, keys: usize, initial: V) -> (Self, LatestMapTx<K, V>) {
        assert!(
            keys > 0 && u32::try_from(keys).is_ok(),
            "a latest map holds 1 to u32::MAX keys"
        );
        let mark = changes.register();
        let shared = Arc::new(Shared {
            table: Mutex::new(Table {
                values: vec![initial; keys].into_boxed_slice(),
                dirty: vec![0; keys.div_ceil(64)].into_boxed_slice(),
                list: Vec::with_capacity(keys),
                marked: false,
                closed: false,
            }),
            keys,
            changes: changes.clone(),
            id: mark.id(),
        });
        let tx = LatestMapTx {
            shared: Arc::clone(&shared),
            key: PhantomData,
        };
        let map = Self {
            shared,
            taken: Vec::with_capacity(keys),
            next: 0,
            mark,
            key: PhantomData,
        };
        (map, tx)
    }

    /// The map's bit in its window's [`Changes`].
    pub fn id(&self) -> CellId {
        self.mark.id()
    }

    /// Whether its bit is in `changes`.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn is_in(&self, changes: &Changes) -> bool {
        self.mark.is_in(changes)
    }

    /// Apply the dirty keys' values, within `budget`: first the copies an
    /// earlier drain left, then the keys written since, copied out under
    /// the lock once. `apply` gets each key and its value. When copies are
    /// left, the map marks itself changed, so the next frame drains again.
    pub fn drain(&mut self, budget: Budget, mut apply: impl FnMut(K, V)) -> Drained {
        let mut took = false;
        let mut applied = 0;
        loop {
            if self.next == self.taken.len() {
                if took {
                    break;
                }
                self.take();
                took = true;
                if self.taken.is_empty() {
                    break;
                }
            }
            if budget.spent(applied) {
                break;
            }
            let (index, value) = self.taken[self.next];
            apply(K::from_index(index as usize), value);
            self.next += 1;
            applied += 1;
        }
        let left = self.taken.len() - self.next;
        if left > 0 {
            self.mark.set();
        }
        Drained { applied, left }
    }

    /// Copy the dirty keys' values out and clear them. O(dirty keys) under
    /// the lock; `taken` holds every key, so it never grows.
    fn take(&mut self) {
        self.taken.clear();
        self.next = 0;
        let mut table = self.shared.lock();
        let Table {
            values,
            dirty,
            list,
            marked,
            ..
        } = &mut *table;
        for &index in list.iter() {
            self.taken.push((index, values[index as usize]));
            dirty[index as usize / 64] &= !(1 << (index % 64));
        }
        list.clear();
        *marked = false;
    }
}

impl<K, V> Drop for LatestMap<K, V> {
    /// Close the map, then (with the fields) free its id.
    fn drop(&mut self) {
        self.shared.lock().closed = true;
    }
}

impl<K: Key, V: Copy + Send> LatestMapTx<K, V> {
    /// Write `value` at `key`.
    ///
    /// # Errors
    ///
    /// [`Closed`] with the value, once the map was dropped.
    ///
    /// # Panics
    ///
    /// If `key` is not below the map's key count.
    pub fn set(&self, key: K, value: V) -> Result<(), Closed<V>> {
        let index = self.index(key);
        let mut table = self.shared.lock();
        if table.closed {
            return Err(Closed(value));
        }
        let first = Self::write(&mut table, index, value);
        drop(table);
        self.marked(first);
        Ok(())
    }

    /// Write each pair, under one lock (a book update's levels together).
    ///
    /// # Errors
    ///
    /// [`Closed`], once the map was dropped: nothing is written.
    ///
    /// # Panics
    ///
    /// If a key is not below the map's key count; the pairs before it are
    /// written.
    pub fn set_all(&self, pairs: &[(K, V)]) -> Result<(), Closed<()>> {
        if pairs.is_empty() {
            return Ok(());
        }
        let mut table = self.shared.lock();
        if table.closed {
            return Err(Closed(()));
        }
        let mut first = false;
        for &(key, value) in pairs {
            first |= Self::write(&mut table, self.index(key), value);
        }
        drop(table);
        self.marked(first);
        Ok(())
    }

    fn index(&self, key: K) -> usize {
        let index = key.index();
        assert!(
            index < self.shared.keys,
            "key {index} past the map's {} keys",
            self.shared.keys
        );
        index
    }

    /// Store `value`, list its key if it is newly dirty; returns whether
    /// this is the first write since the last drain.
    fn write(table: &mut Table<V>, index: usize, value: V) -> bool {
        table.values[index] = value;
        let bit = 1 << (index % 64);
        let word = &mut table.dirty[index / 64];
        if *word & bit == 0 {
            *word |= bit;
            // Below every key's capacity: never grows.
            table.list.push(index as u32);
        }
        !std::mem::replace(&mut table.marked, true)
    }

    /// Past the lock, the first write since a drain marks the map's bit.
    fn marked(&self, first: bool) {
        if first {
            // Past the lock, the UI end may have closed the map and freed
            // the id: a spurious change at most.
            self.shared.changes.mark(self.shared.id);
        }
    }
}

impl<K, V> Clone for LatestMapTx<K, V> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            key: PhantomData,
        }
    }
}

impl<K, V> std::fmt::Debug for LatestMap<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatestMap")
            .field("id", &self.mark.id())
            .field("keys", &self.shared.keys)
            .field("left", &(self.taken.len() - self.next))
            .finish()
    }
}

impl<K, V> std::fmt::Debug for LatestMapTx<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A closed map's id is free, or another cell's.
        if self.shared.lock().closed {
            return f
                .debug_struct("LatestMapTx")
                .field("closed", &true)
                .finish();
        }
        f.debug_struct("LatestMapTx")
            .field("id", &self.shared.id)
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn counted() -> (Changes, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let changes = Changes::new(8, move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        (changes, wakes)
    }

    fn drain_all(map: &mut LatestMap<u32, u64>, budget: Budget) -> (Vec<(u32, u64)>, Drained) {
        let mut seen = Vec::new();
        let drained = map.drain(budget, |key, value| seen.push((key, value)));
        (seen, drained)
    }

    /// A burst wakes once: the first write after a drain marks the map's
    /// bit, and later writes (even after the window took the bits) do
    /// not, until a drain.
    #[test]
    fn a_burst_wakes_once_until_the_drain() {
        let (changes, wakes) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 100, 0);
        tx.set(3, 1).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(changes.take(|id| assert_eq!(id, map.id())));
        tx.set(4, 1).unwrap();
        tx.set(3, 2).unwrap();
        tx.set_all(&[(5, 1), (6, 1)]).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "no mark before a drain");
        assert!(!changes.is_changed(), "later writes touch no atomic");
        drain_all(&mut map, Budget::UNLIMITED);
        tx.set(3, 3).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 2, "the next burst wakes");
        tx.set_all(&[(7, 1)]).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
    }

    /// Latest wins, and the drain visits the dirty keys only, in
    /// first-write order.
    #[test]
    fn the_drain_applies_each_dirty_key_once_with_its_latest_value() {
        let (changes, _) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 1_000, 0);
        tx.set(900, 1).unwrap();
        tx.set(5, 1).unwrap();
        tx.set(900, 2).unwrap();
        tx.set_all(&[(64, 7), (5, 3), (63, 9)]).unwrap();
        let (seen, drained) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(seen, [(900, 2), (5, 3), (64, 7), (63, 9)]);
        assert_eq!(
            drained,
            Drained {
                applied: 4,
                left: 0
            },
            "four of 1,000 keys visited"
        );
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert!(seen.is_empty(), "clean once drained");
        tx.set(5, 4).unwrap();
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(seen, [(5, 4)], "dirty again");
    }

    /// The budget leaves the rest first in line, ahead of a newer value of
    /// its keys, and marks the map again.
    #[test]
    fn the_budget_leaves_the_rest_first_in_line_and_marks_again() {
        let (changes, _) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 16, 0);
        for key in 0..6 {
            tx.set(key, u64::from(key) + 10).unwrap();
        }
        changes.take(|_| {});
        let (seen, drained) = drain_all(&mut map, Budget::events(4));
        assert_eq!(seen, [(0, 10), (1, 11), (2, 12), (3, 13)]);
        assert_eq!(drained.left, 2);
        assert!(changes.take(|id| assert_eq!(id, map.id())), "marked again");
        tx.set(5, 99).unwrap();
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(
            seen,
            [(4, 14), (5, 15), (5, 99)],
            "old copy first, then new"
        );
    }

    /// The drop closes the map: a write gets its value back, and the id is
    /// free at once.
    #[test]
    fn a_dropped_map_hands_the_value_back_and_frees_its_id() {
        let (changes, _) = counted();
        let (map, tx) = LatestMap::<u8, u64>::new(&changes, 4, 0);
        let id = map.id();
        tx.set(1, 1).unwrap();
        drop(map);
        let mut seen = Vec::new();
        changes.take(|id| seen.push(id));
        assert!(seen.is_empty(), "the freed id's mark is cleared");
        assert_eq!(tx.set(1, 2), Err(Closed(2)));
        assert_eq!(tx.set_all(&[(1, 2)]), Err(Closed(())));
        assert!(!changes.is_changed(), "a closed write marks nothing");
        let (again, _tx) = LatestMap::<u8, u64>::new(&changes, 4, 0);
        assert_eq!(again.id(), id);
    }

    #[test]
    #[should_panic(expected = "key 4 past the map's 4 keys")]
    fn a_key_past_the_map_panics() {
        let (changes, _) = counted();
        let (_map, tx) = LatestMap::<usize, u64>::new(&changes, 4, 0);
        let _ = tx.set(4, 1);
    }

    /// A writer thread far faster than the drains: each key's last value
    /// arrives, and a key's values never go back.
    #[test]
    fn a_fast_writer_ends_on_each_keys_last_value() {
        const KEYS: u32 = 32;
        const WRITES: u64 = 20_000;
        let (changes, _) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, KEYS as usize, 0);
        let writer = std::thread::spawn(move || {
            for k in 1..=WRITES {
                tx.set((k % u64::from(KEYS)) as u32, k).unwrap();
            }
        });
        let mut last = [0_u64; KEYS as usize];
        let mut drain = |map: &mut LatestMap<u32, u64>| {
            map.drain(Budget::UNLIMITED, |key, value| {
                assert!(value > last[key as usize], "key {key} went back");
                last[key as usize] = value;
            })
        };
        while !writer.is_finished() {
            drain(&mut map);
            std::thread::yield_now();
        }
        writer.join().unwrap();
        drain(&mut map);
        for key in 0..u64::from(KEYS) {
            let want = WRITES - (WRITES - key) % u64::from(KEYS);
            assert_eq!(last[key as usize], want, "key {key}");
        }
    }
}
