//! The per-frame counters the bench reads, named in one place.
//!
//! Today these are allocation counts by region: the region tag, the
//! counting allocator the binary installs, and its snapshots. Renderer
//! ruling 15 moves the counters into their own crate; that change replaces
//! these re-exports, and the harness, the report, the scenes and the tests,
//! which name the counters only through this module, stay as they are.

pub use crate::region::Region;
pub use crate::regions_alloc::{Counting, Snapshot, Totals};
