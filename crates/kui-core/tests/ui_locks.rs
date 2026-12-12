//! The UI thread's waits on the inbox's and the latest map's locks at the
//! owner's priority (F-798a, F-798c), measured against the pass line set
//! in advance (M-b), as `tests/row_table.rs` measures the row table's:
//!
//! - a producer folding flat-out into an inbox (every push folds into the
//!   tail, so the lock is the producers' most of the time), a producer
//!   filling an inbox that does not merge (it parks on the full buffer,
//!   and each drain unparks it), and a writer `set_all`-ing 10,000 pairs
//!   flat out into a latest map (79 pages a call): the UI thread's drain,
//!   every 2 ms, p99.9 at most 0.25 ms and the max at most 1 ms;
//! - the donation arm (a fold that holds the inbox's lock for 200 µs of
//!   its CPU time): the max at most 0.5 ms, which only the priority a
//!   blocked UI thread lends the holder keeps; its positive control, with
//!   every thread at 31, must break 0.5 ms.
//!
//! Each arm runs beside 12 spinners at the default QoS class, in blocks of
//! 1,000 drains, ABBA (no writer, writer). Measurements, `#[ignore]`d: run
//! the release test binary alone in a quiet window, under
//! `at-owner-priority.sh` for the arms and with no wrapper for the control
//! (the control first), as the row table's are.
#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use kui_core::cells::Changes;
use kui_core::inbox::{Budget, Inbox, InboxTx, Never, Tail};
use kui_core::latest_map::{LatestMap, LatestMapTx};

/// The kernel's reads the owner-priority measurement prints and checks
/// (macOS): a thread's base and current priority, the process's Darwin
/// role, the load average and the calling thread's CPU time.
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

/// While set, a fold (which a push runs under the inbox's lock) first
/// spins 200 µs of the calling thread's CPU time: the donation arm's hold.
static HOLD: AtomicBool = AtomicBool::new(false);

/// An event of one key: a later one of the same key folds into it.
type Event = (u32, u64);

fn fold_same_key(tail: &mut Event, new: &mut Event) -> bool {
    if HOLD.load(Ordering::Relaxed) {
        let from = kernel::cpu_ns();
        while kernel::cpu_ns() - from < 200_000 {
            std::hint::spin_loop();
        }
    }
    if tail.0 != new.0 {
        return false;
    }
    tail.1 = new.1;
    true
}

/// The keys of the latest map's arm.
const MAP_KEYS: u32 = 10_000;

/// What the writer does while its blocks run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Load {
    /// Pushes one key into a folding inbox back to back.
    Fold,
    /// Pushes back to back into an inbox of 256 that does not merge,
    /// parking on the full buffer. Six times the drains of the others
    /// ([`Load::blocks`]): its writer holds the lock seldom.
    Full,
    /// As `Fold`, each fold holding the lock for 200 µs of its CPU time
    /// ([`HOLD`]), each push's wall time kept.
    Hold,
    /// `set_all`s every key of a latest map of [`MAP_KEYS`] back to back.
    Pages,
}

impl Load {
    /// A drain is contended past this: 2 µs where an uncontended drain
    /// takes well under 1 µs and a blocked one a kernel wait and wake
    /// (`Fold`, `Full`), 10 µs beside the 200 µs holds. The `Pages` drains
    /// apply up to 1,024 keys and hand the rest back, so theirs counts
    /// the drain's own work as well (its line is the stricter for it).
    const fn contended_past(self) -> Duration {
        match self {
            Self::Fold | Self::Full => Duration::from_micros(2),
            Self::Hold | Self::Pages => Duration::from_micros(10),
        }
    }

    /// The writes a writer block must hold for the arm's verdict to count
    /// (a starved writer, or one that never ran, cannot vouch for a PASS):
    /// pushes for `Fold` and `Full`, 200 µs pushes for `Hold`, calls of
    /// 10,000 pairs for `Pages`.
    const fn writes_a_block(self) -> u64 {
        match self {
            Self::Fold | Self::Full => 10_000,
            Self::Hold | Self::Pages => 100,
        }
    }

    /// The blocks of the arm's run: [`BLOCKS`], and six times that for
    /// `Full`, whose parked writer holds the lock seldom (61 of 20,000 drains
    /// met it held in the first owner window), so that its drains meet it
    /// held often enough to count (about 366 expected).
    const fn blocks(self) -> usize {
        match self {
            Self::Full => 6 * BLOCKS,
            Self::Fold | Self::Hold | Self::Pages => BLOCKS,
        }
    }

    /// Whether the arm must also show the UI thread met the lock held: 200
    /// more contended drains than its no-writer arm. Not for `Pages`, whose
    /// contended count includes the drain's own work.
    const fn needs_contention(self) -> bool {
        !matches!(self, Self::Pages)
    }
}

/// The writer's end: an inbox's (folding or not) or the latest map's.
enum Tx {
    Fold(InboxTx<Event, Tail<Event>>),
    Full(InboxTx<Event, Never>),
    Map(LatestMapTx<u32, u64>),
}

/// The UI thread's end.
enum Rx {
    Inbox(Inbox<Event>),
    Map(LatestMap<u32, u64>),
}

impl Rx {
    /// One frame's ingest: the inbox drained whole, or the map within a
    /// budget of 1,024 keys (a frame's), the rest handed back.
    fn drain(&mut self) {
        match self {
            Self::Inbox(inbox) => {
                let _ = inbox.drain(Budget::UNLIMITED, |event| {
                    let _ = std::hint::black_box(event);
                });
            }
            Self::Map(map) => {
                let _ = map.drain(Budget::events(1_024), |key, value| {
                    let _ = std::hint::black_box((key, value));
                });
            }
        }
    }
}

fn ends(load: Load) -> (Tx, Rx, Changes) {
    let changes = Changes::new(64, || {});
    let (tx, rx) = match load {
        Load::Fold | Load::Hold => {
            let (inbox, tx) = Inbox::new(&changes, 1_024, Tail(fold_same_key));
            (Tx::Fold(tx), Rx::Inbox(inbox))
        }
        Load::Full => {
            let (inbox, tx) = Inbox::new(&changes, 256, Never);
            (Tx::Full(tx), Rx::Inbox(inbox))
        }
        Load::Pages => {
            let (map, tx) = LatestMap::new(&changes, MAP_KEYS as usize, 0);
            (Tx::Map(tx), Rx::Map(map))
        }
    };
    (tx, rx, changes)
}

/// The writer, at utility QoS, its port in `port`: while `flags[0]`
/// (writing) is set, writes back to back as `tx` and `load` say; idle 1 ms
/// at a time while it is not; ends once `flags[1]` (stop) is set or its
/// end is closed, with the held pushes' wall times, how many writes it
/// made (pushes or calls) and its CPU time, so a starved writer shows.
fn spawn_writer(
    tx: Tx,
    load: Load,
    flags: [Arc<AtomicBool>; 2],
    port: Arc<AtomicU32>,
) -> std::thread::JoinHandle<(Vec<Duration>, u64, Duration)> {
    std::thread::spawn(move || {
        let [writing, stop] = flags;
        kernel::set_qos(kernel::UTILITY);
        port.store(kernel::this_thread(), Ordering::Release);
        let mut holds = Vec::with_capacity(1 << 20);
        let mut pairs: Vec<(u32, u64)> = (0..MAP_KEYS).map(|key| (key, 0)).collect();
        let (mut n, mut writes) = (0_u64, 0_u64);
        while !stop.load(Ordering::Relaxed) {
            if !writing.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            n += 1;
            let open = match &tx {
                Tx::Fold(tx) if load == Load::Hold => {
                    let start = Instant::now();
                    let open = tx.push((1, n)).is_ok();
                    if holds.len() < holds.capacity() {
                        holds.push(start.elapsed());
                    }
                    open
                }
                Tx::Fold(tx) => tx.push((1, n)).is_ok(),
                Tx::Full(tx) => tx.push((1, n)).is_ok(),
                Tx::Map(tx) => {
                    for pair in &mut pairs {
                        pair.1 = n;
                    }
                    tx.set_all(&pairs).is_ok()
                }
            };
            if !open {
                break;
            }
            writes += 1;
        }
        (holds, writes, Duration::from_nanos(kernel::cpu_ns()))
    })
}

/// One run: its no-writer and writer arms' drain times, the writer's held
/// pushes' wall times (the donation arm's), its writes in the writer's
/// blocks, and its priority at the start and at the end.
struct Run {
    load: Load,
    quiet: Vec<Duration>,
    loaded: Vec<Duration>,
    holds: Vec<Duration>,
    writes: u64,
    cpu: Duration,
    writer: [(i32, i32); 2],
}

/// The UI thread's drain beside a writer at utility QoS doing `load`.
/// Blocks of `per_block` drains, 2 ms apart, alternate no writer and the
/// writer (ABBA, so each pair of arms runs at one load).
fn measure(load: Load, blocks: usize, per_block: usize) -> Run {
    let (tx, mut rx, _changes) = ends(load);
    let (writing, stop) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let port = Arc::new(AtomicU32::new(0));
    let writer_thread = spawn_writer(
        tx,
        load,
        [Arc::clone(&writing), Arc::clone(&stop)],
        Arc::clone(&port),
    );
    while port.load(Ordering::Acquire) == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    let port = port.load(Ordering::Acquire);
    let at_start = kernel::priority(port);
    let (mut quiet, mut loaded) = (
        Vec::with_capacity(blocks / 2 * per_block),
        Vec::with_capacity(blocks / 2 * per_block),
    );
    for block in 0..blocks {
        let writer_on = matches!(block % 4, 1 | 2);
        writing.store(writer_on, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(20));
        // Untimed: what the last block left (a parked writer's events, a
        // map's handed-back keys) is not this block's.
        rx.drain();
        let arm = if writer_on { &mut loaded } else { &mut quiet };
        for _ in 0..per_block {
            std::thread::sleep(Duration::from_millis(2));
            let start = Instant::now();
            rx.drain();
            arm.push(start.elapsed());
        }
    }
    let at_end = kernel::priority(port);
    writing.store(false, Ordering::Relaxed);
    stop.store(true, Ordering::Relaxed);
    // A writer parked on a full inbox wakes at the close.
    drop(rx);
    let (holds, writes, cpu) = writer_thread.join().unwrap();
    Run {
        load,
        quiet,
        loaded,
        holds,
        writes,
        cpu,
        writer: [at_start, at_end],
    }
}

/// p50, p99, p99.9 and the max of `waits` (sorted here).
fn spread(waits: &mut [Duration]) -> [Duration; 4] {
    waits.sort_unstable();
    let at = |per_mille: usize| waits[(waits.len() * per_mille / 1_000).min(waits.len() - 1)];
    [at(500), at(990), at(999), waits[waits.len() - 1]]
}

fn contended(waits: &[Duration], past: Duration) -> usize {
    waits.iter().filter(|&&wait| wait > past).count()
}

/// The pass line set in advance: p99.9 at most 0.25 ms, the max at most
/// 1 ms.
fn under_the_line(waits: &mut [Duration]) -> bool {
    let [_, _, p999, max] = spread(waits);
    p999 <= Duration::from_micros(250) && max <= Duration::from_millis(1)
}

/// The donation arm's line: the max at most 0.5 ms.
fn under_half_a_ms(waits: &mut [Duration]) -> bool {
    let [.., max] = spread(waits);
    max <= Duration::from_micros(500)
}

fn print_arm(name: &str, waits: &mut [Duration], past: Duration) {
    let [p50, p99, p999, max] = spread(waits);
    println!(
        "  {name}, drain: p50 {p50:?}, p99 {p99:?}, p99.9 {p999:?}, max {max:?}, {} contended \
         (over {past:?}) of {}",
        contended(waits, past),
        waits.len()
    );
}

/// The held pushes' wall times (the donation arm's writer), if it made
/// any.
fn print_holds(name: &str, holds: &mut [Duration]) {
    if holds.is_empty() {
        println!("  {name}: the writer made no held push");
        return;
    }
    let [p50, p99, p999, max] = spread(holds);
    println!(
        "  {name}: the writer's {} held pushes' wall times p50 {p50:?}, p99 {p99:?}, p99.9 \
         {p999:?}, max {max:?}",
        holds.len()
    );
}

/// A measurement's build check: a debug build's times say nothing of
/// the product's, so it stops the run as INVALID.
fn refuse_a_debug_build() {
    let debug = std::hint::black_box(cfg!(debug_assertions));
    assert!(
        !debug,
        "INVALID: a debug build (run the release test binary)"
    );
}

/// One spinner a core of the measuring machine (12: 8 performance, 4
/// efficiency).
const SPINNERS: usize = 12;

/// `count` threads at the default QoS class that spin until `stop` is
/// set, and their ports.
fn spinners(count: usize, stop: &Arc<AtomicBool>) -> (Vec<u32>, Vec<std::thread::JoinHandle<()>>) {
    let ports: Arc<Vec<AtomicU32>> = Arc::new((0..count).map(|_| AtomicU32::new(0)).collect());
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
        std::thread::sleep(Duration::from_millis(1));
    }
    (
        ports
            .iter()
            .map(|port| port.load(Ordering::Acquire))
            .collect(),
        threads,
    )
}

fn spinner_priorities(ports: &[u32]) -> Vec<(i32, i32)> {
    ports.iter().map(|&port| kernel::priority(port)).collect()
}

/// The process's setting and the UI thread's and the spinners' priorities
/// at the start, printed; `owner` says which setting is valid (the
/// owner's: role 1, the UI thread 47, every spinner 31; the control's:
/// every thread 31).
struct Setting {
    ui: u32,
    ui_start: (i32, i32),
    spinner_ports: Vec<u32>,
    spinners_start: Vec<(i32, i32)>,
    stop: Arc<AtomicBool>,
    spinning: Vec<std::thread::JoinHandle<()>>,
}

impl Setting {
    fn start(name: &str) -> (Self, i32) {
        refuse_a_debug_build();
        kernel::set_qos(kernel::INTERACTIVE);
        let ui = kernel::this_thread();
        let stop = Arc::new(AtomicBool::new(false));
        let (spinner_ports, spinning) = spinners(SPINNERS, &stop);
        std::thread::sleep(Duration::from_millis(200));
        let (role, ui_start, spinners_start) = (
            kernel::role(),
            kernel::priority(ui),
            spinner_priorities(&spinner_ports),
        );
        println!(
            "{name}: role {role}, release build, load {:.1}; UI thread base/current \
             {ui_start:?}, spinners {spinners_start:?}",
            kernel::load()
        );
        (
            Self {
                ui,
                ui_start,
                spinner_ports,
                spinners_start,
                stop,
                spinning,
            },
            role,
        )
    }

    /// Stop the spinners; the UI thread's and the spinners' priorities at
    /// the end, and whether any moved.
    fn end(self) -> ((i32, i32), Vec<(i32, i32)>, bool) {
        let (ui_end, spinners_end) = (
            kernel::priority(self.ui),
            spinner_priorities(&self.spinner_ports),
        );
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.spinning {
            thread.join().unwrap();
        }
        println!(
            "  at the end: UI thread {ui_end:?}, spinners {spinners_end:?}, load {:.1}",
            kernel::load()
        );
        let moved = ui_end.0 != self.ui_start.0
            || self
                .spinners_start
                .iter()
                .zip(&spinners_end)
                .any(|(start, end)| start.0 != end.0);
        (ui_end, spinners_end, moved)
    }
}

/// A writer arm's verdict against `line`: INCONCLUSIVE when the writer
/// made fewer than its load's writes a writer block, or (but for `Pages`)
/// the UI thread met the lock held in fewer than 200 more drains than with
/// no writer; else PASS or FAIL. An INCONCLUSIVE one says whether it was
/// over the line too.
fn writer_verdict(run: &mut Run, blocks: usize, line: impl Fn(&mut [Duration]) -> bool) -> String {
    let floor = run.load.writes_a_block() * (blocks / 2) as u64;
    let past = run.load.contended_past();
    let under = line(&mut run.loaded);
    let (loaded, quiet) = (contended(&run.loaded, past), contended(&run.quiet, past));
    let counts = format!(
        "{loaded} contended (over {past:?}) against {quiet} with no writer; {} writes, {:?} \
         of the writer's CPU",
        run.writes, run.cpu
    );
    let over_under = if under { "under" } else { "over" };
    if run.writes < floor {
        format!(
            "INCONCLUSIVE (a starved writer: {counts}, fewer than {floor}; {over_under} the line)"
        )
    } else if run.load.needs_contention() && loaded < quiet + 200 {
        format!(
            "INCONCLUSIVE (the lock met held too seldom: {counts}, fewer than 200 more; \
             {over_under} the line)"
        )
    } else if under {
        format!("PASS ({counts})")
    } else {
        format!("FAIL ({counts})")
    }
}

/// Blocks a run, and drains a block.
const BLOCKS: usize = 40;
const PER_BLOCK: usize = 1_000;

/// The UI thread's drain at the owner's priority, against the pass line
/// set in advance: beside 12 default-QoS spinners, a producer folding
/// flat out into an inbox, one filling an inbox that does not merge, and
/// a writer `set_all`-ing 10,000 pairs into a latest map, each p99.9 at
/// most 0.25 ms and the max at most 1 ms; the donation arm (a fold holding
/// the lock for 200 µs of CPU time) the max at most 0.5 ms. 20,000 drains
/// an arm (120,000 for the inbox that does not merge), 2 ms apart, in
/// blocks of 1,000 (ABBA: no writer, writer).
///
/// Valid only under `at-owner-priority.sh` (the process's role `UI_FOCAL`):
/// the UI thread's base priority 47, the writer's below 31, every
/// spinner's 31, each the same at the end; a debug build refuses. A writer
/// arm is INCONCLUSIVE when its writer made too few writes (a starved
/// writer) or, but for the latest map's, when its drains met the lock held
/// in fewer than 200 more calls than with no writer (`Load::writes_a_block`,
/// `Load::contended_past`). A no-writer arm over the line voids its run,
/// which runs again, twice at most. Prints PASS, FAIL, INCONCLUSIVE or
/// INVALID, and fails on anything but PASS. A PASS holds only beside
/// [`drain_wait_donation_control`]'s BROKE in the same quiet window (run
/// the control first). Run the release test binary itself, not through
/// cargo: `at-owner-priority.sh
/// target/release/deps/ui_locks-<hash> --ignored --nocapture --exact
/// drain_wait_at_the_owners_priority`.
#[test]
#[ignore = "a measurement: run alone, in release, under at-owner-priority.sh"]
fn drain_wait_at_the_owners_priority() {
    let (setting, role) = Setting::start("drain at the owner's priority");
    let mut invalid = Vec::new();
    if role != 1
        || setting.ui_start.0 != 47
        || setting.spinners_start.iter().any(|spinner| spinner.0 != 31)
    {
        invalid.push(format!(
            "role {role}, UI thread {:?}, spinners {:?}",
            setting.ui_start, setting.spinners_start
        ));
    }
    let mut verdicts = Vec::new();
    for (load, line, line_name) in [
        (
            Load::Fold,
            under_the_line as fn(&mut [Duration]) -> bool,
            "M-b",
        ),
        (Load::Full, under_the_line, "M-b"),
        (Load::Pages, under_the_line, "M-b"),
        (Load::Hold, under_half_a_ms, "0.5 ms"),
    ] {
        for attempt in 0..3 {
            HOLD.store(load == Load::Hold, Ordering::Relaxed);
            let mut run = measure(load, load.blocks(), PER_BLOCK);
            HOLD.store(false, Ordering::Relaxed);
            let name = format!("{load:?}, run {}", attempt + 1);
            println!(
                "  {name}: writer base/current {:?} -> {:?}, {} writes in its blocks, {:?} of \
                 its CPU",
                run.writer[0], run.writer[1], run.writes, run.cpu
            );
            let [start, end] = run.writer;
            if start.0 >= 31 || end.0 != start.0 {
                invalid.push(format!("{name}: writer {start:?} -> {end:?}"));
            }
            let past = load.contended_past();
            print_arm(&format!("{name}, no writer"), &mut run.quiet, past);
            print_arm(&format!("{name}, a writer"), &mut run.loaded, past);
            if load == Load::Hold {
                print_holds(&name, &mut run.holds);
            }
            if load == Load::Pages {
                println!(
                    "  {name}: the drains' times include their own work (up to 1,024 keys \
                     applied, the rest handed back)"
                );
            }
            let quiet_over = !line(&mut run.quiet);
            if quiet_over && attempt < 2 {
                println!("  {name}: the no-writer arm is over the line; its run is void, rerun");
                continue;
            }
            let verdict = if quiet_over {
                "VOID (no-writer arm over the line, 3 runs)".to_owned()
            } else {
                writer_verdict(&mut run, load.blocks(), line)
            };
            verdicts.push((format!("{load:?} ({line_name})"), verdict));
            break;
        }
    }
    let (ui_end, spinners_end, moved) = setting.end();
    if moved {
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
        "drain at the owner's priority: {verdict} (a PASS holds only beside the donation \
         control's BROKE in the same quiet window)"
    );
    assert_eq!(verdict, "PASS");
}

/// The donation arm's positive control: the same arm with every thread at
/// the agents' launch's priority (31: run the release test binary with no
/// wrapper), where the blocked UI thread lends the holder no priority over
/// the spinners. The drain must break 0.5 ms, or the owner-priority run
/// cannot tell a donated wait from an undonated one and is INVALID. Valid
/// only with the UI thread and every spinner at base priority 31.
#[test]
#[ignore = "a measurement: run alone, in release, with no wrapper"]
fn drain_wait_donation_control() {
    let (setting, _) = Setting::start("donation control");
    HOLD.store(true, Ordering::Relaxed);
    let mut run = measure(Load::Hold, BLOCKS, PER_BLOCK);
    HOLD.store(false, Ordering::Relaxed);
    let ui_start = setting.ui_start;
    let spinners_start = setting.spinners_start.clone();
    let (ui_end, spinners_end, _) = setting.end();
    println!(
        "  writer base/current {:?} -> {:?}, the writer's writes {}",
        run.writer[0], run.writer[1], run.writes
    );
    let past = Load::Hold.contended_past();
    print_arm("control, no writer", &mut run.quiet, past);
    print_arm("control, a 200 µs holder", &mut run.loaded, past);
    print_holds("control", &mut run.holds);
    let valid = ui_start.0 == 31
        && ui_end.0 == 31
        && spinners_start
            .iter()
            .chain(&spinners_end)
            .all(|spinner| spinner.0 == 31);
    let [.., max] = spread(&mut run.loaded);
    let verdict = if !valid {
        "INVALID (not every thread at 31)"
    } else if max > Duration::from_micros(500) {
        "BROKE 0.5 ms (the control sees an undonated wait)"
    } else {
        "INVALID (the control stayed under 0.5 ms)"
    };
    println!("donation control: {verdict}");
    assert!(verdict.starts_with("BROKE"), "{verdict}");
}
