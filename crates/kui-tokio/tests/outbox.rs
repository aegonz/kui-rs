//! The outbox's behaviour on one thread (k-design §6, R2, R6, R13): a
//! queue's refusals and what they give back, its spare and retry, its
//! payload reuse, its pause, close and end, and the consumer's waker; a
//! newest slot's overwrite, its latest read, its close and its end. The
//! races are the loom models' (`tests/loom_outbox.rs`).

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use kui_tokio::outbox::{self, Closed, Rejected};

/// A waker that counts its wakes.
#[derive(Default)]
struct Count(AtomicUsize);

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn counting() -> (Arc<Count>, Waker) {
    let count = Arc::new(Count::default());
    (Arc::clone(&count), Waker::from(count))
}

fn wakes(count: &Count) -> usize {
    count.0.load(Ordering::SeqCst)
}

#[test]
fn a_queue_rounds_its_capacity_up_to_a_power_of_two_of_at_least_two() {
    for (asked, capacity) in [(0, 2), (1, 2), (2, 2), (3, 4), (5, 8), (64, 64)] {
        let (tx, rx) = outbox::queue::<u8>(asked);
        assert_eq!(
            (tx.capacity(), rx.capacity()),
            (capacity, capacity),
            "asked {asked}"
        );
    }
}

#[test]
fn a_full_queue_refuses_at_once_gives_the_item_back_and_counts_it() {
    let (mut tx, mut rx) = outbox::queue::<u32>(2);
    assert_eq!(tx.try_send(1), Ok(()));
    assert_eq!(tx.try_send(2), Ok(()));
    assert_eq!(tx.try_send(3), Err(Rejected::Full(3)));
    assert_eq!(tx.rejected(), 1);
    assert_eq!(rx.try_recv(), Some(1));
    assert_eq!(tx.try_send(3), Ok(()));
    assert_eq!(rx.try_recv(), Some(2));
    assert_eq!(rx.try_recv(), Some(3));
    assert_eq!(rx.try_recv(), None);
}

#[test]
fn a_paused_queue_refuses_until_it_resumes() {
    let (mut tx, mut rx) = outbox::queue::<u32>(4);
    rx.pause();
    assert!(rx.is_paused());
    assert_eq!(tx.try_send(1), Err(Rejected::Paused(1)));
    rx.resume();
    assert!(!rx.is_paused());
    assert_eq!(tx.try_send(1), Ok(()));
    assert_eq!(rx.try_recv(), Some(1));
    assert_eq!(tx.rejected(), 1);
}

#[test]
fn a_pause_drain_hands_over_what_came_before_it_in_order() {
    let (mut tx, mut rx) = outbox::queue::<u32>(4);
    for item in 1..=3 {
        assert_eq!(tx.try_send(item), Ok(()));
    }
    rx.pause();
    assert_eq!(tx.try_send(4), Err(Rejected::Paused(4)));
    let mut drained = Vec::new();
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(
        rx.poll_drain_paused(&mut cx, |item| drained.push(item)),
        Poll::Ready(3)
    );
    assert_eq!(drained, [1, 2, 3]);
    assert_eq!(rx.try_recv(), None);
    // A second pause keeps the first watermark: nothing more to hand over.
    rx.pause();
    assert_eq!(
        rx.poll_drain_paused(&mut cx, |_| unreachable!()),
        Poll::Ready(0)
    );
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "drain_paused on a queue that is not paused")]
fn a_pause_drain_on_an_open_queue_panics_in_debug() {
    let (_tx, mut rx) = outbox::queue::<u32>(2);
    let mut cx = Context::from_waker(Waker::noop());
    let _ = rx.poll_drain_paused(&mut cx, |_| {});
}

#[test]
fn a_closed_queue_refuses_every_send_as_closed_never_full() {
    let (mut tx, mut rx) = outbox::queue::<u32>(2);
    assert_eq!(tx.try_send(1), Ok(()));
    assert_eq!(tx.try_send(2), Ok(()));
    rx.close();
    assert!(rx.is_closed() && tx.is_closed());
    // The ring is full, and still the refusal is the close's.
    assert_eq!(tx.try_send(3), Err(Rejected::Closed(3)));
    assert_eq!(tx.try_send_with(|_| {}), Err(Rejected::Closed(())));
    // The close hands over what it accepted, once, then nothing.
    assert_eq!(rx.try_recv(), Some(1));
    assert_eq!(rx.try_recv(), Some(2));
    assert_eq!(rx.try_recv(), None);
    assert_eq!(tx.try_send(4), Err(Rejected::Closed(4)));
}

/// R13.10: the smallest queue, closed, then two sends: both `Closed`,
/// never `Full`.
#[test]
fn the_smallest_closed_queue_refuses_two_sends_as_closed() {
    let (mut tx, mut rx) = outbox::queue::<u32>(1);
    rx.close();
    assert_eq!(tx.try_send(1), Err(Rejected::Closed(1)));
    assert_eq!(tx.try_send(2), Err(Rejected::Closed(2)));
    assert_eq!(rx.try_recv(), None);
}

#[test]
fn the_consumers_drop_closes_the_queue_and_drops_its_items_there() {
    let item = Arc::new(());
    let (mut tx, rx) = outbox::queue::<Arc<()>>(2);
    assert!(tx.try_send(Arc::clone(&item)).is_ok());
    drop(rx);
    assert_eq!(
        Arc::strong_count(&item),
        1,
        "the consumer's drop dropped the item"
    );
    let refused = tx.try_send(Arc::clone(&item));
    assert!(matches!(refused, Err(Rejected::Closed(_))));
}

#[test]
fn a_refused_fill_stays_the_spare_and_retry_sends_it_unchanged() {
    let (mut tx, mut rx) = outbox::queue::<Vec<u32>>(2);
    assert_eq!(tx.try_send_with(|v| v.push(1)), Ok(()));
    assert_eq!(tx.try_send_with(|v| v.push(2)), Ok(()));
    let mut fills = 0;
    assert_eq!(
        tx.try_send_with(|v| {
            fills += 1;
            v.clear();
            v.extend([3, 3]);
        }),
        Err(Rejected::Full(()))
    );
    assert_eq!(tx.retry(), Err(Rejected::Full(())));
    assert_eq!(rx.try_recv(), Some(vec![1]));
    assert_eq!(tx.retry(), Ok(()));
    assert_eq!(
        fills, 1,
        "retry sends the kept item without filling it again"
    );
    // Nothing refused now: retry sends nothing.
    assert_eq!(tx.retry(), Ok(()));
    assert_eq!(rx.try_recv(), Some(vec![2]));
    assert_eq!(rx.try_recv(), Some(vec![3, 3]));
    assert_eq!(rx.try_recv(), None);
    assert_eq!(tx.rejected(), 2);
}

/// A fill that panics after a refusal has used up the refused item: a
/// retry then sends nothing (not the empty spare, which would publish a
/// slot with no item).
#[test]
fn a_fill_that_panics_after_a_refusal_leaves_nothing_to_retry() {
    let (mut tx, mut rx) = outbox::queue::<u32>(2);
    assert_eq!(tx.try_send(1), Ok(()));
    assert_eq!(tx.try_send(2), Ok(()));
    assert_eq!(tx.try_send_with(|item| *item = 3), Err(Rejected::Full(())));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = tx.try_send_with(|_| panic!("a fill that panics"));
    }));
    assert!(panicked.is_err());
    assert_eq!(rx.try_recv(), Some(1));
    assert_eq!(tx.retry(), Ok(()));
    assert_eq!(rx.try_recv(), Some(2));
    assert_eq!(rx.try_recv(), None, "a retry sent the empty spare");
}

/// A capacity whose round-up would wrap panics in every build, not only
/// where overflow checks are on; so does one past the largest, 2^60.
#[test]
#[should_panic(expected = "a queue of")]
fn a_capacity_that_wraps_panics() {
    let _ = outbox::queue::<u8>(usize::MAX);
}

#[test]
#[should_panic(expected = "a queue of")]
fn a_capacity_past_the_largest_panics() {
    let _ = outbox::queue::<u8>((1 << 60) + 1);
}

/// Two producer threads, 20,000 items each, through a queue of 64: each
/// producer's items arrive in its own order, every one once, and the
/// receive ends once both have dropped.
#[test]
fn two_producers_each_arrive_in_their_own_order() {
    const EACH: u32 = 20_000;
    let (tx, mut rx) = outbox::queue::<(usize, u32)>(64);
    let producers: Vec<_> = (0..2)
        .map(|producer| {
            let mut tx = tx.clone();
            std::thread::spawn(move || {
                for n in 0..EACH {
                    let mut item = (producer, n);
                    loop {
                        match tx.try_send(item) {
                            Ok(()) => break,
                            Err(Rejected::Full(back)) => {
                                item = back;
                                std::thread::yield_now();
                            }
                            Err(other) => panic!("refused as {other:?} by an open queue"),
                        }
                    }
                }
            })
        })
        .collect();
    drop(tx);
    let mut next = [0_u32; 2];
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        match rx.poll_recv(&mut cx) {
            Poll::Ready(Some((producer, n))) => {
                assert_eq!(n, next[producer], "producer {producer} out of order");
                next[producer] += 1;
            }
            Poll::Ready(None) => break,
            Poll::Pending => std::thread::yield_now(),
        }
    }
    for producer in producers {
        producer.join().expect("a producer");
    }
    assert_eq!(next, [EACH, EACH]);
}

/// A consumer's close drops the waker it armed at once, on its own thread,
/// in both modes; and a closed newest reader is not woken by the writer's
/// drop.
#[test]
fn a_close_drops_the_armed_waker_and_hears_no_more_wakes() {
    let (tx, mut rx) = outbox::queue::<u32>(2);
    let (count, waker) = counting();
    let mut cx = Context::from_waker(&waker);
    assert_eq!(rx.poll_recv(&mut cx), Poll::Pending);
    assert!(Arc::strong_count(&count) > 2, "the arm stored no waker");
    rx.close();
    assert_eq!(
        Arc::strong_count(&count),
        2,
        "a closed queue kept the waker"
    );
    drop(tx);
    assert_eq!(wakes(&count), 0);

    let (writer, mut reader) = outbox::newest(0_u32);
    let (count, waker) = counting();
    let mut cx = Context::from_waker(&waker);
    assert!(reader.poll_changed(&mut cx).is_pending());
    assert!(Arc::strong_count(&count) > 2, "the arm stored no waker");
    assert_eq!(reader.close(), None);
    assert_eq!(
        Arc::strong_count(&count),
        2,
        "a closed reader kept the waker"
    );
    drop(writer);
    assert_eq!(wakes(&count), 0, "the writer's drop woke a closed reader");
}

#[test]
fn a_receive_in_place_leaves_the_payload_for_the_next_lap_to_fill() {
    let (mut tx, mut rx) = outbox::queue::<Vec<u8>>(2);
    let mut cx = Context::from_waker(Waker::noop());
    let mut ptrs = Vec::new();
    for lap in 0..4_u8 {
        assert_eq!(
            tx.try_send_with(|v| {
                v.clear();
                v.extend(std::iter::repeat_n(lap, 64));
            }),
            Ok(())
        );
        let seen = rx.poll_recv_with(&mut cx, |v| (v[0], v.len(), v.as_ptr() as usize));
        let Poll::Ready(Some((first, len, ptr))) = seen else {
            panic!("lap {lap}: {seen:?}");
        };
        assert_eq!((first, len), (lap, 64));
        ptrs.push(ptr);
    }
    // A send gets back the payload its slot held, the next fill's: with two
    // slots, three buffers rotate, so lap 3 fills lap 0's.
    assert_eq!(ptrs[3], ptrs[0], "the buffer was not reused: {ptrs:x?}");
}

#[test]
fn a_clone_owns_no_spare_and_the_last_drop_ends_the_receive() {
    let (mut tx, mut rx) = outbox::queue::<u32>(4);
    let mut other = tx.clone();
    assert_eq!(other.retry(), Ok(()));
    assert_eq!(tx.try_send(1), Ok(()));
    assert_eq!(other.try_send(2), Ok(()));
    let (count, waker) = counting();
    let mut cx = Context::from_waker(&waker);
    assert_eq!(rx.poll_recv(&mut cx), Poll::Ready(Some(1)));
    assert_eq!(rx.poll_recv(&mut cx), Poll::Ready(Some(2)));
    assert_eq!(rx.poll_recv(&mut cx), Poll::Pending);
    drop(tx);
    assert_eq!(wakes(&count), 0, "a drop that leaves a sender wakes nobody");
    assert_eq!(rx.poll_recv(&mut cx), Poll::Pending);
    drop(other);
    assert_eq!(
        wakes(&count),
        1,
        "the last sender's drop wakes the consumer"
    );
    assert_eq!(rx.poll_recv(&mut cx), Poll::Ready(None));
}

#[test]
fn a_parked_consumer_hears_one_wake_for_a_burst_of_sends() {
    let (mut tx, mut rx) = outbox::queue::<u32>(8);
    let (count, waker) = counting();
    let mut cx = Context::from_waker(&waker);
    assert_eq!(rx.poll_recv(&mut cx), Poll::Pending);
    for item in 0..5 {
        assert_eq!(tx.try_send(item), Ok(()));
    }
    assert_eq!(wakes(&count), 1);
    for item in 0..5 {
        assert_eq!(rx.poll_recv(&mut cx), Poll::Ready(Some(item)));
    }
    assert_eq!(rx.poll_recv(&mut cx), Poll::Pending);
    assert_eq!(tx.try_send(9), Ok(()));
    assert_eq!(wakes(&count), 2, "the next park hears the next send");
}

/// A consumer polled with a new waker (a task moved, or a `select!` arm)
/// is woken through the new one only.
#[test]
fn a_changed_waker_replaces_the_stored_one() {
    let (mut tx, mut rx) = outbox::queue::<u32>(2);
    let (old, old_waker) = counting();
    let (new, new_waker) = counting();
    assert_eq!(
        rx.poll_recv(&mut Context::from_waker(&old_waker)),
        Poll::Pending
    );
    assert_eq!(
        rx.poll_recv(&mut Context::from_waker(&new_waker)),
        Poll::Pending
    );
    assert_eq!(tx.try_send(1), Ok(()));
    assert_eq!((wakes(&old), wakes(&new)), (0, 1));
}

/// A receive future dropped while it waits takes nothing: the next one
/// gets the item.
#[test]
fn a_dropped_receive_loses_no_item() {
    let (mut tx, mut rx) = outbox::queue::<u32>(2);
    let mut cx = Context::from_waker(Waker::noop());
    {
        let recv = pin!(rx.recv());
        assert_eq!(recv.poll(&mut cx), Poll::Pending);
    }
    assert_eq!(tx.try_send(5), Ok(()));
    let recv = pin!(rx.recv());
    assert_eq!(recv.poll(&mut cx), Poll::Ready(Some(5)));
}

#[test]
fn a_rejection_names_its_cause_and_gives_its_item_back() {
    assert_eq!(Rejected::Full(1).into_inner(), 1);
    assert_eq!(Rejected::Paused(2).into_inner(), 2);
    assert_eq!(Rejected::Closed(3).into_inner(), 3);
    assert_eq!(Rejected::Full(()).to_string(), "the queue is full");
    assert_eq!(Closed(()).to_string(), "the task's end has closed");
}

#[test]
fn a_newest_read_gets_the_newest_value_and_counts_the_overwritten() {
    let (mut tx, mut rx) = outbox::newest::<u32>(0);
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(rx.poll_changed(&mut cx), Poll::Pending);
    for value in 1..=3 {
        assert_eq!(tx.set(value), Ok(()));
    }
    assert_eq!(tx.overwritten(), 2);
    assert_eq!(rx.poll_changed(&mut cx), Poll::Ready(Some(&mut 3)));
    assert_eq!(rx.poll_changed(&mut cx), Poll::Pending);
    assert_eq!(*rx.current(), 3);
}

#[test]
fn take_latest_is_the_fresh_value_if_one_waits_else_the_last_read() {
    let (mut tx, mut rx) = outbox::newest::<u32>(7);
    assert_eq!(*rx.take_latest(), 7);
    assert_eq!(tx.set(8), Ok(()));
    assert_eq!(*rx.take_latest(), 8);
    assert_eq!(*rx.take_latest(), 8);
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(
        rx.poll_changed(&mut cx),
        Poll::Pending,
        "take_latest took the fresh value"
    );
}

#[test]
fn a_newest_set_fills_the_back_slot_in_place() {
    let (mut tx, mut rx) = outbox::newest::<Vec<u8>>(Vec::new());
    let mut cx = Context::from_waker(Waker::noop());
    let mut ptrs = Vec::new();
    for round in 0..4_u8 {
        assert_eq!(
            tx.set_with(|v| {
                v.clear();
                v.extend(std::iter::repeat_n(round, 32));
            }),
            Ok(())
        );
        let Poll::Ready(Some(v)) = rx.poll_changed(&mut cx) else {
            panic!("round {round}: nothing fresh");
        };
        assert_eq!((v[0], v.len()), (round, 32));
        ptrs.push(v.as_ptr() as usize);
    }
    // Three slots rotate: round 3 refills the buffer round 0 filled.
    assert_eq!(ptrs[3], ptrs[0], "the buffer was not reused: {ptrs:x?}");
}

#[test]
fn a_set_after_the_readers_end_is_refused_with_its_value() {
    let (mut tx, rx) = outbox::newest::<u32>(0);
    drop(rx);
    assert!(tx.is_closed());
    assert_eq!(tx.set(4), Err(Closed(4)));
    assert_eq!(tx.set_with(|v| *v = 5), Err(Closed(())));
}

#[test]
fn the_readers_close_returns_the_unread_value() {
    let (mut tx, mut rx) = outbox::newest::<u32>(0);
    assert_eq!(tx.set(1), Ok(()));
    assert_eq!(rx.close(), Some(&mut 1));
    assert!(rx.is_closed());
    assert_eq!(rx.close(), None, "a second close finds nothing");
    assert_eq!(tx.set(2), Err(Closed(2)));
}

#[test]
fn a_newest_read_ends_once_the_writer_has_dropped_and_its_last_value_was_read() {
    let (count, waker) = counting();
    let mut cx = Context::from_waker(&waker);
    let (mut tx, mut rx) = outbox::newest::<u32>(0);
    assert_eq!(rx.poll_changed(&mut cx), Poll::Pending);
    assert_eq!(tx.set(1), Ok(()));
    drop(tx);
    assert_eq!(
        wakes(&count),
        1,
        "the set woke the reader; the drop found it woken"
    );
    assert_eq!(rx.poll_changed(&mut cx), Poll::Ready(Some(&mut 1)));
    assert_eq!(rx.poll_changed(&mut cx), Poll::Ready(None));
    let (tx, mut rx) = outbox::newest::<u32>(0);
    assert_eq!(rx.poll_changed(&mut cx), Poll::Pending);
    drop(tx);
    assert_eq!(wakes(&count), 2, "the writer's drop wakes a parked reader");
    assert_eq!(rx.poll_changed(&mut cx), Poll::Ready(None));
}

#[test]
fn a_dropped_change_wait_loses_no_value() {
    let (mut tx, mut rx) = outbox::newest::<u32>(0);
    let mut cx = Context::from_waker(Waker::noop());
    {
        let changed = pin!(rx.changed());
        assert_eq!(changed.poll(&mut cx), Poll::Pending);
    }
    assert_eq!(tx.set(6), Ok(()));
    let changed = pin!(rx.changed());
    assert_eq!(changed.poll(&mut cx), Poll::Ready(Some(&mut 6)));
}
