//! F-497: a send from the UI thread while the host's loop has a frame open
//! holds its parked consumer's wake until the frame is out of the way
//! (`kui_types::wake_defer`), and a handle made with `direct_wake` wakes at
//! once. Each test stands in for the loop with a scope of its own, on its
//! own thread (libtest's), so the thread's counts are the test's.
//!
//! - A queue send and a newest set held in a scope leave the consumer
//!   parked until the scope ends; then it starts.
//! - The same sends through `direct_wake` handles start the consumer inside
//!   the scope, and hold nothing.
//! - Outside a scope every send wakes at once, as K1's did.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_tokio::outbox;
use kui_types::wake_defer::{self, counts};

const SOON: Duration = Duration::from_secs(2);

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .on_thread_start(kui_tokio::worker_start)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// Wait until `taken` reads `n`.
fn taken_by_then(taken: &AtomicU64, n: u64) -> bool {
    let until = Instant::now() + SOON;
    while Instant::now() < until {
        if taken.load(Ordering::Acquire) >= n {
            return true;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
    taken.load(Ordering::Acquire) >= n
}

/// The consumer took nothing more for `span`.
fn still_at(taken: &AtomicU64, n: u64, span: Duration) -> bool {
    let until = Instant::now() + span;
    while Instant::now() < until {
        if taken.load(Ordering::Acquire) != n {
            return false;
        }
        std::thread::sleep(Duration::from_micros(100));
    }
    true
}

/// A consumer that counts what it takes, and the sending end: a queue, or
/// a newest slot, made with `direct_wake` when `direct`.
enum Tx {
    Queue(outbox::Queue<u64>),
    Newest(outbox::Newest<u64>),
}

impl Tx {
    fn send(&mut self, n: u64) {
        match self {
            Self::Queue(tx) => tx.try_send(n).expect("room"),
            Self::Newest(tx) => tx.set(n).expect("the reader is open"),
        }
    }
}

fn consumer(runtime: &tokio::runtime::Runtime, newest: bool, direct: bool) -> (Tx, Arc<AtomicU64>) {
    let taken = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&taken);
    let tx = if newest {
        let (tx, mut rx) = outbox::newest::<u64>(0);
        runtime.spawn(async move {
            while rx.changed().await.is_some() {
                counted.fetch_add(1, Ordering::Release);
            }
        });
        Tx::Newest(if direct { tx.direct_wake() } else { tx })
    } else {
        let (tx, mut rx) = outbox::queue::<u64>(8);
        runtime.spawn(async move {
            while rx.recv().await.is_some() {
                counted.fetch_add(1, Ordering::Release);
            }
        });
        Tx::Queue(if direct { tx.direct_wake() } else { tx })
    };
    (tx, taken)
}

/// Send `rounds` times inside a scope, each after the consumer has taken
/// the last and parked. A round whose send found the consumer still awake
/// (nothing held, on a deferring handle) is not counted, and another runs.
/// Returns the rounds whose send woke a parked consumer.
fn rounds(newest: bool, direct: bool, rounds: u64) -> u64 {
    let runtime = runtime();
    let (mut tx, taken) = consumer(&runtime, newest, direct);
    let mut woke = 0;
    let mut n = 0;
    while woke < rounds {
        assert!(n < rounds * 20, "the consumer never parked in {n} sends");
        assert!(taken_by_then(&taken, n), "the consumer took {n}");
        // Let it park.
        std::thread::sleep(Duration::from_millis(2));
        let before = counts();
        let open = wake_defer::scope();
        tx.send(n + 1);
        n += 1;
        let held = counts().held;
        if direct {
            assert_eq!(held, 0, "a direct handle holds nothing");
            assert!(
                taken_by_then(&taken, n),
                "a direct send starts its consumer inside the scope"
            );
            woke += 1;
        } else if held == 1 {
            // The consumer's waker is held: nothing else can wake it.
            assert!(
                still_at(&taken, n - 1, Duration::from_millis(20)),
                "a held wake left the consumer parked"
            );
            drop(open);
            assert!(taken_by_then(&taken, n), "the scope's end woke it");
            assert_eq!(counts().deferred - before.deferred, 1);
            woke += 1;
            continue;
        }
        drop(open);
    }
    assert_eq!(counts().held, 0);
    assert_eq!(counts().overflowed, 0);
    woke
}

#[test]
fn a_queue_send_in_a_scope_holds_its_parked_consumer_until_the_scope_ends() {
    assert_eq!(rounds(false, false, 8), 8);
}

#[test]
fn a_newest_set_in_a_scope_holds_its_parked_reader_until_the_scope_ends() {
    assert_eq!(rounds(true, false, 8), 8);
}

#[test]
fn a_direct_queue_wakes_its_parked_consumer_inside_the_scope() {
    let before = counts().deferred;
    assert_eq!(rounds(false, true, 8), 8);
    assert_eq!(counts().deferred, before, "nothing was held");
}

#[test]
fn a_direct_newest_slot_wakes_its_parked_reader_inside_the_scope() {
    let before = counts().deferred;
    assert_eq!(rounds(true, true, 8), 8);
    assert_eq!(counts().deferred, before, "nothing was held");
}

/// A clone of a direct handle is direct too.
#[test]
fn a_direct_queues_clone_wakes_at_once() {
    let runtime = runtime();
    let (tx, taken) = consumer(&runtime, false, true);
    let Tx::Queue(tx) = tx else {
        unreachable!("a queue")
    };
    let mut clone = Tx::Queue(tx.clone());
    std::thread::sleep(Duration::from_millis(2));
    let open = wake_defer::scope();
    clone.send(1);
    assert_eq!(counts().held, 0);
    assert!(taken_by_then(&taken, 1));
    drop(open);
}

/// Outside a scope a deferring handle wakes at once (a worker's send, a
/// harness edit, a thread with no loop).
#[test]
fn outside_a_scope_a_send_wakes_at_once() {
    let runtime = runtime();
    let (mut tx, taken) = consumer(&runtime, false, false);
    for n in 1..=8 {
        std::thread::sleep(Duration::from_millis(2));
        tx.send(n);
        assert_eq!(counts().held, 0);
        assert!(taken_by_then(&taken, n));
    }
    assert_eq!(counts().deferred, 0);
}
