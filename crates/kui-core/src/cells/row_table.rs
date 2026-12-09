//! The row table: keyed, latest-wins rows that grow, written from any
//! thread and shown through a fixed pool of slots (lists and tables at
//! any size, 1.5; the data worker's store, F-218).
//!
//! A large table keeps its rows here, not in one cell per row: the UI
//! thread holds only a cell per slot, and the slots show the rows in view.
//! One lock orders every access, so a key's writes reach the UI thread and
//! the data worker in one order:
//!
//! - **Keys** are dense `u32`s handed out by [`RowTableTx::insert`]. A
//!   removed key keeps its last value until the UI thread frees it
//!   ([`RowSlots::free`]), after the worker's order dropped it; only then
//!   is it handed out again. So a selection by key never jumps to a new
//!   row, and a removed row shown in a slot never flashes.
//! - **Storage grows in chunks** of 1,024 keys, on the writer's thread: a
//!   chunk is allocated outside the lock (a spare made ahead, or the
//!   page's chunks before an [`RowTableTx::extend`] takes the lock), so a
//!   growth never holds the lock for an allocation the UI thread could
//!   wait on. The chunk list is reserved for the table's `max` keys.
//! - **A write marks whoever shows or mirrors its key, and nobody else.**
//!   An equal write marks nothing. Otherwise the key is set dirty for the
//!   worker (a bit set sized for `max`, waking the worker on the first
//!   bit since its last take), and if the key is shown in a slot, the slot
//!   is set dirty for the UI thread: its first dirty slot since the last
//!   drain sets the table's bit in the window's [`Changes`] and calls the
//!   feed waker, as a latest map does. A write to a key no slot shows
//!   touches nothing of the UI thread and wakes no window.
//! - **The UI thread's drain** ([`RowFeed::drain`], each frame's ingest
//!   through `phase::Lease::own_row_table`) copies each dirty slot's row
//!   under the lock, then applies the copies outside it. Its work is
//!   bounded by the slots, never by the writes.
//! - **Assigning a slot** ([`RowSlots::assign`], when the window moves)
//!   sets the key's slot and copies its row under one lock. A write after
//!   the copy sees the slot and marks it dirty; a write before it is in
//!   the copy. So a slot never shows an older row than the table holds
//!   with no wake to follow, whatever writes a key had while out of view.
//! - **The worker** ([`RowWorker`]) takes its dirty keys by swapping bit
//!   sets under the lock (O(1)), then copies their rows in batches of 256
//!   under short locks, so a burst never holds the lock long.
//!
//! The UI thread's ends allocate nothing after construction: the slot
//! lists and the drain's copies are sized for the pool. `tests/loom_cells.rs`
//! models the hand-offs.

use crate::cells::sync::{Arc, Condvar, Mutex, MutexGuard};
use crate::cells::{CellId, Changes, Feed, Mark};
use crate::inbox::{Budget, Drained};

/// Keys per chunk of storage.
const CHUNK: u32 = 1_024;

/// Keys the worker copies per lock.
const BATCH: usize = 256;

/// No key, or no slot.
pub const NO_ROW: u32 = u32::MAX;

/// A key's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Live,
    /// Removed, its value kept until the UI thread frees the key.
    Removed,
    /// Free: `slot` links the next free key.
    Free,
}

#[derive(Clone, Copy)]
struct Entry<R> {
    row: R,
    /// The slot showing the key, [`NO_ROW`] if none; for a free key, the
    /// next free key.
    slot: u32,
    state: State,
}

/// How many keys a table holds, and how many it makes room for at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    /// The most keys the table hands out: [`RowTableTx::insert`] past it
    /// is refused ([`RowError::Full`]). Allocated with the table for it:
    /// the worker's dirty bits (two bits a key: 250 KB at 1,000,000) and
    /// the chunk list (a pointer a chunk of 1,024 keys).
    pub max: u32,
    /// Keys whose storage is allocated with the table.
    pub hint: u32,
}

impl Capacity {
    /// Up to `max` keys, the first `hint` allocated with the table.
    #[must_use]
    pub const fn new(max: u32, hint: u32) -> Self {
        Self { max, hint }
    }
}

/// Why a row table refused a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowError {
    /// The UI thread's end ([`RowFeed`]) was dropped.
    Closed,
    /// The table holds [`Capacity::max`] keys.
    Full,
    /// The key was never handed out, or is removed or free.
    Unknown,
}

impl std::fmt::Display for RowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Closed => "the row table's window end was dropped",
            Self::Full => "the row table holds its most keys",
            Self::Unknown => "no live row has this key",
        })
    }
}

impl std::error::Error for RowError {}

/// A set of bits over keys, with a summary bit per word, so finding the
/// set bits costs O(words / 64 + set bits).
struct Bits {
    words: Box<[u64]>,
    summary: Box<[u64]>,
    count: usize,
    /// No summary word below this one is set: pops start here.
    low: usize,
}

impl Bits {
    fn new(bits: u32) -> Self {
        let words = (bits as usize).div_ceil(64);
        Self {
            words: vec![0; words].into_boxed_slice(),
            summary: vec![0; words.div_ceil(64)].into_boxed_slice(),
            count: 0,
            low: 0,
        }
    }

    /// Set bit `index`; whether it was clear.
    fn set(&mut self, index: u32) -> bool {
        let (word, bit) = (index as usize / 64, index % 64);
        if self.words[word] & (1 << bit) != 0 {
            return false;
        }
        self.words[word] |= 1 << bit;
        self.summary[word / 64] |= 1 << (word % 64);
        self.low = self.low.min(word / 64);
        self.count += 1;
        true
    }

    /// Clear and return the lowest set bit.
    fn pop(&mut self) -> Option<u32> {
        if self.count == 0 {
            return None;
        }
        let at = self.low + self.summary[self.low..].iter().position(|&s| s != 0)?;
        self.low = at;
        let word = at * 64 + self.summary[at].trailing_zeros() as usize;
        let bit = self.words[word].trailing_zeros();
        self.words[word] &= !(1 << bit);
        if self.words[word] == 0 {
            self.summary[at] &= !(1 << (word % 64));
        }
        self.count -= 1;
        Some((word * 64) as u32 + bit)
    }
}

/// Everything behind the lock.
struct Table<R> {
    /// `chunks[k / CHUNK][k % CHUNK]` is key `k`'s entry, for every key
    /// below `next`. Reserved for `max` keys: never moves.
    chunks: Vec<Vec<Entry<R>>>,
    /// Keys handed out so far.
    next: u32,
    /// The first free key, [`NO_ROW`] if none.
    free: u32,
    /// A chunk allocated outside the lock, for the next growth.
    spare: Option<Vec<Entry<R>>>,
    /// The worker's dirty keys, its writers' half.
    worker: Bits,
    worker_waiting: bool,
    nudged: bool,
    /// Each slot's key, [`NO_ROW`] if none.
    slots: Box<[u32]>,
    /// A bit per slot: dirty since the last drain.
    dirty_bits: Box<[u64]>,
    /// The dirty slots in first-write order (capacity: every slot).
    dirty: Vec<u32>,
    /// The table's bit was set since the last drain.
    marked: bool,
    closed: bool,
}

impl<R: Copy> Table<R> {
    fn entry(&self, key: u32) -> Option<&Entry<R>> {
        if key >= self.next {
            return None;
        }
        Some(&self.chunks[(key / CHUNK) as usize][(key % CHUNK) as usize])
    }

    fn entry_mut(&mut self, key: u32) -> Option<&mut Entry<R>> {
        if key >= self.next {
            return None;
        }
        Some(&mut self.chunks[(key / CHUNK) as usize][(key % CHUNK) as usize])
    }

    fn live(&self, key: u32) -> bool {
        self.entry(key).is_some_and(|e| e.state == State::Live)
    }

    /// Set `slot` dirty; whether this is the first mark since the drain.
    fn dirty_slot(&mut self, slot: u32) -> bool {
        let (word, bit) = (slot as usize / 64, slot % 64);
        if self.dirty_bits[word] & (1 << bit) == 0 {
            self.dirty_bits[word] |= 1 << bit;
            // Below the pool's capacity: never grows.
            self.dirty.push(slot);
        }
        !std::mem::replace(&mut self.marked, true)
    }

    fn clear_dirty(&mut self, slot: u32) {
        self.dirty_bits[slot as usize / 64] &= !(1 << (slot % 64));
    }

    /// A key for `row`: a free one, or the next. `fresh` holds chunks
    /// allocated outside the lock.
    fn hand_out(&mut self, row: R, max: u32, fresh: &mut Vec<Vec<Entry<R>>>) -> Option<u32> {
        let entry = Entry {
            row,
            slot: NO_ROW,
            state: State::Live,
        };
        if self.free != NO_ROW {
            let key = self.free;
            let at = self.entry_mut(key)?;
            let next = at.slot;
            *at = entry;
            self.free = next;
            return Some(key);
        }
        if self.next >= max {
            return None;
        }
        let key = self.next;
        let chunk = (key / CHUNK) as usize;
        if chunk == self.chunks.len() {
            // A cold path: `fresh`, else the spare, else (two writers'
            // growths meeting) an allocation under the lock.
            let new = fresh
                .pop()
                .or_else(|| self.spare.take())
                .unwrap_or_else(|| Vec::with_capacity(CHUNK as usize));
            self.chunks.push(new);
        }
        self.chunks[chunk].push(entry);
        self.next += 1;
        Some(key)
    }

    /// Whether the table could grow by another chunk with no spare made.
    fn wants_spare(&self, max: u32) -> bool {
        self.spare.is_none() && (self.chunks.len() as u64) * u64::from(CHUNK) < u64::from(max)
    }
}

struct Shared<R> {
    table: Mutex<Table<R>>,
    /// The worker's wait.
    wake: Condvar,
    max: u32,
    pool: u32,
    /// The window's change set and the table's id there. The id's lifetime
    /// is the [`RowFeed`]'s [`Mark`].
    changes: Changes,
    id: CellId,
}

impl<R> Shared<R> {
    fn lock(&self) -> MutexGuard<'_, Table<R>> {
        self.table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Past the lock: the first dirty slot since a drain marks the table's
    /// bit and tells the feed waker; the first dirty key since the worker's
    /// take wakes a waiting worker.
    fn after_write(&self, ui_first: bool, wake_worker: bool) {
        if ui_first {
            // Past the lock, the UI end may have closed the table and
            // freed the id: a spurious change at most.
            self.changes.mark(self.id);
            self.changes.feed(Feed::Waiting);
        }
        if wake_worker {
            self.wake.notify_one();
        }
    }
}

/// A new row table: its writers' end, the UI thread's two ends and the
/// worker's end. Bind the ends you keep: a `..` in a `let` drops the
/// others, and dropping `feed` closes the table.
pub struct RowTable<R> {
    /// The writers' end. Clones write into the same table.
    pub tx: RowTableTx<R>,
    /// The UI thread's drain, owned by a window's ingest
    /// (`phase::Lease::own_row_table`). Its drop closes the table.
    pub feed: RowFeed<R>,
    /// The UI thread's slots: which key each shows. Kept in the state that
    /// owns the slot cells.
    pub slots: RowSlots<R>,
    /// The data worker's end.
    pub worker: RowWorker<R>,
}

impl<R: Copy + PartialEq + Send> RowTable<R> {
    /// A table of up to `capacity.max` keys, shown through `pool` slots,
    /// with its bit in `changes`.
    ///
    /// # Panics
    ///
    /// If `capacity.max` is 0 or [`u32::MAX`], `capacity.hint` is past it,
    /// or `pool` is 0 or past 65,536.
    #[must_use]
    pub fn new(changes: &Changes, capacity: Capacity, pool: u32) -> Self {
        assert!(
            capacity.max > 0 && capacity.max < NO_ROW && capacity.hint <= capacity.max,
            "a row table holds 1 to u32::MAX - 1 keys, its hint at most that"
        );
        assert!(
            (1..=65_536).contains(&pool),
            "a row table shows 1 to 65,536 slots"
        );
        let mut chunks = Vec::with_capacity(capacity.max.div_ceil(CHUNK) as usize);
        for _ in 0..capacity.hint.div_ceil(CHUNK) {
            chunks.push(Vec::with_capacity(CHUNK as usize));
        }
        let mut table = Table {
            chunks,
            next: 0,
            free: NO_ROW,
            spare: None,
            worker: Bits::new(capacity.max),
            worker_waiting: false,
            nudged: false,
            slots: vec![NO_ROW; pool as usize].into_boxed_slice(),
            dirty_bits: vec![0; (pool as usize).div_ceil(64)].into_boxed_slice(),
            dirty: Vec::with_capacity(pool as usize),
            marked: false,
            closed: false,
        };
        if table.wants_spare(capacity.max) {
            table.spare = Some(Vec::with_capacity(CHUNK as usize));
        }
        let mark = changes.register();
        let shared = Arc::new(Shared {
            table: Mutex::new(table),
            wake: Condvar::new(),
            max: capacity.max,
            pool,
            changes: changes.clone(),
            id: mark.id(),
        });
        Self {
            tx: RowTableTx {
                shared: Arc::clone(&shared),
            },
            feed: RowFeed {
                shared: Arc::clone(&shared),
                staged: Vec::with_capacity(pool as usize),
                mark,
            },
            slots: RowSlots {
                shared: Arc::clone(&shared),
                keys: vec![NO_ROW; pool as usize].into_boxed_slice(),
                staged: Vec::with_capacity(pool as usize),
                staged_at: vec![NO_ROW; pool as usize].into_boxed_slice(),
            },
            worker: RowWorker {
                taken: Bits::new(capacity.max),
                batch: Vec::with_capacity(BATCH),
                shared,
            },
        }
    }
}

/// A writer's end of a row table.
pub struct RowTableTx<R> {
    shared: Arc<Shared<R>>,
}

impl<R: Copy + PartialEq + Send> RowTableTx<R> {
    /// Add `row` under a new key: a freed one, or the next.
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`], or [`RowError::Full`] at [`Capacity::max`]
    /// keys.
    pub fn insert(&self, row: R) -> Result<u32, RowError> {
        let mut none = Vec::new();
        let mut table = self.shared.lock();
        if table.closed {
            return Err(RowError::Closed);
        }
        let key = table
            .hand_out(row, self.shared.max, &mut none)
            .ok_or(RowError::Full)?;
        let wake = table.worker.set(key) && table.worker_waiting;
        let spare = table.wants_spare(self.shared.max);
        drop(table);
        self.shared.after_write(false, wake);
        if spare {
            self.make_spare();
        }
        Ok(key)
    }

    /// Add each of `rows` under a new key, pushed to `keys` in order, under
    /// one lock (a page of a load; F-128's lesson: one lock a page, not a
    /// row). The chunks it may need are allocated before the lock.
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`], or [`RowError::Full`] if the table has no room
    /// for all of `rows`: then nothing is added.
    pub fn extend(&self, rows: &[R], keys: &mut Vec<u32>) -> Result<(), RowError> {
        let Ok(count) = u32::try_from(rows.len()) else {
            return Err(RowError::Full);
        };
        // The chunks the page needs past the table's and its spare, read
        // under a first lock; a growth by another writer meanwhile is the
        // rare case that allocates under the lock (`Table::hand_out`).
        let need = {
            let table = self.shared.lock();
            let keys = (u64::from(table.next) + u64::from(count)).div_ceil(u64::from(CHUNK));
            let have = table.chunks.len() as u64 + u64::from(table.spare.is_some());
            keys.saturating_sub(have)
        };
        let mut fresh: Vec<Vec<Entry<R>>> = (0..need)
            .map(|_| Vec::with_capacity(CHUNK as usize))
            .collect();
        keys.reserve(rows.len());
        let mut table = self.shared.lock();
        if table.closed {
            return Err(RowError::Closed);
        }
        let mut room = self.shared.max - table.next;
        let mut free = table.free;
        while free != NO_ROW && room < count {
            room += 1;
            free = table.entry(free).map_or(NO_ROW, |e| e.slot);
        }
        if room < count {
            return Err(RowError::Full);
        }
        let mut wake = false;
        for &row in rows {
            let key = table
                .hand_out(row, self.shared.max, &mut fresh)
                .ok_or(RowError::Full)?;
            wake |= table.worker.set(key);
            keys.push(key);
        }
        wake &= table.worker_waiting;
        if table.spare.is_none() {
            table.spare = fresh.pop();
        }
        let spare = table.wants_spare(self.shared.max);
        drop(table);
        drop(fresh);
        self.shared.after_write(false, wake);
        if spare {
            self.make_spare();
        }
        Ok(())
    }

    /// Set `key`'s row (latest wins; an equal row changes nothing).
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`], or [`RowError::Unknown`] if `key` is not live.
    pub fn upsert(&self, key: u32, row: R) -> Result<(), RowError> {
        let mut table = self.shared.lock();
        if table.closed {
            return Err(RowError::Closed);
        }
        if !table.live(key) {
            return Err(RowError::Unknown);
        }
        let (ui_first, wake) = Self::write(&mut table, key, row);
        drop(table);
        self.shared.after_write(ui_first, wake);
        Ok(())
    }

    /// Set each pair's row under one lock.
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`], or [`RowError::Unknown`] if a key is not live:
    /// then nothing is written.
    pub fn upsert_all(&self, pairs: &[(u32, R)]) -> Result<(), RowError> {
        let mut table = self.shared.lock();
        if table.closed {
            return Err(RowError::Closed);
        }
        if !pairs.iter().all(|&(key, _)| table.live(key)) {
            return Err(RowError::Unknown);
        }
        let (mut ui_first, mut wake) = (false, false);
        for &(key, row) in pairs {
            let (ui, worker) = Self::write(&mut table, key, row);
            ui_first |= ui;
            wake |= worker;
        }
        drop(table);
        self.shared.after_write(ui_first, wake);
        Ok(())
    }

    /// Remove `key`: the worker's next order drops it, and a slot showing
    /// it keeps its last row until the UI thread frees the key
    /// ([`RowSlots::free`]).
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`], or [`RowError::Unknown`] if `key` is not live.
    pub fn remove(&self, key: u32) -> Result<(), RowError> {
        let mut table = self.shared.lock();
        if table.closed {
            return Err(RowError::Closed);
        }
        let Some(entry) = table.entry_mut(key).filter(|e| e.state == State::Live) else {
            return Err(RowError::Unknown);
        };
        entry.state = State::Removed;
        let wake = table.worker.set(key) && table.worker_waiting;
        drop(table);
        self.shared.after_write(false, wake);
        Ok(())
    }

    /// `key`'s row, if it is live (a copy, under the lock).
    #[must_use]
    pub fn get(&self, key: u32) -> Option<R> {
        let table = self.shared.lock();
        table
            .entry(key)
            .filter(|e| e.state == State::Live)
            .map(|e| e.row)
    }

    /// Wake the worker's [`RowWorker::wait`] with no rows changed: its
    /// query or sort changed, or it should stop.
    pub fn nudge(&self) {
        let mut table = self.shared.lock();
        table.nudged = true;
        let wake = table.worker_waiting;
        drop(table);
        self.shared.after_write(false, wake);
    }

    /// Store `row` at live `key`; what to tell past the lock.
    fn write(table: &mut Table<R>, key: u32, row: R) -> (bool, bool) {
        let Some(entry) = table.entry_mut(key) else {
            return (false, false);
        };
        if entry.row == row {
            return (false, false);
        }
        entry.row = row;
        let slot = entry.slot;
        let wake = table.worker.set(key) && table.worker_waiting;
        let ui_first = slot != NO_ROW && table.dirty_slot(slot);
        (ui_first, wake)
    }

    /// Allocate the next growth's chunk outside the lock.
    #[cold]
    fn make_spare(&self) {
        let chunk = Vec::with_capacity(CHUNK as usize);
        let mut table = self.shared.lock();
        if table.spare.is_none() {
            table.spare = Some(chunk);
        }
    }
}

impl<R> Clone for RowTableTx<R> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

/// The UI thread's drain of a row table: the dirty slots' rows, each
/// frame. Its drop closes the table and frees its id.
pub struct RowFeed<R> {
    shared: Arc<Shared<R>>,
    /// The rows copied under the lock (capacity: every slot).
    staged: Vec<(u32, R)>,
    /// The table's bit, freed with this end.
    mark: Mark,
}

impl<R: Copy + PartialEq + Send> RowFeed<R> {
    /// The table's bit in its window's [`Changes`].
    #[must_use]
    pub fn id(&self) -> CellId {
        self.mark.id()
    }

    /// Whether its bit is in `changes`.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn is_in(&self, changes: &Changes) -> bool {
        self.mark.is_in(changes)
    }

    /// Apply each dirty slot's row, within `budget`: copied under the lock
    /// in first-write order, then applied outside it; `apply` gets the slot
    /// and its row. Slots the budget did not reach are dirty again, first
    /// in line, and the table marks itself changed (their rows are read
    /// again next time, so the newest wins). A dirty slot whose key was
    /// unassigned since is skipped.
    pub fn drain(&mut self, budget: Budget, mut apply: impl FnMut(u32, &R)) -> Drained {
        if budget.spent(0) {
            let left = self.shared.lock().dirty.len();
            if left > 0 {
                self.mark.set();
            }
            return Drained { applied: 0, left };
        }
        self.staged.clear();
        {
            let mut table = self.shared.lock();
            let mut at = 0;
            while let Some(&slot) = table.dirty.get(at) {
                at += 1;
                table.clear_dirty(slot);
                let key = table.slots[slot as usize];
                if let Some(entry) = table.entry(key) {
                    self.staged.push((slot, entry.row));
                }
            }
            table.dirty.clear();
            table.marked = false;
        }
        let mut applied = 0;
        while let Some((slot, row)) = self.staged.get(applied) {
            if budget.spent(applied) {
                break;
            }
            apply(*slot, row);
            applied += 1;
        }
        let mut left = 0;
        if applied < self.staged.len() {
            left = self.give_back(applied);
            self.mark.set();
        }
        Drained { applied, left }
    }

    /// The budget ran out: the slots `staged[from..]` are dirty again,
    /// first in line. Returns how many slots are dirty.
    #[cold]
    fn give_back(&self, from: usize) -> usize {
        let mut table = self.shared.lock();
        let before = table.dirty.len();
        for &(slot, _) in &self.staged[from..] {
            table.dirty_slot(slot);
        }
        let returned = table.dirty.len() - before;
        table.dirty.rotate_right(returned);
        // The UI end marks (`drain`): until the next drain, a write sends
        // no mark of its own.
        table.marked = true;
        table.dirty.len()
    }
}

impl<R> Drop for RowFeed<R> {
    /// Close the table and wake a waiting worker; then (with the fields)
    /// free its id.
    fn drop(&mut self) {
        let mut table = self.shared.lock();
        table.closed = true;
        drop(table);
        self.shared.wake.notify_all();
    }
}

/// The UI thread's slots of a row table: which key each slot shows.
pub struct RowSlots<R> {
    shared: Arc<Shared<R>>,
    /// Each slot's key, as the table holds it (read with no lock).
    keys: Box<[u32]>,
    /// The rows copied under the lock (capacity: every slot).
    staged: Vec<(u32, R)>,
    /// Each slot's place in `staged`, [`NO_ROW`] if none.
    staged_at: Box<[u32]>,
}

impl<R: Copy + PartialEq + Send> RowSlots<R> {
    /// The table's slot count.
    #[must_use]
    pub fn pool(&self) -> u32 {
        self.shared.pool
    }

    /// The key `slot` shows, if any.
    #[must_use]
    pub fn key(&self, slot: u32) -> Option<u32> {
        self.keys
            .get(slot as usize)
            .copied()
            .filter(|&k| k != NO_ROW)
    }

    /// Show each pair's key in its slot ([`NO_ROW`]: show none), under one
    /// lock, then give `apply` each newly shown slot and its row, outside
    /// it. A key moved from another slot leaves that slot empty; a slot
    /// that already shows its key is left as it is. From the lock on, a
    /// write to a shown key marks its slot.
    ///
    /// # Errors
    ///
    /// [`RowError::Unknown`] if a key was never handed out or is free:
    /// then nothing changes.
    ///
    /// # Panics
    ///
    /// If a slot is not below [`Self::pool`].
    pub fn assign(
        &mut self,
        pairs: &[(u32, u32)],
        mut apply: impl FnMut(u32, &R),
    ) -> Result<(), RowError> {
        let pool = self.shared.pool;
        assert!(
            pairs.iter().all(|&(slot, _)| slot < pool),
            "a slot past the row table's {pool}"
        );
        self.staged.clear();
        {
            let mut table = self.shared.lock();
            let known = |key: u32| {
                key == NO_ROW || table.entry(key).is_some_and(|e| e.state != State::Free)
            };
            if !pairs.iter().all(|&(_, key)| known(key)) {
                return Err(RowError::Unknown);
            }
            for &(slot, key) in pairs {
                let old = table.slots[slot as usize];
                if old == key {
                    continue;
                }
                if let Some(entry) = table.entry_mut(old).filter(|e| e.slot == slot) {
                    entry.slot = NO_ROW;
                }
                table.slots[slot as usize] = key;
                let Some(entry) = table.entry_mut(key) else {
                    continue;
                };
                let moved = std::mem::replace(&mut entry.slot, slot);
                let row = entry.row;
                if moved != NO_ROW {
                    table.slots[moved as usize] = NO_ROW;
                }
                // At most one copy a slot (a slot named twice: its last key
                // wins), so the copies fit the pool.
                let at = &mut self.staged_at[slot as usize];
                if *at == NO_ROW {
                    *at = self.staged.len() as u32;
                    self.staged.push((slot, row));
                } else {
                    self.staged[*at as usize].1 = row;
                }
            }
            self.keys.copy_from_slice(&table.slots);
        }
        for (slot, row) in &self.staged {
            self.staged_at[*slot as usize] = NO_ROW;
            // A slot emptied later in the list shows nothing.
            if self.keys[*slot as usize] != NO_ROW {
                apply(*slot, row);
            }
        }
        Ok(())
    }

    /// Free each removed key, once the worker's order dropped it: a slot
    /// showing it shows none, and [`RowTableTx::insert`] may hand the key
    /// out again.
    ///
    /// # Errors
    ///
    /// [`RowError::Unknown`] if a key is not removed: then nothing changes.
    pub fn free(&mut self, keys: &[u32]) -> Result<(), RowError> {
        let mut table = self.shared.lock();
        if !keys
            .iter()
            .all(|&key| table.entry(key).is_some_and(|e| e.state == State::Removed))
        {
            return Err(RowError::Unknown);
        }
        for &key in keys {
            let head = table.free;
            let Some(entry) = table.entry_mut(key).filter(|e| e.state == State::Removed) else {
                // The same key twice: freed already.
                continue;
            };
            let slot = std::mem::replace(&mut entry.slot, head);
            entry.state = State::Free;
            table.free = key;
            if slot != NO_ROW {
                table.slots[slot as usize] = NO_ROW;
            }
        }
        self.keys.copy_from_slice(&table.slots);
        Ok(())
    }
}

/// The data worker's end of a row table: the keys written since its last
/// take, with their rows.
pub struct RowWorker<R> {
    shared: Arc<Shared<R>>,
    /// The keys the last swap took, cleared as they are copied.
    taken: Bits,
    /// One batch's keys and rows (capacity [`BATCH`]).
    batch: Vec<(u32, Option<R>)>,
}

impl<R: Copy + PartialEq + Send> RowWorker<R> {
    /// Each key written since the last take, in key order, with its row
    /// (`None`: removed, its key not yet freed). Returns how many. The
    /// dirty keys are swapped out under the lock, then copied in batches
    /// of 256 under short locks: a write meanwhile is in its batch's copy,
    /// or dirties its key again for the next take.
    pub fn take(&mut self, mut each: impl FnMut(u32, Option<&R>)) -> usize {
        std::mem::swap(&mut self.shared.lock().worker, &mut self.taken);
        let mut count = 0;
        loop {
            self.batch.clear();
            while self.batch.len() < BATCH {
                let Some(key) = self.taken.pop() else {
                    break;
                };
                self.batch.push((key, None));
            }
            if self.batch.is_empty() {
                return count;
            }
            {
                let table = self.shared.lock();
                for (key, row) in &mut self.batch {
                    *row = table
                        .entry(*key)
                        .filter(|e| e.state == State::Live)
                        .map(|e| e.row);
                }
            }
            for (key, row) in &self.batch {
                each(*key, row.as_ref());
            }
            count += self.batch.len();
        }
    }

    /// Block until a key is written, [`RowTableTx::nudge`] is called, or the
    /// table closes; `false` once it is closed. Returns at once if any
    /// happened since the last take or wait.
    pub fn wait(&mut self) -> bool {
        let mut table = self.shared.lock();
        loop {
            if table.closed {
                return false;
            }
            if std::mem::take(&mut table.nudged) || table.worker.count > 0 {
                return true;
            }
            table.worker_waiting = true;
            table = self
                .shared
                .wake
                .wait(table)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            table.worker_waiting = false;
        }
    }
}

impl<R> std::fmt::Debug for RowTableTx<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowTableTx")
            .field("max", &self.shared.max)
            .finish_non_exhaustive()
    }
}

impl<R> std::fmt::Debug for RowFeed<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowFeed")
            .field("id", &self.mark.id())
            .field("pool", &self.shared.pool)
            .finish_non_exhaustive()
    }
}

impl<R> std::fmt::Debug for RowSlots<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowSlots")
            .field("pool", &self.shared.pool)
            .finish_non_exhaustive()
    }
}

impl<R> std::fmt::Debug for RowWorker<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowWorker").finish_non_exhaustive()
    }
}

impl<R> std::fmt::Debug for RowTable<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowTable")
            .field("feed", &self.feed)
            .finish_non_exhaustive()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A row with a key-dependent payload, so copies can be told apart.
    type Row = (u32, u64);

    fn counted() -> (Changes, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let changes = Changes::new(8, move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        (changes, wakes)
    }

    fn table(changes: &Changes, max: u32, pool: u32) -> RowTable<Row> {
        RowTable::new(changes, Capacity::new(max, 0), pool)
    }

    fn drain(feed: &mut RowFeed<Row>, budget: Budget) -> (Vec<(u32, Row)>, Drained) {
        let mut seen = Vec::new();
        let drained = feed.drain(budget, |slot, row| seen.push((slot, *row)));
        (seen, drained)
    }

    fn assign(slots: &mut RowSlots<Row>, pairs: &[(u32, u32)]) -> Vec<(u32, Row)> {
        let mut seen = Vec::new();
        slots
            .assign(pairs, |slot, row| seen.push((slot, *row)))
            .unwrap();
        seen
    }

    fn take(worker: &mut RowWorker<Row>) -> Vec<(u32, Option<Row>)> {
        let mut seen = Vec::new();
        let count = worker.take(|key, row| seen.push((key, row.copied())));
        assert_eq!(count, seen.len());
        seen
    }

    /// Keys are dense from 0; a key past the live ones, and every key once
    /// the table is full or closed, is refused.
    #[test]
    fn keys_are_dense_and_refused_past_the_table() {
        let (changes, _) = counted();
        let RowTable { tx, feed, .. } = table(&changes, 3, 2);
        for k in 0..3 {
            assert_eq!(tx.insert((k, 0)), Ok(k));
        }
        assert_eq!(tx.insert((9, 0)), Err(RowError::Full));
        assert_eq!(tx.upsert(3, (3, 1)), Err(RowError::Unknown));
        assert_eq!(tx.upsert(NO_ROW, (3, 1)), Err(RowError::Unknown));
        tx.upsert(1, (1, 5)).unwrap();
        assert_eq!(tx.get(1), Some((1, 5)));
        assert_eq!(tx.get(3), None);
        drop(feed);
        assert_eq!(tx.upsert(1, (1, 6)), Err(RowError::Closed));
        assert_eq!(tx.remove(1), Err(RowError::Closed));
        assert_eq!(tx.get(1), Some((1, 5)), "reads go on");
    }

    /// Test 23 of the 1.5 note (`out_of_view_tick_wakes_nothing`): a write
    /// to a key no slot shows wakes no window and marks nothing; once a slot
    /// shows it, the slot gets its newest row and its writes wake.
    #[test]
    fn a_write_out_of_view_wakes_nothing() {
        let (changes, wakes) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            mut worker,
        } = table(&changes, 100, 4);
        let key = tx.insert((0, 0)).unwrap();
        for tick in 1..=50 {
            tx.upsert(key, (0, tick)).unwrap();
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 0, "no wake");
        assert!(!changes.is_changed(), "no bit");
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, []);
        assert_eq!(take(&mut worker), [(key, Some((0, 50)))], "the worker's");
        // Shown: its newest row, then a write wakes once a burst.
        assert_eq!(assign(&mut slots, &[(2, key)]), [(2, (0, 50))]);
        tx.upsert(key, (0, 51)).unwrap();
        tx.upsert(key, (0, 52)).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [(2, (0, 52))]);
        // Not shown again: quiet again.
        assign(&mut slots, &[(2, NO_ROW)]);
        tx.upsert(key, (0, 53)).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, []);
    }

    /// An equal write marks nothing, for the window or the worker.
    #[test]
    fn an_equal_write_marks_nothing() {
        let (changes, wakes) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            mut worker,
        } = table(&changes, 4, 1);
        let key = tx.insert((7, 7)).unwrap();
        assign(&mut slots, &[(0, key)]);
        take(&mut worker);
        tx.upsert(key, (7, 7)).unwrap();
        tx.upsert_all(&[(key, (7, 7))]).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert_eq!(take(&mut worker), []);
    }

    /// The drain visits the dirty slots only, in first-write order, each
    /// with its key's latest row; a burst marks the table once.
    #[test]
    fn the_drain_applies_each_dirty_slot_once_with_its_latest_row() {
        let (changes, wakes) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 2_000, 8);
        let mut keys = Vec::new();
        let rows: Vec<Row> = (0..2_000).map(|k| (k, 0)).collect();
        tx.extend(&rows, &mut keys).unwrap();
        assert_eq!(keys, (0..2_000).collect::<Vec<_>>());
        assign(&mut slots, &[(0, 1_500), (1, 3), (5, 900)]);
        tx.upsert(900, (900, 1)).unwrap();
        tx.upsert(1_500, (1_500, 1)).unwrap();
        tx.upsert_all(&[(900, (900, 2)), (4, (4, 9)), (3, (3, 3))])
            .unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "one wake a burst");
        let (seen, drained) = drain(&mut feed, Budget::UNLIMITED);
        assert_eq!(seen, [(5, (900, 2)), (0, (1_500, 1)), (1, (3, 3))]);
        assert_eq!(
            drained,
            Drained {
                applied: 3,
                left: 0
            }
        );
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [], "clean");
        changes.take(|_| {});
        tx.upsert(3, (3, 4)).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 2, "the next burst wakes");
    }

    /// The budget leaves the rest dirty, first in line, each read again
    /// (so a newer row wins), and marks the table again.
    #[test]
    fn the_budget_leaves_the_rest_dirty_first_in_line() {
        let (changes, wakes) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 8, 8);
        for k in 0..6 {
            tx.insert((k, 0)).unwrap();
        }
        let pairs: Vec<(u32, u32)> = (0..6).map(|k| (k, k)).collect();
        assign(&mut slots, &pairs);
        for k in 0..6 {
            tx.upsert(k, (k, 1)).unwrap();
        }
        changes.take(|_| {});
        let (seen, drained) = drain(&mut feed, Budget::events(4));
        assert_eq!(seen.len(), 4);
        assert_eq!(drained.left, 2);
        assert!(changes.take(|id| assert_eq!(id, feed.id())), "marked again");
        tx.upsert(5, (5, 2)).unwrap();
        tx.upsert(0, (0, 2)).unwrap();
        assert_eq!(
            wakes.load(Ordering::Relaxed),
            2,
            "the table's own mark only"
        );
        let (seen, _) = drain(&mut feed, Budget::UNLIMITED);
        assert_eq!(seen, [(4, (4, 1)), (5, (5, 2)), (0, (0, 2))]);
        // A spent budget copies nothing and keeps the table marked.
        tx.upsert(1, (1, 3)).unwrap();
        changes.take(|_| {});
        let (seen, drained) = drain(&mut feed, Budget::events(0));
        assert_eq!((seen.len(), drained.left), (0, 1));
        assert!(changes.is_changed());
    }

    /// Assigning: a key moved between slots leaves the old slot empty, a
    /// slot named twice keeps its last key and is applied once, an
    /// unknown key changes nothing.
    #[test]
    fn assigning_moves_keys_and_refuses_unknown_ones() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            ..
        } = table(&changes, 8, 4);
        for k in 0..4 {
            tx.insert((k, u64::from(k))).unwrap();
        }
        assert_eq!(
            assign(&mut slots, &[(0, 0), (1, 1)]),
            [(0, (0, 0)), (1, (1, 1))]
        );
        assert_eq!(assign(&mut slots, &[(0, 0)]), [], "already shown");
        assert_eq!(assign(&mut slots, &[(2, 0)]), [(2, (0, 0))]);
        assert_eq!((slots.key(0), slots.key(2)), (None, Some(0)), "moved");
        assert_eq!(
            assign(&mut slots, &[(3, 2), (3, 3), (1, NO_ROW)]),
            [(3, (3, 3))],
            "the last key a slot is named with"
        );
        assert_eq!(slots.key(1), None);
        assert_eq!(
            slots.assign(&[(0, 1), (1, 99)], |_, _| panic!("nothing applied")),
            Err(RowError::Unknown)
        );
        assert_eq!(slots.key(0), None, "nothing changed");
        // The old slot of a moved key no longer marks.
        let (changes2, wakes) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes2, 8, 4);
        tx.insert((0, 0)).unwrap();
        assign(&mut slots, &[(0, 0)]);
        assign(&mut slots, &[(1, 0)]);
        tx.upsert(0, (0, 1)).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [(1, (0, 1))]);
    }

    /// Test 32 of the 1.5 note (`removed_row_no_flash`): a removed row
    /// keeps its row in its slot, marks nothing for the window, reaches
    /// the worker as removed, and is refused writes; freed, its slot
    /// empties and its key is handed out again, newest first.
    #[test]
    fn a_removed_row_keeps_its_row_until_freed() {
        let (changes, wakes) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            mut worker,
        } = table(&changes, 4, 2);
        for k in 0..3 {
            tx.insert((k, 1)).unwrap();
        }
        assign(&mut slots, &[(0, 1)]);
        take(&mut worker);
        tx.remove(1).unwrap();
        assert_eq!(wakes.load(Ordering::Relaxed), 0, "nothing to show");
        assert_eq!(slots.key(0), Some(1), "still shown");
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, []);
        assert_eq!(tx.upsert(1, (1, 2)), Err(RowError::Unknown));
        assert_eq!(tx.remove(1), Err(RowError::Unknown));
        assert_eq!(tx.get(1), None);
        assert_eq!(take(&mut worker), [(1, None)]);
        // A slot may still be given a removed key, which the order on
        // glass still holds; a free key is refused.
        assert_eq!(assign(&mut slots, &[(1, 1)]), [(1, (1, 1))]);
        assert_eq!(slots.free(&[0]), Err(RowError::Unknown), "live");
        slots.free(&[1, 1]).unwrap();
        assert_eq!((slots.key(0), slots.key(1)), (None, None));
        assert_eq!(
            slots.assign(&[(0, 1)], |_, _| {}),
            Err(RowError::Unknown),
            "free"
        );
        tx.remove(2).unwrap();
        slots.free(&[2]).unwrap();
        assert_eq!(tx.insert((8, 8)), Ok(2), "the last freed first");
        assert_eq!(tx.insert((9, 9)), Ok(1));
        assert_eq!(tx.insert((7, 7)), Ok(3));
        assert_eq!(tx.insert((6, 6)), Err(RowError::Full));
        assert_eq!(
            take(&mut worker),
            [(1, Some((9, 9))), (2, Some((8, 8))), (3, Some((7, 7)))]
        );
    }

    /// Storage grows past the hint in chunks, a page under one lock; the
    /// worker takes thousands of keys in batches; a page with no room is
    /// refused whole.
    #[test]
    fn storage_grows_and_the_worker_takes_in_batches() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = RowTable::<Row>::new(&changes, Capacity::new(5_000, 100), 2);
        let rows: Vec<Row> = (0..1_500).map(|k| (k, 1)).collect();
        let mut keys = Vec::new();
        tx.extend(&rows, &mut keys).unwrap();
        tx.extend(&rows, &mut keys).unwrap();
        for k in 0..1_000 {
            tx.insert((k, 2)).unwrap();
        }
        assert_eq!(keys.len(), 3_000);
        let seen = take(&mut worker);
        assert_eq!(seen.len(), 4_000);
        assert!(seen.iter().enumerate().all(|(i, &(k, _))| k as usize == i));
        assert_eq!(seen[3_999], (3_999, Some((999, 2))));
        keys.clear();
        assert_eq!(tx.extend(&rows, &mut keys), Err(RowError::Full));
        assert!(keys.is_empty());
        assert_eq!(take(&mut worker), []);
        tx.extend(&rows[..1_000], &mut keys).unwrap();
        assert_eq!(tx.insert((0, 0)), Err(RowError::Full));
    }

    /// The worker's wait returns at once when keys are dirty or a nudge
    /// came, blocks until a write otherwise, and says when the table closes.
    #[test]
    fn the_worker_waits_for_a_write_a_nudge_or_the_close() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed,
            mut worker,
            ..
        } = table(&changes, 8, 1);
        tx.insert((0, 0)).unwrap();
        assert!(worker.wait(), "dirty");
        take(&mut worker);
        tx.nudge();
        assert!(worker.wait(), "nudged");
        let writer = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                tx.upsert(0, (0, 1)).unwrap();
            })
        };
        assert!(worker.wait(), "woken by the write");
        writer.join().unwrap();
        assert_eq!(take(&mut worker), [(0, Some((0, 1)))]);
        let closer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(feed);
        });
        assert!(!worker.wait(), "closed");
        closer.join().unwrap();
    }

    /// A writer thread far faster than the drains: the shown slot's rows
    /// never go back and it ends on the last; the worker's do the same.
    #[test]
    fn a_fast_writer_ends_on_its_last_row() {
        const WRITES: u64 = 20_000;
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            mut worker,
        } = table(&changes, 4, 2);
        for k in 0..4 {
            tx.insert((k, 0)).unwrap();
        }
        assign(&mut slots, &[(1, 2)]);
        let writer = std::thread::spawn(move || {
            for k in 1..=WRITES {
                tx.upsert((k % 4) as u32, ((k % 4) as u32, k)).unwrap();
            }
        });
        let (mut shown, mut mirror) = (0, [0_u64; 4]);
        let mut step = |feed: &mut RowFeed<Row>, worker: &mut RowWorker<Row>| {
            feed.drain(Budget::UNLIMITED, |slot, row| {
                assert_eq!((slot, row.0), (1, 2));
                assert!(row.1 > shown, "the slot went back");
                shown = row.1;
            });
            worker.take(|key, row| {
                let row = row.expect("live");
                assert!(row.1 >= mirror[key as usize], "the worker went back");
                mirror[key as usize] = row.1;
            });
        };
        while !writer.is_finished() {
            step(&mut feed, &mut worker);
            std::thread::yield_now();
        }
        writer.join().unwrap();
        step(&mut feed, &mut worker);
        assert_eq!(shown, WRITES - 2);
        assert_eq!(mirror, [WRITES, WRITES - 3, WRITES - 2, WRITES - 1]);
    }
}
