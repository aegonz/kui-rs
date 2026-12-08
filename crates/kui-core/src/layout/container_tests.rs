//! The containers on a window's phases: flex shares and alignment in
//! whole device pixels, one commit a child, parent data, the sidebar's
//! 180 and 189 toggle (F-9), the single-box containers, baselines and the
//! grid.

use std::cell::Cell;

use kui_records::{DeltaCapacity, FrameDelta};

use super::*;
use crate::cells::Local;
use crate::node::{MountSpec, NodeError, NodeId, NodeKind};
use crate::phase::{Body, Config, MEASURE, MeasureCx, PLACE, Phases, Rd, StateId, lane};
use crate::slots::At;
use crate::visits::Visits;

crate::state! {
    /// What the leaves read: wanted sizes.
    struct Wants {
        sizes: Box<[Local<(f32, f32)>]>,
    }
}

/// A leaf of the wanted size its size local names, within its
/// constraints; as wide as its max when it fills.
struct Leaf {
    st: StateId<Wants>,
    k: usize,
    fill: bool,
    measures: Cell<u32>,
}

impl Body for Leaf {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.measures.set(self.measures.get() + 1);
        let (width, height) = *rd.local(&rd.state(self.st).sizes[self.k]);
        let c = cx.constraints();
        let width = if self.fill && c.max.width.is_finite() {
            c.max.width
        } else {
            width
        };
        c.constrain(Size::new(width, height))
    }
}

/// A leaf of the wanted size size local `k` names, within its
/// constraints, that declares size local `base`'s width as its baseline.
struct Based {
    st: StateId<Wants>,
    k: usize,
    base: usize,
}

impl Body for Based {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let wants = rd.state(self.st);
        let (width, height) = *rd.local(&wants.sizes[self.k]);
        cx.set_baseline(rd.local(&wants.sizes[self.base]).0);
        cx.constraints().constrain(Size::new(width, height))
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

/// A window laid out in a viewport, with the wants.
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
        });
        let mut lay = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
        };
        lay.frame();
        lay
    }

    fn mount(&mut self, parent: Option<NodeId>, body: impl Body) -> NodeId {
        self.phases
            .lease()
            .mount(parent, At::End, MountSpec::new(NodeKind::new(1)), body)
            .expect("a mount")
    }

    /// A leaf of size local `k` under `parent`.
    fn leaf(&mut self, parent: NodeId, k: usize) -> NodeId {
        let st = self.st;
        self.mount(
            Some(parent),
            Leaf {
                st,
                k,
                fill: false,
                measures: Cell::new(0),
            },
        )
    }

    /// A leaf of size local `k` under `parent` with flex `data`.
    fn flexed(&mut self, parent: NodeId, k: usize, data: ParentData) -> NodeId {
        let leaf = self.leaf(parent, k);
        self.phases
            .lease()
            .set_parent_data(leaf, data)
            .expect("mounted");
        leaf
    }

    fn want(&mut self, k: usize, width: f32, height: f32) {
        let st = self.st;
        self.phases.lease().update(st, |wants, marks| {
            wants.sizes[k].set(marks, (width, height));
        });
    }

    /// One frame; returns its visits.
    fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }

    fn rect(&self, node: NodeId) -> [f32; 4] {
        self.phases.rect(node).expect("a mounted node")
    }

    fn measures(&self, node: NodeId) -> u32 {
        self.phases
            .body::<Leaf>(node)
            .expect("a leaf")
            .measures
            .get()
    }

    /// The `x` (or `y`, `down`) offsets of `nodes`.
    fn offsets(&self, nodes: &[NodeId], down: bool) -> Vec<f32> {
        let at = usize::from(down);
        nodes.iter().map(|&node| self.rect(node)[at]).collect()
    }
}

/// A row tight to 300 by 100: children without a flex factor are sized by
/// themselves first, under unbounded width and loose height, and the 220
/// pixels they leave go 1:2 to the flex children, the odd pixel to the
/// larger remainder (73.3 and 146.7 make 73 and 147).
#[test]
fn a_row_sizes_fixed_children_then_splits_the_rest_by_weight() {
    let mut lay = Lay::new(300, 100, 1.0);
    let row = lay.mount(None, Flex::row());
    let a = lay.leaf(row, 0);
    let b = lay.flexed(row, 1, ParentData::flex(1));
    let c = lay.flexed(row, 1, ParentData::flex(2));
    let d = lay.leaf(row, 2);
    lay.want(0, 50.0, 20.0);
    lay.want(1, 5.0, 10.0);
    lay.want(2, 30.0, 400.0);
    let visits = lay.frame();
    assert_eq!(lay.rect(row), [0.0, 0.0, 300.0, 100.0]);
    assert_eq!(lay.rect(a), [0.0, 0.0, 50.0, 20.0]);
    assert_eq!(lay.rect(b), [50.0, 0.0, 73.0, 10.0]);
    assert_eq!(lay.rect(c), [123.0, 0.0, 147.0, 10.0]);
    assert_eq!(lay.rect(d), [270.0, 0.0, 30.0, 100.0], "the cross max");
    assert_eq!(
        lay.phases.constraints(a),
        Some(Constraints::loose(Size::new(f32::INFINITY, 100.0)))
    );
    assert_eq!(
        lay.phases.constraints(c),
        Some(Constraints {
            min: Size::new(147.0, 0.0),
            max: Size::new(147.0, 100.0),
        })
    );
    // The row and its four children, once each.
    assert_eq!(visits.lane(MEASURE), 5, "{visits:?}");
}

/// A loose flex child takes up to its share, and the space it leaves is
/// the alignment's.
#[test]
fn a_loose_flex_child_takes_up_to_its_share() {
    let mut lay = Lay::new(100, 40, 1.0);
    let row = lay.mount(None, Flex::row().main(Main::End));
    let a = lay.flexed(row, 0, ParentData::loose(1));
    let b = lay.flexed(row, 1, ParentData::loose(1));
    lay.want(0, 20.0, 10.0);
    lay.want(1, 90.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(a), [30.0, 0.0, 20.0, 10.0]);
    assert_eq!(lay.rect(b), [50.0, 0.0, 50.0, 10.0], "capped at its share");
}

/// Three children 10, 20 and 30 across in 100, 40 free: each main
/// alignment's offsets, in whole pixels, and with a gap of 5.
#[test]
fn main_alignment_splits_the_free_space_in_whole_pixels() {
    let cases = [
        (Main::Start, [0.0, 10.0, 30.0]),
        (Main::End, [40.0, 50.0, 70.0]),
        (Main::Center, [20.0, 30.0, 50.0]),
        (Main::SpaceBetween, [0.0, 30.0, 70.0]),
        // Half shares at the ends: 6.7, 13.3, 13.3, 6.7 make 7, 13, 13, 7.
        (Main::SpaceAround, [7.0, 30.0, 63.0]),
        (Main::SpaceEvenly, [10.0, 30.0, 60.0]),
    ];
    for (main, want) in cases {
        let mut lay = Lay::new(100, 40, 1.0);
        let row = lay.mount(None, Flex::row().main(main));
        let kids = [lay.leaf(row, 0), lay.leaf(row, 1), lay.leaf(row, 2)];
        lay.want(0, 10.0, 5.0);
        lay.want(1, 20.0, 5.0);
        lay.want(2, 30.0, 5.0);
        lay.frame();
        assert_eq!(lay.offsets(&kids, false), want, "{main:?}");
    }
    let mut lay = Lay::new(100, 40, 1.0);
    let row = lay.mount(None, Flex::row().gap(5.0));
    let kids = [lay.leaf(row, 0), lay.leaf(row, 1), lay.leaf(row, 2)];
    lay.want(0, 10.0, 5.0);
    lay.want(1, 20.0, 5.0);
    lay.want(2, 30.0, 5.0);
    lay.frame();
    assert_eq!(lay.offsets(&kids, false), [0.0, 15.0, 40.0], "a gap");
    // An odd free space centres with the odd pixel before.
    let mut lay = Lay::new(100, 40, 1.0);
    let row = lay.mount(None, Flex::row().main(Main::Center));
    let kid = lay.leaf(row, 0);
    lay.want(0, 11.0, 5.0);
    lay.frame();
    assert_eq!(lay.rect(kid)[0], 45.0);
    // Children that overflow start at the start, whatever the alignment.
    for main in [Main::End, Main::Center, Main::SpaceAround] {
        let mut lay = Lay::new(100, 40, 1.0);
        let row = lay.mount(None, Flex::row().main(main));
        let kids = [lay.leaf(row, 0), lay.leaf(row, 1)];
        lay.want(0, 70.0, 5.0);
        lay.want(1, 60.0, 5.0);
        lay.frame();
        assert_eq!(lay.offsets(&kids, false), [0.0, 70.0], "{main:?}");
    }
}

/// Across a row 50 down: start, end, centre (the odd pixel before) and
/// stretch, which commits each child tight to the cross max.
#[test]
fn cross_alignment_puts_each_child_across() {
    let cases = [
        (Cross::Start, [0.0, 0.0], 10.0),
        (Cross::End, [40.0, 29.0], 10.0),
        (Cross::Center, [20.0, 15.0], 10.0),
        (Cross::Stretch, [0.0, 0.0], 50.0),
    ];
    for (cross, want, height) in cases {
        let mut lay = Lay::new(100, 50, 1.0);
        let row = lay.mount(None, Flex::row().cross(cross));
        let kids = [lay.leaf(row, 0), lay.leaf(row, 1)];
        lay.want(0, 10.0, 10.0);
        lay.want(1, 10.0, 21.0);
        lay.frame();
        assert_eq!(lay.offsets(&kids, true), want, "{cross:?}");
        assert_eq!(lay.rect(kids[0])[3], height, "{cross:?}");
    }
}

/// A column is a row on its side.
#[test]
fn a_column_lays_out_down() {
    let mut lay = Lay::new(40, 100, 1.0);
    let column = lay.mount(
        None,
        Flex::column().main(Main::SpaceBetween).cross(Cross::Center),
    );
    let a = lay.leaf(column, 0);
    let b = lay.flexed(column, 1, ParentData::flex(1));
    let c = lay.leaf(column, 0);
    lay.want(0, 10.0, 20.0);
    lay.want(1, 9.0, 5.0);
    lay.frame();
    assert_eq!(lay.rect(a), [15.0, 0.0, 10.0, 20.0]);
    assert_eq!(lay.rect(b), [16.0, 20.0, 9.0, 60.0], "the rest, tight");
    assert_eq!(lay.rect(c), [15.0, 80.0, 10.0, 20.0]);
}

/// Under loose constraints a `MainSize::Min` flex is as long as its
/// children and gaps, a `Max` one as its max. Under unbounded main
/// constraints a flex child is sized by itself.
#[test]
fn a_flex_is_as_long_as_its_main_size_says() {
    let mut lay = Lay::new(200, 60, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let min = lay.mount(Some(align), Flex::row().main_size(MainSize::Min).gap(4.0));
    lay.leaf(min, 0);
    lay.leaf(min, 0);
    lay.want(0, 10.0, 7.0);
    lay.frame();
    assert_eq!(lay.rect(min), [0.0, 0.0, 24.0, 7.0]);
    let mut lay = Lay::new(200, 60, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let max = lay.mount(Some(align), Flex::row());
    lay.leaf(max, 0);
    lay.want(0, 10.0, 7.0);
    lay.frame();
    assert_eq!(lay.rect(max), [0.0, 0.0, 200.0, 7.0]);
    // A row inside a row: the inner one is measured under unbounded
    // width, so its flex child is sized by itself.
    let mut lay = Lay::new(200, 60, 1.0);
    let outer = lay.mount(None, Flex::row());
    let inner = lay.mount(Some(outer), Flex::row());
    let flex = lay.flexed(inner, 0, ParentData::flex(1));
    lay.want(0, 30.0, 7.0);
    lay.frame();
    assert_eq!(lay.rect(flex), [0.0, 0.0, 30.0, 7.0]);
    assert_eq!(lay.rect(inner), [0.0, 0.0, 30.0, 7.0]);
}

/// At scale 1.5 three equal shares of 100 points (150 pixels) are 50
/// pixels each: every size and offset a whole number of device pixels,
/// each child starting on the pixel its left sibling ends on.
#[test]
fn flex_shares_lie_on_the_device_grid() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let mut lay = Lay::new((101.0 * scale) as u32, 30, scale);
        let row = lay.mount(None, Flex::row().gap(1.3));
        let mut kids: Vec<NodeId> = (0..3)
            .map(|_| lay.flexed(row, 0, ParentData::flex(1)))
            .collect();
        kids.push(lay.leaf(row, 1));
        lay.want(0, 1.0, 3.3);
        lay.want(1, 7.7, 3.3);
        lay.frame();
        let px = |value: f32| {
            let pixels = value * scale;
            assert!((pixels - pixels.round()).abs() < 1e-3, "{value} at {scale}");
            pixels.round() as i64
        };
        let gap = px(snap(1.3, scale));
        for pair in kids.windows(2) {
            let (a, b) = (lay.rect(pair[0]), lay.rect(pair[1]));
            assert_eq!(px(a[0]) + px(a[2]) + gap, px(b[0]), "{scale}: {a:?} {b:?}");
        }
        let last = lay.rect(kids[3]);
        assert_eq!(px(last[0]) + px(last[2]), px(lay.rect(row)[2]), "{scale}");
    }
}

/// A child's height change in a row whose size is tight runs the child
/// and the row; the row's run hits its other children's commits and
/// places them all. A steady frame runs nothing.
#[test]
fn a_change_in_a_row_stops_at_its_tight_size() {
    let mut lay = Lay::new(400, 50, 1.0);
    let row = lay.mount(None, Flex::row());
    for k in 0..4 {
        lay.leaf(row, k % 2);
    }
    let flex = lay.flexed(row, 2, ParentData::flex(1));
    lay.want(0, 10.0, 10.0);
    lay.want(1, 20.0, 10.0);
    lay.want(2, 0.0, 10.0);
    lay.frame();
    lay.want(2, 0.0, 12.0);
    let step = lay.frame();
    assert_eq!(
        step.lane(MEASURE),
        2,
        "the flex child and the row: {step:?}"
    );
    assert_eq!(step.layout_hits(), 5, "the row's commit of each child");
    assert_eq!((step.lane(PLACE), step.placements()), (2, 5), "{step:?}");
    assert_eq!(lay.rect(flex), [60.0, 0.0, 340.0, 12.0]);
    assert_eq!(lay.frame().total(), 0, "steady");
}

/// A child's new flex factor runs its parent's Measure and Place; the same
/// one again runs nothing, and an unmounted node's is refused.
#[test]
fn new_parent_data_lays_the_parent_out_again() {
    let mut lay = Lay::new(300, 50, 1.0);
    let row = lay.mount(None, Flex::row());
    let a = lay.flexed(row, 0, ParentData::flex(1));
    let b = lay.flexed(row, 0, ParentData::flex(1));
    lay.frame();
    assert_eq!((lay.rect(a)[2], lay.rect(b)[2]), (150.0, 150.0));
    let old = lay.phases.lease().set_parent_data(b, ParentData::flex(2));
    assert_eq!(old, Ok(ParentData::flex(1)));
    assert!(lay.phases.wants_frame());
    let step = lay.frame();
    assert_eq!(
        (lay.rect(a)[2], lay.rect(b)),
        (100.0, [100.0, 0.0, 200.0, 0.0])
    );
    assert_eq!((step.lane(MEASURE), step.lane(PLACE)), (3, 3), "{step:?}");
    lay.phases
        .lease()
        .set_parent_data(b, ParentData::flex(2))
        .unwrap();
    assert!(!lay.phases.wants_frame(), "the same data marks nothing");
    lay.phases.lease().unmount(b).unwrap();
    assert_eq!(
        lay.phases.lease().set_parent_data(b, ParentData::NONE),
        Err(NodeError::Stale)
    );
}

/// A5's sidebar: a row of a sidebar whose width is a Measure read and the
/// content (flex 1), a column over a filling leaf. Its width goes 180,
/// 189, 180 in three frames, at scale 1 and 1.5: each frame's leaf is the
/// width the sidebar leaves (F-9, through flex).
fn sidebar_toggle(lay: &mut Lay) -> Vec<f32> {
    let st = lay.st;
    let row = lay.mount(None, Flex::row());
    let sidebar = lay.leaf(row, 0);
    let content = lay.mount(Some(row), Flex::column());
    lay.phases
        .lease()
        .set_parent_data(content, ParentData::flex(1))
        .unwrap();
    let column = lay.mount(Some(content), Flex::column().cross(Cross::Stretch));
    let filler = lay.mount(
        Some(column),
        Leaf {
            st,
            k: 1,
            fill: true,
            measures: Cell::new(0),
        },
    );
    lay.want(1, 0.0, 10.0);
    [180.0, 189.0, 180.0]
        .into_iter()
        .map(|width| {
            lay.want(0, width, 600.0);
            lay.frame();
            let (sidebar, filler) = (lay.rect(sidebar), lay.phases.abs_rect(filler).unwrap());
            assert_eq!(
                filler[0], sidebar[2],
                "the content starts where the sidebar ends"
            );
            filler[2]
        })
        .collect()
}

#[test]
fn a_sidebar_toggle_lays_the_content_out_at_each_width() {
    assert_eq!(
        sidebar_toggle(&mut Lay::new(800, 600, 1.0)),
        [620.0, 611.0, 620.0]
    );
    // At 1.5, 189 points are 283.5 pixels: 284, so 189.33 points.
    let widths = sidebar_toggle(&mut Lay::new(1200, 900, 1.5));
    assert_eq!(widths, [620.0, 800.0 - snap(189.0, 1.5), 620.0]);
}

/// The control: a commit that hits the commit before last leaves the
/// content laid out at the other width.
#[test]
#[cfg(feature = "mutants")]
fn a_sidebar_toggle_with_a_commit_that_hits_the_commit_before_last_is_wrong() {
    let mut lay = Lay::new(800, 600, 1.0);
    lay.phases
        .plant_layout(crate::phase::LayoutMutant::CommitHitsPrevious);
    let widths =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sidebar_toggle(&mut lay)));
    assert!(
        !widths.is_ok_and(|widths| widths == [620.0, 611.0, 620.0]),
        "the planted bug went unseen"
    );
}

/// A stack is as large as its largest child and aligns the others in it;
/// an expanding one commits its children tight to its max.
#[test]
fn a_stack_aligns_its_children_in_the_largest() {
    let mut lay = Lay::new(300, 200, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let stack = lay.mount(
        Some(align),
        Stack {
            align: Align2::CENTER_CENTER,
            fit: StackFit::Loose,
            padding: EdgeInsets::ZERO,
        },
    );
    let small = lay.leaf(stack, 0);
    let large = lay.leaf(stack, 1);
    lay.want(0, 10.0, 10.0);
    lay.want(1, 30.0, 21.0);
    lay.frame();
    assert_eq!(lay.rect(stack), [0.0, 0.0, 30.0, 21.0]);
    assert_eq!(lay.rect(small), [10.0, 6.0, 10.0, 10.0]);
    assert_eq!(lay.rect(large), [0.0, 0.0, 30.0, 21.0]);
    let mut lay = Lay::new(300, 200, 1.0);
    let stack = lay.mount(
        None,
        Stack {
            align: Align2::RIGHT_BOTTOM,
            fit: StackFit::Expand,
            padding: EdgeInsets::ZERO,
        },
    );
    let child = lay.leaf(stack, 0);
    lay.want(0, 10.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(child), [0.0, 0.0, 300.0, 200.0], "tight");
}

/// An align fills a bounded side and places its child by the alignment,
/// the odd pixel before.
#[test]
fn an_align_places_its_child_in_all_the_space() {
    let mut lay = Lay::new(100, 51, 1.0);
    let align = lay.mount(
        None,
        AlignBox {
            align: Align2::CENTER_CENTER,
        },
    );
    let child = lay.leaf(align, 0);
    lay.want(0, 11.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(align), [0.0, 0.0, 100.0, 51.0]);
    assert_eq!(lay.rect(child), [45.0, 21.0, 11.0, 10.0]);
    let bottom = Align2::LEFT_BOTTOM;
    lay.phases
        .lease()
        .body_mut::<AlignBox>(align)
        .expect("an align")
        .align = bottom;
    lay.phases
        .lease()
        .dirty(align, crate::node::LaneBits::from_bits(1 << PLACE));
    lay.frame();
    assert_eq!(lay.rect(child), [0.0, 41.0, 11.0, 10.0]);
}

/// An align places its child on whole device pixels at a fractional and
/// at a whole scale: in the middle with the odd pixel before, and at the
/// far edge on a `Max` side.
#[test]
fn aligned_children_lie_on_the_device_grid() {
    // (scale, the viewport in pixels, the child's side in pixels, its
    // centred origin in pixels, its right-aligned x in pixels)
    for (scale, [width, height], side, [x, y], right) in [
        (1.5_f32, [100, 50], 15.0_f32, [43.0_f32, 18.0], 85.0_f32),
        (2.0, [101, 51], 20.0, [41.0, 16.0], 81.0),
    ] {
        let mut lay = Lay::new(width, height, scale);
        let align = lay.mount(
            None,
            AlignBox {
                align: Align2::CENTER_CENTER,
            },
        );
        let child = lay.leaf(align, 0);
        let logical = side / scale;
        lay.want(0, logical, logical);
        lay.frame();
        assert_eq!(
            lay.rect(child),
            [x / scale, y / scale, logical, logical],
            "centred at {scale}"
        );
        lay.phases
            .lease()
            .body_mut::<AlignBox>(align)
            .expect("an align")
            .align = Align2::RIGHT_TOP;
        lay.phases
            .lease()
            .dirty(align, crate::node::LaneBits::from_bits(1 << PLACE));
        lay.frame();
        assert_eq!(
            lay.rect(child),
            [right / scale, 0.0, logical, logical],
            "right at {scale}"
        );
    }
}

/// Padding commits its child inside the insets and is the child plus the
/// insets; the child sits at the top left inset.
#[test]
fn padding_insets_its_child() {
    let mut lay = Lay::new(100, 80, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let padding = lay.mount(
        Some(align),
        Padding {
            insets: EdgeInsets {
                left: 5.0,
                top: 6.0,
                right: 7.0,
                bottom: 8.0,
            },
        },
    );
    let child = lay.mount(
        Some(padding),
        Leaf {
            st: lay.st,
            k: 0,
            fill: true,
            measures: Cell::new(0),
        },
    );
    lay.want(0, 0.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(child), [5.0, 6.0, 88.0, 10.0]);
    assert_eq!(lay.rect(padding), [0.0, 0.0, 100.0, 24.0]);
    assert_eq!(
        lay.phases.constraints(child),
        Some(Constraints::loose(Size::new(88.0, 66.0)))
    );
    // A negative inset counts as 0.
    lay.phases
        .lease()
        .body_mut::<Padding>(padding)
        .expect("a padding")
        .insets
        .left = -5.0;
    let lanes = crate::node::LaneBits::from_bits(1 << MEASURE | 1 << PLACE);
    lay.phases.lease().dirty(padding, lanes);
    lay.frame();
    assert_eq!(lay.rect(child), [0.0, 6.0, 93.0, 10.0]);
}

/// Insets that are not whole device pixels are rounded first, so a child
/// that fills its padding stays inside it, each gap the rounded inset.
#[test]
fn padding_insets_lie_on_the_device_grid() {
    // (scale, the left and right inset, that inset in pixels)
    for (scale, inset, pixels) in [(1.0_f32, 0.5, 1.0), (1.5, 1.0, 2.0), (2.0, 0.25, 1.0)] {
        let mut lay = Lay::new(100, 80, scale);
        let padding = lay.mount(
            None,
            Padding {
                insets: EdgeInsets {
                    left: inset,
                    top: inset,
                    right: inset,
                    bottom: 0.0,
                },
            },
        );
        let child = lay.mount(
            Some(padding),
            Leaf {
                st: lay.st,
                k: 0,
                fill: true,
                measures: Cell::new(0),
            },
        );
        lay.want(0, 0.0, 10.0);
        lay.frame();
        let [x, y, width, _] = lay.rect(child).map(|value| value * scale);
        let outer = lay.rect(padding)[2] * scale;
        assert_eq!(
            (x, y, outer - x - width),
            (pixels, pixels, pixels),
            "at {scale}: the left, top and right gaps"
        );
    }
}

/// A container places by its children's parent data as Measure left it.
#[test]
fn place_reads_the_parent_data() {
    /// Puts each child its flex factor in points along.
    struct ByData;
    impl Body for ByData {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let c = cx.constraints();
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                cx.measure(child, c);
            }
            c.max
        }

        fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut crate::phase::PlaceCx<'_>) {
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                cx.place(child, f32::from(cx.parent_data(child).flex), 0.0);
            }
        }
    }
    let mut lay = Lay::new(100, 80, 1.0);
    let root = lay.mount(None, ByData);
    let child = lay.flexed(root, 0, ParentData::flex(7));
    lay.frame();
    assert_eq!(lay.rect(child)[0], 7.0);
}

/// Sized boxes clamp their own bounds into their parent's: fixed, one
/// side fixed, at least and at most.
#[test]
fn a_sized_box_constrains_within_its_parent() {
    let cases = [
        (SizedBox::fixed(Size::new(40.0, 30.0)), [40.0, 30.0]),
        (SizedBox::width(40.0), [40.0, 12.0]),
        (SizedBox::height(30.0), [20.0, 30.0]),
        (SizedBox::at_least(Size::new(25.0, 25.0)), [25.0, 25.0]),
        (SizedBox::at_most(Size::new(15.0, 500.0)), [15.0, 12.0]),
        (SizedBox::fixed(Size::new(900.0, 30.0)), [100.0, 30.0]),
    ];
    for (sized, want) in cases {
        let mut lay = Lay::new(100, 80, 1.0);
        let align = lay.mount(None, AlignBox::default());
        let node = lay.mount(Some(align), sized);
        let child = lay.leaf(node, 0);
        lay.want(0, 20.0, 12.0);
        lay.frame();
        assert_eq!(lay.rect(node)[2..], want, "{sized:?}");
        assert_eq!(lay.rect(child)[2..], want, "{sized:?}: the child too");
    }
    let mut lay = Lay::new(100, 80, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let empty = lay.mount(Some(align), SizedBox::fixed(Size::new(40.0, 30.0)));
    lay.frame();
    assert_eq!(lay.rect(empty)[2..], [40.0, 30.0], "no child: its min");
}

/// A baseline row puts its children's baselines on one line (a child with
/// none has its bottom there), is as thick as the most above it and the
/// most below, and declares the line as its own baseline.
#[test]
fn a_baseline_row_lines_up_its_children() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let window = lay.phases.root();
    let row = lay.mount(Some(window), Flex::row().cross(Cross::Baseline));
    let a = lay.mount(Some(row), Based { st, k: 0, base: 3 });
    let b = lay.mount(Some(row), Based { st, k: 1, base: 4 });
    let c = lay.leaf(row, 2);
    lay.want(0, 20.0, 30.0);
    lay.want(1, 20.0, 12.0);
    lay.want(2, 20.0, 16.0);
    lay.want(3, 24.3, 0.0);
    lay.want(4, 10.0, 0.0);
    lay.frame();
    // 24 above the line (a's, rounded), 6 below (a's 30 less 24).
    assert_eq!(lay.rect(row), [0.0, 0.0, 800.0, 30.0]);
    assert_eq!(lay.offsets(&[a, b, c], true), [0.0, 14.0, 8.0]);
    let outer = lay.mount(Some(window), Flex::row().cross(Cross::Baseline));
    let inner = lay.mount(Some(outer), Flex::row().cross(Cross::Baseline));
    lay.mount(Some(inner), Based { st, k: 0, base: 3 });
    lay.mount(Some(outer), Based { st, k: 1, base: 4 });
    lay.frame();
    assert_eq!(lay.rect(outer)[3], 30.0, "the inner row's baseline is 24");
    // A column's baseline alignment is its start.
    let column = lay.mount(Some(window), Flex::column().cross(Cross::Baseline));
    let d = lay.leaf(column, 2);
    lay.frame();
    assert_eq!(lay.rect(d)[0], 0.0);
}

/// A new baseline at the same size climbs in place to the row, whose size
/// stays (the cutoff), and re-places it: only the child moves.
#[test]
fn a_new_baseline_alone_places_the_row_again() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let window = lay.phases.root();
    let row = lay.mount(Some(window), Flex::row().cross(Cross::Baseline));
    lay.mount(Some(row), Based { st, k: 0, base: 3 });
    let b = lay.mount(Some(row), Based { st, k: 1, base: 4 });
    lay.want(0, 20.0, 30.0);
    lay.want(1, 20.0, 12.0);
    lay.want(3, 24.0, 0.0);
    lay.want(4, 10.0, 0.0);
    lay.frame();
    assert_eq!(lay.rect(b)[1], 14.0);
    lay.want(4, 12.0, 0.0);
    let visits = lay.frame();
    assert_eq!(lay.rect(b)[1], 12.0, "on the line again");
    assert_eq!(lay.phases.moved(), [b]);
    assert!(lay.phases.resized().is_empty(), "no size changed");
    assert_eq!(
        (visits.lane(MEASURE), visits.lane(PLACE)),
        (2, 1),
        "the child and the row: {visits:?}"
    );
    // 4 above the line leaves 8 below: the row grows to 32.
    lay.want(4, 4.0, 0.0);
    lay.frame();
    assert_eq!((lay.rect(row)[3], lay.rect(b)[1]), (32.0, 20.0));
}

/// Fixed columns take their width, an auto column its widest cell's (each
/// asked dry), and fraction columns split the rest by weight; rows are
/// their tallest cell's height, with the gap between.
#[test]
fn a_grid_sizes_fixed_auto_and_fraction_columns() {
    let mut lay = Lay::new(800, 600, 1.0);
    let columns = [
        Track::Fixed(50.0),
        Track::Auto,
        Track::Fraction(1),
        Track::Fraction(2),
    ];
    let grid = lay.mount(None, Grid::new(columns, 4.0));
    let cells: Vec<NodeId> = (0..7).map(|k| lay.leaf(grid, k)).collect();
    lay.want(0, 10.0, 20.0);
    lay.want(1, 30.0, 25.0);
    lay.want(2, 10.0, 5.0);
    lay.want(3, 10.0, 5.0);
    lay.want(4, 10.0, 8.0);
    lay.want(5, 45.0, 9.0);
    lay.want(6, 10.0, 10.0);
    let visits = lay.frame();
    // 800 less 50, 45 and three gaps of 4 leave 693: 231 and 462.
    let widths: Vec<f32> = cells.iter().map(|&cell| lay.rect(cell)[2]).collect();
    assert_eq!(widths, [50.0, 45.0, 231.0, 462.0, 50.0, 45.0, 231.0]);
    assert_eq!(
        lay.offsets(&cells, false),
        [0.0, 54.0, 103.0, 338.0, 0.0, 54.0, 103.0]
    );
    assert_eq!(
        lay.offsets(&cells, true),
        [0.0, 0.0, 0.0, 0.0, 29.0, 29.0, 29.0]
    );
    assert_eq!(
        (visits.dry_runs(), visits.lane(MEASURE)),
        (2, 8),
        "{visits:?}"
    );
}

/// The dry cost, named (design §8): a change in an auto cell re-runs the
/// grid, which asks its auto cells again (O(the auto cells), not the
/// tree), and commits the cells whose column width changed; a steady
/// frame asks nothing.
#[test]
fn a_grid_asks_its_auto_cells_again_when_one_changes() {
    let mut lay = Lay::new(800, 600, 1.0);
    let columns = [Track::Auto, Track::Fraction(1)];
    let grid = lay.mount(None, Grid::new(columns, 0.0));
    let cells: Vec<NodeId> = (0..6).map(|k| lay.leaf(grid, k % 2)).collect();
    lay.want(0, 30.0, 10.0);
    lay.want(1, 10.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(cells[1])[2], 770.0);
    lay.want(0, 40.0, 10.0);
    let visits = lay.frame();
    assert_eq!(
        (lay.rect(cells[0])[2], lay.rect(cells[1])[2]),
        (40.0, 760.0)
    );
    // The three auto cells in place (deepest first, before the grid), the
    // grid, and every cell again under its column's new width: no hit.
    assert_eq!(
        (
            visits.dry_runs(),
            visits.lane(MEASURE),
            visits.layout_hits()
        ),
        (3, 10, 0),
        "{visits:?}"
    );
    let visits = lay.frame();
    assert_eq!((visits.dry_runs(), visits.lane(MEASURE)), (0, 0));
}

/// Under an unbounded width a fraction column is sized as an auto one.
#[test]
fn a_fraction_column_under_an_unbounded_width_is_auto() {
    let mut lay = Lay::new(800, 600, 1.0);
    let row = lay.mount(None, Flex::row());
    let grid = lay.mount(Some(row), Grid::new([Track::Fraction(1)], 0.0));
    let cell = lay.leaf(grid, 0);
    lay.want(0, 33.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(cell)[2], 33.0);
    assert_eq!(lay.rect(grid)[2], 33.0);
}

/// Off scale 1 too, a grid's columns, gaps and rows lie on the device
/// grid and its columns fill its width; a baseline row's children meet on
/// one line, on the grid.
#[test]
fn grids_and_baseline_rows_lie_on_the_device_grid() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let px = |value: f32| {
            let pixels = value * scale;
            assert!((pixels - pixels.round()).abs() < 1e-3, "{value} at {scale}");
            pixels.round() as i64
        };
        let gap = px(snap(1.3, scale));
        let mut lay = Lay::new((101.0 * scale) as u32, (60.0 * scale) as u32, scale);
        let columns = [
            Track::Fixed(10.3),
            Track::Auto,
            Track::Fraction(1),
            Track::Fraction(2),
        ];
        let grid = lay.mount(None, Grid::new(columns, 1.3));
        let cells: Vec<NodeId> = (0..8).map(|k| lay.leaf(grid, k % 2)).collect();
        lay.want(0, 7.7, 3.3);
        lay.want(1, 12.2, 5.1);
        lay.frame();
        for row in cells.chunks(4) {
            for pair in row.windows(2) {
                let (a, b) = (lay.rect(pair[0]), lay.rect(pair[1]));
                assert_eq!(px(a[0]) + px(a[2]) + gap, px(b[0]), "{scale}: {a:?} {b:?}");
                assert_eq!(px(a[1]), px(b[1]), "{scale}: one row");
            }
            let last = lay.rect(row[3]);
            assert_eq!(
                px(last[0]) + px(last[2]),
                px(lay.rect(grid)[2]),
                "{scale}: the columns fill the grid"
            );
        }
        let tallest = cells[..4].iter().map(|&cell| px(lay.rect(cell)[3])).max();
        assert_eq!(
            Some(px(lay.rect(cells[4])[1])),
            tallest.map(|height| height + gap),
            "{scale}: the second row"
        );
        assert_eq!(
            px(lay.rect(cells[1])[2]),
            px(snap(12.2, scale)),
            "{scale}: the auto column"
        );

        let mut lay = Lay::new((101.0 * scale) as u32, (60.0 * scale) as u32, scale);
        let st = lay.st;
        let row = lay.mount(None, Flex::row().cross(Cross::Baseline).gap(1.3));
        let a = lay.mount(Some(row), Based { st, k: 0, base: 2 });
        let b = lay.mount(Some(row), Based { st, k: 1, base: 3 });
        lay.want(0, 20.3, 30.1);
        lay.want(1, 20.3, 12.2);
        lay.want(2, 24.3, 0.0);
        lay.want(3, 10.1, 0.0);
        lay.frame();
        let (ra, rb) = (lay.rect(a), lay.rect(b));
        assert_eq!(
            px(ra[1]) + px(snap(24.3, scale)),
            px(rb[1]) + px(snap(10.1, scale)),
            "{scale}: one line"
        );
        assert_eq!(px(ra[0]) + px(ra[2]) + gap, px(rb[0]), "{scale}");
        assert_eq!(
            (px(ra[3]), px(rb[2])),
            (px(snap(30.1, scale)), px(snap(20.3, scale)))
        );
    }
}

/// A parent that asks its child under a height of at most 20, twice (the
/// repeat answered by the spare), then under 28, and reads the child's
/// baseline after each answer; then commits it under its own max and reads
/// it again.
struct AsksBaseline {
    seen: Cell<[Option<f32>; 4]>,
}

impl Body for AsksBaseline {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let child = cx.first_child().expect("a child");
        let under = |height| Constraints::loose(Size::new(f32::INFINITY, height));
        cx.size_of(child, under(20.0));
        let asked = cx.baseline(child);
        cx.size_of(child, under(20.0));
        let again = cx.baseline(child);
        cx.size_of(child, under(28.0));
        let taller = cx.baseline(child);
        let size = cx.measure(child, Constraints::loose(c.max));
        self.seen.set([asked, again, taller, cx.baseline(child)]);
        c.constrain(size)
    }
}

/// A baseline row asked dry declares the line its children's dry answers
/// give: its asker reads it from the answer, then from the spare, and
/// reads the committed one once it commits the row under other
/// constraints.
#[test]
fn a_baseline_row_asked_dry_answers_its_dry_line() {
    let mut lay = Lay::new(800, 600, 1.0);
    let st = lay.st;
    let asker = lay.mount(
        None,
        AsksBaseline {
            seen: Cell::new([None; 4]),
        },
    );
    let row = lay.mount(Some(asker), Flex::row().cross(Cross::Baseline));
    lay.mount(Some(row), Based { st, k: 0, base: 2 });
    lay.mount(Some(row), Based { st, k: 1, base: 3 });
    lay.want(0, 20.0, 30.0);
    lay.want(1, 20.0, 12.0);
    lay.want(2, 24.0, 0.0);
    lay.want(3, 10.0, 0.0);
    let visits = lay.frame();
    let seen = lay
        .phases
        .body::<AsksBaseline>(asker)
        .expect("the asker")
        .seen
        .get();
    // Asked under a height of 20, the first child is 20 tall: 20 above the
    // line. Under 28 it is 28 tall, so its own baseline, 24, makes the line
    // (a child with no baseline would put it at 28). Committed, it is 30
    // tall and its baseline 24.
    assert_eq!(seen, [Some(20.0), Some(20.0), Some(24.0), Some(24.0)]);
    assert_eq!(
        visits.dry_runs(),
        6,
        "the row and its children under 20 and under 28, the repeat from the spare: {visits:?}"
    );
}

/// A leaf that declares an optional baseline (controlled by `base_on` local)
/// and measures to `sizes[k]`. Used to test the `f32::NAN` baseline sentinel
/// cutoff and `-0.0` normalization.
struct ToggleBaseline {
    st: StateId<Wants>,
    k: usize,
    /// `sizes[base].0` is the baseline when `sizes[base].1 > 0.0`, else none.
    base: usize,
}

impl Body for ToggleBaseline {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let wants = rd.state(self.st);
        let (w, h) = *rd.local(&wants.sizes[self.k]);
        let (b, on) = *rd.local(&wants.sizes[self.base]);
        if on > 0.0 {
            cx.set_baseline(b);
        }
        cx.constraints().constrain(Size::new(w, h))
    }
}

/// With `Entry::baseline` packed as `f32` using `f32::NAN` for "none", the
/// measure cutoff and resized-baseline check must compare by bits (`to_bits`),
/// never naive `!=` (where `NaN != NaN` would climb forever), and normalize
/// `-0.0` to `+0.0`.
#[test]
fn baseline_nan_sentinel_cutoff_stops_climb_and_normalizes_neg_zero() {
    let mut lay = Lay::new(200, 100, 1.0);
    let st = lay.st;
    let align = lay.mount(None, AlignBox::default());
    let row = lay.mount(Some(align), Flex::row().cross(Cross::Baseline));
    let leaf = lay.mount(Some(row), ToggleBaseline { st, k: 0, base: 1 });
    lay.want(0, 40.0, 20.0);
    lay.want(1, 0.0, 0.0); // no baseline (NO_BASELINE = NaN)
    lay.frame();

    // Dirty the no-baseline leaf's Measure while returning the exact same size
    // and still no baseline: the cutoff must stop at `leaf` (1 Measure, 0 Place).
    lay.phases
        .lease()
        .dirty(leaf, crate::node::LaneBits::from_bits(1 << MEASURE));
    let step = lay.frame();
    assert_eq!(
        (step.lane(MEASURE), step.lane(PLACE)),
        (1, 0),
        "no-baseline unchanged leaf must stop at the cutoff: {step:?}"
    );

    // None -> Some(-0.0) is a real baseline change (climbs to row & marks Place).
    lay.want(1, -0.0, 1.0);
    let step = lay.frame();
    assert!(step.lane(MEASURE) >= 2 && step.lane(PLACE) >= 1, "{step:?}");

    // Some(-0.0) -> Some(+0.0) is the same zero baseline: must NOT climb or re-place!
    lay.want(1, 0.0, 1.0);
    lay.phases
        .lease()
        .dirty(leaf, crate::node::LaneBits::from_bits(1 << MEASURE));
    let step = lay.frame();
    assert_eq!(
        (step.lane(MEASURE), step.lane(PLACE)),
        (1, 0),
        "-0.0 and +0.0 baselines must compare equal: {step:?}"
    );

    // Some(0.0) -> Some(12.0) -> None each trigger parent Place cleanly.
    lay.want(1, 12.0, 1.0);
    let step = lay.frame();
    assert!(step.lane(PLACE) >= 1, "{step:?}");
    assert_eq!(lay.rect(row)[3], 20.0);

    lay.want(1, 0.0, 0.0);
    let step = lay.frame();
    assert!(step.lane(PLACE) >= 1, "{step:?}");
}

/// `SelfAlign` in `Flex`: per-child `Start`, `Center`, `End`, `Stretch` and
/// `Baseline` overrides in both rows and columns, including overriding a
/// stretching container and staying off the baseline line in a baseline row.
#[test]
fn flex_self_align_overrides_cross_and_baseline_stays_in_baseline_row() {
    // 1. Under tight Cross::Stretch row (height 50), children with Start/Center/End
    //    commit loose across and place by their own SelfAlign; Auto stretches to 50.
    let mut lay = Lay::new(200, 50, 1.0);
    let row = lay.mount(None, Flex::row().cross(Cross::Stretch));
    let a = lay.flexed(row, 0, ParentData::align_self(AlignSelf::Start));
    let b = lay.flexed(row, 1, ParentData::align_self(AlignSelf::Center));
    let c = lay.flexed(row, 2, ParentData::align_self(AlignSelf::End));
    let d = lay.flexed(row, 3, ParentData::NONE);
    lay.want(0, 20.0, 10.0);
    lay.want(1, 20.0, 11.0); // odd free space 39 -> odd px before -> y = 20
    lay.want(2, 20.0, 14.0);
    lay.want(3, 20.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(a), [0.0, 0.0, 20.0, 10.0]);
    assert_eq!(lay.rect(b), [20.0, 20.0, 20.0, 11.0]);
    assert_eq!(lay.rect(c), [40.0, 36.0, 20.0, 14.0]);
    assert_eq!(lay.rect(d), [60.0, 0.0, 20.0, 50.0]);

    // 2. Column (cross = x) with Cross::Start: SelfAlign overrides x, Baseline acts as Start.
    let mut lay = Lay::new(100, 100, 1.0);
    let col = lay.mount(None, Flex::column().cross(Cross::Start));
    let c0 = lay.flexed(col, 0, ParentData::align_self(AlignSelf::Center));
    let c1 = lay.flexed(col, 1, ParentData::align_self(AlignSelf::End));
    let c2 = lay.flexed(col, 2, ParentData::align_self(AlignSelf::Stretch));
    let c3 = lay.flexed(col, 3, ParentData::align_self(AlignSelf::Baseline));
    lay.want(0, 21.0, 10.0); // odd room 79 -> x = 40
    lay.want(1, 30.0, 10.0);
    lay.want(2, 10.0, 10.0);
    lay.want(3, 15.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(c0), [40.0, 0.0, 21.0, 10.0]);
    assert_eq!(lay.rect(c1), [70.0, 10.0, 30.0, 10.0]);
    assert_eq!(lay.rect(c2), [0.0, 20.0, 100.0, 10.0]);
    assert_eq!(lay.rect(c3), [0.0, 30.0, 15.0, 10.0]);

    // 3. Cross::Baseline row: baseline children form a 30pt line (above 18 + below 12);
    //    a SelfAlign::Stretch child stretches to 30pt, and SelfAlign::Center centres in 30pt.
    let mut lay = Lay::new(200, 100, 1.0);
    let st = lay.st;
    let align = lay.mount(None, AlignBox::default());
    let row = lay.mount(Some(align), Flex::row().cross(Cross::Baseline));
    let b0 = lay.mount(Some(row), Based { st, k: 0, base: 4 });
    let b1 = lay.mount(Some(row), Based { st, k: 1, base: 5 });
    let stretched = lay.flexed(row, 2, ParentData::align_self(AlignSelf::Stretch));
    let centered = lay.flexed(row, 3, ParentData::align_self(AlignSelf::Center));
    lay.want(0, 20.0, 24.0);
    lay.want(4, 18.0, 0.0); // above 18, below 6
    lay.want(1, 20.0, 20.0);
    lay.want(5, 8.0, 0.0); // above 8, below 12 -> baseline line = 18 + 12 = 30
    lay.want(2, 4.0, 2.0);
    lay.want(3, 10.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(row)[3], 30.0);
    assert_eq!(lay.rect(b0), [0.0, 0.0, 20.0, 24.0]);
    assert_eq!(lay.rect(b1), [20.0, 10.0, 20.0, 20.0]);
    assert_eq!(lay.rect(stretched), [40.0, 0.0, 4.0, 30.0]);
    assert_eq!(lay.rect(centered), [44.0, 10.0, 10.0, 10.0]);
}

/// CSS line stretch (ADR-056 S8): under loose cross constraints, stretched
/// children commit LAST and tight to the thickest non-stretch child (NOT the
/// container's cross max!), still committing once per child. When every child
/// stretches under a finite cross max, they take the cross max.
#[test]
fn flex_css_line_stretch_commits_once_to_thickest_non_stretch_child() {
    // 1. Toolbar row under loose cross max (200): Start button (30pt) + Stretch separator (2pt)
    //    -> separator stretches to 30pt (the line), NOT 200pt!
    let mut lay = Lay::new(300, 200, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let row = lay.mount(Some(align), Flex::row().cross(Cross::Start));
    let btn = lay.leaf(row, 0);
    let sep = lay.flexed(row, 1, ParentData::align_self(AlignSelf::Stretch));
    lay.want(0, 60.0, 30.0);
    lay.want(1, 2.0, 4.0);
    lay.frame();
    assert_eq!(lay.rect(row), [0.0, 0.0, 300.0, 30.0]);
    assert_eq!(lay.rect(btn), [0.0, 0.0, 60.0, 30.0]);
    assert_eq!(lay.rect(sep), [60.0, 0.0, 2.0, 30.0]);
    assert_eq!(lay.measures(btn), 1);
    assert_eq!(lay.measures(sep), 1);

    // 2. Cross::Stretch container under loose cross max (200) with mixed children:
    //    one Start child (28pt) + one Auto (stretching) child -> line is 28pt, NOT 200pt!
    let mut lay = Lay::new(300, 200, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let row = lay.mount(Some(align), Flex::row().cross(Cross::Stretch));
    let fixed = lay.flexed(row, 0, ParentData::align_self(AlignSelf::Start));
    let stretched = lay.leaf(row, 1);
    lay.want(0, 50.0, 28.0);
    lay.want(1, 10.0, 5.0);
    lay.frame();
    assert_eq!(lay.rect(row), [0.0, 0.0, 300.0, 28.0]);
    assert_eq!(lay.rect(fixed), [0.0, 0.0, 50.0, 28.0]);
    assert_eq!(lay.rect(stretched), [50.0, 0.0, 10.0, 28.0]);
    assert_eq!(lay.measures(fixed), 1);
    assert_eq!(lay.measures(stretched), 1);

    // 3. Row inside a Column (unbounded cross height = INFINITY!): separator with
    //    align_self(Stretch) STILL stretches to the tallest sibling in the row!
    let mut lay = Lay::new(300, 200, 1.0);
    let col = lay.mount(None, Flex::column().cross(Cross::Stretch));
    let row = lay.mount(Some(col), Flex::row().cross(Cross::Start));
    let label = lay.leaf(row, 0);
    let sep = lay.flexed(row, 1, ParentData::align_self(AlignSelf::Stretch));
    lay.want(0, 80.0, 26.0);
    lay.want(1, 1.0, 1.0);
    lay.frame();
    assert_eq!(lay.rect(row), [0.0, 0.0, 300.0, 26.0]);
    assert_eq!(lay.rect(sep), [80.0, 0.0, 1.0, 26.0]);
    assert_eq!(lay.measures(label), 1);
    assert_eq!(lay.measures(sep), 1);

    // 4. Mixed rigid-stretch + flex-non-stretch + flex-stretch under loose cross:
    //    rigid-stretch width (10) is reserved before splitting 300 across the two flex=1
    //    children ((300 - 10) / 2 = 145 each), and BOTH stretch children take the
    //    flex-non-stretch child's height (34pt), NOT 200pt!
    let mut lay = Lay::new(300, 200, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let row = lay.mount(Some(align), Flex::row().cross(Cross::Start));
    let rigid_sep = lay.flexed(row, 0, ParentData::align_self(AlignSelf::Stretch));
    let flex_title = lay.flexed(row, 1, ParentData::flex(1));
    let flex_panel = lay.flexed(
        row,
        2,
        ParentData::flex(1).with_align_self(AlignSelf::Stretch),
    );
    lay.want(0, 10.0, 4.0);
    lay.want(1, 20.0, 34.0);
    lay.want(2, 20.0, 8.0);
    lay.frame();
    assert_eq!(lay.rect(row), [0.0, 0.0, 300.0, 34.0]);
    assert_eq!(lay.rect(rigid_sep), [0.0, 0.0, 10.0, 34.0]);
    assert_eq!(lay.rect(flex_title), [10.0, 0.0, 145.0, 34.0]);
    assert_eq!(lay.rect(flex_panel), [155.0, 0.0, 145.0, 34.0]);

    // 5. All-stretch under finite loose cross max (200): stretches to 200 (unchanged).
    let mut lay = Lay::new(300, 200, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let row = lay.mount(Some(align), Flex::row().cross(Cross::Stretch));
    let s0 = lay.leaf(row, 0);
    let s1 = lay.flexed(row, 1, ParentData::flex(1));
    lay.want(0, 40.0, 12.0);
    lay.want(1, 20.0, 18.0);
    lay.frame();
    assert_eq!(lay.rect(row), [0.0, 0.0, 300.0, 200.0]);
    assert_eq!(lay.rect(s0), [0.0, 0.0, 40.0, 200.0]);
    assert_eq!(lay.rect(s1), [40.0, 0.0, 260.0, 200.0]);
}

/// `Stack` honours per-child `SelfAlign` on both axes (`Start`, `Center`,
/// `End`, `Stretch`), including CSS-style stretch to the largest non-stretch
/// sibling under loose constraints and overriding `StackFit::Expand`.
#[test]
fn stack_self_align_and_css_stretch_on_both_axes() {
    // 1. Loose Stack under loose constraints (300x200):
    //    content child (120x60) sizes the stack;
    //    (Stretch, Stretch) bg fills 120x60 (NOT 300x200);
    //    (End, Center) badge sits at x = 120-20 = 100, y = (60-11) -> odd px before = 25;
    //    (Stretch, End) footer bar fills width 120, keeps height 12 at y = 48.
    let mut lay = Lay::new(300, 200, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let stack = lay.mount(Some(align), Stack::new());
    let content = lay.leaf(stack, 0);
    let bg = lay.flexed(stack, 1, ParentData::align_self(AlignSelf::Stretch));
    let badge = lay.flexed(
        stack,
        2,
        ParentData::align(SelfAlign::new(AlignSelf::End, AlignSelf::Center)),
    );
    let footer = lay.flexed(
        stack,
        3,
        ParentData::align(SelfAlign::new(AlignSelf::Stretch, AlignSelf::End)),
    );
    lay.want(0, 120.0, 60.0);
    lay.want(1, 5.0, 5.0);
    lay.want(2, 20.0, 11.0);
    lay.want(3, 10.0, 12.0);
    lay.frame();
    assert_eq!(lay.rect(stack), [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(lay.rect(content), [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(lay.rect(bg), [0.0, 0.0, 120.0, 60.0]);
    assert_eq!(lay.rect(badge), [100.0, 25.0, 20.0, 11.0]);
    assert_eq!(lay.rect(footer), [0.0, 48.0, 120.0, 12.0]);

    // 2. StackFit::Expand under tight 200x100: Auto child fills 200x100,
    //    while (Center, End) child measures loose and anchors bottom-center!
    let mut lay = Lay::new(200, 100, 1.0);
    let stack = lay.mount(None, Stack::new().fit(StackFit::Expand));
    let full = lay.leaf(stack, 0);
    let floating = lay.flexed(
        stack,
        1,
        ParentData::align(SelfAlign::new(AlignSelf::Center, AlignSelf::End)),
    );
    lay.want(0, 10.0, 10.0);
    lay.want(1, 40.0, 20.0);
    lay.frame();
    assert_eq!(lay.rect(full), [0.0, 0.0, 200.0, 100.0]);
    assert_eq!(lay.rect(floating), [80.0, 80.0, 40.0, 20.0]);
}

/// `Flex::padding` matches a separate `Padding` wrapper pixel-for-pixel at
/// scales 1, 1.5 and 2 (including off-grid insets, alignment, baseline shift,
/// and clamping when tighter than the padding).
#[test]
fn flex_padding_matches_padding_wrapper_at_three_scales() {
    let insets = EdgeInsets {
        left: 5.3,
        top: 3.1,
        right: 7.7,
        bottom: 4.9,
    };
    for scale in [1.0_f32, 1.5, 2.0] {
        let px_rect = |r: Option<[f32; 4]>| r.map(|a| a.map(|v| (v * scale).round() as i64));
        let w = (220.0 * scale).round() as u32;
        let h = (120.0 * scale).round() as u32;

        // Flex::row with padding vs Padding(Flex::row) under tight viewport.
        for (main, cross) in [
            (Main::Start, Cross::Start),
            (Main::End, Cross::End),
            (Main::Center, Cross::Center),
            (Main::SpaceBetween, Cross::Stretch),
        ] {
            let mut direct = Lay::new(w, h, scale);
            let f_dir = direct.mount(
                None,
                Flex::row().main(main).cross(cross).gap(3.3).padding(insets),
            );
            let da = direct.leaf(f_dir, 0);
            let db = direct.flexed(f_dir, 1, ParentData::flex(1));
            direct.want(0, 30.2, 18.4);
            direct.want(1, 20.0, 12.1);
            direct.frame();

            let mut wrapped = Lay::new(w, h, scale);
            let pad = wrapped.mount(None, Padding { insets });
            let f_wrap = wrapped.mount(Some(pad), Flex::row().main(main).cross(cross).gap(3.3));
            let wa = wrapped.leaf(f_wrap, 0);
            let wb = wrapped.flexed(f_wrap, 1, ParentData::flex(1));
            wrapped.want(0, 30.2, 18.4);
            wrapped.want(1, 20.0, 12.1);
            wrapped.frame();

            assert_eq!(
                px_rect(direct.phases.abs_rect(da)),
                px_rect(wrapped.phases.abs_rect(wa)),
                "flex child a at scale={scale} main={main:?} cross={cross:?}"
            );
            assert_eq!(
                px_rect(direct.phases.abs_rect(db)),
                px_rect(wrapped.phases.abs_rect(wb)),
                "flex child b at scale={scale} main={main:?} cross={cross:?}"
            );
        }

        // Loose MainSize::Min Flex::row with padding matches Padding(Flex::row) size & baseline.
        let mut direct = Lay::new(w, h, scale);
        let d_st = direct.st;
        let d_align = direct.mount(None, AlignBox::default());
        let d_row = direct.mount(
            Some(d_align),
            Flex::row()
                .main_size(MainSize::Min)
                .cross(Cross::Baseline)
                .padding(insets),
        );
        let d_b = direct.mount(
            Some(d_row),
            Based {
                st: d_st,
                k: 0,
                base: 1,
            },
        );
        direct.want(0, 40.0, 24.0);
        direct.want(1, 16.0, 0.0);
        direct.frame();

        let mut wrapped = Lay::new(w, h, scale);
        let w_st = wrapped.st;
        let w_align = wrapped.mount(None, AlignBox::default());
        let w_pad = wrapped.mount(Some(w_align), Padding { insets });
        let w_row = wrapped.mount(
            Some(w_pad),
            Flex::row().main_size(MainSize::Min).cross(Cross::Baseline),
        );
        let w_b = wrapped.mount(
            Some(w_row),
            Based {
                st: w_st,
                k: 0,
                base: 1,
            },
        );
        wrapped.want(0, 40.0, 24.0);
        wrapped.want(1, 16.0, 0.0);
        wrapped.frame();

        assert_eq!(
            px_rect(Some(direct.rect(d_row))),
            px_rect(Some(wrapped.rect(w_pad))),
            "scale={scale}"
        );
        assert_eq!(
            px_rect(direct.phases.abs_rect(d_b)),
            px_rect(wrapped.phases.abs_rect(w_b)),
            "scale={scale}"
        );
    }

    // Tight box smaller than padding clamps cleanly to 0 inner area without underflow.
    let mut tight = Lay::new(8, 6, 1.0);
    let row = tight.mount(None, Flex::row().padding(EdgeInsets::all(10.0)));
    let kid = tight.flexed(row, 0, ParentData::flex(1));
    tight.want(0, 20.0, 20.0);
    tight.frame();
    assert_eq!(tight.rect(row), [0.0, 0.0, 8.0, 6.0]);
    assert_eq!(tight.rect(kid), [10.0, 10.0, 0.0, 0.0]);
}

/// `Stack::padding` matches a separate `Padding` wrapper pixel-for-pixel at
/// scales 1, 1.5 and 2 and clamps cleanly when tighter than its padding.
#[test]
fn stack_padding_matches_padding_wrapper_at_three_scales() {
    let insets = EdgeInsets {
        left: 5.3,
        top: 3.1,
        right: 7.7,
        bottom: 4.9,
    };
    for scale in [1.0_f32, 1.5, 2.0] {
        let px_rect = |r: Option<[f32; 4]>| r.map(|a| a.map(|v| (v * scale).round() as i64));
        let w = (220.0 * scale).round() as u32;
        let h = (120.0 * scale).round() as u32;

        let mut s_dir = Lay::new(w, h, scale);
        let dir_align = s_dir.mount(None, AlignBox::default());
        let dir_stack = s_dir.mount(
            Some(dir_align),
            Stack::new().align(Align2::RIGHT_BOTTOM).padding(insets),
        );
        let dir0 = s_dir.leaf(dir_stack, 0);
        let dir1 = s_dir.leaf(dir_stack, 1);
        s_dir.want(0, 60.5, 40.2);
        s_dir.want(1, 20.1, 15.3);
        s_dir.frame();

        let mut s_wrap = Lay::new(w, h, scale);
        let wrap_align = s_wrap.mount(None, AlignBox::default());
        let wrap_pad = s_wrap.mount(Some(wrap_align), Padding { insets });
        let wrap_stack = s_wrap.mount(Some(wrap_pad), Stack::new().align(Align2::RIGHT_BOTTOM));
        let wrap0 = s_wrap.leaf(wrap_stack, 0);
        let wrap1 = s_wrap.leaf(wrap_stack, 1);
        s_wrap.want(0, 60.5, 40.2);
        s_wrap.want(1, 20.1, 15.3);
        s_wrap.frame();

        assert_eq!(
            px_rect(Some(s_dir.rect(dir_stack))),
            px_rect(Some(s_wrap.rect(wrap_pad))),
            "scale={scale}"
        );
        assert_eq!(
            px_rect(s_dir.phases.abs_rect(dir0)),
            px_rect(s_wrap.phases.abs_rect(wrap0)),
            "scale={scale}"
        );
        assert_eq!(
            px_rect(s_dir.phases.abs_rect(dir1)),
            px_rect(s_wrap.phases.abs_rect(wrap1)),
            "scale={scale}"
        );
    }

    let mut tight_stack = Lay::new(8, 6, 1.0);
    let stack = tight_stack.mount(None, Stack::new().padding(EdgeInsets::all(10.0)));
    let skid = tight_stack.leaf(stack, 0);
    tight_stack.want(0, 20.0, 20.0);
    tight_stack.frame();
    assert_eq!(tight_stack.rect(stack), [0.0, 0.0, 8.0, 6.0]);
    assert_eq!(tight_stack.rect(skid), [10.0, 10.0, 0.0, 0.0]);
}

/// Equal `BoxProps` bound again across 10,000 keyed children via
/// `Kids::child_named_hints` runs 0 Measure and 0 Place visits, and allocates
/// no extra box slab slots.
#[test]
fn equal_box_props_rebind_on_10k_nodes_runs_zero_measure() {
    use crate::phase::{BUILD, BuildCx};

    crate::state! {
        struct RebindTick {
            tick: Local<u64>,
        }
    }

    struct BoxedParent {
        st: StateId<RebindTick>,
        count: usize,
        boxp: BoxProps,
    }

    struct FixedLeaf;
    impl Body for FixedLeaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(30.0, 10.0))
        }
    }

    impl Body for BoxedParent {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let _ = *rd.local(&rd.state(self.st).tick);
            let spec = MountSpec::new(NodeKind::new(1));
            let boxp = self.boxp;
            cx.children(|kids| {
                for k in 0..self.count as u64 {
                    let hints = Hints::NONE.with_key(k).with_box(boxp);
                    kids.child_named_hints(k, spec, k, hints, || FixedLeaf)
                        .expect("table holds 10k children");
                }
            });
        }
    }

    const COUNT: usize = 10_000;
    let mut phases = Phases::new(
        Config {
            nodes: COUNT + 8,
            ..Config::default()
        },
        || {},
        (),
    );
    phases.set_viewport(800, 600, 1.0);
    let st = phases
        .lease()
        .insert_state(|cx| RebindTick { tick: cx.local(0) });
    let root = phases.root();
    let boxp = BoxProps::fixed(Size::new(60.0, 20.0));
    let parent = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            BoxedParent {
                st,
                count: COUNT,
                boxp,
            },
        )
        .expect("parent");
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(phases.box_slab_counts(), (COUNT, 0));

    // Re-run parent's Build with identical props & BoxProps across all 10,000 children.
    phases.lease().update(st, |s, m| s.tick.set(m, 1));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    let step = phases.visits().since(before);
    assert_eq!(
        (
            step.lane(BUILD),
            step.compares(),
            step.skips(),
            step.lane(MEASURE),
            step.lane(PLACE),
        ),
        (1, COUNT as u64, COUNT as u64, 0, 0),
        "equal rebind of 10k boxed children must run 0 Measure/Place: {step:?}"
    );
    assert_eq!(phases.box_slab_counts(), (COUNT, 0));
    let first_child = phases
        .nodes()
        .children(parent)
        .unwrap()
        .iter()
        .next()
        .unwrap();
    assert_eq!(phases.rect(first_child), Some([0.0, 0.0, 60.0, 20.0]));
}

/// A node whose `Build` reads `cx.constraints()` receives a second-round Build
/// when its `BoxProps` is added, edited in place under unchanged outer
/// constraints, or removed; and `BuildCx::constraints()` returns the inner
/// constraints of the last commit.
#[test]
fn box_props_reads_constraints_gets_second_round_build_and_sees_inner() {
    use std::sync::{Arc, Mutex};

    use crate::phase::{BUILD, BuildCx};

    crate::state! {
        struct Trigger {
            n: Local<u64>,
        }
    }

    struct Adaptive {
        st: StateId<Trigger>,
        seen: Arc<Mutex<Vec<Option<Constraints>>>>,
    }

    impl Body for Adaptive {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let _ = *rd.local(&rd.state(self.st).n);
            self.seen.lock().unwrap().push(cx.constraints());
        }

        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(50.0, 20.0))
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 300, 1.0);
    let st = phases.lease().insert_state(|cx| Trigger { n: cx.local(0) });
    let root = phases.root();
    let spec = MountSpec::new(NodeKind::new(1));
    let align = phases
        .lease()
        .mount(Some(root), At::End, spec, AlignBox::default())
        .expect("align");
    let node = phases
        .lease()
        .mount(
            Some(align),
            At::End,
            spec,
            Adaptive {
                st,
                seen: Arc::clone(&seen),
            },
        )
        .expect("adaptive");
    let mut delta = FrameDelta::new();
    let outer = Constraints::loose(Size::new(400.0, 300.0));

    // Frame 1 (unboxed): round 1 sees None, Measure commits outer -> round 2 sees outer.
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let step = phases.visits().since(before);
    assert_eq!(step.rounds(), 1);
    assert_eq!(*seen.lock().unwrap(), vec![None, Some(outer)]);
    seen.lock().unwrap().clear();

    // Frame 2 (add box under UNCHANGED outer): rebox triggers round 2 Build with inner width 200.
    phases
        .lease()
        .set_box_props(node, BoxProps::width(200.0))
        .expect("mounted");
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let step = phases.visits().since(before);
    let inner_200 = Constraints {
        min: Size::new(200.0, 0.0),
        max: Size::new(200.0, 300.0),
    };
    assert_eq!((step.lane(BUILD), step.rounds()), (1, 1), "{step:?}");
    assert_eq!(*seen.lock().unwrap(), vec![Some(inner_200)]);
    assert_eq!(phases.inner_constraints(node), Some(inner_200));
    assert_eq!(phases.constraints(node), Some(outer));
    seen.lock().unwrap().clear();

    // Frame 3 (edit box in place 200 -> 120 + dirty Build in same frame, UNCHANGED outer):
    // round 1 Build MUST still see previous inner (200), then Measure commits 120 and
    // triggers round 2 Build which sees 120!
    phases.lease().update(st, |s, m| s.n.set(m, 1));
    phases
        .lease()
        .set_box_props(node, BoxProps::width(120.0))
        .expect("mounted");
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let step = phases.visits().since(before);
    let inner_120 = Constraints {
        min: Size::new(120.0, 0.0),
        max: Size::new(120.0, 300.0),
    };
    assert_eq!((step.lane(BUILD), step.rounds()), (2, 1), "{step:?}");
    assert_eq!(
        *seen.lock().unwrap(),
        vec![Some(inner_200), Some(inner_120)]
    );
    assert_eq!(phases.inner_constraints(node), Some(inner_120));
    seen.lock().unwrap().clear();

    // Frame 4 (remove box back to NONE under UNCHANGED outer):
    // rebox triggers round 2 Build which sees outer (0..400 x 0..300) again.
    phases
        .lease()
        .set_box_props(node, BoxProps::NONE)
        .expect("mounted");
    let before = phases.visits();
    phases.frame(false, &mut delta);
    delta.reset();
    let step = phases.visits().since(before);
    assert_eq!((step.lane(BUILD), step.rounds()), (1, 1), "{step:?}");
    assert_eq!(*seen.lock().unwrap(), vec![Some(outer)]);
    assert_eq!(phases.inner_constraints(node), Some(outer));
    assert_eq!(phases.box_slab_counts(), (1, 1));
}

/// Text shaped under a changed `BoxProps` max width at an unchanged committed
/// size MUST still repaint (`entry.repaint`) and `PaintCx::text_width_px()`
/// MUST report the inner box width rather than the outer parent width.
#[test]
fn boxed_text_rewrap_at_unchanged_size_repaints_with_inner_width() {
    use std::sync::{Arc, Mutex};

    use kui_text::{DeclaredStyles, StyleId, TextStyle};

    use crate::node::SegmentSpec;
    use crate::phase::{PAINT, PaintCx, TextConfig};

    struct FixedSizeText {
        style: StyleId,
        paint_widths: Arc<Mutex<Vec<Option<u32>>>>,
    }

    impl Body for FixedSizeText {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            // Shapes at inner max width, then reports a constant size (100x40)
            // so narrowing the box from max_width=200 to max_width=140 keeps
            // the committed size unchanged while changing line wrapping.
            let _ = cx.text(
                "alpha beta gamma delta epsilon zeta eta theta iota",
                self.style,
            );
            cx.constraints().constrain(Size::new(100.0, 40.0))
        }

        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            self.paint_widths.lock().unwrap().push(cx.text_width_px());
        }
    }

    let fonts = Arc::new(kui_text::testing::plex_sans());
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(13.0));
    let mut phases = Phases::new(
        Config::default().with_text(TextConfig::new(fonts, styles)),
        || {},
        (),
    );
    phases.set_viewport(400, 300, 1.0);
    let spec = MountSpec::new(NodeKind::new(1));
    let seg_spec = spec.segment(SegmentSpec::default());
    let paint_widths = Arc::new(Mutex::new(Vec::new()));
    let root = phases.root();
    let align = phases
        .lease()
        .mount(Some(root), At::End, spec, AlignBox::default())
        .expect("align");
    let leaf = phases
        .lease()
        .mount(
            Some(align),
            At::End,
            seg_spec,
            FixedSizeText {
                style,
                paint_widths: Arc::clone(&paint_widths),
            },
        )
        .expect("leaf");
    phases
        .lease()
        .set_box_props(leaf, BoxProps::max_size(Size::new(200.0, 100.0)))
        .expect("box");

    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(phases.rect(leaf), Some([0.0, 0.0, 100.0, 40.0]));
    assert_eq!(*paint_widths.lock().unwrap(), vec![Some(200)]);
    paint_widths.lock().unwrap().clear();

    // Narrow max width from 200 to 140 under UNCHANGED outer constraints (0..400):
    // committed size stays 100x40 (resized is empty!), yet Paint MUST re-run with
    // inner pixel width 140!
    phases
        .lease()
        .set_box_props(leaf, BoxProps::max_size(Size::new(140.0, 100.0)))
        .expect("box");
    let before = phases.visits();
    phases.frame(false, &mut delta);
    let step = phases.visits().since(before);
    assert!(phases.resized().is_empty(), "committed size did not change");
    assert_eq!(step.lane(MEASURE), 1, "{step:?}");
    assert_eq!(
        step.lane(PAINT),
        1,
        "inner width change must trigger Paint: {step:?}"
    );
    assert_eq!(*paint_widths.lock().unwrap(), vec![Some(140)]);
    paint_widths.lock().unwrap().clear();

    // Remove the box back to NONE under unchanged outer constraints: rebox fires
    // Paint with the outer width 400!
    phases
        .lease()
        .set_box_props(leaf, BoxProps::NONE)
        .expect("unbox");
    let before = phases.visits();
    phases.frame(false, &mut delta);
    let step = phases.visits().since(before);
    assert!(phases.resized().is_empty());
    assert_eq!(
        step.lane(PAINT),
        1,
        "box removal must trigger Paint: {step:?}"
    );
    assert_eq!(*paint_widths.lock().unwrap(), vec![Some(400)]);
}

/// A tight-boxed label whose text changes runs 1 Measure visit (itself) and
/// 0 for its parent: the relayout cutoff stops at the label itself, one level
/// lower than with a `SizedBox` wrapper.
#[test]
fn tight_boxed_label_text_change_stops_at_leaf_zero_parent_measure() {
    use std::sync::Arc;

    use kui_text::{DeclaredStyles, StyleId, TextStyle};

    use crate::phase::TextConfig;

    crate::state! {
        struct PriceText {
            cents: Local<u64>,
        }
    }

    struct LabelLeaf {
        st: StateId<PriceText>,
        style: StyleId,
    }

    impl Body for LabelLeaf {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let cents = *rd.local(&rd.state(self.st).cents);
            cx.text_args(
                format_args!("${}.{:02}", cents / 100, cents % 100),
                self.style,
            )
            .size
        }
    }

    let fonts = Arc::new(kui_text::testing::plex_sans());
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(13.0).max_lines(1));
    let mut phases = Phases::new(
        Config::default().with_text(TextConfig::new(fonts, styles)),
        || {},
        (),
    );
    phases.set_viewport(400, 300, 1.0);
    let st = phases.lease().insert_state(|cx| PriceText {
        cents: cx.local(1_000),
    });
    let spec = MountSpec::new(NodeKind::new(1));
    let root = phases.root();
    let align = phases
        .lease()
        .mount(Some(root), At::End, spec, AlignBox::default())
        .expect("align");
    let col = phases
        .lease()
        .mount(
            Some(align),
            At::End,
            spec,
            Flex::column().cross(Cross::Start),
        )
        .expect("col");
    let label = phases
        .lease()
        .mount(Some(col), At::End, spec, LabelLeaf { st, style })
        .expect("label");
    phases
        .lease()
        .set_box_props(label, BoxProps::fixed(Size::new(140.0, 24.0)))
        .expect("fixed box");

    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(phases.rect(label), Some([0.0, 0.0, 140.0, 24.0]));

    // Drastically lengthen the label text (4 chars -> 11 chars): tight box keeps
    // size 140x24, so Measure stops at the label itself (1 Measure, 0 Place, 0 parent).
    phases
        .lease()
        .update(st, |s, m| s.cents.set(m, 999_999_999));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    let step = phases.visits().since(before);
    assert_eq!(phases.rect(label), Some([0.0, 0.0, 140.0, 24.0]));
    assert!(phases.resized().is_empty());
    assert_eq!(
        (step.lane(MEASURE), step.lane(PLACE)),
        (1, 0),
        "tight-boxed label text change must visit only the label: {step:?}"
    );
}

/// Box slab slots are recycled on both unmount and clear-to-`BoxProps::NONE`,
/// keeping peak slab size bounded across mount/clear/remount churn.
#[test]
fn box_slab_reuses_slots_on_unmount_and_clear_to_none() {
    let mut lay = Lay::new(400, 300, 1.0);
    let root = lay.phases.root();
    let col = lay.mount(Some(root), Flex::column());
    let spec = MountSpec::new(NodeKind::new(1));

    let mut ids = Vec::new();
    for _ in 0..32 {
        let id = lay
            .phases
            .lease()
            .mount(Some(col), At::End, spec, ())
            .expect("mount");
        lay.phases
            .lease()
            .set_box_props(id, BoxProps::width(80.0))
            .expect("box");
        ids.push(id);
    }
    lay.frame();
    assert_eq!(lay.phases.box_slab_counts(), (32, 0));

    // Clear half to NONE -> 16 freed.
    for &id in &ids[..16] {
        let old = lay
            .phases
            .lease()
            .set_box_props(id, BoxProps::NONE)
            .expect("clear");
        assert_eq!(old, BoxProps::width(80.0));
    }
    assert_eq!(lay.phases.box_slab_counts(), (32, 16));

    // Unmount the other half -> all 32 freed.
    for &id in &ids[16..] {
        lay.phases.lease().unmount(id).expect("unmount");
    }
    assert_eq!(lay.phases.box_slab_counts(), (32, 32));
    // Also unmount the cleared half.
    for &id in &ids[..16] {
        lay.phases.lease().unmount(id).expect("unmount");
    }
    lay.frame();
    assert_eq!(lay.phases.box_slab_counts(), (32, 32));

    // 50 rounds of mounting 32 boxed nodes, framing, and clearing/unmounting
    // must never grow the slab past peak 32.
    for round in 0..50_u32 {
        let mut round_ids = Vec::with_capacity(32);
        for k in 0..32_u32 {
            let id = lay
                .phases
                .lease()
                .mount(Some(col), At::End, spec, ())
                .expect("mount");
            lay.phases
                .lease()
                .set_box_props(id, BoxProps::fixed(Size::new(40.0 + (k % 5) as f32, 16.0)))
                .expect("box");
            round_ids.push(id);
        }
        lay.frame();
        assert_eq!(lay.phases.box_slab_counts(), (32, 0), "round {round}");
        for (idx, &id) in round_ids.iter().enumerate() {
            if idx % 2 == 0 {
                lay.phases
                    .lease()
                    .set_box_props(id, BoxProps::NONE)
                    .expect("clear");
            }
            lay.phases.lease().unmount(id).expect("unmount");
        }
        assert_eq!(lay.phases.box_slab_counts(), (32, 32), "round {round}");
    }
}

/// Flutter semantics (ADR-056 §3.4): parent constraints win, and debug builds
/// count boxes whose constrained axes are completely overridden by tight parent
/// constraints (`Visits::overridden_boxes()`).
#[test]
fn overridden_boxes_debug_counter_counts_tight_parent_override() {
    // 1. Tight 180x100 parent (`SizedBox::fixed`) + BoxProps::width(220): parent wins at 180x100, debug counts 1.
    let mut lay = Lay::new(180, 100, 1.0);
    let tight = lay.mount(None, SizedBox::fixed(Size::new(180.0, 100.0)));
    let leaf = lay.leaf(tight, 0);
    lay.want(0, 50.0, 20.0);
    lay.phases
        .lease()
        .set_box_props(leaf, BoxProps::width(220.0))
        .expect("box");
    let step = lay.frame();
    assert_eq!(lay.rect(leaf), [0.0, 0.0, 180.0, 100.0]);
    #[cfg(debug_assertions)]
    assert_eq!(step.overridden_boxes(), 1, "{step:?}");
    #[cfg(not(debug_assertions))]
    assert_eq!(step.overridden_boxes(), 0, "{step:?}");

    // 2. Loose parent (0..180 x 0..100) + BoxProps::width(120): NOT overridden (count 0).
    let mut lay = Lay::new(180, 100, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let leaf = lay.leaf(align, 0);
    lay.want(0, 50.0, 20.0);
    lay.phases
        .lease()
        .set_box_props(leaf, BoxProps::width(120.0))
        .expect("box");
    let step = lay.frame();
    assert_eq!(lay.rect(leaf), [0.0, 0.0, 120.0, 20.0]);
    assert_eq!(step.overridden_boxes(), 0, "{step:?}");

    // 3. Tight width 180, loose height (Flex::column with Cross::Stretch):
    //    - width(220) only constrains width, which is tight -> completely overridden (1 in debug).
    //    - fixed(220, 40) constrains both; height 40 still takes effect -> NOT completely overridden (0).
    let mut lay = Lay::new(180, 300, 1.0);
    let col = lay.mount(None, Flex::column().cross(Cross::Stretch));
    let a = lay.leaf(col, 0);
    let b = lay.leaf(col, 1);
    lay.want(0, 50.0, 20.0);
    lay.want(1, 50.0, 20.0);
    lay.phases
        .lease()
        .set_box_props(a, BoxProps::width(220.0))
        .expect("box a");
    lay.phases
        .lease()
        .set_box_props(b, BoxProps::fixed(Size::new(220.0, 40.0)))
        .expect("box b");
    let step = lay.frame();
    assert_eq!(lay.rect(a), [0.0, 0.0, 180.0, 20.0]);
    assert_eq!(lay.rect(b), [0.0, 20.0, 180.0, 40.0]);
    #[cfg(debug_assertions)]
    assert_eq!(
        step.overridden_boxes(),
        1,
        "only `a` is completely overridden: {step:?}"
    );
    #[cfg(not(debug_assertions))]
    assert_eq!(step.overridden_boxes(), 0, "{step:?}");
}

/// `Kids::child_named_hints` updates both `ParentData` and `BoxProps` in one
/// call and recycles slab slots when `has_box` turns false.
#[test]
fn child_named_hints_applies_and_clears_box_props_and_parent_data() {
    use crate::phase::{BuildCx, PlaceCx};

    crate::state! {
        struct Mode {
            boxed: Local<bool>,
        }
    }

    struct DynamicRow {
        st: StateId<Mode>,
    }

    struct TinyLeaf;
    impl Body for TinyLeaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(30.0, 15.0))
        }
    }

    impl Body for DynamicRow {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let boxed = *rd.local(&rd.state(self.st).boxed);
            let spec = MountSpec::new(NodeKind::new(1));
            cx.children(|kids| {
                let mut hints = Hints::NONE
                    .with_key(1)
                    .with_data(ParentData::align_self(AlignSelf::Center));
                if boxed {
                    hints = hints.with_box(BoxProps::fixed(Size::new(90.0, 25.0)));
                }
                kids.child_named_hints(1, spec, (), hints, || TinyLeaf)
                    .expect("child");
            });
        }

        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            Flex::row().measure(rd, cx)
        }

        fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
            Flex::row().place(rd, cx);
        }
    }

    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(200, 100, 1.0);
    let st = phases.lease().insert_state(|cx| Mode {
        boxed: cx.local(true),
    });
    let root = phases.root();
    let row = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            DynamicRow { st },
        )
        .expect("row");
    phases
        .lease()
        .set_box_props(row, BoxProps::fixed(Size::new(200.0, 100.0)))
        .expect("tight row");
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    let child = phases.nodes().children(row).unwrap().iter().next().unwrap();
    assert_eq!(phases.rect(child), Some([0.0, 38.0, 90.0, 25.0]));
    assert_eq!(phases.box_slab_counts(), (2, 0));

    // Toggle boxed off -> child's slot recycled, leaf returns to 30x15 centered vertically.
    phases.lease().update(st, |s, m| s.boxed.set(m, false));
    phases.frame(false, &mut delta);
    delta.reset();
    assert_eq!(phases.rect(child), Some([0.0, 43.0, 30.0, 15.0]));
    assert_eq!(phases.box_slab_counts(), (2, 1));
}

/// `Wrap` breaks lines greedily in whole device pixels, honors `gap`,
/// `line_gap`, `padding`, and `ParentData::BREAK` on both row and column
/// axes at scales `1.0`, `1.5`, and `2.0`, committing each child strictly once.
#[test]
fn wrap_greedy_breaks_gaps_padding_and_break_flag_at_three_scales() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let on_grid = |v: f32| {
            let p = v * scale;
            assert!((p - p.round()).abs() < 1e-3, "{v} off grid at {scale}");
            p.round() as i64
        };
        let px_of = |v: f32| on_grid(snap(v, scale));

        // Row wrap inside a loose AlignBox: 140 pt max width, padding (6, 4, 6, 4),
        // gap 8, line_gap 5 -> inner max = 128 pt.
        // Kids: a(50x18), b(50x24) -> line 1 = 108 <= 128;
        //       c(40x16) -> 108 + 8 + 40 = 156 > 128 -> breaks to line 2;
        //       d(30x20, BREAK) -> would fit (40 + 8 + 30 = 78 <= 128) but BREAK forces line 3!
        let mut lay = Lay::new((140.0 * scale) as u32, (200.0 * scale) as u32, scale);
        let align = lay.mount(None, AlignBox::default());
        let pad = EdgeInsets::symmetric(6.0, 4.0);
        let wrap = lay.mount(Some(align), Wrap::row().gap(8.0).line_gap(5.0).padding(pad));
        let a = lay.leaf(wrap, 0);
        let b = lay.leaf(wrap, 1);
        let c = lay.leaf(wrap, 2);
        let d = lay.flexed(wrap, 3, ParentData::line_break());
        lay.want(0, 50.0, 18.0);
        lay.want(1, 50.0, 24.0);
        lay.want(2, 40.0, 16.0);
        lay.want(3, 30.0, 20.0);
        lay.frame();

        for id in [a, b, c, d] {
            assert_eq!(
                lay.measures(id),
                1,
                "each wrap child committed once at {scale}"
            );
        }
        let [px_l, px_t, px_r, px_b] = [
            px_of(pad.left),
            px_of(pad.top),
            px_of(pad.right),
            px_of(pad.bottom),
        ];
        let gap = px_of(8.0);
        let lgap = px_of(5.0);
        let (ra, rb, rc, rd, rw) = (
            lay.rect(a),
            lay.rect(b),
            lay.rect(c),
            lay.rect(d),
            lay.rect(wrap),
        );
        // Line 1: a and b side by side.
        assert_eq!((on_grid(ra[0]), on_grid(ra[1])), (px_l, px_t), "{scale}");
        assert_eq!(
            (on_grid(rb[0]), on_grid(rb[1])),
            (px_l + on_grid(ra[2]) + gap, px_t),
            "{scale}"
        );
        // Line 2: c wrapped greedily below line 1 (thickness = max(18, 24) = 24).
        let line2_y = px_t + on_grid(rb[3]) + lgap;
        assert_eq!((on_grid(rc[0]), on_grid(rc[1])), (px_l, line2_y), "{scale}");
        // Line 3: d forced onto a new line by ParentData::BREAK.
        let line3_y = line2_y + on_grid(rc[3]) + lgap;
        assert_eq!((on_grid(rd[0]), on_grid(rd[1])), (px_l, line3_y), "{scale}");
        // Outer wrap hugs widest line (a + gap + b) + horizontal padding and total height + vertical padding.
        assert_eq!(
            on_grid(rw[2]),
            px_l + on_grid(ra[2]) + gap + on_grid(rb[2]) + px_r,
            "{scale}"
        );
        assert_eq!(on_grid(rw[3]), line3_y + on_grid(rd[3]) + px_b, "{scale}");

        // Column wrap: vertical runs stacking rightward (100 pt tall, gap 6, line_gap 10).
        let mut lay = Lay::new((200.0 * scale) as u32, (100.0 * scale) as u32, scale);
        let align = lay.mount(None, AlignBox::default());
        let wrap = lay.mount(Some(align), Wrap::column().gap(6.0).line_gap(10.0));
        let k0 = lay.leaf(wrap, 0);
        let k1 = lay.leaf(wrap, 1);
        let k2 = lay.leaf(wrap, 2);
        lay.want(0, 22.0, 45.0);
        lay.want(1, 30.0, 45.0); // 45 + 6 + 45 = 96 <= 100 -> col 1
        lay.want(2, 18.0, 20.0); // 96 + 6 + 20 = 122 > 100 -> col 2
        lay.frame();
        let (r0, r1, r2, rw) = (lay.rect(k0), lay.rect(k1), lay.rect(k2), lay.rect(wrap));
        assert_eq!((on_grid(r0[0]), on_grid(r0[1])), (0, 0), "{scale}");
        assert_eq!(
            (on_grid(r1[0]), on_grid(r1[1])),
            (0, on_grid(r0[3]) + px_of(6.0)),
            "{scale}"
        );
        assert_eq!(
            (on_grid(r2[0]), on_grid(r2[1])),
            (on_grid(r1[2]) + px_of(10.0), 0),
            "{scale}"
        );
        assert_eq!(
            (on_grid(rw[2]), on_grid(rw[3])),
            (
                on_grid(r1[2]) + px_of(10.0) + on_grid(r2[2]),
                on_grid(r0[3]) + px_of(6.0) + on_grid(r1[3])
            ),
            "{scale}"
        );
    }
}

/// `Wrap` distributes free main space per line (`main`), free cross space across
/// lines (`align_content`), per-child `SelfAlign`, and `Cross::Baseline`.
#[test]
fn wrap_main_align_content_self_align_and_baseline() {
    // 1. All 6 `align_content` distributions on two lines of height 20 + 20 in 100 tall viewport.
    let cases = [
        (Main::Start, [0.0, 20.0]),
        (Main::End, [60.0, 80.0]),
        (Main::Center, [30.0, 50.0]),
        (Main::SpaceBetween, [0.0, 80.0]),
        (Main::SpaceAround, [15.0, 65.0]),
        (Main::SpaceEvenly, [20.0, 60.0]),
    ];
    for (ac, want_y) in cases {
        let mut lay = Lay::new(100, 100, 1.0);
        let wrap = lay.mount(None, Wrap::row().align_content(ac));
        let a = lay.leaf(wrap, 0);
        let b = lay.flexed(wrap, 0, ParentData::line_break());
        lay.want(0, 40.0, 20.0);
        lay.frame();
        assert_eq!(lay.offsets(&[a, b], true), want_y, "{ac:?}");
    }

    // 2. Per-line `main` distribution (SpaceBetween) + per-child `SelfAlign` within a line.
    let mut lay = Lay::new(100, 60, 1.0);
    let wrap = lay.mount(
        None,
        Wrap::row().main(Main::SpaceBetween).cross(Cross::Start),
    );
    let a = lay.flexed(wrap, 0, ParentData::align_self(AlignSelf::End));
    let b = lay.flexed(wrap, 1, ParentData::align_self(AlignSelf::Center));
    let c = lay.leaf(wrap, 2); // tallest on line 1 (30)
    lay.want(0, 20.0, 10.0);
    lay.want(1, 20.0, 10.0);
    lay.want(2, 20.0, 30.0);
    lay.frame();
    // Free main = 100 - 60 = 40 -> x = [0, 40, 80].
    assert_eq!(lay.offsets(&[a, b, c], false), [0.0, 40.0, 80.0]);
    // Line thickness = 30 -> y: End = 20, Center = 10, Start = 0.
    assert_eq!(lay.offsets(&[a, b, c], true), [20.0, 10.0, 0.0]);

    // 3. `Cross::Baseline` on horizontal `Wrap` aligns baselines per line and propagates
    //    its first-line baseline (24) to an enclosing baseline `Flex` row.
    let mut lay = Lay::new(200, 100, 1.0);
    let st = lay.st;
    let align = lay.mount(None, AlignBox::default());
    let outer = lay.mount(Some(align), Flex::row().cross(Cross::Baseline));
    let wrap = lay.mount(
        Some(outer),
        Wrap::row().cross(Cross::Baseline).line_gap(4.0),
    );
    lay.phases
        .lease()
        .set_box_props(wrap, BoxProps::max_size(Size::new(100.0, 100.0)))
        .expect("wrap width");
    let b0 = lay.mount(Some(wrap), Based { st, k: 0, base: 3 }); // 40x30, baseline 24 (above=24, below=6)
    let b1 = lay.mount(Some(wrap), Based { st, k: 1, base: 4 }); // 40x12, baseline 10 (y=14)
    let b2 = lay.mount(Some(wrap), Based { st, k: 2, base: 5 }); // 60x20 -> wraps to line 2!
    let b3 = lay.leaf(wrap, 6); // 20x10, no baseline -> bottom on line 2's baseline (14) -> y = 34 + (14-10)=38
    let peer = lay.mount(Some(outer), Based { st, k: 1, base: 4 }); // baseline 10 beside wrap's baseline 24 -> y=14!
    lay.want(0, 40.0, 30.0);
    lay.want(1, 40.0, 12.0);
    lay.want(2, 60.0, 20.0);
    lay.want(3, 24.0, 0.0);
    lay.want(4, 10.0, 0.0);
    lay.want(5, 14.0, 0.0);
    lay.want(6, 20.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(b0)[1], 0.0);
    assert_eq!(lay.rect(b1)[1], 14.0);
    assert_eq!(lay.rect(b2)[1], 34.0);
    assert_eq!(lay.rect(b3)[1], 38.0);
    assert_eq!(lay.rect(peer)[1], 14.0, "wrap's first-line baseline is 24");
}

/// Opt-in `Flex` `shrink` weights deficit cuts by `shrink * natural_size`,
/// enforces `BoxProps::min` floors with one redistribution pass, leaves
/// non-overflowing rows unshrunk, and re-runs on dynamic `BoxProps::min` edits.
#[test]
fn flex_shrink_proportional_weighting_and_min_floor_at_three_scales() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let on_grid = |v: f32| {
            let p = v * scale;
            assert!((p - p.round()).abs() < 1e-3, "{v} off grid at {scale}");
            p.round() as i64
        };
        let px_of = |v: f32| on_grid(snap(v, scale));

        // 1. No overflow -> shrinkable children stay at their natural widths.
        let mut lay = Lay::new((300.0 * scale) as u32, (40.0 * scale) as u32, scale);
        let row = lay.mount(None, Flex::row());
        let a = lay.flexed(row, 0, ParentData::shrink(1));
        let b = lay.flexed(row, 1, ParentData::shrink(2));
        lay.want(0, 80.0, 20.0);
        lay.want(1, 100.0, 20.0);
        lay.frame();
        assert_eq!(
            on_grid(lay.rect(a)[2]),
            px_of(80.0),
            "no overflow at {scale}"
        );
        assert_eq!(
            on_grid(lay.rect(b)[2]),
            px_of(100.0),
            "no overflow at {scale}"
        );

        // 2. Proportional weighting by `shrink * natural_size`:
        //    a: nat=60, shrink=1 -> weight=60
        //    b: nat=120, shrink=1 -> weight=120  (1:2 ratio solely from natural size!)
        //    c: nat=60, shrink=2 -> weight=120   (1:2 ratio solely from shrink factor!)
        //    total_nat = 240 in 190 -> deficit = 50 -> cuts = 10, 20, 20 -> widths = 50, 100, 40.
        let mut lay = Lay::new((190.0 * scale) as u32, (40.0 * scale) as u32, scale);
        let row = lay.mount(None, Flex::row());
        let a = lay.flexed(row, 0, ParentData::shrink(1));
        let b = lay.flexed(row, 1, ParentData::shrink(1));
        let c = lay.flexed(row, 2, ParentData::shrink(2));
        lay.want(0, 60.0, 20.0);
        lay.want(1, 120.0, 20.0);
        lay.want(2, 60.0, 20.0);
        lay.frame();
        assert_eq!(on_grid(lay.rect(a)[2]), px_of(50.0), "a at {scale}");
        assert_eq!(on_grid(lay.rect(b)[2]), px_of(100.0), "b at {scale}");
        assert_eq!(on_grid(lay.rect(c)[2]), px_of(40.0), "c at {scale}");
        assert_eq!(
            on_grid(lay.rect(a)[2]) + on_grid(lay.rect(b)[2]) + on_grid(lay.rect(c)[2]),
            px_of(190.0),
            "exact fit at {scale}"
        );

        // 3. `BoxProps::min` floor + single redistribution pass + dynamic min edit:
        //    a: nat=100, shrink=2, min=85; b: nat=100, shrink=1, min=0; avail=140 (deficit=60).
        //    Pass 1: a cut=40 -> 60 < 85 -> clamped to snap(85); redistribution takes the rest from b.
        let mut lay = Lay::new((140.0 * scale) as u32, (40.0 * scale) as u32, scale);
        let row = lay.mount(None, Flex::row());
        let a = lay.flexed(row, 0, ParentData::shrink(2));
        let b = lay.flexed(row, 1, ParentData::shrink(1));
        lay.want(0, 100.0, 20.0);
        lay.want(1, 100.0, 20.0);
        lay.phases
            .lease()
            .set_box_props(a, BoxProps::min_size(Size::new(85.0, 0.0)))
            .expect("min box");
        lay.frame();
        assert_eq!(on_grid(lay.rect(a)[2]), px_of(85.0), "min floor at {scale}");
        assert_eq!(
            on_grid(lay.rect(b)[2]),
            px_of(140.0) - px_of(85.0),
            "redistributed at {scale}"
        );

        // Dynamic BoxProps::min edit (85 -> 95) re-runs Flex via dry_used walk!
        lay.phases
            .lease()
            .set_box_props(a, BoxProps::min_size(Size::new(95.0, 0.0)))
            .expect("min edit");
        lay.frame();
        assert_eq!(
            on_grid(lay.rect(a)[2]),
            px_of(95.0),
            "updated min at {scale}"
        );
        assert_eq!(
            on_grid(lay.rect(b)[2]),
            px_of(140.0) - px_of(95.0),
            "updated b at {scale}"
        );

        // 4. `min == 0` with `cut > nat` clamps cleanly at 0 and redistributes excess cut:
        //    a: nat=20, shrink=10 (w=200); b: nat=100, shrink=1 (w=100); avail=60 (deficit=60).
        //    Pass 1: cut_a=40 > 20 -> clamps to 0 (absorbed 20); redistribution cuts b by 40 -> 60.
        let mut lay = Lay::new((60.0 * scale) as u32, (40.0 * scale) as u32, scale);
        let row = lay.mount(None, Flex::row());
        let a = lay.flexed(row, 0, ParentData::shrink(10));
        let b = lay.flexed(row, 1, ParentData::shrink(1));
        lay.want(0, 20.0, 10.0);
        lay.want(1, 100.0, 10.0);
        lay.frame();
        assert_eq!(on_grid(lay.rect(a)[2]), 0, "clamped at 0 at {scale}");
        assert_eq!(
            on_grid(lay.rect(b)[2]),
            px_of(60.0),
            "absorbed excess at {scale}"
        );
    }

    // 5. All-floored overflow + interaction with deferred CSS Cross::Stretch and flex children.
    let mut lay = Lay::new(120, 100, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let row = lay.mount(Some(align), Flex::row().cross(Cross::Start));
    let shrunk = lay.flexed(
        row,
        0,
        ParentData::shrink(1).with_align_self(AlignSelf::Stretch),
    );
    let rigid = lay.leaf(row, 1);
    let flex = lay.flexed(row, 2, ParentData::flex(1));
    lay.want(0, 100.0, 10.0);
    lay.want(1, 60.0, 32.0);
    lay.want(2, 10.0, 12.0);
    lay.phases
        .lease()
        .set_box_props(shrunk, BoxProps::min_size(Size::new(70.0, 0.0)))
        .expect("min");
    lay.frame();
    // Needed 160 in 120 -> deficit 40 -> shrunk wants 60, clamped to min 70;
    // rigid stays 60; flex gets 0 free; shrunk stretches vertically to rigid's 32.
    assert_eq!(lay.rect(shrunk), [0.0, 0.0, 70.0, 32.0]);
    assert_eq!(lay.rect(rigid), [70.0, 0.0, 60.0, 32.0]);
    assert_eq!(lay.rect(flex)[2], 0.0);
}

/// `Stack` excludes `ParentData::POSITIONED` children from its size, constrains
/// opposite-inset axes tight to `(inner - a - b).max(0)`, places from inner
/// padded edges with signed whole device pixels (negative offsets allowed), and
/// falls back to alignment on unset axes at scales `1.0`, `1.5`, and `2.0`.
#[test]
fn stack_positioned_insets_excluded_from_sizing_at_three_scales() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let on_grid = |v: f32| {
            let p = v * scale;
            assert!((p - p.round()).abs() < 1e-3, "{v} off grid at {scale}");
            p.round() as i64
        };
        let px_of = |v: f32| on_grid(snap(v, scale));

        let mut lay = Lay::new((300.0 * scale) as u32, (200.0 * scale) as u32, scale);
        let align = lay.mount(None, AlignBox::default());
        let pad = EdgeInsets {
            left: 6.0,
            top: 4.0,
            right: 8.0,
            bottom: 6.0,
        };
        let stack = lay.mount(
            Some(align),
            Stack::new().align(Align2::CENTER_CENTER).padding(pad),
        );
        // Flow child: 80x40 -> stack sizes to (80 + 14) x (40 + 10) = 94 x 50.
        let flow = lay.leaf(stack, 0);
        // Huge positioned child (220x150) must NOT grow the stack!
        let badge = lay.flexed(stack, 1, ParentData::positioned());
        // Opposite horizontal insets (left=10, right=10) constrain width tight to 80 - 20 = 60;
        // unset vertical axis falls back to Stack's CENTER alignment.
        let bar = lay.flexed(stack, 2, ParentData::positioned());
        lay.want(0, 80.0, 40.0);
        lay.want(1, 220.0, 150.0);
        lay.want(2, 12.0, 10.0);
        lay.phases
            .lease()
            .set_box_props(badge, BoxProps::NONE.with_top(-4.0).with_right(-4.0))
            .expect("badge inset");
        lay.phases
            .lease()
            .set_box_props(bar, BoxProps::NONE.with_left(10.0).with_right(10.0))
            .expect("bar inset");
        lay.frame();

        let [pl, pt, pr, pb] = [
            px_of(pad.left),
            px_of(pad.top),
            px_of(pad.right),
            px_of(pad.bottom),
        ];
        let (rs, rf, rbadge, rbar) = (
            lay.rect(stack),
            lay.rect(flow),
            lay.rect(badge),
            lay.rect(bar),
        );
        // Stack size ignores the 220x150 positioned badge completely!
        assert_eq!(on_grid(rs[2]), pl + on_grid(rf[2]) + pr, "{scale}");
        assert_eq!(on_grid(rs[3]), pt + on_grid(rf[3]) + pb, "{scale}");
        // Badge sits at right=-4, top=-4 from inner padded edges:
        // x = pl + inner_w - (-4) - badge_w = pl + 80 + 4 - 220 = pl - 136; y = pt - 4.
        assert_eq!(
            on_grid(rbadge[0]),
            pl + on_grid(rf[2]) - (-px_of(4.0)) - on_grid(rbadge[2]),
            "badge right=-4 at {scale}"
        );
        assert_eq!(
            on_grid(rbadge[1]),
            pt - px_of(4.0),
            "badge top=-4 at {scale}"
        );
        assert_eq!(
            on_grid(rbadge[2]),
            px_of(220.0),
            "unconstrained badge width at {scale}"
        );
        // Bar constrained tight horizontally to inner_w - 10 - 10 = 60, centered vertically in 40 -> pt + 15.
        assert_eq!(on_grid(rbar[0]), pl + px_of(10.0), "{scale}");
        assert_eq!(
            on_grid(rbar[2]),
            on_grid(rf[2]) - px_of(10.0) - px_of(10.0),
            "opposite inset tight width at {scale}"
        );
        let free_y = on_grid(rf[3]) - on_grid(rbar[3]);
        assert_eq!(
            on_grid(rbar[1]),
            pt + (free_y - free_y / 2),
            "unset axis alignment fallback at {scale}"
        );

        // Dynamic single-inset edit moves badge without re-measuring badge itself!
        let before_badge_m = lay.measures(badge);
        lay.phases
            .lease()
            .set_box_props(badge, BoxProps::NONE.with_top(2.0).with_left(3.0))
            .expect("move badge");
        lay.frame();
        assert_eq!(on_grid(lay.rect(badge)[0]), pl + px_of(3.0), "{scale}");
        assert_eq!(on_grid(lay.rect(badge)[1]), pt + px_of(2.0), "{scale}");
        assert_eq!(
            lay.measures(badge),
            before_badge_m,
            "single-inset move must not re-measure badge at {scale}"
        );
    }

    // All-positioned stack under loose constraints shrinks to padding only.
    let mut lay = Lay::new(200, 120, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let stack = lay.mount(Some(align), Stack::new().padding(EdgeInsets::all(5.0)));
    let p = lay.flexed(stack, 0, ParentData::positioned());
    lay.want(0, 90.0, 50.0);
    lay.frame();
    assert_eq!(lay.rect(stack), [0.0, 0.0, 10.0, 10.0]);
    assert_eq!(lay.rect(p), [5.0, 5.0, 90.0, 50.0]);
}

/// PR 8 & PR 9a polish: (1) mixed single-axis `SelfAlign::Stretch` in a loose
/// `Stack` contributes its non-stretched axis to 2D-stretched siblings;
/// (2) removing `BoxProps` from an unmeasured node clears its index immediately.
#[test]
fn stack_mixed_single_axis_stretch_and_unmeasured_box_remove_polish() {
    // 1. PR 8 polish: (Stretch, End) leaf (40x25) + (Stretch, Stretch) leaf (10x10)
    //    under 2D-loose (0..300 x 0..200) -> width stretches to 300, height stretches to 25 (NOT 200!).
    let mut lay = Lay::new(300, 200, 1.0);
    let align = lay.mount(None, AlignBox::default());
    let stack = lay.mount(Some(align), Stack::new());
    let header = lay.flexed(
        stack,
        0,
        ParentData::align(SelfAlign::new(AlignSelf::Stretch, AlignSelf::End)),
    );
    let bg = lay.flexed(stack, 1, ParentData::align_self(AlignSelf::Stretch));
    lay.want(0, 40.0, 25.0);
    lay.want(1, 10.0, 10.0);
    lay.frame();
    assert_eq!(lay.rect(stack), [0.0, 0.0, 300.0, 25.0]);
    assert_eq!(lay.rect(header), [0.0, 0.0, 300.0, 25.0]);
    assert_eq!(lay.rect(bg), [0.0, 0.0, 300.0, 25.0]);

    // 2. PR 9a polish: add then remove BoxProps on a freshly mounted, never-measured
    //    node before any frame -> slab slot recycled AND no lingering BOX_REBOX bit.
    let mut lay = Lay::new(200, 100, 1.0);
    let row = lay.mount(None, Flex::row());
    let leaf = lay.leaf(row, 0);
    lay.want(0, 50.0, 20.0);
    lay.phases
        .lease()
        .set_box_props(leaf, BoxProps::width(120.0))
        .expect("add");
    let old = lay
        .phases
        .lease()
        .set_box_props(leaf, BoxProps::NONE)
        .expect("remove before first measure");
    assert_eq!(old, BoxProps::width(120.0));
    assert_eq!(lay.phases.box_slab_counts(), (1, 1));
    lay.frame();
    assert_eq!(lay.rect(leaf), [0.0, 0.0, 50.0, 20.0]);
    assert_eq!(lay.phases.box_slab_counts(), (1, 1));
}

/// A row of more shrinkable children than the shrink pass holds inline (40
/// past 32) spills into a kept buffer: each child still gives up room in
/// proportion to `shrink * natural`, and a second overflow, reusing the
/// buffer, is exact too.
#[test]
fn flex_shrink_past_the_inline_capacity_is_exact_at_three_scales() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let px = |v: f32| (v * scale).round() as i64;
        let mut lay = Lay::new((600.0 * scale) as u32, (40.0 * scale) as u32, scale);
        let row = lay.mount(None, Flex::row());
        let kids: Vec<NodeId> = (0..40)
            .map(|n| lay.flexed(row, n % 2, ParentData::shrink(1)))
            .collect();
        // Naturals 20 and 40 over 20 children each: 1,200 in 600, so every
        // child gives up half its natural width.
        lay.want(0, 20.0, 20.0);
        lay.want(1, 40.0, 20.0);
        lay.frame();
        let widths = |lay: &Lay| -> Vec<i64> { kids.iter().map(|&k| px(lay.rect(k)[2])).collect() };
        let want: Vec<i64> = (0..40).map(|n| px([10.0, 20.0][n % 2])).collect();
        assert_eq!(widths(&lay), want, "first overflow at {scale}");
        // Naturals 20 and 80: 2,000 in 600, a cut of 70 % each.
        lay.want(1, 80.0, 20.0);
        lay.frame();
        let want: Vec<i64> = (0..40).map(|n| px([6.0, 24.0][n % 2])).collect();
        assert_eq!(widths(&lay), want, "second overflow at {scale}");
        let right = lay.rect(kids[39]);
        assert_eq!(
            px(right[0] + right[2]),
            px(600.0),
            "the row fits at {scale}"
        );
    }
}

/// `BoxStore`'s rebox bit across two box writes before one frame: the node
/// below reads its constraints in Build, so a commit under new inner
/// constraints must give it a second-round Build, and the Build must see
/// them.
mod rebox {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::phase::{BUILD, BuildCx};

    type Seen = Arc<Mutex<Vec<Option<Constraints>>>>;

    struct Adaptive {
        seen: Seen,
    }

    impl Body for Adaptive {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            self.seen.lock().unwrap().push(cx.constraints());
        }

        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(50.0, 20.0))
        }
    }

    /// The loose parent's constraints.
    fn outer() -> Constraints {
        Constraints::loose(Size::new(400.0, 300.0))
    }

    /// An `Adaptive` node under a loose `AlignBox`, committed once unboxed and
    /// then (with `width_200`) under `BoxProps::width(200)`, with the Builds'
    /// views cleared.
    fn committed(width_200: bool) -> (Phases, NodeId, Seen, FrameDelta) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(400, 300, 1.0);
        let root = phases.root();
        let spec = MountSpec::new(NodeKind::new(1));
        let align = phases
            .lease()
            .mount(Some(root), At::End, spec, AlignBox::default())
            .expect("align");
        let node = phases
            .lease()
            .mount(
                Some(align),
                At::End,
                spec,
                Adaptive {
                    seen: Arc::clone(&seen),
                },
            )
            .expect("adaptive");
        let mut delta = FrameDelta::new();
        phases.frame(false, &mut delta);
        delta.reset();
        if width_200 {
            phases
                .lease()
                .set_box_props(node, BoxProps::width(200.0))
                .expect("mounted");
            phases.frame(false, &mut delta);
            delta.reset();
            assert_eq!(phases.rect(node).map(|r| r[2]), Some(200.0));
        }
        seen.lock().unwrap().clear();
        (phases, node, seen, delta)
    }

    /// Runs one frame: its Builds and what they saw.
    fn frame(
        phases: &mut Phases,
        delta: &mut FrameDelta,
        seen: &Seen,
    ) -> (u64, Vec<Option<Constraints>>) {
        let before = phases.visits();
        phases.frame(false, delta);
        delta.reset();
        let builds = phases.visits().since(before).lane(BUILD);
        (builds, std::mem::take(&mut *seen.lock().unwrap()))
    }

    /// Control: one removal of the box that bound the node.
    #[test]
    fn removing_a_binding_box_gives_a_second_round() {
        let (mut phases, node, seen, mut delta) = committed(true);
        phases
            .lease()
            .set_box_props(node, BoxProps::NONE)
            .expect("mounted");
        let step = frame(&mut phases, &mut delta, &seen);
        assert_eq!(step, (1, vec![Some(outer())]));
        assert_eq!(phases.rect(node).map(|r| r[2]), Some(50.0));
        assert_eq!(phases.box_slab_counts(), (1, 1));
    }

    /// The removal leaves a rebox pending; the inset-only box added after
    /// it must keep it, since its slot's inner is not what the last commit
    /// ran under.
    #[test]
    fn an_inset_only_box_added_after_a_removal_keeps_the_rebox() {
        let (mut phases, node, seen, mut delta) = committed(true);
        {
            let mut lease = phases.lease();
            lease.set_box_props(node, BoxProps::NONE).expect("mounted");
            lease
                .set_box_props(node, BoxProps::NONE.with_left(10.0))
                .expect("mounted");
        }
        let step = frame(&mut phases, &mut delta, &seen);
        assert_eq!(step, (1, vec![Some(outer())]));
        assert_eq!(phases.inner_constraints(node), Some(outer()));
        assert_eq!(phases.box_slab_counts(), (1, 0));
    }

    /// Removed, given an inset-only box, and removed again: the pending
    /// rebox survives both writes.
    #[test]
    fn a_rebox_survives_an_inset_only_box_added_and_removed() {
        let (mut phases, node, seen, mut delta) = committed(true);
        {
            let mut lease = phases.lease();
            lease.set_box_props(node, BoxProps::NONE).expect("mounted");
            lease
                .set_box_props(node, BoxProps::NONE.with_left(10.0))
                .expect("mounted");
            lease.set_box_props(node, BoxProps::NONE).expect("mounted");
        }
        let step = frame(&mut phases, &mut delta, &seen);
        assert_eq!(step, (1, vec![Some(outer())]));
        assert_eq!(phases.rect(node).map(|r| r[2]), Some(50.0));
        assert_eq!(phases.box_slab_counts(), (1, 1));
    }

    /// The binding box replaced by an inset-only one (no rebox: the slot
    /// keeps the last commit's inner), then removed: the slot's inner was
    /// not the outer constraints, so the removal reboxes.
    #[test]
    fn removing_a_box_whose_last_commit_was_bound_reboxes() {
        let (mut phases, node, seen, mut delta) = committed(true);
        {
            let mut lease = phases.lease();
            lease
                .set_box_props(node, BoxProps::NONE.with_left(10.0))
                .expect("mounted");
            lease.set_box_props(node, BoxProps::NONE).expect("mounted");
        }
        let step = frame(&mut phases, &mut delta, &seen);
        assert_eq!(step, (1, vec![Some(outer())]));
        assert_eq!(phases.inner_constraints(node), Some(outer()));
        assert_eq!(phases.box_slab_counts(), (1, 1));
    }

    /// A box that does not bind (a maximum past the parent's) leaves the
    /// inner constraints as they were: no second round, adding it or
    /// removing it. A binding one still asks one (positive control).
    #[test]
    fn a_box_that_does_not_bind_asks_no_second_round() {
        let (mut phases, node, seen, mut delta) = committed(false);
        let wide = BoxProps::max_size(Size::new(1_000.0, 1_000.0));
        phases.lease().set_box_props(node, wide).expect("mounted");
        assert_eq!(frame(&mut phases, &mut delta, &seen), (0, vec![]));
        assert_eq!(phases.inner_constraints(node), Some(outer()));
        assert_eq!(phases.box_slab_counts(), (1, 0));
        phases
            .lease()
            .set_box_props(node, BoxProps::NONE)
            .expect("mounted");
        assert_eq!(frame(&mut phases, &mut delta, &seen), (0, vec![]));
        assert_eq!(phases.box_slab_counts(), (1, 1));
        phases
            .lease()
            .set_box_props(node, BoxProps::width(200.0))
            .expect("mounted");
        let bound = Constraints {
            min: Size::new(200.0, 0.0),
            max: Size::new(200.0, 300.0),
        };
        assert_eq!(
            frame(&mut phases, &mut delta, &seen),
            (1, vec![Some(bound)])
        );
        assert_eq!(phases.box_slab_counts(), (1, 0));
    }
}

/// An infinite minimum fills a finite parent maximum, as `SizedBox` does,
/// and is no minimum under an unbounded parent: never a zero-wide node and
/// never an infinite minimum.
#[test]
fn an_infinite_box_minimum_fills_the_parent() {
    let fill = BoxProps::width(f32::INFINITY);
    let loose = Constraints::loose(Size::new(400.0, 300.0));
    let tight_400 = Constraints {
        min: Size::new(400.0, 0.0),
        max: Size::new(400.0, 300.0),
    };
    assert_eq!(fill.within(loose), tight_400);
    assert_eq!(
        fill.within(loose),
        SizedBox::width(f32::INFINITY).within(loose)
    );
    assert_eq!(
        BoxProps::min_size(Size::new(f32::INFINITY, 0.0)).within(loose),
        tight_400
    );
    let unbounded = Constraints::loose(Size::new(f32::INFINITY, 300.0));
    let inner = fill.within(unbounded);
    assert_eq!(inner.min.width, 0.0);
    assert_eq!(inner.max.width, f32::INFINITY);
    assert!(inner.is_valid(), "{inner:?}");
    // The height axis does the same.
    let fill_h = BoxProps::height(f32::INFINITY);
    let tight_300 = Constraints {
        min: Size::new(0.0, 300.0),
        max: Size::new(400.0, 300.0),
    };
    assert_eq!(fill_h.within(loose), tight_300);
    let unbounded_h = Constraints::loose(Size::new(400.0, f32::INFINITY));
    let inner_h = fill_h.within(unbounded_h);
    assert_eq!(inner_h.min.height, 0.0);
    assert_eq!(inner_h.max.height, f32::INFINITY);
    assert!(inner_h.is_valid(), "{inner_h:?}");
    // NaN and negative minimums are still none.
    assert_eq!(BoxProps::width(f32::NAN).min.width, 0.0);
    assert_eq!(BoxProps::width(-5.0).min.width, 0.0);
}

/// An infinite minimum is no shrink floor (it fills the target the row
/// gives it), so a shrinkable child carrying one still shrinks.
#[test]
fn a_shrinkable_child_with_an_infinite_box_minimum_still_shrinks() {
    for scale in [1.0_f32, 1.5] {
        let px = |v: f32| (v * scale).round() as i64;
        let mut lay = Lay::new((600.0 * scale) as u32, (40.0 * scale) as u32, scale);
        let row = lay.mount(None, Flex::row());
        let fill = lay.flexed(row, 0, ParentData::shrink(1));
        let other = lay.flexed(row, 1, ParentData::shrink(1));
        lay.phases
            .lease()
            .set_box_props(fill, BoxProps::width(f32::INFINITY))
            .expect("mounted");
        // Naturals 400 and 400: 800 in 600, so each gives up 100.
        lay.want(0, 400.0, 20.0);
        lay.want(1, 400.0, 20.0);
        lay.frame();
        assert_eq!(px(lay.rect(fill)[2]), px(300.0), "fill at {scale}");
        assert_eq!(px(lay.rect(other)[2]), px(300.0), "other at {scale}");
    }
}
