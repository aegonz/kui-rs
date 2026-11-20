//! The floors, each with a planted-failure control.

use kui_app::testing::{Env, Harness};
use kui_core::cells::{Latest, LatestTx};
use kui_core::node::{LaneBits, MountSpec, NodeKind};
use kui_core::phase::{Body, Config, PAINT, PaintCx, Rd, lane::Paint};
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
    let config = Config {
        nodes: nodes + 1,
        ..Config::default()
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

#[test]
fn allocation_floor() {
    let (mut harness, _count, tx) = ticker(4, 4);
    harness.assert_no_allocs(120, ticks(tx));
}

/// Planted: a Paint that allocates.
#[test]
#[should_panic(expected = "allocation floor")]
fn allocation_floor_control() {
    let (mut harness, count, tx) = ticker(4, 4);
    let mut reader = Reader::new(count);
    reader.allocates = true;
    mount(&mut harness, reader);
    harness.assert_no_allocs(120, ticks(tx));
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
