//! What the worker hands the UI: a [`Publication`] (the order, its inverse,
//! the count and the totals), boxed and carried through the window's inbox
//! as a [`PubMsg`].
//!
//! Boxes recycle: the UI's apply swaps the new box into its state and
//! leaves the one it showed in the inbox's slot, which a later push hands
//! back to the worker to fill again. Four boxes cycle (the one shown, one
//! in each of the inbox's two buffers, and the worker's spare), and none
//! allocates once its lists have reached their working size.

use std::sync::Arc;

use kui_core::cells::NO_ROW;

use crate::link::Link;
use crate::spec::{MAX_TOTALS, SortSpec};

/// Which order a box holds: the engine that built it and that engine's
/// count of rebuilds. The default names no engine's order, so a box never
/// filled, and one another engine filled, are copied into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OrderVersion {
    /// The engine's number, unique in the process (from 1).
    pub(crate) engine: u64,
    /// Bumped whenever the engine rebuilds its order.
    pub(crate) rebuild: u64,
}

/// One ordering of the rows, as the worker published it.
///
/// The order holds the keys the query keeps, sorted; the inverse maps a
/// key to its position. Both are as of [`Self::seq`]: a key written later
/// may sit at its old position until the next publication.
#[derive(Default)]
pub struct Publication {
    /// Positions to keys.
    order: Vec<u32>,
    /// Keys to positions, [`NO_ROW`] for a key not in the order; it covers
    /// every key in the order, and may stop short of the highest key the
    /// worker has seen.
    pos: Vec<u32>,
    /// Exact sums over the kept rows, in `i128`.
    totals: [i128; MAX_TOTALS],
    /// The sort the order follows.
    sort: SortSpec,
    /// Keys present in this order and the last one applied may have
    /// changed their relative order.
    reordered: bool,
    /// The query changed since the last publication the worker pushed.
    refiltered: bool,
    /// The keys removed since the last publication the worker pushed.
    released: Vec<u32>,
    /// This publication's number: 1, 2, ... (0 for a box never filled).
    seq: u64,
    /// The order that `order` and `pos` hold: a fill whose box holds the
    /// current one copies none.
    pub(crate) version: OrderVersion,
    /// The worker's link, set by every fill: the apply stores `seq` there.
    pub(crate) link: Option<Arc<Link>>,
}

impl Publication {
    /// Positions to keys: the keys the query keeps, in the sort's order.
    #[must_use]
    pub fn order(&self) -> &[u32] {
        &self.order
    }

    /// How many keys the order holds.
    #[must_use]
    pub fn count(&self) -> u32 {
        self.order.len() as u32
    }

    /// Keys to positions: [`NO_ROW`] for a key not in the order. Keys at or
    /// past its length are not in the order either.
    #[must_use]
    pub fn pos(&self) -> &[u32] {
        &self.pos
    }

    /// `key`'s position in the order, if the order holds it.
    #[must_use]
    pub fn pos_of(&self, key: u32) -> Option<u32> {
        match self.pos.get(key as usize) {
            Some(&at) if at != NO_ROW => Some(at),
            _ => None,
        }
    }

    /// The totals over the kept rows, exact, in the spec's minor units: the
    /// first `RowSpec::totals_len` entries; the rest are 0.
    #[must_use]
    pub const fn totals(&self) -> &[i128; MAX_TOTALS] {
        &self.totals
    }

    /// The sort the order follows (the head's indicator).
    #[must_use]
    pub const fn sort(&self) -> SortSpec {
        self.sort
    }

    /// Whether keys present both in this order and in the last one the UI
    /// applied may have changed their relative order: on a sort change, or
    /// when such a key's place moved. False means only inserts, removes
    /// and value changes that kept every key's place: the UI may anchor
    /// the view by the key at its top.
    #[must_use]
    pub const fn reordered(&self) -> bool {
        self.reordered
    }

    /// Whether the query changed since the last publication the UI applied.
    /// Unlike a few inserts and removes, that may leave out every row in
    /// view, so a view that finds none of them here starts afresh.
    #[must_use]
    pub const fn refiltered(&self) -> bool {
        self.refiltered
    }

    /// The keys removed since the last publication. The UI drops them from
    /// its selection and watched rows. The worker frees them (the row table
    /// may hand them out again) once the UI has applied this publication;
    /// a key a slot still shows stays the slot's until the slot moves off
    /// it. The apply must name none of them in a slot assignment or a row
    /// read: none is in this order.
    #[must_use]
    pub fn released(&self) -> &[u32] {
        &self.released
    }

    /// This publication's number, counting from 1.
    #[must_use]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Fill this box's order and inverse from `order`, version `version`,
    /// unless it holds that version already: then it copies nothing.
    /// Returns whether it copied. `keys` is how many keys the inverse
    /// covers.
    pub(crate) fn hold_order(&mut self, order: &[u32], version: OrderVersion, keys: usize) -> bool {
        if self.version == version {
            return false;
        }
        self.order.clear();
        self.order.extend_from_slice(order);
        self.pos.clear();
        self.pos.resize(keys, NO_ROW);
        for (at, &key) in order.iter().enumerate() {
            self.pos[key as usize] = at as u32;
        }
        self.version = version;
        true
    }

    /// Link this box to the worker that fills it. A box the UI showed from
    /// another worker before comes back here with that one's link: its
    /// apply would tell the wrong worker.
    pub(crate) fn link_to(&mut self, link: &Arc<Link>) {
        if !self.link.as_ref().is_some_and(|had| Arc::ptr_eq(had, link)) {
            self.link = Some(Arc::clone(link));
        }
    }

    /// Number this box `seq` (the timing frames' apply, which refills
    /// nothing else).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) const fn set_seq(&mut self, seq: u64) {
        self.seq = seq;
    }

    /// Fill the rest: everything but the order.
    pub(crate) fn hold_rest(
        &mut self,
        totals: &[i128; MAX_TOTALS],
        sort: SortSpec,
        (reordered, refiltered): (bool, bool),
        released: &[u32],
        seq: u64,
    ) {
        self.totals = *totals;
        self.sort = sort;
        self.reordered = reordered;
        self.refiltered = refiltered;
        self.released.clear();
        self.released.extend_from_slice(released);
        self.seq = seq;
    }
}

impl std::fmt::Debug for Publication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Publication")
            .field("seq", &self.seq)
            .field("count", &self.order.len())
            .field("sort", &self.sort)
            .field("reordered", &self.reordered)
            .field("refiltered", &self.refiltered)
            .field("released", &self.released.len())
            .finish_non_exhaustive()
    }
}

/// The inbox event that carries a [`Publication`] to the UI thread.
///
/// Its default holds an empty box: the UI's first shown publication, and
/// the worker's first boxes. The worker fills events through the inbox's
/// pooled payloads (`InboxTx::try_push_with`), so a box the UI retired
/// comes back to it.
#[derive(Default)]
pub struct PubMsg(pub(crate) Box<Publication>);

impl PubMsg {
    /// The UI's apply, its one call: swap the new publication into `shown`
    /// and leave the retired one here (it goes back to the worker), then
    /// tell the worker this publication is applied. One swap, one atomic
    /// store and one atomic swap; it nudges the worker (a short lock on the
    /// row table) only when the worker asked for a wake. It allocates
    /// nothing and takes no other lock.
    ///
    /// Apply each event once, as an inbox drain does.
    pub fn take_into(&mut self, shown: &mut Box<Publication>) {
        std::mem::swap(&mut self.0, shown);
        if let Some(link) = &shown.link {
            link.applied_now(shown.seq);
        }
    }

    /// The publication this event carries (before [`Self::take_into`]), or
    /// the retired one (after).
    #[must_use]
    pub fn publication(&self) -> &Publication {
        &self.0
    }
}

impl std::fmt::Debug for PubMsg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PubMsg").field(&self.0).finish()
    }
}
