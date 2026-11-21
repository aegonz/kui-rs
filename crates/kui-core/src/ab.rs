//! The frames of `kui-render-bench ab`'s `core/` workloads. Not API.
//!
//! The timing check builds base's copy of the tool's workloads against
//! head's crates, so a workload that called the cells' constructors and
//! reads itself would stop building when a PR changes them. The workloads
//! call these loads instead: a PR that changes the cells changes the
//! bodies here, and the check measures it as a product change.

use crate::cells::{Changes, Latest, LatestTx, Local, Rows, Shared, SharedTx};
use crate::inbox::{Budget, Inbox, InboxTx, Overflow};
use crate::phase::Marks;

/// Ticks pushed and drained per [`CellStore`] frame.
const BURST: u64 = 64;

/// `core/cell_store`'s cells and frame.
///
/// Per frame: a store of each cell kind, one inbox burst of 64 ticks
/// pushed, the window's drain (the changed bits taken and the rows
/// captured), a read of each cell (the local's edit marked, the others
/// from their rows), and the burst drained whole. Writer and reader run on
/// the calling thread, and the wake does nothing.
pub struct CellStore {
    rows: Rows,
    marks: Marks,
    local: Local<[u64; 4]>,
    latest: Latest<(f64, u64)>,
    latest_tx: LatestTx<(f64, u64)>,
    shared: Shared<Vec<u64>>,
    shared_tx: SharedTx<Vec<u64>>,
    inbox: Inbox<(u64, u64)>,
    inbox_tx: InboxTx<(u64, u64)>,
    sum: u64,
}

impl CellStore {
    /// The cells, each written once by its constructor.
    #[must_use]
    pub fn new() -> Self {
        let changes = Changes::new(64, || {});
        // A local's source id starts past the cells' (a window's
        // `Config::cells`).
        let local = Local::tracked([0_u64; 4], 64);
        let (latest, latest_tx) = Latest::new(&changes, (0.0_f64, 0_u64));
        let (shared, shared_tx) = Shared::new(&changes, vec![0_u64; 64]);
        let (inbox, inbox_tx) = Inbox::new(&changes, 256, Overflow::Block);
        Self {
            rows: Rows::new(&changes),
            marks: Marks::new(),
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            inbox,
            inbox_tx,
            sum: 0,
        }
    }

    /// Frame `k`; returns the running sum of what it read.
    ///
    /// # Panics
    ///
    /// Never: the inbox stays open while `self` lives.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let Self {
            rows,
            marks,
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            inbox,
            inbox_tx,
            sum,
        } = self;
        local.edit(marks, |value| value[0] = k);
        latest_tx.store((k as f64, k));
        shared_tx.store_with(|old| {
            let mut rows = old.unwrap_or_default();
            rows.clear();
            rows.resize(64, k);
            rows
        });
        for tick in 0..BURST {
            inbox_tx.push((k, tick)).expect("the inbox is open");
        }
        rows.take(|id| *sum = sum.wrapping_add(id.index() as u64));
        *sum = sum.wrapping_add(local.value()[0]);
        *sum = sum.wrapping_add(rows.latest(latest).1);
        *sum = sum.wrapping_add(rows.shared(shared)[63]);
        inbox.drain(Budget::UNLIMITED, |(_, tick)| {
            *sum = sum.wrapping_add(*tick)
        });
        marks.clear();
        *sum
    }
}

impl Default for CellStore {
    fn default() -> Self {
        Self::new()
    }
}

/// `core/cell_store_equal`'s cells and frame.
///
/// Per frame: a store of each value cell kind, each equal to the cell's
/// value (a `Local` set, a `Latest` store, and a `Shared` store of 64
/// words refilled in a recycled buffer and compared whole), the window's
/// drain, which finds nothing changed, and a read of each cell. An equal
/// store marks nothing, so the frame is the compares, the empty drain and
/// the reads. Writer and reader run on the calling thread.
pub struct CellStoreEqual {
    rows: Rows,
    marks: Marks,
    local: Local<[u64; 4]>,
    latest: Latest<(f64, u64)>,
    latest_tx: LatestTx<(f64, u64)>,
    shared: Shared<Vec<u64>>,
    shared_tx: SharedTx<Vec<u64>>,
    sum: u64,
}

/// The value every [`CellStoreEqual`] store writes.
const EQUAL: u64 = 7;

impl CellStoreEqual {
    /// The cells, each holding the value every frame stores, each with its
    /// row from a first read.
    #[must_use]
    pub fn new() -> Self {
        let changes = Changes::new(64, || {});
        let local = Local::tracked([EQUAL; 4], 64);
        let (latest, latest_tx) = Latest::new(&changes, (EQUAL as f64, EQUAL));
        let (shared, shared_tx) = Shared::new(&changes, vec![EQUAL; 64]);
        let rows = Rows::new(&changes);
        let sum = rows.latest(&latest).1 + rows.shared(&shared)[63];
        Self {
            rows,
            marks: Marks::new(),
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            sum,
        }
    }

    /// Frame `k`; returns the running sum of what it read.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let Self {
            rows,
            marks,
            local,
            latest,
            latest_tx,
            shared,
            shared_tx,
            sum,
        } = self;
        local.set(marks, [EQUAL; 4]);
        latest_tx.store((EQUAL as f64, EQUAL));
        // The equal value stays in the free slot, which hands it back
        // next frame: after the first frame nothing allocates.
        shared_tx.store_with(|old| {
            let mut value = old.unwrap_or_default();
            value.clear();
            value.resize(64, EQUAL);
            value
        });
        rows.take(|id| *sum = sum.wrapping_add(id.index() as u64));
        *sum = sum.wrapping_add(local.value()[0]);
        *sum = sum.wrapping_add(rows.latest(latest).1);
        *sum = sum.wrapping_add(rows.shared(shared)[63]);
        *sum = sum.wrapping_add(k);
        marks.clear();
        *sum
    }
}

impl Default for CellStoreEqual {
    fn default() -> Self {
        Self::new()
    }
}

/// `core/rows_*`'s cells, rows and frame.
///
/// A window's cell rows over `cells` cells, half `Latest` (one word) and
/// half `Shared`, each with its row from a first read. Per frame, `stored`
/// cells of each kind are stored, the drain captures them, and each changed
/// cell is read twice from its row.
pub struct RowsLoad {
    latest: Vec<Latest<u64>>,
    latest_tx: Vec<LatestTx<u64>>,
    shared: Vec<Shared<[u64; 8]>>,
    shared_tx: Vec<SharedTx<[u64; 8]>>,
    rows: Rows,
    stored: usize,
    sum: u64,
}

impl RowsLoad {
    /// `cells` cells (an even number), `stored` of each kind stored a frame.
    #[must_use]
    pub fn new(cells: usize, stored: usize) -> Self {
        let changes = Changes::new(cells, || {});
        let half = cells / 2;
        // No starting value equals a later store, which would skip it.
        let (latest, latest_tx): (Vec<_>, Vec<_>) =
            (0..half).map(|_| Latest::new(&changes, u64::MAX)).unzip();
        let (shared, shared_tx): (Vec<_>, Vec<_>) = (0..half)
            .map(|_| Shared::new(&changes, [u64::MAX; 8]))
            .unzip();
        let rows = Rows::new(&changes);
        let mut sum = 0_u64;
        for (latest, shared) in latest.iter().zip(&shared) {
            sum = sum.wrapping_add(rows.latest(latest) ^ rows.shared(shared)[7]);
        }
        Self {
            latest,
            latest_tx,
            shared,
            shared_tx,
            rows,
            stored,
            sum,
        }
    }

    /// Frame `k`; returns the running sum of what it read.
    #[inline]
    pub fn frame(&mut self, k: u64) -> u64 {
        let half = self.latest.len();
        let first = k as usize * self.stored;
        let mut sum = self.sum;
        for n in 0..self.stored {
            let cell = (first + n) % half;
            self.latest_tx[cell].store(k);
            self.shared_tx[cell].store([k; 8]);
        }
        self.rows
            .take(|id| sum = sum.wrapping_add(id.index() as u64));
        for _ in 0..2 {
            for n in 0..self.stored {
                let cell = (first + n) % half;
                sum = sum
                    .wrapping_add(self.rows.latest(&self.latest[cell]))
                    .wrapping_add(self.rows.shared(&self.shared[cell])[7]);
            }
        }
        self.sum = sum;
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::{BURST, CellStore, CellStoreEqual, EQUAL, RowsLoad};

    /// Each frame reads `k` from each of the three value cells, takes the
    /// three cells it wrote (ids 0, 1 and 2, made in that order) and drains
    /// the burst's ticks.
    #[test]
    fn cell_store_reads_what_it_wrote() {
        let mut load = CellStore::new();
        let ticks: u64 = (0..BURST).sum();
        let mut expected = 0_u64;
        for k in 1..=10 {
            // The ids 0, 1 and 2 sum to 3.
            expected += 3 * k + 3 + ticks;
            assert_eq!(load.frame(k), expected, "frame {k}");
        }
    }

    /// Each frame's stores are equal, so its drain takes no id, and it
    /// reads the three cells' `EQUAL`s plus `k`.
    #[test]
    fn cell_store_equal_takes_nothing() {
        let mut load = CellStoreEqual::new();
        let mut expected = 2 * EQUAL;
        for k in 1..=10 {
            expected += 3 * EQUAL + k;
            assert_eq!(load.frame(k), expected, "frame {k}");
        }
    }

    /// Each frame takes the ids of the cells it stored (`Latest` ids
    /// `0..half`, then `Shared` ids `half..cells`), and reads each of them
    /// twice from its row, `k` each time. The constructor's first reads
    /// cancel (`MAX ^ MAX`).
    #[test]
    fn rows_load_takes_and_reads_what_it_stored() {
        let (cells, stored) = (16, 3);
        let half = cells / 2;
        let mut load = RowsLoad::new(cells, stored);
        let mut expected = 0_u64;
        for k in 1..=10_u64 {
            let first = k as usize * stored;
            for n in 0..stored {
                let cell = ((first + n) % half) as u64;
                expected += cell + (half as u64 + cell) + 4 * k;
            }
            assert_eq!(load.frame(k), expected, "frame {k}");
        }
    }
}
