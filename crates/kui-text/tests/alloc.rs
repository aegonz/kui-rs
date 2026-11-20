//! Copying a text style allocates nothing, and neither does a hit in an
//! owned engine's shape cache.
//!
//! This binary installs its own counting allocator: `kui-text` cannot reach
//! `kui`'s `alloc_counter`, and a test binary may have one global
//! allocator. The counter is per thread, so the test harness's other
//! threads do not move it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

use kui_text::{FontLibrary, SystemFonts, TextEngine, TextStyle};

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

/// The deterministic face this crate's tests bundle (`fonts/`).
const TUFFY: &[u8] = include_bytes!("../fonts/Tuffy.ttf");

#[test]
fn an_engine_hit_allocates_nothing() {
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let mut engine = TextEngine::new(&library);
    let plain = TextStyle::default();
    let label = engine.style(&TextStyle::default().single_line());
    let texts = [
        "AAPL 187.42",
        "MSFT 411.20",
        "a label that wraps at sixty pixels",
    ];
    let frame = |engine: &mut TextEngine| {
        for text in texts {
            black_box(engine.shape_style(text, &plain, None, 1.0));
            // A width it fits: served from the unbounded entry.
            black_box(engine.shape_style(text, &plain, Some(400.0), 1.0));
            // Wrapped, then at its laid-out width (the alias).
            let wrapped = engine.shape_style(text, &plain, Some(60.0), 2.0).width() / 2.0;
            black_box(engine.shape_style(text, &plain, Some(wrapped), 2.0));
            // Truncated by the ellipsis search.
            black_box(engine.shape(text, label, Some(40.0), 1.0));
        }
    };
    // Control: the misses allocate, so the counter sees this thread's work.
    let before = allocations();
    frame(&mut engine);
    let misses = engine.counters().shape_invocations;
    assert!(misses >= 9, "anchor: the first frame shapes ({misses})");
    assert!(allocations() - before > 0, "a miss allocates");

    let before = allocations();
    for _ in 0..1_000 {
        frame(&mut engine);
    }
    assert_eq!(
        engine.counters().shape_invocations,
        misses,
        "every later lookup hits"
    );
    assert_eq!(
        allocations() - before,
        0,
        "allocations in 1,000 frames of cache hits"
    );
}
