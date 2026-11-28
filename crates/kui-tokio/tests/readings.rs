//! Readings, not gates (k-design §6, R9, ruling 7), each an ignored test
//! that prints what it read: the UI thread's cost of an uncontended send;
//! of a send that wakes a parked consumer, idle and beside eight producers
//! sending flat out (ruling 7's budget: p99.99 at most 10 µs, the max at
//! most 1 ms); and of a scope's spawn and its drop with eight tasks live.
//! The reading thread runs at user-interactive QoS on macOS, as a window's
//! UI thread does, and the runtime's threads at `worker_start`'s
//! user-initiated. Headless: T5's window run is the reading of record.
//!
//! Each consumer-wake reading prints an A/A row beside its wake row: the
//! same loop timing a spin as long as the wake's warm-up median, at the same
//! quantiles, so a tail the reading thread's own preemption makes over a
//! region that long shows in both, and one the wake makes shows only in the
//! wake's. The clock's tick is a reading of its own (every value is a
//! multiple of it). Each reading is its own test, so a quiet-run plan can
//! run one by `--exact` name (ruling 7). tokio's locks here are std's
//! `Mutex` (`parking_lot` is not enabled).
//!
//! F-497's rows read the same sends with the wake held (a frame's scope,
//! `kui_types::wake_defer`): the held send, the flush that makes the moved
//! wake, and the hop from the flush to the consumer's start, idle and beside
//! eight producers, each timed row beside its A/A row; the same send made
//! direct, with its hop; the same with a 3 ms settle, so the workers are
//! surely asleep; and a burst to eight parked consumers, direct against
//! held. A sample whose send found its consumer awake (nothing held) is
//! left out and counted; the reachability line prints the held sends, the
//! flushes that woke one, and the overflows.
//!
//! F-497's bar 1 (re-registered 2026-11-28, `evidence/f497-wake/bar1-council`)
//! reads the held-ab rows: the same send, item by item in one process, with
//! the wake held (arm 0) or the waker taken by the readings' capture hook
//! at the top of the producer's wake (arm 1, `kui_tokio::readings`, which
//! this test's required feature `readings` compiles in). Arm of item `i`:
//! `(i + floor(i / 64)) mod 2`, or `floor(i / 64) mod 2` in the lap rows.
//! Each item: wait for the consumer to take the last and park, spin 30 µs,
//! time the spin A/A, open a scope, (hold k noop wakers), write the flag,
//! branch on the arm, time the send, check outside the span that the send's
//! waker arrived and was held or captured, time the wake's A/A and the wake
//! (the flush, or the captured waker's `wake()`), close the scope, and read
//! the hop to the consumer's start. Rows at 0 and 8 producers, with 8 and 31
//! wakers already held, lap by lap, cold, and after a 3 ms settle; the null
//! pairings (both arms capture, both held) for V-A; and, after the
//! 0-producer A/B, the hold alone against an empty timed span (C5). Every
//! `held-ab` line is one the judge (`target/f497/judge-bar1.py`) reads.
//!
//! ```text
//! cargo test --release -p kui-tokio --features readings --test readings -- --ignored --nocapture --test-threads=1
//! ```

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::Waker;
use std::time::{Duration, Instant};

use kui_core::cells::Changes;
use kui_core::inbox::{Inbox, Tail};
use kui_tokio::{Scope, Sender, outbox, readings};
use kui_types::{FramePath, wake_defer};

/// The reading thread's class, as a window's UI thread's.
fn ui_qos() {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: changes only the calling thread's class; reads no memory.
        let status = unsafe {
            libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0)
        };
        assert_eq!(status, 0, "the reading thread's QoS");
    }
}

fn runtime(workers: usize) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .on_thread_start(kui_tokio::worker_start)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// Nanoseconds at each of `quantiles` (0..=1) of `samples`, and the max.
fn quantiles(samples: &mut [u64], quantiles: &[f64]) -> String {
    samples.sort_unstable();
    let at = |q: f64| {
        let i = ((samples.len() - 1) as f64 * q).round() as usize;
        samples[i]
    };
    let mut out: Vec<String> = quantiles
        .iter()
        .map(|&q| format!("p{}={} ns", q * 100.0, at(q)))
        .collect();
    out.push(format!("max={} ns", samples[samples.len() - 1]));
    out.push(format!("n={}", samples.len()));
    out.join(" ")
}

/// A queue send with its consumer awake: no wake, a few atomics.
#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_an_uncontended_send() {
    ui_qos();
    let (mut tx, mut rx) = outbox::queue::<u64>(1024);
    const N: u64 = 1_000_000;
    let mut total = Duration::ZERO;
    for round in 0..N / 512 {
        let start = Instant::now();
        for n in 0..512 {
            let _ = tx.try_send_with(|item| *item = round * 512 + n);
        }
        total += start.elapsed();
        while rx.try_recv().is_some() {}
    }
    println!(
        "reading uncontended Queue::try_send_with: {:.1} ns a send over {N}",
        total.as_nanos() as f64 / N as f64
    );
}

/// The smallest step `Instant` takes on this machine, in nanoseconds.
fn clock_tick() -> u64 {
    (0..10_000)
        .map(|_| {
            let start = Instant::now();
            let mut now = Instant::now();
            while now == start {
                now = Instant::now();
            }
            (now - start).as_nanos() as u64
        })
        .min()
        .unwrap_or_default()
}

/// The UI thread's cost of sends that each wake a parked consumer task,
/// `load` producer tasks sending flat out beside it; the A/A samples (a
/// spin as long as the wake's warm-up median, timed the same way just
/// before each send); and that length, in nanoseconds.
fn wake_samples(load: usize) -> (Vec<u64>, Vec<u64>, u64) {
    ui_qos();
    let runtime = runtime(4);
    let (mut tx, mut rx) = outbox::queue::<u64>(64);
    let taken = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let consumer = {
        let taken = Arc::clone(&taken);
        runtime.spawn(async move {
            while rx.recv().await.is_some() {
                taken.fetch_add(1, Ordering::Release);
            }
        })
    };
    let changes = Changes::new(64, || {});
    let (_inbox, feed) = Inbox::new(
        &changes,
        64,
        Tail(|tail: &mut u64, new: &mut u64| {
            *tail = *new;
            true
        }),
    );
    let producers: Vec<_> = (0..load)
        .map(|_| {
            let mut sender = Sender::new(feed.clone());
            let stop = Arc::clone(&stop);
            runtime.spawn(async move {
                let mut n = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    n += 1;
                    let _ = sender.send(n).await;
                }
            })
        })
        .collect();
    // Let the consumer take item `i - 1` and park again.
    let settle = |i: u64| {
        while taken.load(Ordering::Acquire) < i {
            std::hint::spin_loop();
        }
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_micros(30) {
            std::hint::spin_loop();
        }
    };
    // The warm-up: its median wake is the A/A spin's length.
    const WARM_UP: u64 = 2_000;
    let mut warm = Vec::with_capacity(WARM_UP as usize);
    for i in 0..WARM_UP {
        settle(i);
        let start = Instant::now();
        let _ = tx.try_send(i);
        warm.push(start.elapsed().as_nanos() as u64);
    }
    warm.sort_unstable();
    let length = Duration::from_nanos(warm[warm.len() / 2]);
    const SAMPLES: u64 = 100_000;
    let mut samples = Vec::with_capacity(SAMPLES as usize);
    let mut spins = Vec::with_capacity(SAMPLES as usize);
    for i in WARM_UP..WARM_UP + SAMPLES {
        settle(i);
        let start = Instant::now();
        while start.elapsed() < length {
            std::hint::spin_loop();
        }
        spins.push(start.elapsed().as_nanos() as u64);
        let start = Instant::now();
        let _ = tx.try_send(i);
        samples.push(start.elapsed().as_nanos() as u64);
    }
    stop.store(true, Ordering::Relaxed);
    drop(tx);
    runtime.block_on(consumer).expect("the consumer ended");
    for producer in producers {
        runtime.block_on(producer).expect("a producer ended");
    }
    (samples, spins, length.as_nanos() as u64)
}

/// Prints the consumer-wake row at `load` producers and its A/A row.
fn read_the_consumer_wake(load: usize) {
    ui_qos();
    let (mut samples, mut spins, length) = wake_samples(load);
    println!(
        "reading consumer wake, {load} producers flat out: {}",
        quantiles(&mut samples, &[0.5, 0.99, 0.9999])
    );
    println!(
        "reading A/A (a {length} ns spin), {load} producers flat out: {}",
        quantiles(&mut spins, &[0.5, 0.99, 0.9999])
    );
}

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_clock_tick() {
    ui_qos();
    println!("reading clock tick: {} ns", clock_tick());
}

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_consumer_wake_idle() {
    read_the_consumer_wake(0);
}

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_consumer_wake_beside_eight_producers() {
    read_the_consumer_wake(8);
}

/// A scope's spawn, and its drop with eight parked tasks (no grace): the UI
/// thread's cost on an event frame.
#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_a_scope_spawn_and_drop_with_eight_tasks() {
    ui_qos();
    let runtime = runtime(4);
    let mut spawns = Vec::new();
    let mut drops = Vec::new();
    for _ in 0..2_000 {
        let mut scope = Scope::new(runtime.handle());
        for _ in 0..8 {
            let start = Instant::now();
            scope
                .spawn(|cancel| async move { cancel.cancelled().await })
                .expect("an open scope");
            spawns.push(start.elapsed().as_nanos() as u64);
        }
        std::thread::sleep(Duration::from_micros(200));
        let start = Instant::now();
        drop(scope);
        drops.push(start.elapsed().as_nanos() as u64);
    }
    println!(
        "reading Scope::spawn: {}",
        quantiles(&mut spawns, &[0.5, 0.99])
    );
    println!(
        "reading a scope drop with 8 tasks: {}",
        quantiles(&mut drops, &[0.5, 0.99])
    );
}

/// Spin until `taken` reads `n`. A wake that was lost leaves the consumer
/// parked: fail after 2 s, rather than spin until the window's step ends.
fn wait_for(taken: &AtomicU64, n: u64) {
    let until = Instant::now() + Duration::from_secs(2);
    let mut spins = 0_u32;
    while taken.load(Ordering::Acquire) < n {
        std::hint::spin_loop();
        spins = spins.wrapping_add(1);
        if spins.is_multiple_of(4_096) {
            assert!(
                Instant::now() < until,
                "the consumer never took item {n}: a wake was lost"
            );
        }
    }
}

/// A spin `length` long, timed as a sample is: the A/A row's sample.
fn spin_for(length: Duration) -> u64 {
    let start = Instant::now();
    while start.elapsed() < length {
        std::hint::spin_loop();
    }
    start.elapsed().as_nanos() as u64
}

/// One held-wake reading's rows, in nanoseconds, and its counts.
#[derive(Default)]
struct HeldRows {
    /// Each send: held (a slot write), or direct (the K1 wake).
    send: Vec<u64>,
    send_aa: Vec<u64>,
    send_length: u64,
    /// Each flush of the one held wake (empty when direct).
    flush: Vec<u64>,
    flush_aa: Vec<u64>,
    flush_length: u64,
    /// From the flush's start (direct: the send's) to the consumer's start.
    hop: Vec<u64>,
    /// Samples left out: the send found the consumer awake.
    awake: u64,
    /// Sends held, flushes that woke one, overflows, over the samples.
    deferred: u64,
    flushed: u64,
    overflowed: u64,
}

/// `samples` sends to one parked consumer task, `load` producers sending
/// flat out beside it, each after the consumer has taken the last and
/// `settle` has passed. Held: each send inside a scope, then the flush that
/// wakes it; direct: the send outside any scope, which wakes at once.
fn held_samples(load: usize, settle: Duration, samples: u64, direct: bool) -> HeldRows {
    ui_qos();
    let runtime = runtime(4);
    let (mut tx, mut rx) = outbox::queue::<u64>(64);
    let epoch = Instant::now();
    let taken = Arc::new(AtomicU64::new(0));
    let started = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let consumer = {
        let (taken, started) = (Arc::clone(&taken), Arc::clone(&started));
        runtime.spawn(async move {
            while rx.recv().await.is_some() {
                started.store(epoch.elapsed().as_nanos() as u64, Ordering::Relaxed);
                taken.fetch_add(1, Ordering::Release);
            }
        })
    };
    let changes = Changes::new(64, || {});
    let (_inbox, feed) = Inbox::new(
        &changes,
        64,
        Tail(|tail: &mut u64, new: &mut u64| {
            *tail = *new;
            true
        }),
    );
    let producers: Vec<_> = (0..load)
        .map(|_| {
            let mut sender = Sender::new(feed.clone());
            let stop = Arc::clone(&stop);
            runtime.spawn(async move {
                let mut n = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    n += 1;
                    let _ = sender.send(n).await;
                }
            })
        })
        .collect();
    let wait_taken = |i: u64| wait_for(&taken, i);
    let mut rows = HeldRows::default();
    // One sample: the send, then (held) the flush, then the hop. `aa`
    // times each region's A/A spin just before it.
    let mut sample = |i: u64, rows: &mut HeldRows, aa: bool| {
        wait_taken(i);
        let at = Instant::now();
        while at.elapsed() < settle {
            std::hint::spin_loop();
        }
        if aa {
            rows.send_aa
                .push(spin_for(Duration::from_nanos(rows.send_length)));
        }
        let scope = (!direct).then(wake_defer::scope);
        let start = Instant::now();
        let _ = tx.try_send(i);
        let send = start.elapsed().as_nanos() as u64;
        let from = if let Some(scope) = scope {
            if wake_defer::counts().held != 1 {
                // The consumer was awake: nothing to flush.
                rows.awake += 1;
                drop(scope);
                return;
            }
            if aa {
                rows.flush_aa
                    .push(spin_for(Duration::from_nanos(rows.flush_length)));
            }
            let flush = Instant::now();
            let woke = scope.flush();
            rows.flush.push(flush.elapsed().as_nanos() as u64);
            rows.flushed += u64::from(woke);
            drop(scope);
            flush
        } else {
            start
        };
        rows.send.push(send);
        wait_taken(i + 1);
        let from = (from - epoch).as_nanos() as u64;
        rows.hop
            .push(started.load(Ordering::Relaxed).saturating_sub(from));
    };
    // The warm-up: its medians are the A/A spins' lengths.
    const WARM_UP: u64 = 2_000;
    let mut warm = HeldRows::default();
    for i in 0..WARM_UP {
        sample(i, &mut warm, false);
    }
    let median = |v: &mut [u64]| {
        v.sort_unstable();
        v.get(v.len() / 2).copied().unwrap_or_default()
    };
    rows.send_length = median(&mut warm.send);
    rows.flush_length = median(&mut warm.flush);
    let before = wake_defer::counts();
    // Each sample's send is item `i`; a left-out one is still taken.
    let mut i = WARM_UP;
    while (rows.send.len() as u64) < samples {
        sample(i, &mut rows, true);
        i += 1;
        assert!(
            rows.awake <= samples,
            "the consumer was awake for {} sends",
            rows.awake
        );
    }
    let after = wake_defer::counts();
    rows.deferred = after.deferred - before.deferred;
    rows.overflowed = after.overflowed - before.overflowed;
    stop.store(true, Ordering::Relaxed);
    drop(tx);
    runtime.block_on(consumer).expect("the consumer ended");
    for producer in producers {
        runtime.block_on(producer).expect("a producer ended");
    }
    rows
}

/// Prints a held-wake reading's rows, and its reachability.
fn read_held(name: &str, load: usize, settle: Duration, samples: u64, direct: bool) {
    let mut rows = held_samples(load, settle, samples, direct);
    let q = [0.5, 0.99, 0.9999];
    let at = format!(
        "{load} producers flat out, {} us settle",
        settle.as_micros()
    );
    let arm = if direct { "direct" } else { "held" };
    println!(
        "reading {name} send, {arm}, {at}: {}",
        quantiles(&mut rows.send, &q)
    );
    println!(
        "reading {name} A/A (a {} ns spin) for the send, {arm}, {at}: {}",
        rows.send_length,
        quantiles(&mut rows.send_aa, &q)
    );
    if !direct {
        println!(
            "reading {name} flush, {at}: {}",
            quantiles(&mut rows.flush, &q)
        );
        println!(
            "reading {name} A/A (a {} ns spin) for the flush, {at}: {}",
            rows.flush_length,
            quantiles(&mut rows.flush_aa, &q)
        );
    }
    println!(
        "reading {name} hop to the consumer's start, {arm}, {at}: {}",
        quantiles(&mut rows.hop, &q)
    );
    println!(
        "reading {name} reachability, {arm}, {at}: samples={} held={} flushed={} overflowed={} \
         awake={}",
        rows.send.len(),
        rows.deferred,
        rows.flushed,
        rows.overflowed,
        rows.awake
    );
    if !direct {
        let samples = rows.send.len() as u64;
        assert_eq!(
            (rows.deferred, rows.flushed, rows.overflowed),
            (samples, samples, 0),
            "every sample's send was held and its flush woke it"
        );
    }
}

const SETTLE: Duration = Duration::from_micros(30);
const LONG_SETTLE: Duration = Duration::from_millis(3);

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_held_wake_idle() {
    read_held("held-wake", 0, SETTLE, 100_000, false);
}

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_held_wake_beside_eight_producers() {
    read_held("held-wake", 8, SETTLE, 100_000, false);
}

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_direct_wake_and_its_hop_idle() {
    read_held("direct-wake", 0, SETTLE, 100_000, true);
}

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_held_wake_after_a_long_settle() {
    read_held("held-wake-long", 0, LONG_SETTLE, 5_000, false);
}

#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_the_direct_wake_after_a_long_settle() {
    read_held("direct-wake-long", 0, LONG_SETTLE, 5_000, true);
}

/// Sends to eight parked consumers in one frame: eight direct sends, timed
/// together, against eight held sends and the flush that wakes all eight.
/// Each sample after every consumer has taken the last and parked.
#[test]
#[ignore = "a reading: run with --ignored --nocapture"]
fn reading_a_burst_to_eight_parked_consumers() {
    ui_qos();
    let runtime = runtime(4);
    let taken = Arc::new(AtomicU64::new(0));
    let mut txs: Vec<_> = (0..8)
        .map(|_| {
            let (tx, mut rx) = outbox::queue::<u64>(64);
            let taken = Arc::clone(&taken);
            runtime.spawn(async move {
                while rx.recv().await.is_some() {
                    taken.fetch_add(1, Ordering::Release);
                }
            });
            tx
        })
        .collect();
    let mut sent = 0_u64;
    let settle = |sent: u64| {
        wait_for(&taken, sent);
        let at = Instant::now();
        while at.elapsed() < SETTLE {
            std::hint::spin_loop();
        }
    };
    const SAMPLES: usize = 20_000;
    let (mut direct, mut held, mut flush) = (Vec::new(), Vec::new(), Vec::new());
    let mut partial = 0_u64;
    for round in 0..SAMPLES + 500 {
        let keep = round >= 500;
        settle(sent);
        let start = Instant::now();
        for tx in &mut txs {
            let _ = tx.try_send(sent);
        }
        let took = start.elapsed().as_nanos() as u64;
        sent += 8;
        if keep {
            direct.push(took);
        }
        settle(sent);
        let scope = wake_defer::scope();
        let start = Instant::now();
        for tx in &mut txs {
            let _ = tx.try_send(sent);
        }
        let sends = start.elapsed().as_nanos() as u64;
        sent += 8;
        let full = wake_defer::counts().held == 8;
        let start = Instant::now();
        scope.flush();
        let flushed = start.elapsed().as_nanos() as u64;
        drop(scope);
        if keep && full {
            held.push(sends);
            flush.push(flushed);
        } else if keep {
            partial += 1;
        }
    }
    settle(sent);
    let q = [0.5, 0.99, 0.9999];
    println!(
        "reading burst of 8, eight direct sends: {}",
        quantiles(&mut direct, &q)
    );
    println!(
        "reading burst of 8, eight held sends: {}",
        quantiles(&mut held, &q)
    );
    println!(
        "reading burst of 8, the flush of eight: {}",
        quantiles(&mut flush, &q)
    );
    println!("reading burst of 8, rounds left out (a consumer awake): {partial}");
    drop(txs);
}

// F-497 bar 1, re-registered (evidence/f497-wake/bar1-council): the held
// send against the same send with its waker taken by the readings' capture
// hook (`kui_tokio::readings`), in one process, item by item.

/// A cache line of its own (Apple's lines are 128 bytes): the consumer's
/// words share no line with each other or with the reading thread's.
#[repr(align(128))]
struct Line<T>(T);

/// The words the consumer and the producers write, each on its own line.
struct Lines {
    /// Items the consumer has taken.
    taken: Line<AtomicU64>,
    /// When the consumer started on its last item, from the row's epoch.
    started: Line<AtomicU64>,
    /// The core the consumer started its last item on.
    consumer_cpu: Line<AtomicU64>,
    /// The producers stop.
    stop: Line<AtomicBool>,
}

/// The core this thread runs on now (macOS: no system call), or `u64::MAX`.
fn cpu_number() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut cpu: libc::size_t = 0;
        // SAFETY: writes one size_t through a valid pointer.
        let status = unsafe { libc::pthread_cpu_number_np(&raw mut cpu) };
        if status == 0 {
            return cpu as u64;
        }
    }
    u64::MAX
}

/// A core's cluster: Mac16,8 has the E cores at 0-3 and the P cores at 4-7
/// and 8-11, four to an L2.
const fn cluster(cpu: u64) -> u64 {
    cpu / 4
}

/// A real conditional branch on the arm just before the timed span (A3), so
/// the hook's branch on the flag is predicted alike in both arms: a `cbz`
/// over a `nop`, which LLVM cannot turn into a select.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
#[allow(clippy::inline_always)]
fn branch_on(capture: bool) {
    // SAFETY: a branch over a `nop`: no memory, no stack, no flags.
    unsafe {
        std::arch::asm!(
            "cbz {c:w}, 2f",
            "nop",
            "2:",
            c = in(reg) u32::from(capture),
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Elsewhere, a branch on an opaque value.
#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
#[allow(clippy::inline_always)]
fn branch_on(capture: bool) {
    if std::hint::black_box(capture) {
        std::hint::black_box(1_u8);
    } else {
        std::hint::black_box(2_u8);
    }
}

/// Bytes the cold variant sweeps: twice a P cluster's L2 (16 MiB).
const SWEEP_BYTES: usize = 32 << 20;

/// Touch every 128-byte line of `buffer` for writing.
fn sweep(buffer: &mut [u8]) {
    for line in buffer.chunks_exact_mut(128) {
        line[0] = line[0].wrapping_add(1);
    }
    std::hint::black_box(buffer);
}

/// What an arm does with the waker its send hands the producer's wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    /// The scope holds it, and the scope's flush wakes it.
    Held,
    /// The readings' capture takes it, and its own `wake()` wakes it.
    Capture,
}

impl Act {
    const fn name(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Capture => "capture",
        }
    }
}

/// Which arm, 0 or 1, item `i` belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// (i + floor(i / 64)) mod 2: item by item, swapped at each lap of the
    /// 64 slots, so each arm visits every slot every second lap.
    Flip,
    /// floor(i / 64) mod 2: a lap of one arm, then a lap of the other (A3).
    Lap,
}

impl Rule {
    const fn arm(self, i: u64) -> usize {
        match self {
            Self::Flip => ((i + i / 64) % 2) as usize,
            Self::Lap => ((i / 64) % 2) as usize,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Flip => "flip",
            Self::Lap => "lap",
        }
    }
}

/// What arms 0 and 1 do: bar 1 reads held (0) against capture (1); V-A's
/// null check reads each against itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pairing {
    Ab,
    Cc,
    Hh,
}

impl Pairing {
    const fn acts(self) -> [Act; 2] {
        match self {
            Self::Ab => [Act::Held, Act::Capture],
            Self::Cc => [Act::Capture, Act::Capture],
            Self::Hh => [Act::Held, Act::Held],
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Ab => "AB",
            Self::Cc => "CC",
            Self::Hh => "HH",
        }
    }
}

/// One held-ab row.
#[derive(Clone, Copy, Debug)]
struct Row {
    name: &'static str,
    /// Producers sending flat out beside it.
    load: usize,
    settle: Duration,
    /// Judged samples an arm: each arm's first `per_arm` after the warm-up.
    per_arm: usize,
    rule: Rule,
    /// Noop wakers both arms hold, untimed, after the scope opens and before
    /// the flag write (A2).
    k: usize,
    /// Both arms sweep [`SWEEP_BYTES`] between the scope's open and the
    /// flag write (A8's cold variant, printed only).
    cold: bool,
    /// C5's hold-alone rounds follow the A/B (the 0-producer row).
    hold_alone: bool,
}

/// Unjudged items before the judged ones, under the same rule.
const AB_WARM_UP: u64 = 2_000;

/// Bar 1's held-ab rows: 300,000 judged samples an arm, the 30 µs settle,
/// item by item.
const AB: Row = Row {
    name: "held-ab",
    load: 0,
    settle: SETTLE,
    per_arm: 300_000,
    rule: Rule::Flip,
    k: 0,
    cold: false,
    hold_alone: false,
};
const AB_0: Row = Row {
    name: "held-ab-0",
    hold_alone: true,
    ..AB
};
const AB_8: Row = Row {
    name: "held-ab-8",
    load: 8,
    ..AB
};
/// A2: 8 and 31 wakers already held (31: the last slot before overflow).
const AB_K8: Row = Row {
    name: "held-ab-k8",
    per_arm: 100_000,
    k: 8,
    ..AB
};
const AB_K31: Row = Row {
    name: "held-ab-k31",
    k: 31,
    ..AB_K8
};
/// A3: lap by lap, judged by C2 only.
const AB_LAP_0: Row = Row {
    name: "held-ab-lap-0",
    per_arm: 100_000,
    rule: Rule::Lap,
    ..AB
};
const AB_LAP_8: Row = Row {
    name: "held-ab-lap-8",
    load: 8,
    ..AB_LAP_0
};
/// Read only: A8's cold variant, and the 3 ms settle.
const AB_COLD_0: Row = Row {
    name: "held-ab-cold-0",
    per_arm: 10_000,
    cold: true,
    ..AB
};
const AB_LONG: Row = Row {
    name: "held-ab-long",
    settle: LONG_SETTLE,
    per_arm: 5_000,
    ..AB
};

/// C5's rounds (A7), after the 0-producer A/B: half a timed hold of a noop
/// waker into an open scope, half an empty timed span.
const HOLD_ALONE_ROUNDS: usize = 200_000;

/// One item's outcome.
enum Outcome {
    /// Its send's waker arrived and was held (held arm) or captured
    /// (capture arm): a judged sample.
    Judged(Sample),
    /// No arrival: the consumer was awake. Left out, with its send's time.
    LeftOut(u64),
    /// An arrival the held arm did not hold or the capture arm did not
    /// capture (A4: a FAIL of bar 1), with its send's time.
    Mismatched(u64),
}

/// One judged sample, in nanoseconds.
#[derive(Clone, Copy)]
struct Sample {
    send: u64,
    /// The UI core and the consumer's last core were in one cluster.
    same: bool,
    /// The UI core changed during the span.
    moved: bool,
    /// The flush (held) or the captured waker's `wake()` (capture).
    wake: u64,
    /// The wake returned true (the flush woke something, or a captured
    /// waker was woken).
    woke: bool,
    /// From the wake's start to the consumer's start.
    hop: u64,
    spin_aa: u64,
    wake_aa: u64,
}

/// One arm's samples and counts.
#[derive(Default)]
struct ArmSamples {
    send: Vec<u64>,
    same: Vec<bool>,
    slot: Vec<u8>,
    moved: u64,
    wake: Vec<u64>,
    woke: u64,
    hop: Vec<u64>,
    spin_aa: Vec<u64>,
    wake_aa: Vec<u64>,
    /// Over the judged phase (judged or not): sends left out, mismatched.
    left_out: Vec<u64>,
    mismatched: Vec<u64>,
}

impl ArmSamples {
    fn push(&mut self, i: u64, sample: Sample) {
        self.send.push(sample.send);
        self.same.push(sample.same);
        self.slot.push((i % 64) as u8);
        self.moved += u64::from(sample.moved);
        self.wake.push(sample.wake);
        self.woke += u64::from(sample.woke);
        self.hop.push(sample.hop);
        self.spin_aa.push(sample.spin_aa);
        self.wake_aa.push(sample.wake_aa);
    }
}

/// A held-ab row's per-item state, borrowed from its setup.
struct Items<'a> {
    tx: &'a mut outbox::Queue<u64>,
    lines: &'a Lines,
    epoch: Instant,
    row: Row,
    acts: [Act; 2],
    /// The hook's arrivals after the last item.
    last: [u64; 2],
    /// The cold variant's buffer.
    sweep: Option<Vec<u8>>,
}

impl Items<'_> {
    /// Item `i`, by its arm's act, with A/A spins `send_length` and
    /// `wake_length` long (bar 1's iteration, steps 1-7).
    fn item(&mut self, i: u64, send_length: Duration, wake_length: Duration) -> Outcome {
        let act = self.acts[self.row.rule.arm(i)];
        wait_for(&self.lines.taken.0, i);
        let at = Instant::now();
        while at.elapsed() < self.row.settle {
            std::hint::spin_loop();
        }
        let spin_aa = spin_for(send_length);
        let scope = wake_defer::scope();
        for _ in 0..self.row.k {
            wake_defer::wake(Waker::noop().clone());
        }
        if let Some(buffer) = &mut self.sweep {
            sweep(buffer);
        }
        let capture = act == Act::Capture;
        readings::set_capture(capture);
        let ui_before = cpu_number();
        branch_on(capture);
        let start = Instant::now();
        let _ = self.tx.try_send(i);
        let send = start.elapsed().as_nanos() as u64;
        // Outside the span: where each side ran, and what the send did.
        let ui = cpu_number();
        let consumer = self.lines.consumer_cpu.0.load(Ordering::Relaxed);
        let arrivals = readings::arrivals();
        let held = wake_defer::counts().held;
        let captured = readings::take_captured();
        let arm = usize::from(capture);
        let none = arrivals == self.last;
        let one = arrivals[arm] == self.last[arm] + 1 && arrivals[1 - arm] == self.last[1 - arm];
        self.last = arrivals;
        let kept = match act {
            Act::Held => held == self.row.k + 1 && captured.is_none(),
            Act::Capture => held == self.row.k && captured.is_some(),
        };
        let wake_aa = spin_for(wake_length);
        let from = Instant::now();
        let any = match captured {
            Some(waker) => {
                waker.wake();
                true
            }
            None => scope.flush(),
        };
        let wake = from.elapsed().as_nanos() as u64;
        readings::set_capture(false);
        drop(scope);
        wait_for(&self.lines.taken.0, i + 1);
        let from = (from - self.epoch).as_nanos() as u64;
        let hop = self
            .lines
            .started
            .0
            .load(Ordering::Relaxed)
            .saturating_sub(from);
        if none {
            Outcome::LeftOut(send)
        } else if !(one && kept) {
            Outcome::Mismatched(send)
        } else {
            Outcome::Judged(Sample {
                send,
                same: cluster(ui) == cluster(consumer),
                moved: ui != ui_before,
                wake,
                woke: any,
                hop,
                spin_aa,
                wake_aa,
            })
        }
    }

    /// The warm-up: its arm 0's median send and median wake are the A/A
    /// spins' lengths.
    fn warm_up(&mut self) -> (u64, u64) {
        let (mut sends, mut wakes) = (Vec::new(), Vec::new());
        for i in 0..AB_WARM_UP {
            let outcome = self.item(i, Duration::ZERO, Duration::ZERO);
            if let (Outcome::Judged(sample), 0) = (outcome, self.row.rule.arm(i)) {
                sends.push(sample.send);
                wakes.push(sample.wake);
            }
        }
        let median = |v: &mut Vec<u64>| {
            v.sort_unstable();
            v.get(v.len() / 2).copied().unwrap_or_default()
        };
        (median(&mut sends), median(&mut wakes))
    }

    /// The judged items: each arm's first `per_arm` judged samples after the
    /// warm-up. Returns the arms and the judged samples past a full arm.
    fn judged(&mut self, send_length: u64, wake_length: u64) -> ([ArmSamples; 2], u64) {
        let (send_length, wake_length) = (
            Duration::from_nanos(send_length),
            Duration::from_nanos(wake_length),
        );
        let per_arm = self.row.per_arm;
        let mut arms: [ArmSamples; 2] = Default::default();
        let mut unjudged = 0;
        let mut i = AB_WARM_UP;
        while arms.iter().any(|arm| arm.send.len() < per_arm) {
            let arm = &mut arms[self.row.rule.arm(i)];
            let full = arm.send.len() >= per_arm;
            match self.item(i, send_length, wake_length) {
                Outcome::Judged(sample) if !full => arm.push(i, sample),
                Outcome::Judged(_) => unjudged += 1,
                Outcome::LeftOut(send) => arm.left_out.push(send),
                Outcome::Mismatched(send) => arm.mismatched.push(send),
            }
            let lost: usize = arms
                .iter()
                .map(|arm| arm.left_out.len() + arm.mismatched.len())
                .sum();
            assert!(
                lost <= per_arm,
                "{lost} items left out or mismatched: the arms cannot fill"
            );
            i += 1;
        }
        (arms, unjudged)
    }
}

/// C5 (A7): rounds alternating a timed hold of a noop waker into an open
/// scope (flushed and closed untimed) with an empty timed span. Returns
/// the holds, the empty spans, and the holds that held nothing.
fn hold_alone() -> (Vec<u64>, Vec<u64>, u64) {
    let mut holds = Vec::with_capacity(HOLD_ALONE_ROUNDS / 2);
    let mut empties = Vec::with_capacity(HOLD_ALONE_ROUNDS / 2);
    let mut missed = 0;
    for round in 0..HOLD_ALONE_ROUNDS {
        if round % 2 == 0 {
            let scope = wake_defer::scope();
            let waker = Waker::noop().clone();
            let start = Instant::now();
            wake_defer::wake(waker);
            holds.push(start.elapsed().as_nanos() as u64);
            missed += u64::from(wake_defer::counts().held != 1);
            scope.flush();
            drop(scope);
        } else {
            let start = Instant::now();
            empties.push(start.elapsed().as_nanos() as u64);
        }
    }
    (holds, empties, missed)
}

/// A held-ab row's results.
struct AbRun {
    arms: [ArmSamples; 2],
    layout: readings::Layout,
    send_length: u64,
    wake_length: u64,
    /// Overflowed holds over the judged items.
    overflowed: u64,
    /// Judged samples past a full arm.
    unjudged: u64,
    hold_alone: Option<(Vec<u64>, Vec<u64>, u64)>,
}

/// One held-ab row: w-2's held setup (a 4-worker runtime with
/// `worker_start`, one consumer task on a 64-item queue, `load` producers
/// on an inbox, the reading thread at user-interactive QoS, marked
/// `FramePath::Ui`), with the consumer's words on lines of their own; then,
/// when `c5`, the hold-alone rounds.
fn ab_samples(row: Row, pairing: Pairing, c5: bool) -> AbRun {
    ui_qos();
    let runtime = runtime(4);
    let (mut tx, mut rx) = outbox::queue::<u64>(64);
    let layout = tx.layout();
    let epoch = Instant::now();
    let lines = Arc::new(Lines {
        taken: Line(AtomicU64::new(0)),
        started: Line(AtomicU64::new(0)),
        consumer_cpu: Line(AtomicU64::new(u64::MAX)),
        stop: Line(AtomicBool::new(false)),
    });
    let consumer = {
        let lines = Arc::clone(&lines);
        runtime.spawn(async move {
            while rx.recv().await.is_some() {
                lines.consumer_cpu.0.store(cpu_number(), Ordering::Relaxed);
                lines
                    .started
                    .0
                    .store(epoch.elapsed().as_nanos() as u64, Ordering::Relaxed);
                lines.taken.0.fetch_add(1, Ordering::Release);
            }
        })
    };
    let changes = Changes::new(64, || {});
    let (_inbox, feed) = Inbox::new(
        &changes,
        64,
        Tail(|tail: &mut u64, new: &mut u64| {
            *tail = *new;
            true
        }),
    );
    let producers: Vec<_> = (0..row.load)
        .map(|_| {
            let mut sender = Sender::new(feed.clone());
            let lines = Arc::clone(&lines);
            runtime.spawn(async move {
                let mut n = 0_u64;
                while !lines.stop.0.load(Ordering::Relaxed) {
                    n += 1;
                    let _ = sender.send(n).await;
                }
            })
        })
        .collect();
    let ui = FramePath::Ui.enter();
    let mut items = Items {
        tx: &mut tx,
        lines: &lines,
        epoch,
        row,
        acts: pairing.acts(),
        last: readings::arrivals(),
        sweep: row.cold.then(|| vec![0_u8; SWEEP_BYTES]),
    };
    let (send_length, wake_length) = items.warm_up();
    let before = wake_defer::counts().overflowed;
    let (arms, unjudged) = items.judged(send_length, wake_length);
    let overflowed = wake_defer::counts().overflowed - before;
    let hold_alone = c5.then(hold_alone);
    drop(ui);
    lines.stop.0.store(true, Ordering::Relaxed);
    drop(tx);
    runtime.block_on(consumer).expect("the consumer ended");
    for producer in producers {
        runtime.block_on(producer).expect("a producer ended");
    }
    AbRun {
        arms,
        layout,
        send_length,
        wake_length,
        overflowed,
        unjudged,
        hold_alone,
    }
}

/// The thresholds the counts are read at, in ns (A1, A6, and the printed
/// 2 and 5 µs): each count is of samples strictly over it.
const OVER: [u64; 7] = [250, 500, 1_000, 2_000, 4_000, 5_000, 10_000];

/// `values`' n, p50, p99, p99.99 and max, the count and sum of those under
/// 1 µs, and the counts over each of [`OVER`]: one line for the judge.
fn stats(values: &mut [u64]) -> String {
    if values.is_empty() {
        return "n=0".to_owned();
    }
    values.sort_unstable();
    let at = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
    let (under_n, under_sum) = values
        .iter()
        .filter(|&&v| v < 1_000)
        .fold((0_u64, 0_u64), |(n, sum), &v| (n + 1, sum + v));
    let mut out = format!(
        "n={} p50={} p99={} p9999={} max={} under1us_n={under_n} under1us_sum={under_sum}",
        values.len(),
        at(0.5),
        at(0.99),
        at(0.9999),
        values[values.len() - 1]
    );
    for over in OVER {
        let n = values.iter().filter(|&&v| v > over).count();
        let _ = write!(out, " gt{over}={n}");
    }
    out
}

/// A list of nanoseconds, or `none`.
fn list(values: &[u64]) -> String {
    if values.is_empty() {
        return "none".to_owned();
    }
    values
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Prints one arm's lines.
fn print_arm(at: &str, act: Act, arm: &mut ArmSamples) {
    let judged = arm.send.len();
    let (held, captured) = match act {
        Act::Held => (judged, 0),
        Act::Capture => (0, judged),
    };
    println!(
        "{at} reach: judged={judged} held={held} captured={captured} woke={} mismatched={} \
         left_out={} moved={}",
        arm.woke,
        arm.mismatched.len(),
        arm.left_out.len(),
        arm.moved
    );
    println!("{at} left-out ns: {}", list(&arm.left_out));
    println!("{at} mismatched ns: {}", list(&arm.mismatched));
    let (mut slot_n, mut slot_over) = ([0_u64; 64], [0_u64; 64]);
    for (&send, &slot) in arm.send.iter().zip(&arm.slot) {
        slot_n[slot as usize] += 1;
        slot_over[slot as usize] += u64::from(send > 1_000);
    }
    println!("{at} slot n: {}", list(&slot_n));
    println!("{at} slot gt1000: {}", list(&slot_over));
    let split = |want: bool| -> Vec<u64> {
        arm.send
            .iter()
            .zip(&arm.same)
            .filter(|&(_, &same)| same == want)
            .map(|(&send, _)| send)
            .collect()
    };
    let (mut same, mut cross) = (split(true), split(false));
    println!("{at} send: {}", stats(&mut arm.send));
    println!("{at} send same: {}", stats(&mut same));
    println!("{at} send cross: {}", stats(&mut cross));
    println!("{at} wake: {}", stats(&mut arm.wake));
    println!("{at} hop: {}", stats(&mut arm.hop));
    println!("{at} spin-aa: {}", stats(&mut arm.spin_aa));
    println!("{at} wake-aa: {}", stats(&mut arm.wake_aa));
}

/// Runs and prints one held-ab row.
fn read_ab(row: Row, pairing: Pairing) {
    let c5 = row.hold_alone && pairing == Pairing::Ab;
    let mut run = ab_samples(row, pairing, c5);
    let at = format!("held-ab {} {}", row.name, pairing.name());
    println!(
        "{at}: rule={} load={} settle_us={} k={} cold={} per_arm={} warm_up={AB_WARM_UP} \
         send_length={} wake_length={} overflowed={} unjudged={}",
        row.rule.name(),
        row.load,
        row.settle.as_micros(),
        row.k,
        u8::from(row.cold),
        row.per_arm,
        run.send_length,
        run.wake_length,
        run.overflowed,
        run.unjudged
    );
    let layout = run.layout;
    println!(
        "{at} layout mod 128: tail={} state={} waker={} slot0={} slot_size={}",
        layout.tail % 128,
        layout.state % 128,
        layout.waker % 128,
        layout.slot0 % 128,
        layout.slot_size
    );
    let acts = pairing.acts();
    for (n, arm) in run.arms.iter_mut().enumerate() {
        print_arm(
            &format!("{at} arm={n} act={}", acts[n].name()),
            acts[n],
            arm,
        );
    }
    if let Some((mut holds, mut empties, missed)) = run.hold_alone {
        println!(
            "{at} hold-alone hold: {} missed={missed}",
            stats(&mut holds)
        );
        println!("{at} hold-alone empty: {}", stats(&mut empties));
    }
}

/// One reading per row and pairing, each its own test so a plan runs it by
/// `--exact` name: bar 1's rows (AB), V-A's null pairings (CC, HH), and the
/// rows read only (the cold variant, the 3 ms settle).
macro_rules! held_ab {
    ($($test:ident: $row:expr, $pairing:expr;)*) => {$(
        #[test]
        #[ignore = "a reading: run with --ignored --nocapture"]
        fn $test() {
            read_ab($row, $pairing);
        }
    )*};
}

held_ab! {
    reading_held_ab_0: AB_0, Pairing::Ab;
    reading_held_ab_8: AB_8, Pairing::Ab;
    reading_held_ab_k8: AB_K8, Pairing::Ab;
    reading_held_ab_k31: AB_K31, Pairing::Ab;
    reading_held_ab_lap_0: AB_LAP_0, Pairing::Ab;
    reading_held_ab_lap_8: AB_LAP_8, Pairing::Ab;
    reading_held_ab_cold_0: AB_COLD_0, Pairing::Ab;
    reading_held_ab_long: AB_LONG, Pairing::Ab;
    reading_held_cc_0: AB_0, Pairing::Cc;
    reading_held_cc_8: AB_8, Pairing::Cc;
    reading_held_cc_k8: AB_K8, Pairing::Cc;
    reading_held_cc_k31: AB_K31, Pairing::Cc;
    reading_held_cc_lap_0: AB_LAP_0, Pairing::Cc;
    reading_held_cc_lap_8: AB_LAP_8, Pairing::Cc;
    reading_held_hh_0: AB_0, Pairing::Hh;
    reading_held_hh_8: AB_8, Pairing::Hh;
    reading_held_hh_k8: AB_K8, Pairing::Hh;
    reading_held_hh_k31: AB_K31, Pairing::Hh;
    reading_held_hh_lap_0: AB_LAP_0, Pairing::Hh;
    reading_held_hh_lap_8: AB_LAP_8, Pairing::Hh;
}
