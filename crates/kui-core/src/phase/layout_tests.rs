//! Measure and Place: the cutoff and the climb, first commits,
//! unmeasured children, roots, the device grid, a scale change, the moved
//! and resized lists, the parent marks, F-9, the double commit and the
//! depth cap.

use std::cell::Cell;

use kui_records::DeltaCapacity;

use super::*;
use crate::cells::Local;

crate::state! {
    /// What the test nodes read: wanted sizes and switches.
    struct Wants {
        sizes: Box<[Local<(f32, f32)>]>,
        flags: Box<[Local<bool>]>,
    }
}

/// How a [`Boxy`] constrains its children.
#[derive(Debug, Clone, Copy)]
enum Rule {
    /// Under its own constraints, loosened.
    Loose,
    /// Exactly this size.
    Tight(Size),
    /// As wide as its max, as tall as they like.
    Width,
    /// Exactly as wide as size local `k`'s width, as tall as they like.
    WidthFrom(usize),
}

/// A test node: a column. It measures its children under its rule, one
/// under the other, and is as wide as the widest and as tall as all of
/// them, plus its own wanted size (size local `want`), or as wide as its
/// max when it fills. It places them one under the other.
struct Boxy {
    st: StateId<Wants>,
    rule: Rule,
    want: Option<usize>,
    fill: bool,
    /// While flag local `k` is set, it does not measure its first child.
    skip: Option<usize>,
    /// It measures its first child twice.
    twice: bool,
    /// It measures to NaN.
    nan: bool,
    /// It places its children this far from its left.
    left: f32,
    measures: Cell<u32>,
    places: u32,
}

impl Boxy {
    const fn new(st: StateId<Wants>) -> Self {
        Self {
            st,
            rule: Rule::Loose,
            want: None,
            fill: false,
            skip: None,
            twice: false,
            nan: false,
            left: 0.0,
            measures: Cell::new(0),
            places: 0,
        }
    }

    const fn rule(self, rule: Rule) -> Self {
        Self { rule, ..self }
    }

    const fn want(self, k: usize) -> Self {
        Self {
            want: Some(k),
            ..self
        }
    }

    const fn fill(self) -> Self {
        Self { fill: true, ..self }
    }

    const fn skip(self, k: usize) -> Self {
        Self {
            skip: Some(k),
            ..self
        }
    }

    const fn left(self, left: f32) -> Self {
        Self { left, ..self }
    }
}

impl Body for Boxy {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.measures.set(self.measures.get() + 1);
        let wants = rd.state(self.st);
        let c = cx.constraints();
        let column = |width: f32| Constraints {
            min: Size::new(width, 0.0),
            max: Size::new(width, f32::INFINITY),
        };
        let inner = match self.rule {
            Rule::Loose => c.loosen(),
            Rule::Tight(size) => Constraints::tight(size),
            Rule::Width => column(c.max.width),
            Rule::WidthFrom(k) => column(rd.local(&wants.sizes[k]).0),
        };
        let skip = self.skip.is_some_and(|k| *rd.local(&wants.flags[k]));
        let mut size = Size::ZERO;
        let mut child = cx.first_child();
        let mut first = true;
        while let Some(at) = child {
            if !(first && skip) {
                let measured = cx.measure(at, inner);
                if first && self.twice {
                    cx.measure(at, inner);
                }
                size = Size::new(
                    size.width.max(measured.width),
                    size.height + measured.height,
                );
            }
            first = false;
            child = cx.next_sibling(at);
        }
        if let Some(k) = self.want {
            let (width, height) = *rd.local(&wants.sizes[k]);
            size = Size::new(size.width.max(width), size.height + height);
        }
        if self.fill {
            size.width = c.max.width;
        }
        if self.nan {
            size.width = f32::NAN;
        }
        size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        self.places += 1;
        let mut y = 0.0;
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.place(at, self.left, y);
            y += cx.child_size(at).height;
            child = cx.next_sibling(at);
        }
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

/// A window of `()` (the window's root: the stack rule) laid out in a
/// viewport, with the wants.
struct Lay {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Wants>,
}

impl Lay {
    fn new(width: u32, height: u32, scale: f32) -> Self {
        let config = Config {
            cells: 64,
            nodes: 64,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(width, height, scale);
        let st = phases.lease().insert_state(|cx| Wants {
            sizes: (0..8).map(|_| cx.local((0.0, 0.0))).collect(),
            flags: (0..4).map(|_| cx.local(false)).collect(),
        });
        let mut lay = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
        };
        lay.frame();
        lay
    }

    /// Mount `body` under `parent`, with a segment: the tests count its
    /// Paint runs, and Paint runs only on a node with one.
    fn mount(&mut self, parent: Option<NodeId>, body: Boxy) -> NodeId {
        let spec = MountSpec::new(NodeKind::new(1)).segment(crate::node::SegmentSpec::default());
        self.phases
            .lease()
            .mount(parent, At::End, spec, body)
            .expect("a mount")
    }

    /// One frame; returns its visits.
    fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }

    fn want(&mut self, k: usize, width: f32, height: f32) {
        let st = self.st;
        self.phases.lease().update(st, |wants, marks| {
            wants.sizes[k].set(marks, (width, height));
        });
    }

    fn flag(&mut self, k: usize, on: bool) {
        let st = self.st;
        self.phases.lease().update(st, |wants, marks| {
            wants.flags[k].set(marks, on);
        });
    }

    fn rect(&self, node: NodeId) -> [f32; 4] {
        self.phases.rect(node).expect("a mounted node")
    }

    fn boxy(&self, node: NodeId) -> &Boxy {
        self.phases.body::<Boxy>(node).expect("a boxy")
    }

    fn measures(&self, node: NodeId) -> u32 {
        self.boxy(node).measures.get()
    }
}

/// A leaf under a parent whose own size is tight (a root): its size change
/// runs it and its parent, and the parent's unchanged size stops the
/// climb. Under tight constraints of its own the leaf cannot change size,
/// so the climb stops at it.
#[test]
fn a_size_change_stops_at_a_tight_parent() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let root = lay.mount(None, Boxy::new(st));
    let leaf = lay.mount(Some(root), Boxy::new(st).want(0));
    lay.want(0, 30.0, 20.0);
    lay.frame();
    assert_eq!(
        lay.rect(root),
        [0.0, 0.0, 800.0, 600.0],
        "a root fills the viewport"
    );
    assert_eq!(lay.rect(leaf), [0.0, 0.0, 30.0, 20.0]);
    lay.want(0, 40.0, 25.0);
    let step = lay.frame();
    assert_eq!(step.lane(MEASURE), 2, "the leaf and its parent: {step:?}");
    assert_eq!(step.lane(PAINT), 1, "the resized leaf repaints: {step:?}");
    assert_eq!(step.layout_hits(), 1, "the parent's commit of the leaf");
    assert_eq!(lay.rect(leaf), [0.0, 0.0, 40.0, 25.0]);
    assert_eq!(lay.phases.resized(), [leaf]);
    // A tight child cannot change size: one visit.
    let fixed = lay.mount(
        None,
        Boxy::new(st).rule(Rule::Tight(Size::new(100.0, 40.0))),
    );
    let pinned = lay.mount(Some(fixed), Boxy::new(st).want(1));
    lay.frame();
    lay.want(1, 70.0, 10.0);
    let step = lay.frame();
    assert_eq!(step.lane(MEASURE), 1, "the boundary: {step:?}");
    assert_eq!(lay.rect(pinned), [0.0, 0.0, 100.0, 40.0]);
    assert!(lay.phases.resized().is_empty());
    assert_eq!((step.lane(PLACE), step.lane(PAINT)), (0, 0));
}

/// A leaf's size change climbs through every shrink-wrapping column to
/// the root, whose tight size stops it; each runs once, and a steady frame
/// runs nothing.
#[test]
fn a_size_change_climbs_to_the_root() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let window = lay.phases.root();
    let outer = lay.mount(Some(window), Boxy::new(st));
    let inner = lay.mount(Some(outer), Boxy::new(st));
    let leaf = lay.mount(Some(inner), Boxy::new(st).want(0));
    lay.want(0, 30.0, 20.0);
    lay.frame();
    let before = [outer, inner, leaf].map(|node| lay.measures(node));
    lay.want(0, 31.0, 20.0);
    let step = lay.frame();
    assert_eq!(
        step.lane(MEASURE),
        4,
        "leaf, inner, outer, window: {step:?}"
    );
    assert_eq!(
        [outer, inner, leaf].map(|node| lay.measures(node)),
        before.map(|n| n + 1)
    );
    for node in [outer, inner, leaf] {
        assert_eq!(lay.rect(node), [0.0, 0.0, 31.0, 20.0]);
    }
    assert_eq!(lay.phases.resized(), [leaf, inner, outer]);
    let step = lay.frame();
    assert_eq!(step.total(), 0, "a steady frame: {step:?}");
    assert_eq!((step.layout_hits(), step.placements()), (0, 0));
}

/// A scale change is taken by the Measure pass of the frame it was made
/// in, though a window with no root lists no Measure: it does not wait for
/// a later frame's pass. The control: a frame with no Measure listed and
/// no scale change leaves the flags clear.
#[test]
fn a_scale_change_is_taken_in_its_frame_with_no_measure_listed() {
    let mut lay = Lay::new(800, 600, 1.0);
    let window = lay.phases.root();
    lay.phases.lease().unmount(window).expect("an unmount");
    lay.frame();
    lay.frame();
    assert!(!lay.phases.layout.rescale && !lay.phases.layout.rescaled);
    lay.phases.set_viewport(800, 600, 2.0);
    assert!(lay.phases.tree.work.is_empty(MEASURE), "no root is listed");
    assert!(lay.phases.layout.rescale);
    lay.frame();
    assert!(!lay.phases.layout.rescale, "taken in its frame");
    assert!(!lay.phases.layout.all_miss && !lay.phases.layout.rescaled);
}

/// A subtree mounted in one lease is committed through both new levels in
/// its first frame: each runs once, nested, and runs Place and Paint.
#[test]
fn a_first_commit_through_two_new_levels_marks_place_and_paint() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let window = lay.phases.root();
    lay.want(0, 12.0, 8.0);
    lay.frame();
    let parent = lay.mount(Some(window), Boxy::new(st).want(1));
    let child = lay.mount(Some(parent), Boxy::new(st).want(0));
    let step = lay.frame();
    assert_eq!(step.lane(PAINT), 2, "the parent and the child: {step:?}");
    assert_eq!((lay.measures(parent), lay.measures(child)), (1, 1));
    assert_eq!(lay.boxy(parent).places, 1);
    assert_eq!(lay.rect(child), [0.0, 0.0, 12.0, 8.0]);
    assert_eq!(lay.rect(parent), [0.0, 0.0, 12.0, 8.0]);
    let resized = lay.phases.resized();
    assert!(resized.contains(&parent) && resized.contains(&child));
    assert_eq!(
        lay.phases.constraints(child),
        Some(Constraints::loose(Size::new(800.0, 600.0)))
    );
}

#[test]
#[should_panic(expected = "measured twice in one run")]
fn measuring_a_child_twice_in_one_run_panics() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let parent = lay.mount(
        None,
        Boxy {
            twice: true,
            ..Boxy::new(st)
        },
    );
    lay.mount(Some(parent), Boxy::new(st));
    lay.frame();
}

/// A child its parent stops measuring is unmeasured with its subtree:
/// size 0, no constraints, resized; its own change runs nothing and
/// climbs nowhere. Measured again, it comes back.
#[test]
fn a_child_the_parent_stops_measuring_gets_size_0_and_stops_climbing() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let parent = lay.mount(None, Boxy::new(st).skip(0));
    let child = lay.mount(Some(parent), Boxy::new(st).want(0));
    let grandchild = lay.mount(Some(child), Boxy::new(st).want(1));
    let sibling = lay.mount(Some(parent), Boxy::new(st).want(2));
    lay.want(0, 10.0, 10.0);
    lay.want(1, 5.0, 5.0);
    lay.want(2, 7.0, 7.0);
    lay.frame();
    assert_eq!(lay.rect(sibling), [0.0, 15.0, 7.0, 7.0]);
    lay.flag(0, true);
    lay.frame();
    for node in [child, grandchild] {
        assert_eq!(lay.rect(node), [0.0; 4], "{node:?}");
        assert_eq!(lay.phases.constraints(node), None);
        assert!(lay.phases.resized().contains(&node));
    }
    assert_eq!(lay.rect(sibling), [0.0, 0.0, 7.0, 7.0], "moved up");
    assert_eq!(lay.phases.moved(), [sibling]);
    let runs = lay.measures(parent);
    lay.want(1, 50.0, 50.0);
    let step = lay.frame();
    assert_eq!(step.lane(MEASURE), 0, "unmeasured: {step:?}");
    assert_eq!(lay.measures(parent), runs, "no climb");
    lay.flag(0, false);
    lay.frame();
    assert_eq!(lay.rect(grandchild), [0.0, 0.0, 50.0, 50.0]);
    assert_eq!(lay.rect(child), [0.0, 0.0, 50.0, 60.0]);
    assert_eq!(lay.rect(sibling), [0.0, 60.0, 7.0, 7.0]);
}

/// An unmeasured child keeps its offset: neither the unmeasure nor its
/// next measure lists it or its subtree as moved.
#[test]
fn an_unmeasured_child_keeps_its_offset() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let parent = lay.mount(None, Boxy::new(st).skip(0).left(3.0));
    let child = lay.mount(Some(parent), Boxy::new(st).want(0).left(2.0));
    let grandchild = lay.mount(Some(child), Boxy::new(st).want(1));
    lay.want(0, 10.0, 10.0);
    lay.want(1, 5.0, 5.0);
    lay.frame();
    let shown = |lay: &Lay| (lay.rect(child), lay.rect(grandchild));
    let measured = ([3.0, 0.0, 10.0, 15.0], [2.0, 0.0, 5.0, 5.0]);
    assert_eq!(shown(&lay), measured);
    lay.flag(0, true);
    lay.frame();
    assert_eq!(
        shown(&lay),
        ([3.0, 0.0, 0.0, 0.0], [2.0, 0.0, 0.0, 0.0]),
        "size 0, offset kept"
    );
    assert!(lay.phases.moved().is_empty(), "{:?}", lay.phases.moved());
    lay.flag(0, false);
    lay.frame();
    assert_eq!(shown(&lay), measured);
    assert!(lay.phases.moved().is_empty(), "{:?}", lay.phases.moved());
}

/// Every root is laid out under the viewport, at the origin.
#[test]
fn a_second_root_is_laid_out_under_the_viewport() {
    let mut lay = Lay::new(640, 480, 1.0);
    let st = lay.st;
    let root = lay.mount(None, Boxy::new(st).want(0));
    lay.frame();
    assert_eq!(lay.rect(root), [0.0, 0.0, 640.0, 480.0]);
    assert_eq!(lay.rect(lay.phases.root()), [0.0, 0.0, 640.0, 480.0]);
    assert_eq!(
        lay.phases.constraints(root),
        Some(Constraints::tight(Size::new(640.0, 480.0)))
    );
    lay.phases.set_viewport(642, 480, 1.0);
    let step = lay.frame();
    assert_eq!(step.lane(MEASURE), 2, "both roots: {step:?}");
    assert_eq!(lay.rect(root), [0.0, 0.0, 642.0, 480.0]);
}

/// At scale 1, 1.5 and 2 every size, offset and constraint is a whole
/// number of device pixels, and equal inputs give equal bits.
#[test]
fn layout_lies_on_the_device_grid() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let mut lay = Lay::new(1001, 751, scale);
        let st = lay.st;
        let column = lay.mount(None, Boxy::new(st).rule(Rule::Width));
        let leaves: Vec<NodeId> = (0..4)
            .map(|k| lay.mount(Some(column), Boxy::new(st).want(k % 2)))
            .collect();
        lay.want(0, 10.3, 7.77);
        lay.want(1, 3.1, 0.6);
        lay.frame();
        let on_grid = |value: f32| {
            let pixels = value * scale;
            (pixels - pixels.round()).abs() < 1e-3
        };
        for &node in leaves.iter().chain(std::iter::once(&column)) {
            let rect = lay.rect(node);
            assert!(rect.iter().all(|&v| on_grid(v)), "{scale}: {rect:?}");
            let c = lay.phases.constraints(node).expect("measured");
            assert!(on_grid(c.min.width) && on_grid(c.max.width), "{c:?}");
        }
        assert_eq!(
            lay.rect(leaves[0])[2..],
            lay.rect(leaves[2])[2..],
            "equal bits"
        );
        let viewport = lay.phases.viewport();
        assert!(on_grid(viewport.width) && on_grid(viewport.height));
    }
}

/// A NaN size takes the constraints' min in a release build.
#[test]
#[cfg(not(debug_assertions))]
fn a_nan_size_takes_the_min() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let parent = lay.mount(None, Boxy::new(st).rule(Rule::Width));
    let leaf = lay.mount(
        Some(parent),
        Boxy {
            nan: true,
            ..Boxy::new(st)
        },
    );
    lay.frame();
    assert_eq!(lay.rect(leaf), [0.0, 0.0, 800.0, 0.0]);
}

/// A NaN size stops a debug build.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "a size must be finite")]
fn a_nan_size_stops_a_debug_build() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    lay.mount(
        None,
        Boxy {
            nan: true,
            ..Boxy::new(st)
        },
    );
    lay.frame();
}

/// A scale change with the same logical size relayouts every node once:
/// each counts as resized, and an offset of 24.5 at 2x is rounded again at
/// 1x. The committed constraints stay readable before the frame, and the
/// frame after runs nothing.
#[test]
fn a_scale_change_relayouts_once_and_keeps_constraints_answering() {
    let mut lay = Lay::new(1600, 1200, 2.0);
    let st = lay.st;
    let column = lay.mount(None, Boxy::new(st).rule(Rule::Width));
    let first = lay.mount(Some(column), Boxy::new(st).want(0));
    let second = lay.mount(Some(column), Boxy::new(st).want(1));
    lay.want(0, 10.0, 24.5);
    lay.want(1, 10.0, 3.0);
    lay.frame();
    assert_eq!(lay.rect(second), [0.0, 24.5, 800.0, 3.0]);
    let committed = lay.phases.constraints(first);
    lay.phases.set_viewport(800, 600, 1.0);
    assert_eq!(lay.phases.constraints(first), committed, "readable");
    let step = lay.frame();
    let nodes = lay.phases.nodes().len() as u64;
    assert_eq!(step.lane(MEASURE), nodes, "each node once: {step:?}");
    assert_eq!(lay.phases.resized().len() as u64, nodes);
    assert_eq!(
        lay.rect(first),
        [0.0, 0.0, 800.0, 25.0],
        "24.5 rounds again"
    );
    assert_eq!(lay.rect(second), [0.0, 25.0, 800.0, 3.0]);
    assert_eq!(lay.frame().total(), 0);
    // A leaf that grows in the frame of a scale change runs once too: only
    // the roots run in place.
    lay.phases.set_viewport(1600, 1200, 2.0);
    lay.want(1, 10.0, 4.0);
    let step = lay.frame();
    assert_eq!(step.lane(MEASURE), nodes, "each node once: {step:?}");
    assert_eq!(lay.measures(second), 3);
    assert_eq!(lay.rect(second), [0.0, 24.5, 800.0, 4.0]);
}

/// The outermost run's count wraps to 1 and forgets every stamp, so a
/// stamp from before the wrap never reads as measured in this run.
#[test]
fn the_run_count_wraps_and_forgets_its_stamps() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let parent = lay.mount(None, Boxy::new(st));
    let a = lay.mount(Some(parent), Boxy::new(st).want(0));
    let b = lay.mount(Some(parent), Boxy::new(st).want(1));
    let c = lay.mount(Some(parent), Boxy::new(st));
    lay.frame();
    // The parent's run was the second: its children carry stamp 2.
    assert_eq!(lay.phases.tree.entries[c.index() as usize].run, 2);
    lay.phases.layout.run = u32::MAX - 1;
    lay.want(0, 10.0, 10.0);
    lay.want(1, 10.0, 20.0);
    lay.frame();
    assert_eq!(
        lay.phases.layout.run, 2,
        "a and b at MAX and 1, the parent 2"
    );
    assert_eq!(lay.rect(a), [0.0, 0.0, 10.0, 10.0]);
    assert_eq!(lay.rect(b), [0.0, 10.0, 10.0, 20.0]);
    assert_eq!(lay.rect(c), [0.0, 30.0, 0.0, 0.0]);
}

/// The frame count wraps to 1 and forgets the layout stamps, so a node
/// last touched in frame 1 is noted again in the new frame 1.
#[test]
fn the_frame_count_wraps_and_forgets_the_layout_stamps() {
    let mut lay = Lay::new(800, 600, 1.0);
    let window = lay.phases.root();
    assert_eq!(lay.phases.tree.entries[window.index() as usize].touched, 1);
    lay.phases.number = u32::MAX;
    lay.phases.set_viewport(640, 480, 1.0);
    lay.frame();
    assert_eq!(lay.phases.number, 1);
    assert_eq!(lay.phases.resized(), [window]);
    assert_eq!(lay.rect(window), [0.0, 0.0, 640.0, 480.0]);
}

/// A leaf that grows resizes itself, its column and the column's parent,
/// and moves the sibling below it: each listed once. The sibling's rect
/// from the window adds the column's offset.
#[test]
fn the_moved_and_resized_lists_name_each_node_once() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let window = lay.phases.root();
    let outer = lay.mount(Some(window), Boxy::new(st).left(4.0));
    let column = lay.mount(Some(outer), Boxy::new(st));
    let leaf = lay.mount(Some(column), Boxy::new(st).want(0));
    let below = lay.mount(Some(column), Boxy::new(st).want(1));
    lay.want(0, 10.0, 10.0);
    lay.want(1, 10.0, 10.0);
    lay.frame();
    lay.want(0, 10.0, 14.0);
    lay.frame();
    assert_eq!(lay.phases.resized(), [leaf, column, outer]);
    assert_eq!(lay.phases.moved(), [below]);
    assert_eq!(lay.rect(below), [0.0, 14.0, 10.0, 10.0]);
    assert_eq!(lay.phases.abs_rect(below), Some([4.0, 14.0, 10.0, 10.0]));
    lay.frame();
    assert!(lay.phases.resized().is_empty() && lay.phases.moved().is_empty());
}

/// At the Place→Paint boundary of the frame that moved them, `moved()`
/// names the moved nodes already (Paint's records read it there), and
/// Paint and Props add none.
#[test]
fn the_moves_are_complete_when_paint_starts() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let column = lay.mount(None, Boxy::new(st));
    let leaf = lay.mount(Some(column), Boxy::new(st).want(0));
    let below = lay.mount(Some(column), Boxy::new(st).want(1));
    lay.want(0, 10.0, 10.0);
    lay.want(1, 10.0, 10.0);
    lay.frame();
    lay.want(0, 10.0, 14.0);
    lay.phases.begin(false);
    lay.phases.lay_out(false, &mut lay.delta);
    assert_eq!(lay.phases.moved(), [below], "at the boundary");
    assert_eq!(lay.rect(below), [0.0, 14.0, 10.0, 10.0]);
    lay.phases.lanes(PAINT..=PROPS, false, &mut lay.delta);
    lay.delta.reset();
    assert_eq!(lay.phases.moved(), [below], "after Paint and Props");
    assert_eq!(lay.boxy(leaf).places, 2, "the grown leaf placed again");
    lay.frame();
    assert!(lay.phases.moved().is_empty(), "the next frame starts empty");
}

/// A mount, an unmount and an order-changing move run the parent's
/// Measure and Place; a move that keeps the order runs nothing.
#[test]
fn a_mount_an_unmount_and_a_move_mark_the_parent() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let parent = lay.mount(None, Boxy::new(st));
    let a = lay.mount(Some(parent), Boxy::new(st).want(0));
    let b = lay.mount(Some(parent), Boxy::new(st).want(1));
    lay.want(0, 10.0, 10.0);
    lay.want(1, 10.0, 20.0);
    lay.frame();
    let runs = |lay: &Lay| (lay.measures(parent), lay.boxy(parent).places);
    let (measures, places) = runs(&lay);
    let c = lay.mount(Some(parent), Boxy::new(st));
    lay.frame();
    assert_eq!(runs(&lay), (measures + 1, places + 1), "a mount");
    lay.phases.lease().unmount(c).unwrap();
    lay.frame();
    assert_eq!(runs(&lay), (measures + 2, places + 2), "an unmount");
    lay.phases.lease().move_to(b, At::Start).unwrap();
    lay.frame();
    assert_eq!(runs(&lay), (measures + 3, places + 3), "a move");
    assert_eq!(lay.rect(a), [0.0, 20.0, 10.0, 10.0]);
    lay.phases.lease().move_to(b, At::Before(a)).unwrap();
    assert!(!lay.phases.wants_frame(), "the order is unchanged");
    lay.frame();
    assert_eq!(runs(&lay), (measures + 3, places + 3));
}

/// A parent and its subtree under three widths in three frames, c1, c2
/// and c1 (A5's sidebar, 180 and 189), a filling grandchild below: each
/// frame's rects are its width's (F-9).
fn sidebar_widths(lay: &mut Lay) -> Vec<f32> {
    let st = lay.st;
    let sidebar = lay.mount(None, Boxy::new(st).rule(Rule::WidthFrom(0)));
    let child = lay.mount(Some(sidebar), Boxy::new(st).rule(Rule::Width).fill());
    let grandchild = lay.mount(Some(child), Boxy::new(st).fill().want(1));
    lay.want(1, 0.0, 10.0);
    [180.0, 189.0, 180.0]
        .into_iter()
        .map(|width| {
            lay.want(0, width, 0.0);
            lay.frame();
            assert_eq!(lay.rect(child)[2], lay.rect(grandchild)[2]);
            lay.rect(grandchild)[2]
        })
        .collect()
}

#[test]
fn a_commit_under_constraints_seen_before_lays_out_again() {
    let mut lay = Lay::new(800, 600, 1.0);
    assert_eq!(sidebar_widths(&mut lay), [180.0, 189.0, 180.0]);
}

/// The control: a commit that hits the commit before last leaves the
/// subtree laid out at the other width.
#[test]
#[cfg(feature = "mutants")]
fn a_commit_that_hits_the_commit_before_last_is_wrong() {
    let mut lay = Lay::new(800, 600, 1.0);
    lay.phases.plant_layout(LayoutMutant::CommitHitsPrevious);
    let widths =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sidebar_widths(&mut lay)));
    assert!(
        !widths.is_ok_and(|widths| widths == [180.0, 189.0, 180.0]),
        "the planted bug went unseen"
    );
}

/// A chain's nested first commits record each node's Measure reads, and a
/// change re-runs them all in place, every read list committed.
#[test]
fn nested_runs_commit_their_read_lists() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let mut parent = None;
    let chain: Vec<NodeId> = (0..6)
        .map(|_| {
            let node = lay.mount(parent, Boxy::new(st).want(0));
            parent = Some(node);
            node
        })
        .collect();
    lay.frame();
    for &node in &chain {
        assert_eq!(lay.phases.reads(node, MEASURE).count(), 1, "{node:?}");
    }
    lay.phases.check_edges().unwrap();
    let writes = lay.phases.visits().edge_writes();
    lay.want(0, 3.0, 1.0);
    let step = lay.frame();
    assert_eq!(step.lane(MEASURE), 6);
    assert_eq!(lay.phases.visits().edge_writes(), writes, "the same reads");
    assert_eq!(lay.rect(chain[5]), [0.0, 0.0, 3.0, 1.0]);
    assert_eq!(lay.rect(chain[1]), [0.0, 0.0, 3.0, 5.0]);
    lay.phases.check_edges().unwrap();
}

/// A tree deeper than the cap panics on its first layout, naming the cap,
/// on a thread with the UI thread's stack (macOS's main thread: 8 MB).
#[test]
fn a_tree_past_the_nesting_cap_panics_naming_it() {
    let outcome = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let mut lay = Lay::new(800, 600, 1.0);
            let st = lay.st;
            let mut parent = None;
            for _ in 0..=MAX_NESTING {
                parent = Some(lay.mount(parent, Boxy::new(st)));
            }
            lay.frame();
        })
        .expect("a thread")
        .join();
    let message = outcome.expect_err("a panic");
    let text = message
        .downcast_ref::<String>()
        .map(String::as_str)
        .unwrap_or_default();
    assert!(text.contains("past the cap of 1024 levels"), "{text}");
}
