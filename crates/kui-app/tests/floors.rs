//! The floors, each with a planted-failure control.

use std::cell::Cell;

use kui_app::testing::{Env, Harness};
use kui_core::cells::{Latest, LatestTx, Local};
use kui_core::inbox::{Inbox, Overflow};
use kui_core::layout::{Constraints, Flex, ParentData, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind};
use kui_core::phase::lane::{self, Paint};
use kui_core::phase::{
    Body, BuildCx, Config, LayoutMutant, MEASURE, Marks, MeasureCx, PAINT, PaintCx, PlaceCx, Rd,
    StateId,
};
use kui_core::slots::At;
use kui_counters::alloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// A node that reads a counter in Paint. Planted faults: `feedback`
/// writes the counter from inside its own Paint; `allocates` allocates in
/// every Paint; `alternate` reads a second cell, before and after the
/// counter by turns, so its read set never repeats in order.
struct Reader {
    count: Latest<u64>,
    seen: u64,
    feedback: Option<LatestTx<u64>>,
    allocates: bool,
    alternate: Option<(Latest<u64>, bool)>,
}

impl Reader {
    const fn new(count: Latest<u64>) -> Self {
        Self {
            count,
            seen: 0,
            feedback: None,
            allocates: false,
            alternate: None,
        }
    }
}

impl Body for Reader {
    fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
        if let Some((other, first)) = &mut self.alternate {
            if *first {
                rd.latest(other);
            }
            self.seen = rd.latest(&self.count);
            if !*first {
                rd.latest(other);
            }
            *first = !*first;
        } else {
            self.seen = rd.latest(&self.count);
        }
        if let Some(feedback) = &mut self.feedback {
            feedback.store(self.seen + 1);
        }
        if self.allocates {
            drop(std::hint::black_box(vec![0_u8; 32]));
        }
    }
}

/// A settled harness whose root holds `nodes` children, the first
/// `readers` of them `Reader`s of one counter, after their first frame;
/// with the counter and its writer.
fn ticker(readers: usize, nodes: usize) -> (Harness, Latest<u64>, LatestTx<u64>) {
    ticker_with(readers, nodes, Config::default())
}

/// [`ticker`] on a window with `config`, sized for the nodes.
fn ticker_with(
    readers: usize,
    nodes: usize,
    config: Config,
) -> (Harness, Latest<u64>, LatestTx<u64>) {
    let config = Config {
        nodes: nodes + 1,
        ..config
    };
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    let (count, tx) = harness.latest(0);
    let root = harness.root();
    harness.edit(|lease| {
        for node in 0..nodes {
            let spec = MountSpec::new(NodeKind::new(1));
            let mounted = if node < readers {
                lease.mount(Some(root), At::End, spec, Reader::new(count.clone()))
            } else {
                lease.mount(Some(root), At::End, spec, ())
            };
            mounted.expect("a mount");
        }
    });
    harness.step();
    (harness, count, tx)
}

/// Mount `reader` under the root; it runs next frame.
fn mount(harness: &mut Harness, reader: Reader) {
    let root = harness.root();
    harness.edit(|lease| {
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(1)),
                reader,
            )
            .expect("a mount")
    });
}

/// Ticks: each moves `tx`'s cell on.
fn ticks(mut tx: LatestTx<u64>) -> impl FnMut(&mut Harness) {
    let mut count = 0;
    move |_| {
        count += 1;
        tx.store(count);
    }
}

#[test]
fn idle_floor() {
    let (mut harness, _count, _tx) = ticker(1, 1);
    harness.assert_idle(60);
}

/// Planted: a Paint that writes a cell it reads asks for the next frame.
#[test]
#[should_panic(expected = "idle floor")]
fn idle_floor_control() {
    let (mut harness, count, tx) = ticker(0, 0);
    let mut reader = Reader::new(count);
    reader.feedback = Some(tx);
    mount(&mut harness, reader);
    harness.assert_idle(60);
}

#[test]
fn clean_floor() {
    let (mut harness, _count, _tx) = ticker(1, 1);
    harness.assert_clean(60, |harness| harness.pointer_move(5.0, 5.0));
    // A cell no node reads: a build and nothing new.
    let (_unread, unread_tx) = harness.latest(0_u64);
    harness.assert_clean(60, ticks(unread_tx));
}

/// Planted: an edit that runs Paint.
#[test]
#[should_panic(expected = "clean floor")]
fn clean_floor_control() {
    let (mut harness, _count, _tx) = ticker(0, 0);
    let root = harness.root();
    harness.assert_clean(60, |harness| {
        harness.edit_body::<(), _>(root, LaneBits::from_bits(1 << PAINT), |_| ());
    });
}

kui_core::state! {
    /// The allocation floor's state: what Measure writes, what Paint
    /// writes back, and what the inbox feeds.
    struct Wide {
        size: Local<u64>,
        echo: Local<u64>,
        fed: Local<u64>,
    }
}

/// A node of the allocation floor's scene, by its part.
#[derive(Clone, Copy)]
enum Part {
    /// Reads the counter in Build.
    Build,
    /// Reads the counter in Measure and writes `size` (a phase write).
    Size,
    /// Reads `size` and `fed` in Paint and writes `echo`, which Measure
    /// reads: deferred to the next frame.
    Paint,
    /// Reads `echo` in Measure.
    Echo,
}

struct Scene {
    st: StateId<Wide>,
    count: Latest<u64>,
    part: Part,
    seen: Cell<u64>,
}

impl Body for Scene {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
        if matches!(self.part, Part::Build) {
            self.seen.set(rd.latest(&self.count));
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        match self.part {
            Part::Size => {
                let size = rd.latest(&self.count) + 1;
                cx.update(self.st, move |wide: &mut Wide, marks: &mut Marks| {
                    wide.size.set(marks, size);
                });
            }
            Part::Echo => self.seen.set(*rd.local(&rd.state(self.st).echo)),
            Part::Build | Part::Paint => {}
        }
        cx.stack()
    }

    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        if matches!(self.part, Part::Paint) {
            let wide = rd.state(self.st);
            let size = *rd.local(&wide.size);
            self.seen.set(size + *rd.local(&wide.fed));
            cx.update(self.st, move |wide: &mut Wide, marks: &mut Marks| {
                wide.echo.set(marks, size);
            });
        }
    }
}

/// The allocation floor's window: four Paint readers of the counter, and
/// a scene that builds, writes in Measure and Paint, defers a mark to the
/// next frame (the window is not strict) and ingests an event each tick.
/// Returns the harness, the counter and the tick.
fn wide() -> (Harness, Latest<u64>, impl FnMut(&mut Harness)) {
    let config = Config {
        strict_phase_writes: false,
        ..Config::default()
    };
    let (mut harness, count, tx) = ticker_with(4, 4, config);
    let (inbox, feed) = Inbox::new(harness.core().changes(), 8, Overflow::Block);
    let root = harness.root();
    harness.edit(|lease| {
        let st = lease.insert_state(|cx| Wide {
            size: cx.local(0),
            echo: cx.local(0),
            fed: cx.local(0),
        });
        lease.own_inbox(inbox, st, |wide: &mut Wide, marks, event: &mut u64| {
            wide.fed.set(marks, *event);
        });
        for part in [Part::Build, Part::Size, Part::Paint, Part::Echo] {
            let scene = Scene {
                st,
                count: count.clone(),
                part,
                seen: Cell::new(0),
            };
            lease
                .mount(Some(root), At::End, MountSpec::new(NodeKind::new(2)), scene)
                .expect("a mount");
        }
    });
    harness.step();
    let mut tick = ticks(tx);
    let mut event = 0;
    let tick = move |harness: &mut Harness| {
        tick(harness);
        event += 1;
        feed.push(event).expect("the window owns the inbox");
    };
    (harness, count, tick)
}

#[test]
fn allocation_floor() {
    let (mut harness, _count, tick) = wide();
    harness.assert_no_allocs(120, tick);
    // The scene did what it is there for: the last frame deferred Echo's
    // Measure to the next.
    assert!(harness.core().phases().wants_frame());
}

/// Planted: a Paint that allocates.
#[test]
#[should_panic(expected = "allocation floor")]
fn allocation_floor_control() {
    let (mut harness, count, tick) = wide();
    let mut reader = Reader::new(count);
    reader.allocates = true;
    mount(&mut harness, reader);
    harness.assert_no_allocs(120, tick);
}

/// A steady tick writes no edge: 31 readers re-run, their reads unchanged.
#[test]
fn edge_floor() {
    let (mut harness, _count, tx) = ticker(31, 31);
    harness.assert_no_edge_writes(120, ticks(tx));
}

/// Planted: a reader whose reads alternate in order.
#[test]
#[should_panic(expected = "edge floor")]
fn edge_floor_control() {
    let (mut harness, count, tx) = ticker(31, 31);
    let (other, _other_tx) = harness.latest(0_u64);
    let mut reader = Reader::new(count);
    reader.alternate = Some((other, true));
    mount(&mut harness, reader);
    harness.step();
    harness.assert_no_edge_writes(120, ticks(tx));
}

/// 31 Paint visits and one ingest a tick, at the bound of 32.
#[test]
fn visit_floor() {
    let (mut harness, _count, tx) = ticker(31, 31);
    harness.assert_visits(120, 32, ticks(tx));
}

/// Planted: one reader over the bound.
#[test]
#[should_panic(expected = "visit floor")]
fn visit_floor_control() {
    let (mut harness, _count, tx) = ticker(32, 32);
    harness.assert_visits(120, 32, ticks(tx));
}

/// The visits a tick counts follow what changed, not the tree: 31
/// readers among 1,000, 10,000 and 100,000 nodes.
#[test]
fn visits_do_not_grow_with_the_tree() {
    for nodes in [1_000, 10_000, 100_000] {
        let (mut harness, _count, tx) = ticker(31, nodes);
        assert_eq!(harness.core().nodes().len(), nodes + 1);
        let mut tick = ticks(tx);
        harness.assert_visits(120, 32, &mut tick);
        tick(&mut harness);
        let step = harness.step();
        eprintln!(
            "{nodes} nodes: a tick counts {} visits",
            step.visits.total()
        );
    }
}

/// A row of a [`column`]: 10 tall, or 10 to 13 by the counter when it
/// reads it. Planted faults: `alternate` reads a second cell, before and
/// after the counter by turns.
struct Row {
    count: Option<Latest<u64>>,
    alternate: Option<(Latest<u64>, Cell<bool>)>,
}

impl Body for Row {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut height = 10.0;
        if let Some((other, first)) = &self.alternate
            && first.replace(!first.get())
        {
            rd.latest(other);
        }
        if let Some(count) = &self.count {
            height += (rd.latest(count) % 4) as f32;
        }
        if let Some((other, first)) = &self.alternate
            && first.get()
        {
            rd.latest(other);
        }
        cx.constraints().constrain(Size::new(0.0, height))
    }
}

/// A column 200 across: its rows under that width, stacked. Planted
/// faults: `allocates` allocates in every Measure; `twice` places each
/// row twice.
struct Column {
    allocates: bool,
    twice: bool,
}

/// A [`Column`] with no fault.
const COLUMN: Column = Column {
    allocates: false,
    twice: false,
};

impl Body for Column {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let row = Constraints {
            min: Size::new(200.0, 0.0),
            max: Size::new(200.0, f32::INFINITY),
        };
        let mut height = 0.0;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            height += cx.measure(child, row).height;
        }
        if self.allocates {
            drop(std::hint::black_box(vec![0_u8; 32]));
        }
        cx.constraints().constrain(Size::new(200.0, height))
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut y = 0.0;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            if self.twice {
                cx.place(child, 0.0, y);
            }
            cx.place(child, 0.0, y);
            y += cx.child_size(child).height;
        }
    }
}

/// A settled harness whose root holds a [`Column`] of `rows` rows, the
/// first `readers` of them reading the counter in Measure; with the
/// counter and its writer.
fn column(rows: usize, readers: usize, column: Column) -> (Harness, Latest<u64>, LatestTx<u64>) {
    let config = Config {
        nodes: rows + 2,
        ..Config::default()
    };
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    let (count, tx) = harness.latest(0);
    let root = harness.root();
    harness.edit(|lease| {
        let spec = MountSpec::new(NodeKind::new(3));
        let column = lease
            .mount(Some(root), At::End, spec, column)
            .expect("a mount");
        for row in 0..rows {
            let row = Row {
                count: (row < readers).then(|| count.clone()),
                alternate: None,
            };
            lease
                .mount(Some(column), At::End, spec, row)
                .expect("a mount");
        }
    });
    harness.step();
    (harness, count, tx)
}

/// Resizes: each widens or narrows the viewport by a device pixel.
fn resizes() -> impl FnMut(&mut Harness) {
    let mut wide = false;
    move |harness| {
        wide = !wide;
        let width = 3024 + u32::from(wide);
        harness
            .core_mut()
            .phases_mut()
            .set_viewport(width, 1964, 2.0);
        harness.edit(|_| {});
    }
}

/// A row that grows and shrinks runs Measure in itself, its column and at
/// most the window's root (whose size is the viewport's: the climb stops
/// there at the latest), whatever the column's length; the column's run
/// hits its rows' commits and places them, a named cost. A frame that
/// changed nothing lays nothing out.
#[test]
fn layout_floor() {
    for rows in [1_000, 10_000, 100_000] {
        let (mut harness, _count, tx) = column(rows, 1, COLUMN);
        let bound = rows as u64 + 1;
        harness.assert_layout(120, 3, bound, ticks(tx));
        harness.edit(|_| {});
        let visits = harness.step().visits;
        assert_eq!(
            (
                visits.lane(MEASURE),
                visits.layout_hits(),
                visits.placements()
            ),
            (0, 0, 0),
            "a frame that changed nothing: {visits:?}"
        );
    }
}

/// Planted: four rows read the counter, so four of them and the column
/// run in each tick.
#[test]
#[should_panic(expected = "layout floor")]
fn layout_floor_control() {
    let (mut harness, _count, tx) = column(8, 4, COLUMN);
    harness.assert_layout(120, 3, 9, ticks(tx));
}

/// Planted: a column that places each row twice, so its Place counts
/// about twice the placements the floor allows, in as many Measure
/// visits and hits. (A second measure of a row in one run panics, so the
/// runner itself holds the hits to one a child.)
#[test]
#[should_panic(expected = "3 Measure visits (bound 3), 9 hits and 17 placements (bound 9)")]
fn layout_floor_control_placements() {
    let twice = Column {
        twice: true,
        ..COLUMN
    };
    let (mut harness, _count, tx) = column(8, 1, twice);
    harness.assert_layout(120, 3, 9, ticks(tx));
}

/// A row's change and a resize allocate nothing once warm: the layout
/// lists and the deferred read lists are kept across frames.
#[test]
fn layout_allocation_floor() {
    let (mut harness, _count, tx) = column(64, 1, COLUMN);
    harness.assert_no_allocs(120, ticks(tx));
    harness.assert_no_allocs(120, resizes());
}

/// Planted: a column whose Measure allocates.
#[test]
#[should_panic(expected = "allocation floor")]
fn layout_allocation_floor_control() {
    let (mut harness, _count, _tx) = column(
        64,
        1,
        Column {
            allocates: true,
            ..COLUMN
        },
    );
    harness.assert_no_allocs(120, resizes());
}

/// A relayout that reads nothing new writes no edge: a row's change, and
/// a resize that runs the column nested in the root's run.
#[test]
fn layout_edge_floor() {
    let (mut harness, _count, tx) = column(64, 1, COLUMN);
    harness.assert_no_edge_writes(120, ticks(tx));
    harness.assert_no_edge_writes(120, resizes());
}

/// A `Flex` column, with planted faults: `allocates` allocates in every
/// Measure; `twice` places its children twice.
struct Planted {
    allocates: bool,
    twice: bool,
}

/// A [`Planted`] with no fault.
const FLEX: Planted = Planted {
    allocates: false,
    twice: false,
};

impl Body for Planted {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.allocates {
            drop(std::hint::black_box(vec![0_u8; 32]));
        }
        Body::measure(&Flex::column(), rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if self.twice {
            Flex::column().place(rd, cx);
        }
        Flex::column().place(rd, cx);
    }
}

/// A settled harness whose root holds a `Flex` column of `readers` rows
/// reading the counter in Measure, `units` children of no size and a last
/// row of flex 1, which takes the height the others leave; with the
/// counter and its writer.
fn flex(units: usize, readers: usize, flex: Planted) -> (Harness, Latest<u64>, LatestTx<u64>) {
    let config = Config {
        nodes: units + readers + 3,
        ..Config::default()
    };
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    let (count, tx) = harness.latest(0);
    let root = harness.root();
    harness.edit(|lease| {
        let spec = MountSpec::new(NodeKind::new(3));
        let column = lease
            .mount(Some(root), At::End, spec, flex)
            .expect("a mount");
        for _ in 0..readers {
            let row = Row {
                count: Some(count.clone()),
                alternate: None,
            };
            lease
                .mount(Some(column), At::End, spec, row)
                .expect("a mount");
        }
        for _ in 0..units {
            lease
                .mount(Some(column), At::End, spec, ())
                .expect("a mount");
        }
        let row = Row {
            count: None,
            alternate: None,
        };
        let rest = lease
            .mount(Some(column), At::End, spec, row)
            .expect("a mount");
        lease
            .set_parent_data(rest, ParentData::flex(1))
            .expect("mounted");
    });
    harness.step();
    (harness, count, tx)
}

/// A row that grows and shrinks in a `Flex` column runs Measure in
/// itself, the column (whose size is its max: the climb stops there) and
/// the flex row, whose share it changed; whatever the column's length.
/// The column's run hits its other children's commits and places them
/// all, a named cost. A frame that changed nothing lays nothing out.
#[test]
fn flex_floor() {
    for units in [1_000, 10_000, 100_000] {
        let (mut harness, _count, tx) = flex(units, 1, FLEX);
        let children = units as u64 + 2;
        harness.assert_layout(120, 3, children, ticks(tx));
        harness.edit(|_| {});
        let visits = harness.step().visits;
        assert_eq!(
            (
                visits.lane(MEASURE),
                visits.layout_hits(),
                visits.placements()
            ),
            (0, 0, 0),
            "a frame that changed nothing: {visits:?}"
        );
    }
}

/// Planted: four rows read the counter, so they, the column and the flex
/// row run in each tick.
#[test]
#[should_panic(expected = "layout floor")]
fn flex_floor_control() {
    let (mut harness, _count, tx) = flex(8, 4, FLEX);
    harness.assert_layout(120, 3, 13, ticks(tx));
}

/// Planted: a flex column that places each child twice.
#[test]
#[should_panic(expected = "3 Measure visits (bound 3), 10 hits and 22 placements (bound 11)")]
fn flex_floor_control_placements() {
    let twice = Planted {
        twice: true,
        ..FLEX
    };
    let (mut harness, _count, tx) = flex(9, 1, twice);
    harness.assert_layout(120, 3, 11, ticks(tx));
}

/// A row's change, which splits the column's height again, and a resize
/// allocate nothing once warm.
#[test]
fn flex_allocation_floor() {
    let (mut harness, _count, tx) = flex(64, 1, FLEX);
    harness.assert_no_allocs(120, ticks(tx));
    harness.assert_no_allocs(120, resizes());
}

/// Planted: a flex column whose Measure allocates.
#[test]
#[should_panic(expected = "allocation floor")]
fn flex_allocation_floor_control() {
    let allocates = Planted {
        allocates: true,
        ..FLEX
    };
    let (mut harness, _count, _tx) = flex(64, 1, allocates);
    harness.assert_no_allocs(120, resizes());
}

/// A flex relayout that reads nothing new writes no edge.
#[test]
fn flex_edge_floor() {
    let (mut harness, _count, tx) = flex(64, 1, FLEX);
    harness.assert_no_edge_writes(120, ticks(tx));
    harness.assert_no_edge_writes(120, resizes());
}

/// Planted: a row of the flex column whose Measure reads alternate in
/// order.
#[test]
#[should_panic(expected = "edge floor")]
fn flex_edge_floor_control() {
    let (mut harness, count, tx) = flex(64, 1, FLEX);
    let (other, _other_tx) = harness.latest(0_u64);
    let root = harness.root();
    let column = harness
        .core()
        .nodes()
        .children(root)
        .and_then(|children| children.first())
        .expect("the column");
    harness.edit(|lease| {
        let row = Row {
            count: Some(count),
            alternate: Some((other, Cell::new(true))),
        };
        let spec = MountSpec::new(NodeKind::new(3));
        lease
            .mount(Some(column), At::Start, spec, row)
            .expect("a mount");
    });
    harness.step();
    harness.assert_no_edge_writes(120, ticks(tx));
}

/// Planted: a row whose Measure reads alternate in order.
#[test]
#[should_panic(expected = "edge floor")]
fn layout_edge_floor_control() {
    let (mut harness, count, tx) = column(64, 1, COLUMN);
    let (other, _other_tx) = harness.latest(0_u64);
    let root = harness.root();
    let column = harness
        .core()
        .nodes()
        .children(root)
        .and_then(|children| children.first())
        .expect("the column");
    harness.edit(|lease| {
        let row = Row {
            count: Some(count),
            alternate: Some((other, Cell::new(true))),
        };
        let spec = MountSpec::new(NodeKind::new(3));
        lease
            .mount(Some(column), At::End, spec, row)
            .expect("a mount");
    });
    harness.step();
    harness.assert_no_edge_writes(120, ticks(tx));
}

/// A virtual list: its Build keeps a row per `step` of its committed
/// width (none before its first commit), after an inner list of rows per
/// 10 when `nest`; its Measure splits its width between its children and
/// stacks them, so the inner list's width follows the outer's rows.
struct Virtual {
    step: f32,
    nest: bool,
    rows: Vec<NodeId>,
}

impl Virtual {
    const fn new(step: f32, nest: bool) -> Self {
        Self {
            step,
            nest,
            rows: Vec::new(),
        }
    }
}

impl Body for Virtual {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = cx.node();
        let spec = MountSpec::new(NodeKind::new(3));
        if std::mem::take(&mut self.nest) {
            cx.mount(Some(node), At::Start, spec, Self::new(10.0, false))
                .expect("a mount");
        }
        let Some(c) = cx.constraints() else {
            return;
        };
        let rows = (c.max.width / self.step) as usize;
        while self.rows.len() < rows {
            let row = Row {
                count: None,
                alternate: None,
            };
            let row = cx.mount(Some(node), At::End, spec, row).expect("a mount");
            self.rows.push(row);
        }
        while self.rows.len() > rows {
            let row = self.rows.pop().expect("a row");
            cx.unmount(row, |_| {}).expect("an unmount");
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let children = std::iter::successors(cx.first_child(), |&at| cx.next_sibling(at)).count();
        let width = (c.max.width / children.max(1) as f32).floor();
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

/// A settled harness whose root holds a [`Virtual`] list of a row per
/// 200 (with an inner list when `nest`); with the lists, outer first.
fn lists(nest: bool) -> (Harness, Vec<NodeId>) {
    let mut harness = Harness::new(Env::PANEL, ());
    let root = harness.root();
    let outer = harness.edit(|lease| {
        let spec = MountSpec::new(NodeKind::new(3));
        lease
            .mount(Some(root), At::End, spec, Virtual::new(200.0, nest))
            .expect("a mount")
    });
    // The first frame's inner list builds a third time, past the bound.
    for _ in 0..3 {
        harness.step();
    }
    let mut lists = vec![outer];
    if nest {
        let nodes = harness.core().nodes();
        let inner = nodes.children(outer).and_then(|kids| kids.first());
        lists.push(inner.expect("the inner list"));
    }
    (harness, lists)
}

/// The rows `list` shows: as many as its width's (one a `step`, besides
/// the inner list), each laid out across its split of the width.
fn assert_rows(harness: &Harness, list: NodeId, step: f32, at: f32) {
    let (nodes, phases) = (harness.core().nodes(), harness.core().phases());
    let rect = phases.rect(list).expect("mounted");
    let kids = nodes.children(list).expect("a list has children");
    let rows = kids
        .iter()
        .filter(|&kid| nodes.children(kid).is_none_or(|kids| kids.is_empty()))
        .count();
    let width = (rect[2] / kids.len().max(1) as f32).floor();
    let laid: f32 = kids
        .iter()
        .map(|kid| phases.rect(kid).expect("mounted"))
        .inspect(|kid| assert_eq!(kid[2], width, "virtual list floor: a row's width at {at}"))
        .map(|kid| kid[3])
        .sum();
    assert_eq!(
        (rows, laid),
        ((rect[2] / step) as usize, rect[3]),
        "virtual list floor: the rows at {at}, {rect:?}"
    );
}

/// A virtual list's resize frame, and a nested pair's, show the new rows
/// in it, with no deferred frame: the outer list builds in round 2 under
/// its new width, the inner in round 3 under the width the outer's new
/// rows leave it, and the next refresh builds nothing.
#[test]
fn virtual_list_floor() {
    virtual_lists(false);
}

fn virtual_lists(plant: bool) {
    for nest in [false, true] {
        let (mut harness, lists) = lists(nest);
        if plant {
            let phases = harness.core_mut().phases_mut();
            phases.plant_layout(LayoutMutant::NoSecondRound);
        }
        for width in [2024, 3024, 1424] {
            harness
                .core_mut()
                .phases_mut()
                .set_viewport(width, 1964, 2.0);
            harness.edit(|_| {});
            let step = harness.step();
            let at = width as f32 / 2.0;
            for (&list, step) in lists.iter().zip([200.0, 10.0]) {
                assert_rows(&harness, list, step, at);
            }
            assert!(step.visits.rounds() > 0, "virtual list floor: {step:?}");
            assert!(
                !harness.core().phases().wants_frame(),
                "virtual list floor: a deferred frame at {at}"
            );
            assert_eq!(harness.step().builds, 0, "virtual list floor at {at}");
        }
    }
}

/// Planted: new constraints that ask no second round, so each resize
/// frame shows the old rows.
#[test]
#[should_panic(expected = "virtual list floor: the rows at 1012")]
fn virtual_list_floor_control() {
    virtual_lists(true);
}
