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
//! - On the real core (F-584, k-design Amendment G.6): a reducer that sends
//!   inside a frame's build, on the window's UI thread, holds its parked
//!   consumer's wake in the loop's own scope; the build comes out clean, so
//!   no hold and no present call runs, and the scope's end makes the wake
//!   as the iteration returns. Nothing is made at once on the UI thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::inbox::{Inbox, Never};
use kui_core::phase::{Config, Untracked};
use kui_tokio::outbox;
use kui_types::FramePath;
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

kui_core::state! {
    /// A reducer's state: what it last wrote, the outbox it sends on, and
    /// the wakes held on its thread after each of its sends.
    struct Orders {
        last: Local<u64>,
        orders: Untracked<outbox::Queue<u64>>,
        held_after_send: Untracked<Vec<usize>>,
    }
}

/// The real core, through the headless window (`Harness`): an inbox push
/// from a producer thread wakes the window, whose next frame's build runs
/// the inbox's reducer on the UI thread. The reducer sends to a parked
/// consumer and writes an equal value, so the build is clean: no present
/// call, no hold. The send's wake is held in the scope the loop's own step
/// opened (no event started the frame), and made when that iteration
/// returns: the consumer then runs, nothing is left held, nothing was
/// flushed in a hold, and no wake was made at once on the UI thread.
#[test]
fn a_reducers_send_in_a_clean_build_is_held_then_made_as_its_iteration_returns() {
    // The harness's thread is the window's UI thread.
    let _ui = FramePath::Ui.enter();
    let runtime = runtime();
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let (inbox, feed) = Inbox::new(harness.core().changes(), 8, Never);
    let (orders, mut orders_rx) = outbox::queue::<u64>(8);
    let taken = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&taken);
    runtime.spawn(async move {
        while orders_rx.recv().await.is_some() {
            counted.fetch_add(1, Ordering::Release);
        }
    });
    let st = harness.edit(|lease| {
        let st = lease.insert_state(|cx| Orders {
            last: cx.local(0),
            orders: Untracked::new(orders),
            held_after_send: Untracked::new(Vec::new()),
        });
        lease.own_inbox(inbox, st, |orders: &mut Orders, marks, n: &mut u64| {
            let sent = orders.orders.get_mut().try_send(*n);
            assert!(sent.is_ok(), "the queue had room");
            let held = wake_defer::counts().held;
            orders.held_after_send.get_mut().push(held);
            // Equal to what it holds: nothing is marked, so the build is
            // clean.
            orders.last.set(marks, 0);
        });
        st
    });
    harness.steps(16);
    harness.assert_idle(2);
    let held_after = |harness: &mut Harness| {
        let lease = harness.core_mut().lease();
        let orders = lease.state(st).expect("the state");
        orders.held_after_send.get(&lease).last().copied()
    };
    let mut n = 0;
    loop {
        n += 1;
        assert!(n <= 5, "the consumer never parked in {n} tries");
        assert!(taken_by_then(&taken, n - 1), "the consumer took {}", n - 1);
        // Let the consumer park; longer on each try.
        std::thread::sleep(Duration::from_millis(20) * u32::try_from(n).expect("small"));
        let before = counts();
        // A producer's push, from its own thread.
        std::thread::scope(|threads| {
            threads.spawn(|| feed.push(n).expect("the inbox is open"));
        });
        let step = harness.step();
        assert_eq!(
            (step.builds, step.clean, step.frames),
            (1, 1, 0),
            "one clean build, no present: {step:?}"
        );
        let after = counts();
        match held_after(&mut harness) {
            Some(1) => {}
            // Nothing held: either the send found the consumer awake (it had
            // not parked yet: no wake at all, so try again), or a wake was
            // made at once on the UI thread, with no scope to hold it.
            Some(0) => {
                assert_eq!(
                    (after.deferred, after.direct_on_ui),
                    (before.deferred, before.direct_on_ui),
                    "the reducer's wake was made at once on the UI thread: no scope held it"
                );
                continue;
            }
            other => panic!("the reducer ran once and held its wake: {other:?}"),
        }
        assert_eq!(
            after.deferred - before.deferred,
            1,
            "the send's wake was held"
        );
        assert_eq!(after.held, 0, "made by the step's return");
        assert_eq!(
            (after.flushed_in_hold, after.overflowed, after.direct_on_ui),
            (before.flushed_in_hold, before.overflowed, 0),
            "no hold, no overflow, nothing made at once on the UI thread"
        );
        assert!(
            taken_by_then(&taken, n),
            "the scope's end woke the consumer"
        );
        break;
    }
}
