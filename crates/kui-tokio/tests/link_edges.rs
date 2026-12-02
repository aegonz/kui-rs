//! MT-2: the supervisor's edges that need a protocol or a transport of
//! their own. A stream that floods items before its open still meets the
//! open timeout (the timer is polled when the read arm yields); a held
//! entry another sink refuses on `retry` waits on that sink; a cancel
//! taken during a read stops it at the next item (MT-D1 §3.2: the cancel
//! checked per item); a protocol that panics and stays broken leaves the
//! link Closed without aborting the process.

mod common;

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use common::{Msg, Req, Turn, Wire, lock, paused_runtime, spec};
use kui_core::cells::Changes;
use kui_core::inbox::{Budget, Inbox, Never, TryPushError};
use kui_tokio::link::{
    Connect, Delivery, Gen, Gone, Link, Open, Opening, Phase, Protocol, Rx, SinkId, State, Why,
};
use kui_tokio::{Scope, Sender};

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A stream that is always ready, with items no open accepts.
struct Beats;

impl futures_core::Stream for Beats {
    type Item = Result<u8, ()>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(Some(Ok(0)))
    }
}

/// Connects to [`Beats`] at once.
struct Flood;

impl Connect for Flood {
    type Request = ();
    type Item = u8;
    type Error = ();
    type Stream = Beats;
    type Opening = std::future::Ready<Result<Beats, ()>>;

    fn connect(&mut self, (): ()) -> Self::Opening {
        std::future::ready(Ok(Beats))
    }
}

/// Never opens: every item before the open is answered `Wait`.
struct Shut;

impl Protocol<Flood> for Shut {
    type Want = ();

    fn request(&mut self, _open: Open<'_, ()>) {}

    fn opening(&mut self, _rx: Rx, _item: &mut u8) -> Opening {
        Opening::Wait
    }

    fn received(&mut self, _rx: Rx, _item: &mut u8) -> Delivery {
        Delivery::Delivered
    }

    fn poll_space(&mut self, _sink: SinkId, _cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        Poll::Ready(Ok(()))
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        Delivery::Delivered
    }
}

/// KA2 under a flood: 5 s of items that never open the stream, with an
/// open timeout of 1 s, time the stream out. The runtime is never idle,
/// so paused time is moved by hand.
#[test]
fn a_flood_before_the_open_still_times_out() {
    let rt = paused_runtime();
    let scope = Scope::new(rt.handle());
    let spec = spec().open_timeout(Some(secs(1)));
    let link = Link::open(&scope, Flood, Shut, (), spec).expect("an open scope");
    let probe = link.probe().clone();
    rt.block_on(async {
        for _ in 0..8 {
            Turn(false).await;
        }
        tokio::time::advance(secs(5)).await;
        for _ in 0..64 {
            Turn(false).await;
        }
    });
    assert!(probe.received() > 0, "the flood was read");
    assert_eq!(
        (probe.state().phase(), probe.state().why()),
        (Phase::Reconnecting, Why::TimedOut),
        "{:?}",
        probe.state()
    );
}

/// Every value into inbox A, then inbox B. A refused value waits in the
/// refusing sink's spare; `retry` is asked only of that sink.
struct TwoSinks {
    a: Sender<u64>,
    b: Sender<u64>,
    /// The value B has not taken yet, once A took it.
    for_b: Option<u64>,
    /// The sink that refused last.
    refused: Option<SinkId>,
    /// The sinks `poll_space` was asked about, in order.
    asked: Arc<Mutex<Vec<SinkId>>>,
}

impl TwoSinks {
    fn refuse(&mut self, sink: SinkId) -> Delivery {
        self.refused = Some(sink);
        Delivery::Full(sink)
    }

    fn push_b(&mut self, v: u64) -> Delivery {
        match self.b.try_send_with(|slot| *slot = v) {
            Ok(()) | Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => self.refuse(SinkId(1)),
        }
    }
}

impl Protocol<Wire> for TwoSinks {
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Req {
        Req {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn received(&mut self, _rx: Rx, item: &mut Msg) -> Delivery {
        let Msg::Data(v) = *item else {
            return Delivery::Delivered;
        };
        match self.a.try_send_with(|slot| *slot = v) {
            Ok(()) => self.push_b(v),
            Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => {
                self.for_b = Some(v);
                self.refuse(SinkId(0))
            }
        }
    }

    fn poll_space(&mut self, sink: SinkId, cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        lock(&self.asked).push(sink);
        let tx = if sink == SinkId(0) { &self.a } else { &self.b };
        tx.poll_ready(cx).map(|ready| ready.map_err(|_| Gone))
    }

    fn retry(&mut self, sink: SinkId) -> Delivery {
        assert_eq!(
            Some(sink),
            self.refused,
            "retry of a sink that refused nothing"
        );
        self.refused = None;
        let tx = if sink == SinkId(0) {
            &mut self.a
        } else {
            &mut self.b
        };
        match tx.retry() {
            Err(TryPushError::Full(())) => self.refuse(sink),
            Ok(()) if sink == SinkId(0) => {
                let v = self.for_b.take().expect("the value B waits for");
                self.push_b(v)
            }
            Ok(()) | Err(TryPushError::Closed(())) => Delivery::Delivered,
        }
    }
}

/// Runs the ready tasks of `rt`, with no time passing.
fn settle(rt: &tokio::runtime::Runtime) {
    rt.block_on(async {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    });
}

/// Drains `inbox` whole; returns what it held.
fn drain(inbox: &mut Inbox<u64>) -> Vec<u64> {
    let mut out = Vec::new();
    inbox.drain(Budget::UNLIMITED, |v| out.push(*v));
    out
}

/// MT-D1 §3.2's partial fan-out: A refuses an item; once A has room,
/// `retry` lands it in A and B refuses it. The held entry then waits on B
/// (`poll_space` asked of B, `retry` of B), and the item counts as
/// delivered once B takes it.
#[test]
fn a_held_item_waits_on_the_sink_that_refused_it_last() {
    let rt = paused_runtime();
    let scope = Scope::new(rt.handle());
    let changes = Changes::new(8, || {});
    let (mut a, a_tx) = Inbox::new(&changes, 1, Never);
    let (mut b, b_tx) = Inbox::new(&changes, 1, Never);
    a_tx.try_push(0).expect("room for A's filler");
    b_tx.try_push(0).expect("room for B's filler");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let sinks = TwoSinks {
        a: Sender::new(a_tx),
        b: Sender::new(b_tx),
        for_b: None,
        refused: None,
        asked: Arc::clone(&asked),
    };
    let wire = Wire::new();
    let pipe = wire.open();
    let link = Link::open(&scope, wire, sinks, 1, spec()).expect("an open scope");
    settle(&rt);
    pipe.data([7, 8]);
    settle(&rt);
    assert_eq!(link.probe().received(), 1, "A refused 7; nothing more read");
    assert_eq!(drain(&mut a), [0]);
    settle(&rt);
    assert_eq!(drain(&mut a), [7], "A took 7 on its retry");
    assert_eq!(*lock(&asked).last().expect("asked"), SinkId(1), "then B");
    assert_eq!(link.last_rx(), None, "7 waits on B");
    assert_eq!(drain(&mut b), [0]);
    settle(&rt);
    assert!(link.last_rx().is_some(), "B took 7: delivered");
    assert_eq!(drain(&mut a), [8], "the read went on");
    assert_eq!(drain(&mut b), [7]);
    settle(&rt);
    assert_eq!(drain(&mut b), [8]);
    assert_eq!(link.probe().received(), 2);
}

/// Delivers nowhere; at its `at`th item it cancels the link's parent
/// scope, from inside the read.
struct CancelAt {
    at: u64,
    parent: Arc<Mutex<Scope>>,
}

impl Protocol<Wire> for CancelAt {
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Req {
        Req {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn received(&mut self, rx: Rx, _item: &mut Msg) -> Delivery {
        if rx.n == self.at {
            lock(&self.parent).cancel();
        }
        Delivery::Delivered
    }

    fn poll_space(&mut self, _sink: SinkId, _cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        Poll::Ready(Ok(()))
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        Delivery::Delivered
    }
}

/// The cancel is checked per item: a cancel taken while the read arm
/// runs on an always-ready stream stops it before the next item, and the
/// link closes. The copy that checks it only at the top of each poll reads
/// on to the cap.
#[test]
fn a_cancel_during_a_read_stops_it_at_the_next_item() {
    let rt = paused_runtime();
    let parent = Arc::new(Mutex::new(Scope::new(rt.handle())));
    let protocol = CancelAt {
        at: 5,
        parent: Arc::clone(&parent),
    };
    let link =
        Link::open(&lock(&parent), Wire::endless(), protocol, 1, spec()).expect("an open scope");
    settle(&rt);
    assert_eq!(link.probe().received(), 5);
    assert_eq!(link.state().phase(), Phase::Closed);
}

/// Panics at its `at`th item while it holds `lock`, so the lock is
/// poisoned and every later call panics too (a protocol whose state a
/// panic left broken).
struct Poisoned {
    at: u64,
    lock: Mutex<()>,
}

impl Poisoned {
    fn check(&self) {
        drop(self.lock.lock().expect("a protocol left broken"));
    }
}

impl Protocol<Wire> for Poisoned {
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Req {
        self.check();
        Req {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn received(&mut self, rx: Rx, _item: &mut Msg) -> Delivery {
        let _held = self.lock.lock().expect("a protocol left broken");
        assert!(rx.n < self.at, "the protocol's own bug");
        Delivery::Delivered
    }

    fn state(&mut self, _state: State) -> Delivery {
        self.check();
        Delivery::Delivered
    }

    fn poll_space(&mut self, _sink: SinkId, _cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        self.check();
        Poll::Ready(Ok(()))
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        self.check();
        Delivery::Delivered
    }
}

/// A panic in the protocol ends the task: tokio drops it while the panic
/// unwinds. The link's drop then stores Closed(Cancelled) without calling
/// the protocol again; a copy that closes the usual way calls `state()`,
/// panics a second time and aborts the test process.
#[test]
fn a_panicking_protocol_closes_the_link_without_an_abort() {
    let rt = paused_runtime();
    let scope = Scope::new(rt.handle());
    let protocol = Poisoned {
        at: 5,
        lock: Mutex::new(()),
    };
    let link = Link::open(&scope, Wire::endless(), protocol, 1, spec()).expect("an open scope");
    settle(&rt);
    assert_eq!(link.probe().received(), 5);
    let state = link.state();
    assert_eq!(
        (state.phase(), state.why()),
        (Phase::Closed, Why::Cancelled)
    );
    assert_eq!(state.generation(), Gen(1), "{state:?}");
}
