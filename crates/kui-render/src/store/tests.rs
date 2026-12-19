//! The store without a GPU: placement, retirement and the table's bounds.

use kui_records::{
    DeltaFlags, EffectRec, FrameDelta, GlyphRec, Layer, LineRec, Paint, QuadRec, RowIndex,
    SegmentHeader, SegmentId, SeriesDrawRec, SlotRef, SpriteRec,
};
use kui_types::Color;

use super::*;

const QUAD: u64 = 48;

/// A sink that keeps every write's range.
#[derive(Default)]
struct Recorder(Vec<(u64, u64)>);

impl Sink for Recorder {
    fn write(&mut self, offset: u64, bytes: &[u8]) {
        self.0.push((offset, bytes.len() as u64));
    }
}

fn config(records: u32, budget_bytes: u64) -> StoreConfig {
    StoreConfig {
        records: [records; DRAWN.len()],
        transient: 64,
        segments: 64,
        runs: 64,
        max_rows: 16,
        budget_bytes,
        pending: 1 << 12,
        max_records: [MAX_RECORDS; DRAWN.len()],
        emitters: 64,
        max_emitters: MAX_RECORDS,
    }
}

fn write(delta: &mut FrameDelta, index: u32, generation: u32, quads: usize) {
    let quad = QuadRec::new(
        [0.0, 0.0, 1.0, 1.0],
        Paint::Literal(Color::rgb(1, 2, 3)),
        RowIndex::ZERO,
    );
    let mut segment = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(index, generation).expect("small id"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    });
    segment.push(&vec![quad; quads]);
    segment.finish();
}

/// Apply `delta` on `frame` as the window does; the record writes made.
fn apply(store: &mut Store, delta: &FrameDelta, frame: Frame) -> Recorder {
    store.retire(frame.fence);
    if delta.flags.contains(DeltaFlags::FULL) {
        store.reset(frame);
    }
    store.apply_structure(delta, frame);
    let mut sink = Recorder::default();
    store.write_records(delta, 0, Filter::All, frame, &mut sink);
    sink
}

fn idle(last: u64) -> Frame {
    Frame {
        fence: Fence { done: last, last },
        in_place: true,
    }
}

fn busy(done: u64, last: u64) -> Frame {
    Frame {
        fence: Fence { done, last },
        in_place: false,
    }
}

fn block_of(store: &Store, index: usize) -> Option<alloc::Block> {
    match store.table.get(index)?.parts[0].place {
        Place::Retained(block) => Some(block),
        _ => None,
    }
}

#[test]
fn same_class_rewrites_keep_their_block() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 3);
    apply(&mut store, &delta, idle(0));
    let block = block_of(&store, 0).expect("placed");
    assert_eq!(block.capacity, 4);
    delta.reset();
    write(&mut delta, 0, 0, 4);
    let writes = apply(&mut store, &delta, busy(0, 1));
    assert_eq!(block_of(&store, 0), Some(block), "class 4 again: in place");
    assert_eq!(writes.0, [(u64::from(block.first) * QUAD, 4 * QUAD)]);
    let stats = store.stats();
    assert_eq!((stats.moves, stats.rewrites_in_place), (0, 1));
}

#[test]
fn a_block_freed_on_a_staged_frame_waits_for_that_frame() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 1);
    apply(&mut store, &delta, idle(0));
    let old = block_of(&store, 0).expect("placed");
    // Frame 2 is being built while frame 1 runs: segment 0 grows to class
    // 2 and segment 1 takes a one-record block, which must not be the one
    // frame 1 still reads.
    delta.reset();
    write(&mut delta, 0, 0, 2);
    write(&mut delta, 1, 0, 1);
    apply(&mut store, &delta, busy(0, 1));
    assert_ne!(block_of(&store, 1), Some(old), "reused while read");
    assert_eq!(store.stats().retiring_bytes, QUAD);
    // Frame 2 went out and frame 1 is done: still waiting for frame 2,
    // whose staged copies may write the block.
    store.retire(Fence { done: 1, last: 2 });
    assert_eq!(store.stats().retiring_bytes, QUAD);
    store.retire(Fence { done: 2, last: 2 });
    assert_eq!(store.stats().retiring_bytes, 0);
}

#[test]
fn blocks_from_retired_space_are_fresh_until_their_frame_goes_out() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 1);
    apply(&mut store, &delta, idle(0));
    delta.reset();
    write(&mut delta, 1, 0, 1);
    let frame = busy(0, 1);
    apply(&mut store, &delta, frame);
    let mut fresh = Recorder::default();
    let mut stale = Recorder::default();
    store.write_records(&delta, 0, Filter::Fresh, frame, &mut fresh);
    store.write_records(&delta, 0, Filter::Stale, frame, &mut stale);
    assert_eq!(
        (fresh.0.len(), stale.0.len()),
        (1, 0),
        "a new block is fresh"
    );
    // A FULL delta on a staged frame: every block may still be read.
    delta.reset();
    delta.flags.insert(DeltaFlags::FULL);
    write(&mut delta, 0, 0, 1);
    let frame = busy(0, 2);
    apply(&mut store, &delta, frame);
    let mut stale = Recorder::default();
    store.write_records(&delta, 0, Filter::Stale, frame, &mut stale);
    assert_eq!(stale.0.len(), 1, "after a reset nothing is fresh");
}

#[test]
fn past_the_budget_segments_take_the_transient_region() {
    // Room for exactly four one-record blocks.
    let mut store = Store::new(config(1024, 4 * QUAD));
    let mut delta = FrameDelta::new();
    for index in 0..5 {
        write(&mut delta, index, 0, 1);
    }
    let writes = apply(&mut store, &delta, idle(0));
    assert_eq!(writes.0.len(), 4, "four retained writes");
    let stats = store.stats();
    assert_eq!((stats.over_budget, stats.transient_bytes), (1, QUAD));
    let (offset, bytes) = store.take_transient(0).expect("the region is behind");
    assert_eq!((offset, bytes.len() as u64), (1024 * QUAD, QUAD));
    assert!(store.take_transient(0).is_none(), "written once");
    store.refresh();
    let drawn: u32 = store.painter().iter().map(|entry| entry.count).sum();
    assert_eq!(drawn, 5, "every segment is drawn");
    // Removing a retained one frees room: the next rewrite of the
    // transient segment moves back.
    delta.reset();
    delta.remove_segment(SegmentId::new(0, 0).expect("id"));
    apply(&mut store, &delta, idle(1));
    store.refresh();
    delta.reset();
    write(&mut delta, 4, 0, 1);
    apply(&mut store, &delta, idle(2));
    let block = block_of(&store, 4).expect("moved back to a block");
    assert_eq!(store.stats().transient_bytes, 0);
    // Its count is unchanged: the move alone sends its entry to the block.
    let changes = store.refresh();
    assert!(changes.addresses && !changes.structure, "{changes:?}");
    assert_eq!(
        store.painter().last().map(|entry| entry.first),
        Some(block.first)
    );
}

/// A removal frees room that a rewrite in the same delta takes.
#[test]
fn a_removal_makes_room_for_a_rewrite_in_the_same_delta() {
    let mut store = Store::new(config(1024, 4 * QUAD));
    let mut delta = FrameDelta::new();
    for index in 0..5 {
        write(&mut delta, index, 0, 1);
    }
    apply(&mut store, &delta, idle(0));
    store.refresh();
    assert!(block_of(&store, 4).is_none(), "past the budget");
    delta.reset();
    delta.remove_segment(SegmentId::new(0, 0).expect("id"));
    write(&mut delta, 4, 0, 1);
    apply(&mut store, &delta, idle(1));
    let block = block_of(&store, 4).expect("moved back to a block");
    assert_eq!(store.stats().transient_bytes, 0);
    store.refresh();
    assert_eq!(
        store.painter().last().map(|entry| entry.first),
        Some(block.first)
    );
}

/// A segment of two quads and two lines (lines first when `lines_first`).
fn write_mixed(delta: &mut FrameDelta, index: u32, lines_first: bool) {
    let paint = Paint::Literal(Color::rgb(1, 2, 3));
    let quad = QuadRec::new([0.0, 0.0, 1.0, 1.0], paint, RowIndex::ZERO);
    let line = LineRec::new([0.0, 0.0], [1.0, 1.0], 1.0, paint, RowIndex::ZERO);
    let mut segment = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(index, 0).expect("small id"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    });
    if lines_first {
        segment.push(&[line; 2]);
        segment.push(&[quad; 2]);
    } else {
        segment.push(&[quad; 2]);
        segment.push(&[line; 2]);
    }
    segment.finish();
}

/// A rewrite that swaps its runs' kinds keeps every count and block, and
/// still sends each entry to its new kind. The layering cuts its groups
/// again: a run's kind is its slot in its group's profile.
#[test]
fn a_kind_swap_with_equal_counts_reads_its_addresses_again() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    write_mixed(&mut delta, 0, false);
    apply(&mut store, &delta, idle(0));
    store.refresh();
    let slots = |store: &Store| -> Vec<u8> { store.painter().iter().map(|e| e.slot).collect() };
    let before = slots(&store);
    assert_eq!(before.len(), 2);
    assert_ne!(before[0], before[1]);
    delta.reset();
    write_mixed(&mut delta, 0, true);
    apply(&mut store, &delta, idle(1));
    assert_eq!(store.touched, [0], "the kinds changed: read again");
    let changes = store.refresh();
    assert!(changes.addresses && changes.structure, "{changes:?}");
    assert_eq!(slots(&store), [before[1], before[0]]);
}

/// A segment of one kind or none, written by one run of it or none, takes
/// the single-kind path; a mixed write, one that changes the segment's
/// kind, or a write of several runs that keeps any, the path over every
/// kind. Either way the mask ends as the parts that hold a place.
#[test]
fn writes_of_one_kind_take_the_single_kind_path() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    let mut frame = 0;
    let mut step = |store: &mut Store, edit: &dyn Fn(&mut FrameDelta)| {
        delta.reset();
        edit(&mut delta);
        let before = store.paths;
        apply(store, &delta, idle(frame));
        frame += 1;
        (store.paths.0 - before.0, store.paths.1 - before.1)
    };
    let lines = |delta: &mut FrameDelta| {
        let line = LineRec::new([0.0, 0.0], [1.0, 1.0], 1.0, Paint::slot(1), RowIndex::ZERO);
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(0, 0).expect("small id"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: 0,
            clip_group: 0,
        });
        segment.push(&[line; 3]);
        segment.finish();
    };
    assert_eq!(
        step(&mut store, &|d| write(d, 0, 0, 2)),
        (1, 0),
        "new, quads only"
    );
    assert_eq!(
        step(&mut store, &|d| write(d, 0, 0, 5)),
        (1, 0),
        "quads to more quads"
    );
    assert_eq!(
        step(&mut store, &|d| write_mixed(d, 0, false)),
        (0, 1),
        "quads to mixed"
    );
    assert_eq!(
        step(&mut store, &|d| write_mixed(d, 0, true)),
        (0, 1),
        "mixed to mixed"
    );
    assert_eq!(step(&mut store, &lines), (0, 1), "mixed to lines");
    assert_eq!(step(&mut store, &lines), (1, 0), "lines to lines");
    assert_eq!(
        step(&mut store, &|d| write(d, 0, 0, 1)),
        (0, 1),
        "lines to quads"
    );
    let segment = store.table.rows()[0];
    assert_eq!(segment.kinds, 0b001);
    assert_eq!(segment.parts[0].used, 1);
    assert_eq!(
        [segment.parts[1].place, segment.parts[2].place],
        [Place::None; 2]
    );
    assert_eq!(
        step(&mut store, &|d| d.remove_segment(id(0))),
        (0, 0),
        "removed"
    );
    assert_eq!(store.table.rows()[0].kinds, 0, "a removal holds no kind");
    let glyphs = |delta: &mut FrameDelta| {
        let slot = SlotRef::new(0, 1).expect("small index");
        let glyph = GlyphRec::new([4.0, 12.0], slot, Paint::slot(1), RowIndex::ZERO);
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(0, 1).expect("small id"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: 0,
            clip_group: 0,
        });
        for _ in 0..2 {
            segment
                .push_with_bounds(&[glyph], [0.0, 0.0, 8.0, 12.0], 0.0)
                .expect("one row");
        }
        segment.finish();
    };
    assert_eq!(step(&mut store, &glyphs), (1, 0), "re-mounted as glyphs");
    let segment = store.table.rows()[0];
    assert_eq!((segment.kinds, segment.parts[2].used), (0b100, 2));
    let empty = |delta: &mut FrameDelta| {
        let segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(0, 1).expect("small id"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: 0,
            clip_group: 0,
        });
        segment.finish();
    };
    assert_eq!(
        step(&mut store, &empty),
        (1, 0),
        "glyphs to nothing frees them"
    );
    let segment = store.table.rows()[0];
    assert_eq!((segment.kinds, segment.parts[2].place), (0, Place::None));
    assert_eq!(step(&mut store, &empty), (0, 0), "nothing to nothing");
    assert_eq!(
        step(&mut store, &|d| write(d, 0, 1, 1)),
        (1, 0),
        "nothing to quads"
    );
}

/// A write of several runs takes the path over every kind, even of one
/// kind: it is not read for its kinds. The mask still ends as the parts
/// that hold a place, and one run takes the single-kind path again.
#[test]
fn a_write_of_several_runs_takes_the_path_over_every_kind() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    let mut frame = 0;
    let mut step = |store: &mut Store, edit: &dyn Fn(&mut FrameDelta)| {
        delta.reset();
        edit(&mut delta);
        let before = store.paths;
        apply(store, &delta, idle(frame));
        frame += 1;
        (store.paths.0 - before.0, store.paths.1 - before.1)
    };
    let two_rows = |delta: &mut FrameDelta| {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(0, 0).expect("small id"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: 0,
            clip_group: 0,
        });
        for row in 0..2 {
            let row = RowIndex::new(row).expect("small row");
            segment.push(&[QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), row)]);
        }
        segment.finish();
    };
    assert_eq!(step(&mut store, &|d| write(d, 0, 0, 1)), (1, 0), "one run");
    assert_eq!(
        step(&mut store, &two_rows),
        (0, 1),
        "quads in two runs take the path over every kind"
    );
    let segment = store.table.rows()[0];
    assert_eq!((segment.kinds, segment.parts[0].used), (0b001, 2));
    assert_eq!(
        step(&mut store, &|d| write(d, 0, 0, 1)),
        (1, 0),
        "back to one run"
    );
}

/// Lines and glyphs on segment 0 of generation `generation`, `count` of
/// each kind given.
fn write_lines_glyphs(delta: &mut FrameDelta, generation: u32, lines: usize, glyphs: usize) {
    let line = LineRec::new([0.0, 0.0], [1.0, 1.0], 1.0, Paint::slot(1), RowIndex::ZERO);
    let slot = SlotRef::new(0, 1).expect("small index");
    let glyph = GlyphRec::new([4.0, 12.0], slot, Paint::slot(1), RowIndex::ZERO);
    let mut segment = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(0, generation).expect("small id"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: 0,
        clip_group: 0,
    });
    if lines > 0 {
        segment.push(&vec![line; lines]);
    }
    for _ in 0..glyphs {
        segment
            .push_with_bounds(&[glyph], [0.0, 0.0, 8.0, 12.0], 0.0)
            .expect("one row");
    }
    segment.finish();
}

/// Either path places each kind's part for its count and counts what it
/// placed as the loops over every kind did: every retained record, and the
/// stale ones (in blocks an earlier frame handed out).
#[test]
fn each_kind_is_placed_and_counted() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    let mut frame = 0;
    let mut step = |store: &mut Store, edit: &dyn Fn(&mut FrameDelta)| {
        delta.reset();
        edit(&mut delta);
        let at = idle(frame);
        frame += 1;
        store.retire(at.fence);
        let placed = store.apply_structure(&delta, at);
        let used = store.table.rows()[0].parts.map(|part| part.used);
        (placed.records, placed.stale, used)
    };
    let none = [0; DRAWN.len()];
    let quads = |n| move |d: &mut FrameDelta| write(d, 0, 0, n);
    let lines = |n| move |d: &mut FrameDelta| write_lines_glyphs(d, 0, n, 0);
    let glyphs = |n| move |d: &mut FrameDelta| write_lines_glyphs(d, 0, 0, n);
    assert_eq!(
        step(&mut store, &quads(2)),
        ([2, 0, 0, 0], none, [2, 0, 0, 0]),
        "fresh quads"
    );
    assert_eq!(
        step(&mut store, &quads(2)),
        ([2, 0, 0, 0], [2, 0, 0, 0], [2, 0, 0, 0]),
        "in place"
    );
    assert_eq!(
        step(&mut store, &lines(3)),
        ([0, 3, 0, 0], none, [0, 3, 0, 0]),
        "to lines"
    );
    assert_eq!(
        step(&mut store, &lines(3)),
        ([0, 3, 0, 0], [0, 3, 0, 0], [0, 3, 0, 0]),
        "in place"
    );
    assert_eq!(step(&mut store, &lines(9)).2, [0, 9, 0, 0], "more lines");
    assert_eq!(
        step(&mut store, &glyphs(2)),
        ([0, 0, 2, 0], none, [0, 0, 2, 0]),
        "to glyphs"
    );
    assert_eq!(step(&mut store, &glyphs(9)).2, [0, 0, 9, 0], "more glyphs");
    let both = |d: &mut FrameDelta| write_lines_glyphs(d, 0, 3, 2);
    assert_eq!(
        step(&mut store, &both),
        ([0, 3, 2, 0], none, [0, 3, 2, 0]),
        "lines and glyphs"
    );
    assert_eq!(
        step(&mut store, &both),
        ([0, 3, 2, 0], [0, 3, 2, 0], [0, 3, 2, 0]),
        "in place"
    );
}

/// A part that could not be placed (past the transient region's limit)
/// holds no place, so the segment holds no kind until a write fits.
#[test]
fn a_part_not_drawn_holds_no_kind() {
    let mut store = Store::new(StoreConfig {
        max_records: [200; DRAWN.len()],
        ..config(64, 0)
    });
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 300);
    apply(&mut store, &delta, idle(0));
    assert_eq!(store.stats().not_drawn, 1);
    let segment = store.table.rows()[0];
    assert_eq!((segment.kinds, segment.parts[0].place), (0, Place::None));
    delta.reset();
    write(&mut delta, 0, 0, 1);
    apply(&mut store, &delta, idle(1));
    let segment = store.table.rows()[0];
    assert_eq!(segment.kinds, 0b001);
    assert!(matches!(segment.parts[0].place, Place::Transient { .. }));
}

/// Segment `index`'s header, generation 0.
fn header(index: u32) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index, 0).expect("small id"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    }
}

/// `records` series line records, chunk by chunk.
fn series_lines(records: u32) -> Vec<SeriesDrawRec> {
    (0..records)
        .map(|chunk| SeriesDrawRec::line(0, chunk, Paint::slot(1), 1.0, RowIndex::ZERO))
        .collect()
}

/// Push `draws` as one series run with the flags they allow.
fn push_series(segment: &mut kui_records::SegmentRecorder<'_>, draws: &[SeriesDrawRec]) {
    let flags = draws
        .iter()
        .fold(u8::MAX, |flags, draw| flags & draw.run_class());
    segment
        .push_with_bounds_flagged(draws, [0.0, 0.0, 8.0, 8.0], 1.0, flags)
        .expect("one row");
}

/// A store with no series draw places a delta's writes over the three
/// kinds before series draws, until a write brings a series run: that
/// write, one of several runs whose first ones were already counted, starts
/// over with every kind, counted once, and so do the writes after it. Its
/// series run is placed, and the store walks every kind while it holds it
/// and three again once it is gone.
#[test]
fn a_write_that_brings_the_first_series_run_starts_over_with_every_kind() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 2);
    apply(&mut store, &delta, idle(0));
    assert_eq!(store.kinds_placed, CHART_FREE as u8, "no chart");
    delta.reset();
    write(&mut delta, 0, 0, 3);
    let rect = [0.0, 0.0, 8.0, 8.0];
    let sprite = SpriteRec::new(
        rect,
        SlotRef::new(0, 1).expect("small"),
        Paint::slot(1),
        RowIndex::ZERO,
    );
    let mut segment = delta.begin_segment(header(1));
    segment.push(&[QuadRec::new(rect, Paint::slot(1), RowIndex::ZERO)]);
    segment.push(&[sprite; 4]);
    push_series(&mut segment, &series_lines(2));
    segment.finish();
    write(&mut delta, 2, 0, 1);
    apply(&mut store, &delta, idle(1));
    assert_eq!(store.kinds_placed, ALL_KINDS as u8, "the first chart");
    assert_eq!(
        store.stats().unsupported_records,
        4,
        "the sprites, counted once"
    );
    let kinds = |store: &Store| {
        store.table.rows()[..3]
            .iter()
            .map(|row| row.kinds)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(&store),
        [0b0001, 0b1001, 0b0001],
        "every write placed"
    );
    assert!(store.holds_series());
    delta.reset();
    delta.remove_segment(header(1).id);
    apply(&mut store, &delta, idle(2));
    assert!(!store.holds_series(), "the chart gone");
    delta.reset();
    write(&mut delta, 0, 0, 1);
    apply(&mut store, &delta, idle(3));
    assert_eq!(store.kinds_placed, CHART_FREE as u8, "no chart again");
}

/// The store holds a chart while a series record is placed or its block
/// waits for its reader: once the last one is gone and given back, the
/// per-frame steps pass the series kind again, and the next series run
/// brings the chart back.
#[test]
fn the_chart_ends_once_its_last_series_block_is_given_back() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 2);
    apply(&mut store, &delta, idle(0));
    assert!(!store.chart(), "no chart");
    let series = |delta: &mut FrameDelta| {
        let mut segment = delta.begin_segment(header(1));
        push_series(&mut segment, &series_lines(2));
        segment.finish();
    };
    delta.reset();
    series(&mut delta);
    apply(&mut store, &delta, idle(1));
    assert!(store.chart() && store.holds_series(), "a chart");
    delta.reset();
    delta.remove_segment(header(1).id);
    // Submissions up to 2 are in flight: the freed block waits for the
    // one this frame opens.
    apply(&mut store, &delta, busy(1, 2));
    assert!(!store.holds_series(), "no series draw");
    delta.reset();
    apply(&mut store, &delta, busy(2, 3));
    assert!(store.chart(), "its block still read");
    apply(&mut store, &delta, idle(3));
    assert!(!store.chart(), "given back: no chart");
    assert_eq!(store.free_room(), 1 << 12, "the series kind passed");
    series(&mut delta);
    apply(&mut store, &delta, idle(4));
    assert!(store.chart() && store.holds_series(), "a chart again");
}

/// A range brings a chart too, which ends once the range is freed and its
/// block given back.
#[test]
fn the_chart_ends_once_its_last_range_is_given_back() {
    let mut store = Store::new(config(1024, u64::MAX));
    let id = kui_records::RangeId::new(0, 1).expect("small");
    let plot = kui_records::PropId::new(4, 1).expect("small");
    // As the window's apply does: ranges applied when the delta changes
    // one, their writes and growth then taken by the upload.
    let apply_ranges = |store: &mut Store, delta: &FrameDelta, frame: Frame| {
        store.retire(frame.fence);
        if delta.has_range_changes() {
            store.apply_ranges(delta, frame);
        }
        if let Some(ranges) = store.ranges_mut() {
            let _ = ranges.take_grows();
            ranges.written();
        }
    };
    let mut delta = FrameDelta::new();
    delta
        .write_range(id, plot, 0.5, &[[0.0, 1.0], [1.0, 2.0]], false)
        .expect("fits");
    apply_ranges(&mut store, &delta, idle(0));
    assert!(store.chart(), "a range");
    delta.reset();
    delta.free_range(id);
    apply_ranges(&mut store, &delta, busy(0, 1));
    delta.reset();
    apply_ranges(&mut store, &delta, busy(1, 1));
    assert!(store.chart(), "its block still read");
    apply_ranges(&mut store, &delta, idle(2));
    assert!(!store.chart(), "given back: no chart");
}

/// A segment removed is noted gone for damage run by run, its series run
/// with its quads, so the chart's box is drawn again; an effect barrier
/// draws nothing and is not noted.
#[test]
fn a_removed_series_run_is_noted_gone_for_damage() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    let rect = [0.0, 0.0, 2.0, 2.0];
    let mut segment = delta.begin_segment(header(0));
    segment.push(&[QuadRec::new(rect, Paint::slot(1), RowIndex::ZERO)]);
    segment.push(&[EffectRec::new(rect, 0, 0, RowIndex::ZERO)]);
    push_series(&mut segment, &series_lines(2));
    segment.finish();
    apply(&mut store, &delta, idle(0));
    assert_eq!(
        store.live_runs(0).len(),
        3,
        "the quad, the barrier, the series run"
    );
    store.set_noting(true);
    delta.reset();
    delta.remove_segment(header(0).id);
    apply(&mut store, &delta, idle(1));
    let (gone, _) = store.damage_notes().expect("noted");
    let boxes: Vec<_> = gone.iter().map(|gone| (gone.bounds, gone.pad)).collect();
    assert_eq!(boxes.len(), 2, "the quad and the series run: {boxes:?}");
    assert!(
        boxes.contains(&([0.0, 0.0, 8.0, 8.0], 1.0)),
        "the series run's box, padded: {boxes:?}"
    );
}

/// A series run kept with no place (past its slab's limit) still makes a
/// painter entry of the series kind, a draw of no records and not a
/// barrier: the store walks every kind until the next FULL delta.
#[test]
fn a_series_run_kept_with_no_place_keeps_the_series_kind_walked() {
    let mut store = Store::new(StoreConfig {
        max_records: [200; DRAWN.len()],
        ..config(64, 0)
    });
    let mut delta = FrameDelta::new();
    let mut segment = delta.begin_segment(header(0));
    push_series(&mut segment, &series_lines(300));
    segment.finish();
    apply(&mut store, &delta, idle(0));
    assert_eq!(store.stats().not_drawn, 1);
    assert!(store.holds_series(), "a series run kept with no place");
    store.refresh();
    let entries = |store: &Store| -> Vec<(u8, u32)> {
        store
            .painter()
            .iter()
            .map(|entry| (entry.slot, entry.count))
            .collect()
    };
    assert_eq!(
        entries(&store),
        [(SERIES, 0)],
        "a series draw of no records"
    );
    delta.reset();
    write(&mut delta, 1, 0, 1);
    apply(&mut store, &delta, idle(1));
    store.refresh();
    assert_eq!(
        entries(&store),
        [(SERIES, 0), (0, 1)],
        "and still, beside a quad"
    );
    delta.reset();
    delta.flags.insert(DeltaFlags::FULL);
    write(&mut delta, 1, 0, 1);
    apply(&mut store, &delta, idle(2));
    assert!(!store.holds_series(), "a FULL delta with no chart");
}

/// The runs [`write_runs`] pushes, by number: (kind, records, row, kept,
/// records counted unsupported, counted past the rows). A sprite is a kind
/// the store does not draw; an effect is a barrier it keeps, its records
/// counted unsupported all the same; a drawn run past the table's rows is
/// counted once, a barrier past them not at all.
const RUNS: [(KindId, u32, u32, bool, u64, u64); 7] = [
    (KindId::Quad, 2, 0, true, 0, 0),
    (KindId::Quad, 3, 20, false, 0, 1),
    (KindId::Sprite, 4, 0, false, 4, 0),
    (KindId::Effect, 1, 0, true, 1, 0),
    (KindId::Effect, 1, 20, false, 1, 0),
    (KindId::Glyph, 5, 0, true, 0, 0),
    (KindId::Glyph, 6, 1, true, 0, 0),
];

/// Write segment `index` of the [`RUNS`] numbered in `runs`, in order.
fn write_runs(delta: &mut FrameDelta, index: u32, runs: &[usize]) {
    let rect = [0.0, 0.0, 8.0, 8.0];
    let slot = SlotRef::new(0, 1).expect("small index");
    let mut segment = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(index, 0).expect("small id"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: u64::from(index),
        clip_group: 0,
    });
    for &n in runs {
        let (_, count, row, ..) = RUNS[n];
        let (count, row) = (count as usize, RowIndex::new(row).expect("small row"));
        match RUNS[n].0 {
            KindId::Quad => segment.push(&vec![QuadRec::new(rect, Paint::slot(1), row); count]),
            KindId::Sprite => {
                segment.push(&vec![
                    SpriteRec::new(rect, slot, Paint::slot(1), row);
                    count
                ]);
            }
            KindId::Effect => segment.push(&vec![EffectRec::new(rect, 0, 0, row); count]),
            _ => {
                let glyph = GlyphRec::new([4.0, 12.0], slot, Paint::slot(1), row);
                segment
                    .push_with_bounds(&vec![glyph; count], rect, 0.0)
                    .expect("one row");
            }
        }
    }
    segment.finish();
}

/// A write of one run, and one of several with or without runs dropped,
/// keep the runs [`kept`] keeps, in order, count what they drop, and hold
/// and place the kinds of the runs kept, each for its records: new, then
/// rewritten in place, then each to something else: every run dropped,
/// one barrier, only barriers kept, or several runs of another kind. The
/// parts the segment held are freed or moved; the paths taken are the
/// one-kind path for a segment of one kind that keeps no drawn run, the
/// path over every kind for several kinds held or several runs kept, and
/// neither for nothing kept onto nothing held.
#[test]
fn writes_keep_and_count_the_runs_kept_decides() {
    let writes: [(u32, &[usize]); 10] = [
        (0, &[0]),
        (1, &[1]),
        (2, &[2]),
        (3, &[3]),
        (4, &[4]),
        (5, &[5]),
        (6, &[0, 1, 2, 3, 4, 5]),
        (7, &[0, 3, 5]),
        (8, &[5, 2, 0]),
        (9, &[0]),
    ];
    let changes: [(u32, &[usize]); 6] = [
        (0, &[1, 2]),
        (1, &[1, 2]),
        (5, &[3]),
        (6, &[2]),
        (7, &[3, 4]),
        (9, &[5, 6]),
    ];
    let mut store = Store::new(config(64, u64::MAX));
    assert_eq!(store.max_rows, 16, "rows 20 are past the table");
    for (frame, writes) in [&writes[..], &writes[..], &changes[..]]
        .into_iter()
        .enumerate()
    {
        let mut delta = FrameDelta::new();
        for &(index, runs) in writes {
            write_runs(&mut delta, index, runs);
        }
        let (before, paths) = (store.stats(), store.paths);
        apply(&mut store, &delta, idle(frame as u64));
        let after = store.stats();
        if frame == 2 {
            let taken = (store.paths.0 - paths.0, store.paths.1 - paths.1);
            assert_eq!(taken, (2, 3), "the paths of the changes");
        }
        let all = writes
            .iter()
            .flat_map(|(_, runs)| runs.iter().map(|&n| RUNS[n]));
        let (unsupported, past) = all.fold((0, 0), |(u, p), run| (u + run.4, p + run.5));
        assert_eq!(
            (
                after.unsupported_records - before.unsupported_records,
                after.row_out_of_range - before.row_out_of_range
            ),
            (unsupported, past),
            "frame {frame}: the drops counted once each"
        );
        for &(index, runs) in writes {
            let kept: Vec<_> = runs.iter().map(|&n| RUNS[n]).filter(|run| run.3).collect();
            let held: Vec<_> = store
                .table
                .runs_of(index as usize)
                .iter()
                .map(|run| (run.kind, run.count, run.row))
                .collect();
            let want: Vec<_> = kept.iter().map(|run| (run.0, run.1, run.2)).collect();
            assert_eq!(held, want, "frame {frame}, segment {index}: the kept runs");
            let mut need = [0; DRAWN.len()];
            for run in &kept {
                if let Some(slot) = slot(run.0) {
                    need[slot] += run.1;
                }
            }
            let segment = store.table.rows()[index as usize];
            let kinds =
                (0..DRAWN.len()).fold(0, |kinds, slot| kinds | u8::from(need[slot] > 0) << slot);
            assert_eq!(
                (segment.kinds, segment.parts.map(|part| part.used)),
                (kinds, need),
                "frame {frame}, segment {index}: the kinds held and placed"
            );
        }
    }
}

#[test]
fn the_painter_list_follows_keys_then_runs() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    for index in 0..3 {
        write(&mut delta, index, 0, 1);
    }
    apply(&mut store, &delta, idle(0));
    let changes = store.refresh();
    assert!(changes.structure && changes.addresses);
    let firsts = |store: &Store| -> Vec<u32> { store.painter().iter().map(|e| e.first).collect() };
    assert_eq!(firsts(&store), [0, 1, 2]);
    delta.reset();
    delta.set_order_key(SegmentId::new(0, 0).expect("id"), 10);
    apply(&mut store, &delta, idle(1));
    assert!(store.refresh().structure);
    assert_eq!(firsts(&store), [1, 2, 0], "segment 0 now draws last");
    assert_eq!(store.stats().sorts, 2);
    // A rewrite in its block's class changes nothing of the list; one that
    // moves to a new class updates its own entry and walks nothing.
    delta.reset();
    write(&mut delta, 1, 0, 1);
    apply(&mut store, &delta, idle(2));
    assert!(
        store.touched.is_empty(),
        "a rewrite in place reads no address"
    );
    assert_eq!(store.refresh(), PainterChanges::default());
    delta.reset();
    write(&mut delta, 1, 0, 3);
    apply(&mut store, &delta, idle(3));
    let changes = store.refresh();
    assert!(changes.addresses && !changes.structure, "{changes:?}");
    assert_eq!(store.painter()[0].count, 3);
    // A count that changes inside its block's class keeps the block, and
    // the entry still takes the new count.
    let block = block_of(&store, 1);
    delta.reset();
    write(&mut delta, 1, 0, 4);
    apply(&mut store, &delta, idle(4));
    assert_eq!(block_of(&store, 1), block, "class 4 again: in place");
    let changes = store.refresh();
    assert!(changes.addresses && !changes.structure, "{changes:?}");
    assert_eq!(store.painter()[0].count, 4);
    assert_eq!(
        store.stats().rebuilds,
        2,
        "walked for the mount and the key edit only"
    );
}

/// A kind whose retained space has no block for a segment the budget
/// admits grows: the blocks it holds keep their places, the window is told
/// what to copy, and nothing goes undrawn.
#[test]
fn a_full_kind_grows_and_keeps_its_blocks() {
    let mut store = Store::new(config(4, u64::MAX));
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 2);
    write(&mut delta, 1, 0, 2);
    apply(&mut store, &delta, idle(0));
    let held = [block_of(&store, 0), block_of(&store, 1)];
    assert_eq!(store.take_grows(), [None; DRAWN.len()]);
    delta.reset();
    write(&mut delta, 2, 0, 3);
    apply(&mut store, &delta, idle(1));
    assert_eq!(
        store.take_grows()[0],
        Some(Grow {
            records: 8 + 64,
            keep: 4
        }),
        "twice the space, the transient region above it"
    );
    assert_eq!(store.take_grows(), [None; DRAWN.len()], "taken once");
    assert_eq!([block_of(&store, 0), block_of(&store, 1)], held);
    assert_eq!(block_of(&store, 2).map(|block| block.first), Some(4));
    let stats = store.stats();
    assert_eq!(
        (stats.slab_grows, stats.not_drawn, stats.over_budget),
        (1, 0, 0)
    );
    // The transient region moved above the larger space.
    assert_eq!(store.transient[0].base, 8);
}

/// Past the budget, a transient region too small for a segment grows with
/// its slab; past the slab's hard limit the segment is not drawn, counted.
#[test]
fn a_full_transient_region_grows_up_to_the_limit() {
    let mut store = Store::new(StoreConfig {
        max_records: [200; DRAWN.len()],
        ..config(64, 0)
    });
    let mut delta = FrameDelta::new();
    write(&mut delta, 0, 0, 100);
    apply(&mut store, &delta, idle(0));
    assert_eq!(
        store.take_grows()[0],
        Some(Grow {
            records: 64 + 128,
            keep: 64
        })
    );
    let stats = store.stats();
    assert_eq!(
        (stats.over_budget, stats.slab_grows, stats.not_drawn),
        (1, 1, 0)
    );
    // The region grows to the limit, 136 records, and 100 more still do
    // not fit beside the 100 it holds.
    delta.reset();
    write(&mut delta, 1, 0, 100);
    apply(&mut store, &delta, idle(1));
    let stats = store.stats();
    assert_eq!((stats.slab_grows, stats.not_drawn), (2, 1), "{stats:?}");
    assert_eq!(store.take_grows()[0].map(|grow| grow.records), Some(200));
}

/// 10^5 random mount and unmount ops, the app reusing freed indices with a
/// new generation each time, on frames that alternate between in place and
/// staged: the table stays bounded by the most segments ever live, the run
/// table never grows, no two live blocks overlap, and once everything is
/// unmounted and retired the whole space is free again.
#[test]
fn mount_unmount_ids_bounded() {
    const OPS: u32 = 100_000;
    const PER_FRAME: u32 = 50;
    let records = 1 << 14;
    let mut store = Store::new(StoreConfig {
        segments: 512,
        runs: 512,
        ..config(records, u64::MAX)
    });
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut free: Vec<u32> = Vec::new();
    let mut generations: Vec<u32> = Vec::new();
    let mut live: Vec<(u32, u32)> = Vec::new();
    let mut peak = 0usize;
    let mut delta = FrameDelta::new();
    let mut last = 0u64;
    for op in 0..OPS {
        if op % PER_FRAME == 0 {
            last += 1;
            delta.reset();
        }
        let mount = live.is_empty() || (live.len() < 400 && next() % 3 != 0);
        if mount {
            let index = free.pop().unwrap_or_else(|| {
                generations.push(0);
                generations.len() as u32 - 1
            });
            let quads = 1 + (next() % 40) as usize;
            write(&mut delta, index, generations[index as usize], quads);
            live.push((index, quads as u32));
        } else {
            let (index, _) = live.swap_remove((next() % live.len() as u64) as usize);
            delta.remove_segment(SegmentId::new(index, generations[index as usize]).expect("id"));
            generations[index as usize] += 1;
            free.push(index);
        }
        peak = peak.max(live.len());
        if op % PER_FRAME == PER_FRAME - 1 {
            // Every other frame finds the last one still running.
            let frame = if last.is_multiple_of(2) {
                busy(last - 2, last - 1)
            } else {
                idle(last - 1)
            };
            apply(&mut store, &delta, frame);
            store.refresh();
        }
    }
    let stats = store.stats();
    assert!(
        stats.table_len as usize <= peak,
        "{} rows, {peak} peak",
        stats.table_len
    );
    assert_eq!(stats.live_segments as usize, live.len());
    assert_eq!(stats.table_grows, 0, "the reservation held");
    assert!(stats.runs_held as usize <= store.table.run_capacity());
    let expected: u64 = live
        .iter()
        .map(|&(_, quads)| u64::from(capacity_for(quads)) * QUAD)
        .sum();
    assert_eq!(stats.live_bytes, expected);
    let mut blocks: Vec<alloc::Block> = live
        .iter()
        .filter_map(|&(index, _)| block_of(&store, index as usize))
        .collect();
    assert_eq!(blocks.len(), live.len(), "every live segment has its block");
    blocks.sort_by_key(|block| block.first);
    for pair in blocks.windows(2) {
        assert!(
            pair[0].first + pair[0].capacity <= pair[1].first,
            "{pair:?} overlap"
        );
    }
    store.refresh();
    let drawn: u32 = store.painter().iter().map(|entry| entry.count).sum();
    assert_eq!(drawn, live.iter().map(|&(_, quads)| quads).sum::<u32>());
    delta.reset();
    for &(index, _) in &live {
        delta.remove_segment(SegmentId::new(index, generations[index as usize]).expect("id"));
    }
    apply(&mut store, &delta, busy(last - 1, last));
    store.retire(Fence {
        done: last + 1,
        last: last + 1,
    });
    let stats = store.stats();
    assert_eq!((stats.live_bytes, stats.retiring_bytes), (0, 0));
    assert_eq!(
        store.allocs[0]
            .alloc(records, last + 1)
            .map(|(block, _)| block.capacity),
        Some(records),
        "the freed blocks merged back into the whole space"
    );
}

/// Segment `index` (generation 0) at `key`, of `quads` equal quads.
fn write_keyed(delta: &mut FrameDelta, index: u32, key: u64, quads: usize) {
    write_keyed_as(delta, index, 0, key, quads);
}

fn write_keyed_as(delta: &mut FrameDelta, index: u32, generation: u32, key: u64, quads: usize) {
    write_layered(delta, index, generation, Layer::Base, key, quads);
}

fn write_layered(
    delta: &mut FrameDelta,
    index: u32,
    generation: u32,
    layer: Layer,
    key: u64,
    quads: usize,
) {
    let quad = QuadRec::new(
        [0.0, 0.0, 1.0, 1.0],
        Paint::Literal(Color::rgb(1, 2, 3)),
        RowIndex::ZERO,
    );
    let mut segment = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(index, generation).expect("small id"),
        layer,
        root_row: RowIndex::ZERO,
        order_key: key,
        clip_group: 0,
    });
    segment.push(&vec![quad; quads]);
    segment.finish();
}

fn id(index: u32) -> SegmentId {
    SegmentId::new(index, 0).expect("small id")
}

/// Segments 0 to 4 at keys 0, 10, 20, 30, 40, sorted, and laid out as
/// the layering leaves them: every run's footprint computed, none stale.
fn five_laid_out() -> Store {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    for index in 0..5 {
        write_keyed(&mut delta, index, 10 * u64::from(index), 1);
    }
    apply(&mut store, &delta, idle(0));
    store.refresh();
    store.layered();
    for run in store.table.runs_mut() {
        run.stale = false;
        run.container = 0;
    }
    store
}

/// The segments in painter's order.
fn drawn_order(store: &Store) -> Vec<u32> {
    store.painter().iter().map(|entry| entry.seg).collect()
}

/// Whether every run of segment `index` is to be laid out again.
fn stale(store: &Store, index: usize) -> bool {
    store.table.runs_of(index).iter().all(|run| run.stale)
}

/// Whether the store has nothing to sort, walk or lay out again.
fn untouched(store: &Store) -> Result<(), String> {
    let stale_runs = store.table.runs().iter().filter(|run| run.stale).count();
    let state = (
        store.order_dirty,
        store.painter_dirty,
        store.geometry_dirty,
        store.vacated.len(),
        stale_runs,
    );
    if state == (false, false, false, 0, 0) {
        Ok(())
    } else {
        Err(format!(
            "(order_dirty, painter_dirty, geometry_dirty, vacated, stale runs) = {state:?}"
        ))
    }
}

/// Rekeys that keep the order write the keys, in the table and in the
/// sorted order, and nothing else: no sort, no walk, no stale run, no
/// vacated footprint. The same key moved by an order edit (the positive
/// control) sorts and lays the segment out again.
#[test]
fn rekeys_that_keep_the_order_write_keys_only() {
    let mut store = five_laid_out();
    let before = store.stats();
    let mut delta = FrameDelta::new();
    for (index, key) in [(1, 11), (2, 12), (3, 35)] {
        delta.rekey_keeping_order(id(index), key);
    }
    apply(&mut store, &delta, idle(1));
    let keys: Vec<u64> = (0..5).map(|i| store.table.rows()[i].key).collect();
    assert_eq!(keys, [0, 11, 12, 35, 40]);
    let listed: Vec<(u64, u32)> = store.order.iter().map(|e| (e.1, e.2)).collect();
    assert_eq!(listed, [(0, 0), (11, 1), (12, 2), (35, 3), (40, 4)]);
    untouched(&store).expect("a rekey that keeps the order");
    assert_eq!(store.refresh(), PainterChanges::default());
    let stats = store.stats();
    assert_eq!(
        (
            stats.sorts,
            stats.rebuilds,
            stats.rekeys,
            stats.rekey_fallbacks
        ),
        (before.sorts, before.rebuilds, 3, 0)
    );
    assert_eq!(drawn_order(&store), [0, 1, 2, 3, 4]);

    let mut delta = FrameDelta::new();
    delta.set_order_key(id(1), 13);
    apply(&mut store, &delta, idle(2));
    assert!(untouched(&store).is_err(), "an order edit is a move");
    assert!(store.order_dirty && stale(&store, 1) && !store.vacated.is_empty());
    store.refresh();
    assert_eq!(store.stats().sorts, before.sorts + 1);
}

/// A rekey past a neighbour breaks the promise: the delta's rekeys are
/// applied as order edits, and the segment draws in its new place.
#[test]
fn a_rekey_past_a_neighbour_is_applied_as_an_edit() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(0), 25);
    apply(&mut store, &delta, idle(1));
    let stats = store.stats();
    assert_eq!((stats.rekeys, stats.rekey_fallbacks), (0, 1));
    assert!(store.order_dirty && stale(&store, 0));
    store.refresh();
    assert_eq!(drawn_order(&store), [1, 2, 0, 3, 4]);
}

/// Segments 1 and 2 rekeyed past segment 3 together: the pair found out
/// of order is (2, 3), yet 1 crossed 3 too. Every rekey of the delta is
/// laid out again, not only those of the pair.
#[test]
fn an_inversion_away_from_the_pair_found_lays_out_every_rekey() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(1), 35);
    delta.rekey_keeping_order(id(2), 37);
    apply(&mut store, &delta, idle(1));
    assert_eq!(store.stats().rekey_fallbacks, 1);
    assert!(stale(&store, 1), "segment 1 crossed segment 3");
    assert!(stale(&store, 2));
    assert!(!stale(&store, 3), "the unmoved segment keeps its layout");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 3, 1, 2, 4]);
}

/// A segment rekeyed and then re-recorded with its new key and the same
/// runs is a rewrite in place: no sort, nothing laid out again. Written
/// with that key and no rekey (the positive control), it is a move.
#[test]
fn a_rekeyed_segment_rewritten_with_its_key_is_no_move() {
    let mut store = five_laid_out();
    let before = store.stats().sorts;
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(2), 15);
    write_keyed(&mut delta, 2, 15, 1);
    apply(&mut store, &delta, idle(1));
    untouched(&store).expect("a rekey, then a rewrite in place");
    store.refresh();
    assert_eq!(store.stats().sorts, before);

    let mut delta = FrameDelta::new();
    write_keyed(&mut delta, 3, 36, 1);
    apply(&mut store, &delta, idle(2));
    assert!(
        store.order_dirty && stale(&store, 3),
        "a write's new key moves it"
    );
}

/// A segment rekeyed and rewritten with the rekey's key, then given its
/// live key back by an order edit in the same delta: the edit drops the
/// rekey, so the window sees a rewrite in place at the live key, with no
/// rekey written and no move. A rekey left beside the write would set
/// key 15, and the write at 20 would then be a move.
#[test]
fn an_order_edit_back_to_the_live_key_is_no_move() {
    let mut store = five_laid_out();
    let before = store.stats();
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(2), 15);
    write_keyed(&mut delta, 2, 15, 1);
    delta.set_order_key(id(2), 20);
    apply(&mut store, &delta, idle(1));
    untouched(&store).expect("a rewrite in place at the live key");
    assert!(delta.rekeys().is_empty(), "the edit replaced the rekey");
    let stats = store.stats();
    assert_eq!(
        (stats.sorts, stats.rekeys, stats.rekey_fallbacks),
        (before.sorts, before.rekeys, before.rekey_fallbacks)
    );
    assert_eq!(store.table.rows()[2].key, 20);
}

/// Rekeys onto a neighbour's exact key: the order breaks the tie by
/// index. Segment 2 taking segment 1's key still sorts after it, so the
/// order holds and only the key is written. Segment 4, moved before
/// segment 1 and then given 1's key, would sort after 1 and 2: a move.
#[test]
fn a_rekey_onto_a_neighbours_key_keeps_the_order_by_index() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(2), 10);
    apply(&mut store, &delta, idle(1));
    let stats = store.stats();
    assert_eq!((stats.rekeys, stats.rekey_fallbacks), (1, 0));
    untouched(&store).expect("a tie that keeps the order");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 1, 2, 3, 4]);

    let mut delta = FrameDelta::new();
    delta.set_order_key(id(4), 5);
    apply(&mut store, &delta, idle(2));
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 4, 1, 2, 3]);
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(4), 10);
    apply(&mut store, &delta, idle(3));
    assert_eq!(store.stats().rekey_fallbacks, 1, "the tie puts 4 after 1");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 1, 2, 4, 3]);
}

/// Overlay segments live in the overlay band's painter list, apart from
/// retained base segments, so a base segment rekeyed past overlay keys and
/// an overlay segment rekeyed below base keys both keep their order without
/// fallback.
#[test]
fn a_rekey_keeps_the_order_by_layer_before_key() {
    let mut store = Store::new(config(1024, u64::MAX));
    let mut delta = FrameDelta::new();
    write_keyed(&mut delta, 0, 10, 1);
    write_keyed(&mut delta, 1, 20, 1);
    write_layered(&mut delta, 2, 0, Layer::Overlay, 5, 1);
    write_layered(&mut delta, 3, 0, Layer::Overlay, 15, 1);
    apply(&mut store, &delta, idle(0));
    store.refresh();
    let band_order = |s: &Store| -> Vec<u32> { s.band_painter().iter().map(|e| e.seg).collect() };
    assert_eq!(drawn_order(&store), [0, 1]);
    assert_eq!(band_order(&store), [2, 3]);
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(1), 50);
    delta.rekey_keeping_order(id(2), 1);
    apply(&mut store, &delta, idle(1));
    let stats = store.stats();
    assert_eq!((stats.rekeys, stats.rekey_fallbacks), (2, 0));
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 1]);
    assert_eq!(band_order(&store), [2, 3]);
}

/// An apply that moved a segment and was never followed by a sort: the
/// next delta's rekeys are checked against the last sort's order, where
/// the moved segment's entry no longer matches its key and is skipped.
/// Segment 1 crosses unmoved segment 3; a check that took the moved
/// segment 2's new key (100) as segment 1's neighbour would pass it.
#[test]
fn rekeys_after_an_unsorted_move_are_checked_against_the_last_sort() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.set_order_key(id(2), 100);
    apply(&mut store, &delta, idle(1));
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(1), 35);
    apply(&mut store, &delta, idle(2));
    assert_eq!(store.stats().rekey_fallbacks, 1);
    assert!(stale(&store, 1), "segment 1 crossed segment 3");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 3, 1, 4, 2]);
}

/// A delta whose rekeys broke the order, then, before any sort, a delta
/// whose rekey crosses an unmoved segment. The first left its rekeyed
/// entry far from its place in the sorted order; a check that took it as
/// a neighbour would pass the second (segment 0's next would be segment
/// 1, at 50). The fallback marked segment 1, so the second is caught.
#[test]
fn rekeys_after_a_fallback_skip_the_segments_it_moved() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(1), 50);
    apply(&mut store, &delta, idle(1));
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(0), 25);
    apply(&mut store, &delta, idle(2));
    assert_eq!(store.stats().rekey_fallbacks, 2);
    assert!(stale(&store, 0), "segment 0 crossed segment 2");
    store.refresh();
    assert_eq!(drawn_order(&store), [2, 0, 3, 4, 1]);
}

/// The scroll's shape: one delta removes segment 1, moves segment 3 away,
/// and respreads segments 2 and 4 across the old keys of both. No
/// unmoved segment is crossed, so the rekeys write keys only, and the
/// removed and moved segments' entries are skipped by the check.
#[test]
fn a_respread_across_removed_and_moved_keys_writes_keys_only() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(2), 5);
    delta.rekey_keeping_order(id(4), 25);
    delta.remove_segment(id(1));
    delta.set_order_key(id(3), 100);
    apply(&mut store, &delta, idle(1));
    let stats = store.stats();
    assert_eq!((stats.rekeys, stats.rekey_fallbacks), (2, 0));
    assert!(!stale(&store, 2) && !stale(&store, 4), "laid out as before");
    assert!(stale(&store, 3), "the moved segment is laid out again");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 2, 4, 3]);
}

/// A rewrite that moves segment 3 (to key 100) and a rekey of segment 4
/// across its old key (to 25), in one delta: the rewritten segment is laid
/// out again and skipped, so the rekey writes its key only.
#[test]
fn a_respread_across_a_rewritten_segments_old_key_writes_keys_only() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    write_keyed(&mut delta, 3, 100, 1);
    delta.rekey_keeping_order(id(4), 25);
    apply(&mut store, &delta, idle(1));
    let stats = store.stats();
    assert_eq!((stats.rekeys, stats.rekey_fallbacks), (1, 0));
    assert!(!stale(&store, 4), "laid out as before");
    assert!(stale(&store, 3), "the rewritten segment is laid out again");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 1, 2, 4, 3]);
}

/// Two applies with no sort between them. The first moves segment 2 away
/// and rekeys segment 3 across its old key (to 15): segment 2 is skipped,
/// so that keeps the order. The second moves segment 2 back to its old
/// key and rekeys segment 1 to 17, which crosses segment 3. Segment 2's
/// entry matches its key again, but the first rekey crossed it: a check
/// that took it as segment 1's neighbour again would pass the second
/// rekey, and segments 1 and 3, neither laid out again, would swap.
#[test]
fn a_segment_moved_away_and_back_before_a_sort_stays_skipped() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.set_order_key(id(2), 100);
    delta.rekey_keeping_order(id(3), 15);
    apply(&mut store, &delta, idle(1));
    assert_eq!(store.stats().rekey_fallbacks, 0);
    let mut delta = FrameDelta::new();
    delta.set_order_key(id(2), 20);
    delta.rekey_keeping_order(id(1), 17);
    apply(&mut store, &delta, idle(2));
    assert_eq!(store.stats().rekey_fallbacks, 1);
    assert!(stale(&store, 1), "segment 1 crossed segment 3");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 3, 1, 2, 4]);
}

/// A rekey of segment 2 past segment 3 (to 35), then a write of index 2
/// as a newer generation with that key and no removal. The write places no
/// move, so the check must find the rekey at its index though its
/// generation is gone.
#[test]
fn a_rekey_then_a_newer_generation_with_its_key_is_checked() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.rekey_keeping_order(id(2), 35);
    write_keyed_as(&mut delta, 2, 1, 35, 1);
    apply(&mut store, &delta, idle(1));
    assert_eq!(store.stats().rekey_fallbacks, 1);
    assert!(stale(&store, 2), "segment 2 crossed segment 3");
    store.refresh();
    assert_eq!(drawn_order(&store), [0, 1, 3, 2, 4]);
}

/// A write folded with a later rekey of the same segment: the folded
/// delta carries the write with the rekey's key and the rekey beside it,
/// so the window sees a rewrite in place, not a move.
#[test]
fn a_rekey_folded_onto_a_write_is_a_rewrite_in_place() {
    let mut store = five_laid_out();
    let before = store.stats().sorts;
    let mut delta = FrameDelta::with_capacity(kui_records::DeltaCapacity::STARTING);
    write_keyed(&mut delta, 2, 20, 1);
    let mut newer = FrameDelta::new();
    newer.rekey_keeping_order(id(2), 15);
    assert!(!delta.absorb_newer(&newer).overflowed);
    apply(&mut store, &delta, idle(1));
    untouched(&store).expect("a rekey folded onto a rewrite in place");
    assert_eq!(store.table.rows()[2].key, 15);
    store.refresh();
    assert_eq!(store.stats().sorts, before);
}

/// After a FULL delta nothing is live when its rekeys apply: they are
/// skipped, and its writes stand.
#[test]
fn a_full_delta_skips_its_rekeys() {
    let mut store = five_laid_out();
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.rekey_keeping_order(id(1), 99);
    write_keyed(&mut delta, 1, 5, 1);
    apply(&mut store, &delta, idle(1));
    let stats = store.stats();
    assert_eq!((stats.rekeys, stats.rekey_fallbacks), (0, 0));
    assert_eq!(store.table.rows()[1].key, 5);
}

/// Segment `index` at `key` in `layer`, of `runs` one-record runs that
/// cycle through a plain quad on row 0, an inset shadow (drawn full) on
/// row 1 and a line on row 0, so each is its own run; every box `x`
/// units to the right.
fn write_shaped(delta: &mut FrameDelta, index: u32, layer: Layer, key: u64, runs: u32, x: f32) {
    write_shaped_first(delta, index, layer, key, runs, x, 1);
}

/// As [`write_shaped`], the first run of `first` quads: a count that moves
/// the segment's records, not its runs.
fn write_shaped_first(
    delta: &mut FrameDelta,
    index: u32,
    layer: Layer,
    key: u64,
    runs: u32,
    x: f32,
    first: usize,
) {
    let paint = Paint::Literal(Color::rgb(1, 2, 3));
    let (row0, row1) = (RowIndex::ZERO, RowIndex::new(1).expect("small row"));
    let rect = [x, 0.0, x + 4.0, 4.0];
    let mut segment = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(index, 0).expect("small id"),
        layer,
        root_row: RowIndex::ZERO,
        order_key: key,
        clip_group: 0,
    });
    for at in 0..runs {
        match at % 3 {
            0 if at == 0 => segment.push(&vec![QuadRec::new(rect, paint, row0); first]),
            0 => segment.push(&[QuadRec::new(rect, paint, row0)]),
            1 => segment.push(&[QuadRec::inset_shadow(
                rect,
                paint,
                [1.0, 1.0],
                1.0,
                0.0,
                row1,
            )]),
            _ => segment.push(&[LineRec::new([x, 0.0], [x + 4.0, 4.0], 1.0, paint, row0)]),
        }
    }
    segment.finish();
}

/// The painter list, every live segment's first entry and entry count, and
/// the entries drawn full, as `store` holds them.
fn painter_state(store: &Store) -> (Vec<PRun>, Vec<(u32, u32, u32)>, u32) {
    let segments = store
        .order
        .iter()
        .map(|&(_, _, index)| {
            let segment = store.table.rows()[index as usize];
            (index, segment.painter, segment.painter_len)
        })
        .collect();
    (store.painter.clone(), segments, store.full_entries)
}

/// The refresh's list equals a walk of it: the state is read, the list
/// walked again, and the two compared.
fn equals_a_walk(store: &mut Store, what: &str) {
    let spliced = painter_state(store);
    let rebuilds = store.stats().rebuilds;
    store.painter_dirty = true;
    store.refresh();
    assert_eq!(store.stats().rebuilds, rebuilds + 1, "anchor: walked");
    assert_eq!(
        painter_state(store),
        spliced,
        "{what}: the list against a walk"
    );
}

/// Seven segments of 2 to 5 runs at keys 0, 10, .., 60, refreshed, in a
/// run table of `runs`.
fn seven_shaped(runs: u32) -> Store {
    let mut store = Store::new(StoreConfig {
        runs,
        ..config(1024, u64::MAX)
    });
    let mut delta = FrameDelta::new();
    for index in 0..7 {
        write_shaped(
            &mut delta,
            index,
            Layer::Base,
            10 * u64::from(index),
            2 + index % 4,
            0.0,
        );
    }
    apply(&mut store, &delta, idle(0));
    store.refresh();
    store.layered();
    assert!(
        store.full_entries > 0,
        "anchor: some entries are drawn full"
    );
    store
}

/// A write that changes segments' run counts splices their entries in
/// place of a walk (F-771): the entries between them move, the rest keep
/// theirs, and the list, each segment's first entry and the entries drawn
/// full equal a walk. Counts that grow, shrink, cancel out, fall to none
/// and come back, at the list's first and last segment.
#[test]
fn a_count_change_splices_the_list_and_equals_a_walk() {
    let mut store = seven_shaped(256);
    let frames: [&[(u32, u32)]; 6] = [
        &[(1, 5)],
        &[(2, 1), (5, 6)],
        &[(0, 6), (6, 1)],
        &[(3, 0)],
        &[(3, 4), (4, 3)],
        &[(6, 7), (0, 1), (2, 3)],
    ];
    for (frame, writes) in frames.iter().enumerate() {
        let mut delta = FrameDelta::new();
        for &(index, runs) in *writes {
            write_shaped(
                &mut delta,
                index,
                Layer::Base,
                10 * u64::from(index),
                runs,
                0.0,
            );
        }
        let rebuilds = store.stats().rebuilds;
        apply(&mut store, &delta, idle(frame as u64 + 1));
        let changes = store.refresh();
        assert!(
            changes.structure && changes.addresses,
            "frame {frame}: {changes:?}"
        );
        assert_eq!(store.stats().rebuilds, rebuilds, "frame {frame}: no walk");
        assert_eq!(
            store.readdressed(),
            None,
            "frame {frame}: the windows' entries are not noted one by one"
        );
        let windows: Vec<u32> = store
            .windows()
            .expect("spliced")
            .iter()
            .map(|w| w.seg)
            .collect();
        let mut noted: Vec<u32> = writes.iter().map(|&(index, _)| index).collect();
        noted.sort_unstable();
        assert_eq!(
            windows, noted,
            "frame {frame}: one window a segment, in painter's order"
        );
        store.layered();
        equals_a_walk(&mut store, &format!("frame {frame}"));
    }
}

/// One render of several deltas: a segment's count that changes and comes
/// back (3, 4, 3) still names new run slots; a segment written twice is
/// one window; a count change then a later segment's address change (a
/// record count, same runs) reads the later one at its moved place; and a
/// window noted before a delta that sorts is dropped, the list walked.
#[test]
fn several_deltas_before_a_refresh_splice_once() {
    let mut store = seven_shaped(256);
    let render = |store: &mut Store, deltas: &[&dyn Fn(&mut FrameDelta)], frame: u64| {
        for write in deltas {
            let mut delta = FrameDelta::new();
            write(&mut delta);
            apply(store, &delta, idle(frame));
        }
        store.refresh()
    };
    // 3, 4, 3 on segment 1 (it holds 3 runs).
    let rebuilds = store.stats().rebuilds;
    let changes = render(
        &mut store,
        &[
            &|delta: &mut FrameDelta| write_shaped(delta, 1, Layer::Base, 10, 4, 0.0),
            &|delta: &mut FrameDelta| write_shaped(delta, 1, Layer::Base, 10, 3, 0.0),
        ],
        1,
    );
    assert!(changes.structure && changes.addresses, "{changes:?}");
    let windows = store.windows().expect("spliced");
    assert_eq!(windows.len(), 1, "one window a segment: {windows:?}");
    let window = windows[0];
    assert_eq!((window.seg, window.old_len, window.new_len), (1, 3, 3));
    assert_eq!(store.stats().rebuilds, rebuilds);
    equals_a_walk(&mut store, "a count changed and back");
    // A count change in segment 1, then segment 4's first run of two
    // records: its address changes, its runs stay.
    let changes = render(
        &mut store,
        &[
            &|delta: &mut FrameDelta| write_shaped(delta, 1, Layer::Base, 10, 5, 0.0),
            &|delta: &mut FrameDelta| {
                let mut segment = delta.begin_segment(SegmentHeader {
                    id: id(4),
                    layer: Layer::Base,
                    root_row: RowIndex::ZERO,
                    order_key: 40,
                    clip_group: 0,
                });
                let quad = QuadRec::new([0.0, 0.0, 4.0, 4.0], Paint::slot(1), RowIndex::ZERO);
                let inset = QuadRec::inset_shadow(
                    [0.0, 0.0, 4.0, 4.0],
                    Paint::slot(1),
                    [1.0, 1.0],
                    1.0,
                    0.0,
                    RowIndex::new(1).expect("small row"),
                );
                segment.push(&[quad, quad]);
                segment.push(&[inset]);
                segment.finish();
            },
        ],
        2,
    );
    assert!(changes.structure && changes.addresses, "{changes:?}");
    let at = store.table.rows()[4].painter as usize;
    assert_eq!(
        store.painter[at].count, 2,
        "segment 4's first entry, at its moved place"
    );
    equals_a_walk(&mut store, "a count change, then a later address change");
    // A count change, then a delta that moves a segment in order.
    let (rebuilds, sorts) = (store.stats().rebuilds, store.stats().sorts);
    render(
        &mut store,
        &[
            &|delta: &mut FrameDelta| write_shaped(delta, 2, Layer::Base, 20, 1, 0.0),
            &|delta: &mut FrameDelta| delta.set_order_key(id(5), 5),
        ],
        3,
    );
    assert_eq!(store.windows(), None, "a sort walks the list");
    assert_eq!(
        (store.stats().rebuilds, store.stats().sorts),
        (rebuilds + 1, sorts + 1)
    );
    equals_a_walk(&mut store, "a window, then a sort");
}

/// A reshape (same runs, new boxes) after a splice in the same render
/// hands the layering its segment's moved range, not the one it had when
/// written.
#[test]
fn a_reshape_after_a_splice_reads_its_moved_range() {
    let mut store = seven_shaped(256);
    let mut delta = FrameDelta::new();
    write_shaped(&mut delta, 1, Layer::Base, 10, 6, 0.0);
    apply(&mut store, &delta, idle(1));
    delta.reset();
    write_shaped(&mut delta, 5, Layer::Base, 50, 3, 8.0);
    apply(&mut store, &delta, idle(1));
    store.refresh();
    let segment = store.table.rows()[5];
    let input = store.layering_input();
    assert_eq!(
        input.reshaped,
        Some(&[(segment.painter, segment.painter + 3)][..]),
        "segment 5's range after segment 1 grew by 3"
    );
    assert_eq!(segment.painter, 2 + 6 + 4 + 5 + 2, "anchor: moved by 3");
}

/// A run-table compaction renumbers every run: the refresh walks the list
/// whatever it noted, from a retained segment's write or an overlay-band
/// segment's, and equals a walk before and after. An overlay count change
/// without one leaves the retained list as it was.
#[test]
fn a_compaction_walks_the_list() {
    // 64 runs: the seven segments' 23, then writes until the table fills.
    let mut store = seven_shaped(64);
    let mut frame = 0u64;
    for band in [false, true] {
        let mut compacted = false;
        for at in 0..60u32 {
            frame += 1;
            let mut delta = FrameDelta::new();
            if band {
                write_shaped(&mut delta, 9, Layer::Overlay, 5, 1 + at % 5, 0.0);
            } else {
                let index = at % 7;
                let key = 10 * u64::from(index);
                write_shaped(&mut delta, index, Layer::Base, key, 1 + at % 6, 0.0);
            }
            let (compactions, rebuilds) = (store.stats().compactions, store.stats().rebuilds);
            apply(&mut store, &delta, idle(frame));
            let changes = store.refresh();
            let what = format!("band {band}, write {at}");
            if store.stats().compactions > compactions {
                compacted = true;
                assert_eq!(store.windows(), None, "{what}: a compaction walks the list");
                assert_eq!(store.stats().rebuilds, rebuilds + 1, "{what}");
                assert!(changes.structure, "{what}");
            } else if band && at > 0 {
                assert_eq!(
                    (changes.structure, store.stats().rebuilds),
                    (false, rebuilds),
                    "{what}: an overlay count change leaves the retained list"
                );
            }
            store.layered();
            equals_a_walk(&mut store, &what);
            if compacted {
                break;
            }
        }
        assert!(
            compacted,
            "anchor: band {band}: a compaction within 60 writes"
        );
    }
}

/// Random count changes, reshapes and moves in order over twelve segments,
/// one to three deltas a render: after every refresh the list equals a
/// walk, and most renders splice.
#[test]
fn random_count_changes_splice_and_equal_a_walk() {
    let mut store = Store::new(StoreConfig {
        runs: 4096,
        ..config(1 << 14, u64::MAX)
    });
    let mut delta = FrameDelta::new();
    for index in 0..12 {
        write_shaped(
            &mut delta,
            index,
            Layer::Base,
            10 * u64::from(index),
            3,
            0.0,
        );
    }
    apply(&mut store, &delta, idle(0));
    store.refresh();
    let mut seed = 0x9e37_79b9_u32;
    let mut next = |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % below
    };
    let mut keys: Vec<u64> = (0..12).map(|index| 10 * index).collect();
    let mut spliced = 0;
    const RENDERS: u32 = 400;
    for frame in 1..=RENDERS {
        for _ in 0..=next(3) {
            let mut delta = FrameDelta::new();
            let mut used = 0u32;
            for _ in 0..=next(3) {
                let index = next(12);
                if used & 1 << index != 0 {
                    continue;
                }
                used |= 1 << index;
                if next(10) == 0 {
                    keys[index as usize] = u64::from(next(130));
                    delta.set_order_key(id(index), keys[index as usize]);
                } else {
                    let x = if next(4) == 0 { 8.0 } else { 0.0 };
                    // The first run's records change too: an address
                    // change with or without a count change.
                    let first = 1 + next(3) as usize;
                    let key = keys[index as usize];
                    write_shaped_first(&mut delta, index, Layer::Base, key, next(7), x, first);
                }
            }
            apply(&mut store, &delta, idle(u64::from(frame)));
        }
        store.refresh();
        spliced += u32::from(store.windows().is_some_and(|windows| !windows.is_empty()));
        store.layered();
        equals_a_walk(&mut store, &format!("render {frame}"));
    }
    assert!(
        spliced >= RENDERS / 2,
        "anchor: {spliced} of {RENDERS} renders spliced"
    );
}

/// A kept run moved to another row (a press) is a window of its own
/// length: its entries keep their places, nothing after it moves, and its
/// addresses are read only as the write asks.
#[test]
fn a_row_change_is_a_window_of_its_own_length() {
    let mut store = seven_shaped(256);
    let before = painter_state(&store);
    let mut delta = FrameDelta::new();
    // Segment 2's runs: a quad on row 0, a shadow on row 1, a line on row
    // 0, a quad on row 0; written with every run on row 1 but the shadow
    // on row 0.
    let paint = Paint::Literal(Color::rgb(1, 2, 3));
    let (row0, row1) = (RowIndex::ZERO, RowIndex::new(1).expect("small row"));
    let rect = [0.0, 0.0, 4.0, 4.0];
    let mut segment = delta.begin_segment(SegmentHeader {
        id: id(2),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: 20,
        clip_group: 0,
    });
    segment.push(&[QuadRec::new(rect, paint, row1)]);
    segment.push(&[QuadRec::inset_shadow(
        rect,
        paint,
        [1.0, 1.0],
        1.0,
        0.0,
        row0,
    )]);
    segment.push(&[LineRec::new([0.0, 0.0], [4.0, 4.0], 1.0, paint, row1)]);
    segment.push(&[QuadRec::new(rect, paint, row0)]);
    segment.finish();
    apply(&mut store, &delta, idle(1));
    let changes = store.refresh();
    assert!(changes.structure && !changes.addresses, "{changes:?}");
    let at = store.table.rows()[2].painter;
    assert_eq!(
        store.windows(),
        Some(
            &[Window {
                seg: 2,
                old_start: at,
                old_len: 4,
                new_start: at,
                new_len: 4,
            }][..]
        )
    );
    assert_eq!(painter_state(&store), before, "the list is as it was");
}

/// More segments changed in one render than the splice's reserve holds,
/// in a list long enough that an eighth of it is past the reserve (one run
/// a segment, as a grid of quads has): the list is walked, and equals a
/// walk. The run table has room for every count, so no compaction walks
/// it instead.
#[test]
fn more_windows_than_the_reserve_walk_the_list() {
    let mut store = Store::new(StoreConfig {
        runs: 1024,
        ..config(1 << 12, u64::MAX)
    });
    let reserve = store.noted.capacity() as u32;
    let mut delta = FrameDelta::new();
    for index in 0..8 * reserve + 88 {
        write_shaped(&mut delta, index, Layer::Base, u64::from(index), 1, 0.0);
    }
    apply(&mut store, &delta, idle(0));
    store.refresh();
    assert_eq!(
        store.note_limit, reserve as usize,
        "anchor: the reserve holds"
    );
    let (rebuilds, compactions) = (store.stats().rebuilds, store.stats().compactions);
    delta.reset();
    for index in 0..=reserve {
        write_shaped(&mut delta, index, Layer::Base, u64::from(index), 2, 0.0);
    }
    apply(&mut store, &delta, idle(1));
    assert!(store.noted_overflow, "anchor: the reserve overflowed");
    assert_eq!(
        store.stats().compactions,
        compactions,
        "anchor: no compaction"
    );
    let changes = store.refresh();
    assert!(changes.structure && changes.addresses, "{changes:?}");
    assert_eq!(store.windows(), None);
    assert_eq!(store.stats().rebuilds, rebuilds + 1, "walked");
    equals_a_walk(&mut store, "past the reserve");
}

/// A splice past the painter list's capacity grows it, counted as a walk's
/// growth is, and still equals a walk.
#[test]
fn a_splice_past_the_list_s_capacity_counts_its_growth() {
    let mut store = seven_shaped(256);
    store.painter.shrink_to_fit();
    let grows = store.stats().table_grows;
    let mut delta = FrameDelta::new();
    write_shaped(&mut delta, 3, Layer::Base, 30, 9, 0.0);
    apply(&mut store, &delta, idle(1));
    store.refresh();
    assert!(store.windows().is_some(), "anchor: spliced");
    assert_eq!(store.stats().table_grows, grows + 1);
    equals_a_walk(&mut store, "grown");
}

/// A segment noted for a splice, then removed, or moved to the overlay
/// band, by a later delta of the same render: the sort walks the list, and
/// the band holds the moved segment.
#[test]
fn a_noted_segment_removed_or_moved_to_the_overlay_walks_the_list() {
    for removed in [true, false] {
        let mut store = seven_shaped(256);
        let rebuilds = store.stats().rebuilds;
        let mut delta = FrameDelta::new();
        write_shaped(&mut delta, 2, Layer::Base, 20, 6, 0.0);
        apply(&mut store, &delta, idle(1));
        delta.reset();
        if removed {
            delta.remove_segment(id(2));
        } else {
            write_shaped(&mut delta, 2, Layer::Overlay, 20, 6, 0.0);
        }
        apply(&mut store, &delta, idle(1));
        let changes = store.refresh();
        assert!(changes.structure, "removed {removed}: {changes:?}");
        assert_eq!(store.windows(), None, "removed {removed}");
        assert_eq!(store.stats().rebuilds, rebuilds + 1, "removed {removed}");
        assert!(
            store.order.iter().all(|&(_, _, index)| index != 2),
            "removed {removed}: segment 2 left the retained list"
        );
        store.layered();
        equals_a_walk(&mut store, &format!("removed {removed}"));
    }
}

/// A render that changes more than an eighth of the list's segments walks
/// it, a splice of that many windows costing about as much as the walk or
/// more; one that changes an eighth splices them. Either equals a walk.
#[test]
fn more_windows_than_an_eighth_of_the_list_walk_it() {
    let mut store = Store::new(StoreConfig {
        runs: 1024,
        ..config(1 << 12, u64::MAX)
    });
    let mut delta = FrameDelta::new();
    for index in 0..80 {
        write_shaped(&mut delta, index, Layer::Base, u64::from(index), 2, 0.0);
    }
    apply(&mut store, &delta, idle(0));
    store.refresh();
    assert_eq!(store.note_limit, 10, "anchor: an eighth of 80");
    for (frame, changed, runs) in [(1, 10, 3), (2, 11, 2)] {
        let rebuilds = store.stats().rebuilds;
        delta.reset();
        // Every eighth segment, and past ten the second one.
        for at in 0..changed {
            let index = if at < 10 { 8 * at } else { 1 };
            let runs = if index == 1 { 3 } else { runs };
            write_shaped(&mut delta, index, Layer::Base, u64::from(index), runs, 0.0);
        }
        apply(&mut store, &delta, idle(frame));
        let changes = store.refresh();
        assert!(changes.structure, "{changed} changed: {changes:?}");
        if changed <= 10 {
            assert_eq!(store.windows().map(<[Window]>::len), Some(10));
            assert_eq!(store.stats().rebuilds, rebuilds, "spliced");
        } else {
            assert_eq!(store.windows(), None);
            assert_eq!(store.stats().rebuilds, rebuilds + 1, "walked");
        }
        equals_a_walk(&mut store, &format!("{changed} changed"));
    }
}
