//! A row table's growth faults no page under its lock. The hint's chunks
//! have their pages written when the table is made, so an extend into them
//! faults none, for rows small and large. (Zeroes written right after an
//! allocation can be folded by the compiler into a zeroed allocation that
//! writes no page; then every page would fault under the extend's locks.)
//! One test in its own binary, since the count is the process's: macOS's
//! `getrusage` page reclaims.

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

/// The faults of extending a table, made with its `keys` keys hinted, by
/// `keys` rows of `row`. The rows and the key buffer are written before
/// the count (rows of zeroes would come from a zeroed allocation, whose
/// pages fault when the extend reads them: `row` and the keys are not
/// zero). The table, rows and keys go to `kept`, so a later case's chunks
/// do not reuse their pages (written already, they would hide a chunk
/// whose pages `new` did not write).
fn faults_of_a_hinted_extend<R: Copy + PartialEq + Send + 'static>(
    keys: u32,
    row: R,
    kept: &mut Vec<Box<dyn std::any::Any>>,
) -> i64 {
    let changes = Changes::new(8, || {});
    let table = RowTable::new(&changes, Capacity::new(keys, keys), 2);
    let rows = vec![row; keys as usize];
    let mut out = vec![u32::MAX; keys as usize];
    out.clear();
    let before = faults();
    table.tx.extend(&rows, &mut out).expect("room");
    let after = faults();
    assert_eq!(out.len(), keys as usize);
    kept.push(Box::new((changes, table, rows, out)));
    after - before
}

#[test]
fn an_extend_into_the_hint_faults_no_page() {
    // Positive control: a megabyte written fresh faults its pages.
    let mut fresh: Vec<u8> = Vec::with_capacity(1 << 20);
    let before = faults();
    fresh.resize(1 << 20, 1);
    std::hint::black_box(&fresh);
    let control = faults() - before;
    assert!(control >= 16, "a fresh megabyte faulted {control} pages");
    // Entries of 24, 136 and 4,104 bytes, each case's chunks over a
    // megabyte (64 pages of 16 KiB): a write every 4 KiB, and one every
    // entry.
    let mut kept = Vec::new();
    let found = [
        (
            "16-byte rows",
            faults_of_a_hinted_extend(64 * 1_024, (1_u64, 1_u64), &mut kept),
        ),
        (
            "128-byte rows",
            faults_of_a_hinted_extend(8 * 1_024, [1_u64; 16], &mut kept),
        ),
        (
            "4,096-byte rows",
            faults_of_a_hinted_extend(1_024, [1_u8; 4_096], &mut kept),
        ),
    ];
    eprintln!("faults: {found:?}");
    for (rows, faults) in found {
        assert!(faults <= 2, "{rows}: {faults} faults ({found:?})");
    }
}
