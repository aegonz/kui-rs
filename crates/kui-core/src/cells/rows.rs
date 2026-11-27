//! A window's cell rows: each off-thread cell's value as of the window's
//! last drain, read in place (ADR-048 §3: a frame reads one value per
//! cell, so a replay group's charts sample one publication).
//!
//! The table has one row per [`CellId`] of the window's [`Changes`]. A cell
//! gets its row on its first read: a [`Latest`]'s words are copied, a
//! [`Shared`]'s current publication is claimed. From then on the drain
//! ([`Rows::take`]) refreshes the rows of the cells that changed, and only
//! those: it copies the new words, or releases the old publication and then
//! claims the new one (no read is out during the drain, which takes
//! `&mut self`). Between drains a read is a plain load from the
//! row, with no atomic and no search, and every reader in the window sees
//! the value the drain captured, whether it runs this frame or shows output
//! it retained from an earlier one. A store after the drain waits for the
//! next one, which marks its readers.
//!
//! A row holds its cell weakly, so a dropped cell's value is freed at once
//! and its id goes back to the `Changes`. A row whose cell is gone is
//! cleared by the next drain that reports its id, or replaced by the first
//! read of the cell that reuses the id. A read tells them apart by the
//! cell's address, which the weak hold keeps from being reused while the
//! row names it.
//!
//! A change set has one table, and a table reads only its own set's cells;
//! a cell read by several windows has a bit in each (its handle there,
//! from `subscribe`). When a window's last handle on such a cell drops,
//! the drain releases the row, then the cell's slot, and frees the id
//! (see `marks`).
//!
//! The drain holds each changed cell for the instant of its capture. If the
//! cell's last other handle is dropped in that instant, the cell is freed
//! on the UI thread, inside the drain: its values are dropped and its id is
//! returned under the change set's lock.

use std::cell::Cell;
use std::sync::{Arc, Weak};

use super::changed::{CellId, Changes, InWindow, Retired};
use super::latest::{self, Latest, Words};
use super::shared::{self, Shared};

/// One window's cell rows, owned by its UI thread.
pub struct Rows {
    changes: Changes,
    /// The set's address, which each read's handle is checked against.
    set: usize,
    rows: Box<[Row]>,
    /// The drain's list of ended subscriptions, reused.
    retired: Vec<Retired>,
}

#[derive(Default)]
struct Row {
    /// The address of the cell's inner, or 0 for an empty row.
    key: Cell<usize>,
    /// A `Latest`'s words, or in `[0]` the slot a `Shared` row holds.
    words: Cell<[u64; 4]>,
    /// The cell, for the drain.
    cell: Cell<Option<Weak<dyn Capture>>>,
}

/// A cell's inner, as the drain refreshes its row.
trait Capture: Send + Sync {
    /// Refresh the row's `words` to the newest value.
    fn capture(&self, words: &mut [u64; 4]);
    /// Give up what the row holds: a `Shared`'s claim.
    fn release(&self, words: &[u64; 4]);
}

impl Capture for latest::Inner {
    fn capture(&self, words: &mut [u64; 4]) {
        *words = self.read();
    }

    fn release(&self, _: &[u64; 4]) {}
}

impl<T: Send + Sync + 'static> Capture for shared::Inner<T> {
    fn capture(&self, words: &mut [u64; 4]) {
        let mut held = words[0] as usize;
        shared::Inner::capture(self, &mut held);
        words[0] = held as u64;
    }

    fn release(&self, words: &[u64; 4]) {
        shared::Inner::release(self, words[0] as usize);
    }
}

impl Rows {
    /// A table for the cells of `changes`, the window's change set.
    ///
    /// # Panics
    ///
    /// If another table reads `changes`: its drain would take the bits
    /// this one needs, and this one's claims would never move.
    #[must_use]
    pub fn new(changes: &Changes) -> Self {
        assert!(changes.attach_rows(), "a change set has one row table");
        Self {
            changes: changes.clone(),
            set: changes.addr(),
            rows: (0..changes.capacity()).map(|_| Row::default()).collect(),
            retired: Vec::new(),
        }
    }

    /// The window's drain: take its changed bits, refresh the row of each
    /// changed cell that has one, and report each changed id to `changed`
    /// (to mark its readers). Then, when it took a change, release the rows
    /// and ids of the several-window cells whose subscriptions here ended.
    /// Returns whether anything changed.
    #[inline]
    pub fn take(&mut self, changed: impl FnMut(CellId)) -> bool {
        // An idle window's frame reads one flag, inline.
        self.changes.is_changed() && self.take_changed(changed)
    }

    /// [`Self::take`] past its flag load. Out of line, so the frame's
    /// own loops keep their registers.
    #[inline(never)]
    fn take_changed(&mut self, mut changed: impl FnMut(CellId)) -> bool {
        let rows = &mut self.rows;
        let any = self.changes.take(|id| {
            let row = &mut rows[id.index()];
            if let Some(weak) = row.cell.get_mut() {
                match weak.upgrade() {
                    Some(cell) => cell.capture(row.words.get_mut()),
                    None => *row = Row::default(),
                }
            }
            changed(id);
        });
        // A retire marks its id after it, so every retired entry is
        // followed by a take that takes a change; a take that took none
        // leaves the entry for that one.
        if any {
            self.changes.drain_retired(&mut self.retired, |retired| {
                rows[retired.id.index()].clear();
            });
        }
        any
    }

    /// `cell`'s value as of the last drain; on its first read, its value
    /// now.
    ///
    /// # Panics
    ///
    /// If `cell` belongs to another window's [`Changes`].
    #[must_use]
    pub fn latest<T: Words>(&self, cell: &Latest<T>) -> T {
        let at = cell.at();
        debug_assert_eq!(at.cell, Arc::as_ptr(&cell.inner).addr());
        let row = self.row(at);
        if row.key.get() != at.cell {
            row.fill_latest(at.cell, &cell.inner);
        }
        T::from_words(row.words.get())
    }

    /// `cell`'s publication as of the last drain; on its first read, the
    /// current one.
    ///
    /// # Panics
    ///
    /// If `cell` belongs to another window's [`Changes`].
    #[must_use]
    pub fn shared<'a, T: Send + Sync + 'static>(&'a self, cell: &'a Shared<T>) -> &'a T {
        let at = cell.at();
        debug_assert_eq!(at.cell, Arc::as_ptr(&cell.inner).addr());
        let row = self.row(at);
        if row.key.get() != at.cell {
            row.fill_shared(at.cell, &cell.inner);
        }
        // SAFETY: the row holds a claim on this slot of `cell` (its key is
        // the cell's address, which every handle of the cell carries, taken
        // from `inner` when the cell was made, and the weak hold keeps the
        // address from naming another cell). Only `take` and `drop` move the claim, both
        // through `&mut self`, so it outlives every `&T` this `&self` lends.
        unsafe { cell.inner.pinned(row.words.get()[0] as usize) }
    }

    fn row(&self, at: InWindow) -> &Row {
        assert!(
            at.set == self.set,
            "a row table reads only its own window's cells"
        );
        &self.rows[at.id.index()]
    }

    /// The change set this table reads.
    #[must_use]
    pub fn changes(&self) -> &Changes {
        &self.changes
    }
}

impl Row {
    /// A `Latest`'s first read in this window: its words now. Out of line,
    /// as a read's rare branch, so the loops that read rows keep no
    /// registers for it.
    #[cold]
    #[inline(never)]
    fn fill_latest(&self, key: usize, cell: &Arc<latest::Inner>) {
        self.fill(key, cell.read(), Arc::<latest::Inner>::downgrade(cell));
    }

    /// A `Shared`'s first read in this window: a claim on its current
    /// publication. Out of line, as [`Self::fill_latest`].
    #[cold]
    #[inline(never)]
    fn fill_shared<T: Send + Sync + 'static>(&self, key: usize, cell: &Arc<shared::Inner<T>>) {
        let slot = cell.claim() as u64;
        self.fill(
            key,
            [slot, 0, 0, 0],
            Arc::<shared::Inner<T>>::downgrade(cell),
        );
    }

    /// Make this the row of the cell at `key`. A cell the row named before
    /// is gone (its id was free to reuse), so what it held is moot.
    fn fill(&self, key: usize, words: [u64; 4], cell: Weak<dyn Capture>) {
        self.key.set(key);
        self.words.set(words);
        self.cell.set(Some(cell));
    }

    /// Give up what the row holds, if its cell lives, and empty it.
    fn clear(&mut self) {
        if let Some(cell) = self.cell.get_mut().take().as_ref().and_then(Weak::upgrade) {
            cell.release(self.words.get_mut());
        }
        *self = Self::default();
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        for row in &mut self.rows {
            row.clear();
        }
        self.changes.detach_rows();
    }
}

impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows")
            .field("capacity", &self.rows.len())
            .finish_non_exhaustive()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn reads_see_the_value_the_last_drain_captured() {
        let changes = Changes::new(8, || {});
        let (price, mut tick) = Latest::new(&changes, 10.0_f64);
        let (replay, mut publish) = Shared::new(&changes, vec![1_u32]);
        let mut rows = Rows::new(&changes);
        assert_eq!(
            (rows.latest(&price), rows.shared(&replay)),
            (10.0, &vec![1])
        );
        tick.store(11.0);
        publish.store(vec![2]);
        assert_eq!(
            (rows.latest(&price), rows.shared(&replay)),
            (10.0, &vec![1]),
            "a store waits for the drain"
        );
        let mut reported = Vec::new();
        assert!(rows.take(|id| reported.push(id)));
        assert_eq!(reported, [price.id(), replay.id()]);
        assert_eq!(
            (rows.latest(&price), rows.shared(&replay)),
            (11.0, &vec![2])
        );
        assert!(!rows.take(|_| panic!("nothing changed")));
    }

    /// ADR-048 §3's case: chart A shows publication P1, retained from an
    /// earlier frame; the feed stores P2 after this frame's drain; chart B
    /// reads the cell this frame for another reason. B must show P1 too.
    #[test]
    fn a_frame_never_mixes_two_publications() {
        let changes = Changes::new(8, || {});
        let (replay, mut publish) = Shared::new(&changes, "P0");
        let mut rows = Rows::new(&changes);
        // Frame 1: P1 is stored and drained; chart A reads it and keeps
        // its output.
        publish.store("P1");
        rows.take(|_| {});
        let chart_a = *rows.shared(&replay);
        // Frame 2: the drain finds nothing; P2 lands after it; chart B
        // reads.
        assert!(!rows.take(|_| {}));
        publish.store("P2");
        let chart_b = *rows.shared(&replay.clone());
        assert_eq!((chart_a, chart_b), ("P1", "P1"), "one publication a frame");
        // Frame 3: the drain brings P2 and reports the cell, so A and B are
        // both marked and read P2.
        let mut reported = Vec::new();
        rows.take(|id| reported.push(id));
        assert_eq!((reported, *rows.shared(&replay)), (vec![replay.id()], "P2"));
    }

    #[test]
    fn a_row_keeps_its_publication_while_the_writer_stores() {
        let changes = Changes::new(8, || {});
        let (cell, mut tx) = Shared::new(&changes, 0_u64);
        let mut rows = Rows::new(&changes);
        assert_eq!(*rows.shared(&cell), 0);
        // Three slots for one window: the row holds one, and the writer
        // turns over the other two without waiting.
        for k in 1..100 {
            tx.store(k);
        }
        assert_eq!(*rows.shared(&cell), 0);
        rows.take(|_| {});
        assert_eq!(*rows.shared(&cell), 99);
    }

    #[test]
    fn a_dropped_cells_row_is_cleared_or_replaced() {
        let changes = Changes::new(8, || {});
        let mut rows = Rows::new(&changes);
        let (old, old_tx) = Latest::new(&changes, 1_u64);
        let id = old.id();
        assert_eq!(rows.latest(&old), 1);
        drop((old, old_tx));
        // The id is reused at once; the first read replaces the row.
        let (new, new_tx) = Shared::new(&changes, 2_u64);
        assert_eq!((new.id(), *rows.shared(&new)), (id, 2));
        drop((new, new_tx));
        // A cell that reuses the id and is not read here: its store's
        // drain finds the row's cell gone and clears the row.
        let (other, mut other_tx) = Latest::new(&changes, 3_u64);
        assert_eq!(other.id(), id);
        other_tx.store(5);
        rows.take(|_| {});
        assert_eq!(rows.rows[id.index()].key.get(), 0, "cleared");
        assert_eq!(rows.latest(&other), 5);
    }

    #[test]
    fn dropping_the_table_releases_its_claims() {
        let changes = Changes::new(8, || {});
        let (cell, mut tx) = Shared::new(&changes, 0_u64);
        let rows = Rows::new(&changes);
        assert_eq!(*rows.shared(&cell), 0);
        drop(rows);
        // With the claim released, slot 0 is recycled within a few stores.
        let mut handed_back = Vec::new();
        for k in 1..=4 {
            tx.store_with(|old| {
                handed_back.extend(old);
                k
            });
        }
        assert!(handed_back.contains(&0), "{handed_back:?}");
    }

    /// A table of handles indexes with a shift only while a handle is 64
    /// bytes; the timing check's row workloads were measured with it.
    #[test]
    fn a_handle_is_64_bytes() {
        use std::mem::size_of;
        assert_eq!(
            (size_of::<Latest<u64>>(), size_of::<Shared<u64>>()),
            (64, 64)
        );
    }

    /// A cell for windows A and B, read in B through `rows`, and a third
    /// window C, which can subscribe only once B's slot is released.
    fn three_windows() -> (
        Latest<u64>,
        latest::LatestTx<u64>,
        Latest<u64>,
        Rows,
        Changes,
    ) {
        let (a, b, c) = (
            Changes::new(8, || {}),
            Changes::new(8, || {}),
            Changes::new(8, || {}),
        );
        let (cell, tx) = Latest::with_windows(&a, 2, 0_u64);
        let rows = Rows::new(&b);
        let in_b = cell.subscribe(&b).expect("a free slot");
        (cell, tx, in_b, rows, c)
    }

    #[test]
    fn the_take_after_a_drop_releases_the_slot() {
        let (cell, _tx, in_b, mut rows, c) = three_windows();
        assert_eq!(rows.latest(&in_b), 0);
        assert!(rows.take(|_| {}), "the subscription marks B");
        assert!(cell.subscribe(&c).is_err(), "both slots are taken");
        drop(in_b);
        assert!(rows.take(|_| {}), "the drop marks B");
        assert!(cell.subscribe(&c).is_ok(), "B's slot is released");
    }

    #[test]
    fn a_drop_whose_mark_joins_a_stores_is_released() {
        let (cell, mut tx, in_b, mut rows, c) = three_windows();
        assert!(rows.take(|_| {}));
        tx.store(1);
        drop(in_b);
        assert!(rows.take(|_| {}));
        assert!(cell.subscribe(&c).is_ok());
    }

    #[test]
    fn a_drop_before_any_take_is_released() {
        let (cell, _tx, in_b, mut rows, c) = three_windows();
        drop(in_b);
        assert!(rows.take(|_| {}));
        assert!(cell.subscribe(&c).is_ok());
    }

    /// A revival leaves its drop's entry stale, a clone keeps the
    /// subscription, and only the last handle's drop releases.
    #[test]
    fn only_the_last_handles_drop_releases() {
        let (cell, _tx, in_b, mut rows, c) = three_windows();
        let b = rows.changes().clone();
        assert!(rows.take(|_| {}));
        drop(in_b);
        let in_b = cell.subscribe(&b).expect("B revives its slot");
        assert!(rows.take(|_| {}));
        assert!(
            cell.subscribe(&c).is_err(),
            "the stale entry released nothing"
        );
        let again = in_b.clone();
        drop(in_b);
        assert!(!rows.take(|_| {}), "a clone holds the subscription");
        assert_eq!(rows.latest(&again), 0);
        drop(again);
        assert!(rows.take(|_| {}));
        assert!(cell.subscribe(&c).is_ok());
    }

    #[test]
    #[should_panic(expected = "a change set has one row table")]
    fn a_second_table_over_one_change_set_is_refused() {
        let changes = Changes::new(8, || {});
        // A table may replace one that is gone.
        drop(Rows::new(&changes));
        let _rows = Rows::new(&changes);
        let _second = Rows::new(&changes);
    }

    #[test]
    #[should_panic(expected = "only its own window's cells")]
    fn a_cell_of_another_window_is_refused() {
        let (ours, theirs) = (Changes::new(8, || {}), Changes::new(8, || {}));
        let (cell, _) = Latest::new(&theirs, 1_u8);
        let _ = Rows::new(&ours).latest(&cell);
    }
}
