//! A worker-ordered table's rows: they live in a row table
//! ([`kui_core::cells::RowTable`]), ordered by a data worker
//! ([`kui_data::Worker`]), and show through one cell a pool slot in the
//! app's state (design 1.5 §3.6).

use std::fmt;

use kui_core::cells::{Local, NO_ROW, RowError, RowSlots};
use kui_core::phase::Marks;
use kui_data::PubMsg;

use crate::state::TableState;

/// What a fed table's writers reach in the app's state at once: its
/// [`TableState`], its slot cells and the row table's slots.
pub struct FedParts<'s, R> {
    /// The table's state ([`TableState::fed`]).
    pub table: &'s mut TableState,
    /// One cell a pool slot.
    pub cells: &'s mut [Local<R>],
    /// The row table's slots ([`kui_core::cells::RowTable::slots`]).
    pub slots: &'s mut RowSlots<R>,
}

/// One cell of a fed table's cells by its index: the getter a cursor
/// cell's `LensAt` reads it with.
type CellAt<S, R> = fn(&S, u32) -> &Local<R>;

/// Where a fed table's state, slot cells and row table slots live in the
/// app's window state `S`.
///
/// It also gives the row a slot shows while it waits for its key's. Keep it
/// in a `static`: the table ([`crate::Source::fed`]) and the app's two
/// applies name the same one, and the table keeps a copy of its `fn`s,
/// which it compares by address. A `static`'s are the same wherever it is
/// read; a `const` is made at each use, where two codegen units may give
/// one `fn` two addresses, and an unequal source rebuilds the table at each
/// rebuild of its parent.
///
/// ```ignore
/// kui_core::state! { pub struct App {
///     table: TableState,                     // TableState::fed(cx, POOL, ROW_H)
///     item_cells: Box<[Local<Item>]>,        // one a pool slot
///     item_rows: Untracked<RowSlots<Item>>,  // the row table's slots
/// } }
/// static ITEMS: FedSource<App, Item> = FedSource::new(
///     |s| &s.item_cells,
///     |s| FedParts { table: &mut s.table, cells: &mut s.item_cells, slots: s.item_rows.get_mut() },
///     || Item::EMPTY,
/// );
/// // setup:
/// lease.own_row_table(rows.feed, app, |s, m, slot, row| ITEMS.drained(s, m, slot, row));
/// lease.own_inbox(worker_out, app, |s, m, msg| ITEMS.apply(s, m, msg));
/// // view:
/// ui.add(Table::new(&COLS, Source::fed(App::table(app), &ITEMS), item_cell, item_ink));
/// ```
pub struct FedSource<S, R> {
    cells: fn(&S) -> &[Local<R>],
    parts: for<'s> fn(&'s mut S) -> FedParts<'s, R>,
    /// A `fn`, not the row: a source is shared with the table's nodes, which
    /// ask `Send` of their rows only.
    blank: fn() -> R,
    /// [`Self::settle_now`], made where `R`'s bounds hold, so the table's
    /// nodes (which ask `R: Send` only) can settle.
    settle: fn(&Self, &mut S, &mut Marks),
    /// The cursor's cell ([`Self::with_cursor_cell`]): its index among the
    /// cells, past the pool, and the getter [`crate::Source::cursor_row`]'s
    /// `LensAt` reads it with.
    cursor: Option<(u32, CellAt<S, R>)>,
}

impl<S, R> FedSource<S, R> {
    /// Slot `slot`'s cell.
    #[inline]
    pub(crate) fn cell<'s>(&self, state: &'s S, slot: u16) -> &'s Local<R> {
        &(self.cells)(state)[usize::from(slot)]
    }

    /// The cursor's cell: its index and getter, if the source keeps one.
    pub(crate) const fn cursor_cell(&self) -> Option<(u32, CellAt<S, R>)> {
        self.cursor
    }

    /// Settle the slots the writers re-keyed since the last settle: blank
    /// each one's cell, then show its new key in the row table, which fills
    /// the cell with the key's newest row.
    #[inline]
    pub(crate) fn settle(&self, state: &mut S, marks: &mut Marks) {
        (self.settle)(self, state, marks);
    }

    /// Bind the table to this source's cursor cell, or to none: Rows' Build
    /// does, before its settle, so a source swapped in with no cell drops
    /// the one the last source kept, and a settle of a source with none
    /// tests nothing more.
    pub(crate) fn bind_mirror(&self, state: &mut S) {
        let at = self.cursor.map(|(at, _)| at);
        (self.parts)(state).table.set_mirror(at);
    }
}

impl<S, R: Copy + PartialEq + Send + 'static> FedSource<S, R> {
    /// A fed table's rows: the slot cells' getter, the getter of the
    /// table's parts together ([`FedParts`]), and the row a slot shows
    /// while it waits for its key's (the app's sentinel row, as `|| ROW`).
    ///
    /// Both getters must reach the same cells, and `parts` the
    /// [`TableState`] the table's lens names: nothing checks it. The cells
    /// and the row table's pool hold at least the table's slots (the `pool`
    /// of [`TableState::fed`]), or a settle panics on an index.
    #[must_use]
    pub const fn new(
        cells: fn(&S) -> &[Local<R>],
        parts: for<'s> fn(&'s mut S) -> FedParts<'s, R>,
        blank: fn() -> R,
    ) -> Self {
        Self {
            cells,
            parts,
            blank,
            settle: Self::settle_now,
            cursor: None,
        }
    }

    /// Keep the cursor's row in one more cell, `cells[at]` (`at` at least
    /// the pool: the cells hold `at + 1` or more), which
    /// [`crate::Source::cursor_row`] names for good: a detail pane reads the
    /// cursor's row there wherever its slot is, and repaints when the row
    /// or the cursor changes. `cell` is the getter of one cell by index
    /// (`|s, i| &s.cells[i as usize]`).
    ///
    /// The row is copied once a change: when the cursor moves or its row
    /// comes into another slot (at a settle), and with each drain of its
    /// row; never at rest. It is the blank row while no slot shows the
    /// cursor's row: no cursor, a filter that hides it, no spare slot to
    /// watch it in, or a slot still waiting for it. A writer that holds the
    /// table only ([`TableState::select`] and the like) moves it at the
    /// table's next Build, as it does the slots; [`crate::Source`]'s
    /// writers at once. A writer through another source of the same table,
    /// one that keeps no cell, leaves the cell as it is until the next
    /// settle through this one.
    #[must_use]
    pub const fn with_cursor_cell(mut self, cell: fn(&S, u32) -> &Local<R>, at: u32) -> Self {
        self.cursor = Some((at, cell));
        self
    }

    fn settle_now(&self, state: &mut S, marks: &mut Marks) {
        let FedParts {
            table,
            cells,
            slots,
        } = (self.parts)(state);
        // A source with no cursor cell settles its slots alone: Rows' next
        // Build unbinds a cell another source left (`bind_mirror`).
        let Some((at, _)) = self.cursor else {
            if table.owes_slots() {
                self.settle_slots(table, cells, slots, marks);
            }
            return;
        };
        assert!(
            (at as usize) < cells.len() && at >= table.slots_len().into(),
            "FedSource::with_cursor_cell: cell {at} is not past the pool and among the cells"
        );
        table.set_mirror(Some(at));
        if !table.owes() {
            return;
        }
        self.settle_slots(table, cells, slots, marks);
        // The cursor's cell follows the slot that now shows the cursor's
        // row, by the row table's word for it.
        if let Some(from) = table.remirror(|slot| slots.key(slot)) {
            let row = match cells.get_mut(from as usize) {
                Some(cell) => *cell.current(),
                None => (self.blank)(),
            };
            cells[at as usize].set(marks, row);
            copied();
        }
    }

    fn settle_slots(
        &self,
        table: &mut TableState,
        cells: &mut [Local<R>],
        slots: &mut RowSlots<R>,
        marks: &mut Marks,
    ) {
        let mut pairs = table.take_rekeyed();
        // A slot re-keyed away and back between two settles shows its key in
        // the row table still, and its cell that key's newest row: `assign`
        // would leave it as it is, so it keeps its cell.
        pairs.retain(|&(slot, key)| slots.key(slot).unwrap_or(NO_ROW) != key);
        if pairs.is_empty() {
            // Every slot came back to the key it shows: no `assign`, so no
            // lock of the row table.
            table.settled(pairs);
            return;
        }
        // Each slot shows no row of its old key from here on, whether the
        // row table fills it now or at its key's next write (an `assign`
        // without the table's lock may give up a slot's read).
        let blank = (self.blank)();
        for &(slot, _) in &pairs {
            cells[slot as usize].set(marks, blank);
        }
        // Every key here is in the order applied last, so none is released
        // (the worker frees only keys a publication released).
        let (hold, refuse) = knobs();
        let assigned = if refuse {
            Err(RowError::Unknown)
        } else {
            slots.assign(&pairs, |slot, row| {
                if slot != hold {
                    cells[slot as usize].set(marks, *row);
                }
            })
        };
        debug_assert!(
            assigned.is_ok() || refuse,
            "a fed table assigned a key the row table does not hold: {assigned:?}"
        );
        if assigned.is_err() {
            // Nothing was shown: the slots show none, blank, and the next
            // realize names their keys again.
            for pair in &mut pairs {
                pair.1 = NO_ROW;
            }
            let _ = slots.assign(&pairs, |_, _| {});
            table.unsettled(&pairs);
        }
        table.settled(pairs);
    }

    /// The app's publication apply, for `Lease::own_inbox` on the worker's
    /// publications: swap the publication in (the retired one goes back to
    /// the worker), then the cursor, the order the head marks, the count,
    /// the anchor, a reveal made for the same frame, the window and its
    /// slots (design 1.5 §3.6.3). After another query the view goes where
    /// [`crate::RowsChange::Filtered`] says.
    ///
    /// # Panics
    ///
    /// If the [`TableState`] is not a fed one ([`TableState::fed`]).
    pub fn apply(&self, state: &mut S, marks: &mut Marks, msg: &mut PubMsg) {
        (self.parts)(state).table.apply_publication(marks, msg);
        self.settle_now(state, marks);
    }

    /// The app's row table drain, for `Lease::own_row_table`: slot `slot`'s
    /// newest row into its cell (marks only on a change).
    pub fn drained(&self, state: &mut S, marks: &mut Marks, slot: u32, row: &R) {
        let FedParts { table, cells, .. } = (self.parts)(state);
        if let Some(cell) = cells.get_mut(slot as usize) {
            cell.set(marks, *row);
        }
        // The cursor's row into its cell too: the slot the last settle saw
        // it in (one compare a row).
        if let Some((at, _)) = self.cursor
            && table.mirror_slot() == slot
            && let Some(cell) = cells.get_mut(at as usize)
        {
            cell.set(marks, *row);
            copied();
        }
    }
}

/// The test knobs on this thread, read once a settle: the slot whose row
/// `assign` hands a test holds ([`hold_row`]), `u32::MAX` for none, and
/// whether the row table refuses the settle ([`refuse_assign`]).
#[inline]
fn knobs() -> (u32, bool) {
    #[cfg(any(test, feature = "testing"))]
    if HOLDING.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        return (
            HOLD.with(std::cell::Cell::get),
            REFUSE.with(std::cell::Cell::get),
        );
    }
    (u32::MAX, false)
}

/// Count a copy into the cursor's cell ([`cursor_copies`]).
#[inline]
fn copied() {
    #[cfg(any(test, feature = "testing"))]
    COPIES.with(|n| n.set(n.get() + 1));
}

/// Testing: the rows copied into a cursor cell
/// ([`FedSource::with_cursor_cell`]) on this thread so far.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn cursor_copies() -> u64 {
    COPIES.with(std::cell::Cell::get)
}

/// The threads that turned a knob on ([`hold_row`], [`refuse_assign`]).
#[cfg(any(test, feature = "testing"))]
static HOLDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(test, feature = "testing"))]
thread_local! {
    static HOLD: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    static REFUSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static COPIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count a knob turned on or off on this thread.
#[cfg(any(test, feature = "testing"))]
fn turn(was: bool, on: bool) {
    match (was, on) {
        (false, true) => {
            HOLDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        (true, false) => {
            HOLDING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
        _ => {}
    }
}

/// Testing: on this thread, each settle is refused until `false`.
///
/// The row table refuses a key it does not hold that way. The settle's
/// slots then show none, blank, and the next realize names their keys
/// again (the book goes stale).
#[cfg(any(test, feature = "testing"))]
pub fn refuse_assign(on: bool) {
    let was = REFUSE.with(|r| r.replace(on));
    turn(was, on);
}

/// Testing: on this thread, a settle leaves slot `slot`'s cell as it blanked
/// it, as an `assign` without the row table's lock may when it gives up a
/// read, until `None`. The row comes with the drain after.
#[cfg(any(test, feature = "testing"))]
pub fn hold_row(slot: Option<u32>) {
    let slot = slot.unwrap_or(u32::MAX);
    let was = HOLD.with(|h| h.replace(slot));
    turn(was != u32::MAX, slot != u32::MAX);
}

impl<S, R> Clone for FedSource<S, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, R> Copy for FedSource<S, R> {}

impl<S, R> PartialEq for FedSource<S, R> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::fn_addr_eq(self.cells, other.cells)
            && std::ptr::fn_addr_eq(self.parts, other.parts)
            && std::ptr::fn_addr_eq(self.blank, other.blank)
            && match (self.cursor, other.cursor) {
                (None, None) => true,
                (Some((a, f)), Some((b, g))) => a == b && std::ptr::fn_addr_eq(f, g),
                _ => false,
            }
    }
}

impl<S, R> fmt::Debug for FedSource<S, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FedSource")
            .field("cells", &(self.cells as *const ()))
            .field("parts", &(self.parts as *const ()))
            .finish_non_exhaustive()
    }
}
