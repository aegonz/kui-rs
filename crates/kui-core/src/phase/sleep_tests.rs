//! Sleeping subtrees (`sleep`): what a hidden page's nodes run, what they
//! remember, and what its wake runs. A [`Deck`] shows one of its children
//! and puts the others to sleep; a page is a stack of [`Row`]s, each of
//! which counts its runs.

use std::cell::Cell;

use kui_records::{DeltaCapacity, FrameDelta};

use super::lane::Lane;
use super::*;
use crate::cells::Local;
use crate::input::{Event, Handled, Input, Pending};
use crate::node::{MountSpec, NodeFlags, NodeKind, SegmentSpec};
use crate::slots::At;

crate::state! {
    struct Cells {
        /// The child the outer deck shows, and the inner one.
        shown: [Local<usize>; 2],
        /// What the rows read: directly, and through a memo.
        tick: Local<u64>,
        half: Memo<u64>,
        /// Written by a Paint.
        late: Local<u64>,
    }
}

/// `tick` over two, so a write may leave it as it was.
fn half(rd: &Rd<'_, lane::Memo>, st: StateId<Cells>) -> u64 {
    let cells = rd.state(st);
    (*rd.local(&cells.tick) + *rd.local(&cells.late)) / 2
}

const PLAIN: MountSpec = MountSpec::new(NodeKind::new(1));
const PAINTS: MountSpec = PLAIN.segment(SegmentSpec {
    overlay: false,
    root: false,
});
/// A segment root: it draws with an origin row of its own.
const ROOTS: MountSpec = PLAIN.segment(SegmentSpec {
    overlay: false,
    root: true,
});

/// Shows child `shown[which]` at its origin and leaves the others out; with
/// `sleeps`, they sleep.
struct Deck {
    st: StateId<Cells>,
    which: usize,
    sleeps: bool,
    /// It asks the size of a child before it measures it.
    asks: bool,
    /// Once, in a Build: the child is put to sleep and woken again.
    blinks: bool,
    /// It measures every child, the sleeping ones too.
    wrong: bool,
    /// How many of its next Builds close the shown child. Closed, its
    /// Measure leaves the child out and asks for another Build, as a pane
    /// that closes and opens again within one layout does.
    closes: u8,
    /// Whether its last Build left the shown child open.
    open: Cell<bool>,
}

impl Deck {
    fn new(st: StateId<Cells>, which: usize) -> Self {
        Self {
            st,
            which,
            sleeps: true,
            asks: false,
            blinks: false,
            wrong: false,
            closes: 0,
            open: Cell::new(true),
        }
    }
}

impl Body for Deck {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let shown = *rd.local(&rd.state(self.st).shown[self.which]);
        let open = self.closes == 0;
        self.closes = self.closes.saturating_sub(1);
        self.open.set(open);
        let children: Vec<_> = cx
            .nodes()
            .children(cx.node())
            .into_iter()
            .flatten()
            .collect();
        for (i, &child) in children.iter().enumerate() {
            if self.sleeps {
                cx.set_child_awake(child, i == shown && open);
            }
            if std::mem::take(&mut self.blinks) {
                cx.set_child_awake(child, false);
                cx.set_child_awake(child, true);
            }
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let shown = *rd.local(&rd.state(self.st).shown[self.which]);
        let open = self.open.get();
        if !open {
            // Another Build: in this frame, or in the next when this one
            // has none left to give.
            let _ = cx.request_build();
        }
        let children: Vec<_> =
            std::iter::successors(cx.first_child(), |&child| cx.next_sibling(child)).collect();
        for (i, &child) in children.iter().enumerate() {
            if (i == shown && open) || self.wrong {
                if self.asks {
                    let _ = cx.size_of(child, cx.constraints());
                }
                let _ = cx.measure(child, cx.constraints());
            }
        }
        cx.constraints().constrain(Size::new(100.0, 100.0))
    }
}

/// What a row reads in a lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reads {
    Nothing,
    Tick,
    Half,
    Late,
}

/// A 20 by 10 leaf that reads `reads[lane]` in each lane, counts its runs
/// and keeps what it saw. It draws a rect whatever its size.
struct Row {
    st: StateId<Cells>,
    reads: [Reads; 6],
    runs: [Cell<u32>; 6],
    saw: [Cell<u64>; 6],
    /// Its Build reads its constraints: what they were.
    asks: bool,
    given: Option<Constraints>,
    /// Its next Paint adds this to `late`.
    writes: u64,
    heard: u32,
}

impl Row {
    fn new(st: StateId<Cells>) -> Self {
        Self {
            st,
            reads: [Reads::Nothing; 6],
            runs: Default::default(),
            saw: Default::default(),
            asks: false,
            given: None,
            writes: 0,
            heard: 0,
        }
    }

    fn reading(mut self, lane: u8, reads: Reads) -> Self {
        self.reads[lane as usize] = reads;
        self
    }

    fn ran<L: Lane>(&self, rd: &Rd<'_, L>) {
        let lane = L::BIT as usize;
        self.runs[lane].set(self.runs[lane].get() + 1);
        let cells = rd.state(self.st);
        self.saw[lane].set(match self.reads[lane] {
            Reads::Nothing => 0,
            Reads::Tick => *rd.local(&cells.tick),
            Reads::Half => *rd.memo(&cells.half),
            Reads::Late => *rd.local(&cells.late),
        });
    }
}

impl Body for Row {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.ran(rd);
        if self.asks {
            self.given = cx.constraints();
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        self.ran(rd);
        Size::new(20.0, 10.0)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, _cx: &mut PlaceCx<'_>) {
        self.ran(rd);
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.ran(rd);
        cx.fill_rect([0.0, 0.0, 5.0, 5.0], kui_records::Paint::slot(1));
        let by = std::mem::take(&mut self.writes);
        if by > 0 {
            cx.update(self.st, move |cells: &mut Cells, marks: &mut Marks| {
                cells.late.edit(marks, |late| *late += by);
            });
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {
        self.ran(rd);
    }

    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, _cx: &mut SemanticsCx) {
        self.ran(rd);
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Key { .. }) {
            self.heard += 1;
            return Handled::Yes;
        }
        Handled::No
    }
}

/// A page: its children in a column.
struct Page;

impl Body for Page {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut all = Size::ZERO;
        let mut child = cx.first_child();
        while let Some(at) = child {
            let size = cx.measure(at, cx.constraints());
            all = Size::new(all.width.max(size.width), all.height + size.height);
            child = cx.next_sibling(at);
        }
        all
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut y = 0.0;
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.place(at, 0.0, y);
            y += cx.child_size(at).height;
            child = cx.next_sibling(at);
        }
    }
}

/// The runs of a row a lane, in order: Build, Measure, Place, Paint, Props,
/// Semantics.
type Runs = [u32; 6];

const NONE: Runs = [0; 6];

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Cells>,
    deck: NodeId,
    pages: Vec<NodeId>,
}

impl Window {
    /// A deck of `pages` empty pages, the first shown, not framed yet.
    fn new(pages: usize) -> Self {
        Self::with(pages, Config::default())
    }

    fn with(pages: usize, config: Config) -> Self {
        Self::build(pages, config, false)
    }

    /// With `shifted`, the deck hangs from a [`Shift`], which moves it down
    /// by `tick` tens.
    fn build(pages: usize, config: Config, shifted: bool) -> Self {
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(400, 300, 1.0);
        let st = phases.lease().insert_state(|cx| Cells {
            shown: [cx.local(0), cx.local(0)],
            tick: cx.local(0),
            half: cx.memo(half),
            late: cx.local(0),
        });
        let mut above = phases.root();
        if shifted {
            above = phases
                .lease()
                .mount(Some(above), At::End, PLAIN, Shift(st))
                .expect("the shift");
        }
        let deck = phases
            .lease()
            .mount(Some(above), At::End, PLAIN, Deck::new(st, 0))
            .expect("the deck");
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            deck,
            pages: Vec::new(),
        };
        window.pages = (0..pages)
            .map(|_| window.mount(deck, PLAIN, Page))
            .collect();
        window
    }

    fn mount(&mut self, parent: NodeId, spec: MountSpec, body: impl Body) -> NodeId {
        let mut lease = self.phases.lease();
        lease
            .mount(Some(parent), At::End, spec, body)
            .expect("mounts")
    }

    /// A row on page `page` that reads `reads` in `lane`.
    fn row(&mut self, page: usize, lane: u8, reads: Reads) -> NodeId {
        let row = Row::new(self.st).reading(lane, reads);
        self.mount(self.pages[page], PAINTS, row)
    }

    fn frame(&mut self) {
        self.delta.reset();
        let _ = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(std::time::Instant::now());
    }

    /// That every Paint shown is up to date. It runs them again.
    fn recheck(&mut self) {
        assert!(
            self.phases.recheck_paint().is_empty(),
            "every Paint is up to date"
        );
    }

    fn write<R>(&mut self, f: impl FnOnce(&mut Cells, &mut Marks) -> R) {
        let _ = self.phases.lease().update(self.st, f);
    }

    fn show(&mut self, page: usize) {
        self.write(|cells, marks| cells.shown[0].set(marks, page));
        self.frame();
    }

    fn tick(&mut self, by: u64) {
        self.write(|cells, marks| cells.tick.edit(marks, |tick| *tick += by));
    }

    fn body(&self, row: NodeId) -> &Row {
        self.phases.body::<Row>(row).expect("a row")
    }

    /// `row`'s runs since the last call.
    fn ran(&self, row: NodeId) -> Runs {
        std::array::from_fn(|lane| self.body(row).runs[lane].take())
    }

    fn draws(&self, node: NodeId) -> bool {
        self.phases.tree.paint.has_records(node)
    }

    fn asleep(&self, node: NodeId) -> bool {
        Tree::asleep(&self.phases.tree.table, node)
    }

    fn deck(&mut self, f: impl FnOnce(&mut Deck)) {
        let mut lease = self.phases.lease();
        f(lease.body_mut::<Deck>(self.deck).expect("the deck"));
    }
}

/// A cell only a hidden page reads: its nodes run nothing, however often it
/// is written; shown again, its readers run once, in their lane, and the
/// others not at all.
#[test]
fn a_hidden_page_runs_nothing_and_its_readers_once_when_shown() {
    for lane in [BUILD, PROPS] {
        let mut w = Window::new(2);
        let reader = w.row(0, lane, Reads::Tick);
        let other = w.row(0, lane, Reads::Nothing);
        w.row(1, lane, Reads::Nothing);
        w.frame();
        w.show(1);
        w.ran(reader);
        w.ran(other);
        for _ in 0..3 {
            w.tick(1);
            w.frame();
        }
        assert_eq!((w.ran(reader), w.ran(other)), (NONE, NONE));
        w.show(0);
        let (read, still) = (w.ran(reader), w.ran(other));
        assert_eq!(read[lane as usize], 1, "{lane}: once");
        assert_eq!(w.body(reader).saw[lane as usize].get(), 3, "{lane}");
        assert_eq!(still[BUILD as usize], 0, "{lane}: a Build read nothing");
        assert_eq!(&still[1..4], [1, 1, 1], "{lane}: shown");
        assert!(w.draws(reader) && w.draws(other));
    }
}

/// The same reads in the lanes a show runs anyway: the hidden page runs
/// nothing, the shown one each once, with the new value.
#[test]
fn a_hidden_pages_layout_and_paint_wait_for_its_show() {
    for lane in [MEASURE, PLACE, PAINT] {
        let mut w = Window::new(2);
        let reader = w.row(0, lane, Reads::Tick);
        w.frame();
        w.show(1);
        w.ran(reader);
        w.tick(7);
        w.frame();
        assert_eq!(w.ran(reader), NONE, "{lane}");
        w.show(0);
        assert_eq!(&w.ran(reader)[1..4], [1, 1, 1], "{lane}");
        assert_eq!(w.body(reader).saw[lane as usize].get(), 7, "{lane}");
    }
}

/// Shown again with nothing changed: no Build, not even of a node that reads
/// its constraints, which a Build while it is hidden still reads.
#[test]
fn a_page_shown_unchanged_builds_nothing() {
    let mut w = Window::new(2);
    let mut row = Row::new(w.st).reading(BUILD, Reads::Tick);
    row.asks = true;
    let reader = w.mount(w.pages[0], PAINTS, row);
    w.frame();
    let given = w.body(reader).given;
    assert!(given.is_some());
    w.show(1);
    w.ran(reader);
    let before = w.phases.visits();
    w.show(0);
    assert_eq!(w.ran(reader)[BUILD as usize], 0, "the same constraints");
    let shown = w.phases.visits().since(before);
    assert_eq!(shown.check_skips(), 0, "nothing listed to check first");
    // A change as well: one Build, under the constraints it had.
    w.show(1);
    w.tick(1);
    w.phases
        .lease()
        .body_mut::<Row>(reader)
        .expect("the row")
        .given = None;
    w.show(0);
    assert_eq!(w.ran(reader)[BUILD as usize], 1, "its change alone");
    assert_eq!(w.body(reader).given, given);
    // Another size: it builds for it, as a node that never slept does.
    w.show(1);
    w.phases.set_viewport(300, 300, 1.0);
    w.frame();
    w.ran(reader);
    w.show(0);
    assert_eq!(w.ran(reader)[BUILD as usize], 1, "other constraints");
    assert_ne!(w.body(reader).given, given);
}

/// The frame that hides a page leaves none of its records, though no body
/// of it runs and one draws whatever its size.
#[test]
fn a_hidden_page_draws_nothing_in_the_frame_that_hides_it() {
    let mut w = Window::new(2);
    let row = w.row(0, PAINT, Reads::Nothing);
    let next = w.row(1, PAINT, Reads::Nothing);
    w.frame();
    assert!(w.draws(row) && !w.draws(next));
    w.ran(row);
    w.show(1);
    assert_eq!(w.ran(row), NONE, "no body runs to hide it");
    assert!(!w.draws(row) && w.draws(next));
    assert_eq!(w.delta.removed().len(), 1, "the row's segment goes");
}

/// A memo only a hidden page reads is computed at the show, not before; its
/// reader runs only if the value is another.
#[test]
fn a_hidden_pages_memo_waits_and_runs_its_reader_only_if_it_changed() {
    let mut w = Window::new(2);
    let reader = w.row(0, BUILD, Reads::Half);
    w.frame();
    w.show(1);
    w.ran(reader);
    for (by, runs) in [(1, 0), (1, 1)] {
        let before = w.phases.visits();
        w.tick(by);
        w.frame();
        let hidden = w.phases.visits().since(before);
        assert_eq!(hidden.memo_runs(), 0, "nothing reads it");
        w.show(0);
        assert_eq!(w.ran(reader)[BUILD as usize], runs, "{by} more");
        w.show(1);
    }
    assert_eq!(w.body(reader).saw[BUILD as usize].get(), 1);
}

/// A page put to sleep with its rows' Builds listed: the list drops them,
/// and none runs. Then its slots, once it unmounts, are clean: the nodes
/// mounted there run.
#[test]
fn a_gone_pages_slots_are_awake() {
    let mut w = Window::new(3);
    let rows: Vec<_> = (0..40).map(|_| w.row(0, BUILD, Reads::Tick)).collect();
    w.frame();
    for &row in &rows {
        w.ran(row);
    }
    w.tick(1);
    w.show(1);
    for &row in &rows {
        assert_eq!(w.ran(row), NONE, "{row:?} was listed as it slept");
    }
    let page = w.pages[0];
    w.phases.lease().unmount(page).expect("the page");
    w.write(|cells, marks| cells.shown[0].set(marks, 0));
    for _ in &rows {
        let row = w.row(1, BUILD, Reads::Tick);
        assert!(!w.asleep(row));
    }
    w.frame();
    let page = w.phases.nodes().children(w.pages[1]).expect("mounted");
    for row in page.into_iter().collect::<Vec<_>>() {
        assert_eq!(w.ran(row)[BUILD as usize], 1);
    }
}

/// A write from a Paint, to a cell and to a memo that only a sleeping page
/// reads in a lane whose pass is over: no node runs, the memo is not
/// computed, and a strict window does not stop. The wake runs the reader.
/// The memo is clean before the frame, so the write flags it inside the
/// phase, or flagged already by a write before it.
#[test]
fn a_write_inside_a_phase_is_remembered() {
    for flagged in [false, true] {
        let mut w = Window::new(2);
        assert!(Config::default().strict_phase_writes);
        let reader = w.row(0, BUILD, Reads::Half);
        let writer = Row::new(w.st).reading(PAINT, Reads::Tick);
        let writer = w.mount(w.pages[1], PAINTS, writer);
        w.frame();
        w.show(1);
        w.ran(reader);
        w.phases
            .lease()
            .body_mut::<Row>(writer)
            .expect("the writer")
            .writes = 2;
        let before = w.phases.visits();
        if flagged {
            w.tick(0);
        }
        w.phases
            .lease()
            .dirty(writer, LaneBits::from_bits(1 << PAINT));
        w.frame();
        let hidden = w.phases.visits().since(before);
        assert_eq!(hidden.memo_runs(), 0, "flagged before the frame: {flagged}");
        assert_eq!(w.ran(reader), NONE);
        w.show(0);
        assert_eq!(w.ran(reader)[BUILD as usize], 1);
        assert!(w.body(reader).saw[BUILD as usize].get() > 0);
    }
}

/// The same write to a cell a sleeping row reads itself, in Build: the row
/// runs nothing, no frame is wanted for it, a strict window does not stop,
/// and the wake runs it once with the value written.
#[test]
fn a_write_inside_a_phase_to_a_cell_a_sleeping_row_reads_is_remembered() {
    let mut w = Window::new(2);
    let reader = w.row(0, BUILD, Reads::Late);
    let writer = w.row(1, PAINT, Reads::Nothing);
    w.frame();
    w.show(1);
    w.ran(reader);
    w.phases
        .lease()
        .body_mut::<Row>(writer)
        .expect("the writer")
        .writes = 2;
    w.phases
        .lease()
        .dirty(writer, LaneBits::from_bits(1 << PAINT));
    w.frame();
    assert_eq!(w.ran(reader), NONE);
    assert!(!w.phases.wants_frame(), "no awake node reads it");
    w.show(0);
    assert_eq!(w.ran(reader)[BUILD as usize], 1);
    assert_eq!(w.body(reader).saw[BUILD as usize].get(), 2);
}

/// Pages in a page: waking the outer one leaves the inner hidden one asleep,
/// and its nodes run nothing.
#[test]
fn an_inner_hidden_page_sleeps_on() {
    let mut w = Window::new(2);
    let inner = w.mount(w.pages[0], PLAIN, Deck::new(w.st, 1));
    let pages = [(); 2].map(|()| w.mount(inner, PLAIN, Page));
    let rows = pages.map(|page| {
        let row = Row::new(w.st).reading(BUILD, Reads::Tick);
        w.mount(page, PAINTS, row)
    });
    w.frame();
    assert_eq!(rows.map(|row| w.asleep(row)), [false, true]);
    w.show(1);
    assert_eq!(rows.map(|row| w.asleep(row)), [true, true]);
    let _ = rows.map(|row| w.ran(row));
    w.tick(1);
    w.show(0);
    assert_eq!(rows.map(|row| w.asleep(row)), [false, true]);
    assert_eq!(w.ran(rows[0])[BUILD as usize], 1);
    assert_eq!(w.ran(rows[1]), NONE);
    assert!(!w.draws(rows[1]));
    // The inner one shows its other page: that one's first Build.
    w.write(|cells, marks| cells.shown[1].set(marks, 1));
    w.frame();
    assert_eq!(w.ran(rows[1])[BUILD as usize], 1);
    assert_eq!(rows.map(|row| w.draws(row)), [false, true]);
}

/// Measuring a sleeping child, or asking its size, stops a debug build.
#[cfg(debug_assertions)]
#[test]
fn a_sleeping_child_is_not_measured() {
    for asks in [false, true] {
        let mut w = Window::new(2);
        w.deck(|deck| {
            deck.wrong = true;
            deck.asks = asks;
        });
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.frame()));
        let why = stopped.expect_err("it stops");
        let why = why.downcast_ref::<String>().expect("a message");
        assert!(why.contains("which sleeps"), "{why}");
    }
}

/// A page a trial layout measured, then hidden: a write to it marks no
/// parent.
#[test]
fn a_hidden_page_climbs_to_no_parent() {
    let mut w = Window::new(2);
    w.deck(|deck| deck.asks = true);
    let reader = w.row(0, MEASURE, Reads::Tick);
    w.frame();
    w.show(1);
    w.ran(reader);
    let before = w.phases.visits();
    w.tick(1);
    w.frame();
    let visits = w.phases.visits().since(before);
    assert_eq!(visits.nodes_visited(), 0, "no node of the window ran");
    assert_eq!(w.ran(reader), NONE);
}

/// Names two labels, each with `tick` as its props, and shows one.
struct Tabs {
    st: StateId<Cells>,
}

impl Body for Tabs {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let cells = rd.state(self.st);
        let (shown, tick) = (*rd.local(&cells.shown[1]), *rd.local(&cells.tick));
        let mut labels = [None; 2];
        cx.children(|kids| {
            for (key, label) in (0..).zip(&mut labels) {
                let made = kids.child_with(key, PAINTS, tick, Label::default);
                *label = Some(made.expect("a label"));
            }
        });
        for (i, label) in labels.into_iter().flatten().enumerate() {
            cx.set_child_awake(label, i == shown);
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let shown = *rd.local(&rd.state(self.st).shown[1]);
        if let Some(label) =
            std::iter::successors(cx.first_child(), |&child| cx.next_sibling(child)).nth(shown)
        {
            let _ = cx.measure(label, cx.constraints());
        }
        cx.constraints().constrain(Size::new(100.0, 100.0))
    }
}

/// Keeps its props as its Build found them.
#[derive(Default)]
struct Label {
    builds: u32,
    props: u64,
}

impl Body for Label {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
        self.builds += 1;
        self.props = *rd.props();
    }
}

/// A sleeping child is named with new props as any other: it builds with the
/// last ones once, when it shows.
#[test]
fn a_hidden_childs_new_props_wait_for_its_show() {
    let mut w = Window::new(1);
    let tabs = Tabs { st: w.st };
    let tabs = w.mount(w.pages[0], PLAIN, tabs);
    w.frame();
    let labels: Vec<_> = w
        .phases
        .nodes()
        .children(tabs)
        .expect("mounted")
        .into_iter()
        .collect();
    let built = |w: &Window, i: usize| {
        let label = w.phases.body::<Label>(labels[i]).expect("a label");
        (label.builds, label.props)
    };
    assert_eq!([built(&w, 0), built(&w, 1)], [(1, 0), (0, 0)]);
    for _ in 0..3 {
        w.tick(1);
        w.frame();
    }
    assert_eq!([built(&w, 0), built(&w, 1)], [(4, 3), (0, 0)]);
    w.write(|cells, marks| cells.shown[1].set(marks, 1));
    w.frame();
    assert_eq!([built(&w, 0), built(&w, 1)], [(4, 3), (1, 3)]);
    w.tick(1);
    w.write(|cells, marks| cells.shown[1].set(marks, 0));
    w.frame();
    assert_eq!([built(&w, 0), built(&w, 1)], [(5, 4), (1, 3)]);
}

/// A row mounted in a page that sleeps waits with it: it runs every lane when
/// the page shows, and not before.
#[test]
fn a_row_mounted_in_a_hidden_page_waits_for_its_show() {
    let mut w = Window::new(2);
    w.row(0, BUILD, Reads::Nothing);
    w.frame();
    w.show(1);
    let late = w.row(0, BUILD, Reads::Tick);
    assert!(w.asleep(late));
    w.tick(3);
    w.frame();
    assert_eq!(w.ran(late), NONE);
    w.show(0);
    assert_eq!(&w.ran(late)[..4], [1, 1, 1, 1]);
    assert_eq!(w.body(late).saw[BUILD as usize].get(), 3);
    assert!(w.draws(late));
    assert!(!w.phases.wants_frame(), "with Semantics off, none is owed");
}

/// Writes around a hide and a wake: one in the frame of the hide, one in the
/// frame of the wake, and a hide and a wake in one Build, which draws the
/// page as it was.
#[test]
fn writes_and_switches_in_one_frame_show_the_right_page() {
    let mut w = Window::new(2);
    let reader = w.row(0, PAINT, Reads::Tick);
    w.frame();
    w.tick(1);
    w.show(1);
    w.ran(reader);
    w.tick(1);
    w.show(0);
    assert_eq!(w.body(reader).saw[PAINT as usize].get(), 2);
    assert!(w.draws(reader));
    w.ran(reader);
    w.deck(|deck| deck.blinks = true);
    w.tick(1);
    let deck = w.deck;
    w.phases
        .lease()
        .dirty(deck, LaneBits::from_bits(1 << BUILD));
    w.frame();
    assert_eq!(w.ran(reader)[PAINT as usize], 1);
    assert_eq!(w.body(reader).saw[PAINT as usize].get(), 3);
    assert!(w.draws(reader), "never blank");
    w.recheck();
}

impl Window {
    /// The deck's next `builds` Builds close its shown page; its Build runs
    /// in the next frame.
    fn close(&mut self, builds: u8) {
        self.deck(|deck| deck.closes = builds);
        let deck = self.deck;
        self.phases
            .lease()
            .dirty(deck, LaneBits::from_bits(1 << BUILD));
    }
}

/// A layout that hides the shown page and shows it again in its next round:
/// the page sleeps and wakes in one frame, comes back at the size it had,
/// and draws.
#[test]
fn a_page_hidden_and_shown_in_one_layout_draws() {
    let mut w = Window::new(2);
    let row = w.row(0, PAINT, Reads::Nothing);
    w.frame();
    w.ran(row);
    w.close(1);
    w.frame();
    assert!(!w.asleep(row));
    assert_eq!(&w.ran(row)[1..4], [1, 1, 1], "measured, placed and painted");
    assert!(w.draws(row), "never blank");
    w.recheck();
}

/// The same when the Build that would show the page again is refused (the
/// deck built twice in the frame): the page stays closed in that frame,
/// asleep and drawing nothing, and shows in the next.
#[test]
fn a_page_whose_show_is_refused_shows_a_frame_later() {
    let mut w = Window::new(2);
    let row = w.row(0, PAINT, Reads::Nothing);
    w.frame();
    w.close(2);
    w.frame();
    assert!(w.asleep(row) && !w.draws(row), "closed for a frame");
    assert!(w.phases.wants_frame(), "the deck's Measure asks again");
    w.frame();
    assert!(!w.asleep(row) && w.draws(row), "shown");
    w.recheck();
}

/// What marks every node of the window while a page sleeps: a full frame,
/// another scale, and Semantics switched on. The page runs nothing, and is
/// right when it shows.
#[test]
fn a_window_wide_change_is_remembered() {
    let mut w = Window::new(2);
    let row = w.row(0, SEMANTICS, Reads::Tick);
    w.frame();
    w.show(1);
    w.ran(row);
    w.phases.set_semantics(true);
    w.tick(4);
    w.frame();
    w.phases.set_viewport(400, 300, 2.0);
    w.frame();
    w.delta.reset();
    w.phases.frame(true, &mut w.delta);
    assert_eq!(w.ran(row), NONE);
    w.show(0);
    let ran = w.ran(row);
    assert_eq!(ran[PROPS as usize], 1, "the full frame's");
    assert_eq!(ran[SEMANTICS as usize], 1);
    assert_eq!(w.body(row).saw[SEMANTICS as usize].get(), 4);
    assert!(w.draws(row));
}

/// Without the verb a hidden page still runs what it reads: what the
/// sleeping saves.
#[test]
fn a_hidden_page_that_does_not_sleep_runs_its_readers() {
    let mut w = Window::new(2);
    w.deck(|deck| deck.sleeps = false);
    let reader = w.row(0, BUILD, Reads::Tick);
    w.frame();
    w.show(1);
    w.ran(reader);
    w.tick(1);
    w.frame();
    assert_eq!(w.ran(reader)[BUILD as usize], 1);
}

/// A field: it takes the focus on a press, and a press elsewhere takes it
/// away.
const FIELD: MountSpec = MountSpec {
    flags: NodeFlags::from_bits(
        NodeFlags::FOCUSABLE.bits()
            | NodeFlags::CLICK_FOCUS.bits()
            | NodeFlags::BLUR_OUTSIDE.bits()
            | NodeFlags::POINTER.bits(),
    ),
    ..PAINTS
};

impl Window {
    /// Two pages, the first of two fields, the second of one; the deck is
    /// 100 points high.
    fn fields() -> (Self, [NodeId; 3]) {
        let mut w = Self::new(2);
        let fields = [0, 0, 1].map(|page| {
            let row = Row::new(w.st);
            w.mount(w.pages[page], FIELD, row)
        });
        w.frame();
        (w, fields)
    }

    /// A press and a release at `x`, `y`.
    fn click(&mut self, x: f32, y: f32) {
        let mut pending = Pending::new();
        pending.push(super::dispatch_tests::down(x, y));
        pending.push(super::dispatch_tests::up(x, y));
        self.phases
            .dispatch(&mut pending, std::time::Instant::now());
    }

    fn focused(&self) -> Option<NodeId> {
        self.phases.focused()
    }

    /// A row of `spec` outside the pages, clear of the deck: at the left
    /// edge, 120 points down, in a column under the root.
    fn below(&mut self, spec: MountSpec) -> NodeId {
        let root = self.phases.root();
        let column = self.mount(root, PLAIN, Page);
        for _ in 0..2 {
            let gap = Pad(Row::new(self.st));
            self.mount(column, PLAIN, gap);
        }
        let row = Row::new(self.st);
        self.mount(column, spec, row)
    }
}

/// The focus a page held when it was hidden comes back when it shows, and
/// each page has its own.
#[test]
fn a_page_gives_back_the_focus_it_held() {
    let (mut w, [_, second, other]) = Window::fields();
    w.click(2.0, 12.0);
    assert_eq!(w.focused(), Some(second));
    w.show(1);
    assert_eq!(w.focused(), None, "the first time, there is none to give");
    w.click(2.0, 2.0);
    assert_eq!(w.focused(), Some(other));
    w.show(0);
    assert_eq!(w.focused(), Some(second));
    w.show(1);
    assert_eq!(w.focused(), Some(other));
}

/// A press outside the pages takes the focus before the switch, as a tab
/// control's does, on empty space or on a node that takes presses: the
/// page still gives it back. One in the page on no field is the user
/// leaving the field: it does not.
#[test]
fn a_press_in_the_page_forgets_its_focus_and_one_outside_does_not() {
    for (y, kept) in [(250.0, true), (122.0, true), (60.0, false)] {
        let (mut w, [first, ..]) = Window::fields();
        // The page takes presses, as one with a background does.
        let page = w.pages[0];
        let spec = MountSpec {
            flags: NodeFlags::POINTER,
            ..PAINTS
        };
        let row = Row::new(w.st);
        let pad = w.mount(page, spec, Pad(row));
        // A tab outside the pages: it takes presses, not the focus.
        w.below(spec);
        w.frame();
        w.click(2.0, 2.0);
        assert_eq!(w.focused(), Some(first));
        w.click(2.0, y);
        assert_eq!(w.focused(), None, "{y}");
        w.show(1);
        w.show(0);
        assert_eq!(w.focused(), kept.then_some(first), "{y}: {pad:?}");
    }
}

/// A row 60 points high, below the fields.
struct Pad(Row);

impl Body for Pad {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(20.0, 60.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.0.ran(rd);
    }
}

/// A focus that is outside the pages when one shows stays there; the app's
/// own ask wins; and a field that unmounted gives none back.
#[test]
fn a_page_takes_no_focus_from_elsewhere() {
    // On a field outside the pages.
    let (mut w, [first, ..]) = Window::fields();
    let outside = w.below(FIELD);
    w.frame();
    w.click(2.0, 2.0);
    assert_eq!(w.focused(), Some(first), "the page has a focus to give");
    w.show(1);
    w.click(2.0, 122.0);
    assert_eq!(w.focused(), Some(outside));
    w.show(0);
    assert_eq!(w.focused(), Some(outside), "it stays there");

    // The app's ask, in the step that shows the page.
    let (mut w, [first_2, second, _]) = Window::fields();
    w.click(2.0, 2.0);
    assert_eq!(w.focused(), Some(first_2));
    w.show(1);
    w.phases.lease().focus(Some(second));
    w.show(0);
    assert_eq!(w.focused(), Some(second));

    // The field unmounts while its page sleeps.
    let (mut w, [first_3, ..]) = Window::fields();
    w.click(2.0, 2.0);
    w.show(1);
    w.phases.lease().unmount(first_3).expect("the field");
    w.show(0);
    assert_eq!(w.focused(), None, "{first_3:?} is gone");
}

/// A focus in an inner page that went to sleep with no press (a key
/// switched it) is kept by the outer page too. The outer page shows again
/// while the inner one sleeps on, with a frame wanted, in which a hidden
/// node would take the focus on trust: it gets none.
#[test]
fn a_page_gives_no_focus_to_a_node_that_sleeps_on() {
    let mut w = Window::new(2);
    let inner = w.mount(w.pages[0], PLAIN, Deck::new(w.st, 1));
    let pages = [(); 2].map(|()| w.mount(inner, PLAIN, Page));
    let field = w.mount(pages[0], FIELD, Row::new(w.st));
    let reader = w.row(0, BUILD, Reads::Tick);
    w.frame();
    w.click(2.0, 2.0);
    assert_eq!(w.focused(), Some(field));
    w.write(|cells, marks| cells.shown[1].set(marks, 1));
    w.frame();
    assert_eq!(w.focused(), None, "it fell as its page slept");
    w.show(1);
    w.write(|cells, marks| cells.shown[0].set(marks, 0));
    w.delta.reset();
    let _ = w.phases.frame(false, &mut w.delta);
    w.tick(1);
    assert!(w.phases.wants_frame(), "a write waits for {reader:?}");
    w.phases.rehover(std::time::Instant::now());
    assert!(w.asleep(field));
    assert_eq!(w.focused(), None);
}

/// A page woken by a Build that leaves it out of its Measure is awake and
/// laid out nowhere. At the re-test after that frame, with a frame wanted,
/// the node it kept gets no focus on trust (a restore is never taken on
/// trust): the focus stays on none. The control: the same page measured in
/// that frame is shown, and its node takes the focus back.
#[test]
fn a_woken_page_gives_no_focus_to_a_node_it_does_not_show() {
    for laid_out in [false, true] {
        let (mut w, [first, ..]) = Window::fields();
        let reader = w.row(1, BUILD, Reads::Tick);
        w.frame();
        w.click(2.0, 2.0);
        assert_eq!(w.focused(), Some(first));
        w.show(1);
        assert_eq!(w.focused(), None, "it fell as its page slept");
        // The deck's next Build wakes the first page while it shows the
        // second; its Measure leaves the first out, unless `laid_out`.
        w.deck(|deck| {
            deck.blinks = true;
            deck.wrong = laid_out;
        });
        let deck = w.deck;
        w.phases
            .lease()
            .dirty(deck, LaneBits::from_bits(1 << BUILD));
        w.delta.reset();
        let _ = w.phases.frame(false, &mut w.delta);
        w.tick(1);
        assert!(w.phases.wants_frame(), "a write waits for {reader:?}");
        assert!(!w.asleep(first), "awake");
        let hidden = super::dispatch::hidden(&w.phases.tree, first);
        assert_eq!(hidden, !laid_out, "hidden, unless laid out");
        assert!(w.phases.tree.page_focus_waits(), "a restore waits");
        w.phases.rehover(std::time::Instant::now());
        let back = laid_out.then_some(first);
        assert_eq!(w.focused(), back, "laid out: {laid_out}");
    }
}

/// A page put to sleep and woken in one Build was never hidden: the focus
/// it keeps from a field the user left stays on nothing, in that frame and
/// at a later layout.
#[test]
fn a_page_that_never_hid_gives_no_focus() {
    let (mut w, [first, ..]) = Window::fields();
    w.click(2.0, 2.0);
    assert_eq!(w.focused(), Some(first));
    w.click(2.0, 250.0);
    assert_eq!(w.focused(), None, "the user left the field");
    w.deck(|deck| deck.blinks = true);
    let deck = w.deck;
    w.phases
        .lease()
        .dirty(deck, LaneBits::from_bits(1 << BUILD));
    w.frame();
    assert_eq!(w.focused(), None);
    w.phases.set_viewport(300, 300, 1.0);
    w.frame();
    assert_eq!(w.focused(), None, "nor at a later layout");
}

/// A shortcut node in a sleeping page hears no key, one mounted there
/// asleep and never laid out either; shown, it does. (One outside the pages
/// with no layout hears them: the key-route load's.) On either page, so its
/// page wakes before the other sleeps in one Build and after it; shown first
/// or not; mounted before the first frame, or into a page that already
/// sleeps. The table keeps the node's sleep beside its slot, and each of
/// these is a writer of it.
#[test]
fn a_sleeping_pages_shortcuts_are_silent() {
    for home in [0, 1] {
        for shown in [0, 1] {
            for late in [false, true] {
                let mut w = Window::new(2);
                w.write(|cells, marks| cells.shown[0].set(marks, shown));
                if late {
                    w.frame();
                }
                let spec = MountSpec {
                    flags: NodeFlags::HOTKEYS,
                    hotkeys_preempt: true,
                    ..PLAIN
                };
                let row = Row::new(w.st);
                let keys = w.mount(w.pages[home], spec, row);
                if late {
                    // Before any frame: a key at once.
                    w.key();
                    let heard = u32::from(shown == home);
                    assert_eq!(
                        w.body(keys).heard,
                        heard,
                        "on {home}, {shown} shown, mounted"
                    );
                }
                w.frame();
                let mut heard = w.body(keys).heard;
                for page in [shown, 1 - shown, shown] {
                    w.show(page);
                    w.key();
                    heard += u32::from(page == home);
                    assert_eq!(
                        w.body(keys).heard,
                        heard,
                        "on {home}, first {shown}, late {late}, now {page}"
                    );
                }
            }
        }
    }
}

/// A shortcut node that unmounts while its page sleeps leaves no sleep
/// behind: a new one mounted awake outside the pages hears keys at once,
/// and the debug check after each frame finds the kept bit right.
#[test]
fn a_sleeping_shortcut_node_unmounted_leaves_no_sleep_behind() {
    let mut w = Window::new(2);
    w.write(|cells, marks| cells.shown[0].set(marks, 1));
    let spec = MountSpec {
        flags: NodeFlags::HOTKEYS,
        hotkeys_preempt: true,
        ..PLAIN
    };
    let asleep = w.mount(w.pages[0], spec, Row::new(w.st));
    w.frame();
    assert!(w.asleep(asleep));
    w.phases.lease().unmount(asleep).expect("the shortcut node");
    w.frame();
    let root = w.phases.root();
    let awake = w.mount(root, spec, Row::new(w.st));
    w.frame();
    w.key();
    assert_eq!(w.body(awake).heard, 1, "the new one hears the key");
}

impl Window {
    /// One fresh press of a key.
    fn key(&mut self) {
        let mut pending = Pending::new();
        pending.push(Input::Key {
            key: crate::input::Key::Named(crate::input::NamedKey::Escape),
            code: None,
            pressed: true,
            repeat: false,
            modifiers: crate::input::Modifiers::NONE,
            text: crate::input::Text::EMPTY,
            command: None,
            stamp: super::dispatch_tests::stamp(),
        });
        self.phases
            .dispatch(&mut pending, std::time::Instant::now());
    }
}

/// A window under the model test: its rows by page (two pages of the outer
/// deck, the second of which is a deck of two), and a row outside the pages
/// whose Paint writes `late`. The outer deck hangs from a [`Shift`], so a
/// write of `tick` moves every page, the sleeping ones too. Its writes
/// inside a phase do not stop it.
struct Sim {
    w: Window,
    /// The parents rows are mounted under: page 0, and the inner pages.
    homes: [NodeId; 3],
    /// The outer deck and the inner one.
    decks: [NodeId; 2],
    writer: NodeId,
    rows: Vec<Option<(usize, NodeId)>>,
    /// By row, for a segment root: whether it slept at the last check, and
    /// `tick` when it last showed (where its deck was).
    roots: Vec<Option<(bool, u64)>>,
    /// Segment roots that showed again with their deck moved while they
    /// slept: how often the origin rows' check met the case it is for.
    woke_moved: u32,
    /// What the cells hold: the pages shown, `tick` and `late`.
    shown: [usize; 2],
    tick: u64,
    late: u64,
}

impl Sim {
    /// With `asks`, each deck asks the size of its page before it measures
    /// it.
    fn new(sleeps: bool, asks: bool) -> Self {
        let config = Config {
            strict_phase_writes: false,
            ..Config::default()
        };
        let mut w = Window::build(2, config, true);
        w.deck(|deck| {
            deck.sleeps = sleeps;
            deck.asks = asks;
        });
        let mut inner = Deck::new(w.st, 1);
        inner.sleeps = sleeps;
        inner.asks = asks;
        let inner = w.mount(w.pages[1], PLAIN, inner);
        let [a, b] = [(); 2].map(|()| w.mount(inner, PLAIN, Page));
        let homes = [w.pages[0], a, b];
        let root = w.phases.root();
        let writer = w.mount(root, PAINTS, Row::new(w.st));
        Self {
            homes,
            decks: [w.deck, inner],
            writer,
            w,
            rows: Vec::new(),
            roots: Vec::new(),
            woke_moved: 0,
            shown: [0; 2],
            tick: 0,
            late: 0,
        }
    }

    /// Whether home `home`'s rows show.
    const fn shows(&self, home: usize) -> bool {
        let [outer, inner] = self.shown;
        if home == 0 {
            outer == 0
        } else {
            outer == 1 && inner == home - 1
        }
    }

    fn step(&mut self, step: Step) {
        let w = &mut self.w;
        match step {
            Step::Tick(by) => {
                self.tick += by;
                w.tick(by);
            }
            Step::Late(by) => {
                self.late += by;
                w.write(|cells, m| cells.late.edit(m, |late| *late += by));
            }
            Step::Write(by) => {
                self.late += by;
                let mut lease = w.phases.lease();
                lease
                    .body_mut::<Row>(self.writer)
                    .expect("the writer")
                    .writes += by;
                lease.dirty(self.writer, LaneBits::from_bits(1 << PAINT));
            }
            Step::Show(deck, page) => {
                self.shown[deck] = page;
                w.write(|cells, m| cells.shown[deck].set(m, page));
            }
            Step::Bounce(deck) => {
                // Only a shown deck: a hidden one would close and open at
                // other times in the two windows.
                if deck == 0 || self.shown[0] == 1 {
                    let id = self.decks[deck];
                    let mut lease = w.phases.lease();
                    lease.body_mut::<Deck>(id).expect("a deck").closes = 1;
                    lease.dirty(id, LaneBits::from_bits((1 << BUILD) | (1 << MEASURE)));
                }
            }
            Step::Mount(home, lane, reads, asks, root) => {
                let mut row = Row::new(w.st).reading(lane, reads);
                row.asks = asks;
                let spec = if root { ROOTS } else { PAINTS };
                let id = w.mount(self.homes[home], spec, row);
                self.rows.push(Some((home, id)));
                // Seen asleep at mount, so a first show counts once its
                // deck has moved.
                self.roots.push(root.then_some((true, self.tick)));
            }
            Step::Unmount(at) => {
                let len = self.rows.len().max(1);
                if let Some((_, id)) = self.rows.get_mut(at % len).and_then(Option::take) {
                    w.phases.lease().unmount(id).expect("a row");
                }
            }
            Step::Dirty(at, lane) => {
                let len = self.rows.len().max(1);
                if let Some(&Some((_, id))) = self.rows.get(at % len) {
                    let lanes = LaneBits::from_bits(1 << lane);
                    w.phases.lease().dirty(id, lanes);
                }
            }
            Step::Resize(width, scale) => w.phases.set_viewport(width, 300, scale),
            Step::Semantics(on) => w.phases.set_semantics(on),
            Step::Full => {
                // A row asleep before and after it runs nothing in it.
                let rows: Vec<_> = self
                    .rows
                    .iter()
                    .flatten()
                    .map(|&(_, id)| (id, w.asleep(id)))
                    .collect();
                for &(id, _) in &rows {
                    w.ran(id);
                }
                w.delta.reset();
                w.phases.frame(true, &mut w.delta);
                for &(id, slept) in &rows {
                    let ran = w.ran(id);
                    if slept && w.asleep(id) {
                        assert_eq!(ran, NONE, "{id:?} sleeps through a full frame");
                    }
                }
            }
        }
    }

    /// Against `wakes`, the same window whose pages do not sleep: each row
    /// that shows has read the last values and sits where its twin does;
    /// each other one sleeps, has run nothing and draws nothing; in both,
    /// each segment root awake has its origin row where its layout puts
    /// it. How many sleep.
    fn check(&mut self, wakes: &Self, semantics: bool, case: &str) -> u32 {
        assert_eq!(stale_origins(&self.w.phases), [], "{case}: origin rows");
        assert_eq!(stale_origins(&wakes.w.phases), [], "{case}: twin's rows");
        let mut slept = 0;
        for (at, (row, twin)) in self.rows.iter().zip(&wakes.rows).enumerate() {
            let (Some((home, id)), Some((_, twin))) = (*row, *twin) else {
                continue;
            };
            let shows = self.shows(home);
            if let Some((asleep, tick)) = &mut self.roots[at] {
                if shows {
                    self.woke_moved += u32::from(*asleep && *tick != self.tick);
                    *tick = self.tick;
                }
                *asleep = !shows;
            }
            assert_eq!(self.w.asleep(id), !shows, "{case}");
            assert_eq!(self.w.draws(id), shows, "{case}");
            let ran = self.w.ran(id);
            if !shows {
                slept += 1;
                assert_eq!(ran, NONE, "{case}: {id:?} sleeps");
                continue;
            }
            let rect = |sim: &Self, id: NodeId| sim.w.phases.tree.rects[id.index() as usize];
            assert_eq!(rect(self, id), rect(wakes, twin), "{case}");
            let body = self.w.body(id);
            for lane in 0..6_u8 {
                let want = match body.reads[lane as usize] {
                    Reads::Tick => self.tick,
                    Reads::Half => (self.tick + self.late) / 2,
                    Reads::Late => self.late,
                    Reads::Nothing => continue,
                };
                if lane != SEMANTICS || semantics {
                    let saw = body.saw[lane as usize].get();
                    assert_eq!(saw, want, "{case}: {id:?} in lane {lane}");
                }
            }
            if body.asks {
                assert_eq!(body.given, wakes.w.body(twin).given, "{case}: {id:?}");
            }
        }
        slept
    }

    /// Every Paint shown is up to date. The Paints this runs are not a
    /// frame's: they are not counted.
    fn recheck(&mut self) {
        self.w.recheck();
        for &(_, id) in self.rows.iter().flatten() {
            self.w.ran(id);
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Tick(u64),
    Late(u64),
    /// The writer's next Paint adds to `late`.
    Write(u64),
    /// The outer deck (0) or the inner one shows a page.
    Show(usize, usize),
    /// A shown deck hides its page and shows it again in one layout.
    Bounce(usize),
    /// A row on a home: the lane it reads in, what, whether its Build
    /// reads its constraints, and whether it is a segment root.
    Mount(usize, u8, Reads, bool, bool),
    Unmount(usize),
    Dirty(usize, u8),
    /// The width and the scale.
    Resize(u32, f32),
    Semantics(bool),
    Full,
}

impl Step {
    /// A step drawn from `draw`, which gives a number below the one it is
    /// given.
    fn random(draw: &mut impl FnMut(u64) -> u64) -> Self {
        let index = draw(1 << 20) as usize;
        match draw(18) {
            0..=3 => Self::Tick(draw(3)),
            4 => Self::Late(draw(3)),
            5..=7 => Self::Show(draw(2) as usize, draw(2) as usize),
            8..=10 => Self::Mount(
                draw(3) as usize,
                draw(6) as u8,
                [Reads::Nothing, Reads::Tick, Reads::Half, Reads::Late][draw(4) as usize],
                draw(3) == 0,
                draw(4) == 0,
            ),
            11 => Self::Unmount(index),
            12 => Self::Dirty(index, draw(6) as u8),
            13 => Self::Resize(200 + 50 * draw(3) as u32, [1.0, 1.5, 2.0][draw(3) as usize]),
            14 => Self::Semantics(draw(2) == 0),
            15 => Self::Write(1 + draw(2)),
            16 => Self::Bounce(draw(2) as usize),
            _ => Self::Full,
        }
    }
}

/// Random edits to two windows, one whose hidden pages sleep and one whose
/// hidden pages do not: after each frame, what shows is the same, each row
/// shown has read the last values, a sleeping row has run nothing and holds
/// no record, and no sleeping node is in a work list (the core's own check).
/// Every few frames, every Paint shown is up to date.
#[test]
fn a_window_whose_pages_sleep_shows_what_one_whose_do_not_shows() {
    for seed in 1..=24_u64 {
        let mut rng = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut draw = move |below: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng >> 11) % below
        };
        let asks = seed % 2 == 0;
        let mut sims = [true, false].map(|sleeps| Sim::new(sleeps, asks));
        let (mut slept, mut semantics) = (0, false);
        for at in 0..240 {
            let mut wrote = false;
            for _ in 0..=draw(3) {
                let step = Step::random(&mut draw);
                match step {
                    Step::Semantics(on) => semantics = on,
                    Step::Write(_) => wrote = true,
                    _ => {}
                }
                for sim in &mut sims {
                    sim.step(step);
                }
                // Nothing else changes in the frame of a bounce.
                if matches!(step, Step::Bounce(_)) {
                    break;
                }
            }
            for sim in &mut sims {
                sim.w.frame();
                // A Paint's write reaches the readers whose pass is over in
                // the next frame.
                if wrote {
                    sim.w.frame();
                }
            }
            // A Build past a frame's cap waits for the next frame, so one
            // window may get there a frame after the other: a row that reads
            // its constraints, mounted in a page closed and opened in one
            // layout, builds before the close and after it where pages do
            // not sleep, so its Build under the constraints it is laid out in
            // waits a frame; where they sleep it slept through the first.
            // Both settle; the one whose pages sleep never takes more frames.
            let more = sims.each_mut().map(|sim| {
                let mut more = 0;
                while more < 4 && sim.w.phases.wants_frame() {
                    sim.w.frame();
                    more += 1;
                }
                more
            });
            assert!(
                more[0] <= more[1],
                "seed {seed}, frame {at}: frames to settle {more:?}"
            );
            let [sleeps, wakes] = &mut sims;
            slept += sleeps.check(wakes, semantics, &format!("seed {seed}, frame {at}"));
            if at % 8 == 7 {
                for sim in &mut sims {
                    sim.recheck();
                }
            }
        }
        assert!(slept > 100, "seed {seed}: {slept} rows slept");
        // 18 to 89 a seed when written: the rows' check met its case.
        let woke = sims[0].woke_moved;
        assert!(woke >= 8, "seed {seed}: {woke} roots woke after a move");
        for mut sim in sims {
            sim.recheck();
        }
    }
}

/// Shift its single child down by `tick` points so moving it puts the child
/// into `layout.paint_moved` without changing the child's size.
struct Shift(StateId<Cells>);

impl Body for Shift {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let _ = *rd.local(&rd.state(self.0).tick);
        if let Some(child) = cx.first_child() {
            let _ = cx.measure(child, cx.constraints());
        }
        cx.constraints().max
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let y = *rd.local(&rd.state(self.0).tick) as f32 * 10.0;
        if let Some(child) = cx.first_child() {
            cx.place(child, 0.0, y);
        }
    }
}

fn insert_cells(phases: &mut Phases) -> StateId<Cells> {
    phases.lease().insert_state(|cx| Cells {
        shown: [cx.local(0), cx.local(0)],
        tick: cx.local(0),
        half: cx.memo(half),
        late: cx.local(0),
    })
}

/// Two-pass deck: puts inactive children to sleep before waking the shown one
/// so `awake_high_water` stays at one page (C4).
struct TwoPassDeck {
    st: StateId<Cells>,
    show_both: bool,
}

impl Body for TwoPassDeck {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let shown = *rd.local(&rd.state(self.st).shown[0]);
        let children: Vec<_> = cx
            .nodes()
            .children(cx.node())
            .into_iter()
            .flatten()
            .collect();
        for (i, &child) in children.iter().enumerate() {
            let awake = self.show_both || i == shown;
            if !awake {
                cx.set_child_awake(child, false);
            }
        }
        for (i, &child) in children.iter().enumerate() {
            let awake = self.show_both || i == shown;
            if awake {
                cx.set_child_awake(child, true);
            }
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let shown = *rd.local(&rd.state(self.st).shown[0]);
        let children: Vec<_> =
            std::iter::successors(cx.first_child(), |&c| cx.next_sibling(c)).collect();
        for (i, &child) in children.iter().enumerate() {
            if self.show_both || i == shown {
                let _ = cx.measure(child, cx.constraints());
            }
        }
        cx.constraints().constrain(Size::new(100.0, 100.0))
    }
}

fn awake_capacities(phases: &Phases) -> [usize; 15] {
    let w = phases.tree.work.room();
    let p = phases.tree.paint.room();
    let l = &phases.layout;
    [
        w[0].1,
        w[1].1,
        w[2].1,
        w[3].1,
        w[4].1,
        w[5].1,
        w[7].1,
        p[0].1,
        p[1].1,
        p[2].1,
        p[3].1,
        l.touched.capacity(),
        l.resized.capacity(),
        l.moved.capacity(),
        l.paint_moved.capacity(),
    ]
}

fn step_frame(phases: &mut Phases, delta: &mut FrameDelta) {
    delta.reset();
    phases.frame(false, delta);
}

#[test]
fn config_shown_defaults_to_nodes_and_clamps_above_nodes() {
    let reduced = Config {
        nodes: 256,
        ..Config::default()
    };
    assert_eq!(reduced.shown, None);
    assert_eq!(reduced.shown_nodes(), 256);

    let clamped = Config {
        nodes: 64,
        ..Config::default().with_shown(256)
    };
    assert_eq!(clamped.shown, Some(256));
    assert_eq!(clamped.shown_nodes(), 64);

    let explicit = Config {
        nodes: 512,
        ..Config::default().with_shown(128)
    };
    assert_eq!(explicit.shown_nodes(), 128);
}

#[test]
fn a_sleeping_page_does_not_grow_frame_lists() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(128)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    let (deck, p0, p1) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        for _ in 0..95 {
            lease
                .mount(Some(p0), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
        (deck, p0, p1)
    };
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    phases.tree.check_awake();
    assert_eq!(phases.tree.paint.awake(), 98);

    // Switch to p1 (puts p0 to sleep), then mount 95 children into awake p1.
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    {
        let mut lease = phases.lease();
        for _ in 0..95 {
            lease
                .mount(Some(p1), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
    }
    step_frame(&mut phases, &mut delta);
    phases.tree.check_awake();

    // Switch back to p0 and back to p1: awake never exceeds 128.
    for target in [0, 1] {
        phases.lease().update(st, |c, m| c.shown[0].set(m, target));
        step_frame(&mut phases, &mut delta);
        phases.tree.check_awake();
    }
    let _ = (deck, p0);
    assert!(phases.tree.paint.awake_high_water() <= 128);
    assert_eq!(phases.walk.capacity(), 128);
    // `touched` (11) and `resized` (12) hold both outgoing (hidden) and
    // incoming (shown) pages during a switch frame: `(2 * 128).min(512) = 256`.
    // The other 13 awake lists stay strictly at `128`.
    for (i, cap) in awake_capacities(&phases).into_iter().enumerate() {
        let want = if i == 11 || i == 12 { 256 } else { 128 };
        assert_eq!(cap, want, "awake list {i} grew to {cap} (want {want})");
    }
    // Kept lists stay at `config.nodes` (512).
    assert_eq!(phases.tree.work.room()[6].1, 512, "Work::check");
    assert_eq!(phases.tree.paint.room()[4].1, 512, "Painter::removed_rows");
}

#[test]
fn mounting_under_a_sleeping_node_counts_zero_awake() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    let p1 = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let _p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease.mount(Some(deck), At::End, PLAIN, Page).unwrap()
    };
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    let awake_before = phases.tree.paint.awake();
    let high_before = phases.tree.paint.awake_high_water();
    {
        let mut lease = phases.lease();
        for _ in 0..100 {
            lease
                .mount(Some(p1), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
    }
    assert_eq!(phases.tree.paint.awake(), awake_before);
    assert_eq!(phases.tree.paint.awake_high_water(), high_before);
    phases.tree.check_awake();
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.tree.paint.awake(), awake_before);
    assert_eq!(phases.tree.paint.awake_high_water(), high_before);
    phases.tree.check_awake();
    assert_eq!(phases.walk.capacity(), 64);
}

#[test]
fn moving_an_ancestor_of_a_sleeping_page_walks_nothing_asleep() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    let p1 = {
        let mut lease = phases.lease();
        let root = lease.root();
        let shift = lease.mount(Some(root), At::End, PLAIN, Shift(st)).unwrap();
        let deck = lease
            .mount(
                Some(shift),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let _p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease.mount(Some(deck), At::End, PLAIN, Page).unwrap()
    };
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    {
        let mut lease = phases.lease();
        for _ in 0..400 {
            lease
                .mount(Some(p1), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
    }
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.walk.capacity(), 64);
    let walked_before = phases.tree.paint.stats().move_walked;

    // Move `deck` (ancestor of sleeping `p1` whose 400 leaves set `paints`).
    phases.lease().update(st, |c, m| c.tick.set(m, 1));
    step_frame(&mut phases, &mut delta);
    let walked = phases.tree.paint.stats().move_walked - walked_before;
    assert!(walked < 16, "move walked {walked} nodes into sleeping page");
    assert_eq!(phases.walk.capacity(), 64, "Phases::walk grew past shown");
    phases.tree.check_awake();
}

#[test]
fn unmounting_a_mixed_awake_and_sleeping_subtree_keeps_awake_exact() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    let (deck, p1) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        for _ in 0..10 {
            lease
                .mount(Some(p0), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
        (deck, p1)
    };
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    {
        let mut lease = phases.lease();
        for _ in 0..20 {
            lease
                .mount(Some(p1), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
    }
    // root + deck + p0 + 10 awake leaves = 13 (p1 and its 20 leaves sleep).
    assert_eq!(phases.tree.paint.awake(), 13);
    phases.tree.check_awake();
    phases.lease().unmount(deck).unwrap();
    // Only the root remains awake.
    assert_eq!(phases.tree.paint.awake(), 1);
    phases.tree.check_awake();
}

#[test]
fn unmounting_a_whole_sleeping_page_keeps_awake_and_room_kept() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    let p1 = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let _p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease.mount(Some(deck), At::End, PLAIN, Page).unwrap()
    };
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    let awake_before = phases.tree.paint.awake();
    {
        let mut lease = phases.lease();
        for _ in 0..400 {
            lease
                .mount(Some(p1), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
    }
    step_frame(&mut phases, &mut delta);
    phases.lease().unmount(p1).unwrap();
    assert_eq!(phases.tree.paint.awake(), awake_before);
    assert_eq!(
        phases.tree.paint.room()[4].1,
        512,
        "removed_rows stayed kept"
    );
    assert_eq!(phases.walk.capacity(), 64);
    phases.tree.check_awake();
}

#[test]
fn waking_past_shown_grows_frame_lists_in_its_frame() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    let (deck, p1) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        for _ in 0..50 {
            lease
                .mount(Some(p0), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
        (deck, p1)
    };
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    // Mount 50 leaves under sleeping p1, settle `mounted`.
    {
        let mut lease = phases.lease();
        for _ in 0..50 {
            lease
                .mount(Some(p1), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
    }
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.walk.capacity(), 64);
    assert_eq!(phases.tree.paint.awake(), 53);

    // Wake p1 alongside p0 with zero mounts in this frame.
    phases
        .tree
        .body_mut::<TwoPassDeck>(deck)
        .expect("deck")
        .show_both = true;
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.tree.paint.awake(), 104);
    assert!(
        phases.walk.capacity() >= 104,
        "walk: {}",
        phases.walk.capacity()
    );
    for (i, cap) in awake_capacities(&phases).into_iter().enumerate() {
        assert!(cap >= 104, "awake list {i} did not grow: {cap}");
    }
    phases.tree.check_awake();
}

/// Every frame list the awake count sizes: [`awake_capacities`], then the
/// Props order and the moves' walk.
fn frame_capacities(phases: &Phases) -> Vec<usize> {
    let mut all = awake_capacities(phases).to_vec();
    all.push(phases.queue.room().1);
    all.push(phases.walk.capacity());
    all
}

/// What one reserve of `want` entries gives a list of capacity `had`: the
/// list as it was when it holds them already, else the larger of `want`
/// and twice `had` (std's growth). A list a frame grew by pushing past it,
/// a doubling at a time, ends at `had` times a power of two instead.
fn one_reserve(had: usize, want: usize) -> usize {
    if had >= want { had } else { want.max(2 * had) }
}

#[test]
fn the_first_wake_past_shown_reserves_each_frame_list_once() {
    let config = Config {
        nodes: 2048,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    let (deck, p1) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        for _ in 0..50 {
            lease
                .mount(Some(p0), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
        (deck, p1)
    };
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    // A page far past `shown`, mounted asleep: no frame has listed it.
    {
        let mut lease = phases.lease();
        for _ in 0..1000 {
            lease
                .mount(Some(p1), At::End, PAINTS, Row::new(st))
                .unwrap();
        }
    }
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.tree.paint.awake(), 53);
    let had = frame_capacities(&phases);

    // Its first wake, beside the page that was shown.
    phases
        .tree
        .body_mut::<TwoPassDeck>(deck)
        .expect("deck")
        .show_both = true;
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.tree.paint.awake(), 1054);
    let awake = phases.tree.paint.awake_high_water() as usize;
    let slots = phases.tree.table.slots() as usize;
    let switch = (2 * awake).min(slots);
    let props = crate::paint::props_asks(awake);
    // [`awake_capacities`]'s order: the Work lists, the Painter's, then
    // Layout's touched, resized, moved and paint_moved; then the Props
    // order and the walk.
    let want = [
        awake, awake, awake, awake, awake, awake, awake, awake, awake, awake, awake, switch,
        switch, awake, awake, props, awake,
    ];
    let got = frame_capacities(&phases);
    let grown: Vec<String> = had
        .iter()
        .zip(&want)
        .zip(&got)
        .enumerate()
        .filter(|&(_, ((&had, &want), &got))| got != one_reserve(had, want))
        .map(|(i, ((had, want), got))| format!("list {i}: {had} grew to {got}, not to {want}"))
        .collect();
    assert!(
        grown.is_empty(),
        "frame lists not grown by one reserve: {grown:#?}"
    );
    let _ = p1;
    phases.tree.check_awake();
}

#[test]
fn an_awake_count_past_the_table_reserves_no_more_than_its_slots() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    step_frame(&mut phases, &mut delta);
    let slots = phases.tree.table.slots() as usize;
    // A miscount no path makes today: the room it asks for stays within
    // the table, which bounds what can be awake.
    if phases.tree.paint.note_awake_added(100_000) {
        phases.tree.work.awake_grew = true;
    }
    phases.fit_room();
    phases.tree.paint.note_awake_removed(100_000);
    for (i, cap) in frame_capacities(&phases).into_iter().enumerate() {
        assert!(
            cap <= slots.max(128),
            "frame list {i} reserved {cap} for a table of {slots} slots"
        );
    }
}

struct MultiQuad {
    count: usize,
}

impl Body for MultiQuad {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(20.0, 10.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for _ in 0..self.count {
            cx.fill_rect([0.0, 0.0, 5.0, 5.0], kui_records::Paint::slot(1));
        }
    }
}

fn step_full_frame(phases: &mut Phases, delta: &mut FrameDelta) {
    delta.reset();
    phases.frame(true, delta);
}

#[test]
fn a_sleeping_page_returns_its_paint_chunks_and_reuses_them() {
    use kui_records::KindId;
    let reserve = crate::node::RecordReserve::NONE.records(KindId::Quad, 8);
    let mut spec = PAINTS;
    spec.reserve = reserve;
    let mut phases = Phases::new(Config::default(), || {}, Page);
    phases.set_viewport(400, 300, 1.0);
    let st = insert_cells(&mut phases);
    let (p0, p1, p0_leaves) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let mut p0_leaves = Vec::with_capacity(100);
        for _ in 0..100 {
            p0_leaves.push(
                lease
                    .mount(Some(p0), At::End, spec, MultiQuad { count: 8 })
                    .unwrap(),
            );
        }
        (p0, p1, p0_leaves)
    };
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    step_frame(&mut phases, &mut delta);
    // 100 * 32 blocks (25 blocks rounded to class 5) = 3,200 <= 4,096: 1 page.
    let pages_0 = phases.tree.paint.stats().pages;
    let chunks_0 = phases.tree.paint.stats().chunks;
    assert_eq!(pages_0, 1, "page 0 fits in one 64 KiB store page");
    assert!(p0_leaves.iter().all(|&id| phases.tree.paint.has_chunk(id)));

    // Switch to p1 (p0 sleeps first, returning all 100 chunks to free lists),
    // then mount 100 identical leaves on awake p1. Without chunk reuse,
    // 200 * 32 = 6,400 blocks would open a second 64 KiB store page.
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert!(p0_leaves.iter().all(|&id| !phases.tree.paint.has_chunk(id)));
    {
        let mut lease = phases.lease();
        for _ in 0..100 {
            lease
                .mount(Some(p1), At::End, spec, MultiQuad { count: 8 })
                .unwrap();
        }
    }
    step_frame(&mut phases, &mut delta);
    assert_eq!(
        phases.tree.paint.stats().pages,
        pages_0,
        "page 1 reused page 0's freed store chunks"
    );
    assert_eq!(
        phases.tree.paint.stats().chunks,
        chunks_0,
        "only the awake page holds chunks"
    );

    // Warm switches back and forth keep one page and steady live chunks.
    for target in [0, 1, 0, 1] {
        phases.lease().update(st, |c, m| c.shown[0].set(m, target));
        step_frame(&mut phases, &mut delta);
        assert_eq!(phases.tree.paint.stats().pages, pages_0);
        assert_eq!(phases.tree.paint.stats().chunks, chunks_0);
    }
    let _ = (p0, p1);
}

#[test]
fn a_sleeping_node_gets_no_chunk_on_mount_or_set_reserve() {
    use kui_records::KindId;
    let small = crate::node::RecordReserve::NONE.records(KindId::Quad, 1);
    let big = crate::node::RecordReserve::NONE.records(KindId::Quad, 8);
    let mut phases = Phases::new(Config::default(), || {}, Page);
    phases.set_viewport(400, 300, 1.0);
    let st = insert_cells(&mut phases);
    let p1 = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let _p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease.mount(Some(deck), At::End, PLAIN, Page).unwrap()
    };
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    step_frame(&mut phases, &mut delta);
    let chunks_before = phases.tree.paint.stats().chunks;
    let mut small_spec = PAINTS;
    small_spec.reserve = small;
    let child = {
        let mut lease = phases.lease();
        lease
            .mount(Some(p1), At::End, small_spec, MultiQuad { count: 1 })
            .unwrap()
    };
    phases.tree.set_reserve(child, big).unwrap();
    assert_eq!(
        phases.tree.paint.stats().chunks,
        chunks_before,
        "mounting and reserving under a sleeping node took a chunk"
    );
    assert!(!phases.tree.paint.has_chunk(child));
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.tree.paint.stats().chunks, chunks_before);
    assert!(!phases.tree.paint.has_chunk(child));
}

#[test]
fn sleep_after_full_publish_frees_kept_runs_chunk() {
    let mut phases = Phases::new(Config::default(), || {}, Page);
    phases.set_viewport(400, 300, 1.0);
    let st = insert_cells(&mut phases);
    let leaf = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let _p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease
            .mount(Some(p0), At::End, PAINTS, MultiQuad { count: 1 })
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    step_full_frame(&mut phases, &mut delta);
    let chunks_shown = phases.tree.paint.stats().chunks;
    assert!(chunks_shown >= 2, "record chunk + kept runs chunk");
    assert!(phases.tree.paint.has_chunk(leaf));

    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert!(!phases.tree.paint.has_chunk(leaf));
    assert_eq!(
        phases.tree.paint.stats().chunks,
        chunks_shown - 2,
        "both record chunk and kept runs chunk freed on sleep"
    );

    phases.lease().update(st, |c, m| c.shown[0].set(m, 0));
    step_full_frame(&mut phases, &mut delta);
    assert!(phases.tree.paint.has_chunk(leaf));
    assert_eq!(phases.tree.paint.stats().chunks, chunks_shown);
}

#[test]
fn waking_a_reserved_node_restores_its_reserve_without_moving() {
    use kui_records::KindId;
    let big = crate::node::RecordReserve::NONE.records(KindId::Quad, 8);
    let mut phases = Phases::new(Config::default(), || {}, Page);
    phases.set_viewport(400, 300, 1.0);
    let st = insert_cells(&mut phases);
    let mut big_spec = PAINTS;
    big_spec.reserve = big;
    let leaf = {
        let mut lease = phases.lease();
        let root = lease.root();
        let deck = lease
            .mount(
                Some(root),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let _p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease
            .mount(Some(p0), At::End, big_spec, MultiQuad { count: 1 })
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    step_frame(&mut phases, &mut delta);
    // Sleep then wake drawing only 1 quad (smaller than the 8-quad reserve).
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    phases.lease().update(st, |c, m| c.shown[0].set(m, 0));
    step_frame(&mut phases, &mut delta);
    let moves_before = phases.tree.paint.stats().chunk_moves;
    // Growing up to the declared reserve must not move its chunk.
    phases
        .lease()
        .body_mut::<MultiQuad>(leaf)
        .expect("leaf")
        .count = 8;
    phases.lease().update(st, |c, m| c.tick.set(m, 1));
    dirty(&mut phases.tree.table, &mut phases.tree.work, leaf, PAINT);
    step_frame(&mut phases, &mut delta);
    assert_eq!(
        phases.tree.paint.stats().chunk_moves,
        moves_before,
        "waking restored reserve class so drawing up to reserve did not move"
    );
}

/// The awake segment roots whose origin row, with no write queued, does
/// not hold what their layout gives now.
fn stale_origins(phases: &Phases) -> Vec<NodeId> {
    let tree = &phases.tree;
    (0..tree.table.slots())
        .filter_map(|index| tree.table.id_at(index))
        .filter(|&id| {
            tree.table.node(id).is_some_and(|node| {
                node.flags().contains(NodeFlags::ORIGIN) && !node.lanes().contains(sleep::ASLEEP)
            }) && tree
                .paint
                .origin_differs(id, &tree.table, &tree.rects, phases.layout.scale)
        })
        .collect()
}

/// A segment root in a sleeping page, whose ancestor moved while it slept,
/// has its origin row written again when the page wakes. The move's walk
/// steps over the sleeping page, and the wake's Place lists no move for a
/// root whose own offset is unchanged, so the wake itself queues the row:
/// without it the page draws where it was before the move.
#[test]
fn a_root_in_a_sleeping_page_is_drawn_where_its_moved_ancestor_put_it() {
    let mut phases = Phases::new(Config::default(), || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    let (deck, inner) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let shift = lease.mount(Some(root), At::End, PLAIN, Shift(st)).unwrap();
        let deck = lease
            .mount(
                Some(shift),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease
            .mount(Some(p0), At::End, PAINTS, Row::new(st))
            .unwrap();
        let p1 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        lease
            .mount(Some(p1), At::End, PAINTS, Row::new(st))
            .unwrap();
        let inner = lease.mount(Some(p1), At::End, ROOTS, Row::new(st)).unwrap();
        (deck, inner)
    };
    let row = phases.origin_row(inner).expect("a segment root");
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let written = |delta: &FrameDelta| -> Vec<[f32; 2]> {
        delta
            .rows()
            .iter()
            .filter(|write| write.id == row)
            .map(|write| write.row.affine[2])
            .collect()
    };
    // Shown: under the page's first row (as tall as the window: the rows
    // are laid out tight), the deck at the top.
    step_frame(&mut phases, &mut delta);
    let y = phases.tree.rects[inner.index() as usize][1];
    assert_eq!(y, 600.0);
    assert_eq!(written(&delta), [[0.0, y]]);
    // Hidden, then the deck moves down by 10 while its page sleeps.
    phases.lease().update(st, |c, m| c.shown[0].set(m, 0));
    step_frame(&mut phases, &mut delta);
    assert!(Tree::asleep(&phases.tree.table, inner));
    phases.lease().update(st, |c, m| c.tick.set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert_eq!(phases.tree.rects[deck.index() as usize][1], 10.0);
    assert!(Tree::asleep(&phases.tree.table, inner));
    // Shown again: its row moves with the deck.
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert!(!Tree::asleep(&phases.tree.table, inner));
    assert_eq!(written(&delta), [[0.0, y + 10.0]], "the woken root's row");
    assert_eq!(stale_origins(&phases), []);
    // Hidden and shown again with nothing moved: no write.
    for shown in [0, 1] {
        phases.lease().update(st, |c, m| c.shown[0].set(m, shown));
        step_frame(&mut phases, &mut delta);
        assert_eq!(written(&delta), [] as [[f32; 2]; 0]);
    }
    assert_eq!(stale_origins(&phases), []);
}

/// A sleeping page that is itself a segment root, with a root inside it:
/// after a move above it, its wake writes its own row alone, as the inner
/// root's row is relative to the page's and holds the same value.
#[test]
fn a_sleeping_root_page_writes_its_own_row_alone_when_it_wakes() {
    let mut phases = Phases::new(Config::default(), || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    let (p1, inner) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let shift = lease.mount(Some(root), At::End, PLAIN, Shift(st)).unwrap();
        let deck = lease
            .mount(
                Some(shift),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        let _p0 = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
        let p1 = lease.mount(Some(deck), At::End, ROOTS, Page).unwrap();
        lease
            .mount(Some(p1), At::End, PAINTS, Row::new(st))
            .unwrap();
        let inner = lease.mount(Some(p1), At::End, ROOTS, Row::new(st)).unwrap();
        (p1, inner)
    };
    let rows = [p1, inner].map(|id| phases.origin_row(id).expect("a segment root"));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let written = |delta: &FrameDelta| -> Vec<(usize, [f32; 2])> {
        delta
            .rows()
            .iter()
            .filter_map(|write| {
                let at = rows.iter().position(|&row| row == write.id)?;
                Some((at, write.row.affine[2]))
            })
            .collect()
    };
    step_frame(&mut phases, &mut delta);
    let y = phases.tree.rects[inner.index() as usize][1];
    assert_eq!(y, 600.0);
    phases.lease().update(st, |c, m| c.shown[0].set(m, 0));
    step_frame(&mut phases, &mut delta);
    phases.lease().update(st, |c, m| c.tick.set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert!(Tree::asleep(&phases.tree.table, p1));
    assert_eq!(written(&delta), []);
    phases.lease().update(st, |c, m| c.shown[0].set(m, 1));
    step_frame(&mut phases, &mut delta);
    assert_eq!(
        written(&delta),
        [(0, [0.0, 10.0])],
        "the page's row moves; the inner root's, relative to it, does not"
    );
    assert_eq!(stale_origins(&phases), []);
}

/// Switching between two pages of segment roots, each put to sleep before
/// the other wakes and moved while it slept, queues each woken root's row
/// within the room the origins list has from the first switch: it grows
/// no further.
#[test]
fn switching_pages_of_roots_grows_no_origin_list() {
    let config = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let mut phases = Phases::new(config, || {}, Page);
    phases.set_viewport(800, 600, 1.0);
    let st = insert_cells(&mut phases);
    {
        let mut lease = phases.lease();
        let root = lease.root();
        let shift = lease.mount(Some(root), At::End, PLAIN, Shift(st)).unwrap();
        let deck = lease
            .mount(
                Some(shift),
                At::End,
                PLAIN,
                TwoPassDeck {
                    st,
                    show_both: false,
                },
            )
            .unwrap();
        for _ in 0..2 {
            let page = lease.mount(Some(deck), At::End, PLAIN, Page).unwrap();
            for _ in 0..48 {
                lease
                    .mount(Some(page), At::End, ROOTS, Row::new(st))
                    .unwrap();
            }
        }
    }
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    step_frame(&mut phases, &mut delta);
    let mut room = None;
    for (at, tick) in (1..=6).enumerate() {
        // Each page moves while it sleeps, so each wake writes its rows.
        phases.lease().update(st, |c, m| {
            c.shown[0].set(m, 1 - at % 2);
            c.tick.set(m, tick);
        });
        step_frame(&mut phases, &mut delta);
        assert_eq!(stale_origins(&phases), []);
        let origins = phases.tree.paint.room()[2].1;
        assert!(origins >= 48, "room for one page's roots: {origins}");
        assert_eq!(*room.get_or_insert(origins), origins, "switch {at}");
    }
}
