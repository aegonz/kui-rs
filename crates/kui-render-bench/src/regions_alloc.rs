//! A counting global allocator that splits the frame thread's allocations by
//! region (renderer-spine ruling 10; the prototype's scheme,
//! `PROTO/alloc.rs:1-50`).
//!
//! The region is the thread-local tag of [`crate::region`]: the harness sets
//! `Own` around a scene's frame and `Measure` around its own timing work,
//! and the renderer's wgpu facade sets `Wgpu` around every wgpu call, so
//! "wgpu counted apart" is a mechanical split. Threads that never set a tag
//! (Metal's, wgpu's) are not counted. Allocations made by Objective-C or
//! Metal go to the system malloc directly and are not seen here *(inferred:
//! they never reach Rust's `GlobalAlloc`)*.
//!
//! The allocator never panics and never allocates; the harness reads the
//! counters outside it. Install it in a binary with
//! `#[global_allocator] static A: Counting = Counting;`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::region::{REGIONS, Region};

struct Counters {
    allocs: AtomicU64,
    alloc_bytes: AtomicU64,
    deallocs: AtomicU64,
    dealloc_bytes: AtomicU64,
}

static COUNTERS: [Counters; REGIONS] = [const {
    Counters {
        allocs: AtomicU64::new(0),
        alloc_bytes: AtomicU64::new(0),
        deallocs: AtomicU64::new(0),
        dealloc_bytes: AtomicU64::new(0),
    }
}; REGIONS];

#[inline]
fn counters() -> Option<&'static Counters> {
    let region = crate::region::current() as usize;
    if region == Region::None as usize {
        None
    } else {
        COUNTERS.get(region)
    }
}

#[inline]
fn note_alloc(size: usize) {
    if let Some(c) = counters() {
        c.allocs.fetch_add(1, Relaxed);
        c.alloc_bytes.fetch_add(size as u64, Relaxed);
    }
}

#[inline]
fn note_dealloc(size: usize) {
    if let Some(c) = counters() {
        c.deallocs.fetch_add(1, Relaxed);
        c.dealloc_bytes.fetch_add(size as u64, Relaxed);
    }
}

/// The counting allocator.
pub struct Counting;

// SAFETY: every method forwards to `System` with the caller's arguments and
// only adds relaxed atomic counter updates and a const thread-local read;
// nothing here allocates or unwinds.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            note_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            note_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged.
        unsafe { System.dealloc(ptr, layout) };
        note_dealloc(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            // A growth on the frame path is an allocation for the gate, as
            // in the prototype and kui's own counter.
            note_dealloc(layout.size());
            note_alloc(new_size);
        }
        new
    }
}

/// One region's totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub allocs: u64,
    pub alloc_bytes: u64,
    pub deallocs: u64,
    pub dealloc_bytes: u64,
}

impl Totals {
    const fn since(self, earlier: Self) -> Self {
        Self {
            allocs: self.allocs.saturating_sub(earlier.allocs),
            alloc_bytes: self.alloc_bytes.saturating_sub(earlier.alloc_bytes),
            deallocs: self.deallocs.saturating_sub(earlier.deallocs),
            dealloc_bytes: self.dealloc_bytes.saturating_sub(earlier.dealloc_bytes),
        }
    }

    pub const fn add(self, other: Self) -> Self {
        Self {
            allocs: self.allocs + other.allocs,
            alloc_bytes: self.alloc_bytes + other.alloc_bytes,
            deallocs: self.deallocs + other.deallocs,
            dealloc_bytes: self.dealloc_bytes + other.dealloc_bytes,
        }
    }
}

/// Every region's totals since the process started (zero when the counting
/// allocator is not installed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot([Totals; REGIONS]);

impl Snapshot {
    pub fn take() -> Self {
        Self(std::array::from_fn(|r| Totals {
            allocs: COUNTERS[r].allocs.load(Relaxed),
            alloc_bytes: COUNTERS[r].alloc_bytes.load(Relaxed),
            deallocs: COUNTERS[r].deallocs.load(Relaxed),
            dealloc_bytes: COUNTERS[r].dealloc_bytes.load(Relaxed),
        }))
    }

    /// What happened between `earlier` and `self`.
    pub fn since(&self, earlier: &Self) -> Self {
        Self(std::array::from_fn(|r| self.0[r].since(earlier.0[r])))
    }

    pub const fn region(&self, region: Region) -> Totals {
        self.0[region as usize]
    }
}
