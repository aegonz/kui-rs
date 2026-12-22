//! Stores, drains, reads and the inbox in steady state allocate nothing,
//! counted by `kui-counters`' allocator for the measuring thread (other
//! tests running beside it do not reach its counts). Each test warms up
//! first: a value's first buffers, the slots' first payloads, the rows'
//! first reads.
//!
//! The positive control plants one allocation in a measured region and
//! sees it counted, so a zero is a reading, not a counter that never moves.
//! The mount churn floor has its own control, a body whose box allocates.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use kui_core::ab::{
    BoxedLoad, CellStore, CellStoreEqual, IconLoad, LayoutLoad, LayoutStep, PaintKind, PaintLoad,
    PaintWakeKind, PaintWakeLoad,
};
use kui_core::cells::{Changes, Latest, Local, Rows, Shared, writer_waits};
use kui_core::inbox::{Budget, Inbox, Never, Tail, TryPushError};
use kui_core::input::{Event, Handled, Input, Pending, Point, Stamp};
use kui_core::latest_map::LatestMap;
use kui_core::layout::{
    Align2, AlignSelf, BoxProps, Constraints, Cross, EdgeInsets, Flex, Main, ParentData, SelfAlign,
    Size, Stack, StackFit, Wrap,
};
use kui_core::node::{
    LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec,
};
use kui_core::overlay::{Anchor, Place, PopupSpec, Side};
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, EventCx, InitCx, MEASURE, MeasureCx, Memo, PAINT, PROPS, PaintCx,
    Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, KindId, Paint};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextStyle};
use kui_types::catalog::CatalogId;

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

/// The timing check's `core/paint_*` frames, after the floor's 16-frame
/// warm-up: a tick (the live chunks re-record, the crosshair moves, the
/// grid and the strip grow within their reserves), a pulse (every chunk
/// re-paints, the cutoff writes nothing), a FULL replay, and a tick that
/// is FULL (the live chunks' runs kept again in the chunks they had).
#[test]
fn the_paint_frames_allocate_nothing() {
    for kind in [
        PaintKind::Tick,
        PaintKind::Equal,
        PaintKind::Full,
        PaintKind::TickFull,
    ] {
        let mut load = PaintLoad::new(kind);
        for k in 0..16 {
            load.frame(k);
        }
        let measured = allocations(|| {
            for k in 16..200 {
                load.frame(k);
            }
        });
        assert_eq!(measured, 0, "{kind:?}");
    }
}

/// A thousand icons painted again in another ink (`core/icons_1k`): their
/// glyphs come from a table and keep their slots.
#[test]
fn warm_icons_paint_and_allocate_nothing() {
    let fonts = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(kui_text::testing::PLEX_SANS)
        .default_family(kui_text::testing::PLEX_SANS_FAMILY)
        .icon_sets(&[&kui_text::testing::TEST_ICONS])
        .build();
    let mut load = IconLoad::new(std::sync::Arc::new(fonts), CatalogId::TEST);
    for k in 1..16 {
        load.frame(k);
    }
    let measured = allocations(|| {
        for k in 16..200 {
            assert_eq!(load.frame(k), 1_000);
        }
    });
    assert_eq!(measured, 0);
}

/// Warm Paint wake frames (`core/paint_wake_*`, `core/paint_scroll`): a
/// wake fired, its Paint run and its next stored, one or 128 at a time,
/// one due among 128 pending, a scroll's view tests, alone or with 128
/// pending outside the port (the scoped walk, F-630), a resize's re-cull
/// beside one-shots in flight, and a move's of all 128, allocate nothing.
#[test]
fn the_paint_wake_frames_allocate_nothing() {
    for kind in [
        PaintWakeKind::Frame,
        PaintWakeKind::Many,
        PaintWakeKind::Sparse,
        PaintWakeKind::Scroll,
        PaintWakeKind::ScrollPending,
        PaintWakeKind::ScrollPlain,
        PaintWakeKind::ScrollOutside,
        PaintWakeKind::ResizePending,
        PaintWakeKind::MoveAll,
    ] {
        let mut load = PaintWakeLoad::new(kind);
        for k in 0..16 {
            load.frame(k);
        }
        let measured = allocations(|| {
            for k in 16..200 {
                load.frame(k);
            }
        });
        assert_eq!(measured, 0, "{kind:?}");
    }
}

/// The allocations of mounting 100 segment roots with `flags` under a
/// fresh window's root after its first frame, and of their frame.
fn hundred_roots(flags: NodeFlags) -> u64 {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    let spec = MountSpec {
        flags,
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    };
    allocations(|| {
        {
            let mut lease = phases.lease();
            let root = lease.root();
            for _ in 0..100 {
                lease.mount(Some(root), At::End, spec, ()).expect("a mount");
            }
        }
        phases.frame(false, &mut delta);
    })
}

/// A window's first 100 `WAKES` mounts allocate what 100 plain segment
/// roots do: the wake table is reserved with the window.
#[test]
fn wakes_mounts_allocate_as_plain_roots_do() {
    let plain = hundred_roots(NodeFlags::NONE);
    assert_eq!(hundred_roots(NodeFlags::WAKES), plain);
}

/// Segment roots mounted and unmounted between two frames, many more
/// times than the window has node slots, allocate no more than plain
/// nodes do: the painter drops the origin rows of the roots gone before
/// its list grows. (The mount path's own lists grow with the churn either
/// way.)
#[test]
fn root_churn_between_frames_grows_no_painter_list() {
    let churn = |spec: MountSpec| {
        let config = Config {
            nodes: 16,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(800, 600, 1.0);
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        delta.reset();
        let measured = allocations(|| {
            let mut lease = phases.lease();
            let root = lease.root();
            for _ in 0..400 {
                let id = lease.mount(Some(root), At::End, spec, ()).expect("a mount");
                lease.unmount(id).expect("mounted");
            }
        });
        phases.frame(false, &mut delta);
        measured
    };
    let plain = MountSpec::new(NodeKind::new(1));
    let root = plain.segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    assert_eq!(churn(root), churn(plain));
}

#[test]
fn a_steady_inbox_burst_allocates_nothing() {
    let changes = Changes::new(8, || {});
    let (mut ticks, tick_tx) = Inbox::new(&changes, 256, Never);
    let (mut pages, mut page_tx) = Inbox::new(&changes, 8, Never);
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

/// A chart feed's bar update (ADR-054 D6, amended): its indicator values
/// in a pooled buffer.
#[derive(Debug, Default)]
struct BarUpdate {
    key: u64,
    close: f64,
    values: Vec<f64>,
    hits: u64,
    event_flags: u32,
    last: bool,
}

/// An update folds into a waiting update of its bar, never across the
/// bar's last event: the two swap (so the buffers move, and the new one
/// goes back to the producer) and the flags OR.
fn merge_update(tail: &mut BarUpdate, new: &mut BarUpdate) -> bool {
    if tail.last || new.last || tail.key != new.key {
        return false;
    }
    let (hits, event_flags) = (tail.hits | new.hits, tail.event_flags | new.event_flags);
    std::mem::swap(tail, new);
    tail.hits = hits;
    tail.event_flags = event_flags;
    true
}

/// F-272: the allocations of `rounds` bursts after a warm-up of three, a
/// burst being 256 bar updates in eight runs of one bar (31 merging
/// updates and a last), half through `push_with` and half through
/// `try_push_with`, 256 latest-map writes and a four-key `set_all`, a
/// full inbox's refused `try_push`, its `poll_space` and the drain that
/// wakes it, then the window's take and the drains (the map's first cut
/// to 16 keys by its budget, the rest handed back and drained next). `fresh`: the control,
/// each update pushed with a new buffer.
fn merged_burst(rounds: u64, fresh: bool) -> u64 {
    let changes = Changes::new(8, || {});
    let (mut bars, mut bar_tx) = Inbox::new(&changes, 64, Tail(merge_update));
    let (mut book, book_tx) = LatestMap::<u32, (f64, u64)>::new(&changes, 128, (0.0, 0));
    let (mut waits, wait_tx) = Inbox::new(&changes, 2, Never);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut total = 0_u64;
    let mut burst = |round: u64| {
        for k in 0..256_u64 {
            let fill = |update: &mut BarUpdate| {
                update.key = round * 8 + k / 32;
                update.close = k as f64;
                update.values.clear();
                update.values.extend((0..8).map(|v| (k + v) as f64));
                update.hits = 1 << (k % 64);
                update.event_flags = 1 << (k % 8);
                update.last = k % 32 == 31;
            };
            if fresh {
                let mut update = BarUpdate {
                    values: Vec::with_capacity(8),
                    ..BarUpdate::default()
                };
                fill(&mut update);
                bar_tx.push(update).unwrap();
            } else if k % 2 == 0 {
                bar_tx.push_with(fill).unwrap();
            } else {
                bar_tx.try_push_with(fill).unwrap();
            }
            book_tx.set((k % 128) as u32, (k as f64, round)).unwrap();
        }
        book_tx
            .set_all(&[
                (1, (1.0, round)),
                (2, (2.0, round)),
                (3, (3.0, round)),
                (4, (4.0, round)),
            ])
            .unwrap();
        wait_tx.try_push(round).unwrap();
        wait_tx.try_push(round + 1).unwrap();
        assert_eq!(
            wait_tx.try_push(round + 2),
            Err(TryPushError::Full(round + 2))
        );
        assert!(wait_tx.poll_space(&mut cx).is_pending());
        changes.take(|_| {});
        waits.drain(Budget::UNLIMITED, |k| total += *k);
        assert!(
            wait_tx.poll_space(&mut cx).is_ready(),
            "the drain made space"
        );
        let drained = bars.drain(Budget::UNLIMITED, |update| {
            total += u64::from(update.hits.count_ones()) + update.values.len() as u64;
        });
        assert_eq!(drained.applied, 16, "eight runs of two events");
        let cut = book.drain(Budget::events(16), |key, (_, round)| {
            total += u64::from(key) + round
        });
        assert_eq!((cut.applied, cut.left), (16, 112), "the rest handed back");
        book.drain(Budget::UNLIMITED, |key, (_, round)| {
            total += u64::from(key) + round
        });
    };
    for round in 0..3 {
        burst(round);
    }
    let measured = allocations(|| {
        for round in 3..3 + rounds {
            burst(round);
        }
    });
    assert!(total > 0);
    measured
}

/// F-272: a steady burst merging at every push, through the blocking and
/// the non-blocking push, and a latest map's writes and drains, allocate
/// nothing on either side: a merge swaps the pooled buffers, and the map's
/// lists are sized to its keys.
#[test]
fn a_steady_merged_burst_and_latest_map_allocate_nothing() {
    assert_eq!(merged_burst(200, false), 0);
}

/// The control: the same burst with a new buffer for each update counts
/// one allocation an update, so the floor's zero is a reading.
#[test]
fn a_merged_burst_of_fresh_buffers_counts_them() {
    assert!(merged_burst(20, true) >= 20 * 256);
}

/// A body whose box allocates when it is not used again.
struct Boxed(#[expect(dead_code, reason = "its size is what makes its box allocate")] u64);

impl Body for Boxed {}

/// A body that allocates one time of its own: the mount churn floor's
/// control.
struct Allocates(#[expect(dead_code, reason = "held, not read")] Box<u64>);

impl Body for Allocates {}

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

/// The same churn with a body that has a size, so a box: the boxes
/// of the nodes that left hold the next ones.
#[test]
fn mount_churn_of_sized_bodies_allocates_nothing() {
    assert_eq!(
        mount_churn(&[400, 4_000, 40_000], false, || Boxed(7)),
        [0, 0, 0]
    );
}

/// The control: the same churn with a body that allocates one time counts
/// that one a mount, so the floors' zeros are readings.
#[test]
fn mount_churn_counts_a_planted_allocation() {
    let mounts = |pairs: usize| (0..pairs).map(|k| 1 + children(k) as u64).sum::<u64>();
    assert_eq!(
        mount_churn(&[400, 4_000], false, || Allocates(Box::new(7))),
        [mounts(400), mounts(4_000)]
    );
}

/// A child of the root with 200 leaves, each with a body `body` makes.
fn leaves<B: Body>(phases: &mut Phases, body: impl Fn() -> B) -> NodeId {
    let plain = MountSpec::new(NodeKind::new(1));
    let root = phases.root();
    let mut lease = phases.lease();
    let list = lease.mount(Some(root), At::End, plain, ()).expect("a list");
    for _ in 0..200 {
        lease
            .mount(Some(list), At::End, plain, body())
            .expect("a leaf");
    }
    list
}

/// The first unmount of a type's bodies allocates nothing either: the list
/// that keeps their boxes got its room as the boxes were made.
#[test]
fn a_types_first_unmount_allocates_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    // As many nodes of another type come and go first, for the walk's own
    // lists and the nodes' slots.
    for _ in 0..2 {
        let other = leaves(&mut phases, || ());
        owner_frame(&mut phases, &mut delta);
        phases.lease().unmount(other).expect("mounted");
        owner_frame(&mut phases, &mut delta);
    }
    let list = leaves(&mut phases, || Boxed(7));
    owner_frame(&mut phases, &mut delta);
    assert_eq!(
        allocations(|| {
            phases.lease().unmount(list).expect("mounted");
        }),
        0
    );
}

/// The `Leave`s [`Spot`]s heard.
static SPOT_LEAVES: AtomicU32 = AtomicU32::new(0);

/// A 100 x 100 leaf the pointer can hover; it counts its `Leave`s. Sized,
/// so its body is boxed: a kept body that did not go back to the pool would
/// allocate at the next mount.
struct Spot {
    _sized: u64,
}

impl Body for Spot {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(100.0, 100.0)
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Leave) {
            SPOT_LEAVES.fetch_add(1, Ordering::Relaxed);
        }
        Handled::No
    }
}

/// One round: mount a [`Spot`], move the pointer onto it, off and back,
/// then unmount it under the pointer; the host's re-test runs after each
/// frame.
fn hover_round(phases: &mut Phases, delta: &mut FrameDelta, pending: &mut Pending, now: Instant) {
    let root = phases.root();
    let spec = MountSpec {
        flags: NodeFlags::POINTER,
        ..MountSpec::new(NodeKind::new(1))
    };
    let spot = phases
        .lease()
        .mount(Some(root), At::End, spec, Spot { _sized: 7 })
        .expect("a spot");
    phases.frame(false, delta);
    delta.reset();
    phases.rehover(now);
    for (x, y) in [(50.0, 50.0), (500.0, 500.0), (50.0, 50.0)] {
        pending.push(Input::Move {
            at: Point::new(x, y),
            stamp: Stamp::at(now),
        });
        phases.dispatch(pending, now);
    }
    assert_eq!(phases.hovered().last(), Some(spot), "over the spot");
    phases.lease().unmount(spot).expect("mounted");
    phases.frame(false, delta);
    delta.reset();
    phases.rehover(now);
}

/// Hover changes and a hovered node's unmount allocate nothing once
/// warm: the flag's writes, the kept body and its `Leave`, and the list on
/// the window's cold side, whose room is made at its first use.
#[test]
fn hover_changes_and_hovered_unmounts_allocate_nothing_once_warm() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    let mut pending = Pending::new();
    let now = Instant::now();
    for _ in 0..4 {
        hover_round(&mut phases, &mut delta, &mut pending, now);
    }
    let before = SPOT_LEAVES.load(Ordering::Relaxed);
    let measured = allocations(|| {
        for _ in 0..100 {
            hover_round(&mut phases, &mut delta, &mut pending, now);
        }
    });
    assert_eq!(
        SPOT_LEAVES.load(Ordering::Relaxed) - before,
        200,
        "two a round: the move off and the unmount"
    );
    assert_eq!(measured, 0, "100 warm hover rounds allocated {measured}");
}

/// A mount the table refuses gives its body's box back: refused again and
/// again it allocates nothing, and the next good one takes the box.
#[test]
fn a_refused_mount_keeps_its_box() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::new();
    let plain = MountSpec::new(NodeKind::new(1));
    let root = phases.root();
    // Twice: a node's slot and the walk's lists, warm.
    let [_, gone] = [(); 2].map(|()| {
        let mut lease = phases.lease();
        let node = lease.mount(Some(root), At::End, plain, ()).expect("mounts");
        owner_frame(&mut phases, &mut delta);
        phases.lease().unmount(node).expect("mounted");
        owner_frame(&mut phases, &mut delta);
        node
    });
    let refuse = |phases: &mut Phases| {
        let refused = phases.lease().mount(Some(gone), At::End, plain, Boxed(7));
        assert!(refused.is_err(), "its parent left");
    };
    refuse(&mut phases);
    assert_eq!(
        allocations(|| {
            for _ in 0..100 {
                refuse(&mut phases);
            }
            let mut lease = phases.lease();
            lease
                .mount(Some(root), At::End, plain, Boxed(7))
                .expect("mounts");
        }),
        0
    );
}

kui_core::state! {
    /// An owner's own state, read by its Build.
    struct Ticks {
        n: Local<u64>,
    }
}

kui_core::state! {
    /// How many [`Ticker`]s the root names.
    struct Tickers {
        count: Local<u64>,
    }
}

/// A node that owns a [`Ticks`], made at its init, and reads it in Build.
#[derive(Default)]
struct Ticker {
    ticks: Option<StateId<Ticks>>,
}

impl Body for Ticker {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        self.ticks = cx.state(|s| Ticks { n: s.local(0) });
    }

    fn build(&mut self, rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
        if let Some(st) = self.ticks {
            let _ = *rd.local(&rd.state(st).n);
        }
    }
}

/// The root: names [`Tickers::count`] tickers, each mounted with `init`.
#[derive(Default)]
struct TickerList {
    st: Option<StateId<Tickers>>,
}

impl Body for TickerList {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let count = *rd.local(&rd.state(st).count);
        cx.children(|kids| {
            for key in 0..count {
                kids.child_with(
                    key,
                    MountSpec::new(NodeKind::new(1)).init(),
                    (),
                    Ticker::default,
                )
                .expect("a mount");
            }
        });
    }
}

fn owner_frame(phases: &mut Phases, delta: &mut FrameDelta) {
    phases.frame(false, delta);
    delta.reset();
}

/// Owned state: a warm Build of an owner, re-run by a write of its own
/// state, allocates nothing; nor does the first unmount of all of them,
/// their states freed in that frame (every list got its room at the
/// inits), nor mounting them again, each with a new state (in the boxes of
/// the ones that left).
#[test]
fn owned_state_warm_builds_unmounts_and_mounts_allocate_nothing() {
    const OWNERS: u64 = 32;
    let mut phases = Phases::new(Config::default(), || {}, TickerList::default());
    phases.set_viewport(800, 600, 1.0);
    let st = phases.lease().insert_state(|cx| Tickers {
        count: cx.local(OWNERS),
    });
    let root = phases.root();
    // One node goes first, for the unmount walk's own list.
    let plain = MountSpec::new(NodeKind::new(1));
    let mut lease = phases.lease();
    let one = lease
        .mount(Some(root), At::End, plain, ())
        .expect("a mount");
    lease.unmount(one).expect("mounted");
    phases
        .lease()
        .body_mut::<TickerList>(root)
        .expect("the root")
        .st = Some(st);
    let mut delta = FrameDelta::new();
    owner_frame(&mut phases, &mut delta);
    let first = phases
        .nodes()
        .children(root)
        .and_then(|kids| kids.first())
        .expect("a ticker");
    let ticks = phases
        .body::<Ticker>(first)
        .and_then(|ticker| ticker.ticks)
        .expect("made at its init");
    let tick = |phases: &mut Phases, delta: &mut FrameDelta| {
        phases
            .lease()
            .update(ticks, |t, marks| t.n.edit(marks, |n| *n += 1));
        owner_frame(phases, delta);
    };
    for _ in 0..2 {
        tick(&mut phases, &mut delta);
    }
    assert_eq!(
        allocations(|| tick(&mut phases, &mut delta)),
        0,
        "a warm Build of an owner"
    );

    let count = |phases: &mut Phases, delta: &mut FrameDelta, n: u64| {
        phases
            .lease()
            .update(st, |list, marks| list.count.set(marks, n));
        owner_frame(phases, delta);
    };
    let all = phases.state_count();
    let none = all - OWNERS as usize;
    for round in 0..3 {
        assert_eq!(
            allocations(|| count(&mut phases, &mut delta, 0)),
            0,
            "unmount {round} of every owner"
        );
        assert_eq!(phases.state_count(), none, "freed in the frame");
        assert_eq!(
            allocations(|| count(&mut phases, &mut delta, OWNERS)),
            0,
            "mount {round} of every owner"
        );
        assert_eq!(phases.state_count(), all, "made again");
    }
}

/// The first removal of states that own an inbox allocates nothing: the
/// inboxes' empty slots and the states' ids had their room as they were
/// made.
#[test]
fn a_first_removal_of_states_with_inboxes_allocates_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut made = Vec::new();
    for _ in 0..64 {
        let (inbox, _tx) = Inbox::<u64>::new(phases.changes(), 8, Never);
        let mut lease = phases.lease();
        let state = lease.insert_state(|cx| Ticks { n: cx.local(0) });
        lease.own_inbox(inbox, state, |_, _, _| {});
        made.push(state);
    }
    assert_eq!(
        allocations(|| {
            for &state in &made {
                let _ = phases.lease().remove_state(state);
            }
        }),
        0
    );
    let lease = phases.lease();
    assert!(made.iter().all(|&state| lease.state(state).is_none()));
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

kui_core::state! {
    /// A list's model: a value a row, and four memos over the first four
    /// values, which the rows read by turns.
    struct ListModel {
        values: Box<[Local<u64>]>,
        m0: Memo<u64>,
        m1: Memo<u64>,
        m2: Memo<u64>,
        m3: Memo<u64>,
    }
}

/// The model's values: past every row a test shows, so each new row reads
/// a value no row read before.
const LIST_VALUES: usize = 4_096;

fn value_memo<const I: usize>(rd: &Rd<'_, lane::Memo>, st: StateId<ListModel>) -> u64 {
    *rd.local(&rd.state(st).values[I])
}

/// The rows a [`ListRoot`] shows at once.
const LIST_ROWS: u64 = 16;

/// A list's root: its Build names the rows `first..first + LIST_ROWS`,
/// each keyed by its index, so a scroll remounts rows (as a list keyed by
/// identity does) and a row never rebinds.
struct ListRoot {
    st: StateId<ListModel>,
    first: u64,
    /// Every row reads value 0 and memo 0: the control list, whose edges
    /// never take a new source.
    fixed: bool,
    /// Every row also reads the next [`WIDE_READS`] rows' values: a row
    /// of another shape.
    wide: bool,
    /// The rows its last Build named, in order (room for them all, so a
    /// Build allocates nothing for it).
    rows: Vec<NodeId>,
}

impl Body for ListRoot {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let (st, first, fixed, wide) = (self.st, self.first, self.fixed, self.wide);
        let rows = &mut self.rows;
        rows.clear();
        cx.children(|kids| {
            for k in first..first + LIST_ROWS {
                let index = if fixed { 0 } else { k as usize % LIST_VALUES };
                let row = kids
                    .child_with(k, list_row_spec(), (), || ListRow { st, index, wide })
                    .expect("a row mounts");
                rows.push(row);
            }
        });
    }
}

/// The extra values a wide row reads: its Paint's fourteen reads take a
/// sixteen-entry forward span where a warm row's two took a two-entry one,
/// and a value read by up to thirteen rows a sixteen-entry reverse span
/// where it had one reader: classes no warm row used, past what the arenas
/// hold room for.
const WIDE_READS: usize = 12;

/// A list row's mount: a segment and room for its quad, so its Paint runs.
fn list_row_spec() -> MountSpec {
    MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 1),
        ..MountSpec::new(NodeKind::new(1))
    }
    .segment(SegmentSpec::default())
}

/// A list row: its Paint reads its value and one memo (by turns), and a
/// wide row the next [`WIDE_READS`] rows' values too.
struct ListRow {
    st: StateId<ListModel>,
    index: usize,
    wide: bool,
}

impl Body for ListRow {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let model = rd.state(self.st);
        let mut width = *rd.local(&model.values[self.index]);
        width += *rd.memo(match self.index % 4 {
            0 => &model.m0,
            1 => &model.m1,
            2 => &model.m2,
            _ => &model.m3,
        });
        if self.wide {
            for next in 1..=WIDE_READS {
                width += *rd.local(&model.values[(self.index + next) % LIST_VALUES]);
            }
        }
        cx.fill_rect([0.0, 0.0, 1.0 + width as f32, 1.0], Paint::slot(1));
    }
}

/// A window holding a [`ListRoot`] over a fresh model, past its first
/// frame, and the list's node. Beside the list, one wide row over values
/// the list never reaches: its first Paint warms the window's read log to
/// a wide row's reads, so the control below counts the edges' arenas and
/// not that log, and its spans stay held, so no wide class has a free one.
fn list_window(fixed: bool) -> (Phases, FrameDelta, NodeId) {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(800, 600, 1.0);
    let st = phases.lease().insert_state(|cx| ListModel {
        values: (0..LIST_VALUES).map(|_| cx.local(1)).collect(),
        m0: cx.memo(value_memo::<0>),
        m1: cx.memo(value_memo::<1>),
        m2: cx.memo(value_memo::<2>),
        m3: cx.memo(value_memo::<3>),
    });
    let mut lease = phases.lease();
    let root = lease.root();
    let list = lease
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            ListRoot {
                st,
                first: 0,
                fixed,
                wide: false,
                rows: Vec::with_capacity(LIST_ROWS as usize),
            },
        )
        .expect("the list mounts");
    lease
        .mount(
            Some(root),
            At::End,
            list_row_spec(),
            ListRow {
                st,
                index: LIST_VALUES - 1 - WIDE_READS,
                wide: true,
            },
        )
        .expect("the wide row mounts");
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    (phases, delta, list)
}

/// Scroll the list by `rows` (rows leave at the top, as many show at the
/// bottom; `LIST_ROWS` or more is a jump), optionally widening the rows
/// shown from then on, and run a frame.
fn scroll_list(phases: &mut Phases, delta: &mut FrameDelta, list: NodeId, rows: u64, wide: bool) {
    let mut lease = phases.lease();
    let body = lease.body_mut::<ListRoot>(list).expect("a list root");
    body.first += rows;
    body.wide = wide;
    lease.dirty(list, LaneBits::from_bits(1 << BUILD));
    phases.frame(false, delta);
    delta.reset();
}

/// How many reads each of the list's rows made in its last Paint.
fn row_reads(phases: &Phases, list: NodeId) -> Vec<usize> {
    let root = phases.body::<ListRoot>(list).expect("a list root");
    root.rows
        .iter()
        .map(|&row| phases.reads(row, PAINT).count())
        .collect()
}

/// Steps of 4 rows, a jump of the list's height and one of twice it, then
/// the same four times again, measured: the allocations of the measured
/// part. Four, so the entries a lost release would leak outgrow any room
/// the warm-up's last doubling left.
fn scrolled_list(fixed: bool) -> u64 {
    let (mut phases, mut delta, list) = list_window(fixed);
    let pass = |phases: &mut Phases, delta: &mut FrameDelta| {
        for _ in 0..24 {
            scroll_list(phases, delta, list, 4, false);
        }
        scroll_list(phases, delta, list, LIST_ROWS, false);
        scroll_list(phases, delta, list, 2 * LIST_ROWS, false);
        phases.check_edges().expect("the edges agree");
    };
    pass(&mut phases, &mut delta);
    let measured = allocations(|| {
        for _ in 0..4 {
            pass(&mut phases, &mut delta);
        }
    });
    assert_eq!(
        row_reads(&phases, list),
        [2; LIST_ROWS as usize],
        "every row's Paint read its value and a memo"
    );
    measured
}

/// K-edges (1.5) at the window's level: once warm, a list whose rows each
/// read a value no row read before (and a memo by turns) allocates nothing,
/// stepping and jumping, as the same list whose rows all read one value:
/// the read edges' arenas take the room the rows that left gave back, and
/// the rows' bodies their boxes. The test guards the edges' arenas, through
/// the allocations they make; the edges' own tests read the arenas' lengths.
#[test]
fn a_scrolled_lists_new_reads_allocate_nothing() {
    assert_eq!(scrolled_list(false), 0, "each row reads a new value");
    assert_eq!(scrolled_list(true), 0, "each row reads one value");
}

/// The control: after the same warm-up, rows of another shape (each also
/// reading the next [`WIDE_READS`] rows' values) take span classes the
/// warm rows never used, past the arenas' room, and the count sees them
/// grow (the read log is warm already: [`list_window`]'s wide row): the
/// equal counts above are a reading.
#[test]
fn a_scrolled_lists_new_row_shape_grows_the_edges() {
    let (mut phases, mut delta, list) = list_window(false);
    for _ in 0..24 {
        scroll_list(&mut phases, &mut delta, list, 4, false);
    }
    scroll_list(&mut phases, &mut delta, list, 2 * LIST_ROWS, false);
    let same = allocations(|| scroll_list(&mut phases, &mut delta, list, 2 * LIST_ROWS, false));
    assert_eq!(row_reads(&phases, list), [2; LIST_ROWS as usize]);
    let wide = allocations(|| scroll_list(&mut phases, &mut delta, list, 2 * LIST_ROWS, true));
    assert_eq!(
        row_reads(&phases, list),
        [2 + WIDE_READS; LIST_ROWS as usize],
        "every wide row read its value, a memo and the next rows' values"
    );
    assert!(
        wide > same,
        "a jump to wide rows allocates past a jump to rows like the warm ones: {wide} <= {same}"
    );
}

/// A label for the text floors: its number formatted into the window's
/// bytes and measured ([`MeasureCx::text_args`]), wrapping at its width.
struct Numbered(u32, StyleId);

impl Body for Numbered {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = cx.text_args(
            format_args!("Label number {} of the column", self.0),
            self.1,
        );
        if let Some(y) = size.first_baseline {
            cx.set_baseline(y);
        }
        size.size
    }
}

/// The text floors' root: its children in a column under a width it reads
/// from its own field, which a test sets between frames.
struct TextColumn(std::sync::Arc<std::sync::atomic::AtomicU32>);

impl Body for TextColumn {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let width = f32::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed));
        let c = Constraints {
            min: Size::ZERO,
            max: Size::new(width, f32::INFINITY),
        };
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, c);
            child = cx.next_sibling(at);
        }
        cx.constraints().max
    }
}

/// 300 labels at 1.5 under a column `width` wide, warmed.
fn text_window(
    width: &std::sync::Arc<std::sync::atomic::AtomicU32>,
) -> (Phases, FrameDelta, Vec<kui_core::node::NodeId>) {
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(14.0));
    let fonts = std::sync::Arc::new(kui_text::testing::plex_sans());
    let config = Config::default().with_text(TextConfig::new(fonts, styles));
    let mut phases = Phases::new(config, || {}, TextColumn(std::sync::Arc::clone(width)));
    phases.set_viewport(1600, 1200, 1.5);
    let mut lease = phases.lease();
    let root = lease.root();
    let labels = (0..300)
        .map(|k| {
            let spec = MountSpec::new(NodeKind::new(1));
            lease
                .mount(Some(root), At::End, spec, Numbered(k, style))
                .expect("a mount")
        })
        .collect();
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    (phases, delta, labels)
}

/// F-211a: a warm frame that measures 300 labels again at the same
/// constraints allocates nothing (each is a shape hit).
#[test]
fn re_measuring_warm_labels_allocates_nothing() {
    let width = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(200.0_f32.to_bits()));
    let (mut phases, mut delta, labels) = text_window(&width);
    let again = |phases: &mut Phases, delta: &mut FrameDelta| {
        let mut lease = phases.lease();
        for &label in &labels {
            lease.dirty(label, LaneBits::from_bits(1 << MEASURE));
        }
        phases.frame(false, delta);
        delta.reset();
    };
    again(&mut phases, &mut delta);
    let shapes = phases.text().expect("text").shape_invocations();
    assert_eq!(allocations(|| again(&mut phases, &mut delta)), 0);
    assert_eq!(phases.text().expect("text").shape_invocations(), shapes);
}

/// F-211a: resize steps over widths already seen allocate nothing; the
/// first step to a width not seen shapes the wrapped labels again and
/// allocates (the positive control). Beside the floor, the evictions: none,
/// since both widths' shapes fit the cache (F-211c).
#[test]
fn resizing_over_widths_already_seen_allocates_nothing() {
    let width = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(200.0_f32.to_bits()));
    let (mut phases, mut delta, _) = text_window(&width);
    let step = |phases: &mut Phases, delta: &mut FrameDelta, to: f32| {
        width.store(to.to_bits(), std::sync::atomic::Ordering::Relaxed);
        let mut lease = phases.lease();
        let root = lease.root();
        lease.dirty(root, LaneBits::from_bits(1 << MEASURE));
        phases.frame(false, delta);
        delta.reset();
    };
    let unseen = allocations(|| step(&mut phases, &mut delta, 120.0));
    assert!(unseen > 0, "a width not seen shapes: {unseen}");
    step(&mut phases, &mut delta, 200.0);
    step(&mut phases, &mut delta, 120.0);
    let seen =
        [200.0, 120.0, 200.0, 120.0].map(|to| allocations(|| step(&mut phases, &mut delta, to)));
    assert_eq!(seen, [0; 4]);
    // Beside the floor: the two widths' shapes all stay in the cache.
    let engine = phases.text_mut().expect("a window with text");
    assert_eq!(engine.evictions(), 0, "no shape evicted");
}

/// A child of [`Asking`]: its Measure asks for its Build
/// ([`MeasureCx::request_build`]) while its tier is not the one it built,
/// or always, and counts the answers.
struct Tiers {
    tier: u32,
    built: u32,
    always: bool,
    answers: std::cell::Cell<[u32; 2]>,
}

impl Body for Tiers {
    fn build(&mut self, _: &Rd<'_, lane::Build>, _: &mut BuildCx<'_>) {
        self.built = self.tier;
    }

    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.always || self.built != self.tier {
            let granted = cx.request_build();
            let [yes, no] = self.answers.get();
            self.answers.set(if granted {
                [yes + 1, no]
            } else {
                [yes, no + 1]
            });
            if granted {
                return Size::ZERO;
            }
        }
        cx.constraints()
            .constrain(Size::new(10.0 * (1 + self.built) as f32, 10.0))
    }
}

/// The asking floor's root: its children committed loose to its width.
struct Asking;

impl Body for Asking {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = Constraints::loose(cx.constraints().max);
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, c);
            child = cx.next_sibling(at);
        }
        cx.constraints().max
    }
}

/// Measures that ask for their Build allocate nothing once warm: a node
/// whose tier flips each frame (its asks granted: a second round that
/// builds and measures it) beside one that asks in every Measure (granted
/// until it built twice, then refused and retried next frame).
#[test]
fn asking_measures_allocate_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, Asking);
    phases.set_viewport(800, 600, 1.0);
    let mut lease = phases.lease();
    let root = lease.root();
    let tiers = |always| Tiers {
        tier: 0,
        built: 0,
        always,
        answers: std::cell::Cell::new([0, 0]),
    };
    let spec = MountSpec::new(NodeKind::new(1));
    let flips = lease
        .mount(Some(root), At::End, spec, tiers(false))
        .expect("a mount");
    let always = lease
        .mount(Some(root), At::End, spec, tiers(true))
        .expect("a mount");
    let mut delta = FrameDelta::new();
    let frame = |phases: &mut Phases, delta: &mut FrameDelta| {
        let mut lease = phases.lease();
        lease.body_mut::<Tiers>(flips).expect("mounted").tier ^= 1;
        lease.dirty(flips, LaneBits::from_bits(1 << MEASURE));
        let frame = phases.frame(false, delta);
        delta.reset();
        assert_eq!(frame.deferred, 1, "the always-asker's retried Measure");
    };
    for _ in 0..8 {
        frame(&mut phases, &mut delta);
    }
    let answers =
        |phases: &Phases, node| phases.body::<Tiers>(node).expect("mounted").answers.get();
    let before = [answers(&phases, flips), answers(&phases, always)];
    let measured = allocations(|| {
        for _ in 0..1_000 {
            frame(&mut phases, &mut delta);
        }
    });
    assert_eq!(measured, 0);
    let after = [answers(&phases, flips), answers(&phases, always)];
    assert_eq!(after[0][0] - before[0][0], 1_000, "a granted ask a frame");
    assert_eq!(
        [after[1][0] - before[1][0], after[1][1] - before[1][1]],
        [2_000, 1_000],
        "two grants and a refusal a frame"
    );
}

/// `Flex` (with `SelfAlign`, CSS line stretch, and `padding`) and `Stack`
/// (with `SelfAlign` and `padding`) allocate nothing on steady layout re-runs
/// across viewport resizes.
#[test]
fn self_align_css_stretch_and_padding_relayout_allocate_nothing() {
    struct Leaf(f32, f32);
    impl Body for Leaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(self.0, self.1))
        }
    }

    let mut phases = Phases::new(
        Config::default(),
        || {},
        Flex::column().padding(EdgeInsets::all(8.0)),
    );
    phases.set_viewport(600, 400, 1.0);
    let spec = MountSpec::new(NodeKind::new(1));
    {
        let mut lease = phases.lease();
        let root = lease.root();
        let row = lease
            .mount(
                Some(root),
                At::End,
                spec,
                Flex::row()
                    .cross(Cross::Start)
                    .gap(6.0)
                    .padding(EdgeInsets::symmetric(12.0, 4.0)),
            )
            .expect("row");
        let sep = lease
            .mount(Some(row), At::End, spec, Leaf(2.0, 4.0))
            .expect("sep");
        lease
            .set_parent_data(sep, ParentData::align_self(AlignSelf::Stretch))
            .expect("data");
        let title = lease
            .mount(Some(row), At::End, spec, Leaf(40.0, 28.0))
            .expect("title");
        lease
            .set_parent_data(
                title,
                ParentData::flex(1).with_align_self(AlignSelf::Center),
            )
            .expect("data");
        let panel = lease
            .mount(Some(row), At::End, spec, Leaf(40.0, 10.0))
            .expect("panel");
        lease
            .set_parent_data(
                panel,
                ParentData::flex(1).with_align_self(AlignSelf::Stretch),
            )
            .expect("data");

        let stack = lease
            .mount(
                Some(root),
                At::End,
                spec,
                Stack::new()
                    .align(Align2::CENTER_CENTER)
                    .fit(StackFit::Loose)
                    .padding(EdgeInsets::all(6.0)),
            )
            .expect("stack");
        let base = lease
            .mount(Some(stack), At::End, spec, Leaf(120.0, 50.0))
            .expect("base");
        lease.set_parent_data(base, ParentData::NONE).expect("data");
        let bg = lease
            .mount(Some(stack), At::End, spec, Leaf(4.0, 4.0))
            .expect("bg");
        lease
            .set_parent_data(bg, ParentData::align_self(AlignSelf::Stretch))
            .expect("data");
        let badge = lease
            .mount(Some(stack), At::End, spec, Leaf(18.0, 12.0))
            .expect("badge");
        lease
            .set_parent_data(
                badge,
                ParentData::align(SelfAlign::new(AlignSelf::End, AlignSelf::Start)),
            )
            .expect("data");
    }
    let mut delta = FrameDelta::new();
    for k in 0..8 {
        phases.set_viewport(600 + k, 400 + k, 1.0);
        phases.frame(false, &mut delta);
        delta.reset();
    }
    let measured = allocations(|| {
        for k in 8..508 {
            phases.set_viewport(600 + (k % 128), 400 + (k % 64), 1.0);
            phases.frame(false, &mut delta);
            delta.reset();
        }
    });
    assert_eq!(measured, 0);
}

kui_core::state! {
    /// What a [`Tile`]'s Measure reads.
    struct TileCells {
        wide: Local<u32>,
        narrow: Local<u32>,
    }
}

/// A column's tile: as wide as the column and taller when narrow. Its
/// Measure reads both cells, its tier's first, so a crossing changes each
/// tile's read list (its run defers it to the end of the outermost run)
/// but not what the window depends on. Its Paint asks for its Props when
/// its size changed since its last Paint, as a band anchored to its size
/// would: its first Props runs with its mount.
struct Tile {
    cells: StateId<TileCells>,
    painted: Option<Size>,
}

impl Body for Tile {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let cells = rd.state(self.cells);
        let (tier, other) = if c.max.width >= 700.0 {
            (&cells.wide, &cells.narrow)
        } else {
            (&cells.narrow, &cells.wide)
        };
        let extra = *rd.local(tier);
        let _ = rd.local(other);
        c.constrain(Size::new(c.max.width, 4.0 + extra as f32))
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if self.painted.is_some_and(|painted| painted != size) {
            cx.request_props();
        }
        self.painted = Some(size);
    }
}

/// The first resize of a column of 64 painting tiles, and the first
/// crossing of their tier, allocate nothing, counted as kui-app runs a
/// frame: the frame, then the hover re-test after its present, with
/// kui-app's delta (F-742). On the resize every tile's Paint asks for its
/// Props for the first time (F-519's room in the painter and the phase
/// queue), and the re-test refits the column's hit index, built by the
/// adds' re-test (`Hits::refitted`); the crossing's re-test refits the
/// tiles' moves too. Warm rounds then read the same. No pointer is in the
/// window, so the re-test runs no hit test. The 64 tiles mount before the
/// first frame, whose layout defers every tile's first read list, so the
/// crossing reuses room that layout grew: the crossing's deferred lists
/// (`commits`, `tails`) are held by kui-core's `growth_tests` and
/// kui-dashboard's frame test instead (F-747).
#[test]
fn the_first_resize_and_crossing_of_64_painting_tiles_allocate_nothing() {
    let config = Config::default();
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: config.nodes,
        runs: 2 * config.nodes,
        edits: config.nodes + config.rows,
        ids: config.nodes + config.rows,
    });
    let mut phases = Phases::new(config, || {}, Flex::column());
    phases.set_viewport(800, 600, 1.0);
    let now = Instant::now();
    let cells = phases.lease().insert_state(|cx| TileCells {
        wide: cx.local(0),
        narrow: cx.local(2),
    });
    let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    {
        let mut lease = phases.lease();
        let root = lease.root();
        for _ in 0..64 {
            lease
                .mount(
                    Some(root),
                    At::End,
                    spec,
                    Tile {
                        cells,
                        painted: None,
                    },
                )
                .expect("a tile");
        }
    }
    phases.frame(false, &mut delta);
    delta.reset();
    phases.rehover(now);
    assert_eq!(phases.hit_indexes(), 1, "the column indexes its tiles");
    let mut resize = |width: u32, what: &str| {
        phases.set_viewport(width, 600, 1.0);
        let before = phases.visits();
        let frame = allocations(|| {
            phases.frame(false, &mut delta);
        });
        delta.reset();
        let visits = phases.visits().since(before);
        let rehover = allocations(|| phases.rehover(now));
        assert!(
            visits.lane(PROPS) >= 64,
            "{what}: every tile's Props ran: {visits:?}"
        );
        (frame, rehover)
    };
    assert_eq!(resize(820, "the first resize"), (0, 0), "the first resize");
    assert_eq!(
        resize(600, "the first crossing"),
        (0, 0),
        "the first crossing"
    );
    assert_eq!(
        resize(800, "the crossing back"),
        (0, 0),
        "the crossing back"
    );
    for round in 0..3 {
        for (width, what) in [
            (820, "a resize"),
            (600, "a crossing"),
            (800, "a crossing back"),
        ] {
            assert_eq!(resize(width, what), (0, 0), "warm round {round}: {what}");
        }
    }
}

/// `core/layout_resize_100k` (100,002 nodes, 4.8 MB `Entry` column) allocates
/// nothing per frame once warm.
#[test]
fn layout_resize_100k_allocates_nothing() {
    let mut load = LayoutLoad::new(LayoutStep::Resize100k);
    for k in 1..4 {
        std::hint::black_box(load.frame(k));
    }
    let measured = allocations(|| {
        for k in 4..16 {
            std::hint::black_box(load.frame(k));
        }
    });
    assert_eq!(measured, 0);
}

/// `core/layout_boxed_1k` (1,000 boxed leaves) and warm in-place `BoxProps`
/// edits / clear-rebox cycles allocate nothing per frame once the slab is warm.
#[test]
fn box_props_and_layout_boxed_1k_allocate_nothing() {
    let mut load = BoxedLoad::new();
    for k in 1..8 {
        std::hint::black_box(load.frame(k));
    }
    let measured = allocations(|| {
        for k in 8..200 {
            std::hint::black_box(load.frame(k));
        }
    });
    assert_eq!(measured, 0, "BoxedLoad warm frames must allocate nothing");

    // In-place BoxProps edits + clear-to-NONE + re-add reuse existing slab
    // slots with zero allocations.
    struct AdaptiveLeaf;
    impl Body for AdaptiveLeaf {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let _ = cx.constraints();
        }
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(40.0, 18.0))
        }
    }

    let mut phases = Phases::new(Config::default(), || {}, Flex::column().cross(Cross::Start));
    phases.set_viewport(400, 300, 1.0);
    let spec = MountSpec::new(NodeKind::new(1));
    let leaf = {
        let mut lease = phases.lease();
        let root = lease.root();
        let id = lease
            .mount(Some(root), At::End, spec, AdaptiveLeaf)
            .expect("leaf");
        lease
            .set_box_props(id, BoxProps::width(120.0))
            .expect("box");
        id
    };
    let mut delta = FrameDelta::new();
    for k in 0..4_u32 {
        phases
            .lease()
            .set_box_props(leaf, BoxProps::width(100.0 + k as f32 * 10.0))
            .expect("box");
        phases.frame(false, &mut delta);
        delta.reset();
    }
    // Warm up the free-list vector with one clear + re-add before measuring.
    phases
        .lease()
        .set_box_props(leaf, BoxProps::NONE)
        .expect("clear");
    phases.frame(false, &mut delta);
    delta.reset();
    phases
        .lease()
        .set_box_props(leaf, BoxProps::width(120.0))
        .expect("re-add");
    phases.frame(false, &mut delta);
    delta.reset();

    let measured = allocations(|| {
        for k in 0..100_u32 {
            let boxp = match k % 3 {
                0 => BoxProps::width(120.0),
                1 => BoxProps::fixed(Size::new(160.0, 28.0)),
                _ => BoxProps::NONE,
            };
            phases.lease().set_box_props(leaf, boxp).expect("set");
            phases.frame(false, &mut delta);
            delta.reset();
        }
    });
    assert_eq!(
        measured, 0,
        "warm BoxProps edits and slab reuse must allocate nothing"
    );
}

/// `Wrap`, overflowing `Flex` with `shrink` + `BoxProps::min` floors, and `Stack`
/// with `POSITIONED` children + mixed single-axis stretch allocate nothing across
/// steady viewport resizes (`F-430`).
#[test]
#[allow(clippy::too_many_lines)]
fn wrap_shrink_and_positioned_relayout_allocate_nothing() {
    struct Leaf(f32, f32);
    impl Body for Leaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(self.0, self.1))
        }
    }

    let mut phases = Phases::new(
        Config::default(),
        || {},
        Flex::column()
            .cross(Cross::Stretch)
            .padding(EdgeInsets::all(6.0)),
    );
    phases.set_viewport(320, 260, 1.0);
    let spec = MountSpec::new(NodeKind::new(1));
    {
        let mut lease = phases.lease();
        let root = lease.root();

        // 1. Wrap with 10 items, forced BREAK, gap, line_gap, padding, align_content.
        let wrap = lease
            .mount(
                Some(root),
                At::End,
                spec,
                Wrap::row()
                    .gap(6.0)
                    .line_gap(4.0)
                    .main(Main::SpaceBetween)
                    .align_content(Main::SpaceAround)
                    .padding(EdgeInsets::symmetric(8.0, 4.0)),
            )
            .expect("wrap");
        for k in 0..10_u32 {
            let child = lease
                .mount(
                    Some(wrap),
                    At::End,
                    spec,
                    Leaf(48.0 + (k % 3) as f32 * 16.0, 18.0 + (k % 2) as f32 * 6.0),
                )
                .expect("wrap child");
            if k == 5 {
                lease
                    .set_parent_data(child, ParentData::line_break())
                    .expect("break");
            }
        }

        // 2. Overflowing Flex with 8 shrinkable children (some hitting BoxProps::min),
        //    plus a rigid child, a flex child, and a deferred-stretch child.
        let shrink_row = lease
            .mount(Some(root), At::End, spec, Flex::row().gap(4.0))
            .expect("shrink_row");
        for k in 0..8_u32 {
            let child = lease
                .mount(
                    Some(shrink_row),
                    At::End,
                    spec,
                    Leaf(60.0 + k as f32 * 5.0, 20.0),
                )
                .expect("shrink child");
            let pd = ParentData::shrink((k % 3 + 1) as u8);
            lease
                .set_parent_data(
                    child,
                    if k == 7 {
                        pd.with_align_self(AlignSelf::Stretch)
                    } else {
                        pd
                    },
                )
                .expect("shrink pd");
            if k % 2 == 0 {
                lease
                    .set_box_props(child, BoxProps::min_size(Size::new(35.0, 0.0)))
                    .expect("min box");
            }
        }
        let flex_kid = lease
            .mount(Some(shrink_row), At::End, spec, Leaf(10.0, 24.0))
            .expect("flex kid");
        lease
            .set_parent_data(flex_kid, ParentData::flex(1))
            .expect("flex pd");

        // 3. Stack with flow child, mixed single-axis stretch, and POSITIONED children.
        let stack = lease
            .mount(
                Some(root),
                At::End,
                spec,
                Stack::new()
                    .align(Align2::CENTER_CENTER)
                    .padding(EdgeInsets::all(4.0)),
            )
            .expect("stack");
        let hdr = lease
            .mount(Some(stack), At::End, spec, Leaf(90.0, 36.0))
            .expect("hdr");
        lease
            .set_parent_data(
                hdr,
                ParentData::align(SelfAlign::new(AlignSelf::Stretch, AlignSelf::End)),
            )
            .expect("hdr pd");
        let bg = lease
            .mount(Some(stack), At::End, spec, Leaf(4.0, 4.0))
            .expect("bg");
        lease
            .set_parent_data(bg, ParentData::align_self(AlignSelf::Stretch))
            .expect("bg pd");
        let badge = lease
            .mount(Some(stack), At::End, spec, Leaf(20.0, 14.0))
            .expect("badge");
        lease
            .set_parent_data(badge, ParentData::positioned())
            .expect("badge pd");
        lease
            .set_box_props(badge, BoxProps::NONE.with_top(-4.0).with_right(-4.0))
            .expect("badge inset");
        let bar = lease
            .mount(Some(stack), At::End, spec, Leaf(10.0, 8.0))
            .expect("bar");
        lease
            .set_parent_data(bar, ParentData::positioned())
            .expect("bar pd");
        lease
            .set_box_props(
                bar,
                BoxProps::NONE
                    .with_left(8.0)
                    .with_right(8.0)
                    .with_bottom(2.0),
            )
            .expect("bar inset");
    }

    let mut delta = FrameDelta::new();
    for k in 0..8_u32 {
        phases.set_viewport(240 + (k % 5) * 35, 220 + (k % 3) * 20, 1.0);
        phases.frame(false, &mut delta);
        delta.reset();
    }
    let measured = allocations(|| {
        for k in 8..408_u32 {
            phases.set_viewport(220 + (k % 180), 200 + (k % 80), 1.0);
            phases.frame(false, &mut delta);
            delta.reset();
        }
    });
    assert_eq!(
        measured, 0,
        "warm Wrap, Flex shrink, and Stack POSITIONED relayout must allocate nothing"
    );
}

/// A `Flex` row of 40 shrinkable children, more than the shrink pass holds
/// inline (32), resized every frame: once its spill buffer is kept, the
/// overflowing row allocates nothing. Before the buffer was kept, the
/// same row allocated on every Measure run of the row.
#[test]
fn shrink_row_past_its_inline_capacity_allocates_nothing_once_warm() {
    struct Leaf(f32, f32);
    impl Body for Leaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(self.0, self.1))
        }
    }

    let mut phases = Phases::new(Config::default(), || {}, Flex::column());
    phases.set_viewport(400, 200, 1.0);
    let spec = MountSpec::new(NodeKind::new(1));
    let first = {
        let mut lease = phases.lease();
        let root = lease.root();
        let row = lease
            .mount(Some(root), At::End, spec, Flex::row())
            .expect("row");
        let mut first = None;
        for _ in 0..40 {
            let child = lease
                .mount(Some(row), At::End, spec, Leaf(30.0, 20.0))
                .expect("child");
            lease
                .set_parent_data(child, ParentData::shrink(1))
                .expect("shrink");
            first.get_or_insert(child);
        }
        first.expect("children")
    };
    // Warm with the very frames measured below: besides the spill buffer,
    // the hit index grows its kept buffers once along the way.
    let mut delta = FrameDelta::new();
    let mut resizes = || {
        for k in 0..100_u32 {
            phases.set_viewport(300 + k % 50, 200, 1.0);
            phases.frame(false, &mut delta);
            delta.reset();
        }
    };
    resizes();
    let measured = allocations(resizes);
    // The row overflowed: 40 naturals of 30 in at most 349.
    let width = phases.rect(first).expect("laid out")[2];
    assert!(width < 30.0, "the row shrank its children: {width}");
    assert_eq!(
        measured, 0,
        "a warm overflowing row of 40 shrinkable children must allocate nothing"
    );
}

/// Two overflowing shrink rows of 40, the inner one the outer's last child
/// and stretching on a loose cross axis: the inner row's dry query runs
/// while the outer holds its spill buffer (a second kept buffer), and the
/// outer commits through the deferred-stretch exit. Warm, neither
/// allocates.
#[test]
fn nested_stretching_shrink_rows_allocate_nothing_once_warm() {
    struct Leaf(f32, f32);
    impl Body for Leaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(self.0, self.1))
        }
    }

    let mut phases = Phases::new(Config::default(), || {}, Flex::column());
    phases.set_viewport(400, 200, 1.0);
    let spec = MountSpec::new(NodeKind::new(1));
    let (outer_first, inner_first) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let mut row_of_40 = |parent| {
            let row = lease
                .mount(Some(parent), At::End, spec, Flex::row())
                .expect("row");
            let mut first = None;
            for _ in 0..40 {
                let child = lease
                    .mount(Some(row), At::End, spec, Leaf(30.0, 20.0))
                    .expect("child");
                lease
                    .set_parent_data(child, ParentData::shrink(1))
                    .expect("shrink");
                first.get_or_insert(child);
            }
            (row, first.expect("children"))
        };
        let (outer, outer_first) = row_of_40(root);
        let (inner, inner_first) = row_of_40(outer);
        lease
            .set_parent_data(
                inner,
                ParentData::shrink(1).with_align_self(AlignSelf::Stretch),
            )
            .expect("stretch");
        (outer_first, inner_first)
    };
    let mut delta = FrameDelta::new();
    let mut resizes = || {
        for k in 0..100_u32 {
            phases.set_viewport(300 + k % 50, 200, 1.0);
            phases.frame(false, &mut delta);
            delta.reset();
        }
    };
    resizes();
    let measured = allocations(resizes);
    let outer_width = phases.rect(outer_first).expect("laid out")[2];
    let inner_width = phases.rect(inner_first).expect("laid out")[2];
    assert!(outer_width < 30.0, "the outer row shrank: {outer_width}");
    assert!(inner_width < 30.0, "the inner row shrank: {inner_width}");
    assert_eq!(
        measured, 0,
        "warm nested overflowing shrink rows must allocate nothing"
    );
}

/// Key dispatch allocates nothing once warm (F-494's exact gate): the
/// `core/key_route` load's unhandled presses and releases along an 8-level
/// focus path run in place with 0 heap allocations (the hotkey passes are
/// counted by perfcheck's `core/key_route_typing` and `core/key_route_both`).
/// Positive control checks the counting allocator sees a `Box`.
#[test]
fn key_events_allocate_nothing_once_warm() {
    let planted = allocations(|| {
        std::hint::black_box(Box::new(0_u64));
    });
    assert_eq!(planted, 1, "positive control: counting allocator works");

    let mut load = kui_core::ab::KeyRouteLoad::new();
    for k in 0..16 {
        std::hint::black_box(load.frame(k));
    }
    let measured = allocations(|| {
        for k in 16..1_016 {
            std::hint::black_box(load.frame(k));
        }
    });
    assert_eq!(
        measured, 0,
        "1,000 KeyRouteLoad frames allocated {measured}"
    );
}

/// A held node deadline costs the input path no allocation (1.3 P0): the
/// `core/key_route_deadline` load's pointer moves and key presses and
/// releases, every dispatch armed by a deadline an hour away, allocate
/// nothing once warm, and the deadline is still held at the end.
#[test]
fn input_with_a_deadline_held_allocates_nothing_once_warm() {
    let planted = allocations(|| {
        std::hint::black_box(Box::new(0_u64));
    });
    assert_eq!(planted, 1, "positive control: counting allocator works");

    let mut load = kui_core::ab::KeyRouteDeadlineLoad::new();
    let held = load.held();
    assert!(held.is_some(), "the leaf holds its deadline");
    for k in 0..16 {
        std::hint::black_box(load.frame(k));
    }
    let measured = allocations(|| {
        for k in 16..1_016 {
            std::hint::black_box(load.frame(k));
        }
    });
    assert_eq!(
        measured, 0,
        "1,000 KeyRouteDeadlineLoad frames allocated {measured}"
    );
    assert_eq!(load.held(), held, "the deadline stays held: none fired");
}

/// A scroll port whose Props scroll its content by `scroll`: its row and
/// its child offset.
struct ScrollPort {
    scroll: f32,
}

impl Body for ScrollPort {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let room = Size::new(400.0, 400.0);
        if let Some(child) = cx.first_child() {
            cx.measure(child, Constraints::loose(room));
        }
        room
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut kui_core::phase::PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 50.0, 50.0);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut kui_core::phase::PropsCx<'_>) {
        if let Some(row) = cx.row(0) {
            let parent = cx
                .origin_row()
                .and_then(|origin| kui_records::RowIndex::new(origin.index()).ok());
            cx.delta().write_row(
                row,
                kui_records::RowLocal::new(parent, kui_records::RowKind::Scroll)
                    .with_translation(0.0, -self.scroll),
            );
        }
        cx.set_child_offset(0.0, -self.scroll);
    }
}

/// A node of its props' size.
struct Fixed;

impl Body for Fixed {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        let [width, height] = *rd.props::<[f32; 2]>();
        Size::new(width, height)
    }
}

/// The window's root: a scroll port with an anchor in it, and a pop-up
/// below the anchor unless `closed`.
#[derive(Default)]
struct MenuOwner {
    port: Option<NodeId>,
    closed: bool,
}

impl Body for MenuOwner {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let kind = NodeKind::new(1);
        let port_spec = MountSpec {
            rows: 1,
            ..MountSpec::new(kind)
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        };
        let mut port = None;
        cx.children(|kids| {
            let at = kids
                .child_with(1, port_spec, (), || ScrollPort { scroll: 0.0 })
                .expect("the port");
            let anchor = kids
                .nest(at)
                .child_with(1, MountSpec::new(kind), [40.0_f32, 20.0], || Fixed)
                .expect("the anchor");
            let spec = PopupSpec::new(Anchor::node(anchor), Place::new(Side::Below));
            if !self.closed
                && let Some((_, mut content)) = kids
                    .portal(1, spec, MountSpec::new(kind), (), || ())
                    .expect("the pop-up")
            {
                content
                    .child_with(1, MountSpec::new(kind), [100.0_f32, 60.0], || Fixed)
                    .expect("the panel");
            }
            port = Some(at);
        });
        self.port = port;
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max = cx.constraints().max;
        if let Some(port) = cx.first_child() {
            cx.measure(port, Constraints::loose(max));
        }
        max
    }
}

/// An open pop-up following its anchor through a scroll: each
/// frame the port's Props scroll, and the anchor pass writes the pop-up's
/// placement row and child offset in that frame. Warm, it allocates
/// nothing, and the panel did follow.
#[test]
fn a_pop_up_following_a_scroll_allocates_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, MenuOwner::default());
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    let root = phases.root();
    let port = phases
        .body::<MenuOwner>(root)
        .and_then(|owner| owner.port)
        .expect("the port");
    let popup = phases
        .nodes()
        .roots()
        .iter()
        .nth(1)
        .expect("the pop-up root");
    let scroll = |phases: &mut Phases, delta: &mut FrameDelta, k: u32| {
        let mut lease = phases.lease();
        lease.body_mut::<ScrollPort>(port).expect("the port").scroll = (k % 20) as f32;
        lease.dirty(port, LaneBits::from_bits(1 << PROPS));
        phases.frame(false, delta);
        delta.reset();
    };
    for k in 1..16 {
        scroll(&mut phases, &mut delta, k);
    }
    let measured = allocations(|| {
        for k in 16..200 {
            scroll(&mut phases, &mut delta, k);
        }
    });
    assert_eq!(measured, 0, "184 follow frames allocated {measured}");
    // The last scroll was 199 % 20 = 19 points: the anchor's bottom at 70
    // in the port at the window's top, 51 in the window.
    let placed = phases.popup_placed(popup).expect("open and placed");
    assert_eq!(placed.at.y, 51.0, "the panel followed");
}

/// A pop-up its owner's Build stops naming closes: the frame that hides
/// it, the re-test that unmounts its root and panel, and the frame that
/// takes their rows away. Warm, the three allocate nothing; the opens
/// between them are not counted.
#[test]
fn closing_a_pop_up_allocates_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, MenuOwner::default());
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    phases.frame(false, &mut delta);
    delta.reset();
    let root = phases.root();
    let now = std::time::Instant::now();
    let set = |phases: &mut Phases, delta: &mut FrameDelta, closed: bool| {
        let mut lease = phases.lease();
        lease.body_mut::<MenuOwner>(root).expect("the owner").closed = closed;
        lease.dirty(root, LaneBits::from_bits(1 << BUILD));
        phases.frame(false, delta);
        delta.reset();
        phases.rehover(now);
        phases.frame(false, delta);
        delta.reset();
    };
    for _ in 0..8 {
        set(&mut phases, &mut delta, true);
        set(&mut phases, &mut delta, false);
    }
    let mut measured = 0;
    for _ in 0..32 {
        measured += allocations(|| set(&mut phases, &mut delta, true));
        let popups = phases.popups();
        assert_eq!((popups.open, popups.closing), (0, 0), "closed and gone");
        set(&mut phases, &mut delta, false);
        assert_eq!(phases.popups().open, 1, "open again");
    }
    assert_eq!(measured, 0, "32 closes allocated {measured}");
}

/// A 100 x 20 box, its children stacked below each other in it.
struct Strip;

impl Body for Strip {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, Constraints::loose(Size::new(100.0, 20.0)));
            child = cx.next_sibling(at);
        }
        Size::new(100.0, 20.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut kui_core::phase::PlaceCx<'_>) {
        let (mut child, mut y) = (cx.first_child(), 0.0);
        while let Some(at) = child {
            cx.place(at, 0.0, y);
            y += 20.0;
            child = cx.next_sibling(at);
        }
    }
}

/// Tab into a focus scope, out of it and back allocates nothing, the first
/// time too: the scope's place for the member it is left on was made at its
/// mount.
#[test]
fn tab_through_a_focus_scope_allocates_nothing_the_first_time() {
    use kui_core::input::{Input, Key, Modifiers, NamedKey, Pending, Stamp, Text};
    let planted = allocations(|| {
        std::hint::black_box(Box::new(0_u64));
    });
    assert_eq!(planted, 1, "positive control: counting allocator works");

    let mut phases = Phases::new(Config::default(), || {}, Strip);
    phases.set_viewport(800, 600, 1.0);
    let mut delta = FrameDelta::new();
    let field = MountSpec {
        flags: NodeFlags::FOCUSABLE,
        ..MountSpec::new(NodeKind::new(1))
    };
    let scope = MountSpec {
        flags: NodeFlags::FOCUSABLE | NodeFlags::FOCUS_SCOPE,
        ..MountSpec::new(NodeKind::new(2))
    };
    let root = phases.root();
    let (first, second) = {
        let mut lease = phases.lease();
        lease.set_flags(root, NodeFlags::KEYS).expect("mounted");
        let first = lease
            .mount(Some(root), At::End, field, Strip)
            .expect("a field");
        let second = lease
            .mount(Some(root), At::End, field, Strip)
            .expect("a field");
        let bar = lease
            .mount(Some(root), At::End, scope, Strip)
            .expect("a scope");
        for _ in 0..3 {
            lease
                .mount(Some(bar), At::End, field, Strip)
                .expect("a member");
        }
        lease
            .mount(Some(root), At::End, field, Strip)
            .expect("a field");
        (first, second)
    };
    phases.frame(false, &mut delta);
    delta.reset();
    let mut pending = Pending::new();
    let mut press = |phases: &mut Phases, key: NamedKey, modifiers: Modifiers| {
        for pressed in [true, false] {
            pending.push(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: false,
                modifiers,
                text: Text::EMPTY,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        phases.dispatch(&mut pending, Instant::now());
    };
    // Warm: Tab between the two fields before the scope, never into it.
    phases.lease().focus(Some(first));
    for _ in 0..8 {
        press(&mut phases, NamedKey::Tab, Modifiers::NONE);
        press(&mut phases, NamedKey::Tab, Modifiers::SHIFT);
    }
    assert_eq!(phases.focused(), Some(first));
    press(&mut phases, NamedKey::Tab, Modifiers::NONE);
    assert_eq!(phases.focused(), Some(second));
    let measured = allocations(|| {
        // Into the scope, out past it, back in and out the other way.
        for (key, modifiers) in [
            (NamedKey::Tab, Modifiers::NONE),
            (NamedKey::Tab, Modifiers::NONE),
            (NamedKey::Tab, Modifiers::SHIFT),
            (NamedKey::Tab, Modifiers::SHIFT),
        ] {
            press(&mut phases, key, modifiers);
        }
    });
    assert_eq!(phases.focused(), Some(second), "out the way it came in");
    assert_eq!(
        measured, 0,
        "the first Tabs through a scope allocated {measured}"
    );
}

/// A warm chart window allocates nothing (F-1124): a data change inside
/// its range's room (new points of the same count, written whole), a
/// repaint (each series found by its range and pushed within the
/// segment's reserve), and a quiet frame.
mod chart_window {
    use kui_core::cells::Local;
    use kui_core::node::{MountSpec, NodeKind, SegmentSpec};
    use kui_core::paint::Stroke;
    use kui_core::phase::{Body, BuildCx, Config, PaintCx, Phases, PropsCx, Rd, StateId, lane};
    use kui_core::range::{Area, Plot, PlotMap, Points, Revision};
    use kui_core::slots::At;
    use kui_records::{DeltaCapacity, FrameDelta, KindId, Paint};

    use super::allocations;

    kui_core::state! {
        struct PinState {
            /// The data's value: a new one is new points, same count.
            data: Local<u8>,
            /// Read by Paint alone: a new one repaints in the other ink (a
            /// repaint that records the same bytes sends nothing).
            tick: Local<u8>,
        }
    }

    const RECT: [f32; 4] = [10.0, 20.0, 410.0, 220.0];
    const BASE: [f32; 2] = [1000.0, 50.0];
    /// Points a series: 10 a px over the 400 px plot.
    const COUNT: usize = 4000;

    struct Pinned {
        st: StateId<PinState>,
        rows_set: bool,
        points: Vec<[f32; 2]>,
        shown: Option<(u8, Revision)>,
    }

    fn map() -> PlotMap {
        PlotMap {
            rect: RECT,
            base: BASE,
            x: 1000.0..1100.0,
            y: 0.0..100.0,
        }
    }

    impl Body for Pinned {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if !self.rows_set {
                let node = cx.node();
                cx.set_rows(node, 1).expect("rows");
                self.rows_set = true;
            }
        }

        fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
            let data = *rd.local(&rd.state(self.st).data);
            let revision = match self.shown {
                Some((shown, revision)) if shown == data => revision,
                _ => {
                    for (i, point) in self.points.iter_mut().enumerate() {
                        *point = [i as f32 * 0.025, f32::from(data) + (i % 17) as f32];
                    }
                    let revision = Revision::next();
                    self.shown = Some((data, revision));
                    revision
                }
            };
            cx.set_plot(0, &map());
            for slot in 0..2 {
                cx.set_points(
                    0,
                    slot,
                    &Points {
                        points: &self.points,
                        base: BASE,
                        revision,
                    },
                );
            }
        }

        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let ink = Paint::slot(1 + u16::from(*rd.local(&rd.state(self.st).tick) % 2));
            let plot = Plot { row: 0, rect: RECT };
            cx.series_line(plot, 0, Stroke::new(2.0), ink);
            cx.series_area(
                plot,
                1,
                Area::new(0.0, Paint::slot(3)).line(Stroke::new(1.0), ink),
            );
        }
    }

    fn series_records(delta: &FrameDelta) -> usize {
        delta
            .segments()
            .iter()
            .flat_map(|segment| delta.runs_of(segment))
            .filter(|run| run.kind == KindId::SeriesDraw)
            .map(|run| run.count as usize)
            .sum()
    }

    fn frame(phases: &mut Phases, delta: &mut FrameDelta) {
        delta.reset();
        phases.frame(false, delta);
    }

    #[test]
    fn a_warm_chart_window_allocates_nothing() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| PinState {
            data: cx.local(1),
            tick: cx.local(0),
        });
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(5)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                }),
                Pinned {
                    st,
                    rows_set: false,
                    points: vec![[0.0; 2]; COUNT],
                    shown: None,
                },
            )
            .expect("mounted");
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 512 << 10,
            segments: 64,
            runs: 128,
            edits: 64,
            ids: 64,
        });
        delta.reset();
        phases.frame(true, &mut delta);
        // Warm each frame kind, and check it does what its name says.
        for k in 0..4u8 {
            phases.lease().update(st, |s, m| s.data.set(m, 2 + k));
            frame(&mut phases, &mut delta);
            assert_eq!(delta.ranges().len(), 2, "a data change writes both ranges");
            assert_eq!(series_records(&delta), 0, "and no series record");
            phases.lease().update(st, |s, m| s.tick.set(m, 1 + k));
            frame(&mut phases, &mut delta);
            assert!(delta.ranges().is_empty(), "a repaint writes no range");
            assert_eq!(series_records(&delta), 2 * 26, "and both series' records");
            frame(&mut phases, &mut delta);
            assert!(
                delta.ranges().is_empty() && series_records(&delta) == 0,
                "quiet"
            );
        }
        let measured = allocations(|| {
            for k in 0..60u8 {
                phases.lease().update(st, |s, m| s.data.set(m, 10 + k % 50));
                frame(&mut phases, &mut delta);
                phases.lease().update(st, |s, m| s.tick.set(m, 10 + k));
                frame(&mut phases, &mut delta);
                frame(&mut phases, &mut delta);
            }
        });
        assert_eq!(measured, 0, "a warm chart window allocated {measured}");
    }
}
