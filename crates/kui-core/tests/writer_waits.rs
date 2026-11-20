//! A `Shared`'s writer never waits for a slot while a window drains its
//! rows: a cell has `windows + 2` slots, and a window's drain releases its
//! old claim before it claims the new publication, so it never holds two.
//! Writer and window run on two threads; the writer stores in a tight
//! loop, far faster than any feed.
//!
//! The short test runs with the others. The stress run is ignored (it takes
//! a few seconds) and prints its counts; in release:
//!
//! ```text
//! cargo test --locked --release -p kui-core --test writer_waits -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kui_core::cells::{Changes, Rows, Shared, writer_waits};

/// A writer on another thread stores `stores` values into one window's
/// `Shared` (three slots), sleeping `pause` after each, while this thread
/// drains the window's rows and reads the cell. Returns the drains and the
/// stores that waited for a slot.
fn writer_against_one_window(stores: u64, pause: Option<Duration>) -> (u64, u64) {
    let changes = Changes::new(64, || {});
    let (cell, mut tx) = Shared::new(&changes, 0_u64);
    let mut rows = Rows::new(&changes);
    assert_eq!(*rows.shared(&cell), 0);
    let waits = writer_waits();
    let done = AtomicBool::new(false);
    let mut drains = 0;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for k in 1..=stores {
                tx.store(k);
                if let Some(pause) = pause {
                    std::thread::sleep(pause);
                }
            }
            done.store(true, Ordering::Release);
        });
        while !done.load(Ordering::Acquire) {
            rows.take(|_| {});
            black_box(*rows.shared(&cell));
            drains += 1;
        }
    });
    rows.take(|_| {});
    assert_eq!(
        *rows.shared(&cell),
        stores,
        "the last drain brings the last store"
    );
    (drains, writer_waits() - waits)
}

#[test]
fn a_writer_storing_flat_out_never_waits_for_the_window() {
    let (drains, waits) = writer_against_one_window(500_000, None);
    assert!(drains > 0);
    assert_eq!(waits, 0, "a store waited for a slot");
}

#[test]
#[ignore = "a stress run; run with --ignored in release"]
fn stress_a_writer_never_waits_for_the_window() {
    for (stores, pause) in [
        (10_000_000, None),
        (10_000, Some(Duration::from_micros(100))),
    ] {
        let (drains, waits) = writer_against_one_window(stores, pause);
        println!("writer pause {pause:?}: {stores} stores, {drains} drains, {waits} waited");
        assert_eq!(waits, 0, "a store waited for a slot");
    }
}
