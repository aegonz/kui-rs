//! A cell's marks in the windows that read it: which windows' changed
//! bits a store sets, and how a window subscribes to a cell that already
//! exists.
//!
//! A cell made for one window ([`CellMarks::One`]) holds that window's
//! [`Mark`]: a store sets it, and nothing else is shared. A cell made for
//! several ([`CellMarks::Many`]) holds [`Slots`]: one mark slot per window
//! that may read it, and one 64-bit word with each slot's state in two bits
//! (`FREE`, `LIVE`, `DROPPED`, `RELEASED`) and a `BUSY` bit.
//!
//! **Pairing.** A window that subscribes after a store may read the value
//! before the store, and the store may miss the window's new slot: each
//! side writes, then reads the other's (store buffering). Both sides
//! therefore do a read-modify-write on the word, which orders them: the
//! writer's `fetch_or(BUSY)` after it publishes the value, and the
//! subscriber's RMW that makes its slot `LIVE` before it sets its own mark.
//! Whichever comes second sees the first: the writer sets the new slot's
//! mark, or the subscriber's window captures the stored value. (A `SeqCst`
//! fence would do too, but loom checks it as `AcqRel`.)
//!
//! **Slots.** Every transition is an RMW on the word:
//! - the subscriber, under the cell's lock, revives its window's `DROPPED`
//!   slot, or fills a `FREE` one, or reclaims a `RELEASED` one (a CAS that
//!   needs `BUSY` clear), and makes it `LIVE`;
//! - the subscription's last handle (each window's handles are counted
//!   under the lock), makes it `DROPPED`, hands the id and the slot's epoch
//!   to the window's drain ([`Changes::retire`]), and sets its window's
//!   mark through its own copy of the id;
//! - the drain releases the row, then, under the cell's lock, makes the
//!   slot `RELEASED`, only if the slot is still `DROPPED` at that epoch;
//!   it frees the released slots' ids afterwards, under one ids lock.
//!
//! **Epochs.** Each slot counts its moves to `LIVE`, under the lock. A
//! drop off the window's thread can retire, revive and retire again
//! while the drain holds the first entry; without the count, that stale
//! entry would release the slot after another window reclaimed it, and
//! free the id a second time.
//!
//! The writer reads only `LIVE` slots, while `BUSY` is set, and a slot is
//! rewritten only after a reclaim that saw `BUSY` clear, so the writer
//! never reads a slot being rewritten. A mark it sets on a slot dropped
//! meanwhile reaches a freed or reused id: at most one spurious change,
//! which [`super::CellId`] allows. A `RELEASED` slot's mark keeps its
//! window's change set alive until the slot is reclaimed.

use super::changed::{CellId, Changes, Mark, Retired};
use super::sync::{Arc, AtomicU64, Mutex, MutexGuard, Ordering, UnsafeCell, yield_now};

const FREE: u64 = 0;
const LIVE: u64 = 1;
const DROPPED: u64 = 2;
const RELEASED: u64 = 3;
/// The writer is setting marks: no slot may be reclaimed.
const BUSY: u64 = 1 << 63;

/// The most windows a cell can be read by (two bits each, below `BUSY`).
pub const MAX_WINDOWS: usize = 31;

const fn state(word: u64, slot: usize) -> u64 {
    (word >> (2 * slot)) & 0b11
}

const fn with_state(word: u64, slot: usize, state: u64) -> u64 {
    (word & !(0b11 << (2 * slot))) | (state << (2 * slot))
}

/// Why a window could not subscribe to a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubscribeError {
    /// The cell was made for one window: make it with `with_windows`.
    OneWindow,
    /// Every slot is taken by a live subscription, or by one whose window
    /// has not yet released it.
    NoSlot,
    /// The window's change set holds as many cells as it can.
    ChangesFull,
}

impl std::fmt::Display for SubscribeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OneWindow => "the cell was made for one window",
            Self::NoSlot => "every window slot of the cell is taken",
            Self::ChangesFull => "the window's change set is full",
        })
    }
}

impl std::error::Error for SubscribeError {}

/// A cell's marks: one window's, or a slot per window.
pub(crate) enum CellMarks {
    One(Mark),
    Many(Arc<Slots>),
}

/// A new cell's marks for `windows` windows (one: no slots), and the
/// creating window's subscription when it has slots.
///
/// # Panics
///
/// If `windows` is not 1 to [`MAX_WINDOWS`], or `changes` is full (the
/// message names the setting that sizes it).
pub(crate) fn new_marks(changes: &Changes, windows: usize) -> (CellMarks, Option<Sub>) {
    assert!(
        (1..=MAX_WINDOWS).contains(&windows),
        "a cell is read by 1 to {MAX_WINDOWS} windows"
    );
    if windows == 1 {
        return (CellMarks::One(changes.register()), None);
    }
    let slots = Slots::new(windows);
    let sub = Slots::first(&slots, changes);
    (CellMarks::Many(slots), Some(sub))
}

impl CellMarks {
    /// A handle's window and the cell's id there: its subscription's, or
    /// the one window's.
    pub(crate) fn window<'a>(&'a self, sub: Option<&'a Sub>) -> (&'a Changes, CellId) {
        match (sub, self) {
            (Some(sub), _) => (sub.changes(), sub.id()),
            (None, Self::One(mark)) => (mark.changes(), mark.id()),
            (None, Self::Many(_)) => unreachable!("a several-window handle subscribes"),
        }
    }

    /// Subscribe `changes`' window: see [`Slots::subscribe`].
    pub(crate) fn subscribe(&self, changes: &Changes) -> Result<Sub, SubscribeError> {
        match self {
            Self::One(_) => Err(SubscribeError::OneWindow),
            Self::Many(slots) => Slots::subscribe(slots, changes),
        }
    }

    /// The writer's mark, after it published a value.
    #[inline]
    pub(crate) fn set(&self) {
        match self {
            Self::One(mark) => mark.set(),
            Self::Many(slots) => slots.set(),
        }
    }
}

/// One window's mark in a slot: its change set and the id it gave the
/// cell. Freeing the id is the window's drain's work, not this value's.
struct SlotMark {
    changes: Changes,
    id: CellId,
}

/// A slot's count of handles, and its epoch: how many times it has moved
/// to `LIVE`. Both change only under the cell's lock. The epoch wraps: a
/// stale entry would need 2^32 moves of its slot to `LIVE` while it waits
/// in one drain's list, and each drop between them pushes an entry of its
/// own.
#[derive(Clone, Copy, Default)]
struct Held {
    handles: u32,
    epoch: u32,
}

/// A cell's window slots. See the module doc.
pub(crate) struct Slots {
    word: AtomicU64,
    marks: Box<[UnsafeCell<Option<SlotMark>>]>,
    /// The cell's lock, over each slot's handles and epoch.
    held: Mutex<Vec<Held>>,
}

// SAFETY: a slot's mark is written only under the cell's lock while the
// slot is not `LIVE`, and the writer reads only `LIVE` slots, while `BUSY`
// keeps a reclaim (the only way back to a write) from starting; see the
// module doc. `SlotMark` is `Send` and `Sync` (a `Changes` and an id).
unsafe impl Sync for Slots {}

impl Slots {
    /// `windows` empty slots.
    pub(crate) fn new(windows: usize) -> Arc<Self> {
        assert!(
            (2..=MAX_WINDOWS).contains(&windows),
            "a cell for several windows is read by 2 to {MAX_WINDOWS}"
        );
        Arc::new(Self {
            word: AtomicU64::new(0),
            marks: (0..windows).map(|_| UnsafeCell::new(None)).collect(),
            held: Mutex::new(vec![Held::default(); windows]),
        })
    }

    /// The writer's marks: every `LIVE` slot's window, while `BUSY` keeps
    /// the slots from being rewritten.
    fn set(&self) {
        let word = self.word.fetch_or(BUSY, Ordering::AcqRel);
        for slot in 0..self.marks.len() {
            if state(word, slot) == LIVE {
                let read = self.marks[slot].get();
                // SAFETY: a LIVE slot is rewritten only after a reclaim,
                // which needs BUSY clear; BUSY stays set until the
                // `fetch_and` below.
                if let Some(mark) = unsafe { read.deref() } {
                    mark.changes.mark(mark.id);
                }
            }
        }
        self.word.fetch_and(!BUSY, Ordering::Release);
    }

    /// The cell's lock.
    fn lock(&self) -> MutexGuard<'_, Vec<Held>> {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The creating window's subscription to new slots.
    ///
    /// # Panics
    ///
    /// When `changes` is full, naming its setting.
    pub(crate) fn first(this: &Arc<Self>, changes: &Changes) -> Sub {
        match Self::subscribe(this, changes) {
            Ok(sub) => sub,
            Err(SubscribeError::ChangesFull) => changes.full(),
            Err(error) => unreachable!("new slots refused a window: {error}"),
        }
    }

    /// Subscribe `changes`' window. See the module doc.
    pub(crate) fn subscribe(this: &Arc<Self>, changes: &Changes) -> Result<Sub, SubscribeError> {
        let mut held = this.lock();
        let word = this.word.load(Ordering::Acquire);
        let ours = |slot: usize| {
            let read = this.marks[slot].get();
            // SAFETY: slots are written only under the lock, which we hold.
            unsafe { read.deref() }
                .as_ref()
                .filter(|mark| mark.changes.same(changes))
                .map(|mark| mark.id)
        };
        // The window's own slot: live (one more handle), or dropped and not
        // yet released (revived, with its id).
        for slot in 0..this.marks.len() {
            let Some(id) = ours(slot) else { continue };
            let live = match state(word, slot) {
                LIVE => true,
                DROPPED if this.cas(slot, DROPPED, LIVE, false) => {
                    held[slot].epoch = held[slot].epoch.wrapping_add(1);
                    true
                }
                _ => false,
            };
            if live {
                if held[slot].handles == 0 {
                    changes.mark(id);
                }
                return Ok(Self::handle(this, &mut held, slot, changes, id));
            }
        }
        let free = (0..this.marks.len()).find(|&slot| state(word, slot) == FREE);
        let slot = match free {
            Some(slot) => slot,
            None => {
                let released = (0..this.marks.len()).find(|&slot| state(word, slot) == RELEASED);
                let slot = released.ok_or(SubscribeError::NoSlot)?;
                // Reclaim: wait out a writer that may be reading it.
                while !this.cas(slot, RELEASED, FREE, true) {
                    yield_now();
                }
                slot
            }
        };
        let id = changes.try_register().ok_or(SubscribeError::ChangesFull)?;
        {
            let write = this.marks[slot].get_mut();
            // SAFETY: the slot is FREE, so the writer does not read it, and
            // we hold the lock every other writer of it takes. A reclaimed
            // slot's old mark is dropped here.
            *unsafe { write.deref() } = Some(SlotMark {
                changes: changes.clone(),
                id,
            });
        }
        this.word.fetch_or(LIVE << (2 * slot), Ordering::AcqRel);
        held[slot].epoch = held[slot].epoch.wrapping_add(1);
        changes.mark(id);
        Ok(Self::handle(this, &mut held, slot, changes, id))
    }

    /// One more handle on `slot`, live for `changes` with `id`.
    fn handle(
        this: &Arc<Self>,
        held: &mut [Held],
        slot: usize,
        changes: &Changes,
        id: CellId,
    ) -> Sub {
        held[slot].handles += 1;
        Sub {
            slots: Arc::clone(this),
            slot,
            changes: changes.clone(),
            id,
        }
    }

    /// Move `slot` from `from` to `to` with a CAS loop over the word's other
    /// bits; with `idle`, only while `BUSY` is clear. Returns false when the
    /// slot is not in `from` (or, with `idle`, the writer is busy).
    fn cas(&self, slot: usize, from: u64, to: u64, idle: bool) -> bool {
        let mut word = self.word.load(Ordering::Acquire);
        loop {
            if state(word, slot) != from || (idle && word & BUSY != 0) {
                return false;
            }
            match self.word.compare_exchange_weak(
                word,
                with_state(word, slot, to),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(now) => word = now,
            }
        }
    }

    /// The drain's half of a retired subscription, under the cell's lock:
    /// if `slot` is still at `epoch` (not moved to `LIVE` since the drop
    /// that retired it), make it `RELEASED` from `DROPPED`. Returns whether
    /// it did; the caller then frees the id.
    pub(crate) fn release(&self, slot: usize, epoch: u32) -> bool {
        let held = self.lock();
        held[slot].epoch == epoch && self.cas(slot, DROPPED, RELEASED, false)
    }

    /// The last drop's own release, in a window with no drain: the caller
    /// holds the cell's lock and has just made the slot `DROPPED`.
    pub(crate) fn release_dropped(&self, slot: usize) -> bool {
        self.cas(slot, DROPPED, RELEASED, false)
    }

    /// The slot states, for tests.
    #[cfg(test)]
    pub(crate) fn states(&self) -> Vec<u64> {
        let word = self.word.load(Ordering::Acquire);
        (0..self.marks.len())
            .map(|slot| state(word, slot))
            .collect()
    }
}

/// One handle of a window's subscription to a cell: its slot and its id.
/// The window's handles are counted under the cell's lock; the last one's
/// drop ends the subscription.
pub(crate) struct Sub {
    slots: Arc<Slots>,
    slot: usize,
    changes: Changes,
    id: CellId,
}

impl Sub {
    /// The window's change set.
    pub(crate) const fn changes(&self) -> &Changes {
        &self.changes
    }

    /// The cell's id in it.
    pub(crate) const fn id(&self) -> CellId {
        self.id
    }
}

impl Clone for Sub {
    fn clone(&self) -> Self {
        let mut held = self.slots.lock();
        held[self.slot].handles += 1;
        Self {
            slots: Arc::clone(&self.slots),
            slot: self.slot,
            changes: self.changes.clone(),
            id: self.id,
        }
    }
}

impl Drop for Sub {
    fn drop(&mut self) {
        let mut held = self.slots.lock();
        held[self.slot].handles -= 1;
        if held[self.slot].handles > 0 {
            return;
        }
        self.slots
            .word
            .fetch_xor((LIVE ^ DROPPED) << (2 * self.slot), Ordering::AcqRel);
        // Retire, then mark: the frame the mark wakes finds the entry. In a
        // window with no drain, `retire` frees the id at once, and the mark
        // is spurious, which an id allows. Through our own copy: the
        // slot's may be reclaimed once released.
        self.changes.retire(Retired {
            id: self.id,
            slots: Arc::clone(&self.slots),
            slot: self.slot,
            epoch: held[self.slot].epoch,
        });
        self.changes.mark(self.id);
        drop(held);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn taken(changes: &Changes) -> Vec<usize> {
        let mut ids = Vec::new();
        changes.take(|id| ids.push(id.index()));
        ids
    }

    /// A window with a row table: retired ids wait for its drain.
    fn window() -> Changes {
        let changes = Changes::new(8, || {});
        assert!(changes.attach_rows());
        changes
    }

    /// The drain's retire pass, with no rows to release.
    fn drain(changes: &Changes) {
        changes.drain_retired(&mut Vec::new(), |_| {});
    }

    #[test]
    fn a_late_window_is_marked_from_its_subscription_on() {
        let (a, b) = (window(), window());
        let slots = Slots::new(3);
        let first = Slots::subscribe(&slots, &a).unwrap();
        slots.set();
        assert_eq!(taken(&a), [first.id().index()]);
        let late = Slots::subscribe(&slots, &b).unwrap();
        assert_eq!(
            taken(&b),
            [late.id().index()],
            "subscribing marks the window"
        );
        slots.set();
        assert_eq!((taken(&a).len(), taken(&b).len()), (1, 1));
        let again = Slots::subscribe(&slots, &b).unwrap();
        assert_eq!(again.id(), late.id(), "one subscription per window");
        assert_eq!(slots.states(), [LIVE, LIVE, FREE]);
        drop(late);
        assert_eq!(slots.states(), [LIVE, LIVE, FREE], "a handle is left");
        drop(again.clone());
        drop(again);
        assert_eq!(slots.states(), [LIVE, DROPPED, FREE]);
    }

    #[test]
    fn a_dropped_slot_is_revived_by_its_window_and_released_by_its_drain() {
        let (a, b) = (window(), window());
        let slots = Slots::new(2);
        let _first = Slots::subscribe(&slots, &a).unwrap();
        let late = Slots::subscribe(&slots, &b).unwrap();
        let id = late.id();
        taken(&b);
        drop(late);
        assert_eq!(slots.states(), [LIVE, DROPPED]);
        assert_eq!(taken(&b), [id.index()], "the last drop marks its window");
        // Remounted in the same window before its drain: revived, same id.
        let back = Slots::subscribe(&slots, &b).unwrap();
        assert_eq!((back.id(), slots.states()), (id, vec![LIVE, LIVE]));
        // The drain finds the revival and keeps the id.
        drain(&b);
        assert_eq!(slots.states(), [LIVE, LIVE]);
        drop(back);
        drain(&b);
        assert_eq!(slots.states(), [LIVE, RELEASED]);
        assert_eq!(b.try_register(), Some(id), "the drain freed the id");
    }

    #[test]
    fn a_released_slot_is_reclaimed_by_another_window_without_a_store() {
        let (a, b, c) = (window(), window(), window());
        let slots = Slots::new(2);
        let _first = Slots::subscribe(&slots, &a).unwrap();
        let second = Slots::subscribe(&slots, &b).unwrap();
        assert_eq!(
            Slots::subscribe(&slots, &c).err(),
            Some(SubscribeError::NoSlot)
        );
        drop(second);
        assert_eq!(
            Slots::subscribe(&slots, &c).err(),
            Some(SubscribeError::NoSlot),
            "dropped, not yet released"
        );
        drain(&b);
        let third = Slots::subscribe(&slots, &c).unwrap();
        assert_eq!(slots.states(), [LIVE, LIVE]);
        taken(&c);
        taken(&b);
        slots.set();
        assert_eq!(taken(&c), [third.id().index()]);
        assert!(taken(&b).is_empty(), "the reclaimed slot no longer marks b");
    }

    /// A retire entry made stale by a revival, with the drain's middle
    /// opened up through its `release_row` call:
    /// 1. B's last handle drops (entry 1), and B's drain takes entry 1;
    /// 2. B subscribes again (a revival, same id) and drops again (entry 2);
    /// 3. the drain releases through entry 1: nothing, the slot moved since;
    /// 4. window C finds no slot, B's being still dropped;
    /// 5. B's next drain releases through entry 2, and C can subscribe.
    ///
    /// Without the epoch check, or without the revival's bump, step 3 frees
    /// B's id while entry 2 still waits, and entry 2's `release_row` later
    /// clears the row of whichever cell took the id.
    #[test]
    fn a_stale_retire_entry_releases_nothing() {
        let (a, b, c) = (window(), window(), window());
        let slots = Slots::new(2);
        let _first = Slots::subscribe(&slots, &a).unwrap();
        let in_b = Slots::subscribe(&slots, &b).unwrap();
        let id = in_b.id();
        drop(in_b);
        b.drain_retired(&mut Vec::new(), |_| {
            let again = Slots::subscribe(&slots, &b).unwrap();
            assert_eq!(again.id(), id, "revived");
            drop(again);
        });
        assert_eq!(
            (b.free_ids().0, slots.states()[1]),
            (vec![], DROPPED),
            "step 3: the stale entry released nothing"
        );
        assert_eq!(
            Slots::subscribe(&slots, &c).err(),
            Some(SubscribeError::NoSlot),
            "step 4: B's slot is still dropped"
        );
        drain(&b);
        assert_eq!(
            b.free_ids(),
            (vec![id.index() as u32], 1),
            "step 5: B's one id, freed once"
        );
        drop(Slots::subscribe(&slots, &c).expect("step 5 released the slot"));
        drain(&c);
        assert_eq!(c.free_ids(), (vec![0], 1), "C's one id is free");
    }

    /// A reclaim between a drop and its stale entry, all inside the drain's
    /// `release_row` call: B revives its slot and drops it again, a nested
    /// drain releases it through the newer entry, and C reclaims the slot
    /// and drops it. The outer drain then meets C's dropped slot with B's
    /// first entry. Without the epoch check it releases C's slot and frees
    /// B's id a second time, and C's id is never freed.
    #[test]
    fn a_reclaimed_slot_is_not_released_by_an_older_entry() {
        let (a, b, c) = (window(), window(), window());
        let slots = Slots::new(2);
        let _first = Slots::subscribe(&slots, &a).unwrap();
        drop(Slots::subscribe(&slots, &b).unwrap());
        b.drain_retired(&mut Vec::new(), |_| {
            drop(Slots::subscribe(&slots, &b).unwrap());
            drain(&b);
            drop(Slots::subscribe(&slots, &c).expect("the slot was released"));
        });
        drain(&c);
        assert_eq!(b.free_ids(), (vec![0], 1), "B's one id, freed once");
        assert_eq!(c.free_ids(), (vec![0], 1), "C's one id is free");
    }

    #[test]
    fn a_window_without_rows_releases_at_once() {
        let a = window();
        let b = Changes::new(8, || {});
        let slots = Slots::new(2);
        let _first = Slots::subscribe(&slots, &a).unwrap();
        drop(Slots::subscribe(&slots, &b).unwrap());
        assert_eq!(slots.states(), [LIVE, RELEASED]);
    }

    #[test]
    fn a_full_change_set_refuses_a_subscription() {
        let (a, b) = (window(), Changes::new(1, || {}));
        let slots = Slots::new(2);
        let _first = Slots::subscribe(&slots, &a).unwrap();
        let _held: Vec<_> = (0..64).map(|_| b.register()).collect();
        assert_eq!(
            Slots::subscribe(&slots, &b).err(),
            Some(SubscribeError::ChangesFull)
        );
        assert_eq!(slots.states(), [LIVE, FREE]);
    }
}
