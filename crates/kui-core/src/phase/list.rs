//! The lease's method for lists and tables at any size: a row
//! table's drain owned by a state.
//!
//! A [`RowTable`](crate::cells::RowTable) keeps its rows off the UI
//! thread's cells; the state that shows them holds a cell per slot. The
//! window's ingest drains the table's dirty slots into those cells each
//! frame, within the window's budget, as it drains an owned inbox or latest
//! map. A write to a row no slot shows touches neither the state nor the
//! window.

use super::{Ingest, Lease, Marks, StateId, StateKey, States};
use crate::cells::{CellId, RowFeed};
use crate::inbox::Budget;

/// A row table's drain a state owns.
struct OwnedRows<R, S> {
    feed: RowFeed<R>,
    state: StateId<S>,
    apply: fn(&mut S, &mut Marks, u32, &R),
}

impl<R: Copy + PartialEq + Send + 'static, S: Send + 'static> Ingest for OwnedRows<R, S> {
    fn drain(&mut self, budget: Budget, states: &mut States, marks: &mut Marks) -> usize {
        let apply = self.apply;
        match states.get_mut(self.state) {
            Some(state) => {
                self.feed
                    .drain(budget, |slot, row| apply(state, marks, slot, row))
                    .applied
            }
            // Not reached, as for an inbox: removing a state drops what it
            // owns.
            None => self.feed.drain(budget, |_, _| {}).applied,
        }
    }

    fn owner(&self) -> StateKey {
        self.state.key()
    }

    fn id(&self) -> CellId {
        self.feed.id()
    }
}

impl Lease<'_> {
    /// Give state `state` the drain of a row table, `feed`: each frame's
    /// ingest applies its dirty slots' rows to the state through `apply`
    /// (the slot and its row), within the window's budget, as an owned
    /// inbox's events. Removing the state drops the drain, which closes the
    /// table.
    ///
    /// # Panics
    ///
    /// If `feed` is another window's, or `state` was removed.
    pub fn own_row_table<R: Copy + PartialEq + Send + 'static, S: Send + 'static>(
        &mut self,
        feed: RowFeed<R>,
        state: StateId<S>,
        apply: fn(&mut S, &mut Marks, u32, &R),
    ) {
        assert!(
            feed.is_in(self.phases.changes()),
            "a window owns only its own row tables"
        );
        assert!(
            self.phases.states.get(state).is_some(),
            "own_row_table for {state:?}, which was removed"
        );
        let phases = &mut *self.phases;
        phases.inboxes.insert(
            &mut phases.states,
            Box::new(OwnedRows { feed, state, apply }),
        );
    }
}
