//! A row table shown by a window (lists and tables at any size): the
//! frame's ingest brings each shown slot's newest row into the state's slot
//! cells, a write to a row no slot shows wakes no window and runs no frame,
//! and the UI thread's side allocates nothing once warm, even for rows it
//! never showed before.
//!
//! The allocation counts come from `kui-counters`' allocator, for the
//! measuring thread; the positive control plants one allocation and sees
//! it counted.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use kui_core::cells::{Capacity, Local, NO_ROW, RowError, RowSlots, RowTable, RowTableTx};
use kui_core::inbox::Budget;
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, Marks, PaintCx, Phases, Rd, StateId, Untracked, lane};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::FrameDelta;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// A row: its key and a value that changes.
type Row = (u32, u64);

const EMPTY: Row = (NO_ROW, 0);

kui_core::state! {
    /// What a list would hold: a cell per slot and the table's slots.
    struct Shown {
        cells: Box<[Local<Row>]>,
        slots: Untracked<RowSlots<Row>>,
    }
}

/// The ingest's apply: a slot's row into its cell.
fn apply(shown: &mut Shown, marks: &mut Marks, slot: u32, row: &Row) {
    shown.cells[slot as usize].set(marks, *row);
}

/// Show `pairs` (slot, key) now, as a scroll's writer does before the
/// frame's Build.
fn show(shown: &mut Shown, marks: &mut Marks, pairs: &[(u32, u32)]) {
    let cells = &mut shown.cells;
    shown
        .slots
        .get_mut()
        .assign(pairs, |slot, row| {
            cells[slot as usize].set(marks, *row);
        })
        .expect("known keys");
}

/// Reads every slot cell in Paint, as the slot rows of a table would.
struct Probe {
    st: StateId<Shown>,
    seen: Vec<Row>,
    paints: u32,
}

impl Body for Probe {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        self.seen.clear();
        let shown = rd.state(self.st);
        for cell in &shown.cells {
            self.seen.push(*rd.local(cell));
        }
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Shown>,
    probe: NodeId,
    tx: RowTableTx<Row>,
    wakes: Arc<AtomicUsize>,
}

impl Window {
    /// A window showing `pool` slots of a table of up to `max` rows, with
    /// `rows` rows inserted (row k = (k, 0)) and nothing shown yet.
    fn new(config: Config, max: u32, pool: u32, rows: u32) -> Self {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let mut phases = Phases::new(
            config,
            move || {
                counter.fetch_add(1, Ordering::Relaxed);
            },
            (),
        );
        phases.set_viewport(800, 600, 1.0);
        let RowTable {
            tx,
            feed,
            slots,
            worker,
        } = RowTable::new(phases.changes(), Capacity::new(max, rows), pool);
        drop(worker);
        let page: Vec<Row> = (0..rows).map(|k| (k, 0)).collect();
        tx.extend(&page, &mut Vec::new()).expect("room");
        let (st, probe) = {
            let mut lease = phases.lease();
            let st = lease.insert_state(|cx| Shown {
                cells: (0..pool).map(|_| cx.local(EMPTY)).collect(),
                slots: Untracked::new(slots),
            });
            lease.own_row_table(feed, st, apply);
            let root = lease.root();
            let probe = lease
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default()),
                    Probe {
                        st,
                        seen: Vec::new(),
                        paints: 0,
                    },
                )
                .expect("a mount");
            (st, probe)
        };
        let mut window = Self {
            phases,
            delta: FrameDelta::new(),
            st,
            probe,
            tx,
            wakes,
        };
        window.frame();
        window
    }

    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    fn show(&mut self, pairs: &[(u32, u32)]) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |shown, marks| show(shown, marks, pairs));
    }

    fn read<T>(&mut self, read: impl FnOnce(&Probe) -> T) -> T {
        let probe = self.probe;
        let lease = self.phases.lease();
        read(lease.body::<Probe>(probe).expect("the probe"))
    }

    fn seen(&mut self) -> Vec<Row> {
        self.read(|probe| probe.seen.clone())
    }

    fn paints(&mut self) -> u32 {
        self.read(|probe| probe.paints)
    }

    fn wakes(&self) -> usize {
        self.wakes.load(Ordering::Relaxed)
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

/// A shown slot's cell follows its row through the frame's ingest, each
/// frame with the row's newest value, whether or not its slot is drawn
/// where the user sees it (a watched row: a slot the table never places
/// stays current all the same).
#[test]
fn a_shown_slot_follows_its_row_through_the_ingest() {
    let mut w = Window::new(config(), 1_000, 4, 1_000);
    w.show(&[(0, 10), (3, 999)]);
    w.frame();
    assert_eq!(w.seen(), [(10, 0), EMPTY, EMPTY, (999, 0)]);
    for tick in 1..=5 {
        w.tx.upsert(999, (999, tick)).unwrap();
    }
    w.tx.upsert(10, (10, 7)).unwrap();
    w.frame();
    assert_eq!(w.seen(), [(10, 7), EMPTY, EMPTY, (999, 5)], "the newest");
    let paints = w.paints();
    w.frame();
    assert_eq!(w.paints(), paints, "nothing changed, nothing painted");
}

/// Writes to rows no slot shows wake no window, leave no frame owed and paint
/// nothing; shown later, a row comes with its newest value.
#[test]
fn a_write_out_of_view_wakes_nothing_and_shows_fresh_later() {
    let mut w = Window::new(config(), 100_000, 4, 100_000);
    w.show(&[(0, 0), (1, 1), (2, 2), (3, 3)]);
    w.frame();
    let (wakes, paints) = (w.wakes(), w.paints());
    for tick in 1..=1_000_u64 {
        let key = 50_000 + (tick % 64) as u32;
        w.tx.upsert(key, (key, tick)).unwrap();
    }
    assert_eq!(w.wakes(), wakes, "no wake");
    assert!(!w.phases.wants_frame(), "no frame owed");
    w.frame();
    assert_eq!(w.paints(), paints, "nothing painted");
    // Scrolled to: the newest value of each, in the frame that shows them.
    w.show(&[(0, 50_000), (1, 50_063)]);
    w.frame();
    assert_eq!(w.seen(), [(50_000, 960), (50_063, 959), (2, 0), (3, 0)]);
}

/// A frame, then one that applies a row (a window's first frame with a
/// row to apply allocates once), so the next frame's allocations are its
/// own.
fn warm(w: &mut Window) {
    w.frame();
    w.tx.upsert(0, (0, 1)).unwrap();
    w.frame();
}

/// The window's ingest budget bounds the table's drain, and what it leaves
/// comes the next frame with no new write: a budget of events leaves the
/// rest dirty in the table, first in line; a timed budget that runs out
/// leaves it in the drain's carry, which goes first the next frame, ahead
/// of a slot written since. A frame the budget cuts allocates nothing.
#[test]
fn the_ingest_budget_holds_and_the_rest_comes_next_frame() {
    let mut w = Window::new(
        Config {
            ingest: Budget::events(2),
            ..config()
        },
        8,
        3,
        8,
    );
    w.show(&[(0, 0), (1, 1), (2, 2)]);
    warm(&mut w);
    for k in 0..3 {
        w.tx.upsert(k, (k, 5)).unwrap();
    }
    let cut = allocations(|| w.frame());
    assert_eq!(w.seen(), [(0, 5), (1, 5), (2, 0)], "two of three");
    assert_eq!(cut, 0, "the cut frame allocated");
    assert!(w.phases.changes().is_changed(), "the third is owed");
    w.frame();
    assert_eq!(w.seen(), [(0, 5), (1, 5), (2, 5)], "the third, unwritten");
    // A timed budget whose deadline has passed: each frame applies
    // `Budget::CLOCK_EVERY` (16) rows, then stops.
    const SHOWN: u32 = 40;
    let mut w = Window::new(
        Config {
            ingest: Budget::until(Instant::now()),
            ..config()
        },
        64,
        SHOWN,
        64,
    );
    let pairs: Vec<(u32, u32)> = (0..SHOWN).map(|k| (k, k)).collect();
    w.show(&pairs);
    warm(&mut w);
    for k in 0..SHOWN {
        w.tx.upsert(k, (k, 5)).unwrap();
    }
    let cut = allocations(|| w.frame());
    let fresh = |seen: &[Row]| seen.iter().filter(|row| row.1 == 5).count();
    assert_eq!(fresh(&w.seen()), 16, "the first frame's 16");
    assert_eq!(cut, 0, "the cut frame allocated");
    assert!(w.phases.changes().is_changed(), "the carry is owed");
    // Slot 0, applied, and slot 39, carried, written after the cut: the
    // next frame applies 16 carried rows and neither; the one after, the
    // rest of the carry (slot 39 in its place, with its newest row), then
    // slot 0.
    w.tx.upsert(0, (0, 6)).unwrap();
    w.tx.upsert(SHOWN - 1, (SHOWN - 1, 6)).unwrap();
    w.frame();
    let seen = w.seen();
    assert_eq!(fresh(&seen), 32, "16 more carried rows");
    assert_eq!(seen[0], (0, 5), "the applied slot's write waits");
    assert_eq!(
        seen[SHOWN as usize - 1],
        (SHOWN - 1, 0),
        "the carried waits"
    );
    w.frame();
    let seen = w.seen();
    assert_eq!(fresh(&seen), 38, "the rest of the carry");
    assert_eq!(seen[SHOWN as usize - 1], (SHOWN - 1, 6), "the newest");
    assert_eq!(seen[0], (0, 6), "then the applied slot's write");
}

/// Removing the state that owns the drain closes the table.
#[test]
fn removing_the_state_closes_the_table() {
    let mut w = Window::new(config(), 8, 2, 2);
    w.tx.upsert(0, (0, 1)).unwrap();
    let st = w.st;
    assert!(w.phases.lease().remove_state(st));
    assert_eq!(w.tx.upsert(0, (0, 2)), Err(RowError::Closed));
}

/// The UI thread's side allocates nothing once warm: every frame jumps
/// all slots to rows never shown before (a thumb drag through 100,000
/// rows) while shown rows tick, and the frame reads them all.
#[test]
fn jumps_to_rows_never_shown_allocate_nothing() {
    const POOL: u32 = 40;
    let mut w = Window::new(config(), 100_000, POOL, 100_000);
    let mut pairs = [(0_u32, 0_u32); POOL as usize];
    let mut jump = |w: &mut Window, base: u32| {
        for (slot, pair) in (0..POOL).zip(pairs.iter_mut()) {
            *pair = (slot, base + slot);
        }
        w.show(&pairs);
        w.tx.upsert(base + 3, (base + 3, 1)).unwrap();
        w.tx.upsert(base + 7, (base + 7, 1)).unwrap();
        w.frame();
    };
    for frame in 0..4 {
        jump(&mut w, frame * POOL);
    }
    let paints = w.paints();
    let measured = allocations(|| {
        for frame in 4..2_000 {
            jump(&mut w, frame * POOL);
        }
    });
    assert_eq!(measured, 0);
    assert_eq!(w.paints(), paints + 1_996, "a paint a frame");
    let last = 1_999 * POOL;
    assert_eq!(w.seen()[3], (last + 3, 1));
    assert_eq!(w.seen()[39], (last + 39, 0));
}

/// A table's lock is set up with the table (std's macOS mutex allocates
/// on its first lock), so the UI thread's first drain, or first assign, on
/// a new table allocates nothing.
#[test]
fn a_new_tables_first_drain_or_assign_allocates_nothing() {
    let phases = Phases::new(config(), || {}, ());
    let new = || RowTable::<Row>::new(phases.changes(), Capacity::new(8, 8), 2);
    // Every end kept: the worker's drop locks.
    let RowTable {
        tx: _tx,
        mut feed,
        slots: _slots,
        worker: _worker,
    } = new();
    let drained = allocations(|| {
        feed.drain(Budget::UNLIMITED, |_, _| {});
    });
    let RowTable {
        tx: _tx2,
        feed: _feed2,
        mut slots,
        worker: _worker2,
    } = new();
    let assigned = allocations(|| {
        slots.assign(&[(0, NO_ROW)], |_, _| {}).expect("no key");
    });
    assert_eq!((drained, assigned), (0, 0));
}

/// A row table given to a removed state, or another window's, is refused.
#[test]
#[should_panic(expected = "which was removed")]
fn a_row_table_for_a_removed_state_is_refused() {
    let mut phases = Phases::new(config(), || {}, ());
    let RowTable {
        tx: _tx,
        feed,
        slots: _slots,
        worker: _worker,
    } = RowTable::<Row>::new(phases.changes(), Capacity::new(8, 0), 2);
    let mut lease = phases.lease();
    let gone = lease.insert_state(|_| ());
    assert!(lease.remove_state(gone));
    lease.own_row_table(feed, gone, |(): &mut (), _, _, _| {});
}

#[test]
#[should_panic(expected = "a window owns only its own row tables")]
fn another_windows_row_table_is_refused() {
    let mut phases = Phases::new(config(), || {}, ());
    let other = Phases::new(config(), || {}, ());
    let RowTable {
        tx: _tx,
        feed,
        slots: _slots,
        worker: _worker,
    } = RowTable::<Row>::new(other.changes(), Capacity::new(8, 0), 2);
    let mut lease = phases.lease();
    let st = lease.insert_state(|_| ());
    lease.own_row_table(feed, st, |(): &mut (), _, _, _| {});
}

/// Rows of 128 bytes, for the measured `assign` wait.
#[cfg(target_os = "macos")]
type Wide = [u64; 16];

/// Set the calling thread's QoS class (`QOS_CLASS_UTILITY` is 0x11,
/// `QOS_CLASS_USER_INTERACTIVE` 0x21).
#[cfg(target_os = "macos")]
fn set_qos(class: u32) {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    }
    // SAFETY: sets the calling thread's own QoS class; nothing is borrowed.
    assert_eq!(unsafe { pthread_set_qos_class_self_np(class, 0) }, 0);
}

/// `calls` times of the UI thread's `assign`, sorted, 2 ms apart, beside a
/// writer that pages `upsert_all` over all `rows` keys back to back, a page
/// of 1,024 keys a call in a scattered order, at utility QoS; with no
/// writer, the control (what the assign and the thread's own scheduling
/// cost).
#[cfg(target_os = "macos")]
fn assign_waits(rows: u32, calls: usize, writer: bool) -> Vec<std::time::Duration> {
    let changes = kui_core::cells::Changes::new(64, || {});
    let RowTable {
        tx,
        feed: _feed,
        mut slots,
        worker: _worker,
    } = RowTable::<Wide>::new(&changes, Capacity::new(rows, rows), 4);
    let mut keys = Vec::new();
    tx.extend(&vec![[0; 16]; rows as usize], &mut keys).unwrap();
    // A fixed shuffle (xorshift), so the keys a page writes are scattered.
    let mut order = keys;
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    for at in (1..order.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        order.swap(at, usize::try_from(seed % (at as u64 + 1)).unwrap());
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(!writer));
    let writer = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            set_qos(0x11);
            let mut pairs = Vec::with_capacity(1_024);
            let mut pass = 0_u64;
            while !stop.load(Ordering::Relaxed) {
                pass += 1;
                for page in order.chunks(1_024) {
                    pairs.clear();
                    pairs.extend(page.iter().map(|&key| (key, [pass; 16])));
                    tx.upsert_all(&pairs).unwrap();
                }
            }
        })
    };
    set_qos(0x21);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let mut waits = Vec::with_capacity(calls);
    for call in 0..calls {
        std::thread::sleep(std::time::Duration::from_millis(2));
        let key = [7, rows / 2][call % 2];
        let start = Instant::now();
        slots.assign(&[(0, key)], |_, _| {}).unwrap();
        waits.push(start.elapsed());
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    waits.sort_unstable();
    waits
}

/// Measured, not a bound: how long the UI thread's `assign` takes beside a
/// saturating writer and with none ([`assign_waits`]), 2,000 calls at
/// 100,000 and at 1,000,000 rows of 128 bytes. Prints p50, p99, p99.9 and
/// the max of each; read them with the machine's load and the writer's
/// QoS, the control first. Opt in, alone and in release:
/// `cargo test --release -p kui-core --test row_table -- --ignored
/// --nocapture assign_wait`.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a measurement: run alone, in release, with --ignored --nocapture"]
fn assign_wait_beside_a_saturating_writer() {
    for rows in [100_000, 1_000_000] {
        for (arm, writer) in [("no writer", false), ("a writer", true)] {
            let waits = assign_waits(rows, 2_000, writer);
            println!(
                "assign, {rows} rows of 128 B, {arm}: p50 {:?}, p99 {:?}, p99.9 {:?}, max {:?}",
                waits[waits.len() / 2],
                waits[waits.len() * 99 / 100],
                waits[waits.len() * 999 / 1_000],
                waits[waits.len() - 1]
            );
        }
    }
}
