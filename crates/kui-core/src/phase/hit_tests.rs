//! The hit index: the floors at 1k, 10k and 100k children in a column, a
//! grid and a wrap (the control: the index off), the tail rule, the
//! index's answers against the scan's (over a wrap, over overlapping and
//! nested indexed levels, and for a child far off its parent's origin),
//! and the planted bugs it must not hide.

use kui_records::DeltaCapacity;

use super::*;
use crate::input::Point;

/// Tiles' pitch in the column and the grid: 10 points and a 2-point gap.
const PITCH: f32 = 12.0;
/// The wrap's line width.
const LINE: f32 = 1200.0;
/// The wrap's tile widths, in turn.
const WIDTHS: [f32; 5] = [8.0, 10.0, 14.0, 20.0, 6.0];
/// The shingles' step: a third of a tile's width and more.
const SHINGLE: f32 = 4.0;

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

/// A node of a fixed size, its children (if any) at its origin.
struct Tile {
    size: Size,
}

impl Body for Tile {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, Constraints::loose(self.size));
            child = cx.next_sibling(at);
        }
        self.size
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Column,
    /// This many columns.
    Grid(usize),
    /// Lines of [`LINE`] points.
    Wrap,
    /// Every child at the origin, the later on top.
    Stack,
    /// Each child [`SHINGLE`] points right of the last, so each point is
    /// under two or three, the later on top.
    Shingle,
}

/// The root: its children laid out in `shape`, `shift` points right.
struct Board {
    shape: Shape,
    shift: f32,
}

impl Body for Board {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(
                at,
                Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
            );
            child = cx.next_sibling(at);
        }
        cx.constraints().max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let (mut k, mut x, mut y) = (0, 0.0, 0.0);
        while let Some(at) = child {
            let size = cx.child_size(at);
            let [px, py] = match self.shape {
                Shape::Column => [0.0, k as f32 * PITCH],
                Shape::Grid(columns) => {
                    [(k % columns) as f32 * PITCH, (k / columns) as f32 * PITCH]
                }
                Shape::Wrap => {
                    if x + size.width > LINE {
                        x = 0.0;
                        y += PITCH;
                    }
                    let place = [x, y];
                    x += size.width + 2.0;
                    place
                }
                Shape::Stack => [0.0, 0.0],
                Shape::Shingle => [k as f32 * SHINGLE, 0.0],
            };
            cx.place(at, px + self.shift, py);
            k += 1;
            child = cx.next_sibling(at);
        }
    }
}

/// A window whose root is a [`Board`] of tiles that take the pointer.
struct Win {
    phases: Phases,
    delta: FrameDelta,
    tiles: Vec<NodeId>,
}

impl Win {
    fn new(shape: Shape, tiles: usize, index: HitIndex) -> Self {
        let config = Config {
            cells: 64,
            nodes: tiles + 16,
            rows: 64,
            hit_index: index,
            ..Config::default()
        };
        let board = Board { shape, shift: 0.0 };
        let mut phases = Phases::new(config, || {}, board);
        let height = u32::try_from(tiles).expect("a small board") * PITCH as u32 + 64;
        phases.set_viewport(4096, height, 1.0);
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            tiles: Vec::with_capacity(tiles),
        };
        for k in 0..tiles {
            let tile = win.mount(At::End, k);
            win.tiles.push(tile);
        }
        win.frame();
        win
    }

    /// Mount tile `k`'s size under the root at `at`.
    fn mount(&mut self, at: At, k: usize) -> NodeId {
        let shape = self.phases.body::<Board>(self.phases.root()).unwrap().shape;
        let width = if shape == Shape::Wrap {
            WIDTHS[k % WIDTHS.len()]
        } else {
            10.0
        };
        let root = self.phases.root();
        let spec = MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(1))
        };
        let tile = Tile {
            size: Size::new(width, 10.0),
        };
        self.phases
            .lease()
            .mount(Some(root), at, spec, tile)
            .unwrap()
    }

    /// A frame, and the upkeep its present runs.
    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.keep_hits();
    }

    /// The target at `at`, and the rect tests it took.
    fn probe(&mut self, x: f32, y: f32) -> (Option<NodeId>, u64) {
        let before = self.phases.visits();
        let hit = self.phases.hit(Point::new(x, y));
        (hit, self.phases.visits().since(before).hit_nodes())
    }

    /// Tile `k`'s centre in the window.
    fn centre(&self, k: usize) -> (f32, f32) {
        let [x, y, width, height] = self.phases.abs_rect(self.tiles[k]).unwrap();
        (x + width / 2.0, y + height / 2.0)
    }

    /// A point in the gap after tile `k`: below it in a column, beside it
    /// otherwise (or past the line's end).
    fn gap(&self, k: usize) -> (f32, f32) {
        let [x, y, width, height] = self.phases.abs_rect(self.tiles[k]).unwrap();
        let shape = self.phases.body::<Board>(self.phases.root()).unwrap().shape;
        if shape == Shape::Column {
            (x + width / 2.0, y + height + 1.0)
        } else {
            (x + width + 1.0, y + height / 2.0)
        }
    }
}

/// The tiles a floor probes: the ends, the middle, and 40 spread between.
fn sample(tiles: usize) -> Vec<usize> {
    let mut picks = vec![0, 1, tiles / 3, tiles / 2, tiles - 2, tiles - 1];
    let mut seed = 0x9E37_79B9_u64;
    for _ in 0..40 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        picks.push((seed >> 33) as usize % tiles);
    }
    picks
}

fn hit_bound(tiles: usize) -> u64 {
    (4.0 * (tiles as f64).log2()) as u64 + 8
}

fn miss_bound(tiles: usize) -> u64 {
    (6.0 * (tiles as f64).log2()) as u64 + 8
}

/// The most rect tests a hit on a sampled tile and a miss in a sampled
/// gap took; each hit finds its tile and each miss nothing.
fn worst(win: &mut Win) -> (u64, u64) {
    let (mut hits, mut misses) = (0, 0);
    for k in sample(win.tiles.len()) {
        let (x, y) = win.centre(k);
        let (hit, cost) = win.probe(x, y);
        assert_eq!(hit, Some(win.tiles[k]), "tile {k} at {x} {y}");
        hits = hits.max(cost);
        let (x, y) = win.gap(k);
        let (hit, cost) = win.probe(x, y);
        assert_eq!(hit, None, "the gap after tile {k}, at {x} {y}");
        misses = misses.max(cost);
    }
    (hits, misses)
}

fn floor(shape: Shape, tiles: usize) {
    let mut win = Win::new(shape, tiles, HitIndex::DEFAULT);
    let (hits, misses) = worst(&mut win);
    assert_eq!(win.phases.hit_indexes(), 1);
    println!("{shape:?} {tiles}: hits {hits}, misses {misses}");
    assert!(
        hits <= hit_bound(tiles),
        "{shape:?} {tiles}: a hit took {hits}"
    );
    assert!(
        misses <= miss_bound(tiles),
        "{shape:?} {tiles}: a miss took {misses}"
    );
}

#[test]
fn a_column_hit_is_logarithmic() {
    for tiles in [1_000, 10_000, 100_000] {
        floor(Shape::Column, tiles);
    }
}

#[test]
fn a_grid_hit_is_logarithmic() {
    for tiles in [1_000, 10_000, 100_000] {
        floor(Shape::Grid(300), tiles);
    }
}

#[test]
fn a_wrap_hit_is_logarithmic() {
    for tiles in [1_000, 10_000, 100_000] {
        floor(Shape::Wrap, tiles);
    }
}

/// The control: with the index off, the same probes pass the bound.
#[test]
fn the_floors_fail_with_the_index_off() {
    for shape in [Shape::Column, Shape::Grid(300), Shape::Wrap] {
        let mut win = Win::new(shape, 1_000, HitIndex::OFF);
        let (hits, misses) = worst(&mut win);
        assert_eq!(win.phases.hit_indexes(), 0);
        assert!(hits > hit_bound(1_000), "{shape:?}: hits {hits}");
        assert!(misses > miss_bound(1_000), "{shape:?}: misses {misses}");
    }
}

/// A lease's mount in the middle scans its parent until the next frame's
/// upkeep rebuilds the index; then the bound holds again.
#[test]
fn a_mount_and_one_frame_keep_the_bound() {
    let tiles = 10_000;
    let mut win = Win::new(Shape::Column, tiles, HitIndex::DEFAULT);
    let anchor = win.tiles[tiles / 2];
    let tile = win.mount(At::Before(anchor), tiles);
    win.tiles.insert(tiles / 2, tile);
    let before = win.phases.visits().index_leaves();
    win.frame();
    let (hits, misses) = worst(&mut win);
    assert!(hits <= hit_bound(tiles), "a hit took {hits}");
    assert!(misses <= miss_bound(tiles), "a miss took {misses}");
    assert_eq!(
        win.phases.visits().index_leaves() - before,
        tiles as u64 + 1,
        "one rebuild"
    );
}

/// The tail rule: appends between frames keep the index, so a hit on the
/// oldest row keeps the bound before any frame, and the next frame's
/// upkeep extends the index by the appended leaves alone.
#[test]
fn appends_keep_the_index_by_the_tail_rule() {
    let tiles = 100_000;
    let mut win = Win::new(Shape::Column, tiles, HitIndex::DEFAULT);
    for k in 0..3 {
        let tile = win.mount(At::End, tiles + k);
        win.tiles.push(tile);
    }
    let (x, y) = win.centre(0);
    let (hit, cost) = win.probe(x, y);
    assert_eq!(hit, Some(win.tiles[0]));
    assert!(
        cost <= hit_bound(tiles),
        "a hit over an appended tape took {cost}"
    );
    let before = win.phases.visits().index_leaves();
    win.frame();
    let (x, y) = win.centre(tiles + 2);
    assert_eq!(win.probe(x, y).0, Some(win.tiles[tiles + 2]));
    assert_eq!(
        win.phases.visits().index_leaves() - before,
        3,
        "the appends extend the index"
    );
}

/// Move tile `from` of `win`'s column to place `to`, places in the order
/// before the move, by a lease.
fn move_tile(win: &mut Win, from: usize, to: usize) {
    let tile = win.tiles.remove(from);
    let at = match to {
        0 => At::Start,
        _ if to >= win.tiles.len() => At::End,
        _ if to > from => At::After(win.tiles[to - 1]),
        _ => At::Before(win.tiles[to]),
    };
    win.phases.lease().move_to(tile, at).unwrap();
    win.tiles.insert(to, tile);
}

/// A move shifts the leaves between its two places, so the index answers
/// within the bound before any frame, and the next frame's upkeep builds
/// nothing: the leaves written are the shifts', one more than each move's
/// distance. Three moves: down, up, and up to the start.
#[test]
fn a_move_shifts_its_leaves_in_place() {
    let tiles = 10_000;
    let mut win = Win::new(Shape::Column, tiles, HitIndex::DEFAULT);
    let before = win.phases.visits().index_leaves();
    move_tile(&mut win, 5_000, 5_010);
    move_tile(&mut win, 3_000, 2_980);
    move_tile(&mut win, 10, 0);
    assert_eq!(
        win.phases.visits().index_leaves() - before,
        11 + 21 + 11,
        "the shifts' leaves"
    );
    for _ in 0..2 {
        // Before the frame (each tile still at its old place), and after.
        for k in (0..15).chain(2_975..2_985).chain(4_995..5_015) {
            let (x, y) = win.centre(k);
            let (hit, cost) = win.probe(x, y);
            assert_eq!(hit, Some(win.tiles[k]), "tile {k}");
            assert!(cost <= hit_bound(tiles), "tile {k}: a hit took {cost}");
        }
        let (hits, misses) = worst(&mut win);
        assert!(hits <= hit_bound(tiles), "a hit took {hits}");
        assert!(misses <= miss_bound(tiles), "a miss took {misses}");
        win.frame();
    }
    assert_eq!(
        win.phases.visits().index_leaves() - before,
        11 + 21 + 11,
        "no rebuild"
    );
}

/// A move the index cannot follow in place restructures it, and the next
/// frame rebuilds it: a short one into the appended tiles past its last
/// leaf; an appended tile moved among the leaves, and a short move after
/// it, which the restructured index no longer follows; one that would take
/// the shifts since the last upkeep past a quarter of the leaves, and a
/// short one after it; and one longer than a quarter alone.
#[test]
fn a_move_the_index_cannot_follow_rebuilds_it() {
    let tiles = 1_000;
    let mut win = Win::new(Shape::Column, tiles, HitIndex::DEFAULT);
    for k in 0..2 {
        let tile = win.mount(At::End, tiles + k);
        win.tiles.push(tile);
    }
    let tiles = win.tiles.len();
    let leaves = |win: &Win| win.phases.visits().index_leaves();
    let before = leaves(&win);
    // Five places, after the first appended tile: within the budget.
    move_tile(&mut win, tiles - 7, tiles - 2);
    assert_eq!(leaves(&win), before, "into the appended tiles: no shift");
    win.frame();
    assert_eq!(leaves(&win) - before, tiles as u64, "one rebuild");
    let tile = win.mount(At::End, tiles);
    win.tiles.push(tile);
    let tiles = win.tiles.len();
    let before = leaves(&win);
    move_tile(&mut win, tiles - 1, 5);
    assert_eq!(leaves(&win), before, "an appended tile: no shift");
    move_tile(&mut win, 0, 1);
    assert_eq!(leaves(&win), before, "a short move after: no shift");
    win.frame();
    assert_eq!(leaves(&win) - before, tiles as u64, "one rebuild");
    let before = leaves(&win);
    move_tile(&mut win, 0, 199);
    assert_eq!(leaves(&win) - before, 200, "a shift");
    move_tile(&mut win, 0, 99);
    assert_eq!(leaves(&win) - before, 200, "past a quarter: no shift");
    move_tile(&mut win, 0, 1);
    assert_eq!(leaves(&win) - before, 200, "a short move after: no shift");
    win.frame();
    assert_eq!(leaves(&win) - before, 200 + tiles as u64, "one rebuild");
    let before = leaves(&win);
    move_tile(&mut win, 0, tiles - 1);
    win.frame();
    assert_eq!(
        leaves(&win) - before,
        tiles as u64,
        "a long move: one rebuild"
    );
    let (hits, misses) = worst(&mut win);
    assert!(hits <= hit_bound(tiles), "a hit took {hits}");
    assert!(misses <= miss_bound(tiles), "a miss took {misses}");
}

/// A card moved in a stack takes the click by its new order, before the
/// frame and after it: brought to the front, it takes it; sent back under
/// another, it gives it up. The leaves keep the children's order, which
/// decides between cards that overlap.
#[test]
fn a_card_moved_in_a_stack_takes_the_click_by_its_new_order() {
    let mut win = Win::new(Shape::Stack, 40, HitIndex::DEFAULT);
    let leaves = |win: &Win| win.phases.visits().index_leaves();
    let before = leaves(&win);
    move_tile(&mut win, 35, 39);
    let card = win.tiles[39];
    assert_eq!(win.probe(5.0, 5.0).0, Some(card), "to the front");
    win.frame();
    assert_eq!(win.probe(5.0, 5.0).0, Some(card), "after the frame");
    move_tile(&mut win, 39, 34);
    let top = win.tiles[39];
    assert_ne!(top, card);
    assert_eq!(win.probe(5.0, 5.0).0, Some(top), "sent back");
    win.frame();
    assert_eq!(win.probe(5.0, 5.0).0, Some(top), "after the frame");
    assert_eq!(leaves(&win) - before, 5 + 6, "two shifts, no rebuild");
}

/// A small parent's moves shift up to 16 leaves between two upkeeps, more
/// than its quarter: of 40 tiles, a move of 15 shifts, and one more of 2
/// does not.
#[test]
fn a_small_parents_moves_shift_up_to_the_floor() {
    let tiles = 40;
    let mut win = Win::new(Shape::Column, tiles, HitIndex::DEFAULT);
    let leaves = |win: &Win| win.phases.visits().index_leaves();
    let before = leaves(&win);
    move_tile(&mut win, 0, 14);
    assert_eq!(leaves(&win) - before, 15, "a shift past the quarter");
    move_tile(&mut win, 0, 1);
    assert_eq!(leaves(&win) - before, 15, "past the floor: no shift");
    win.frame();
    assert_eq!(leaves(&win) - before, 15 + tiles as u64, "one rebuild");
    let (hits, misses) = worst(&mut win);
    assert!(hits <= hit_bound(tiles), "a hit took {hits}");
    assert!(misses <= miss_bound(tiles), "a miss took {misses}");
}

/// Every point over a wrap answers as the scan does through moves of
/// every kind, before each frame and after it: up and down, to the start
/// and the end, past and into appended tiles, many in one frame, and moves
/// followed by an unmount and a mount among the tiles in the same frame.
#[test]
fn moves_answer_as_the_scan_does() {
    moves_answer_as_the_scan_does_over(Shape::Wrap, [LINE + 20.0, 160.0]);
}

/// The same over shingled tiles, where each point is under two or three
/// and the later is on top: the leaves' order decides every answer.
#[test]
fn moves_over_shingles_answer_as_the_scan_does() {
    moves_answer_as_the_scan_does_over(Shape::Shingle, [SHINGLE * 610.0 + 20.0, 14.0]);
}

/// Random moves, appends, unmounts and mounts on twin windows, one
/// indexed and one scanned, probed at random over `area`.
fn moves_answer_as_the_scan_does_over(shape: Shape, area: [f32; 2]) {
    let tiles = 600;
    let make = |index| Win::new(shape, tiles, index);
    let (mut indexed, mut scanned) = (make(HitIndex::DEFAULT), make(HitIndex::OFF));
    let mut seed = 11_u64;
    for round in 0..40_u64 {
        let moves = if round % 10 == 9 { 40 } else { 1 + round % 3 };
        for n in 0..moves {
            if round % 7 == 3 && n == 0 {
                for win in [&mut indexed, &mut scanned] {
                    let count = win.tiles.len();
                    let tile = win.mount(At::End, count);
                    win.tiles.push(tile);
                }
            }
            let count = indexed.tiles.len();
            let from = (mix(round, 2 * n) % count as u64) as usize;
            let hash = mix(round, 2 * n + 1);
            // Every other move is short (within 32 places), the rest
            // anywhere.
            let to = if n % 2 == 0 {
                let places = 1 + (hash % 32) as usize;
                if hash & 1 << 40 == 0 {
                    (from + places).min(count - 1)
                } else {
                    from.saturating_sub(places)
                }
            } else {
                (hash % count as u64) as usize
            };
            if from == to {
                continue;
            }
            for win in [&mut indexed, &mut scanned] {
                move_tile(win, from, to);
            }
        }
        if round % 11 == 5 {
            // After the moves, in the same frame: one tile unmounted and
            // one mounted among the others.
            let count = indexed.tiles.len();
            let (gone, at) = (
                (mix(round, 1_000) % count as u64) as usize,
                (mix(round, 1_001) % (count - 1) as u64) as usize,
            );
            for win in [&mut indexed, &mut scanned] {
                let tile = win.tiles.remove(gone);
                win.phases.lease().unmount(tile).unwrap();
                let tile = win.mount(At::Before(win.tiles[at]), count);
                win.tiles.insert(at, tile);
            }
        }
        for _ in 0..2 {
            for _ in 0..300 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let x = (seed >> 40) as f32 / (1 << 24) as f32 * area[0];
                let y = (seed >> 16 & 0xff_ffff) as f32 / (1 << 24) as f32 * area[1];
                let (a, b) = (indexed.probe(x, y).0, scanned.probe(x, y).0);
                assert_eq!(a, b, "round {round}, at {x} {y}");
            }
            indexed.frame();
            scanned.frame();
        }
    }
    assert_eq!(indexed.phases.hit_indexes(), 1);
}

/// A shift in an index appended to keeps the tail rule and the extension
/// right. With two tiles appended, the last leaf goes back 5 places and
/// another leaf goes to after the new last leaf: every leaf answers at its
/// old place before the frame (the appended tiles have no place yet), the
/// frame extends the index by the two appended leaves, with no rebuild,
/// and then every sampled tile answers, the appended ones too.
#[test]
fn a_shift_in_an_appended_index_keeps_the_tail() {
    let tiles = 40;
    let mut win = Win::new(Shape::Column, tiles, HitIndex::DEFAULT);
    for k in 0..2 {
        let tile = win.mount(At::End, tiles + k);
        win.tiles.push(tile);
    }
    let leaves = |win: &Win| win.phases.visits().index_leaves();
    let before = leaves(&win);
    move_tile(&mut win, tiles - 1, tiles - 6);
    move_tile(&mut win, tiles - 10, tiles - 1);
    assert_eq!(leaves(&win) - before, 6 + 10, "two shifts");
    for k in 0..tiles {
        let (x, y) = win.centre(k);
        assert_eq!(win.probe(x, y).0, Some(win.tiles[k]), "tile {k}");
    }
    win.frame();
    assert_eq!(
        leaves(&win) - before,
        6 + 10 + 2,
        "an extension, no rebuild"
    );
    worst(&mut win);
}

/// Below the threshold no index is built; past it one is, and it drops
/// below the lower one.
#[test]
fn an_index_comes_and_goes_with_hysteresis() {
    let mut win = Win::new(Shape::Column, 32, HitIndex::DEFAULT);
    assert_eq!(win.phases.hit_indexes(), 0);
    let tile = win.mount(At::End, 32);
    win.tiles.push(tile);
    win.frame();
    win.probe(0.0, 0.0);
    assert_eq!(win.phases.hit_indexes(), 1);
    while win.tiles.len() > 16 {
        let tile = win.tiles.pop().unwrap();
        win.phases.lease().unmount(tile).unwrap();
        win.frame();
        win.probe(0.0, 0.0);
        assert_eq!(win.phases.hit_indexes(), 1, "{} tiles", win.tiles.len());
    }
    let tile = win.tiles.pop().unwrap();
    win.phases.lease().unmount(tile).unwrap();
    win.frame();
    win.probe(0.0, 0.0);
    assert_eq!(win.phases.hit_indexes(), 0);
}

/// Every point over a wrap answers as the scan does, after a move, an
/// unmount, a mount and a shift.
#[test]
fn the_index_answers_as_the_scan_does() {
    let make = |index| Win::new(Shape::Wrap, 600, index);
    let (mut indexed, mut scanned) = (make(HitIndex::DEFAULT), make(HitIndex::OFF));
    let edits: [fn(&mut Win); 4] = [
        |win| {
            let tile = win.tiles[7];
            win.phases.lease().move_to(tile, At::End).unwrap();
        },
        |win| {
            let tile = win.tiles.remove(300);
            win.phases.lease().unmount(tile).unwrap();
        },
        |win| {
            let tile = win.mount(At::Start, 9);
            win.tiles.insert(0, tile);
        },
        |win| {
            let root = win.phases.root();
            win.phases.lease().body_mut::<Board>(root).unwrap().shift = 3.5;
            win.phases
                .lease()
                .dirty(root, LaneBits::from_bits(1 << PLACE));
        },
    ];
    let mut seed = 7_u64;
    for edit in edits {
        for win in [&mut indexed, &mut scanned] {
            edit(win);
        }
        // Before the frame (the restructured parent scans), and after it.
        for _ in 0..2 {
            for _ in 0..2_000 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let x = (seed >> 40) as f32 / (1 << 24) as f32 * (LINE + 20.0);
                let y = (seed >> 16 & 0xff_ffff) as f32 / (1 << 24) as f32 * 160.0;
                let (a, b) = (indexed.probe(x, y).0, scanned.probe(x, y).0);
                assert_eq!(a, b, "at {x} {y}");
            }
            indexed.frame();
            scanned.frame();
        }
    }
    assert_eq!(indexed.phases.hit_indexes(), 1);
}

/// A hash of `seed` and `k` (SplitMix64's finaliser).
fn mix(seed: u64, k: u64) -> u64 {
    let mut z = seed.wrapping_add(k.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A parent of a fixed size whose children overlap: child `k` at a hash
/// of `seed` and `k`, on a quarter-point grid.
struct Scatter {
    size: Size,
    seed: u64,
}

impl Body for Scatter {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(
                at,
                Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
            );
            child = cx.next_sibling(at);
        }
        self.size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let span = |side: f32| (side * 4.0) as u64 - 40;
        let (wide, high) = (span(self.size.width), span(self.size.height));
        let mut child = cx.first_child();
        let mut k = 0;
        while let Some(at) = child {
            let hash = mix(self.seed, k);
            let x = (hash % wide) as f32 / 4.0;
            let y = ((hash >> 32) % high) as f32 / 4.0;
            cx.place(at, x, y);
            k += 1;
            child = cx.next_sibling(at);
        }
    }
}

/// A window of 40 overlapping cards, a third of them taking the pointer,
/// each holding overlapping tiles, half of them taking it: 40 tiles a
/// card, 20 in every fifth. At a scale of 1.5, so its points are off the
/// binary grid. Its `tiles` are the cards, in mount order (not sibling
/// order); the second value, each card's tiles.
fn scattered(index: HitIndex) -> (Win, Vec<Vec<NodeId>>) {
    let config = Config {
        cells: 64,
        nodes: 4_096,
        rows: 64,
        hit_index: index,
        ..Config::default()
    };
    let root = Scatter {
        size: Size::new(420.0, 420.0),
        seed: 1,
    };
    let mut phases = Phases::new(config, || {}, root);
    phases.set_viewport(630, 630, 1.5);
    let mut win = Win {
        phases,
        delta: FrameDelta::with_capacity(DELTA),
        tiles: Vec::new(),
    };
    let mut tiles = Vec::new();
    for k in 0..40_u64 {
        let root = win.phases.root();
        let flags = if k % 3 == 0 {
            NodeFlags::POINTER
        } else {
            NodeFlags::NONE
        };
        let spec = MountSpec {
            flags,
            ..MountSpec::new(NodeKind::new(2))
        };
        let card = Scatter {
            size: Size::new(120.0, 120.0),
            seed: 100 + k,
        };
        let card = win.phases.lease().mount(Some(root), At::End, spec, card);
        win.tiles.push(card.unwrap());
        let count = if k % 5 == 4 { 20 } else { 40 };
        tiles.push(Vec::new());
        for n in 0..count {
            let tile = scatter_tile(&mut win, k as usize, At::End, n);
            tiles[k as usize].push(tile);
        }
    }
    win.frame();
    (win, tiles)
}

/// Mount a tile of hashed size and flags into card `card` of a
/// [`scattered`] window.
fn scatter_tile(win: &mut Win, card: usize, at: At, n: u64) -> NodeId {
    let hash = mix(0x7469_6c65 + card as u64, n);
    let flags = if hash & 1 == 0 {
        NodeFlags::POINTER
    } else {
        NodeFlags::NONE
    };
    let spec = MountSpec {
        flags,
        ..MountSpec::new(NodeKind::new(1))
    };
    let size = Size::new(
        6.0 + (hash >> 8) as f32 % 30.0,
        6.0 + (hash >> 16) as f32 % 30.0,
    );
    let card = win.tiles[card];
    let lease = win
        .phases
        .lease()
        .mount(Some(card), at, spec, Tile { size });
    lease.unwrap()
}

/// Over overlapping cards of overlapping tiles, each indexed (the root
/// too), every point answers as the scan does: a leaf that yields no
/// target falls through to the one below it, and nested indexes share
/// the query's stack. So it does after a resize (the unions climb), an
/// append past the index's capacity (a new one), a move to the front, an
/// unmount whose index another card then reuses, appends between frames
/// (the tail rule, then the extension), a mount first and an unmount.
#[test]
fn overlapping_indexed_levels_answer_as_the_scan_does() {
    let (mut indexed, mut cards) = scattered(HitIndex::DEFAULT);
    let (mut scanned, mut also) = scattered(HitIndex::OFF);
    assert_eq!(
        indexed.phases.hit_indexes(),
        1 + 32,
        "the root and 32 cards"
    );
    type Edit = fn(&mut Win, &mut [Vec<NodeId>]);
    let edits: [Edit; 7] = [
        |win, cards| {
            let tile = cards[0][7];
            win.phases.lease().body_mut::<Tile>(tile).unwrap().size = Size::new(48.0, 9.0);
            win.phases
                .lease()
                .dirty(tile, LaneBits::from_bits(1 << MEASURE));
        },
        |win, cards| {
            for n in 40..70 {
                let tile = scatter_tile(win, 1, At::End, n);
                cards[1].push(tile);
            }
        },
        |win, _| {
            let card = win.tiles[2];
            win.phases.lease().move_to(card, At::End).unwrap();
        },
        |win, cards| {
            let card = win.tiles[3];
            win.phases.lease().unmount(card).unwrap();
            cards[3].clear();
        },
        |win, cards| {
            for n in 20..40 {
                let tile = scatter_tile(win, 4, At::End, n);
                cards[4].push(tile);
            }
        },
        |win, cards| {
            let first = cards[5][0];
            let tile = scatter_tile(win, 5, At::Before(first), 99);
            cards[5].insert(0, tile);
            let gone = cards[6].remove(11);
            win.phases.lease().unmount(gone).unwrap();
        },
        |win, cards| {
            for n in 40..43 {
                let tile = scatter_tile(win, 7, At::End, n);
                cards[7].push(tile);
            }
        },
    ];
    let mut seed = 11_u64;
    for edit in edits {
        edit(&mut indexed, &mut cards);
        edit(&mut scanned, &mut also);
        // Before the frame, the frame's upkeep after it, and once more.
        for _ in 0..3 {
            for probe in 0..3_000 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let (x, y) = if probe % 3 == 0 {
                    // A tile's own corner, or the exclusive one.
                    let card = &cards[(seed >> 20) as usize % cards.len()];
                    let Some(&tile) = card.get((seed >> 40) as usize % card.len().max(1)) else {
                        continue;
                    };
                    let Some([x, y, width, height]) = indexed.phases.abs_rect(tile) else {
                        continue;
                    };
                    if seed & 1 == 0 {
                        (x, y)
                    } else {
                        (x + width, y + height)
                    }
                } else {
                    let x = (seed >> 40) as f32 / (1 << 24) as f32 * 440.0;
                    let y = (seed >> 16 & 0xff_ffff) as f32 / (1 << 24) as f32 * 440.0;
                    (x, y)
                };
                let (a, b) = (indexed.probe(x, y).0, scanned.probe(x, y).0);
                assert_eq!(a, b, "at {x} {y}");
            }
            indexed.frame();
            scanned.frame();
        }
    }
    assert_eq!(indexed.phases.hit_indexes(), 1 + 32);
    assert_eq!(
        indexed.phases.hit_index_slots(),
        1 + 32,
        "card 4 took card 3's freed index"
    );
}

/// Where [`Lane`] puts its first child: far to the left (or above), as a
/// panned timeline's bar.
const FAR: f32 = -16_777_216.0;
/// The far child's length: it ends 100 points past its parent's origin.
const REACH: f32 = 16_777_316.0;

/// A root that places its one child at `at`.
struct Offset {
    at: Point,
}

impl Body for Offset {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            cx.measure(child, Constraints::loose(cx.constraints().max));
        }
        cx.constraints().max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, self.at.x, self.at.y);
        }
    }
}

/// A parent whose first child starts at [`FAR`] on x (on y when `down`);
/// the rest of its children in a line across, 10 points thick.
struct Lane {
    down: bool,
}

impl Body for Lane {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(
                at,
                Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
            );
            child = cx.next_sibling(at);
        }
        Size::new(600.0, 600.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut k = 0;
        while let Some(at) = child {
            let (along, across) = if k == 0 {
                (FAR, 0.0)
            } else {
                (0.0, k as f32 * PITCH)
            };
            if self.down {
                cx.place(at, across, along);
            } else {
                cx.place(at, along, across);
            }
            k += 1;
            child = cx.next_sibling(at);
        }
    }
}

/// The hit at `(along, 5)` (transposed when `down`) over a [`Lane`] at
/// 2/3 of a point along its axis, at a scale of 1.5; the far child; and
/// the parents indexed.
fn far_hit(index: HitIndex, down: bool, along: f32) -> (Option<NodeId>, Option<NodeId>, usize) {
    let config = Config {
        cells: 64,
        nodes: 64,
        rows: 64,
        hit_index: index,
        ..Config::default()
    };
    let flip = |a: f32, b: f32| {
        if down {
            Point::new(b, a)
        } else {
            Point::new(a, b)
        }
    };
    let root = Offset {
        at: flip(2.0 / 3.0, 0.0),
    };
    let mut phases = Phases::new(config, || {}, root);
    phases.set_viewport(1_500, 1_500, 1.5);
    let root = phases.root();
    let spec = MountSpec::new(NodeKind::new(2));
    let lane = phases
        .lease()
        .mount(Some(root), At::End, spec, Lane { down });
    let lane = lane.unwrap();
    let spec = MountSpec {
        flags: NodeFlags::POINTER,
        ..MountSpec::new(NodeKind::new(1))
    };
    let mut far = None;
    for k in 0..40 {
        let length = if k == 0 { REACH } else { 10.0 };
        let size = flip(length, 10.0);
        let size = Size::new(size.x, size.y);
        let tile = phases
            .lease()
            .mount(Some(lane), At::End, spec, Tile { size });
        far = far.or(tile.ok());
    }
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(false, &mut delta);
    phases.keep_hits();
    let at = flip(along, 5.0);
    (phases.hit(at), far, phases.hit_indexes())
}

/// A child that starts far off its parent's left (or top) and ends past
/// the pointer takes the hit through the index, as through the scan. At a
/// scale of 1.5 its parent sits at 2/3 of a point, so the child's absolute
/// start, 2/3 + FAR, rounds up by a third (to the integer below 2^24) and
/// its end to 101, while its box in its parent's coordinates ends at 100:
/// a point at 100.9 is 0.23 past the box, far more than a margin of the
/// point's size. Its siblings end at 10, so no union covers the point
/// either: without the leaf's padding the index answers nothing.
#[test]
fn a_far_child_reaching_the_pointer_takes_the_hit() {
    for down in [false, true] {
        let (scanned, far, _) = far_hit(HitIndex::OFF, down, 100.9);
        assert_eq!(scanned, far, "the scan takes the far child (down {down})");
        let (indexed, _, built) = far_hit(HitIndex::DEFAULT, down, 100.9);
        assert_eq!(built, 1, "the lane is indexed");
        assert_eq!(indexed, scanned, "down {down}");
        let (past, _, _) = far_hit(HitIndex::DEFAULT, down, 101.2);
        assert_eq!(past, None, "past its end (down {down})");
    }
}

/// One tile of a column widened, nothing else moved: its leaf is refit and
/// the unions above it climb, so a point in the width it gained finds it,
/// where every other box ends at 10.
#[test]
fn a_widened_tile_climbs_its_unions() {
    let mut win = Win::new(Shape::Column, 1_000, HitIndex::DEFAULT);
    let tile = win.tiles[500];
    let size = Size::new(20.0, 10.0);
    win.phases.lease().body_mut::<Tile>(tile).unwrap().size = size;
    win.phases
        .lease()
        .dirty(tile, LaneBits::from_bits(1 << MEASURE));
    win.frame();
    let (_, y) = win.centre(500);
    assert_eq!(win.probe(15.0, y).0, Some(tile));
    let (_, y) = win.centre(501);
    assert_eq!(win.probe(15.0, y).0, None);
    assert_eq!(win.probe(5.0, y).0, Some(win.tiles[501]));
}

/// Over a stack the last child takes the hit, and a card brought to the
/// front takes the next one, before its parent's rebuild and after it.
#[test]
fn the_top_of_a_stack_takes_the_hit() {
    let mut win = Win::new(Shape::Stack, 40, HitIndex::DEFAULT);
    assert_eq!(win.phases.hit_indexes(), 1);
    assert_eq!(win.probe(5.0, 5.0).0, win.tiles.last().copied());
    let card = win.tiles[0];
    win.phases.lease().move_to(card, At::End).unwrap();
    assert_eq!(win.probe(5.0, 5.0).0, Some(card), "before the rebuild");
    win.frame();
    assert_eq!(win.probe(5.0, 5.0).0, Some(card), "after it");
    assert_eq!(win.phases.hit_indexes(), 1);
}

/// What `mutant` makes of a window's hit at the point `run` gives, and
/// what the window answers unplanted, which must be the node `run` names.
#[cfg(feature = "mutants")]
fn planted(
    mutant: HitMutant,
    shape: Shape,
    run: impl Fn(&mut Win) -> (f32, f32, NodeId),
) -> (Option<NodeId>, Option<NodeId>) {
    let answer = |plant: bool| {
        let mut win = Win::new(shape, 40, HitIndex::DEFAULT);
        if plant {
            win.phases.plant_hits(mutant);
        }
        let (x, y, want) = run(&mut win);
        let found = win.probe(x, y).0;
        assert!(
            plant || found == Some(want),
            "unplanted: {found:?}, not {want:?}"
        );
        found
    };
    (answer(true), answer(false))
}

/// The later sibling is on top: the index takes the later half first.
#[test]
#[cfg(feature = "mutants")]
fn a_query_that_takes_the_earlier_half_first_is_caught() {
    let (planted, right) = planted(HitMutant::Reversed, Shape::Stack, |win| {
        (5.0, 5.0, *win.tiles.last().unwrap())
    });
    assert_ne!(planted, right);
}

/// A card brought to the front between frames, past a card mounted since
/// the last one, takes the next click: the index cannot follow that move,
/// so its parent scans until the rebuild.
#[test]
#[cfg(feature = "mutants")]
fn an_answer_from_a_restructured_index_is_caught() {
    let (planted, right) = planted(HitMutant::RestructuredAnswers, Shape::Stack, |win| {
        win.mount(At::End, 0);
        let card = win.tiles[0];
        win.phases.lease().move_to(card, At::End).unwrap();
        (5.0, 5.0, card)
    });
    assert_ne!(planted, right);
}

/// A card near the top brought to the front between frames takes the next
/// click: the move, of 5 places, within the budget, must shift the index's
/// leaves.
#[test]
#[cfg(feature = "mutants")]
fn a_missing_shift_is_caught() {
    let (planted, right) = planted(HitMutant::NoShift, Shape::Stack, |win| {
        let card = win.tiles[35];
        win.phases.lease().move_to(card, At::End).unwrap();
        (5.0, 5.0, card)
    });
    assert_ne!(planted, right);
}

/// A tile moved 5 places down and widened in one frame takes a click in
/// the width it gained: the shift must move the slots, or the frame's
/// refit skips its leaf, whose box and unions keep the old width. (A move
/// alone hides it: a leaf is decided by its own rect, and the unions over
/// the stale boxes still cover the column.)
#[test]
#[cfg(feature = "mutants")]
fn a_shift_that_keeps_the_slots_is_caught() {
    let (planted, right) = planted(HitMutant::ShiftKeepsSlots, Shape::Column, |win| {
        move_tile(win, 10, 15);
        let tile = win.tiles[15];
        win.phases.lease().body_mut::<Tile>(tile).unwrap().size = Size::new(20.0, 10.0);
        win.phases
            .lease()
            .dirty(tile, LaneBits::from_bits(1 << MEASURE));
        win.frame();
        let (_, y) = win.centre(15);
        (15.0, y, tile)
    });
    assert_ne!(planted, right);
}

/// A shifted board's leaves must move with it.
#[test]
#[cfg(feature = "mutants")]
fn a_missing_refit_is_caught() {
    let (planted, right) = planted(HitMutant::NoRefit, Shape::Column, |win| {
        let root = win.phases.root();
        win.phases.lease().body_mut::<Board>(root).unwrap().shift = 100.0;
        win.phases
            .lease()
            .dirty(root, LaneBits::from_bits(1 << PLACE));
        win.frame();
        let (x, y) = win.centre(0);
        (x, y, win.tiles[0])
    });
    assert_ne!(planted, right);
}

/// A tile mounted first moves every other down a row: the index must be
/// rebuilt.
#[test]
#[cfg(feature = "mutants")]
fn a_missing_rebuild_is_caught() {
    let (planted, right) = planted(HitMutant::NoRebuild, Shape::Column, |win| {
        let tile = win.mount(At::Start, 0);
        win.frame();
        win.tiles.insert(0, tile);
        let (x, y) = win.centre(0);
        (x, y, tile)
    });
    assert_ne!(planted, right);
}

/// An unmounted tile's slot, reused by a node under another parent, keeps
/// its old column: a refit must check the leaf is still its node.
#[test]
#[cfg(feature = "mutants")]
fn a_refit_of_a_stale_leaf_is_caught() {
    let (planted, right) = planted(HitMutant::StaleLeaf, Shape::Column, |win| {
        let holder = win.mount(At::End, 0);
        win.frame();
        let gone = win.tiles.remove(5);
        win.phases.lease().unmount(gone).unwrap();
        win.frame();
        let spec = MountSpec::new(NodeKind::new(1));
        let tile = Tile {
            size: Size::new(10.0, 10.0),
        };
        let reused = win.phases.lease().mount(Some(holder), At::End, spec, tile);
        assert_eq!(reused.unwrap().index(), gone.index(), "the slot is reused");
        win.frame();
        let (x, y) = win.centre(5);
        (x, y, win.tiles[5])
    });
    assert_ne!(planted, right);
}
