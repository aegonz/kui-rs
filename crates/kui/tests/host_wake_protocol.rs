//! H01 cut 1 (HOST-01): the wake-only host command protocol.
#![cfg(feature = "testing")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use kui::event::wake_queue::{
    HostClosed, HostReceiver, HostSendError, HostSender, HostWaker, host_channel,
};

/// A fake `EventLoopProxy`: counts undelivered wakes and can be closed.
#[derive(Default)]
struct FakeProxy {
    pending: Mutex<usize>,
    delivered: Condvar,
    sent: AtomicUsize,
    closed: AtomicBool,
}

impl HostWaker for FakeProxy {
    fn wake(&self) -> Result<(), HostClosed> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(HostClosed);
        }
        self.sent.fetch_add(1, Ordering::SeqCst);
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.delivered.notify_all();
        Ok(())
    }
}

impl FakeProxy {
    /// The host takes one undelivered wake, as winit's `user_event` does.
    fn take_wake(&self) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if *pending == 0 {
            return false;
        }
        *pending -= 1;
        true
    }

    /// Park until a wake arrives, or give up after `timeout`.
    fn wait_wake(&self, timeout: Duration) -> bool {
        let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut pending, _) = self
            .delivered
            .wait_timeout_while(pending, timeout, |count| *count == 0)
            .unwrap_or_else(PoisonError::into_inner);
        if *pending == 0 {
            return false;
        }
        *pending -= 1;
        true
    }

    fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }
}

fn channel(capacity: usize) -> (Arc<FakeProxy>, HostSender<u32>, HostReceiver<u32>) {
    let proxy = Arc::new(FakeProxy::default());
    let waker: Arc<dyn HostWaker> = proxy.clone();
    let (tx, rx) = host_channel(capacity, waker);
    (proxy, tx, rx)
}

fn drain(rx: &mut HostReceiver<u32>, out: &mut Vec<u32>) {
    while let Some(command) = rx.try_next() {
        out.push(command);
    }
}

/// One `user_event`: re-arm the latch, then drain.
fn host_turn(rx: &mut HostReceiver<u32>, out: &mut Vec<u32>) {
    rx.begin_drain();
    drain(rx, out);
}

/// Run the host until it would park: take and handle every pending wake.
fn run_until_park(proxy: &FakeProxy, rx: &mut HostReceiver<u32>, out: &mut Vec<u32>) {
    while proxy.take_wake() {
        host_turn(rx, out);
    }
}

#[test]
fn a_send_to_a_parked_host_wakes_it_once() {
    let (proxy, tx, mut rx) = channel(16);
    tx.send(1).expect("admitted");
    tx.send(2).expect("admitted");
    tx.send(3).expect("admitted");
    assert_eq!(proxy.sent(), 1, "sends coalesce into one pending wake");
    let mut out = Vec::new();
    run_until_park(&proxy, &mut rx, &mut out);
    assert_eq!(out, [1, 2, 3]);
    tx.send(4).expect("admitted");
    assert_eq!(proxy.sent(), 2, "a send after the drain wakes again");
    run_until_park(&proxy, &mut rx, &mut out);
    assert_eq!(out, [1, 2, 3, 4]);
    assert!(rx.try_next().is_none());
}

/// A waker that is the host: it handles its wake at once, on the sender's
/// thread, as a host that wins every race would.
#[derive(Default)]
struct DrainOnWake {
    rx: Mutex<Option<HostReceiver<u32>>>,
    seen: Mutex<Vec<u32>>,
}

impl HostWaker for DrainOnWake {
    fn wake(&self) -> Result<(), HostClosed> {
        let mut rx = self.rx.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(rx) = rx.as_mut() {
            let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            host_turn(rx, &mut seen);
        }
        Ok(())
    }
}

/// `send` must enqueue before it wakes. In the other order the host can
/// handle the wake, re-arm and drain an empty queue before the command
/// lands, and then nothing wakes it for that command.
#[test]
fn a_send_enqueues_before_it_wakes() {
    let host = Arc::new(DrainOnWake::default());
    let waker: Arc<dyn HostWaker> = host.clone();
    let (tx, rx) = host_channel::<u32>(4, waker);
    *host.rx.lock().unwrap_or_else(PoisonError::into_inner) = Some(rx);
    tx.send(7).expect("admitted");
    assert_eq!(
        *host.seen.lock().unwrap_or_else(PoisonError::into_inner),
        [7],
        "the host's turn for this send's wake found the command"
    );
}

#[test]
fn an_about_to_wait_drain_keeps_the_pending_wake() {
    let (proxy, tx, mut rx) = channel(16);
    tx.send(1).expect("admitted");
    let mut out = Vec::new();
    // about_to_wait drains without re-arming.
    drain(&mut rx, &mut out);
    tx.send(2).expect("admitted");
    assert_eq!(proxy.sent(), 1, "the first wake is still pending");
    run_until_park(&proxy, &mut rx, &mut out);
    assert_eq!(out, [1, 2]);
    assert!(
        rx.try_next().is_none(),
        "the host parks with an empty queue"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Rearm,
    Drain,
    Enqueue,
    Wake,
}

/// Every interleaving of two ordered host steps with two ordered sender steps.
fn interleavings(host: [Step; 2]) -> Vec<[Step; 4]> {
    let mut orders = Vec::new();
    for first in 0..4 {
        for second in (first + 1)..4 {
            let mut order = [Step::Enqueue; 4];
            order[first] = host[0];
            order[second] = host[1];
            let mut sender = [Step::Enqueue, Step::Wake].into_iter();
            for (slot, step) in order.iter_mut().enumerate() {
                if slot != first && slot != second {
                    *step = sender.next().expect("two sender steps");
                }
            }
            orders.push(order);
        }
    }
    orders
}

/// Replay one interleaving while the host handles the wake for command 0.
///
/// Returns the drained commands and whether a command was left queued when
/// the host parked.
fn replay(order: [Step; 4]) -> (Vec<u32>, bool) {
    let (proxy, tx, mut rx) = channel(16);
    tx.send(0).expect("admitted");
    assert!(proxy.take_wake());
    let mut out = Vec::new();
    for step in order {
        match step {
            Step::Rearm => rx.begin_drain(),
            Step::Drain => drain(&mut rx, &mut out),
            Step::Enqueue => tx.enqueue(1).expect("admitted"),
            Step::Wake => tx.wake().expect("host alive"),
        }
    }
    run_until_park(&proxy, &mut rx, &mut out);
    let stranded = rx.try_next().is_some();
    (out, stranded)
}

#[test]
fn no_interleaving_of_rearm_drain_and_send_strands_a_command() {
    let orders = interleavings([Step::Rearm, Step::Drain]);
    assert_eq!(orders.len(), 6);
    for order in orders {
        let (out, stranded) = replay(order);
        assert_eq!(out, [0, 1], "{order:?}: every command drains exactly once");
        assert!(
            !stranded,
            "{order:?}: the host parked with a queued command"
        );
    }
}

#[test]
fn draining_before_rearming_would_strand_a_command() {
    let stranded = interleavings([Step::Drain, Step::Rearm])
        .into_iter()
        .filter(|order| replay(*order).1)
        .count();
    assert!(
        stranded > 0,
        "the gate must be able to fail: drain-then-rearm loses a wake"
    );
}

#[test]
fn concurrent_senders_never_strand_a_command() {
    const SENDERS: u32 = 4;
    const PER_SENDER: u32 = 5_000;
    let total = (SENDERS * PER_SENDER) as usize;
    let (proxy, tx, mut rx) = channel(total);
    let senders: Vec<_> = (0..SENDERS)
        .map(|sender| {
            let tx = tx.clone();
            thread::spawn(move || {
                for n in 0..PER_SENDER {
                    tx.send(sender * PER_SENDER + n).expect("admitted");
                }
            })
        })
        .collect();
    let mut out = Vec::with_capacity(total);
    while out.len() < total {
        assert!(
            proxy.wait_wake(Duration::from_secs(2)),
            "the host parked with {} of {total} commands drained and no wake pending",
            out.len()
        );
        host_turn(&mut rx, &mut out);
    }
    for sender in senders {
        sender.join().expect("sender finished");
    }
    for sender in 0..SENDERS {
        let range = sender * PER_SENDER..(sender + 1) * PER_SENDER;
        let own: Vec<u32> = out.iter().copied().filter(|n| range.contains(n)).collect();
        assert!(
            own.windows(2).all(|pair| pair[0] < pair[1]),
            "sender {sender} kept FIFO order"
        );
        assert_eq!(own.len(), PER_SENDER as usize);
    }
}

#[test]
fn a_host_that_dropped_its_receiver_refuses_admission() {
    let (_proxy, tx, rx) = channel(16);
    drop(rx);
    assert_eq!(tx.send(1), Err(HostSendError::Closed));
}

/// The host exits with a wake still pending, so the latch holds later sends
/// back from the closed proxy and they are admitted. Dropping the receiver
/// drops every admitted command, and with it the reply sender a caller
/// awaits: the caller learns at once that no reply will come.
#[test]
fn a_dropped_receiver_drops_the_commands_it_admitted() {
    let proxy = Arc::new(FakeProxy::default());
    let waker: Arc<dyn HostWaker> = proxy.clone();
    let (tx, rx) = host_channel::<mpsc::Sender<()>>(16, waker);
    let (reply_tx, reply_rx) = mpsc::channel();
    tx.send(reply_tx.clone()).expect("admitted");
    proxy.closed.store(true, Ordering::SeqCst);
    tx.send(reply_tx)
        .expect("admitted behind the pending wake, which never reaches the closed proxy");
    drop(rx);
    assert_eq!(
        reply_rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected),
        "every reply sender went with the receiver"
    );
    let (late_tx, _late_rx) = mpsc::channel();
    assert_eq!(tx.send(late_tx), Err(HostSendError::Closed));
}

/// Send `token` again, whether it was admitted or the queue was full, until
/// the channel refuses it.
fn send_until_refused(tx: &HostSender<Arc<()>>, token: &Arc<()>) {
    while tx.enqueue(Arc::clone(token)) != Err(HostSendError::Closed) {}
}

/// The receiver's drop closes and empties the queue under its lock, and a
/// send decides admission under the same lock: a send that races the drop
/// is either dropped with the queue or refused, and none is left queued
/// after it.
#[test]
fn no_send_that_races_the_receivers_drop_stays_queued() {
    const ROUNDS: usize = 200;
    const SENDERS: usize = 4;
    for round in 0..ROUNDS {
        let waker: Arc<dyn HostWaker> = Arc::new(FakeProxy::default());
        let (tx, rx) = host_channel::<Arc<()>>(8, waker);
        let token = Arc::new(());
        let senders: Vec<_> = (0..SENDERS)
            .map(|_| {
                let (tx, token) = (tx.clone(), Arc::clone(&token));
                thread::spawn(move || send_until_refused(&tx, &token))
            })
            .collect();
        // Drop the receiver once the senders are admitting.
        while Arc::strong_count(&token) <= SENDERS + 1 {
            thread::yield_now();
        }
        drop(rx);
        for sender in senders {
            sender.join().expect("sender finished");
        }
        // `tx` keeps the queue alive, so a command left in it still counts.
        assert_eq!(
            Arc::strong_count(&token),
            1,
            "round {round}: a command was admitted after the receiver's drop emptied the queue"
        );
        drop(tx);
    }
}

/// With no wake pending when the event loop closes, every send reaches the
/// waker and learns of it. A send that finds a wake still pending does not
/// (the latch holds it back from the waker) and is admitted: see the
/// `wake_queue` module doc.
#[test]
fn a_closed_event_loop_with_no_pending_wake_is_reported_on_every_send() {
    let (proxy, tx, _rx) = channel(16);
    proxy.closed.store(true, Ordering::SeqCst);
    assert_eq!(tx.send(1), Err(HostSendError::Closed));
    assert_eq!(
        tx.send(2),
        Err(HostSendError::Closed),
        "the latch re-arms after a failed wake"
    );
}

#[test]
fn a_full_queue_refuses_without_a_second_wake() {
    let (proxy, tx, _rx) = channel(1);
    tx.send(1).expect("admitted");
    assert_eq!(tx.send(2), Err(HostSendError::Full));
    assert_eq!(proxy.sent(), 1);
}
