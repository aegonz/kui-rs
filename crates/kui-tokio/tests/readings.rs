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
//! ```text
//! cargo test --release -p kui-tokio --test readings -- --ignored --nocapture --test-threads=1
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_core::cells::Changes;
use kui_core::inbox::{Inbox, Tail};
use kui_tokio::{Scope, Sender, outbox};
use kui_types::wake_defer;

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
