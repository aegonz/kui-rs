//! Runs whose bounds paint gives (glyphs, series draws), through a
//! window's frames: their bounds and pad reach the delta, a row or kind
//! change closes one, the cutoff, the replay, a chunk move and a new
//! reserve keep them, and a reserve counts their extra block. No public
//! verb draws them yet, so a body pushes them through the crate's own
//! [`PaintCx::push_given`]. Last, the runs a FULL publish keeps: kept
//! until a write, through a chunk move, grown with the runs, freed with
//! the node and not handed to the next node at its index, a run a row for
//! a quad or line run of two rows, and glyph runs of rows in turn; each
//! pushed again bit for bit as its write pushed it, and as the replay
//! (which writes every chunk from its records, never pushing kept runs)
//! writes it. With `mutants`, a planted wrong kept run shows against
//! the replay.

use kui_records::{
    AA_PAD_PX, DeltaCapacity, FrameDelta, GlyphRec, KindId, Paint, RowIndex, Run, SNAP_PAD_PX,
    SegmentId, SeriesDrawRec, SlotRef,
};

use super::{PROPS_ASKS, PROPS_ASKS_MIN, Scratch, props_asks};
use crate::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use crate::phase::{BUILD, Body, BuildCx, Config, PAINT, PaintCx, Phases, Rd, lane};
use crate::slots::At;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 64,
    edits: 64,
    ids: 256,
};
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
const BUILD_LANE: LaneBits = LaneBits::from_bits(1 << BUILD);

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
    /// A batch of one glyph in slot `slot` at `x`, pushed as the text
    /// verbs push theirs, with the class `flags` (`Run::SLIM`: no glyph
    /// from a colour face).
    Classed { x: f32, slot: u32, flags: u8 },
    /// A series draw of range `range`, giving `bounds` grown by `pad`: a
    /// line of one chunk.
    Series {
        range: u32,
        bounds: [f32; 4],
        pad: f32,
    },
    /// [`Item::Series`] as an area of one chunk.
    SeriesArea {
        range: u32,
        bounds: [f32; 4],
        pad: f32,
    },
    /// A quad filling `rect`.
    Quad([f32; 4]),
    /// A quad filling `rect`, drawn in a group with the node's first row.
    QuadInGroup([f32; 4]),
    /// A line from the first two values to the last two, 2 units wide.
    Line([f32; 4]),
    /// [`Item::Line`] drawn in a group with the node's first row.
    LineInGroup([f32; 4]),
    /// `item` drawn in a group with the node's first row.
    InGroup(Glyph),
}

/// A glyph [`Item::InGroup`] draws: at `origin` in slot `slot`, giving
/// `bounds`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Glyph {
    origin: [f32; 2],
    slot: u32,
    bounds: [f32; 4],
}

/// A node that draws its items in order, and takes `reserve` as its
/// reserve at its next Build.
#[derive(Debug, Default)]
struct Given {
    items: Vec<Item>,
    reserve: Option<RecordReserve>,
}

impl Body for Given {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if let Some(reserve) = self.reserve.take() {
            cx.set_reserve(cx.node(), reserve).expect("a reserve");
        }
    }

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
                Item::Classed { x, slot, flags } => {
                    let slot = SlotRef::new(slot, 1).expect("a slot");
                    let glyph = GlyphRec::new([x, 10.0], slot, Paint::slot(1), cx.row);
                    let bounds = [x, 0.0, x + 8.0, 12.0];
                    let once = std::iter::once(glyph);
                    cx.scratch
                        .push_glyph_run(cx.row, bounds, 0.0, 1, once, flags);
                }
                Item::Series { range, bounds, pad } => {
                    let draw = SeriesDrawRec::line(range, 0, Paint::slot(1), 1.0, cx.row);
                    cx.scratch.push_series(&draw, 1, bounds, pad);
                }
                Item::SeriesArea { range, bounds, pad } => {
                    let draw = SeriesDrawRec::area(range, 0, Paint::slot(1), 0.0, cx.row);
                    cx.scratch.push_series(&draw, 1, bounds, pad);
                }
                Item::Quad(rect) => cx.fill_rect(rect, Paint::slot(2)),
                Item::QuadInGroup(rect) => {
                    let row = cx.row(0).expect("the node owns a row");
                    cx.group(row, |cx| cx.fill_rect(rect, Paint::slot(2)));
                }
                Item::Line([x0, y0, x1, y1]) => {
                    cx.draw_line([x0, y0], [x1, y1], 2.0, Paint::slot(3));
                }
                Item::LineInGroup([x0, y0, x1, y1]) => {
                    let row = cx.row(0).expect("the node owns a row");
                    cx.group(row, |cx| {
                        cx.draw_line([x0, y0], [x1, y1], 2.0, Paint::slot(3));
                    });
                }
                Item::InGroup(Glyph {
                    origin,
                    slot,
                    bounds,
                }) => {
                    let row = cx.row(0).expect("the node owns a row");
                    cx.group(row, |cx| {
                        let slot = SlotRef::new(slot, 1).expect("a slot");
                        let glyph = GlyphRec::new(origin, slot, Paint::slot(1), cx.row);
                        cx.push_given(&glyph, bounds, 0.0);
                    });
                }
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
        self.mount_rows(reserve, 0, items)
    }

    /// [`Self::mount`], the node owning `rows` rows.
    fn mount_rows(&mut self, reserve: RecordReserve, rows: u8, items: Vec<Item>) -> NodeId {
        self.mount_at(At::End, reserve, rows, items)
    }

    /// [`Self::mount_rows`], at `at` among the root's children.
    fn mount_at(&mut self, at: At, reserve: RecordReserve, rows: u8, items: Vec<Item>) -> NodeId {
        let root = self.phases.root();
        let spec = MountSpec {
            reserve,
            rows,
            ..MountSpec::new(NodeKind::new(1))
        }
        .segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        let node = self
            .phases
            .lease()
            .mount(
                Some(root),
                at,
                spec,
                Given {
                    items,
                    reserve: None,
                },
            )
            .expect("a mount");
        self.frame(false);
        node
    }

    fn edit(&mut self, node: NodeId, items: Vec<Item>) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Given>(node).expect("a body").items = items;
        lease.dirty(node, PAINT_LANE);
    }

    /// Give `node` the reserve `reserve` at its next Build.
    fn set_reserve(&mut self, node: NodeId, reserve: RecordReserve) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Given>(node).expect("a body").reserve = Some(reserve);
        lease.dirty(node, BUILD_LANE);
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
    // Each side's extreme, whichever record holds it, and the larger pad
    // first as well as second.
    let crossed = w.mount(
        RecordReserve::NONE.glyph_run(2),
        vec![
            glyph(0.0, 1, [4.0, 2.0, 16.0, 14.0], 3.0),
            glyph(8.0, 2, [0.0, -1.0, 10.0, 12.0], 1.5),
        ],
    );
    let run = w.runs(crossed)[0];
    assert_eq!(
        (run.count, run.bounds, run.pad),
        (2, [0.0, -1.0, 16.0, 14.0], 3.0)
    );
}

#[test]
fn a_glyph_run_is_slim_only_when_every_push_into_it_is() {
    // A batch with a glyph from a colour face makes the run it joins full
    // (drawn by the colour glyph pipeline), whichever comes first; a push
    // with no class (a given record) is full. The stored segment's replay
    // and a FULL publish's kept runs keep the class.
    let classed = |x, flags| Item::Classed { x, slot: 1, flags };
    let cases = [
        (
            [classed(0.0, Run::SLIM), classed(8.0, Run::SLIM)],
            Run::SLIM,
        ),
        ([classed(0.0, Run::SLIM), classed(8.0, 0)], 0),
        ([classed(0.0, 0), classed(8.0, Run::SLIM)], 0),
        ([glyph(0.0, 1, LEFT, 0.0), classed(8.0, Run::SLIM)], 0),
        ([classed(0.0, Run::SLIM), glyph(8.0, 1, RIGHT, 0.0)], 0),
    ];
    let mut w = Window::new();
    let mut nodes = Vec::new();
    for (items, flags) in cases {
        let node = w.mount(RecordReserve::NONE.glyph_run(2), items.to_vec());
        let runs = w.runs(node);
        assert_eq!(
            (runs.len(), runs[0].count, runs[0].flags),
            (1, 2, flags),
            "{items:?}"
        );
        assert_eq!(
            replayed(&mut w, node)[0].flags,
            flags,
            "replayed: {items:?}"
        );
        nodes.push((node, flags));
    }
    // A FULL publish pushes the runs it kept.
    w.frame(true);
    for (node, flags) in nodes {
        assert_eq!(w.runs(node)[0].flags, flags, "kept: {node:?}");
    }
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
fn a_series_draw_right_after_glyphs_in_their_row_opens_its_own_run() {
    let mut w = Window::new();
    let series = [0.0, 0.0, 300.0, 120.0];
    let node = w.mount(
        RecordReserve::NONE
            .glyph_run(1)
            .records(KindId::SeriesDraw, 1),
        vec![
            glyph(0.0, 1, LEFT, 0.0),
            Item::Series {
                range: 9,
                bounds: series,
                pad: 0.0,
            },
        ],
    );
    let runs = w.runs(node);
    let shape: Vec<(KindId, u32, u32, [f32; 4])> = runs
        .iter()
        .map(|run| (run.kind, run.count, run.row, run.bounds))
        .collect();
    let row = runs[0].row;
    assert_eq!(
        shape,
        [
            (KindId::Glyph, 1, row, LEFT),
            (KindId::SeriesDraw, 1, row, series)
        ]
    );
}

#[test]
fn text_a_group_s_text_and_text_are_three_runs_in_their_rows() {
    let mut w = Window::new();
    let grouped = Item::InGroup(Glyph {
        origin: [2.0, 3.0],
        slot: 4,
        bounds: [1.0, 1.0, 5.0, 6.0],
    });
    let node = w.mount_rows(
        RecordReserve::NONE.glyph_run(1).glyph_run(1).glyph_run(1),
        1,
        vec![glyph(0.0, 1, LEFT, 0.0), grouped, glyph(8.0, 2, RIGHT, 0.0)],
    );
    let own = w
        .phases
        .nodes()
        .node(node)
        .expect("mounted")
        .rows()
        .get(0)
        .expect("one row")
        .index();
    let runs = w.runs(node);
    let shape: Vec<(u32, u32, [f32; 4])> = runs
        .iter()
        .map(|run| (run.count, run.row, run.bounds))
        .collect();
    let origin = runs[0].row;
    assert_ne!(origin, own);
    assert_eq!(
        shape,
        [
            (1, origin, LEFT),
            (1, own, [1.0, 1.0, 5.0, 6.0]),
            (1, origin, RIGHT)
        ]
    );
    let stats = w.phases.paint_stats();
    assert_eq!((stats.bad_groups, stats.over_reserve), (0, 0));
}

#[test]
fn an_equal_given_run_is_cut_off_and_a_bounds_change_alone_writes() {
    let mut w = Window::new();
    let items = vec![glyph(0.0, 1, LEFT, 0.0), glyph(8.0, 2, RIGHT, 0.0)];
    let node = w.mount(RecordReserve::NONE.glyph_run(2), items.clone());
    let warm = w.phases.paint_stats();
    w.edit(node, items.clone());
    w.frame(false);
    assert!(
        Window::runs_in(&w.delta, node).is_none(),
        "an equal re-record writes nothing"
    );
    let after = w.phases.paint_stats();
    assert_eq!(after.equal, warm.equal + 1, "anchor: it re-recorded");
    assert_eq!(
        (after.scratch_grows, after.pages, after.chunk_moves),
        (warm.scratch_grows, warm.pages, warm.chunk_moves),
        "a warm re-record of given runs grows nothing"
    );
    let mut under = items.clone();
    under[0] = glyph(0.0, 1, LEFT, 0.5);
    w.edit(node, under);
    w.frame(false);
    assert!(
        Window::runs_in(&w.delta, node).is_none(),
        "a pad below the fringe is the fringe: nothing to write"
    );
    assert_eq!(w.phases.paint_stats().equal, after.equal + 1, "anchor");
    let mut wider = items.clone();
    wider[1] = glyph(8.0, 2, [8.0, 0.0, 20.0, 14.0], 0.0);
    w.edit(node, wider.clone());
    w.frame(false);
    assert_eq!(w.runs(node)[0].bounds, [0.0, 0.0, 20.0, 14.0]);
    let mut padded = wider;
    padded[0] = glyph(0.0, 1, LEFT, 2.0);
    w.edit(node, padded);
    w.frame(false);
    let run = w.runs(node)[0];
    assert_eq!(
        (run.bounds, run.pad),
        ([0.0, 0.0, 20.0, 14.0], 2.0),
        "a pad change alone writes"
    );
}

#[test]
fn a_series_draw_takes_the_given_bounds_path() {
    let mut w = Window::new();
    let bounds = [0.0, 0.0, 300.0, 120.0];
    let node = w.mount(
        RecordReserve::NONE.records(KindId::SeriesDraw, 1),
        vec![Item::Series {
            range: 9,
            bounds,
            pad: 2.5,
        }],
    );
    let runs = w.runs(node);
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (runs[0].kind, runs[0].count, runs[0].bounds, runs[0].pad),
        (KindId::SeriesDraw, 1, bounds, 2.5)
    );
    let draws = w
        .delta
        .run_records::<SeriesDrawRec>(&runs[0])
        .expect("a series run");
    assert_eq!(draws[0].range, 9);
}

/// Each series draw is a run of its own, though the two share a row and
/// a kind: a damaged frame can then trim one series to the chunks a rect
/// meets. Each run keeps its own bounds and pad.
#[test]
fn each_series_draw_is_a_run_of_its_own() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.records(KindId::SeriesDraw, 2),
        vec![
            Item::Series {
                range: 9,
                bounds: [10.0, 5.0, 300.0, 120.0],
                pad: 2.5,
            },
            Item::Series {
                range: 10,
                bounds: [0.0, 0.0, 200.0, 140.0],
                pad: 1.0,
            },
        ],
    );
    let runs = w.runs(node);
    assert_eq!(
        strip(&runs),
        [
            (KindId::SeriesDraw, 1, [10.0, 5.0, 300.0, 120.0], 2.5),
            (KindId::SeriesDraw, 1, [0.0, 0.0, 200.0, 140.0], 1.0)
        ]
    );
    let ranges: Vec<u32> = runs
        .iter()
        .flat_map(|run| {
            w.delta
                .run_records::<SeriesDrawRec>(run)
                .expect("a series run")
        })
        .map(|draw| draw.range)
        .collect();
    assert_eq!(ranges, [9, 10]);
}

/// A series run carries its records' run class, so the renderer draws a
/// line run through the line pipeline and an area run through the area
/// one: a line and an area in one row are two runs of two classes, never
/// one run of the general class.
#[test]
fn a_line_series_and_an_area_series_are_two_runs_of_their_classes() {
    let mut w = Window::new();
    let bounds = [0.0, 0.0, 300.0, 120.0];
    let node = w.mount(
        RecordReserve::NONE.records(KindId::SeriesDraw, 2),
        vec![
            Item::Series {
                range: 9,
                bounds,
                pad: 1.0,
            },
            Item::SeriesArea {
                range: 10,
                bounds,
                pad: 1.0,
            },
        ],
    );
    let runs = w.runs(node);
    let classes: Vec<(KindId, u8)> = runs.iter().map(|run| (run.kind, run.flags)).collect();
    assert_eq!(
        classes,
        [
            (KindId::SeriesDraw, Run::SERIES_LINE),
            (KindId::SeriesDraw, Run::SERIES_AREA)
        ]
    );
}

/// Each run's kind, count, bounds and pad.
fn strip(runs: &[Run]) -> Vec<(KindId, u32, [f32; 4], f32)> {
    runs.iter()
        .map(|run| (run.kind, run.count, run.bounds, run.pad))
        .collect()
}

/// The runs a FULL replay of `w`'s store writes for `node`.
fn replayed(w: &mut Window, node: NodeId) -> Vec<Run> {
    let mut replay = FrameDelta::with_capacity(CAP);
    w.phases.replay(&mut replay);
    Window::runs_in(&replay, node).expect("replayed")
}

const SERIES: [f32; 4] = [0.0, 0.0, 300.0, 120.0];

#[test]
fn the_replay_and_the_stored_segment_keep_the_bounds() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE
            .glyph_run(3)
            .records(KindId::Quad, 1)
            .records(KindId::SeriesDraw, 1),
        vec![
            glyph(0.0, 1, LEFT, 1.5),
            Item::Quad([0.0, 0.0, 4.0, 4.0]),
            glyph(8.0, 2, RIGHT, 0.0),
            Item::Series {
                range: 9,
                bounds: SERIES,
                pad: 2.5,
            },
        ],
    );
    let literal = [
        (KindId::Glyph, 1, LEFT, 1.5),
        (
            KindId::Quad,
            1,
            [0.0, 0.0, 4.0, 4.0],
            AA_PAD_PX + SNAP_PAD_PX,
        ),
        (KindId::Glyph, 1, RIGHT, AA_PAD_PX),
        (KindId::SeriesDraw, 1, SERIES, 2.5),
    ];
    let written = w.runs(node);
    assert_eq!(strip(&written), literal);
    let replayed = replayed(&mut w, node);
    assert_eq!(strip(&replayed), literal);
    let rows = |runs: &[Run]| runs.iter().map(|run| run.row).collect::<Vec<_>>();
    assert_eq!(rows(&replayed), rows(&written));
    let stored = w.phases.stored_segment(node).expect("stored");
    assert_eq!(
        stored.bounds,
        [(LEFT, 1.5), (RIGHT, AA_PAD_PX), (SERIES, 2.5)],
        "as the delta holds them"
    );
    let kinds: Vec<KindId> = stored.records.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(
        kinds,
        [
            KindId::Glyph,
            KindId::Quad,
            KindId::Glyph,
            KindId::SeriesDraw
        ]
    );
}

#[test]
fn a_reserve_holds_a_given_run_s_extra_block() {
    let mut w = Window::new();
    let before = w.phases.paint_stats();
    // Four glyphs (8 blocks) and two quads (6) in two runs: with the
    // bounds block, 17 blocks, one past the 16-block class a reserve
    // without it would take.
    let mut items: Vec<Item> = (0..4).map(|k| glyph(k as f32, k, LEFT, 0.0)).collect();
    items.extend([Item::Quad([0.0; 4]), Item::Quad([1.0; 4])]);
    w.mount(
        RecordReserve::NONE.glyph_run(4).records(KindId::Quad, 2),
        items,
    );
    let after = w.phases.paint_stats();
    assert_eq!(
        after.over_reserve, before.over_reserve,
        "within the reserve"
    );
    assert_eq!(after.chunk_moves, before.chunk_moves, "the chunk stays put");
    assert_eq!(
        after.scratch_grows,
        before.scratch_grows + 1,
        "the mount's reserve grew the scratch once, to hold all 17 blocks"
    );
}

/// A window reserves room for one `Props` ask a node, from a floor up to
/// the cap, so a Paint whose every node asks grows nothing (F-519).
#[test]
fn the_scratch_reserves_a_props_ask_a_node_up_to_the_cap() {
    assert_eq!(props_asks(0), PROPS_ASKS_MIN);
    assert_eq!(props_asks(4), PROPS_ASKS_MIN);
    assert_eq!(props_asks(64), 64);
    assert_eq!(props_asks(1 << 20), PROPS_ASKS);
    assert!(Scratch::new(64).props_asks.capacity() >= 64);
    assert!(Scratch::new(1 << 20).props_asks.capacity() >= PROPS_ASKS);
}

#[test]
fn the_scratch_counts_each_time_a_given_push_outgrows_it() {
    let row = RowIndex::new(3).expect("a row");
    let other = RowIndex::new(4).expect("a row");
    let slot = SlotRef::new(1, 1).expect("a slot");
    let glyph = |row| GlyphRec::new([0.0; 2], slot, Paint::slot(1), row);
    let mut scratch = Scratch::new(16);
    scratch.reserve(7);
    let base = scratch.grows;
    // A new run is a header, a bounds block and a glyph's two blocks. In
    // 7 blocks the first fits; a second, in another row, needs 8; each
    // glyph joining it needs 2 more: of the 14 the scratch then holds,
    // three joins fill it (10, 12, 14) and the fourth outgrows it.
    let mut grew = 0;
    let joins = [(glyph(other), 1), (glyph(other), 1), (glyph(other), 1)];
    let pushes = [(glyph(row), 0), (glyph(other), 1)]
        .into_iter()
        .chain(joins)
        .chain([(glyph(other), 2)]);
    for (record, counted) in pushes {
        let capacity = scratch.blocks.capacity();
        scratch.push_given(&record, LEFT, 0.0);
        grew += u64::from(scratch.blocks.capacity() != capacity);
        assert_eq!(scratch.grows - base, counted, "the count");
        assert_eq!(scratch.grows - base, grew, "every growth, and only those");
    }
}

#[test]
fn a_chunk_move_and_a_new_reserve_keep_a_given_run() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.glyph_run(1),
        vec![glyph(0.0, 1, LEFT, 0.0)],
    );
    let six: Vec<Item> = (0..6)
        .map(|k| {
            glyph(
                k as f32 * 8.0,
                k,
                [k as f32 * 8.0, 0.0, k as f32 * 8.0 + 8.0, 12.0],
                2.0,
            )
        })
        .collect();
    let literal = [(KindId::Glyph, 6, [0.0, 0.0, 48.0, 12.0], 2.0)];
    let before = w.phases.paint_stats();
    w.edit(node, six.clone());
    w.frame(false);
    let moved = w.phases.paint_stats();
    assert_eq!(
        moved.chunk_moves,
        before.chunk_moves + 1,
        "anchor: six glyphs outgrow the chunk"
    );
    assert_eq!(strip(&w.runs(node)), literal);
    assert_eq!(strip(&replayed(&mut w, node)), literal, "after the move");

    w.set_reserve(node, RecordReserve::NONE.glyph_run(20));
    w.frame(false);
    assert_eq!(strip(&replayed(&mut w, node)), literal, "after the reserve");
    let stored = w.phases.stored_segment(node).expect("stored");
    assert_eq!(stored.bounds, [([0.0, 0.0, 48.0, 12.0], 2.0)]);
    w.edit(node, six);
    w.frame(false);
    assert!(
        Window::runs_in(&w.delta, node).is_none(),
        "the copied chunk equals a re-record"
    );
    assert_eq!(w.phases.paint_stats().equal, moved.equal + 1);
}

/// A glyph from 0 to `width`, padded by 2.
fn wide(width: f32) -> Item {
    glyph(0.0, 1, [0.0, 0.0, width, 12.0], 2.0)
}

/// Mount a node drawing `wide(8)` ([`wide`]) at the start of the root,
/// a frame each, until a respread gives published segments new labels.
/// With `edit`, every node mounted before draws `wide(9 + k)` in loop
/// frame `k`. Returns the nodes, the last one new.
fn respread(w: &mut Window, edit: bool) -> Vec<NodeId> {
    let reserve = RecordReserve::NONE.glyph_run(1);
    let mut nodes = vec![w.mount(reserve, vec![wide(8.0)])];
    for k in 0..200 {
        if edit {
            for &node in &nodes {
                w.edit(node, vec![wide(9.0 + k as f32)]);
            }
        }
        nodes.push(w.mount_at(At::Start, reserve, 0, vec![wide(8.0)]));
        if !w.delta.rekeys().is_empty() {
            return nodes;
        }
    }
    panic!("no respread in 200 frames");
}

/// The node a rekey names.
fn rekeyed(nodes: &[NodeId], id: SegmentId) -> NodeId {
    let node = *nodes
        .iter()
        .find(|node| node.index() == id.index())
        .unwrap_or_else(|| panic!("{id:?} names a published node"));
    assert_eq!(id.generation(), node.generation());
    node
}

#[test]
fn a_respread_keeps_a_given_run_s_bounds_and_pad() {
    let mut w = Window::new();
    let nodes = respread(&mut w, false);
    let new = *nodes.last().expect("a node");
    let written: Vec<u32> = w.delta.segments().iter().map(|s| s.id.index()).collect();
    assert_eq!(written, [new.index()], "only the new node records");
    let ids: Vec<SegmentId> = w.delta.rekeys().iter().map(|rekey| rekey.id).collect();
    let literal = [(KindId::Glyph, 1, [0.0, 0.0, 8.0, 12.0], 2.0)];
    for id in ids {
        let node = rekeyed(&nodes, id);
        let stored = w.phases.stored_segment(node).expect("stored");
        assert_eq!(stored.bounds, [([0.0, 0.0, 8.0, 12.0], 2.0)], "{node:?}");
        assert_eq!(strip(&replayed(&mut w, node)), literal, "{node:?}");
    }
}

#[test]
fn a_rekeyed_given_run_re_recorded_in_its_frame_writes_its_new_bounds() {
    let mut w = Window::new();
    let nodes = respread(&mut w, true);
    let width = 9.0 + (nodes.len() - 2) as f32;
    let rekeys: Vec<(SegmentId, u64)> = w
        .delta
        .rekeys()
        .iter()
        .map(|rekey| (rekey.id, rekey.key))
        .collect();
    for (id, key) in rekeys {
        let node = rekeyed(&nodes, id);
        let label = w.phases.nodes().node(node).and_then(|node| node.label());
        assert_eq!(Some(key), label, "{node:?}: the new label");
        let write = w
            .delta
            .segments()
            .iter()
            .find(|write| write.id.index() == node.index())
            .expect("re-recorded in the rekey's frame");
        assert_eq!(write.order_key, key, "{node:?}: the write carries it");
        let run = w.runs(node)[0];
        assert_eq!((run.bounds, run.pad), ([0.0, 0.0, width, 12.0], 2.0));
    }
}

/// A new reserve set in Build sizes the chunk for a given run's extra
/// block before the Paint: four glyphs and two quads in two runs are 17
/// blocks, one past the 16-block class a reserve without it would take.
#[test]
fn a_new_reserve_holds_a_given_run_s_extra_block_at_the_class_edge() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.glyph_run(1),
        vec![glyph(0.0, 1, LEFT, 0.0)],
    );
    let mut items: Vec<Item> = (0..4).map(|k| glyph(k as f32, k, LEFT, 0.0)).collect();
    items.extend([Item::Quad([0.0; 4]), Item::Quad([1.0; 4])]);
    let before = w.phases.paint_stats();
    w.set_reserve(
        node,
        RecordReserve::NONE.glyph_run(4).records(KindId::Quad, 2),
    );
    w.edit(node, items);
    w.frame(false);
    let after = w.phases.paint_stats();
    assert_eq!(after.paints, before.paints + 1, "anchor: it painted");
    assert_eq!(
        (after.over_reserve, after.chunk_moves),
        (before.over_reserve, before.chunk_moves),
        "within the new reserve, and no move in the Paint"
    );
    assert_eq!(w.runs(node).len(), 2);
}

/// The panic message of `w`'s frame after `node` is edited to draw
/// `items`.
#[cfg(debug_assertions)]
fn panic_of(mut w: Window, node: NodeId, items: Vec<Item>) -> String {
    w.edit(node, items);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.frame(false)))
        .expect_err("the frame panics");
    unwound
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default()
}

#[cfg(debug_assertions)]
#[test]
fn inverted_bounds_are_named_at_the_paint_call() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.glyph_run(1),
        vec![glyph(0.0, 1, LEFT, 0.0)],
    );
    let message = panic_of(w, node, vec![glyph(0.0, 1, [8.0, 0.0, 0.0, 12.0], 0.0)]);
    assert!(
        message.starts_with(&format!(
            "{node:?} drew a Glyph run within [8.0, 0.0, 0.0, 12.0]"
        )) && message.contains("the bounds must be finite and ordered"),
        "{message}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn a_nan_pad_is_named_at_the_paint_call() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.glyph_run(1),
        vec![glyph(0.0, 1, LEFT, 0.0)],
    );
    let message = panic_of(w, node, vec![glyph(0.0, 1, LEFT, f32::NAN)]);
    assert!(
        message.starts_with(&format!("{node:?} drew a Glyph run within"))
            && message.contains("padded by NaN"),
        "{message}"
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn a_release_build_stores_a_nan_pad_as_the_fringe() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.glyph_run(1),
        vec![glyph(0.0, 1, LEFT, 0.0)],
    );
    let equal = w.phases.paint_stats().equal;
    w.edit(node, vec![glyph(0.0, 1, LEFT, f32::NAN)]);
    w.frame(false);
    assert!(
        Window::runs_in(&w.delta, node).is_none(),
        "a NaN pad is the fringe: nothing to write"
    );
    assert_eq!(w.phases.paint_stats().equal, equal + 1);
    let stored = w.phases.stored_segment(node).expect("stored");
    assert_eq!(stored.bounds, [(LEFT, AA_PAD_PX)]);
}

/// Two snapped quads whose union is `[x, 0, x + 10, 12]`.
fn quads(x: f32) -> Vec<Item> {
    vec![
        Item::Quad([x, 0.0, x + 4.0, 12.0]),
        Item::Quad([x + 6.0, 2.0, x + 10.0, 4.0]),
    ]
}

/// [`quads`]'s one run.
fn quads_run(x: f32) -> [(KindId, u32, [f32; 4], f32); 1] {
    [(
        KindId::Quad,
        2,
        [x, 0.0, x + 10.0, 12.0],
        AA_PAD_PX + SNAP_PAD_PX,
    )]
}

/// Runs FULL frames pushed as they were kept so far (a replay pushes
/// none).
fn kept_pushes(w: &Window) -> u64 {
    w.phases.paint_stats().kept_pushes
}

/// Runs FULL frames kept from their writes so far.
fn kept_runs(w: &Window) -> u64 {
    w.phases.paint_stats().kept_runs
}

/// A run without its offset: its kind, count, row, bounds' bits, pad's
/// bits, flags and its records' bytes.
type ExactRun = (KindId, u32, u32, [u32; 4], u32, u8, Vec<u8>);

/// `runs` without their offsets, bit for bit, with their records' bytes
/// from `delta`.
fn exact(delta: &FrameDelta, runs: &[Run]) -> Vec<ExactRun> {
    runs.iter()
        .map(|run| {
            (
                run.kind,
                run.count,
                run.row,
                run.bounds.map(f32::to_bits),
                run.pad.to_bits(),
                run.flags,
                delta.run_bytes(run).to_vec(),
            )
        })
        .collect()
}

/// [`exact`] of `node`'s write in a FULL replay of `w`'s store.
fn replayed_exact(w: &mut Window, node: NodeId) -> Vec<ExactRun> {
    let mut replay = FrameDelta::with_capacity(CAP);
    w.phases.replay(&mut replay);
    let runs = Window::runs_in(&replay, node).expect("replayed");
    exact(&replay, &runs)
}

#[test]
fn a_full_publish_keeps_runs_until_the_chunk_is_written() {
    let mut w = Window::new();
    let node = w.mount(RecordReserve::NONE.records(KindId::Quad, 2), quads(0.0));
    let (pushes, kept) = (kept_pushes(&w), kept_runs(&w));
    assert_eq!(strip(&replayed(&mut w, node)), quads_run(0.0));
    assert_eq!(kept_pushes(&w), pushes, "nothing is kept before a FULL");
    // The FULL frame writes the run, working its footprint out over its
    // records, and keeps the run.
    w.frame(true);
    assert_eq!(strip(&w.runs(node)), quads_run(0.0));
    assert_eq!(kept_runs(&w), kept + 1, "the FULL frame kept the run");
    assert_eq!(kept_pushes(&w), pushes, "from the write");
    assert_eq!(strip(&replayed(&mut w, node)), quads_run(0.0));
    assert_eq!(
        kept_pushes(&w),
        pushes,
        "a replay writes it from its records"
    );
    w.frame(true);
    assert_eq!(strip(&w.runs(node)), quads_run(0.0));
    assert_eq!(kept_pushes(&w), pushes + 1, "the next FULL pushes it");
    assert_eq!(kept_runs(&w), kept + 1, "and keeps nothing anew");
    // A write forgets them: the next FULL works the new records out.
    w.edit(node, quads(20.0));
    w.frame(false);
    assert_eq!(strip(&w.runs(node)), quads_run(20.0));
    assert_eq!(strip(&replayed(&mut w, node)), quads_run(20.0));
    w.frame(true);
    assert_eq!(strip(&w.runs(node)), quads_run(20.0));
    assert_eq!(kept_pushes(&w), pushes + 1, "the written chunk keeps none");
    assert_eq!(kept_runs(&w), kept + 2, "until this FULL");
    w.frame(true);
    assert_eq!(strip(&w.runs(node)), quads_run(20.0));
    assert_eq!(kept_pushes(&w), pushes + 2, "which keeps the new run");
    assert_eq!(strip(&replayed(&mut w, node)), quads_run(20.0));
    assert_eq!(kept_pushes(&w), pushes + 2, "a replay pushes none");
}

#[test]
fn a_chunk_moved_by_a_new_reserve_keeps_its_runs() {
    let mut w = Window::new();
    let node = w.mount(RecordReserve::NONE.records(KindId::Quad, 2), quads(0.0));
    w.frame(true);
    let kept = kept_pushes(&w);
    // Seven blocks to 193: another class, so the chunk moves.
    w.set_reserve(node, RecordReserve::NONE.records(KindId::Quad, 64));
    w.frame(false);
    assert!(
        Window::runs_in(&w.delta, node).is_none(),
        "anchor: the move writes nothing"
    );
    assert_eq!(strip(&replayed(&mut w, node)), quads_run(0.0));
    w.frame(true);
    assert_eq!(strip(&w.runs(node)), quads_run(0.0));
    assert_eq!(kept_pushes(&w), kept + 1, "the moved records keep theirs");
}

#[test]
fn kept_runs_grow_with_the_runs_and_an_unmount_frees_them() {
    let mut w = Window::new();
    let chunks = |w: &Window| w.phases.paint_stats().chunks;
    let empty = chunks(&w);
    let node = w.mount(RecordReserve::NONE.records(KindId::Quad, 2), quads(0.0));
    assert_eq!(chunks(&w), empty + 1, "anchor: its records' chunk");
    w.frame(true);
    assert_eq!(chunks(&w), empty + 2, "and its kept runs' (4 blocks)");
    // Three quad runs between glyph runs: six runs, 12 blocks kept.
    let mut items = Vec::new();
    for k in 0..3_u32 {
        items.extend(quads(k as f32 * 20.0));
        items.push(glyph(k as f32 * 20.0, k + 1, LEFT, 0.0));
    }
    w.edit(node, items);
    w.frame(false);
    let written = exact(&w.delta, &w.runs(node));
    let (pushes, kept) = (kept_pushes(&w), kept_runs(&w));
    w.frame(true);
    let kinds: Vec<_> = w.runs(node).iter().map(|run| run.kind).collect();
    assert_eq!(kinds, [KindId::Quad, KindId::Glyph].repeat(3));
    assert_eq!(kept_runs(&w), kept + 6, "each run kept, the glyph runs too");
    w.frame(true);
    assert_eq!(
        exact(&w.delta, &w.runs(node)),
        written,
        "pushed again bit for bit"
    );
    assert_eq!(kept_pushes(&w), pushes + 6, "as kept");
    assert_eq!(replayed_exact(&mut w, node), written, "the replay too");
    assert_eq!(
        chunks(&w),
        empty + 2,
        "the kept runs' chunk replaced, not added"
    );
    w.phases.lease().unmount(node).expect("an unmount");
    w.frame(false);
    assert_eq!(chunks(&w), empty, "both chunks freed");
}

#[test]
fn a_reused_index_keeps_the_runs_of_its_own_records() {
    let mut w = Window::new();
    let chunks = |w: &Window| w.phases.paint_stats().chunks;
    let empty = chunks(&w);
    let gone = w.mount(RecordReserve::NONE.records(KindId::Quad, 2), quads(0.0));
    w.frame(true);
    assert_eq!(chunks(&w), empty + 2, "anchor: records and kept runs");
    w.phases.lease().unmount(gone).expect("an unmount");
    w.frame(false);
    assert_eq!(chunks(&w), empty, "anchor: both freed");
    // A node at the freed index, then one more: the FULL keeps each one's
    // own runs, in chunks of their own (the freed one taken again).
    let node = w.mount(RecordReserve::NONE.records(KindId::Quad, 2), quads(30.0));
    assert_eq!(node.index(), gone.index(), "anchor: the index is reused");
    let other = w.mount(RecordReserve::NONE.records(KindId::Quad, 2), quads(60.0));
    let (pushes, kept) = (kept_pushes(&w), kept_runs(&w));
    w.frame(true);
    assert_eq!(strip(&w.runs(node)), quads_run(30.0));
    assert_eq!(strip(&w.runs(other)), quads_run(60.0));
    assert_eq!(kept_runs(&w), kept + 2, "each node's own run kept");
    w.frame(true);
    assert_eq!(strip(&w.runs(node)), quads_run(30.0));
    assert_eq!(strip(&w.runs(other)), quads_run(60.0));
    assert_eq!(kept_pushes(&w), pushes + 2, "both pushed as kept");
    assert_eq!(chunks(&w), empty + 4);
    for id in [node, other] {
        w.phases.lease().unmount(id).expect("an unmount");
    }
    w.frame(false);
    assert_eq!(chunks(&w), empty, "all four freed");
}

/// A stored quad run of two rows is pushed as a run a row: the FULL keeps
/// both, and the next FULL pushes both as kept, bit for bit, as the
/// replay writes them.
#[test]
fn a_quad_run_of_two_rows_keeps_a_run_a_row() {
    let mut w = Window::new();
    let items = vec![
        Item::Quad([0.0, 0.0, 4.0, 4.0]),
        Item::QuadInGroup([10.0, 0.0, 14.0, 4.0]),
    ];
    let node = w.mount_rows(RecordReserve::NONE.records(KindId::Quad, 2), 1, items);
    let (pushes, kept) = (kept_pushes(&w), kept_runs(&w));
    w.frame(true);
    let runs = exact(&w.delta, &w.runs(node));
    assert_eq!(runs.len(), 2, "anchor: pushed as a run a row: {runs:?}");
    assert_ne!(runs[0].2, runs[1].2, "anchor: two rows");
    assert_eq!(kept_runs(&w), kept + 2, "both kept");
    w.frame(true);
    assert_eq!(
        exact(&w.delta, &w.runs(node)),
        runs,
        "a FULL after it pushes the same"
    );
    assert_eq!(kept_pushes(&w), pushes + 2, "both as kept");
    assert_eq!(replayed_exact(&mut w, node), runs);
    assert_eq!(kept_pushes(&w), pushes + 2, "a replay pushes none");
}

/// A stored line run of two rows (two blocks a record, the tightest fit
/// of kept runs in a chunk's blocks) is pushed as a run a row: the FULL
/// keeps both, and the next FULL pushes both as kept, bit for bit, as
/// the replay writes them.
#[test]
fn a_line_run_of_two_rows_keeps_a_run_a_row() {
    let mut w = Window::new();
    let items = vec![
        Item::Line([0.0, 1.0, 8.0, 1.0]),
        Item::LineInGroup([0.0, 5.0, 8.0, 9.0]),
        Item::Line([2.0, 0.0, 2.0, 7.0]),
    ];
    let node = w.mount_rows(RecordReserve::NONE.records(KindId::Line, 3), 1, items);
    let (pushes, kept) = (kept_pushes(&w), kept_runs(&w));
    w.frame(true);
    let runs = exact(&w.delta, &w.runs(node));
    let shape: Vec<_> = runs.iter().map(|run| (run.0, run.1)).collect();
    assert_eq!(
        shape,
        [(KindId::Line, 1), (KindId::Line, 1), (KindId::Line, 1)],
        "anchor: one stored run, pushed as a run a row: {runs:?}"
    );
    assert_ne!(runs[0].2, runs[1].2, "anchor: two rows");
    assert_eq!(kept_runs(&w), kept + 3, "each kept");
    w.frame(true);
    assert_eq!(
        exact(&w.delta, &w.runs(node)),
        runs,
        "a FULL after it pushes the same"
    );
    assert_eq!(kept_pushes(&w), pushes + 3, "each as kept");
    assert_eq!(replayed_exact(&mut w, node), runs);
    assert_eq!(kept_pushes(&w), pushes + 3, "a replay pushes none");
}

/// Glyph runs of the node's row, a group's row and its row again: three
/// stored runs of one kind next to each other (each opens on a row
/// change), each with its header and bounds block. The FULL keeps three
/// runs, and the next FULL pushes them as kept, bit for bit, as the
/// replay writes them.
#[test]
fn glyph_runs_of_rows_in_turn_keep_a_run_each() {
    let mut w = Window::new();
    let grouped = Item::InGroup(Glyph {
        origin: [2.0, 3.0],
        slot: 4,
        bounds: [1.0, 1.0, 5.0, 6.0],
    });
    let node = w.mount_rows(
        RecordReserve::NONE.glyph_run(1).glyph_run(1).glyph_run(2),
        1,
        vec![
            glyph(0.0, 1, LEFT, 0.0),
            grouped,
            glyph(8.0, 2, RIGHT, 0.0),
            glyph(16.0, 3, RIGHT, 1.5),
        ],
    );
    let (pushes, kept) = (kept_pushes(&w), kept_runs(&w));
    w.frame(true);
    let runs = exact(&w.delta, &w.runs(node));
    let shape: Vec<_> = runs.iter().map(|run| (run.0, run.1)).collect();
    assert_eq!(
        shape,
        [(KindId::Glyph, 1), (KindId::Glyph, 1), (KindId::Glyph, 2)],
        "anchor: three glyph runs, the last of two glyphs: {runs:?}"
    );
    assert_eq!(
        runs[0].2, runs[2].2,
        "anchor: the first and last share a row"
    );
    assert_ne!(runs[0].2, runs[1].2, "anchor: the group's is another");
    assert_eq!(kept_runs(&w), kept + 3, "each kept");
    w.frame(true);
    assert_eq!(
        exact(&w.delta, &w.runs(node)),
        runs,
        "a FULL after it pushes the same"
    );
    assert_eq!(kept_pushes(&w), pushes + 3, "each as kept");
    assert_eq!(replayed_exact(&mut w, node), runs);
    assert_eq!(kept_pushes(&w), pushes + 3, "a replay pushes none");
}

/// A run of two rows pushed as a run a row, then a glyph run and a quad
/// run of one row: the FULL frame keeps all four, read in step with the
/// stored runs (each kept run's skip steps past a header, and the glyph
/// run's bounds block); the replay writes the same, and the next FULL
/// pushes the same as kept.
#[test]
fn a_run_of_two_rows_before_others_keeps_every_run() {
    let mut w = Window::new();
    let items = vec![
        Item::Quad([0.0, 0.0, 4.0, 4.0]),
        Item::QuadInGroup([10.0, 0.0, 14.0, 4.0]),
        glyph(20.0, 1, LEFT, 0.0),
        Item::Quad([30.0, 2.0, 34.0, 6.0]),
        Item::Quad([40.0, 0.0, 44.0, 8.0]),
    ];
    let node = w.mount_rows(RecordReserve::NONE.records(KindId::Quad, 4), 1, items);
    let (pushes, kept) = (kept_pushes(&w), kept_runs(&w));
    w.frame(true);
    let runs = exact(&w.delta, &w.runs(node));
    let kinds: Vec<_> = runs.iter().map(|run| run.0).collect();
    assert_eq!(
        kinds,
        [KindId::Quad, KindId::Quad, KindId::Glyph, KindId::Quad],
        "anchor: a run a row, the glyph run, the last quad run: {runs:?}"
    );
    assert_eq!(kept_runs(&w), kept + 4, "every run kept");
    assert_eq!(replayed_exact(&mut w, node), runs);
    assert_eq!(kept_pushes(&w), pushes, "a replay pushes none");
    w.frame(true);
    assert_eq!(
        exact(&w.delta, &w.runs(node)),
        runs,
        "a FULL after it pushes the same"
    );
    assert_eq!(kept_pushes(&w), pushes + 4, "as kept");
}

/// A planted `KeptRunsSpoil` (a FULL publish spoils the kept runs it is
/// about to push, so the chunk is written empty) reaches the FULL frames
/// that push kept runs alone: the FULL that writes the chunk and keeps its
/// runs is right, the next one pushes the spoiled runs, and the replay,
/// written from the records, shows it. A replay that pushed the kept runs
/// would push the spoiled ones too, and agree with the FULL.
#[cfg(feature = "mutants")]
#[test]
fn a_wrong_kept_run_shows_against_the_replay() {
    let mut w = Window::new();
    let node = w.mount(
        RecordReserve::NONE.records(KindId::Quad, 2).glyph_run(1),
        vec![Item::Quad([0.0, 0.0, 4.0, 4.0]), glyph(8.0, 1, LEFT, 0.0)],
    );
    w.phases.plant_paint(super::PaintMutant::KeptRunsSpoil);
    w.frame(true);
    let written = exact(&w.delta, &w.runs(node));
    assert_eq!(written.len(), 2, "anchor: a quad run and a glyph run");
    assert_eq!(
        replayed_exact(&mut w, node),
        written,
        "the FULL that writes the chunk is right"
    );
    w.frame(true);
    assert!(w.runs(node).is_empty(), "anchor: the spoiled runs pushed");
    assert_eq!(
        replayed_exact(&mut w, node),
        written,
        "the replay writes the chunk from its records"
    );
}
