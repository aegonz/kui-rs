use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use kui_records::DeltaCapacity;

use super::lane::Lane;
use super::*;
use crate::cells::{Latest, LatestTx, Local};
use crate::inbox::{Closed, InboxTx, Never};
use crate::latest_map::LatestMap;
use crate::node::SegmentSpec;

crate::state! {
    /// The cells the probes read: locals, and one-window `Latest`s.
    struct Cells {
        locals: Box<[Local<u64>]>,
        latest: Box<[Latest<u64>]>,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Src {
    L(usize),
    C(usize),
    /// A local's edit count.
    R(usize),
}

/// A node that reads `reads[lane]` in each lane, counts its runs, keeps
/// what it saw, and in lane `write.0` sets local `write.1` to one more than
/// the sum it read. Measure takes `&self`, so the counts are cells.
#[derive(Default)]
struct Probe {
    st: Option<StateId<Cells>>,
    reads: [Vec<Src>; 6],
    runs: [Cell<u32>; 6],
    seen: [RefCell<Vec<u64>>; 6],
    write: Option<(u8, usize)>,
}

impl Probe {
    fn reading(st: StateId<Cells>, lane: u8, reads: &[Src]) -> Self {
        let mut probe = Self {
            st: Some(st),
            ..Self::default()
        };
        probe.reads[lane as usize] = reads.to_vec();
        probe
    }

    fn writing(mut self, lane: u8, local: usize) -> Self {
        self.write = Some((lane, local));
        self
    }

    fn read<L: Lane>(&self, rd: &Rd<'_, L>) -> u64 {
        let lane = L::BIT as usize;
        self.runs[lane].set(self.runs[lane].get() + 1);
        let mut seen = self.seen[lane].borrow_mut();
        seen.clear();
        let Some(st) = self.st.filter(|_| !self.reads[lane].is_empty()) else {
            return 1;
        };
        let cells = rd.state(st);
        for &src in &self.reads[lane] {
            let value = match src {
                Src::L(k) => *rd.local(&cells.locals[k]),
                Src::C(k) => rd.latest(&cells.latest[k]),
                Src::R(k) => u64::from(rd.revision(&cells.locals[k])),
            };
            seen.push(value);
        }
        seen.iter().sum::<u64>() + 1
    }

    /// What its last run in `lane` saw.
    fn saw(&self, lane: u8) -> Vec<u64> {
        self.seen[lane as usize].borrow().clone()
    }

    /// The write this lane makes, if any.
    fn write(&self, lane: u8) -> Option<usize> {
        self.write.filter(|w| w.0 == lane).map(|w| w.1)
    }
}

fn set_local(k: usize, value: u64) -> impl FnOnce(&mut Cells, &mut Marks) + Send + 'static {
    move |cells, marks| {
        cells.locals[k].set(marks, value);
    }
}

impl Body for Probe {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let value = self.read(rd);
        if let (Some(k), Some(st)) = (self.write(BUILD), self.st) {
            cx.update(st, set_local(k, value));
        }
    }
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let value = self.read(rd);
        if let (Some(k), Some(st)) = (self.write(MEASURE), self.st) {
            cx.update(st, set_local(k, value));
        }
        cx.stack()
    }
    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let value = self.read(rd);
        if let (Some(k), Some(st)) = (self.write(PLACE), self.st) {
            cx.update(st, set_local(k, value));
        }
    }
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let value = self.read(rd);
        if let (Some(k), Some(st)) = (self.write(PAINT), self.st) {
            cx.update(st, set_local(k, value));
        }
    }
    fn props(&mut self, rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {
        self.read(rd);
    }
    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, _cx: &mut SemanticsCx) {
        self.read(rd);
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Cells>,
    tx: Vec<LatestTx<u64>>,
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

impl Window {
    fn new(config: Config, locals: usize, cells: usize) -> Self {
        let mut phases = Phases::new(config, || {}, ());
        let changes = phases.changes().clone();
        let (latest, tx): (Vec<_>, Vec<_>) =
            (0..cells).map(|_| Latest::new(&changes, 0_u64)).unzip();
        let st = phases.lease().insert_state(|cx| Cells {
            locals: (0..locals).map(|_| cx.local(0)).collect(),
            latest: latest.into_boxed_slice(),
        });
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
            tx,
        };
        window.frame();
        window
    }

    fn frame(&mut self) -> Frame {
        let frame = self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        frame
    }

    /// Mount `body` under the root with `spec` and run its first frame.
    fn mount(&mut self, spec: MountSpec, body: impl Body) -> NodeId {
        let root = self.phases.root();
        let node = self
            .phases
            .lease()
            .mount(Some(root), At::End, spec, body)
            .expect("a mount");
        self.frame();
        node
    }

    /// Mount `probe` under the root with a segment: it runs every lane,
    /// Paint included, and only a node with a segment is painted.
    fn probe(&mut self, probe: Probe) -> NodeId {
        self.mount(painting(1), probe)
    }

    fn body(&mut self, node: NodeId) -> &Probe {
        self.phases.tree.body(node).expect("a probe")
    }

    fn runs(&mut self, node: NodeId) -> [u32; 6] {
        self.body(node).runs.each_ref().map(Cell::get)
    }

    fn set(&mut self, k: usize, value: u64) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |cells, marks| cells.locals[k].set(marks, value));
    }

    fn edge_writes(&self) -> u64 {
        self.phases.visits().edge_writes()
    }
}

/// A node of `kind` with a segment: Paint runs only on such a node.
fn painting(kind: u16) -> MountSpec {
    MountSpec::new(NodeKind::new(kind)).segment(SegmentSpec::default())
}

fn config() -> Config {
    Config {
        cells: 64,
        nodes: 64,
        rows: 64,
        ..Config::default()
    }
}

#[test]
fn a_change_reruns_its_readers_in_their_lanes_alone() {
    let mut w = Window::new(config(), 2, 2);
    let st = w.st;
    let paint = w.probe(Probe::reading(st, PAINT, &[Src::C(0), Src::L(1)]));
    let build = w.probe(Probe::reading(st, BUILD, &[Src::L(1)]));
    let other = w.probe(Probe::reading(st, PROPS, &[Src::C(1)]));
    let (p, b, o) = (w.runs(paint), w.runs(build), w.runs(other));
    w.tx[0].store(7);
    w.frame();
    assert_eq!(w.runs(paint)[PAINT as usize], p[PAINT as usize] + 1);
    assert_eq!(w.body(paint).saw(PAINT), [7, 0]);
    assert_eq!(
        (w.runs(build), w.runs(other)),
        (b, o),
        "no other reader ran"
    );
    w.set(1, 3);
    w.frame();
    assert_eq!(w.runs(build)[BUILD as usize], b[BUILD as usize] + 1);
    assert_eq!(w.runs(paint)[PAINT as usize], p[PAINT as usize] + 2);
    assert_eq!(w.runs(other), o);
    assert!(!w.phases.wants_frame());
    w.phases.check_edges().unwrap();
}

/// A Place write of a local only Paint reads re-runs Paint in the same
/// frame, which then reads the written value. The probes record nothing,
/// so the frame shows nothing: shown is a delta that changes something.
#[test]
fn a_place_write_reruns_paint_in_the_same_frame() {
    let mut w = Window::new(config(), 1, 1);
    let st = w.st;
    let writer = w.probe(Probe::reading(st, PLACE, &[Src::C(0)]).writing(PLACE, 0));
    let reader = w.probe(Probe::reading(st, PAINT, &[Src::L(0)]));
    let before = w.runs(reader)[PAINT as usize];
    w.tx[0].store(41);
    let frame = w.frame();
    assert_eq!(w.runs(writer)[PLACE as usize], 2);
    assert_eq!(w.runs(reader)[PAINT as usize], before + 1, "same frame");
    assert_eq!(w.body(reader).saw(PAINT), [42]);
    assert_eq!(
        frame,
        Frame {
            shown: false,
            deferred: 0
        }
    );
}

/// A Paint write of a local Measure reads: Measure already ran, so the
/// mark waits for the next frame.
fn deferred(strict: bool) {
    let mut w = Window::new(
        Config {
            strict_phase_writes: strict,
            ..config()
        },
        1,
        1,
    );
    let st = w.st;
    let writer = w.probe(Probe::reading(st, PAINT, &[Src::C(0)]).writing(PAINT, 0));
    let reader = w.probe(Probe::reading(st, MEASURE, &[Src::L(0)]));
    let before = w.runs(reader)[MEASURE as usize];
    w.tx[0].store(9);
    let frame = w.frame();
    assert_eq!(w.runs(writer)[PAINT as usize], 2);
    assert_eq!(frame.deferred, 1);
    assert_eq!(w.runs(reader)[MEASURE as usize], before, "not this frame");
    assert!(w.phases.wants_frame());
    assert_eq!(w.phases.pending_class(), DemandClass::Structural);
    assert_eq!(w.frame().deferred, 0);
    assert_eq!(w.runs(reader)[MEASURE as usize], before + 1);
    assert_eq!(w.body(reader).saw(MEASURE), [10]);
}

#[test]
fn a_write_into_a_lane_already_run_is_deferred_when_not_strict() {
    deferred(false);
}

#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "a Paint write marked Measure of")
)]
fn a_strict_window_stops_a_debug_build_at_a_deferred_write() {
    deferred(true);
}

/// Re-running a reader whose reads are unchanged writes no edge; one
/// whose read order alternates writes edges every run (the control).
#[test]
fn an_unchanged_read_set_writes_no_edge() {
    let mut w = Window::new(config(), 2, 1);
    let st = w.st;
    let steady = w.probe(Probe::reading(
        st,
        PAINT,
        &[Src::C(0), Src::L(0), Src::C(0)],
    ));
    let print = w.phases.edge_fingerprint();
    let writes = w.edge_writes();
    for k in 1..50 {
        w.tx[0].store(k);
        w.frame();
    }
    assert_eq!(w.runs(steady)[PAINT as usize], 50);
    assert_eq!(w.edge_writes(), writes, "steady: no edge written");
    assert_eq!(w.phases.edge_fingerprint(), print);
    // The control: the same two reads in alternating order.
    let alternating = w.probe(Probe::reading(st, PAINT, &[Src::C(0), Src::L(1)]));
    let writes = w.edge_writes();
    for k in 50..60 {
        let mut lease = w.phases.lease();
        lease.body_mut::<Probe>(alternating).unwrap().reads[PAINT as usize].reverse();
        w.tx[0].store(k);
        w.frame();
    }
    assert_eq!(
        w.edge_writes() - writes,
        10 * 4,
        "two removed, two added a run"
    );
    w.phases.check_edges().unwrap();
}

/// A reader of 10,000 locals whose first read toggles between two: each
/// run removes and re-adds its whole list once, and an unchanged run
/// writes nothing. (The count does not time the removal; each one goes
/// through its entry's back pointer.)
#[test]
fn a_toggling_first_read_rewrites_its_list_once() {
    const READS: usize = 10_000;
    let mut w = Window::new(config(), READS + 2, 0);
    let st = w.st;
    let reads: Vec<Src> = std::iter::once(Src::L(0))
        .chain((2..=READS).map(Src::L))
        .collect();
    let writes = w.edge_writes();
    let reader = w.probe(Probe::reading(st, PAINT, &reads));
    assert_eq!(w.edge_writes() - writes, READS as u64);
    for toggle in 1..=4 {
        let writes = w.edge_writes();
        let mut lease = w.phases.lease();
        lease.body_mut::<Probe>(reader).unwrap().reads[PAINT as usize][0] = Src::L(toggle % 2);
        lease.dirty(reader, LaneBits::from_bits(1 << PAINT));
        w.frame();
        assert_eq!(
            w.edge_writes() - writes,
            2 * READS as u64,
            "toggle {toggle}"
        );
    }
    let writes = w.edge_writes();
    w.phases
        .lease()
        .dirty(reader, LaneBits::from_bits(1 << PAINT));
    w.frame();
    assert_eq!(w.edge_writes(), writes);
    w.phases.check_edges().unwrap();
}

crate::state! {
    /// A memo over one `Latest`.
    struct Over {
        cell: Latest<u64>,
        memo: Memo<u64>,
    }
}

fn over_cell(rd: &Rd<'_, lane::Memo>, st: StateId<Over>) -> u64 {
    rd.latest(&rd.state(st).cell)
}

/// A Props reader of a memo.
struct MemoProps(Memo<u64>);

impl Body for MemoProps {
    fn props(&mut self, rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {
        let _ = rd.memo(&self.0);
    }
}

#[test]
fn each_demand_class_is_named_by_its_lowest_reader() {
    let mut w = Window::new(config(), 1, 7);
    let st = w.st;
    let overlay = MountSpec {
        flags: NodeFlags::OVERLAY,
        ..painting(2)
    };
    w.probe(Probe::reading(st, BUILD, &[Src::C(0)]));
    w.probe(Probe::reading(st, PAINT, &[Src::C(1)]));
    w.probe(Probe::reading(st, PROPS, &[Src::C(2), Src::L(0)]));
    w.mount(overlay, Probe::reading(st, PAINT, &[Src::C(3)]));
    w.probe(Probe::reading(st, SEMANTICS, &[Src::C(4)]));
    w.mount(overlay, Probe::reading(st, PROPS, &[Src::C(5), Src::C(1)]));
    assert_eq!(w.phases.pending_class(), DemandClass::None, "nothing waits");
    for (cell, class) in [
        (0, DemandClass::Structural),
        (1, DemandClass::Paint),
        (2, DemandClass::Props),
        (3, DemandClass::Overlay),
        (4, DemandClass::None),
        (5, DemandClass::Overlay),
    ] {
        w.tx[cell].store(1);
        assert_eq!(w.phases.pending_class(), class, "cell {cell}");
        w.frame();
        assert_eq!(w.phases.pending_class(), DemandClass::None);
    }
    w.tx[3].store(2);
    w.tx[2].store(2);
    assert_eq!(
        w.phases.pending_class(),
        DemandClass::Props,
        "the higher class"
    );
    w.frame();
    w.set(0, 5);
    assert_eq!(
        w.phases.pending_class(),
        DemandClass::Props,
        "a lease's mark"
    );
    w.frame();
    // Through a memo: its source takes the class of the memo's readers.
    let cell = w.phases.lease().state(st).unwrap().latest[6].clone();
    let over = w.phases.lease().insert_state(|cx| Over {
        cell,
        memo: cx.memo(over_cell),
    });
    let memo = w.phases.lease().state(over).unwrap().memo;
    w.mount(MountSpec::new(NodeKind::new(1)), MemoProps(memo));
    w.tx[6].store(1);
    assert_eq!(
        w.phases.pending_class(),
        DemandClass::Props,
        "through a memo"
    );
}

/// The overlay flag is fixed at mount: clearing it through `set_flags`
/// keeps it, and the node's reads stay in the overlay class.
#[test]
fn a_cleared_overlay_flag_is_kept_with_its_reads_class() {
    let mut w = Window::new(config(), 0, 1);
    let st = w.st;
    let overlay = MountSpec {
        flags: NodeFlags::OVERLAY,
        ..painting(2)
    };
    let node = w.mount(overlay, Probe::reading(st, PAINT, &[Src::C(0)]));
    w.tx[0].store(1);
    assert_eq!(w.phases.pending_class(), DemandClass::Overlay);
    w.frame();
    let old = w.phases.lease().set_flags(node, NodeFlags::KEYS).unwrap();
    assert!(old.contains(NodeFlags::OVERLAY));
    let flags = w.phases.tree.table.node(node).unwrap().flags();
    assert!(flags.contains(NodeFlags::OVERLAY | NodeFlags::KEYS));
    w.tx[0].store(2);
    assert_eq!(w.phases.pending_class(), DemandClass::Overlay);
}

/// A node mounted under an overlay segment is in the overlay band too, for
/// its demand class as for its layer.
#[test]
fn a_node_under_an_overlay_segment_reads_in_the_overlay_class() {
    let mut w = Window::new(config(), 0, 1);
    let st = w.st;
    let overlay = MountSpec::new(NodeKind::new(2)).segment(SegmentSpec {
        overlay: true,
        root: false,
    });
    let parent = w.mount(overlay, Probe::reading(st, BUILD, &[]));
    let child = w
        .phases
        .lease()
        .mount(
            Some(parent),
            At::End,
            painting(1),
            Probe::reading(st, PAINT, &[Src::C(0)]),
        )
        .unwrap();
    w.frame();
    let flags = w.phases.tree.table.node(child).unwrap().flags();
    assert!(flags.contains(NodeFlags::OVERLAY));
    assert!(
        !flags.contains(NodeFlags::ORIGIN),
        "an inheritor is no root"
    );
    w.tx[0].store(1);
    assert_eq!(w.phases.pending_class(), DemandClass::Overlay);
}

/// The source ids past a change set whose capacity rounds up: cell ids run
/// to the capacity, locals start past it, and an inbox made last is owned.
#[test]
fn a_cell_count_off_the_word_size_keeps_cells_and_locals_apart() {
    let mut phases = Phases::new(
        Config {
            cells: 100,
            ..config()
        },
        || {},
        (),
    );
    let changes = phases.changes().clone();
    let cells: Vec<_> = (0..101).map(|_| Latest::new(&changes, 0_u64)).collect();
    let st = phases.lease().insert_state(|cx| cx.local(0_u64));
    let local = phases.lease().state(st).unwrap().src();
    assert!(
        cells
            .iter()
            .all(|(cell, _)| cell.id().index() != local as usize)
    );
    assert!(local as usize >= changes.capacity());
    let (inbox, _tx) = Inbox::<u64>::new(&changes, 8, Never);
    phases.lease().own_inbox(inbox, st, |_, _, _| {});
}

/// An inbox's class gathers every ingest's lanes, and counts a first mark
/// that repeats the previous inbox's last one.
#[test]
fn an_inbox_class_gathers_its_ingests_and_a_repeated_mark() {
    let mut w = Window::new(config(), 2, 0);
    let st = w.st;
    let (a, a_tx) = Inbox::new(w.phases.changes(), 8, Never);
    let (b, b_tx) = Inbox::new(w.phases.changes(), 8, Never);
    let mut lease = w.phases.lease();
    lease.own_inbox(
        a,
        st,
        |cells: &mut Cells, marks: &mut Marks, event: &mut u64| {
            cells.locals[0].set(marks, *event);
        },
    );
    // Even events set the Props reader's local, odd ones the Paint
    // reader's.
    lease.own_inbox(
        b,
        st,
        |cells: &mut Cells, marks: &mut Marks, event: &mut u64| {
            cells.locals[usize::from(event.is_multiple_of(2))].set(marks, *event);
        },
    );
    w.probe(Probe::reading(st, PAINT, &[Src::L(0)]));
    w.probe(Probe::reading(st, PROPS, &[Src::L(1)]));
    b_tx.push(2).unwrap();
    w.frame();
    b_tx.push(4).unwrap();
    assert_eq!(w.phases.pending_class(), DemandClass::Props);
    w.frame();
    // A then B mark local 0 in one ingest: B's mark is the repeat.
    a_tx.push(7).unwrap();
    b_tx.push(9).unwrap();
    w.frame();
    b_tx.push(6).unwrap();
    assert_eq!(w.phases.pending_class(), DemandClass::Paint, "the repeat");
    // B's last ingest marked only the Props local; Paint stays.
    w.frame();
    b_tx.push(8).unwrap();
    assert_eq!(w.phases.pending_class(), DemandClass::Paint, "gathered");
}

/// A burst of events on one local walks its readers once per frame.
#[test]
fn a_burst_on_one_local_walks_its_readers_once() {
    let mut w = Window::new(
        Config {
            ingest: Budget::events(256),
            ..config()
        },
        2,
        0,
    );
    let st = w.st;
    let (inbox, tx) = Inbox::new(w.phases.changes(), 256, Never);
    w.phases
        .lease()
        .own_inbox(inbox, st, |cells, marks, event: &mut (usize, u64)| {
            cells.locals[event.0].set(marks, event.1);
        });
    for _ in 0..31 {
        w.probe(Probe::reading(st, PAINT, &[Src::L(0), Src::L(1)]));
    }
    let walked = |w: &Window| w.phases.visits().edges_walked();
    let before = walked(&w);
    for event in 1..=200 {
        tx.push((0, event)).unwrap();
    }
    w.frame();
    assert_eq!(walked(&w) - before, 31, "one walk of 31 readers");
    // The control: two sources walk twice.
    let before = walked(&w);
    for event in 1..=200 {
        tx.push((event as usize % 2, 1_000 + event)).unwrap();
    }
    w.frame();
    assert_eq!(walked(&w) - before, 62, "two walks of 31 readers");
}

/// An inbox the budget did not reach keeps its class while its events
/// wait.
#[test]
fn a_starved_inbox_keeps_its_class() {
    let mut w = Window::new(
        Config {
            ingest: Budget::events(1),
            ..config()
        },
        2,
        0,
    );
    let st = w.st;
    let mut txs = Vec::new();
    for k in 0..2 {
        let (inbox, tx) = Inbox::new(w.phases.changes(), 8, Never);
        let apply: fn(&mut Cells, &mut Marks, &mut u64) = if k == 0 {
            |cells, marks, event| {
                cells.locals[0].set(marks, *event);
            }
        } else {
            |cells, marks, event| {
                cells.locals[1].set(marks, *event);
            }
        };
        w.phases.lease().own_inbox(inbox, st, apply);
        txs.push(tx);
    }
    w.probe(Probe::reading(st, PAINT, &[Src::L(0), Src::L(1)]));
    // Learn both classes.
    for (k, tx) in txs.iter().enumerate() {
        tx.push(k as u64 + 1).unwrap();
        w.frame();
    }
    assert_eq!(w.phases.pending_class(), DemandClass::None);
    txs[0].push(10).unwrap();
    txs[1].push(20).unwrap();
    assert_eq!(w.phases.pending_class(), DemandClass::Paint);
    w.frame();
    assert_eq!(
        w.phases.pending_class(),
        DemandClass::Paint,
        "the second inbox's event still waits"
    );
}

/// A node that unmounts itself in Build leaves no edge and no work.
#[test]
fn a_node_that_unmounts_itself_in_build_leaves_nothing() {
    struct Leaver {
        st: StateId<Cells>,
    }
    impl Body for Leaver {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let _ = rd.local(&rd.state(self.st).locals[0]);
            let node = cx.node();
            cx.unmount(node, |_| {}).unwrap();
        }
    }
    let mut w = Window::new(config(), 1, 0);
    let st = w.st;
    let node = w.mount(MountSpec::new(NodeKind::new(1)), Leaver { st });
    assert!(!w.phases.nodes().contains(node));
    assert_eq!(w.phases.check_edges(), Ok(()));
    assert!(!w.phases.wants_frame());
    w.set(0, 1);
    w.frame();
    assert!(!w.phases.wants_frame());
}

#[test]
#[should_panic(expected = "all in use: raise Config::cells")]
fn a_full_change_set_names_its_setting() {
    let phases = Phases::new(config(), || {}, ());
    let _cells: Vec<_> = (0..65)
        .map(|_| Latest::new(phases.changes(), 0_u8))
        .collect();
}

/// A state of one local holding `value`.
fn one_local(w: &mut Window, value: u64) -> (StateId<Cells>, u32) {
    let st = w.phases.lease().insert_state(|cx| Cells {
        locals: Box::new([cx.local(value)]),
        latest: Box::default(),
    });
    let src = w.phases.lease().state(st).expect("inserted").locals[0].src();
    (st, src)
}

/// A local's id is freed with its state, and its edges with it (F-370):
/// the next local to take the id wakes no old reader, here one that
/// stopped reading it without running.
#[test]
fn a_reused_source_id_runs_no_old_reader() {
    let mut w = Window::new(config(), 0, 0);
    let (old, freed) = one_local(&mut w, 1);
    let reader = w.probe(Probe::reading(old, PAINT, &[Src::L(0)]));
    let runs = w.runs(reader);
    // The reader stops reading it without running, then the state goes.
    let mut lease = w.phases.lease();
    lease.body_mut::<Probe>(reader).unwrap().reads[PAINT as usize].clear();
    assert!(lease.remove_state(old));
    assert_eq!(w.phases.reads(reader, PAINT).count(), 0, "its edge went");
    w.phases.check_edges().unwrap();
    let (new, taken) = one_local(&mut w, 2);
    assert_eq!(taken, freed, "the id is reused");
    w.phases
        .lease()
        .update(new, |cells, marks| cells.locals[0].set(marks, 3));
    assert_eq!(w.phases.pending_class(), DemandClass::None, "no reader");
    w.frame();
    assert_eq!(w.runs(reader), runs, "no spurious run");
    w.phases.check_edges().unwrap();
}

/// A state removed in the lease that unmounts its reader: the unmount
/// took the reader's edges, and the removal clears the freed id's summary
/// (F-370), so the first write to a later local that takes the id is
/// classed by its new reader alone (Paint, not the old reader's Measure).
#[test]
fn a_freed_id_starts_with_no_summary() {
    let mut w = Window::new(config(), 0, 0);
    let (old, freed) = one_local(&mut w, 1);
    let old_reader = w.probe(Probe::reading(old, MEASURE, &[Src::L(0)]));
    let mut lease = w.phases.lease();
    lease.unmount(old_reader).unwrap();
    assert!(lease.remove_state(old));
    w.frame();
    w.phases.check_edges().unwrap();
    let (new, taken) = one_local(&mut w, 2);
    assert_eq!(taken, freed, "the id is reused");
    let reader = w.probe(Probe::reading(new, PAINT, &[Src::L(0)]));
    let runs = w.runs(reader);
    let walked = w.phases.visits().edges_walked();
    w.phases
        .lease()
        .update(new, |cells, marks| cells.locals[0].set(marks, 3));
    assert_eq!(w.phases.pending_class(), DemandClass::Paint);
    w.frame();
    assert_eq!(w.phases.visits().edges_walked() - walked, 1, "its reader's");
    let mut expected = runs;
    expected[PAINT as usize] += 1;
    assert_eq!(w.runs(reader), expected, "the new reader's Paint alone");
    w.phases.check_edges().unwrap();
}

/// A reader left mounted on a removed state's local (what
/// `Lease::remove_state`'s callers should avoid) loses that edge with
/// the removal (F-370): a write to a later local that takes the id wakes
/// it no more, so it does not run to read the removed state.
#[test]
fn a_reader_left_on_a_removed_state_is_not_woken_by_its_reused_id() {
    let mut w = Window::new(config(), 0, 0);
    let (old, freed) = one_local(&mut w, 1);
    let reader = w.probe(Probe::reading(old, PAINT, &[Src::L(0)]));
    let runs = w.runs(reader);
    assert!(w.phases.lease().remove_state(old));
    assert_eq!(w.phases.reads(reader, PAINT).count(), 0, "its edge went");
    w.phases.check_edges().unwrap();
    w.frame();
    let (new, taken) = one_local(&mut w, 2);
    assert_eq!(taken, freed, "the id is reused");
    w.phases
        .lease()
        .update(new, |cells, marks| cells.locals[0].set(marks, 3));
    w.frame();
    assert_eq!(w.runs(reader), runs, "not woken");
    w.phases.check_edges().unwrap();
}

/// A Paint that reads a state it does not own through [`Rd::try_state`],
/// and keeps what it saw.
struct Tries {
    of: StateId<Cells>,
    mine: StateId<Cells>,
    saw: Vec<Option<u64>>,
}

impl Body for Tries {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let _ = rd.local(&rd.state(self.mine).locals[0]);
        let seen = rd.try_state(self.of).map(|s| *rd.local(&s.locals[0]));
        self.saw.push(seen);
    }
}

/// [`Rd::try_state`] gives a live state, whose cells then wake the reader as
/// any read's do; a removed one is `None`, with no panic, and so is one
/// whose slot another state of the type has taken. The removal itself runs
/// no reader.
#[test]
fn a_removed_state_tries_as_none() {
    let mut w = Window::new(config(), 1, 0);
    let (of, _) = one_local(&mut w, 7);
    let (mine, saw) = (w.st, Vec::new());
    let reader = w.mount(painting(1), Tries { of, mine, saw });
    let saw = |w: &Window| w.phases.tree.body::<Tries>(reader).unwrap().saw.clone();
    assert_eq!(saw(&w), [Some(7)]);
    w.phases
        .lease()
        .update(of, |cells, marks| cells.locals[0].set(marks, 8));
    w.frame();
    assert_eq!(saw(&w), [Some(7), Some(8)], "its cell wakes the reader");
    assert!(w.phases.lease().remove_state(of));
    w.frame();
    assert_eq!(saw(&w).len(), 2, "its removal does not");
    w.set(0, 1);
    w.frame();
    assert_eq!(saw(&w)[2], None, "removed");
    let (next, _) = one_local(&mut w, 9);
    assert_eq!(next.key().index(), of.key().index(), "the slot is reused");
    w.set(0, 2);
    w.frame();
    assert_eq!(saw(&w)[3], None, "and does not name the next state");
    w.phases.check_edges().unwrap();
}

/// A state put in a removed one's slot, its local taking the removed
/// local's source id, has an erased id of its own: an id kept past the
/// removal does not name the state that took its place.
#[test]
fn a_removed_states_erased_id_does_not_name_its_successor() {
    let mut w = Window::new(config(), 0, 0);
    let (old, freed) = one_local(&mut w, 1);
    let kept = old.erased();
    assert_eq!(kept, ErasedStateId::from(old));
    assert!(w.phases.lease().remove_state(old));
    w.frame();
    let (new, taken) = one_local(&mut w, 2);
    assert_eq!(taken, freed, "the source id is reused");
    assert_eq!(new.key().index(), old.key().index(), "and the slot");
    assert_ne!(new.erased(), kept, "but not the state's id");
    let mut ids = HashSet::from([kept]);
    assert!(
        !ids.insert(ErasedStateId::from(old)),
        "hashed as the same id"
    );
    assert!(ids.insert(new.erased()), "and the successor's as another");
}

/// A reader of a local's edit count subscribes as a reader of its value
/// does: the same edge (one, when a reader reads both), so the same edits
/// re-run both, and none else. It
/// sees the count rise on an edit that leaves the value as it was; a `set`
/// to an equal value is no edit.
#[test]
fn a_reader_of_an_edit_count_subscribes_as_a_reader_of_its_value_does() {
    let mut w = Window::new(config(), 2, 0);
    let st = w.st;
    let count = w.probe(Probe::reading(st, BUILD, &[Src::R(0)]));
    let value = w.probe(Probe::reading(st, BUILD, &[Src::L(0)]));
    let both = w.probe(Probe::reading(st, BUILD, &[Src::L(0), Src::R(0)]));
    let edges = |w: &Window, node| w.phases.reads(node, BUILD).collect::<Vec<_>>();
    assert_eq!(edges(&w, count), edges(&w, value), "one edge");
    assert_eq!(edges(&w, both), edges(&w, value), "both reads, one edge");
    assert_eq!(edges(&w, count).len(), 1);
    let runs = |w: &mut Window| [count, value, both].map(|node| w.runs(node)[BUILD as usize]);
    let before = runs(&mut w);
    let [at] = w.body(count).saw(BUILD)[..] else {
        panic!("one read");
    };
    w.set(0, 0);
    w.set(1, 5);
    w.frame();
    assert_eq!(runs(&mut w), before, "an equal set, and another local");
    w.phases
        .lease()
        .update(st, |cells, marks| cells.locals[0].edit(marks, |_| ()));
    w.frame();
    assert_eq!(
        runs(&mut w),
        before.map(|n| n + 1),
        "an edit runs all three"
    );
    assert_eq!(w.body(count).saw(BUILD), [at + 1], "one more");
    w.phases.check_edges().unwrap();
}

/// Reads a removed state's locals around a kept state's local, in Paint:
/// `gone`'s `around.0`, `kept`'s 0, `gone`'s `around.1`, while
/// `reads_gone` holds.
struct Between {
    gone: StateId<Cells>,
    kept: StateId<Cells>,
    around: (usize, usize),
    reads_gone: bool,
    paints: u32,
}

impl Body for Between {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let kept = &rd.state(self.kept).locals[0];
        if self.reads_gone {
            let gone = rd.state(self.gone);
            let _ = rd.local(&gone.locals[self.around.0]);
            let _ = rd.local(kept);
            let _ = rd.local(&gone.locals[self.around.1]);
        } else {
            let _ = rd.local(kept);
        }
    }
}

/// A reader whose Paint read a removed state's locals `around` a kept
/// local (see [`Between`]) keeps that one read alone after the removal,
/// its reverse entry's back pointer moved with it, so the kept local's
/// change still wakes it (the positive control), and the removed ids,
/// taken again, do not.
fn closes_up(around: (usize, usize)) {
    let mut w = Window::new(config(), 1, 0);
    let gone = w.phases.lease().insert_state(|cx| Cells {
        locals: Box::new([cx.local(1), cx.local(2)]),
        latest: Box::default(),
    });
    let kept = w.st;
    let body = Between {
        gone,
        kept,
        around,
        reads_gone: true,
        paints: 0,
    };
    let reader = w.mount(painting(1), body);
    assert_eq!(w.phases.reads(reader, PAINT).count(), 3);
    let kept_src = w.phases.lease().state(kept).unwrap().locals[0].src();
    let mut lease = w.phases.lease();
    lease.body_mut::<Between>(reader).unwrap().reads_gone = false;
    assert!(lease.remove_state(gone));
    assert_eq!(
        w.phases.reads(reader, PAINT).collect::<Vec<_>>(),
        [kept_src],
        "the kept read alone"
    );
    w.phases.check_edges().unwrap();
    let paints = |w: &mut Window| w.phases.tree.body::<Between>(reader).unwrap().paints;
    let before = paints(&mut w);
    w.set(0, 7);
    w.frame();
    assert_eq!(paints(&mut w), before + 1, "the kept local still wakes it");
    let taken = w.phases.lease().insert_state(|cx| Cells {
        locals: Box::new([cx.local(3), cx.local(4)]),
        latest: Box::default(),
    });
    w.phases.lease().update(taken, |cells, marks| {
        cells.locals[0].set(marks, 5);
        cells.locals[1].set(marks, 6);
    });
    w.frame();
    assert_eq!(paints(&mut w), before + 1, "the freed ids do not");
    w.phases.check_edges().unwrap();
}

/// Freeing a source closes up each live reader's list over the entry it
/// named (F-370): two freed sources around a kept read.
#[test]
fn a_freed_source_closes_up_its_readers_lists() {
    closes_up((0, 1));
}

/// One freed source read twice around a kept read: closing the list up
/// over the first entry moves the second, whose reverse entry, later in
/// the same source's list, is read afresh at its new place.
#[test]
fn a_freed_source_read_twice_closes_up_both_entries() {
    closes_up((0, 0));
}

/// An inbox a state owns is drained by the frame's ingest into the state,
/// within the window's budget; what is left waits for the next frame.
#[test]
fn an_owned_inbox_is_ingested_within_the_budget() {
    let mut w = Window::new(
        Config {
            ingest: Budget::events(2),
            ..config()
        },
        1,
        0,
    );
    let st = w.st;
    let (inbox, tx) = Inbox::new(w.phases.changes(), 8, Never);
    w.phases
        .lease()
        .own_inbox(inbox, st, |cells, marks, event: &mut u64| {
            cells.locals[0].set(marks, *event);
        });
    assert_eq!(w.phases.pending_class(), DemandClass::None);
    let reader = w.probe(Probe::reading(st, PAINT, &[Src::L(0)]));
    for event in 1..=5 {
        tx.push(event).unwrap();
    }
    assert_eq!(
        w.phases.pending_class(),
        DemandClass::Structural,
        "an inbox's class is unknown before its first ingest"
    );
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [2]);
    assert_eq!(w.phases.pending_class(), DemandClass::Paint, "learned");
    w.frame();
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [5]);
    assert_eq!(w.phases.pending_class(), DemandClass::None);
}

/// A latest map a state owns is drained by the frame's ingest into the
/// state, its dirty keys only and each with its latest value, within the
/// window's budget, which it shares with the inboxes; removing the state
/// closes it.
#[test]
fn an_owned_latest_map_is_ingested_within_the_budget() {
    let mut w = Window::new(
        Config {
            ingest: Budget::events(2),
            ..config()
        },
        3,
        0,
    );
    let st = w.st;
    let (map, tx) = LatestMap::<u8, u64>::new(w.phases.changes(), 3, 0);
    w.phases
        .lease()
        .own_latest_map(map, st, |cells, marks, key, value| {
            cells.locals[usize::from(key)].set(marks, value);
        });
    let (inbox, inbox_tx) = Inbox::new(w.phases.changes(), 8, Never);
    w.phases
        .lease()
        .own_inbox(inbox, st, |cells, marks, event: &mut u64| {
            cells.locals[0].set(marks, *event);
        });
    let reader = w.probe(Probe::reading(
        st,
        PAINT,
        &[Src::L(0), Src::L(1), Src::L(2)],
    ));
    assert_eq!(w.phases.pending_class(), DemandClass::None);
    // Three keys under a budget of two: two this frame, the third (with
    // the value written meanwhile) the next.
    tx.set(0, 5).unwrap();
    tx.set(1, 6).unwrap();
    tx.set(2, 7).unwrap();
    tx.set(0, 8).unwrap();
    assert_eq!(w.phases.pending_class(), DemandClass::Structural);
    w.frame();
    assert_eq!(
        w.body(reader).saw(PAINT),
        [8, 6, 0],
        "latest wins, two keys"
    );
    assert_eq!(
        w.phases.pending_class(),
        DemandClass::Paint,
        "one key waits"
    );
    tx.set(2, 9).unwrap();
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [8, 6, 9], "its newer value");
    assert_eq!(w.phases.pending_class(), DemandClass::None);
    // The map and the inbox share the budget: the map's key and one event
    // this frame, the other event the next.
    tx.set(1, 10).unwrap();
    inbox_tx.push(11).unwrap();
    inbox_tx.push(12).unwrap();
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [11, 10, 9]);
    assert_eq!(w.phases.pending_class(), DemandClass::Paint);
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [12, 10, 9]);
    assert_eq!(w.phases.pending_class(), DemandClass::None);
    assert!(w.phases.lease().remove_state(st));
    assert_eq!(tx.set(0, 1), Err(Closed(1)), "closed with its state");
}

/// A covered window's ingest ([`Phases::ingest`]): every owned inbox and
/// latest map drained whole, past the window's budget, and the readers of
/// what changed marked, with no lane run; the next frame shows it all. An
/// inbox the drain did not report (its producer's mark not yet landed) is
/// drained too, and so is what a frame cut short by the budget left.
#[test]
fn a_covered_ingest_drains_every_inbox_and_map_whole_and_runs_no_lane() {
    let mut w = Window::new(
        Config {
            ingest: Budget::events(2),
            ..config()
        },
        3,
        1,
    );
    let st = w.st;
    let (map, map_tx) = LatestMap::<u8, u64>::new(w.phases.changes(), 2, 0);
    w.phases
        .lease()
        .own_latest_map(map, st, |cells, marks, key, value| {
            cells.locals[usize::from(key)].set(marks, value);
        });
    let (inbox, inbox_tx) = Inbox::new(w.phases.changes(), 64, Never);
    w.phases
        .lease()
        .own_inbox(inbox, st, |cells, marks, event: &mut u64| {
            cells.locals[2].edit(marks, |sum| *sum += *event);
        });
    let reader = w.probe(Probe::reading(
        st,
        PAINT,
        &[Src::L(0), Src::L(1), Src::L(2), Src::C(0)],
    ));
    let before = w.runs(reader);
    for event in 1..=40 {
        inbox_tx.push(event).unwrap();
    }
    map_tx.set(0, 7).unwrap();
    map_tx.set(1, 8).unwrap();
    w.tx[0].store(9);
    assert_eq!(
        w.phases.ingest(),
        42,
        "40 events and 2 keys, past a budget of 2"
    );
    assert_eq!(w.runs(reader), before, "no lane ran");
    assert!(w.phases.wants_frame(), "the reader is owed");
    assert!(!w.phases.changes().is_changed(), "everything taken");
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [7, 8, 820, 9]);
    assert!(!w.phases.wants_frame());
    // Nothing waiting: nothing applied, nothing owed.
    assert_eq!(w.phases.ingest(), 0);
    assert!(!w.phases.wants_frame());
    // An inbox whose bit the drain does not see is drained all the same.
    inbox_tx.push(5).unwrap();
    w.phases.changes().take(|_| {});
    assert_eq!(w.phases.ingest(), 1);
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [7, 8, 825, 9]);
    // A frame the budget cut short leaves the rest at the inbox's UI end,
    // and a newer push waits in its producers' buffer: the ingest applies
    // both (a window covered after such a frame).
    for event in 1..=10 {
        inbox_tx.push(event).unwrap();
    }
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [7, 8, 828, 9], "two of ten");
    inbox_tx.push(600).unwrap();
    assert_eq!(w.phases.ingest(), 9, "the eight left and the newer push");
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [7, 8, 1480, 9]);
}

/// Slot reuse through two windows' phases: a cell made for two windows, read in
/// each through its own handle; the second window's subscription ends
/// with its state, its drain releases the slot, and it subscribes again.
#[test]
fn a_second_window_subscribes_reads_and_subscribes_again() {
    crate::state! {
        struct Held {
            price: Latest<u64>,
        }
    }
    struct Reader {
        st: StateId<Held>,
        seen: u64,
    }
    impl Body for Reader {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
            self.seen = rd.latest(&rd.state(self.st).price);
        }
    }
    let (mut a, mut b) = (Window::new(config(), 0, 0), Window::new(config(), 0, 0));
    let (price, mut tx) = Latest::with_windows(a.phases.changes(), 2, 1_u64);
    let in_b = price.subscribe(b.phases.changes()).unwrap();
    let held_a = a.phases.lease().insert_state(|_| Held { price });
    let held_b = b.phases.lease().insert_state(|_| Held { price: in_b });
    let reader_a = a.mount(
        painting(1),
        Reader {
            st: held_a,
            seen: 0,
        },
    );
    let reader_b = b.mount(
        painting(1),
        Reader {
            st: held_b,
            seen: 0,
        },
    );
    tx.store(5);
    a.frame();
    b.frame();
    let seen = |w: &mut Window, node| w.phases.tree.body::<Reader>(node).unwrap().seen;
    assert_eq!((seen(&mut a, reader_a), seen(&mut b, reader_b)), (5, 5));
    // B lets go: the reader goes first, then the state holding the handle.
    b.phases.lease().unmount(reader_b).unwrap();
    assert!(b.phases.lease().remove_state(held_b));
    b.frame();
    let held = a.phases.lease().state(held_a).unwrap().price.clone();
    let again = held.subscribe(b.phases.changes()).unwrap();
    let held_b = b.phases.lease().insert_state(|_| Held { price: again });
    let reader_b = b.mount(
        painting(1),
        Reader {
            st: held_b,
            seen: 0,
        },
    );
    tx.store(6);
    b.frame();
    assert_eq!(seen(&mut b, reader_b), 6);
}

/// An event setting local `.0` to `.1`.
fn set_event(cells: &mut Cells, marks: &mut Marks, event: &mut (usize, u64)) {
    cells.locals[event.0].set(marks, event.1);
}

/// The values of the window's state's locals.
fn locals(w: &mut Window) -> Vec<u64> {
    let st = w.st;
    let lease = w.phases.lease();
    let cells = lease.state(st).expect("the window's state");
    cells.locals.iter().map(|local| *local.value()).collect()
}

/// Removing a state drops its inboxes (F-151): a producer gets its event
/// back, and the inbox's id is free at once and read as a cell's once a
/// cell takes it. Another state's inbox, and a new inbox in the freed
/// slot, are ingested as before.
#[test]
fn removing_a_state_closes_its_inboxes_and_frees_their_ids() {
    let mut w = Window::new(config(), 1, 0);
    let st = w.st;
    let changes = w.phases.changes().clone();
    let (kept, kept_tx) = Inbox::new(&changes, 8, Never);
    let (owned, owned_tx) = Inbox::new(&changes, 8, Never);
    let freed = owned.id();
    let mut lease = w.phases.lease();
    let gone = lease.insert_state(|cx| Cells {
        locals: Box::new([cx.local(0)]),
        latest: Box::default(),
    });
    lease.own_inbox(owned, gone, set_event);
    lease.own_inbox(kept, st, set_event);
    let reader = w.probe(Probe::reading(st, PAINT, &[Src::L(0)]));
    owned_tx.push((0, 1)).unwrap();
    let mut lease = w.phases.lease();
    assert!(lease.remove_state(gone));
    assert!(!lease.remove_state(gone), "removed once");
    assert_eq!(owned_tx.push((0, 2)), Err(Closed((0, 2))));
    // The next cell made takes the freed id, and is read as a cell.
    let (cell, mut cell_tx) = Latest::new(&changes, 0_u64);
    assert_eq!(cell.id(), freed, "the id is free at once");
    let holder = w.phases.lease().insert_state(|_| Cells {
        locals: Box::default(),
        latest: Box::new([cell]),
    });
    let cell_reader = w.probe(Probe::reading(holder, PAINT, &[Src::C(0)]));
    cell_tx.store(5);
    kept_tx.push((0, 7)).unwrap();
    w.frame();
    assert_eq!(w.body(cell_reader).saw(PAINT), [5]);
    assert_eq!(w.body(reader).saw(PAINT), [7]);
    // A new inbox takes the empty slot.
    let (again, again_tx) = Inbox::new(&changes, 8, Never);
    w.phases.lease().own_inbox(again, st, set_event);
    again_tx.push((0, 9)).unwrap();
    w.frame();
    assert_eq!(w.body(reader).saw(PAINT), [9]);
    assert!(!w.phases.wants_frame());
}

/// What the feeder's last push got, once it dropped.
type Pushed = std::sync::Arc<std::sync::Mutex<Option<Result<(), Closed<u64>>>>>;

/// A state that feeds its own inbox: its drop pushes once more, as a feed
/// thread it joined there would, and keeps what the push got.
struct Feeder {
    tx: InboxTx<u64>,
    pushed: Pushed,
}

impl Drop for Feeder {
    fn drop(&mut self) {
        *self.pushed.lock().unwrap() = Some(self.tx.push(1));
    }
}

/// Removing a state closes its inboxes before the state drops (F-151): a
/// feed thread its drop joins gets its pushes back instead of waiting on
/// a full inbox.
#[test]
fn a_removed_states_inboxes_close_before_it_drops() {
    let mut w = Window::new(config(), 0, 0);
    let (inbox, tx) = Inbox::new(w.phases.changes(), 8, Never);
    let pushed = std::sync::Arc::default();
    let mut lease = w.phases.lease();
    let feeder = lease.insert_state(|_| Feeder {
        tx,
        pushed: std::sync::Arc::clone(&pushed),
    });
    lease.own_inbox(inbox, feeder, |_: &mut Feeder, _, _: &mut u64| {});
    assert!(lease.remove_state(feeder));
    assert_eq!(*pushed.lock().unwrap(), Some(Err(Closed(1))));
}

/// An inbox given to a removed state would never close: refused.
#[test]
#[should_panic(expected = "which was removed")]
fn an_inbox_for_a_removed_state_is_refused() {
    let mut w = Window::new(config(), 0, 0);
    let (inbox, _tx) = Inbox::<u64>::new(w.phases.changes(), 8, Never);
    let mut lease = w.phases.lease();
    let gone = lease.insert_state(|_| ());
    assert!(lease.remove_state(gone));
    lease.own_inbox(inbox, gone, |(): &mut (), _, _| {});
}

/// A latest map given to a removed state, or another window's, is
/// refused.
#[test]
#[should_panic(expected = "which was removed")]
fn a_latest_map_for_a_removed_state_is_refused() {
    let mut w = Window::new(config(), 0, 0);
    let (map, _tx) = LatestMap::<u8, u64>::new(w.phases.changes(), 4, 0);
    let mut lease = w.phases.lease();
    let gone = lease.insert_state(|_| ());
    assert!(lease.remove_state(gone));
    lease.own_latest_map(map, gone, |(): &mut (), _, _, _| {});
}

#[test]
#[should_panic(expected = "a window owns only its own latest maps")]
fn another_windows_latest_map_is_refused() {
    let mut w = Window::new(config(), 0, 0);
    let other = Changes::new(8, || {});
    let (map, _tx) = LatestMap::<u8, u64>::new(&other, 4, 0);
    let mut lease = w.phases.lease();
    let st = lease.insert_state(|_| ());
    lease.own_latest_map(map, st, |(): &mut (), _, _, _| {});
}

/// Inboxes the budget cannot all serve take turns at going first (F-151).
/// With a budget of one event a frame: two of three inboxes due (sparse)
/// alternate; a frame with one due leaves the turn as it was; all three
/// due go round. Each frame's one event names the inbox that went first.
#[test]
fn inboxes_the_budget_cannot_all_serve_take_turns() {
    let mut w = Window::new(
        Config {
            ingest: Budget::events(1),
            ..config()
        },
        3,
        0,
    );
    let st = w.st;
    let changes = w.phases.changes().clone();
    let txs: Vec<InboxTx<(usize, u64)>> = (0..3)
        .map(|_| {
            let (inbox, tx) = Inbox::new(&changes, 8, Never);
            w.phases.lease().own_inbox(inbox, st, set_event);
            tx
        })
        .collect();
    let mut sent = [0_u64; 3];
    let mut load = |k: usize, events: u64| {
        for _ in 0..events {
            sent[k] += 1;
            txs[k].push((k, sent[k])).unwrap();
        }
    };
    // The inbox each of `frames` frames served: the local it set.
    fn served(w: &mut Window, frames: usize) -> Vec<usize> {
        let mut order = Vec::new();
        for _ in 0..frames {
            let before = locals(w);
            w.frame();
            let after = locals(w);
            let changed: Vec<usize> = (0..3).filter(|&k| before[k] != after[k]).collect();
            assert_eq!(
                changed.len(),
                1,
                "one event a frame: {before:?} -> {after:?}"
            );
            order.push(changed[0]);
        }
        order
    }
    // Sparse: 0 and 2 due, two events each; the last frame has 2 alone.
    load(0, 2);
    load(2, 2);
    assert_eq!(served(&mut w, 4), [0, 2, 0, 2]);
    // The lone frame kept the turn past 0, so the full set starts at 1.
    for k in 0..3 {
        load(k, 3);
    }
    assert_eq!(served(&mut w, 9), [1, 2, 0, 1, 2, 0, 1, 2, 0]);
    assert!(!w.phases.wants_frame());
    assert!(!changes.is_changed(), "every event applied");
}

/// A node that marks Build of a node that built this frame (another, or
/// itself) defers it to the next frame (F-153): two nodes that dirty each
/// other, and one that dirties itself, build once a frame each, and every
/// frame asks for the next.
fn builds_once_a_frame(strict: bool) {
    #[derive(Default)]
    struct Pong {
        other: Option<NodeId>,
        builds: u32,
    }
    impl Body for Pong {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            self.builds += 1;
            if let Some(other) = self.other {
                cx.dirty(other, LaneBits::from_bits(1 << BUILD));
            }
        }
    }
    let mut w = Window::new(
        Config {
            strict_phase_writes: strict,
            ..config()
        },
        0,
        0,
    );
    let spec = MountSpec::new(NodeKind::new(1));
    let (a, b, own) = (
        w.mount(spec, Pong::default()),
        w.mount(spec, Pong::default()),
        w.mount(spec, Pong::default()),
    );
    let mut lease = w.phases.lease();
    lease.body_mut::<Pong>(a).unwrap().other = Some(b);
    lease.body_mut::<Pong>(b).unwrap().other = Some(a);
    lease.body_mut::<Pong>(own).unwrap().other = Some(own);
    lease.dirty(a, LaneBits::from_bits(1 << BUILD));
    lease.dirty(own, LaneBits::from_bits(1 << BUILD));
    let builds = |w: &Window, node| w.phases.body::<Pong>(node).unwrap().builds;
    let before = [a, b, own].map(|node| builds(&w, node));
    for frame in 1..=3 {
        let deferred = w.frame().deferred;
        assert_eq!(deferred, 2, "frame {frame}: a's and own's second Builds");
        assert_eq!(
            [a, b, own].map(|node| builds(&w, node)),
            before.map(|n| n + frame),
            "frame {frame}: one Build each"
        );
        assert!(w.phases.wants_frame());
    }
    w.phases.check_edges().unwrap();
}

#[test]
fn a_node_builds_once_a_frame_when_not_strict() {
    builds_once_a_frame(false);
}

#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "was marked again after it built in this round")
)]
fn a_strict_window_stops_a_debug_build_at_a_second_build() {
    builds_once_a_frame(true);
}

/// A Build that cuts nodes: it reads local 0 in Build, local 1 in Paint
/// (mounted with a segment, so its Paint runs), and in Build unmounts the
/// nodes in `cut`.
struct Cutter {
    st: StateId<Cells>,
    cut: Vec<NodeId>,
    builds: u32,
    paints: u32,
}

impl Cutter {
    const fn new(st: StateId<Cells>) -> Self {
        Self {
            st,
            cut: Vec::new(),
            builds: 0,
            paints: 0,
        }
    }
}

impl Body for Cutter {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.builds += 1;
        let _ = rd.local(&rd.state(self.st).locals[0]);
        for node in std::mem::take(&mut self.cut) {
            cx.unmount(node, |_| {}).unwrap();
        }
    }
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let _ = rd.local(&rd.state(self.st).locals[1]);
    }
}

/// A child whose Build unmounts its parent, and so itself, mid-run: both
/// had edges, and neither leaves an edge, a body or work.
#[test]
fn a_build_that_unmounts_its_parent_leaves_nothing() {
    let mut w = Window::new(config(), 2, 0);
    let st = w.st;
    let root = w.phases.root();
    let spec = painting(1);
    let mut lease = w.phases.lease();
    let parent = lease
        .mount(Some(root), At::End, spec, Cutter::new(st))
        .unwrap();
    let child = lease
        .mount(Some(parent), At::End, spec, Cutter::new(st))
        .unwrap();
    w.frame();
    for (lane, what) in [(BUILD, "Build"), (PAINT, "Paint")] {
        for node in [parent, child] {
            assert_eq!(
                w.phases.reads(node, lane).count(),
                1,
                "{node:?} has a {what} edge"
            );
        }
    }
    w.phases.lease().body_mut::<Cutter>(child).unwrap().cut = vec![parent];
    // Both re-run in Build: the parent first, then the child cuts it.
    w.set(0, 1);
    w.frame();
    let nodes = w.phases.nodes();
    assert!(!nodes.contains(parent) && !nodes.contains(child));
    assert_eq!(w.phases.check_edges(), Ok(()));
    assert!(!w.phases.wants_frame());
    w.set(0, 2);
    w.set(1, 2);
    w.frame();
    assert!(!w.phases.wants_frame());
}

/// The recheck compares every painting non-root's kept base with a fresh
/// climb: a fresh one is not reported, and one no climb finds is, a node
/// waiting for its Paint included.
#[test]
fn a_recheck_reports_a_kept_base_no_climb_finds() {
    let mut w = Window::new(config(), 2, 0);
    let st = w.st;
    let leaf = w.mount(painting(1), Cutter::new(st));
    assert_eq!(w.phases.recheck_paint(), [], "a kept base, fresh");
    let scale = w.phases.layout.scale;
    w.phases
        .tree
        .paint
        .keep_base_for_test(leaf, [5.0, 0.0], scale);
    assert_eq!(w.phases.recheck_paint(), [leaf], "a stale kept base");
    w.phases
        .lease()
        .dirty(leaf, LaneBits::from_bits(1 << PAINT));
    assert_eq!(w.phases.recheck_paint(), [leaf], "waiting for its Paint");
}

/// A node that reads local 1 in Paint and fills a square at its origin
/// whose height follows it, so each change writes its records.
struct Square {
    st: StateId<Cells>,
}

impl Body for Square {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let value = *rd.local(&rd.state(self.st).locals[1]);
        cx.fill_rect(
            [0.0, 0.0, 4.0, 4.0 + value as f32],
            kui_records::Paint::slot(1),
        );
    }
}

/// A Paint whose entry keeps its spot reads the entry once and climbs
/// nothing (`Painter::paint_kept`, F-335): a segment root's every Paint,
/// and a non-root's while it keeps its base at the frame's scale. A
/// non-root whose base was forgotten, or is kept at another scale, climbs
/// and keeps what it found, and its next Paint is kept again. Every Paint
/// writes, and the recheck finds the stored records and bases a climb
/// finds.
#[test]
fn a_kept_spot_is_read_once_and_a_lost_one_climbs() {
    let mut w = Window::new(config(), 2, 0);
    let st = w.st;
    let quad = RecordReserve::NONE.records(kui_records::KindId::Quad, 1);
    let leaf = w.mount(
        MountSpec {
            reserve: quad,
            ..painting(1)
        },
        Square { st },
    );
    let root = w.mount(
        MountSpec {
            reserve: quad,
            ..MountSpec::new(NodeKind::new(2)).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        },
        Square { st },
    );
    let counts = |w: &Window| {
        let stats = w.phases.paint_stats();
        (stats.paints, stats.kept, stats.writes)
    };
    let (paints, kept, writes) = counts(&w);
    let frame = |w: &mut Window, value: u64| {
        w.set(1, value);
        w.frame();
        assert_eq!(w.phases.recheck_paint(), [], "frame {value}");
    };
    frame(&mut w, 1);
    assert_eq!(
        counts(&w),
        (paints + 2, kept + 2, writes + 2),
        "both keep their spots"
    );
    w.phases.tree.paint.forget_base(leaf);
    frame(&mut w, 2);
    assert_eq!(
        counts(&w),
        (paints + 4, kept + 3, writes + 4),
        "the leaf climbs; the root keeps its spot"
    );
    frame(&mut w, 3);
    assert_eq!(
        counts(&w),
        (paints + 6, kept + 5, writes + 6),
        "the leaf keeps the base it climbed"
    );
    // The same logical size at twice the scale: no node is resized.
    let (size, scale) = (w.phases.viewport(), 2.0 * w.phases.scale());
    w.phases.set_viewport(
        (size.width * scale) as u32,
        (size.height * scale) as u32,
        scale,
    );
    frame(&mut w, 4);
    // The window's root paints too: a scale change resizes every measured
    // node. Kept, as a segment root is, and equal, as it draws nothing.
    assert_eq!(
        counts(&w),
        (paints + 9, kept + 7, writes + 8),
        "a base kept at another scale climbs"
    );
    assert!(w.phases.stored_segment(root).is_some());
}

/// A Build that unmounts a sibling that built this frame and one still to
/// build: neither runs again, and neither leaves an edge or work; the
/// cutter itself paints on.
#[test]
fn a_build_that_unmounts_its_siblings_leaves_nothing() {
    let mut w = Window::new(config(), 2, 0);
    let st = w.st;
    let spec = painting(1);
    let built = w.mount(spec, Cutter::new(st));
    let cutter = w.mount(spec, Cutter::new(st));
    let waiting = w.mount(spec, Cutter::new(st));
    // Siblings build in id order: `built` before the cutter, `waiting`
    // after it.
    assert!(built < cutter && cutter < waiting);
    w.frame();
    for node in [built, cutter, waiting] {
        assert_eq!(w.phases.reads(node, PAINT).count(), 1, "{node:?} paints");
    }
    w.phases.lease().body_mut::<Cutter>(cutter).unwrap().cut = vec![built, waiting];
    let paints = w.phases.body::<Cutter>(cutter).unwrap().paints;
    w.set(0, 1);
    w.set(1, 1);
    w.frame();
    let nodes = w.phases.nodes();
    assert!(!nodes.contains(built) && !nodes.contains(waiting));
    assert!(nodes.contains(cutter));
    assert_eq!(
        w.phases.body::<Cutter>(cutter).unwrap().paints,
        paints + 1,
        "the cutter paints on"
    );
    assert_eq!(w.phases.check_edges(), Ok(()));
    assert!(!w.phases.wants_frame());
    let builds = w.phases.body::<Cutter>(cutter).unwrap().builds;
    w.set(0, 2);
    w.frame();
    assert_eq!(w.phases.body::<Cutter>(cutter).unwrap().builds, builds + 1);
    assert_eq!(w.phases.check_edges(), Ok(()));
}

/// The planted edge bugs break the edges' own check.
#[cfg(feature = "mutants")]
#[test]
fn the_planted_edge_bugs_fail_the_edge_check() {
    let mut w = Window::new(config(), 2, 0);
    w.phases.plant_edges(EdgeMutant::DropEdge);
    let st = w.st;
    w.probe(Probe::reading(st, PAINT, &[Src::L(0), Src::L(1)]));
    assert!(w.phases.check_edges().is_err(), "DropEdge");

    let mut w = Window::new(config(), 1, 0);
    w.phases.plant_edges(EdgeMutant::StaleBack);
    let st = w.st;
    let first = w.probe(Probe::reading(st, PAINT, &[Src::L(0)]));
    w.probe(Probe::reading(st, PAINT, &[Src::L(0)]));
    w.phases.lease().unmount(first).unwrap();
    assert!(w.phases.check_edges().is_err(), "StaleBack");
}

/// A local whose last reader unmounted asks for no lane: its summary went
/// with its span, so setting it leaves the window idle, while a local
/// still read asks for its reader's lane.
#[test]
fn a_local_no_node_reads_asks_for_no_lane() {
    let mut w = Window::new(config(), 2, 0);
    let st = w.st;
    let gone = w.probe(Probe::reading(st, BUILD, &[Src::L(0)]));
    w.probe(Probe::reading(st, PAINT, &[Src::L(1)]));
    w.set(0, 1);
    assert_eq!(w.phases.pending_class(), DemandClass::Structural);
    w.frame();
    w.phases.lease().unmount(gone).expect("a mounted probe");
    w.frame();
    assert_eq!(w.phases.pending_class(), DemandClass::None, "nothing waits");
    w.set(0, 2);
    assert_eq!(
        w.phases.pending_class(),
        DemandClass::None,
        "no node reads local 0"
    );
    w.set(1, 2);
    assert_eq!(w.phases.pending_class(), DemandClass::Paint);
}

/// A full work list, and an unmount once the lists may be half stale,
/// drop the entries of nodes unmounted while listed, and only those, and
/// pop what stays in its lane's order: Build and Place by depth then id,
/// Measure the reverse, the flat lanes last pushed first (F-185).
#[test]
fn a_full_work_list_drops_only_stale_entries_and_keeps_its_order() {
    let mut table = NodeTable::with_capacity(64, 0);
    let spec = painting(1);
    let root = table.mount(None, At::End, spec).unwrap();
    let mut work = Work::default();
    let lanes = [BUILD, MEASURE, PLACE, PAINT, PROPS, SEMANTICS];
    let mut live = Vec::new();
    for k in 0..40 {
        let node = table.mount(Some(root), At::End, spec).unwrap();
        for lane in lanes {
            dirty(&mut table, &mut work, node, lane);
        }
        if k % 2 == 0 {
            let count = table.unmount(node, |_| {}).unwrap();
            work.unmounted(&table, count);
        } else {
            live.push(node);
        }
    }
    let lens = [
        work.build.len(),
        work.measure.len(),
        work.place.len(),
        work.flat[0].len(),
        work.flat[1].len(),
        work.flat[2].len(),
    ];
    assert!(
        lens.iter().all(|&len| (live.len()..40).contains(&len)),
        "stale entries were dropped, and no live one: {lens:?}"
    );
    let mut pops = |lane| {
        let mut out = Vec::new();
        while let Some(node) = work.pop(lane) {
            if table.contains(node) {
                out.push(node);
            }
        }
        out
    };
    let mut ascending = live.clone();
    ascending.sort_unstable();
    let descending: Vec<_> = ascending.iter().rev().copied().collect();
    let last_first: Vec<_> = live.iter().rev().copied().collect();
    assert_eq!(pops(BUILD), ascending);
    assert_eq!(pops(MEASURE), descending);
    assert_eq!(pops(PLACE), ascending);
    for lane in [PAINT, PROPS, SEMANTICS] {
        assert_eq!(pops(lane), last_first, "lane {lane}");
    }
}

/// With no unmount since its last drop, a full list grows and drops
/// nothing: it holds no stale entry to look for.
#[test]
fn a_full_work_list_with_no_unmount_grows_without_a_drop() {
    let mut table = NodeTable::with_capacity(64, 0);
    let spec = painting(1);
    let root = table.mount(None, At::End, spec).unwrap();
    let mut work = Work::default();
    let mut nodes = Vec::new();
    for _ in 0..40 {
        let node = table.mount(Some(root), At::End, spec).unwrap();
        dirty(&mut table, &mut work, node, PAINT);
        nodes.push(node);
    }
    assert_eq!(work.stale, 0, "no unmount, no stale lane");
    assert_eq!(work.flat[0].len(), 40);
    // An unmount the list was not told of keeps its entry: only a stale
    // lane is searched.
    table.unmount(nodes[0], |_| {}).unwrap();
    let capacity = work.flat[0].capacity();
    for _ in work.flat[0].len()..=capacity {
        let node = table.mount(Some(root), At::End, spec).unwrap();
        dirty(&mut table, &mut work, node, PAINT);
    }
    assert_eq!(work.flat[0].len(), capacity + 1, "the full list grew");
    assert!(work.flat[0].contains(&nodes[0]), "and dropped nothing");
}

/// A node mounted while Semantics is on runs its Semantics in its first
/// frame, whether a lease or a Build mounts it (F-230), and that run's
/// reads re-run it alone. One mounted while it is off is not listed for
/// it, and runs it once Semantics is on; so does one whose mark Semantics
/// going off dropped.
#[test]
fn a_node_mounted_while_semantics_is_on_runs_its_semantics() {
    /// Mounts one probe under itself in its first Build.
    struct Mounter {
        child: Option<NodeId>,
    }
    impl Body for Mounter {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if self.child.is_none() {
                let node = cx.node();
                let spec = MountSpec::new(NodeKind::new(1));
                self.child = Some(
                    cx.mount(Some(node), At::End, spec, Probe::default())
                        .unwrap(),
                );
            }
        }
    }
    let mut w = Window::new(config(), 1, 0);
    let (st, spec) = (w.st, MountSpec::new(NodeKind::new(1)));
    let root = w.phases.root();
    let off = w
        .phases
        .lease()
        .mount(Some(root), At::End, spec, Probe::default())
        .unwrap();
    let bit = LaneBits::from_bits(1 << SEMANTICS);
    let listed = |w: &Window, node| w.phases.nodes().node(node).unwrap().lanes().contains(bit);
    assert!(!listed(&w, off), "off: a mount lists no Semantics");
    w.frame();
    let semantics = |w: &mut Window, node| w.runs(node)[SEMANTICS as usize];
    assert_eq!(semantics(&mut w, off), 0, "off: no run");
    w.phases.set_semantics(true);
    // Mounted before the frame that runs every node's: listed by both.
    let early = w
        .phases
        .lease()
        .mount(Some(root), At::End, spec, Probe::default())
        .unwrap();
    w.frame();
    assert_eq!(semantics(&mut w, off), 1, "turned on, every node runs");
    let leased = w.probe(Probe::reading(st, SEMANTICS, &[Src::L(0)]));
    let mounter = w.mount(spec, Mounter { child: None });
    let built = w.phases.body::<Mounter>(mounter).unwrap().child.unwrap();
    for (node, name) in [(leased, "a lease's mount"), (built, "a Build's mount")] {
        assert_eq!(semantics(&mut w, node), 1, "{name} runs in its first frame");
    }
    w.frame();
    for node in [off, early, leased, built] {
        assert_eq!(semantics(&mut w, node), 1, "and once");
    }
    // The first run's reads were kept: a write re-runs its Semantics alone.
    let before = w.runs(leased);
    w.set(0, 5);
    w.frame();
    let mut after = w.runs(leased);
    assert_eq!(after[SEMANTICS as usize], 2, "its read re-runs it");
    assert_eq!(w.body(leased).saw(SEMANTICS), [5]);
    after[SEMANTICS as usize] = 1;
    assert_eq!(after, before, "and no other lane");
    w.phases.check_edges().unwrap();
    // A mount's mark dropped when Semantics goes off before its frame is
    // owed when Semantics comes back on: the node runs once then.
    let dropped = w
        .phases
        .lease()
        .mount(Some(root), At::End, spec, Probe::default())
        .unwrap();
    assert!(listed(&w, dropped), "on: a mount lists Semantics");
    w.phases.set_semantics(false);
    w.frame();
    assert_eq!(semantics(&mut w, dropped), 0, "turned off first: no run");
    assert!(!listed(&w, dropped), "and its mark is dropped");
    w.phases.set_semantics(true);
    w.frame();
    assert_eq!(semantics(&mut w, dropped), 1, "turned on again: one run");
    w.frame();
    assert_eq!(semantics(&mut w, dropped), 1, "and only one");
}

/// Turning Semantics on asks for the frame that runs every node's, and
/// turning it off before that frame owes nothing; turned off and on again
/// between two frames that ran it, nothing was dropped and nothing
/// re-runs, unless a node was mounted while it was off.
#[test]
fn turning_semantics_on_asks_for_a_frame_and_off_again_owes_nothing() {
    let mut w = Window::new(config(), 0, 0);
    let node = w.probe(Probe::default());
    assert!(!w.phases.wants_frame(), "idle");
    let semantics = |w: &mut Window| w.runs(node)[SEMANTICS as usize];
    // On then off before a frame: no frame asked, no node listed or run.
    w.phases.set_semantics(true);
    assert!(w.phases.wants_frame(), "on: the refresh asks for a frame");
    w.phases.set_semantics(false);
    assert!(!w.phases.wants_frame(), "off again: nothing owed");
    w.frame();
    assert_eq!(semantics(&mut w), 0);
    // On: one frame runs every node's, then nothing more is owed.
    w.phases.set_semantics(true);
    w.frame();
    assert_eq!(semantics(&mut w), 1, "turned on: every node runs");
    assert!(!w.phases.wants_frame(), "and the refresh is done");
    // Off and on again between two frames that ran it: nothing re-runs.
    w.phases.set_semantics(false);
    w.phases.set_semantics(true);
    assert!(!w.phases.wants_frame(), "nothing was dropped");
    w.frame();
    assert_eq!(semantics(&mut w), 1, "no second refresh");
    // A mount while it is off, between two frames that ran it: owed.
    w.phases.set_semantics(false);
    let root = w.phases.root();
    let spec = MountSpec::new(NodeKind::new(1));
    let gap = w
        .phases
        .lease()
        .mount(Some(root), At::End, spec, Probe::default())
        .unwrap();
    w.phases.set_semantics(true);
    w.frame();
    assert_eq!(w.runs(gap)[SEMANTICS as usize], 1, "the gap's mount runs");
    w.frame();
    assert_eq!(w.runs(gap)[SEMANTICS as usize], 1, "once");
}

/// A root that paints nothing.
struct Bare;

impl Body for Bare {}

/// A leaf that fills one rect.
struct Fill;

impl Body for Fill {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect([0.0, 0.0, 1.0, 1.0], kui_records::Paint::slot(1));
    }
}

/// A published segment given several keys in one frame sends one key
/// edit, with its last key, and the stats count one: a placement and a
/// respread's key, in either order, give one order edit; two respreads'
/// keys one rekey.
/// (Overlapping respreads relabel a node once per run that covers it.)
#[test]
fn a_segment_relabelled_twice_in_a_frame_sends_one_key_edit() {
    use crate::node::{LabelChange, RecordReserve};
    use kui_records::{FrameDelta, KindId, OrderEdit, SegmentId};

    let mut phases = Phases::new(config(), || {}, Bare);
    phases.set_viewport(100, 100, 2.0);
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: 64,
        runs: 64,
        edits: 64,
        ids: 256,
    });
    phases.frame(true, &mut delta);
    let spec = || {
        MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Quad, 4),
            ..MountSpec::new(NodeKind::new(1))
        }
        .segment(SegmentSpec::default())
    };
    let root = phases.root();
    let (a, b, c) = {
        let mut lease = phases.lease();
        let a = lease.mount(Some(root), At::End, spec(), Fill).unwrap();
        let b = lease.mount(Some(root), At::End, spec(), Fill).unwrap();
        let c = lease.mount(Some(root), At::End, spec(), Fill).unwrap();
        (a, b, c)
    };
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(delta.segments().len(), 3, "all published");
    let before = phases.paint_stats();
    let painter = &mut phases.tree.paint;
    painter.relabel(a, 100, LabelChange::Placed);
    painter.relabel(a, 101, LabelChange::Kept);
    painter.relabel(b, 200, LabelChange::Kept);
    painter.relabel(b, 201, LabelChange::Kept);
    painter.relabel(c, 300, LabelChange::Kept);
    painter.relabel(c, 301, LabelChange::Placed);
    assert_eq!(painter.keyed(), 3, "each segment is listed once");
    assert!(phases.wants_frame(), "the key edits wait for publish");
    delta.reset();
    phases.frame(false, &mut delta);
    let seg = |id: NodeId| SegmentId::new(id.index(), id.generation()).unwrap();
    assert_eq!(
        delta.order_edits(),
        [
            OrderEdit {
                id: seg(a),
                key: 101
            },
            OrderEdit {
                id: seg(c),
                key: 301
            }
        ]
    );
    assert_eq!(
        delta.rekeys(),
        [OrderEdit {
            id: seg(b),
            key: 201
        }]
    );
    let stats = phases.paint_stats();
    assert_eq!(
        (
            stats.order_edits - before.order_edits,
            stats.rekeys - before.rekeys
        ),
        (2, 1)
    );
}

/// A read edge marks its reader without re-checking `NodeFlags::PAINTS`
/// (`dirty_read`, F-335), while an explicit Paint mark (`dirty`) still
/// filters out a node with no segment; an empty painting node hits the
/// empty-equal cutoff without publishing a segment write.
#[test]
fn read_edges_mark_without_filtering_and_explicit_paint_marks_filter_plain_nodes() {
    let mut w = Window::new(config(), 1, 0);
    let st = w.st;
    let plain = w.mount(
        MountSpec::new(NodeKind::new(1)),
        Probe::reading(st, MEASURE, &[Src::L(0)]),
    );
    let painted = w.mount(painting(1), Probe::reading(st, PAINT, &[Src::L(0)]));
    assert_eq!(w.runs(plain)[MEASURE as usize], 1);
    assert_eq!(w.runs(plain)[PAINT as usize], 0);
    assert_eq!(w.runs(painted)[PAINT as usize], 1);

    let before = w.phases.paint_stats();
    // Cell write propagates through `dirty_read`: marks Measure on the plain
    // node and Paint on the painting node.
    w.set(0, 1);
    w.frame();
    assert_eq!(w.runs(plain)[MEASURE as usize], 2);
    assert_eq!(w.runs(plain)[PAINT as usize], 0);
    assert_eq!(w.runs(painted)[PAINT as usize], 2);
    let after = w.phases.paint_stats();
    assert_eq!(after.paints, before.paints + 1);
    assert_eq!(after.equal, before.equal + 1, "empty Paint hits cutoff");
    assert_eq!(after.writes, before.writes, "empty Paint publishes nothing");
    assert_eq!(w.phases.recheck_paint(), []);

    // Explicit `dirty` filters Paint on a plain node and keeps it on a
    // painting node.
    let paint_bit = LaneBits::from_bits(1 << PAINT);
    w.phases.lease().dirty(plain, paint_bit);
    assert!(
        !w.phases
            .nodes()
            .node(plain)
            .unwrap()
            .lanes()
            .contains(paint_bit),
        "explicit Paint mark on a plain node is dropped"
    );
    w.frame();
    assert_eq!(w.runs(plain)[PAINT as usize], 0);

    let before_explicit = w.runs(painted)[PAINT as usize];
    w.phases.lease().dirty(painted, paint_bit);
    assert!(
        w.phases
            .nodes()
            .node(painted)
            .unwrap()
            .lanes()
            .contains(paint_bit),
        "explicit Paint mark on a painting node is listed"
    );
    w.frame();
    assert_eq!(w.runs(painted)[PAINT as usize], before_explicit + 1);
    assert_eq!(w.phases.recheck_paint(), []);
}

/// On a planted table (`Mutant::GenerationStays`), a stale Paint read edge
/// whose slot was reused by a plain node drops its mark in `dirty_read`
/// rather than listing the plain node or panicking (F-335).
#[cfg(feature = "mutants")]
#[test]
fn a_stale_paint_read_edge_on_a_planted_table_drops_its_mark() {
    let mut table = NodeTable::with_capacity(16, 0);
    let root = table.mount(None, At::End, painting(1)).unwrap();
    let stale = table.mount(Some(root), At::End, painting(1)).unwrap();
    table.plant(crate::node::Mutant::GenerationStays);
    table.unmount(stale, |_| {}).unwrap();
    let plain = table
        .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)))
        .unwrap();
    assert_eq!(stale, plain, "GenerationStays reuses the stale id");

    let mut work = Work::default();
    dirty_read(&mut table, &mut work, stale, PAINT);
    let paint_bit = LaneBits::from_bits(1 << PAINT);
    assert!(
        !table.node(plain).unwrap().lanes().contains(paint_bit),
        "stale Paint read edge on a plain node is dropped"
    );
    assert!(work.is_empty(PAINT));
}

/// Measures only its first child under a fixed width, leaving its second
/// child unmeasured.
struct MeasureFirst {
    width: f32,
}

impl Body for MeasureFirst {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(first) = cx.first_child() {
            cx.measure(
                first,
                Constraints {
                    min: Size::ZERO,
                    max: Size::new(self.width, 40.0),
                },
            );
        }
        Size::new(self.width, 40.0)
    }
}

/// Records what `PaintCx::measured`, `text_width_px`, and `is_recheck`
/// returned on its last Paint.
#[derive(Default)]
struct CommittedSeen {
    st: Option<StateId<Cells>>,
    measured: bool,
    width: Option<u32>,
    recheck: bool,
    paints: u32,
}

impl Body for CommittedSeen {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0, 16.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let st = self.st.unwrap();
        let v = *rd.local(&rd.state(st).locals[0]);
        self.measured = cx.measured();
        self.width = cx.text_width_px();
        self.recheck = cx.is_recheck();
        if !cx.is_recheck() {
            self.paints += 1;
        }
        cx.fill_rect([0.0, 0.0, 4.0, 4.0 + v as f32], kui_records::Paint::slot(1));
    }
}

/// `PaintCx::measured` and `PaintCx::text_width_px` look up `entries`
/// lazily (F-335) and agree across the kept fast path (`paint_kept`), the
/// climbed fallback path (`paint_climbed`), and `recheck_paint`, for both
/// measured and unmeasured nodes.
#[test]
fn paint_cx_committed_matches_on_kept_climbed_and_recheck_paths() {
    let mut w = Window::new(config(), 1, 0);
    w.phases.set_viewport(600, 400, 1.5);
    let st = w.st;
    let root = w.phases.root();
    let parent = w
        .phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            MeasureFirst { width: 120.0 },
        )
        .unwrap();
    let quad = RecordReserve::NONE.records(kui_records::KindId::Quad, 1);
    let leaf_spec = MountSpec {
        reserve: quad,
        ..painting(1)
    };
    let measured_node = w
        .phases
        .lease()
        .mount(
            Some(parent),
            At::End,
            leaf_spec,
            CommittedSeen {
                st: Some(st),
                ..CommittedSeen::default()
            },
        )
        .unwrap();
    let unmeasured_node = w
        .phases
        .lease()
        .mount(
            Some(parent),
            At::End,
            leaf_spec,
            CommittedSeen {
                st: Some(st),
                ..CommittedSeen::default()
            },
        )
        .unwrap();

    let snapshot = |w: &Window, node: NodeId| {
        let body = w.phases.body::<CommittedSeen>(node).unwrap();
        (body.measured, body.width, body.recheck, body.paints)
    };
    let expected_px = crate::layout::text_px(120.0, 1.5);
    assert_eq!(expected_px, Some(180));

    // Frame 1: initial Paint climbs.
    w.frame();
    assert_eq!(snapshot(&w, measured_node), (true, expected_px, false, 1));
    assert_eq!(snapshot(&w, unmeasured_node), (false, None, false, 1));

    // Frame 2: steady Paint takes the kept fast path (`paint_kept`).
    let kept_before = w.phases.paint_stats().kept;
    w.set(0, 1);
    w.frame();
    assert_eq!(w.phases.paint_stats().kept, kept_before + 2);
    assert_eq!(snapshot(&w, measured_node), (true, expected_px, false, 2));
    assert_eq!(snapshot(&w, unmeasured_node), (false, None, false, 2));

    // Frame 3: forgotten bases take `paint_climbed` -> `paint_call`.
    w.phases.tree.paint.forget_base(measured_node);
    w.phases.tree.paint.forget_base(unmeasured_node);
    let kept_before = w.phases.paint_stats().kept;
    w.set(0, 2);
    w.frame();
    assert_eq!(w.phases.paint_stats().kept, kept_before);
    assert_eq!(snapshot(&w, measured_node), (true, expected_px, false, 3));
    assert_eq!(snapshot(&w, unmeasured_node), (false, None, false, 3));

    // Recheck path (`paint_call(..., true)`): matches stored records and
    // observes the same committed constraints.
    assert_eq!(w.phases.recheck_paint(), []);
    assert_eq!(snapshot(&w, measured_node), (true, expected_px, true, 3));
    assert_eq!(snapshot(&w, unmeasured_node), (false, None, true, 3));
}

struct SmallSlotLabel {
    text: String,
    style: kui_text::StyleId,
}

impl Body for SmallSlotLabel {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.text(&self.text, self.style).size
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.text_str(
            [0.0, 0.0],
            &self.text,
            self.style,
            kui_types::Align2::LEFT_TOP,
            kui_records::Paint::slot(1),
        );
    }
}

/// Full `LocalSlots` returns `SlotRef::NULL`, increments `SlotStats::full`,
/// requests a recovery frame via `wants_frame()` / `DemandClass::Paint`, resets
/// and reclaims dead glyphs on the next frame (`SLOTS_RESET`, generation 2),
/// and never infinite-loops when one live frame genuinely exceeds capacity.
#[test]
fn full_glyph_slots_recover_once_and_never_loop() {
    use kui_records::{DeltaFlags, FrameDelta, GlyphRec, SlotRef};
    use kui_text::{DeclaredStyles, TextStyle};

    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(14.0));
    let fonts = std::sync::Arc::new(kui_text::testing::plex_sans());
    let cfg = Config {
        nodes: 16,
        ..Config::default()
    }
    .with_text(TextConfig::new(fonts, styles));
    let mut phases = Phases::new(cfg, || {}, ());
    phases.set_glyph_slot_capacity(6);
    phases.set_viewport(400, 200, 1.0);
    let root = phases.root();
    let leaf = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            painting(1),
            SmallSlotLabel {
                text: "ABCD".to_owned(),
                style,
            },
        )
        .unwrap();

    let mut delta = FrameDelta::new();
    // Frame 1: 4 distinct glyphs fit (slots 0..4, gen 1).
    phases.frame(true, &mut delta);
    assert_eq!(delta.slot_assignments().len(), 4);
    assert_eq!(phases.slot_stats().unwrap().full, 0);
    assert!(!phases.wants_frame());

    // Frame 2: replace text with 4 new glyphs ("EFGH") — 2 fit (slots 4..6),
    // 2 overflow -> SlotRef::NULL, recovery owed!
    {
        let mut lease = phases.lease();
        lease.body_mut::<SmallSlotLabel>(leaf).unwrap().text = "EFGH".to_owned();
        lease.dirty(leaf, LaneBits::from_bits(1 << MEASURE | 1 << PAINT));
    }
    delta.reset();
    phases.frame(false, &mut delta);
    let stats = phases.slot_stats().unwrap();
    assert_eq!(stats.full, 2, "2 glyphs overflowed 6-slot table");
    let seg = delta
        .segments()
        .iter()
        .find(|s| s.id.index() == leaf.index())
        .unwrap();
    let glyphs = delta
        .run_records::<GlyphRec>(&delta.runs_of(seg)[0])
        .unwrap();
    assert_eq!(glyphs.len(), 4);
    assert!(glyphs[2..4].iter().all(|g| g.slot == SlotRef::NULL));
    assert!(phases.wants_frame(), "recovery frame must be requested");
    assert_eq!(phases.pending_class(), DemandClass::Paint);

    // Frame 3: automatic recovery resets table (SLOTS_RESET, gen 2) and
    // repaints leaf so all 4 live glyphs ("EFGH") fit cleanly with non-null slots!
    delta.reset();
    let frame = phases.frame(false, &mut delta);
    assert!(frame.shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(delta.slot_assignments().len(), 4);
    assert!(
        delta
            .slot_assignments()
            .iter()
            .all(|a| a.slot.generation() == 2)
    );
    let seg = delta
        .segments()
        .iter()
        .find(|s| s.id.index() == leaf.index())
        .unwrap();
    let glyphs = delta
        .run_records::<GlyphRec>(&delta.runs_of(seg)[0])
        .unwrap();
    assert!(glyphs.iter().all(|g| g.slot.generation() == 2));
    assert!(
        !phases.wants_frame(),
        "settled after reclaiming dead glyphs"
    );
    assert_eq!(phases.recheck_paint(), []);

    // Frame 4 + 5: screen genuinely has 8 distinct glyphs > capacity 6.
    // Frame 4 overflows and owes one recovery; Frame 5 resets, still overflows,
    // and MUST NOT arm another recovery (no infinite loop).
    {
        let mut lease = phases.lease();
        lease.body_mut::<SmallSlotLabel>(leaf).unwrap().text = "ABCDEFGH".to_owned();
        lease.dirty(leaf, LaneBits::from_bits(1 << MEASURE | 1 << PAINT));
    }
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(phases.wants_frame(), "first overflow asks for one recovery");
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert!(
        !phases.wants_frame(),
        "must not infinite-loop past live capacity"
    );
    assert_eq!(phases.recheck_paint(), []);
}

fn assert_quad_deltas_equal(left: &FrameDelta, right: &FrameDelta) {
    use kui_records::QuadRec;

    assert_eq!(left.flags, right.flags);
    assert_eq!(left.removed(), right.removed());
    assert_eq!(left.order_edits(), right.order_edits());
    assert_eq!(left.rekeys(), right.rekeys());
    assert_eq!(left.rows(), right.rows());
    assert_eq!(left.palette_writes().len(), right.palette_writes().len());
    for (wl, wr) in left.palette_writes().iter().zip(right.palette_writes()) {
        assert_eq!(wl.first, wr.first);
        assert_eq!(wl.count, wr.count);
        assert_eq!(left.palette_entries(wl), right.palette_entries(wr));
    }
    assert_eq!(left.segments().len(), right.segments().len());
    for (sl, sr) in left.segments().iter().zip(right.segments()) {
        assert_eq!(sl.id, sr.id);
        assert_eq!(sl.layer, sr.layer);
        assert_eq!(sl.root_row, sr.root_row);
        assert_eq!(sl.order_key, sr.order_key);
        let runs_l = left.runs_of(sl);
        let runs_r = right.runs_of(sr);
        assert_eq!(runs_l.len(), runs_r.len());
        for (rl, rr) in runs_l.iter().zip(runs_r) {
            assert_eq!(rl.kind, rr.kind);
            assert_eq!(
                left.run_records::<QuadRec>(rl),
                right.run_records::<QuadRec>(rr)
            );
        }
    }
}

/// R4 test 1: building the same scene through `Phases::unrooted` + state +
/// `Unrooted::root` produces the exact same frame-1 delta and visit counts as
/// `Phases::new(body_with_none)` + `body_mut` patch, and neither owes a second
/// frame.
#[test]
fn unrooted_matches_new_plus_patch_on_frame_one() {
    use kui_records::Paint;
    use kui_types::Color;

    crate::state! {
        struct SceneState {
            width: Local<f32>,
        }
    }

    struct LeafBody;
    impl Body for LeafBody {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(20.0, 12.0))
        }
    }

    struct SceneRoot {
        st: Option<StateId<SceneState>>,
        child: Option<NodeId>,
    }

    impl Body for SceneRoot {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if self.child.is_none() {
                self.child = Some(
                    cx.mount(
                        Some(cx.node()),
                        At::End,
                        MountSpec::new(NodeKind::new(1)),
                        LeafBody,
                    )
                    .expect("mount child"),
                );
            }
        }

        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let Some(st) = self.st else {
                return;
            };
            let width = *rd.local(&rd.state(st).width);
            cx.fill_rect(
                [0.0, 0.0, width, 24.0],
                Paint::Literal(Color::rgb(40, 120, 200)),
            );
        }
    }

    let bg = PaletteEntry::from_color(Color::rgb(12, 34, 56));

    // Path A: Phases::unrooted -> set_viewport -> state + flags + palette -> root(body).
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(320, 240, 2.0);
    let direct_st = {
        let mut lease = unrooted.lease();
        let st = lease.insert_state(|cx| SceneState {
            width: cx.local(80.0),
        });
        let root = lease.root();
        lease
            .set_flags(root, NodeFlags::POINTER)
            .expect("pointer flag on unrooted root");
        lease.set_palette(0, &[bg]).expect("palette write");
        st
    };
    let mut direct_phases = unrooted.root(SceneRoot {
        st: Some(direct_st),
        child: None,
    });

    // Path B: Phases::new(SceneRoot { st: None }) -> set_viewport -> patch via body_mut.
    let mut patched_phases = Phases::new(
        Config::default(),
        || {},
        SceneRoot {
            st: None,
            child: None,
        },
    );
    patched_phases.set_viewport(320, 240, 2.0);
    let patched_st = {
        let mut lease = patched_phases.lease();
        let st = lease.insert_state(|cx| SceneState {
            width: cx.local(80.0),
        });
        let root = lease.root();
        lease
            .set_flags(root, NodeFlags::POINTER)
            .expect("pointer flag on root");
        lease.set_palette(0, &[bg]).expect("palette write");
        lease.body_mut::<SceneRoot>(root).expect("patched").st = Some(st);
        st
    };

    let mut direct_delta = FrameDelta::new();
    let mut patched_delta = FrameDelta::new();
    let direct_first = direct_phases.frame(true, &mut direct_delta);
    let patched_first = patched_phases.frame(true, &mut patched_delta);
    assert!(direct_first.shown && patched_first.shown);
    assert_eq!(direct_phases.visits(), patched_phases.visits());
    assert!(
        !direct_phases.wants_frame(),
        "unrooted path owes no frame 2"
    );
    assert!(
        !patched_phases.wants_frame(),
        "patched path owes no frame 2"
    );
    assert!(!direct_delta.segments().is_empty(), "root body must paint");
    assert_quad_deltas_equal(&direct_delta, &patched_delta);

    // Frame 2: mutating the state cell repaints identically on both paths.
    let _ = direct_phases
        .lease()
        .update(direct_st, |s, marks| s.width.set(marks, 144.0));
    let _ = patched_phases
        .lease()
        .update(patched_st, |s, marks| s.width.set(marks, 144.0));
    direct_delta.reset();
    patched_delta.reset();
    let direct_second = direct_phases.frame(false, &mut direct_delta);
    let patched_second = patched_phases.frame(false, &mut patched_delta);
    assert!(direct_second.shown && patched_second.shown);
    assert_eq!(direct_phases.visits(), patched_phases.visits());
    assert_quad_deltas_equal(&direct_delta, &patched_delta);
}

/// R4 test 2: inside `Unrooted::lease()`, `lease.root()` is already mounted,
/// `set_flags(root, POINTER)` succeeds and survives `Unrooted::root(body)`,
/// and `lease.body::<B>(root)` is `None` before and `Some` after.
#[test]
fn unrooted_setup_sees_mounted_root_flags_survive_and_body_swaps() {
    struct Marker(u32);
    impl Body for Marker {}

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let root = {
        let mut lease = unrooted.lease();
        let root = lease.root();
        assert!(lease.nodes().contains(root), "root must be mounted");
        assert!(
            lease.body::<Marker>(root).is_none(),
            "placeholder body must not downcast to Marker"
        );
        lease
            .set_flags(root, NodeFlags::POINTER)
            .expect("set_flags on unrooted root");
        assert!(
            lease
                .nodes()
                .node(root)
                .expect("root node")
                .flags()
                .contains(NodeFlags::POINTER)
        );
        root
    };
    let phases = unrooted.root(Marker(0x5EED));
    assert_eq!(phases.root(), root);
    assert!(
        phases
            .nodes()
            .node(root)
            .expect("root node")
            .flags()
            .contains(NodeFlags::POINTER),
        "flags set during setup must survive Unrooted::root"
    );
    assert_eq!(
        phases.body::<Marker>(root).map(|m| m.0),
        Some(0x5EED),
        "installed root body must be readable after Unrooted::root"
    );
}
