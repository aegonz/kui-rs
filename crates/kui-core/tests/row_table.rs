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

/// A checked write at the UI end, as an edit's commit makes it: its check
/// sees the row the table holds, so a writer's change to the row's first
/// half since the window last drew it is kept, and the next frame shows
/// both. An undo made the same way, which checks its own half is still the
/// edit's, puts back that half only. The writes and the frame allocate
/// nothing once warm.
#[test]
fn a_writers_change_survives_the_commit() {
    let mut w = Window::new(config(), 8, 2, 8);
    w.show(&[(0, 5), (1, 0)]);
    warm(&mut w);
    assert_eq!(w.seen(), [(5, 0), (0, 1)]);
    let tx = w.tx.clone();
    let measured = allocations(|| {
        tx.upsert(5, (50, 0)).unwrap();
        let commit = tx.update_ui(5, |&(first, _)| Some((first, 7)));
        assert_eq!(commit, Ok(((50, 0), (50, 7))));
        w.frame();
    });
    assert_eq!(measured, 0);
    assert_eq!(w.seen()[0], (50, 7), "both changes, in the commit's frame");
    tx.upsert(5, (51, 7)).unwrap();
    let undo = tx.update_ui(5, |&(first, second)| (second == 7).then_some((first, 0)));
    assert_eq!(undo, Ok(((51, 7), (51, 0))));
    w.frame();
    assert_eq!(w.seen()[0], (51, 0), "the writer's half kept");
    tx.upsert(5, (51, 9)).unwrap();
    let late = tx.update_ui(5, |&(first, second)| (second == 7).then_some((first, 0)));
    assert_eq!(late, Err(RowError::Refused), "its half changed elsewhere");
    assert_eq!(tx.get(5), Some((51, 9)));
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
    // Every end kept: the feed's drop locks.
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

/// The kernel's reads the owner-priority measurement prints and checks
/// (macOS): a thread's base and current priority, the process's Darwin
/// role, the load average and the calling thread's CPU time.
#[cfg(target_os = "macos")]
mod kernel {
    // SAFETY: the C library's and the kernel's calls, which every process
    // links.
    unsafe extern "C" {
        fn mach_thread_self() -> u32;
        fn thread_info(port: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
        fn getloadavg(loads: *mut f64, count: i32) -> i32;
        fn getpriority(which: i32, who: u32) -> i32;
        fn clock_gettime_nsec_np(clock: u32) -> u64;
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    }

    /// `QOS_CLASS_USER_INTERACTIVE`, the window's frame thread's class.
    pub const INTERACTIVE: u32 = 0x21;
    /// `QOS_CLASS_DEFAULT`, the spinners' class.
    pub const DEFAULT: u32 = 0x15;
    /// `QOS_CLASS_UTILITY`, the writer's and the worker's class.
    pub const UTILITY: u32 = 0x11;

    /// Set the calling thread's QoS class.
    pub fn set_qos(class: u32) {
        // SAFETY: sets the calling thread's own QoS class; nothing is
        // borrowed.
        assert_eq!(unsafe { pthread_set_qos_class_self_np(class, 0) }, 0);
    }

    /// The calling thread's port (a send right, kept for the run).
    pub fn this_thread() -> u32 {
        // SAFETY: takes no argument and returns the calling thread's port.
        unsafe { mach_thread_self() }
    }

    /// `port`'s base and current priority (`THREAD_EXTENDED_INFO`, 5: two
    /// 64-bit times, then eight 32-bit words, the sixth the current
    /// priority and the seventh the base, then a 64-byte name: 28 words).
    pub fn priority(port: u32) -> (i32, i32) {
        let mut info = [0_i32; 28];
        let mut count = 28_u32;
        // SAFETY: `info` has room for `count` words, and the kernel writes
        // at most `count` of them.
        let read = unsafe { thread_info(port, 5, info.as_mut_ptr(), &raw mut count) };
        assert_eq!(read, 0, "thread_info of port {port}");
        (info[10], info[9])
    }

    /// The process's Darwin role (`getpriority(PRIO_DARWIN_ROLE, 0)`; 1 is
    /// `UI_FOCAL`, the frontmost app's).
    pub fn role() -> i32 {
        // SAFETY: reads this process's role; nothing is borrowed.
        unsafe { getpriority(6, 0) }
    }

    /// The one-minute load average.
    pub fn load() -> f64 {
        let mut loads = [0.0_f64; 3];
        // SAFETY: `loads` has room for the 3 samples asked for.
        assert_eq!(unsafe { getloadavg(loads.as_mut_ptr(), 3) }, 3);
        loads[0]
    }

    /// The calling thread's CPU time, in ns (`CLOCK_THREAD_CPUTIME_ID`).
    pub fn cpu_ns() -> u64 {
        // SAFETY: reads a clock; nothing is borrowed.
        unsafe { clock_gettime_nsec_np(16) }
    }
}

/// Rows of 128 bytes. While [`HOLD`] is set, a row's `==` (which a write
/// runs under the table's lock) first spins 200 µs of the calling thread's
/// CPU time: the donation arm's hold.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
struct Wide([u64; 16]);

#[cfg(target_os = "macos")]
static HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "macos")]
impl PartialEq for Wide {
    fn eq(&self, other: &Self) -> bool {
        if HOLD.load(Ordering::Relaxed) {
            let from = kernel::cpu_ns();
            while kernel::cpu_ns() - from < 200_000 {
                std::hint::spin_loop();
            }
        }
        self.0 == other.0
    }
}

/// The calls one arm timed: the UI thread's drain, its one-slot `assign`
/// and its window-sized `assign` (16 pairs, 8 of them changing), each
/// call's time. The two assigns take turns going first after the drain,
/// two calls each: `[FIRST]` holds the calls that went first, `[SECOND]`
/// those that followed the other assign (the line and the floor count
/// only the first: a second call can wait behind the first's write).
#[cfg(target_os = "macos")]
#[derive(Default)]
struct Arm {
    drains: Vec<std::time::Duration>,
    singles: [Vec<std::time::Duration>; 2],
    windows: [Vec<std::time::Duration>; 2],
}

/// An assign that went first after the drain ([`Arm`]).
#[cfg(target_os = "macos")]
const FIRST: usize = 0;

/// An assign that followed the other ([`Arm`]).
#[cfg(target_os = "macos")]
const SECOND: usize = 1;

/// A wait is contended past 10 µs.
#[cfg(target_os = "macos")]
const CONTENDED: std::time::Duration = std::time::Duration::from_micros(10);

/// p50, p99, p99.9 and the max of `waits` (sorted here), and how many are
/// over [`CONTENDED`].
#[cfg(target_os = "macos")]
fn spread(waits: &mut [std::time::Duration]) -> [std::time::Duration; 4] {
    waits.sort_unstable();
    let at = |per_mille: usize| waits[(waits.len() * per_mille / 1_000).min(waits.len() - 1)];
    [at(500), at(990), at(999), waits[waits.len() - 1]]
}

#[cfg(target_os = "macos")]
fn contended(waits: &[std::time::Duration]) -> usize {
    waits.iter().filter(|&&wait| wait > CONTENDED).count()
}

/// Whether `waits` (sorted) meet the pass line set in advance: p99.9 at
/// most 0.25 ms and the max at most 1 ms.
#[cfg(target_os = "macos")]
fn under_the_line(waits: &mut [std::time::Duration]) -> bool {
    let [_, _, p999, max] = spread(waits);
    p999 <= std::time::Duration::from_micros(250) && max <= std::time::Duration::from_millis(1)
}

#[cfg(target_os = "macos")]
fn print_arm(name: &str, arm: &mut Arm) {
    let [singles_first, singles_second] = &mut arm.singles;
    let [windows_first, windows_second] = &mut arm.windows;
    for (call, waits) in [
        ("drain", &mut arm.drains),
        ("assign 1 slot, first", singles_first),
        ("assign 1 slot, second", singles_second),
        ("assign 16 slots, first", windows_first),
        ("assign 16 slots, second", windows_second),
    ] {
        let [p50, p99, p999, max] = spread(waits);
        println!(
            "  {name}, {call}: p50 {p50:?}, p99 {p99:?}, p99.9 {p999:?}, max {max:?}, \
             {} contended (over 10 µs) of {}",
            contended(waits),
            waits.len()
        );
    }
}

/// What the writer does while its blocks run.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Load {
    /// Pages `upsert_all` over every key back to back, a page of 1,024 keys
    /// a call, in a scattered order.
    Pages,
    /// Upserts one key back to back, each write holding the lock for
    /// 200 µs of its CPU time ([`HOLD`]).
    Hold,
    /// Upserts one key no slot shows back to back with its stored row: an
    /// equal row sets no dirty bit and wakes no worker, so the lock's only
    /// traffic is this writer's and the UI thread's ([`assign_wait_tight`]).
    Tight,
}

/// The writer of [`table_run`], at utility QoS, its port in `port`: while
/// `flags[0]` (writing) is set, pages `upsert_all` over `order` back to
/// back ([`Load::Pages`]), upserts `held` back to back, each write's wall
/// time kept ([`Load::Hold`]), or upserts `held` back to back with its
/// stored row, no time kept ([`Load::Tight`]); idle 1 ms at a time while it
/// is not; ends
/// once `flags[1]` (stop) is set, with the held writes' wall times and how
/// many writes it made (pages or upserts), so a starved writer shows.
#[cfg(target_os = "macos")]
fn spawn_writer(
    tx: RowTableTx<Wide>,
    load: Load,
    order: Vec<u32>,
    held: u32,
    flags: [Arc<std::sync::atomic::AtomicBool>; 2],
    port: Arc<std::sync::atomic::AtomicU32>,
) -> std::thread::JoinHandle<(Vec<std::time::Duration>, u64)> {
    std::thread::spawn(move || {
        let [writing, stop] = flags;
        kernel::set_qos(kernel::UTILITY);
        port.store(kernel::this_thread(), Ordering::Release);
        let mut pairs = Vec::with_capacity(1_024);
        let mut holds = Vec::with_capacity(1 << 20);
        let (mut pass, mut writes) = (0_u64, 0_u64);
        while !stop.load(Ordering::Relaxed) {
            if !writing.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            pass += 1;
            match load {
                Load::Pages => {
                    for page in order.chunks(1_024) {
                        if !writing.load(Ordering::Relaxed) {
                            break;
                        }
                        pairs.clear();
                        pairs.extend(page.iter().map(|&key| (key, Wide([pass; 16]))));
                        tx.upsert_all(&pairs).unwrap();
                        writes += 1;
                    }
                }
                Load::Hold => {
                    let start = Instant::now();
                    tx.upsert(held, Wide([pass; 16])).unwrap();
                    writes += 1;
                    if holds.len() < holds.capacity() {
                        holds.push(start.elapsed());
                    }
                }
                Load::Tight => {
                    tx.upsert(held, Wide([0; 16])).unwrap();
                    writes += 1;
                }
            }
        }
        (holds, writes)
    })
}

/// `keys` in a fixed scattered order (xorshift), so the keys a writer's
/// page writes are scattered over the table.
#[cfg(target_os = "macos")]
fn scattered(keys: &[u32]) -> Vec<u32> {
    let mut order = keys.to_vec();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    for at in (1..order.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        order.swap(at, usize::try_from(seed % (at as u64 + 1)).unwrap());
    }
    order
}

/// One table's run: its no-writer and writer arms, the writer's holds'
/// wall times (the hold arm's) and its writes, and the writer's and the
/// worker's priorities at the start and at the end.
#[cfg(target_os = "macos")]
struct TableRun {
    quiet: Arm,
    loaded: Arm,
    holds: Vec<std::time::Duration>,
    writes: u64,
    writer: [(i32, i32); 2],
    worker: [(i32, i32); 2],
}

/// The UI thread's calls on a table of `rows` rows of 128 bytes shown
/// through a pool of 64 slots, 48 of them showing keys (a window's list),
/// beside a writer and a worker at utility QoS. Blocks of `per_block`
/// calls, 2 ms apart, alternate no writer and `load` (ABBA, so each pair
/// of arms runs at one load); each call drains, then assigns one slot and
/// 16 (8 of them to other keys each call), as a frame that realizes a
/// window does, the 16 first in every other pair of calls: the second
/// assign of a call seldom waits (the writer has just stood aside for the
/// first), so each order gives the other assign its contended calls, kept
/// apart by position ([`Arm`]). The worker waits and takes throughout.
#[cfg(target_os = "macos")]
fn table_run(rows: u32, load: Load, blocks: usize, per_block: usize) -> TableRun {
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use std::time::Duration;
    let changes = kui_core::cells::Changes::new(64, || {});
    let RowTable {
        tx,
        mut feed,
        mut slots,
        mut worker,
    } = RowTable::<Wide>::new(&changes, Capacity::new(rows, rows), 64);
    let mut keys = Vec::new();
    tx.extend(&vec![Wide([0; 16]); rows as usize], &mut keys)
        .unwrap();
    let spacing = rows / 48;
    let shown: Vec<(u32, u32)> = (0..48)
        .map(|slot| (slot, keys[(slot * spacing) as usize]))
        .collect();
    slots.assign(&shown, |_, _| {}).unwrap();
    let moved: [Vec<(u32, u32)>; 2] = [
        shown[..16].to_vec(),
        shown[..16]
            .iter()
            .enumerate()
            .map(|(at, &(slot, key))| (slot, if at < 8 { key + 1 } else { key }))
            .collect(),
    ];
    // Keys no slot shows (shown keys sit at multiples of `spacing`).
    let single = [keys[7], keys[(rows / 2 + 3) as usize]];
    let order = scattered(&keys);
    let (writing, stop) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (writer_port, worker_port) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let writer = spawn_writer(
        tx.clone(),
        load,
        order,
        keys[1],
        [Arc::clone(&writing), Arc::clone(&stop)],
        Arc::clone(&writer_port),
    );
    let worker = {
        let port = Arc::clone(&worker_port);
        std::thread::spawn(move || {
            kernel::set_qos(kernel::UTILITY);
            port.store(kernel::this_thread(), Ordering::Release);
            while worker.wait() {
                worker.take(|_, _| {});
            }
        })
    };
    while writer_port.load(Ordering::Acquire) == 0 || worker_port.load(Ordering::Acquire) == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    let ports = [
        writer_port.load(Ordering::Acquire),
        worker_port.load(Ordering::Acquire),
    ];
    let at_start = ports.map(kernel::priority);
    let (mut quiet, mut loaded) = (Arm::default(), Arm::default());
    for arm in [&mut quiet, &mut loaded] {
        arm.drains.reserve(blocks / 2 * per_block);
        for calls in arm.singles.iter_mut().chain(&mut arm.windows) {
            calls.reserve(blocks / 4 * per_block);
        }
    }
    let mut call = 0_usize;
    for block in 0..blocks {
        let writer_on = matches!(block % 4, 1 | 2);
        writing.store(writer_on, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(20));
        let arm = if writer_on { &mut loaded } else { &mut quiet };
        for _ in 0..per_block {
            std::thread::sleep(Duration::from_millis(2));
            call += 1;
            let start = Instant::now();
            feed.drain(Budget::UNLIMITED, |_, _| {});
            let drained = Instant::now();
            let single_first = (call / 2).is_multiple_of(2);
            let (one, window) = if single_first {
                slots.assign(&[(63, single[call % 2])], |_, _| {}).unwrap();
                let assigned = Instant::now();
                slots.assign(&moved[call % 2], |_, _| {}).unwrap();
                (assigned - drained, assigned.elapsed())
            } else {
                slots.assign(&moved[call % 2], |_, _| {}).unwrap();
                let moved_at = Instant::now();
                slots.assign(&[(63, single[call % 2])], |_, _| {}).unwrap();
                (moved_at.elapsed(), moved_at - drained)
            };
            let (single_at, window_at) = if single_first {
                (FIRST, SECOND)
            } else {
                (SECOND, FIRST)
            };
            arm.drains.push(drained - start);
            arm.singles[single_at].push(one);
            arm.windows[window_at].push(window);
        }
    }
    let at_end = ports.map(kernel::priority);
    writing.store(false, Ordering::Relaxed);
    stop.store(true, Ordering::Relaxed);
    let (holds, made) = writer.join().unwrap();
    drop(feed);
    worker.join().unwrap();
    TableRun {
        quiet,
        loaded,
        holds,
        writes: made,
        writer: [at_start[0], at_end[0]],
        worker: [at_start[1], at_end[1]],
    }
}

/// `count` threads at the default QoS class that spin until `stop` is
/// set, and their ports.
#[cfg(target_os = "macos")]
fn spinners(
    count: usize,
    stop: &Arc<std::sync::atomic::AtomicBool>,
) -> (Vec<u32>, Vec<std::thread::JoinHandle<()>>) {
    let ports: Arc<Vec<std::sync::atomic::AtomicU32>> = Arc::new(
        (0..count)
            .map(|_| std::sync::atomic::AtomicU32::new(0))
            .collect(),
    );
    let threads = (0..count)
        .map(|at| {
            let (stop, ports) = (Arc::clone(stop), Arc::clone(&ports));
            std::thread::spawn(move || {
                kernel::set_qos(kernel::DEFAULT);
                ports[at].store(kernel::this_thread(), Ordering::Release);
                let mut spun = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    spun = std::hint::black_box(spun.wrapping_add(1));
                }
            })
        })
        .collect();
    while ports.iter().any(|port| port.load(Ordering::Acquire) == 0) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    (
        ports
            .iter()
            .map(|port| port.load(Ordering::Acquire))
            .collect(),
        threads,
    )
}

/// Every spinner's base and current priority.
#[cfg(target_os = "macos")]
fn spinner_priorities(ports: &[u32]) -> Vec<(i32, i32)> {
    ports.iter().map(|&port| kernel::priority(port)).collect()
}

/// A writer arm's verdict against the pass line: FAIL if over it, whatever
/// its contended calls; under it, INCONCLUSIVE unless it has 200 more
/// contended calls than its no-writer arm (a starved writer, or slow calls
/// with no writer, cannot vouch for a PASS), else PASS.
#[cfg(target_os = "macos")]
fn writer_verdict(
    waits: &mut [std::time::Duration],
    quiet: &[std::time::Duration],
    line: impl Fn(&mut [std::time::Duration]) -> bool,
) -> String {
    let (loaded_count, quiet_count) = (contended(waits), contended(quiet));
    if !line(waits) {
        format!("FAIL ({loaded_count} contended against {quiet_count} with no writer)")
    } else if loaded_count < quiet_count + 200 {
        format!(
            "INCONCLUSIVE ({loaded_count} contended calls against {quiet_count} with no \
             writer, fewer than 200 more; under the line)"
        )
    } else {
        format!("PASS ({loaded_count} contended against {quiet_count} with no writer)")
    }
}

/// A writer arm's verdict: over the line it fails whatever its contended
/// calls; under it, too few contended calls more than the no-writer arm
/// leave it inconclusive, and enough pass it.
#[cfg(target_os = "macos")]
#[test]
fn a_writer_arm_over_the_line_fails_whatever_its_floor() {
    use std::time::Duration;
    let quiet = vec![Duration::from_micros(1); 1_000];
    let mut over: Vec<Duration> = std::iter::repeat_n(Duration::from_micros(1), 1_000)
        .chain(std::iter::repeat_n(Duration::from_millis(2), 5))
        .collect();
    let mut under_few = vec![Duration::from_micros(1); 1_000];
    let mut under_many = vec![Duration::from_micros(20); 1_000];
    for (name, waits, verdict) in [
        ("over the line, 5 contended", &mut over, "FAIL"),
        (
            "under the line, none contended",
            &mut under_few,
            "INCONCLUSIVE",
        ),
        ("under the line, 1,000 contended", &mut under_many, "PASS"),
    ] {
        let read = writer_verdict(waits, &quiet, under_the_line);
        assert!(read.starts_with(verdict), "{name}: {read}");
    }
}

/// A measurement's build check: a debug build's times say nothing of
/// the product's, so it stops the run as INVALID.
#[cfg(target_os = "macos")]
fn refuse_a_debug_build() {
    let debug = std::hint::black_box(cfg!(debug_assertions));
    assert!(
        !debug,
        "INVALID: a debug build (run the release test binary)"
    );
}

/// One spinner a core of the measuring machine (12: 8 performance, 4
/// efficiency).
#[cfg(target_os = "macos")]
const SPINNERS: usize = 12;

/// The UI thread's `assign` wait at the owner's priority, measured against
/// a pass line set in advance: beside 12 default-QoS spinners, at 100,000
/// and 1,000,000 rows of 128 bytes with a saturating writer, p99.9 at most
/// 0.25 ms and the max at most 1 ms (the one-slot and the 16-slot assign
/// alike); in the donation arm (a writer whose each write holds the lock
/// for 200 µs of its CPU time), the max at most 0.5 ms. 20,000 calls an
/// arm, 2 ms apart, in blocks of 1,000 (ABBA: no writer, writer); each
/// assign is judged over its 10,000 calls that went first.
///
/// Valid only under `at-owner-priority.sh` (the process's role `UI_FOCAL`):
/// the UI thread's base priority 47, the writer's and the worker's below
/// 31, every spinner's 31, each the same at the end; a debug build
/// refuses. A writer arm over the line FAILS; one under it with fewer
/// than 200 more contended calls (over 10 µs) than its no-writer arm is
/// INCONCLUSIVE. A no-writer arm over the line voids its table's run,
/// which runs again, twice at most. The line, the floor and the void count
/// only the assigns that went first after the drain ([`Arm`]); the second
/// ones are printed beside them. Prints
/// PASS, FAIL, INCONCLUSIVE or INVALID, and fails on anything but PASS. A
/// PASS holds only beside [`assign_wait_donation_control`]'s BROKE in the
/// same quiet window (run the control first). Run the release test binary
/// itself, not through cargo (the role holds across exec, not fork):
/// `at-owner-priority.sh target/release/deps/row_table-<hash> --ignored
/// --nocapture --exact assign_wait_at_the_owners_priority`.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a measurement: run alone, in release, under at-owner-priority.sh"]
#[allow(clippy::too_many_lines)]
fn assign_wait_at_the_owners_priority() {
    refuse_a_debug_build();
    kernel::set_qos(kernel::INTERACTIVE);
    let ui = kernel::this_thread();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (spinner_ports, spinning) = spinners(SPINNERS, &stop);
    std::thread::sleep(std::time::Duration::from_millis(200));
    let (role, ui_start, spinners_start) = (
        kernel::role(),
        kernel::priority(ui),
        spinner_priorities(&spinner_ports),
    );
    println!(
        "assign at the owner's priority: role {role}, release build, load {:.1}; \
         UI thread base/current {ui_start:?}, spinners {spinners_start:?}",
        kernel::load()
    );
    let mut invalid = Vec::new();
    if role != 1 || ui_start.0 != 47 || spinners_start.iter().any(|spinner| spinner.0 != 31) {
        invalid.push(format!(
            "role {role}, UI thread {ui_start:?}, spinners {spinners_start:?}"
        ));
    }
    let mut verdicts = Vec::new();
    let check = |name: String, run: &TableRun, invalid: &mut Vec<String>| {
        println!(
            "  {name}: writer base/current {:?} -> {:?}, worker {:?} -> {:?}; the writer made \
             {} writes in its blocks",
            run.writer[0], run.writer[1], run.worker[0], run.worker[1], run.writes
        );
        for (who, [start, end]) in [("writer", run.writer), ("worker", run.worker)] {
            if start.0 >= 31 || end.0 != start.0 {
                invalid.push(format!("{name}: {who} {start:?} -> {end:?}"));
            }
        }
    };
    for rows in [100_000, 1_000_000] {
        for attempt in 0..3 {
            let mut run = table_run(rows, Load::Pages, 40, 1_000);
            let name = format!("{rows} rows, run {}", attempt + 1);
            check(name.clone(), &run, &mut invalid);
            print_arm(&format!("{name}, no writer"), &mut run.quiet);
            print_arm(&format!("{name}, a writer"), &mut run.loaded);
            let quiet_over = !under_the_line(&mut run.quiet.singles[FIRST])
                || !under_the_line(&mut run.quiet.windows[FIRST]);
            if quiet_over && attempt < 2 {
                println!("  {name}: the no-writer arm is over the line; its run is void, rerun");
                continue;
            }
            for (call, waits, quiet) in [
                (
                    "assign 1 slot",
                    &mut run.loaded.singles[FIRST],
                    &run.quiet.singles[FIRST],
                ),
                (
                    "assign 16 slots",
                    &mut run.loaded.windows[FIRST],
                    &run.quiet.windows[FIRST],
                ),
            ] {
                let verdict = if quiet_over {
                    "VOID (no-writer arm over the line, 3 runs)".to_owned()
                } else {
                    writer_verdict(waits, quiet, under_the_line)
                };
                verdicts.push((format!("{rows} rows, a writer, {call}"), verdict));
            }
            break;
        }
    }
    let under_half_a_ms = |waits: &mut [std::time::Duration]| {
        let [.., max] = spread(waits);
        max <= std::time::Duration::from_micros(500)
    };
    for attempt in 0..3 {
        HOLD.store(true, Ordering::Relaxed);
        let mut run = table_run(1_000, Load::Hold, 40, 1_000);
        HOLD.store(false, Ordering::Relaxed);
        let name = format!("donation, 1,000 rows, run {}", attempt + 1);
        check(name.clone(), &run, &mut invalid);
        print_arm(&format!("{name}, no writer"), &mut run.quiet);
        print_arm(&format!("{name}, a 200 µs holder"), &mut run.loaded);
        let [p50, p99, p999, max] = spread(&mut run.holds);
        println!(
            "  {name}: the writer's {} holds' wall times p50 {p50:?}, p99 {p99:?}, p99.9 \
             {p999:?}, max {max:?}",
            run.holds.len()
        );
        let quiet_over = !under_half_a_ms(&mut run.quiet.singles[FIRST])
            || !under_half_a_ms(&mut run.quiet.windows[FIRST]);
        if quiet_over && attempt < 2 {
            println!("  {name}: the no-writer arm is over the line; its run is void, rerun");
            continue;
        }
        for (call, waits, quiet) in [
            (
                "assign 1 slot",
                &mut run.loaded.singles[FIRST],
                &run.quiet.singles[FIRST],
            ),
            (
                "assign 16 slots",
                &mut run.loaded.windows[FIRST],
                &run.quiet.windows[FIRST],
            ),
        ] {
            let verdict = if quiet_over {
                "VOID (no-writer arm over the line, 3 runs)".to_owned()
            } else {
                writer_verdict(waits, quiet, under_half_a_ms)
            };
            verdicts.push((format!("donation, {call}"), verdict));
        }
        break;
    }
    let (ui_end, spinners_end) = (kernel::priority(ui), spinner_priorities(&spinner_ports));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for thread in spinning {
        thread.join().unwrap();
    }
    println!(
        "  at the end: UI thread {ui_end:?}, spinners {spinners_end:?}, load {:.1}",
        kernel::load()
    );
    let moved = spinners_start
        .iter()
        .zip(&spinners_end)
        .any(|(start, end)| start.0 != end.0);
    if ui_end.0 != ui_start.0 || moved {
        invalid.push(format!(
            "at the end: UI thread {ui_end:?}, spinners {spinners_end:?}"
        ));
    }
    for (arm, verdict) in &verdicts {
        println!("  verdict, {arm}: {verdict}");
    }
    let verdict = if !invalid.is_empty() {
        format!("INVALID ({})", invalid.join("; "))
    } else if verdicts
        .iter()
        .all(|(_, verdict)| verdict.starts_with("PASS"))
    {
        "PASS".to_owned()
    } else if verdicts
        .iter()
        .any(|(_, verdict)| verdict.starts_with("FAIL"))
    {
        "FAIL".to_owned()
    } else {
        "INCONCLUSIVE".to_owned()
    };
    println!(
        "assign at the owner's priority: {verdict} (a PASS holds only beside the donation \
         control's BROKE in the same quiet window)"
    );
    assert_eq!(verdict, "PASS");
}

/// The donation arm's positive control: the same arm with every thread at
/// the agents' launch's priority (31: run the release test binary with no
/// wrapper), where the blocked UI thread lends the holder no priority over
/// the spinners. The `assign` wait must break 0.5 ms, or the owner-priority
/// run cannot tell a donated wait from an undonated one and is INVALID.
/// Valid only with the UI thread and every spinner at base priority 31.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a measurement: run alone, in release, with no wrapper"]
fn assign_wait_donation_control() {
    refuse_a_debug_build();
    kernel::set_qos(kernel::INTERACTIVE);
    let ui = kernel::this_thread();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (spinner_ports, spinning) = spinners(SPINNERS, &stop);
    std::thread::sleep(std::time::Duration::from_millis(200));
    let (role, ui_start, spinners_start) = (
        kernel::role(),
        kernel::priority(ui),
        spinner_priorities(&spinner_ports),
    );
    println!(
        "donation control: role {role}, release build, load {:.1}; UI thread base/current \
         {ui_start:?}, spinners {spinners_start:?}",
        kernel::load()
    );
    HOLD.store(true, Ordering::Relaxed);
    let mut run = table_run(1_000, Load::Hold, 40, 1_000);
    HOLD.store(false, Ordering::Relaxed);
    let (ui_end, spinners_end) = (kernel::priority(ui), spinner_priorities(&spinner_ports));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for thread in spinning {
        thread.join().unwrap();
    }
    println!(
        "  writer base/current {:?} -> {:?}, worker {:?} -> {:?}, the writer's writes {}; at \
         the end: UI thread {ui_end:?}, spinners {spinners_end:?}",
        run.writer[0], run.writer[1], run.worker[0], run.worker[1], run.writes
    );
    print_arm("control, no writer", &mut run.quiet);
    print_arm("control, a 200 µs holder", &mut run.loaded);
    let [p50, p99, p999, max] = spread(&mut run.holds);
    println!(
        "  control: the writer's {} holds' wall times p50 {p50:?}, p99 {p99:?}, p99.9 \
         {p999:?}, max {max:?}",
        run.holds.len()
    );
    let valid = ui_start.0 == 31
        && ui_end.0 == 31
        && spinners_start
            .iter()
            .chain(&spinners_end)
            .all(|spinner| spinner.0 == 31);
    let [.., max] = spread(&mut run.loaded.singles[FIRST]);
    let verdict = if !valid {
        "INVALID (not every thread at 31)"
    } else if max > std::time::Duration::from_micros(500) {
        "BROKE 0.5 ms (the control sees an undonated wait)"
    } else {
        "INVALID (the control stayed under 0.5 ms)"
    };
    println!("donation control: {verdict}");
    assert!(verdict.starts_with("BROKE"), "{verdict}");
}

/// The pthread mutex's mode in this process (macOS), for a mutex made as
/// std's `Mutex` makes one (`PTHREAD_MUTEX_NORMAL`, no policy set):
/// libpthread's options word (the `u32` at byte 12: the policy in bits 6-8,
/// the ulock bit 14) and, while this thread holds it, where the holder is
/// named: its 64-bit thread id in bytes 24-39 (first-fit psynch) or its
/// port in the word at byte 24 (ulock; the word keeps its low two bits for
/// flags, so they are left out of the match).
#[cfg(target_os = "macos")]
mod mutex_mode {
    // SAFETY: the C library's calls, which every process links.
    unsafe extern "C" {
        fn pthread_mutexattr_init(attr: *mut u64) -> i32;
        fn pthread_mutexattr_settype(attr: *mut u64, kind: i32) -> i32;
        fn pthread_mutexattr_destroy(attr: *mut u64) -> i32;
        fn pthread_mutex_init(mutex: *mut u64, attr: *const u64) -> i32;
        fn pthread_mutex_lock(mutex: *mut u64) -> i32;
        fn pthread_mutex_unlock(mutex: *mut u64) -> i32;
        fn pthread_mutex_destroy(mutex: *mut u64) -> i32;
        fn pthread_threadid_np(thread: *mut std::ffi::c_void, id: *mut u64) -> i32;
    }

    /// The mutex's 64 bytes.
    fn bytes(mutex: &[u64; 8]) -> [u8; 64] {
        let mut out = [0_u8; 64];
        for (at, word) in mutex.iter().enumerate() {
            // SAFETY: a read of an initialized `u64` the mutex's calls may
            // have written through a raw pointer.
            let word = unsafe { std::ptr::read_volatile(word) };
            out[at * 8..at * 8 + 8].copy_from_slice(&word.to_ne_bytes());
        }
        out
    }

    fn u32_at(bytes: &[u8; 64], at: usize) -> u32 {
        u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn u64_at(bytes: &[u8; 64], at: usize) -> u64 {
        u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap())
    }

    /// "first-fit psynch", "ulock" or "unknown", then the words read.
    pub fn probe() -> String {
        // `pthread_mutexattr_t` is 16 bytes, `pthread_mutex_t` 64.
        let (mut attr, mut mutex) = ([0_u64; 2], [0_u64; 8]);
        let mut id = 0_u64;
        // SAFETY: `attr` and `mutex` have the C types' sizes and alignment,
        // are initialized before use and destroyed after; 0 is
        // `PTHREAD_MUTEX_NORMAL`; a null thread is the calling one.
        let (options, locked) = unsafe {
            assert_eq!(pthread_mutexattr_init(attr.as_mut_ptr()), 0);
            assert_eq!(pthread_mutexattr_settype(attr.as_mut_ptr(), 0), 0);
            assert_eq!(pthread_mutex_init(mutex.as_mut_ptr(), attr.as_ptr()), 0);
            assert_eq!(pthread_mutexattr_destroy(attr.as_mut_ptr()), 0);
            let options = u32_at(&bytes(&mutex), 12);
            assert_eq!(pthread_mutex_lock(mutex.as_mut_ptr()), 0);
            let locked = bytes(&mutex);
            assert_eq!(pthread_mutex_unlock(mutex.as_mut_ptr()), 0);
            assert_eq!(pthread_mutex_destroy(mutex.as_mut_ptr()), 0);
            assert_eq!(pthread_threadid_np(std::ptr::null_mut(), &raw mut id), 0);
            (options, locked)
        };
        let port = super::kernel::this_thread();
        let (policy, ulock) = ((options >> 6) & 7, (options >> 14) & 1);
        let psynch = [24, 28, 32].iter().any(|&at| u64_at(&locked, at) == id);
        let word = u32_at(&locked, 24);
        let mode = if psynch {
            "first-fit psynch"
        } else if word != 0 && word | 3 == port | 3 {
            "ulock"
        } else {
            "unknown"
        };
        let held: Vec<String> = locked[24..40].iter().map(|b| format!("{b:02x}")).collect();
        format!(
            "{mode} (options 0x{options:08x}: policy {policy}, ulock bit {ulock}; held, bytes \
             24-39 {}, thread id 0x{id:x}, port 0x{port:x})",
            held.concat()
        )
    }
}

/// A Tight run's waits and what ran beside them.
#[cfg(target_os = "macos")]
struct TightRun {
    waits: Vec<std::time::Duration>,
    upserts: u64,
    writer: [(i32, i32); 2],
    worker: [(i32, i32); 2],
}

/// The UI thread's one-slot `assign` on a table of `rows` rows of 128
/// bytes shown through 64 slots, 48 of them showing keys, beside a
/// [`Load::Tight`] writer at utility QoS (on throughout) and a waiting
/// worker at utility QoS (its take of the rows the extend wrote ends before
/// the first call): `calls` calls 1 ms apart, each a drain, then the
/// assign of slot 63 to one of two keys no slot shows, by turns (each
/// assign first after its drain).
#[cfg(target_os = "macos")]
fn tight_run(rows: u32, calls: usize) -> TightRun {
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use std::time::Duration;
    let changes = kui_core::cells::Changes::new(64, || {});
    let RowTable {
        tx,
        mut feed,
        mut slots,
        mut worker,
    } = RowTable::<Wide>::new(&changes, Capacity::new(rows, rows), 64);
    let mut keys = Vec::new();
    tx.extend(&vec![Wide([0; 16]); rows as usize], &mut keys)
        .unwrap();
    let spacing = rows / 48;
    let shown: Vec<(u32, u32)> = (0..48)
        .map(|slot| (slot, keys[(slot * spacing) as usize]))
        .collect();
    slots.assign(&shown, |_, _| {}).unwrap();
    // Keys no slot shows (shown keys sit at multiples of `spacing`).
    let single = [keys[7], keys[(rows / 2 + 3) as usize]];
    let (writing, stop) = (
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicBool::new(false)),
    );
    let (writer_port, worker_port) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    // Set once the worker's first take (the extend's rows) has returned:
    // the timed calls start after it, so the lock's only traffic is the
    // writer's and the UI thread's.
    let caught_up = Arc::new(AtomicBool::new(false));
    let writer = spawn_writer(
        tx.clone(),
        Load::Tight,
        Vec::new(),
        keys[1],
        [Arc::clone(&writing), Arc::clone(&stop)],
        Arc::clone(&writer_port),
    );
    let worker = {
        let (port, caught_up) = (Arc::clone(&worker_port), Arc::clone(&caught_up));
        std::thread::spawn(move || {
            kernel::set_qos(kernel::UTILITY);
            port.store(kernel::this_thread(), Ordering::Release);
            while worker.wait() {
                worker.take(|_, _| {});
                caught_up.store(true, Ordering::Release);
            }
        })
    };
    while writer_port.load(Ordering::Acquire) == 0
        || worker_port.load(Ordering::Acquire) == 0
        || !caught_up.load(Ordering::Acquire)
    {
        std::thread::sleep(Duration::from_millis(1));
    }
    let ports = [
        writer_port.load(Ordering::Acquire),
        worker_port.load(Ordering::Acquire),
    ];
    let at_start = ports.map(kernel::priority);
    std::thread::sleep(Duration::from_millis(20));
    let mut waits = Vec::with_capacity(calls);
    for call in 0..calls {
        std::thread::sleep(Duration::from_millis(1));
        feed.drain(Budget::UNLIMITED, |_, _| {});
        let start = Instant::now();
        slots.assign(&[(63, single[call % 2])], |_, _| {}).unwrap();
        waits.push(start.elapsed());
    }
    let at_end = ports.map(kernel::priority);
    writing.store(false, Ordering::Relaxed);
    stop.store(true, Ordering::Relaxed);
    let (_, upserts) = writer.join().unwrap();
    drop(feed);
    worker.join().unwrap();
    TightRun {
        waits,
        upserts,
        writer: [at_start[0], at_end[0]],
        worker: [at_start[1], at_end[1]],
    }
}

/// The UI thread's one-slot `assign` beside a [`Load::Tight`] writer (the
/// lane-D UI-lock window's arms): beside 12 default-QoS spinners, on
/// 100,000 rows of 128 bytes, 20,000 calls 1 ms apart, each a drain, then
/// the assign. Prints the wait's p50, p99, p99.9 and max, the calls over
/// 1 ms (events) and over 10 µs (contended), the calls over 2 µs (read,
/// not judged), the writer's upserts, the
/// pthread mutex's mode ([`mutex_mode`]) and every priority at the start
/// and the end. INVALID by the owner-priority measurement's rules (role
/// `UI_FOCAL`, the UI thread's base 47, every spinner's 31, the writer's
/// and the worker's below 31, each the same at the end; a debug build
/// refuses); INCONCLUSIVE under 1,000,000 upserts or 200 contended calls;
/// else VALID. The window's lines judge the numbers: this fails only on
/// INVALID. Run the release test binary under `at-owner-priority.sh`, as
/// [`assign_wait_at_the_owners_priority`].
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a measurement: run alone, in release, under at-owner-priority.sh"]
fn assign_wait_tight() {
    refuse_a_debug_build();
    kernel::set_qos(kernel::INTERACTIVE);
    let mode = mutex_mode::probe();
    let ui = kernel::this_thread();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (spinner_ports, spinning) = spinners(SPINNERS, &stop);
    std::thread::sleep(std::time::Duration::from_millis(200));
    let (role, ui_start, spinners_start) = (
        kernel::role(),
        kernel::priority(ui),
        spinner_priorities(&spinner_ports),
    );
    println!(
        "assign wait, tight: role {role}, release build, load {:.1}; mutex mode: {mode} \
         (std's Mutex in this process; the row table's lock is kui_sync::Lock); UI thread \
         base/current {ui_start:?}, spinners {spinners_start:?}",
        kernel::load()
    );
    let mut invalid = Vec::new();
    if role != 1 || ui_start.0 != 47 || spinners_start.iter().any(|spinner| spinner.0 != 31) {
        invalid.push(format!(
            "role {role}, UI thread {ui_start:?}, spinners {spinners_start:?}"
        ));
    }
    let mut run = tight_run(100_000, 20_000);
    let (ui_end, spinners_end) = (kernel::priority(ui), spinner_priorities(&spinner_ports));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for thread in spinning {
        thread.join().unwrap();
    }
    for (who, [start, end]) in [("writer", run.writer), ("worker", run.worker)] {
        if start.0 >= 31 || end.0 != start.0 {
            invalid.push(format!("{who} {start:?} -> {end:?}"));
        }
    }
    let moved = spinners_start
        .iter()
        .zip(&spinners_end)
        .any(|(start, end)| start.0 != end.0);
    if ui_end.0 != ui_start.0 || moved {
        invalid.push(format!(
            "at the end: UI thread {ui_end:?}, spinners {spinners_end:?}"
        ));
    }
    let calls = run.waits.len();
    let events = run
        .waits
        .iter()
        .filter(|&&wait| wait > std::time::Duration::from_millis(1))
        .count();
    let contended = contended(&run.waits);
    // Read, not judged: calls that met a held lock, by a lower bar than
    // `contended`'s (the uncontended assign's p50 is about 0.1 µs).
    let met = run
        .waits
        .iter()
        .filter(|&&wait| wait > std::time::Duration::from_micros(2))
        .count();
    let [p50, p99, p999, max] = spread(&mut run.waits);
    println!(
        "  tight, 100000 rows: p50 {p50:?}, p99 {p99:?}, p99.9 {p999:?}, max {max:?}; {events} \
         events (over 1 ms), {contended} contended (over 10 µs), {met} over 2 µs, of {calls}; \
         the writer's upserts {}; writer base/current {:?} -> {:?}, worker {:?} -> {:?}; at \
         the end: UI thread {ui_end:?}, spinners {spinners_end:?}, load {:.1}",
        run.upserts,
        run.writer[0],
        run.writer[1],
        run.worker[0],
        run.worker[1],
        kernel::load()
    );
    let verdict = if !invalid.is_empty() {
        format!("INVALID ({})", invalid.join("; "))
    } else if run.upserts < 1_000_000 || contended < 200 {
        format!(
            "INCONCLUSIVE ({} upserts, {contended} contended: the arm needs 1,000,000 and 200)",
            run.upserts
        )
    } else {
        "VALID".to_owned()
    };
    println!("assign wait, tight: {verdict}; events {events}, max {max:?}, p99.9 {p999:?}");
    assert!(!verdict.starts_with("INVALID"), "{verdict}");
}
