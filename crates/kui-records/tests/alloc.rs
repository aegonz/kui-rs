//! A reused delta of the same shape allocates nothing: building it, and
//! folding a newer delta into it. Folding a thousand frames into one
//! accumulated delta costs the same per fold.
//!
//! The counting allocator counts per thread, so other tests running in
//! this binary at the same time do not disturb the count.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

use kui_records::{
    DeltaCapacity, DeltaFlags, FoldReport, FrameDelta, GLYPH_SLOTS, GlyphKeyBits, Layer, LineRec,
    Paint, PaletteEntry, PropId, QuadRec, RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId,
    SlotRef,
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

fn seg(index: u32, generation: u32) -> SegmentId {
    SegmentId::new(index, generation).expect("24-bit index")
}

fn prop(index: u32) -> PropId {
    PropId::new(index, 0).expect("24-bit index")
}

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
            id: seg(first_index + i, 0),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: u64::from(i) * 16,
            clip_group: 0,
        });
        segment.push(&quads[..1]);
        segment.push(lines);
        segment.push(&quads[1..]);
        segment.finish();
    }
    for i in 0..10 {
        delta.remove_segment(seg(5000 + first_index + i, 1));
        delta.set_order_key(seg(6000 + first_index + i, 0), u64::from(i));
    }
    for i in 0..20 {
        delta.write_row(
            prop(first_index + i),
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll).with_translation(0.0, i as f32),
        );
    }
    for i in 0..10 {
        delta.remove_row(PropId::new(2000 + first_index + i, 1).expect("24-bit index"));
    }
    delta
        .write_palette(0, &[PaletteEntry { rgba: [0.5; 4] }; 8])
        .expect("in range");
}

#[test]
fn reused_deltas_allocate_nothing() {
    let quads = [QuadRec::new([0.0, 0.0, 100.0, 24.0], Paint::slot(1), RowIndex::ZERO); 2];
    let lines = [LineRec::new([0.0; 2], [10.0, 0.0], 1.0, Paint::slot(2), RowIndex::ZERO); 4];
    let mut newer = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);

    // Warm-up: the first round may grow the index and the vectors.
    for _ in 0..2 {
        accumulated.reset();
        newer.reset();
        fill(&mut accumulated, 0, 2000, &quads, &lines);
        fill(&mut newer, 1000, 2000, &quads, &lines);
        assert!(!accumulated.absorb_newer(&newer).overflowed);
    }
    let folded_segments = accumulated.segments().len();
    assert_eq!(
        folded_segments, 3000,
        "half the accumulated writes survive the fold"
    );

    let build = allocations_during(|| {
        for _ in 0..100 {
            newer.reset();
            fill(&mut newer, 1000, 2000, &quads, &lines);
        }
    });
    assert_eq!(
        build, 0,
        "a reset delta refilled with the same shape allocated"
    );

    let fold = allocations_during(|| {
        for _ in 0..100 {
            accumulated.reset();
            fill(&mut accumulated, 0, 2000, &quads, &lines);
            assert!(!accumulated.absorb_newer(&newer).overflowed);
        }
    });
    assert_eq!(
        fold, 0,
        "a fold into a reused delta of the same shape allocated"
    );
    assert_eq!(accumulated.segments().len(), folded_segments);
}

/// One frame of an animating list: `segments` segments of three runs
/// rewritten in place, two order edits, five rows and one palette entry.
fn one_frame(
    delta: &mut FrameDelta,
    frame: u32,
    segments: u32,
    quads: &[QuadRec],
    lines: &[LineRec],
) {
    delta.reset();
    delta.seq = u64::from(frame);
    for i in 0..segments {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: seg(i, 0),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: u64::from(i) * 16,
            clip_group: 0,
        });
        segment.push(&quads[..1]);
        segment.push(lines);
        segment.push(&quads[1..]);
        segment.finish();
    }
    delta.set_order_key(seg(100, 0), u64::from(frame));
    delta.set_order_key(seg(101, 0), u64::from(frame));
    for i in 0..5 {
        delta.write_row(
            prop(i),
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll)
                .with_translation(0.0, frame as f32),
        );
    }
    delta
        .write_palette(3, &[PaletteEntry { rgba: [0.25; 4] }])
        .expect("in range");
}

#[test]
fn a_thousand_folds_cost_the_same_each_and_allocate_nothing() {
    // Default shells, as the pool makes them. Five segments of three runs
    // a frame: a thousand frames' garbage runs fit the default 16,384.
    let quads = [QuadRec::new([0.0, 0.0, 100.0, 24.0], Paint::slot(1), RowIndex::ZERO); 2];
    let lines = [LineRec::new([0.0; 2], [10.0, 0.0], 1.0, Paint::slot(2), RowIndex::ZERO); 4];
    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut frame = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    one_frame(&mut accumulated, 0, 5, &quads, &lines);
    one_frame(&mut frame, 0, 5, &quads, &lines);

    let mut reports = Vec::with_capacity(1000);
    let mut times = Vec::with_capacity(1000);
    let allocations = allocations_during(|| {
        for n in 1..=1000 {
            one_frame(&mut frame, n, 5, &quads, &lines);
            let start = Instant::now();
            let report = accumulated.absorb_newer(&frame);
            times.push(start.elapsed());
            reports.push(report);
        }
    });
    assert_eq!(allocations, 0, "a fold or a frame allocated");
    let expected = FoldReport {
        entries: 5 + 15 + 2 + 5 + 1,
        bytes_copied: 5 * (2 * 48 + 4 * 32) + 16,
        overflowed: false,
    };
    assert!(
        reports.iter().all(|r| *r == expected),
        "the work per fold changed: {:?}",
        reports.iter().find(|r| **r != expected)
    );
    assert_eq!(accumulated.segments().len(), 5, "rewrites replace in place");
    assert_eq!(accumulated.seq, 1000);
    let mean = |slice: &[Duration]| slice.iter().sum::<Duration>() / slice.len() as u32;
    println!(
        "fold of one frame: first 100 mean {:?}, last 100 mean {:?}, accumulated arena {} bytes",
        mean(&times[..100]),
        mean(&times[900..]),
        accumulated.arena().len()
    );
}

#[test]
fn a_fold_that_would_grow_a_list_overflows_instead() {
    // Ten segments of three runs a frame: the default 16,384 runs hold the
    // first frame and 545 folds; the 546th would grow the list under the
    // mailbox lock, so it overflows, and so does every fold after it.
    let quads = [QuadRec::new([0.0, 0.0, 100.0, 24.0], Paint::slot(1), RowIndex::ZERO); 2];
    let lines = [LineRec::new([0.0; 2], [10.0, 0.0], 1.0, Paint::slot(2), RowIndex::ZERO); 4];
    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut frame = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    one_frame(&mut accumulated, 0, 10, &quads, &lines);
    one_frame(&mut frame, 0, 10, &quads, &lines);

    let mut overflowed = Vec::with_capacity(1000);
    let allocations = allocations_during(|| {
        for n in 1..=1000 {
            one_frame(&mut frame, n, 10, &quads, &lines);
            overflowed.push(accumulated.absorb_newer(&frame).overflowed);
        }
    });
    assert_eq!(allocations, 0, "a fold grew a list");
    assert_eq!(
        overflowed.iter().position(|&o| o),
        Some(545),
        "fold 546 overflows"
    );
    assert!(
        overflowed[545..].iter().all(|&o| o),
        "the overflow is sticky"
    );
    assert!(accumulated.flags.contains(DeltaFlags::OVERFLOWED));
}

/// Assign every glyph slot at `generation`.
fn assign_every_slot(delta: &mut FrameDelta, generation: u8) {
    assign_slots(delta, 0..GLYPH_SLOTS, generation);
}

/// Assign the glyph slots `indices` at `generation`.
fn assign_slots(delta: &mut FrameDelta, indices: std::ops::Range<u32>, generation: u8) {
    for index in indices {
        let slot = SlotRef::new(index, generation).expect("24-bit index");
        let key = GlyphKeyBits::from_words([index, u32::from(generation), 0, 0]);
        delta.assign_slot(slot, key).expect("a glyph slot");
    }
}

#[test]
fn a_whole_slot_map_builds_and_folds_into_any_shell_without_allocating() {
    // Every pooled shell holds an assignment of every glyph slot, however
    // small its other capacities. An ordinary frame assigning the other
    // half of the slots, then a reset's and a FULL delta's whole maps, fold
    // into an accumulated delta without growing a list or overflowing.
    let tiny = DeltaCapacity {
        arena_bytes: 0,
        segments: 0,
        runs: 0,
        edits: 0,
        ids: 0,
    };
    for capacity in [tiny, DeltaCapacity::STARTING] {
        let mut accumulated = FrameDelta::with_capacity(capacity);
        let mut ordinary = FrameDelta::with_capacity(capacity);
        let mut reset = FrameDelta::with_capacity(capacity);
        let mut full = FrameDelta::with_capacity(capacity);
        let half = GLYPH_SLOTS / 2;
        let allocations = allocations_during(|| {
            assign_slots(&mut accumulated, 0..half, 1);
            assign_slots(&mut ordinary, half..GLYPH_SLOTS, 2);
            reset.reset_slots();
            assign_every_slot(&mut reset, 3);
            full.flags.insert(DeltaFlags::FULL);
            assign_every_slot(&mut full, 4);
            let report = accumulated.absorb_newer(&ordinary);
            assert!(!report.overflowed, "{capacity:?}: the other half");
            assert_eq!(report.entries, half as usize);
            let assigned = accumulated.slot_assignments();
            assert_eq!(assigned.len(), GLYPH_SLOTS as usize, "both halves");
            assert!(
                assigned
                    .iter()
                    .all(|a| a.slot.generation() == 1 + u8::from(a.slot.index() >= half)),
                "each half keeps its own assignment"
            );
            for (newer, generation) in [(&reset, 3), (&full, 4)] {
                let report = accumulated.absorb_newer(newer);
                assert!(!report.overflowed, "{capacity:?}: generation {generation}");
                assert_eq!(report.entries, GLYPH_SLOTS as usize);
                let assigned = accumulated.slot_assignments();
                assert_eq!(assigned.len(), GLYPH_SLOTS as usize);
                assert!(
                    assigned.iter().all(|a| a.slot.generation() == generation),
                    "the newer map replaced the older one"
                );
            }
        });
        assert_eq!(
            allocations, 0,
            "{capacity:?}: a slot list or its index grew"
        );
    }
}

#[test]
fn a_fold_into_a_bare_shell_with_assignments_overflows_instead_of_growing() {
    // A shell made by `FrameDelta::new` has no room for slot assignments:
    // folding one in would grow its list under the mailbox lock. A reset
    // alone needs no room and folds.
    let mut accumulated = FrameDelta::new();
    let mut reset = FrameDelta::new();
    reset.reset_slots();
    let mut assigning = FrameDelta::new();
    let slot = SlotRef::new(3, 1).expect("24-bit index");
    assigning
        .assign_slot(slot, GlyphKeyBits::from_words([3, 0, 0, 0]))
        .expect("a glyph slot");
    let mut reports = [FoldReport::default(); 2];
    let allocations = allocations_during(|| {
        reports = [
            accumulated.absorb_newer(&reset),
            accumulated.absorb_newer(&assigning),
        ];
    });
    assert_eq!(allocations, 0, "a fold grew the slot list");
    assert!(!reports[0].overflowed, "a reset alone folds");
    assert!(reports[1].overflowed, "the assignment overflows");
    assert!(accumulated.flags.contains(DeltaFlags::OVERFLOWED));
    assert!(accumulated.slot_assignments().is_empty());
}

/// One frame of a respread: `count` unmoved segments from index 1000
/// rekeyed, as order edits or as rekeys that keep the order.
fn respread(delta: &mut FrameDelta, frame: u32, count: u32, as_rekeys: bool) {
    respread_from(delta, frame, 1000, count, as_rekeys);
}

/// [`respread`] from index `first`.
fn respread_from(delta: &mut FrameDelta, frame: u32, first: u32, count: u32, as_rekeys: bool) {
    delta.reset();
    delta.seq = u64::from(frame);
    for i in 0..count {
        let (id, key) = (seg(first + i, 0), u64::from(frame) << 32 | u64::from(i));
        if as_rekeys {
            delta.rekey_keeping_order(id, key);
        } else {
            delta.set_order_key(id, key);
        }
    }
}

/// A respread of 2,500 segments a frame, past the default shell's 1,024
/// order edits and past half its 4,096-entry rekey list, folds a thousand
/// times into that list: one entry an index, no allocation, no overflow.
/// The same keys as order edits (the positive control) overflow the
/// first fold.
#[test]
fn respreads_past_the_edit_list_fold_and_allocate_nothing() {
    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut frame = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    respread(&mut accumulated, 0, 2500, true);
    let mut reports = Vec::with_capacity(1000);
    let allocations = allocations_during(|| {
        for n in 1..=1000 {
            respread(&mut frame, n, 2500, true);
            reports.push(accumulated.absorb_newer(&frame));
        }
    });
    assert_eq!(allocations, 0, "a respread or its fold allocated");
    let expected = FoldReport {
        entries: 2500,
        bytes_copied: 0,
        overflowed: false,
    };
    assert!(reports.iter().all(|r| *r == expected), "{:?}", reports[0]);
    assert_eq!(accumulated.rekeys().len(), 2500, "one rekey an index");
    assert!(accumulated.order_edits().is_empty());
    assert!(
        accumulated.rekeys().iter().all(|r| r.key >> 32 == 1000),
        "the newest keys"
    );

    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    respread(&mut accumulated, 0, 1000, false);
    respread(&mut frame, 1, 2000, false);
    assert!(
        accumulated.absorb_newer(&frame).overflowed,
        "as order edits, the same respread passes the edit list"
    );
}

/// A scene with more segments than the rekey list holds (4,096): once
/// both shells' indices have grown to 10,000 segments, as a FULL of that
/// scene grows them, respreads of the same 2,500 segments at indices past
/// the list's capacity fold with no allocation and no overflow, though
/// neither the two lists' lengths nor the index bound fit the list. A
/// respread of 2,500 other segments (the positive control: 5,000 rekeys
/// in all) overflows, with no allocation.
#[test]
fn respreads_past_the_rekey_lists_capacity_fold_by_index() {
    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut frame = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    for delta in [&mut accumulated, &mut frame] {
        for i in 0..10_000 {
            delta.set_order_key(seg(i, 0), 0);
        }
        delta.reset();
    }
    respread_from(&mut accumulated, 0, 5000, 2500, true);
    let mut reports = Vec::with_capacity(10);
    let allocations = allocations_during(|| {
        for n in 1..=10 {
            respread_from(&mut frame, n, 5000, 2500, true);
            reports.push(accumulated.absorb_newer(&frame));
        }
    });
    assert_eq!(allocations, 0, "a respread or its fold allocated");
    assert!(reports.iter().all(|r| !r.overflowed), "{:?}", reports[0]);
    assert_eq!(accumulated.rekeys().len(), 2500, "one rekey an index");
    assert_eq!(accumulated.rekeys().first().map(|r| r.key >> 32), Some(10));

    respread_from(&mut frame, 11, 7500, 2500, true);
    let mut report = FoldReport::default();
    let allocations = allocations_during(|| report = accumulated.absorb_newer(&frame));
    assert_eq!(allocations, 0, "the overflow allocated");
    assert!(report.overflowed, "5,000 rekeys pass the 4,096-entry list");
}

#[test]
fn row_removals_past_edit_capacity_overflow_without_allocating() {
    let mut accumulated = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut newer = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    for i in 0..600 {
        accumulated.remove_row(PropId::new(i, 1).expect("id"));
    }
    for i in 600..1200 {
        newer.remove_row(PropId::new(i, 1).expect("id"));
    }
    let mut report = FoldReport::default();
    let allocations = allocations_during(|| report = accumulated.absorb_newer(&newer));
    assert_eq!(allocations, 0, "overflowing removed_rows must not allocate");
    assert!(report.overflowed, "1,200 removals pass the 1,024 edit cap");
    assert!(accumulated.flags.contains(DeltaFlags::OVERFLOWED));
    assert!(accumulated.removed_rows().is_empty());
}

#[test]
fn the_counter_sees_allocations() {
    let counted = allocations_during(|| drop(std::hint::black_box(vec![0u8; 64])));
    assert_eq!(counted, 1, "the allocator would miss a planted allocation");
}
