//! A row table's hint is held cold: [`RowTable::new`] allocates the hint's
//! storage and writes none of its pages, so a table made with a large hint
//! costs its thread an allocation, not every page of it. The writers that
//! first use a hinted chunk write its pages, outside the lock (the unit
//! tests' fault probe counts the faults under it). One test in its own
//! binary, since the count is the process's: macOS's `getrusage` page
//! reclaims.

#![cfg(target_os = "macos")]

use kui_core::cells::{Capacity, Changes, RowTable};

// SAFETY: the C library's `getrusage`, which every process links.
unsafe extern "C" {
    fn getrusage(who: i32, usage: *mut i64) -> i32;
}

/// The process's page faults so far (`ru_minflt`). On 64-bit macOS,
/// `struct rusage` is two 16-byte `timeval`s, then 14 longs, the fifth of
/// them `ru_minflt`.
fn faults() -> i64 {
    let mut usage = [0_i64; 18];
    // SAFETY: `usage` holds the 144 bytes of `struct rusage`; 0 is
    // `RUSAGE_SELF`.
    assert_eq!(unsafe { getrusage(0, usage.as_mut_ptr()) }, 0);
    usage[8]
}

/// The faults of making a table of rows of 128 bytes (chunks of 139 KB, so
/// malloc hands out fresh pages) with `hint` keys hinted and twice that
/// many at most, and of then writing every hinted key with an extend
/// (outside the count's `new`). The table goes to `kept`, so a later
/// case's chunks do not reuse its pages.
fn faults_of_a_hinted_table(hint: u32, kept: &mut Vec<Box<dyn std::any::Any>>) -> (i64, i64) {
    let changes = Changes::new(8, || {});
    let rows = vec![[1_u64; 16]; hint as usize];
    let mut keys = Vec::with_capacity(hint as usize);
    keys.resize(hint as usize, u32::MAX);
    keys.clear();
    let before = faults();
    let table = RowTable::new(&changes, Capacity::new(2 * hint, hint), 2);
    let made = faults();
    table.tx.extend(&rows, &mut keys).expect("room");
    let extended = faults();
    assert_eq!(keys.len(), hint as usize);
    kept.push(Box::new((changes, table, rows, keys)));
    (made - before, extended - made)
}

#[test]
fn a_hint_is_held_cold_until_a_writer_needs_it() {
    // Positive control: a megabyte written fresh faults its pages.
    let mut fresh: Vec<u8> = Vec::with_capacity(1 << 20);
    let before = faults();
    fresh.resize(1 << 20, 1);
    std::hint::black_box(&fresh);
    let control = faults() - before;
    assert!(control >= 16, "a fresh megabyte faulted {control} pages");
    let mut kept = Vec::new();
    // 64 chunks of 139 KB, about 550 pages of 16 KiB: `new` writes the
    // chunk list, the worker's bits and the first spare's chunk (nine
    // pages), not the hint's. The extend then writes the hint's pages (a
    // positive control: they were cold).
    let (made, extended) = faults_of_a_hinted_table(64 * 1_024, &mut kept);
    eprintln!("faults: new {made}, extend {extended} (control {control})");
    assert!(made < 32, "a table with a cold hint faulted {made} pages");
    assert!(
        extended > 400,
        "the extend faulted {extended} pages: the hint was not cold"
    );
}
