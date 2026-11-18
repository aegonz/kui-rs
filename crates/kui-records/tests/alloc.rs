//! A reused delta of the same shape allocates nothing: building it, and
//! folding a displaced delta into it.
//!
//! The counting allocator counts per thread, so other tests running in
//! this binary at the same time do not disturb the count.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use kui_records::{
    DeltaCapacity, FrameDelta, Layer, LineRec, Paint, PaletteEntry, PropId, QuadRec, RowKind,
    RowLocal, SegmentHeader, SegmentId,
};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call forwards to the system allocator unchanged; the
// thread-local counter is const-initialized and has no destructor, so
// touching it never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract is forwarded.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is forwarded.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract is forwarded.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocations_during(f: impl FnOnce()) -> u64 {
    let before = ALLOCATIONS.with(Cell::get);
    f();
    ALLOCATIONS.with(Cell::get) - before
}

/// A frame of a list screen: `segments` rows of quad, four lines, quad;
/// a few removals, order edits and rows; one palette range.
fn fill(
    delta: &mut FrameDelta,
    first_index: u32,
    segments: u32,
    quads: &[QuadRec],
    lines: &[LineRec],
) {
    delta.seq += 1;
    for i in 0..segments {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(first_index + i, 0),
            layer: Layer::Base,
            root_row: 0,
            order_key: u64::from(i) * 16,
            clip_group: 0,
        });
        segment.push(&quads[..1]);
        segment.push(lines);
        segment.push(&quads[1..]);
        segment.finish([0.0, 0.0, 100.0, 24.0]);
    }
    for i in 0..10 {
        delta.remove_segment(SegmentId::new(5000 + first_index + i, 1));
        delta.set_order_key(SegmentId::new(6000 + first_index + i, 0), u64::from(i));
    }
    for i in 0..20 {
        delta.write_row(
            PropId::new(first_index + i, 0),
            RowLocal::new(0, RowKind::Scroll).with_translation(0.0, i as f32),
        );
    }
    delta
        .write_palette(0, &[PaletteEntry { rgba: [0.5; 4] }; 8])
        .expect("in range");
}

#[test]
fn reused_deltas_allocate_nothing() {
    let quads = [QuadRec::new([0.0, 0.0, 100.0, 24.0], Paint::slot(1), 0); 2];
    let lines = [LineRec::new([0.0; 2], [10.0, 0.0], 1.0, Paint::slot(2), 0); 4];
    let mut newer = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut older = FrameDelta::with_capacity(DeltaCapacity::STARTING);

    // Warm-up: the first round may grow the index and the vectors.
    for _ in 0..2 {
        older.reset();
        newer.reset();
        fill(&mut older, 0, 2000, &quads, &lines);
        fill(&mut newer, 1000, 2000, &quads, &lines);
        newer.absorb_displaced(&older);
    }
    let folded_segments = newer.segments().len();
    assert_eq!(
        folded_segments, 3000,
        "half the older writes survive the fold"
    );

    let build = allocations_during(|| {
        for _ in 0..100 {
            older.reset();
            fill(&mut older, 0, 2000, &quads, &lines);
        }
    });
    assert_eq!(
        build, 0,
        "a reset delta refilled with the same shape allocated"
    );

    let fold = allocations_during(|| {
        for _ in 0..100 {
            newer.reset();
            fill(&mut newer, 1000, 2000, &quads, &lines);
            newer.absorb_displaced(&older);
        }
    });
    assert_eq!(
        fold, 0,
        "a fold into a reused delta of the same shape allocated"
    );
    assert_eq!(newer.segments().len(), folded_segments);
}

#[test]
fn the_counter_sees_allocations() {
    let counted = allocations_during(|| drop(std::hint::black_box(vec![0u8; 64])));
    assert_eq!(counted, 1, "the allocator would miss a planted allocation");
}
