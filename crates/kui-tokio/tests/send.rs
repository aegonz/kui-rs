//! A task's sends into a window inbox (k-design §6 B4, R5): a small inbox
//! takes a long stream in order with nothing dropped, a producer that sends
//! flat out yields its worker, and each send form keeps its cancel contract.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use kui_core::cells::Changes;
use kui_core::inbox::{Budget, Closed, Inbox, Never, TryPushError};
use kui_tokio::Sender;

mod timing;

const EVENTS: u32 = 10_000;

fn one_worker() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a one-worker runtime")
}

/// B4: an inbox of 4 takes 10,000 events from one task, all applied, in
/// order, none dropped, while this thread drains it as a window's frames
/// would.
#[test]
fn a_small_inbox_takes_a_long_stream_in_order() {
    let runtime = one_worker();
    let changes = Changes::new(64, || {});
    let (mut inbox, tx) = Inbox::new(&changes, 4, Never);
    let mut sender = Sender::new(tx);
    let producer = runtime.spawn(async move {
        for event in 0..EVENTS {
            sender.send(event).await.expect("the inbox is open");
        }
    });
    let mut got = Vec::with_capacity(EVENTS as usize);
    // Up to a minute of the test's own counted time (`timing`): a stop of
    // the test run (a timing check's freeze) counts little of it (F-996).
    let mut running = timing::Running::new();
    while got.len() < EVENTS as usize {
        assert!(
            running.poll() < timing::MUST_COME,
            "stalled at {}",
            got.len()
        );
        inbox.drain(Budget::UNLIMITED, |event| got.push(*event));
        std::thread::sleep(Duration::from_micros(50));
    }
    runtime.block_on(producer).expect("the producer finished");
    assert!(got.iter().copied().eq(0..EVENTS), "out of order or dropped");
}

/// Counts a heartbeat task's ticks while a producer sends `EVENTS` events
/// into an inbox that never fills, on one worker. `yielding` sends with
/// [`Sender::send`]; otherwise with the inbox's `try_push`, which never
/// yields (the control).
fn heartbeat_ticks_during_a_flat_out_producer(yielding: bool) -> usize {
    let runtime = one_worker();
    let changes = Changes::new(64, || {});
    let (_inbox, tx) = Inbox::new(&changes, EVENTS as usize, Never);
    let ticks = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let heartbeat = {
        let (ticks, stop, started) = (Arc::clone(&ticks), Arc::clone(&stop), Arc::clone(&started));
        runtime.spawn(async move {
            started.store(true, Ordering::SeqCst);
            while !stop.load(Ordering::SeqCst) {
                ticks.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        })
    };
    while !started.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }
    let during = runtime.block_on({
        let ticks = Arc::clone(&ticks);
        let stop = Arc::clone(&stop);
        let mut sender = Sender::new(tx);
        async move {
            // On the worker, beside the heartbeat.
            tokio::spawn(async move {
                let before = ticks.load(Ordering::SeqCst);
                for event in 0..EVENTS {
                    if yielding {
                        sender.send(event).await.expect("the inbox is open");
                    } else {
                        sender.try_send(event).expect("the inbox has room");
                    }
                }
                let during = ticks.load(Ordering::SeqCst) - before;
                stop.store(true, Ordering::SeqCst);
                during
            })
            .await
            .expect("the producer finished")
        }
    });
    runtime.block_on(heartbeat).expect("the heartbeat stopped");
    during
}

/// B4: a producer that sends flat out never holds its worker: each send
/// spends the task's tokio budget, so the heartbeat beside it keeps
/// ticking. The control sends with `try_push`, which spends no budget: the
/// heartbeat does not tick while it runs, so the count is a reading.
#[test]
fn a_flat_out_sender_yields_its_worker() {
    let yielding = heartbeat_ticks_during_a_flat_out_producer(true);
    let control = heartbeat_ticks_during_a_flat_out_producer(false);
    assert_eq!(
        control, 0,
        "control: a producer that never yields lets nothing run"
    );
    assert!(
        yielding >= 10,
        "the heartbeat ticked {yielding} times during 10,000 sends"
    );
}

#[test]
fn a_send_into_a_closed_inbox_gets_its_event_back() {
    let changes = Changes::new(8, || {});
    let (inbox, tx) = Inbox::<u32>::new(&changes, 2, Never);
    let mut sender = Sender::new(tx);
    drop(inbox);
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(
        pin!(sender.send(5)).poll(&mut cx),
        Poll::Ready(Err(Closed(5)))
    );
    assert!(matches!(sender.try_send(6), Err(TryPushError::Closed(6))));
    assert_eq!(
        pin!(sender.ready()).poll(&mut cx),
        Poll::Ready(Err(Closed(())))
    );
}

/// `send` is not cancel-safe: dropped while it waits for space, its event
/// drops with it.
#[test]
fn a_dropped_send_drops_its_event() {
    let changes = Changes::new(8, || {});
    let (mut inbox, tx) = Inbox::<Option<Arc<()>>>::new(&changes, 1, Never);
    let mut sender = Sender::new(tx);
    assert!(sender.try_send(None).is_ok());
    let event = Arc::new(());
    let mut cx = Context::from_waker(Waker::noop());
    {
        let send = pin!(sender.send(Some(Arc::clone(&event))));
        assert_eq!(send.poll(&mut cx), Poll::Pending);
    }
    assert_eq!(
        Arc::strong_count(&event),
        1,
        "the dropped send dropped its event"
    );
    let drained = inbox.drain(Budget::UNLIMITED, |_| {});
    assert_eq!(drained.applied, 1);
}

/// `send_with` is cancel-safe: dropped while it waits, its filled event
/// stays the sender's, and `retry` pushes it unchanged.
#[test]
fn a_dropped_send_with_keeps_its_event_for_retry() {
    let changes = Changes::new(8, || {});
    let (mut inbox, tx) = Inbox::<u32>::new(&changes, 1, Never);
    let mut sender = Sender::new(tx);
    assert_eq!(
        sender.retry(),
        Ok(()),
        "nothing refused: retry pushes nothing"
    );
    assert!(sender.try_send(1).is_ok());
    let mut cx = Context::from_waker(Waker::noop());
    {
        let send = pin!(sender.send_with(|event| *event = 2));
        assert_eq!(send.poll(&mut cx), Poll::Pending);
    }
    let mut got = Vec::new();
    inbox.drain(Budget::UNLIMITED, |event| got.push(*event));
    assert_eq!(sender.retry(), Ok(()));
    assert_eq!(sender.retry(), Ok(()), "a second retry pushes nothing");
    inbox.drain(Budget::UNLIMITED, |event| got.push(*event));
    assert_eq!(got, [1, 2]);
}

/// `send_with` on a full inbox waits, and the drain lets it push its
/// filled event; on an inbox that closes while it waits, it returns
/// `Closed`.
#[test]
fn a_send_with_waits_for_the_drain_and_sees_the_close() {
    let changes = Changes::new(8, || {});
    let (mut inbox, tx) = Inbox::<u32>::new(&changes, 1, Never);
    let mut sender = Sender::new(tx);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(sender.try_send(1).is_ok());
    let mut got = Vec::new();
    {
        let mut send = pin!(sender.send_with(|event| *event = 2));
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Pending);
        inbox.drain(Budget::UNLIMITED, |event| got.push(*event));
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Ok(())));
    }
    inbox.drain(Budget::UNLIMITED, |event| got.push(*event));
    assert_eq!(got, [1, 2]);
    assert!(sender.try_send(3).is_ok());
    let mut send = pin!(sender.send_with(|event| *event = 4));
    assert_eq!(send.as_mut().poll(&mut cx), Poll::Pending);
    drop(inbox);
    assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Err(Closed(()))));
}

/// A fill that panics after a refusal has used up the refused event: a
/// retry then pushes nothing, not a default in its place.
#[test]
fn a_fill_that_panics_after_a_refusal_leaves_nothing_to_retry() {
    let changes = Changes::new(8, || {});
    let (mut inbox, tx) = Inbox::<u32>::new(&changes, 1, Never);
    let mut sender = Sender::new(tx);
    assert!(sender.try_send(1).is_ok());
    assert_eq!(
        sender.try_send_with(|event| *event = 2),
        Err(TryPushError::Full(()))
    );
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = sender.try_send_with(|_| panic!("a fill that panics"));
    }));
    assert!(panicked.is_err());
    let mut got = Vec::new();
    inbox.drain(Budget::UNLIMITED, |event| got.push(*event));
    assert_eq!(sender.retry(), Ok(()));
    inbox.drain(Budget::UNLIMITED, |event| got.push(*event));
    assert_eq!(got, [1], "a retry pushed a default for the panicked fill");
}

/// `ready` waits for space without taking anything, and the drain wakes it.
#[test]
fn ready_waits_for_the_drain() {
    let changes = Changes::new(8, || {});
    let (mut inbox, tx) = Inbox::<u32>::new(&changes, 1, Never);
    let mut sender = Sender::new(tx);
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(pin!(sender.ready()).poll(&mut cx), Poll::Ready(Ok(())));
    assert!(sender.try_send(1).is_ok());
    let woken = Arc::new(AtomicUsize::new(0));
    let waker = Waker::from(Arc::new(Wakes(Arc::clone(&woken))));
    let mut cx = Context::from_waker(&waker);
    assert_eq!(sender.poll_ready(&mut cx), Poll::Pending);
    inbox.drain(Budget::UNLIMITED, |_| {});
    assert_eq!(
        woken.load(Ordering::SeqCst),
        1,
        "the drain woke the waiting sender"
    );
    assert_eq!(sender.poll_ready(&mut cx), Poll::Ready(Ok(())));
}

struct Wakes(Arc<AtomicUsize>);

impl std::task::Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
