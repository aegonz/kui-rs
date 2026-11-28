//! Dry queries (design §8: the charge, the `dry_used` walk, the spare's
//! scope, the late run of a dry hit before a commit under other
//! constraints or an unmeasure) and F-132's layout rounds (§9: a virtual
//! list, a node mounted in round 2, a nested pair, the two-a-frame bound
//! and the cap).

use std::cell::Cell;

use kui_records::DeltaCapacity;

use super::*;
use crate::cells::Local;

crate::state! {
    /// What the test nodes read.
    struct World {
        values: Box<[Local<f32>]>,
        flags: Box<[Local<bool>]>,
    }
}

/// A leaf as wide as value `w` and 10 tall, within its constraints; with
/// `writes`, its Measure writes value 7.
struct Item {
    st: StateId<World>,
    w: usize,
    writes: bool,
}

impl Body for Item {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let width = *rd.local(&rd.state(self.st).values[self.w]);
        if self.writes {
            cx.update(self.st, move |world, marks| {
                world.values[7].set(marks, width);
            });
        }
        cx.constraints().constrain(Size::new(width, 10.0))
    }
}

/// How an [`Asker`] commits its children.
#[derive(Clone, Copy)]
enum Commit {
    /// Tight to this size.
    Tight(Size),
    /// Up to the width value `k` holds, any height.
    UpTo(usize),
    /// Under no bound.
    Unbounded,
}

/// A two-pass parent: it asks each child its size, under `ask` (`twice`:
/// twice) and, with `at_committed`, first under its committed constraints
/// (the query its entry answers); then commits it, unless flag 0 is set
/// and `skip`. Its width is the widest answer, its height its children's.
struct Asker {
    st: StateId<World>,
    ask: Option<Constraints>,
    twice: bool,
    at_committed: bool,
    commit: Commit,
    skip: bool,
    measures: Cell<u32>,
}

impl Asker {
    const fn new(st: StateId<World>, commit: Commit) -> Self {
        Self {
            st,
            ask: None,
            twice: false,
            at_committed: false,
            commit,
            skip: false,
            measures: Cell::new(0),
        }
    }
}

impl Body for Asker {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.measures.set(self.measures.get() + 1);
        let world = rd.state(self.st);
        let skip = self.skip && *rd.local(&world.flags[0]);
        let commit = match self.commit {
            Commit::Tight(size) => Constraints::tight(size),
            Commit::UpTo(k) => Constraints::loose(Size::new(*rd.local(&world.values[k]), 100.0)),
            Commit::Unbounded => UNBOUNDED,
        };
        let (mut widest, mut height) = (0.0_f32, 0.0);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            if self.at_committed
                && let Some(committed) = cx.committed(child)
            {
                widest = widest.max(cx.size_of(child, committed).width);
            }
            if let Some(ask) = self.ask {
                widest = widest.max(cx.size_of(child, ask).width);
                if self.twice {
                    cx.size_of(child, ask);
                }
            }
            if !skip {
                height += cx.measure(child, commit).height;
            }
        }
        Size::new(widest, height)
    }
}

/// A row of a [`List`]: 10 tall.
struct Row;

impl Body for Row {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(0.0, 10.0))
    }
}

/// A virtual list: its Build keeps a row for each `step` units of its
/// committed width (none before its first commit), after its other
/// children, and reads flag 1; its Measure commits each child tight to
/// its width shared among them all, in a column. With `nest`, its Build
/// mounts one more list as its first child once it has constraints.
struct List {
    st: StateId<World>,
    step: f32,
    nest: bool,
    rows: Vec<NodeId>,
    builds: u32,
}

impl List {
    const fn new(st: StateId<World>, step: f32) -> Self {
        Self {
            st,
            step,
            nest: false,
            rows: Vec::new(),
            builds: 0,
        }
    }
}

impl Body for List {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.builds += 1;
        let _ = rd.local(&rd.state(self.st).flags[1]);
        let node = cx.node();
        let Some(c) = cx.constraints() else {
            return;
        };
        if self.nest
            && self.rows.is_empty()
            && cx
                .nodes()
                .children(node)
                .is_none_or(|kids| kids.first().is_none())
        {
            let inner = List::new(self.st, self.step);
            cx.mount(
                Some(node),
                At::Start,
                MountSpec::new(NodeKind::new(2)),
                inner,
            )
            .expect("a mount");
        }
        let rows = (c.max.width / self.step) as usize;
        while self.rows.len() < rows {
            let row = cx
                .mount(Some(node), At::End, MountSpec::new(NodeKind::new(3)), Row)
                .expect("a mount");
            self.rows.push(row);
        }
        while self.rows.len() > rows {
            let row = self.rows.pop().expect("a row");
            cx.unmount(row, |_| {}).expect("an unmount");
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let count = std::iter::successors(cx.first_child(), |&at| cx.next_sibling(at)).count();
        let width = (c.max.width / count.max(1) as f32).floor();
        let under = Constraints {
            min: Size::new(width, 0.0),
            max: Size::new(width, f32::INFINITY),
        };
        let mut height = 0.0;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            height += cx.measure(child, under).height;
        }
        c.constrain(Size::new(c.max.width, height))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut y = 0.0;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, 0.0, y);
            y += cx.child_size(child).height;
        }
    }
}

/// A link of a chain: once it has constraints, its Build mounts the next
/// link, so each round mounts one more.
struct Link;

impl Body for Link {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = cx.node();
        let empty = cx
            .nodes()
            .children(node)
            .is_none_or(|kids| kids.first().is_none());
        if cx.constraints().is_some() && empty {
            cx.mount(Some(node), At::End, MountSpec::new(NodeKind::new(4)), Link)
                .expect("a mount");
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

/// A strict window laid out in a viewport, with the world.
struct Lay {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<World>,
    last: Frame,
}

impl Lay {
    fn new(width: u32) -> Self {
        Self::with(width, true)
    }

    /// With `strict` off, a phase write that marks a lane already run
    /// defers its reader to the next frame instead of stopping the test.
    fn with(width: u32, strict: bool) -> Self {
        let config = Config {
            cells: 64,
            nodes: 256,
            rows: 64,
            strict_phase_writes: strict,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(width, 600, 1.0);
        let st = phases.lease().insert_state(|cx| World {
            values: (0..8).map(|_| cx.local(0.0)).collect(),
            flags: (0..2).map(|_| cx.local(false)).collect(),
        });
        let mut lay = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
            last: Frame::default(),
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

    fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.last = self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }

    fn value(&mut self, k: usize, value: f32) {
        let st = self.st;
        self.phases.lease().update(st, |world, marks| {
            world.values[k].set(marks, value);
        });
    }

    fn flag(&mut self, k: usize, on: bool) {
        let st = self.st;
        self.phases.lease().update(st, |world, marks| {
            world.flags[k].set(marks, on);
        });
    }

    fn src(&mut self, k: usize) -> u32 {
        let st = self.st;
        let lease = self.phases.lease();
        lease.state(st).expect("the world").values[k].src()
    }

    fn reads(&self, node: NodeId) -> Vec<u32> {
        self.phases.reads(node, MEASURE).collect()
    }

    fn width(&self, node: NodeId) -> f32 {
        self.phases.rect(node).expect("a mounted node")[2]
    }

    fn asks(&self, node: NodeId) -> u32 {
        self.phases
            .body::<Asker>(node)
            .expect("an asker")
            .measures
            .get()
    }

    fn children(&self, node: NodeId) -> usize {
        self.phases
            .nodes()
            .children(node)
            .map_or(0, |kids| kids.iter().count())
    }
}

const UNBOUNDED: Constraints = Constraints::UNBOUNDED;

/// Rule 1: a dry run's reads are the caller's, so a change re-runs it; its
/// writes are dropped and counted, and the commit run makes them.
#[test]
fn a_dry_run_charges_its_reads_to_the_caller_and_drops_its_writes() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let asker = lay.mount(
        Some(window),
        Asker {
            ask: Some(UNBOUNDED),
            ..Asker::new(st, Commit::Tight(Size::new(40.0, 10.0)))
        },
    );
    let item = lay.mount(
        Some(asker),
        Item {
            st,
            w: 0,
            writes: true,
        },
    );
    lay.value(0, 25.0);
    let step = lay.frame();
    assert_eq!((lay.width(asker), lay.width(item)), (25.0, 40.0));
    assert_eq!((step.dry_runs(), step.dry_writes()), (1, 1), "{step:?}");
    let src = lay.src(0);
    assert!(lay.reads(asker).contains(&src), "the asker reads value 0");
    let lease = lay.phases.lease();
    let written = *lease.state(st).expect("the world").values[7].get(&lease);
    assert_eq!(written, 25.0, "the commit run's write");
    lay.value(0, 33.0);
    let step = lay.frame();
    assert_eq!(lay.width(asker), 33.0, "the charge re-ran the asker");
    // The item in place (cut off), the asker, and the window's root.
    assert_eq!((step.lane(MEASURE), step.dry_runs()), (3, 1), "{step:?}");
}

/// Rule 2: a mount under a child the caller asked about, which does not
/// change the child's committed size (tight), reaches the caller through
/// the `dry_used` walk.
#[test]
fn a_mount_inside_an_asked_subtree_walks_to_the_caller() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let asker = lay.mount(
        Some(window),
        Asker {
            ask: Some(UNBOUNDED),
            ..Asker::new(st, Commit::Tight(Size::new(40.0, 10.0)))
        },
    );
    let column = lay.mount(Some(asker), ());
    lay.frame();
    assert_eq!(lay.width(asker), 0.0);
    lay.value(0, 25.0);
    lay.mount(
        Some(column),
        Item {
            st,
            w: 0,
            writes: false,
        },
    );
    lay.frame();
    assert_eq!(
        (lay.width(column), lay.width(asker)),
        (40.0, 25.0),
        "the asker asked again"
    );
}

/// Rule 3: a repeat in one run is answered by the spare; the next run asks
/// again; and the spare answers only the charge that asked, so a child
/// asked by its grandparent's dry run and then by its parent's run is
/// charged to both.
#[test]
fn the_spare_answers_only_the_run_and_charge_that_asked() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let parent = lay.mount(
        Some(window),
        Asker {
            ask: Some(UNBOUNDED),
            twice: true,
            ..Asker::new(st, Commit::Tight(Size::new(40.0, 10.0)))
        },
    );
    lay.mount(
        Some(parent),
        Item {
            st,
            w: 0,
            writes: false,
        },
    );
    lay.value(0, 25.0);
    let step = lay.frame();
    assert_eq!(step.dry_runs(), 1, "the repeat hit the spare: {step:?}");
    lay.value(0, 26.0);
    let step = lay.frame();
    assert_eq!(step.dry_runs(), 1, "the next run asked again: {step:?}");

    let grand = lay.mount(
        Some(window),
        Asker {
            ask: Some(UNBOUNDED),
            ..Asker::new(st, Commit::Tight(Size::new(50.0, 20.0)))
        },
    );
    // In the grandparent's dry run the parent's commit is a query the
    // spare answers, so the spare is the grandparent's when the parent
    // asks in its own run.
    let middle = lay.mount(
        Some(grand),
        Asker {
            ask: Some(UNBOUNDED),
            ..Asker::new(st, Commit::Unbounded)
        },
    );
    lay.mount(
        Some(middle),
        Item {
            st,
            w: 1,
            writes: false,
        },
    );
    lay.value(1, 30.0);
    lay.frame();
    let src = lay.src(1);
    assert!(
        lay.reads(grand).contains(&src),
        "charged to the grandparent"
    );
    assert!(lay.reads(middle).contains(&src), "and to the parent");
    assert_eq!((lay.width(grand), lay.width(middle)), (30.0, 50.0));
}

/// Rule 4 (A5's 189 then 180): the parent asks its child at the
/// committed constraints (answered by the entry), then commits it under
/// others, so the query runs late, for real, under the old ones. A later
/// change that moves the child's size only under the old constraints
/// re-runs the parent, which asks again.
#[test]
fn a_dry_hit_then_a_commit_under_other_constraints_runs_late() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let parent = lay.mount(
        Some(window),
        Asker {
            at_committed: true,
            ..Asker::new(st, Commit::UpTo(1))
        },
    );
    let child = lay.mount(
        Some(parent),
        Item {
            st,
            w: 0,
            writes: false,
        },
    );
    lay.value(0, 200.0);
    lay.value(1, 189.0);
    lay.frame();
    assert_eq!((lay.width(parent), lay.width(child)), (0.0, 189.0));
    lay.value(1, 180.0);
    let step = lay.frame();
    assert_eq!((lay.width(parent), lay.width(child)), (189.0, 180.0));
    assert_eq!(step.dry_runs(), 1, "the late run: {step:?}");
    let src = lay.src(0);
    assert!(lay.reads(parent).contains(&src), "charged to the parent");
    let asks = lay.asks(parent);
    // 185 under 180 is 180 (no climb); under 189 it is 185.
    lay.value(0, 185.0);
    lay.frame();
    assert_eq!(
        lay.asks(parent),
        asks + 1,
        "the late charge re-ran the parent"
    );
    assert_eq!((lay.width(parent), lay.width(child)), (180.0, 180.0));
}

/// Rule 4, unmeasured: a dry hit the parent then leaves unmeasured runs
/// late before its entry is cleared, so a later change of the child
/// re-runs the parent.
#[test]
fn a_dry_hit_left_unmeasured_runs_late() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let parent = lay.mount(
        Some(window),
        Asker {
            at_committed: true,
            skip: true,
            ..Asker::new(st, Commit::UpTo(1))
        },
    );
    let child = lay.mount(
        Some(parent),
        Item {
            st,
            w: 0,
            writes: false,
        },
    );
    lay.value(0, 60.0);
    lay.value(1, 100.0);
    lay.frame();
    lay.flag(0, true);
    let step = lay.frame();
    assert_eq!((lay.width(parent), lay.width(child)), (60.0, 0.0));
    assert_eq!(step.dry_runs(), 1, "the late run: {step:?}");
    let asks = lay.asks(parent);
    lay.value(0, 70.0);
    lay.frame();
    assert_eq!(
        lay.asks(parent),
        asks + 1,
        "the late charge re-ran the parent"
    );
    assert_eq!(lay.width(parent), 0.0, "its child is unmeasured now");
}

/// A parent that asks each child at its committed constraints, then
/// commits it up to 100 plus value 7 wide, in a column.
struct Widening {
    st: StateId<World>,
}

impl Body for Widening {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let more = *rd.local(&rd.state(self.st).values[7]);
        let mut height = 0.0;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            if let Some(c) = cx.committed(child) {
                cx.size_of(child, c);
            }
            height += cx
                .measure(child, Constraints::loose(Size::new(100.0 + more, 100.0)))
                .height;
        }
        cx.constraints().constrain(Size::new(0.0, height))
    }
}

/// With strict phase writes off, a round-1 Measure write defers its
/// Measure reader to the next frame, so in round 2 the reader's entry is
/// stale: a late run that differs from its answer stops nothing, and the
/// next frame re-measures it.
#[test]
fn a_late_run_of_a_reader_deferred_this_frame_may_differ() {
    let mut lay = Lay::with(800, false);
    let st = lay.st;
    let window = lay.phases.root();
    let list = lay.mount(Some(window), List::new(st, 100.0));
    let parent = lay.mount(Some(list), Widening { st });
    let reader = lay.mount(
        Some(parent),
        Item {
            st,
            w: 7,
            writes: false,
        },
    );
    lay.mount(
        Some(window),
        Item {
            st,
            w: 0,
            writes: true,
        },
    );
    for _ in 0..4 {
        lay.frame();
    }
    assert_eq!(lay.width(reader), 0.0);
    // The resize gives the list a second round; the writer's new width is
    // value 7 at round 1's boundary, past the reader's pass.
    lay.phases.set_viewport(500, 600, 1.0);
    lay.value(0, 25.0);
    let step = lay.frame();
    assert!(step.rounds() >= 1, "a second round: {step:?}");
    assert!(step.dry_runs() >= 1, "the late run: {step:?}");
    assert!(lay.last.deferred >= 1, "the reader waits: {:?}", lay.last);
    assert_eq!(lay.width(reader), 25.0, "committed under the new value");
    lay.frame();
    assert_eq!(lay.last.deferred, 0, "settled: {:?}", lay.last);
    assert_eq!(lay.width(reader), 25.0);
}

/// A Measure mark of a retired id marks nothing and leaves the `dry_used`
/// bit of the node mounted in its slot since, so rule 2's walk from that
/// node still reaches the caller.
#[test]
fn a_mark_of_a_retired_id_keeps_the_new_nodes_walk() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let asker = lay.mount(
        Some(window),
        Asker {
            ask: Some(UNBOUNDED),
            ..Asker::new(st, Commit::Tight(Size::new(40.0, 10.0)))
        },
    );
    let gone = lay.mount(Some(window), ());
    lay.frame();
    lay.phases.lease().unmount(gone).expect("an unmount");
    let column = lay.mount(Some(asker), ());
    assert_eq!(column.index(), gone.index(), "the slot is reused");
    assert_ne!(column, gone);
    lay.frame();
    assert_eq!(lay.width(asker), 0.0);
    lay.phases
        .lease()
        .dirty(gone, LaneBits::from_bits(1 << MEASURE));
    lay.frame();
    lay.value(0, 25.0);
    lay.mount(
        Some(column),
        Item {
            st,
            w: 0,
            writes: false,
        },
    );
    lay.frame();
    assert_eq!(
        (lay.width(column), lay.width(asker)),
        (40.0, 25.0),
        "the mount inside the asked column re-ran the asker"
    );
}

/// A virtual list settles in the frame: its first frame builds it with no
/// constraints (no rows) and again in round 2 with its first (the rows);
/// a resize frame builds it again in round 2 with its new width, with no
/// deferred frame.
#[test]
fn a_virtual_list_shows_its_rows_in_the_frame() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let list = lay.mount(Some(window), List::new(st, 100.0));
    let step = lay.frame();
    assert_eq!(
        (lay.children(list), step.rounds(), lay.last.deferred),
        (8, 1, 0)
    );
    let rect = lay.phases.rect(list).expect("mounted");
    assert_eq!(rect[3], 80.0, "eight rows of 10");
    lay.phases.set_viewport(500, 600, 1.0);
    let step = lay.frame();
    assert_eq!(
        (lay.children(list), step.rounds(), lay.last.deferred),
        (5, 1, 0)
    );
    assert_eq!(lay.phases.rect(list).expect("mounted")[3], 50.0);
    let step = lay.frame();
    assert_eq!((step.lane(BUILD), step.rounds()), (0, 0), "a steady frame");
}

/// Rows round 1 resized and round 2's Build unmounted are in no list: the
/// resized list names the window and the list, both mounted.
#[test]
fn a_node_a_later_round_unmounts_is_not_resized() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let list = lay.mount(Some(window), List::new(st, 100.0));
    lay.frame();
    // Flag 1 builds the list in round 1, under 800: its 8 rows are
    // committed 62 wide under 500, then round 2 keeps 5, 100 wide again.
    lay.flag(1, true);
    lay.phases.set_viewport(500, 600, 1.0);
    let step = lay.frame();
    assert_eq!((lay.children(list), step.rounds()), (5, 1), "{step:?}");
    let resized = lay.phases.resized();
    assert!(
        resized
            .iter()
            .all(|&node| lay.phases.nodes().contains(node)),
        "{resized:?}"
    );
    assert_eq!(resized, [window, list]);
}

/// A list mounted in round 2 that reads its constraints builds first in
/// round 2 and again in round 3; a nested pair on a resize builds both in
/// round 2, and the inner one, given new constraints by the outer one's
/// new rows, again in round 3. Neither defers.
#[test]
fn a_nested_pair_settles_in_the_frame() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let outer = lay.mount(
        Some(window),
        List {
            nest: true,
            ..List::new(st, 100.0)
        },
    );
    let step = lay.frame();
    let inner = lay
        .phases
        .nodes()
        .children(outer)
        .and_then(|kids| kids.first())
        .expect("the inner list");
    // The outer's 8 rows and the inner list share 800: 88 each.
    assert_eq!(lay.children(outer), 9);
    assert_eq!((lay.width(inner), lay.children(inner)), (88.0, 0));
    assert_eq!((step.rounds(), lay.last.deferred), (2, 0), "{step:?}");
    let builds = |lay: &Lay, node| lay.phases.body::<List>(node).expect("a list").builds;
    assert_eq!(builds(&lay, inner), 2, "rounds 2 and 3");
    lay.phases.set_viewport(1200, 600, 1.0);
    let step = lay.frame();
    // 12 rows and the inner list in 1200: 92 each, so no row of 100.
    assert_eq!((lay.children(outer), lay.width(inner)), (13, 92.0));
    assert_eq!((step.rounds(), lay.last.deferred), (2, 0), "{step:?}");
    assert_eq!(builds(&lay, inner), 4, "rounds 2 and 3 of the resize");
}

/// A Build past two a frame is deferred and counted, with no stop on a
/// strict window: the inner list of a nested pair that also built for
/// its own read in round 1 builds its third time next frame.
#[test]
fn a_third_build_in_a_frame_waits_for_the_next() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let outer = lay.mount(
        Some(window),
        List {
            nest: true,
            ..List::new(st, 100.0)
        },
    );
    lay.frame();
    let inner = lay
        .phases
        .nodes()
        .children(outer)
        .and_then(|kids| kids.first())
        .expect("the inner list");
    lay.flag(1, true);
    lay.phases.set_viewport(3000, 600, 1.0);
    lay.frame();
    assert_eq!(lay.last.deferred, 1, "the inner list's third Build");
    // 30 rows and the inner list in 3000: 96 each, so no row yet.
    let wide = lay.width(inner);
    lay.frame();
    assert_eq!(lay.last.deferred, 0);
    assert_eq!(lay.width(inner), wide);
    assert_eq!(lay.children(inner), (wide / 100.0) as usize);
}

/// Rounds stop at the cap, counted, and the request waits for the next
/// frame with no stop: a chain mounts one link a round.
#[test]
fn layout_rounds_stop_at_the_cap() {
    let mut lay = Lay::new(800);
    let window = lay.phases.root();
    let first = lay.mount(Some(window), Link);
    let step = lay.frame();
    assert_eq!((step.rounds(), step.round_caps()), (7, 1), "{step:?}");
    assert_eq!(lay.last.deferred, 1);
    let depth = |lay: &Lay| {
        lay.phases
            .nodes()
            .preorder(first)
            .into_iter()
            .flatten()
            .count()
    };
    assert_eq!(depth(&lay), 8, "a link a round");
    lay.frame();
    assert_eq!(depth(&lay), 16, "the next frame goes on");
}

/// A tier picker: its Build never reads its constraints, and names one
/// [`Row`] for each 100 units of the width its Measure picked; its
/// Measure, while its width picks another count than its Build named,
/// asks for its Build ([`MeasureCx::request_build`]) and, when granted,
/// keeps the pick and skips its rows; otherwise it commits each row it
/// has tight to an even share of its width. Its Build does not mark its
/// own Measure: a granted Build is followed by its Measure.
struct Picker {
    built: Option<usize>,
    want: Cell<Option<usize>>,
    rows: Vec<NodeId>,
    builds: u32,
    /// Its asks: granted, refused.
    answers: Cell<[u32; 2]>,
}

impl Picker {
    const fn new() -> Self {
        Self {
            built: None,
            want: Cell::new(None),
            rows: Vec::new(),
            builds: 0,
            answers: Cell::new([0, 0]),
        }
    }
}

/// The answer to `ask`, counted in `answers`.
fn answer(answers: &Cell<[u32; 2]>, ask: bool) -> bool {
    let [granted, refused] = answers.get();
    answers.set(if ask {
        [granted + 1, refused]
    } else {
        [granted, refused + 1]
    });
    ask
}

impl Body for Picker {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.builds += 1;
        let Some(want) = self.want.get() else {
            return;
        };
        if self.built == Some(want) {
            return;
        }
        self.built = Some(want);
        let node = cx.node();
        while self.rows.len() < want {
            let row = cx
                .mount(Some(node), At::End, MountSpec::new(NodeKind::new(3)), Row)
                .expect("a mount");
            self.rows.push(row);
        }
        while self.rows.len() > want {
            let row = self.rows.pop().expect("a row");
            cx.unmount(row, |_| {}).expect("an unmount");
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let want = ((c.max.width / 100.0) as usize).max(1);
        if self.built != Some(want) && answer(&self.answers, cx.request_build()) {
            self.want.set(Some(want));
            return c.constrain(Size::new(c.max.width, 10.0));
        }
        let width = (c.max.width / self.rows.len().max(1) as f32).floor();
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.measure(child, Constraints::tight(Size::new(width, 10.0)));
        }
        c.constrain(Size::new(c.max.width, 10.0))
    }
}

impl Lay {
    fn picker(&self, node: NodeId) -> &Picker {
        self.phases.body::<Picker>(node).expect("a picker")
    }
}

/// The tier path: a Measure that picks another tier asks for its Build
/// and gets it in the same frame, one round later, with its children
/// measured at their real size before Place; a resize that keeps the tier
/// runs no Build at all, since the Build never read its constraints.
#[test]
fn a_measure_that_asks_for_its_build_gets_it_in_the_frame() {
    let mut lay = Lay::new(800);
    let window = lay.phases.root();
    let picker = lay.mount(Some(window), Picker::new());
    let step = lay.frame();
    let row = |lay: &Lay| lay.picker(picker).rows[0];
    assert_eq!(lay.children(picker), 8, "named in the first frame");
    assert_eq!(lay.width(row(&lay)), 100.0, "and measured in it");
    assert_eq!(
        (step.rounds(), step.round_caps(), lay.last.deferred),
        (1, 0, 0)
    );
    assert_eq!(
        (lay.picker(picker).builds, lay.picker(picker).answers.get()),
        (2, [1, 0])
    );
    lay.phases.set_viewport(850, 600, 1.0);
    let step = lay.frame();
    assert_eq!(
        (step.lane(BUILD), step.rounds(), lay.children(picker)),
        (0, 0, 8),
        "the same tier: no Build"
    );
    assert_eq!(lay.width(row(&lay)), 106.0, "the rows resized all the same");
    lay.phases.set_viewport(500, 600, 1.0);
    let step = lay.frame();
    assert_eq!(lay.children(picker), 5);
    assert_eq!(lay.width(row(&lay)), 100.0);
    assert_eq!(
        (step.lane(BUILD), step.rounds(), lay.last.deferred),
        (1, 1, 0)
    );
    assert_eq!(lay.picker(picker).answers.get(), [2, 0]);
    let step = lay.frame();
    assert_eq!(
        (step.lane(BUILD), step.lane(MEASURE)),
        (0, 0),
        "a steady frame"
    );
}

/// A dry query that would pick another tier asks for nothing: its ask is
/// refused with no Build listed and no Measure retried, and the commit run
/// that follows picks from its own constraints.
#[test]
fn a_dry_ask_lists_nothing() {
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let asker = lay.mount(
        Some(window),
        Asker {
            ask: Some(Constraints::tight(Size::new(300.0, 10.0))),
            ..Asker::new(st, Commit::Tight(Size::new(800.0, 10.0)))
        },
    );
    let picker = lay.mount(Some(asker), Picker::new());
    let step = lay.frame();
    assert_eq!(
        lay.children(picker),
        8,
        "the commit's pick, not the query's 3"
    );
    let [granted, refused] = lay.picker(picker).answers.get();
    assert_eq!(granted, 1, "the commit run asked once");
    assert!(refused >= 1, "each dry query was refused: {refused}");
    assert_eq!((step.rounds(), lay.last.deferred), (1, 0), "{step:?}");
    let step = lay.frame();
    assert_eq!(
        (step.lane(BUILD), step.lane(MEASURE)),
        (0, 0),
        "a steady frame"
    );
    // Built at 8 now: the query's pick (3) differs, the commit's does not.
    lay.phases
        .lease()
        .dirty(asker, LaneBits::from_bits(1 << MEASURE));
    let step = lay.frame();
    let [granted, again] = lay.picker(picker).answers.get();
    assert_eq!(granted, 1, "the commit run did not ask");
    assert!(again > refused, "the query asked and was refused");
    assert_eq!(
        (
            step.lane(BUILD),
            step.rounds(),
            lay.last.deferred,
            lay.children(picker)
        ),
        (0, 0, 0, 8),
        "nothing listed: {step:?}"
    );
}

/// Asks in every Measure; its Build marks its own Measure every time.
struct Always {
    answers: Cell<[u32; 2]>,
}

impl Body for Always {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = cx.node();
        cx.dirty(node, LaneBits::from_bits(1 << MEASURE));
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        answer(&self.answers, cx.request_build());
        cx.constraints().constrain(Size::new(10.0, 10.0))
    }
}

impl Lay {
    fn always(&mut self) -> NodeId {
        let window = self.phases.root();
        self.mount(
            Some(window),
            Always {
                answers: Cell::new([0, 0]),
            },
        )
    }

    fn answers(&self, node: NodeId) -> [u32; 2] {
        self.phases
            .body::<Always>(node)
            .expect("mounted")
            .answers
            .get()
    }
}

/// An [`Always`]: each frame grants its asks until it has built twice and
/// refuses the next, so the frame ends with its Measure retried next frame.
/// The first frame builds in rounds 1 and 2 (one grant); each frame after
/// starts from the retried Measure and builds in rounds 2 and 3 (two).
#[test]
fn an_ask_after_two_builds_is_refused_and_retried_next_frame() {
    let mut lay = Lay::new(800);
    let node = lay.always();
    let answers = |lay: &Lay| lay.answers(node);
    let step = lay.frame();
    assert_eq!(
        (
            step.lane(BUILD),
            step.rounds(),
            step.round_caps(),
            lay.last.deferred
        ),
        (2, 1, 0, 1),
        "{step:?}"
    );
    assert_eq!(answers(&lay), [1, 1]);
    for frame in 2..=4 {
        let step = lay.frame();
        assert_eq!(
            (
                step.lane(BUILD),
                step.rounds(),
                step.round_caps(),
                lay.last.deferred
            ),
            (2, 2, 0, 1),
            "frame {frame}: {step:?}"
        );
        assert_eq!(answers(&lay), [2 * frame - 1, frame], "frame {frame}");
        assert!(lay.phases.wants_frame(), "the retried Measure's frame");
    }
}

/// A granted ask's run commits a provisional size, which a dry query of
/// its parent reads before the parent commits it under other constraints:
/// the late run then measures it dry, where its ask is refused, and gets
/// another size, which this frame allows. And a granted Build is followed
/// by its Measure, though it mounts nothing and marks nothing, so the
/// frame ends at the size of the new tier.
#[test]
fn a_granted_ask_s_provisional_size_stands_until_its_build_s_measure() {
    /// Its tier is value 2; while it built another, its Measure asks and,
    /// granted, answers 0 wide; otherwise 50 wide, or 60 at tier 2.
    struct Tiered {
        st: StateId<World>,
        built: f32,
        want: Cell<f32>,
        answers: Cell<[u32; 2]>,
    }
    impl Body for Tiered {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
            self.built = self.want.get();
        }
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let tier = *rd.local(&rd.state(self.st).values[2]);
            let c = cx.constraints();
            if self.built != tier && answer(&self.answers, cx.request_build()) {
                self.want.set(tier);
                return c.constrain(Size::new(0.0, 10.0));
            }
            let width = if self.built == 2.0 { 60.0 } else { 50.0 };
            c.constrain(Size::new(width, 10.0))
        }
    }
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let parent = lay.mount(
        Some(window),
        Asker {
            at_committed: true,
            ..Asker::new(st, Commit::UpTo(1))
        },
    );
    let child = lay.mount(
        Some(parent),
        Tiered {
            st,
            built: 0.0,
            want: Cell::new(0.0),
            answers: Cell::new([0, 0]),
        },
    );
    lay.value(1, 100.0);
    lay.frame();
    assert_eq!(lay.width(child), 50.0);
    lay.value(2, 2.0);
    lay.value(1, 90.0);
    let step = lay.frame();
    let answers = lay
        .phases
        .body::<Tiered>(child)
        .expect("mounted")
        .answers
        .get();
    assert_eq!(
        answers,
        [2, 1],
        "granted in place and under the new constraints, refused in the late run"
    );
    assert_eq!(
        (lay.width(child), lay.width(parent)),
        (60.0, 60.0),
        "the new tier's size in the frame: {step:?}"
    );
    assert_eq!(
        (step.lane(BUILD), step.rounds(), lay.last.deferred),
        (1, 1, 0)
    );
    let step = lay.frame();
    assert_eq!(
        (step.lane(BUILD), step.lane(MEASURE)),
        (0, 0),
        "a steady frame"
    );
    // Back to tier 0 under the same constraints: the parent's dry query
    // and its commit both hit the provisional entry, with no late run, and
    // the climb from the Build's Measure corrects the parent.
    lay.value(2, 0.0);
    let step = lay.frame();
    let answers = lay
        .phases
        .body::<Tiered>(child)
        .expect("mounted")
        .answers
        .get();
    assert_eq!(answers, [3, 1], "granted in place");
    assert_eq!(
        (lay.width(child), lay.width(parent)),
        (50.0, 50.0),
        "tier 0's size in the frame: {step:?}"
    );
    assert_eq!(
        (step.lane(BUILD), step.rounds(), lay.last.deferred),
        (1, 1, 0)
    );
}

/// A granted node its parent stops committing in the same pass builds in
/// the next round, and its Measure waits: unmeasured, it is measured at
/// the new tier when its parent commits it again.
#[test]
fn a_granted_node_its_parent_unmeasures_builds_and_waits() {
    /// Its tier is value 2: while it built another, its Measure asks and,
    /// granted, answers 0 wide; otherwise 50 wide, or 60 at tier 2.
    struct Tiered {
        st: StateId<World>,
        built: f32,
        want: Cell<f32>,
        answers: Cell<[u32; 2]>,
    }
    impl Body for Tiered {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
            self.built = self.want.get();
        }
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let tier = *rd.local(&rd.state(self.st).values[2]);
            let c = cx.constraints();
            if self.built != tier && answer(&self.answers, cx.request_build()) {
                self.want.set(tier);
                return c.constrain(Size::new(0.0, 10.0));
            }
            let width = if self.built == 2.0 { 60.0 } else { 50.0 };
            c.constrain(Size::new(width, 10.0))
        }
    }
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let parent = lay.mount(
        Some(window),
        Asker {
            skip: true,
            ..Asker::new(st, Commit::UpTo(1))
        },
    );
    let child = lay.mount(
        Some(parent),
        Tiered {
            st,
            built: 0.0,
            want: Cell::new(0.0),
            answers: Cell::new([0, 0]),
        },
    );
    lay.value(1, 100.0);
    lay.frame();
    assert_eq!(lay.width(child), 50.0);
    lay.value(2, 2.0);
    lay.flag(0, true);
    let step = lay.frame();
    fn tiered(lay: &Lay, child: NodeId) -> &Tiered {
        lay.phases.body::<Tiered>(child).expect("mounted")
    }
    assert_eq!(
        tiered(&lay, child).answers.get(),
        [1, 0],
        "granted in place"
    );
    assert_eq!(tiered(&lay, child).built, 2.0, "built in the next round");
    assert_eq!(lay.width(child), 0.0, "and not measured: {step:?}");
    assert_eq!(
        (step.lane(BUILD), step.rounds(), lay.last.deferred),
        (1, 1, 0)
    );
    lay.flag(0, false);
    let step = lay.frame();
    assert_eq!(lay.width(child), 60.0, "the new tier: {step:?}");
    assert_eq!(
        (step.lane(BUILD), tiered(&lay, child).answers.get()),
        (0, [1, 0]),
        "built already, so no ask"
    );
}

/// A ladder rung: while it has no child, its Measure asks for its Build,
/// which then mounts the next rung; so each round mounts one rung.
struct Rung {
    want: Cell<bool>,
    child: Option<NodeId>,
    answers: Cell<[u32; 2]>,
}

impl Rung {
    const fn new() -> Self {
        Self {
            want: Cell::new(false),
            child: None,
            answers: Cell::new([0, 0]),
        }
    }
}

impl Body for Rung {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if self.want.get() && self.child.is_none() {
            let node = cx.node();
            let child = cx
                .mount(
                    Some(node),
                    At::End,
                    MountSpec::new(NodeKind::new(4)),
                    Rung::new(),
                )
                .expect("a mount");
            self.child = Some(child);
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        match cx.first_child() {
            Some(child) => cx.measure(child, c),
            None => {
                if answer(&self.answers, cx.request_build()) {
                    self.want.set(true);
                }
                c.constrain(Size::new(10.0, 10.0))
            }
        }
    }
}

/// An ask in the frame's last round is refused: no round follows, so no
/// Build is listed, the cap is counted, and the asker's Measure runs again
/// next frame, whose rounds go on from it.
#[test]
fn an_ask_in_the_last_round_is_refused_and_retried_next_frame() {
    let mut lay = Lay::new(800);
    let window = lay.phases.root();
    let first = lay.mount(Some(window), Rung::new());
    let rungs = |lay: &Lay| {
        lay.phases
            .nodes()
            .preorder(first)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
    };
    let step = lay.frame();
    assert_eq!(
        (step.rounds(), step.round_caps(), lay.last.deferred),
        (u64::from(MAX_ROUNDS) - 1, 1, 1),
        "{step:?}"
    );
    let ladder = rungs(&lay);
    assert_eq!(ladder.len(), usize::from(MAX_ROUNDS), "a rung a round");
    let last = *ladder.last().expect("a rung");
    let answers = |lay: &Lay, node| lay.phases.body::<Rung>(node).expect("a rung").answers.get();
    assert_eq!(answers(&lay, last), [0, 1], "the last round's ask");
    assert!(
        ladder[..ladder.len() - 1]
            .iter()
            .all(|&rung| answers(&lay, rung) == [1, 0])
    );
    let step = lay.frame();
    assert_eq!(answers(&lay, last), [1, 1], "asked again and granted");
    assert_eq!(
        rungs(&lay).len(),
        2 * usize::from(MAX_ROUNDS) - 1,
        "{step:?}"
    );
    assert_eq!(lay.last.deferred, 1, "the new last rung's ask");
}

/// A node refused in one round and asked again in each later round of
/// the frame, its Measure marked by a write in each, is retried once: the
/// frame defers its Measure once, beside the last rung's.
#[test]
fn a_node_refused_in_many_rounds_is_retried_once() {
    /// A [`Rung`] whose Build writes value 3, one more each Build.
    struct Writer {
        st: StateId<World>,
        rung: Rung,
    }
    impl Body for Writer {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if self.rung.want.get() && self.rung.child.is_none() {
                let node = cx.node();
                let st = self.st;
                let child = cx
                    .mount(
                        Some(node),
                        At::End,
                        MountSpec::new(NodeKind::new(4)),
                        Writer {
                            st,
                            rung: Rung::new(),
                        },
                    )
                    .expect("a mount");
                self.rung.child = Some(child);
                let depth = cx.nodes().node(node).map_or(0, |node| node.depth());
                cx.update(st, move |world, marks| {
                    world.values[3].set(marks, f32::from(depth));
                });
            }
        }
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            self.rung.measure(rd, cx)
        }
    }
    /// Reads value 3 and asks in every Measure.
    struct Reader {
        st: StateId<World>,
        answers: Cell<[u32; 2]>,
    }
    impl Body for Reader {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let _ = *rd.local(&rd.state(self.st).values[3]);
            answer(&self.answers, cx.request_build());
            cx.constraints().constrain(Size::new(10.0, 10.0))
        }
    }
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let reader = lay.mount(
        Some(window),
        Reader {
            st,
            answers: Cell::new([0, 0]),
        },
    );
    lay.mount(
        Some(window),
        Writer {
            st,
            rung: Rung::new(),
        },
    );
    let step = lay.frame();
    let [granted, refused] = lay
        .phases
        .body::<Reader>(reader)
        .expect("mounted")
        .answers
        .get();
    assert_eq!(
        [granted, refused],
        [1, u32::from(MAX_ROUNDS) - 1],
        "granted in round 1, refused in each round after"
    );
    assert_eq!(
        (step.rounds(), step.round_caps(), lay.last.deferred),
        (u64::from(MAX_ROUNDS) - 1, 1, 2),
        "the reader's Measure and the last rung's: {step:?}"
    );
}

/// A refused node measured twice in one round, in place and then by its
/// parent under new constraints, is retried once: one Measure next frame,
/// and no Build listed for a round that would refuse it too.
#[test]
fn a_node_refused_twice_in_a_round_is_retried_once() {
    /// Asks in every Measure; its Build marks its own Measure and writes
    /// value 0, the width its parent gives it, one more each Build.
    struct Twice {
        st: StateId<World>,
        builds: u32,
        answers: Cell<[u32; 2]>,
    }
    impl Body for Twice {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            self.builds += 1;
            let width = 10.0 + self.builds as f32;
            cx.update(self.st, move |world, marks| {
                world.values[0].set(marks, width);
            });
            let node = cx.node();
            cx.dirty(node, LaneBits::from_bits(1 << MEASURE));
        }
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            answer(&self.answers, cx.request_build());
            cx.constraints().constrain(Size::new(10.0, 10.0))
        }
    }
    /// Commits its children tight to value 0's width.
    struct Follow {
        st: StateId<World>,
    }
    impl Body for Follow {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let width = *rd.local(&rd.state(self.st).values[0]);
            let mut next = cx.first_child();
            while let Some(child) = next {
                next = cx.next_sibling(child);
                cx.measure(child, Constraints::tight(Size::new(width, 10.0)));
            }
            cx.constraints().constrain(Size::new(width, 10.0))
        }
    }
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let parent = lay.mount(Some(window), Follow { st });
    let child = lay.mount(
        Some(parent),
        Twice {
            st,
            builds: 0,
            answers: Cell::new([0, 0]),
        },
    );
    let step = lay.frame();
    let answers = lay
        .phases
        .body::<Twice>(child)
        .expect("mounted")
        .answers
        .get();
    assert_eq!(
        answers,
        [1, 2],
        "granted in round 1, refused twice in round 2"
    );
    assert_eq!(
        (step.lane(BUILD), step.rounds(), lay.last.deferred),
        (3, 1, 1),
        "{step:?}"
    );
}

/// An ask the last round refuses for the node's Builds, not for the round,
/// counts no cap: a ninth round would refuse it too. A chain of rungs
/// that stops asking reaches the last round with no Build left and writes
/// value 3 there; a node granted in round 1 asks again only then.
#[test]
fn an_ask_refused_in_the_last_round_for_its_builds_counts_no_cap() {
    /// A rung that asks while `left` is above 0; its Build mounts the
    /// next, with one less, and writes `left` to value 3.
    struct Chain {
        st: StateId<World>,
        left: u8,
        want: Cell<bool>,
        child: Option<NodeId>,
    }
    impl Chain {
        const fn new(st: StateId<World>, left: u8) -> Self {
            Self {
                st,
                left,
                want: Cell::new(false),
                child: None,
            }
        }
    }
    impl Body for Chain {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if self.want.get() && self.child.is_none() {
                let node = cx.node();
                let (st, left) = (self.st, self.left);
                let child = cx
                    .mount(
                        Some(node),
                        At::End,
                        MountSpec::new(NodeKind::new(4)),
                        Self::new(st, left - 1),
                    )
                    .expect("a mount");
                self.child = Some(child);
                cx.update(st, move |world, marks| {
                    world.values[3].set(marks, f32::from(left));
                });
            }
        }
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let c = cx.constraints();
            match cx.first_child() {
                Some(child) => cx.measure(child, c),
                None => {
                    if self.left > 0 && cx.request_build() {
                        self.want.set(true);
                    }
                    c.constrain(Size::new(10.0, 10.0))
                }
            }
        }
    }
    /// Asks in its first Measure, and again when value 3 is 1.
    struct Late {
        st: StateId<World>,
        builds: u32,
        answers: Cell<[u32; 2]>,
    }
    impl Body for Late {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
            self.builds += 1;
        }
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let value = *rd.local(&rd.state(self.st).values[3]);
            if self.builds == 1 || value == 1.0 {
                answer(&self.answers, cx.request_build());
            }
            cx.constraints().constrain(Size::new(10.0, 10.0))
        }
    }
    let mut lay = Lay::new(800);
    let st = lay.st;
    let window = lay.phases.root();
    let late = lay.mount(
        Some(window),
        Late {
            st,
            builds: 0,
            answers: Cell::new([0, 0]),
        },
    );
    // Its rung of `left` 1 builds in round 8, the last rung asks nothing.
    lay.mount(Some(window), Chain::new(st, MAX_ROUNDS - 1));
    let step = lay.frame();
    let late = lay.phases.body::<Late>(late).expect("mounted");
    assert_eq!(
        (late.builds, late.answers.get()),
        (2, [1, 1]),
        "granted in round 1, refused in round 8"
    );
    assert_eq!(
        (step.rounds(), step.round_caps(), lay.last.deferred),
        (u64::from(MAX_ROUNDS) - 1, 0, 1),
        "the late node's Measure, and no cap: {step:?}"
    );
}

/// The run count's wrap forgets the runs' stamps, not the Build stamps or
/// the asks: an [`Always`] still builds twice in a frame whose runs wrap at
/// any of its runs. The frame count's wrap forgets the Build stamps: it is
/// granted in the frame after, though its stamp names that frame's number.
#[test]
fn the_counts_wraps_keep_the_frame_s_builds() {
    for k in 1..=4 {
        let mut lay = Lay::new(800);
        let node = lay.always();
        lay.frame();
        lay.frame();
        lay.phases.layout.run = 0u32.wrapping_sub(k);
        let step = lay.frame();
        assert_eq!(
            (step.lane(BUILD), step.rounds(), lay.last.deferred),
            (2, 2, 1),
            "runs wrap at the frame's run {k}: {step:?}"
        );
        assert_eq!(lay.answers(node), [5, 3], "runs wrap at run {k}");
    }
    let mut lay = Lay::new(800);
    let node = lay.always();
    lay.frame();
    lay.phases.tree.dry[node.index() as usize].built.frame = 1;
    lay.phases.number = u32::MAX;
    let step = lay.frame();
    assert_eq!(lay.phases.number, 1, "the frames wrapped");
    assert_eq!(
        (step.lane(BUILD), step.rounds(), lay.last.deferred),
        (2, 2, 1),
        "{step:?}"
    );
    assert_eq!(lay.answers(node), [3, 2]);
}
