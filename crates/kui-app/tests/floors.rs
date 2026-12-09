//! The floors, each with a planted-failure control.

use std::cell::Cell;
use std::sync::Arc;

use kui_app::testing::{ALLOC_WARM_UP, Env, Harness};
use kui_core::Num;
use kui_core::ab::{self, Desk};
use kui_core::cells::{Latest, LatestTx, Local};
use kui_core::inbox::{Inbox, Never};
use kui_core::layout::{Align2, Constraints, Flex, ParentData, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::lane::{self, Paint};
use kui_core::phase::{
    Body, BuildCx, Config, LayoutMutant, MEASURE, Marks, MeasureCx, Memo, MemoMutant, PAINT,
    PaintCx, PlaceCx, Rd, StateId, TextConfig,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::KindId;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextShaping, TextStyle};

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
                let _ = rd.latest(other);
            }
            self.seen = rd.latest(&self.count);
            if !*first {
                let _ = rd.latest(other);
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

/// A Paint reader's spec, `kind` with a segment: Paint runs only on a node
/// that declared one.
fn painting(kind: u16) -> MountSpec {
    MountSpec::new(NodeKind::new(kind)).segment(SegmentSpec::default())
}

/// A settled harness whose root holds `nodes` children, the first
/// `readers` of them `Reader`s of one counter, after their first frame;
/// with the counter and its writer.
fn counting(readers: usize, nodes: usize) -> (Harness, Latest<u64>, LatestTx<u64>) {
    counting_with(readers, nodes, Config::default())
}

/// [`counting`] on a window with `config`, sized for the nodes.
fn counting_with(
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
            let mounted = if node < readers {
                lease.mount(Some(root), At::End, painting(1), Reader::new(count.clone()))
            } else {
                lease.mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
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
            .mount(Some(root), At::End, painting(1), reader)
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
    let (mut harness, _count, _tx) = counting(1, 1);
    harness.assert_idle(60);
}

/// Planted: a Paint that writes a cell it reads asks for the next frame.
#[test]
#[should_panic(expected = "idle floor")]
fn idle_floor_control() {
    let (mut harness, count, tx) = counting(0, 0);
    let mut reader = Reader::new(count);
    reader.feedback = Some(tx);
    mount(&mut harness, reader);
    harness.assert_idle(60);
}

#[test]
fn clean_floor() {
    let (mut harness, _count, _tx) = counting(1, 1);
    harness.assert_clean(60, |harness| harness.pointer_move(5.0, 5.0));
    // A cell no node reads: a build and nothing new.
    let (_unread, unread_tx) = harness.latest(0_u64);
    harness.assert_clean(60, ticks(unread_tx));
    // A Paint that records what is stored: the cutoff keeps it clean.
    let mut harness = Harness::new(Env::PANEL, Tile::default());
    let root = harness.root();
    harness.assert_clean(60, |harness| {
        harness.edit_body::<Tile, _>(root, LaneBits::from_bits(1 << PAINT), |_| ());
    });
}

/// Planted: an edit whose Paint records something new.
#[test]
#[should_panic(expected = "clean floor")]
fn clean_floor_control() {
    let mut harness = Harness::new(
        Env::PANEL,
        Tile {
            turns: true,
            slot: 0,
        },
    );
    let root = harness.root();
    harness.assert_clean(60, |harness| {
        harness.edit_body::<Tile, _>(root, LaneBits::from_bits(1 << PAINT), |_| ());
    });
}

/// A root that paints one tile: in the same slot every Paint, or, with
/// `turns`, in the next slot each time.
#[derive(Default)]
struct Tile {
    turns: bool,
    slot: u16,
}

impl Body for Tile {
    fn paint(&mut self, _rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        if self.turns {
            self.slot = self.slot.wrapping_add(1);
        }
        cx.fill_rect([0.0, 0.0, 8.0, 8.0], kui_records::Paint::slot(self.slot));
    }
}

kui_core::state! {
    /// The allocation floor's state: what Measure writes, what Paint
    /// writes back, what the inbox feeds, and the counter; and memos over
    /// them, two that change every tick (`parity`, and `flip` over it) and
    /// three that do not (`steady`, `chain` over it, and `big` over
    /// Measure's write).
    struct Wide {
        size: Local<u64>,
        echo: Local<u64>,
        fed: Local<u64>,
        count: Latest<u64>,
        parity: Memo<u64>,
        flip: Memo<u64>,
        steady: Memo<u64>,
        chain: Memo<u64>,
        big: Memo<bool>,
    }
}

/// The counter's parity: new every tick.
fn parity(rd: &Rd<'_, lane::Memo>, st: StateId<Wide>) -> u64 {
    rd.latest(&rd.state(st).count) % 2
}

/// `parity` flipped, a memo over a memo: new every tick.
fn flip(rd: &Rd<'_, lane::Memo>, st: StateId<Wide>) -> u64 {
    1 - *rd.memo(&rd.state(st).parity)
}

/// Whether the counter moved: the same from the first tick on.
fn steady(rd: &Rd<'_, lane::Memo>, st: StateId<Wide>) -> u64 {
    rd.latest(&rd.state(st).count).min(1)
}

/// `steady` doubled, a memo over a memo: validated, never recomputed.
fn chain(rd: &Rd<'_, lane::Memo>, st: StateId<Wide>) -> u64 {
    *rd.memo(&rd.state(st).steady) * 2
}

/// Whether Measure's write is set: the same every tick, read in Build,
/// so it is validated at Measure's boundary.
fn big(rd: &Rd<'_, lane::Memo>, st: StateId<Wide>) -> bool {
    *rd.local(&rd.state(st).size) > 0
}

/// A node of the allocation floor's scene, by its part.
#[derive(Clone, Copy)]
enum Part {
    /// Reads the counter and `big` in Build.
    Build,
    /// Reads the counter in Measure and writes `size` (a phase write).
    Size,
    /// Reads `size` and `fed` in Paint and writes `echo`, which Measure
    /// reads: deferred to the next frame.
    Paint,
    /// Reads `echo` in Measure.
    Echo,
    /// Reads `parity` in Paint.
    Parity,
    /// Reads `flip` in Paint.
    Flip,
    /// Reads `steady` in Measure and `chain` in Paint: check-dirty in
    /// both, and run in neither.
    Steady,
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
            let big = *rd.memo(&rd.state(self.st).big);
            self.seen.set(rd.latest(&self.count) + u64::from(big));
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
            Part::Steady => self.seen.set(*rd.memo(&rd.state(self.st).steady)),
            Part::Build | Part::Paint | Part::Parity | Part::Flip => {}
        }
        cx.stack()
    }

    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        let wide = rd.state(self.st);
        match self.part {
            Part::Paint => {
                let size = *rd.local(&wide.size);
                self.seen.set(size + *rd.local(&wide.fed));
                cx.update(self.st, move |wide: &mut Wide, marks: &mut Marks| {
                    wide.echo.set(marks, size);
                });
            }
            Part::Parity => self.seen.set(*rd.memo(&wide.parity)),
            Part::Flip => self.seen.set(*rd.memo(&wide.flip)),
            Part::Steady => self.seen.set(*rd.memo(&wide.chain)),
            Part::Build | Part::Size | Part::Echo => {}
        }
    }
}

/// The allocation floor's window: four Paint readers of the counter, and
/// a scene that builds, writes in Measure and Paint, defers a mark to the
/// next frame (the window is not strict), ingests an event and runs four
/// memos each tick (a changed one, a memo over it, an equal one and an
/// equal one at a boundary), and skips two check-dirty lanes. Returns the
/// harness, the counter and the tick.
fn wide() -> (Harness, Latest<u64>, impl FnMut(&mut Harness)) {
    let config = Config {
        strict_phase_writes: false,
        ..Config::default()
    };
    let (mut harness, count, tx) = counting_with(4, 4, config);
    let (inbox, feed) = Inbox::new(harness.core().changes(), 8, Never);
    let root = harness.root();
    harness.edit(|lease| {
        let st = lease.insert_state(|cx| Wide {
            size: cx.local(0),
            echo: cx.local(0),
            fed: cx.local(0),
            count: count.clone(),
            parity: cx.memo(parity),
            flip: cx.memo(flip),
            steady: cx.memo(steady),
            chain: cx.memo(chain),
            big: cx.memo(big),
        });
        lease.own_inbox(inbox, st, |wide: &mut Wide, marks, event: &mut u64| {
            wide.fed.set(marks, *event);
        });
        for part in [
            Part::Build,
            Part::Size,
            Part::Paint,
            Part::Echo,
            Part::Parity,
            Part::Flip,
            Part::Steady,
        ] {
            let scene = Scene {
                st,
                count: count.clone(),
                part,
                seen: Cell::new(0),
            };
            lease
                .mount(Some(root), At::End, painting(2), scene)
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
    let (mut harness, _count, mut tick) = wide();
    harness.assert_no_allocs(120, &mut tick);
    // The scene did what it is there for: the last frame deferred Echo's
    // Measure to the next, and a tick runs its four memos and skips
    // Steady's two check-dirty lanes.
    assert!(harness.core().phases().wants_frame());
    tick(&mut harness);
    let step = harness.step();
    assert_eq!(
        (step.visits.memo_runs(), step.visits.check_skips()),
        (4, 2),
        "{step:?}"
    );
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

/// The allocations of `frames` frames of `core/layout_text_decorated_1k`'s
/// window (`kui_core::ab::DecoratedTextLoad`), or of its plain twin's
/// (`core/layout_text_paint_1k`) with `make` its `plain`, after its
/// warm-up: each frame from `frame`.
fn decorated_text(frames: u64, frame: fn(&mut ab::DecoratedTextLoad, u64) -> u64) -> u64 {
    window_text(ab::DecoratedTextLoad::new, frames, frame)
}

/// [`decorated_text`] over the window `make` builds.
fn window_text(
    make: fn(Arc<FontLibrary>) -> ab::DecoratedTextLoad,
    frames: u64,
    frame: fn(&mut ab::DecoratedTextLoad, u64) -> u64,
) -> u64 {
    let mut load = make(Arc::new(kui_text::testing::plex_sans()));
    // Every price's shape and every name's cuts made.
    for k in 1..=u64::from(ALLOC_WARM_UP).max(64) {
        load.frame(k);
    }
    let before = Snapshot::now();
    drop(std::hint::black_box(Box::new(0_u64)));
    assert_eq!(
        Snapshot::now().since(before).allocs(),
        1,
        "the counter counts"
    );
    let before = Snapshot::now();
    for k in 1..=frames {
        std::hint::black_box(frame(&mut load, k));
    }
    Snapshot::now().since(before).allocs()
}

/// Struck prices ticking and underlined names painting again, their
/// underline pieces as their shape keeps them: nothing allocates (no
/// list, no buffer a call).
#[test]
fn decorated_text_floor() {
    let allocs = decorated_text(120, ab::DecoratedTextLoad::frame);
    assert_eq!(allocs, 0, "allocation floor: {allocs} allocations");
}

/// Planted: prices no frame showed before, each shaped: the floor sees the
/// shapes' allocations.
#[test]
#[should_panic(expected = "allocation floor")]
fn decorated_text_floor_control() {
    let allocs = decorated_text(120, ab::DecoratedTextLoad::frame_unseen);
    assert_eq!(allocs, 0, "allocation floor: {allocs} allocations");
}

/// `core/layout_text_paint_1k`'s window: the same labels painting plain
/// shaped text allocate nothing either.
#[test]
fn plain_painted_text_floor() {
    let allocs = window_text(
        ab::DecoratedTextLoad::plain,
        120,
        ab::DecoratedTextLoad::frame,
    );
    assert_eq!(allocs, 0, "allocation floor: {allocs} allocations");
}

/// Planted: the plain twin's unseen prices allocate, and its floor sees
/// them.
#[test]
#[should_panic(expected = "allocation floor")]
fn plain_painted_text_floor_control() {
    let allocs = window_text(
        ab::DecoratedTextLoad::plain,
        120,
        ab::DecoratedTextLoad::frame_unseen,
    );
    assert_eq!(allocs, 0, "allocation floor: {allocs} allocations");
}

/// Settled and owed amounts ticking from their numeric table
/// (`core/numeric_decorated_1k` and its 2x twin), the owed ones'
/// underlines cut from extents held with their style: nothing allocates.
#[test]
fn numeric_decorated_floor() {
    for scale in [1.0, 2.0] {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut load = ab::NumericDecoratedLoad::new(fonts, scale);
        for k in 1..=u64::from(ALLOC_WARM_UP).max(64) {
            load.frame(k);
        }
        let before = Snapshot::now();
        drop(std::hint::black_box(Box::new(0_u64)));
        assert_eq!(
            Snapshot::now().since(before).allocs(),
            1,
            "the counter counts"
        );
        let before = Snapshot::now();
        for k in 1..=120 {
            std::hint::black_box(load.frame(k));
        }
        let allocs = Snapshot::now().since(before).allocs();
        assert_eq!(
            allocs, 0,
            "allocation floor at {scale}x: {allocs} allocations"
        );
    }
}

/// The paint floor's window: a chart-shaped desk of quads and lines
/// ([`Desk`]) under the root, after its first frame, with its reserves when
/// `reserves`; and the tick that moves it on.
fn desk(reserves: bool) -> (Harness, Desk, impl FnMut(&mut Harness)) {
    let mut harness = Harness::new(Env::PANEL, ());
    let (tick, tx) = harness.latest(0_u64);
    let (pulse, _pulse) = harness.latest(0_u64);
    let root = harness.root();
    let desk = harness
        .edit(|lease| Desk::mount(lease, root, &tick, &pulse, reserves))
        .expect("the desk fits the window");
    harness.step();
    (harness, desk, ticks(tx))
}

/// The kinds of `node`'s stored records, in recording order.
fn kinds(harness: &Harness, node: NodeId) -> Vec<KindId> {
    let stored = harness
        .core()
        .phases()
        .stored_segment(node)
        .expect("a painting node");
    stored.records.iter().map(|(kind, _)| *kind).collect()
}

/// Each tick re-records each chart's live chunk and moves the crosshair;
/// in the counted ticks the grid grows from 5 to 9 lines and the strip
/// from 42 to 43 quads, within their reserves: nothing allocates.
#[test]
fn paint_floor() {
    let (mut harness, desk, tick) = desk(true);
    let before = harness.core().phases().paint_stats();
    harness.assert_no_allocs(120, tick);
    let after = harness.core().phases().paint_stats();
    // The scene did what it is there for: the nodes grew, every tick wrote
    // the live chunks and the crosshair's origin row, and no chunk moved,
    // drew past its reserve or grew the scratch.
    assert_eq!(kinds(&harness, desk.grid), [KindId::Line; 9]);
    assert_eq!(kinds(&harness, desk.strip), [KindId::Quad; 43]);
    let ticks = u64::from(ALLOC_WARM_UP + 120);
    assert!(after.writes - before.writes >= u64::from(ab::CHARTS) * ticks);
    assert!(after.origin_writes - before.origin_writes >= ticks);
    assert_eq!(
        (
            after.chunk_moves,
            after.over_reserve,
            after.scratch_grows,
            after.pages
        ),
        (
            before.chunk_moves,
            before.over_reserve,
            before.scratch_grows,
            before.pages
        )
    );
}

/// Planted: the same desk with no reserves declared. A chunk that
/// outgrows its class is served from the store's free lists or its last
/// page, which allocate nothing; the scratch does, once, when the strip's
/// 43rd quad takes it past what any Paint before it drew. The floor sees
/// that one allocation, and the painter's counts say it is the scratch's.
#[test]
fn paint_floor_control() {
    let (mut harness, _desk, tick) = desk(false);
    let before = harness.core().phases().paint_stats();
    let floor = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        harness.assert_no_allocs(120, tick);
    }));
    let failure = floor.expect_err("the floor sees the allocation");
    let message = failure.downcast_ref::<String>().map_or("", String::as_str);
    assert!(
        message.contains("allocation floor: 120 frames allocated 1 times on the app side"),
        "{message}"
    );
    let after = harness.core().phases().paint_stats();
    assert_eq!(after.scratch_grows - before.scratch_grows, 1, "{after:?}");
    assert_eq!(after.pages, before.pages, "no page was made");
    assert!(
        after.chunk_moves > before.chunk_moves,
        "chunks outgrew their class"
    );
}

/// A steady tick writes no edge: 31 readers re-run, their reads unchanged.
#[test]
fn edge_floor() {
    let (mut harness, _count, tx) = counting(31, 31);
    harness.assert_no_edge_writes(120, ticks(tx));
}

/// Planted: a reader whose reads alternate in order.
#[test]
#[should_panic(expected = "edge floor")]
fn edge_floor_control() {
    let (mut harness, count, tx) = counting(31, 31);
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
    let (mut harness, _count, tx) = counting(31, 31);
    harness.assert_visits(120, 32, ticks(tx));
}

/// Planted: one reader over the bound.
#[test]
#[should_panic(expected = "visit floor")]
fn visit_floor_control() {
    let (mut harness, _count, tx) = counting(32, 32);
    harness.assert_visits(120, 32, ticks(tx));
}

/// The visits a tick counts follow what changed, not the tree: 31
/// readers among 1,000, 10,000 and 100,000 nodes.
#[test]
fn visits_do_not_grow_with_the_tree() {
    for nodes in [1_000, 10_000, 100_000] {
        let (mut harness, _count, tx) = counting(31, nodes);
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

kui_core::state! {
    /// The memo floors' state: a counter, a second cell, and one memo.
    struct Counted {
        count: Latest<u64>,
        other: Local<u64>,
        memo: Memo<u64>,
    }
}

/// A memo of the memo floors'.
type MemoFn = fn(&Rd<'_, lane::Memo>, StateId<Counted>) -> u64;

/// Whether the counter reached its end: never, so a recompute is always
/// equal.
fn at_end(rd: &Rd<'_, lane::Memo>, st: StateId<Counted>) -> u64 {
    u64::from(rd.latest(&rd.state(st).count) == u64::MAX)
}

/// The counter's parity: new every tick.
fn count_parity(rd: &Rd<'_, lane::Memo>, st: StateId<Counted>) -> u64 {
    rd.latest(&rd.state(st).count) % 2
}

/// The counter's parity, reading the second cell on even counts: the
/// memo's reads differ every tick.
fn alternating(rd: &Rd<'_, lane::Memo>, st: StateId<Counted>) -> u64 {
    let counted = rd.state(st);
    let count = rd.latest(&counted.count);
    if count.is_multiple_of(2) {
        let _ = rd.local(&counted.other);
    }
    count % 2
}

/// A Paint reader of the memo floors' memo.
struct MemoReader {
    st: StateId<Counted>,
    seen: u64,
}

impl Body for MemoReader {
    fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
        self.seen = *rd.memo(&rd.state(self.st).memo);
    }
}

/// A settled harness whose root holds `readers` Paint readers of one memo
/// of `f` over a counter, after their first frame; with the readers and
/// the counter's writer.
fn memo_counting(readers: usize, f: MemoFn) -> (Harness, Vec<NodeId>, LatestTx<u64>) {
    let config = Config {
        nodes: readers + 1,
        ..Config::default()
    };
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    let (count, tx) = harness.latest(0);
    let root = harness.root();
    let nodes = harness.edit(|lease| {
        let st = lease.insert_state(|cx| Counted {
            count,
            other: cx.local(0),
            memo: cx.memo(f),
        });
        (0..readers)
            .map(|_| {
                let reader = MemoReader { st, seen: u64::MAX };
                lease
                    .mount(Some(root), At::End, painting(1), reader)
                    .expect("a mount")
            })
            .collect()
    });
    harness.step();
    (harness, nodes, tx)
}

/// A memo's equal recompute runs none of its readers: 31 Paint readers of
/// a memo over the ticking counter whose value never changes, one memo run
/// and the ingest a tick (the bound of 2).
#[test]
fn memo_visit_floor() {
    let (mut harness, _readers, tx) = memo_counting(31, at_end);
    let mut tick = ticks(tx);
    harness.assert_visits(120, 2, &mut tick);
    // The readers were check-dirty, and each pop skipped them.
    tick(&mut harness);
    assert_eq!(harness.step().visits.check_skips(), 31);
}

/// Planted: a memo whose value changes every tick, so its 31 readers run.
#[test]
#[should_panic(expected = "visit floor")]
fn memo_visit_floor_control() {
    let (mut harness, _readers, tx) = memo_counting(31, count_parity);
    harness.assert_visits(120, 2, ticks(tx));
}

/// A memo over a ticking source writes no edge on a steady tick: its 31
/// readers run each tick, and its reads and theirs are unchanged.
#[test]
fn memo_edge_floor() {
    let (mut harness, _readers, tx) = memo_counting(31, count_parity);
    harness.assert_no_edge_writes(120, ticks(tx));
}

/// Planted: a memo whose reads differ every tick.
#[test]
#[should_panic(expected = "edge floor")]
fn memo_edge_floor_control() {
    let (mut harness, _readers, tx) = memo_counting(31, alternating);
    harness.assert_no_edge_writes(120, ticks(tx));
}

/// Two check-dirty readers of one memo both run each tick it changes, and
/// see its new value: the first validates it, and the upgrade walk makes
/// the second definite.
fn assert_memo_readers(harness: &mut Harness, readers: &[NodeId], tx: LatestTx<u64>) {
    let mut tick = ticks(tx);
    for frame in 0..120_u64 {
        tick(harness);
        let step = harness.step();
        let seen: Vec<u64> = readers
            .iter()
            .map(|&node| harness.body::<MemoReader>(node).expect("a reader").seen)
            .collect();
        let parity = (frame + 1) % 2;
        assert!(
            step.visits.lane(PAINT) == 2 && seen == [parity; 2],
            "memo reader floor: tick {frame} ran {} Paint readers of 2 and they saw {seen:?}, \
             not {parity}: {step:?}",
            step.visits.lane(PAINT)
        );
    }
}

#[test]
fn memo_reader_floor() {
    let (mut harness, readers, tx) = memo_counting(2, count_parity);
    assert_memo_readers(&mut harness, &readers, tx);
}

/// Planted: the upgrade walk passes the node readers by
/// ([`MemoMutant::SkipCheck`]), so the second reader is skipped.
#[test]
#[should_panic(expected = "memo reader floor")]
fn memo_reader_floor_control() {
    let (mut harness, readers, tx) = memo_counting(2, count_parity);
    harness
        .core_mut()
        .phases_mut()
        .plant_memos(MemoMutant::SkipCheck);
    assert_memo_readers(&mut harness, &readers, tx);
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
            let _ = rd.latest(other);
        }
        if let Some(count) = &self.count {
            height += (rd.latest(count) % 4) as f32;
        }
        if let Some((other, first)) = &self.alternate
            && first.get()
        {
            let _ = rd.latest(other);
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

/// One of the text paint allocation floor's 300 warm labels: reads `tick` in
/// Paint so every frame re-records its text via `PaintCx::text`; when `miss`
/// is set, formats the ticking value itself so every frame misses the shape
/// cache and allocates (positive control).
struct TextFloorLabel {
    index: u32,
    style: StyleId,
    tick: Latest<u64>,
    miss: bool,
}

impl Body for TextFloorLabel {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.text_args(format_args!("Label {:03}", self.index), self.style)
            .size
    }

    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        let tick = rd.latest(&self.tick);
        let paint = kui_records::Paint::slot(1);
        if self.miss {
            cx.text(
                [0.0, 0.0],
                format_args!("Tick {tick}"),
                self.style,
                Align2::LEFT_TOP,
                paint,
            );
        } else {
            cx.text(
                [0.0, 0.0],
                format_args!("Label {:03}", self.index),
                self.style,
                Align2::LEFT_TOP,
                paint,
            );
        }
    }
}

fn text_paint_harness(miss_last: bool) -> (Harness, impl FnMut(&mut Harness)) {
    const LABELS: usize = 300;
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(13.0).max_lines(1));
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let config = Config {
        nodes: LABELS + 2,
        ..Config::default()
    }
    .with_text(TextConfig::new(fonts, styles));
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    let (tick, tx) = harness.latest(0_u64);
    let root = harness.root();
    harness.edit(|lease| {
        let col = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(1)),
                Flex::column(),
            )
            .expect("column mount");
        let spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(16),
            ..painting(1)
        };
        for index in 0..LABELS {
            lease
                .mount(
                    Some(col),
                    At::End,
                    spec,
                    TextFloorLabel {
                        index: index as u32,
                        style,
                        tick: tick.clone(),
                        miss: miss_last && index + 1 == LABELS,
                    },
                )
                .expect("label mount");
        }
    });
    harness.step();
    (harness, ticks(tx))
}

/// 300 warm equal text labels re-recording via `PaintCx::text` every frame:
/// zero heap allocations, zero new shapes, zero new glyph slots, and every
/// equal label cut off.
#[test]
fn paint_text_floor() {
    let (mut harness, mut tick) = text_paint_harness(false);
    let paint_before = harness.core().phases().paint_stats();
    let slots_before = harness.core().phases().slot_stats().unwrap();
    let shapes_before = harness
        .core_mut()
        .phases_mut()
        .text_mut()
        .unwrap()
        .shape_invocations();

    harness.assert_no_allocs(120, &mut tick);

    let paint_after = harness.core().phases().paint_stats();
    let slots_after = harness.core().phases().slot_stats().unwrap();
    let shapes_after = harness
        .core_mut()
        .phases_mut()
        .text_mut()
        .unwrap()
        .shape_invocations();
    assert_eq!(
        paint_after.writes, paint_before.writes,
        "equal text cut off"
    );
    assert_eq!(
        (slots_after.assigned, slots_after.resets, slots_after.full),
        (slots_before.assigned, 0, 0),
        "no new slots on steady frames"
    );
    assert_eq!(shapes_after, shapes_before, "no shapes on warm frames");
    // Anchor: verify a tick actually runs Paint on all 300 labels.
    tick(&mut harness);
    let step = harness.step();
    assert_eq!(step.visits.lane(PAINT), 300, "{step:?}");
}

/// Planted control: one label formats an ever-increasing tick, missing the
/// shape cache and allocating, which the allocation floor catches.
#[test]
#[should_panic(expected = "allocation floor")]
fn paint_text_floor_control() {
    let (mut harness, tick) = text_paint_harness(true);
    harness.assert_no_allocs(120, tick);
}

/// One of the numeric changed-price floor's 300 ticking labels: every frame
/// draws a brand-new never-before-seen price via `PaintCx::numeric` (0 shapes,
/// 0 heap allocations, 0 new glyph slots once digits are warm).
struct NumericFloorLabel {
    index: u32,
    style: StyleId,
    tick: Latest<u64>,
}

impl Body for NumericFloorLabel {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(64.0, 20.0)
    }

    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        let tick = rd.latest(&self.tick);
        // Brand-new 6-char price (`100.00`..`975.00`) every frame across all
        // 300 labels (36,000+ unique strings over 120 frames, never hitting the
        // shape cache; `2.91` stride covers all digits 0..=9 in every column
        // during warmup).
        let price = 100.0 + f64::from(self.index) * 2.91 + (tick as f64) * 0.01;
        cx.numeric(
            [64.0, 10.0],
            Num::fixed(price, 2),
            self.style,
            Align2::RIGHT_CENTER,
            kui_records::Paint::slot(1),
        );
    }
}

fn numeric_paint_harness(fallback_last: bool) -> (Harness, impl FnMut(&mut Harness)) {
    const LABELS: usize = 300;
    let mut styles = DeclaredStyles::new();
    let numeric_style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Numeric),
    );
    let fallback_style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .shaping(TextShaping::Advanced),
    );
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let library = Arc::clone(&fonts);
    let config = Config {
        nodes: LABELS + 2,
        ..Config::default()
    }
    .with_text(TextConfig::new(fonts, styles));
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    // Wait for TL4's background numeric worker to land the table before the
    // measured steady phase begins, on the load-proof wait (F-419): it
    // counts active ticks, not wall time, and starts its proof budget only
    // once the worker has begun proving, so neither a quiet window's fence
    // nor a worker queued behind the machine's builds fails a floor (F-510).
    {
        let engine = harness
            .core_mut()
            .phases_mut()
            .text_mut()
            .expect("window has text");
        kui_text::testing::wait_for_numeric_worker(
            &library,
            || {
                engine.drain_numeric();
                engine.numeric(numeric_style).map(|_| ())
            },
            "numeric table did not land for numeric_paint_harness",
        );
    }
    let (tick, tx) = harness.latest(0_u64);
    let root = harness.root();
    harness.edit(|lease| {
        let col = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(1)),
                Flex::column(),
            )
            .expect("column mount");
        let spec = MountSpec {
            reserve: RecordReserve::NONE.glyph_run(16),
            ..painting(1)
        };
        for index in 0..LABELS {
            let style = if fallback_last && index + 1 == LABELS {
                fallback_style
            } else {
                numeric_style
            };
            lease
                .mount(
                    Some(col),
                    At::End,
                    spec,
                    NumericFloorLabel {
                        index: index as u32,
                        style,
                        tick: tick.clone(),
                    },
                )
                .expect("label mount");
        }
    });
    // Warm up every digit/subpixel-bin slot across 10 initial ticks.
    let mut step_tick = ticks(tx);
    harness.step();
    for _ in 0..10 {
        step_tick(&mut harness);
        harness.step();
    }
    (harness, step_tick)
}

/// 300 numeric labels ticking to brand-new never-before-seen prices every frame
/// for 120 frames (36,000 unique prices): zero heap allocations, zero shapes,
/// zero new glyph slot assignments, and all 300 segments genuinely rewritten
/// each tick.
#[test]
fn paint_numeric_changed_price_floor() {
    let (mut harness, mut tick) = numeric_paint_harness(false);
    let paint_before = harness.core().phases().paint_stats();
    let slots_before = harness.core().phases().slot_stats().unwrap();
    let shapes_before = harness
        .core_mut()
        .phases_mut()
        .text_mut()
        .unwrap()
        .shape_invocations();

    harness.assert_no_allocs(120, &mut tick);

    let paint_after = harness.core().phases().paint_stats();
    let slots_after = harness.core().phases().slot_stats().unwrap();
    let shapes_after = harness
        .core_mut()
        .phases_mut()
        .text_mut()
        .unwrap()
        .shape_invocations();
    assert_eq!(shapes_after, shapes_before, "changed prices shape nothing");
    assert_eq!(
        (slots_after.assigned, slots_after.resets, slots_after.full),
        (slots_before.assigned, 0, 0),
        "changed prices assign no new glyph slots once warm"
    );
    assert!(
        paint_after.writes >= paint_before.writes + 300 * 120,
        "every ticking numeric label must actually repaint and write each frame"
    );
    // Anchor: verify one tick runs Paint on all 300 labels and 0 Measure.
    tick(&mut harness);
    let step = harness.step();
    assert_eq!(step.visits.lane(MEASURE), 0, "{step:?}");
    assert_eq!(step.visits.lane(PAINT), 300, "{step:?}");
}

/// Planted control: one ticking numeric label uses a non-numeric style
/// (`TextShaping::Advanced`), falling back to `TextEngine::shape` on every
/// brand-new price and allocating, which the allocation floor catches.
#[test]
#[should_panic(expected = "allocation floor")]
fn paint_numeric_changed_price_floor_control() {
    let (mut harness, tick) = numeric_paint_harness(true);
    harness.assert_no_allocs(120, tick);
}
