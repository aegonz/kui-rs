//! The hit index: the floors at 1k, 10k and 100k children in a column, a
//! grid and a wrap (the control: the index off), the tail rule, the
//! index's answers against the scan's, and the planted bugs it must not
//! hide.

use kui_records::DeltaCapacity;

use super::*;
use crate::input::Point;

/// Tiles' pitch in the column and the grid: 10 points and a 2-point gap.
const PITCH: f32 = 12.0;
/// The wrap's line width.
const LINE: f32 = 1200.0;
/// The wrap's tile widths, in turn.
const WIDTHS: [f32; 5] = [8.0, 10.0, 14.0, 20.0, 6.0];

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
            nodes: tiles + 8,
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

/// What `mutant` makes of a window's hit at the end of `run`, and what the
/// window answers unplanted.
#[cfg(feature = "mutants")]
fn planted(
    mutant: HitMutant,
    shape: Shape,
    run: impl Fn(&mut Win) -> (f32, f32),
) -> (Option<NodeId>, Option<NodeId>) {
    let answer = |plant: bool| {
        let mut win = Win::new(shape, 40, HitIndex::DEFAULT);
        if plant {
            win.phases.plant_hits(mutant);
        }
        let (x, y) = run(&mut win);
        win.probe(x, y).0
    };
    (answer(true), answer(false))
}

/// The later sibling is on top: the index takes the later half first.
#[test]
#[cfg(feature = "mutants")]
fn a_query_that_takes_the_earlier_half_first_is_caught() {
    let (planted, right) = planted(HitMutant::Reversed, Shape::Stack, |_| (5.0, 5.0));
    assert_ne!(planted, right);
}

/// A card brought to the front between frames takes the next click: its
/// parent scans until the rebuild.
#[test]
#[cfg(feature = "mutants")]
fn an_answer_from_a_restructured_index_is_caught() {
    let (planted, right) = planted(HitMutant::RestructuredAnswers, Shape::Stack, |win| {
        let card = win.tiles[0];
        win.phases.lease().move_to(card, At::End).unwrap();
        (5.0, 5.0)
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
        win.centre(0)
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
        win.centre(0)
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
        win.centre(5)
    });
    assert_ne!(planted, right);
}
