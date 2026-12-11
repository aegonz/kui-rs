//! The latest map: keyed latest-wins values, for keys that interleave
//! (ADR-054 D6).
//!
//! A table's rows or a chart's series update in turn, so
//! two updates of one key rarely meet at an inbox's tail and a tail merge
//! never catches them. A [`LatestMap`] keeps one value per key instead:
//!
//! - **Dense keys, fixed at construction.** Keys are `0..keys`
//!   ([`DenseKey::index`]); the values, a dirty bit per key and the list
//!   of dirty keys are allocated once, so writes and drains allocate
//!   nothing.
//! - **Latest wins.** A write overwrites its key's value; a key written
//!   twice between drains is applied once, with the second value.
//! - **One wake per burst,** as the inbox: the first write after a drain
//!   sets the map's bit in the window's [`Changes`] and, past the lock,
//!   calls its feed waker with [`Feed::Waiting`] (a covered window ingests
//!   on it, at most at 4 Hz); later writes touch no atomic.
//! - **Dirty keys only, swapped whole.** The writers fill one half (a
//!   value per key, the dirty bits and the list of dirty keys in
//!   first-write order) and the UI thread holds the other, as the inbox's
//!   two buffers. The drain swaps them under the lock (O(1)), then applies
//!   the dirty keys outside it, so a writer never waits on the UI thread's
//!   work. Clearing the applied half's bits is O(its dirty keys), before
//!   the lock.
//! - **Ingest budget, and still latest-wins.** [`LatestMap::drain`] stops
//!   at its [`Budget`]; the keys it did not reach are handed back to the
//!   writers' half, dirty and first in line, unless a write made a key
//!   dirty there since: its newer value wins and keeps its place. The
//!   hand-back takes the lock a second time and is O(the writers' dirty
//!   keys); it runs only on a drain the budget cut short. So every value
//!   applied is the latest the swap saw, and no stale copy waits. A budget spent before the drain begins swaps nothing.
//!   Either way the map marks itself changed, so the next drain happens. A
//!   [`LatestMapTx::set_all`] larger than the budget is applied across
//!   frames.
//! - **Short holds, and the UI end goes first** (F-798c). The lock is a
//!   `kui_sync::Lock`: on Apple targets an `os_unfair_lock`, so a UI end
//!   blocked on it lends the writer holding it its priority. A
//!   [`LatestMapTx::set_all`] writes its pairs a page at a time (128 pairs
//!   per hold, `SET_ALL_PAGE`), and every write (each page, each
//!   [`LatestMapTx::set`]) stands aside before the lock while the UI end
//!   is blocked on it (the lock is not fair: a writer that lets it go
//!   would take it straight back). So the UI end waits for the page or key
//!   in hand of each writer that passed its check, not for a whole call
//!   nor a run of calls. Rows, not time: a holder preempted inside its
//!   hold adds its scheduling delay, shortened by the priority lent it.
//! - **Owned by a state,** as an inbox: a window's frame drains each map a
//!   state owns (`phase::Lease::own_latest_map`) in its ingest, within the
//!   window's `Config::ingest`.
//! - **Closed by its drop.** Dropping the UI thread's end closes the map:
//!   a later write gets its value back ([`Closed`]), and the map's id is
//!   freed at once.

use std::marker::PhantomData;

use crate::cells::sync::{Arc, AtomicU64, Lock, LockGuard, Ordering, yield_now};
use crate::cells::{CellId, Changes, Feed, Mark};
use crate::inbox::{Budget, Closed, Drained};

/// A dense key: an index below the map's key count.
pub trait DenseKey: Copy {
    /// The key's index.
    fn index(self) -> usize;
    /// The key at `index` (below the map's key count).
    fn from_index(index: usize) -> Self;
}

macro_rules! key {
    ($($int:ty),*) => {$(
        impl DenseKey for $int {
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

/// One half: a value per key, read only for the keys `list` names.
struct Half<V> {
    values: Box<[V]>,
    /// A bit per key: written since the half was swapped in.
    dirty: Box<[u64]>,
    /// The dirty keys, in first-write order (capacity: every key).
    list: Vec<u32>,
}

impl<V: Copy> Half<V> {
    fn new(keys: usize, initial: V) -> Self {
        Self {
            values: vec![initial; keys].into_boxed_slice(),
            dirty: vec![0; keys.div_ceil(64)].into_boxed_slice(),
            list: Vec::with_capacity(keys),
        }
    }

    fn is_dirty(&self, index: usize) -> bool {
        self.dirty[index / 64] & (1 << (index % 64)) != 0
    }

    /// Store `value` at `index`, listing the key if it is newly dirty.
    fn write(&mut self, index: usize, value: V) {
        self.values[index] = value;
        if !self.is_dirty(index) {
            self.dirty[index / 64] |= 1 << (index % 64);
            // Below every key's capacity: never grows.
            self.list.push(index as u32);
        }
    }

    /// Clean: each listed key's dirty word zeroed (every set bit is a
    /// listed key's), the list emptied. O(listed keys).
    fn clear(&mut self) {
        for &index in &self.list {
            self.dirty[index as usize / 64] = 0;
        }
        self.list.clear();
    }
}

/// The pairs a [`LatestMapTx::set_all`] writes per hold of the lock: a UI
/// end that waits for the lock waits for at most this many of each call
/// in hand (about half a microsecond of writes), not a whole call.
#[cfg(not(all(test, loom)))]
pub(crate) const SET_ALL_PAGE: usize = 128;
/// Two in the loom models, so a call of three pairs takes two holds.
#[cfg(all(test, loom))]
pub(crate) const SET_ALL_PAGE: usize = 2;

/// The writers' side, under the lock.
struct Table<V> {
    half: Half<V>,
    /// The map's bit was set since the last drain.
    marked: bool,
    closed: bool,
}

struct Shared<V> {
    table: Lock<Table<V>>,
    /// The UI end's calls blocked on the lock ([`Shared::lock_ui`]): a
    /// write stands aside before the lock while it is not zero. A count,
    /// and a hint only (the lock orders the data): a stale read lets one
    /// more page or key in.
    ui_waiting: AtomicU64,
    /// How many times the UI end found the lock held and counted in (the
    /// unit tests).
    #[cfg(all(test, not(loom)))]
    ui_counted: std::sync::atomic::AtomicUsize,
    /// The holds `set_all` took, and the most pairs one wrote (the unit
    /// tests).
    #[cfg(all(test, not(loom)))]
    pages: std::sync::atomic::AtomicUsize,
    #[cfg(all(test, not(loom)))]
    longest_page: std::sync::atomic::AtomicUsize,
    keys: usize,
    /// The window's change set and the map's id there, for the writers'
    /// marks. The id's lifetime is the UI end's [`Mark`].
    changes: Changes,
    id: CellId,
}

impl<V> Shared<V> {
    /// A writer's lock (a `set`, a `set_all` page): first stand aside
    /// while the UI end waits for it, since the lock is not fair and a
    /// writer between two holds would take it straight back. The spin has
    /// no cap: the UI end counts itself out once it has the lock, which its
    /// holder lets go after one page or one key, and nothing panics between
    /// its count's in and out.
    fn lock(&self) -> LockGuard<'_, Table<V>> {
        while self.ui_waiting.load(Ordering::Acquire) != 0 {
            yield_now();
        }
        self.table.lock()
    }

    /// The UI end's lock: a `try_lock` first, and only if the lock is held
    /// counted in while it blocks. Uncontended, it costs a `try_lock`.
    fn lock_ui(&self) -> LockGuard<'_, Table<V>> {
        if let Some(table) = self.table.try_lock() {
            return table;
        }
        #[cfg(all(test, not(loom)))]
        self.ui_counted.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting::count_in(&self.ui_waiting);
        self.table.lock()
    }
}

/// The UI end counted in while it blocks on the lock, and out again as
/// it drops.
struct Waiting<'a>(&'a AtomicU64);

impl<'a> Waiting<'a> {
    fn count_in(count: &'a AtomicU64) -> Self {
        count.fetch_add(1, Ordering::Release);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// The UI thread's end of a latest map. Its drop closes the map and frees
/// its id.
pub struct LatestMap<K, V> {
    shared: Arc<Shared<V>>,
    /// The half the last drain took, cleared by the next.
    taken: Half<V>,
    /// The map's bit, freed with this end.
    mark: Mark,
    key: PhantomData<fn() -> K>,
}

/// A writer's end of a latest map. Clones write into the same map.
pub struct LatestMapTx<K, V> {
    shared: Arc<Shared<V>>,
    key: PhantomData<fn(K)>,
}

impl<K: DenseKey, V: Copy + Send> LatestMap<K, V> {
    /// A map of `keys` keys, each holding `initial` (not dirty), with its
    /// bit in `changes`, and its first writer. Every key must be a `K`:
    /// a `u8` map of 1,000 keys reaches only 256 of them.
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
            table: Lock::new(Table {
                half: Half::new(keys, initial),
                marked: false,
                closed: false,
            }),
            ui_waiting: AtomicU64::new(0),
            #[cfg(all(test, not(loom)))]
            ui_counted: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            pages: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            longest_page: std::sync::atomic::AtomicUsize::new(0),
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
            taken: Half::new(keys, initial),
            mark,
            key: PhantomData,
        };
        (map, tx)
    }

    /// The map's bit in its window's [`Changes`].
    #[must_use]
    pub fn id(&self) -> CellId {
        self.mark.id()
    }

    /// Whether its bit is in `changes`.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn is_in(&self, changes: &Changes) -> bool {
        self.mark.is_in(changes)
    }

    /// Apply the dirty keys' values, within `budget`: the writers' half
    /// swapped in under the lock, then each dirty key applied outside it
    /// in first-write order. `apply` gets each key and its value. Keys the
    /// budget did not reach go back to the writers, first in line (a key
    /// written since keeps its newer value and its place); a count budget
    /// spent before the drain begins swaps nothing. Either way the map
    /// marks itself changed, so the next drain happens. `left` counts the
    /// dirty keys left.
    pub fn drain(&mut self, budget: Budget, mut apply: impl FnMut(K, V)) -> Drained {
        if budget.spent(0) {
            let left = self.shared.lock_ui().half.list.len();
            if left > 0 {
                self.mark.set();
            }
            return Drained { applied: 0, left };
        }
        self.taken.clear();
        {
            let mut table = self.shared.lock_ui();
            std::mem::swap(&mut table.half, &mut self.taken);
            table.marked = false;
        }
        let mut applied = 0;
        while let Some(&index) = self.taken.list.get(applied) {
            if budget.spent(applied) {
                break;
            }
            apply(
                K::from_index(index as usize),
                self.taken.values[index as usize],
            );
            applied += 1;
        }
        let mut left = 0;
        if applied < self.taken.list.len() {
            left = self.give_back(applied);
            self.mark.set();
        }
        Drained { applied, left }
    }

    /// The budget ran out: hand the keys `taken.list[from..]` back to the
    /// writers' half, dirty and first in line, unless a write made a key
    /// dirty there since (its newer value wins and keeps its place). O(the
    /// writers' dirty keys) under the lock: the rotation moves the whole
    /// list. Returns how many keys are dirty there.
    ///
    /// The rotation stays under the lock (F-798c weighed moving it out):
    /// the UI end is the holder, so the hold delays writers only, never
    /// the UI thread, and the list it moves is the writers' (shared until
    /// the lock is let go). Doing it outside would take a third half (a
    /// value and a key more per key) to save writers O(their dirty keys)
    /// on a drain the budget cut short.
    #[cold]
    fn give_back(&mut self, from: usize) -> usize {
        let mut table = self.shared.lock_ui();
        let Table { half, marked, .. } = &mut *table;
        let before = half.list.len();
        for &index in &self.taken.list[from..] {
            if !half.is_dirty(index as usize) {
                half.write(index as usize, self.taken.values[index as usize]);
            }
        }
        let returned = half.list.len() - before;
        half.list.rotate_right(returned);
        // The UI end marks (`drain`): until the next drain, a write sends
        // no mark of its own.
        *marked = true;
        half.list.len()
    }
}

impl<K, V> Drop for LatestMap<K, V> {
    /// Close the map, then (with the fields) free its id.
    fn drop(&mut self) {
        self.shared.lock_ui().closed = true;
    }
}

impl<K: DenseKey, V: Copy + Send> LatestMapTx<K, V> {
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
        table.half.write(index, value);
        let first = !std::mem::replace(&mut table.marked, true);
        drop(table);
        self.marked(first);
        Ok(())
    }

    /// Write each pair, in order, 128 pairs per hold of the lock
    /// (`SET_ALL_PAGE`), standing aside before each page while the UI end
    /// waits for the lock (F-798c). A call of at most 128 pairs is still
    /// one hold. A drain may come between two pages, as between two calls
    /// (and a drain whose budget runs out may apply even one page across
    /// frames): a larger call (a book's levels, a snapshot) can reach the
    /// UI thread in two frames. Each page sends the map's mark if it is the
    /// first write since a drain.
    ///
    /// # Errors
    ///
    /// [`Closed`], once the map was dropped. A close that comes between
    /// two pages stops the rest; the pages written before it are never
    /// applied (the map's UI end is gone).
    ///
    /// # Panics
    ///
    /// If a key is not below the map's key count: nothing is written.
    pub fn set_all(&self, pairs: &[(K, V)]) -> Result<(), Closed<()>> {
        // Checked before the first lock: a panic under it would leave the
        // map marked with no mark sent, and never drained again.
        for &(key, _) in pairs {
            self.index(key);
        }
        if pairs.is_empty() {
            return if self.shared.lock().closed {
                Err(Closed(()))
            } else {
                Ok(())
            };
        }
        for page in pairs.chunks(SET_ALL_PAGE) {
            let mut table = self.shared.lock();
            if table.closed {
                return Err(Closed(()));
            }
            for &(key, value) in page {
                table.half.write(key.index(), value);
            }
            #[cfg(all(test, not(loom)))]
            {
                self.shared.pages.fetch_add(1, Ordering::Relaxed);
                self.shared
                    .longest_page
                    .fetch_max(page.len(), Ordering::Relaxed);
            }
            let first = !std::mem::replace(&mut table.marked, true);
            drop(table);
            self.marked(first);
        }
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

    /// Past the lock, the first write since a drain marks the map's bit
    /// and tells the feed waker that data waits.
    fn marked(&self, first: bool) {
        if first {
            // Past the lock, the UI end may have closed the map and freed
            // the id: a spurious change at most.
            self.shared.changes.mark(self.shared.id);
            self.shared.changes.feed(Feed::Waiting);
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
            .finish()
    }
}

impl<K, V> std::fmt::Debug for LatestMapTx<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A closed map's id is free, or another cell's. Takes the lock (a
        // writer's `{:?}`, never the UI end's), standing aside as a write.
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

    /// The feed waker hears `Waiting` once a drain: from the first write
    /// (a `set` or a `set_all`) since the last.
    #[test]
    fn the_first_write_since_a_drain_tells_the_feed_waker() {
        let fed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&fed);
        let changes = Changes::with_feed(
            8,
            "a test's cells",
            || {},
            move |feed| log.lock().unwrap().push(feed),
        );
        let calls = || std::mem::take(&mut *fed.lock().unwrap());
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 100, 0);
        tx.set(3, 1).unwrap();
        tx.set(4, 1).unwrap();
        assert_eq!(calls(), [Feed::Waiting]);
        drain_all(&mut map, Budget::UNLIMITED);
        tx.set_all(&[(5, 1), (6, 1)]).unwrap();
        tx.set(3, 2).unwrap();
        assert_eq!(calls(), [Feed::Waiting], "the next drain's");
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

    /// The budget leaves the rest dirty and first in line, so a newer
    /// value of its keys wins, and marks the map again; a write meanwhile
    /// sends no mark of its own.
    #[test]
    fn the_budget_leaves_the_rest_dirty_first_in_line_and_marks_again() {
        let (changes, wakes) = counted();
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
        tx.set(9, 19).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 2, "the map's own mark only");
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(seen, [(4, 14), (5, 99), (9, 19)], "latest wins, in order");
        // A spent budget copies nothing and keeps the map marked.
        tx.set(1, 1).unwrap();
        changes.take(|_| {});
        let (seen, drained) = drain_all(&mut map, Budget::events(0));
        assert_eq!((seen.len(), drained.left), (0, 1));
        assert!(changes.is_changed());
        // A timed budget that runs out hands its copies back, first in
        // line; a key written since keeps its newer value.
        for key in 0..16 {
            tx.set(key, 100 + u64::from(key)).unwrap();
        }
        let (seen, drained) = drain_all(&mut map, Budget::until(std::time::Instant::now()));
        assert_eq!((seen.len(), drained.left), (Budget::CLOCK_EVERY, 0));
        let (changes2, _) = counted();
        let (mut timed, timed_tx) = LatestMap::<u32, u64>::new(&changes2, 40, 0);
        for key in 0..40 {
            timed_tx.set(key, u64::from(key)).unwrap();
        }
        let (seen, drained) = drain_all(&mut timed, Budget::until(std::time::Instant::now()));
        assert_eq!(seen.len(), Budget::CLOCK_EVERY);
        assert_eq!(drained.left, 40 - Budget::CLOCK_EVERY);
        assert!(changes2.is_changed(), "marked again");
        timed_tx.set(39, 1_000).unwrap();
        timed_tx.set(0, 2_000).unwrap();
        let (seen, _) = drain_all(&mut timed, Budget::UNLIMITED);
        let mut want: Vec<(u32, u64)> = (16..40).map(|key| (key, u64::from(key))).collect();
        want[23] = (39, 1_000);
        want.push((0, 2_000));
        assert_eq!(seen, want, "handed back first, newer values kept");
    }

    /// A write during the drain to a key the budget will not reach is newer
    /// than the drain's copy: the hand-back keeps it, and the key keeps
    /// its place behind the keys handed back.
    #[test]
    fn a_write_during_the_drain_wins_over_its_handed_back_copy() {
        let (changes, _) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 4, 0);
        let writer = tx.clone();
        for key in 0..3 {
            tx.set(key, 10 + u64::from(key)).unwrap();
        }
        let mut seen = Vec::new();
        let drained = map.drain(Budget::events(1), |key, value| {
            seen.push((key, value));
            writer.set(2, 99).unwrap();
        });
        assert_eq!((seen.as_slice(), drained.left), ([(0, 10)].as_slice(), 2));
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(seen, [(1, 11), (2, 99)], "the newer write kept");
    }

    /// A `set_all` with a key past the map writes nothing and leaves the
    /// map working: the next write wakes, and the drain brings it alone.
    #[test]
    fn a_set_all_past_the_map_writes_nothing_and_loses_no_wake() {
        let (changes, wakes) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 4, 0);
        let bad = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = tx.set_all(&[(0, 1), (99, 1)]);
        }));
        assert!(bad.is_err());
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        tx.set(1, 2).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "the next write wakes");
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(seen, [(1, 2)], "nothing of the refused set_all");
    }

    /// Cloned writers on two threads write into one map; an empty
    /// `set_all` on a dropped map says so.
    #[test]
    fn cloned_writers_share_the_map() {
        let (changes, _) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 8, 0);
        let writers: Vec<_> = (0..2_u32)
            .map(|who| {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    for k in 1..=1_000 {
                        tx.set(who * 4 + k % 4, u64::from(k)).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let (mut seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        seen.sort_unstable();
        let want: Vec<(u32, u64)> = (0..8)
            .map(|key| (key, 1_000 - (4 - u64::from(key) % 4) % 4))
            .collect();
        assert_eq!(seen, want);
        drop(map);
        assert_eq!(tx.set_all(&[]), Err(Closed(())));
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

    /// F-798c: a `set_all` takes a hold per page of [`SET_ALL_PAGE`]
    /// pairs, none longer, and the drain still brings every pair, in
    /// order, latest value winning.
    #[test]
    fn a_set_all_holds_the_lock_for_a_page_at_most() {
        const KEYS: u32 = 1_000;
        let (changes, wakes) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, KEYS as usize, 0);
        let pairs: Vec<(u32, u64)> = (0..KEYS).map(|key| (key, u64::from(key) + 7)).collect();
        tx.set_all(&pairs).unwrap();
        let pages = map.shared.pages.load(Ordering::Relaxed);
        let longest = map.shared.longest_page.load(Ordering::Relaxed);
        assert_eq!(
            pages,
            (KEYS as usize).div_ceil(SET_ALL_PAGE),
            "one hold per page"
        );
        assert_eq!(longest, SET_ALL_PAGE, "no hold past a page");
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "one wake for the burst");
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(seen, pairs);
        // A key written twice in one call ends on its second value, even
        // across a page boundary.
        let mut twice: Vec<(u32, u64)> = (0..SET_ALL_PAGE as u32).map(|key| (key, 1)).collect();
        twice.push((0, 2));
        tx.set_all(&twice).unwrap();
        let (seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        assert_eq!(seen.len(), SET_ALL_PAGE);
        assert_eq!(seen[0], (0, 2));
    }

    /// F-798c: while the UI end is counted in (blocked on the lock), a
    /// `set` and a `set_all` take no lock; once it is counted out, both go
    /// on.
    #[test]
    fn a_write_stands_aside_while_the_ui_end_waits() {
        let (changes, _) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 4, 0);
        let waiting = Waiting::count_in(&map.shared.ui_waiting);
        let other = tx.clone();
        let setter = std::thread::spawn(move || other.set(2, 3));
        let writer = std::thread::spawn(move || tx.set_all(&[(0, 1), (1, 2)]));
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(
            !writer.is_finished(),
            "the page went in past a waiting UI end"
        );
        assert!(
            !setter.is_finished(),
            "the set went in past a waiting UI end"
        );
        assert_eq!(map.shared.pages.load(Ordering::Relaxed), 0);
        drop(waiting);
        assert_eq!(writer.join().unwrap(), Ok(()));
        assert_eq!(setter.join().unwrap(), Ok(()));
        let (mut seen, _) = drain_all(&mut map, Budget::UNLIMITED);
        seen.sort_unstable();
        assert_eq!(seen, [(0, 1), (1, 2), (2, 3)]);
    }

    /// F-798c: the UI end's lock counts itself in only when it finds the
    /// lock held, and out again once it has it.
    #[test]
    fn the_ui_end_counts_in_only_while_it_blocks() {
        let (changes, _) = counted();
        let (mut map, tx) = LatestMap::<u32, u64>::new(&changes, 4, 0);
        for round in 0..3 {
            tx.set(0, round).unwrap();
            drain_all(&mut map, Budget::UNLIMITED);
        }
        assert_eq!(
            map.shared.ui_counted.load(Ordering::Relaxed),
            0,
            "an uncontended drain counted in"
        );
        let shared = Arc::clone(&map.shared);
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let table = shared.lock();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(table);
        });
        held_rx.recv().unwrap();
        let shared = Arc::clone(&map.shared);
        let ui = std::thread::spawn(move || shared.lock_ui().closed);
        let start = std::time::Instant::now();
        while map.shared.ui_waiting.load(Ordering::Acquire) == 0 {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "never counted in"
            );
            std::thread::yield_now();
        }
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(!ui.join().unwrap());
        assert_eq!(map.shared.ui_counted.load(Ordering::Relaxed), 1);
        assert_eq!(
            map.shared.ui_waiting.load(Ordering::Relaxed),
            0,
            "counted out"
        );
    }
}
