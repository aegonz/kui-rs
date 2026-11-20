//! Stores, reads, pins and the inbox in steady state allocate nothing,
//! counted by `kui-counters`' allocator for the measuring thread (other
//! tests running beside it do not reach its counts). Each test warms up
//! first: a value's first buffers, the slots' first payloads.
//!
//! The positive control plants one allocation in a measured region and
//! sees it counted, so a zero is a reading, not a counter that never moves.

use kui_core::cells::{Changes, Latest, Local, Pins, Shared};
use kui_core::inbox::{Budget, Inbox, Overflow};
use kui_counters::alloc::{Counting, Snapshot};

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
fn cell_stores_and_reads_allocate_nothing() {
    let changes = Changes::new(64, || {});
    let mut local = Local::new(vec![0_u32; 16]);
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
    let mut pins = Pins::new(8);
    let mut frame = |k: u32| {
        local.edit(|rows| rows[0] = k);
        assert_eq!(local.get()[0], k);
        latest_tx.store((f64::from(k), u64::from(k)));
        assert_eq!(latest.get().1, u64::from(k));
        shared_tx.store_with(refill(k));
        assert_eq!(shared.get()[255], k);
        assert_eq!(pins.shared(&shared)[0], k);
        assert_eq!(pins.latest(&latest).1, u64::from(k));
        changes.take(|_| {});
        pins.clear();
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
