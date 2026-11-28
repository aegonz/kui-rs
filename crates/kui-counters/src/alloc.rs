//! A counting global allocator.
//!
//! Every allocation is counted for the thread that makes it, filed under
//! the region the allocator's tag reader returns for that thread (the
//! renderer's tag, `kui_render::regions`, names its own work and wgpu's).
//! Per-thread counts mean test threads running side by side, and the
//! threads Metal calls back on, never reach a measured thread's totals.
//!
//! Once [`count_process`] has run, every allocation is also counted for the
//! whole process, so work a change moves to another thread still shows.
//! Until then the process counters cost one relaxed load per allocation
//! and nothing else, so a binary whose timed rows must not pay two atomic
//! adds per allocation never pays them.
//!
//! Install it in a binary, a bench or a test:
//! `#[global_allocator] static ALLOC: Counting = Counting::untagged();`
//! (or [`Counting::tagged`] with a region reader).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// How many regions a tag may name: the length of [`Snapshot`]. A tag
/// reader that returns an index at or above it files the allocation under
/// region 0.
pub const REGIONS: usize = 4;

/// Allocation counts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Allocations, a successful `realloc` included.
    pub allocs: u64,
    /// Deallocations, a successful `realloc` included.
    pub deallocs: u64,
    /// Bytes allocated.
    pub alloc_bytes: u64,
    /// Bytes deallocated.
    pub dealloc_bytes: u64,
}

impl Counts {
    /// No counts.
    pub const ZERO: Self = Self {
        allocs: 0,
        deallocs: 0,
        alloc_bytes: 0,
        dealloc_bytes: 0,
    };

    /// The counts made between `before` and `self`.
    #[must_use]
    pub const fn since(self, before: Self) -> Self {
        Self {
            allocs: self.allocs - before.allocs,
            deallocs: self.deallocs - before.deallocs,
            alloc_bytes: self.alloc_bytes - before.alloc_bytes,
            dealloc_bytes: self.dealloc_bytes - before.dealloc_bytes,
        }
    }

    /// `self` and `other` together.
    #[must_use]
    pub const fn plus(self, other: Self) -> Self {
        Self {
            allocs: self.allocs + other.allocs,
            deallocs: self.deallocs + other.deallocs,
            alloc_bytes: self.alloc_bytes + other.alloc_bytes,
            dealloc_bytes: self.dealloc_bytes + other.dealloc_bytes,
        }
    }
}

/// The current thread's counts in every region.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot([Counts; REGIONS]);

impl Snapshot {
    /// The current thread's counts so far.
    pub fn now() -> Self {
        COUNTS
            .try_with(|cells| Self(std::array::from_fn(|i| cells[i].get())))
            .unwrap_or_default()
    }

    /// The counts made between `before` and `self`.
    #[must_use]
    pub fn since(self, before: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i].since(before.0[i])))
    }

    /// Add `other`'s counts to these.
    pub fn add(&mut self, other: Self) {
        for (mine, theirs) in self.0.iter_mut().zip(other.0) {
            *mine = mine.plus(theirs);
        }
    }

    /// Region `index`'s counts.
    ///
    /// # Panics
    ///
    /// If `index` is not below [`REGIONS`].
    pub const fn region(&self, index: usize) -> Counts {
        self.0[index]
    }

    /// Allocations in every region together.
    pub fn allocs(&self) -> u64 {
        self.0.iter().map(|counts| counts.allocs).sum()
    }

    /// Frees in every region together.
    pub fn deallocs(&self) -> u64 {
        self.0.iter().map(|counts| counts.deallocs).sum()
    }
}

thread_local! {
    // Const-initialised with no destructor: read and written from inside
    // the allocator without allocating or registering anything.
    static COUNTS: [Cell<Counts>; REGIONS] = const { [const { Cell::new(Counts::ZERO) }; REGIONS] };
}

/// Whether the process counters count ([`count_process`]).
static PROCESS_ON: AtomicBool = AtomicBool::new(false);
static PROCESS_ALLOCS: AtomicU64 = AtomicU64::new(0);
static PROCESS_DEALLOCS: AtomicU64 = AtomicU64::new(0);
static PROCESS_ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);
static PROCESS_DEALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

/// Count every thread's allocations from now on, as well as each thread's
/// own.
///
/// Returns whether a [`Counting`] allocator is this binary's global
/// allocator: it allocates once and checks that the process count moved.
/// A `false` means [`process`] would read zero forever, which a
/// measurement must refuse.
pub fn count_process() -> bool {
    PROCESS_ON.store(true, Ordering::Relaxed);
    let before = PROCESS_ALLOCS.load(Ordering::Relaxed);
    drop(std::hint::black_box(Box::new(0_u64)));
    let counting = PROCESS_ALLOCS.load(Ordering::Relaxed) > before;
    if !counting {
        // `process` stays `None`: nothing reads zeros as a measurement.
        PROCESS_ON.store(false, Ordering::Relaxed);
    }
    counting
}

/// The whole process's counts since [`count_process`], or `None` before
/// it: a reading that cannot count never reads as zero.
pub fn process() -> Option<Counts> {
    PROCESS_ON.load(Ordering::Relaxed).then(|| Counts {
        allocs: PROCESS_ALLOCS.load(Ordering::Relaxed),
        deallocs: PROCESS_DEALLOCS.load(Ordering::Relaxed),
        alloc_bytes: PROCESS_ALLOC_BYTES.load(Ordering::Relaxed),
        dealloc_bytes: PROCESS_DEALLOC_BYTES.load(Ordering::Relaxed),
    })
}

fn record(region: usize, alloc: Option<usize>, dealloc: Option<usize>) {
    let region = if region < REGIONS { region } else { 0 };
    let _ = COUNTS.try_with(|cells| {
        let cell = &cells[region];
        let mut counts = cell.get();
        if let Some(bytes) = alloc {
            counts.allocs += 1;
            counts.alloc_bytes += bytes as u64;
        }
        if let Some(bytes) = dealloc {
            counts.deallocs += 1;
            counts.dealloc_bytes += bytes as u64;
        }
        cell.set(counts);
    });
    if PROCESS_ON.load(Ordering::Relaxed) {
        if let Some(bytes) = alloc {
            PROCESS_ALLOCS.fetch_add(1, Ordering::Relaxed);
            PROCESS_ALLOC_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        if let Some(bytes) = dealloc {
            PROCESS_DEALLOCS.fetch_add(1, Ordering::Relaxed);
            PROCESS_DEALLOC_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
        }
    }
}

/// The current thread's region when no tag reader is given.
const fn untagged() -> usize {
    0
}

/// The system allocator, counting by thread and region, and by process
/// once [`count_process`] has run.
#[derive(Debug, Clone, Copy)]
pub struct Counting {
    /// The current thread's region. It runs inside the allocator, so it
    /// must not allocate or panic.
    region: fn() -> usize,
}

impl Counting {
    /// Every allocation in region 0.
    pub const fn untagged() -> Self {
        Self { region: untagged }
    }

    /// Each allocation in the region `region` returns for the allocating
    /// thread. `region` runs inside the allocator: it must not allocate
    /// or panic (a const thread-local `Cell` read, such as
    /// `kui_render::regions::current_index`, does neither).
    pub const fn tagged(region: fn() -> usize) -> Self {
        Self { region }
    }
}

impl Default for Counting {
    fn default() -> Self {
        Self::untagged()
    }
}

// SAFETY: every call forwards to `System` with the caller's arguments
// unchanged and returns its result; counting only reads the tag, touches a
// const thread-local `Cell` and adds to atomics, none of which allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl).
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record((self.region)(), Some(layout.size()), None);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl).
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record((self.region)(), Some(layout.size()), None);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged (see the impl).
        unsafe { System.dealloc(ptr, layout) };
        record((self.region)(), None, Some(layout.size()));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged (see the impl). A successful realloc
        // counts as one allocation and one deallocation; a failed one
        // leaves the block alone and counts nothing.
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            record((self.region)(), Some(new_size), Some(layout.size()));
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // This test binary's global allocator: allocations on a thread that
    // sets `REGION` are filed under it.
    #[global_allocator]
    static ALLOC: Counting = Counting::tagged(test_region);

    thread_local! {
        static REGION: Cell<usize> = const { Cell::new(0) };
    }

    fn test_region() -> usize {
        REGION.try_with(Cell::get).unwrap_or(0)
    }

    fn in_region<T>(region: usize, f: impl FnOnce() -> T) -> T {
        REGION.with(|cell| cell.set(region));
        let out = f();
        REGION.with(|cell| cell.set(0));
        out
    }

    #[test]
    fn a_thread_counts_its_own_allocations_by_region() {
        let before = Snapshot::now();
        let boxed = in_region(2, || std::hint::black_box(Box::new([0_u8; 24])));
        drop(boxed);
        let delta = Snapshot::now().since(before);
        assert_eq!(
            delta.region(2),
            Counts {
                allocs: 1,
                deallocs: 0,
                alloc_bytes: 24,
                dealloc_bytes: 0,
            }
        );
        // The drop ran outside the region.
        assert_eq!(
            (delta.region(0).deallocs, delta.region(0).dealloc_bytes),
            (1, 24)
        );
        assert_eq!(delta.allocs(), 1);
    }

    #[test]
    fn a_tag_out_of_range_files_under_region_zero() {
        let before = Snapshot::now();
        in_region(REGIONS, || drop(std::hint::black_box(vec![0_u8; 8])));
        let delta = Snapshot::now().since(before);
        assert_eq!(delta.region(0).allocs, 1);
        assert_eq!(delta.allocs(), 1);
    }

    #[test]
    fn another_threads_allocations_reach_the_process_counts_only() {
        assert!(count_process(), "the counting allocator is installed");
        // Spawning allocates on this thread, so the worker waits for the
        // readings before it allocates.
        let go = std::sync::Arc::new(AtomicBool::new(false));
        let worker = {
            let go = std::sync::Arc::clone(&go);
            std::thread::spawn(move || {
                while !go.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                for _ in 0..100 {
                    drop(std::hint::black_box(Box::new(0_u64)));
                }
            })
        };
        let mine = Snapshot::now();
        let start = process().expect("counting the process");
        go.store(true, Ordering::Release);
        worker.join().unwrap();
        assert_eq!(Snapshot::now().since(mine).allocs(), 0, "not this thread's");
        let seen = process().unwrap().since(start);
        // At least the worker's 100; other tests run beside this one.
        assert!(seen.allocs >= 100 && seen.deallocs >= 100, "{seen:?}");
    }

    #[test]
    fn realloc_counts_one_allocation_and_one_deallocation() {
        let mut grown: Vec<u8> = Vec::with_capacity(8);
        let before = Snapshot::now();
        grown.reserve_exact(64);
        let delta = Snapshot::now().since(before).region(0);
        assert_eq!((delta.allocs, delta.deallocs), (1, 1));
        assert_eq!((delta.alloc_bytes, delta.dealloc_bytes), (64, 8));
        drop(grown);
    }

    #[test]
    fn counts_combine() {
        let a = Counts {
            allocs: 1,
            deallocs: 2,
            alloc_bytes: 3,
            dealloc_bytes: 4,
        };
        assert_eq!(a.plus(a).since(a), a);
        let mut s = Snapshot::default();
        s.add(Snapshot([a; REGIONS]));
        assert_eq!(s.allocs(), REGIONS as u64);
    }
}
