//! The stream link's rows for `cargo perfcheck` (MT-D1 §6, MT-2 test 16):
//!
//! - `link/item`: the supervisor's own cost per item read, with tokio's
//!   budget check: an always-ready stream of plain values (no lock, no
//!   allocation), a protocol that delivers each nowhere, on a
//!   current-thread runtime on this thread. The link has silence limits
//!   (an hour), as an app's links do, so each item moves the deadlines and
//!   each poll polls the timer. Review bar: 200 ns p50 on a quiet machine.
//! - `link/state`: one state change per item: every item starts a new
//!   generation, so each read also stores the probe's word and a `Latest`
//!   and pushes the new `Live` into an inbox (drained between batches,
//!   untimed).
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample of
//! items after a warm-up, drains included, so its counts are exact; the
//! gate holds them (MT-2 test 14: none per item). Wall time is advisory
//! (ADR-001), reviewed against a pre-registered A/A band.

use std::future::{Ready, poll_fn, ready};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_core::cells::{Changes, Latest};
use kui_core::inbox::{Budget, Inbox, Never, TryPushError};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_tokio::link::{
    Connect, Delivery, Gone, Link, Open, Probe, Protocol, Rx, SinkId, Spec, State,
};
use kui_tokio::{Scope, Sender};
use tokio::runtime::Runtime;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Items before each allocation sample.
const WARMUP: u64 = 4_096;
/// Items in each allocation sample.
const SAMPLE: u64 = 10_240;
/// Items between drains of `link/state`'s inbox.
const BATCH: u64 = 1_024;
/// `link/state`'s inbox: a batch, the runtime's overshoot (61 polls of 32
/// items) and room to spare, so the read never waits on it.
const INBOX: usize = 8_192;

/// An always-ready stream of plain values: 1, 2, 3, ...
struct Values(u64);

impl futures_core::Stream for Values {
    type Item = Result<u64, ()>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0 += 1;
        Poll::Ready(Some(Ok(self.0)))
    }
}

/// A transport whose every connect gives [`Values`] at once.
struct Wire;

impl Connect for Wire {
    type Request = ();
    type Item = u64;
    type Error = ();
    type Stream = Values;
    type Opening = Ready<Result<Values, ()>>;

    fn connect(&mut self, (): ()) -> Self::Opening {
        ready(Ok(Values(0)))
    }
}

/// Delivers every item nowhere; with `states`, every item starts a new
/// generation and each state goes into the inbox.
struct Nowhere {
    states: Option<Sender<State>>,
    renewed: u64,
}

impl Protocol<Wire> for Nowhere {
    type Want = ();

    fn request(&mut self, _open: Open<'_, ()>) {}

    fn received(&mut self, rx: Rx, _item: &mut u64) -> Delivery {
        if self.states.is_some() && rx.n != self.renewed {
            self.renewed = rx.n;
            return Delivery::NewGen;
        }
        Delivery::Delivered
    }

    fn state(&mut self, state: State) -> Delivery {
        let Some(tx) = &mut self.states else {
            return Delivery::Delivered;
        };
        match tx.try_send_with(|slot| *slot = state) {
            Ok(()) | Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => Delivery::Full(SinkId(0)),
        }
    }

    fn poll_space(&mut self, _sink: SinkId, cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        let Some(tx) = &self.states else {
            return Poll::Ready(Ok(()));
        };
        tx.poll_ready(cx).map(|ready| ready.map_err(|_| Gone))
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        let Some(tx) = &mut self.states else {
            return Delivery::Delivered;
        };
        match tx.retry() {
            Ok(()) | Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => Delivery::Full(SinkId(0)),
        }
    }
}

/// A row's link, on a current-thread runtime this thread drives.
struct Row {
    probe: Probe,
    /// `link/state`'s inbox and `Latest`.
    sinks: Option<(Inbox<State>, Latest<State>)>,
    /// States drained from `link/state`'s inbox.
    taken: u64,
    _link: Link<()>,
    _scope: Scope,
    _changes: Changes,
    rt: Runtime,
}

impl Row {
    fn new(states: bool) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime");
        let scope = Scope::new(rt.handle());
        let changes = Changes::new(8, || {});
        let mut spec = Spec::default()
            .connect_timeout(None)
            .stale_after(Some(Duration::from_hours(1)))
            .dead_after(Some(Duration::from_hours(2)));
        let (protocol, sinks) = if states {
            let (inbox, tx) = Inbox::new(&changes, INBOX, Never);
            let (latest, latest_tx) = Latest::new(&changes, State::START);
            spec = spec.publish(latest_tx);
            let protocol = Nowhere {
                states: Some(Sender::new(tx)),
                renewed: 0,
            };
            (protocol, Some((inbox, latest)))
        } else {
            let protocol = Nowhere {
                states: None,
                renewed: 0,
            };
            (protocol, None)
        };
        let link = Link::open(&scope, Wire, protocol, (), spec).expect("an open scope");
        Self {
            probe: link.probe().clone(),
            sinks,
            taken: 0,
            _link: link,
            _scope: scope,
            _changes: changes,
            rt,
        }
    }

    /// Runs the link for `n` more items, in batches with the inbox drained
    /// between them, and returns the time spent reading, scaled to `n`
    /// items, with the items read. The runtime polls its waiting caller
    /// every 61 task polls (tokio's event interval), so a batch reads up
    /// to 61 × 32 items past its goal; the scale takes them out.
    fn read(&mut self, n: u64) -> (Duration, u64) {
        let mut spent = Duration::ZERO;
        let before = self.probe.received();
        let target = before + n;
        while self.probe.received() < target {
            let goal = (self.probe.received() + BATCH).min(target);
            let probe = &self.probe;
            let start = Instant::now();
            self.rt.block_on(poll_fn(|cx| {
                if probe.received() >= goal {
                    return Poll::Ready(());
                }
                cx.waker().wake_by_ref();
                Poll::Pending
            }));
            spent += start.elapsed();
            if let Some((inbox, _)) = &mut self.sinks {
                let taken = &mut self.taken;
                inbox.drain(Budget::UNLIMITED, |state| {
                    std::hint::black_box(state);
                    *taken += 1;
                });
            }
        }
        let read = self.probe.received() - before;
        let scaled = spent.as_nanos() * u128::from(n) / u128::from(read.max(1));
        (
            Duration::from_nanos(u64::try_from(scaled).unwrap_or(u64::MAX)),
            read,
        )
    }

    /// The counts of at least [`SAMPLE`] items after [`WARMUP`], per item
    /// read. `link/state` checks it measured what it says: a new
    /// generation, a probe store and an inbox push for every item.
    fn sample(&mut self) -> AllocTotals {
        self.read(WARMUP);
        let (generation, taken) = (self.probe.state().generation().0, self.taken);
        let start = Snapshot::now();
        let (_, read) = self.read(SAMPLE);
        let counts = Snapshot::now().since(start).region(0);
        if self.sinks.is_some() {
            let stepped = self.probe.state().generation().0.wrapping_sub(generation);
            assert!(
                u64::from(stepped) >= read && self.taken - taken >= read,
                "link/state: {read} items, {stepped} generations, {} states taken",
                self.taken - taken
            );
        }
        AllocTotals {
            iters: read,
            allocs: counts.allocs,
            deallocs: counts.deallocs,
            alloc_bytes: counts.alloc_bytes,
            dealloc_bytes: counts.dealloc_bytes,
        }
    }
}

fn link(c: &mut Criterion) {
    let mut group = c.benchmark_group("link");
    for (id, states) in [("item", false), ("state", true)] {
        // Made on the first call: listing the row builds nothing.
        let mut row: Option<Row> = None;
        group.bench_function(id, move |b| {
            let row = row.get_or_insert_with(|| {
                let mut row = Row::new(states);
                let totals = row.sample();
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&format!("link/{id}"), &totals)
                );
                row
            });
            b.iter_custom(|iters| row.read(iters).0);
        });
    }
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = link
);
criterion_main!(benches);
