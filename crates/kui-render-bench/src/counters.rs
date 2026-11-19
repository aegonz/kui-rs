//! The per-frame counters the bench reads, named in one place.
//!
//! Today these are allocation counts by region: the renderer's region tag
//! ([`kui_render::regions`], which its wgpu facade sets around every wgpu
//! call), the counting allocator the binary installs ([`crate::alloc`]) and
//! its per-thread snapshots. Renderer ruling 15 moves the counters into
//! their own crate; that change replaces these re-exports, and the harness,
//! the report, the scenes and the tests, which name the counters only
//! through this module, stay as they are.

pub use crate::alloc::{
    AllocSnapshot as Snapshot, CountingAlloc as Counting, RegionCounts as Totals,
};
pub use kui_render::regions::AllocRegion as Region;

/// `a` and `b` together.
pub const fn sum(a: Totals, b: Totals) -> Totals {
    Totals {
        allocs: a.allocs + b.allocs,
        deallocs: a.deallocs + b.deallocs,
        alloc_bytes: a.alloc_bytes + b.alloc_bytes,
        dealloc_bytes: a.dealloc_bytes + b.dealloc_bytes,
    }
}
