//! Runs whose bounds paint gives (glyphs, series draws), through a
//! window's frames: their bounds and pad reach the delta, a row or kind
//! change closes one, the cutoff and the replay keep them, and a reserve
//! counts their extra block. No public verb draws them yet, so a body
//! pushes them through the crate's own [`PaintCx::push_given`].

use kui_records::{
    AA_PAD_PX, DeltaCapacity, FrameDelta, GlyphRec, KindId, Paint, RowIndex, Run, SeriesDrawRec,
    SlotRef,
};

use crate::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use crate::phase::{Body, Config, PAINT, PaintCx, Phases, Rd, lane};
use crate::slots::At;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 64,
    edits: 64,
    ids: 256,
};
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// One thing a [`Given`] body draws.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Item {
    /// A glyph in slot `slot` at `origin`, with `row` (the node's own when
    /// `None`), giving `bounds` grown by `pad`.
    Glyph {
        origin: [f32; 2],
        slot: u32,
        row: Option<u32>,
        bounds: [f32; 4],
        pad: f32,
    },
    /// A series draw of range `range`, giving `bounds`.
    Series { range: u32, bounds: [f32; 4] },
    /// A quad filling `rect`.
    Quad([f32; 4]),
}

/// A node that draws its items in order.
#[derive(Debug, Default)]
struct Given {
    items: Vec<Item>,
}

impl Body for Given {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for &item in &self.items {
            match item {
                Item::Glyph {
                    origin,
                    slot,
                    row,
                    bounds,
                    pad,
                } => {
                    let row = row.map_or(cx.row, |row| RowIndex::new(row).expect("a row"));
                    let slot = SlotRef::new(slot, 1).expect("a slot");
                    let glyph = GlyphRec::new(origin, slot, Paint::slot(1), row);
                    cx.push_given(&glyph, bounds, pad);
                }
                Item::Series { range, bounds } => {
                    let draw = SeriesDrawRec::new(range, 0, [1, 2, 3, 4], cx.row, cx.row);
                    cx.push_given(&draw, bounds, 0.0);
                }
                Item::Quad(rect) => cx.fill_rect(rect, Paint::slot(2)),
            }
        }
    }
}

fn glyph(x: f32, slot: u32, bounds: [f32; 4], pad: f32) -> Item {
    Item::Glyph {
        origin: [x, 10.0],
        slot,
        row: None,
        bounds,
        pad,
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
}

impl Window {
    /// A window at scale 1, its first (FULL) frame run.
    fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, Given::default());
        phases.set_viewport(400, 300, 1.0);
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
        };
        window.frame(true);
        window
    }

    fn frame(&mut self, full: bool) {
        self.delta.reset();
        self.phases.frame(full, &mut self.delta);
    }

    /// A segment root under the window's root drawing `items`, reserving
    /// `reserve`, its mount frame run.
    fn mount(&mut self, reserve: RecordReserve, items: Vec<Item>) -> NodeId {
        let root = self.phases.root();
        let spec = MountSpec {
            reserve,
            ..MountSpec::new(NodeKind::new(1))
        }
        .segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        let node = self
            .phases
            .lease()
            .mount(Some(root), At::End, spec, Given { items })
            .expect("a mount");
        self.frame(false);
        node
    }

    fn edit(&mut self, node: NodeId, items: Vec<Item>) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Given>(node).expect("a body").items = items;
        lease.dirty(node, PAINT_LANE);
    }

    /// The runs of `delta`'s write of `node`, if it has one.
    fn runs_in(delta: &FrameDelta, node: NodeId) -> Option<Vec<Run>> {
        let write = delta
            .segments()
            .iter()
            .find(|write| write.id.index() == node.index())?;
        Some(delta.runs_of(write).to_vec())
    }

    fn runs(&self, node: NodeId) -> Vec<Run> {
        Self::runs_in(&self.delta, node).unwrap_or_else(|| panic!("{node:?} is written"))
    }

    fn glyphs(&self, run: &Run) -> Vec<GlyphRec> {
        self.delta
            .run_records::<GlyphRec>(run)
            .expect("a glyph run")
            .to_vec()
    }
}

const LEFT: [f32; 4] = [0.0, 0.0, 8.0, 12.0];
const RIGHT: [f32; 4] = [8.0, 0.0, 16.0, 14.0];

#[test]
fn a_glyph_run_reaches_the_delta_with_the_union_of_its_bounds_and_the_largest_pad() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.glyph_run(2),
        vec![glyph(0.0, 1, LEFT, 0.5), glyph(8.0, 2, RIGHT, 3.0)],
    );
    let runs = w.runs(node);
    assert_eq!(runs.len(), 1, "{runs:?}");
    let run = runs[0];
    assert_eq!(run.kind, KindId::Glyph);
    assert_eq!(run.count, 2);
    assert_eq!(run.bounds, [0.0, 0.0, 16.0, 14.0]);
    assert_eq!(run.pad, 3.0);
    let slots: Vec<SlotRef> = w.glyphs(&run).iter().map(|glyph| glyph.slot).collect();
    assert_eq!(
        slots,
        [SlotRef::new(1, 1).unwrap(), SlotRef::new(2, 1).unwrap()]
    );
    let small = w.mount(
        RecordReserve::NONE.glyph_run(1),
        vec![glyph(0.0, 1, LEFT, 0.0)],
    );
    assert_eq!(w.runs(small)[0].pad, AA_PAD_PX, "at least the fringe");
}

#[test]
fn a_row_or_kind_change_closes_a_given_run() {
    let mut w = Window::new();
    let other = Item::Glyph {
        origin: [4.0, 10.0],
        slot: 3,
        row: Some(7),
        bounds: RIGHT,
        pad: 0.0,
    };
    let node = w.mount(
        RecordReserve::NONE.glyph_run(3).records(KindId::Quad, 1),
        vec![
            glyph(0.0, 1, LEFT, 0.0),
            other,
            glyph(8.0, 2, RIGHT, 0.0),
            Item::Quad([0.0, 0.0, 4.0, 4.0]),
            glyph(9.0, 2, LEFT, 0.0),
        ],
    );
    let runs = w.runs(node);
    let shape: Vec<(KindId, u32, [f32; 4])> = runs
        .iter()
        .map(|run| (run.kind, run.count, run.bounds))
        .collect();
    assert_eq!(
        shape,
        [
            (KindId::Glyph, 1, LEFT),
            (KindId::Glyph, 1, RIGHT),
            (KindId::Glyph, 1, RIGHT),
            (KindId::Quad, 1, [0.0, 0.0, 4.0, 4.0]),
            (KindId::Glyph, 1, LEFT),
        ]
    );
    assert_eq!(runs[1].row, 7);
    assert_ne!(runs[0].row, 7);
}

#[test]
fn an_equal_given_run_is_cut_off_and_a_bounds_change_alone_writes() {
    let mut w = Window::new();
    let items = vec![glyph(0.0, 1, LEFT, 0.0), glyph(8.0, 2, RIGHT, 0.0)];
    let node = w.mount(RecordReserve::NONE.glyph_run(2), items.clone());
    w.edit(node, items.clone());
    w.frame(false);
    assert!(
        Window::runs_in(&w.delta, node).is_none(),
        "an equal re-record writes nothing"
    );
    let mut wider = items.clone();
    wider[1] = glyph(8.0, 2, [8.0, 0.0, 20.0, 14.0], 0.0);
    w.edit(node, wider);
    w.frame(false);
    assert_eq!(w.runs(node)[0].bounds, [0.0, 0.0, 20.0, 14.0]);
    let mut padded = items;
    padded[0] = glyph(0.0, 1, LEFT, 2.0);
    w.edit(node, padded);
    w.frame(false);
    assert_eq!(w.runs(node)[0].pad, 2.0, "a pad change alone writes");
}

#[test]
fn a_series_draw_takes_the_given_bounds_path() {
    let mut w = Window::new();
    let bounds = [0.0, 0.0, 300.0, 120.0];
    let node = w.mount(
        RecordReserve::NONE.records(KindId::SeriesDraw, 1),
        vec![Item::Series { range: 9, bounds }],
    );
    let runs = w.runs(node);
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (runs[0].kind, runs[0].count, runs[0].bounds),
        (KindId::SeriesDraw, 1, bounds)
    );
    let draws = w
        .delta
        .run_records::<SeriesDrawRec>(&runs[0])
        .expect("a series run");
    assert_eq!(draws[0].range, 9);
}

#[test]
fn the_replay_and_the_stored_segment_keep_the_bounds() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.glyph_run(3).records(KindId::Quad, 1),
        vec![
            glyph(0.0, 1, LEFT, 1.5),
            Item::Quad([0.0, 0.0, 4.0, 4.0]),
            glyph(8.0, 2, RIGHT, 0.0),
        ],
    );
    let written = w.runs(node);
    let mut replay = FrameDelta::with_capacity(CAP);
    w.phases.replay(&mut replay);
    let replayed = Window::runs_in(&replay, node).expect("replayed");
    let strip = |runs: &[Run]| -> Vec<(KindId, u32, u32, [f32; 4], f32)> {
        runs.iter()
            .map(|run| (run.kind, run.count, run.row, run.bounds, run.pad))
            .collect()
    };
    assert_eq!(strip(&replayed), strip(&written));
    let stored = w.phases.stored_segment(node).expect("stored");
    assert_eq!(stored.bounds, [(LEFT, 1.5), (RIGHT, 0.0)], "as given");
    let kinds: Vec<KindId> = stored.records.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, [KindId::Glyph, KindId::Quad, KindId::Glyph]);
}

#[test]
fn a_reserve_holds_a_given_run_s_extra_block() {
    let mut w = Window::new();
    let before = w.phases.paint_stats();
    let items: Vec<Item> = (0..4).map(|k| glyph(k as f32, k, LEFT, 0.0)).collect();
    w.mount(RecordReserve::NONE.glyph_run(4), items);
    let after = w.phases.paint_stats();
    assert_eq!(
        after.over_reserve, before.over_reserve,
        "within the reserve"
    );
    assert_eq!(after.chunk_moves, before.chunk_moves, "the chunk stays put");
}
