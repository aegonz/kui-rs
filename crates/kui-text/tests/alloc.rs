//! Copying a text style allocates nothing.
//!
//! This binary installs its own counting allocator: `kui-text` cannot reach
//! `kui`'s `alloc_counter`, and a test binary may have one global
//! allocator. The counter is per thread, so the test harness's other
//! threads do not move it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

use kui_text::TextStyle;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn note_allocation() {
    // `try_with`: the allocator also runs while thread-locals are torn down.
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every call forwards to `System` unchanged; the counter only reads
// a const-initialized thread-local, which never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation();
        // SAFETY: the caller's contract is passed through.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is passed through.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

#[test]
fn a_style_clone_allocates_nothing() {
    let style = TextStyle::new()
        .font_family("JetBrainsMono Nerd Font")
        .font_size(13.0)
        .bold();
    let before = allocations();
    for _ in 0..1_000 {
        #[allow(clippy::clone_on_copy)]
        let copy = black_box(&style).clone();
        black_box(copy);
    }
    assert_eq!(
        allocations() - before,
        0,
        "allocations in 1,000 style clones"
    );
}
