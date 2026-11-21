//! Process-wide allocation counter for benchmarks and frame-budget tests.
//!
//! [`CountingAllocator`] is a [`GlobalAlloc`] wrapper that tallies allocation
//! and deallocation calls plus byte volumes into process-global atomics. Code
//! that wants per-frame allocation budgets takes a [`snapshot`] before the
//! work, another after, and subtracts (`b - a`) to get the delta.
//!
//! Alongside the process atomics the wrapper maintains **thread-local**
//! mirrors of the same four counters, read through [`thread_snapshot`].
//! Process-wide deltas are polluted by whatever other threads allocate
//! during the interval — under a parallel test runner that makes budget
//! assertions flaky. Thread-local deltas are exact for the calling
//! thread, so alloc-budget tests measure precisely the work between
//! their two snapshots.
//!
//! The counters are passive: they only increment when the wrapper is actually
//! installed as the global allocator. Library consumers that do not install
//! it pay zero cost — there is no `lazy_static`, no per-call branch, just
//! four `static AtomicUsize` symbols (plus four const-initialized
//! thread-local cells) that nobody touches.
//!
//! # Installation
//!
//! Crates that want allocation counts (benchmarks, frame-budget tests, dev
//! tools) install the wrapper around any backing allocator. Use
//! [`SystemCountingAllocator`] to wrap the platform's `System` allocator:
//!
//! ```rust,ignore
//! use kui::alloc_counter::SystemCountingAllocator;
//! use std::alloc::System;
//!
//! #[global_allocator]
//! static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::new(System);
//! ```
//!
//! Installing a `GlobalAlloc` is a process-wide commitment — only one crate
//! in the binary may install one. The framework crate intentionally does
//! **not** install the wrapper for library consumers; downstream binaries
//! opt in. kui's own *lib-test* binary does install it (audit E7, see
//! `lib.rs`) so the in-tree alloc-budget assertions measure real deltas
//! instead of passing vacuously against never-incremented counters.
//!
//! # Cost when installed
//!
//! Each `alloc` / `dealloc` call performs two `fetch_add` operations with
//! `Ordering::Relaxed` plus two non-atomic thread-local cell increments.
//! Measured on Apple Silicon this adds roughly 5–10 ns per allocation in
//! the steady state, which is acceptable for development builds and
//! benchmarks but unsuitable for shipping releases.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering};

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static DEALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static DEALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Per-thread mirror of the four process counters.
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
fn record_thread_alloc(bytes: usize) {
    // `try_with` is belt-and-braces: a no-Drop const-init thread-local
    // cannot be in a destroyed state, but an allocator must never panic.
    let _ = THREAD_COUNTERS.try_with(|c| {
        c.allocs.set(c.allocs.get().wrapping_add(1));
        c.alloc_bytes.set(c.alloc_bytes.get().wrapping_add(bytes));
    });
}

#[inline]
fn record_thread_dealloc(bytes: usize) {
    let _ = THREAD_COUNTERS.try_with(|c| {
        c.deallocs.set(c.deallocs.get().wrapping_add(1));
        c.dealloc_bytes
            .set(c.dealloc_bytes.get().wrapping_add(bytes));
    });
}

/// Allocation accounting wrapper around an inner [`GlobalAlloc`].
///
/// Increments the global counters in [`ALLOC_COUNT`], [`DEALLOC_COUNT`],
/// [`ALLOC_BYTES`], [`DEALLOC_BYTES`] on every alloc/dealloc call.
pub struct CountingAllocator<A> {
    inner: A,
}

impl<A> CountingAllocator<A> {
    /// Construct a new wrapper around `inner`.
    #[must_use]
    pub const fn new(inner: A) -> Self {
        Self { inner }
    }
}

// SAFETY: `CountingAllocator` forwards every call to `inner` unchanged. The
// only added work is incrementing process-global atomics with `Relaxed`
// ordering and non-allocating thread-local cells, which cannot create or
// destroy memory. All invariants of `GlobalAlloc` (non-null on success,
// matching `Layout` on dealloc, etc.) are upheld by the inner allocator.
unsafe impl<A: GlobalAlloc> GlobalAlloc for CountingAllocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `layout` validity is guaranteed by the caller; we forward
        // unchanged to the inner allocator.
        let ptr = unsafe { self.inner.alloc(layout) };
        if !ptr.is_null() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
            record_thread_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` validity are guaranteed by the caller;
        // we forward unchanged to the inner allocator.
        unsafe { self.inner.dealloc(ptr, layout) };
        DEALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        DEALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        record_thread_dealloc(layout.size());
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded to inner; zeroing is the inner allocator's job.
        let ptr = unsafe { self.inner.alloc_zeroed(layout) };
        if !ptr.is_null() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
            record_thread_alloc(layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded to inner. A successful realloc counts as one
        // alloc (of the new size) and one dealloc (of the old size); a
        // failed realloc leaves the original block intact and is not
        // counted at all.
        let new_ptr = unsafe { self.inner.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
            DEALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            DEALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
            record_thread_alloc(new_size);
            record_thread_dealloc(layout.size());
        }
        new_ptr
    }
}

/// Convenience alias for the platform [`System`](std::alloc::System) allocator
/// wrapped in counting.
pub type SystemCountingAllocator = CountingAllocator<std::alloc::System>;

impl SystemCountingAllocator {
    /// Construct a [`SystemCountingAllocator`] wrapping the platform
    /// `System` allocator. Provided so call sites can write
    /// `SystemCountingAllocator::system()` without naming the inner type.
    #[must_use]
    pub const fn system() -> Self {
        Self::new(std::alloc::System)
    }
}

/// Snapshot of the global allocation counters at a single point in time.
///
/// Subtract two snapshots (`later - earlier`) to get the delta over an
/// interval. The fields are saturating-subtractive on `Sub` so a counter
/// that wraps around (extremely unlikely on 64-bit) returns 0 rather than
/// panicking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocSnapshot {
    /// Total successful allocations recorded.
    pub allocs: usize,
    /// Total deallocations recorded.
    pub deallocs: usize,
    /// Sum of bytes requested across successful allocations.
    pub alloc_bytes: usize,
    /// Sum of bytes returned across deallocations.
    pub dealloc_bytes: usize,
}

impl AllocSnapshot {
    /// Read the current process-wide counter values.
    #[must_use]
    pub fn current() -> Self {
        Self {
            allocs: ALLOC_COUNT.load(Ordering::Relaxed),
            deallocs: DEALLOC_COUNT.load(Ordering::Relaxed),
            alloc_bytes: ALLOC_BYTES.load(Ordering::Relaxed),
            dealloc_bytes: DEALLOC_BYTES.load(Ordering::Relaxed),
        }
    }

    /// Read the calling thread's counter values.
    ///
    /// Deltas between two same-thread snapshots count exactly the
    /// allocations made by this thread — concurrent allocation on other
    /// threads (e.g. the parallel test runner) never leaks in. This is
    /// what alloc-budget assertions should use; [`Self::current`] is for
    /// whole-process accounting (frame metrics, benchmarks pinned to one
    /// thread).
    #[must_use]
    pub fn current_thread() -> Self {
        THREAD_COUNTERS
            .try_with(|c| Self {
                allocs: c.allocs.get(),
                deallocs: c.deallocs.get(),
                alloc_bytes: c.alloc_bytes.get(),
                dealloc_bytes: c.dealloc_bytes.get(),
            })
            .unwrap_or_default()
    }

    /// Compute `self - earlier`, saturating at 0 per field.
    #[must_use]
    pub const fn delta_since(self, earlier: Self) -> Self {
        Self {
            allocs: self.allocs.saturating_sub(earlier.allocs),
            deallocs: self.deallocs.saturating_sub(earlier.deallocs),
            alloc_bytes: self.alloc_bytes.saturating_sub(earlier.alloc_bytes),
            dealloc_bytes: self.dealloc_bytes.saturating_sub(earlier.dealloc_bytes),
        }
    }

    /// Net bytes retained over the interval (`alloc_bytes - dealloc_bytes`).
    ///
    /// Returns `None` when more bytes were freed than allocated, indicating
    /// the snapshot interval reclaimed memory net-positive.
    #[must_use]
    pub const fn net_bytes(self) -> Option<usize> {
        if self.alloc_bytes >= self.dealloc_bytes {
            Some(self.alloc_bytes - self.dealloc_bytes)
        } else {
            None
        }
    }

    /// `true` when no allocations and no deallocations were recorded.
    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.allocs == 0 && self.deallocs == 0
    }
}

/// Read the current global allocation counters.
///
/// Equivalent to [`AllocSnapshot::current`] — provided as a free function for
/// ergonomic call sites.
#[must_use]
pub fn snapshot() -> AllocSnapshot {
    AllocSnapshot::current()
}

/// Read the calling thread's allocation counters.
///
/// Equivalent to [`AllocSnapshot::current_thread`] — provided as a free
/// function for ergonomic call sites. Alloc-budget tests should prefer
/// this over [`snapshot`]: the delta is exact for the calling thread
/// even when other test threads allocate concurrently.
#[must_use]
pub fn thread_snapshot() -> AllocSnapshot {
    AllocSnapshot::current_thread()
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
        let later = AllocSnapshot {
            allocs: 0,
            deallocs: 0,
            alloc_bytes: 0,
            dealloc_bytes: 0,
        };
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

    #[test]
    fn net_bytes_is_none_when_more_freed_than_allocated() {
        let s = AllocSnapshot {
            allocs: 0,
            deallocs: 0,
            alloc_bytes: 100,
            dealloc_bytes: 200,
        };
        assert_eq!(s.net_bytes(), None);
    }

    #[test]
    fn net_bytes_returns_difference() {
        let s = AllocSnapshot {
            allocs: 0,
            deallocs: 0,
            alloc_bytes: 200,
            dealloc_bytes: 80,
        };
        assert_eq!(s.net_bytes(), Some(120));
    }

    #[test]
    fn current_snapshot_does_not_panic() {
        // We can't make assertions about specific values because the test
        // runner may or may not have installed the counting allocator. We
        // can only verify that reading the counters is callable and yields
        // a consistent snapshot (the four counters all come from the same
        // module-static atomics).
        let s = AllocSnapshot::current();
        let s2 = snapshot();
        // Counter values are monotonically non-decreasing.
        assert!(s2.allocs >= s.allocs);
        assert!(s2.deallocs >= s.deallocs);
        assert!(s2.alloc_bytes >= s.alloc_bytes);
        assert!(s2.dealloc_bytes >= s.dealloc_bytes);
    }

    /// Sentinel for the live alloc guard (audit E7): kui's lib-test
    /// binary installs the counting allocator (`lib.rs`), so a real heap
    /// allocation MUST move the thread-local counters. If this test
    /// fails, every alloc-budget assertion in the lib suite has gone
    /// vacuous again (deltas permanently zero) — that was the pre-E7
    /// state this sentinel exists to prevent.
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
