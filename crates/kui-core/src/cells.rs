//! The state cells the app writes: `Local`, `Latest` and `Shared` (S1).
//!
//! Three of the four write primitives (ADR-048 §2; the fourth is the
//! [`crate::inbox`]), chosen by the shape of the data:
//! - [`Local<T>`]: owned by the UI thread and mutated in place during
//!   ingest; no lock, no atomic, no copy.
//! - [`Latest<T>`]: a small `Copy` value written off the UI thread through
//!   a sequence lock (one word: a plain atomic); a read returns a copy.
//! - [`Shared<T>`]: a rare, large value written off the UI thread and read
//!   in place, published like `ArcSwap` with its old values recycled.
//!
//! Every off-thread write sets its cell's bit in the window's [`Changes`];
//! the first one after a drain wakes the window once. The writer walks no
//! routes and calls no app code. The window reads cells through its
//! [`Rows`]: the drain captures each changed cell's value into its row, so
//! every read in a frame, and every output retained from an earlier one,
//! shows one value per cell (ADR-048 §3).
//! A store or read allocates nothing; `tests/allocations.rs` holds that,
//! and `tests/loom_cells.rs` checks the cross-thread protocols.
//!
//! No cell carries a durability tier (ADR-049, "Other rulings adopted with
//! the plan").

mod changed;
mod latest;
mod local;
#[cfg(not(all(test, loom)))]
mod rows;
mod shared;
pub(crate) mod sync;

pub(crate) use changed::Mark;
pub use changed::{CellId, Changes};
pub use latest::{Latest, LatestTx, Word, Words};
pub use local::Local;
#[cfg(not(all(test, loom)))]
pub use rows::Rows;
pub use shared::{Shared, SharedRef, SharedTx, writer_waits};
