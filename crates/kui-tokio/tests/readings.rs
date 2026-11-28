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
//! ```text
//! cargo test --release -p kui-tokio --test readings -- --ignored --nocapture --test-threads=1
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_core::cells::Changes;
use kui_core::inbox::{Inbox, Tail};
use kui_tokio::{Scope, Sender, outbox};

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
