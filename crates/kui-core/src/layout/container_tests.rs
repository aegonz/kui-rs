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
