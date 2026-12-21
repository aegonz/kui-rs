//! The session's rows for `cargo perfcheck`.
//!
//! A facade app keeps its session by default (its `persist` feature), and
//! the other rows run without one, so these measure it on
//! (`kui_app::testing::session_load`):
//!
//! - `app/session_write`: a window that claimed 32 remembered values
//!   writes one a frame through a lease, and the frame runs: the write,
//!   the step end's hand-over under the hand-off's lock and the session
//!   store's change mark, on a store with a change not yet saved (the
//!   first change after a save also wakes the save thread: kui-persist's
//!   `persist/set_first`). Bar: the frame costs at most [`WRITE_BAR`]
//!   frame-thread instructions more than the same window's with its
//!   session off, each arm read as the median of its samples, the two
//!   arms' samples taken in turn in this process.
//! - `app/session_turn`: the session's end of a main-loop turn that
//!   changed nothing (the runner's `about_to_wait`), on every turn of a
//!   window with a session. Bar: [`TURN_BAR`] instructions a turn.
//! - `app/session_pull`: the save thread's work under the store's lock
//!   for one changed value of 32: the pull (the hand-off drained under
//!   its lock and the change written to the session file), and the
//!   file's serialization as a save makes it, indented, into a buffer
//!   kept from the last. Called on this thread, with no store and no
//!   write. Each pull is read alone (the window's frame before it is
//!   not), less what the counters' own read costs. Bar: [`PULL_BAR`]
//!   instructions a pull. It allocates nothing once the window and its
//!   entries are in the file (keys up to 250 bytes, as here): a pull
//!   updates their values in place.
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample after
//! a warm-up, counted on this thread, so its counts are exact; perfcheck
//! gates them (`AllocGate::Exact`). No save runs inside a sample: the
//! write row saves the session between its samples, and each sample must
//! leave the session's save count where it found it: a sample a save
//! started in is taken again, a few times at most, and the row fails when
//! every sample was (the session's quiet does not hold on that run). Wall
//! time is advisory (ADR-001).
//!
//! The instruction bars are read in this process, in each sample, on this
//! thread (`kui_counters::cpu`). The write row's bar is a difference
//! between two arms read in turn, so the toolchain and the machine's load
//! move both arms alike; it holds in every profile. The turn's and the
//! pull's are absolute, set from release readings with margin, and hold
//! in an optimized build only (`debug_assertions` off: perfcheck's bench
//! profile); a debug build prints its reading and skips them. A breach
//! panics with the reading, the bar and the profile.

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_app::testing::session_load::{PullLoad, TurnLoad, VALUES, WriteLoad};
use kui_counters::alloc::{Counting, Snapshot};
use kui_counters::cpu::CpuReading;
use kui_perf_schema::AllocTotals;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Frames a write sample takes: one change to each value. A sample stays
/// far inside the session's 200 ms quiet, so no save is due in it.
const WRITE_FRAMES: u64 = VALUES as u64;
/// Samples per arm of the write row.
const WRITE_SAMPLES: usize = 8;
/// Turns a turn sample takes.
const TURNS: u64 = 4_096;
/// Turn samples.
const TURN_SAMPLES: usize = 5;
/// Pulls a pull sample takes.
const PULLS: u64 = 32;
/// Pull samples.
const PULL_SAMPLES: usize = 5;
/// Tries a sample gets before a save inside it fails the row.
const TRIES: usize = 4;

/// The most frame-thread instructions the session adds to a frame that
/// changes one value: on minus off, medians. Optimized builds read 503 in
/// each of four runs; debug builds (the test profile) 807, and hold a bar
/// of their own. Each bar in this file is its reading with a quarter added.
const WRITE_BAR: u64 = if cfg!(debug_assertions) { 1_010 } else { 630 };
/// The most instructions a turn that changed nothing takes (optimized
/// builds: they read 90 in each of four runs).
const TURN_BAR: u64 = 113;
/// The most instructions a pull and its serialization take, less the
/// counters' own read (optimized builds: they read 36,205, 36,205, 36,206
/// and 36,205, with no allocation).
const PULL_BAR: u64 = 45_300;

/// The build's profile, as the bars name it.
const PROFILE: &str = if cfg!(debug_assertions) {
    "debug"
} else {
    "optimized"
};

/// The middle of `readings` (the upper middle of an even count).
fn median(mut readings: Vec<u64>) -> u64 {
    readings.sort_unstable();
    readings[readings.len() / 2]
}

/// The `[alloc-totals]` record of `row` over `iters` calls.
fn print_totals(row: &str, iters: u64, counts: kui_counters::alloc::Counts) {
    let totals = AllocTotals {
        iters,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    };
    eprintln!(
        "{}",
        kui_perf_schema::format_alloc_totals_line(row, &totals)
    );
}

/// `row`'s absolute bar: `per` instructions a call against `bar`, held in
/// an optimized build.
fn absolute_bar(row: &str, per: u64, bar: u64) {
    if cfg!(debug_assertions) {
        eprintln!(
            "{row}: {per} instructions a call; its bar of {bar} holds in an optimized build \
             only, and this one is {PROFILE}"
        );
        return;
    }
    assert!(
        per <= bar,
        "{row}: {per} instructions a call, over its bar of {bar} ({PROFILE} build)"
    );
}

/// One write sample of `load`, `sample` naming it: its instructions a
/// frame, its allocations, and whether it was taken again. The session is
/// saved first, then one frame outside the sample makes its store unsaved
/// again (the wake of the save thread that a saved store's first change
/// makes, `persist/set_first`'s row, stays out: whether that thread is
/// still ending the save's pass or parked changes its cost). The sample
/// is taken again when the session's save count moved inside it (a save
/// started there), and only then.
fn write_sample(
    load: &mut WriteLoad,
    on: bool,
    sample: &str,
) -> (u64, kui_counters::alloc::Counts, bool) {
    for attempt in 1..=TRIES {
        load.flush();
        load.frame();
        let (saves, marks) = (load.saves(), load.marks());
        let allocs = Snapshot::now();
        let cpu = CpuReading::start();
        for _ in 0..WRITE_FRAMES {
            load.frame();
        }
        let cpu = CpuReading::end().since(cpu);
        let allocs = Snapshot::now().since(allocs).region(0);
        let marked = u64::from(load.marks() - marks);
        assert_eq!(
            marked,
            if on { WRITE_FRAMES } else { 0 },
            "app/session_write: each frame marks one change with the session on, none off"
        );
        let after = load.saves();
        if after == saves {
            return (cpu.thread_instructions / WRITE_FRAMES, allocs, attempt > 1);
        }
        eprintln!(
            "app/session_write: sample {sample}, try {attempt} of {TRIES}: the session's save \
             count went from {saves} to {after} inside it; taken again"
        );
    }
    panic!("app/session_write: sample {sample}: a save started inside each of its {TRIES} tries");
}

/// The write row's arms read in turn: on's allocations over its samples,
/// and its median less off's, instructions a frame.
fn write_rows() -> (WriteLoad, kui_counters::alloc::Counts, u64) {
    let mut on = WriteLoad::on();
    let mut off = WriteLoad::off();
    for warm in 1..=2 {
        let _ = write_sample(&mut on, true, &format!("warm-up {warm} (on)"));
        let _ = write_sample(&mut off, false, &format!("warm-up {warm} (off)"));
    }
    let mut counts = kui_counters::alloc::Counts::default();
    let (mut on_readings, mut off_readings) = (Vec::new(), Vec::new());
    let mut retaken = 0;
    for sample in 1..=WRITE_SAMPLES {
        let (per, allocs, again) = write_sample(&mut on, true, &format!("{sample} (on)"));
        counts = counts.plus(allocs);
        on_readings.push(per);
        retaken += usize::from(again);
        off_readings.push(write_sample(&mut off, false, &format!("{sample} (off)")).0);
    }
    // A save in every sample: the session's quiet does not hold here, and
    // the row would read a machine, not the session.
    assert!(
        retaken < WRITE_SAMPLES,
        "app/session_write: each of the {WRITE_SAMPLES} samples was taken again, a save inside \
         it: the session's 200 ms quiet does not hold on this run"
    );
    let (on_median, off_median) = (median(on_readings), median(off_readings));
    let added = on_median.saturating_sub(off_median);
    eprintln!(
        "app/session_write: {on_median} instructions a frame with the session on, \
         {off_median} off: {added} added ({PROFILE} build)"
    );
    assert!(
        added <= WRITE_BAR,
        "app/session_write: the session adds {added} instructions a frame \
         ({on_median} on, {off_median} off), over its bar of {WRITE_BAR} ({PROFILE} build)"
    );
    (on, counts, added)
}

/// One turn sample: its instructions a turn, and its allocations.
fn turn_sample(load: &mut TurnLoad) -> (u64, kui_counters::alloc::Counts) {
    let saves = load.saves();
    let allocs = Snapshot::now();
    let cpu = CpuReading::start();
    for _ in 0..TURNS {
        assert!(
            black_box(load.turn()).is_none(),
            "app/session_turn: no wake is owed"
        );
    }
    let cpu = CpuReading::end().since(cpu);
    let allocs = Snapshot::now().since(allocs).region(0);
    assert_eq!(
        load.saves(),
        saves,
        "app/session_turn: a turn that changed nothing saves nothing"
    );
    (cpu.thread_instructions / TURNS, allocs)
}

/// The instructions the counters' own read adds to an interval read
/// around one call: the median of empty intervals.
fn reading_cost() -> u64 {
    median(
        (0..9)
            .map(|_| {
                let cpu = CpuReading::start();
                CpuReading::end().since(cpu).thread_instructions
            })
            .collect(),
    )
}

/// One pull sample: its instructions a pull (less `cost`, the counters'
/// own read) and its allocations, the window's frame before each pull
/// outside both.
fn pull_sample(
    load: &mut PullLoad,
    out: &mut Vec<u8>,
    cost: u64,
) -> (u64, kui_counters::alloc::Counts) {
    let mut instructions = 0;
    let mut counts = kui_counters::alloc::Counts::default();
    for _ in 0..PULLS {
        load.prepare();
        let allocs = Snapshot::now();
        let cpu = CpuReading::start();
        pull_and_serialize(load, out);
        let cpu = CpuReading::end().since(cpu);
        counts = counts.plus(Snapshot::now().since(allocs).region(0));
        instructions += cpu.thread_instructions.saturating_sub(cost);
    }
    (instructions / PULLS, counts)
}

/// One pull and the file's serialization, as a save makes it.
#[inline]
fn pull_and_serialize(load: &mut PullLoad, out: &mut Vec<u8>) {
    let file = load.pull();
    out.clear();
    serde_json::to_writer_pretty(&mut *out, file).expect("the session serializes");
    black_box(&*out);
}

fn session_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("app");

    // Made on the first call: listing the rows builds nothing.
    let mut write: Option<WriteLoad> = None;
    group.bench_function("session_write", move |b| {
        let load = write.get_or_insert_with(|| {
            let (load, counts, _) = write_rows();
            print_totals(
                "app/session_write",
                WRITE_FRAMES * WRITE_SAMPLES as u64,
                counts,
            );
            load
        });
        b.iter(|| load.frame());
    });

    let mut turn: Option<TurnLoad> = None;
    group.bench_function("session_turn", move |b| {
        let load = turn.get_or_insert_with(|| {
            let mut load = TurnLoad::new();
            let _ = turn_sample(&mut load);
            let mut counts = kui_counters::alloc::Counts::default();
            let mut readings = Vec::new();
            for _ in 0..TURN_SAMPLES {
                let (per, allocs) = turn_sample(&mut load);
                counts = counts.plus(allocs);
                readings.push(per);
            }
            let per = median(readings);
            eprintln!("app/session_turn: {per} instructions a turn ({PROFILE} build)");
            absolute_bar("app/session_turn", per, TURN_BAR);
            print_totals("app/session_turn", TURNS * TURN_SAMPLES as u64, counts);
            load
        });
        b.iter(|| black_box(load.turn()));
    });

    let mut pull: Option<(PullLoad, Vec<u8>)> = None;
    group.bench_function("session_pull", move |b| {
        let (load, out) = pull.get_or_insert_with(|| {
            let mut load = PullLoad::new();
            let mut out = Vec::new();
            let cost = reading_cost();
            let _ = pull_sample(&mut load, &mut out, cost);
            let mut counts = kui_counters::alloc::Counts::default();
            let mut readings = Vec::new();
            for _ in 0..PULL_SAMPLES {
                let (per, allocs) = pull_sample(&mut load, &mut out, cost);
                counts = counts.plus(allocs);
                readings.push(per);
            }
            let per = median(readings);
            eprintln!(
                "app/session_pull: {per} instructions a pull, the counters' own read \
                 ({cost}) taken off ({PROFILE} build)"
            );
            absolute_bar("app/session_pull", per, PULL_BAR);
            print_totals("app/session_pull", PULLS * PULL_SAMPLES as u64, counts);
            (load, out)
        });
        b.iter_custom(|iters| {
            let mut spent = Duration::ZERO;
            for _ in 0..iters {
                load.prepare();
                let started = std::time::Instant::now();
                pull_and_serialize(load, out);
                spent += started.elapsed();
            }
            spent
        });
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = session_alloc
);
criterion_main!(benches);
