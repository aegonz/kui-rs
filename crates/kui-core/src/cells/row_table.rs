//! The row table: keyed, latest-wins rows that grow, written from any
//! thread and shown through a fixed pool of slots (lists and tables at
//! any size; the data worker's store, F-218).
//!
//! A large table keeps its rows here, not in one cell per row: the UI
//! thread holds only a cell per slot, and the slots show the rows in view.
//! One lock orders every write, so a key's writes reach the UI thread and
//! the data worker in one order. Nobody holds it long: a writer for at most
//! a page of 1,024 rows, the worker for a batch of 256 keys, and fewer while
//! a UI end waits. The lock is not fair (a writer that lets it go takes it
//! straight back), so the UI thread's blocking calls ([`RowSlots::assign`],
//! [`RowSlots::get`], [`RowTableTx::nudge`], [`RowTableTx::update_ui`],
//! the feed's drop) count
//! themselves in before they lock; writers and the worker
//! stand aside while any is counted, and a page or batch in hand looks
//! every 64 rows or keys and lets the lock go if one is: the UI thread
//! waits for at most 64 of the page or batch in hand, and at most 64 more
//! from each writer (and the worker) that passed its check before the
//! count rose, not for a page nor a whole bulk call. A single-row call
//! (`insert`, `upsert`, `remove`, [`RowTableTx::get`]) that finds the lock
//! held counts itself in a second count, which pages and batches stand
//! aside for between two holds until one counted call gets the lock (one
//! hand-off a gap, so single writers that keep the count up cannot stall
//! them), or until a bounded number of yields or a bounded time has passed
//! if none does (a single writer counted in and not running): while it is
//! runnable, it waits for the page or batch in hand, plus one more from
//! each bulk holder whose aside ran out before it got the lock or that let
//! another counted call in first, not a whole bulk call. Only a bulk call
//! waits for whole bulk calls. These bounds count rows: a holder preempted
//! or parked inside its hold adds its scheduling delay. The lock is `kui_sync::Lock`: on Apple targets an
//! `os_unfair_lock`, whose word names its holder, so a UI end blocked on
//! it lends the holder its priority; on other targets std's lock, which
//! lends none (the wait's bound there is owed). `tests/row_table.rs`
//! measures the wait at the window's priority beside a loaded machine.
//!
//! The shown slots' rows reach the UI thread with no lock. Each slot hands
//! its newest row over through three cells (a triple buffer): the writer
//! side (serialized by the table's lock) fills one, the drain reads
//! another, and the third passes between them by an atomic swap; the dirty
//! slots are atomic bits. So the drain never waits and never misses: a
//! write to a shown key that returned before a drain began is applied by
//! it (within its budget), and a writer paused inside its copy delays only
//! its own write. What a budget leaves is carried to a later drain, first
//! in line. The window's wake is not lock-free: the first shown write since
//! a drain ends its page there (or its single-row call) and sends the wake
//! once it lets the lock go, so the wake waits for no other row; a writer
//! paused between that row and its wake delays the wake for every shown
//! row written meanwhile (they find the table marked).
//!
//! - **Keys** are dense `u32`s handed out by [`RowTableTx::insert`]. A
//!   removed key keeps its last value until the worker frees it
//!   ([`RowWorker::free`]), after it took the removal (once) and the UI
//!   thread released the key (it showed the order without it); a key a
//!   slot still shows then is freed when [`RowSlots::assign`] moves the
//!   slot off it. Only then is it handed out again. So a selection by key
//!   never jumps to a new row, and a removed row shown in a slot never
//!   flashes.
//! - **Storage grows in chunks** of 1,024 keys, each allocated (or taken
//!   from the hint's, held cold until then) and its pages written outside
//!   the lock: a first spare with the table, then a spare made ahead on a
//!   writer's thread, or the chunk an [`RowTableTx::extend`] page needs
//!   before that page's lock (topped up if another writer grew the table
//!   meanwhile). So a growth holds the lock for a page fault (a cold
//!   chunk's) or an allocation only when inserts cross chunks faster than
//!   the spare is made again. The chunk list,
//!   reserved for the table's `max` keys, the UI ends' copy buffers and
//!   the worker's bit sets are written with the table too, and an extend
//!   writes the pages of its caller's key buffer a page at a time, before
//!   each page's lock.
//! - **A write marks whoever shows or mirrors its key, and nobody else.**
//!   An equal write marks nothing. Otherwise the key is set dirty for the
//!   worker (a bit set sized for `max`, waking the worker on the first
//!   bit since its last take), and if the key is shown in a slot, the slot
//!   is set dirty for the UI thread: its first dirty slot since the last
//!   drain sets the table's bit in the window's [`Changes`] and calls the
//!   feed waker, as a latest map does. A write to a key no slot shows
//!   touches nothing of the UI thread and wakes no window.
//! - **The UI thread's drain** ([`RowFeed::drain`], each frame's ingest
//!   through `phase::Lease::own_row_table`) takes the dirty bits and each
//!   dirty slot's newest row with no lock, then applies them. Its work is
//!   bounded by the slots (a word of bits per 64 slots, and the dirty
//!   slots), never by the writes.
//! - **Assigning a slot** ([`RowSlots::assign`], when the window moves)
//!   sets the key's slot and publishes its row under the table's lock, as a
//!   write does. A write after it sees the slot and marks it dirty; a write
//!   before it is in the row published. So a slot never shows an older row
//!   than the table holds with no wake to follow, whatever writes a key had
//!   while out of view. The drain and [`RowSlots::assign`] run on one
//!   thread (the UI thread), never at once.
//! - **The worker** ([`RowWorker`]) takes its dirty keys by swapping bit
//!   sets under the lock (O(1)), then copies their rows in batches of 256
//!   under short locks, so a burst never holds the lock long.
//!
//! The UI thread's ends allocate nothing after construction: the slot
//! lists, the shown slots' cells (three rows a slot) and the drain's copies
//! are sized for the pool. `tests/loom_cells.rs` models the hand-offs.

use crate::cells::sync::{
    Arc, AtomicBool, AtomicU8, AtomicU64, Lock, LockGuard, Ordering, Thread, UnsafeCell, current,
    park, yield_now,
};
use crate::cells::{CellId, Changes, Feed, Mark};
use crate::inbox::{Budget, Drained};

// The loom models scale [`CHUNK`], [`PAGE`] and [`LOOK`] down (8, 8 and
// 2), keeping a page within a chunk, so a model of a few pages and three
// threads finishes: each row a page holds is a step loom explores, and
// the sizes change no ordering.

/// Keys per chunk of storage (a page spans at most two chunks).
#[cfg(not(loom))]
pub(crate) const CHUNK: u32 = 1_024;
#[cfg(loom)]
pub(crate) const CHUNK: u32 = 8;

/// Keys the worker copies per lock, at most.
const BATCH: usize = 256;

/// Rows a writer hands out, writes or removes per lock, at most.
#[cfg(not(loom))]
pub(crate) const PAGE: usize = 1_024;
#[cfg(loom)]
pub(crate) const PAGE: usize = 8;

/// The rows or keys a writer's page or the worker's batch handles between
/// two looks at a waiting UI end ([`Part`]).
#[cfg(not(loom))]
pub(crate) const LOOK: usize = 64;
#[cfg(loom)]
pub(crate) const LOOK: usize = 2;

/// The most times a writer's page or the worker's batch yields, between
/// two holds, waiting for a single-row write to get the lock while one is
/// counted in ([`Shared::lock_bulk`]): then it takes the lock anyway, so a
/// single writer counted in and not running cannot stall a bulk call or
/// the worker. A liveness bound only: an aside ends at the first hand-off.
/// 512 is four times 128, the top of the highest bucket (64-127 yields)
/// the hand-offs reached in a quiet run of a single write beside a bulk
/// writer (lane D's window r3, 2026-12-10); [`SINGLE_ASIDE_WALL`] bounds
/// the same aside in time.
#[cfg(not(loom))]
const SINGLE_ASIDE: u32 = 512;
/// Two in the loom models: the cap's value changes no ordering, and each
/// yield is a step loom explores.
#[cfg(loom)]
const SINGLE_ASIDE: u32 = 2;

/// The longest a page's or batch's aside for a single-row write lasts,
/// from its first look ([`Shared::lock_bulk`]): a yield on a loaded
/// machine can give the core away for long, so a bound in yields alone is
/// no bound in time. The same four times rule as [`SINGLE_ASIDE`], at
/// about 1 µs a yield. Not in the loom models, which have no time.
#[cfg(not(loom))]
const SINGLE_ASIDE_WALL: std::time::Duration = std::time::Duration::from_micros(500);

/// What a row table's asides did (the loom models, through
/// [`RowTableTx::asides`]).
#[cfg(all(test, loom))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AsideCounts {
    /// The single-row calls that counted in.
    pub(crate) counted_in: usize,
    /// The bulk asides for a single-row write that gave up.
    pub(crate) gave_up: usize,
    /// The yields bulk holders made for a waiting single-row write.
    pub(crate) single_yields: usize,
    /// The bulk asides that ended at a hand-off.
    pub(crate) handed_off: usize,
    /// The yields writers made for a waiting UI end.
    pub(crate) ui_yields: usize,
    /// The asides for a UI end that the model's cap ended
    /// ([`RowTableTx::cap_ui_aside`]).
    pub(crate) ui_capped: usize,
}

/// No key, or no slot.
pub const NO_ROW: u32 = u32::MAX;

/// The rows an extend page makes chunks for, of the `rest` it has left:
/// its own and, if a page follows, the next page's (so the chunk the next
/// page starts in is made before this page's lock, and is the table's
/// spare between the two).
fn ahead(rest: usize) -> u32 {
    rest.min(2 * PAGE) as u32
}

/// A key's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Live,
    /// Removed and not yet taken by the worker; its value kept until the
    /// worker frees the key.
    Removed,
    /// Removed and taken by the worker, once (a `None` from
    /// [`RowWorker::take`]); its value kept until the worker frees the key.
    Dropped,
    /// Freed by the worker while a slot showed it: the slot keeps its last
    /// row, and the key goes free when [`RowSlots::assign`] moves the slot
    /// off it. No slot may be given it meanwhile.
    Freeing,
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
    /// is refused ([`RowError::Full`]). Allocated with the table for it,
    /// and its pages written then (so no first use faults under the lock):
    /// the worker's dirty bits (two bits a key: 250 KB at 1,000,000) and
    /// the chunk list (a `Vec` header, 24 bytes, a chunk of 1,024 keys:
    /// 23 KB at 1,000,000). [`RowTable::new`] writes them in about 10 µs
    /// per 1,000,000 keys: pass the real bound, not `u32::MAX - 1` (a
    /// gigabyte and tens of milliseconds).
    pub max: u32,
    /// Keys whose storage is allocated with the table: memory the table
    /// holds from the start, so its writers allocate none for them. Held
    /// cold: [`RowTable::new`] writes none of its pages but one chunk's
    /// (the first spare: an allocation and a chunk, not half a millisecond
    /// per 100,000 keys of 128-byte rows), and the writers that first use a
    /// chunk of it write its pages outside the lock, as they do a chunk
    /// they allocate.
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
    /// The table has no room: [`Capacity::max`] keys are handed out
    /// (a removed key counts until it is free: freed by the worker, or, if
    /// a slot still showed it then, once [`RowSlots::assign`] moves the
    /// slot off it), or an [`RowTableTx::extend`] in progress reserved the
    /// rest; for `extend`, less room than its rows.
    Full,
    /// The key was never handed out, or is not in the state the call
    /// needs (live to write or remove; handed out and not freed or freeing
    /// to show). Keys carry no generation: once a removed key is freed and
    /// handed out again, a call with the old key meets the new row and gets
    /// no error (see [`RowTableTx`]; [`RowTableTx::update_ui`]'s check can
    /// tell the rows apart and refuse it).
    Unknown,
    /// A bulk call ([`RowTableTx::upsert_all`], [`RowTableTx::remove_all`],
    /// [`RowWorker::free`]) skipped this many keys that were not in the
    /// state it needs (a key named twice counts once for each time it was
    /// not), and did the rest. Never 0; it saturates at [`u32::MAX`]. A
    /// close partway through `upsert_all` or `remove_all` returns
    /// [`Self::Closed`] instead, with no count (`free` frees on after a
    /// close).
    Skipped(u32),
    /// [`RowTableTx::update_ui`]'s check answered that the key's row is not
    /// the one it meant (a reused key, or a field changed elsewhere):
    /// nothing was written.
    Refused,
}

impl std::fmt::Display for RowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("the row table's window end was dropped"),
            Self::Full => f.write_str("the row table holds its most keys"),
            Self::Unknown => f.write_str("the key is not in the state this call needs"),
            Self::Skipped(1) => f.write_str("1 key was not in the state this call needs"),
            Self::Skipped(keys) => {
                write!(f, "{keys} keys were not in the state this call needs")
            }
            Self::Refused => f.write_str("the call's check refused the key's row"),
        }
    }
}

/// A bulk call's result: `skipped` keys not in the state it needed.
const fn skipped(skipped: u32) -> Result<(), RowError> {
    if skipped == 0 {
        Ok(())
    } else {
        Err(RowError::Skipped(skipped))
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
    /// Its words' pages are written here, so a first set under a lock
    /// faults none.
    fn new(bits: u32) -> Self {
        let words = (bits as usize).div_ceil(64);
        let mut set = Self {
            words: vec![0; words].into_boxed_slice(),
            summary: vec![0; words.div_ceil(64)].into_boxed_slice(),
            count: 0,
            low: 0,
        };
        touch_zeroed(&mut set.words);
        touch_zeroed(&mut set.summary);
        set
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
    /// How many keys are free.
    free_len: u32,
    /// Keys an [`RowTableTx::extend`] in progress made room for and has
    /// not handed out yet: other writers count them as taken.
    reserved: u32,
    /// A chunk made outside the lock, for the next growth.
    spare: Option<Touched<R>>,
    /// The hint's chunks no growth took yet, their pages not written, and
    /// chunks an extend made and did not use, given back with their pages
    /// written (reserved for the hint's: a chunk given back fits).
    cold: Vec<Cold<R>>,
    /// The worker's dirty keys, its writers' half.
    worker: Bits,
    /// Chunks `hand_out` allocated under the lock (tests read it).
    #[cfg(test)]
    grown_under_lock: u32,
    /// Cold chunks `hand_out` took under the lock, their pages unwritten
    /// (tests read it).
    #[cfg(test)]
    cold_under_lock: u32,
    /// Rows an extend handed out after the close (tests read it).
    #[cfg(test)]
    handed_closed: u32,
    /// The most chunks an extend held made at a page's lock (tests read
    /// it).
    #[cfg(test)]
    most_fresh: usize,
    worker_waiting: bool,
    /// The worker's thread while it waits (recorded at each wait), to
    /// unpark past the lock.
    worker_thread: Option<Thread>,
    nudged: bool,
    /// Each slot's key, [`NO_ROW`] if none.
    slots: Box<[u32]>,
    /// Each shown slot's back cell: the writers' side of [`Shown`], here so
    /// that only a holder of the lock publishes.
    backs: Backs,
    closed: bool,
}

impl<R> Table<R> {
    /// The waiting worker's thread to unpark past the lock, if `wake`. A
    /// handle's clone counts a reference: nothing allocated under the lock.
    fn waker(&self, wake: bool) -> Option<Thread> {
        if wake {
            // The worker sets its flag and its handle in one hold.
            debug_assert!(
                self.worker_thread.is_some(),
                "a waiting worker with no handle"
            );
            self.worker_thread.clone()
        } else {
            None
        }
    }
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

    /// Keys a writer may still take: never handed out, or free, less those
    /// an `extend` reserved.
    fn room(&self, max: u32) -> u32 {
        // `free_len <= next <= max` and `reserved` is at most the rest.
        max - self.next + self.free_len - self.reserved
    }

    /// A key for `row`: a free one, or the next. `fresh` holds chunks
    /// made outside the lock.
    fn hand_out(&mut self, row: R, max: u32, fresh: &mut Vec<Touched<R>>) -> Option<u32> {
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
            self.free_len -= 1;
            return Some(key);
        }
        if self.next >= max {
            return None;
        }
        let key = self.next;
        let chunk = (key / CHUNK) as usize;
        if chunk == self.chunks.len() {
            // A cold path: `fresh`, else the spare, else (an insert that
            // crosses a chunk before the spare is made again) a cold chunk,
            // whose pages then fault under the lock as the keys reach them
            // (no allocation under it), else an allocation under the lock.
            let new = match fresh.pop().or_else(|| self.spare.take()) {
                Some(Touched(new)) => new,
                None => match self.cold.pop() {
                    Some(Cold(new)) => {
                        #[cfg(test)]
                        {
                            self.cold_under_lock += 1;
                        }
                        new
                    }
                    None => {
                        #[cfg(test)]
                        {
                            self.grown_under_lock += 1;
                        }
                        Vec::with_capacity(CHUNK as usize)
                    }
                },
            };
            self.chunks.push(new);
        }
        self.chunks[chunk].push(entry);
        self.next += 1;
        Some(key)
    }

    /// How many chunks `rows` new keys would grow into past the table's
    /// chunks, its spare and `held` chunks a writer made: free keys go
    /// first, then keys from `next` on, as `hand_out` takes them.
    fn chunks_short(&self, rows: u32, held: usize) -> u64 {
        let past_free = rows.saturating_sub(self.free_len);
        let end = (u64::from(self.next) + u64::from(past_free)).div_ceil(u64::from(CHUNK));
        let have = self.chunks.len() as u64 + u64::from(self.spare.is_some()) + held as u64;
        end.saturating_sub(have)
    }

    /// A cold chunk for a writer that needs `want` chunks, to write its
    /// pages outside the lock (O(1) under it).
    fn take_cold(&mut self, want: u64) -> Option<Cold<R>> {
        if want == 0 { None } else { self.cold.pop() }
    }

    /// Give unused chunks back to `cold` while it has room (no allocation
    /// under the lock): a writer that made more than it used keeps the
    /// hint's memory held. The rest stay in `chunks`, for the caller to
    /// drop past the lock.
    fn give_back(&mut self, chunks: &mut Vec<Touched<R>>) {
        while self.cold.len() < self.cold.capacity() {
            let Some(Touched(chunk)) = chunks.pop() else {
                break;
            };
            self.cold.push(Cold(chunk));
        }
    }

    /// Whether the table could grow by another chunk with no spare made.
    fn wants_spare(&self, max: u32) -> bool {
        self.spare.is_none() && (self.chunks.len() as u64) * u64::from(CHUNK) < u64::from(max)
    }

    /// Mark `key` dirty for the worker; whether to wake it. The first mark
    /// since it waited takes its waiting flag, so a burst wakes it once.
    fn worker_dirty(&mut self, key: u32) -> bool {
        self.worker.set(key) && std::mem::take(&mut self.worker_waiting)
    }

    /// Put `key` on the free list: no slot shows it, and its storage is
    /// there (`key` was handed out).
    fn free_key(&mut self, key: u32) {
        let head = self.free;
        let entry = &mut self.chunks[(key / CHUNK) as usize][(key % CHUNK) as usize];
        entry.slot = head;
        entry.state = State::Free;
        self.free = key;
        self.free_len += 1;
    }

    /// Remove live `key`; `None` if it is not live, else whether to wake
    /// the worker.
    fn remove(&mut self, key: u32) -> Option<bool> {
        let entry = self.entry_mut(key).filter(|e| e.state == State::Live)?;
        entry.state = State::Removed;
        Some(self.worker_dirty(key))
    }
}

/// The bytes between two writes that reach every page: the smallest page
/// KUI runs on (Apple Silicon's are 16 KiB, so there it writes four times
/// what it needs, a few dozen small writes a chunk).
const PAGE_BYTES: usize = 4_096;

/// Write the pages of the first `len` elements of `vec`'s spare capacity
/// (at most all of it), so pushes into them fault none: a zeroed element
/// every [`PAGE_BYTES`] and the last one, which reaches every page. Each
/// value written is opaque to the compiler, which could otherwise fold
/// zeroes written right after an allocation into a zeroed allocation that
/// writes no page.
fn touch<T>(vec: &mut Vec<T>, len: usize) {
    if size_of::<T>() == 0 {
        return;
    }
    let step = (PAGE_BYTES / size_of::<T>()).max(1);
    let spare = vec.spare_capacity_mut();
    let len = len.min(spare.len());
    let spare = &mut spare[..len];
    for slot in spare.iter_mut().step_by(step) {
        *slot = std::hint::black_box(std::mem::MaybeUninit::zeroed());
    }
    if let Some(last) = spare.last_mut() {
        *last = std::hint::black_box(std::mem::MaybeUninit::zeroed());
    }
    std::hint::black_box(vec.as_mut_ptr());
}

/// Write the pages of a zeroed allocation: an item every [`PAGE_BYTES`] and
/// the last one (a zero written as an opaque value, so it is not dropped
/// as already there).
fn touch_zeroed<T: Copy + Default>(items: &mut [T]) {
    for item in items
        .iter_mut()
        .step_by((PAGE_BYTES / size_of::<T>()).max(1))
    {
        *item = std::hint::black_box(T::default());
    }
    if let Some(last) = items.last_mut() {
        *last = std::hint::black_box(T::default());
    }
}

/// [`touch_zeroed`] for atomic words no other thread can see yet.
fn touch_atomic(words: &[AtomicU64]) {
    for word in words.iter().step_by(PAGE_BYTES / size_of::<u64>()) {
        word.store(std::hint::black_box(0), Ordering::Relaxed);
    }
    if let Some(last) = words.last() {
        last.store(std::hint::black_box(0), Ordering::Relaxed);
    }
}

/// An empty chunk for [`CHUNK`] keys whose pages are written: the only
/// kind a writer's made chunks and the spare hold, so the growth that
/// takes one faults no page under the lock.
struct Touched<R>(Vec<Entry<R>>);

/// An empty chunk for [`CHUNK`] keys of the hint's, whose pages may not be
/// written yet: made a [`Touched`] only by [`made`], outside the lock.
struct Cold<R>(Vec<Entry<R>>);

/// A chunk ready for a growth, made outside the lock: `cold`'s pages
/// written, or a new chunk's.
fn made<R>(cold: Option<Cold<R>>) -> Touched<R> {
    let mut chunk = cold.map_or_else(|| Vec::with_capacity(CHUNK as usize), |Cold(chunk)| chunk);
    touch(&mut chunk, CHUNK as usize);
    #[cfg(all(test, not(loom)))]
    tests::CHUNKS_MADE.with(|made| made.set(made.get() + 1));
    Touched(chunk)
}

/// `want` chunks made outside the lock into `fresh`: `cold` first (taken
/// under the lock before), then new ones.
fn make_chunks<R>(fresh: &mut Vec<Touched<R>>, want: u64, mut cold: Option<Cold<R>>) {
    for _ in 0..want {
        fresh.push(made(cold.take()));
    }
}

/// A vector for `len` items, its pages written.
fn touched_vec<T>(len: usize) -> Vec<T> {
    let mut vec = Vec::with_capacity(len);
    touch(&mut vec, len);
    vec
}

/// A shown slot's hand-off word: its middle cell's index.
const MIDDLE: u8 = 0b11;

/// A shown slot's hand-off word: the middle cell holds a row the drain has
/// not taken yet.
const FRESH: u8 = 0b100;

/// The shown slots' side of a row table, with no lock: each slot's row
/// passes from the writers to the UI thread's drain through three cells (a
/// triple buffer). The writers' side owns the back cell (its index in
/// [`Backs`], inside the table, so only a holder of the table's lock
/// publishes: the writers' copies and [`RowSlots::assign`] are one writer
/// at a time). The drain owns the front cell (its index in [`Fronts`],
/// inside its `&mut` [`RowFeed`]). The middle cell is nobody's: a publish
/// swaps its back cell in as the middle, FRESH, and takes the old middle
/// as its next back; the drain swaps its front cell in as the middle when
/// it finds FRESH, and reads the cell it took. So the drain never waits
/// and never misses, and a writer paused inside its copy delays only its
/// own unfinished write.
///
/// The dirty slots are a bit set of atomic words, and the first mark since
/// a drain is an atomic flag: a write sets its slot's bit after it
/// publishes, then sets the flag and marks the table's bit if it was
/// clear; the drain clears the flag, then swaps every word to 0 (every
/// word, never one skipped after a plain load: each swap's release is what
/// lets a later writer see the cleared flag). Only read-modify-writes
/// change a dirty word or the flag.
struct Shown<R> {
    /// Three cells a slot: `cells[slot * 3 + i]`.
    cells: Box<[UnsafeCell<Option<R>>]>,
    /// Each slot's hand-off word: [`MIDDLE`] and [`FRESH`].
    state: Box<[AtomicU8]>,
    /// A bit per slot: published since the drain took its word.
    dirty: Box<[AtomicU64]>,
    /// The table's bit was set since the drain cleared this.
    marked: AtomicBool,
}

// SAFETY: every cell has one owner at a time. A slot's back cell (its index
// in `Backs`, which lives in the table) is written only by a holder of the
// table's lock, so the mutex hands it from one writer to the next (and to
// `RowSlots::assign`); its front cell (its index in `Fronts`, which lives
// in the one `RowFeed`) is read only by the drain, through `&mut RowFeed`;
// its middle cell is read and written by nobody. A cell changes hands only
// through `state`'s swaps, all `AcqRel`: a publish releases its write to
// the drain that takes the cell as its front, and the drain's swap
// releases its last read of a front cell to the writer that later takes
// that cell as its back. The three indices of a slot are a permutation of
// 0, 1 and 2 under both swaps. Rows cross threads by value: `R: Send`.
unsafe impl<R: Send> Sync for Shown<R> {}

/// Each shown slot's back cell index: the writers' side of [`Shown`], kept
/// in the table, so only a holder of its lock can publish. Made only by
/// [`RowTable::new`], one per table.
struct Backs(Box<[u8]>);

/// Each shown slot's front cell index: the drain's side of [`Shown`], kept
/// in the one [`RowFeed`]. Made only by [`RowTable::new`], one per table.
struct Fronts(Box<[u8]>);

impl<R: Copy + PartialEq> Shown<R> {
    /// `pool` slots, each showing nothing, every page written.
    fn new(pool: u32) -> (Self, Backs, Fronts) {
        let pool = pool as usize;
        let mut cells = touched_vec(pool * 3);
        cells.extend((0..pool * 3).map(|_| UnsafeCell::new(None)));
        let dirty: Box<[AtomicU64]> = (0..pool.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        touch_atomic(&dirty);
        let mut fronts = vec![0; pool].into_boxed_slice();
        touch_zeroed(&mut fronts);
        let shown = Self {
            cells: cells.into_boxed_slice(),
            // Front 0, middle 1, back 2: no row fresh.
            state: (0..pool).map(|_| AtomicU8::new(1)).collect(),
            dirty,
            marked: AtomicBool::new(false),
        };
        (
            shown,
            Backs(vec![2; pool].into_boxed_slice()),
            Fronts(fronts),
        )
    }

    /// Hand `row` to `slot`'s drain: write it to the slot's back cell, then
    /// swap that cell in as the middle, fresh. Sets no dirty bit. `backs`
    /// must be the one [`Shown::new`] made with `self`: another table's
    /// would let a writer write a cell the drain reads.
    fn publish(&self, backs: &mut Backs, slot: u32, row: Option<R>) {
        let back = &mut backs.0[slot as usize];
        debug_assert!(*back < 3);
        {
            let write = self.cells[slot as usize * 3 + usize::from(*back)].get_mut();
            // SAFETY: the back cell is the writers' side's (see `Shown`),
            // and `&mut Backs` is held only under the table's lock.
            unsafe {
                *write.deref() = row;
            }
        }
        // A loom operation between the copy and the swap (the models' rows
        // yield in `==`), so a model runs the drain while a writer is
        // paused inside its copy.
        #[cfg(all(test, loom))]
        #[expect(clippy::eq_op, reason = "the compare is the loom operation")]
        std::hint::black_box(row.map(|row| row == row));
        #[cfg(all(test, not(loom)))]
        tests::pause::at_publish();
        let old = self.state[slot as usize].swap(*back | FRESH, Ordering::AcqRel);
        *back = old & MIDDLE;
    }

    /// Take `slot`'s newest publication as the drain's front cell, if one
    /// is fresh: whether one was. `fronts` must be the one [`Shown::new`]
    /// made with `self`, as for [`Self::front`].
    fn consume(&self, fronts: &mut Fronts, slot: u32) -> bool {
        let state = &self.state[slot as usize];
        // Relaxed: a publication the drain must see happened before the
        // swap that took its dirty bit; a later one sets the bit again.
        if state.load(Ordering::Relaxed) & FRESH == 0 {
            return false;
        }
        let front = &mut fronts.0[slot as usize];
        let old = state.swap(*front, Ordering::AcqRel);
        debug_assert!(old & FRESH != 0, "only the drain takes a fresh row");
        *front = old & MIDDLE;
        true
    }

    /// The row in `slot`'s front cell: the newest the drain consumed.
    /// `fronts` must be the one [`Shown::new`] made with `self`: another
    /// table's could name a cell a writer is writing.
    fn front(&self, fronts: &Fronts, slot: u32) -> Option<R> {
        let read = self.cells[slot as usize * 3 + usize::from(fronts.0[slot as usize])].get();
        // SAFETY: the front cell is the drain's side's (see `Shown`), and
        // `&Fronts` is the drain's.
        unsafe { *read.deref() }
    }

    /// Set `slot` dirty, after its publish: whether this is the first mark
    /// since the drain cleared the flag.
    fn dirty_slot(&self, slot: u32) -> bool {
        self.dirty[slot as usize / 64].fetch_or(1 << (slot % 64), Ordering::AcqRel);
        // A set flag was set after the drain's clear (the swap above
        // synchronizes with the drain's, which follows the clear), by a
        // write or drain whose mark a later drain answers.
        !self.marked.load(Ordering::Relaxed) && !self.marked.swap(true, Ordering::AcqRel)
    }
}

/// The shown slots' hand-off alone, for the loom model of its cells
/// (`tests/loom_cells.rs`): a writer's side and the drain's side of one
/// [`Shown`], each for its own thread.
#[cfg(all(test, loom))]
pub(crate) fn shown_ends(pool: u32) -> (ShownWriter, ShownReader) {
    let (shown, backs, fronts) = Shown::new(pool);
    let shown = Arc::new(shown);
    (
        ShownWriter {
            shown: Arc::clone(&shown),
            backs,
        },
        ShownReader { shown, fronts },
    )
}

/// The writers' side of [`shown_ends`].
#[cfg(all(test, loom))]
pub(crate) struct ShownWriter {
    shown: Arc<Shown<u32>>,
    backs: Backs,
}

#[cfg(all(test, loom))]
impl ShownWriter {
    /// Publish `row` to `slot`.
    pub(crate) fn publish(&mut self, slot: u32, row: u32) {
        self.shown.publish(&mut self.backs, slot, Some(row));
    }
}

/// The drain's side of [`shown_ends`].
#[cfg(all(test, loom))]
pub(crate) struct ShownReader {
    shown: Arc<Shown<u32>>,
    fronts: Fronts,
}

#[cfg(all(test, loom))]
impl ShownReader {
    /// `slot`'s newest publication, if one is fresh.
    pub(crate) fn take(&mut self, slot: u32) -> Option<u32> {
        self.shown
            .consume(&mut self.fronts, slot)
            .then(|| self.shown.front(&self.fronts, slot))
            .flatten()
    }
}

struct Shared<R> {
    table: Lock<Table<R>>,
    /// The shown slots' rows and dirty bits, handed to the drain with no
    /// lock.
    shown: Shown<R>,
    /// The UI ends' calls waiting for the lock ([`Shared::lock_ui`]):
    /// writers and the worker stand aside while it is not zero. A count, so
    /// two UI ends on two threads cannot clear each other's wait; a hint
    /// only (the lock orders the data): a stale read lets one more page in.
    ui_waiting: AtomicU64,
    /// The single-row writes waiting for the lock ([`Shared::lock_single`]):
    /// writers' pages and the worker's batches stand aside between two
    /// holds while it is not zero, until `single_served` moves or for at
    /// most [`SINGLE_ASIDE`] yields. A count and a hint, as `ui_waiting`.
    single_waiting: AtomicU64,
    /// The single-row writes that got the lock while the count was up: a
    /// counted one once it has the lock, or one whose `try_lock` won while
    /// another was counted in. A bulk holder's aside ends when it moves
    /// (one hand-off): some single write went, not necessarily the counted
    /// one (single against single stays the lock's unfairness).
    single_served: AtomicU64,
    /// How many times a page or batch stopped standing aside for a
    /// single-row write at [`SINGLE_ASIDE`] yields (the tests).
    #[cfg(test)]
    gave_up: std::sync::atomic::AtomicUsize,
    /// How many times a page or batch stopped standing aside for a
    /// single-row write at [`SINGLE_ASIDE_WALL`] (the unit tests).
    #[cfg(all(test, not(loom)))]
    timed_out: std::sync::atomic::AtomicUsize,
    /// Each yield of a page's or batch's aside for a single-row write
    /// sleeps this many µs instead, if not zero (the unit tests' slow
    /// yields, as on a loaded machine).
    #[cfg(all(test, not(loom)))]
    slow_yields: AtomicU64,
    /// How many times a page's or batch's aside ended at a hand-off (the
    /// tests).
    #[cfg(test)]
    handed_off: std::sync::atomic::AtomicUsize,
    /// The yields each aside that ended at a hand-off made, by powers of
    /// two: 0, 1, 2-3, 4-7, and so on (the measurements set the cap from
    /// its tail).
    #[cfg(all(test, not(loom)))]
    handoff_yields: [std::sync::atomic::AtomicUsize; 16],
    /// How many single-row calls found the lock held and counted in (the
    /// tests).
    #[cfg(test)]
    counted_in: std::sync::atomic::AtomicUsize,
    /// The yields bulk holders made standing aside for a single-row write
    /// (the loom models: a model's most in one run shows the asides end).
    #[cfg(all(test, loom))]
    aside_yields: std::sync::atomic::AtomicUsize,
    /// The yields writers made standing aside for a UI end (the loom
    /// models).
    #[cfg(all(test, loom))]
    ui_aside_yields: std::sync::atomic::AtomicUsize,
    /// The asides for a UI end that `ui_aside_capped` ended (the loom
    /// models).
    #[cfg(all(test, loom))]
    ui_asides_capped: std::sync::atomic::AtomicUsize,
    /// The looks bulk asides for a single-row write made at `single_served`,
    /// the first of each aside its start (the hand-off test waits on them).
    #[cfg(all(test, not(loom)))]
    aside_looks: std::sync::atomic::AtomicUsize,
    /// Let a page's or batch's aside for a single-row write end only at a
    /// hand-off or once the count is down, past [`SINGLE_ASIDE`] and
    /// [`SINGLE_ASIDE_WALL`] (the hand-off test: on a loaded machine either
    /// bound can end the aside before the counted call gets the lock). Read
    /// once a `lock_bulk` call.
    #[cfg(all(test, not(loom)))]
    aside_unbounded: AtomicBool,
    /// Taken dirty bits whose slot had no fresh row (a loom model's
    /// positive control).
    #[cfg(all(test, loom))]
    stale_bits: std::sync::atomic::AtomicUsize,
    /// Send every single-row call down the counted path, as a `try_lock`
    /// that found the lock held would (the loom models: where a model's
    /// holds give loom's search no point at which a `try_lock` meets a
    /// held lock, the counted path goes untried; two single writers beside
    /// a bulk writer counted in 0 times in 1,841 runs without it).
    #[cfg(all(test, loom))]
    singles_counted: std::sync::atomic::AtomicBool,
    /// End a writer's aside for a waiting UI end after [`SINGLE_ASIDE`]
    /// yields, as if the count had gone (the loom model of all three ends:
    /// with two writers standing aside for one UI end, loom's search hands
    /// the yields back and forth between the two without end, the UI end
    /// runnable and never run, since a switch away from a yielding thread
    /// spends no preemption. The yields only read the count, so the capped
    /// aside allows every ordering the uncapped one does, and more).
    #[cfg(all(test, loom))]
    ui_aside_capped: std::sync::atomic::AtomicBool,
    /// The most rows or keys one hold handled while a UI end was seen
    /// waiting (the unit tests' check of [`Part`]).
    #[cfg(all(test, not(loom)))]
    longest_waited: std::sync::atomic::AtomicUsize,
    /// Every row or key the holds handled while a UI end was seen waiting,
    /// summed (what one UI end waited for, read around its call).
    #[cfg(all(test, not(loom)))]
    rows_waited: std::sync::atomic::AtomicUsize,
    /// How many holds of a writer's page or the worker's batch ended (the
    /// unit tests time their moves by it).
    #[cfg(all(test, not(loom)))]
    parts_ended: std::sync::atomic::AtomicUsize,
    /// Writers and the worker past [`Shared::lock_bulk`]'s standing aside, not
    /// yet holding the lock (the unit tests park one on it).
    #[cfg(all(test, not(loom)))]
    past_aside: std::sync::atomic::AtomicUsize,
    /// The time from a shown write's first mark since a drain to its
    /// wake, kept once a measurement sets it (`tests::MarkLags`).
    #[cfg(all(test, not(loom)))]
    mark_lags: std::sync::OnceLock<tests::MarkLags>,
    max: u32,
    pool: u32,
    /// The window's change set and the table's id there. The id's lifetime
    /// is the [`RowFeed`]'s [`Mark`].
    changes: Changes,
    id: CellId,
}

/// A lock of the table's, held. The unit tests' build wraps the guard to
/// count the page faults taken while it is held (`tests::probe`).
#[cfg(not(all(test, not(loom))))]
type Probed<'a, T> = LockGuard<'a, T>;
#[cfg(all(test, not(loom)))]
type Probed<'a, T> = tests::probe::Held<LockGuard<'a, T>>;

/// The table's lock, held.
type Locked<'a, R> = Probed<'a, Table<R>>;

#[cfg(all(debug_assertions, not(loom)))]
std::thread_local! {
    /// [`RowTableTx::update_ui`]'s check runs on this thread, under a
    /// table's lock: a debug build's blocking lock panics rather than take
    /// a lock again (a deadlock, or on Apple targets an abort).
    static IN_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`IN_CHECK`] set for a check's run, cleared as it ends or unwinds.
#[cfg(all(debug_assertions, not(loom)))]
struct InCheck;

#[cfg(all(debug_assertions, not(loom)))]
impl InCheck {
    fn enter() -> Self {
        IN_CHECK.set(true);
        Self
    }
}

#[cfg(all(debug_assertions, not(loom)))]
impl Drop for InCheck {
    fn drop(&mut self) {
        IN_CHECK.set(false);
    }
}

#[cfg(not(all(test, not(loom))))]
#[inline]
const fn held<T>(guard: LockGuard<'_, T>) -> Probed<'_, T> {
    guard
}

#[cfg(all(test, not(loom)))]
fn held<T>(guard: LockGuard<'_, T>) -> Probed<'_, T> {
    tests::probe::Held::new(guard)
}

/// One hold's walk over a writer's page or the worker's batch: it lets the
/// lock go early while a UI end waits for it, looking every [`LOOK`] rows
/// or keys (a hint, read relaxed), so a UI end waits for at most about
/// [`LOOK`] of them, not a page. At least one row or key passes per hold
/// (at least [`LOOK`] when only a waiting UI end ends it), so the call goes
/// on; the caller takes the lock again through
/// [`Shared::lock_bulk`], which stands aside. Nothing promised a page was one
/// write to readers: the drain, the worker and `get` could already see
/// another writer between two pages.
#[derive(Default)]
struct Part {
    done: usize,
    /// Rows or keys handled while a UI end was seen waiting (unit tests).
    #[cfg(all(test, not(loom)))]
    waited: usize,
}

impl Part {
    /// Whether to handle one more row or key under this hold.
    fn more<R>(&mut self, shared: &Shared<R>) -> bool {
        if self.done > 0
            && self.done.is_multiple_of(LOOK)
            && shared.ui_waiting.load(Ordering::Relaxed) != 0
        {
            return false;
        }
        #[cfg(all(test, not(loom)))]
        {
            self.waited += usize::from(shared.ui_waiting.load(Ordering::Relaxed) != 0);
        }
        self.done += 1;
        true
    }

    /// The rows or keys this hold handled.
    fn end<R>(self, shared: &Shared<R>) -> usize {
        #[cfg(all(test, not(loom)))]
        {
            shared
                .longest_waited
                .fetch_max(self.waited, Ordering::Relaxed);
            shared.rows_waited.fetch_add(self.waited, Ordering::Relaxed);
            shared.parts_ended.fetch_add(1, Ordering::Release);
        }
        #[cfg(not(all(test, not(loom))))]
        let _ = shared;
        self.done
    }
}

/// A call counted in a waiting count while it waits for the lock, and out
/// again as it drops, a panic included.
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

impl<R> Shared<R> {
    /// A bulk holder's lock (a writer's page, the worker's batch): first
    /// stand aside while a UI end waits for it, since the lock is not fair
    /// and a writer between two pages would take it straight back. Whoever
    /// holds the lock meanwhile holds it for at most [`LOOK`] more rows or
    /// keys ([`Part`]), and a UI end counts itself out once it has the lock,
    /// so the spin ends (it has no cap: nothing holds the lock while it
    /// spins, and nothing panics between a count's in and out). Then stand
    /// aside while a single-row write waits ([`Self::lock_single`]), until
    /// some single-row write gets the lock (`single_served` moves: one
    /// hand-off, then this hold takes its turn, so writers that keep the
    /// count up cost a bulk call one write a gap), for at most
    /// [`SINGLE_ASIDE`] yields, and for at most [`SINGLE_ASIDE_WALL`] from
    /// its first look: a page in hand ends first (no early exit for a
    /// single write), so the counted write waits for that page, plus one
    /// more if the aside ends before it gets the lock (it was not running)
    /// or another single write got it first.
    fn lock_bulk(&self) -> Locked<'_, R> {
        let (mut yields, mut served) = (0_u32, None);
        #[cfg(not(loom))]
        let mut began = None;
        #[cfg(all(test, not(loom)))]
        let bounded = !self.aside_unbounded.load(Ordering::Relaxed);
        #[cfg(not(all(test, not(loom))))]
        let bounded = true;
        #[cfg(all(test, loom))]
        let mut ui_yields = 0;
        loop {
            let ui = self.ui_waiting.load(Ordering::Acquire) != 0;
            #[cfg(all(test, loom))]
            let ui = ui && !self.ui_aside_spent(&mut ui_yields);
            if ui {
                #[cfg(all(test, loom))]
                self.ui_aside_yields.fetch_add(1, Ordering::Relaxed);
                yield_now();
                continue;
            }
            if self.single_waiting.load(Ordering::Acquire) == 0 {
                break;
            }
            // The first look's count is the one a hand-off moves.
            let now = self.single_served.load(Ordering::Acquire);
            #[cfg(all(test, not(loom)))]
            self.aside_looks.fetch_add(1, Ordering::AcqRel);
            if *served.get_or_insert(now) != now {
                #[cfg(test)]
                self.handed_off.fetch_add(1, Ordering::Relaxed);
                #[cfg(all(test, not(loom)))]
                self.handoff_yields[(u32::BITS - yields.leading_zeros()).min(15) as usize]
                    .fetch_add(1, Ordering::Relaxed);
                break;
            }
            if yields == SINGLE_ASIDE && bounded {
                #[cfg(test)]
                self.gave_up.fetch_add(1, Ordering::Relaxed);
                break;
            }
            #[cfg(not(loom))]
            {
                let at = std::time::Instant::now();
                if at - *began.get_or_insert(at) >= SINGLE_ASIDE_WALL && bounded {
                    #[cfg(test)]
                    self.timed_out.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
            yields += 1;
            #[cfg(all(test, loom))]
            self.aside_yields.fetch_add(1, Ordering::Relaxed);
            #[cfg(all(test, not(loom)))]
            if let slow @ 1.. = self.slow_yields.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_micros(slow));
                continue;
            }
            yield_now();
        }
        #[cfg(all(test, not(loom)))]
        self.past_aside.fetch_add(1, Ordering::AcqRel);
        let table = self.lock_now();
        #[cfg(all(test, not(loom)))]
        self.past_aside.fetch_sub(1, Ordering::AcqRel);
        table
    }

    /// A single-row call's lock ([`RowTableTx::insert`], `upsert`, `remove`
    /// and `get`, and a spare's): first stand aside while a UI end waits,
    /// as [`Self::lock_bulk`] does; then try the lock, and only if it is
    /// held count in while blocking on it, so the bulk holders stand aside
    /// between their holds: while it is runnable, it waits for the page or
    /// batch in hand (and one more from each that passed its check before
    /// the count rose, whose aside ended before it got the lock, or that
    /// let another single write in first), not for a whole bulk call. A
    /// `try_lock` that wins while another call is counted in is a hand-off
    /// too (`single_served`), so two writers back to back, the counted one
    /// losing to the other each time, cannot hold a bulk call's aside to
    /// its bound. Uncontended, it costs a `try_lock` and a load.
    fn lock_single(&self) -> Locked<'_, R> {
        #[cfg(all(test, loom))]
        let mut ui_yields = 0;
        while self.ui_waiting.load(Ordering::Acquire) != 0 {
            #[cfg(all(test, loom))]
            if self.ui_aside_spent(&mut ui_yields) {
                break;
            }
            #[cfg(all(test, loom))]
            self.ui_aside_yields.fetch_add(1, Ordering::Relaxed);
            yield_now();
        }
        #[cfg(all(test, loom))]
        if self.singles_counted.load(Ordering::Relaxed) {
            let _waiting = Waiting::count_in(&self.single_waiting);
            self.counted_in.fetch_add(1, Ordering::Relaxed);
            return self.lock_served();
        }
        if let Some(table) = self.table.try_lock() {
            if self.single_waiting.load(Ordering::Acquire) != 0 {
                self.single_served.fetch_add(1, Ordering::Release);
            }
            return held(table);
        }
        let _waiting = Waiting::count_in(&self.single_waiting);
        #[cfg(test)]
        self.counted_in.fetch_add(1, Ordering::Relaxed);
        self.lock_served()
    }

    /// Whether a loom model's capped aside for a UI end has spent its
    /// yields (`ui_aside_capped`), counting this look.
    #[cfg(all(test, loom))]
    fn ui_aside_spent(&self, yields: &mut u32) -> bool {
        if !self.ui_aside_capped.load(Ordering::Relaxed) {
            return false;
        }
        *yields += 1;
        if *yields == SINGLE_ASIDE + 1 {
            self.ui_asides_capped.fetch_add(1, Ordering::Relaxed);
        }
        *yields > SINGLE_ASIDE
    }

    /// A counted single-row call's blocking lock: once it has the lock it
    /// tells the bulk holders standing aside that their hand-off came,
    /// still counted in (its count goes as its caller's guard drops).
    fn lock_served(&self) -> Locked<'_, R> {
        let table = self.lock_now();
        self.single_served.fetch_add(1, Ordering::Release);
        table
    }

    /// A UI end's blocking lock: counted in while it waits, so it waits
    /// for at most [`LOOK`] rows or keys of the page or batch in hand (and
    /// as many of each writer's that passed its check before the count
    /// rose), not for a page nor a whole bulk call. Rows, not time: a
    /// holder preempted or parked inside its hold adds its scheduling
    /// delay, shortened by the priority the blocked wait lends it (Apple
    /// targets).
    fn lock_ui(&self) -> Locked<'_, R> {
        let _waiting = Waiting::count_in(&self.ui_waiting);
        self.lock_now()
    }

    fn lock_now(&self) -> Locked<'_, R> {
        #[cfg(all(debug_assertions, not(loom)))]
        assert!(
            !IN_CHECK.get(),
            "a row table was called from update_ui's check, which runs under a table's lock"
        );
        held(self.table.lock())
    }

    /// A write's copy of `row` to the slot showing its key, which is set
    /// dirty: whether this is the first dirty slot since the drain. The
    /// caller holds the table's lock (`backs` is in the table).
    fn show(&self, backs: &mut Backs, slot: u32, row: R) -> bool
    where
        R: Copy + PartialEq,
    {
        self.shown.publish(backs, slot, Some(row));
        let first = self.shown.dirty_slot(slot);
        #[cfg(all(test, not(loom)))]
        if first && let Some(lags) = self.mark_lags.get() {
            lags.published();
        }
        first
    }

    /// Past the lock: the first dirty slot since a drain marks the table's
    /// bit and tells the feed waker; the first dirty key since the worker's
    /// take unparks a waiting worker (`wake`, its thread taken under the
    /// lock by [`Table::waker`]). The first dirty slot ends its page
    /// ([`RowTableTx::upsert_all`]), so the mark follows that row's lock,
    /// not a page's later rows; later shown writes send none until the
    /// next drain (they find the flag set), so a writer paused between
    /// that lock and this call delays the window's wake for every shown row
    /// written meanwhile; their rows are in their cells already.
    fn after_write(&self, ui_first: bool, wake: Option<Thread>) {
        if ui_first {
            #[cfg(all(test, not(loom)))]
            if let Some(lags) = self.mark_lags.get() {
                lags.woke();
            }
            // Past the lock, the UI end may have closed the table and
            // freed the id: a spurious change at most.
            self.changes.mark(self.id);
            self.changes.feed(Feed::Waiting);
        }
        if let Some(worker) = wake {
            worker.unpark();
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
    /// with its bit in `changes`. Besides the rows' chunks ([`Capacity`]),
    /// the slots hold three rows each (`3 * pool * size_of::<Option<R>>()`,
    /// about 0.4 MB at 1,024 slots of 128-byte rows and 26.7 MB at the
    /// most, 65,536), the drain a row each in its copy buffers, and a few
    /// bytes a slot of keys, indexes and bits; all written here.
    ///
    /// # Panics
    ///
    /// If `capacity.max` is 0 or [`u32::MAX`], `capacity.hint` is past it,
    /// or `pool` is 0 or past 65,536.
    #[must_use]
    #[allow(
        clippy::too_many_lines,
        reason = "a field a line, and the unit tests' counters are a third of them"
    )]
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
        touch(&mut chunks, usize::MAX);
        // The hint's chunks, allocated and left cold: their pages are
        // written by the writers that first use them.
        let cold = (0..capacity.hint.div_ceil(CHUNK))
            .map(|_| Cold(Vec::with_capacity(CHUNK as usize)))
            .collect();
        let (shown, backs, fronts) = Shown::new(pool);
        let mut table = Table {
            chunks,
            cold,
            next: 0,
            free: NO_ROW,
            free_len: 0,
            reserved: 0,
            spare: None,
            worker: Bits::new(capacity.max),
            #[cfg(test)]
            grown_under_lock: 0,
            #[cfg(test)]
            cold_under_lock: 0,
            #[cfg(test)]
            handed_closed: 0,
            #[cfg(test)]
            most_fresh: 0,
            worker_waiting: false,
            worker_thread: None,
            nudged: false,
            slots: vec![NO_ROW; pool as usize].into_boxed_slice(),
            backs,
            closed: false,
        };
        // The first spare, a hinted chunk's if any: its pages written
        // here, so the first growth faults none under the lock.
        if table.wants_spare(capacity.max) {
            table.spare = Some(made(table.cold.pop()));
        }
        let mark = changes.register();
        let shared = Arc::new(Shared {
            table: Lock::new(table),
            shown,
            ui_waiting: AtomicU64::new(0),
            single_waiting: AtomicU64::new(0),
            single_served: AtomicU64::new(0),
            #[cfg(test)]
            gave_up: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            timed_out: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            slow_yields: AtomicU64::new(0),
            #[cfg(test)]
            handed_off: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            handoff_yields: Default::default(),
            #[cfg(test)]
            counted_in: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, loom))]
            aside_yields: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, loom))]
            ui_aside_yields: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, loom))]
            ui_asides_capped: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            aside_looks: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            aside_unbounded: AtomicBool::new(false),
            #[cfg(all(test, loom))]
            stale_bits: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, loom))]
            singles_counted: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(test, loom))]
            ui_aside_capped: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(test, not(loom)))]
            longest_waited: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            rows_waited: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            parts_ended: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            past_aside: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(all(test, not(loom)))]
            mark_lags: std::sync::OnceLock::new(),
            max: capacity.max,
            pool,
            changes: changes.clone(),
            id: mark.id(),
        });
        // std's mutex is allocated on its first lock (on macOS): take it
        // once here, so not the UI thread's first assign.
        #[cfg(not(loom))]
        drop(shared.lock_now());
        Self {
            tx: RowTableTx {
                shared: Arc::clone(&shared),
            },
            feed: RowFeed {
                shared: Arc::clone(&shared),
                fronts,
                taken: {
                    let mut taken = vec![0; (pool as usize).div_ceil(64)].into_boxed_slice();
                    touch_zeroed(&mut taken);
                    taken
                },
                staged: touched_vec(pool as usize),
                carry: touched_vec(pool as usize),
                mark,
            },
            slots: RowSlots {
                shared: Arc::clone(&shared),
                keys: vec![NO_ROW; pool as usize].into_boxed_slice(),
                staged: touched_vec(pool as usize),
                staged_at: vec![NO_ROW; pool as usize].into_boxed_slice(),
            },
            worker: RowWorker {
                taken: Bits::new(capacity.max),
                batch: touched_vec(BATCH),
                shared,
            },
        }
    }
}

/// A writer's end of a row table.
///
/// Keys are bare `u32`s with no generation. A removed key is freed only by
/// the worker, after it took the removal ([`RowWorker::free`]), and then
/// the next insert may hand it out again. A writer still holding it from
/// before (a stale key) then writes, removes or reads the new row, with no
/// error. So a writer forgets a key it removed, or one another writer may
/// remove, before the worker can free it: for example, the writer that
/// removes a key tells the others, and they stop using it.
///
/// `R`'s `==` runs under the table's lock and must not panic. In a build
/// that unwinds (KUI's own release profile aborts), a panic leaves the
/// table usable and loses no wake, but the panicking pair is not written:
/// a single [`Self::upsert`] compares before it changes anything, and
/// [`Self::upsert_all`]'s page tells the worker of the rows it changed
/// before the panic as it unwinds (a page ends at its first shown row, so
/// no shown row waits for a mark); the page's later pairs are not written
/// either. [`Self::update_ui`]'s check runs under the lock too, before
/// anything changes: a panic there writes nothing.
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
        let mut table = self.shared.lock_single();
        if table.closed {
            return Err(RowError::Closed);
        }
        if table.room(self.shared.max) == 0 {
            return Err(RowError::Full);
        }
        let key = table
            .hand_out(row, self.shared.max, &mut none)
            .ok_or(RowError::Full)?;
        let wake = table.worker_dirty(key);
        let spare = table.wants_spare(self.shared.max);
        let cold = table.take_cold(u64::from(spare));
        let wake = table.waker(wake);
        drop(table);
        self.shared.after_write(false, wake);
        if spare {
            self.make_spare(cold);
        }
        Ok(key)
    }

    /// Add each of `rows` under a new key, pushed to `keys` in order, at
    /// most a page of 1,024 rows per lock (one lock a page, not a row, nor
    /// one for the whole call), fewer while a UI end waits for the lock,
    /// and standing aside between pages while one does. The room for every
    /// row is reserved under the first lock, so a concurrent writer cannot
    /// take it. Storage is made a page at a time: before each page's lock,
    /// the chunk the page grows into (at most one) is allocated and its
    /// pages written, and so are the pages of `keys` the page's keys go to;
    /// a page whose chunk another writer's growth used meanwhile is topped
    /// up outside the lock first. A page with another after it also makes
    /// the next page's first chunk, which waits in the table as its spare:
    /// an insert between the two pages takes it, and grows nothing under
    /// the lock. So the first page lands after two chunks at most, not the
    /// whole call's, and a close midway wastes at most two. Other writers'
    /// keys may land between two pages.
    ///
    /// # Errors
    ///
    /// [`RowError::Full`] if the table has no room for all of `rows`: then
    /// nothing is added. [`RowError::Closed`] if the table is closed, or
    /// closes partway: the rows handled before stay added, their keys in
    /// `keys` (the close counts in, so a page in hand stops at a multiple
    /// of 64 rows).
    pub fn extend(&self, rows: &[R], keys: &mut Vec<u32>) -> Result<(), RowError> {
        let Ok(count) = u32::try_from(rows.len()) else {
            return Err(RowError::Full);
        };
        // Reserve the room, and read the chunks the first page needs past
        // the table's and its spare (a cold one taken first); each page
        // checks again.
        let (mut want, mut cold) = {
            let mut table = self.shared.lock_bulk();
            if table.closed {
                return Err(RowError::Closed);
            }
            if table.room(self.shared.max) < count {
                return Err(RowError::Full);
            }
            table.reserved += count;
            // This call's own rows: another extend makes its own chunks.
            let want = table.chunks_short(ahead(rows.len()), 0);
            (want, table.take_cold(want))
        };
        if rows.is_empty() {
            return Ok(());
        }
        let mut fresh: Vec<Touched<R>> = Vec::new();
        // Address space only: each page writes its part's pages below.
        keys.reserve(rows.len());
        let mut left = count;
        let mut spare = false;
        let mut rest = rows;
        while !rest.is_empty() {
            let page = &rest[..rest.len().min(PAGE)];
            // This page's chunk and keys' pages, outside the lock.
            make_chunks(&mut fresh, want, cold.take());
            touch(keys, page.len());
            let mut table = self.shared.lock_bulk();
            // Another writer may have grown the table since the chunks were
            // made: top this page's up outside the lock and look again (a
            // page spans at most two chunks), so no page allocates under it.
            loop {
                if table.closed {
                    table.reserved -= left;
                    table.give_back(&mut fresh);
                    // The lock goes before `fresh`'s leftovers drop.
                    drop(table);
                    return Err(RowError::Closed);
                }
                let short = table.chunks_short(page.len() as u32, fresh.len());
                if short == 0 {
                    break;
                }
                let cold = table.take_cold(short);
                drop(table);
                make_chunks(&mut fresh, short, cold);
                table = self.shared.lock_bulk();
            }
            #[cfg(test)]
            {
                table.handed_closed += u32::from(table.closed) * page.len() as u32;
                table.most_fresh = table.most_fresh.max(fresh.len());
            }
            let mut wake = false;
            let mut part = Part::default();
            for &row in page {
                if !part.more(&self.shared) {
                    break;
                }
                let key = table
                    .hand_out(row, self.shared.max, &mut fresh)
                    .expect("the room was reserved");
                table.reserved -= 1;
                wake |= table.worker_dirty(key);
                keys.push(key);
            }
            // The rows handed out: `left`, `reserved` and `keys` agree.
            let done = part.end(&self.shared);
            left -= done as u32;
            rest = &rest[done..];
            if table.spare.is_none() {
                table.spare = fresh.pop();
            }
            spare = table.wants_spare(self.shared.max);
            if rest.is_empty() {
                // Made and not used (another writer's growth used the
                // table's own meanwhile): back to the hint.
                table.give_back(&mut fresh);
                cold = table.take_cold(u64::from(spare));
            } else {
                want = table.chunks_short(ahead(rest.len()), fresh.len());
                cold = table.take_cold(want);
            }
            let wake = table.waker(wake);
            drop(table);
            self.shared.after_write(false, wake);
            #[cfg(all(test, not(loom)))]
            if !rest.is_empty() {
                tests::pause::between_pages();
            }
        }
        drop(fresh);
        if spare {
            self.make_spare(cold);
        }
        Ok(())
    }

    /// Set `key`'s row (latest wins; an equal row changes nothing). `R`'s
    /// `==` runs under the table's lock: keep it cheap, and it must not
    /// panic (one that does leaves the table usable and loses no wake, but
    /// its write is not made). A stale key writes the row that reuses it
    /// (see [`Self`]).
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`], or [`RowError::Unknown`] if `key` is not live.
    pub fn upsert(&self, key: u32, row: R) -> Result<(), RowError> {
        let mut table = self.shared.lock_single();
        if table.closed {
            return Err(RowError::Closed);
        }
        if !table.live(key) {
            return Err(RowError::Unknown);
        }
        let (ui_first, wake) = Self::write(&self.shared, &mut table, key, row);
        let wake = table.waker(wake);
        drop(table);
        self.shared.after_write(ui_first, wake);
        Ok(())
    }

    /// Set each pair's row, at most a page of 1,024 pairs per lock (fewer
    /// while a UI end waits for it), as [`Self::upsert`] does: every live
    /// key is written, and a key that is not live is skipped. The first
    /// write to a shown key since the window's drain ends its page there,
    /// so the window's wake leaves with it, not after the page's last row.
    ///
    /// # Errors
    ///
    /// [`RowError::Skipped`] once every page is written, with how many keys
    /// were not live. [`RowError::Closed`] if the table is closed, or
    /// closes partway: the pairs handled before stay written.
    pub fn upsert_all(&self, pairs: &[(u32, R)]) -> Result<(), RowError> {
        let mut skips = 0_u32;
        let mut rest = pairs;
        while !rest.is_empty() {
            let mut hold = PageHold {
                shared: &self.shared,
                table: Some(self.shared.lock_bulk()),
                ui_first: false,
                wake: false,
            };
            let table = hold.table.as_mut().expect("held until the hold drops");
            if table.closed {
                return Err(RowError::Closed);
            }
            let mut part = Part::default();
            for &(key, row) in &rest[..rest.len().min(PAGE)] {
                if !part.more(&self.shared) {
                    break;
                }
                if !table.live(key) {
                    skips = skips.saturating_add(1);
                    continue;
                }
                let (ui, worker) = Self::write(&self.shared, table, key, row);
                hold.wake |= worker;
                if ui {
                    // The window's first mark since its drain: end the page
                    // here, so the wake leaves with this row, not after the
                    // page's last (once a drain: later shown writes find
                    // the table marked).
                    hold.ui_first = true;
                    break;
                }
            }
            rest = &rest[part.end(&self.shared)..];
            // Its drop takes the worker's thread, lets the lock go and tells.
            drop(hold);
        }
        skipped(skips)
    }

    /// Remove `key`: the worker's next take reports it once, as `None`, and
    /// a slot showing it keeps its last row until the worker frees the key
    /// ([`RowWorker::free`]) and the slot moves off it. A stale key removes
    /// the row that reuses it (see [`Self`]).
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`], or [`RowError::Unknown`] if `key` is not live.
    pub fn remove(&self, key: u32) -> Result<(), RowError> {
        let mut table = self.shared.lock_single();
        if table.closed {
            return Err(RowError::Closed);
        }
        let wake = table.remove(key).ok_or(RowError::Unknown)?;
        let wake = table.waker(wake);
        drop(table);
        self.shared.after_write(false, wake);
        Ok(())
    }

    /// Remove each of `keys`, at most a page of 1,024 keys per lock (fewer
    /// while a UI end waits for it), as [`Self::remove`] does: every live
    /// key is removed, and a key that is not live is skipped.
    ///
    /// # Errors
    ///
    /// [`RowError::Skipped`] once every page is removed, with how many keys
    /// were not live. [`RowError::Closed`] if the table is closed, or
    /// closes partway: the keys handled before stay removed.
    pub fn remove_all(&self, keys: &[u32]) -> Result<(), RowError> {
        let mut skips = 0_u32;
        let mut rest = keys;
        while !rest.is_empty() {
            let mut table = self.shared.lock_bulk();
            if table.closed {
                return Err(RowError::Closed);
            }
            let mut wake = false;
            let mut part = Part::default();
            for &key in &rest[..rest.len().min(PAGE)] {
                if !part.more(&self.shared) {
                    break;
                }
                match table.remove(key) {
                    Some(worker) => wake |= worker,
                    None => skips = skips.saturating_add(1),
                }
            }
            rest = &rest[part.end(&self.shared)..];
            let wake = table.waker(wake);
            drop(table);
            self.shared.after_write(false, wake);
        }
        skipped(skips)
    }

    /// `key`'s row, if it is live (a copy, under the lock). The read for
    /// writer threads: a single-row call, so while it is runnable it waits
    /// for the page or batch in hand (plus one more from each bulk holder
    /// that let another counted call in first, or whose yields ran out),
    /// not a whole bulk call; a UI end
    /// waits for 64 rows of one (on the UI thread, read through
    /// [`RowSlots::get`]). A stale key reads the row
    /// that reuses it (see [`Self`]).
    #[must_use]
    pub fn get(&self, key: u32) -> Option<R> {
        let table = self.shared.lock_single();
        table
            .entry(key)
            .filter(|e| e.state == State::Live)
            .map(|e| e.row)
    }

    /// Chunks the table allocated under its lock.
    #[cfg(test)]
    pub(crate) fn grown_under_lock(&self) -> u32 {
        self.shared.lock_now().grown_under_lock
    }

    /// The most chunks an extend held made at a page's lock.
    #[cfg(all(test, not(loom)))]
    fn most_fresh(&self) -> usize {
        self.shared.lock_now().most_fresh
    }

    /// Count a single-row call in (`true`) or out by hand, as one that
    /// waits for the lock and never gets it would (the loom models).
    #[cfg(all(test, loom))]
    pub(crate) fn count_single(&self, into: bool) {
        if into {
            self.shared.single_waiting.fetch_add(1, Ordering::Release);
        } else {
            self.shared.single_waiting.fetch_sub(1, Ordering::Release);
        }
    }

    /// Send every single-row call down the counted path from now on, as if
    /// its `try_lock` found the lock held (the loom models).
    #[cfg(all(test, loom))]
    pub(crate) fn count_every_single(&self) {
        self.shared.singles_counted.store(true, Ordering::Relaxed);
    }

    /// Cap the writers' asides for a waiting UI end at [`SINGLE_ASIDE`]
    /// yields from now on (the loom model of all three ends).
    #[cfg(all(test, loom))]
    pub(crate) fn cap_ui_aside(&self) {
        self.shared.ui_aside_capped.store(true, Ordering::Relaxed);
    }

    /// What the lock paths' asides did so far (the loom models).
    #[cfg(all(test, loom))]
    pub(crate) fn asides(&self) -> AsideCounts {
        let shared = &self.shared;
        AsideCounts {
            counted_in: shared.counted_in.load(Ordering::Relaxed),
            gave_up: shared.gave_up.load(Ordering::Relaxed),
            single_yields: shared.aside_yields.load(Ordering::Relaxed),
            handed_off: shared.handed_off.load(Ordering::Relaxed),
            ui_yields: shared.ui_aside_yields.load(Ordering::Relaxed),
            ui_capped: shared.ui_asides_capped.load(Ordering::Relaxed),
        }
    }

    /// Rows an extend handed out after the close.
    #[cfg(all(test, loom))]
    pub(crate) fn handed_closed(&self) -> u32 {
        self.shared.lock_now().handed_closed
    }

    /// Keys reserved by extends in progress.
    #[cfg(all(test, loom))]
    pub(crate) fn reserved(&self) -> u32 {
        self.shared.lock_now().reserved
    }

    /// Wake the worker's [`RowWorker::wait`] with no rows changed: its
    /// query or sort changed, or it should stop. Counted in like a UI end's
    /// call, so it waits for at most 64 rows or keys of the page or batch
    /// in hand, not for a whole bulk call (rows, not time: a holder
    /// preempted inside its hold adds its delay). For the UI thread's
    /// handlers:
    /// writers and the worker stand aside while it is counted in, so a
    /// caller on another thread nudging in a loop would hold them back.
    pub fn nudge(&self) {
        let mut table = self.shared.lock_ui();
        table.nudged = true;
        let wake = std::mem::take(&mut table.worker_waiting);
        let wake = table.waker(wake);
        drop(table);
        self.shared.after_write(false, wake);
    }

    /// Read `key`'s row, let `f` answer the row to write, and write it, in
    /// one hold of the table's lock: a checked read-modify-write for the UI
    /// thread's handlers, such as an edit's commit. `f` sees the row the
    /// table holds, so a writer's change to another field since the
    /// window's last drain is kept when `f` changes only its own field. `f`
    /// answers `None` when the row is not the one it meant (a key reused
    /// after a removal, see [`Self`], or a field changed elsewhere):
    /// nothing is written. Returns the row before and the row the table
    /// then holds, for an undo: the two are the same when `f` answered an
    /// equal row, which writes and marks nothing (no undo to record).
    /// Otherwise the write is [`Self::upsert`]'s: a shown key's slot is
    /// dirty for the window's next drain, and the worker is told.
    ///
    /// Counted in as a UI end, as [`Self::nudge`] is: each call waits for at
    /// most 64 rows or keys of the page or batch in hand, and at most 64
    /// more from each writer (and the worker) that passed its check before
    /// the count rose, not for a page nor a whole bulk call (rows, not
    /// time: a holder preempted inside its hold adds its delay). The bound
    /// is one call's: a loop of calls beside a paging writer pays it each
    /// time. Writers and the worker stand aside while it waits, so a caller
    /// on another thread in a loop would hold them back.
    ///
    /// `f` and `R`'s `==` run under the lock, so every writer waits for
    /// them: `f` must not allocate, block, take another lock or call any
    /// row table (this one's lock is held: a debug build panics, a release
    /// build deadlocks, or on Apple targets aborts), and must not panic (a
    /// panic in `f` writes nothing and leaves the table usable).
    ///
    /// # Errors
    ///
    /// [`RowError::Closed`]; [`RowError::Unknown`] if `key` is not live
    /// (`f` is not called); [`RowError::Refused`] if `f` answered `None`.
    pub fn update_ui(&self, key: u32, f: impl FnOnce(&R) -> Option<R>) -> Result<(R, R), RowError> {
        let mut table = self.shared.lock_ui();
        if table.closed {
            return Err(RowError::Closed);
        }
        let before = table
            .entry(key)
            .filter(|e| e.state == State::Live)
            .map(|e| e.row)
            .ok_or(RowError::Unknown)?;
        let answer = {
            #[cfg(all(debug_assertions, not(loom)))]
            let _check = InCheck::enter();
            f(&before)
        };
        let after = answer.ok_or(RowError::Refused)?;
        let (ui_first, wake) = Self::write(&self.shared, &mut table, key, after);
        // An equal answer left the stored row as it was.
        let after = table.entry(key).map_or(after, |e| e.row);
        let wake = table.waker(wake);
        drop(table);
        self.shared.after_write(ui_first, wake);
        Ok((before, after))
    }

    /// The UI ends and the single-row writes counted in as waiting for the
    /// lock (the loom models check both end at zero).
    #[cfg(all(test, loom))]
    pub(crate) fn waiting(&self) -> (u64, u64) {
        (
            self.shared.ui_waiting.load(Ordering::Acquire),
            self.shared.single_waiting.load(Ordering::Acquire),
        )
    }

    /// Store `row` at live `key`, and copy it to the slot showing the key;
    /// what to tell past the lock.
    fn write(shared: &Shared<R>, table: &mut Table<R>, key: u32, row: R) -> (bool, bool) {
        let Some(entry) = table.entry_mut(key) else {
            return (false, false);
        };
        if entry.row == row {
            return (false, false);
        }
        entry.row = row;
        let slot = entry.slot;
        let wake = table.worker_dirty(key);
        let ui_first = slot != NO_ROW && shared.show(&mut table.backs, slot, row);
        (ui_first, wake)
    }

    /// Make the next growth's chunk outside the lock, its pages written:
    /// `cold` (taken under the caller's lock), else a new one. One another
    /// writer's spare beat goes back to the hint, or is dropped past the
    /// lock.
    #[cold]
    fn make_spare(&self, cold: Option<Cold<R>>) {
        let mut chunk = vec![made(cold)];
        let mut table = self.shared.lock_single();
        if table.spare.is_none() {
            table.spare = chunk.pop();
        } else {
            table.give_back(&mut chunk);
        }
        drop(table);
        drop(chunk);
    }
}

/// A page's hold in [`RowTableTx::upsert_all`], which tells its wakes past
/// the lock however the page ends. A row's `==` runs under the lock, after
/// earlier rows of the page may have taken the worker's waiting flag: if it
/// panics, the drop still unparks the worker as the page unwinds, so the
/// worker never sleeps on a key it was not told of (with the flag taken,
/// neither a nudge nor the close would wake it). A first shown row ends
/// its page before any later `==`, so no mark is owed on unwind. The other
/// writes compare before they take the flag, or run no `R` code under the
/// lock.
struct PageHold<'a, R> {
    shared: &'a Shared<R>,
    /// The lock, until the drop lets it go.
    table: Option<Locked<'a, R>>,
    ui_first: bool,
    wake: bool,
}

impl<R> Drop for PageHold<'_, R> {
    fn drop(&mut self) {
        if let Some(table) = self.table.take() {
            let wake = table.waker(self.wake);
            drop(table);
            self.shared.after_write(self.ui_first, wake);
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
///
/// The drain and [`RowSlots::assign`] run on one thread, never at once,
/// and a drain's `apply` never assigns: a row the drain took before an
/// assign moved its slot would otherwise land after it.
pub struct RowFeed<R> {
    shared: Arc<Shared<R>>,
    /// Each shown slot's front cell: the drain's side of [`Shown`].
    fronts: Fronts,
    /// The dirty words one drain took (a word per 64 slots).
    taken: Box<[u64]>,
    /// The rows read this drain (capacity: every slot).
    staged: Vec<(u32, R)>,
    /// Slots owed and not applied, first in line for the next drain, each
    /// at most once (capacity: every slot): those a budget left, read then
    /// (so the newest wins).
    carry: Vec<u32>,
    /// The table's bit, freed with this end.
    mark: Mark,
}

impl<R: Copy + PartialEq + Send> RowFeed<R> {
    /// The table's bit in its window's [`Changes`].
    #[must_use]
    pub fn id(&self) -> CellId {
        self.mark.id()
    }

    /// Taken dirty bits whose slot had no fresh row (the loom models).
    #[cfg(all(test, loom))]
    pub(crate) fn stale_bits(&self) -> usize {
        self.shared.stale_bits.load(Ordering::Relaxed)
    }

    /// Whether its bit is in `changes`.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn is_in(&self, changes: &Changes) -> bool {
        self.mark.is_in(changes)
    }

    /// Apply each dirty slot's newest row, within `budget`, lowest slot
    /// first after the slots a budget left before; `apply` gets the slot
    /// and its row. A dirty slot that shows no key now is skipped.
    ///
    /// The drain takes no lock and never waits: each shown slot hands its
    /// newest row over through three cells with no lock (see the module
    /// doc), so a write to a shown key that returned before the drain
    /// began is applied by it, whatever the writers do meanwhile (a writer
    /// paused inside its copy delays only its own write), unless the budget
    /// leaves the slot owed:
    /// - A budget of events stages no more rows than it allows (none, if it
    ///   is spent): the rest are carried, first in line, and the table
    ///   marks itself changed.
    /// - A timed budget that runs out while the drain applies carries the
    ///   rest, ahead of any slot still carried; the table marks itself
    ///   changed.
    ///
    /// A carried slot is read again when its turn comes, so the newest
    /// wins. A drain that carries calls the feed waker too, so a covered
    /// window ingests the rest.
    ///
    /// If `apply` panics, the slots it did not reach stay as they were
    /// until their keys are written again; carried slots stay owed, and
    /// the table stays marked.
    ///
    /// [`Drained::left`] counts the carried slots: the slots owed.
    pub fn drain(&mut self, budget: Budget, mut apply: impl FnMut(u32, &R)) -> Drained {
        let shown = &self.shared.shown;
        // The flag first, then the bits: a write between the two sends a
        // mark this drain may answer already (a needless frame at most);
        // in the other order, a write to a slot this drain does not take
        // could set its bit after the swap and find the flag still set,
        // sending no mark, before the clear: no mark to come. Both are
        // read-modify-writes (see `Shown`): a plain store would do in the
        // memory model, but loom 0.7 can let a swap
        // read past it, as `Changes` notes for its own flag.
        shown.marked.swap(false, Ordering::AcqRel);
        for (taken, word) in self.taken.iter_mut().zip(&shown.dirty) {
            *taken = word.swap(0, Ordering::AcqRel);
        }
        // A carried slot is owed already: read once.
        for &slot in &self.carry {
            self.taken[slot as usize / 64] &= !(1 << (slot % 64));
        }
        self.staged.clear();
        let cap = budget.event_cap();
        // The carried slots first: read now, so the newest wins.
        let carried = self.carry.len().min(cap);
        for &slot in &self.carry[..carried] {
            shown.consume(&mut self.fronts, slot);
            if let Some(row) = shown.front(&self.fronts, slot) {
                self.staged.push((slot, row));
            }
        }
        self.carry.drain(..carried);
        // Then the taken slots, lowest first, while the carry is empty and
        // the budget allows; every other one is carried, unread, after the
        // slots still carried. A taken slot with no fresh row was read by
        // an earlier drain already (and applied or carried then).
        for (word, &bits) in self.taken.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let slot = (word * 64) as u32 + bits.trailing_zeros();
                bits &= bits - 1;
                if !self.carry.is_empty() || self.staged.len() >= cap {
                    self.carry.push(slot);
                    continue;
                }
                let fresh = shown.consume(&mut self.fronts, slot);
                #[cfg(all(test, loom))]
                if !fresh {
                    self.shared.stale_bits.fetch_add(1, Ordering::Relaxed);
                }
                if fresh && let Some(row) = shown.front(&self.fronts, slot) {
                    self.staged.push((slot, row));
                }
            }
        }
        // Sent before `apply` runs: a panicking `apply` leaves no carry with
        // no mark sent.
        let mut owed = !self.carry.is_empty();
        if owed {
            self.owe();
        }
        let mut applied = 0;
        while let Some((slot, row)) = self.staged.get(applied) {
            if budget.spent(applied) {
                break;
            }
            apply(*slot, row);
            applied += 1;
        }
        if applied < self.staged.len() {
            // The timed budget ran out: carry the rest, before any slot
            // still carried.
            let cut = self.staged.len() - applied;
            self.carry
                .extend(self.staged[applied..].iter().map(|&(slot, _)| slot));
            self.carry.rotate_right(cut);
            if !std::mem::replace(&mut owed, true) {
                self.owe();
            }
        }
        Drained {
            applied,
            left: self.carry.len(),
        }
    }

    /// The carry is not empty: mark the table changed, set the flag (so
    /// writes send no mark of their own until the next drain), and call the
    /// feed waker (a covered window ingests on feed wakes alone).
    fn owe(&self) {
        self.shared.shown.marked.swap(true, Ordering::AcqRel);
        self.mark.set();
        self.shared.changes.feed(Feed::Waiting);
    }
}

impl<R> Drop for RowFeed<R> {
    /// Close the table and wake a waiting worker; then (with the fields)
    /// free its id.
    fn drop(&mut self) {
        let mut table = self.shared.lock_ui();
        table.closed = true;
        let waiting = std::mem::take(&mut table.worker_waiting);
        let wake = table.waker(waiting);
        drop(table);
        self.shared.after_write(false, wake);
    }
}

/// The UI thread's slots of a row table: which key each slot shows. Kept on
/// the drain's thread ([`RowFeed`]).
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

    /// `key`'s row, if it is live (a copy, under the lock): the UI
    /// thread's read of a row it may not show. Counted in like
    /// [`Self::assign`], so it waits for at most 64 rows or keys of the
    /// page or batch in hand, not for a whole bulk call (rows, not time:
    /// a holder preempted inside its hold adds its delay;
    /// [`RowTableTx::get`] is the read for other threads).
    #[must_use]
    pub fn get(&self, key: u32) -> Option<R> {
        let table = self.shared.lock_ui();
        table
            .entry(key)
            .filter(|e| e.state == State::Live)
            .map(|e| e.row)
    }

    /// The key `slot` shows, if any.
    #[must_use]
    pub fn key(&self, slot: u32) -> Option<u32> {
        self.keys
            .get(slot as usize)
            .copied()
            .filter(|&k| k != NO_ROW)
    }

    /// Show each pair's key in its slot ([`NO_ROW`]: show none), under the
    /// table's lock, then give `apply` each newly shown slot and its row,
    /// outside it. Call it on the drain's thread, never from inside a
    /// drain's `apply` ([`RowFeed`]). A key moved from another
    /// slot leaves that slot empty; a slot that already shows its key is
    /// left as it is. From the lock on, a write to a shown key marks its
    /// slot. A removed key may still be shown (the order on glass may hold
    /// it until the worker's next one).
    /// If `apply` panics, the table already names the new keys, so an
    /// `assign` of the same pairs applies nothing: assign those slots
    /// [`NO_ROW`], then their keys again (or their rows come with their
    /// keys' next writes).
    ///
    /// # Errors
    ///
    /// [`RowError::Unknown`] if a key was never handed out, is free, or is
    /// freeing (the worker freed it while a slot showed it): then nothing
    /// changes.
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
            let mut table = self.shared.lock_ui();
            let known = |key: u32| {
                key == NO_ROW
                    || table
                        .entry(key)
                        .is_some_and(|e| !matches!(e.state, State::Free | State::Freeing))
            };
            if !pairs.iter().all(|&(_, key)| known(key)) {
                return Err(RowError::Unknown);
            }
            // Each slot's new row is published under the table's lock, as a
            // write's is: the drain reads the newest publication first, so
            // it never shows the slot's old key again.
            let shown = &self.shared.shown;
            for &(slot, key) in pairs {
                let old = table.slots[slot as usize];
                if old == key {
                    continue;
                }
                if let Some(entry) = table.entry_mut(old).filter(|e| e.slot == slot) {
                    entry.slot = NO_ROW;
                    // The worker freed it while this slot showed it: now
                    // no slot does. (A pair cannot name it: refused above.)
                    if entry.state == State::Freeing {
                        table.free_key(old);
                    }
                }
                table.slots[slot as usize] = key;
                self.keys[slot as usize] = key;
                let Some(entry) = table.entry_mut(key) else {
                    shown.publish(&mut table.backs, slot, None);
                    continue;
                };
                let moved = std::mem::replace(&mut entry.slot, slot);
                let row = entry.row;
                shown.publish(&mut table.backs, slot, Some(row));
                if moved != NO_ROW {
                    table.slots[moved as usize] = NO_ROW;
                    self.keys[moved as usize] = NO_ROW;
                    shown.publish(&mut table.backs, moved, None);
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
        }
        // Every staged slot leaves `staged_at` before the first `apply`, so
        // an `apply` that panics leaves no stale place for the next call.
        for &(slot, _) in &self.staged {
            self.staged_at[slot as usize] = NO_ROW;
        }
        for (slot, row) in &self.staged {
            // A slot emptied later in the list shows nothing.
            if self.keys[*slot as usize] != NO_ROW {
                apply(*slot, row);
            }
        }
        Ok(())
    }
}

/// The data worker's end of a row table: the keys written since its last
/// take, with their rows, and the frees of the keys it took as removed.
///
/// It may live on a writer's thread (a table with no worker thread calls
/// [`Self::take`] and [`Self::free`] there). Dropped, the table's removed
/// keys are never freed: each counts against [`Capacity::max`] for good.
/// Its drop takes no lock.
pub struct RowWorker<R> {
    shared: Arc<Shared<R>>,
    /// The keys the last swap took, cleared as they are copied.
    taken: Bits,
    /// One batch's keys and rows (capacity [`BATCH`]).
    batch: Vec<(u32, Option<R>)>,
}

impl<R: Copy + PartialEq + Send> RowWorker<R> {
    /// Each key written since the last take, in key order, with its row,
    /// or `None` for a removed key: reported once, then left out of later
    /// takes until the key is freed and handed out again. A `None` means
    /// "release this key": drop it from the order, and free it
    /// ([`Self::free`]) once the UI thread has released it (shown the order
    /// without it).
    /// Returns how many. The dirty keys are swapped out under the lock,
    /// then copied in batches of 256 under short locks (fewer per lock
    /// while the UI thread waits for it), standing aside between them while
    /// it does: a write
    /// meanwhile is in its batch's copy, or dirties its key again for the
    /// next take. If `each` panics, the rest of its batch is lost: its
    /// removals are taken and not reported again, so their keys are never
    /// freed.
    pub fn take(&mut self, mut each: impl FnMut(u32, Option<&R>)) -> usize {
        std::mem::swap(&mut self.shared.lock_bulk().worker, &mut self.taken);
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
            // Each key is looked at once, under one of the batch's holds (a
            // waiting UI end ends a hold early): a removal is reported
            // once, as `Removed` becomes `Dropped`, and a dropped, freeing
            // or free key's leftover bit reports nothing.
            let (mut at, mut kept) = (0, 0);
            while at < self.batch.len() {
                let mut table = self.shared.lock_bulk();
                let mut part = Part::default();
                while let Some(&(key, _)) = self.batch.get(at) {
                    if !part.more(&self.shared) {
                        break;
                    }
                    at += 1;
                    let Some(entry) = table.entry_mut(key) else {
                        continue;
                    };
                    let row = match entry.state {
                        State::Live => Some(entry.row),
                        State::Removed => {
                            entry.state = State::Dropped;
                            None
                        }
                        State::Dropped | State::Freeing | State::Free => continue,
                    };
                    self.batch[kept] = (key, row);
                    kept += 1;
                }
                part.end(&self.shared);
            }
            self.batch.truncate(kept);
            for (key, row) in &self.batch {
                each(*key, row.as_ref());
            }
            count += self.batch.len();
        }
    }

    /// Free each removed key this worker took (its `None` from
    /// [`Self::take`]): [`RowTableTx::insert`] may hand it out again. Free
    /// only keys the UI thread released (in a box it gave back), since a
    /// key a slot still shows is freed only when [`RowSlots::assign`] moves
    /// the slot off it (it is freeing until then; the slot keeps its last
    /// row). At most 256 keys per lock, fewer while a UI end waits for it,
    /// standing aside between them while one does, as [`Self::take`].
    ///
    /// Every key the worker reports as `None` must be freed once, or it
    /// stays taken (it counts against [`Capacity::max`]) for good.
    ///
    /// # Errors
    ///
    /// [`RowError::Skipped`] with how many keys were not taken as removed
    /// (live, removed and not yet taken, freeing, free, or named again
    /// after being freed in this call): the rest are freed.
    pub fn free(&mut self, keys: &[u32]) -> Result<(), RowError> {
        let mut skips = 0_u32;
        let mut rest = keys;
        while !rest.is_empty() {
            let mut table = self.shared.lock_bulk();
            let mut part = Part::default();
            for &key in &rest[..rest.len().min(BATCH)] {
                if !part.more(&self.shared) {
                    break;
                }
                match table.entry_mut(key) {
                    Some(entry) if entry.state == State::Dropped => {
                        if entry.slot == NO_ROW {
                            table.free_key(key);
                        } else {
                            entry.state = State::Freeing;
                        }
                    }
                    _ => skips = skips.saturating_add(1),
                }
            }
            rest = &rest[part.end(&self.shared)..];
        }
        skipped(skips)
    }

    /// Block until a key is written, [`RowTableTx::nudge`] is called, or the
    /// table closes; `false` once it is closed. Returns at once if any
    /// happened since the last take or wait.
    ///
    /// It parks the calling thread ([`std::thread::park`]): that thread may
    /// see a spurious unpark after this returns, so a park protocol of its
    /// own on the same thread must re-check its condition.
    pub fn wait(&mut self) -> bool {
        // Before the lock: a thread's first handle can allocate.
        let me = current();
        loop {
            let mut table = self.shared.lock_bulk();
            if table.closed {
                return false;
            }
            if std::mem::take(&mut table.nudged) || table.worker.count > 0 {
                table.worker_waiting = false;
                return true;
            }
            // A write, a nudge or the close past this unlock takes the
            // flag and unparks this thread: a token `park` then returns on
            // at once. A spurious return looks again.
            table.worker_waiting = true;
            let before = table.worker_thread.replace(me.clone());
            drop(table);
            // Past the lock: a handle of a thread that has ended frees.
            drop(before);
            park();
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    /// The time from a shown write's first mark since a drain (taken under
    /// the table's lock) to its wake (past it), for the measurement that
    /// sets it on a table ([`a_shown_write_wakes_the_window_beside_spinners`]).
    pub(super) struct MarkLags {
        published: std::sync::Mutex<Option<std::time::Instant>>,
        /// Room set up front: a full list keeps no more.
        lags: std::sync::Mutex<Vec<std::time::Duration>>,
    }

    impl MarkLags {
        fn with_room(room: usize) -> Self {
            Self {
                published: std::sync::Mutex::new(None),
                lags: std::sync::Mutex::new(Vec::with_capacity(room)),
            }
        }

        /// A shown write marked the table first since a drain.
        pub(super) fn published(&self) {
            *self.published.lock().unwrap() = Some(std::time::Instant::now());
        }

        /// Its wake left.
        pub(super) fn woke(&self) {
            let Some(at) = self.published.lock().unwrap().take() else {
                return;
            };
            let lag = at.elapsed();
            let mut lags = self.lags.lock().unwrap();
            if lags.len() < lags.capacity() {
                lags.push(lag);
            }
        }
    }

    /// The kernel and C library calls the measurements share (macOS).
    #[cfg(target_os = "macos")]
    mod measure {
        // SAFETY: the C library's and the kernel's calls, which every
        // process links.
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
            fn mach_thread_self() -> u32;
            fn thread_info(port: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
            fn getloadavg(loads: *mut f64, count: i32) -> i32;
        }

        /// `QOS_CLASS_UTILITY`.
        pub(super) const UTILITY: u32 = 0x11;
        /// `QOS_CLASS_DEFAULT`.
        pub(super) const DEFAULT: u32 = 0x15;
        /// `QOS_CLASS_USER_INTERACTIVE`.
        pub(super) const INTERACTIVE: u32 = 0x21;

        /// Set the calling thread's QoS class.
        pub(super) fn set_qos(class: u32) {
            // SAFETY: sets the calling thread's own QoS class.
            assert_eq!(unsafe { pthread_set_qos_class_self_np(class, 0) }, 0);
        }

        /// The calling thread's port.
        pub(super) fn this_thread() -> u32 {
            // SAFETY: names the calling thread; nothing is borrowed.
            unsafe { mach_thread_self() }
        }

        /// A thread's base and current priority (`THREAD_EXTENDED_INFO`,
        /// 28 words: base priority at 10, current at 9).
        pub(super) fn priority(port: u32) -> (i32, i32) {
            let (mut info, mut count) = ([0_i32; 28], 28_u32);
            // SAFETY: `info` holds the 28 words asked for.
            let status = unsafe { thread_info(port, 5, info.as_mut_ptr(), &raw mut count) };
            assert_eq!(status, 0);
            (info[10], info[9])
        }

        /// The one-minute load average.
        pub(super) fn load() -> f64 {
            let mut loads = [0.0_f64; 3];
            // SAFETY: `loads` has room for the 3 samples asked for.
            assert_eq!(unsafe { getloadavg(loads.as_mut_ptr(), 3) }, 3);
            loads[0]
        }

        /// A measurement's build check: a debug build's times say nothing
        /// of the product's.
        pub(super) fn refuse_a_debug_build() {
            let debug = std::hint::black_box(cfg!(debug_assertions));
            assert!(!debug, "a measurement: run the release build");
        }
    }

    /// The page faults taken while the table's lock is held, counted when
    /// a test turns the count on. The count is the process's, so only a
    /// test alone in its process turns it on
    /// (`faults_under_the_lock_alone`).
    pub(super) mod probe {
        use std::ops::{Deref, DerefMut};
        use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

        /// Whether locks taken from now count their faults.
        pub(in super::super) static ON: AtomicBool = AtomicBool::new(false);
        /// The faults counted under the lock.
        pub(in super::super) static UNDER: AtomicI64 = AtomicI64::new(0);

        #[cfg(target_os = "macos")]
        // SAFETY: the C library's `getrusage`, which every process links.
        unsafe extern "C" {
            fn getrusage(who: i32, usage: *mut i64) -> i32;
        }

        /// The process's page faults so far (`ru_minflt`). On 64-bit
        /// macOS, `struct rusage` is two 16-byte `timeval`s, then 14
        /// longs, the fifth of them `ru_minflt`.
        #[cfg(target_os = "macos")]
        pub(in super::super) fn faults() -> i64 {
            let mut usage = [0_i64; 18];
            // SAFETY: `usage` holds the 144 bytes of `struct rusage`; 0 is
            // `RUSAGE_SELF`.
            assert_eq!(unsafe { getrusage(0, usage.as_mut_ptr()) }, 0);
            usage[8]
        }

        #[cfg(not(target_os = "macos"))]
        pub(in super::super) const fn faults() -> i64 {
            0
        }

        /// A held guard, with the fault count when it was taken (if
        /// counting). Its drop adds the faults since, before the guard's
        /// own drop lets the lock go.
        pub(in super::super) struct Held<G> {
            guard: Option<G>,
            from: Option<i64>,
        }

        impl<G> Held<G> {
            pub(in super::super) fn new(guard: G) -> Self {
                Self {
                    guard: Some(guard),
                    from: ON.load(Ordering::Relaxed).then(faults),
                }
            }

            fn count(&mut self) {
                if let Some(from) = self.from.take() {
                    UNDER.fetch_add(faults() - from, Ordering::Relaxed);
                }
            }
        }

        impl<G: Deref> Deref for Held<G> {
            type Target = G::Target;

            fn deref(&self) -> &G::Target {
                self.guard.as_deref().expect("held")
            }
        }

        impl<G: DerefMut> DerefMut for Held<G> {
            fn deref_mut(&mut self) -> &mut G::Target {
                self.guard.as_deref_mut().expect("held")
            }
        }

        impl<G> Drop for Held<G> {
            fn drop(&mut self) {
                self.count();
            }
        }
    }

    /// A writer thread paused at its next hook: inside a publish, between
    /// its copy and its swap, still holding the table's lock
    /// (`a_writer_paused_mid_copy_delays_only_its_own_write`), or between
    /// two pages of an extend, past the lock
    /// (`an_insert_between_two_pages_of_an_extend_grows_nothing_under_the_lock`).
    /// Armed per thread, so other tests' writers never stop.
    pub(super) mod pause {
        use std::cell::RefCell;
        use std::sync::{Arc, Condvar, Mutex};

        /// Where a paused writer is: inside its publish, and let go.
        #[derive(Default)]
        pub(in super::super) struct Gate {
            /// (inside, let go)
            at: Mutex<(bool, bool)>,
            moved: Condvar,
        }

        impl Gate {
            /// Wait until the writer is inside its publish.
            pub(in super::super) fn wait_inside(&self) {
                let mut at = self.at.lock().unwrap();
                while !at.0 {
                    at = self.moved.wait(at).unwrap();
                }
            }

            /// Let the writer go on.
            pub(in super::super) fn open(&self) {
                self.at.lock().unwrap().1 = true;
                self.moved.notify_all();
            }

            /// Let the writer go on once `open` did, or after `passes` waits
            /// of its own of 10 ms each, whichever is first (a watchdog: a
            /// test that would wait for the writer for good fails instead).
            /// It counts its waits, not the time, so a frozen process
            /// costs it one wait, not the whole bound.
            pub(in super::super) fn open_after(&self, passes: u32) {
                let mut at = self.at.lock().unwrap();
                for _ in 0..passes {
                    if at.1 {
                        break;
                    }
                    let wait = std::time::Duration::from_millis(10);
                    at = self.moved.wait_timeout(at, wait).unwrap().0;
                }
                at.1 = true;
                drop(at);
                self.moved.notify_all();
            }
        }

        thread_local! {
            static ARMED: RefCell<Option<Arc<Gate>>> = const { RefCell::new(None) };
        }

        /// Pause this thread's next publish at `gate`.
        pub(in super::super) fn arm(gate: Arc<Gate>) {
            ARMED.with(|armed| *armed.borrow_mut() = Some(gate));
        }

        /// `Shown::publish`'s hook: wait at an armed gate, once.
        pub(in super::super) fn at_publish() {
            wait_if_armed();
        }

        /// An extend's hook between two pages (past the lock): wait at an
        /// armed gate, once.
        pub(in super::super) fn between_pages() {
            wait_if_armed();
        }

        fn wait_if_armed() {
            let Some(gate) = ARMED.with(|armed| armed.borrow_mut().take()) else {
                return;
            };
            let mut at = gate.at.lock().unwrap();
            at.0 = true;
            gate.moved.notify_all();
            while !at.1 {
                at = gate.moved.wait(at).unwrap();
            }
        }
    }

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

    /// A write to a key no slot shows wakes no window and marks nothing;
    /// once a slot shows it, the slot gets its newest row and its writes
    /// wake.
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

    /// `update_ui` writes what its check answers and returns the rows
    /// before and after: out of view the worker takes it and no window
    /// wakes; shown, the slot's next drain has it and the window wakes once.
    /// An equal answer marks nothing. A key that is not live, or a closed
    /// table, never calls the check.
    #[test]
    fn update_ui_writes_the_row_its_check_answers() {
        let (changes, wakes) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            mut worker,
        } = table(&changes, 4, 2);
        let key = tx.insert((1, 10)).unwrap();
        take(&mut worker);
        let bump = |&(a, b): &Row| Some((a, b + 1));
        assert_eq!(tx.update_ui(key, bump), Ok(((1, 10), (1, 11))));
        assert_eq!(wakes.load(Ordering::Relaxed), 0, "out of view: no wake");
        assert_eq!(take(&mut worker), [(key, Some((1, 11)))]);
        assert_eq!(assign(&mut slots, &[(1, key)]), [(1, (1, 11))]);
        assert_eq!(tx.update_ui(key, bump), Ok(((1, 11), (1, 12))));
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "shown: one wake");
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [(1, (1, 12))]);
        assert_eq!(take(&mut worker), [(key, Some((1, 12)))]);
        changes.take(|_| {});
        let answer = tx.update_ui(key, |&row| {
            assert!(
                tx.shared.table.try_lock().is_none(),
                "the check runs under the lock"
            );
            Some(row)
        });
        assert_eq!(answer, Ok(((1, 12), (1, 12))));
        assert!(!changes.is_changed(), "an equal answer marks nothing");
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(take(&mut worker), []);
        let gone = tx.insert((2, 20)).unwrap();
        tx.remove(gone).unwrap();
        let mut checks = 0;
        for missing in [3, NO_ROW, gone] {
            let answer = tx.update_ui(missing, |&row| {
                checks += 1;
                Some(row)
            });
            assert_eq!(answer, Err(RowError::Unknown), "key {missing}");
        }
        drop(feed);
        let answer = tx.update_ui(key, |&row| {
            checks += 1;
            Some(row)
        });
        assert_eq!(answer, Err(RowError::Closed));
        assert_eq!(checks, 0, "no check runs for a refused key");
        assert_eq!(tx.get(key), Some((1, 12)));
    }

    /// A key freed and handed out again meets the new row: the caller's
    /// check, which tells the rows apart, refuses it, and nothing is
    /// written or marked. The row it meant passes the same kind of check.
    #[test]
    fn a_reused_key_is_refused() {
        let (changes, wakes) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            mut worker,
        } = table(&changes, 1, 1);
        let old = tx.insert((1, 10)).unwrap();
        tx.remove(old).unwrap();
        take(&mut worker);
        worker.free(&[old]).unwrap();
        let new = tx.insert((2, 20)).unwrap();
        assert_eq!(new, old, "the freed key, handed out again");
        assign(&mut slots, &[(0, new)]);
        take(&mut worker);
        let answer = tx.update_ui(old, |&(id, _)| (id == 1).then_some((1, 11)));
        assert_eq!(answer, Err(RowError::Refused));
        assert_eq!(tx.get(new), Some((2, 20)), "nothing written");
        assert_eq!(wakes.load(Ordering::Relaxed), 0, "nothing marked");
        assert_eq!(take(&mut worker), []);
        let answer = tx.update_ui(new, |&(id, _)| (id == 2).then_some((2, 21)));
        assert_eq!(answer, Ok(((2, 20), (2, 21))));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    /// A check that panics writes nothing and leaves the table usable: the
    /// lock goes as it unwinds.
    #[test]
    fn a_panicking_check_writes_nothing() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, 2, 1);
        let key = tx.insert((1, 10)).unwrap();
        take(&mut worker);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tx.update_ui(key, |_| panic!("a check that panics"))
        }));
        assert!(panicked.is_err());
        assert_eq!(
            tx.shared.ui_waiting.load(Ordering::Acquire),
            0,
            "counted out"
        );
        assert_eq!(tx.get(key), Some((1, 10)), "nothing written");
        assert_eq!(take(&mut worker), []);
        let answer = tx.update_ui(key, |&(a, _)| Some((a, 11)));
        assert_eq!(answer, Ok(((1, 10), (1, 11))), "usable");
    }

    /// `update_ui` wakes a worker parked in its wait, out of view as in
    /// view, and a check that panicked before leaves the worker's waiting
    /// flag for the next call to take: the worker is still woken. The waits
    /// run on a thread of their own, so a lost wake fails here (10 s).
    #[test]
    fn update_ui_wakes_a_waiting_worker() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, 4, 1);
        let key = tx.insert((1, 10)).unwrap();
        take(&mut worker);
        let waiter = |mut worker: RowWorker<Row>| {
            let (woke_tx, woke_rx) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                let woke = worker.wait();
                woke_tx.send(()).unwrap();
                (woke, worker)
            });
            (thread, woke_rx)
        };
        let parked = |tx: &RowTableTx<Row>| {
            while !tx.shared.lock_now().worker_waiting {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let (thread, woke) = waiter(worker);
        parked(&tx);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tx.update_ui(key, |_| panic!("a check that panics"))
        }));
        assert!(panicked.is_err());
        assert!(tx.shared.lock_now().worker_waiting, "the flag is left");
        assert_eq!(
            tx.update_ui(key, |&(a, _)| Some((a, 11))),
            Ok(((1, 10), (1, 11)))
        );
        woke.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the worker is woken");
        let (woke, mut worker) = thread.join().unwrap();
        assert!(woke);
        assert_eq!(take(&mut worker), [(key, Some((1, 11)))]);
    }

    /// A check that calls a row table, whose lock the call holds, panics in
    /// a debug build instead of taking the lock again.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a row table was called from update_ui's check")]
    fn a_check_that_calls_the_table_panics_in_a_debug_build() {
        let (changes, _) = counted();
        let RowTable {
            tx, feed: _feed, ..
        } = table(&changes, 2, 1);
        let key = tx.insert((1, 10)).unwrap();
        let _ = tx.update_ui(key, |_| tx.get(key));
    }

    /// The drain visits the dirty slots only, lowest slot first, each with
    /// its key's latest row; a burst marks the table once.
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
        assert_eq!(seen, [(0, (1_500, 1)), (1, (3, 3)), (5, (900, 2))]);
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

    /// A removed row keeps its row in its slot, marks nothing for the
    /// window, reaches the worker as removed, and is refused writes and
    /// reads. The worker frees it: unshown, at once; shown, once the slot
    /// moves off it (no slot may be given it meanwhile). Then its key is
    /// handed out again, newest first. A free counts the keys it skips.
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
        assert_eq!((tx.get(1), slots.get(1)), (None, None), "not live");
        assert_eq!(take(&mut worker), [(1, None)]);
        // A slot may still be given a removed key, which the order on
        // glass still holds.
        assert_eq!(assign(&mut slots, &[(1, 1)]), [(1, (1, 1))]);
        assert_eq!(slots.key(0), None, "moved");
        // Freed while shown: the slot keeps it; a live key and the key
        // named again are skipped.
        assert_eq!(
            worker.free(&[0, 1, 1]),
            Err(RowError::Skipped(2)),
            "live, then freeing"
        );
        assert_eq!(slots.key(1), Some(1), "still shown while freeing");
        assert_eq!(
            slots.assign(&[(0, 1)], |_, _| {}),
            Err(RowError::Unknown),
            "freeing"
        );
        assert_eq!(take(&mut worker), [], "nothing to report");
        tx.remove(2).unwrap();
        assert_eq!(take(&mut worker), [(2, None)]);
        worker.free(&[2]).unwrap();
        assert_eq!(tx.insert((8, 8)), Ok(2), "the unshown key, freed at once");
        assert_eq!(tx.insert((7, 7)), Ok(3));
        assert_eq!(tx.insert((6, 6)), Err(RowError::Full), "1 is freeing");
        // The slot moves off it: freed.
        assert_eq!(assign(&mut slots, &[(1, NO_ROW)]), []);
        assert_eq!(tx.insert((9, 9)), Ok(1));
        assert_eq!(
            take(&mut worker),
            [(1, Some((9, 9))), (2, Some((8, 8))), (3, Some((7, 7)))]
        );
        assert_eq!(
            worker.free(&[1, 2, 3, 99]),
            Err(RowError::Skipped(4)),
            "live, and never handed out"
        );
    }

    /// The pairs of one `assign` cannot free a freeing key twice: with a
    /// freeing key shown in slot 0, a pair that moves slot 0 off it and a
    /// later pair naming it are refused together, before anything changes.
    /// A pair that moves slot 0 off it alone frees it once.
    #[test]
    fn an_assign_frees_a_freeing_key_once() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            mut worker,
        } = table(&changes, 3, 2);
        for k in 0..3 {
            tx.insert((k, 0)).unwrap();
        }
        assign(&mut slots, &[(0, 0)]);
        tx.remove(0).unwrap();
        take(&mut worker);
        worker.free(&[0]).unwrap();
        assert_eq!(
            slots.assign(&[(0, 1), (1, 0)], |_, _| {}),
            Err(RowError::Unknown)
        );
        assert_eq!((slots.key(0), slots.key(1)), (Some(0), None), "unchanged");
        assert_eq!(
            assign(&mut slots, &[(0, 1), (1, 2)]),
            [(0, (1, 0)), (1, (2, 0))]
        );
        assert_eq!(tx.insert((5, 5)), Ok(0));
        assert_eq!(tx.insert((6, 6)), Err(RowError::Full), "freed once");
    }

    /// A removal reaches the worker once, as `None`, whether or not the
    /// worker saw the key live; later takes leave it out. A removed key the
    /// worker has not taken is not freed, nor a key freed already.
    #[test]
    fn a_removal_reaches_the_worker_once() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, 8, 2);
        let seen = tx.insert((0, 0)).unwrap();
        take(&mut worker);
        let unseen = tx.insert((1, 0)).unwrap();
        tx.remove(seen).unwrap();
        tx.remove(unseen).unwrap();
        assert_eq!(
            worker.free(&[seen]),
            Err(RowError::Skipped(1)),
            "not yet taken"
        );
        assert_eq!(take(&mut worker), [(seen, None), (unseen, None)]);
        assert_eq!(take(&mut worker), [], "reported once");
        worker.free(&[seen, unseen]).unwrap();
        assert_eq!(
            worker.free(&[seen]),
            Err(RowError::Skipped(1)),
            "freed already"
        );
        // Reused, the key reaches the worker live again.
        assert_eq!(tx.insert((2, 2)), Ok(unseen));
        assert_eq!(take(&mut worker), [(unseen, Some((2, 2)))]);
    }

    /// The worker's end drops with no lock: with the table's lock held on
    /// another thread, the drop still returns. Its removed keys stay
    /// taken.
    #[test]
    fn the_workers_drop_takes_no_lock() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            worker,
            ..
        } = table(&changes, 1, 2);
        tx.insert((0, 0)).unwrap();
        tx.remove(0).unwrap();
        let (held, now_held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let shared = Arc::clone(&tx.shared);
        let holder = std::thread::spawn(move || {
            let _table = shared.lock_now();
            held.send(()).unwrap();
            released
                .recv_timeout(std::time::Duration::from_secs(2))
                .is_err()
        });
        now_held.recv().unwrap();
        drop(worker);
        release.send(()).unwrap();
        assert!(
            !holder.join().unwrap(),
            "the worker's drop waited for the lock"
        );
        assert_eq!(tx.insert((1, 1)), Err(RowError::Full), "never freed");
    }

    /// `upsert_all` writes every live key and refuses the rest after;
    /// `remove_all` removes every live key and refuses the rest after.
    #[test]
    fn the_bulk_writes_skip_keys_that_are_not_live() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, 8, 2);
        for k in 0..4 {
            tx.insert((k, 0)).unwrap();
        }
        take(&mut worker);
        assert_eq!(
            tx.upsert_all(&[(0, (0, 1)), (9, (9, 1)), (2, (2, 1))]),
            Err(RowError::Skipped(1))
        );
        assert_eq!((tx.get(0), tx.get(2)), (Some((0, 1)), Some((2, 1))));
        assert_eq!(
            tx.remove_all(&[1, 9, 3, 1]),
            Err(RowError::Skipped(2)),
            "never handed out, then removed already"
        );
        assert_eq!((tx.get(1), tx.get(3)), (None, None));
        assert_eq!(
            take(&mut worker),
            [(0, Some((0, 1))), (1, None), (2, Some((2, 1))), (3, None)]
        );
        tx.remove_all(&[0, 2]).unwrap();
        assert_eq!(take(&mut worker), [(0, None), (2, None)]);
    }

    /// The bulk writes go a page at a time, and a key that is not live in
    /// the first of three pages stops nothing: every live key on every page
    /// is written, then removed.
    #[test]
    fn the_bulk_writes_reach_every_page_past_a_skipped_key() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, 4_096, 2);
        let rows: Vec<Row> = (0..2_049).map(|k| (k, 0)).collect();
        let mut keys = Vec::new();
        tx.extend(&rows, &mut keys).unwrap();
        tx.remove(5).unwrap();
        take(&mut worker);
        let pairs: Vec<(u32, Row)> = keys.iter().map(|&k| (k, (k, 1))).collect();
        assert_eq!(tx.upsert_all(&pairs), Err(RowError::Skipped(1)));
        let mut live = keys.iter().filter(|&&k| k != 5);
        assert!(live.all(|&k| tx.get(k) == Some((k, 1))), "written");
        assert_eq!(take(&mut worker).len(), 2_048);
        assert_eq!(tx.remove_all(&keys), Err(RowError::Skipped(1)));
        assert!(keys.iter().all(|&k| tx.get(k).is_none()), "removed");
        let removed = take(&mut worker);
        assert_eq!(removed.len(), 2_048);
        assert!(removed.iter().all(|(k, row)| *k != 5 && row.is_none()));
    }

    /// A writer paused inside its copy to a shown slot, between the copy
    /// and the swap that hands it over (preempted there, say), holding the
    /// table's lock: the drain neither waits for it nor misses the other
    /// slots' rows, and the paused slot keeps its last whole row. Once the
    /// writer goes on, its own mark arrives and the next drain applies it.
    #[test]
    fn a_writer_paused_mid_copy_delays_only_its_own_write() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 4, 2);
        tx.insert((0, 0)).unwrap();
        tx.insert((1, 0)).unwrap();
        assign(&mut slots, &[(0, 0), (1, 1)]);
        tx.upsert(1, (1, 1)).unwrap();
        let gate = Arc::new(pause::Gate::default());
        let writer = {
            let (tx, gate) = (tx.clone(), Arc::clone(&gate));
            std::thread::spawn(move || {
                pause::arm(gate);
                tx.upsert(0, (0, 1)).unwrap();
            })
        };
        gate.wait_inside();
        // A drain that waits for the lock would wait for good: the gate
        // opens itself after 6,000 waits of its own (a minute when nothing
        // freezes the process), so such a drain ends late and applies the
        // paused write too, which the checks below refuse, instead of
        // hanging. They check what the drain saw, not how long it took: a
        // run frozen in the middle passes.
        let watchdog = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || gate.open_after(6_000))
        };
        changes.take(|_| {});
        let (seen, drained) = drain(&mut feed, Budget::UNLIMITED);
        let marked_early = changes.is_changed();
        // The writer goes on before any check: a failed check unwinds
        // through the feed's drop, which takes the table's lock.
        gate.open();
        writer.join().unwrap();
        watchdog.join().unwrap();
        assert_eq!(
            (seen, drained),
            (
                vec![(1, (1, 1))],
                Drained {
                    applied: 1,
                    left: 0
                }
            ),
            "the other slot's row, not the paused one"
        );
        assert!(!marked_early, "the paused write sent no mark yet");
        assert!(
            changes.take(|id| assert_eq!(id, feed.id())),
            "the writer's own mark"
        );
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [(0, (0, 1))]);
    }

    /// The drain never waits for the table's lock, nor misses for it: with
    /// the table's lock held on another thread (a writer's page, the
    /// worker's batch), it still applies a shown row written before.
    #[test]
    fn a_drain_beside_a_held_table_lock_still_applies() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 4, 2);
        tx.insert((0, 0)).unwrap();
        assign(&mut slots, &[(0, 0)]);
        tx.upsert(0, (0, 1)).unwrap();
        let (held, now_held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let shared = Arc::clone(&tx.shared);
        let holder = std::thread::spawn(move || {
            let _table = shared.lock_now();
            held.send(()).unwrap();
            released.recv().unwrap();
        });
        now_held.recv().unwrap();
        let (seen, drained) = drain(&mut feed, Budget::UNLIMITED);
        release.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(
            (seen, drained),
            (
                vec![(0, (0, 1))],
                Drained {
                    applied: 1,
                    left: 0
                }
            )
        );
    }

    /// Hold the table's lock on another thread until told to let go, or two
    /// seconds pass: whether the two seconds passed. Returns once the lock
    /// is held, with the sender that lets it go.
    fn hold_until_released(
        shared: &Arc<Shared<Row>>,
    ) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
        let (held, now_held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let shared = Arc::clone(shared);
        let holder = std::thread::spawn(move || {
            let _table = shared.lock_now();
            held.send(()).unwrap();
            released
                .recv_timeout(std::time::Duration::from_secs(2))
                .is_err()
        });
        now_held.recv().unwrap();
        (release, holder)
    }

    /// A row of 64 bytes, so a chunk (72 KiB) spans pages.
    #[cfg(target_os = "macos")]
    type Wide = [u64; 8];

    /// Each growth path, the worker's take and the UI ends' first calls
    /// fault no page under the table's lock. The count is the process's, so
    /// this runs `faults_under_the_lock_alone` in a fresh run of this test
    /// binary, alone, and reads its verdict.
    #[cfg(target_os = "macos")]
    #[test]
    fn nothing_faults_a_page_under_the_lock() {
        const ALONE: &str = "cells::row_table::tests::faults_under_the_lock_alone";
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "--test-threads=1",
                "--nocapture",
                ALONE,
            ])
            .env("KUI_ROW_TABLE_FAULTS", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success()
                && stdout.contains("test result: ok. 1 passed")
                && stdout.contains("faults under the lock:"),
            "the run alone failed or ran nothing:\n{stdout}\n{stderr}"
        );
        eprintln!(
            "{}",
            stdout.lines().find(|l| l.contains("faults under")).unwrap()
        );
    }

    /// The faults under the lock of each call below on a table of up to 16M
    /// keys, `rows` rows and `pool` slots: an extend of `rows` rows into the
    /// table with no hint and a fresh key buffer (the chunks, the chunk
    /// list, the worker's bits and the keys' pages); the worker's take of
    /// them; an extend of `rows` more after it (the bit set the take
    /// swapped in); the UI ends' first assign of every slot, three writes
    /// to them and the drains between (the shown slots' three cells and
    /// dirty bits, the drain's front cells and copy buffers; the drains'
    /// faults counted across them, since they take no lock); inserts
    /// one at a time across three chunk boundaries into another table (the
    /// spare); and an extend and inserts into tables hinted for them (the
    /// hint's cold chunks, their pages written outside the lock). The
    /// tables are kept in `kept`, so a later table's pages are not ones
    /// these wrote. An extend's top-up (chunks made again when another
    /// writer grew the table between its pages) runs only beside a second
    /// writer, so it is not counted here.
    #[cfg(target_os = "macos")]
    fn faults_under_the_lock(
        changes: &Changes,
        rows: u32,
        pool: u32,
        kept: &mut Vec<Box<dyn std::any::Any>>,
    ) -> [(&'static str, i64); 9] {
        const MAX: u32 = 1 << 24;
        fn under(call: impl FnOnce()) -> i64 {
            let from = probe::UNDER.load(Ordering::Relaxed);
            call();
            probe::UNDER.load(Ordering::Relaxed) - from
        }
        // Rows of ones, written here: the extends read them under the lock.
        let written: Vec<Wide> = vec![[1; 8]; rows as usize];
        let RowTable {
            tx,
            mut feed,
            mut slots,
            mut worker,
        } = RowTable::<Wide>::new(changes, Capacity::new(MAX, 0), pool);
        let mut keys = Vec::new();
        let extend = under(|| tx.extend(&written, &mut keys).unwrap());
        let take = under(|| assert_eq!(worker.take(|_, _| {}), rows as usize));
        let mut more = Vec::new();
        let after_take = under(|| tx.extend(&written, &mut more).unwrap());
        let pairs: Vec<(u32, u32)> = (0..pool).map(|k| (k, k)).collect();
        let assign = under(|| slots.assign(&pairs, |_, _| {}).unwrap());
        // Three writes to every shown slot, drains between: the assign and
        // the three writes reach each slot's three cells, and each drain
        // its front. The drain takes no lock, so its faults are the
        // process's across it (this runs alone in its process).
        let (mut writes, mut drains) = (0, 0);
        for value in 2..5 {
            writes += under(|| {
                for k in 0..pool {
                    tx.upsert(k, [value; 8]).unwrap();
                }
            });
            let from = probe::faults();
            let applied = feed.drain(Budget::UNLIMITED, |_, _| {}).applied;
            drains += probe::faults() - from;
            assert_eq!(applied, pool as usize);
        }
        let inserted = RowTable::<Wide>::new(changes, Capacity::new(MAX, 0), 1);
        let inserts = under(|| {
            for _ in 0..=3 * CHUNK {
                inserted.tx.insert([1; 8]).unwrap();
            }
        });
        let hinted = RowTable::<Wide>::new(changes, Capacity::new(MAX, rows), 1);
        let mut hinted_keys = vec![NO_ROW; rows as usize];
        hinted_keys.clear();
        let into_hint = under(|| hinted.tx.extend(&written, &mut hinted_keys).unwrap());
        let hinted_inserted = RowTable::<Wide>::new(changes, Capacity::new(MAX, 4 * CHUNK), 1);
        let inserts_into_hint = under(|| {
            for _ in 0..=3 * CHUNK {
                hinted_inserted.tx.insert([1; 8]).unwrap();
            }
        });
        kept.push(Box::new((
            written,
            tx,
            feed,
            slots,
            worker,
            keys,
            more,
            pairs,
            inserted,
            (hinted, hinted_keys, hinted_inserted),
        )));
        [
            ("an extend with no hint", extend),
            ("inserts across chunks", inserts),
            ("an extend into its hint", into_hint),
            ("inserts into their hint", inserts_into_hint),
            ("the worker's take", take),
            ("an extend after the take", after_take),
            ("the first assign", assign),
            ("writes to every shown row", writes),
            ("the first drains (no lock)", drains),
        ]
    }

    /// The faults under the lock of an extend of `rows` rows into a table's
    /// hint and of inserts across three chunk boundaries into another's,
    /// at rows of `R` (the entry sizes the hint's cold chunks and `touch`'s
    /// step over entries past a page are written for).
    #[cfg(target_os = "macos")]
    fn hinted_faults<R: Copy + PartialEq + Send + 'static>(
        changes: &Changes,
        row: R,
        rows: u32,
        kept: &mut Vec<Box<dyn std::any::Any>>,
    ) -> [i64; 2] {
        const MAX: u32 = 1 << 24;
        fn under(call: impl FnOnce()) -> i64 {
            let from = probe::UNDER.load(Ordering::Relaxed);
            call();
            probe::UNDER.load(Ordering::Relaxed) - from
        }
        let written: Vec<R> = vec![row; rows as usize];
        let hinted = RowTable::<R>::new(changes, Capacity::new(MAX, rows), 1);
        let mut keys = vec![NO_ROW; rows as usize];
        keys.clear();
        let into_hint = under(|| hinted.tx.extend(&written, &mut keys).unwrap());
        let inserted = RowTable::<R>::new(changes, Capacity::new(MAX, 4 * CHUNK), 1);
        let inserts = under(|| {
            for _ in 0..=3 * CHUNK {
                inserted.tx.insert(row).unwrap();
            }
        });
        kept.push(Box::new((written, hinted, keys, inserted)));
        [into_hint, inserts]
    }

    /// [`hinted_faults`] at rows of `R`, after a first run at the same row
    /// type (each row type's code is its own, and its first run faults its
    /// pages).
    #[cfg(target_os = "macos")]
    fn sized_faults<R: Copy + PartialEq + Send + 'static>(
        changes: &Changes,
        row: R,
        kept: &mut Vec<Box<dyn std::any::Any>>,
    ) -> [i64; 2] {
        hinted_faults(changes, row, 3 * CHUNK + 5, kept);
        hinted_faults(changes, row, 3 * CHUNK + 5, kept)
    }

    /// Run by `nothing_faults_a_page_under_the_lock`, alone in its process
    /// (a no-op otherwise): first a small run of every call, so their code's
    /// pages are in (a first run of code faults its pages, under the lock
    /// or not), then the counted runs: the hinted calls at three row sizes
    /// ([`sized_faults`]), and 300,000 rows, 65,536 slots (so the
    /// shown slots' cells are 14 MB and the drain's front cells 64 KB,
    /// fresh allocations whose pages fault unless written with the table).
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "run alone in its own process by nothing_faults_a_page_under_the_lock"]
    fn faults_under_the_lock_alone() {
        if std::env::var_os("KUI_ROW_TABLE_FAULTS").is_none() {
            return;
        }
        let changes = Changes::new(8, || {});
        let mut kept: Vec<Box<dyn std::any::Any>> = Vec::new();
        probe::ON.store(true, Ordering::Relaxed);
        // Positive control: a fresh megabyte written under the lock counts
        // its pages.
        let small = RowTable::<Wide>::new(&changes, Capacity::new(1, 0), 1);
        let from = probe::UNDER.load(Ordering::Relaxed);
        {
            let _table = small.tx.shared.lock_now();
            let mut fresh: Vec<u8> = Vec::with_capacity(1 << 20);
            fresh.resize(1 << 20, 1);
            std::hint::black_box(&fresh);
            kept.push(Box::new(fresh));
        }
        let control = probe::UNDER.load(Ordering::Relaxed) - from;
        assert!(control >= 16, "a fresh megabyte faulted {control} pages");
        let warm = faults_under_the_lock(&changes, 3 * CHUNK, 64, &mut kept);
        let found = faults_under_the_lock(&changes, 300_000, 65_536, &mut kept);
        // The hinted calls at entries of 24, 136 and 4,104 bytes.
        let sized = [
            (
                "16-byte rows",
                sized_faults(&changes, [1_u64; 2], &mut kept),
            ),
            (
                "128-byte rows",
                sized_faults(&changes, [1_u64; 16], &mut kept),
            ),
            (
                "4,096-byte rows",
                sized_faults(&changes, [1_u64; 512], &mut kept),
            ),
        ];
        println!(
            "faults under the lock: {found:?}, hinted extend and inserts by row size {sized:?} \
             (warm-up {warm:?}, control {control})"
        );
        for (call, faults) in found {
            assert_eq!(faults, 0, "{call}: {found:?}");
        }
        for (size, faults) in sized {
            assert_eq!(faults, [0, 0], "{size}: {sized:?}");
        }
        kept.push(Box::new(small));
    }

    /// A drain whose time budget runs out while it applies takes no lock:
    /// the slots it did not reach wait in its carry list while another
    /// thread holds the table's lock, and the next drain applies them
    /// first, with their newest rows.
    #[test]
    fn a_drain_its_budget_cuts_short_takes_no_lock() {
        const SHOWN: u32 = 20;
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 32, SHOWN);
        for k in 0..SHOWN {
            tx.insert((k, 0)).unwrap();
        }
        let pairs: Vec<(u32, u32)> = (0..SHOWN).map(|k| (k, k)).collect();
        assign(&mut slots, &pairs);
        for k in 0..SHOWN {
            tx.upsert(k, (k, 1)).unwrap();
        }
        // A deadline already past: the drain applies `Budget::CLOCK_EVERY`
        // rows, then stops.
        let mut holder = None;
        let mut applied = 0;
        let drained = feed.drain(Budget::until(std::time::Instant::now()), |_, _| {
            applied += 1;
            holder.get_or_insert_with(|| hold_until_released(&tx.shared));
        });
        let (release, holder) = holder.unwrap();
        // The receiver is gone only if the holder gave up already.
        let _ = release.send(());
        assert!(!holder.join().unwrap(), "the drain waited for the lock");
        let rest = (SHOWN as usize) - Budget::CLOCK_EVERY;
        assert_eq!((applied, drained.left), (Budget::CLOCK_EVERY, rest));
        assert!(changes.take(|id| assert_eq!(id, feed.id())), "marked");
        // A carried slot and an applied one written again: the carried go
        // first, with the newest rows.
        tx.upsert(SHOWN - 1, (SHOWN - 1, 2)).unwrap();
        tx.upsert(0, (0, 2)).unwrap();
        let mut expected: Vec<(u32, Row)> = (16..SHOWN - 1).map(|k| (k, (k, 1))).collect();
        expected.extend([(SHOWN - 1, (SHOWN - 1, 2)), (0, (0, 2))]);
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, expected);
    }

    /// A carried slot written again is read once, from the carry: its
    /// dirty bit is dropped, so the carry stays within the pool and `left`
    /// counts each owed slot once. While a carry is left (a budget of
    /// events smaller than it), the dirty slots wait behind it, so a slot
    /// both carried and dirty is never read twice.
    #[test]
    fn a_carried_slot_written_again_is_applied_once() {
        const SHOWN: u32 = 20;
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 32, SHOWN);
        for k in 0..SHOWN {
            tx.insert((k, 0)).unwrap();
        }
        let pairs: Vec<(u32, u32)> = (0..SHOWN).map(|k| (k, k)).collect();
        assign(&mut slots, &pairs);
        let cut = |feed: &mut RowFeed<Row>| {
            let past = std::time::Instant::now();
            let (seen, drained) = drain(feed, Budget::until(past));
            assert_eq!(seen.len(), Budget::CLOCK_EVERY);
            drained
        };
        for k in 0..SHOWN {
            tx.upsert(k, (k, 1)).unwrap();
        }
        // Carried: 16..20. Slot 0 dirty, slot 19 carried and dirty.
        assert_eq!(cut(&mut feed).left, 4);
        tx.upsert(0, (0, 2)).unwrap();
        tx.upsert(19, (19, 2)).unwrap();
        let (seen, drained) = drain(&mut feed, Budget::events(4));
        assert_eq!(
            seen,
            [(16, (16, 1)), (17, (17, 1)), (18, (18, 1)), (19, (19, 2))]
        );
        assert_eq!(drained.left, 1, "slot 0 alone is owed");
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [(0, (0, 2))]);
        // Carried again: 16..20. Slot 17 shows nothing now; slot 18 is
        // written again. A budget of two reads slot 16 (17 is skipped)
        // and leaves 18 and 19 carried: slot 18's dirty bit is dropped.
        for k in 0..SHOWN {
            tx.upsert(k, (k, 3)).unwrap();
        }
        assert_eq!(cut(&mut feed).left, 4);
        assign(&mut slots, &[(17, NO_ROW)]);
        tx.upsert(18, (18, 4)).unwrap();
        assert_eq!(drain(&mut feed, Budget::events(2)).0, [(16, (16, 3))]);
        assert_eq!(
            drain(&mut feed, Budget::UNLIMITED).0,
            [(18, (18, 4)), (19, (19, 3))]
        );
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, []);
    }

    /// An `apply` that panics leaves the slots its drain did not copy owed,
    /// and the table marked: the next drain applies them.
    #[test]
    fn a_panicking_apply_leaves_the_rest_owed_and_marked() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 8, 8);
        for k in 0..3 {
            tx.insert((k, 0)).unwrap();
        }
        assign(&mut slots, &[(0, 0), (1, 1), (2, 2)]);
        for k in 0..3 {
            tx.upsert(k, (k, 1)).unwrap();
        }
        changes.take(|_| {});
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            feed.drain(Budget::events(2), |_, _| panic!("a planted panic"));
        }));
        assert!(panicked.is_err());
        assert!(changes.take(|id| assert_eq!(id, feed.id())), "marked");
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [(2, (2, 1))]);
    }

    /// The drain beside a writer that pages `upsert_all` over every key of a
    /// 100,000-row table back to back, 32 of its keys shown, each sweep a
    /// newer value: every drain applies, for each shown slot, the value of
    /// the last sweep that ended before it began, or a newer one. A drain
    /// never misses, whatever the writer is doing. Progress floors for the
    /// writer and the drains, counted, not timed: the drains go on past
    /// `DRAINS` until the writer has ended three sweeps and ten drains
    /// have applied rows, so a loaded or frozen run takes longer and
    /// fails only past `CAP` drains.
    #[test]
    fn a_drain_beside_a_paging_writer_applies_every_published_row() {
        const KEYS: u32 = 100_000;
        const SHOWN: u32 = 32;
        const DRAINS: usize = 200;
        const CAP: usize = 100_000;
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, KEYS, SHOWN);
        let rows: Vec<Row> = (0..KEYS).map(|k| (k, 0)).collect();
        tx.extend(&rows, &mut Vec::new()).unwrap();
        let pairs: Vec<(u32, u32)> = (0..SHOWN).map(|s| (s, s * (KEYS / SHOWN))).collect();
        let mut shown = [0_u64; SHOWN as usize];
        slots
            .assign(&pairs, |slot, row| shown[slot as usize] = row.1)
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        // The last sweep the writer ended.
        let swept = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let writer = {
            let (tx, stop, swept) = (tx.clone(), Arc::clone(&stop), Arc::clone(&swept));
            std::thread::spawn(move || {
                let mut pairs: Vec<(u32, Row)> = (0..KEYS).map(|k| (k, (k, 0))).collect();
                let mut sweep = 0;
                while !stop.load(Ordering::Relaxed) {
                    sweep += 1;
                    for (_, row) in &mut pairs {
                        row.1 = sweep;
                    }
                    tx.upsert_all(&pairs).unwrap();
                    swept.store(sweep, Ordering::Release);
                }
                sweep
            })
        };
        let (mut behind, mut applied, mut drains) = (0, 0, 0);
        while drains < CAP && (drains < DRAINS || swept.load(Ordering::Acquire) < 3 || applied < 10)
        {
            drains += 1;
            std::thread::sleep(std::time::Duration::from_millis(2));
            let ended = swept.load(Ordering::Acquire);
            let drained = feed.drain(Budget::UNLIMITED, |slot, row| {
                shown[slot as usize] = row.1;
            });
            behind += shown.iter().filter(|&&value| value < ended).count();
            applied += usize::from(drained.applied > 0);
            assert_eq!(drained.left, 0);
        }
        stop.store(true, Ordering::Relaxed);
        let sweeps = writer.join().unwrap();
        assert_eq!(behind, 0, "shown slots behind the last ended sweep");
        assert!(
            sweeps >= 3,
            "the writer made {sweeps} sweeps in {drains} drains"
        );
        assert!(applied >= 10, "{applied} of {drains} drains applied rows");
    }

    /// The taken slots a budget leaves wait behind the carried slots, all
    /// of them, in slot order: none is lost and none jumps the line (a
    /// carried slot that shows nothing now leaves the budget unspent, and
    /// still no taken slot is read before the carry is empty).
    #[test]
    fn the_taken_slots_wait_behind_a_carry_the_budget_cuts() {
        const SHOWN: u32 = 20;
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 32, SHOWN);
        for k in 0..SHOWN {
            tx.insert((k, 0)).unwrap();
        }
        let pairs: Vec<(u32, u32)> = (0..SHOWN).map(|k| (k, k)).collect();
        assign(&mut slots, &pairs);
        for k in 0..SHOWN {
            tx.upsert(k, (k, 1)).unwrap();
        }
        // Carried: 16..20, read again when their turn comes.
        let past = std::time::Instant::now();
        assert_eq!(drain(&mut feed, Budget::until(past)).1.left, 4);
        assign(&mut slots, &[(17, NO_ROW)]);
        tx.upsert(1, (1, 2)).unwrap();
        tx.upsert(0, (0, 2)).unwrap();
        let (seen, drained) = drain(&mut feed, Budget::events(2));
        assert_eq!(seen, [(16, (16, 1))], "17 shows nothing; 0 and 1 wait");
        assert_eq!(drained.left, 4);
        assert_eq!(
            drain(&mut feed, Budget::UNLIMITED).0,
            [(18, (18, 1)), (19, (19, 1)), (0, (0, 2)), (1, (1, 2))]
        );
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, []);
    }

    /// A drain that carries calls the feed waker as well as marking the
    /// table: a covered window ingests on feed wakes alone, and the table's
    /// writes send none while it owes a carry.
    #[test]
    fn a_carrying_drain_wakes_a_covered_window_again() {
        let fed = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&fed);
        let changes = Changes::with_feed(
            8,
            "cells",
            || {},
            move |feed| {
                assert_eq!(feed, Feed::Waiting);
                counter.fetch_add(1, Ordering::Relaxed);
            },
        );
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 4, 2);
        tx.insert((0, 0)).unwrap();
        assign(&mut slots, &[(0, 0)]);
        tx.upsert(0, (0, 1)).unwrap();
        assert_eq!(fed.load(Ordering::Relaxed), 1, "the first write");
        let (seen, drained) = drain(&mut feed, Budget::events(0));
        assert_eq!((seen.len(), drained.left), (0, 1), "carried");
        assert_eq!(fed.load(Ordering::Relaxed), 2, "the carrying drain");
        tx.upsert(0, (0, 2)).unwrap();
        assert_eq!(fed.load(Ordering::Relaxed), 2, "a later write sends none");
        assert_eq!(drain(&mut feed, Budget::UNLIMITED).0, [(0, (0, 2))]);
        tx.upsert(0, (0, 3)).unwrap();
        assert_eq!(fed.load(Ordering::Relaxed), 3, "owed nothing: writes wake");
    }

    /// The slots a budget of events did not copy stay first in line, before
    /// a slot written while the drain applied, so they go first next time.
    #[test]
    fn the_rest_goes_before_a_write_made_during_the_drain() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            ..
        } = table(&changes, 8, 8);
        for k in 0..4 {
            tx.insert((k, 0)).unwrap();
        }
        let pairs: Vec<(u32, u32)> = (0..4).map(|k| (k, k)).collect();
        assign(&mut slots, &pairs);
        for k in 0..4 {
            tx.upsert(k, (k, 1)).unwrap();
        }
        let mut seen = Vec::new();
        feed.drain(Budget::events(2), |slot, row| {
            seen.push((slot, *row));
            if slot == 0 {
                tx.upsert(0, (0, 2)).unwrap();
            }
        });
        assert_eq!(seen, [(0, (0, 1)), (1, (1, 1))]);
        assert_eq!(
            drain(&mut feed, Budget::UNLIMITED).0,
            [(2, (2, 1)), (3, (3, 1)), (0, (0, 2))]
        );
    }

    /// An `apply` that panics leaves the next `assign` whole: each slot
    /// gets its own key's row.
    #[test]
    fn an_assign_after_a_panicking_apply_applies_the_right_rows() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            ..
        } = table(&changes, 8, 8);
        for k in 0..6 {
            tx.insert((k, u64::from(k) * 100)).unwrap();
        }
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            slots
                .assign(&[(0, 0), (1, 1), (2, 2)], |slot, _| {
                    assert_ne!(slot, 0, "a planted panic");
                })
                .unwrap();
        }));
        assert!(panicked.is_err());
        assert_eq!(
            assign(&mut slots, &[(3, 3), (4, 4), (1, 5)]),
            [(3, (3, 300)), (4, (4, 400)), (1, (5, 500))]
        );
        // The panicking call's slots already name their keys: the same
        // pairs apply nothing; `NO_ROW`, then the keys again, applies them.
        assert_eq!(assign(&mut slots, &[(0, 0), (2, 2)]), [], "named");
        assign(&mut slots, &[(0, NO_ROW), (2, NO_ROW)]);
        assert_eq!(
            assign(&mut slots, &[(0, 0), (2, 2)]),
            [(0, (0, 0)), (2, (2, 200))]
        );
    }

    /// Storage grows past the hint in chunks, made outside the lock, a page
    /// under one lock; the worker takes thousands of keys in batches; a
    /// page with no room is refused whole.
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
        assert_eq!(
            tx.grown_under_lock(),
            0,
            "every chunk made outside the lock"
        );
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

    /// The room an extend checks counts the freed keys, less those handed
    /// out again: a page past it is refused whole, one that fits takes the
    /// freed key.
    #[test]
    fn an_extend_counts_freed_keys_as_room() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, 4, 2);
        for k in 0..4 {
            tx.insert((k, 0)).unwrap();
        }
        tx.remove_all(&[1, 2]).unwrap();
        take(&mut worker);
        worker.free(&[1, 2]).unwrap();
        assert_eq!(tx.insert((9, 9)), Ok(2), "the last freed first");
        let mut keys = Vec::new();
        assert_eq!(tx.extend(&[(7, 7), (8, 8)], &mut keys), Err(RowError::Full));
        assert!(keys.is_empty());
        tx.extend(&[(7, 7)], &mut keys).unwrap();
        assert_eq!(keys, [1]);
        assert_eq!(tx.insert((6, 6)), Err(RowError::Full));
    }

    /// The pairs a paging writer compares while a UI-end call waits, for
    /// 21 calls that met it inside a hold, sorted, and the rounds it took
    /// (at most 200). Each round the writer pages one `upsert_all` over 16
    /// pages without a break, and `call` runs as soon as its compares start;
    /// a row's `==` counts what it compares. A call that saw none pass came
    /// after the writer's last page or between two pages, and is left out.
    /// `call` gets the slots, a writers' end, the writer's first two keys
    /// and the round.
    fn pairs_past_a_paging_writer(
        mut call: impl FnMut(&mut RowSlots<Counted>, &RowTableTx<Counted>, [u32; 2], usize),
    ) -> (Vec<usize>, usize, usize) {
        const KEYS: u32 = 16 * PAGE as u32;
        /// One paging writer at a time: [`COMPARED`] counts every
        /// writer's compares, and libtest runs the tests on threads.
        static PAGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _alone = PAGING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut slots,
            worker: _worker,
        } = RowTable::<Counted>::new(&changes, Capacity::new(KEYS, KEYS), 2);
        let mut keys = Vec::new();
        tx.extend(&vec![Counted(0); KEYS as usize], &mut keys)
            .unwrap();
        let ui_tx = tx.clone();
        let (go, rounds) = std::sync::mpsc::channel::<u64>();
        let (done, finished) = std::sync::mpsc::channel();
        let writer = {
            let keys = keys.clone();
            std::thread::spawn(move || {
                let mut pairs = Vec::with_capacity(keys.len());
                for value in rounds {
                    pairs.clear();
                    pairs.extend(keys.iter().map(|&k| (k, Counted(value))));
                    tx.upsert_all(&pairs).unwrap();
                    done.send(()).unwrap();
                }
            })
        };
        let (mut passed, mut round) = (Vec::new(), 0);
        while passed.len() < 21 && round < 200 {
            round += 1;
            let start = COMPARED.load(Ordering::Relaxed);
            go.send(round as u64).unwrap();
            while COMPARED.load(Ordering::Relaxed) == start {
                std::hint::spin_loop();
            }
            let before = COMPARED.load(Ordering::Relaxed);
            call(&mut slots, &ui_tx, [keys[0], keys[1]], round);
            let after = COMPARED.load(Ordering::Relaxed);
            finished.recv().expect("the writer panicked");
            if after > before {
                passed.push(after - before);
            }
        }
        drop(go);
        writer.join().unwrap();
        passed.sort_unstable();
        (passed, round, ui_tx.shared.gave_up.load(Ordering::Relaxed))
    }

    static COMPARED: AtomicUsize = AtomicUsize::new(0);

    /// A row whose `==` counts in [`COMPARED`].
    #[derive(Clone, Copy, Debug)]
    struct Counted(u64);

    impl PartialEq for Counted {
        fn eq(&self, other: &Self) -> bool {
            COMPARED.fetch_add(1, Ordering::Relaxed);
            self.0 == other.0
        }
    }

    /// The UI ends' blocking locks beside one writer that pages without a
    /// break: the writer stands aside while `assign`, the slots' `get` or a
    /// `nudge` waits, and lets the lock go within [`LOOK`] pairs of the page
    /// in hand, so about [`LOOK`] pairs pass, not the page nor the whole
    /// bulk write (the lock alone is not fair, and lets a writer take it
    /// back page after page). Counted, not timed; each call is made while
    /// the writer compares, and the median of 21 that met it is read, so one
    /// preempted between its two counts does not decide.
    #[test]
    fn a_ui_call_beside_a_paging_writer_waits_a_part_or_two() {
        let check = |call: &str, (passed, rounds, _): (Vec<usize>, usize, usize)| {
            let median = passed.get(passed.len() / 2).copied();
            assert!(
                passed.len() == 21 && median.is_some_and(|median| median <= 2 * LOOK),
                "{call}: median {median:?} pairs of {} calls that met the writer, in {rounds} \
                 rounds: {passed:?}",
                passed.len()
            );
        };
        check(
            "assign",
            pairs_past_a_paging_writer(|slots, _, two, i| {
                slots.assign(&[(0, two[i % 2])], |_, _| {}).unwrap();
            }),
        );
        check(
            "get",
            pairs_past_a_paging_writer(|slots, _, two, i| {
                assert!(slots.get(two[i % 2]).is_some());
            }),
        );
        check(
            "nudge",
            pairs_past_a_paging_writer(|_, tx, _, _| tx.nudge()),
        );
    }

    /// `update_ui` waits as a UI end, as `nudge` does: beside one writer
    /// that pages without a break, about [`LOOK`] pairs pass while it
    /// waits, not the rest of the page in hand (a single-row call's lock
    /// would wait for that). Counted as
    /// [`a_ui_call_beside_a_paging_writer_waits_a_part_or_two`] is; the
    /// check refuses, so the call compares no row itself and every pair
    /// counted is the writer's.
    #[test]
    fn update_ui_waits_as_a_ui_end() {
        let (passed, rounds, _) = pairs_past_a_paging_writer(|_, tx, two, i| {
            assert_eq!(tx.update_ui(two[i % 2], |_| None), Err(RowError::Refused));
        });
        let median = passed.get(passed.len() / 2).copied();
        assert!(
            passed.len() == 21 && median.is_some_and(|median| median <= 2 * LOOK),
            "median {median:?} pairs of {} calls that met the writer, in {rounds} rounds: \
             {passed:?}",
            passed.len()
        );
    }

    /// `update_ui` beside a writer that extends 16 pages of 1,024 rows,
    /// removes them and frees them as the worker, back to back: of 10,000
    /// calls that met a hold, at least 99.9 % waited for at most [`LOOK`]
    /// rows or keys, summed over every hold that handled any while the
    /// call was counted in. Counted, not timed. Each call is made once a
    /// hold has ended since the last, so the writer is running, not
    /// standing aside for the calls; a call that met no hold counts
    /// nothing, and a lock that never counted the call in meets none (the
    /// count of calls that met one is its control).
    #[test]
    fn update_ui_beside_an_extending_writer_waits_a_part() {
        const KEYS: usize = 16 * PAGE;
        const CALLS: usize = 10_000;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, KEYS as u32 + 1, 2);
        let key = tx.insert((0, 0)).unwrap();
        let shared = Arc::clone(&tx.shared);
        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let (tx, stop) = (tx.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                let rows = vec![(1, 1); KEYS];
                let mut keys = Vec::with_capacity(KEYS);
                while !stop.load(Ordering::Relaxed) {
                    keys.clear();
                    tx.extend(&rows, &mut keys).unwrap();
                    tx.remove_all(&keys).unwrap();
                    worker.take(|_, _| {});
                    worker.free(&keys).unwrap();
                }
            })
        };
        let (mut met, mut calls, mut over) = (0, 0, Vec::new());
        while met < CALLS && calls < 10 * CALLS {
            let ended = shared.parts_ended.load(Ordering::Acquire);
            while shared.parts_ended.load(Ordering::Acquire) == ended && !writer.is_finished() {
                std::hint::spin_loop();
            }
            shared.rows_waited.store(0, Ordering::Relaxed);
            calls += 1;
            tx.update_ui(key, |&(k, n)| Some((k, n + 1))).unwrap();
            let waited = shared.rows_waited.load(Ordering::Relaxed);
            if waited > 0 {
                met += 1;
                if waited > LOOK {
                    over.push(waited);
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        assert!(
            met == CALLS && over.len() <= CALLS / 1_000,
            "{met} of {calls} calls met a hold; {} waited past {LOOK} rows: {over:?}",
            over.len()
        );
    }

    /// A single-row write beside one writer that pages without a break:
    /// the writer stands aside between two pages while the write waits for
    /// the lock, so the write waits for the page in hand (and at most one
    /// more, from a writer past its check as the count rose), not the
    /// whole bulk write. Counted, not timed, as
    /// [`a_ui_call_beside_a_paging_writer_waits_a_part_or_two`]: the
    /// median of 21 calls that met the writer is within two pages, and the
    /// third quartile within three (one more where the writer's yields ran
    /// out before the write ran: the give-ups are printed).
    #[test]
    fn a_single_write_waits_for_a_page_at_most() {
        let (passed, rounds, gave_up) = pairs_past_a_paging_writer(|_, tx, two, i| {
            tx.upsert(two[i % 2], Counted(u64::MAX)).unwrap();
        });
        eprintln!(
            "single writes past a paging writer, in {rounds} rounds, {gave_up} asides gave up: \
             {passed:?} pairs"
        );
        let median = passed.get(passed.len() / 2).copied();
        let third = passed.get(passed.len() * 3 / 4).copied();
        assert!(
            passed.len() == 21
                && median.is_some_and(|median| median <= 2 * PAGE)
                && third.is_some_and(|third| third <= 3 * PAGE),
            "median {median:?}, third quartile {third:?} pairs of {} single writes that met the \
             writer, in {rounds} rounds: {passed:?}",
            passed.len()
        );
    }

    /// The first shown write of an `upsert_all` since a drain ends its page
    /// there: the window's wake leaves once that row is written, before the
    /// page's later rows are compared, and a later shown write in the same
    /// call (the table marked) ends nothing. So two pages of rows with a
    /// shown key in the first make three holds, whether one key is shown or
    /// two; with none, two. The rest of the call is written after the wake.
    #[test]
    fn a_shown_write_ends_its_page_and_wakes_at_once() {
        /// Each `==` a write runs.
        static TALLIED: AtomicUsize = AtomicUsize::new(0);
        #[derive(Clone, Copy, Debug)]
        struct Tallied(u64);
        impl PartialEq for Tallied {
            fn eq(&self, other: &Self) -> bool {
                TALLIED.fetch_add(1, Ordering::Relaxed);
                self.0 == other.0
            }
        }
        const KEYS: u32 = 2 * PAGE as u32;
        for shown_at in [&[3][..], &[3, 500][..], &[][..]] {
            let at_wake = Arc::new(AtomicUsize::new(usize::MAX));
            let changes = {
                let at_wake = Arc::clone(&at_wake);
                Changes::new(8, move || {
                    at_wake.store(TALLIED.load(Ordering::Relaxed), Ordering::Relaxed);
                })
            };
            let RowTable {
                tx,
                feed: _feed,
                mut slots,
                worker: _worker,
            } = RowTable::<Tallied>::new(&changes, Capacity::new(KEYS, KEYS), 2);
            let mut keys = Vec::new();
            tx.extend(&vec![Tallied(0); KEYS as usize], &mut keys)
                .unwrap();
            let pairs: Vec<(u32, u32)> = shown_at
                .iter()
                .enumerate()
                .map(|(slot, &at)| (slot as u32, keys[at]))
                .collect();
            slots.assign(&pairs, |_, _| {}).unwrap();
            changes.take(|_| {});
            at_wake.store(usize::MAX, Ordering::Relaxed);
            let holds = tx.shared.parts_ended.load(Ordering::Acquire);
            let from = TALLIED.load(Ordering::Relaxed);
            let rows: Vec<(u32, Tallied)> = keys.iter().map(|&key| (key, Tallied(1))).collect();
            tx.upsert_all(&rows).unwrap();
            let holds = tx.shared.parts_ended.load(Ordering::Acquire) - holds;
            let woke = at_wake.load(Ordering::Relaxed);
            assert!(
                keys.iter()
                    .all(|&key| tx.get(key).is_some_and(|row| row.0 == 1)),
                "shown at {shown_at:?}: every row written"
            );
            if shown_at.is_empty() {
                assert_eq!((holds, woke), (2, usize::MAX), "no shown key");
            } else {
                assert_eq!(holds, 3, "shown at {shown_at:?}: holds");
                assert_eq!(
                    woke - from,
                    shown_at[0] + 1,
                    "shown at {shown_at:?}: rows compared when the wake left"
                );
            }
        }
    }

    /// The yields of the asides that ended at a hand-off, by powers of two
    /// (`[0]` none, `[1]` one, `[2]` 2-3, ...), printed with the last
    /// bucket's top: the measurements set [`SINGLE_ASIDE`] from its tail.
    fn handoff_yields<R: Copy + PartialEq + Send + 'static>(tx: &RowTableTx<R>) -> String {
        let counts: Vec<usize> = tx
            .shared
            .handoff_yields
            .iter()
            .map(|count| count.load(Ordering::Relaxed))
            .collect();
        let last = counts.iter().rposition(|&count| count > 0).unwrap_or(0);
        format!(
            "hand-offs by yields (0, 1, 2-3, 4-7, ...) {:?}, the most under {}",
            &counts[..=last],
            1_u64 << last
        )
    }

    /// A page's or batch's aside for single-row writes ends at the first
    /// hand-off: with the single-row count held up by hand and another
    /// thread telling of served single writes back to back, an extend of
    /// three pages and the worker's take of them end, and their asides end
    /// at hand-offs.
    #[test]
    fn a_page_stands_aside_for_one_hand_off() {
        const ROWS: u32 = 3 * PAGE as u32;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, ROWS, 2);
        tx.shared.single_waiting.fetch_add(1, Ordering::Release);
        let stop = Arc::new(AtomicBool::new(false));
        let serving = {
            let (tx, stop) = (tx.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    tx.shared.single_served.fetch_add(1, Ordering::Release);
                    std::hint::spin_loop();
                }
            })
        };
        let (done, ended) = std::sync::mpsc::channel();
        let loader = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let rows: Vec<Row> = (0..ROWS).map(|k| (k, 1)).collect();
                tx.extend(&rows, &mut Vec::new()).unwrap();
                done.send(worker.take(|_, _| {})).unwrap();
            })
        };
        let taken = ended
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the extend and the take did not end in 10 s");
        stop.store(true, Ordering::Relaxed);
        serving.join().unwrap();
        tx.shared.single_waiting.fetch_sub(1, Ordering::Release);
        loader.join().unwrap();
        let handed_off = tx.shared.handed_off.load(Ordering::Relaxed);
        assert_eq!(taken, ROWS as usize);
        assert!(handed_off >= 1, "no aside ended at a hand-off");
    }

    /// A bulk holder's aside ends at a counted single-row call's hand-off
    /// only once that call holds the lock, not when it counts in: with the
    /// count held up by hand, an extend stands aside, its aside unbounded
    /// (`aside_unbounded`: on a loaded machine its yields or its wall could
    /// end it before the hand-off); the test holds the table's lock and
    /// starts an `upsert`, which counts in and blocks. While the test holds
    /// the lock, the aside looks at `single_served` `LOOKS` (16) more times
    /// after the count-in and sees no hand-off; once the test lets go, the
    /// upsert's hand-off ends the aside. Each step waits on the last (no
    /// timed trials), so a loaded machine slows the test and cannot fail it.
    /// (A hand-off moved at the count-in still passes if its writer is off
    /// its core between the two for all 16 looks: two adjacent steps.)
    #[test]
    fn a_hand_off_waits_for_the_counted_call_to_hold_the_lock() {
        /// The aside's looks after the count-in that must see no hand-off,
        /// a yield apart.
        const LOOKS: usize = 16;
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !done() {
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(10),
                    "{what} took 10 s"
                );
                std::hint::spin_loop();
            }
        };
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            worker: _worker,
            ..
        } = table(&changes, PAGE as u32 + 1, 2);
        let single = tx.insert((0, 0)).unwrap();
        tx.shared.aside_unbounded.store(true, Ordering::Relaxed);
        // Counted out as it drops, a failed assert's unwinding included, so
        // no unbounded aside outlives the test.
        let count = Waiting::count_in(&tx.shared.single_waiting);
        let held = tx.shared.lock_now();
        let loader = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let rows: Vec<Row> = (0..PAGE as u32).map(|k| (k, 1)).collect();
                tx.extend(&rows, &mut Vec::new()).unwrap();
            })
        };
        wait_for("the extend's aside", &|| {
            tx.shared.aside_looks.load(Ordering::Acquire) > 0
        });
        let writer = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                tx.upsert(single, (0, 1)).unwrap();
            })
        };
        wait_for("the upsert's count-in", &|| {
            tx.shared.counted_in.load(Ordering::Relaxed) > 0
        });
        let handed = || tx.shared.handed_off.load(Ordering::Relaxed);
        let looks = tx.shared.aside_looks.load(Ordering::Acquire);
        wait_for("the aside's looks after the count-in", &|| {
            tx.shared.aside_looks.load(Ordering::Acquire) >= looks + LOOKS || handed() > 0
        });
        assert_eq!(
            handed(),
            0,
            "a hand-off before the counted call held the lock"
        );
        drop(held);
        wait_for("the upsert's hand-off", &|| handed() > 0);
        drop(count);
        writer.join().unwrap();
        loader.join().unwrap();
        assert_eq!(handed(), 1, "the aside ended at the upsert's hand-off");
    }

    /// A single-row write whose `try_lock` wins while another is counted in
    /// is a hand-off: with the lock free and the single-row count held up
    /// by hand, an upsert moves `single_served`, which ends a bulk aside;
    /// with the count at zero it does not.
    #[test]
    fn a_try_lock_winner_is_a_hand_off() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            worker: _worker,
            ..
        } = table(&changes, 2, 2);
        let key = tx.insert((0, 0)).unwrap();
        let served = || tx.shared.single_served.load(Ordering::Acquire);
        let before = served();
        tx.upsert(key, (0, 1)).unwrap();
        assert_eq!(served(), before, "a hand-off with no write counted in");
        tx.shared.single_waiting.fetch_add(1, Ordering::Release);
        tx.upsert(key, (0, 2)).unwrap();
        tx.shared.single_waiting.fetch_sub(1, Ordering::Release);
        assert_eq!(
            served(),
            before + 1,
            "a try_lock winner beside a counted write is no hand-off"
        );
    }

    /// The bounds on a page's or batch's aside for single-row writes: with
    /// the single-row count held up by hand (a write that waits and never
    /// gets the lock, so none is served), an extend of three pages and the
    /// worker's take of them end, each page's aside having ended at
    /// [`SINGLE_ASIDE`] yields or at [`SINGLE_ASIDE_WALL`], whichever came
    /// first.
    #[test]
    fn a_page_gives_up_its_aside_to_a_count_that_stays_up() {
        const ROWS: u32 = 3 * PAGE as u32;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, ROWS, 2);
        tx.shared.single_waiting.fetch_add(1, Ordering::Release);
        let (done, ended) = std::sync::mpsc::channel();
        let loader = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let rows: Vec<Row> = (0..ROWS).map(|k| (k, 1)).collect();
                tx.extend(&rows, &mut Vec::new()).unwrap();
                done.send(worker.take(|_, _| {})).unwrap();
            })
        };
        let taken = ended
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the extend and the take did not end in 10 s beside a count that stays up");
        tx.shared.single_waiting.fetch_sub(1, Ordering::Release);
        loader.join().unwrap();
        let (gave_up, timed_out, handed_off) = (
            tx.shared.gave_up.load(Ordering::Relaxed),
            tx.shared.timed_out.load(Ordering::Relaxed),
            tx.shared.handed_off.load(Ordering::Relaxed),
        );
        assert_eq!(taken, ROWS as usize);
        assert!(
            gave_up + timed_out >= 3,
            "{gave_up} asides gave up, {timed_out} timed out"
        );
        assert_eq!(handed_off, 0, "a hand-off with none served");
    }

    /// The time bound on the same asides when each yield is slow (100 µs,
    /// as a yield on a loaded machine that gives the core away): each
    /// aside ends at [`SINGLE_ASIDE_WALL`], a few yields in, not after
    /// [`SINGLE_ASIDE`] of them (about 50 ms each at this speed).
    #[test]
    fn an_aside_ends_at_its_time_bound_when_yields_are_slow() {
        const ROWS: u32 = 3 * PAGE as u32;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, ROWS, 2);
        tx.shared.slow_yields.store(100, Ordering::Relaxed);
        tx.shared.single_waiting.fetch_add(1, Ordering::Release);
        let (done, ended) = std::sync::mpsc::channel();
        let loader = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let rows: Vec<Row> = (0..ROWS).map(|k| (k, 1)).collect();
                tx.extend(&rows, &mut Vec::new()).unwrap();
                done.send(worker.take(|_, _| {})).unwrap();
            })
        };
        let taken = ended
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the extend and the take did not end in 10 s beside a count that stays up");
        tx.shared.single_waiting.fetch_sub(1, Ordering::Release);
        loader.join().unwrap();
        let (gave_up, timed_out) = (
            tx.shared.gave_up.load(Ordering::Relaxed),
            tx.shared.timed_out.load(Ordering::Relaxed),
        );
        assert_eq!(taken, ROWS as usize);
        assert!(timed_out >= 3, "{timed_out} asides timed out");
        assert_eq!(
            gave_up, 0,
            "an aside ran out of yields before its time bound"
        );
    }

    /// `count` single-row writers that write back to back, beside an
    /// extend of 100,000 rows and then the worker's take of them: the
    /// extend and the take end. One single writer blocked on the lock
    /// keeps the count up while another takes the lock again and again,
    /// so a page or batch that stood aside for as long as the count stayed
    /// up would wait as long as the writers write; it stands aside until
    /// some single write gets the lock (or to its bounds at most), then
    /// takes its turn. Sampled, so it prints the time, its hand-offs, its
    /// give-ups and time-outs; [`a_page_stands_aside_for_one_hand_off`]
    /// and [`a_page_gives_up_its_aside_to_a_count_that_stays_up`] are the
    /// arranged checks.
    fn single_writers_beside_a_load(count: u32) {
        const ROWS: u32 = 100_000;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, ROWS + count, 2);
        let singles: Vec<u32> = (0..count).map(|k| tx.insert((k, 0)).unwrap()).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let writers: Vec<_> = singles
            .iter()
            .map(|&key| {
                let (tx, stop) = (tx.clone(), Arc::clone(&stop));
                std::thread::spawn(move || {
                    let mut value = 0;
                    while !stop.load(Ordering::Relaxed) {
                        value += 1;
                        tx.upsert(key, (key, value)).unwrap();
                    }
                    value
                })
            })
            .collect();
        let (done, ended) = std::sync::mpsc::channel();
        let loader = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let start = std::time::Instant::now();
                let rows: Vec<Row> = (0..ROWS).map(|k| (k, 1)).collect();
                tx.extend(&rows, &mut Vec::new()).unwrap();
                let taken = worker.take(|_, _| {});
                done.send(start.elapsed()).unwrap();
                taken
            })
        };
        let took = ended.recv_timeout(std::time::Duration::from_secs(20));
        stop.store(true, Ordering::Relaxed);
        let taken = loader.join().unwrap();
        let counts: Vec<u64> = writers.into_iter().map(|w| w.join().unwrap()).collect();
        let (gave_up, timed_out, handed_off) = (
            tx.shared.gave_up.load(Ordering::Relaxed),
            tx.shared.timed_out.load(Ordering::Relaxed),
            tx.shared.handed_off.load(Ordering::Relaxed),
        );
        eprintln!(
            "load and take beside {count} single writers: {took:?}, {counts:?} writes, \
             {handed_off} asides ended at a hand-off, {gave_up} gave up, {timed_out} timed \
             out; {}",
            handoff_yields(&tx)
        );
        let took = took.expect("the load and take did not end in 20 s beside the single writers");
        assert!(taken >= ROWS as usize, "took {taken}");
        assert!(counts.iter().all(|&count| count > 0), "{counts:?}");
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    }

    /// Two single-row writers beside a load ([`single_writers_beside_a_load`]).
    #[test]
    fn two_single_writers_cannot_stall_a_load_or_the_worker() {
        single_writers_beside_a_load(2);
    }

    /// Four single-row writers beside a load: with more writers, a counted
    /// write can lose the lock to `try_lock` winners more than once
    /// ([`single_writers_beside_a_load`]).
    #[test]
    fn four_single_writers_cannot_stall_a_load_or_the_worker() {
        single_writers_beside_a_load(4);
    }

    /// A single-row write's wait beside a writer that pages `upsert_all`
    /// over 1,000,000 rows of 128 bytes back to back (both at utility QoS):
    /// 20,000 upserts of one key from a third thread, 2 ms apart, with how
    /// many found the lock held and how many asides gave up. Measured, not
    /// bounded (opt-in, in release): `cargo test --release -p kui-core
    /// --lib -- --ignored --nocapture --exact
    /// cells::row_table::tests::a_single_write_beside_a_bulk_writer`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "a measurement: run alone, in release, with --ignored --nocapture"]
    fn a_single_write_beside_a_bulk_writer() {
        const ROWS: u32 = 1_000_000;
        measure::refuse_a_debug_build();
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            slots: _slots,
            worker: _worker,
        } = RowTable::<[u64; 16]>::new(&changes, Capacity::new(ROWS, ROWS), 4);
        let mut keys = Vec::new();
        tx.extend(&vec![[0; 16]; ROWS as usize], &mut keys).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let bulk = {
            let (stop, tx, keys) = (Arc::clone(&stop), tx.clone(), keys.clone());
            std::thread::spawn(move || {
                measure::set_qos(measure::UTILITY);
                let mut pairs = Vec::with_capacity(keys.len());
                let mut pass = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    pass += 1;
                    pairs.clear();
                    pairs.extend(keys.iter().map(|&key| (key, [pass; 16])));
                    tx.upsert_all(&pairs).unwrap();
                }
            })
        };
        measure::set_qos(measure::UTILITY);
        let (base, current) = measure::priority(measure::this_thread());
        println!(
            "a single write beside a bulk writer (utility QoS): base/current priority \
             {base}/{current}, load {:.1}",
            measure::load()
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        let (counted_before, gave_up_before, timed_out_before, handed_off_before) = (
            tx.shared.counted_in.load(Ordering::Relaxed),
            tx.shared.gave_up.load(Ordering::Relaxed),
            tx.shared.timed_out.load(Ordering::Relaxed),
            tx.shared.handed_off.load(Ordering::Relaxed),
        );
        let mut waits = Vec::with_capacity(20_000);
        for call in 0..20_000_u64 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            let start = std::time::Instant::now();
            tx.upsert(keys[7], [call; 16]).unwrap();
            waits.push(start.elapsed());
        }
        let counted_in = tx.shared.counted_in.load(Ordering::Relaxed) - counted_before;
        let gave_up = tx.shared.gave_up.load(Ordering::Relaxed) - gave_up_before;
        let timed_out = tx.shared.timed_out.load(Ordering::Relaxed) - timed_out_before;
        let handed_off = tx.shared.handed_off.load(Ordering::Relaxed) - handed_off_before;
        stop.store(true, Ordering::Relaxed);
        bulk.join().unwrap();
        waits.sort_unstable();
        let at = |per_mille: usize| waits[(waits.len() * per_mille / 1_000).min(waits.len() - 1)];
        println!(
            "  upsert beside upsert_all over {ROWS} rows: p50 {:?}, p99 {:?}, p99.9 {:?}, max \
             {:?} ({} calls); {counted_in} found the lock held, {handed_off} asides ended at \
             a hand-off, {gave_up} gave up, {timed_out} timed out; {}",
            at(500),
            at(990),
            at(999),
            waits[waits.len() - 1],
            waits.len(),
            handoff_yields(&tx)
        );
    }

    /// The time from a shown write's first mark since a drain to the
    /// window's wake, beside 12 spinners at default QoS: a writer at
    /// utility QoS pages `upsert_all` over 100,000 rows of 128 bytes in a
    /// scattered order, back to back, 48 of them shown, while the UI thread
    /// (the test's, at user-interactive QoS: run the release test binary
    /// under `tools/at-owner-priority.sh` for the owner's priority, base 47)
    /// drains every 2 ms, so each drain
    /// lets one shown write mark again. Prints the lags' spread and every
    /// thread's priority at the start and the end, and fails as INVALID
    /// unless the UI thread's base priority is 47, the writer's below 31 and
    /// each spinner's 31, the same at the end. Measured, not bounded (opt-in,
    /// in release): `at-owner-priority.sh <the release lib test binary>
    /// --ignored --nocapture --test-threads=1 --exact
    /// cells::row_table::tests::a_shown_write_wakes_the_window_beside_spinners`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "a measurement: run alone, in release, with --ignored --nocapture"]
    #[allow(clippy::too_many_lines)]
    fn a_shown_write_wakes_the_window_beside_spinners() {
        const ROWS: u32 = 100_000;
        const SPINNERS: usize = 12;
        const DRAINS: usize = 10_000;
        measure::refuse_a_debug_build();
        let (changes, _) = counted();
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<[u64; 16]>::new(&changes, Capacity::new(ROWS, ROWS), 64);
        let mut keys = Vec::new();
        tx.extend(&vec![[0; 16]; ROWS as usize], &mut keys).unwrap();
        let spacing = ROWS / 48;
        let shown: Vec<(u32, u32)> = (0..48)
            .map(|slot| (slot, keys[(slot * spacing) as usize]))
            .collect();
        slots.assign(&shown, |_, _| {}).unwrap();
        assert!(
            tx.shared
                .mark_lags
                .set(MarkLags::with_room(2 * DRAINS))
                .is_ok(),
            "one measurement a table"
        );
        let mut order = keys.clone();
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        for at in (1..order.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            order.swap(at, usize::try_from(seed % (at as u64 + 1)).unwrap());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (ports, port) = std::sync::mpsc::channel();
        let spinners: Vec<_> = (0..SPINNERS)
            .map(|_| {
                let (stop, port) = (Arc::clone(&stop), ports.clone());
                std::thread::spawn(move || {
                    measure::set_qos(measure::DEFAULT);
                    port.send(measure::this_thread()).unwrap();
                    while !stop.load(Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        drop(ports);
        let (writer_ports, writer_port) = std::sync::mpsc::channel();
        let writer = {
            let (stop, tx) = (Arc::clone(&stop), tx.clone());
            std::thread::spawn(move || {
                measure::set_qos(measure::UTILITY);
                writer_ports.send(measure::this_thread()).unwrap();
                let mut pairs = Vec::with_capacity(order.len());
                let mut pass = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    pass += 1;
                    pairs.clear();
                    pairs.extend(order.iter().map(|&key| (key, [pass; 16])));
                    tx.upsert_all(&pairs).unwrap();
                }
                pass
            })
        };
        let threads: Vec<u32> = (0..SPINNERS).map(|_| port.recv().unwrap()).collect();
        let writer_thread = writer_port.recv().unwrap();
        measure::set_qos(measure::INTERACTIVE);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let ui = measure::this_thread();
        let at_start: Vec<(i32, i32)> = threads.iter().map(|&t| measure::priority(t)).collect();
        let (ui_start, writer_start) = (measure::priority(ui), measure::priority(writer_thread));
        println!(
            "a shown write's wake beside {SPINNERS} spinners: release build, load {:.1}; UI \
             thread base/current {ui_start:?}, the writer (utility QoS) {writer_start:?}, \
             spinners {at_start:?}",
            measure::load()
        );
        for _ in 0..DRAINS {
            std::thread::sleep(std::time::Duration::from_millis(2));
            feed.drain(Budget::UNLIMITED, |_, _| {});
        }
        let at_end: Vec<(i32, i32)> = threads.iter().map(|&t| measure::priority(t)).collect();
        let (ui_end, writer_end) = (measure::priority(ui), measure::priority(writer_thread));
        stop.store(true, Ordering::Relaxed);
        let passes = writer.join().unwrap();
        for spinner in spinners {
            spinner.join().unwrap();
        }
        let mut lags = tx
            .shared
            .mark_lags
            .get()
            .unwrap()
            .lags
            .lock()
            .unwrap()
            .clone();
        lags.sort_unstable();
        let at = |per_mille: usize| lags[(lags.len() * per_mille / 1_000).min(lags.len() - 1)];
        println!(
            "  at the end (load {:.1}): UI thread {ui_end:?}, the writer {writer_end:?}, \
             spinners {at_end:?}; the writer's passes {passes}",
            measure::load()
        );
        assert!(lags.len() >= DRAINS / 4, "{} wakes", lags.len());
        println!(
            "  publish to wake over {ROWS} rows: p50 {:?}, p99 {:?}, p99.9 {:?}, max {:?} ({} \
             wakes)",
            at(500),
            at(990),
            at(999),
            lags[lags.len() - 1],
            lags.len()
        );
        let valid = ui_start.0 == 47
            && ui_end.0 == 47
            && writer_start.0 < 31
            && writer_end.0 == writer_start.0
            && at_start
                .iter()
                .chain(&at_end)
                .all(|spinner| spinner.0 == 31);
        println!(
            "a shown write's wake: {}",
            if valid {
                "VALID"
            } else {
                "INVALID (priorities)"
            }
        );
        assert!(valid, "INVALID: run under at-owner-priority.sh");
    }

    /// The steps of the cycle the pager in [`holds_while_a_ui_end_waits`]
    /// runs over 16 pages of keys, in order: they make the keys live,
    /// rewrite, remove, take and free them. The step named is the one a UI
    /// end waits beside.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Paging {
        /// `extend` by 16 pages into the free keys.
        Extend,
        /// `upsert_all` over every key.
        UpsertAll,
        /// `remove_all` over every key, then over each again (skipped).
        RemoveAll,
        /// The worker's take of the removals.
        Take,
        /// The worker's free of every key, then of each again (skipped).
        Free,
    }

    const CYCLE: [Paging; 5] = [
        Paging::Extend,
        Paging::UpsertAll,
        Paging::RemoveAll,
        Paging::Take,
        Paging::Free,
    ];

    /// The rows or keys a hold of `paging` handled while a UI end waited,
    /// for 4 rounds that landed one, and the rounds it took (at most 40).
    /// Each round the pager runs the cycle's steps before `paging`, then
    /// `paging` alone. Once one of its holds has ended, the test counts a
    /// UI end in by hand, so the pager stands aside and the test takes the
    /// lock (the pager would win it back between two holds), then counts
    /// it out and waits until the pager is past its standing aside, on its
    /// way to the lock. The test counts a UI end in again, lets the lock
    /// go, and counts it out once the pager's hold has ended. Then the
    /// pager runs the cycle's other steps. A round lands nothing only if
    /// `paging` ended before the test took the lock. Each step checks its
    /// own results: the skips counted, each removal taken once.
    fn holds_while_a_ui_end_waits(paging: Paging) -> (Vec<usize>, usize) {
        const KEYS: usize = 16 * PAGE;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = table(&changes, KEYS as u32, 2);
        let shared = Arc::clone(&tx.shared);
        // The steps before `paging`, it alone, or the steps after it.
        let (go, rounds) = std::sync::mpsc::channel::<std::cmp::Ordering>();
        let (done, finished) = std::sync::mpsc::channel();
        let pager = std::thread::spawn(move || {
            let rows = vec![(0, 0); KEYS];
            let (mut keys, mut twice) = (Vec::with_capacity(KEYS), Vec::new());
            let mut value = 0;
            for steps in rounds {
                for step in CYCLE {
                    if step.cmp(&paging) != steps {
                        continue;
                    }
                    match step {
                        Paging::Extend => {
                            keys.clear();
                            tx.extend(&rows, &mut keys).unwrap();
                            twice = [&keys[..], &keys[..]].concat();
                        }
                        Paging::UpsertAll => {
                            value += 1;
                            let pairs: Vec<_> = keys.iter().map(|&k| (k, (k, value))).collect();
                            tx.upsert_all(&pairs).unwrap();
                        }
                        Paging::RemoveAll => {
                            assert_eq!(tx.remove_all(&twice), Err(RowError::Skipped(KEYS as u32)))
                        }
                        Paging::Take => {
                            let mut removals = 0;
                            let taken =
                                worker.take(|_, row| removals += usize::from(row.is_none()));
                            assert_eq!((taken, removals), (KEYS, KEYS), "each taken once");
                        }
                        Paging::Free => {
                            assert_eq!(worker.free(&twice), Err(RowError::Skipped(KEYS as u32)))
                        }
                    }
                }
                done.send(()).unwrap();
            }
        });
        let (mut landed, mut round) = (Vec::new(), 0);
        while landed.len() < 4 && round < 40 {
            round += 1;
            go.send(std::cmp::Ordering::Less).unwrap();
            finished.recv().expect("the pager panicked");
            let ended = shared.parts_ended.load(Ordering::Acquire);
            go.send(std::cmp::Ordering::Equal).unwrap();
            while shared.parts_ended.load(Ordering::Acquire) == ended && !pager.is_finished() {
                std::hint::spin_loop();
            }
            shared.ui_waiting.fetch_add(1, Ordering::Release);
            let table = shared.lock_now();
            shared.ui_waiting.fetch_sub(1, Ordering::Release);
            // The hold the first count ended counts nothing here.
            shared.longest_waited.store(0, Ordering::Relaxed);
            let since = std::time::Instant::now();
            while shared.past_aside.load(Ordering::Acquire) == 0
                && since.elapsed() < std::time::Duration::from_millis(200)
            {
                std::hint::spin_loop();
            }
            let ended = shared.parts_ended.load(Ordering::Acquire);
            shared.ui_waiting.fetch_add(1, Ordering::Release);
            drop(table);
            // Counted out once the pager's hold has ended (a pager stalled
            // for 10 s lands nothing this round, rather than a hold that
            // ran on with no one counted in).
            let since = std::time::Instant::now();
            let mut in_time = true;
            while shared.parts_ended.load(Ordering::Acquire) == ended {
                if since.elapsed() > std::time::Duration::from_secs(10) {
                    in_time = false;
                    break;
                }
                std::thread::yield_now();
            }
            shared.ui_waiting.fetch_sub(1, Ordering::Release);
            finished.recv().expect("the pager panicked");
            let held = shared.longest_waited.load(Ordering::Relaxed);
            if held > 0 && in_time {
                landed.push(held);
            }
            go.send(std::cmp::Ordering::Greater).unwrap();
            finished.recv().expect("the pager panicked");
        }
        drop(go);
        pager.join().unwrap();
        (landed, round)
    }

    /// While a UI end waits for the lock, a writer's page and the worker's
    /// batch let it go within [`LOOK`] rows or keys ([`Part`]): a hold that
    /// starts with a UI end counted in handles exactly [`LOOK`], not its
    /// page (1,024) or batch (256), whichever call it is. Counted, not
    /// timed, and the landing is arranged, not sampled
    /// ([`holds_while_a_ui_end_waits`]); the bound is its own positive
    /// control (a hold that let nothing through would read 0).
    #[test]
    fn a_page_or_batch_lets_the_lock_go_for_a_waiting_ui_end() {
        for paging in CYCLE {
            let (landed, rounds) = holds_while_a_ui_end_waits(paging);
            assert!(
                landed.len() == 4 && landed.iter().all(|&held| held == LOOK),
                "{paging:?}: holds handled {landed:?} rows or keys while a UI end waited \
                 ({rounds} rounds)"
            );
        }
    }

    /// A single insert between two pages of an extend finds the spare the
    /// page before made ahead: neither the insert nor the extend's next
    /// pages grow the table or take a cold chunk under the lock, without a
    /// hint (allocations) or with one (cold chunks). The first page fills
    /// the first chunk, so the insert starts the second.
    #[test]
    fn an_insert_between_two_pages_of_an_extend_grows_nothing_under_the_lock() {
        for hint in [0, 4 * CHUNK] {
            let (changes, _) = counted();
            let RowTable {
                tx,
                feed: _feed,
                worker: _worker,
                ..
            } = RowTable::<Row>::new(&changes, Capacity::new(4 * CHUNK, hint), 2);
            let gate = Arc::new(pause::Gate::default());
            let writer = {
                let (tx, gate) = (tx.clone(), Arc::clone(&gate));
                std::thread::spawn(move || {
                    pause::arm(gate);
                    let mut keys = Vec::new();
                    tx.extend(&vec![(0, 0); 3 * PAGE], &mut keys).unwrap();
                    keys.len()
                })
            };
            gate.wait_inside();
            assert_eq!(tx.insert((1, 1)), Ok(CHUNK), "hint {hint}");
            gate.open();
            assert_eq!(writer.join().unwrap(), 3 * PAGE);
            let table = tx.shared.lock_now();
            assert_eq!(
                (table.grown_under_lock, table.cold_under_lock),
                (0, 0),
                "hint {hint}: chunks grown and cold chunks taken under the lock"
            );
        }
    }

    /// A close partway through `upsert_all` or `remove_all`, by the feed's
    /// drop (the close the product makes, counted in like a UI end): the
    /// call returns `Closed`, the pairs or keys it handled before stay
    /// written or removed (a first run of them, whole parts of 64: the
    /// drop's count stops the page in hand at a part), and none after them
    /// is touched. Tried again if the writer ended first.
    #[test]
    fn a_bulk_write_closed_partway_keeps_what_it_did() {
        const KEYS: u32 = 16 * CHUNK;
        for remove in [false, true] {
            let mut landed = false;
            for _ in 0..10 {
                let (changes, _) = counted();
                let RowTable {
                    tx,
                    feed,
                    worker: _worker,
                    ..
                } = table(&changes, KEYS, 2);
                let mut keys = Vec::new();
                tx.extend(&vec![(0, 0); KEYS as usize], &mut keys).unwrap();
                let shared = Arc::clone(&tx.shared);
                let ended = shared.parts_ended.load(Ordering::Acquire);
                let writer = {
                    let keys = keys.clone();
                    std::thread::spawn(move || {
                        if remove {
                            tx.remove_all(&keys)
                        } else {
                            let pairs: Vec<_> = keys.iter().map(|&k| (k, (k, 1))).collect();
                            tx.upsert_all(&pairs)
                        }
                    })
                };
                while shared.parts_ended.load(Ordering::Acquire) == ended && !writer.is_finished() {
                    std::hint::spin_loop();
                }
                drop(feed);
                let result = writer.join().unwrap();
                if result.is_ok() {
                    continue;
                }
                assert_eq!(result, Err(RowError::Closed));
                let table = shared.lock_now();
                let done = |key: u32| {
                    let entry = table.entry(key).unwrap();
                    if remove {
                        entry.state != State::Live
                    } else {
                        entry.row.1 == 1
                    }
                };
                let handled = keys.iter().take_while(|&&key| done(key)).count();
                assert!(
                    handled > 0 && handled < KEYS as usize && handled.is_multiple_of(LOOK),
                    "remove {remove}: {handled} handled before the close"
                );
                assert!(
                    keys[handled..].iter().all(|&key| !done(key)),
                    "remove {remove}: a key past the close was handled"
                );
                landed = true;
                break;
            }
            assert!(
                landed,
                "remove {remove}: the writer ended before the close, 10 times"
            );
        }
    }

    /// A close between two pages of an `extend`: the call returns `Closed`
    /// with the pages before added, hands out no row after the close, and
    /// gives back its reserved room and the chunks it made for the next
    /// page (to the hint's cold chunks: no chunk allocated, none dropped). The
    /// test takes the lock once a page has ended, so the writer meets the
    /// close at a later page; tried again if the writer ended first.
    #[test]
    fn an_extend_closed_between_pages_gives_its_chunk_back() {
        const PAGES: u32 = 16;
        for _ in 0..10 {
            let (changes, _) = counted();
            let RowTable {
                tx,
                feed: _feed,
                worker: _worker,
                ..
            } = RowTable::<Row>::new(&changes, Capacity::new(PAGES * CHUNK, PAGES * CHUNK), 2);
            let shared = Arc::clone(&tx.shared);
            let ended = shared.parts_ended.load(Ordering::Acquire);
            let writer = std::thread::spawn(move || {
                let mut keys = Vec::new();
                let added = tx.extend(&vec![(0, 0); (PAGES * CHUNK) as usize], &mut keys);
                (added, keys)
            });
            while shared.parts_ended.load(Ordering::Acquire) == ended && !writer.is_finished() {
                std::hint::spin_loop();
            }
            shared.lock_now().closed = true;
            let (added, keys) = writer.join().unwrap();
            if added.is_ok() {
                continue;
            }
            let table = shared.lock_now();
            let chunks = table.chunks.len() + usize::from(table.spare.is_some()) + table.cold.len();
            assert_eq!(
                (added, keys.len() % PAGE, keys.len() as u32 == table.next),
                (Err(RowError::Closed), 0, true),
                "whole pages added before the close"
            );
            assert_eq!(
                (
                    table.reserved,
                    table.handed_closed,
                    chunks,
                    table.grown_under_lock
                ),
                (0, 0, PAGES as usize, 0),
                "reserved, rows handed out after the close, chunks held, grown"
            );
            return;
        }
        panic!("the writer ended before the close, 10 times");
    }

    thread_local! {
        /// Chunks `made` made ready on this thread.
        pub(super) static CHUNKS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// An extend makes the chunks its own rows need, not those of another
    /// extend in progress. The other extend is its reservation alone (64
    /// pages reserved, as between two of its pages), so no thread races.
    /// Three one-row extends from one key short of a chunk: the first fits
    /// its chunk and makes none, the second takes the spare and makes the
    /// next spare, the third fits and makes none.
    #[test]
    fn an_extend_makes_only_its_own_chunks() {
        const PAGES: u32 = 64;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            worker: _worker,
            ..
        } = table(&changes, 8 * PAGES * PAGE as u32, 2);
        let mut keys = Vec::new();
        // One key short of a chunk, so the one-row extends cross into the
        // next chunk and past it.
        tx.extend(&vec![(0, 0); PAGE - 1], &mut keys).unwrap();
        tx.shared.lock_now().reserved += PAGES * PAGE as u32;
        let made: Vec<usize> = (0..3)
            .map(|_| {
                let before = CHUNKS_MADE.with(std::cell::Cell::get);
                tx.extend(&[(0, 1)], &mut keys).unwrap();
                CHUNKS_MADE.with(std::cell::Cell::get) - before
            })
            .collect();
        tx.shared.lock_now().reserved -= PAGES * PAGE as u32;
        assert_eq!(made, [0, 1, 0], "chunks each one-row extend made");
        assert_eq!(tx.grown_under_lock(), 0, "a chunk allocated under the lock");
    }

    /// A large extend makes its storage a page at a time, before each
    /// page's lock: it never holds more than one made chunk at a page's
    /// lock (a 1,024-row page grows into at most one new chunk), so its
    /// first page lands after two chunks at most (its own and the next
    /// page's first), not all of them, and none is made under the lock.
    /// Its key buffer's pages are written a page at a time too (the fault
    /// probe counts the extend's locks).
    #[test]
    fn an_extend_makes_its_storage_a_page_at_a_time() {
        const PAGES: usize = 64;
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            worker: _worker,
            ..
        } = table(&changes, (PAGES * PAGE) as u32 + 1, 2);
        let mut keys = Vec::new();
        // From a key past a chunk's start, so the pages straddle chunks.
        tx.extend(&[(0, 0); 100], &mut keys).unwrap();
        let before = CHUNKS_MADE.with(std::cell::Cell::get);
        tx.extend(&vec![(0, 1); PAGES * PAGE - 100], &mut keys)
            .unwrap();
        let made = CHUNKS_MADE.with(std::cell::Cell::get) - before;
        assert_eq!(keys.len(), PAGES * PAGE);
        assert_eq!(tx.most_fresh(), 1, "chunks held at a page's lock");
        assert!(made <= PAGES + 1, "{made} chunks made");
        assert_eq!(tx.grown_under_lock(), 0, "a chunk allocated under the lock");
    }

    /// A growth that finds no chunk made (an insert that crosses a chunk
    /// before the spare is made again) takes a cold chunk of the hint's
    /// before it allocates under the lock, and the two are counted apart.
    /// The hint's chunks: one became the first spare, one each spare after.
    #[test]
    fn a_growth_with_nothing_made_takes_a_cold_chunk_first() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            worker: _worker,
            ..
        } = RowTable::<Row>::new(&changes, Capacity::new(8 * CHUNK, 4 * CHUNK), 2);
        let counts = || {
            let table = tx.shared.lock_now();
            (
                table.cold_under_lock,
                table.grown_under_lock,
                table.cold.len(),
            )
        };
        assert_eq!(counts(), (0, 0, 3), "cold under the lock, grown, cold");
        for _ in 0..CHUNK {
            tx.insert((0, 0)).unwrap();
        }
        assert_eq!(counts(), (0, 0, 2));
        // No spare: the next crossing finds nothing made.
        drop(tx.shared.lock_now().spare.take());
        tx.insert((0, 0)).unwrap();
        assert_eq!(counts(), (1, 0, 0));
        for _ in 1..CHUNK {
            tx.insert((0, 0)).unwrap();
        }
        drop(tx.shared.lock_now().spare.take());
        tx.insert((0, 0)).unwrap();
        assert_eq!(counts(), (1, 1, 0));
    }

    /// Hold the table's lock on another thread until a UI end counts itself
    /// in to wait for it, or two seconds pass: whether one did. Returns
    /// once the lock is held.
    fn hold_until_a_ui_end_waits(shared: &Arc<Shared<Row>>) -> std::thread::JoinHandle<bool> {
        let (held, now_held) = std::sync::mpsc::channel();
        let shared = Arc::clone(shared);
        let holder = std::thread::spawn(move || {
            let _table = shared.lock_now();
            held.send(()).unwrap();
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(2) {
                if shared.ui_waiting.load(Ordering::Acquire) != 0 {
                    return true;
                }
                std::thread::yield_now();
            }
            false
        });
        now_held.recv().unwrap();
        holder
    }

    /// Each UI end's blocking call ([`RowSlots::assign`], [`RowSlots::get`],
    /// [`RowTableTx::nudge`], the feed's drop) counts itself in before it
    /// waits for the lock, and the worker's batches and its free stand
    /// aside while one is counted in. Held, not timed: a holder sees the
    /// count rise; a raised count keeps the worker's next batch out until
    /// it falls.
    #[test]
    fn the_ui_ends_count_in_and_the_worker_stands_aside() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed,
            mut slots,
            mut worker,
        } = table(&changes, 1_024, 2);
        let rows: Vec<Row> = (0..600).map(|k| (k, 0)).collect();
        tx.extend(&rows, &mut Vec::new()).unwrap();
        // The worker: its first `each` comes between two batches' locks.
        let done = Arc::new(AtomicBool::new(false));
        let mut lowerer = None;
        let taken = worker.take(|_, _| {
            lowerer.get_or_insert_with(|| {
                tx.shared.ui_waiting.fetch_add(1, Ordering::Release);
                let (shared, done) = (Arc::clone(&tx.shared), Arc::clone(&done));
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    let early = done.load(Ordering::Acquire);
                    shared.ui_waiting.fetch_sub(1, Ordering::Release);
                    early
                })
            });
        });
        done.store(true, Ordering::Release);
        assert_eq!(taken, 600);
        let early = lowerer.unwrap().join().unwrap();
        assert!(!early, "the worker's next batch did not stand aside");
        // assign
        let holder = hold_until_a_ui_end_waits(&tx.shared);
        slots.assign(&[(0, 0), (1, 1)], |_, _| {}).unwrap();
        assert!(holder.join().unwrap(), "assign did not count in");
        // The UI thread's read of a row it does not show.
        let holder = hold_until_a_ui_end_waits(&tx.shared);
        assert_eq!(slots.get(7), Some((7, 0)));
        assert!(holder.join().unwrap(), "get did not count in");
        // A nudge (a sort or search changed in a UI handler).
        let holder = hold_until_a_ui_end_waits(&tx.shared);
        tx.nudge();
        assert!(holder.join().unwrap(), "nudge did not count in");
        // The worker's free stands aside too.
        tx.remove(500).unwrap();
        assert!(take(&mut worker).contains(&(500, None)));
        tx.shared.ui_waiting.fetch_add(1, Ordering::Release);
        let freed = Arc::new(AtomicBool::new(false));
        let lowerer = {
            let (shared, freed) = (Arc::clone(&tx.shared), Arc::clone(&freed));
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let early = freed.load(Ordering::Acquire);
                shared.ui_waiting.fetch_sub(1, Ordering::Release);
                early
            })
        };
        worker.free(&[500]).unwrap();
        freed.store(true, Ordering::Release);
        assert!(
            !lowerer.join().unwrap(),
            "the worker's free did not stand aside"
        );
        // The feed's drop.
        let holder = hold_until_a_ui_end_waits(&tx.shared);
        drop(feed);
        assert!(holder.join().unwrap(), "the feed's drop did not count in");
    }

    /// Two UI ends waiting on two threads: the first to get the lock counts
    /// itself out and leaves the other counted in, so writers keep standing
    /// aside until both have had it.
    #[test]
    fn two_waiting_ui_ends_keep_each_other_counted() {
        let (changes, _) = counted();
        let RowTable { tx, .. } = table(&changes, 8, 2);
        let held = tx.shared.lock_now();
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let shared = Arc::clone(&tx.shared);
                std::thread::spawn(move || {
                    let table = shared.lock_ui();
                    let counted = shared.ui_waiting.load(Ordering::Acquire);
                    drop(table);
                    counted
                })
            })
            .collect();
        let start = std::time::Instant::now();
        while tx.shared.ui_waiting.load(Ordering::Acquire) < 2 {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(2),
                "the two waiters never counted in"
            );
            std::thread::yield_now();
        }
        drop(held);
        let mut counted: Vec<u64> = waiters.into_iter().map(|w| w.join().unwrap()).collect();
        counted.sort_unstable();
        assert_eq!(counted, [0, 1], "the first in still counts the other");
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
        // The waits that block run on a thread of their own, so a lost wake
        // fails here (10 s) instead of hanging the run.
        let wait_within = |mut worker: RowWorker<_>| {
            let (woke_tx, woke_rx) = std::sync::mpsc::channel();
            let waiter = std::thread::spawn(move || {
                let woke = worker.wait();
                woke_tx.send(()).unwrap();
                (woke, worker)
            });
            woke_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the worker is woken");
            waiter.join().unwrap()
        };
        let writer = {
            let tx = tx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                tx.upsert(0, (0, 1)).unwrap();
            })
        };
        let (woke, mut worker) = wait_within(worker);
        assert!(woke, "woken by the write");
        writer.join().unwrap();
        assert_eq!(take(&mut worker), [(0, Some((0, 1)))]);
        let closer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(feed);
        });
        let (woke, _worker) = wait_within(worker);
        assert!(!woke, "closed");
        closer.join().unwrap();
    }

    /// A row whose `==` panics when the row written is [`Bomb::LIT`].
    #[derive(Clone, Copy, Debug)]
    struct Bomb(u32);

    impl Bomb {
        const LIT: u32 = u32::MAX;
    }

    impl PartialEq for Bomb {
        fn eq(&self, other: &Self) -> bool {
            assert!(other.0 != Self::LIT, "a row's == panicked");
            self.0 == other.0
        }
    }

    /// A bulk write whose second row's `==` panics, after its first row
    /// took the waiting worker's flag: the page's hold still wakes the
    /// worker as it unwinds, the worker takes the first row, and the table
    /// stays usable (a later write is taken).
    #[test]
    fn a_panic_in_a_rows_eq_mid_page_still_wakes_the_worker() {
        let (changes, _) = counted();
        let RowTable {
            tx,
            feed: _feed,
            mut worker,
            ..
        } = RowTable::<Bomb>::new(&changes, Capacity::new(4, 0), 1);
        let (a, b) = (tx.insert(Bomb(0)).unwrap(), tx.insert(Bomb(0)).unwrap());
        assert!(worker.wait(), "dirty");
        worker.take(|_, _| {});
        let (woke_tx, woke_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let woke = worker.wait();
            let mut seen = Vec::new();
            worker.take(|key, row| seen.push((key, row.map(|row| row.0))));
            woke_tx.send(()).unwrap();
            (woke, seen, worker)
        });
        // The worker's flag is set (it parks or is about to) before the
        // write, so the first row takes it.
        let since = std::time::Instant::now();
        while !tx.shared.lock_now().worker_waiting {
            assert!(
                since.elapsed() < std::time::Duration::from_secs(10),
                "the worker waits"
            );
            std::thread::yield_now();
        }
        let bulk = {
            let tx = tx.clone();
            std::thread::spawn(move || tx.upsert_all(&[(a, Bomb(1)), (b, Bomb(Bomb::LIT))]))
        };
        assert!(bulk.join().is_err(), "the second row's == panicked");
        woke_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the worker is woken by the page that panicked");
        let (woke, seen, mut worker) = waiter.join().unwrap();
        assert!(woke, "open");
        assert_eq!(seen, [(a, Some(1))]);
        tx.upsert(b, Bomb(2)).unwrap();
        assert!(worker.wait(), "open");
        let mut later = Vec::new();
        worker.take(|key, row| later.push((key, row.map(|row| row.0))));
        assert_eq!(later, [(b, Some(2))]);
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
