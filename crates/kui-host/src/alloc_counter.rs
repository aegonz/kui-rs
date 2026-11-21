//! The counting allocator kui-host's lib tests install (`lib.rs`), so
//! their allocation-free checks measure real counts.
//!
//! [`CountingAllocator`] forwards to `System` and counts each thread's
//! allocations, deallocations and bytes in thread-local cells. A check
//! takes a [`thread_snapshot`] before the work and one after, and asks
//! whether [`AllocSnapshot::delta_since`] [`is_zero`](AllocSnapshot::is_zero).
//! The counts are exact for the calling thread, whatever the parallel test
//! runner's other threads allocate. Each call adds two non-atomic cell
//! increments.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use std::alloc::System;

/// One thread's counts.
///
/// `Cell<usize>` has no `Drop`, and the initializer is `const`, so the
/// `thread_local!` lowers to a plain `#[thread_local]` static: access
/// never allocates, never runs lazy init, and never fails — all
/// requirements for code running *inside* the global allocator.
struct ThreadCounters {
    allocs: Cell<usize>,
    deallocs: Cell<usize>,
    alloc_bytes: Cell<usize>,
    dealloc_bytes: Cell<usize>,
}

thread_local! {
    static THREAD_COUNTERS: ThreadCounters = const {
        ThreadCounters {
            allocs: Cell::new(0),
            deallocs: Cell::new(0),
            alloc_bytes: Cell::new(0),
            dealloc_bytes: Cell::new(0),
        }
    };
}

#[inline]
fn record_alloc(bytes: usize) {
    // `try_with` is belt-and-braces: a no-Drop const-init thread-local
    // cannot be in a destroyed state, but an allocator must never panic.
    let _ = THREAD_COUNTERS.try_with(|c| {
        c.allocs.set(c.allocs.get().wrapping_add(1));
        c.alloc_bytes.set(c.alloc_bytes.get().wrapping_add(bytes));
    });
}

#[inline]
fn record_dealloc(bytes: usize) {
    let _ = THREAD_COUNTERS.try_with(|c| {
        c.deallocs.set(c.deallocs.get().wrapping_add(1));
        c.dealloc_bytes
            .set(c.dealloc_bytes.get().wrapping_add(bytes));
    });
}

/// `System`, counting each call in the calling thread's cells.
pub struct CountingAllocator;

// SAFETY: `CountingAllocator` forwards every call to `System` unchanged.
// The only added work is incrementing non-allocating thread-local cells,
// which cannot create or destroy memory. All invariants of `GlobalAlloc`
// (non-null on success, matching `Layout` on dealloc, etc.) are upheld by
// `System`.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `layout` validity is guaranteed by the caller; we forward
        // unchanged to `System`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` validity are guaranteed by the caller;
        // we forward unchanged to `System`.
        unsafe { System.dealloc(ptr, layout) };
        record_dealloc(layout.size());
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded to `System`, which does the zeroing.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded to `System`. A successful realloc counts as one
        // alloc (of the new size) and one dealloc (of the old size); a
        // failed realloc leaves the original block intact and is not
        // counted at all.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            record_alloc(new_size);
            record_dealloc(layout.size());
        }
        new_ptr
    }
}

/// The calling thread's counts at one instant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocSnapshot {
    /// Successful allocations.
    pub allocs: usize,
    /// Deallocations.
    pub deallocs: usize,
    /// Bytes requested by the successful allocations.
    pub alloc_bytes: usize,
    /// Bytes returned by the deallocations.
    pub dealloc_bytes: usize,
}

impl AllocSnapshot {
    /// `self - earlier`, saturating at 0 per field.
    #[must_use]
    pub const fn delta_since(self, earlier: Self) -> Self {
        Self {
            allocs: self.allocs.saturating_sub(earlier.allocs),
            deallocs: self.deallocs.saturating_sub(earlier.deallocs),
            alloc_bytes: self.alloc_bytes.saturating_sub(earlier.alloc_bytes),
            dealloc_bytes: self.dealloc_bytes.saturating_sub(earlier.dealloc_bytes),
        }
    }

    /// `true` when no allocations and no deallocations were recorded.
    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.allocs == 0 && self.deallocs == 0
    }
}

/// Read the calling thread's counts.
#[must_use]
pub fn thread_snapshot() -> AllocSnapshot {
    THREAD_COUNTERS
        .try_with(|c| AllocSnapshot {
            allocs: c.allocs.get(),
            deallocs: c.deallocs.get(),
            alloc_bytes: c.alloc_bytes.get(),
            dealloc_bytes: c.dealloc_bytes.get(),
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_delta_is_saturating() {
        let earlier = AllocSnapshot {
            allocs: 10,
            deallocs: 5,
            alloc_bytes: 1024,
            dealloc_bytes: 512,
        };
        let later = AllocSnapshot {
            allocs: 12,
            deallocs: 5,
            alloc_bytes: 1280,
            dealloc_bytes: 512,
        };
        let delta = later.delta_since(earlier);
        assert_eq!(delta.allocs, 2);
        assert_eq!(delta.deallocs, 0);
        assert_eq!(delta.alloc_bytes, 256);
        assert_eq!(delta.dealloc_bytes, 0);
    }

    #[test]
    fn snapshot_delta_saturates_on_wraparound() {
        let later = AllocSnapshot::default();
        let earlier = AllocSnapshot {
            allocs: 5,
            deallocs: 3,
            alloc_bytes: 100,
            dealloc_bytes: 60,
        };
        let delta = later.delta_since(earlier);
        assert_eq!(delta, AllocSnapshot::default());
        assert!(delta.is_zero());
    }

    /// A snapshot is zero only with no allocation and no deallocation; its
    /// byte counts alone do not make it nonzero.
    #[test]
    fn is_zero_reads_the_counts() {
        let bytes_only = AllocSnapshot {
            alloc_bytes: 64,
            dealloc_bytes: 64,
            ..AllocSnapshot::default()
        };
        assert!(bytes_only.is_zero());
        let one_alloc = AllocSnapshot {
            allocs: 1,
            ..AllocSnapshot::default()
        };
        let one_free = AllocSnapshot {
            deallocs: 1,
            ..AllocSnapshot::default()
        };
        assert!(!one_alloc.is_zero() && !one_free.is_zero());
    }

    /// The lib-test binary installs the counting allocator (`lib.rs`), so a
    /// real heap allocation must move the counts. If this fails, every
    /// allocation-free check in the suite passes vacuously.
    #[test]
    fn counting_allocator_is_live_in_lib_tests() {
        let before = thread_snapshot();
        let v: Vec<u8> = Vec::with_capacity(4096);
        let after = thread_snapshot();
        drop(v);
        let freed = thread_snapshot();

        let delta = after.delta_since(before);
        assert!(
            delta.allocs >= 1,
            "a 4 KiB Vec allocation must increment the thread-local alloc \
             counter; got 0 — the counting allocator is not installed and \
             every alloc-budget test in this suite is passing vacuously"
        );
        assert!(
            delta.alloc_bytes >= 4096,
            "expected at least 4096 bytes recorded, got {}",
            delta.alloc_bytes
        );
        let dealloc_delta = freed.delta_since(after);
        assert!(
            dealloc_delta.deallocs >= 1,
            "dropping the Vec must increment the thread-local dealloc \
             counter; got 0"
        );
    }

    /// Thread-local counters must not observe allocations made on other
    /// threads — that isolation is the whole point of `thread_snapshot`
    /// under the parallel test runner.
    #[test]
    fn thread_counters_ignore_other_threads() {
        let before = thread_snapshot();
        std::thread::spawn(|| {
            let v: Vec<u8> = Vec::with_capacity(1 << 16);
            drop(v);
        })
        .join()
        .expect("spawned thread must not panic");
        let delta = thread_snapshot().delta_since(before);
        // The spawn itself allocates on THIS thread (thread name, packet,
        // join handle), so we can't assert an exact zero — but the 64 KiB
        // buffer was allocated on the other thread and must not appear.
        assert!(
            delta.alloc_bytes < 1 << 16,
            "a 64 KiB allocation on another thread leaked into this \
             thread's counters (recorded {} bytes)",
            delta.alloc_bytes
        );
    }
}
