//! loom models of the text client's snapshot slot (`src/app/ime_slot.rs`):
//! the UI thread stores while the main thread loads. loom runs each model
//! under every interleaving up to the preemption bound, and reports a
//! write to a `loom::cell::UnsafeCell` that overlaps a live read with no
//! happens-before edge, so a buffer written while it is read fails a
//! model. Its limits (loom's README): `SeqCst` is treated as `AcqRel`, and
//! load buffering is not explored. The slot uses no `SeqCst` and no fence.
//! The wake's latch, in the same source, is modelled with the slot.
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

use ime_slot::{WakeLatch, ime_slot};
use loom::sync::atomic::{AtomicBool, Ordering};
use loom::sync::{Arc, Mutex};
use loom::thread;

/// The UI thread stores 1, 2 and 3 (the third reuses the buffer the
/// first load handed back) while the main thread loads three times. Each
/// load is one whole store, never older than the last; loom fails the
/// model if a store writes a buffer a load is reading. Once quiet, a load
/// gives the last store. Run from both ends.
fn model(writer_first: bool) {
    loom::model(move || {
        let (rx, mut tx) = ime_slot([0_u64; 2]);
        let read = move || {
            let mut last = 0;
            for _ in 0..3 {
                let value = rx.load();
                assert_eq!(value[0], value[1], "torn store: {value:?}");
                assert!(value[0] >= last, "loaded {} after {last}", value[0]);
                last = value[0];
            }
            rx
        };
        let mut write = move || {
            for k in 1..=3 {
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
fn a_load_is_one_whole_store_never_older_writer_first() {
    model(true);
}

#[test]
fn a_load_is_one_whole_store_never_older_reader_first() {
    model(false);
}

/// A load that happens after a store sees it: the UI thread stores 1 and
/// 2, then raises a flag (the main thread's wake); a load after the flag
/// is seen gives 2, though the fresh bit is read `Relaxed`.
#[test]
fn a_load_after_the_wake_sees_the_store() {
    loom::model(|| {
        let (rx, mut tx) = ime_slot([0_u64; 2]);
        let woken = Arc::new(AtomicBool::new(false));
        let wake = Arc::clone(&woken);
        let writer = thread::spawn(move || {
            tx.store([1; 2]);
            tx.store([2; 2]);
            wake.store(true, Ordering::Release);
        });
        let before = rx.load();
        assert!(before[0] <= 2 && before[0] == before[1], "{before:?}");
        if woken.load(Ordering::Acquire) {
            assert_eq!(rx.load(), [2; 2], "a load after the wake");
        }
        writer.join().expect("writer");
    });
}

/// No store is left untaken by a coalesced wake. The UI thread stores 1,
/// 2 and 3, each followed by a wake through the latch, which signals only
/// when the latch was clear; the main thread runs its woken turn (clear,
/// then take) for each signal, twice while the UI thread runs and once
/// after. Once both are quiet, the last take is 3. Three stores reach the
/// case the latch's orderings exist for: a turn takes 2 while 2's signal
/// is pending, 3's wake finds the latch armed, and the next turn's take
/// must see 3 through the clear alone.
#[test]
fn a_coalesced_wake_leaves_no_store_untaken() {
    loom::model(|| {
        let (rx, mut tx) = ime_slot(0_u64);
        let latch = Arc::new(WakeLatch::default());
        // The run-loop source's signal: CoreFoundation sets it, and unsets
        // it before it runs the callback, under the source's lock.
        let signalled = Arc::new(Mutex::new(false));
        let (arm, signal) = (Arc::clone(&latch), Arc::clone(&signalled));
        let writer = thread::spawn(move || {
            for k in 1..=3 {
                tx.store(k);
                if arm.arm() {
                    *signal.lock().unwrap() = true;
                }
            }
        });
        let mut last = 0;
        let mut turn = || {
            let signalled = std::mem::take(&mut *signalled.lock().unwrap());
            if signalled && let Some(k) = latch.woken(|| rx.take()) {
                last = k;
            }
        };
        turn();
        turn();
        writer.join().expect("writer");
        turn();
        assert_eq!(last, 3, "the last store was not taken");
    });
}
