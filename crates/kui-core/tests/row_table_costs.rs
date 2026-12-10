//! The row table's costs, measured, not bounded (opt-in, in release): a
//! writer's write to a shown key, the drain's call at two pool sizes, the
//! drain's lag behind a writer that pages over every key with every key
//! shown, and a single-row write's wait beside a saturating bulk writer.
//! Run alone: `cargo test --release -p kui-core --test row_table_costs --
//! --ignored --nocapture --test-threads=1`. Each prints the calling
//! thread's base and current priority and the load, so a reading names
//! the priority it was taken at.
#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_core::cells::{Capacity, Changes, RowTable};
use kui_core::inbox::Budget;

// SAFETY: the C library's and the kernel's calls, which every process
// links.
unsafe extern "C" {
    fn mach_thread_self() -> u32;
    fn thread_info(port: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
    fn getloadavg(loads: *mut f64, count: i32) -> i32;
    fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
}

/// The calling thread's base and current priority and the one-minute
/// load, for a reading's header (`THREAD_EXTENDED_INFO`: words 10 and 9).
fn header(name: &str) {
    let mut info = [0_i32; 28];
    let mut count = 28_u32;
    let mut loads = [0.0_f64; 3];
    // SAFETY: the calling thread's port; `info` has room for `count` words
    // and `loads` for 3 samples.
    unsafe {
        assert_eq!(
            thread_info(mach_thread_self(), 5, info.as_mut_ptr(), &raw mut count),
            0
        );
        assert_eq!(getloadavg(loads.as_mut_ptr(), 3), 3);
    }
    let debug = std::hint::black_box(cfg!(debug_assertions));
    assert!(!debug, "a measurement: run the release build");
    println!(
        "{name}: measuring thread base/current priority {}/{}, load {:.1}",
        info[10], info[9], loads[0]
    );
}

/// Set the calling thread's QoS class (`QOS_CLASS_UTILITY` is 0x11,
/// `QOS_CLASS_USER_INTERACTIVE` 0x21).
fn set_qos(class: u32) {
    // SAFETY: sets the calling thread's own QoS class.
    assert_eq!(unsafe { pthread_set_qos_class_self_np(class, 0) }, 0);
}

/// Rows of 128 bytes.
type Wide = [u64; 16];

fn spread(waits: &mut [Duration]) -> String {
    waits.sort_unstable();
    let at = |per_mille: usize| waits[(waits.len() * per_mille / 1_000).min(waits.len() - 1)];
    format!(
        "p50 {:?}, p99 {:?}, p99.9 {:?}, max {:?} ({} calls)",
        at(500),
        at(990),
        at(999),
        waits[waits.len() - 1],
        waits.len()
    )
}

/// A writer's cost per write to a shown key: 10,000,000 upserts on one
/// thread to 32 shown keys of 128-byte rows, ns a write; then the same
/// beside a drain at 120 Hz on another thread.
#[test]
#[ignore = "a measurement: run alone, in release, with --ignored --nocapture"]
fn a_shown_write_costs() {
    header("a shown write");
    for drained in [false, true] {
        let changes = Changes::new(64, || {});
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<Wide>::new(&changes, Capacity::new(64, 64), 64);
        let mut keys = Vec::new();
        tx.extend(&[[0; 16]; 32], &mut keys).unwrap();
        let pairs: Vec<(u32, u32)> = (0..32).map(|slot| (slot, keys[slot as usize])).collect();
        slots.assign(&pairs, |_, _| {}).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let drain = drained.then(|| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut drains = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_micros(8_333));
                    feed.drain(Budget::UNLIMITED, |_, _| {});
                    drains += 1;
                }
                drains
            })
        });
        const WRITES: u64 = 10_000_000;
        let start = Instant::now();
        for write in 0..WRITES {
            let key = keys[(write % 32) as usize];
            tx.upsert(key, [write; 16]).unwrap();
        }
        let took = start.elapsed();
        stop.store(true, Ordering::Relaxed);
        let drains = drain.map(|thread| thread.join().unwrap());
        println!(
            "  {} ns a write to a shown key ({WRITES} writes, 32 keys shown, drains beside: \
             {drains:?})",
            took.as_nanos() as f64 / WRITES as f64
        );
    }
}

/// The drain's call at pools of 600 and 65,536 slots: with nothing
/// written (what every frame pays), and with 48 shown slots written once.
#[test]
#[ignore = "a measurement: run alone, in release, with --ignored --nocapture"]
fn a_drain_costs() {
    header("a drain");
    for pool in [600_u32, 65_536] {
        let changes = Changes::new(64, || {});
        let RowTable {
            tx,
            mut feed,
            mut slots,
            worker: _worker,
        } = RowTable::<Wide>::new(&changes, Capacity::new(pool, pool), pool);
        let mut keys = Vec::new();
        tx.extend(&vec![[0; 16]; pool as usize], &mut keys).unwrap();
        let pairs: Vec<(u32, u32)> = (0..pool).map(|slot| (slot, keys[slot as usize])).collect();
        slots.assign(&pairs, |_, _| {}).unwrap();
        feed.drain(Budget::UNLIMITED, |_, _| {});
        const CALLS: u32 = 100_000;
        let start = Instant::now();
        for _ in 0..CALLS {
            feed.drain(Budget::UNLIMITED, |_, _| {});
        }
        let idle = start.elapsed().as_nanos() as f64 / f64::from(CALLS);
        let mut busy = Duration::ZERO;
        let mut applied = 0;
        for round in 0..10_000_u64 {
            for slot in (0..pool).step_by((pool / 48) as usize).take(48) {
                tx.upsert(keys[slot as usize], [round + 1; 16]).unwrap();
            }
            let start = Instant::now();
            applied += feed.drain(Budget::UNLIMITED, |_, _| {}).applied;
            busy += start.elapsed();
        }
        println!(
            "  pool {pool}: {idle:.0} ns a drain with nothing written; {:.0} ns a drain of 48 \
             written slots ({applied} applied in 10,000 drains)",
            busy.as_nanos() as f64 / 10_000.0
        );
    }
}

/// The drain's lag behind a writer that pages `upsert_all` over every key
/// back to back with every key shown (64 keys, 64 slots): at 120 Hz, how
/// many of 2,400 drains left a shown slot behind the writer's last ended
/// sweep, and the longest run of such drains in a row.
#[test]
#[ignore = "a measurement: run alone, in release, with --ignored --nocapture"]
fn the_drain_beside_an_all_shown_writer() {
    header("the drain beside an all-shown writer");
    const KEYS: u32 = 64;
    let changes = Changes::new(64, || {});
    let RowTable {
        tx,
        mut feed,
        mut slots,
        worker: _worker,
    } = RowTable::<(u32, u64)>::new(&changes, Capacity::new(KEYS, KEYS), KEYS);
    let mut keys = Vec::new();
    let rows: Vec<(u32, u64)> = (0..KEYS).map(|key| (key, 0)).collect();
    tx.extend(&rows, &mut keys).unwrap();
    let pairs: Vec<(u32, u32)> = (0..KEYS).map(|slot| (slot, keys[slot as usize])).collect();
    let mut shown = [0_u64; KEYS as usize];
    slots
        .assign(&pairs, |slot, row| shown[slot as usize] = row.1)
        .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let swept = Arc::new(AtomicU64::new(0));
    let writer = {
        let (stop, swept, keys) = (Arc::clone(&stop), Arc::clone(&swept), keys.clone());
        std::thread::spawn(move || {
            set_qos(0x11);
            let mut pairs: Vec<(u32, (u32, u64))> =
                keys.iter().map(|&key| (key, (key, 0))).collect();
            let mut sweep = 0;
            while !stop.load(Ordering::Relaxed) {
                sweep += 1;
                for (_, row) in &mut pairs {
                    row.1 = sweep;
                }
                tx.upsert_all(&pairs).unwrap();
                swept.store(sweep, Ordering::Release);
            }
            sweep
        })
    };
    set_qos(0x21);
    let (mut behind, mut run, mut longest) = (0, 0, 0);
    const DRAINS: usize = 2_400;
    for _ in 0..DRAINS {
        std::thread::sleep(Duration::from_micros(8_333));
        let ended = swept.load(Ordering::Acquire);
        feed.drain(Budget::UNLIMITED, |slot, row| shown[slot as usize] = row.1);
        if shown.iter().any(|&value| value < ended) {
            behind += 1;
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let sweeps = writer.join().unwrap();
    println!(
        "  {behind} of {DRAINS} drains left a shown slot behind the last ended sweep, at most \
         {longest} in a row ({sweeps} sweeps)"
    );
}

/// A single-row write's wait beside a writer that pages `upsert_all` over
/// 1,000,000 rows of 128 bytes back to back (both at utility QoS): 20,000
/// upserts of one key from a third thread, 2 ms apart.
#[test]
#[ignore = "a measurement: run alone, in release, with --ignored --nocapture"]
fn a_single_write_beside_a_bulk_writer() {
    const ROWS: u32 = 1_000_000;
    let changes = Changes::new(64, || {});
    let RowTable {
        tx,
        feed: _feed,
        slots: _slots,
        worker: _worker,
    } = RowTable::<Wide>::new(&changes, Capacity::new(ROWS, ROWS), 4);
    let mut keys = Vec::new();
    tx.extend(&vec![[0; 16]; ROWS as usize], &mut keys).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let bulk = {
        let (stop, tx, keys) = (Arc::clone(&stop), tx.clone(), keys.clone());
        std::thread::spawn(move || {
            set_qos(0x11);
            let mut pairs = Vec::with_capacity(keys.len());
            let mut pass = 0_u64;
            while !stop.load(Ordering::Relaxed) {
                pass += 1;
                pairs.clear();
                pairs.extend(keys.iter().map(|&key| (key, [pass; 16])));
                tx.upsert_all(&pairs).unwrap();
            }
        })
    };
    set_qos(0x11);
    header("a single write beside a bulk writer (utility QoS)");
    std::thread::sleep(Duration::from_millis(30));
    let mut waits = Vec::with_capacity(20_000);
    for call in 0..20_000_u64 {
        std::thread::sleep(Duration::from_millis(2));
        let start = Instant::now();
        tx.upsert(keys[7], [call; 16]).unwrap();
        waits.push(start.elapsed());
    }
    stop.store(true, Ordering::Relaxed);
    bulk.join().unwrap();
    println!(
        "  upsert beside upsert_all over {ROWS} rows: {}",
        spread(&mut waits)
    );
}
