//! The state cells the app writes: `Local`, `Latest` and `Shared`.
//!
//! Three of the four write primitives (ADR-048 §2; the fourth is the
//! [`crate::inbox`], with its keyed sibling [`crate::latest_map`]), chosen
//! by the shape of the data:
//! - [`Local<T>`]: owned by the UI thread inside a state, and mutated in
//!   place during ingest or a phase's queued write; no lock, no atomic, no
//!   copy. Its edits mark its readers through the window's `Marks`.
//! - [`Latest<T>`]: a small `Copy` value written off the UI thread through
//!   a sequence lock (one word: a plain atomic); a read returns a copy.
//! - [`Shared<T>`]: a rare, large value written off the UI thread and read
//!   in place, published like `ArcSwap` with its old values recycled.
//!
//! A table too large for a cell per row keeps its rows in a [`RowTable`]
//! (any thread writes them) and shows them through a pool of slot cells.
//!
//! A write equal to the cell's value marks nothing (design.md §2): a
//! `Local::set` and a `Latest` or `Shared` store compare before they mark,
//! on the writer's own thread. [`ByPtr`] makes a shared payload's compare
//! one pointer compare; `SharedTx::publish` skips the compare.
//!
//! Every off-thread write sets its cell's bit in the window's [`Changes`];
//! the first one after a drain wakes the window once. The writer walks no
//! routes and calls no app code. The window reads cells through its
//! [`Rows`]: the drain captures each changed cell's value into its row, so
//! every read in a frame, and every output retained from an earlier one,
//! shows one value per cell (ADR-048 §3).
//!
//! A tracked read happens only in a phase (`phase::Rd`), which records the
//! reader's edge; an untracked read outside the phases takes the window's
//! `phase::Lease` (`get`). No writer context holds a lease, so phase code
//! cannot read a tracked cell untracked.
//!
//! A cell made for several windows (`with_windows`) is read in each
//! through that window's own handle, which `subscribe` makes later; see
//! `marks`.
//! A store or read allocates nothing; `tests/allocations.rs` holds that,
//! and `tests/loom_cells.rs` checks the cross-thread protocols.
//!
//! No cell carries a durability tier (ADR-049, "Other rulings adopted with
//! the plan").

mod by_ptr;
mod changed;
mod latest;
mod local;
mod marks;
mod row_table;
#[cfg(not(all(test, loom)))]
mod rows;
mod seqlock;
mod shared;
pub(crate) mod sync;

pub use by_ptr::ByPtr;
pub(crate) use changed::Mark;
pub use changed::{CellId, Changes, Feed};
pub use latest::{Latest, LatestTx, Word, Words};
pub use local::Local;
pub use marks::{MAX_WINDOWS, SubscribeError};
pub use row_table::{
    Capacity, NO_ROW, RowError, RowFeed, RowSlots, RowTable, RowTableTx, RowWorker,
};
#[cfg(not(all(test, loom)))]
pub use rows::Rows;
pub use seqlock::WordGroup;
#[cfg(feature = "mutants")]
pub use shared::StoreMutant;
pub use shared::{Shared, SharedTx, writer_waits};
