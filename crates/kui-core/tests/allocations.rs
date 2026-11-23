//! Stores, drains, reads and the inbox in steady state allocate nothing,
//! counted by `kui-counters`' allocator for the measuring thread (other
//! tests running beside it do not reach its counts). Each test warms up
//! first: a value's first buffers, the slots' first payloads, the rows'
//! first reads.
//!
//! The positive control plants one allocation in a measured region and
//! sees it counted, so a zero is a reading, not a counter that never moves.
//! The mount churn floor has its own control, a body whose box allocates.

use kui_core::ab::{CellStore, CellStoreEqual, LayoutLoad, LayoutStep};
use kui_core::cells::{Changes, Latest, Rows, Shared, writer_waits};
use kui_core::inbox::{Budget, Inbox, Overflow};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeKind};
use kui_core::phase::{BUILD, Body, BuildCx, Config, Phases, Rd, lane};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::FrameDelta;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Allocations `f` makes on this thread.
fn allocations(f: impl FnOnce()) -> u64 {
    let before = Snapshot::now();
    f();
    Snapshot::now().since(before).allocs()
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let planted = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn cell_stores_drains_and_reads_allocate_nothing() {
    let changes = Changes::new(64, || {});
    let (latest, mut latest_tx) = Latest::new(&changes, (0.0_f64, 0_u64));
    let (shared, mut shared_tx) = Shared::new(&changes, vec![0_u32; 256]);
    let refill = |k: u32| {
        move |old: Option<Vec<u32>>| {
            let mut v = old.unwrap_or_else(|| Vec::with_capacity(256));
            v.clear();
            v.resize(256, k);
            v
        }
    };
    let mut rows = Rows::new(&changes);
    let mut frame = |k: u32| {
        latest_tx.store((f64::from(k), u64::from(k)));
        shared_tx.store_with(refill(k));
        rows.take(|_| {});
        assert_eq!(rows.shared(&shared)[0], k);
        assert_eq!(rows.latest(&latest).1, u64::from(k));
    };
    for k in 0..8 {
        frame(k);
    }
    let measured = allocations(|| {
        for k in 8..1_000 {
            frame(k);
        }
    });
    assert_eq!(measured, 0);
}

/// The drain's bar: 4,096 cells (half `Latest`, half `Shared`) all
/// changed every frame, captured and read twice. Nothing allocates, and
/// the window's claims never leave a store without a slot: one window
/// holds one claim per cell between drains, and each cell has a slot to
/// spare. Writer and drain share this thread, so a store that found no
/// slot would yield for ever (the test would hang, not fail); the counter
/// is asserted so a wait that did end would still show.
#[test]
fn a_drain_of_4096_changed_cells_allocates_nothing_and_no_writer_waits() {
    let changes = Changes::new(4_096, || {});
    // No starting value equals a later store, which would skip it.
    let (latest, mut latest_tx): (Vec<_>, Vec<_>) =
        (0..2_048).map(|_| Latest::new(&changes, u64::MAX)).unzip();
    let (shared, mut shared_tx): (Vec<_>, Vec<_>) = (0..2_048)
        .map(|_| Shared::new(&changes, [u64::MAX; 8]))
        .unzip();
    let mut rows = Rows::new(&changes);
    let mut frame = |k: u64| {
        for tx in &mut latest_tx {
            tx.store(k);
        }
        for tx in &mut shared_tx {
            tx.store([k; 8]);
        }
        let mut reported = 0;
        rows.take(|_| reported += 1);
        assert_eq!(reported, 4_096);
        for _ in 0..2 {
            assert!(latest.iter().all(|cell| rows.latest(cell) == k));
            assert!(shared.iter().all(|cell| rows.shared(cell)[7] == k));
        }
    };
    for k in 1..8 {
        frame(k);
    }
    let waits = writer_waits();
    let measured = allocations(|| {
        for k in 8..200 {
            frame(k);
        }
    });
    assert_eq!((measured, writer_waits() - waits), (0, 0));
}

/// The timing check's `core/cell_store` frame: a local's edit and its
/// mark, a store of each off-thread cell, an inbox burst, the drain and a
/// read of each.
#[test]
fn the_cell_store_frame_allocates_nothing() {
    let mut store = CellStore::new();
    for k in 0..8 {
        store.frame(k);
    }
    let measured = allocations(|| {
        for k in 8..1_000 {
            store.frame(k);
        }
    });
    assert_eq!(measured, 0);
}

/// The timing check's `core/cell_store_equal` frame: an equal store of
/// each value cell, the empty drain and a read of each.
#[test]
fn the_equal_cell_store_frame_allocates_nothing() {
    let mut store = CellStoreEqual::new();
    for k in 0..8 {
        store.frame(k);
    }
    let measured = allocations(|| {
        for k in 8..1_000 {
            store.frame(k);
        }
    });
    assert_eq!(measured, 0);
}

/// The timing check's `core/layout_*` frames: a bar's width change in a
/// `Flex` row, and a resize that lays out every row, once warm.
#[test]
fn the_layout_frames_allocate_nothing() {
    for step in [LayoutStep::Leaf, LayoutStep::Resize] {
        let mut load = LayoutLoad::new(step);
        for k in 1..8 {
            load.frame(k);
        }
        let measured = allocations(|| {
            for k in 8..1_000 {
                load.frame(k);
            }
        });
        assert_eq!(measured, 0, "{step:?}");
    }
}

#[test]
fn a_steady_inbox_burst_allocates_nothing() {
    let changes = Changes::new(8, || {});
    let (mut ticks, tick_tx) = Inbox::new(&changes, 256, Overflow::Block);
    let (mut pages, mut page_tx) = Inbox::new(&changes, 8, Overflow::Block);
    let mut total = 0_u64;
    let mut burst = |round: u64| {
        for k in 0..200 {
            tick_tx.push((round, k)).unwrap();
        }
        for page in 0..8 {
            page_tx
                .push_with(|rows: &mut Vec<u64>| {
                    rows.clear();
                    rows.extend((0..500).map(|row| round + page + row));
                })
                .unwrap();
        }
        changes.take(|_| {});
        ticks.drain(Budget::UNLIMITED, |(_, k)| total += *k);
        pages.drain(Budget::events(8), |rows| total += rows[499]);
    };
    // Two rounds fill both buffers' slots; a third gives the producer its
    // spare page.
    for round in 0..3 {
        burst(round);
    }
    let measured = allocations(|| {
        for round in 3..200 {
            burst(round);
        }
    });
    assert_eq!(measured, 0);
    assert!(total > 0);
}

/// A body whose box allocates: the mount churn floor's control.
struct Boxed(#[expect(dead_code, reason = "its size is what makes its box allocate")] u64);

impl Body for Boxed {}

/// Mounts and unmounts between two frames, under the root of a window at
/// 16 nodes after its first frame and a warm-up burst of 64 (the work
/// lists', the hit queue's, the unmount's and the Measure log stack's
/// first buffers): the allocations of each burst of `bursts`, a burst
/// being that many pairs and then a frame. By turns a pair is a `POINTER`
/// child, a child with two children of its own, an `OVERLAY` root, and a
/// child with 40 children (past the hit index's 32, so it is queued for
/// an index). With `semantics` on, every mount also lists Semantics
/// (F-230).
fn mount_churn<B: Body>(bursts: &[usize], semantics: bool, body: impl Fn() -> B) -> Vec<u64> {
    let config = Config {
        nodes: 16,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, ());
    phases.set_viewport(800, 600, 1.0);
    phases.set_semantics(semantics);
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    let plain = MountSpec::new(NodeKind::new(1));
    let burst = |phases: &mut Phases, delta: &mut FrameDelta, pairs: usize| {
        let mut lease = phases.lease();
        let root = lease.root();
        for k in 0..pairs {
            let (parent, spec) = match k % 4 {
                0 => (
                    Some(root),
                    MountSpec {
                        flags: NodeFlags::POINTER,
                        ..plain
                    },
                ),
                2 => (
                    None,
                    MountSpec {
                        flags: NodeFlags::OVERLAY,
                        ..plain
                    },
                ),
                _ => (Some(root), plain),
            };
            let id = lease.mount(parent, At::End, spec, body()).expect("a mount");
            for _ in 0..children(k) {
                lease
                    .mount(Some(id), At::End, plain, body())
                    .expect("a child");
            }
            lease.unmount(id).expect("mounted");
        }
        phases.frame(false, delta);
        delta.reset();
    };
    burst(&mut phases, &mut delta, 64);
    bursts
        .iter()
        .map(|&pairs| allocations(|| burst(&mut phases, &mut delta, pairs)))
        .collect()
}

/// The children pair `k` of [`mount_churn`] mounts under its node.
const fn children(k: usize) -> usize {
    match k % 4 {
        1 => 2,
        3 => 40,
        _ => 0,
    }
}

/// F-185: mounts and unmounts between two frames, many more than the
/// window has node slots, allocate nothing once it is warm. Each lane's
/// work list and the hit queue drop the entries of nodes gone before they
/// grow, so their size follows the nodes listed, not the churn.
#[test]
fn mount_churn_between_frames_allocates_nothing() {
    assert_eq!(mount_churn(&[400, 4_000, 40_000], false, || ()), [0, 0, 0]);
}

/// F-230: with Semantics on, a mount lists Semantics too, and that list
/// is bounded as the others are: the same churn allocates nothing.
#[test]
fn mount_churn_with_semantics_on_allocates_nothing() {
    assert_eq!(mount_churn(&[400, 4_000, 40_000], true, || ()), [0, 0, 0]);
}

/// The control: the same churn with a body whose box allocates counts one
/// allocation a mount, so the floor's zeros are readings.
#[test]
fn mount_churn_counts_a_planted_allocation() {
    let mounts = |pairs: usize| (0..pairs).map(|k| 1 + children(k) as u64).sum::<u64>();
    assert_eq!(
        mount_churn(&[400, 4_000], false, || Boxed(7)),
        [mounts(400), mounts(4_000)]
    );
}

/// A root whose Build names `outer` and, nested in each, `inner`: keys
/// it reverses in place before each frame, so every reconcile, at both
/// depths, builds its index.
struct Nested {
    outer: Vec<u64>,
    inner: Vec<u64>,
}

impl Body for Nested {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let (outer, inner) = (&self.outer, &self.inner);
        cx.children(|kids| {
            for &key in outer {
                let child = kids.child(key, (), || ()).expect("a mount");
                let mut nested = kids.nest(child);
                for &key in inner {
                    nested.child(key, (), || ()).expect("a mount");
                }
            }
        });
    }
}

/// A window whose root is a [`Nested`] of 8 by 8, past its first frame
/// (whose reconciles mount, so build no index).
fn nested_window() -> (Phases, FrameDelta) {
    let root = Nested {
        outer: (0..8).collect(),
        inner: (0..8).collect(),
    };
    let mut phases = Phases::new(Config::default(), || {}, root);
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    (phases, delta)
}

/// Reverse the keys at both depths, and run a frame: 9 index builds.
fn reverse_nested(phases: &mut Phases, delta: &mut FrameDelta) {
    let builds = phases.index_builds();
    let mut lease = phases.lease();
    let root = lease.root();
    let nested = lease.body_mut::<Nested>(root).expect("the root");
    nested.outer.reverse();
    nested.inner.reverse();
    lease.dirty(root, LaneBits::from_bits(1 << BUILD));
    phases.frame(false, delta);
    delta.reset();
    assert_eq!(
        phases.index_builds(),
        builds + 9,
        "the root's and each child's"
    );
}

/// A warm Build that names a subtree in nested reconciles, each building
/// its index (one map a depth, reused), allocates nothing.
#[test]
fn a_warm_nested_reconcile_allocates_nothing() {
    let (mut phases, mut delta) = nested_window();
    for _ in 0..4 {
        reverse_nested(&mut phases, &mut delta);
    }
    let measured = allocations(|| {
        for _ in 0..100 {
            reverse_nested(&mut phases, &mut delta);
        }
    });
    assert_eq!(measured, 0);
}

/// The control: the first index builds, a depth and its map new, allocate.
#[test]
fn a_first_nested_index_build_allocates() {
    let (mut phases, mut delta) = nested_window();
    let first = allocations(|| reverse_nested(&mut phases, &mut delta));
    assert!(first > 0, "{first}");
}
