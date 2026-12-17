//! The fold of a newer delta into the accumulated one, against a model of
//! the drawing thread: applying the folded delta must equal applying the
//! accumulated delta and then the newer one. A table names each rule; a
//! seeded random run checks chains of folds over valid app-side op
//! sequences.

use std::collections::BTreeMap;

use kui_records::{
    ARENA_BUDGET_BYTES, BaseDim, DeltaCapacity, DeltaFlags, FoldBudget, FrameDelta, GlyphKeyBits,
    KindId, Layer, LineRec, Paint, PaletteEntry, PropId, QuadRec, RangeId, Riders, RowIndex,
    RowKind, RowLocal, SegmentHeader, SegmentId, SlotRef, SurfaceGeometry,
};

/// Room for every delta these tests build: a fold that would pass a
/// capacity overflows, so the shells are sized like a real pool's.
const TEST_CAPACITY: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 256,
    runs: 1024,
    edits: 256,
    ids: 64,
};

/// A segment as the model holds it: generation, order key, and its runs
/// as (kind, bytes).
type ModelSegment = (u32, u64, Vec<(KindId, Vec<u8>)>);

/// One fold case: the rule, the state before, the older delta, the newer
/// delta, and a check on the fold.
type Case<'a> = (
    &'a str,
    &'a [Op],
    (DeltaFlags, &'a [Op]),
    (DeltaFlags, &'a [Op]),
    Check,
);

/// What the drawing thread holds after applying deltas.
#[derive(Debug, Clone, PartialEq, Default)]
struct Model {
    /// Segment index to (generation, order key, runs as (kind, bytes)).
    segments: BTreeMap<u32, ModelSegment>,
    /// Row index to (generation, parent) for live rows.
    rows: BTreeMap<u32, (u32, u32)>,
    /// Highest generation seen at each row index and whether it was removed.
    row_state: BTreeMap<u32, (u32, bool)>,
    palette: BTreeMap<u32, [f32; 4]>,
    /// The slot table: slot index to (generation, key words).
    slots: BTreeMap<u32, (u8, [u32; 4])>,
    /// Range index to its live write.
    ranges: BTreeMap<u32, ModelRange>,
    /// Highest generation seen at each range index and whether it was freed.
    range_state: BTreeMap<u32, (u32, bool)>,
}

/// A live range as the model holds it: generation, plot row, base's y,
/// whether it is in the band, and its points.
type ModelRange = (u32, PropId, f32, bool, Vec<[f32; 2]>);

/// The drawing thread's apply, in the order `FrameDelta` documents.
fn apply(model: &mut Model, delta: &FrameDelta) {
    if delta.flags.contains(DeltaFlags::OVERFLOWED) {
        return;
    }
    if delta.flags.contains(DeltaFlags::FULL) {
        // A full delta writes the whole palette, so nothing older is kept.
        model.segments.clear();
        model.rows.clear();
        model.row_state.clear();
        model.palette.clear();
        model.slots.clear();
        model.ranges.clear();
        model.range_state.clear();
    }
    for rekey in delta.rekeys() {
        if let Some(segment) = model.segments.get_mut(&rekey.id.index())
            && segment.0 == rekey.id.generation()
        {
            segment.1 = rekey.key;
        }
    }
    for id in delta.removed() {
        if model
            .segments
            .get(&id.index())
            .is_some_and(|s| s.0 <= id.generation())
        {
            model.segments.remove(&id.index());
        }
    }
    for write in delta.segments() {
        let runs = delta
            .runs_of(write)
            .iter()
            .map(|run| (run.kind, delta.run_bytes(run).to_vec()))
            .collect();
        model.segments.insert(
            write.id.index(),
            (write.id.generation(), write.order_key, runs),
        );
    }
    for edit in delta.order_edits() {
        if let Some(segment) = model.segments.get_mut(&edit.id.index())
            && segment.0 == edit.id.generation()
        {
            segment.1 = edit.key;
        }
    }
    for id in delta.removed_rows() {
        let (cur_gen, _) = model
            .row_state
            .get(&id.index())
            .copied()
            .unwrap_or((0, false));
        if id.generation() >= cur_gen {
            model.row_state.insert(id.index(), (id.generation(), true));
            model.rows.remove(&id.index());
        }
    }
    for row in delta.rows() {
        let (cur_gen, removed) = model
            .row_state
            .get(&row.id.index())
            .copied()
            .unwrap_or((0, false));
        if row.id.generation() > cur_gen || (row.id.generation() == cur_gen && !removed) {
            model
                .row_state
                .insert(row.id.index(), (row.id.generation(), false));
            model
                .rows
                .insert(row.id.index(), (row.id.generation(), parent_of(&row.row)));
        }
    }
    for write in delta.palette_writes() {
        for (i, entry) in delta.palette_entries(write).iter().enumerate() {
            model.palette.insert(write.first + i as u32, entry.rgba);
        }
    }
    if delta.flags.contains(DeltaFlags::SLOTS_RESET) {
        model.slots.clear();
    }
    for assign in delta.slot_assignments() {
        model.slots.insert(
            assign.slot.index(),
            (assign.slot.generation(), assign.key.words()),
        );
    }
    apply_ranges(model, delta);
}

/// The range part of [`apply`]: frees, then writes, as rows apply.
fn apply_ranges(model: &mut Model, delta: &FrameDelta) {
    for id in delta.freed_ranges() {
        let (cur_gen, _) = model
            .range_state
            .get(&id.index())
            .copied()
            .unwrap_or((0, false));
        if id.generation() >= cur_gen {
            model
                .range_state
                .insert(id.index(), (id.generation(), true));
            model.ranges.remove(&id.index());
        }
    }
    for write in delta.ranges() {
        let (cur_gen, freed) = model
            .range_state
            .get(&write.id.index())
            .copied()
            .unwrap_or((0, false));
        if write.id.generation() > cur_gen || (write.id.generation() == cur_gen && !freed) {
            model
                .range_state
                .insert(write.id.index(), (write.id.generation(), false));
            model.ranges.insert(
                write.id.index(),
                (
                    write.id.generation(),
                    write.plot,
                    write.base_y,
                    write.in_band,
                    delta.range_points(write).to_vec(),
                ),
            );
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    /// Write segment (index, generation) with an order key and a content tag.
    Write(u32, u32, u64, u32),
    Remove(u32, u32),
    Order(u32, u32, u64),
    /// A rekey that keeps the order (the model holds keys, not the order
    /// promise, which the drawing thread checks).
    Rekey(u32, u32, u64),
    /// Row (index, generation) with a parent.
    Row(u32, u32, u32),
    /// Remove row (index, generation).
    RemoveRow(u32, u32),
    /// Palette from a slot, a count and a value.
    Palette(u16, u16, f32),
    /// Assign glyph slot (index, generation) to the key with this first
    /// word.
    Slot(u32, u8, u32),
    /// Drop the whole slot table.
    ResetSlots,
    /// Write range (index, generation) whole: this many points of this
    /// value.
    Range(u32, u32, u32, u32),
    /// Free range (index, generation).
    FreeRange(u32, u32),
}

fn range_id(index: u32, generation: u32) -> RangeId {
    RangeId::new(index, generation).expect("24-bit index")
}

fn seg(index: u32, generation: u32) -> SegmentId {
    SegmentId::new(index, generation).expect("24-bit index")
}

fn row(index: u32) -> RowIndex {
    RowIndex::new(index).expect("24-bit index")
}

fn parent_of(local: &RowLocal) -> u32 {
    local.parent().map_or(u32::MAX, RowIndex::get)
}

/// A delta of a window with live ranges, which takes its shell's range
/// room on every delta it builds.
fn build(flags: DeltaFlags, ops: &[Op]) -> FrameDelta {
    let mut delta = FrameDelta::with_capacity(TEST_CAPACITY);
    delta.take_range_room();
    build_into(&mut delta, flags, ops);
    delta
}

fn build_into(delta: &mut FrameDelta, flags: DeltaFlags, ops: &[Op]) {
    delta.flags.insert(flags);
    for &op in ops {
        match op {
            Op::Write(index, generation, order_key, tag) => {
                let mut segment = delta.begin_segment(SegmentHeader {
                    id: seg(index, generation),
                    layer: Layer::Base,
                    root_row: RowIndex::ZERO,
                    order_key,
                    clip_group: 0,
                });
                segment.push(&[QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), row(tag))]);
                if tag % 2 == 1 {
                    segment.push(
                        &[LineRec::new([0.0; 2], [1.0; 2], 1.0, Paint::slot(2), row(tag)); 2],
                    );
                }
                segment.finish();
            }
            Op::Remove(index, generation) => delta.remove_segment(seg(index, generation)),
            Op::Order(index, generation, key) => delta.set_order_key(seg(index, generation), key),
            Op::Rekey(index, generation, key) => {
                delta.rekey_keeping_order(seg(index, generation), key);
            }
            Op::Row(index, generation, parent) => {
                delta.write_row(
                    PropId::new(index, generation).expect("24-bit index"),
                    RowLocal::new(Some(row(parent)), RowKind::Affine),
                );
            }
            Op::RemoveRow(index, generation) => {
                delta.remove_row(PropId::new(index, generation).expect("24-bit index"));
            }
            Op::Palette(first, count, value) => {
                let entries = vec![PaletteEntry { rgba: [value; 4] }; count.into()];
                delta.write_palette(first, &entries).expect("in range");
            }
            Op::Slot(index, generation, word) => {
                let slot = SlotRef::new(index, generation).expect("24-bit index");
                delta
                    .assign_slot(slot, GlyphKeyBits::from_words([word, 0, 0, 0]))
                    .expect("a glyph slot");
            }
            Op::ResetSlots => delta.reset_slots(),
            Op::Range(index, generation, count, value) => {
                let points: Vec<[f32; 2]> = (0..count).map(|i| [i as f32, value as f32]).collect();
                let plot = PropId::new(value % 7, 1).expect("24-bit index");
                delta
                    .write_range(
                        range_id(index, generation),
                        plot,
                        value as f32,
                        &points,
                        value % 2 == 1,
                    )
                    .expect("fits");
            }
            Op::FreeRange(index, generation) => delta.free_range(range_id(index, generation)),
        }
    }
}

/// Applying `folded` equals applying `older` then `newer`, from `start`.
fn assert_equivalent(
    start: &Model,
    older: &FrameDelta,
    newer: &FrameDelta,
    folded: &FrameDelta,
    case: &str,
) {
    let mut sequential = start.clone();
    apply(&mut sequential, older);
    apply(&mut sequential, newer);
    let mut at_once = start.clone();
    apply(&mut at_once, folded);
    assert_eq!(
        at_once, sequential,
        "{case}: the folded delta means something else"
    );
}

fn written(delta: &FrameDelta) -> Vec<(u32, u32, u64)> {
    let mut out: Vec<_> = delta
        .segments()
        .iter()
        .map(|w| (w.id.index(), w.id.generation(), w.order_key))
        .collect();
    out.sort_unstable();
    out
}

fn removed(delta: &FrameDelta) -> Vec<(u32, u32)> {
    let mut out: Vec<_> = delta
        .removed()
        .iter()
        .map(|id| (id.index(), id.generation()))
        .collect();
    out.sort_unstable();
    out
}

fn assigned(delta: &FrameDelta) -> Vec<(u32, u8, u32)> {
    let mut out: Vec<_> = delta
        .slot_assignments()
        .iter()
        .map(|a| (a.slot.index(), a.slot.generation(), a.key.words()[0]))
        .collect();
    out.sort_unstable();
    out
}

fn rekeyed(delta: &FrameDelta) -> Vec<(u32, u32, u64)> {
    let mut out: Vec<_> = delta
        .rekeys()
        .iter()
        .map(|r| (r.id.index(), r.id.generation(), r.key))
        .collect();
    out.sort_unstable();
    out
}

fn written_rows(delta: &FrameDelta) -> Vec<(u32, u32, u32)> {
    let mut out: Vec<_> = delta
        .rows()
        .iter()
        .map(|r| (r.id.index(), r.id.generation(), parent_of(&r.row)))
        .collect();
    out.sort_unstable();
    out
}

fn removed_rows(delta: &FrameDelta) -> Vec<(u32, u32)> {
    let mut out: Vec<_> = delta
        .removed_rows()
        .iter()
        .map(|id| (id.index(), id.generation()))
        .collect();
    out.sort_unstable();
    out
}

type Check = fn(&FrameDelta);

#[test]
#[allow(clippy::too_many_lines, reason = "one table row per rule")]
fn fold_rules() {
    use Op::*;
    let full = DeltaFlags::FULL;
    let none = DeltaFlags::EMPTY;
    // (rule, state before, older, newer, what the fold holds)
    let cases: &[Case] = &[
        (
            "the newest write per id wins",
            &[],
            (none, &[Write(1, 0, 10, 1)]),
            (none, &[Write(1, 0, 20, 2)]),
            |d| {
                assert_eq!(written(d), [(1, 0, 20)]);
            },
        ),
        (
            "an older write of another id survives",
            &[],
            (none, &[Write(1, 0, 10, 3)]),
            (none, &[Write(2, 0, 5, 4)]),
            |d| {
                assert_eq!(written(d), [(1, 0, 10), (2, 0, 5)]);
            },
        ),
        (
            "a remove after a write wins",
            &[Write(1, 0, 0, 0)],
            (none, &[Write(1, 0, 1, 1)]),
            (none, &[Remove(1, 0)]),
            |d| {
                assert_eq!((written(d), removed(d)), (vec![], vec![(1, 0)]));
            },
        ),
        (
            "a stale remove does not drop a newer generation",
            &[Write(1, 0, 0, 0)],
            (none, &[Remove(1, 0), Write(1, 1, 3, 5)]),
            (none, &[Remove(1, 0)]),
            |d| {
                assert_eq!((written(d), removed(d)), (vec![(1, 1, 3)], vec![(1, 0)]));
            },
        ),
        (
            "a write with a new generation after a remove wins",
            &[Write(1, 0, 0, 0)],
            (none, &[Remove(1, 0)]),
            (none, &[Write(1, 1, 7, 2)]),
            |d| {
                assert_eq!((written(d), removed(d)), (vec![(1, 1, 7)], vec![(1, 0)]));
            },
        ),
        (
            "a remount then a remove leaves nothing",
            &[Write(1, 0, 0, 0)],
            (none, &[Remove(1, 0), Write(1, 1, 1, 1)]),
            (none, &[Remove(1, 1)]),
            |d| {
                assert_eq!((written(d), removed(d)), (vec![], vec![(1, 1)]));
            },
        ),
        (
            "a replace without a remove, then a remove, leaves nothing",
            &[Write(1, 0, 0, 0)],
            (none, &[Write(1, 1, 1, 1)]),
            (none, &[Remove(1, 1)]),
            |d| {
                assert_eq!((written(d), removed(d)), (vec![], vec![(1, 1)]));
            },
        ),
        (
            "a replace and its remove in one delta leave nothing",
            &[Write(1, 0, 0, 0)],
            (none, &[]),
            (none, &[Write(1, 1, 1, 1), Remove(1, 1)]),
            |d| {
                assert_eq!((written(d), removed(d)), (vec![], vec![(1, 1)]));
            },
        ),
        (
            "a stale remove keeps the newer occupant",
            &[Write(1, 0, 0, 0)],
            (none, &[Write(1, 1, 1, 1)]),
            (none, &[Remove(1, 0)]),
            |d| {
                assert_eq!(written(d), [(1, 1, 1)]);
            },
        ),
        (
            "removals are not repeated",
            &[Write(1, 0, 0, 0)],
            (none, &[Remove(1, 0)]),
            (none, &[Remove(1, 0)]),
            |d| {
                assert_eq!(removed(d), [(1, 0)]);
            },
        ),
        (
            "order edits fold by id, newest wins",
            &[Write(1, 0, 0, 0)],
            (none, &[Order(1, 0, 5)]),
            (none, &[Order(1, 0, 7)]),
            |d| {
                assert_eq!(d.order_edits().len(), 1);
                assert_eq!(d.order_edits()[0].key, 7);
            },
        ),
        (
            "an older order edit of another id survives",
            &[Write(1, 0, 0, 0), Write(2, 0, 0, 0)],
            (none, &[Order(1, 0, 5)]),
            (none, &[Order(2, 0, 3)]),
            |d| {
                assert_eq!(d.order_edits().len(), 2);
            },
        ),
        (
            "a newer write overrides an older order edit",
            &[Write(1, 0, 0, 0)],
            (none, &[Order(1, 0, 5)]),
            (none, &[Write(1, 0, 9, 2)]),
            |d| {
                assert!(d.order_edits().is_empty());
                assert_eq!(written(d), [(1, 0, 9)]);
            },
        ),
        (
            "a remove drops an older order edit",
            &[Write(1, 0, 0, 0)],
            (none, &[Order(1, 0, 5)]),
            (none, &[Remove(1, 0)]),
            |d| {
                assert!(d.order_edits().is_empty());
            },
        ),
        (
            "a newer order edit applies over an older write",
            &[],
            (none, &[Write(1, 0, 5, 3)]),
            (none, &[Order(1, 0, 9)]),
            |d| {
                assert_eq!(written(d), [(1, 0, 9)], "the write takes the key");
                assert!(d.order_edits().is_empty());
            },
        ),
        (
            "rekeys fold by id, newest wins, beside an older one's",
            &[Write(1, 0, 0, 0), Write(2, 0, 0, 0)],
            (none, &[Rekey(1, 0, 5), Rekey(2, 0, 6)]),
            (none, &[Rekey(1, 0, 7)]),
            |d| {
                assert_eq!(rekeyed(d), [(1, 0, 7), (2, 0, 6)]);
                assert!(d.order_edits().is_empty());
            },
        ),
        (
            "a newer write keeps an older rekey",
            &[Write(1, 0, 0, 0)],
            (none, &[Rekey(1, 0, 5)]),
            (none, &[Write(1, 0, 5, 2)]),
            |d| {
                assert_eq!((written(d), rekeyed(d)), (vec![(1, 0, 5)], vec![(1, 0, 5)]));
            },
        ),
        (
            "a newer rekey is an older write's key, kept beside it",
            &[],
            (none, &[Write(1, 0, 5, 3)]),
            (none, &[Rekey(1, 0, 9)]),
            |d| {
                assert_eq!((written(d), rekeyed(d)), (vec![(1, 0, 9)], vec![(1, 0, 9)]));
            },
        ),
        (
            "a newer rekey is an older order edit's key",
            &[Write(1, 0, 0, 0)],
            (none, &[Order(1, 0, 5)]),
            (none, &[Rekey(1, 0, 9)]),
            |d| {
                assert!(rekeyed(d).is_empty());
                assert_eq!(d.order_edits().len(), 1);
                assert_eq!(d.order_edits()[0].key, 9);
            },
        ),
        (
            "a newer order edit replaces an older rekey",
            &[Write(1, 0, 0, 0)],
            (none, &[Rekey(1, 0, 5)]),
            (none, &[Order(1, 0, 9)]),
            |d| {
                assert!(rekeyed(d).is_empty());
                assert_eq!(d.order_edits()[0].key, 9);
            },
        ),
        (
            "a newer order edit drops a rekey kept beside an older write",
            &[Write(1, 0, 0, 0), Write(2, 0, 0, 0)],
            (
                none,
                &[
                    Rekey(1, 0, 5),
                    Write(1, 0, 5, 2),
                    Write(2, 0, 6, 3),
                    Rekey(2, 0, 7),
                ],
            ),
            (none, &[Order(1, 0, 0), Order(2, 0, 0)]),
            |d| {
                assert_eq!(written(d), [(1, 0, 0), (2, 0, 0)], "back to the live keys");
                assert!(rekeyed(d).is_empty() && d.order_edits().is_empty());
            },
        ),
        (
            "a newer order edit keeps a newer generation's rekey beside an older write",
            &[Write(1, 0, 0, 0)],
            (none, &[Rekey(1, 1, 5), Write(1, 0, 3, 2)]),
            (none, &[Order(1, 0, 9)]),
            |d| {
                assert_eq!((written(d), rekeyed(d)), (vec![(1, 0, 9)], vec![(1, 1, 5)]));
            },
        ),
        (
            "a remove drops an older rekey",
            &[Write(1, 0, 0, 0)],
            (none, &[Rekey(1, 0, 5)]),
            (none, &[Remove(1, 0)]),
            |d| {
                assert!(rekeyed(d).is_empty());
            },
        ),
        (
            "a rekey of a remounted segment applies before its write",
            &[Write(1, 0, 0, 0)],
            (none, &[Rekey(1, 0, 5)]),
            (none, &[Write(1, 1, 2, 2)]),
            |d| {
                assert_eq!((written(d), rekeyed(d)), (vec![(1, 1, 2)], vec![(1, 0, 5)]));
            },
        ),
        (
            "the newest row per id wins",
            &[],
            (none, &[Row(3, 0, 1), Row(4, 0, 2)]),
            (none, &[Row(3, 0, 8)]),
            |d| {
                assert_eq!(written_rows(d), [(3, 0, 8), (4, 0, 2)]);
            },
        ),
        (
            "a stale row write does not replace a newer generation",
            &[Row(3, 1, 1)],
            (none, &[Row(3, 2, 7)]),
            (none, &[Row(3, 1, 9)]),
            |d| {
                assert_eq!(written_rows(d), [(3, 2, 7)]);
                assert!(removed_rows(d).is_empty());
            },
        ),
        (
            "a row remove drops an older or same-generation write",
            &[Row(3, 1, 1)],
            (none, &[Row(3, 1, 7)]),
            (none, &[RemoveRow(3, 1)]),
            |d| {
                assert!(written_rows(d).is_empty());
                assert_eq!(removed_rows(d), [(3, 1)]);
            },
        ),
        (
            "a stale row remove does not drop a newer generation write",
            &[Row(3, 1, 1)],
            (none, &[Row(3, 2, 7)]),
            (none, &[RemoveRow(3, 1)]),
            |d| {
                assert_eq!(written_rows(d), [(3, 2, 7)]);
                assert!(removed_rows(d).is_empty());
            },
        ),
        (
            "a same-generation row write after a remove is ignored",
            &[Row(3, 1, 1)],
            (none, &[RemoveRow(3, 1)]),
            (none, &[Row(3, 1, 9)]),
            |d| {
                assert!(written_rows(d).is_empty());
                assert_eq!(removed_rows(d), [(3, 1)]);
            },
        ),
        (
            "a strictly newer row write after a remove drops the old remove",
            &[Row(3, 1, 1)],
            (none, &[RemoveRow(3, 1)]),
            (none, &[Row(3, 2, 9)]),
            |d| {
                assert_eq!(written_rows(d), [(3, 2, 9)]);
                assert!(removed_rows(d).is_empty());
            },
        ),
        (
            "a full newer delta clears row removals too",
            &[Row(3, 1, 1)],
            (none, &[RemoveRow(3, 1)]),
            (full, &[Row(4, 1, 0)]),
            |d| {
                assert_eq!(written_rows(d), [(4, 1, 0)]);
                assert!(removed_rows(d).is_empty());
            },
        ),
        (
            "accumulated palette writes apply first",
            &[],
            (none, &[Palette(0, 4, 0.25)]),
            (none, &[Palette(2, 1, 0.75)]),
            |d| {
                let firsts: Vec<_> = d.palette_writes().iter().map(|p| p.first).collect();
                assert_eq!(firsts, [0, 2]);
                assert!(d.flags.contains(DeltaFlags::PALETTE));
            },
        ),
        (
            "a full newer delta replaces everything, the palette too",
            &[Write(1, 0, 0, 0)],
            (
                none,
                &[
                    Palette(1, 2, 0.5),
                    Write(1, 0, 4, 3),
                    Remove(5, 0),
                    Rekey(1, 0, 6),
                    Rekey(7, 0, 2),
                    Palette(0, 1, 0.25),
                ],
            ),
            (full, &[Write(2, 0, 1, 2), Palette(0, 3, 1.0)]),
            |d| {
                assert_eq!((written(d), removed(d)), (vec![(2, 0, 1)], vec![]));
                assert!(rekeyed(d).is_empty());
                let firsts: Vec<_> = d.palette_writes().iter().map(|p| p.first).collect();
                assert_eq!(firsts, [0], "only the full delta's palette");
                assert!(d.flags.contains(DeltaFlags::FULL | DeltaFlags::PALETTE));
            },
        ),
        (
            "a full older delta makes the fold full",
            &[Write(9, 0, 0, 0)],
            (full, &[Write(1, 0, 1, 1)]),
            (none, &[Write(2, 0, 2, 2)]),
            |d| {
                assert!(d.flags.contains(DeltaFlags::FULL));
                assert_eq!(written(d), [(1, 0, 1), (2, 0, 2)]);
            },
        ),
        (
            "the newest assignment per slot wins",
            &[Slot(4, 1, 4)],
            (none, &[Slot(1, 1, 10), Slot(2, 1, 20)]),
            (none, &[Slot(1, 2, 30)]),
            |d| {
                assert_eq!(assigned(d), [(1, 2, 30), (2, 1, 20)]);
            },
        ),
        (
            "a newer slot reset drops the older assignments",
            &[Slot(5, 1, 1)],
            (none, &[Slot(1, 1, 10), Slot(2, 1, 20)]),
            (none, &[ResetSlots, Slot(2, 2, 40)]),
            |d| {
                assert!(d.flags.contains(DeltaFlags::SLOTS_RESET));
                assert_eq!(assigned(d), [(2, 2, 40)]);
            },
        ),
        (
            "an older slot reset carries through the fold",
            &[Slot(5, 1, 1)],
            (none, &[ResetSlots, Slot(1, 1, 10)]),
            (none, &[Slot(3, 1, 30)]),
            |d| {
                assert!(d.flags.contains(DeltaFlags::SLOTS_RESET));
                assert_eq!(assigned(d), [(1, 1, 10), (3, 1, 30)]);
            },
        ),
        (
            "a slot reset keeps the segments, rows and rekeys",
            &[Write(1, 0, 0, 0), Write(3, 0, 1, 0)],
            (
                none,
                &[
                    Write(1, 0, 4, 3),
                    Row(2, 0, 1),
                    Slot(1, 1, 1),
                    Rekey(3, 0, 9),
                ],
            ),
            (none, &[ResetSlots, Rekey(3, 0, 10), Slot(2, 1, 2)]),
            |d| {
                assert_eq!(written(d), [(1, 0, 4)]);
                assert_eq!(d.rows().len(), 1);
                assert_eq!(rekeyed(d), [(3, 0, 10)]);
                assert_eq!(assigned(d), [(2, 1, 2)]);
                assert!(d.flags.contains(DeltaFlags::SLOTS_RESET));
            },
        ),
        (
            "a full newer delta replaces the slot assignments",
            &[Slot(5, 1, 1)],
            (none, &[Slot(1, 1, 10), ResetSlots, Slot(2, 1, 20)]),
            (full, &[Slot(3, 1, 30)]),
            |d| {
                assert_eq!(assigned(d), [(3, 1, 30)]);
                assert!(d.flags.contains(DeltaFlags::FULL));
                assert!(
                    !d.flags.contains(DeltaFlags::SLOTS_RESET),
                    "the full delta's flags replace the older ones"
                );
                assert!(d.flags.resets_slots());
            },
        ),
    ];
    for &(rule, start, (older_flags, older_ops), (newer_flags, newer_ops), check) in cases {
        let mut model = Model::default();
        apply(&mut model, &build(DeltaFlags::FULL, start));
        let older = build(older_flags, older_ops);
        let newer = build(newer_flags, newer_ops);
        let mut folded = build(older_flags, older_ops);
        let report = folded.absorb_newer(&newer);
        assert!(!report.overflowed, "{rule}");
        check(&folded);
        assert_equivalent(&model, &older, &newer, &folded, rule);
    }
}

#[test]
fn a_folded_write_and_edit_of_one_id_survive_a_second_fold() {
    // A folded delta can hold an older write and a newer edit of the same
    // index; folding it again must keep the edit's key.
    let mut accumulated = build(DeltaFlags::EMPTY, &[Op::Write(4, 0, 18, 2)]);
    for ops in [&[Op::Order(4, 0, 84)], &[Op::Write(1, 0, 1, 2)]] {
        let report = accumulated.absorb_newer(&build(DeltaFlags::EMPTY, ops));
        assert!(!report.overflowed);
    }
    let mut model = Model::default();
    apply(&mut model, &accumulated);
    assert_eq!(model.segments[&4].1, 84);
}

#[test]
fn surviving_writes_carry_their_bytes() {
    let newer = build(
        DeltaFlags::EMPTY,
        &[Op::Write(1, 0, 10, 3), Op::Write(4, 2, 1, 6)],
    );
    let mut accumulated = build(DeltaFlags::EMPTY, &[Op::Write(2, 0, 5, 4)]);
    let report = accumulated.absorb_newer(&newer);
    assert_eq!(report.bytes_copied, newer.arena().len() as usize);
    for write in newer.segments() {
        let folded = accumulated
            .segments()
            .iter()
            .find(|w| w.id == write.id)
            .expect("absorbed");
        let runs: Vec<_> = accumulated
            .runs_of(folded)
            .iter()
            .map(|r| {
                (
                    r.kind,
                    r.row,
                    r.bounds,
                    r.pad,
                    accumulated.run_bytes(r).to_vec(),
                )
            })
            .collect();
        let original: Vec<_> = newer
            .runs_of(write)
            .iter()
            .map(|r| (r.kind, r.row, r.bounds, r.pad, newer.run_bytes(r).to_vec()))
            .collect();
        assert_eq!(runs, original);
        assert!(
            accumulated
                .runs_of(folded)
                .iter()
                .all(|r| r.offset % 16 == 0)
        );
    }
}

/// A resize of `width` by 600 at scale 2.
fn geometry(width: f32) -> SurfaceGeometry {
    SurfaceGeometry {
        width,
        height: 600.0,
        scale: 2.0,
    }
}

#[test]
fn riders_keep_the_newest_request_and_fill_gaps() {
    let mut accumulated = FrameDelta::new();
    accumulated.riders = Riders {
        geometry: Some(geometry(800.0)),
        ..Riders::default()
    };
    let mut newer = FrameDelta::new();
    newer.seq = 9;
    newer.flags.insert(DeltaFlags::FULL);
    let report = accumulated.absorb_newer(&newer);
    assert!(!report.overflowed);
    assert_eq!(accumulated.seq, 9);
    assert_eq!(
        accumulated.riders.geometry,
        Some(geometry(800.0)),
        "a delta with no resize keeps the folded one"
    );
    newer.seq = 10;
    newer.riders.geometry = Some(geometry(1024.0));
    let report = accumulated.absorb_newer(&newer);
    assert!(!report.overflowed);
    assert_eq!(
        accumulated.riders.geometry,
        Some(geometry(1024.0)),
        "the newer delta's resize wins"
    );
    let mut empty = FrameDelta::new();
    newer.seq = 11;
    newer.riders.geometry = Some(geometry(640.0));
    let report = empty.absorb_newer(&newer);
    assert!(!report.overflowed);
    assert_eq!(
        empty.riders.geometry,
        Some(geometry(640.0)),
        "a fold with no resize yet takes the newer one"
    );
}

#[test]
fn the_newest_base_dim_wins_a_fold_and_a_delta_without_one_keeps_it() {
    let sheet = SegmentId::new(12, 1).expect("a segment id");
    let mut accumulated = FrameDelta::new();
    accumulated.set_base_dim(0.25, Some(sheet));
    let mut newer = FrameDelta::new();
    newer.seq = 2;
    let report = accumulated.absorb_newer(&newer);
    assert!(!report.overflowed);
    assert_eq!(
        accumulated.riders.base_dim,
        Some(BaseDim {
            amount: 0.25,
            modal: Some(sheet)
        }),
        "a delta with no dim keeps the folded one"
    );
    newer.seq = 3;
    newer.set_base_dim(0.0, None);
    let report = accumulated.absorb_newer(&newer);
    assert!(!report.overflowed);
    assert_eq!(
        accumulated.riders.base_dim,
        Some(BaseDim::default()),
        "an explicit 0 wins: the dim ends"
    );
    let mut delta = FrameDelta::new();
    delta.set_base_dim(f32::NAN, Some(sheet));
    assert_eq!(delta.riders.base_dim.map(|dim| dim.amount), Some(0.0));
    delta.set_base_dim(1.5, Some(sheet));
    assert_eq!(delta.riders.base_dim.map(|dim| dim.amount), Some(1.0));
    assert!(!delta.is_empty(), "a dim alone is a change");
    delta.reset();
    assert_eq!(delta.riders.base_dim, None, "a reset drops it");
}

/// A small xorshift generator: the run is the same on every machine.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % u64::from(n)) as u32
    }
}

/// The app side's view: what is mounted, with which content.
#[derive(Default)]
struct App {
    /// Index to (generation, order key, tag) of the mounted segments.
    live: BTreeMap<u32, (u32, u64, u32)>,
    /// Index to the next generation to mount with.
    next_generation: BTreeMap<u32, u32>,
    /// Ids unmounted at some point, for stale edits.
    dead: Vec<(u32, u32)>,
    rows: BTreeMap<u32, (u32, u32)>,
    next_row_generation: BTreeMap<u32, u32>,
    dead_rows: Vec<(u32, u32)>,
    /// Slot to value of every palette entry written.
    palette: BTreeMap<u16, f32>,
    /// Glyph slot index to (generation, key word) of every live assignment.
    slots: BTreeMap<u32, (u8, u32)>,
    /// Range index to (generation, count, value) of the live ranges.
    ranges: BTreeMap<u32, (u32, u32, u32)>,
    next_range_generation: BTreeMap<u32, u32>,
    dead_ranges: Vec<(u32, u32)>,
}

impl App {
    fn mount(&mut self, index: u32, rng: &mut Rng) -> Op {
        let generation = *self.next_generation.entry(index).or_insert(0);
        self.next_generation.insert(index, generation + 1);
        let (key, tag) = (u64::from(rng.below(100)), rng.below(1000));
        self.live.insert(index, (generation, key, tag));
        Op::Write(index, generation, key, tag)
    }

    fn full_frame(&self) -> Vec<Op> {
        let mut ops: Vec<_> = self
            .live
            .iter()
            .map(|(&i, &(g, k, t))| Op::Write(i, g, k, t))
            .collect();
        ops.extend(self.rows.iter().map(|(&i, &(g, p))| Op::Row(i, g, p)));
        // Every full delta writes the whole palette.
        ops.extend(
            self.palette
                .iter()
                .map(|(&slot, &v)| Op::Palette(slot, 1, v)),
        );
        // And assigns every live slot: the full delta drops the table.
        ops.extend(
            self.slots
                .iter()
                .map(|(&index, &(generation, word))| Op::Slot(index, generation, word)),
        );
        // And writes every live range whole.
        ops.extend(
            self.ranges
                .iter()
                .map(|(&index, &(generation, count, value))| {
                    Op::Range(index, generation, count, value)
                }),
        );
        ops
    }

    /// A range write (of the live generation, a new one, or over the live
    /// occupant), a free, or a stale write or free of a retired generation.
    fn range_op(&mut self, rng: &mut Rng) -> Option<Op> {
        let index = rng.below(5);
        let (count, value) = (rng.below(7), rng.below(1000));
        match rng.below(5) {
            0 | 1 => {
                let generation = match self.ranges.get(&index) {
                    Some(&(g, _, _)) => g,
                    None => {
                        let g = *self.next_range_generation.entry(index).or_insert(1);
                        self.next_range_generation.insert(index, g + 1);
                        g
                    }
                };
                self.ranges.insert(index, (generation, count, value));
                Some(Op::Range(index, generation, count, value))
            }
            2 => {
                let (generation, _, _) = self.ranges.remove(&index)?;
                self.dead_ranges.push((index, generation));
                Some(Op::FreeRange(index, generation))
            }
            3 => {
                if let Some((old, _, _)) = self.ranges.get(&index).copied() {
                    self.dead_ranges.push((index, old));
                }
                let generation = *self.next_range_generation.entry(index).or_insert(1);
                self.next_range_generation.insert(index, generation + 1);
                self.ranges.insert(index, (generation, count, value));
                Some(Op::Range(index, generation, count, value))
            }
            _ => {
                if self.dead_ranges.is_empty() {
                    return None;
                }
                let (dead_i, dead_g) =
                    self.dead_ranges[rng.below(self.dead_ranges.len() as u32) as usize];
                if rng.below(2) == 0 {
                    Some(Op::Range(dead_i, dead_g, count, value))
                } else {
                    Some(Op::FreeRange(dead_i, dead_g))
                }
            }
        }
    }

    fn row_op(&mut self, rng: &mut Rng) -> Option<Op> {
        let row_index = rng.below(6);
        match rng.below(5) {
            0 | 1 => {
                // Update live row or mount a new generation.
                let generation = match self.rows.get(&row_index) {
                    Some(&(g, _)) => g,
                    None => {
                        let g = *self.next_row_generation.entry(row_index).or_insert(1);
                        self.next_row_generation.insert(row_index, g + 1);
                        g
                    }
                };
                let parent = rng.below(50);
                self.rows.insert(row_index, (generation, parent));
                Some(Op::Row(row_index, generation, parent))
            }
            2 => {
                // Remove live row (if any), retiring its generation.
                let (generation, _) = self.rows.remove(&row_index)?;
                self.dead_rows.push((row_index, generation));
                Some(Op::RemoveRow(row_index, generation))
            }
            3 => {
                // Remount over live occupant with a strictly newer generation.
                if let Some((old_g, _)) = self.rows.get(&row_index).copied() {
                    self.dead_rows.push((row_index, old_g));
                }
                let generation = *self.next_row_generation.entry(row_index).or_insert(1);
                self.next_row_generation.insert(row_index, generation + 1);
                let parent = rng.below(50);
                self.rows.insert(row_index, (generation, parent));
                Some(Op::Row(row_index, generation, parent))
            }
            _ => {
                // Stale write or stale remove of a retired row generation.
                if self.dead_rows.is_empty() {
                    return None;
                }
                let (dead_i, dead_g) =
                    self.dead_rows[rng.below(self.dead_rows.len() as u32) as usize];
                if rng.below(2) == 0 {
                    Some(Op::Row(dead_i, dead_g, rng.below(50)))
                } else {
                    Some(Op::RemoveRow(dead_i, dead_g))
                }
            }
        }
    }

    fn frame(&mut self, rng: &mut Rng) -> Vec<Op> {
        let mut ops = Vec::new();
        for _ in 0..rng.below(12) {
            let index = rng.below(12);
            let live = self.live.get(&index).copied();
            let op = match (rng.below(11), live) {
                (0 | 1, Some((generation, key, _))) => {
                    let tag = rng.below(1000);
                    let key = if rng.below(2) == 0 {
                        key
                    } else {
                        u64::from(rng.below(100))
                    };
                    self.live.insert(index, (generation, key, tag));
                    Op::Write(index, generation, key, tag)
                }
                (2, Some((generation, _, _))) => {
                    self.live.remove(&index);
                    self.dead.push((index, generation));
                    Op::Remove(index, generation)
                }
                (3, Some((generation, _, tag))) => {
                    let key = u64::from(rng.below(100));
                    self.live.insert(index, (generation, key, tag));
                    Op::Order(index, generation, key)
                }
                (4, _) if !self.dead.is_empty() => {
                    let (index, generation) = self.dead[rng.below(self.dead.len() as u32) as usize];
                    if self.live.get(&index).is_some_and(|l| l.0 == generation) {
                        continue;
                    }
                    Op::Order(index, generation, u64::from(rng.below(100)))
                }
                (5, _) => match self.row_op(rng) {
                    Some(op) => op,
                    None => continue,
                },
                (6, _) => {
                    let (first, count) = (rng.below(8) as u16, 1 + rng.below(3) as u16);
                    let value = rng.below(4) as f32;
                    for slot in first..first + count {
                        self.palette.insert(slot, value);
                    }
                    Op::Palette(first, count, value)
                }
                // A remount over the live occupant, with no removal.
                (7, Some((generation, _, _))) => {
                    self.dead.push((index, generation));
                    self.mount(index, rng)
                }
                // A stale removal: its generation is older than anything
                // mounted at its index since.
                (8, _) if !self.dead.is_empty() => {
                    let (index, generation) = self.dead[rng.below(self.dead.len() as u32) as usize];
                    Op::Remove(index, generation)
                }
                (9, Some((generation, _, tag))) => {
                    let key = u64::from(rng.below(100));
                    self.live.insert(index, (generation, key, tag));
                    Op::Rekey(index, generation, key)
                }
                // A stale rekey, of a segment unmounted or replaced.
                (10, _) if !self.dead.is_empty() => {
                    let (index, generation) = self.dead[rng.below(self.dead.len() as u32) as usize];
                    if self.live.get(&index).is_some_and(|l| l.0 == generation) {
                        continue;
                    }
                    Op::Rekey(index, generation, u64::from(rng.below(100)))
                }
                (_, None) => self.mount(index, rng),
                _ => continue,
            };
            ops.push(op);
        }
        for _ in 0..rng.below(4) {
            if rng.below(8) == 0 {
                self.slots.clear();
                ops.push(Op::ResetSlots);
            } else {
                let index = rng.below(10);
                let generation = 1 + rng.below(255) as u8;
                let word = rng.below(1000);
                self.slots.insert(index, (generation, word));
                ops.push(Op::Slot(index, generation, word));
            }
        }
        for _ in 0..rng.below(4) {
            if let Some(op) = self.range_op(rng) {
                ops.push(op);
            }
        }
        ops
    }
}

#[test]
fn chains_of_folds_equal_applying_each_delta() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..20_000 {
        let mut app = App::default();
        let mut model = Model::default();
        // A random starting state, applied as a full delta.
        let setup = app.frame(&mut rng);
        apply(&mut model, &build(DeltaFlags::FULL, &setup));
        let mut sequential = model.clone();
        let mut folded: Option<FrameDelta> = None;
        for _ in 0..=rng.below(4) {
            let delta = if rng.below(10) == 0 {
                let _ = app.frame(&mut rng);
                build(DeltaFlags::FULL, &app.full_frame())
            } else {
                build(DeltaFlags::EMPTY, &app.frame(&mut rng))
            };
            apply(&mut sequential, &delta);
            match &mut folded {
                Some(accumulated) => {
                    let report = accumulated.absorb_newer(&delta);
                    assert!(!report.overflowed);
                }
                None => folded = Some(delta),
            }
        }
        let mut at_once = model;
        apply(&mut at_once, folded.as_ref().expect("at least one delta"));
        assert_eq!(at_once, sequential, "round {round}");
    }
}

#[test]
fn passing_the_budget_overflows_until_a_full_delta() {
    let frame = build(
        DeltaFlags::EMPTY,
        &[Op::Write(1, 0, 1, 3), Op::Row(0, 0, 1)],
    );
    let frame_bytes = frame.arena().len() as usize;
    let budget = 3 * frame_bytes;
    let mut accumulated = build(
        DeltaFlags::EMPTY,
        &[Op::Write(2, 0, 1, 3), Op::ResetSlots, Op::Slot(1, 1, 7)],
    );
    accumulated.riders.geometry = Some(geometry(800.0));
    let mut overflowed = Vec::new();
    for _ in 0..4 {
        let report = accumulated.absorb_newer_within(&frame, budget);
        overflowed.push(report.overflowed);
        assert!(accumulated.arena().len() as usize <= budget);
    }
    assert_eq!(
        overflowed,
        [false, false, true, true],
        "the third frame passes the budget, and every later fold says so"
    );
    assert!(accumulated.flags.contains(DeltaFlags::OVERFLOWED));
    assert!(accumulated.segments().is_empty() && accumulated.rows().is_empty());
    assert!(
        accumulated.slot_assignments().is_empty() && !accumulated.flags.resets_slots(),
        "an overflow drops the slot assignments and the reset too"
    );
    // An overflowed delta takes nothing from a newer one but its riders.
    let reset_frame = build(DeltaFlags::EMPTY, &[Op::ResetSlots, Op::Slot(2, 1, 8)]);
    assert!(
        accumulated
            .absorb_newer_within(&reset_frame, budget)
            .overflowed
    );
    assert_eq!(accumulated.flags, DeltaFlags::OVERFLOWED);
    assert!(accumulated.slot_assignments().is_empty());
    assert_eq!(accumulated.riders.geometry, Some(geometry(800.0)));
    let mut model = Model::default();
    apply(
        &mut model,
        &build(DeltaFlags::FULL, &[Op::Write(9, 0, 0, 0)]),
    );
    let before = model.clone();
    apply(&mut model, &accumulated);
    assert_eq!(model, before, "an overflowed delta keeps what is drawn");

    let full = build(
        DeltaFlags::FULL,
        &[
            Op::Write(1, 0, 1, 3),
            Op::Palette(0, 2, 1.0),
            Op::Slot(3, 1, 9),
        ],
    );
    let report = accumulated.absorb_newer_within(&full, budget);
    assert!(!report.overflowed);
    assert!(!accumulated.flags.contains(DeltaFlags::OVERFLOWED));
    assert!(accumulated.flags.contains(DeltaFlags::FULL));
    assert_eq!(accumulated.slot_assignments().len(), 1, "the FULL's map");
    assert_equivalent(
        &before,
        &FrameDelta::new(),
        &full,
        &accumulated,
        "after the overflow",
    );
}

/// A fold whose range writes or frees would pass the older delta's room
/// overflows instead of growing a list, and so does one into a shell that
/// never took its range room.
#[test]
fn range_lists_past_their_room_overflow_the_fold() {
    let room = DeltaCapacity {
        edits: 2,
        ..TEST_CAPACITY
    };
    let plot = PropId::new(1, 1).expect("24-bit index");
    let points = [[0.0_f32, 1.0]; 4];
    let ranges = |ids: &[u32]| {
        let mut delta = FrameDelta::new();
        for &index in ids {
            delta
                .write_range(range_id(index, 1), plot, 0.0, &points, false)
                .expect("fits");
        }
        delta
    };
    // A shell that never took its range room (a window with no chart
    // built it) folds no range change.
    let mut older = FrameDelta::with_capacity(room);
    assert!(
        older.absorb_newer(&ranges(&[0])).overflowed,
        "no range room taken"
    );
    assert!(older.absorb_newer(&ranges(&[0])).overflowed, "until a FULL");

    let mut older = FrameDelta::with_capacity(room);
    older.take_range_room();
    assert!(!older.absorb_newer(&ranges(&[0, 1])).overflowed);
    assert_eq!(older.ranges().len(), 2);
    assert!(
        older.absorb_newer(&ranges(&[2])).overflowed,
        "a third range"
    );
    assert!(older.flags.contains(DeltaFlags::OVERFLOWED));
    assert!(
        older.ranges().is_empty(),
        "an overflow keeps no range write"
    );

    let mut older = FrameDelta::with_capacity(room);
    older.take_range_room();
    let mut frees = FrameDelta::new();
    for index in 0..3 {
        frees.free_range(range_id(index, 1));
    }
    assert!(older.absorb_newer(&frees).overflowed, "three frees");
}

/// A range written again within its room reuses its space in the
/// accumulated delta, so the fold's room check counts none of its bytes:
/// rewriting a large range frame after frame folds within a budget that
/// holds it once. A write past its room still counts whole, and overflows.
#[test]
fn a_range_rewritten_within_its_room_folds_within_the_budget() {
    let plot = PropId::new(1, 1).expect("24-bit index");
    let points = |count: usize, value: f32| vec![[0.5_f32, value]; count];
    let range = |count: usize, value: f32| {
        let mut delta = FrameDelta::with_capacity(TEST_CAPACITY);
        delta
            .write_range(range_id(3, 1), plot, 0.0, &points(count, value), false)
            .expect("fits");
        delta
    };
    let mut accumulated = range(4096, 0.0);
    // Room for the range once, and half again.
    let budget = 3 * accumulated.arena().len() as usize / 2;
    for frame in 1..=8 {
        let newer = range(4096, frame as f32);
        let report = accumulated.absorb_newer_within(&newer, budget);
        assert!(!report.overflowed, "frame {frame}");
        let held = accumulated.ranges()[0];
        assert_eq!(
            accumulated.range_points(&held),
            &points(4096, frame as f32)[..]
        );
    }
    assert_eq!(accumulated.ranges().len(), 1);
    assert!(
        accumulated
            .absorb_newer_within(&range(4098, 9.0), budget)
            .overflowed,
        "past its room: pushed whole, past the budget"
    );
}

/// The fold counts the bytes of a range write it keeps, and none for one
/// it drops as stale.
#[test]
fn the_fold_copies_no_bytes_for_a_stale_range_write() {
    let plot = PropId::new(1, 1).expect("24-bit index");
    let points = [[0.0_f32, 1.0]; 8];
    let range = |generation: u32| {
        let mut delta = FrameDelta::with_capacity(TEST_CAPACITY);
        delta
            .write_range(range_id(3, generation), plot, 0.0, &points, false)
            .expect("fits");
        delta
    };
    let mut accumulated = range(2);
    let report = accumulated.absorb_newer(&range(1));
    assert!(!report.overflowed);
    assert_eq!(report.bytes_copied, 0, "an older generation: dropped");
    assert_eq!(accumulated.ranges()[0].id, range_id(3, 2));
    let report = accumulated.absorb_newer(&range(3));
    assert_eq!(report.bytes_copied, size_of_val(&points), "kept");
}

#[test]
fn both_full_paths_replace_the_palette() {
    // A FULL folded into an ordinary delta and one folded into an
    // overflowed delta must mean the same: the FULL's palette alone.
    let older = build(
        DeltaFlags::EMPTY,
        &[Op::Palette(4, 2, 0.5), Op::Write(1, 0, 1, 3)],
    );
    let full = build(
        DeltaFlags::FULL,
        &[Op::Write(2, 0, 1, 2), Op::Palette(0, 1, 1.0)],
    );
    let mut ordinary = build(
        DeltaFlags::EMPTY,
        &[Op::Palette(4, 2, 0.5), Op::Write(1, 0, 1, 3)],
    );
    assert!(!ordinary.absorb_newer(&full).overflowed);
    let mut overflowed = build(
        DeltaFlags::EMPTY,
        &[Op::Palette(4, 2, 0.5), Op::Write(1, 0, 1, 3)],
    );
    let tiny = overflowed.arena().len() as usize;
    assert!(overflowed.absorb_newer_within(&older, tiny).overflowed);
    assert!(!overflowed.absorb_newer(&full).overflowed);
    let palette = |d: &FrameDelta| -> Vec<_> {
        d.palette_writes()
            .iter()
            .map(|w| (w.first, d.palette_entries(w).to_vec()))
            .collect()
    };
    assert_eq!(palette(&ordinary), palette(&full));
    assert_eq!(palette(&overflowed), palette(&full));
    assert_eq!(ordinary.flags, overflowed.flags);
    assert_eq!(written(&ordinary), written(&overflowed));
    let start = Model::default();
    assert_equivalent(
        &start,
        &older,
        &full,
        &ordinary,
        "full into an ordinary delta",
    );
}

/// `quads` one-quad segments from index `first`, into `delta`.
fn quads_into(delta: &mut FrameDelta, first: u32, quads: u32) {
    for index in first..first + quads {
        let mut segment = delta.begin_segment(SegmentHeader {
            id: SegmentId::new(index, 0).expect("id"),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key: u64::from(index),
            clip_group: 0,
        });
        segment.push(&[QuadRec::new(
            [0.0, 0.0, 1.0, 1.0],
            Paint::slot(1),
            RowIndex::ZERO,
        )]);
        segment.finish();
    }
}

/// A window whose FULL delta is past the default budget folds ordinary
/// frames up to that size once its budget has seen that FULL; with the
/// default budget the same fold overflows. The FULL itself is never refused.
#[test]
fn the_fold_budget_follows_the_largest_full_delta() {
    let big = (ARENA_BUDGET_BYTES / 48 + 20_000) as u32;
    let full_delta = || {
        let mut full = FrameDelta::new();
        full.flags.insert(DeltaFlags::FULL);
        quads_into(&mut full, 0, big);
        full
    };
    let full = full_delta();
    let mut budget = FoldBudget::new();
    assert!(!budget.observe(&build(DeltaFlags::EMPTY, &[Op::Write(1, 0, 1, 3)])));
    assert!(budget.observe(&full), "a FULL past the budget raises it");
    assert_eq!((budget.bytes(), budget.grows), (big as usize * 48, 1));
    assert!(!budget.observe(&full), "the same size again: no growth");

    // The shell that carried the FULL keeps its capacity; it now holds 3 MB
    // of one frame, and the next 1.5 MB frame folds into it.
    let fold = |budget_bytes| {
        let mut accumulated = full_delta();
        accumulated.reset();
        quads_into(&mut accumulated, 0, (3 << 20) / 48);
        let mut newer = FrameDelta::new();
        quads_into(&mut newer, 70_000, (3 << 19) / 48);
        accumulated
            .absorb_newer_within(&newer, budget_bytes)
            .overflowed
    };
    assert!(fold(ARENA_BUDGET_BYTES), "4.5 MB passes the default budget");
    assert!(!fold(budget.bytes()), "within the window's budget");

    // A FULL folds whatever its size, under either budget.
    let mut accumulated = build(DeltaFlags::EMPTY, &[Op::Write(2, 0, 1, 3)]);
    assert!(
        !accumulated
            .absorb_newer_within(&full, ARENA_BUDGET_BYTES)
            .overflowed
    );
    assert_eq!(accumulated.arena().len(), full.arena().len());
}
