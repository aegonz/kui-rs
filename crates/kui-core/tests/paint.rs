//! Paint to records, through a window's frames: the cutoff, roots
//! and moves, removals, keys, FULL, the palette, and records in their
//! root's units; and the test hooks (the replay, the stored segments, the
//! Paint recheck).

use kui_core::cells::Local;
use kui_core::layout::Size;
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::paint::{
    Border, CornerRadii, Dash, GradientAngle, LineCap, PaintStats, Shadow, Stroke,
};
#[cfg(feature = "mutants")]
use kui_core::phase::EdgeMutant;
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, DemandClass, Frame, MEASURE, MeasureCx, Memo, PAINT, PLACE,
    PROPS, PaintCx, Phases, PlaceCx, PropsCx, Rd, StateId, lane,
};
use kui_core::slots::At;
use kui_records::PropId;
use kui_records::{
    AA_PAD_PX, DeltaCapacity, DeltaFlags, FrameDelta, KindId, Layer, LineRec, Paint, PaletteEntry,
    QuadRec, QuadVariant, Record, RowIndex, RowKind, RowLocal, RowWrite, SNAP_PAD_PX, SegmentId,
    flags,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 64,
    edits: 64,
    ids: 256,
};
const SCALE: f32 = 2.0;
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
const PLACE_LANE: LaneBits = LaneBits::from_bits(1 << PLACE);
const BUILD_LANE: LaneBits = LaneBits::from_bits(1 << BUILD);
const MEASURE_LANE: LaneBits = LaneBits::from_bits(1 << MEASURE);
const PROPS_LANE: LaneBits = LaneBits::from_bits(1 << PROPS);

/// A node that fills `rects` with palette slot `slot` (a line too, when
/// `line`), places its children at `at`, in order, and makes `moves`,
/// `reserve` and `rows` in its next Build. With `group`, its first rect is
/// drawn in a group with that row.
#[derive(Debug, Default)]
struct Tile {
    rects: Vec<[f32; 4]>,
    slot: u16,
    line: bool,
    at: Vec<[f32; 2]>,
    moves: Vec<(NodeId, At)>,
    reserve: Option<(NodeId, RecordReserve)>,
    rows: Option<(NodeId, u8)>,
    group: Option<Group>,
    paints: u32,
}

/// The row a tile's group draws with.
#[derive(Debug, Clone, Copy)]
enum Group {
    /// Its own row 0.
    Own,
    /// Another row.
    Row(PropId),
}

impl Tile {
    fn new(rects: &[[f32; 4]], slot: u16) -> Self {
        Self {
            rects: rects.to_vec(),
            slot,
            ..Self::default()
        }
    }
}

impl Body for Tile {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        for (node, at) in self.moves.drain(..) {
            cx.move_to(node, at).expect("a move");
        }
        if let Some((node, reserve)) = self.reserve.take() {
            cx.set_reserve(node, reserve).expect("a reserve");
        }
        if let Some((node, rows)) = self.rows.take() {
            cx.set_rows(node, rows).expect("rows");
        }
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut k = 0;
        while let Some(at) = child {
            let [x, y] = self.at.get(k).copied().unwrap_or_default();
            cx.place(at, x, y);
            child = cx.next_sibling(at);
            k += 1;
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if !cx.is_recheck() {
            self.paints += 1;
        }
        let paint = Paint::slot(self.slot);
        let mut rects = self.rects.as_slice();
        if let (Some(row), [first, rest @ ..]) = (self.group, rects) {
            let row = match row {
                Group::Own => cx.row(0).expect("a row of its own"),
                Group::Row(row) => row,
            };
            cx.group(row, |cx| cx.fill_rect(*first, paint));
            rects = rest;
        }
        for &rect in rects {
            cx.fill_rect(rect, paint);
        }
        if self.line {
            cx.draw_line([0.0, 0.0], [4.0, 0.0], 1.0, Paint::slot(self.slot));
        }
    }
}

fn leaf() -> MountSpec {
    MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 4),
        ..MountSpec::new(NodeKind::new(1))
    }
    .segment(SegmentSpec::default())
}

fn root_leaf() -> MountSpec {
    leaf().segment(SegmentSpec {
        overlay: false,
        root: true,
    })
}

/// No segment: a container that paints nothing.
fn container() -> MountSpec {
    MountSpec::new(NodeKind::new(2))
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
}

impl Window {
    /// A 400 by 300 window at scale 2, its first (FULL) frame run.
    fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, Tile::default());
        phases.set_viewport(400, 300, SCALE);
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(CAP),
        };
        window.full();
        window
    }

    fn root(&self) -> NodeId {
        self.phases.root()
    }

    fn frame(&mut self) -> Frame {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta)
    }

    fn full(&mut self) -> Frame {
        self.delta.reset();
        self.phases.frame(true, &mut self.delta)
    }

    fn mount(&mut self, parent: NodeId, spec: MountSpec, body: Tile) -> NodeId {
        self.phases
            .lease()
            .mount(Some(parent), At::End, spec, body)
            .expect("a mount")
    }

    fn edit(&mut self, node: NodeId, lanes: LaneBits, edit: impl FnOnce(&mut Tile)) {
        let mut lease = self.phases.lease();
        edit(lease.body_mut::<Tile>(node).expect("a tile"));
        lease.dirty(node, lanes);
    }

    fn tile(&self, node: NodeId) -> &Tile {
        self.phases.body::<Tile>(node).expect("a tile")
    }

    fn stats(&self) -> PaintStats {
        self.phases.paint_stats()
    }

    /// The quads of the delta's write of `node`.
    fn quads(&self, node: NodeId) -> Vec<QuadRec> {
        let write = self
            .delta
            .segments()
            .iter()
            .find(|write| write.id.index() == node.index())
            .unwrap_or_else(|| panic!("{node:?} is written"));
        self.delta
            .runs_of(write)
            .iter()
            .filter_map(|run| self.delta.run_records::<QuadRec>(run))
            .flatten()
            .copied()
            .collect()
    }

    /// The lines of the delta's write of `node`.
    fn lines(&self, node: NodeId) -> Vec<LineRec> {
        let write = self
            .delta
            .segments()
            .iter()
            .find(|write| write.id.index() == node.index())
            .unwrap_or_else(|| panic!("{node:?} is written"));
        self.delta
            .runs_of(write)
            .iter()
            .filter_map(|run| self.delta.run_records::<LineRec>(run))
            .flatten()
            .copied()
            .collect()
    }

    fn written(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .delta
            .segments()
            .iter()
            .map(|write| write.id.index())
            .collect();
        ids.sort_unstable();
        ids
    }
}

fn row(node: NodeId, phases: &Phases) -> RowIndex {
    let origin = phases
        .nodes()
        .node(node)
        .and_then(|node| node.origin_row())
        .expect("a root's origin row");
    RowIndex::new(origin.index()).unwrap()
}

/// The cutoff: a Paint that records what is stored queues nothing, so the
/// frame writes and shows nothing; its control, a one-slot change, writes
/// exactly that segment.
#[test]
fn an_equal_re_record_shows_nothing_and_a_change_writes_one_segment() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 10.0, 10.0]], 1));
    let b = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 20.0, 20.0]], 2));
    assert!(w.frame().shown);
    assert_eq!(w.written(), [a.index(), b.index()]);
    let before = w.stats();
    w.edit(a, PAINT_LANE, |_| ());
    let frame = w.frame();
    assert_eq!(w.tile(a).paints, 2, "Paint ran");
    assert!(
        !frame.shown && w.delta.is_empty(),
        "{:?}",
        w.delta.segments()
    );
    assert_eq!(w.stats().writes, before.writes, "cut off: no write");
    w.edit(a, PAINT_LANE, |tile| tile.slot = 3);
    assert!(w.frame().shown);
    assert_eq!(w.written(), [a.index()], "only the changed segment");
    assert_eq!(w.stats().writes, before.writes + 1);
    assert_eq!(w.quads(a)[0].fill_paint(), Some(Paint::slot(3)));
}

/// A moved segment root costs one origin-row write and no re-record; a
/// moved non-root is re-recorded, and so is its non-root child, while the
/// root below it gets its origin row rewritten instead and its own
/// subtree keeps its records.
#[test]
fn a_moved_root_writes_its_row_and_a_moved_non_root_re_records() {
    let mut w = Window::new();
    let root = w.root();
    let parent = w.mount(root, container(), Tile::default());
    let mover = w.mount(parent, root_leaf(), Tile::new(&[[0.0, 0.0, 5.0, 5.0]], 1));
    let plain = w.mount(parent, leaf(), Tile::new(&[[0.0, 0.0, 5.0, 5.0]], 1));
    let child = w.mount(plain, leaf(), Tile::new(&[[1.0, 1.0, 2.0, 2.0]], 2));
    let inner = w.mount(plain, root_leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 3));
    w.mount(inner, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 4));
    w.frame();
    // Move the root.
    w.edit(parent, PLACE_LANE, |tile| tile.at = vec![[30.0, 40.0]]);
    let before = w.stats();
    assert!(w.frame().shown);
    assert!(
        w.delta.segments().is_empty(),
        "a root's move re-records nothing"
    );
    let rows: Vec<_> = w.delta.rows().iter().map(|write| write.id).collect();
    let mover_row = w.phases.nodes().node(mover).unwrap().origin_row().unwrap();
    assert_eq!(rows, [mover_row]);
    let local = w.delta.rows()[0].row;
    assert_eq!(local.affine[2], [30.0, 40.0]);
    assert_eq!(local.parent(), Some(row(root, &w.phases)));
    assert_eq!(local.row_kind(), Some(RowKind::Affine));
    assert_eq!(w.stats().move_rerecords, before.move_rerecords);
    assert_eq!(w.stats().origin_writes, before.origin_writes + 1);
    // Move the non-root: it and its child are re-recorded in the root's
    // units, and the root below gets a new origin row.
    w.edit(parent, PLACE_LANE, |tile| {
        tile.at = vec![[30.0, 40.0], [7.0, 9.5]];
    });
    let before = w.stats();
    assert!(w.frame().shown);
    assert_eq!(w.written(), {
        let mut ids = vec![plain.index(), child.index()];
        ids.sort_unstable();
        ids
    });
    assert_eq!(w.stats().move_rerecords, before.move_rerecords + 2);
    assert_eq!(w.quads(plain)[0].rect, [7.0, 9.5, 12.0, 14.5]);
    assert_eq!(w.quads(child)[0].rect, [8.0, 10.5, 9.0, 11.5]);
    assert_eq!(w.quads(child)[0].row(), row(root, &w.phases).get());
    let inner_row = w.phases.nodes().node(inner).unwrap().origin_row().unwrap();
    let rows: Vec<_> = w.delta.rows().iter().map(|write| write.id).collect();
    assert_eq!(rows, [inner_row], "the root below: one row write");
    assert_eq!(w.delta.rows()[0].row.affine[2], [7.0, 9.5]);
}

kui_core::state! {
    /// A level and its band: a memo that keeps its value while the level
    /// stays within a band of ten.
    struct Banded {
        level: Local<u64>,
        band: Memo<u64>,
    }
}

/// The level's band of ten.
fn band_of(rd: &Rd<'_, lane::Memo>, st: StateId<Banded>) -> u64 {
    *rd.local(&rd.state(st).level) / 10
}

/// A leaf whose Paint reads the band: a rect one wider per band.
struct BandLeaf {
    st: StateId<Banded>,
    paints: u32,
}

impl Body for BandLeaf {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if !cx.is_recheck() {
            self.paints += 1;
        }
        let band = *rd.memo(&rd.state(self.st).band);
        cx.fill_rect([0.0, 0.0, 1.0 + band as f32, 1.0], Paint::slot(1));
    }
}

/// A move re-records a non-root whose Paint is listed only to check its
/// memos: the memo's input changed in the move's frame and the memo kept
/// its value, so the check alone would skip the Paint the move needs.
#[test]
fn a_move_re_records_a_paint_listed_to_check_its_memos() {
    let mut w = Window::new();
    let root = w.root();
    let (st, reader) = {
        let mut lease = w.phases.lease();
        let st = lease.insert_state(|cx| Banded {
            level: cx.local(1),
            band: cx.memo(band_of),
        });
        let parent = lease
            .mount(Some(root), At::End, container(), Tile::default())
            .expect("a mount");
        let reader = lease
            .mount(Some(parent), At::End, leaf(), BandLeaf { st, paints: 0 })
            .expect("a mount");
        (st, reader)
    };
    w.frame();
    let paints = |w: &Window| w.phases.body::<BandLeaf>(reader).expect("a reader").paints;
    assert_eq!(paints(&w), 1);
    // The control: the level stays in its band, so the check runs no Paint.
    w.phases
        .lease()
        .update(st, |state, marks| state.level.set(marks, 2));
    assert!(!w.frame().shown);
    assert_eq!(paints(&w), 1, "the band kept its value");
    // The level stays in its band and the parent moves.
    w.phases
        .lease()
        .update(st, |state, marks| state.level.set(marks, 3));
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[7.0, 9.5]]);
    assert!(w.frame().shown);
    assert_eq!(paints(&w), 2, "the move re-records it");
    assert_eq!(w.written(), [reader.index()]);
    assert_eq!(w.quads(reader)[0].rect, [7.0, 9.5, 8.0, 10.5]);
}

/// A moved non-root walks its subtree down to the roots below it and not
/// into them, so the walk does not grow with what a root below holds; a
/// moved non-root under another that moved walks nothing more.
#[test]
fn a_move_walks_down_to_the_roots_below_once() {
    let mut w = Window::new();
    let root = w.root();
    let outer = w.mount(root, container(), Tile::default());
    let inner = w.mount(outer, container(), Tile::default());
    let below = w.mount(inner, root_leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    for _ in 0..200 {
        w.mount(below, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 2));
    }
    w.frame();
    // The outer container moves: it, the inner one and the root below.
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[3.0, 0.0]]);
    let before = w.stats();
    w.frame();
    assert_eq!(w.stats().move_walked - before.move_walked, 3);
    assert_eq!(w.stats().origin_writes - before.origin_writes, 1);
    // Both containers move: the inner one is in the outer one's walk.
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[5.0, 0.0]]);
    w.edit(outer, PLACE_LANE, |tile| tile.at = vec![[1.0, 0.0]]);
    let before = w.stats();
    w.frame();
    assert_eq!(w.stats().move_walked - before.move_walked, 3);
    assert_eq!(w.stats().origin_writes - before.origin_writes, 1);
    let row = w.delta.rows()[0].row;
    assert_eq!(
        row.affine[2],
        [6.0, 0.0],
        "both moves are in the root's row"
    );
}

/// Only a node that paints, or holds one that does, lists its move for
/// Paint. A container of plain nodes moves and walks, re-records and shows
/// nothing; a container that holds a leaf two levels down walks to it,
/// past a plain branch's subtree, and re-records it alone.
#[test]
fn a_move_walks_only_where_something_paints() {
    let mut w = Window::new();
    let root = w.root();
    let plain = w.mount(root, container(), Tile::default());
    for _ in 0..50 {
        let mid = w.mount(plain, container(), Tile::default());
        w.mount(mid, container(), Tile::default());
    }
    let holder = w.mount(root, container(), Tile::default());
    let side = w.mount(holder, container(), Tile::default());
    for _ in 0..50 {
        w.mount(side, container(), Tile::default());
    }
    let mid = w.mount(holder, container(), Tile::default());
    let painter = w.mount(mid, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    w.frame();
    // The plain container moves.
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[3.0, 0.0]]);
    let before = w.stats();
    assert!(!w.frame().shown, "a plain move draws nothing");
    assert_eq!(w.phases.moved(), [plain]);
    assert_eq!(w.stats().moves_listed, before.moves_listed, "is not listed");
    assert_eq!(
        w.stats().move_walked,
        before.move_walked,
        "and walks nothing"
    );
    assert_eq!(w.stats().move_rerecords, before.move_rerecords);
    // The holder moves: it, the container under it and the leaf, not the
    // plain branch beside them.
    w.edit(root, PLACE_LANE, |tile| {
        tile.at = vec![[3.0, 0.0], [2.0, 0.0]]
    });
    let before = w.stats();
    assert!(w.frame().shown);
    assert_eq!(w.phases.moved(), [holder]);
    assert_eq!(w.stats().moves_listed - before.moves_listed, 1);
    assert_eq!(w.stats().move_walked - before.move_walked, 3);
    assert_eq!(w.stats().move_rerecords - before.move_rerecords, 1);
    assert_eq!(w.written(), [painter.index()]);
}

/// A move is listed by what a node holds now: a painting leaf mounted
/// frames later under a settled plain branch makes the branch's move
/// listed, and the leaf re-records at its new base; a plain container
/// mounted in a slot such a branch left lists no move.
#[test]
fn a_late_painting_mount_lists_moves_above_it_and_a_reused_slot_starts_plain() {
    let mut w = Window::new();
    let root = w.root();
    let plain = w.mount(root, container(), Tile::default());
    let mid = w.mount(plain, container(), Tile::default());
    for _ in 0..3 {
        w.frame();
    }
    let late = w.mount(mid, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    w.frame();
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[3.0, 0.0]]);
    let before = w.stats();
    assert!(w.frame().shown);
    assert_eq!(w.phases.moved(), [plain]);
    assert_eq!(w.stats().moves_listed - before.moves_listed, 1, "listed");
    assert_eq!(w.stats().move_rerecords - before.move_rerecords, 1);
    assert_eq!(w.written(), [late.index()]);
    assert_eq!(w.quads(late)[0].rect, [3.0, 0.0, 4.0, 1.0]);
    // The branch goes, and a plain container takes one of its slots.
    w.phases.lease().unmount(plain).expect("an unmount");
    w.frame();
    let before = w.stats();
    let reused = w.mount(root, container(), Tile::default());
    assert!(
        [plain, mid, late]
            .iter()
            .any(|node| node.index() == reused.index()),
        "a slot the branch left is reused"
    );
    w.frame();
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[5.0, 0.0]]);
    assert!(!w.frame().shown, "a plain move draws nothing");
    assert_eq!(w.phases.moved(), [reused]);
    assert_eq!(w.stats().moves_listed, before.moves_listed, "is not listed");
}

/// A painting leaf keeps its base between Paints at one place, and the
/// base is forgotten when a node above it moves: the leaf, two plain
/// containers below the node that moves and itself untouched, re-records
/// at its new base, and the window then draws what a fresh window built
/// with the new places draws. Every kept base matches a fresh climb.
#[test]
fn a_leaf_under_a_moved_ancestor_draws_as_a_fresh_window() {
    /// The root places `a` at `at`; `a` places `b` at (3, 4) and `b` the
    /// leaf at (1.5, 2.5).
    fn build(w: &mut Window, at: [f32; 2]) -> NodeId {
        let root = w.root();
        w.edit(root, PLACE_LANE, |tile| tile.at = vec![at]);
        let a = w.mount(
            root,
            container(),
            Tile {
                at: vec![[3.0, 4.0]],
                ..Tile::default()
            },
        );
        let b = w.mount(
            a,
            container(),
            Tile {
                at: vec![[1.5, 2.5]],
                ..Tile::default()
            },
        );
        w.mount(b, leaf(), Tile::new(&[[0.0, 0.0, 2.0, 2.0]], 2))
    }
    let mut w = Window::new();
    let leaf = build(&mut w, [10.0, 20.0]);
    w.frame();
    assert_eq!(w.quads(leaf)[0].rect, [14.5, 26.5, 16.5, 28.5]);
    // A Paint at an unchanged place, for a reason of its own: the kept
    // base.
    w.edit(leaf, PAINT_LANE, |tile| tile.slot = 3);
    assert!(w.frame().shown);
    assert_eq!(w.quads(leaf)[0].rect, [14.5, 26.5, 16.5, 28.5]);
    assert_eq!(w.phases.recheck_paint(), []);
    // The top container moves; the leaf is untouched.
    let root = w.root();
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[30.5, 7.0]]);
    let paints = w.tile(leaf).paints;
    assert!(w.frame().shown);
    assert_eq!(w.tile(leaf).paints, paints + 1, "re-recorded");
    assert_eq!(w.quads(leaf)[0].rect, [35.0, 13.5, 37.0, 15.5]);
    assert_eq!(w.phases.recheck_paint(), [], "every kept base is fresh");
    let mut fresh = Window::new();
    let other = build(&mut fresh, [30.5, 7.0]);
    fresh.edit(other, PAINT_LANE, |tile| tile.slot = 3);
    fresh.frame();
    assert_eq!(drawn(&w.phases), drawn(&fresh.phases));
}

/// A child's records add the offsets of the nodes up to its root, each
/// rounded to whole device pixels and divided by the scale once.
#[test]
fn records_are_in_the_root_s_units_on_the_device_grid() {
    let mut w = Window::new();
    let root = w.root();
    let outer = w.mount(root, container(), Tile::default());
    let middle = w.mount(outer, container(), Tile::default());
    let leaf = w.mount(middle, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[10.25, 3.0]]);
    w.edit(outer, PLACE_LANE, |tile| tile.at = vec![[0.75, 0.25]]);
    w.frame();
    // Place rounds each offset to the device grid (halves at scale 2).
    let rects: Vec<_> = [outer, middle]
        .iter()
        .map(|&node| w.phases.rect(node).unwrap())
        .collect();
    let want = [
        rects.iter().map(|r| (r[0] * SCALE).round()).sum::<f32>() / SCALE,
        rects.iter().map(|r| (r[1] * SCALE).round()).sum::<f32>() / SCALE,
    ];
    let quad = w.quads(leaf)[0];
    assert_eq!([quad.rect[0], quad.rect[1]], want);
    assert_eq!(quad.row(), row(root, &w.phases).get());
}

/// Two unmounts in one frame remove both segments; a node that stops
/// drawing has its segment removed too.
#[test]
fn unmounts_and_empty_paints_remove_their_segments() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let b = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let c = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    w.frame();
    {
        let mut lease = w.phases.lease();
        lease.unmount(a).unwrap();
        lease.unmount(b).unwrap();
    }
    assert!(w.frame().shown);
    let mut removed: Vec<_> = w.delta.removed().iter().map(|id| id.index()).collect();
    removed.sort_unstable();
    assert_eq!(removed, [a.index(), b.index()]);
    w.edit(c, PAINT_LANE, |tile| tile.rects.clear());
    assert!(w.frame().shown);
    assert_eq!(w.delta.removed().len(), 1);
    assert_eq!(w.delta.removed()[0].index(), c.index());
    // Drawing again writes it anew.
    w.edit(c, PAINT_LANE, |tile| {
        tile.rects = vec![[0.0, 0.0, 2.0, 2.0]]
    });
    w.frame();
    assert_eq!(w.written(), [c.index()]);
}

/// FULL replays every recorded segment, every origin row and the palette
/// without running Paint, and marks the delta FULL.
#[test]
fn full_replays_the_store_without_paint() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let b = w.mount(root, root_leaf(), Tile::new(&[[0.0, 0.0, 2.0, 2.0]], 2));
    w.phases
        .lease()
        .set_palette(2, &[PaletteEntry { rgba: [1.0; 4] }; 3])
        .unwrap();
    w.frame();
    assert_eq!(w.delta.palette_writes().len(), 1);
    let write = w.delta.palette_writes()[0];
    assert_eq!((write.first, write.count), (2, 3), "the slots set");
    // Two sets in a frame: one write over both, from the mirror.
    {
        let mut lease = w.phases.lease();
        lease
            .set_palette(0, &[PaletteEntry { rgba: [0.5; 4] }])
            .unwrap();
        lease
            .set_palette(6, &[PaletteEntry { rgba: [0.25; 4] }])
            .unwrap();
    }
    w.frame();
    let writes: Vec<_> = w
        .delta
        .palette_writes()
        .iter()
        .map(|write| (write.first, write.count))
        .collect();
    assert_eq!(writes, [(0, 7)]);
    let entries = w.delta.palette_entries(&w.delta.palette_writes()[0]);
    assert_eq!(
        (entries[0].rgba, entries[3].rgba, entries[6].rgba),
        ([0.5; 4], [1.0; 4], [0.25; 4])
    );
    let paints = (w.tile(a).paints, w.tile(b).paints);
    let frame = w.full();
    assert!(frame.shown);
    assert!(w.delta.flags.contains(DeltaFlags::FULL));
    assert_eq!((w.tile(a).paints, w.tile(b).paints), paints, "no Paint");
    assert_eq!(w.written(), [a.index(), b.index()]);
    assert_eq!(w.quads(b)[0].rect, [0.0, 0.0, 2.0, 2.0]);
    let mut rows: Vec<_> = w
        .delta
        .rows()
        .iter()
        .map(|write| write.id.index())
        .collect();
    rows.sort_unstable();
    let mut want = vec![row(root, &w.phases).get(), row(b, &w.phases).get()];
    want.sort_unstable();
    assert_eq!(rows, want, "every origin row");
    let palette = w.delta.palette_writes()[0];
    assert_eq!((palette.first, palette.count), (0, 7), "the whole mirror");
}

/// The window's root carries the device scale; a scale change rewrites it.
#[test]
fn a_table_root_s_origin_row_carries_the_scale() {
    let mut w = Window::new();
    let root = w.root();
    let row_of_root = w.phases.nodes().node(root).unwrap().origin_row().unwrap();
    w.phases.set_viewport(400, 300, 3.0);
    w.frame();
    let write = w
        .delta
        .rows()
        .iter()
        .find(|write| write.id == row_of_root)
        .expect("the root's row is rewritten");
    assert_eq!(write.row.affine, [[3.0, 0.0], [0.0, 3.0], [0.0, 0.0]]);
    assert_eq!(write.row.parent(), None);
    // An unchanged scale writes nothing more.
    w.phases.set_viewport(400, 300, 3.0);
    w.frame();
    assert!(w.delta.rows().is_empty());
}

/// Draw-order keys are the labels: they rise along preorder, a move sends
/// a published segment's new key, and an overlay segment draws in the
/// overlay layer with the nodes below it.
#[test]
fn keys_follow_preorder_and_overlays_draw_in_their_layer() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let overlay = MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 1),
        ..MountSpec::new(NodeKind::new(3))
    }
    .segment(SegmentSpec {
        overlay: true,
        root: false,
    });
    let o = w.mount(root, overlay, Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 2));
    let under = w.mount(o, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 3));
    let b = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 4));
    w.frame();
    let key = |w: &Window, node: NodeId| {
        w.delta
            .segments()
            .iter()
            .find(|write| write.id.index() == node.index())
            .map(|write| (write.order_key, write.layer))
            .unwrap()
    };
    let keys: Vec<_> = [a, o, under, b].iter().map(|&n| key(&w, n)).collect();
    assert!(
        keys.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "{keys:?}"
    );
    assert_eq!(
        keys.iter().map(|k| k.1).collect::<Vec<_>>(),
        [Layer::Base, Layer::Overlay, Layer::Overlay, Layer::Base]
    );
    let label = |w: &Window, node| w.phases.nodes().node(node).unwrap().label().unwrap();
    assert_eq!(keys[0].0, label(&w, a));
    // Move b first: its new key goes out as an order edit, not a write.
    let before = w.stats();
    w.edit(root, BUILD_LANE, |tile| tile.moves = vec![(b, At::Start)]);
    assert!(w.frame().shown);
    assert!(w.delta.segments().is_empty(), "a move writes no records");
    let edits: Vec<_> = w
        .delta
        .order_edits()
        .iter()
        .map(|edit| (edit.id.index(), edit.key))
        .collect();
    assert_eq!(edits, [(b.index(), label(&w, b))]);
    assert!(label(&w, b) < label(&w, a));
    assert_eq!(w.stats().order_edits, before.order_edits + 1);
}

/// Records past the reserve are counted, never refused; a chunk too small
/// moves to a larger class.
#[test]
fn records_past_the_reserve_are_counted_and_kept() {
    let mut w = Window::new();
    let root = w.root();
    let rects: Vec<[f32; 4]> = (0..10)
        .map(|k| [k as f32, 0.0, k as f32 + 1.0, 1.0])
        .collect();
    let a = w.mount(root, leaf(), Tile::new(&rects, 1));
    w.frame();
    assert_eq!(w.stats().over_reserve, 1);
    assert_eq!(w.quads(a).len(), 10);
    w.edit(a, PAINT_LANE, |tile| tile.line = true);
    w.frame();
    let write = w.delta.segments()[0];
    let kinds: Vec<_> = w.delta.runs_of(&write).iter().map(|run| run.kind).collect();
    assert_eq!(kinds, [KindId::Quad, KindId::Line]);
    let lines: Vec<LineRec> = w
        .delta
        .runs_of(&write)
        .iter()
        .filter_map(|run| w.delta.run_records::<LineRec>(run))
        .flatten()
        .copied()
        .collect();
    assert_eq!(lines.len(), 1);
    // Fewer runs, then the two again: the chunk still holds the line past
    // the stored length, and the cutoff must not take it for the record.
    w.edit(a, PAINT_LANE, |tile| tile.line = false);
    w.frame();
    assert_eq!(w.written(), [a.index()]);
    w.edit(a, PAINT_LANE, |tile| tile.line = true);
    assert!(w.frame().shown, "the line is back");
    assert_eq!(w.written(), [a.index()]);
}

/// Draws quads and lines in the order given.
struct Runs(Vec<KindId>);

impl Body for Runs {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for (k, kind) in self.0.iter().enumerate() {
            let x = k as f32;
            if *kind == KindId::Quad {
                cx.fill_rect([x, 0.0, x + 1.0, 1.0], Paint::slot(1));
            } else {
                cx.draw_line([x, 0.0], [x, 1.0], 1.0, Paint::slot(1));
            }
        }
    }
}

/// A Paint within its reserve's bytes but in more runs than it declared
/// needs more header blocks than its chunk holds: it is past its reserve.
/// Its control draws the same records in the runs declared.
#[test]
fn runs_past_the_reserve_are_counted() {
    let mut w = Window::new();
    let root = w.root();
    let spec = MountSpec {
        reserve: RecordReserve::NONE
            .records(KindId::Quad, 2)
            .records(KindId::Line, 2),
        ..leaf()
    };
    let (quad, line) = (KindId::Quad, KindId::Line);
    let before = w.stats();
    let mut lease = w.phases.lease();
    lease
        .mount(
            Some(root),
            At::End,
            spec,
            Runs(vec![quad, quad, line, line]),
        )
        .expect("a mount");
    lease
        .mount(
            Some(root),
            At::End,
            spec,
            Runs(vec![quad, line, quad, line]),
        )
        .expect("a mount");
    w.frame();
    let after = w.stats();
    assert_eq!(after.writes - before.writes, 2, "both painted");
    assert_eq!(after.over_reserve - before.over_reserve, 1, "{after:?}");
}

/// Paint runs only on a node that declared a segment: one with none draws
/// nothing, so Paint has nothing to do there. Two such nodes around a
/// painting leaf are never painted, not at mount and not on a Paint mark,
/// which asks for no frame; the leaf between them draws its one quad.
#[test]
fn a_node_without_a_segment_is_never_painted() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, container(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let leaf = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 2.0, 2.0]], 1));
    let b = w.mount(root, container(), Tile::new(&[[0.0, 0.0, 3.0, 3.0]], 1));
    assert!(w.frame().shown);
    assert_eq!(w.written(), [leaf.index()], "only the leaf has a segment");
    assert_eq!(w.quads(leaf).len(), 1);
    let waits = |w: &Window| (w.phases.wants_frame(), w.phases.pending_class());
    w.edit(a, PAINT_LANE, |_| ());
    w.edit(b, PAINT_LANE, |_| ());
    assert_eq!(
        waits(&w),
        (false, DemandClass::None),
        "their Paint marks are dropped"
    );
    assert!(!w.frame().shown);
    assert_eq!([a, leaf, b].map(|node| w.tile(node).paints), [0, 1, 0]);
    // The control: the window's root declares a segment, so its mark runs
    // its Paint.
    let root_paints = w.tile(root).paints;
    w.edit(root, PAINT_LANE, |_| ());
    assert_eq!(waits(&w), (true, DemandClass::Paint));
    w.frame();
    assert_eq!(w.tile(root).paints, root_paints + 1);
}

/// What a window draws, as a replay sends it to the drawing side: each
/// segment's layer, root row and records, in draw order.
fn drawn(phases: &Phases) -> Vec<(Layer, RowIndex, Vec<u8>)> {
    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    let (mut segments, _, _) = contents(&replay);
    segments.sort_by_key(|segment| segment.1);
    segments
        .into_iter()
        .map(|(_, _, layer, row, bytes)| (layer, row, bytes))
        .collect()
}

/// A fresh window with `tiles` mounted under its root in order, one frame
/// run: what it draws.
fn fresh(tiles: Vec<(MountSpec, Tile)>) -> Vec<(Layer, RowIndex, Vec<u8>)> {
    let mut w = Window::new();
    let root = w.root();
    for (spec, tile) in tiles {
        w.mount(root, spec, tile);
    }
    w.frame();
    drawn(&w.phases)
}

/// Replace `old` by a new node of `spec` drawing `rects`, at its place.
fn remount(w: &mut Window, old: NodeId, spec: MountSpec, rects: &[[f32; 4]]) -> NodeId {
    let root = w.root();
    let at = w
        .phases
        .nodes()
        .node(old)
        .and_then(|node| node.prev_sibling())
        .map_or(At::Start, At::After);
    let mut lease = w.phases.lease();
    lease.unmount(old).expect("an unmount");
    lease
        .mount(Some(root), at, spec, Tile::new(rects, 2))
        .expect("a mount")
}

/// A segment is declared at mount and fixed there, so a node first
/// declares one after N frames only as a new node in its place (a
/// reconcile's remount at the same key does the same): the frame that
/// mounts it paints it and writes its segment, and the window then draws
/// what a fresh window built with it draws.
#[test]
fn a_node_that_first_declares_a_segment_after_frames_is_painted_that_frame() {
    let one = [[0.0, 0.0, 1.0, 1.0]];
    let two = [[0.0, 0.0, 2.0, 2.0]];
    let mut w = Window::new();
    let root = w.root();
    w.mount(root, leaf(), Tile::new(&one, 1));
    let plain = w.mount(root, container(), Tile::new(&two, 2));
    for _ in 0..3 {
        w.frame();
    }
    assert_eq!(w.tile(plain).paints, 0, "no segment, never painted");
    let painting = remount(&mut w, plain, leaf(), &two);
    assert!(w.frame().shown);
    assert_eq!(w.tile(painting).paints, 1, "painted the frame it declared");
    assert_eq!(w.written(), [painting.index()]);
    assert_eq!(w.quads(painting).len(), 1);
    assert!(
        w.delta.removed().is_empty(),
        "the plain node held no segment"
    );
    assert_eq!(
        drawn(&w.phases),
        fresh(vec![
            (leaf(), Tile::new(&one, 1)),
            (leaf(), Tile::new(&two, 2)),
        ])
    );
}

/// A node with a segment is painted the frame it mounts, measured or not:
/// a leaf mounted under a hidden container, which never measures it, is
/// painted and writes its segment, as in a window built with it.
#[test]
fn an_unmeasured_node_with_a_segment_is_painted_the_frame_it_mounts() {
    let one = [[0.0, 0.0, 1.0, 1.0]];
    let mut w = Window::new();
    let root = w.root();
    let hider = w
        .phases
        .lease()
        .mount(Some(root), At::End, container(), Hider { show: false })
        .expect("a mount");
    for _ in 0..3 {
        w.frame();
    }
    let hidden = w.mount(hider, leaf(), Tile::new(&one, 1));
    assert!(w.frame().shown);
    assert_eq!(w.phases.constraints(hidden), None, "never measured");
    assert_eq!(w.tile(hidden).paints, 1, "painted the frame it mounts");
    assert_eq!(w.written(), [hidden.index()]);
    assert_eq!(w.quads(hidden).len(), 1);
    let mut fresh = Window::new();
    let root = fresh.root();
    let hider = fresh
        .phases
        .lease()
        .mount(Some(root), At::End, container(), Hider { show: false })
        .expect("a mount");
    fresh.mount(hider, leaf(), Tile::new(&one, 1));
    fresh.frame();
    assert_eq!(drawn(&w.phases), drawn(&fresh.phases));
}

/// A node stops painting only as a new node with no segment in its place:
/// the frame that mounts it removes the old segment's records, never
/// paints the new node, and the window then draws what a fresh window
/// built with it draws.
#[test]
fn a_node_that_drops_its_segment_has_its_records_removed_that_frame() {
    let one = [[0.0, 0.0, 1.0, 1.0]];
    let two = [[0.0, 0.0, 2.0, 2.0]];
    let mut w = Window::new();
    let root = w.root();
    w.mount(root, leaf(), Tile::new(&one, 1));
    let painting = w.mount(root, leaf(), Tile::new(&two, 2));
    for _ in 0..3 {
        w.frame();
    }
    let plain = remount(&mut w, painting, container(), &two);
    assert!(w.frame().shown);
    let removed: Vec<_> = w
        .delta
        .removed()
        .iter()
        .map(|id| (id.index(), id.generation()))
        .collect();
    assert_eq!(removed, [(painting.index(), painting.generation())]);
    assert!(w.delta.segments().is_empty(), "nothing else is written");
    assert_eq!(w.tile(plain).paints, 0, "no segment, never painted");
    assert_eq!(
        drawn(&w.phases),
        fresh(vec![
            (leaf(), Tile::new(&one, 1)),
            (container(), Tile::new(&two, 2)),
        ])
    );
}

/// Offsets add in whole device pixels: at scale 1.75 three offsets of 31
/// device pixels give 93, where adding them unrounded would drift by an
/// ulp (the control below shows it does).
#[test]
fn offsets_add_in_whole_device_pixels() {
    let mut w = Window::new();
    let root = w.root();
    let scale = 1.75;
    w.phases.set_viewport(400, 300, scale);
    let step = 31.0 / scale;
    let drifted = (0..3).fold(0.0_f32, |sum, _| sum + step * scale) / scale;
    let want = 93.0 / scale;
    assert_ne!(drifted, want, "the case drifts unrounded");
    let a = w.mount(root, container(), Tile::default());
    let b = w.mount(a, container(), Tile::default());
    let leaf = w.mount(b, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let inner = w.mount(b, root_leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 2));
    for node in [root, a] {
        w.edit(node, PLACE_LANE, |tile| tile.at = vec![[step, step]]);
    }
    w.edit(b, PLACE_LANE, |tile| tile.at = vec![[step, step]; 2]);
    w.frame();
    assert_eq!(
        w.phases.rect(leaf).unwrap()[0],
        step,
        "Place kept the offset"
    );
    let quad = w.quads(leaf)[0];
    assert_eq!([quad.rect[0], quad.rect[1]], [want, want]);
    assert_ne!(quad.flags() & flags::SNAP, 0, "a filled rect snaps");
    let origin = w.phases.nodes().node(inner).unwrap().origin_row().unwrap();
    let write = w
        .delta
        .rows()
        .iter()
        .find(|write| write.id == origin)
        .unwrap();
    assert_eq!(write.row.affine[2], [want, want]);
}

/// A root inside a root: its origin row is parented to the outer root's
/// and carries its offset from it alone; a plain node of the outer root
/// draws in the outer root's units.
#[test]
fn a_root_s_row_carries_its_offset_from_the_root_above() {
    let mut w = Window::new();
    let root = w.root();
    let outer = w.mount(root, root_leaf(), Tile::default());
    let inner = w.mount(outer, root_leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let plain = w.mount(outer, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 2));
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[5.0, 6.0]]);
    w.edit(outer, PLACE_LANE, |tile| {
        tile.at = vec![[1.0, 2.0], [3.0, 4.0]];
    });
    w.frame();
    let local = |w: &Window, node: NodeId| {
        let origin = w.phases.nodes().node(node).unwrap().origin_row().unwrap();
        w.delta
            .rows()
            .iter()
            .find(|write| write.id == origin)
            .unwrap_or_else(|| panic!("{node:?}'s row is written"))
            .row
    };
    let outer_row = local(&w, outer);
    assert_eq!(outer_row.parent(), Some(row(root, &w.phases)));
    assert_eq!(outer_row.affine[2], [5.0, 6.0]);
    let inner_row = local(&w, inner);
    assert_eq!(inner_row.parent(), Some(row(outer, &w.phases)));
    assert_eq!(inner_row.affine[2], [1.0, 2.0]);
    let quad = w.quads(plain)[0];
    assert_eq!(quad.rect, [3.0, 4.0, 4.0, 5.0]);
    assert_eq!(quad.row(), row(outer, &w.phases).get());
    assert_eq!(
        w.quads(inner)[0].rect,
        [0.0, 0.0, 1.0, 1.0],
        "a root's base is 0"
    );
}

/// A move that leaves a root where it was relative to the root above
/// queues its origin row and writes nothing; its control moves the root.
#[test]
fn a_move_that_leaves_a_root_in_place_writes_nothing() {
    let mut w = Window::new();
    let root = w.root();
    let c = w.mount(root, container(), Tile::default());
    let r = w.mount(c, root_leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[10.0, 0.0]]);
    w.edit(c, PLACE_LANE, |tile| tile.at = vec![[5.0, 0.0]]);
    w.frame();
    let before = w.stats();
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[10.5, 0.0]]);
    w.edit(c, PLACE_LANE, |tile| tile.at = vec![[4.5, 0.0]]);
    let frame = w.frame();
    assert!(w.phases.moved().contains(&c) && w.phases.moved().contains(&r));
    assert!(!frame.shown && w.delta.is_empty(), "{:?}", w.delta.rows());
    assert_eq!(w.stats().origin_writes, before.origin_writes);
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[11.0, 0.0]]);
    assert!(w.frame().shown);
    let origin = w.phases.nodes().node(r).unwrap().origin_row().unwrap();
    let rows: Vec<_> = w
        .delta
        .rows()
        .iter()
        .map(|write| (write.id, write.row.affine[2]))
        .collect();
    assert_eq!(rows, [(origin, [15.5, 0.0])]);
}

/// Mount a tile at the start of the root, a frame each, until a respread
/// gives published segments new labels; with `edit`, every tile mounted
/// before is re-recorded in each of those frames. Returns the window
/// after that frame and the tiles, the last one new.
fn respread(edit: bool) -> (Window, Vec<NodeId>) {
    let mut w = Window::new();
    let root = w.root();
    let mut tiles = vec![w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1))];
    w.frame();
    for _ in 0..200 {
        if edit {
            for &tile in &tiles {
                w.edit(tile, PAINT_LANE, |tile| tile.slot += 1);
            }
        }
        let new = w
            .phases
            .lease()
            .mount(
                Some(root),
                At::Start,
                leaf(),
                Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1),
            )
            .expect("a mount");
        tiles.push(new);
        w.frame();
        if !w.delta.rekeys().is_empty() {
            return (w, tiles);
        }
    }
    panic!("no respread in 200 frames");
}

fn label(w: &Window, node: NodeId) -> u64 {
    w.phases.nodes().node(node).unwrap().label().unwrap()
}

/// A respread's new labels go out as rekeys that keep the order: each
/// names a published tile, with its new label, and nothing is re-recorded
/// but the new tile.
#[test]
fn a_respread_rekeys_published_segments_in_place() {
    let (w, tiles) = respread(false);
    let new = *tiles.last().unwrap();
    assert_eq!(w.written(), [new.index()], "only the new tile records");
    assert!(
        w.delta.order_edits().is_empty(),
        "{:?}",
        w.delta.order_edits()
    );
    for rekey in w.delta.rekeys() {
        let tile = tiles[..tiles.len() - 1]
            .iter()
            .find(|tile| tile.index() == rekey.id.index())
            .unwrap_or_else(|| panic!("{rekey:?} names a published tile"));
        assert_eq!(rekey.id.generation(), tile.generation());
        assert_eq!(rekey.key, label(&w, *tile));
    }
    assert_eq!(w.stats().rekeys, w.delta.rekeys().len() as u64);
}

/// A rekeyed segment re-recorded in the same frame: its write carries the
/// new label, and the rekey stays beside it.
#[test]
fn a_rekeyed_segment_re_recorded_in_the_same_frame_keeps_both() {
    let (w, tiles) = respread(true);
    for rekey in w.delta.rekeys() {
        let write = w
            .delta
            .segments()
            .iter()
            .find(|write| write.id == rekey.id)
            .unwrap_or_else(|| panic!("{rekey:?} is re-recorded"));
        assert_eq!(write.order_key, rekey.key);
    }
    for &tile in &tiles {
        let write = w
            .delta
            .segments()
            .iter()
            .find(|write| write.id.index() == tile.index());
        assert_eq!(write.map(|write| write.order_key), Some(label(&w, tile)));
    }
}

/// A new reserve moves the node's chunk to its class with the records in
/// it: the next equal re-record is still cut off.
#[test]
fn a_new_reserve_keeps_the_stored_records() {
    let mut w = Window::new();
    let root = w.root();
    let rects = [[0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 2.0, 2.0]];
    let a = w.mount(root, leaf(), Tile::new(&rects, 1));
    w.frame();
    for quads in [64, 0, 4] {
        let reserve = RecordReserve::NONE.records(KindId::Quad, quads);
        w.edit(root, BUILD_LANE, |tile| tile.reserve = Some((a, reserve)));
        w.frame();
        let (before, paints) = (w.stats(), w.tile(a).paints);
        w.edit(a, PAINT_LANE, |_| ());
        assert!(!w.frame().shown, "{quads} quads: the records moved with it");
        assert_eq!(w.tile(a).paints, paints + 1, "Paint ran");
        assert_eq!(w.stats().writes, before.writes, "cut off: no write");
    }
}

/// A root whose Build names a container and, nested in it, a leaf that
/// draws ten quads, and grows the leaf's reserve (from [`leaf`]'s four) to
/// them through the nested reconcile when `grow`.
struct Nester {
    grow: bool,
    leaf: Option<NodeId>,
}

impl Body for Nester {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let grow = self.grow;
        self.leaf = cx.children(|kids| {
            let item = kids
                .child_with(0, container(), (), Tile::default)
                .expect("a mount");
            let mut nested = kids.nest(item);
            let rects: Vec<[f32; 4]> = (0..10)
                .map(|k| [k as f32, 0.0, k as f32 + 1.0, 1.0])
                .collect();
            let leaf = nested
                .child_with(0, leaf(), (), || Tile::new(&rects, 1))
                .expect("a mount");
            if grow {
                let reserve = RecordReserve::NONE.records(KindId::Quad, 10);
                nested.set_reserve(leaf, reserve).expect("mounted");
            }
            Some(leaf)
        });
    }
}

/// A nested reconcile's new reserve reaches the painter before the Paint,
/// as a Build's does: the ten quads are within it, and no chunk moves on
/// the frame path. The control, the reserve left at four, is past it. In
/// both, an equal re-record is cut off.
#[test]
fn a_nested_reserve_grows_the_chunk_before_the_paint() {
    for grow in [true, false] {
        let mut phases = Phases::new(Config::default(), || {}, Nester { grow, leaf: None });
        phases.set_viewport(400, 300, SCALE);
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        let leaf = phases
            .body::<Nester>(phases.root())
            .and_then(|nester| nester.leaf)
            .expect("named");
        let stats = phases.paint_stats();
        let quads = delta
            .segments()
            .iter()
            .find(|write| write.id.index() == leaf.index())
            .map(|write| {
                delta
                    .runs_of(write)
                    .iter()
                    .map(|run| run.count)
                    .sum::<u32>()
            });
        assert_eq!(quads, Some(10), "grow {grow}");
        let past = u64::from(!grow);
        assert_eq!(
            (stats.over_reserve, stats.chunk_moves),
            (past, past),
            "grow {grow}: {stats:?}"
        );
        // An equal re-record is still cut off.
        let paints = |phases: &Phases| phases.body::<Tile>(leaf).expect("a tile").paints;
        let before = paints(&phases);
        phases.lease().dirty(leaf, PAINT_LANE);
        delta.reset();
        assert!(!phases.frame(false, &mut delta).shown, "grow {grow}");
        assert_eq!(paints(&phases), before + 1, "grow {grow}: Paint ran");
        assert_eq!(phases.paint_stats().writes, stats.writes, "grow {grow}");
    }
}

/// An unmounted node's chunk serves the next mount: churn makes no page.
#[test]
fn unmounted_chunks_are_reused() {
    let mut w = Window::new();
    let root = w.root();
    let big = MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 64),
        ..MountSpec::new(NodeKind::new(1))
    }
    .segment(SegmentSpec::default());
    let mut last = w.mount(root, big, Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    w.frame();
    let pages = w.stats().pages;
    for _ in 0..100 {
        w.phases.lease().unmount(last).unwrap();
        last = w.mount(root, big, Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
        w.frame();
    }
    assert_eq!(w.stats().pages, pages);
}

/// A slot freed and taken again in one frame: the old generation's
/// segment is removed and the new one's written.
#[test]
fn a_slot_reused_in_one_frame_removes_the_old_segment_and_writes_the_new() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    w.frame();
    let b = {
        let mut lease = w.phases.lease();
        lease.unmount(a).unwrap();
        lease
            .mount(
                Some(root),
                At::End,
                leaf(),
                Tile::new(&[[0.0, 0.0, 2.0, 2.0]], 2),
            )
            .unwrap()
    };
    assert_eq!(b.index(), a.index(), "the slot is taken again");
    w.frame();
    let removed: Vec<_> = w
        .delta
        .removed()
        .iter()
        .map(|id| (id.index(), id.generation()))
        .collect();
    assert_eq!(removed, [(a.index(), a.generation())]);
    let written: Vec<_> = w
        .delta
        .segments()
        .iter()
        .map(|write| (write.id.index(), write.id.generation()))
        .collect();
    assert_eq!(written, [(b.index(), b.generation())]);
}

/// A segment root draws a group with one of its rows: the group's records
/// carry that row, and those after it the origin row again.
#[test]
fn a_root_s_group_draws_with_its_own_row() {
    let mut w = Window::new();
    let root = w.root();
    let spec = MountSpec {
        rows: 1,
        ..root_leaf()
    };
    let tile = Tile {
        group: Some(Group::Own),
        ..Tile::new(&[[1.0, 1.0, 2.0, 2.0], [3.0, 3.0, 4.0, 4.0]], 1)
    };
    let g = w.mount(root, spec, tile);
    w.frame();
    let own = w.phases.nodes().node(g).unwrap().rows().get(0).unwrap();
    let quads = w.quads(g);
    assert_eq!(quads[0].row(), own.index());
    assert_eq!(quads[0].rect, [1.0, 1.0, 2.0, 2.0]);
    assert_eq!(
        quads[1].row(),
        row(g, &w.phases).get(),
        "the origin row again"
    );
}

/// A group on a node that is no segment root stops a debug build.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "is no segment root")]
fn a_group_off_a_root_stops_a_debug_build() {
    let mut w = Window::new();
    let root = w.root();
    let spec = MountSpec { rows: 1, ..leaf() };
    let tile = Tile {
        group: Some(Group::Own),
        ..Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1)
    };
    w.mount(root, spec, tile);
    w.frame();
}

/// A release build draws a group off a root, or with a row the node does
/// not own, as the node's other records (its base, its root's row) and
/// counts it.
#[cfg(not(debug_assertions))]
#[test]
fn a_bad_group_is_counted_and_drawn_in_place() {
    let mut w = Window::new();
    let root = w.root();
    let parent = w.mount(root, container(), Tile::default());
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[4.0, 2.0]]);
    let spec = MountSpec { rows: 1, ..leaf() };
    let tile = Tile {
        group: Some(Group::Own),
        ..Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1)
    };
    let g = w.mount(parent, spec, tile);
    let before = w.stats();
    w.frame();
    assert_eq!(w.stats().bad_groups - before.bad_groups, 1);
    let quads = w.quads(g);
    assert_eq!(quads[0].row(), row(root, &w.phases).get());
    assert_eq!(quads[0].rect, [4.0, 2.0, 5.0, 3.0]);
    // A root's group with another node's row.
    let other = w.phases.nodes().node(root).unwrap().origin_row().unwrap();
    let tile = Tile {
        group: Some(Group::Row(other)),
        ..Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1)
    };
    let spec = MountSpec {
        rows: 1,
        ..root_leaf()
    };
    let r = w.mount(root, spec, tile);
    let before = w.stats();
    w.frame();
    assert_eq!(w.stats().bad_groups - before.bad_groups, 1);
    assert_eq!(w.quads(r)[0].row(), row(r, &w.phases).get());
}

/// A group with a row the node does not own stops a debug build.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "which is not one of its rows")]
fn a_group_with_another_s_row_stops_a_debug_build() {
    let mut w = Window::new();
    let root = w.root();
    let other = w.phases.nodes().node(root).unwrap().origin_row().unwrap();
    let tile = Tile {
        group: Some(Group::Row(other)),
        ..Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1)
    };
    w.mount(
        root,
        MountSpec {
            rows: 1,
            ..root_leaf()
        },
        tile,
    );
    w.frame();
}

/// `set_rows` on a segment root: a new block for its own rows, while its
/// origin row is kept for its life, so its descendants' records, drawn
/// with that row, stay right and are not re-recorded; the root's Paint
/// runs again.
#[test]
fn set_rows_on_a_root_leaves_its_descendants_right() {
    let mut w = Window::new();
    let root = w.root();
    let spec = MountSpec {
        rows: 1,
        ..root_leaf()
    };
    let r = w.mount(root, spec, Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let child = w.mount(r, leaf(), Tile::new(&[[2.0, 2.0, 3.0, 3.0]], 2));
    w.frame();
    let origin = w.phases.nodes().node(r).unwrap().origin_row().unwrap();
    let rows = w.phases.nodes().node(r).unwrap().rows();
    let (r_paints, child_paints) = (w.tile(r).paints, w.tile(child).paints);
    w.edit(root, BUILD_LANE, |tile| tile.rows = Some((r, 3)));
    w.frame();
    let node = w.phases.nodes().node(r).unwrap();
    assert_eq!(node.origin_row(), Some(origin), "the origin row is kept");
    assert_ne!(node.rows(), rows, "a new block");
    assert_eq!(node.rows().len(), 3);
    assert_eq!(w.tile(r).paints, r_paints + 1, "the root re-paints");
    assert_eq!(w.tile(child).paints, child_paints, "its child does not");
    assert!(w.delta.rows().is_empty(), "no origin row moved");
    assert!(w.written().is_empty(), "equal records: {:?}", w.written());
    // The child's stored records still name the root's origin row.
    w.full();
    assert_eq!(w.quads(child)[0].row(), origin.index());
}

/// A delta's segment writes (id, key, layer, root row, record bytes), row
/// writes and palette writes, in order.
type Contents = (
    Vec<(SegmentId, u64, Layer, RowIndex, Vec<u8>)>,
    Vec<RowWrite>,
    Vec<(u32, Vec<PaletteEntry>)>,
);

fn contents(delta: &FrameDelta) -> Contents {
    let segments = delta
        .segments()
        .iter()
        .map(|write| {
            let bytes = delta
                .runs_of(write)
                .iter()
                .flat_map(|run| delta.run_bytes(run).to_vec())
                .collect();
            (
                write.id,
                write.order_key,
                write.layer,
                write.root_row,
                bytes,
            )
        })
        .collect();
    let palette = delta
        .palette_writes()
        .iter()
        .map(|write| (write.first, delta.palette_entries(write).to_vec()))
        .collect();
    (segments, delta.rows().to_vec(), palette)
}

/// The replay is what a FULL frame publishes, and changes nothing: no
/// stat moves and the next frame writes nothing. The stored segments are
/// what was published, keyed by the node's label; a node with no segment
/// has none, and one that stopped drawing holds no records.
#[test]
fn a_replay_is_the_full_frame_and_the_store_is_what_was_published() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let b = w.mount(root, root_leaf(), Tile::new(&[[0.0, 0.0, 2.0, 2.0]], 2));
    let c = w.mount(root, container(), Tile::default());
    let gone = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 3.0, 3.0]], 3));
    w.phases
        .lease()
        .set_palette(2, &[PaletteEntry { rgba: [1.0; 4] }; 3])
        .unwrap();
    w.frame();
    let published = w.quads(a);
    w.edit(gone, PAINT_LANE, |tile| tile.rects.clear());
    w.frame();
    let stats = w.stats();
    let mut replay = FrameDelta::with_capacity(CAP);
    w.phases.replay(&mut replay);
    assert_eq!(w.stats(), stats, "the replay moves no stat");
    assert!(replay.flags.contains(DeltaFlags::FULL));
    w.frame();
    assert!(w.delta.is_empty(), "the replay queued nothing");
    w.full();
    assert_eq!(contents(&replay), contents(&w.delta), "the FULL frame's");
    let stored = w.phases.stored_segment(a).expect("a declared a segment");
    assert!(stored.published);
    assert_eq!(stored.key, label(&w, a));
    assert_eq!(
        (stored.layer, stored.root_row),
        (Layer::Base, row(root, &w.phases))
    );
    let bytes: Vec<(KindId, Vec<u8>)> = published
        .iter()
        .map(|quad| (KindId::Quad, bytemuck::bytes_of(quad).to_vec()))
        .collect();
    assert_eq!(stored.records, bytes, "what was published");
    assert_eq!(
        w.phases.stored_segment(b).map(|b| b.root_row),
        Some(row(b, &w.phases)),
        "a root draws with its own origin row"
    );
    assert_eq!(w.phases.stored_segment(c), None, "no segment");
    let emptied = w.phases.stored_segment(gone).expect("a segment");
    assert!(!emptied.published && emptied.records.is_empty());
}

/// F-163: the recheck re-runs each painting node that waits for no Paint,
/// tells it so, and reports one whose stored records it no longer draws;
/// it skips a node marked to paint, counts no visit, moves no stat and
/// queues nothing.
#[test]
fn a_recheck_reports_a_stale_store_and_changes_nothing() {
    let mut w = Window::new();
    let root = w.root();
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let b = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 2.0, 2.0]], 2));
    w.frame();
    assert_eq!(w.phases.recheck_paint(), [], "a fresh store");
    // The control: a stale one, changed with no Paint marked.
    w.edit(a, LaneBits::NONE, |tile| tile.slot = 7);
    let (visits, stats, paints) = (w.phases.visits(), w.stats(), w.tile(a).paints);
    assert_eq!(w.phases.recheck_paint(), [a]);
    assert_eq!(w.phases.visits(), visits, "no visit counted");
    assert_eq!(w.stats(), stats, "no stat moved");
    assert_eq!(w.tile(a).paints, paints, "told it is a recheck");
    w.frame();
    assert!(w.delta.is_empty(), "nothing queued");
    // A node marked to paint is left to its Paint.
    w.edit(b, PAINT_LANE, |tile| tile.slot = 8);
    assert_eq!(w.phases.recheck_paint(), [a]);
    w.frame();
    assert_eq!(w.written(), [b.index()]);
}

/// What a FULL frame writes counts as written: a move that leaves a root
/// it wrote in place writes nothing, and an unmount removes a segment it
/// wrote.
#[test]
fn what_a_full_frame_writes_counts_as_published() {
    let mut w = Window::new();
    let root = w.root();
    let c = w.mount(root, container(), Tile::default());
    let r = w.mount(c, root_leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1));
    let a = w.mount(root, leaf(), Tile::new(&[[0.0, 0.0, 2.0, 2.0]], 2));
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[10.0, 0.0]]);
    w.edit(c, PLACE_LANE, |tile| tile.at = vec![[5.0, 0.0]]);
    w.full();
    assert_eq!(w.written(), [r.index(), a.index()]);
    w.edit(root, PLACE_LANE, |tile| tile.at = vec![[10.5, 0.0]]);
    w.edit(c, PLACE_LANE, |tile| tile.at = vec![[4.5, 0.0]]);
    let frame = w.frame();
    assert!(w.phases.moved().contains(&r));
    assert!(!frame.shown && w.delta.is_empty(), "{:?}", w.delta.rows());
    w.phases.lease().unmount(a).expect("an unmount");
    w.frame();
    assert_eq!(
        w.delta.removed(),
        [SegmentId::new(a.index(), a.generation()).unwrap()]
    );
}

/// A container that measures its children only while `show` (one it
/// stops measuring keeps its rect), and places each at (1, 1).
struct Hider {
    show: bool,
}

impl Body for Hider {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show { cx.stack() } else { Size::ZERO }
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.place(at, 1.0, 1.0);
            child = cx.next_sibling(at);
        }
    }
}

/// A scale change re-rounds what no resize reaches: a segment root kept
/// unmeasured where it was has its origin row written again, and a
/// painting node under it re-records at its new base, as a FULL frame
/// draws them.
#[test]
fn a_scale_change_re_rounds_an_unmeasured_root_and_its_records() {
    let mut w = Window::new();
    let root = w.root();
    let hider = w
        .phases
        .lease()
        .mount(Some(root), At::End, container(), Hider { show: true })
        .expect("a mount");
    let tile = Tile {
        at: vec![[1.0, 1.0]],
        ..Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1)
    };
    let kept = w.mount(hider, root_leaf(), tile);
    let under = w.mount(kept, leaf(), Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 2));
    w.frame();
    assert_eq!(w.quads(under)[0].rect, [1.0, 1.0, 2.0, 2.0]);
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Hider>(hider).expect("a hider").show = false;
        lease.dirty(hider, MEASURE_LANE);
    }
    w.frame();
    // A point is 1.5 device pixels now, so each offset of 1 rounds to 2.
    w.phases.set_viewport(400, 300, 1.5);
    w.frame();
    let at = 2.0 / 1.5;
    let origin = w.phases.nodes().node(kept).unwrap().origin_row().unwrap();
    let write = *w
        .delta
        .rows()
        .iter()
        .find(|write| write.id == origin)
        .expect("the kept root's origin row is written again");
    assert_eq!(write.row.affine[2], [at, at]);
    assert_eq!(w.quads(under)[0].rect, [at, at, at + 1.0, at + 1.0]);
    let mut replay = FrameDelta::with_capacity(CAP);
    w.phases.replay(&mut replay);
    let full = replay
        .rows()
        .iter()
        .find(|write| write.id == origin)
        .expect("a FULL frame writes it");
    assert_eq!(write.row, full.row, "what a FULL frame writes");
    assert_eq!(w.phases.recheck_paint(), [], "every store is fresh");
}

/// Work a lease leaves for publish alone asks for a frame, of the Paint
/// class: a palette write (a theme switch draws), a table root's move and
/// a table root's unmount. Once published, nothing waits.
#[test]
fn publish_work_a_lease_leaves_asks_for_a_paint_frame() {
    let mut w = Window::new();
    let root = w.root();
    let other = w
        .phases
        .lease()
        .mount(
            None,
            At::End,
            root_leaf(),
            Tile::new(&[[0.0, 0.0, 1.0, 1.0]], 1),
        )
        .expect("a table root");
    w.frame();
    let waits = |w: &Window| (w.phases.wants_frame(), w.phases.pending_class());
    assert_eq!(waits(&w), (false, DemandClass::None));
    // A palette-only change.
    w.phases
        .lease()
        .set_palette(3, &[PaletteEntry { rgba: [0.5; 4] }])
        .expect("a slot");
    assert_eq!(waits(&w), (true, DemandClass::Paint), "a palette write");
    assert!(w.frame().shown, "a palette-only change produces a frame");
    assert_eq!(w.delta.palette_writes().len(), 1);
    assert!(w.delta.segments().is_empty());
    assert_eq!(waits(&w), (false, DemandClass::None));
    // A table root's move: its new key goes out.
    w.phases
        .lease()
        .move_to(other, At::Before(root))
        .expect("a move");
    assert_eq!(waits(&w), (true, DemandClass::Paint), "a table root's move");
    assert!(w.frame().shown);
    assert!(
        w.delta
            .order_edits()
            .iter()
            .any(|edit| edit.id.index() == other.index()),
        "{:?}",
        w.delta.order_edits()
    );
    assert_eq!(waits(&w), (false, DemandClass::None));
    // A table root's unmount: its removal goes out.
    w.phases.lease().unmount(other).expect("an unmount");
    assert_eq!(
        waits(&w),
        (true, DemandClass::Paint),
        "a table root's unmount"
    );
    assert!(w.frame().shown);
    assert_eq!(
        w.delta.removed(),
        [SegmentId::new(other.index(), other.generation()).unwrap()]
    );
    assert_eq!(waits(&w), (false, DemandClass::None));
}

/// A recheck validates no memo: a reader a dropped Paint edge left
/// unmarked, whose memo is stale, is reported, and the memo is left as the
/// frame left it, so the next change flags it again (a validation in the
/// recheck left a change its upgrade walk never ran, and the next flag
/// stopped a debug build).
#[cfg(feature = "mutants")]
#[test]
fn a_recheck_reports_a_stale_memo_read_and_validates_nothing() {
    let mut w = Window::new();
    let root = w.root();
    w.phases.plant_edges(EdgeMutant::DropPaintEdge);
    let (st, reader) = {
        let mut lease = w.phases.lease();
        let st = lease.insert_state(|cx| Banded {
            level: cx.local(1),
            band: cx.memo(band_of),
        });
        let reader = lease
            .mount(Some(root), At::End, leaf(), BandLeaf { st, paints: 0 })
            .expect("a mount");
        (st, reader)
    };
    w.frame();
    assert_eq!(w.phases.recheck_paint(), []);
    // The band changes, and no mark reaches the reader.
    w.phases
        .lease()
        .update(st, |state, marks| state.level.set(marks, 15));
    w.frame();
    assert_eq!(w.phases.recheck_paint(), [reader], "a missed mark");
    w.phases
        .lease()
        .update(st, |state, marks| state.level.set(marks, 25));
    w.frame();
    assert_eq!(w.phases.recheck_paint(), [reader]);
    // A Paint marked by hand validates the memo: its value was set aside
    // again, so it computes against it.
    w.phases.lease().dirty(reader, PAINT_LANE);
    w.frame();
    assert_eq!(w.quads(reader)[0].rect, [0.0, 0.0, 3.0, 1.0], "band 2");
    assert_eq!(w.phases.recheck_paint(), []);
}

/// A child a reconcile binds to a palette slot: its Paint reads the slot
/// from its props, but a recheck draws the slot its last Paint read.
struct Slotted {
    slot: u16,
}

impl Body for Slotted {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if !cx.is_recheck() {
            self.slot = *rd.props::<u16>();
        }
        cx.fill_rect([0.0, 0.0, 1.0, 1.0], Paint::slot(self.slot));
    }
}

/// A node whose Build reconciles one [`Slotted`] child, bound to `slot`.
struct OneChild {
    slot: u16,
    child: Option<NodeId>,
}

impl Body for OneChild {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let slot = self.slot;
        self.child = cx.children(|kids| {
            kids.child_with(0, leaf(), slot, || Slotted { slot: 0 })
                .ok()
        });
    }
}

/// A recheck leaves a bound child's props mask as its Paint left it: a
/// recheck that reads no props does not stop a rebind from re-running the
/// Paint that does.
#[test]
fn a_recheck_keeps_the_props_mask() {
    let mut w = Window::new();
    let root = w.root();
    let list = w
        .phases
        .lease()
        .mount(
            Some(root),
            At::End,
            container(),
            OneChild {
                slot: 1,
                child: None,
            },
        )
        .expect("a mount");
    w.frame();
    let child = w.phases.body::<OneChild>(list).unwrap().child.unwrap();
    assert_eq!(w.phases.recheck_paint(), []);
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<OneChild>(list).expect("a list").slot = 2;
        lease.dirty(list, BUILD_LANE);
    }
    w.frame();
    assert_eq!(w.written(), [child.index()], "the rebind re-ran its Paint");
    assert_eq!(w.phases.body::<Slotted>(child).unwrap().slot, 2);
}

/// A body that fills one rounded rect.
struct Rounded;

impl Body for Rounded {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let radii = CornerRadii {
            top_left: 1.0,
            top_right: 2.0,
            bottom_right: 3.0,
            bottom_left: 0.5,
        };
        cx.fill_rrect([1.0, 2.0, 5.0, 6.0], radii, Paint::slot(4));
    }
}

/// A rounded fill is offset by the node's base and carries its radii, and
/// snaps its edges as a plain fill does.
#[test]
fn a_rounded_fill_carries_its_radii_at_its_base() {
    let mut w = Window::new();
    let root = w.root();
    let parent = w.mount(
        root,
        container(),
        Tile {
            at: vec![[3.0, 4.0]],
            ..Tile::default()
        },
    );
    let node = w
        .phases
        .lease()
        .mount(Some(parent), At::End, leaf(), Rounded)
        .expect("a mount");
    w.frame();
    let want = QuadRec::new([4.0, 6.0, 8.0, 10.0], Paint::slot(4), row(root, &w.phases))
        .with_radii([1.0, 2.0, 3.0, 0.5])
        .with_common_flags(flags::SNAP);
    assert_eq!(w.quads(node), [want]);
}

/// What [`Shaped`] draws.
const FACE: [f32; 4] = [1.0, 2.0, 41.0, 22.0];
const RADIUS: f32 = 6.0;
const CORNERS: CornerRadii = CornerRadii::all(RADIUS);
/// [`CORNERS`] as a record carries them.
const RADII: [f32; 4] = [RADIUS; 4];
const RIM: Border = Border {
    paint: Paint::slot(7),
    width: 1.0,
};
const DROP: Shadow = Shadow::new(Paint::slot(8), [4.0, 5.0], 6.0, -1.0);

/// A focus ring, 2 pt wide. Soft Rubber's standalone ring sits 2 pt
/// outside its control: [`FACE`] grown by 4 (gap plus width) at radius
/// 6 + 4, its inner edge at radius 6 + 2.
const RING: Border = Border {
    paint: Paint::slot(9),
    width: 2.0,
};

/// A body that draws with every shaped verb, in this order: its drop
/// shadow, a bordered face, the face with a zero, a negative and a NaN
/// border, a soft fill, its focus ring (and rings of width 0, -1 and NaN,
/// which record nothing), a line and a hairline.
struct Shaped {
    drop: Shadow,
    ring: Border,
}

impl Shaped {
    const fn new() -> Self {
        Self {
            drop: DROP,
            ring: RING,
        }
    }
}

impl Body for Shaped {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.outer_shadow(FACE, CORNERS, self.drop);
        cx.fill_rrect_bordered(FACE, CORNERS, Paint::slot(4), RIM);
        for width in [0.0, -1.0, f32::NAN] {
            let border = Border { width, ..RIM };
            cx.fill_rrect_bordered(FACE, CORNERS, Paint::slot(4), border);
        }
        cx.fill_rrect_soft(FACE, CORNERS, Paint::slot(5));
        let [x0, y0, x1, y1] = FACE;
        let ring = [x0 - 4.0, y0 - 4.0, x1 + 4.0, y1 + 4.0];
        let radii = CornerRadii::all(RADIUS + 4.0);
        cx.stroke_rrect(ring, radii, self.ring);
        for width in [0.0, -1.0, f32::NAN] {
            cx.stroke_rrect(ring, radii, Border { width, ..self.ring });
        }
        cx.draw_line([0.0, 21.5], [40.0, 21.5], 2.0, Paint::slot(6));
        cx.draw_hairline([0.0, 0.0], [0.0, 20.0], Paint::slot(6));
    }
}

/// Each shaped verb's record, at the node's base (3, 4): the shadow is the
/// face moved by its offset, with its sigma and spread and no snap; the
/// bordered face snaps and carries its border, and a border not above 0
/// (NaN too) leaves the plain rounded fill; the soft fill does not snap;
/// the focus ring is one snapped record, a clear fill with only its
/// border, and a ring not above 0 (NaN too) records nothing; lines snap,
/// and the hairline is one device pixel at any scale. An equal re-record
/// shows nothing, and a changed shadow or ring shows.
#[test]
fn the_shaped_verbs_record_at_the_node_s_base() {
    let mut w = Window::new();
    let root = w.root();
    let parent = w.mount(
        root,
        container(),
        Tile {
            at: vec![[3.0, 4.0]],
            ..Tile::default()
        },
    );
    let spec = MountSpec {
        reserve: RecordReserve::NONE
            .records(KindId::Quad, 7)
            .records(KindId::Line, 2),
        ..leaf()
    };
    let before = w.stats();
    let node = w
        .phases
        .lease()
        .mount(Some(parent), At::End, spec, Shaped::new())
        .expect("a mount");
    w.frame();
    let row = row(root, &w.phases);
    let face = [4.0, 6.0, 44.0, 26.0];
    let plain = QuadRec::new(face, Paint::slot(4), row)
        .with_radii(RADII)
        .with_common_flags(flags::SNAP);
    let shadow =
        QuadRec::shadow([8.0, 11.0, 48.0, 31.0], Paint::slot(8), 6.0, -1.0, row).with_radii(RADII);
    assert_eq!(shadow.variant(), Some(QuadVariant::Shadow));
    let soft = QuadRec::new(face, Paint::slot(5), row).with_radii(RADII);
    let ring = QuadRec::new([0.0, 2.0, 48.0, 30.0], Paint::CLEAR, row)
        .with_radii([10.0; 4])
        .with_common_flags(flags::SNAP)
        .with_border(Paint::slot(9), 2.0);
    let quads = w.quads(node);
    assert_eq!(
        quads,
        [
            shadow,
            plain.with_border(Paint::slot(7), 1.0),
            plain,
            plain,
            plain,
            soft,
            ring
        ]
    );
    assert_eq!(
        quads[6].fill_paint(),
        Some(Paint::Palette { slot: 0, alpha: 0 }),
        "the ring's fill is clear: it draws only its border"
    );

    let line = LineRec::new([3.0, 25.5], [43.0, 25.5], 2.0, Paint::slot(6), row)
        .with_common_flags(flags::SNAP);
    let hairline = LineRec::new([3.0, 4.0], [3.0, 24.0], 1.0, Paint::slot(6), row)
        .with_common_flags(flags::SNAP | flags::PIXEL_FIXED);
    assert_eq!(w.lines(node), [line, hairline]);
    let after = w.stats();
    assert_eq!(
        (after.over_reserve, after.chunk_moves),
        (before.over_reserve, before.chunk_moves),
        "one record per call, within the reserve"
    );
    // The cutoff holds: an equal re-record shows nothing.
    w.phases.lease().dirty(node, PAINT_LANE);
    assert!(!w.frame().shown, "an equal re-record");
    assert_eq!(w.stats().writes, after.writes, "cut off: no write");
    // And it passes a change: a softer shadow, then a wider ring.
    {
        let mut lease = w.phases.lease();
        let drop = &mut lease.body_mut::<Shaped>(node).expect("shaped").drop;
        *drop = Shadow::new(drop.paint, drop.shape.offset(), 5.0, drop.shape.spread());
        lease.dirty(node, PAINT_LANE);
    }
    assert!(w.frame().shown, "a changed shadow");
    let softer =
        QuadRec::shadow([8.0, 11.0, 48.0, 31.0], Paint::slot(8), 5.0, -1.0, row).with_radii(RADII);
    assert_eq!(w.quads(node)[0], softer);
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Shaped>(node).expect("shaped").ring.width = 3.0;
        lease.dirty(node, PAINT_LANE);
    }
    assert!(w.frame().shown, "a changed ring");
    assert_eq!(w.quads(node)[6], ring.with_border(Paint::slot(9), 3.0));
}

/// A body that strokes five lines (1.13 D-line): `stroke_line`'s plain
/// stroke, then one with each cap, built-in dash and snap choice.
struct Stroked;

/// The strokes [`Stroked`] draws, in its order.
const STROKES: [([f32; 2], [f32; 2], Stroke); 5] = [
    ([0.0, 21.5], [40.0, 21.5], Stroke::new(2.0)),
    (
        [0.0, 0.0],
        [30.0, 10.0],
        Stroke::new(2.0).cap(LineCap::Round).unsnapped(),
    ),
    (
        [0.0, 5.0],
        [30.0, 5.0],
        Stroke::new(1.5).cap(LineCap::Square).dash(Dash::DASHED),
    ),
    (
        [2.0, 0.0],
        [2.0, 18.0],
        Stroke::new(1.0).dash(Dash::DOTTED).unsnapped(),
    ),
    (
        [0.0, 12.0],
        [36.0, 13.0],
        Stroke::new(3.0).cap(LineCap::Round).dash(Dash::DASH_DOT),
    ),
];

impl Body for Stroked {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for (a, b, stroke) in STROKES {
            cx.stroke_line(a, b, stroke, Paint::slot(6));
        }
    }
}

/// `stroke_line` records one line each, at the node's base (3, 4): the
/// plain stroke is `draw_line`'s record; a cap, a built-in dash and no
/// snap each set their own bits, and nothing else.
#[test]
fn stroke_line_records_its_caps_dashes_and_snap() {
    let mut w = Window::new();
    let root = w.root();
    let parent = w.mount(
        root,
        container(),
        Tile {
            at: vec![[3.0, 4.0]],
            ..Tile::default()
        },
    );
    let spec = MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Line, STROKES.len() as u32),
        ..leaf()
    };
    let node = w
        .phases
        .lease()
        .mount(Some(parent), At::End, spec, Stroked)
        .expect("a mount");
    w.frame();
    let row = row(root, &w.phases);
    let at = |a: [f32; 2]| [a[0] + 3.0, a[1] + 4.0];
    let line = |(a, b, width): ([f32; 2], [f32; 2], f32)| {
        LineRec::new(at(a), at(b), width, Paint::slot(6), row)
    };
    let snap = flags::SNAP;
    let want = [
        line(([0.0, 21.5], [40.0, 21.5], 2.0)).with_common_flags(snap),
        line(([0.0, 0.0], [30.0, 10.0], 2.0)).with_cap(LineCap::Round),
        line(([0.0, 5.0], [30.0, 5.0], 1.5))
            .with_cap(LineCap::Square)
            .with_dash(1)
            .with_common_flags(snap),
        line(([2.0, 0.0], [2.0, 18.0], 1.0)).with_dash(2),
        line(([0.0, 12.0], [36.0, 13.0], 3.0))
            .with_cap(LineCap::Round)
            .with_dash(3)
            .with_common_flags(snap),
    ];
    let lines = w.lines(node);
    assert_eq!(lines, want);
    let caps: Vec<_> = lines.iter().map(|line| (line.cap(), line.dash())).collect();
    assert_eq!(
        caps,
        [
            (Some(LineCap::Butt), 0),
            (Some(LineCap::Round), 0),
            (Some(LineCap::Square), 1),
            (Some(LineCap::Butt), 2),
            (Some(LineCap::Round), 3),
        ]
    );
    assert_eq!(
        Dash::DASH_DOT.entry(),
        kui_records::DashEntry::DASH_DOT,
        "a dash's id is its built-in entry's"
    );
    assert_eq!(Dash::default(), Dash::SOLID);
}

/// A sigma not above 0, NaN included, records 0: a hard edge, not the
/// blur a negative sigma's magnitude would give in the renderer. Each
/// such sigma records the same bits, so after the first the cutoff shows
/// nothing.
#[test]
fn a_shadow_s_sigma_not_above_zero_records_a_hard_edge() {
    let mut w = Window::new();
    let root = w.root();
    let node = w
        .phases
        .lease()
        .mount(Some(root), At::End, leaf(), Shaped::new())
        .expect("a mount");
    w.frame();
    let row = row(root, &w.phases);
    let hard =
        QuadRec::shadow([5.0, 7.0, 45.0, 27.0], Paint::slot(8), 0.0, -1.0, row).with_radii(RADII);
    for (n, sigma) in [-2.0, -0.0, f32::NAN, 0.0].into_iter().enumerate() {
        let writes = w.stats().writes;
        {
            let mut lease = w.phases.lease();
            let drop = &mut lease.body_mut::<Shaped>(node).expect("shaped").drop;
            *drop = Shadow::new(drop.paint, drop.shape.offset(), sigma, drop.shape.spread());
            lease.dirty(node, PAINT_LANE);
        }
        if n == 0 {
            assert!(w.frame().shown, "sigma {sigma}");
            assert_eq!(w.quads(node)[0], hard, "sigma {sigma}");
        } else {
            assert!(!w.frame().shown, "sigma {sigma} records the same hard edge");
            assert_eq!(w.stats().writes, writes, "sigma {sigma}: cut off");
        }
    }
}

/// A Smoked key's mold at its largest (Soft Rubber §3): ten quads, every
/// state's records, then a rounded fill with zero radii and a plain fill
/// of the same rect.
struct Mold;

impl Body for Mold {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for offset in [[4.0, 5.0], [-2.0, -2.0], [0.0, 0.0]] {
            cx.outer_shadow(FACE, CORNERS, Shadow::new(DROP.paint, offset, 6.0, -1.0));
        }
        cx.fill_rrect_bordered(FACE, CORNERS, Paint::slot(4), RIM);
        for slot in 1..=3 {
            cx.fill_rrect(FACE, CORNERS, Paint::slot(slot));
        }
        for slot in 1..=2 {
            cx.fill_rrect_soft(FACE, CORNERS, Paint::slot(slot));
        }
        cx.stroke_rrect(FACE, CORNERS, RING);
        cx.fill_rrect(FACE, CornerRadii::ZERO, Paint::slot(4));
        cx.fill_rect(FACE, Paint::slot(4));
    }
}

/// A mold that reserves its ten quads (and the two after them) draws them
/// within its reserve, moving no chunk; with zero radii, `fill_rrect`'s
/// record is `fill_rect`'s, so a square face keeps the exact path.
#[test]
fn a_mold_s_ten_quads_fit_its_reserve() {
    let mut w = Window::new();
    let root = w.root();
    let spec = MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 12),
        ..leaf()
    };
    let before = w.stats();
    let node = w
        .phases
        .lease()
        .mount(Some(root), At::End, spec, Mold)
        .expect("a mount");
    w.frame();
    let after = w.stats();
    let quads = w.quads(node);
    assert_eq!(quads.len(), 12);
    assert_eq!(
        (after.over_reserve, after.chunk_moves),
        (before.over_reserve, before.chunk_moves)
    );
    assert_eq!(quads[10], quads[11], "zero radii: fill_rect's record");
}

/// A shadow's footprint is its moved box grown by its spread and three
/// sigma: the quad run's bounds are that box, which holds every face. The
/// run's pad is the largest of its records', the snapped faces'.
#[test]
fn a_shadow_s_footprint_reaches_past_its_moved_box() {
    let mut w = Window::new();
    let root = w.root();
    let node = w
        .phases
        .lease()
        .mount(Some(root), At::End, leaf(), Shaped::new())
        .expect("a mount");
    w.frame();
    let write = w
        .delta
        .segments()
        .iter()
        .find(|write| write.id.index() == node.index())
        .copied()
        .expect("written");
    let runs = w.delta.runs_of(&write).to_vec();
    // The shadow and the faces are one quad run. The shadow reaches
    // 3 * 6 - 1 = 17 past the face moved by (4, 5), past every face.
    let quads = runs
        .iter()
        .find(|run| run.kind == KindId::Quad)
        .expect("a quad run");
    let reach = 17.0;
    assert_eq!(
        quads.bounds,
        [5.0 - reach, 7.0 - reach, 45.0 + reach, 27.0 + reach]
    );
    assert_eq!(quads.pad, AA_PAD_PX + SNAP_PAD_PX, "the snapped faces' pad");
}

/// A body that draws with its one function.
struct Draws(fn(&mut PaintCx<'_>));

impl Body for Draws {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        (self.0)(cx);
    }
}

/// Each shaped verb alone pads its run as it snaps: an unsnapped shadow or
/// soft fill by the fringe alone, a snapped fill, bordered fill, ring or
/// line by the fringe and the half pixel its edge can move, and a
/// hairline, whose bounds are its ends, by those and its half device pixel
/// of width. The root, a default [`Tile`], places no child, so each leaf's
/// base is (0, 0).
#[test]
fn each_shaped_verb_alone_pads_its_run_as_it_snaps() {
    type Case = (fn(&mut PaintCx<'_>), KindId, [f32; 4], f32);
    let snapped = AA_PAD_PX + SNAP_PAD_PX;
    // A square cap reaches the half width's diagonal past each end.
    let corner = std::f32::consts::SQRT_2;
    let cases: [Case; 10] = [
        (
            |cx| cx.outer_shadow(FACE, CORNERS, DROP),
            KindId::Quad,
            [-12.0, -10.0, 62.0, 44.0],
            AA_PAD_PX,
        ),
        (
            |cx| cx.fill_rrect_soft(FACE, CORNERS, Paint::slot(5)),
            KindId::Quad,
            FACE,
            AA_PAD_PX,
        ),
        (
            |cx| cx.fill_rrect(FACE, CORNERS, Paint::slot(4)),
            KindId::Quad,
            FACE,
            snapped,
        ),
        (
            |cx| cx.fill_rrect_bordered(FACE, CORNERS, Paint::slot(4), RIM),
            KindId::Quad,
            FACE,
            snapped,
        ),
        (
            |cx| cx.stroke_rrect(FACE, CORNERS, RING),
            KindId::Quad,
            FACE,
            snapped,
        ),
        (
            |cx| cx.draw_line([0.0, 21.5], [40.0, 21.5], 2.0, Paint::slot(6)),
            KindId::Line,
            [-1.0, 20.5, 41.0, 22.5],
            snapped,
        ),
        (
            |cx| cx.draw_hairline([0.0, 0.0], [0.0, 20.0], Paint::slot(6)),
            KindId::Line,
            [0.0, 0.0, 0.0, 20.0],
            snapped + 0.5,
        ),
        (
            |cx| {
                let stroke = Stroke::new(2.0).cap(LineCap::Round).dash(Dash::DOTTED);
                cx.stroke_line([0.0, 21.5], [40.0, 21.5], stroke, Paint::slot(6));
            },
            KindId::Line,
            [-1.0, 20.5, 41.0, 22.5],
            snapped,
        ),
        (
            |cx| {
                let stroke = Stroke::new(2.0).cap(LineCap::Square).unsnapped();
                cx.stroke_line([0.0, 0.0], [30.0, 10.0], stroke, Paint::slot(6));
            },
            KindId::Line,
            [-corner, -corner, 30.0 + corner, 10.0 + corner],
            AA_PAD_PX,
        ),
        // Snapped and square-capped: the caps' reach and the snap's pad.
        (
            |cx| {
                let stroke = Stroke::new(2.0).cap(LineCap::Square);
                cx.stroke_line([0.0, 21.5], [40.0, 21.5], stroke, Paint::slot(6));
            },
            KindId::Line,
            [-corner, 21.5 - corner, 40.0 + corner, 21.5 + corner],
            snapped,
        ),
    ];
    let mut w = Window::new();
    let root = w.root();
    let nodes: Vec<NodeId> = cases
        .iter()
        .map(|&(draw, ..)| {
            w.phases
                .lease()
                .mount(Some(root), At::End, leaf(), Draws(draw))
                .expect("a mount")
        })
        .collect();
    w.frame();
    for (node, (_, kind, bounds, pad)) in nodes.into_iter().zip(cases) {
        let write = w
            .delta
            .segments()
            .iter()
            .find(|write| write.id.index() == node.index())
            .copied()
            .expect("written");
        let runs: Vec<_> = w
            .delta
            .runs_of(&write)
            .iter()
            .map(|run| (run.kind, run.bounds, run.pad))
            .collect();
        assert_eq!(runs, [(kind, bounds, pad)], "{kind:?} at {bounds:?}");
    }
}

/// A body whose Props sees its own row 0 and its origin row, and writes
/// that row parented to the origin row.
#[derive(Default)]
struct Grouped {
    seen: Option<(Option<PropId>, Option<PropId>)>,
}

impl Body for Grouped {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.seen = Some((cx.row(0), cx.origin_row()));
        if let (Some(own), Some(origin)) = (cx.row(0), cx.origin_row()) {
            let parent = RowIndex::new(origin.index()).unwrap();
            let row = RowLocal::new(Some(parent), RowKind::Affine).with_translation(1.0, 0.0);
            cx.delta().write_row(own, row);
        }
    }
}

/// Props sees a node's own rows and, on a segment root, its origin row,
/// which a group row is parented to; a node that is no root has none.
#[test]
fn props_sees_its_rows_and_a_root_s_origin_row() {
    let mut w = Window::new();
    let root = w.root();
    let mount = |w: &mut Window, spec: MountSpec| {
        w.phases
            .lease()
            .mount(
                Some(root),
                At::End,
                MountSpec { rows: 1, ..spec },
                Grouped::default(),
            )
            .expect("a mount")
    };
    let a_root = mount(&mut w, root_leaf());
    let not_root = mount(&mut w, leaf());
    {
        let mut lease = w.phases.lease();
        lease.dirty(a_root, PROPS_LANE);
        lease.dirty(not_root, PROPS_LANE);
    }
    w.frame();
    let seen = |w: &Window, node| w.phases.body::<Grouped>(node).expect("a body").seen;
    let rows = |w: &Window, node| w.phases.nodes().node(node).unwrap().rows().get(0);
    let origin = w.phases.nodes().node(a_root).unwrap().origin_row();
    assert!(origin.is_some());
    assert_eq!(seen(&w, a_root), Some((rows(&w, a_root), origin)));
    assert_eq!(seen(&w, not_root), Some((rows(&w, not_root), None)));
    let own = rows(&w, a_root).unwrap();
    let write = w
        .delta
        .rows()
        .iter()
        .find(|write| write.id == own)
        .expect("the group row is written");
    assert_eq!(
        write.row.parent(),
        RowIndex::new(origin.unwrap().index()).ok(),
        "parented to the origin row"
    );
}

/// A frame in which only Props ran, with nothing waiting to publish, is
/// shown when Props wrote a row and not when it wrote nothing.
#[test]
fn a_props_only_frame_is_shown_when_it_writes() {
    let mut w = Window::new();
    let root = w.root();
    let mount = |w: &mut Window, spec: MountSpec| {
        w.phases
            .lease()
            .mount(
                Some(root),
                At::End,
                MountSpec { rows: 1, ..spec },
                Grouped::default(),
            )
            .expect("a mount")
    };
    let writes = mount(&mut w, root_leaf());
    let silent = mount(&mut w, leaf());
    w.frame();
    let props = |w: &mut Window, node| {
        let mut lease = w.phases.lease();
        lease.body_mut::<Grouped>(node).expect("a body").seen = None;
        lease.dirty(node, PROPS_LANE);
    };
    let ran = |w: &Window, node| {
        w.phases
            .body::<Grouped>(node)
            .expect("a body")
            .seen
            .is_some()
    };
    props(&mut w, silent);
    assert!(!w.frame().shown, "Props wrote nothing");
    assert!(ran(&w, silent));
    props(&mut w, writes);
    assert!(w.frame().shown, "Props wrote a row");
    assert!(ran(&w, writes));
    assert_eq!(w.delta.rows().len(), 1);
    assert!(w.delta.segments().is_empty(), "nothing was published");
}

/// The palette's range: slots past 2^16 are an error and set nothing; an
/// empty write sets nothing; the last slot is in range.
#[test]
fn a_palette_write_past_its_range_errs_and_an_empty_one_sets_nothing() {
    let mut w = Window::new();
    let entry = PaletteEntry { rgba: [1.0; 4] };
    let err = w
        .phases
        .lease()
        .set_palette(u16::MAX, &[entry; 2])
        .unwrap_err();
    assert_eq!((err.first, err.count), (u16::MAX, 2));
    assert!(!w.phases.wants_frame(), "the error set nothing");
    w.phases
        .lease()
        .set_palette(7, &[])
        .expect("an empty write");
    assert!(!w.phases.wants_frame(), "the empty write set nothing");
    assert!(!w.frame().shown);
    w.phases
        .lease()
        .set_palette(u16::MAX, &[entry])
        .expect("the last slot");
    assert!(w.frame().shown);
    let write = w.delta.palette_writes()[0];
    assert_eq!((write.first, write.count), (u32::from(u16::MAX), 1));
}

/// R5-3: a segment root with `child_row: Some(k)` keeps its own `Paint` on its
/// `origin_row`, while both non-root painting descendants (direct or nested)
/// and child segment roots' `origin` rows hang from `child_row`.
#[test]
fn child_row_parents_non_root_and_root_descendants_while_keeping_own_paint_on_origin() {
    let mut w = Window::new();
    let root = w.root();
    let scroll_spec = MountSpec {
        rows: 1,
        ..root_leaf()
    }
    .child_row(0);
    let scroll = w.mount(root, scroll_spec, Tile::new(&[[0.0, 0.0, 100.0, 80.0]], 1));
    let direct_leaf = w.mount(scroll, leaf(), Tile::new(&[[4.0, 5.0, 20.0, 15.0]], 2));
    let plain_box = w.mount(scroll, container(), Tile::new(&[], 0));
    let nested_leaf = w.mount(plain_box, leaf(), Tile::new(&[[6.0, 7.0, 30.0, 25.0]], 3));
    let child_root = w.mount(scroll, root_leaf(), Tile::new(&[[1.0, 2.0, 10.0, 10.0]], 4));

    assert!(w.frame().shown);

    let scroll_node = w.phases.nodes().node(scroll).unwrap();
    let scroll_origin = scroll_node.origin_row().unwrap();
    let scroll_child = scroll_node.child_row().unwrap();
    let scroll_origin_idx = RowIndex::new(scroll_origin.index()).unwrap();
    let scroll_child_idx = RowIndex::new(scroll_child.index()).unwrap();
    assert_ne!(scroll_origin_idx, scroll_child_idx);

    let child_root_origin = w
        .phases
        .nodes()
        .node(child_root)
        .unwrap()
        .origin_row()
        .unwrap();
    let child_root_origin_idx = RowIndex::new(child_root_origin.index()).unwrap();

    // Scroll's own segment paints on scroll.origin_row (outside scroll/clip).
    let scroll_seg = w.phases.stored_segment(scroll).unwrap();
    assert_eq!(scroll_seg.root_row, scroll_origin_idx);
    assert_eq!(w.quads(scroll)[0].row(), scroll_origin_idx.get());

    // Direct and nested non-root descendants paint on scroll.child_row.
    for desc in [direct_leaf, nested_leaf] {
        let seg = w.phases.stored_segment(desc).unwrap();
        assert_eq!(seg.root_row, scroll_child_idx, "segment root_row");
        assert_eq!(
            w.quads(desc)[0].row(),
            scroll_child_idx.get(),
            "record row_index"
        );
    }

    // Segment-root child paints on its own origin row, whose parent is scroll.child_row.
    let child_root_seg = w.phases.stored_segment(child_root).unwrap();
    assert_eq!(child_root_seg.root_row, child_root_origin_idx);
    let child_root_write = w
        .delta
        .rows()
        .iter()
        .find(|write| write.id == child_root_origin)
        .expect("child root origin written");
    assert_eq!(
        child_root_write.row.parent(),
        Some(scroll_child_idx),
        "child segment root origin must parent to ancestor's child_row"
    );

    assert!(w.phases.recheck_paint().is_empty());
}

/// R5-3: unmounting a node queues `delta.remove_row` for its freed origin row
/// and all owned rows, and a `FULL` frame runs `Props` with `cx.full() == true`
/// so live nodes re-emit their owned rows.
#[test]
fn unmount_queues_remove_row_and_full_reemits_owned_rows() {
    let mut w = Window::new();
    let root = w.root();
    let spec = MountSpec {
        rows: 1,
        ..root_leaf()
    }
    .child_row(0);
    let scroll = w
        .phases
        .lease()
        .mount(Some(root), At::End, spec, Grouped::default())
        .expect("mount scroll");
    let origin = w.phases.nodes().node(scroll).unwrap().origin_row().unwrap();
    let child_row = w.phases.nodes().node(scroll).unwrap().child_row().unwrap();

    // Frame 1 publishes origin + owned row.
    assert!(w.frame().shown);
    assert!(w.delta.rows().iter().any(|r| r.id == origin));
    assert!(w.delta.rows().iter().any(|r| r.id == child_row));
    assert!(w.delta.removed_rows().is_empty());

    // FULL frame runs Props with `cx.full() == true` and re-emits owned row + origin.
    w.delta.reset();
    let full = w.phases.frame(true, &mut w.delta);
    assert!(full.shown);
    assert!(w.delta.flags.contains(DeltaFlags::FULL));
    assert!(
        w.delta.rows().iter().any(|r| r.id == child_row),
        "FULL must re-emit owned row via Props"
    );
    assert!(
        w.delta.rows().iter().any(|r| r.id == origin),
        "FULL must replay origin row"
    );

    // Unmount queues both `origin` and `child_row` in `delta.removed_rows()`.
    w.phases.lease().unmount(scroll).unwrap();
    assert!(w.phases.wants_frame());
    assert!(w.frame().shown);
    let removed = w.delta.removed_rows();
    assert!(
        removed.contains(&origin),
        "unmount must remove origin row {origin:?}: {removed:?}"
    );
    assert!(
        removed.contains(&child_row),
        "unmount must remove owned child_row {child_row:?}: {removed:?}"
    );
}

/// R2a-n: `PaintCx::fill_rrect_gradient`, `fill_rrect_gradient_bordered`, and
/// `inset_shadow` emit exact `QuadRec` records with `SNAP`, `QUAD_GRADIENT`,
/// `QUAD_AUX_LITERAL` handling, `QuadVariant::InsetShadow`, and cutoff stability.
#[test]
fn paint_cx_gradient_and_inset_shadow_records() {
    struct Neumorphic;
    impl Body for Neumorphic {
        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let rect = [4.0, 6.0, 64.0, 36.0];
            let radii = CornerRadii::all(10.0);
            cx.fill_rrect_gradient(
                rect,
                radii,
                Paint::slot(1),
                Paint::slot(2),
                GradientAngle::deg(145.0),
            );
            cx.fill_rrect_gradient_bordered(
                rect,
                radii,
                Paint::slot(3),
                Paint::Literal(kui_types::Color::rgb(10, 20, 30)),
                GradientAngle::deg(180.0),
                Border {
                    paint: Paint::slot(4),
                    width: 1.0,
                },
            );
            // Non-positive border width is elided on bordered gradient.
            cx.fill_rrect_gradient_bordered(
                rect,
                radii,
                Paint::slot(5),
                Paint::slot(6),
                GradientAngle::deg(90.0),
                Border {
                    paint: Paint::slot(4),
                    width: 0.0,
                },
            );
            // Inset shadow with negative zero and NaN sigma normalized to +0.0.
            cx.inset_shadow(
                rect,
                radii,
                Shadow::new(Paint::slot(7), [-0.0, 1.0], f32::NAN, -0.0),
            );
            // Blurred inset shadow with offset & spread.
            cx.inset_shadow(
                rect,
                radii,
                Shadow::new(Paint::slot(8), [5.0, 6.0], 6.5, 1.0),
            );
        }
    }

    let mut phases = Phases::new(Config::default(), || {}, Tile::default());
    phases.set_viewport(200, 100, 1.0);
    let root = phases.root();
    let spec = MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 6),
        ..MountSpec::new(NodeKind::new(77)).segment(SegmentSpec::default())
    };
    let node = phases
        .lease()
        .mount(Some(root), At::End, spec, Neumorphic)
        .expect("mount");
    let mut delta = FrameDelta::with_capacity(CAP);
    assert!(phases.frame(true, &mut delta).shown);
    let seg_key = phases.stored_segment(node).expect("stored segment").key;
    let seg = delta
        .segments()
        .iter()
        .find(|s| s.order_key == seg_key)
        .expect("segment");
    let quads: Vec<QuadRec> = delta
        .runs_of(seg)
        .iter()
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .copied()
        .collect();
    assert_eq!(quads.len(), 5);

    // 0: palette gradient, snapped, no border, no QUAD_AUX_LITERAL.
    assert!(quads[0].is_gradient());
    assert_eq!(quads[0].fill_paint(), Some(Paint::slot(1)));
    assert_eq!(quads[0].gradient_end_paint(), Some(Paint::slot(2)));
    assert_eq!(quads[0].flags() & flags::QUAD_AUX_LITERAL, 0);
    assert_ne!(quads[0].flags() & flags::SNAP, 0);
    assert_eq!(quads[0].border_width(), 0.0);
    assert_eq!(
        quads[0].gradient_angle_turn(),
        kui_records::encode_gradient_angle(145.0)
    );

    // 1: bordered gradient with literal end colour sets QUAD_AUX_LITERAL.
    assert!(quads[1].is_gradient());
    assert_ne!(quads[1].flags() & flags::QUAD_AUX_LITERAL, 0);
    assert_eq!(quads[1].border_paint(), Some(Paint::slot(4)));
    assert_eq!(quads[1].border_width(), 1.0);
    assert_eq!(quads[1].gradient_angle_turn(), 512);

    // 2: border width 0 elided.
    assert!(quads[2].is_gradient());
    assert_eq!(quads[2].border_width(), 0.0);
    assert_eq!(quads[2].gradient_angle_turn(), 256);

    // 3: sigma == NaN and -0.0 normalized to +0.0, snapped.
    assert_eq!(quads[3].variant(), Some(QuadVariant::InsetShadow));
    assert_ne!(quads[3].flags() & flags::SNAP, 0);
    assert_eq!(quads[3].inset_offset(), [0.0, 1.0]);
    assert_eq!(quads[3].border_bits & 0xFFFF, 0x0000, "+0.0 f16 bits");
    assert_eq!(quads[3].shadow_params(), (0.0, 0.0));
    assert_eq!(quads[3].aux, 0x0000_0000, "+0.0 sigma and spread bits");

    // 4: blurred inset shadow with offset & spread.
    assert_eq!(quads[4].variant(), Some(QuadVariant::InsetShadow));
    assert_eq!(quads[4].fill_paint(), Some(Paint::slot(8)));
    assert_eq!(quads[4].inset_offset(), [5.0, 6.0]);
    assert_eq!(quads[4].shadow_params(), (6.5, 1.0));
    assert_eq!(quads[4].radii_f32(), [10.0; 4]);
    assert!(phases.recheck_paint().is_empty());
}
