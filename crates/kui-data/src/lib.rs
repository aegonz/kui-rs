//! KUI's data worker: sorts, filters and totals a large row set off the UI
//! thread, and hands the UI an order (positions to keys) and its inverse.
//!
//! - **The rows** live in kui-core's row table (`kui_core::cells::RowTable`):
//!   writers on any thread, the UI's slots show the rows in view, and the
//!   worker mirrors every key written since its last take.
//! - **The app describes its rows** with a [`RowSpec`]: what the worker
//!   keeps of each row, each column's order-preserving sort key, the query,
//!   and the totaled columns.
//! - **The worker** ([`Worker`]) is one `std::thread` per row set, at a QoS
//!   class below the UI thread's, parked when it has nothing to do. It
//!   radix-sorts on a sort change, merges ticks into the order instead of
//!   sorting again, re-tests only changed rows (every row on a query
//!   change), keeps exact `i128` totals, and lets a newer command cancel
//!   stale work. The algorithm itself is [`Engine`], drivable without the
//!   thread.
//! - **Publications** ([`Publication`]) carry the order, the inverse, the
//!   count, the totals and the sort to the UI through an inbox
//!   (`kui_core::inbox::Inbox<PubMsg>`, capacity 3), one in flight at a time;
//!   the UI's apply is one call, [`PubMsg::take_into`], which allocates
//!   nothing and takes no lock unless the worker asked for a wake. Boxes
//!   recycle through the inbox's pooled payloads.
//! - **Removed keys** are freed in the row table (so `insert` may hand them
//!   out again) only after the UI applied the publication that released
//!   them.
//!
//! No widget, no window and no async runtime: kui-core, kui-sync and, on
//! macOS, libc for the thread's QoS (kui-core's `tests/dependency_gate.rs`
//! holds it to that).

#![deny(unsafe_code)]
#![warn(missing_docs)]
#![deny(clippy::must_use_candidate)]

// The timing frames, shared by the timing check's `data/` workloads
// (kui-render-bench) and the perfcheck bench. Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod ab;
mod commands;
mod engine;
mod link;
mod merge;
mod publication;
mod qos;
mod radix;
mod spec;
mod sync;
mod worker;

pub use engine::{Engine, Go, Point, Ran, Stats};
pub use publication::{PubMsg, Publication};
pub use spec::{Dir, MAX_TOTALS, RowSpec, SortSpec};
pub use worker::Worker;

/// The worker's loop body without the thread, for tests and the timing
/// frames. Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod testing {
    pub use crate::worker::{Control, Pump, Turn};

    /// Run the calling thread at the worker's QoS class (utility, on
    /// macOS). Returns whether it was set.
    #[must_use]
    pub fn set_utility_qos() -> bool {
        crate::qos::set_current_thread_utility()
    }
}
