//! loom model of the text client's snapshot slot (`src/app/ime_slot.rs`):
//! the UI thread stores while the main thread loads. loom runs each model
//! under every interleaving up to the preemption bound, and reports a
//! write to a `loom::cell::UnsafeCell` that overlaps a live read with no
//! happens-before edge, so a slot recycled while it is still read fails a
//! model. Its limits (loom's README): `SeqCst` is treated as `AcqRel`, and
//! load buffering is not explored. The slot uses no `SeqCst` and no fence.
//!
//! The crate compiles only under `cfg(loom)`. It includes the shipped
//! source by path, so `cfg(all(test, loom))` holds in it and it takes
//! loom's atomics, `Arc` and `UnsafeCell`. `--cfg loom` rebuilds every
//! crate, hence the separate target directory. From the workspace root:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-host --test loom_ime_slot
//! ```

#![cfg(loom)]

// The slot's own source, compiled into this crate against loom.
#[allow(dead_code)]
#[path = "../src/app/ime_slot.rs"]
mod ime_slot;

use ime_slot::ime_slot;
use loom::thread;

/// The UI thread stores 1, 2 and 3 (the third recycles a slot) while the
/// main thread loads twice. Each load is one whole store, never older than
/// the last; every store finds a free slot (none waits); loom fails the
/// model if a store writes a slot while a load's claim on it is live. Once
/// quiet, a load gives the last store. Run from both ends.
fn model(writer_first: bool) {
    loom::model(move || {
        let (rx, mut tx) = ime_slot([0_u64; 2]);
        let read = move || {
            let mut last = 0;
            for _ in 0..2 {
                let value = rx.load();
                assert_eq!(value[0], value[1], "torn store: {value:?}");
                assert!(value[0] >= last, "loaded {} after {last}", value[0]);
                last = value[0];
            }
            rx
        };
        let mut write = move || {
            for k in 1..=3 {
                assert!(tx.free().is_some(), "store {k} would wait");
                tx.store([k; 2]);
            }
        };
        let rx = if writer_first {
            let reader = thread::spawn(read);
            write();
            reader.join().expect("reader")
        } else {
            let writer = thread::spawn(write);
            let rx = read();
            writer.join().expect("writer");
            rx
        };
        assert_eq!(rx.load(), [3; 2]);
    });
}

#[test]
fn a_load_is_one_whole_store_and_no_store_waits_writer_first() {
    model(true);
}

#[test]
fn a_load_is_one_whole_store_and_no_store_waits_reader_first() {
    model(false);
}
