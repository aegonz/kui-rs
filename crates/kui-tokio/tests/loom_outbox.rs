//! loom models of the outbox (k-design R2, R6, R13): the queue's ring, its
//! tail word's pause and close, the close race's one owner per item, the
//! consumer's waker word, and the newest-mode triple buffer. loom runs each
//! model under every interleaving up to the preemption bound, including the
//! older stores a load may read; it reports a thread parked for ever as a
//! deadlock, so a lost wake fails a model, and a write to a
//! `loom::cell::UnsafeCell` with no happens-before edge to a live access, so
//! a payload read before its publish fails one. Its limits (loom's README):
//! `SeqCst` is treated as `AcqRel`, and load buffering is not explored. The
//! outbox uses no `SeqCst` and no fence. loom 0.7.2 keeps one last access per
//! atomic, so a race whose earlier access a later one hides is not
//! backtracked: the models that park run from both ends (the consumer first,
//! and a producer first), as kui-frame's wake models do.
//!
//! The crate compiles only under `cfg(loom)`; the normal test build sees an
//! empty file. It includes `src/sync.rs` and `src/outbox/` by path, so in
//! this crate `cfg(all(test, loom))` holds and the shim hands the shipped
//! outbox source loom's atomics, `Arc` and `UnsafeCell`. `--cfg loom`
//! rebuilds every crate, hence the separate target directory. From the
//! workspace root, at the gate's bound:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-tokio --test loom_outbox
//! ```
//!
//! Replay one failing model with its trace:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   LOOM_CHECKPOINT_FILE=target/loom/fail.json LOOM_CHECKPOINT_INTERVAL=1 \
//!   LOOM_LOG=trace LOOM_LOCATION=1 \
//!   cargo test --locked --release -p kui-tokio --test loom_outbox <test_name>
//! ```
//!
//! Each mutant puts one bug into the outbox's source, and the models must
//! fail on every one. Add `--cfg loom_mutant="<name>"` to `RUSTFLAGS`, quoted
//! as `RUSTFLAGS='--cfg loom --cfg loom_mutant="close_skips_retract"'`:
//! - `relaxed_seq_store` (queue.rs): a send publishes its slot `Relaxed`, so
//!   the consumer's acquire need not see the payload (loom reports the
//!   payload's access as a causality violation).
//! - `read_before_acquire` (queue.rs): the consumer reads a slot's sequence
//!   `Relaxed` before it reads the payload (the same).
//! - `wake_before_publish` (queue.rs): a send notifies before it publishes,
//!   so a consumer woken by it can find the slot empty and park for good.
//! - `skipped_recheck` (queue.rs): the consumer parks on what it saw before
//!   it armed, so a send between its empty check and its arm is never seen.
//! - `empty_check_before_senders` (queue.rs): a receive reads the sender
//!   count after its empty pop, so a last sender's publish and drop between
//!   the two end the receive with an item still in the queue.
//! - `gate_load_separate` (queue.rs): a send's claim retries through a flag
//!   set since its gate load, so a send lands after the pause's watermark.
//! - `drain_skips_wait` (queue.rs): a pause drain stops at the first slot
//!   claimed and not yet published, and an item accepted before the pause
//!   is left in the paused queue.
//! - `close_skips_retract` (queue.rs): a send that finds the close takes its
//!   item back without the retire compare-and-swap (the path before R13.1),
//!   so the send and the close's drain can both own one item.
//! - `close_skips_tail_bit` (queue.rs): the close reads the tail without
//!   setting `CLOSED`, so a send that claims after it is accepted and lies
//!   past the final tail the close drains to.
//! - `notify_by_load` (waker.rs): a send decides from a plain load that
//!   there is nobody to wake (store buffering with the consumer's arm).
//! - `wake_erases_closed` (waker.rs): the waking send hands the cell back by
//!   swapping the word to zero, which erases the close's `CLOSED`, so a later
//!   send is accepted past the close's drain.
//! - `steal_by_load` (waker.rs): a consumer polled with a new waker takes
//!   the cell back on its plain read of the word, so a producer that has
//!   notified since and the consumer are both in the cell (loom reports the
//!   cell's concurrent access).
//! - `arm_busy_skips_wake` (waker.rs): a consumer polled with a new waker
//!   while a producer is moving the stored one out does not wake the new
//!   one, so when its re-check misses that producer's item it parks with no
//!   wake coming.
//! - `steal_busy_skips_wake` (waker.rs): the same, where the producer
//!   notified between the consumer's read and its steal.
//! - `newest_set_swaps` (newest.rs): a set swaps the index word instead of
//!   its compare-and-swap, which erases the reader's `CLOSED`, so a set after
//!   the close is neither refused nor seen by it.
//!
//! Beside the mutants, each model asserts that the race branches it exists
//! for were taken in some interleaving ([`reached`]): a model whose
//! interleavings never reach the race would pass every mutant of it.

#![cfg(loom)]

// The outbox's own source, compiled into this crate against loom. Not every
// item is used here; the library build checks dead code.
#[allow(dead_code)]
#[path = "../src/sync.rs"]
mod sync;

#[allow(dead_code, unused_imports)]
#[path = "../src/outbox/mod.rs"]
mod outbox;

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use loom::thread;
use outbox::{Closed, NewestRx, Queue, QueueRx, Rejected};
use sync::Branch;

/// The library's frame-path check: no thread here is a frame-path thread.
const fn off_frame_path() {}

/// The race branches the shipped source took, per test: loom runs a model's
/// threads as coroutines on the test's own thread, so a thread-local count
/// is the test's alone, and loom does not see it.
mod reached {
    use super::{Branch, Cell};

    const BRANCHES: usize = 11;

    thread_local! {
        static COUNTS: Cell<[u64; BRANCHES]> = const { Cell::new([0; BRANCHES]) };
    }

    pub(crate) fn count(branch: Branch) {
        COUNTS.with(|counts| {
            let mut all = counts.get();
            all[branch as usize] += 1;
            counts.set(all);
        });
    }

    /// Forget the counts (each test starts with this).
    pub(crate) fn reset() {
        COUNTS.with(|counts| counts.set([0; BRANCHES]));
    }

    /// Assert every branch in `branches` was taken in some interleaving.
    #[track_caller]
    pub(crate) fn assert_all(branches: &[Branch]) {
        let all = COUNTS.with(Cell::get);
        let missed: Vec<_> = branches
            .iter()
            .filter(|branch| all[**branch as usize] == 0)
            .collect();
        assert!(
            missed.is_empty(),
            "the model never took {missed:?}: its interleavings miss the race it exists for"
        );
    }
}

/// A consumer's waker: it unparks the consumer's loom thread.
struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: std::sync::Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &std::sync::Arc<Self>) {
        self.0.unpark();
    }
}

/// The calling thread's waker, made once so every poll registers the same.
fn parker() -> Waker {
    Waker::from(std::sync::Arc::new(Unpark(thread::current())))
}

/// Poll until ready, parking between polls: a lost wake parks for ever,
/// which loom reports as a deadlock.
fn wait<R>(waker: &Waker, mut poll: impl FnMut(&mut Context<'_>) -> Poll<R>) -> R {
    let mut cx = Context::from_waker(waker);
    loop {
        if let Poll::Ready(value) = poll(&mut cx) {
            return value;
        }
        thread::park();
    }
}

/// Which thread runs first (see the module docs).
#[derive(Clone, Copy, Debug)]
enum First {
    /// The main thread is a producer and sends first.
    Producer,
    /// The consumer, spawned first, runs first: the main thread only spawns
    /// and joins, or yields before it acts.
    Consumer,
}

const BOTH: [First; 2] = [First::Producer, First::Consumer];

/// Receive until the queue ends: every item, in arrival order.
fn recv_all(rx: &mut QueueRx<u32>) -> Vec<u32> {
    let waker = parker();
    let mut got = Vec::new();
    while let Some(item) = wait(&waker, |cx| rx.poll_recv(cx)) {
        got.push(item);
    }
    got
}

/// Send `items` in order, each once: the send results.
fn send_each(tx: &mut Queue<u32>, items: &[u32]) -> Vec<Result<(), Rejected<u32>>> {
    items.iter().map(|&item| tx.try_send(item)).collect()
}

/// Send `items` in order, each once, and keep the accepted ones: a `Full`
/// refusal must give its item back, and is counted in `full`.
fn send_counting_full(tx: &mut Queue<u32>, items: &[u32], full: &AtomicUsize) -> Vec<u32> {
    let mut accepted = Vec::new();
    for &item in items {
        match tx.try_send(item) {
            Ok(()) => accepted.push(item),
            Err(Rejected::Full(back)) => {
                assert_eq!(back, item, "a full queue gave another item back");
                full.fetch_add(1, Ordering::Relaxed);
            }
            Err(other) => panic!("{item}: refused as {other:?} by an open queue"),
        }
    }
    accepted
}

/// One producer sends three items into a queue of two while the consumer
/// receives until it drops (k-design §6): every accepted item arrives once
/// and in order; a refusal is `Full` with the item back, and some
/// interleaving reports one; the receive ends only once the queue is empty.
/// So: no lost wake, no payload read before its publish, no item left
/// behind by the end of the senders.
#[test]
fn queue_one_producer_delivers_in_order_and_reports_full() {
    reached::reset();
    let full = std::sync::Arc::new(AtomicUsize::new(0));
    for first in BOTH {
        let full = std::sync::Arc::clone(&full);
        loom::model(move || {
            let (mut tx, mut rx) = outbox::queue::<u32>(2);
            let consumer = thread::spawn(move || recv_all(&mut rx));
            let accepted = match first {
                First::Producer => {
                    let accepted = send_counting_full(&mut tx, &[1, 2, 3], &full);
                    drop(tx);
                    accepted
                }
                First::Consumer => {
                    let full = std::sync::Arc::clone(&full);
                    thread::spawn(move || send_counting_full(&mut tx, &[1, 2, 3], &full))
                        .join()
                        .expect("producer")
                }
            };
            let got = consumer.join().expect("consumer");
            assert_eq!(got, accepted, "lost, repeated or out of order");
        });
    }
    assert!(
        full.load(Ordering::Relaxed) > 0,
        "no interleaving filled the queue"
    );
    reached::assert_all(&[Branch::NotifyWoke, Branch::ArmBusy, Branch::SendersGone]);
}

/// Receive `n` items, parking between them: every item, in arrival order.
fn recv_n(rx: &mut QueueRx<u32>, n: usize) -> Vec<u32> {
    let waker = parker();
    (0..n)
        .map(|_| wait(&waker, |cx| rx.poll_recv(cx)).expect("an open queue"))
        .collect()
}

/// Two producers race to claim while the consumer receives two items: both
/// arrive, once each. The senders outlive the receive, so this model is the
/// claim's and the publish's race alone; the next one is the senders'
/// drops'. The consumer-first run has the main thread yield before its send,
/// so the spawned threads run first without spending a preemption (loom does
/// not count a switch at a yield as one), and the model keeps three threads.
#[test]
fn queue_two_producers_both_arrive() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut a, mut rx) = outbox::queue::<u32>(2);
            let mut b = a.clone();
            let consumer = thread::spawn(move || recv_n(&mut rx, 2));
            let a = thread::spawn(move || {
                assert_eq!(a.try_send(1), Ok(()));
                a
            });
            if let First::Consumer = first {
                thread::yield_now();
            }
            assert_eq!(b.try_send(2), Ok(()));
            let mut got = consumer.join().expect("consumer");
            drop(a.join().expect("producer a"));
            got.sort_unstable();
            assert_eq!(got, [1, 2]);
        });
    }
    reached::assert_all(&[Branch::NotifyWoke]);
}

/// The last of two senders ends the receive: one producer sends an item and
/// drops while the other drops, and the consumer receives until the queue
/// ends. It gets the item, and ends only after both drops.
#[test]
fn queue_the_last_of_two_senders_ends_the_receive() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut a, mut rx) = outbox::queue::<u32>(2);
            let b = a.clone();
            let consumer = thread::spawn(move || recv_all(&mut rx));
            let a = thread::spawn(move || assert_eq!(a.try_send(1), Ok(())));
            if let First::Consumer = first {
                thread::yield_now();
            }
            drop(b);
            a.join().expect("producer a");
            assert_eq!(consumer.join().expect("consumer"), [1]);
        });
    }
    reached::assert_all(&[Branch::NotifyWoke, Branch::SendersGone]);
}

/// The smallest end: one producer sends one item and drops while the
/// consumer receives until the queue ends. The receive never ends with the
/// item still in the queue.
#[test]
fn queue_last_sender_drop_never_hides_its_item() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut tx, mut rx) = outbox::queue::<u32>(2);
            let consumer = thread::spawn(move || recv_all(&mut rx));
            let producer = match first {
                First::Producer => {
                    assert!(tx.try_send(7).is_ok());
                    drop(tx);
                    None
                }
                First::Consumer => Some(thread::spawn(move || {
                    assert!(tx.try_send(7).is_ok());
                })),
            };
            if let Some(producer) = producer {
                producer.join().expect("producer");
            }
            assert_eq!(consumer.join().expect("consumer"), [7]);
        });
    }
    reached::assert_all(&[Branch::SendersGone]);
}

/// Each item's one owner after a race with the close: an accepted item
/// (`Ok`) is handed over by the close exactly once; a refused one
/// (`Closed`) comes back to its sender and never reaches the consumer.
fn assert_one_owner(sent: &[(u32, Result<(), Rejected<u32>>)], got: &[u32]) {
    for (item, result) in sent {
        let times = got.iter().filter(|&&g| g == *item).count();
        match result {
            Ok(()) => assert_eq!(
                times, 1,
                "accepted {item} handed over {times} times: {got:?}"
            ),
            Err(Rejected::Closed(back)) => {
                assert_eq!(back, item, "a refused send got another item back");
                assert_eq!(times, 0, "refused {item} also handed over: {got:?}");
            }
            Err(other) => panic!("{item}: a send refused as {other:?}, never Full or Paused here"),
        }
    }
}

/// Close, then hand over what the close took.
fn close_and_drain(rx: &mut QueueRx<u32>) -> Vec<u32> {
    rx.close();
    std::iter::from_fn(|| rx.try_recv()).collect()
}

/// The close race (R13.1, R13.2): two producers each send one item while
/// the consumer closes and drains. Every item has exactly one owner, and a
/// send the close came before is refused as `Closed`, never `Full`.
#[test]
fn queue_close_race_gives_each_item_one_owner() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut a, mut rx) = outbox::queue::<u32>(2);
            let mut b = a.clone();
            let consumer = thread::spawn(move || close_and_drain(&mut rx));
            let a = thread::spawn(move || (1, a.try_send(1)));
            let b_sent = match first {
                First::Producer => Err((2, b.try_send(2))),
                First::Consumer => Ok(thread::spawn(move || (2, b.try_send(2)))),
            };
            let mut sent = vec![a.join().expect("producer a")];
            sent.push(match b_sent {
                Err(done) => done,
                Ok(b) => b.join().expect("producer b"),
            });
            let got = consumer.join().expect("consumer");
            assert_one_owner(&sent, &got);
        });
    }
    reached::assert_all(&[
        Branch::RetractWon,
        Branch::RetractLost,
        Branch::CloseSkippedUnpublished,
    ]);
}

/// The close of an armed consumer (R13.3): the consumer parks once with its
/// waker, then closes and drains, while two producers send. A producer that
/// is moving the waker out when the close lands hands the cell back without
/// erasing `CLOSED`, so the other producer's later send is refused, not
/// accepted past the drain.
#[test]
fn queue_armed_consumer_close_keeps_the_closed_bit() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut a, mut rx) = outbox::queue::<u32>(2);
            let mut b = a.clone();
            let consumer = thread::spawn(move || {
                let waker = parker();
                let mut got = Vec::new();
                if let Poll::Ready(Some(item)) = rx.poll_recv(&mut Context::from_waker(&waker)) {
                    got.push(item);
                }
                got.extend(close_and_drain(&mut rx));
                got
            });
            let a = thread::spawn(move || (1, a.try_send(1)));
            let b_sent = match first {
                First::Producer => Err((2, b.try_send(2))),
                First::Consumer => Ok(thread::spawn(move || (2, b.try_send(2)))),
            };
            let mut sent = vec![a.join().expect("producer a")];
            sent.push(match b_sent {
                Err(done) => done,
                Ok(b) => b.join().expect("producer b"),
            });
            let got = consumer.join().expect("consumer");
            assert_one_owner(&sent, &got);
        });
    }
    reached::assert_all(&[Branch::NotifyWoke, Branch::RetractWon]);
}

/// The pause against a send (R2.1): the consumer pauses and drains while a
/// producer sends one item. An accepted item is drained (the drain waits for
/// a slot claimed before the pause and not yet published), a paused one is
/// not, and once the drain returns the paused queue holds nothing.
#[test]
fn queue_pause_drains_every_item_accepted_before_it() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut tx, mut rx) = outbox::queue::<u32>(2);
            let consumer = thread::spawn(move || {
                let waker = parker();
                rx.pause();
                let mut drained = Vec::new();
                let n = wait(&waker, |cx| {
                    rx.poll_drain_paused(cx, |item| drained.push(item))
                });
                assert_eq!(n, drained.len());
                (drained, rx)
            });
            let sent = match first {
                First::Producer => tx.try_send(5),
                First::Consumer => thread::spawn(move || tx.try_send(5))
                    .join()
                    .expect("producer"),
            };
            let (drained, mut rx) = consumer.join().expect("consumer");
            match sent {
                Ok(()) => assert_eq!(drained, [5], "an accepted item was not drained"),
                Err(Rejected::Paused(5)) => assert!(drained.is_empty(), "{drained:?}"),
                Err(other) => panic!("a send refused as {other:?}"),
            }
            assert_eq!(rx.try_recv(), None, "the paused queue still holds an item");
        });
    }
    reached::assert_all(&[Branch::DrainWaited]);
}

/// Pause, drain, resume, pause, drain, while a producer sends two items:
/// each accepted item is drained exactly once and in order, each paused one
/// never, and the queue the second drain leaves holds nothing.
#[test]
fn queue_pause_resume_pause_keeps_each_watermark() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut tx, mut rx) = outbox::queue::<u32>(4);
            let consumer = thread::spawn(move || {
                let waker = parker();
                let mut drained = Vec::new();
                for round in 0..2 {
                    if round > 0 {
                        rx.resume();
                    }
                    rx.pause();
                    wait(&waker, |cx| {
                        rx.poll_drain_paused(cx, |item| drained.push(item))
                    });
                }
                (drained, rx)
            });
            if let First::Consumer = first {
                thread::yield_now();
            }
            let sent = send_each(&mut tx, &[1, 2]);
            let (drained, mut rx) = consumer.join().expect("consumer");
            let accepted: Vec<u32> = (1..=2)
                .zip(&sent)
                .filter(|(_, result)| result.is_ok())
                .map(|(item, _)| item)
                .collect();
            for result in &sent {
                assert!(
                    matches!(result, Ok(()) | Err(Rejected::Paused(_))),
                    "a send refused as {result:?}"
                );
            }
            assert_eq!(drained, accepted, "sent {sent:?}");
            assert_eq!(rx.try_recv(), None, "the paused queue still holds an item");
        });
    }
    reached::assert_all(&[Branch::DrainWaited]);
}

/// A consumer polled with a new waker while armed with another (a wait
/// moved into a `select!`): it takes the cell back without racing a
/// producer in it, and the send wakes the new waker. The first waker is a
/// no-op, so a send that woke only it would leave the consumer parked for
/// ever.
#[test]
fn queue_a_changed_waker_is_the_one_woken() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut tx, mut rx) = outbox::queue::<u32>(2);
            let consumer = thread::spawn(move || {
                let item = match rx.poll_recv(&mut Context::from_waker(Waker::noop())) {
                    Poll::Ready(item) => item,
                    Poll::Pending => wait(&parker(), |cx| rx.poll_recv(cx)),
                };
                (item, rx)
            });
            if let First::Consumer = first {
                thread::yield_now();
            }
            assert_eq!(tx.try_send(1), Ok(()));
            let (item, _rx) = consumer.join().expect("consumer");
            assert_eq!(item, Some(1));
        });
    }
    reached::assert_all(&[Branch::ArmStole]);
}

/// As [`wait`], but a wake yields before the next poll, as a tokio task
/// that woke itself goes behind the runnable ones: a consumer that keeps
/// waking itself while a producer is mid-wake would otherwise spin past
/// loom's preemption bound. The yield follows the park because loom 0.7.2's
/// yield drops an unpark the thread has not parked on yet (`set_yield` in
/// `rt/thread.rs`). It comes after the poll, so the poll's own races are
/// explored as in every other model.
fn wait_yielding<R>(waker: &Waker, mut poll: impl FnMut(&mut Context<'_>) -> Poll<R>) -> R {
    let mut cx = Context::from_waker(waker);
    loop {
        if let Poll::Ready(value) = poll(&mut cx) {
            return value;
        }
        thread::park();
        thread::yield_now();
    }
}

/// A consumer polled with a new waker while a producer is moving the stored
/// one out (`WakeCell::arm`'s two self-wakes). Producer A claims the head
/// and is slow to publish; producer B publishes the next slot and is
/// mid-wake on the consumer's first, no-op, waker. The consumer's re-check
/// waits at the head, so it misses B's item, and A's later publish finds
/// `NOTIFIED` and wakes nobody: only the consumer's own wake of its new
/// waker keeps it from parking for ever. Both items arrive.
#[test]
fn queue_a_changed_waker_mid_wake_wakes_itself() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (mut a, mut rx) = outbox::queue::<u32>(2);
            let mut b = a.clone();
            let consumer = thread::spawn(move || {
                let mut got = Vec::new();
                if let Poll::Ready(item) = rx.poll_recv(&mut Context::from_waker(Waker::noop())) {
                    got.push(item.expect("an open queue"));
                }
                let waker = parker();
                while got.len() < 2 {
                    let item = wait_yielding(&waker, |cx| rx.poll_recv(cx));
                    got.push(item.expect("an open queue"));
                }
                got
            });
            let a = thread::spawn(move || {
                assert_eq!(a.try_send(1), Ok(()));
                a
            });
            if let First::Consumer = first {
                thread::yield_now();
            }
            assert_eq!(b.try_send(2), Ok(()));
            let mut got = consumer.join().expect("consumer");
            drop(a.join().expect("producer a"));
            got.sort_unstable();
            assert_eq!(got, [1, 2]);
        });
    }
    reached::assert_all(&[Branch::ArmBusy, Branch::ArmStealBusy]);
}

/// Receive a newest slot's values until its writer drops: each value read.
fn read_all(rx: &mut NewestRx<u64>) -> Vec<u64> {
    let waker = parker();
    let mut seen = Vec::new();
    while let Some(value) = wait(&waker, |cx| rx.poll_changed(cx).map(|v| v.copied())) {
        seen.push(value);
    }
    seen
}

/// A newest slot (R6): the writer sets 1 then 2 and drops while the reader
/// reads until it ends. Every read is a value set, never older than the one
/// before it, and the last read is the last value set: no lost wake, and the
/// writer's drop never hides its last value.
#[test]
fn newest_reads_only_newer_values_and_always_the_last() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (tx, mut rx) = outbox::newest::<u64>(0);
            let reader = thread::spawn(move || read_all(&mut rx));
            let writer = move || {
                let mut tx = tx;
                for value in 1..=2 {
                    assert!(tx.set(value).is_ok());
                }
            };
            match first {
                First::Producer => writer(),
                First::Consumer => thread::spawn(writer).join().expect("writer"),
            }
            let seen = reader.join().expect("reader");
            assert!(
                seen.windows(2).all(|w| w[0] < w[1]),
                "a read went back: {seen:?}"
            );
            assert!(seen.iter().all(|v| (1..=2).contains(v)), "{seen:?}");
            assert_eq!(
                seen.last(),
                Some(&2),
                "the last value set was never read: {seen:?}"
            );
        });
    }
    reached::assert_all(&[Branch::NotifyWoke]);
}

/// A newest set against the reader's close (R13.5): the writer sets 1 then
/// 2 while the reader closes. Each set the close came after is accepted and
/// the close returns the last of them; each one after it is refused, with
/// its value back.
#[test]
fn newest_set_and_close_agree_on_the_last_value() {
    reached::reset();
    for first in BOTH {
        loom::model(move || {
            let (tx, mut rx) = outbox::newest::<u64>(0);
            let writer = move || {
                let mut tx = tx;
                (1..=2)
                    .map(|value| (value, tx.set(value)))
                    .collect::<Vec<_>>()
            };
            let (sent, found) = match first {
                First::Producer => {
                    let reader = thread::spawn(move || rx.close().copied());
                    let sent = writer();
                    (sent, reader.join().expect("reader"))
                }
                First::Consumer => {
                    let writer = thread::spawn(writer);
                    let found = rx.close().copied();
                    (writer.join().expect("writer"), found)
                }
            };
            let accepted: Vec<u64> = sent
                .iter()
                .filter(|(_, result)| result.is_ok())
                .map(|(value, _)| *value)
                .collect();
            for (value, result) in &sent {
                if let Err(Closed(back)) = result {
                    assert_eq!(back, value, "a refused set got another value back");
                }
            }
            assert!(
                accepted.iter().copied().eq(1..=accepted.len() as u64),
                "a set was refused before one accepted: {sent:?}"
            );
            assert_eq!(found, accepted.last().copied(), "sent {sent:?}");
        });
    }
    reached::assert_all(&[Branch::SetRefusedClosed, Branch::CloseFoundUnread]);
}
