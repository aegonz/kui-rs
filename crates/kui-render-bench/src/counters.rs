//! The per-frame counters the bench reads, named in one place.
//!
//! The counters are `kui-counters`' (renderer ruling 15): its counting
//! allocator, filing each allocation under the renderer's region tag
//! ([`kui_render::regions`], which its wgpu facade sets around every wgpu
//! call), and its per-thread snapshots, read here by [`Region`]. The
//! harness, the report, the scenes, the benches and the tests name the
//! counters only through this module.

pub use kui_counters::alloc::{Counting, Counts as Totals};
pub use kui_render::regions::AllocRegion as Region;

// Every region the renderer tags has a slot in a snapshot.
const _: () = assert!(Region::COUNT <= kui_counters::alloc::REGIONS);

/// The counting allocator, filing by the renderer's region tag. Install it
/// with `#[global_allocator] static A: Counting = counters::counting();`.
pub const fn counting() -> Counting {
    Counting::tagged(kui_render::regions::current_index)
}

/// The current thread's counts by region.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot(kui_counters::alloc::Snapshot);

impl Snapshot {
    /// The current thread's counts so far.
    pub fn now() -> Self {
        Self(kui_counters::alloc::Snapshot::now())
    }

    /// The counts made between `before` and `self`.
    #[must_use]
    pub fn since(self, before: Self) -> Self {
        Self(self.0.since(before.0))
    }

    /// Add `other`'s counts to these.
    pub fn add(&mut self, other: Self) {
        self.0.add(other.0);
    }

    /// One region's counts.
    pub const fn region(&self, region: Region) -> Totals {
        self.0.region(region as usize)
    }

    /// Allocations in every region together.
    pub fn allocs(&self) -> u64 {
        self.0.allocs()
    }
}

/// `a` and `b` together.
pub const fn sum(a: Totals, b: Totals) -> Totals {
    a.plus(b)
}
