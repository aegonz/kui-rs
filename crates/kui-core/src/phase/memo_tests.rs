//! Memos in a window: backdating, the check walk and its upgrade walk,
//! boundary checks, commits past an unmount, the summary push-down,
//! dynamic reads, removal, cycles, Semantics and the recheck.

use std::cell::{Cell, RefCell};

use kui_records::DeltaCapacity;

use super::lane::Lane;
use super::*;
use crate::cells::{Latest, LatestTx, Local};
use crate::node::SegmentSpec;

crate::state! {
    /// The memo tests' cells, and memos over them (fixed at insert).
    struct Inputs {
        locals: Box<[Local<u64>]>,
        latest: Box<[Latest<u64>]>,
        memos: Box<[Memo<u64>]>,
    }
}

/// A memo of the tests'.
type MemoFn = fn(&Rd<'_, lane::Memo>, StateId<Inputs>) -> u64;

/// `Latest` `K` over `D`, rounded down.
fn cell_over<const K: usize, const D: u64>(rd: &Rd<'_, lane::Memo>, st: StateId<Inputs>) -> u64 {
    rd.latest(&rd.state(st).latest[K]) / D
}

/// Local `K` over `D`, rounded down.
fn local_over<const K: usize, const D: u64>(rd: &Rd<'_, lane::Memo>, st: StateId<Inputs>) -> u64 {
    *rd.local(&rd.state(st).locals[K]) / D
}

/// Memo `M`, doubled.
fn twice<const M: usize>(rd: &Rd<'_, lane::Memo>, st: StateId<Inputs>) -> u64 {
    *rd.memo(&rd.state(st).memos[M]) * 2
}

/// `Latest` 1 while `Latest` 0 is 0, `Latest` 2 after: its reads follow
/// `Latest` 0.
fn pick(rd: &Rd<'_, lane::Memo>, st: StateId<Inputs>) -> u64 {
    let inputs = rd.state(st);
    if rd.latest(&inputs.latest[0]) == 0 {
        rd.latest(&inputs.latest[1])
    } else {
        rd.latest(&inputs.latest[2])
    }
}

/// Memo 0 while `Latest` 0 is 0, memo 1 after: its memo inputs follow
/// `Latest` 0.
fn pick_memo(rd: &Rd<'_, lane::Memo>, st: StateId<Inputs>) -> u64 {
    let inputs = rd.state(st);
    let at = usize::from(rd.latest(&inputs.latest[0]) != 0);
    *rd.memo(&inputs.memos[at])
}

/// A compute that asks for its node, which it has none of.
fn nodeful(rd: &Rd<'_, lane::Memo>, _st: StateId<Inputs>) -> u64 {
    u64::from(rd.node().index())
}

/// A compute that asks for props, which it has none of.
fn propful(rd: &Rd<'_, lane::Memo>, _st: StateId<Inputs>) -> u64 {
    *rd.props::<u64>()
}

#[derive(Debug, Clone, Copy)]
enum Src {
    /// A `Latest`.
    C(usize),
    /// A memo of the state.
    M(usize),
    /// A memo held here.
    H(Memo<u64>),
}

/// A node that reads `reads[lane]` in each lane, counts its runs and
/// keeps what it saw. In Paint it may write local `write` to one more than
/// the sum it read; in Build it may unmount itself; in Measure it may
/// read nothing under a width below 5 (`narrow`), and measure its first
/// child under a tight size of the sum it read (`nests`).
#[derive(Default)]
struct Reader {
    st: Option<StateId<Inputs>>,
    reads: [Vec<Src>; 6],
    runs: [Cell<u32>; 6],
    seen: [RefCell<Vec<u64>>; 6],
    write: Option<usize>,
    leaves: bool,
    narrow: bool,
    nests: bool,
}

impl Reader {
    fn new(st: StateId<Inputs>) -> Self {
        Self {
            st: Some(st),
            ..Self::default()
        }
    }

    fn reading(mut self, lane: u8, reads: &[Src]) -> Self {
        self.reads[lane as usize] = reads.to_vec();
        self
    }

    fn read<L: Lane>(&self, rd: &Rd<'_, L>, skip: bool) -> u64 {
        let lane = L::BIT as usize;
        self.runs[lane].set(self.runs[lane].get() + 1);
        let mut seen = self.seen[lane].borrow_mut();
        seen.clear();
        let Some(st) = self.st.filter(|_| !skip) else {
            return 0;
        };
        let inputs = rd.state(st);
        for &src in &self.reads[lane] {
            seen.push(match src {
                Src::C(k) => rd.latest(&inputs.latest[k]),
                Src::M(k) => *rd.memo(&inputs.memos[k]),
                Src::H(memo) => *rd.memo(&memo),
            });
        }
        seen.iter().sum()
    }
}

impl Body for Reader {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.read(rd, false);
        if self.leaves {
            let node = cx.node();
            cx.unmount(node, |_| {}).unwrap();
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let narrow = self.narrow && cx.constraints().max.width < 5.0;
        let sum = self.read(rd, narrow);
        if self.nests
            && let Some(child) = cx.first_child()
        {
            let side = f32::from(u8::try_from(sum).expect("a small side"));
            cx.measure(child, Constraints::tight(Size::new(side, side)));
        }
        cx.constraints().constrain(Size::ZERO)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let sum = self.read(rd, false);
        if let (Some(k), Some(st)) = (self.write, self.st) {
            cx.update(st, move |inputs: &mut Inputs, marks: &mut Marks| {
                inputs.locals[k].set(marks, sum + 1);
            });
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {
        self.read(rd, false);
    }

    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, _cx: &mut SemanticsCx) {
        self.read(rd, false);
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Inputs>,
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
    /// A window with a state of `locals` locals, `cells` `Latest`s and a
    /// memo of each of `memos`, after its first frame.
    fn new(config: Config, locals: usize, cells: usize, memos: &[MemoFn]) -> Self {
        let mut phases = Phases::new(config, || {}, ());
        let changes = phases.changes().clone();
        let (latest, tx): (Vec<_>, Vec<_>) =
            (0..cells).map(|_| Latest::new(&changes, 0_u64)).unzip();
        let st = phases.lease().insert_state(|cx| Inputs {
            locals: (0..locals).map(|_| cx.local(0)).collect(),
            latest: latest.into_boxed_slice(),
            memos: memos.iter().map(|&f| cx.memo(f)).collect(),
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

    /// Mount `body` under `parent` (the root when `None`) with `spec` and
    /// run its first frame.
    fn mount_under(&mut self, parent: Option<NodeId>, spec: MountSpec, body: Reader) -> NodeId {
        let parent = parent.unwrap_or_else(|| self.phases.root());
        let node = self
            .phases
            .lease()
            .mount(Some(parent), At::End, spec, body)
            .expect("a mount");
        self.frame();
        node
    }

    /// Mount `reader` under the root with a segment: it runs every lane,
    /// Paint included, and only a node with a segment is painted.
    fn reader(&mut self, reader: Reader) -> NodeId {
        let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default());
        self.mount_under(None, spec, reader)
    }

    fn body(&self, node: NodeId) -> &Reader {
        self.phases.tree.body(node).expect("a reader")
    }

    fn runs(&self, node: NodeId) -> [u32; 6] {
        self.body(node).runs.each_ref().map(Cell::get)
    }

    fn paints(&self, node: NodeId) -> u32 {
        self.runs(node)[PAINT as usize]
    }

    fn measures(&self, node: NodeId) -> u32 {
        self.runs(node)[MEASURE as usize]
    }

    fn saw(&self, node: NodeId, lane: u8) -> Vec<u64> {
        self.body(node).seen[lane as usize].borrow().clone()
    }

    fn memo_runs(&self) -> u64 {
        self.phases.visits().memo_runs()
    }

    /// The state's memo `k`.
    fn memo(&mut self, k: usize) -> Memo<u64> {
        let st = self.st;
        self.phases.lease().state(st).expect("the state").memos[k]
    }

    /// Reader `node` reads `reads` in `lane` from now on, and runs there.
    fn reread(&mut self, node: NodeId, lane: u8, reads: &[Src]) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Reader>(node).unwrap().reads[lane as usize] = reads.to_vec();
        lease.dirty(node, LaneBits::from_bits(1 << lane));
    }
}

fn config() -> Config {
    Config {
        cells: 64,
        nodes: 64,
        rows: 64,
        ..Config::default()
    }
}

/// A change whose recompute is equal runs none of the memo's readers: one
/// recompute a change, by the first reader that validates it.
#[test]
fn an_equal_recompute_runs_none_of_its_readers() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 10>]);
    let st = w.st;
    let paint = w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
    let measure = w.reader(Reader::new(st).reading(MEASURE, &[Src::M(0)]));
    let (p, m, runs) = (w.runs(paint), w.runs(measure), w.memo_runs());
    for value in 1..10 {
        w.tx[0].store(value);
        w.frame();
        assert!(!w.phases.wants_frame());
    }
    assert_eq!((w.runs(paint), w.runs(measure)), (p, m), "no reader ran");
    assert_eq!(w.memo_runs() - runs, 9, "one recompute a change");
    w.tx[0].store(15);
    w.frame();
    assert_eq!(w.paints(paint), p[PAINT as usize] + 1);
    assert_eq!(w.measures(measure), m[MEASURE as usize] + 1);
    assert_eq!(
        (w.saw(paint, PAINT), w.saw(measure, MEASURE)),
        (vec![1], vec![1])
    );
    w.phases.check_edges().unwrap();
}

/// A memo over a memo whose recompute is equal is validated, not
/// recomputed; over one that changed, it recomputes.
#[test]
fn a_memo_over_an_equal_memo_is_not_recomputed() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 10>, twice::<0>]);
    let st = w.st;
    let reader = w.reader(Reader::new(st).reading(PAINT, &[Src::M(1)]));
    let (before, runs) = (w.runs(reader), w.memo_runs());
    for value in 1..10 {
        w.tx[0].store(value);
        w.frame();
    }
    assert_eq!(w.runs(reader), before);
    assert_eq!(w.memo_runs() - runs, 9, "the inner memo alone");
    w.tx[0].store(15);
    w.frame();
    assert_eq!(w.memo_runs() - runs, 11, "both");
    assert_eq!(w.paints(reader), before[PAINT as usize] + 1);
    assert_eq!(w.saw(reader, PAINT), [2]);
}

/// Readers of a memo that changed: two check-dirty node readers both run,
/// and so does a reader of a memo over it, whichever pops first.
fn readers_of_a_change(w: &mut Window) -> [NodeId; 3] {
    let st = w.st;
    let readers = [
        w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)])),
        w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)])),
        w.reader(Reader::new(st).reading(PAINT, &[Src::M(1)])),
    ];
    w.tx[0].store(1);
    w.frame();
    readers
}

#[test]
fn every_check_dirty_reader_of_a_changed_memo_runs() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>, twice::<0>]);
    let readers = readers_of_a_change(&mut w);
    for value in 2..6 {
        let before = readers.map(|node| w.paints(node));
        w.tx[0].store(value);
        w.frame();
        assert_eq!(
            readers.map(|node| w.paints(node)),
            before.map(|runs| runs + 1)
        );
        assert_eq!(
            readers.map(|node| w.saw(node, PAINT)),
            [vec![value], vec![value], vec![2 * value]]
        );
    }
}

/// A memo over a memo that a reader in an earlier lane found changed
/// recomputes when its own reader pops: the upgrade walk made it Stale
/// (the upgrade walk, for memo readers).
#[test]
fn a_memo_over_a_memo_changed_in_an_earlier_lane_recomputes() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>, twice::<0>]);
    let st = w.st;
    let early = w.reader(Reader::new(st).reading(MEASURE, &[Src::M(0)]));
    let late = w.reader(Reader::new(st).reading(PAINT, &[Src::M(1)]));
    for value in 1..5 {
        w.tx[0].store(value);
        w.frame();
        assert_eq!(
            (w.saw(early, MEASURE), w.saw(late, PAINT)),
            (vec![value], vec![2 * value])
        );
    }
}

/// The control: with the upgrade walk passing node readers by, a node
/// reader of the memo that pops after the first validation is skipped
/// (both, when the memo over it pops first), and keeps the old value.
#[cfg(feature = "mutants")]
#[test]
fn a_skipped_upgrade_walk_skips_a_later_reader() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>, twice::<0>]);
    let readers = readers_of_a_change(&mut w);
    w.phases.plant_memos(MemoMutant::SkipCheck);
    let before = readers.map(|node| w.paints(node));
    w.tx[0].store(2);
    w.frame();
    let ran = readers.map(|node| w.paints(node));
    assert!(
        ran[0] + ran[1] < before[0] + before[1] + 2,
        "a reader of the two was skipped: {before:?} then {ran:?}"
    );
    assert!(
        readers[..2].iter().any(|&node| w.saw(node, PAINT) == [1]),
        "the skipped one kept the old value"
    );
}

/// A memo that reads itself through another stops the read.
#[test]
#[should_panic(expected = "a memo cycle")]
fn a_memo_cycle_panics() {
    let mut w = Window::new(config(), 0, 0, &[twice::<1>, twice::<0>]);
    let st = w.st;
    w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
}

/// A memo's compute has no props to read.
#[test]
#[should_panic(expected = "a memo's compute has no props")]
fn a_memos_compute_has_no_props() {
    let mut w = Window::new(config(), 0, 0, &[propful]);
    let st = w.st;
    w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
}

/// A memo's compute has no node to name.
#[test]
#[should_panic(expected = "a memo's compute has no node")]
fn a_memos_compute_has_no_node() {
    let mut w = Window::new(config(), 0, 0, &[nodeful]);
    let st = w.st;
    w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
}

/// A Paint write that a Measure reader sees through a memo: the
/// boundary validates the memo, and defers the reader only if it changed.
/// Returns the frame of the write and the reader's Measure runs before
/// it, after it and after the next frame.
fn boundary(strict: bool, memos: &[MemoFn]) -> (Frame, [u32; 3], Window, NodeId) {
    let config = Config {
        strict_phase_writes: strict,
        ..config()
    };
    let mut w = Window::new(config, 1, 1, memos);
    let st = w.st;
    let mut writer = Reader::new(st).reading(PAINT, &[Src::C(0)]);
    writer.write = Some(0);
    w.reader(writer);
    let reads: Vec<Src> = (0..memos.len()).map(Src::M).collect();
    let reader = w.reader(Reader::new(st).reading(MEASURE, &reads));
    let before = w.measures(reader);
    w.tx[0].store(5);
    let frame = w.frame();
    let after = w.measures(reader);
    w.frame();
    let next = w.measures(reader);
    (frame, [before, after, next], w, reader)
}

#[test]
fn a_boundary_check_whose_memo_is_equal_defers_nothing() {
    let runs = boundary(true, &[local_over::<0, 1000>]);
    let (frame, measures, w, _) = runs;
    assert_eq!(frame.deferred, 0, "strict, and not stopped");
    assert_eq!(measures, [measures[0]; 3], "the reader never ran");
    assert!(!w.phases.wants_frame());
    w.phases.check_edges().unwrap();
}

#[test]
fn a_boundary_check_whose_memo_changed_defers_its_reader() {
    let (frame, [before, after, next], w, reader) = boundary(false, &[local_over::<0, 1>]);
    assert_eq!(frame.deferred, 1);
    assert_eq!((after, next), (before, before + 1), "next frame");
    assert_eq!(w.saw(reader, MEASURE), [6]);
    assert!(!w.phases.wants_frame());
}

#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "a Paint write changed a memo")
)]
fn a_strict_window_stops_a_debug_build_at_a_changed_boundary_memo() {
    boundary(true, &[local_over::<0, 1>]);
}

/// A reader of two memos the boundary finds changed is deferred once.
#[test]
fn a_reader_of_two_changed_boundary_memos_is_deferred_once() {
    let memos: [MemoFn; 2] = [local_over::<0, 1>, local_over::<0, 2>];
    let (frame, [before, after, next], w, reader) = boundary(false, &memos);
    assert_eq!(frame.deferred, 1);
    assert_eq!((after, next), (before, before + 1));
    assert_eq!(w.saw(reader, MEASURE), [6, 3]);
}

/// A memo first computed in a Build that unmounts its reader keeps its
/// read list: a later reader of it sees its input change.
#[test]
fn a_memo_commit_outlives_a_reader_that_unmounts_itself() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>]);
    let st = w.st;
    let mut leaver = Reader::new(st).reading(BUILD, &[Src::M(0)]);
    leaver.leaves = true;
    let gone = w.reader(leaver);
    assert!(!w.phases.nodes().contains(gone));
    let memo = w.memo(0);
    assert_eq!(w.phases.memo_reads(&memo).count(), 1);
    w.phases.check_edges().unwrap();
    let reader = w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
    w.tx[0].store(3);
    w.frame();
    assert_eq!(w.saw(reader, PAINT), [3]);
    w.phases.check_edges().unwrap();
}

/// The overlay flag is fixed at mount: clearing it on a memo's overlay
/// reader keeps it, and the memo's sources stay in the overlay class.
#[test]
fn a_cleared_overlay_flag_keeps_a_memos_sources_class() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>]);
    let st = w.st;
    let overlay = MountSpec {
        flags: NodeFlags::OVERLAY,
        ..MountSpec::new(NodeKind::new(2)).segment(SegmentSpec::default())
    };
    let node = w.mount_under(None, overlay, Reader::new(st).reading(PAINT, &[Src::M(0)]));
    w.tx[0].store(1);
    assert_eq!(w.phases.pending_class(), DemandClass::Overlay);
    w.frame();
    let old = w.phases.lease().set_flags(node, NodeFlags::NONE).unwrap();
    assert!(old.contains(NodeFlags::OVERLAY));
    w.tx[0].store(2);
    assert_eq!(w.phases.pending_class(), DemandClass::Overlay);
    w.frame();
    w.phases.check_edges().unwrap();
}

/// A new reader lane of a memo over a memo is pushed down the chain to
/// the cell: a Build reader makes the cell's change Structural.
#[test]
fn a_new_reader_lane_is_pushed_down_a_memo_chain() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>, twice::<0>]);
    let st = w.st;
    w.reader(Reader::new(st).reading(PAINT, &[Src::M(1)]));
    w.tx[0].store(1);
    assert_eq!(w.phases.pending_class(), DemandClass::Paint);
    w.frame();
    let writes = w.phases.visits().edge_writes();
    let build = w.reader(Reader::new(st).reading(BUILD, &[Src::M(1)]));
    assert!(
        w.phases.visits().edge_writes() - writes >= 3,
        "the reader's edge and two pushed down"
    );
    w.tx[0].store(2);
    assert_eq!(w.phases.pending_class(), DemandClass::Structural);
    w.frame();
    assert_eq!(w.saw(build, BUILD), [4]);
    w.phases.check_edges().unwrap();
}

/// A memo's inputs are its last compute's reads: a cell it stopped reading
/// neither recomputes it nor runs its reader.
#[test]
fn a_memos_inputs_follow_its_last_compute() {
    let mut w = Window::new(config(), 0, 3, &[pick]);
    let st = w.st;
    let reader = w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
    let memo = w.memo(0);
    assert_eq!(w.phases.memo_reads(&memo).count(), 2);
    let (runs, before) = (w.memo_runs(), w.paints(reader));
    w.tx[2].store(5);
    w.frame();
    assert_eq!(
        (w.memo_runs(), w.paints(reader)),
        (runs, before),
        "not an input"
    );
    w.tx[0].store(1);
    w.frame();
    assert_eq!(w.saw(reader, PAINT), [5]);
    w.tx[1].store(7);
    w.frame();
    assert_eq!(w.paints(reader), before + 1, "no longer an input");
    w.tx[2].store(6);
    w.frame();
    assert_eq!(w.saw(reader, PAINT), [6]);
    assert_eq!(w.memo_runs() - runs, 2);
    w.phases.check_edges().unwrap();
}

/// A memo whose memo inputs change: a memo over it validates them, and
/// the memo it no longer reads marks nothing.
#[test]
fn a_memos_memo_inputs_follow_its_last_compute() {
    let config = Config {
        recheck_memos: true,
        ..config()
    };
    let memos: [MemoFn; 4] = [cell_over::<1, 1>, cell_over::<2, 1>, pick_memo, twice::<2>];
    let mut w = Window::new(config, 0, 3, &memos);
    let st = w.st;
    let paint = w.reader(Reader::new(st).reading(PAINT, &[Src::M(3)]));
    let measure = w.reader(Reader::new(st).reading(MEASURE, &[Src::M(2)]));
    let seen = |w: &Window| (w.saw(measure, MEASURE), w.saw(paint, PAINT));
    w.tx[1].store(4);
    w.frame();
    assert_eq!(seen(&w), (vec![4], vec![8]));
    w.tx[0].store(1);
    w.frame();
    assert_eq!(seen(&w), (vec![0], vec![0]));
    let (p, m, runs) = (w.paints(paint), w.measures(measure), w.memo_runs());
    w.tx[1].store(5);
    w.frame();
    assert_eq!(
        (w.paints(paint), w.measures(measure), w.memo_runs()),
        (p, m, runs),
        "memo 0 is no input now"
    );
    w.tx[2].store(6);
    w.frame();
    assert_eq!(seen(&w), (vec![6], vec![12]));
    w.phases.check_edges().unwrap();
}

/// A Semantics reader of a memo whose check dirt dropped while Semantics
/// was off: turned on, every node's Semantics runs, so the memo is
/// validated and its later changes mark the reader again.
#[test]
fn a_memo_read_in_semantics_survives_semantics_off() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>]);
    w.phases.set_semantics(true);
    let st = w.st;
    let memo = w.reader(Reader::new(st));
    let direct = w.reader(Reader::new(st));
    // Each reader mounted reading nothing in Semantics: the rereads give
    // it its reads.
    w.reread(memo, SEMANTICS, &[Src::M(0)]);
    w.reread(direct, SEMANTICS, &[Src::C(0)]);
    w.frame();
    let seen = |w: &Window| (w.saw(memo, SEMANTICS), w.saw(direct, SEMANTICS));
    w.tx[0].store(1);
    w.frame();
    assert_eq!(seen(&w), (vec![1], vec![1]), "on: both ran");
    w.phases.set_semantics(false);
    w.tx[0].store(2);
    w.frame();
    assert_eq!(seen(&w), (vec![1], vec![1]), "off: neither ran");
    w.phases.set_semantics(true);
    w.frame();
    assert_eq!(
        seen(&w),
        (vec![2], vec![2]),
        "the frame after it was turned on"
    );
    for value in 3..6 {
        w.tx[0].store(value);
        w.frame();
        assert_eq!(seen(&w), (vec![value], vec![value]));
    }
    w.phases.check_edges().unwrap();
}

/// A second state with one memo of local 0, and a node reader that holds
/// it.
fn held(w: &mut Window) -> (StateId<Inputs>, Memo<u64>, NodeId) {
    let other = w.phases.lease().insert_state(|cx| Inputs {
        locals: Box::new([cx.local(1)]),
        latest: Box::new([]),
        memos: Box::new([cx.memo(local_over::<0, 1>)]),
    });
    let memo = w.phases.lease().state(other).unwrap().memos[0];
    let st = w.st;
    let reader = w.reader(Reader::new(st).reading(PAINT, &[Src::H(memo)]));
    assert_eq!(w.saw(reader, PAINT), [1]);
    (other, memo, reader)
}

/// Removing a state frees its memos, their edges with them; a new memo
/// may take a freed id.
#[test]
fn removing_a_state_frees_its_memos() {
    let mut w = Window::new(config(), 0, 0, &[]);
    let (other, memo, reader) = held(&mut w);
    assert_eq!(w.phases.memo_reads(&memo).count(), 1);
    w.phases.lease().unmount(reader).unwrap();
    assert!(w.phases.lease().remove_state(other));
    assert_eq!(w.phases.memo_reads(&memo).count(), 0);
    w.phases.check_edges().unwrap();
    let (_, memo, reader) = held(&mut w);
    assert_eq!(w.phases.memo_reads(&memo).count(), 1);
    w.phases.check_edges().unwrap();
    w.phases
        .lease()
        .dirty(reader, LaneBits::from_bits(1 << PAINT));
    w.frame();
    assert_eq!(w.saw(reader, PAINT), [1]);
}

/// A frame whose memo first reads its state's last local finds that
/// local's column sized at the state's insert: the read grows none.
#[test]
fn a_frames_first_read_of_a_states_last_local_grows_no_column() {
    let mut w = Window::new(config(), 300, 0, &[local_over::<299, 1>]);
    let columns = w.phases.edges.columns();
    let reader = w.reader(Reader::new(w.st).reading(PAINT, &[Src::M(0)]));
    assert_eq!(w.saw(reader, PAINT), [0], "the memo ran and was read");
    assert_eq!(w.phases.edges.columns(), columns);
    w.phases.check_edges().unwrap();
}

/// A reader left mounted on a removed state's memo loses that edge with
/// the removal (F-370): a later state's locals that take the memo's and
/// its input's ids wake it no more, so it does not run to read the
/// removed memo.
#[test]
fn a_reader_left_on_a_removed_memo_is_not_woken_by_its_reused_id() {
    let mut w = Window::new(config(), 0, 0, &[]);
    let (other, memo, reader) = held(&mut w);
    let input = w.phases.lease().state(other).unwrap().locals[0].src();
    let paints = w.paints(reader);
    assert!(w.phases.lease().remove_state(other));
    assert_eq!(w.phases.reads(reader, PAINT).count(), 0, "its edge went");
    w.phases.check_edges().unwrap();
    let again = w.phases.lease().insert_state(|cx| Inputs {
        locals: Box::new([cx.local(2), cx.local(3)]),
        latest: Box::new([]),
        memos: Box::new([]),
    });
    let mut taken: Vec<u32> = w
        .phases
        .lease()
        .state(again)
        .unwrap()
        .locals
        .iter()
        .map(Local::src)
        .collect();
    taken.sort_unstable();
    let mut freed = vec![input, memo.src()];
    freed.sort_unstable();
    assert_eq!(taken, freed, "both ids are reused");
    w.phases.lease().update(again, |inputs, marks| {
        inputs.locals[0].set(marks, 4);
        inputs.locals[1].set(marks, 5);
    });
    w.frame();
    assert_eq!(w.paints(reader), paints, "not woken");
    w.phases.check_edges().unwrap();
}

/// Memo 2 (another state's, held here) while local 0 is 0, plus memo 1.
fn held_then_own(rd: &Rd<'_, lane::Memo>, st: StateId<Inputs>) -> u64 {
    let inputs = rd.state(st);
    let held = if *rd.local(&inputs.locals[0]) == 0 {
        *rd.memo(&inputs.memos[2])
    } else {
        0
    };
    held + *rd.memo(&inputs.memos[1])
}

/// A live memo that read a removed state's memo loses it from its inputs
/// as well as its read list (F-370): after the removal it recomputes once
/// to the closed-up list, which commits nothing, and from then on a Check
/// validates its own memo input instead of recomputing on the removed one.
/// Here the inner memo's recomputes stay equal, so the outer one never
/// runs again.
#[test]
fn a_memo_that_read_a_removed_memo_validates_its_other_inputs() {
    let mut w = Window::new(config(), 0, 0, &[]);
    let other = w.phases.lease().insert_state(|cx| Inputs {
        locals: Box::new([cx.local(1)]),
        latest: Box::new([]),
        memos: Box::new([cx.memo(local_over::<0, 1>)]),
    });
    let held = w.phases.lease().state(other).unwrap().memos[0];
    let changes = w.phases.changes().clone();
    let (cell, mut tx) = Latest::new(&changes, 0_u64);
    let live = w.phases.lease().insert_state(|cx| Inputs {
        locals: Box::new([cx.local(0)]),
        latest: Box::new([cell]),
        memos: Box::new([cx.memo(held_then_own), cx.memo(cell_over::<0, 10>), held]),
    });
    let outer = w.phases.lease().state(live).unwrap().memos[0];
    let st = w.st;
    let reader = w.reader(Reader::new(st).reading(PAINT, &[Src::H(outer)]));
    assert_eq!(w.saw(reader, PAINT), [1]);
    assert_eq!(w.phases.memo_reads(&outer).count(), 3);
    let mut lease = w.phases.lease();
    lease.update(live, |inputs, marks| inputs.locals[0].set(marks, 1));
    assert!(lease.remove_state(other));
    assert_eq!(w.phases.memo_reads(&outer).count(), 2, "closed up");
    w.frame();
    assert_eq!(w.saw(reader, PAINT), [0]);
    w.phases.check_edges().unwrap();
    let runs = w.memo_runs();
    for value in 1..10 {
        tx.store(value);
        w.frame();
    }
    assert_eq!(w.memo_runs() - runs, 9, "the inner memo alone");
    tx.store(15);
    w.frame();
    assert_eq!(w.memo_runs() - runs, 11, "both, once the inner one changed");
    assert_eq!(w.saw(reader, PAINT), [1]);
    w.phases.check_edges().unwrap();
}

#[test]
#[should_panic(expected = "a memo was read after its state was removed")]
fn a_memo_of_a_removed_state_panics_when_read() {
    let mut w = Window::new(config(), 0, 0, &[]);
    let (other, _memo, reader) = held(&mut w);
    assert!(w.phases.lease().remove_state(other));
    w.phases
        .lease()
        .dirty(reader, LaneBits::from_bits(1 << PAINT));
    w.frame();
}

/// A memo no reader reads stays flagged, computing nothing, until a
/// reader reads it again and recomputes it once.
#[test]
fn a_memo_with_no_reader_stays_flagged() {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 1>]);
    let st = w.st;
    let reader = w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
    w.reread(reader, PAINT, &[]);
    w.frame();
    let (runs, before) = (w.memo_runs(), w.paints(reader));
    for value in 1..6 {
        w.tx[0].store(value);
        w.frame();
        assert!(!w.phases.wants_frame());
    }
    assert_eq!((w.memo_runs(), w.paints(reader)), (runs, before));
    w.reread(reader, PAINT, &[Src::M(0)]);
    w.frame();
    assert_eq!(w.saw(reader, PAINT), [5]);
    assert_eq!(w.memo_runs(), runs + 1);
    w.tx[0].store(6);
    w.frame();
    assert_eq!(w.saw(reader, PAINT), [6]);
    w.phases.check_edges().unwrap();
}

/// A memo first read in a nested Measure run commits its reads with that
/// run, and its change then re-runs the child alone.
#[test]
fn a_memo_read_in_a_nested_measure_commits() {
    let mut w = Window::new(config(), 0, 2, &[cell_over::<0, 1>]);
    let st = w.st;
    let mut parent = Reader::new(st).reading(MEASURE, &[Src::C(1)]);
    parent.nests = true;
    let parent = w.reader(parent);
    let mut child = Reader::new(st).reading(MEASURE, &[Src::M(0)]);
    child.narrow = true;
    let spec = MountSpec::new(NodeKind::new(1));
    let child = w.mount_under(Some(parent), spec, child);
    let memo = w.memo(0);
    assert_eq!(w.phases.memo_reads(&memo).count(), 0, "never read yet");
    let runs = w.memo_runs();
    w.tx[1].store(10);
    w.frame();
    assert_eq!(w.saw(child, MEASURE), [0]);
    assert_eq!(w.memo_runs(), runs + 1);
    assert_eq!(w.phases.memo_reads(&memo).count(), 1);
    w.phases.check_edges().unwrap();
    let (p, c) = (w.measures(parent), w.measures(child));
    w.tx[0].store(4);
    w.frame();
    assert_eq!(w.saw(child, MEASURE), [4]);
    assert_eq!((w.measures(parent), w.measures(child)), (p, c + 1));
    w.phases.check_edges().unwrap();
}

/// The recheck passes memos whose inputs are marked: chains, dynamic reads
/// and equal recomputes, read in several lanes.
#[test]
fn the_recheck_passes_marked_memos() {
    let config = Config {
        recheck_memos: true,
        ..config()
    };
    let mut w = Window::new(config, 0, 3, &[cell_over::<0, 3>, twice::<0>, pick]);
    let st = w.st;
    w.reader(Reader::new(st).reading(PAINT, &[Src::M(0), Src::M(1)]));
    w.reader(Reader::new(st).reading(MEASURE, &[Src::M(1), Src::M(2)]));
    w.reader(Reader::new(st).reading(BUILD, &[Src::M(2)]));
    for value in 1..20 {
        w.tx[(value % 3) as usize].store(value);
        w.frame();
    }
    w.phases.check_edges().unwrap();
}

/// The recheck's control: a recompute kept as equal when it is not stops
/// the window.
#[cfg(feature = "mutants")]
#[test]
#[should_panic(expected = "Config::recheck_memos")]
fn the_recheck_stops_a_memo_kept_as_equal() {
    let config = Config {
        recheck_memos: true,
        ..config()
    };
    let mut w = Window::new(config, 0, 1, &[cell_over::<0, 1>]);
    let st = w.st;
    w.reader(Reader::new(st).reading(PAINT, &[Src::M(0)]));
    w.phases.plant_memos(MemoMutant::BackdateAlways);
    w.tx[0].store(1);
    w.frame();
}

/// A two-pass parent: asks its first child under a width of 4 (a dry
/// run), then commits it tight to 20.
#[derive(Default)]
struct Asker {
    measures: Cell<u32>,
}

impl Body for Asker {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.measures.set(self.measures.get() + 1);
        if let Some(child) = cx.first_child() {
            cx.size_of(child, Constraints::loose(Size::new(4.0, 4.0)));
            cx.measure(child, Constraints::tight(Size::new(20.0, 20.0)));
        }
        cx.constraints().constrain(Size::new(30.0, 30.0))
    }
}

/// Rule 2's walk from a memo reader a dry run measured waits for the
/// memo to change: the child's dry run reads nothing (so the asker holds
/// no edge to the memo) and its own run reads the memo. An equal
/// recompute runs neither; a changed one runs the asker once, by the
/// walk, though the child's size stays. With `build_reader`, a Build
/// reader finds the change first, so the walk comes from its upgrade, not
/// from the child's own pop.
fn dry_reader_walks_up_on_a_change(build_reader: bool) {
    let mut w = Window::new(config(), 0, 1, &[cell_over::<0, 10>]);
    let st = w.st;
    let root = w.phases.root();
    let ask = w
        .phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            Asker::default(),
        )
        .unwrap();
    w.frame();
    let mut child = Reader::new(st).reading(MEASURE, &[Src::M(0)]);
    child.narrow = true;
    let child = w.mount_under(Some(ask), MountSpec::new(NodeKind::new(1)), child);
    if build_reader {
        w.reader(Reader::new(st).reading(BUILD, &[Src::M(0)]));
    }
    w.frame();
    assert_eq!(
        w.phases.reads(ask, MEASURE).count(),
        0,
        "the dry run read nothing"
    );
    let asks = |w: &Window| {
        w.phases
            .tree
            .body::<Asker>(ask)
            .expect("the asker")
            .measures
            .get()
    };
    for (equal, changed) in [(1..10, 10), (11..20, 20)] {
        let (a, c) = (asks(&w), w.measures(child));
        for value in equal {
            w.tx[0].store(value);
            w.frame();
            assert_eq!((asks(&w), w.measures(child)), (a, c), "equal at {value}");
        }
        w.tx[0].store(changed);
        w.frame();
        assert_eq!(asks(&w), a + 1, "the asker ran once at {changed}");
        assert!(w.measures(child) > c, "the child ran at {changed}");
    }
}

#[test]
fn a_dry_measured_memo_reader_walks_up_only_when_its_memo_changes() {
    dry_reader_walks_up_on_a_change(false);
}

#[test]
fn a_dry_measured_memo_reader_walks_up_when_a_build_reader_finds_the_change() {
    dry_reader_walks_up_on_a_change(true);
}
