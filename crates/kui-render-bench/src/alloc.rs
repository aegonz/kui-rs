//! A counting global allocator that files each allocation under the
//! renderer's [`AllocRegion`] of the thread making it.
//!
//! Counts are per thread, so test threads running side by side, and the
//! threads Metal calls back on, never reach a measured thread's totals.
//! Install it in a binary, a bench or a test with
//! `#[global_allocator] static ALLOC: CountingAlloc = CountingAlloc;`.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use kui_render::regions::{self, AllocRegion};

/// One region's allocation counts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RegionCounts {
    /// Allocations, a successful `realloc` included.
    pub allocs: u64,
    /// Deallocations, a successful `realloc` included.
    pub deallocs: u64,
    /// Bytes allocated.
    pub alloc_bytes: u64,
    /// Bytes deallocated.
    pub dealloc_bytes: u64,
}

impl RegionCounts {
    fn since(self, before: Self) -> Self {
        Self {
            allocs: self.allocs - before.allocs,
            deallocs: self.deallocs - before.deallocs,
            alloc_bytes: self.alloc_bytes - before.alloc_bytes,
            dealloc_bytes: self.dealloc_bytes - before.dealloc_bytes,
        }
    }

    fn add(&mut self, other: Self) {
        self.allocs += other.allocs;
        self.deallocs += other.deallocs;
        self.alloc_bytes += other.alloc_bytes;
        self.dealloc_bytes += other.dealloc_bytes;
    }
}

/// The current thread's counts in every region.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AllocSnapshot([RegionCounts; AllocRegion::COUNT]);

impl AllocSnapshot {
    /// The current thread's counts so far.
    pub fn now() -> Self {
        COUNTS.try_with(Cell::get).map(Self).unwrap_or_default()
    }

    /// The counts made between `before` and `self`.
    #[must_use]
    pub fn since(self, before: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i].since(before.0[i])))
    }

    /// Add `other`'s counts to these.
    pub fn add(&mut self, other: Self) {
        for (mine, theirs) in self.0.iter_mut().zip(other.0) {
            mine.add(theirs);
        }
    }

    /// One region's counts.
    pub const fn region(&self, region: AllocRegion) -> RegionCounts {
        self.0[region as usize]
    }

    /// Allocations in every region together.
    pub fn allocs(&self) -> u64 {
        self.0.iter().map(|counts| counts.allocs).sum()
    }
}

thread_local! {
    // Const-initialised with no destructor: read and written from inside
    // the allocator without allocating or registering anything.
    static COUNTS: Cell<[RegionCounts; AllocRegion::COUNT]> =
        const { Cell::new([RegionCounts { allocs: 0, deallocs: 0, alloc_bytes: 0, dealloc_bytes: 0 }; AllocRegion::COUNT]) };
}

fn record(alloc: Option<usize>, dealloc: Option<usize>) {
    let region = regions::current_index();
    let _ = COUNTS.try_with(|cell| {
        let mut counts = cell.get();
        let entry = &mut counts[region];
        if let Some(bytes) = alloc {
            entry.allocs += 1;
            entry.alloc_bytes += bytes as u64;
        }
        if let Some(bytes) = dealloc {
            entry.deallocs += 1;
            entry.dealloc_bytes += bytes as u64;
        }
        cell.set(counts);
    });
}

/// The system allocator, counting by region.
#[derive(Debug, Default, Clone, Copy)]
pub struct CountingAlloc;

// SAFETY: every call forwards to `System` with the caller's arguments
// unchanged and returns its result; counting only touches a const
// thread-local `Cell`, which never allocates.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl).
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record(Some(layout.size()), None);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl).
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record(Some(layout.size()), None);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged (see the impl).
        unsafe { System.dealloc(ptr, layout) };
        record(None, Some(layout.size()));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl). A successful realloc
        // counts as one allocation and one deallocation; a failed one
        // leaves the block alone and counts nothing.
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            record(Some(new_size), Some(layout.size()));
        }
        moved
    }
}
