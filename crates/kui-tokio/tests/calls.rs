//! Calls by key (MT-5), each in a headless window (`Harness`) whose state
//! owns the rows, the calls, the ack inbox, a stream inbox and the scope that
//! serves them, on a real multi-thread runtime.
//!
//! - The exit: an entry, a cancel and a re-arm on three contracts in
//!   flight, none waiting on another; per-key order over 30 rounds of three
//!   keys with cancels; a stream event that arrives before its order's 201
//!   is held, then adopted once the row learns the order's id.
//! - A duplicate key is refused `Busy`, a full table `Full` (nothing
//!   changed); a start takes the settled row started longest ago; `forget`
//!   and `learn`'s refusals.
//! - A panicking handler fails every pending row `Lost` and the next start
//!   `Closed` (taking no other key's row), and an answer in hand at the
//!   panic still lands; a stale ack settles nothing, and the server's last
//!   ack folds into a full inbox; an answer a full inbox refused is pushed
//!   once it drains; a timeout fails its own row `TimedOut` and no other.
//! - The end: with the calls dropped, or the scope's soft cancel, the call
//!   in flight still answers; after the soft cancel a start fails `Closed`.
//! - B1: with the runtime's one worker held, every refusal (`Backlog`) comes
//!   back in its own frame, and removing the state returns at once.
//! - F-497: a start inside a frame holds its parked server's wake, unless
//!   the calls are made with `direct_wake`.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::inbox::{Inbox, InboxTx, Never};
use kui_core::phase::{Config, StateId, Untracked};
use kui_tokio::calls::{Ack, Applied, Calls, Row, Rows};
use kui_tokio::{Failure, Refused, Remote, ReqId, Scope, Serve};
use kui_types::FramePath;

const SOON: Duration = Duration::from_secs(2);

/// A press's key (its idempotency key), or an order's id from the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Press(u32),
    Order(u32),
}

use Key::{Order, Press};

type Found = Remote<String, String>;

kui_core::state! {
    /// An order desk: the rows a view reads, the calls, the scope that
    /// serves them, and the app's own join of stream events to rows.
    struct Desk {
        rows: Local<Rows<Key, String, String>>,
        /// `None` once a test drops the calls.
        calls: Untracked<Option<Calls<Key, String, String, String>>>,
        tasks: Untracked<Scope>,
        /// Every apply's result, in order.
        applied: Untracked<Vec<Applied<Key>>>,
        /// Stream events no row claims yet: (order id, event).
        held: Untracked<Vec<(u32, String)>>,
        /// Stream events joined to their row: (press key, event).
        fills: Untracked<Vec<(Key, String)>>,
    }
}

/// The ack inbox's apply: settle, then learn the order id an answer names
/// (`tsm-<id>`) and adopt the events held for it.
fn on_ack(s: &mut Desk, marks: &mut kui_core::phase::Marks, ack: &mut Ack<String, String>) {
    let applied = ack.apply(&mut s.rows, marks);
    s.applied.get_mut().push(applied);
    let Applied::Settled(key) = applied else {
        return;
    };
    let named = s.rows.edit_if(marks, |rows| {
        let id = rows
            .get(key)
            .and_then(Remote::value)
            .and_then(|value| value.strip_prefix("tsm-"))
            .and_then(|id| id.parse::<u32>().ok());
        let learnt = id.is_some_and(|id| rows.learn(key, Order(id)));
        (id.filter(|_| learnt), learnt)
    });
    if let Some(id) = named {
        let held = s.held.get_mut();
        let fills = s.fills.get_mut();
        held.retain(|(order, event)| {
            let adopt = *order == id;
            if adopt {
                fills.push((key, event.clone()));
            }
            !adopt
        });
    }
}

/// The stream inbox's apply: join an event to the row that has its order
/// id, or hold it until one does.
fn on_event(s: &mut Desk, marks: &mut kui_core::phase::Marks, event: &mut (u32, String)) {
    let (id, text) = std::mem::take(event);
    let row = s
        .rows
        .edit_if(marks, |rows| (rows.row(Order(id)).map(Row::key), false));
    match row {
        Some(key) => s.fills.get_mut().push((key, text)),
        None => s.held.get_mut().push((id, text)),
    }
}

fn workers(n: usize) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(n)
        .on_thread_start(kui_tokio::worker_start)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// A window with one `Desk`, and the producer end of its stream inbox.
struct Rig {
    harness: Harness,
    st: StateId<Desk>,
    events: InboxTx<(u32, String)>,
}

impl Rig {
    fn new<F, Fut>(
        runtime: &tokio::runtime::Runtime,
        rows: usize,
        opts: Serve,
        direct: bool,
        handler: F,
    ) -> Self
    where
        F: FnMut(Key, String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<String, String>> + Send + 'static,
    {
        Self::with_grace(runtime, rows, opts, direct, Duration::ZERO, handler)
    }

    /// As [`Self::new`], its scope ended with `grace`.
    fn with_grace<F, Fut>(
        runtime: &tokio::runtime::Runtime,
        rows: usize,
        opts: Serve,
        direct: bool,
        grace: Duration,
        handler: F,
    ) -> Self
    where
        F: FnMut(Key, String) -> Fut + Send + 'static,
        Fut: Future<Output = Result<String, String>> + Send + 'static,
    {
        let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
        let (st, events) = harness.edit(|lease| {
            let (calls, table, acks, server) = kui_tokio::calls::table(lease.changes(), rows);
            let calls = if direct { calls.direct_wake() } else { calls };
            let (stream, events) = Inbox::new(lease.changes(), 16, Never);
            let mut tasks = Scope::new(runtime.handle()).with_grace(grace);
            tasks
                .spawn(move |cancel| server.serve(cancel, opts, handler))
                .expect("an open scope");
            let st = lease.insert_state(|cx| Desk {
                rows: cx.local(table),
                calls: Untracked::new(Some(calls)),
                tasks: Untracked::new(tasks),
                applied: Untracked::new(Vec::new()),
                held: Untracked::new(Vec::new()),
                fills: Untracked::new(Vec::new()),
            });
            lease.own_inbox(acks, st, on_ack);
            lease.own_inbox(stream, st, on_event);
            (st, events)
        });
        harness.step();
        Self {
            harness,
            st,
            events,
        }
    }

    fn start(&mut self, key: Key, body: &str) -> Result<ReqId, Refused> {
        let st = self.st;
        self.harness
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    s.calls.get_mut().as_mut().expect("the calls").try_start(
                        &mut s.rows,
                        marks,
                        key,
                        body.to_owned(),
                    )
                })
            })
            .expect("the state")
    }

    fn cancel(&mut self, key: Key) -> Result<Option<ReqId>, Refused> {
        let st = self.st;
        self.harness
            .edit(|lease| {
                lease.update(st, |s, marks| {
                    s.calls
                        .get_mut()
                        .as_mut()
                        .expect("the calls")
                        .cancel(&mut s.rows, marks, key)
                })
            })
            .expect("the state")
    }

    /// Runs `f` on the desk in an edit.
    fn update<R>(&mut self, f: impl FnOnce(&mut Desk) -> R) -> R {
        let st = self.st;
        self.harness
            .edit(|lease| lease.update(st, |s: &mut Desk, _| f(s)))
            .expect("the state")
    }

    /// Reads the desk outside the phases.
    fn read<R>(&mut self, f: impl FnOnce(&Desk, &kui_core::phase::Lease<'_>) -> R) -> R {
        let lease = self.harness.core_mut().lease();
        f(lease.state(self.st).expect("the state"), &lease)
    }

    fn found(&mut self, key: Key) -> Option<Found> {
        self.read(|s, lease| s.rows.get(lease).get(key).cloned())
    }

    /// Steps the window until `key`'s row is not pending.
    fn settled(&mut self, key: Key) -> Found {
        let until = Instant::now() + SOON;
        loop {
            self.harness.step();
            let now = self.found(key).expect("a row");
            if !now.is_pending() {
                return now;
            }
            assert!(Instant::now() < until, "{key:?} still pending: {now:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn applied(&mut self) -> Vec<Applied<Key>> {
        self.read(|s, lease| s.applied.get(lease).clone())
    }

    /// Steps the window until the server's last ack is applied.
    fn gone(&mut self) {
        let until = Instant::now() + SOON;
        while !self
            .applied()
            .iter()
            .any(|applied| matches!(applied, Applied::Gone(_)))
        {
            assert!(Instant::now() < until, "no last ack: {:?}", self.applied());
            self.harness.step();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn event(&mut self, id: u32, text: &str) {
        self.events
            .try_push((id, text.to_owned()))
            .expect("room in the stream inbox");
        self.harness.step();
    }
}

/// Waits until `log` holds `n` entries.
fn logged<T>(log: &Mutex<Vec<T>>, n: usize) {
    let until = Instant::now() + SOON;
    while log.lock().expect("the log").len() < n {
        assert!(Instant::now() < until, "fewer than {n} logged");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn ready(req: u64, value: &str) -> Found {
    Remote::Ready {
        req: ReqId::new(req),
        value: value.to_owned(),
    }
}

/// One gate a key: a handler for that key waits for a permit.
#[derive(Default)]
struct Gates(Mutex<Vec<(Key, Arc<tokio::sync::Semaphore>)>>);

impl Gates {
    fn gate(&self, key: Key) -> Arc<tokio::sync::Semaphore> {
        let mut gates = self.0.lock().expect("the gates");
        if let Some((_, gate)) = gates.iter().find(|(k, _)| *k == key) {
            return Arc::clone(gate);
        }
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        gates.push((key, Arc::clone(&gate)));
        gate
    }

    fn open(&self, key: Key, permits: usize) {
        self.gate(key).add_permits(permits);
    }
}

/// Sends its name when dropped before it is disarmed: a call's future has
/// gone without answering.
struct Canary(Option<(mpsc::Sender<String>, String)>);

impl Canary {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for Canary {
    fn drop(&mut self) {
        if let Some((tx, name)) = self.0.take() {
            let _ = tx.send(name);
        }
    }
}

/// A handler that logs each call it starts, waits at its key's gate (with
/// a canary alive while it waits), then answers `body!`.
fn gated(
    gates: &Arc<Gates>,
    started: &Arc<Mutex<Vec<(Key, String)>>>,
    dropped: &mpsc::Sender<String>,
) -> impl FnMut(Key, String) -> std::pin::Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
+ Send
+ 'static {
    let (gates, started, dropped) = (Arc::clone(gates), Arc::clone(started), dropped.clone());
    move |key, body| {
        started.lock().expect("the log").push((key, body.clone()));
        let gate = gates.gate(key);
        let canary = Canary(Some((dropped.clone(), body.clone())));
        Box::pin(async move {
            gate.acquire().await.expect("an open gate").forget();
            canary.disarm();
            Ok(format!("{body}!"))
        })
    }
}

/// The exit's first row: three contracts in flight. A's entry is held (a
/// create the server answers late); B is cancelled while its call runs,
/// which drops that call's future; C is re-armed twice. C's answers and B's
/// cancel never wait on A, and A then settles on its own.
#[test]
fn entry_cancel_and_re_arm_on_three_contracts_in_flight_none_waits() {
    let runtime = workers(2);
    let gates = Arc::new(Gates::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (dropped, gone) = mpsc::channel();
    let mut rig = Rig::new(
        &runtime,
        4,
        Serve::default(),
        false,
        gated(&gates, &started, &dropped),
    );
    gates.open(Press(3), 2);
    assert_eq!(rig.start(Press(1), "entry A"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(2), "entry B"), Ok(ReqId::new(2)));
    assert_eq!(rig.start(Press(3), "arm C"), Ok(ReqId::new(3)));
    assert_eq!(
        rig.settled(Press(3)),
        ready(3, "arm C!"),
        "C answers past A and B"
    );
    // B's call is running (its canary is alive) when the cancel comes.
    let until = Instant::now() + SOON;
    while started.lock().expect("the log").len() < 3 {
        assert!(Instant::now() < until, "B's call never started");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(rig.cancel(Press(2)), Ok(Some(ReqId::new(2))));
    assert_eq!(
        rig.found(Press(2)),
        Some(Remote::Idle),
        "B cancelled, nothing shown"
    );
    assert_eq!(
        gone.recv_timeout(SOON).as_deref(),
        Ok("entry B"),
        "B's call dropped"
    );
    assert_eq!(rig.start(Press(3), "re-arm C"), Ok(ReqId::new(4)));
    assert_eq!(
        rig.found(Press(3)),
        Some(Remote::Pending {
            req: ReqId::new(4),
            last: Some("arm C!".into())
        }),
        "a re-arm keeps C's value shown"
    );
    assert_eq!(rig.settled(Press(3)), ready(4, "re-arm C!"));
    assert_eq!(
        rig.found(Press(1)).and_then(|a| a.pending()),
        Some(ReqId::new(1))
    );
    gates.open(Press(1), 1);
    assert_eq!(rig.settled(Press(1)), ready(1, "entry A!"));
    // B's gate opens too late: its call is gone, and its row stays idle.
    gates.open(Press(2), 1);
    rig.harness.steps(5);
    assert_eq!(rig.found(Press(2)), Some(Remote::Idle));
    assert_eq!(
        rig.applied(),
        [
            Applied::Settled(Press(3)),
            Applied::Settled(Press(3)),
            Applied::Settled(Press(1))
        ]
    );
}

/// Per-key order: 30 rounds over three keys, each round starting every key
/// that is not pending. On every fifth round key 1's start is answered at
/// once and then cancelled before that answer is applied, and key 1 starts
/// again: the stale answer must not settle the restart. The server starts
/// each key's calls in the order the UI made them, and each row shows its
/// last start's answer.
#[test]
fn each_keys_calls_reach_the_server_in_order_and_its_row_shows_the_last() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::<(Key, String)>::new()));
    let log = Arc::clone(&started);
    let mut rig = Rig::new(
        &runtime,
        3,
        Serve::default(),
        false,
        move |key, body: String| {
            log.lock().expect("the log").push((key, body.clone()));
            // Rounds 0, 5, 10, ... answer at once; the rest after 0-2 ms.
            let wait = if body.ends_with('0') || body.ends_with('5') {
                0
            } else {
                u64::from(body.len() as u32 % 3)
            };
            async move {
                if wait > 0 {
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                Ok(body)
            }
        },
    );
    let mut last = [String::new(), String::new(), String::new()];
    for round in 0..30_u32 {
        for k in 1..=3_u32 {
            if k == 1 && round % 5 == 0 {
                if rig.found(Press(1)).is_some() {
                    rig.settled(Press(1));
                }
                let body = format!("1-{round:02}");
                rig.start(Press(1), &body).expect("a free row");
                // The server takes it and answers at once; its ack waits.
                let until = Instant::now() + SOON;
                while !started
                    .lock()
                    .expect("the log")
                    .iter()
                    .any(|(_, b)| *b == body)
                {
                    assert!(Instant::now() < until, "{body} never started");
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(5));
                assert!(
                    matches!(rig.cancel(Press(1)), Ok(Some(_))),
                    "pending until its ack is applied"
                );
                let again = format!("1-{round:02}b");
                rig.start(Press(1), &again).expect("a free row");
                let row = rig.settled(Press(1));
                assert_eq!(
                    row.value(),
                    Some(&again),
                    "round {round}: a stale answer settled"
                );
                last[0] = again;
                continue;
            }
            if rig.found(Press(k)).is_some_and(|row| row.is_pending()) {
                continue;
            }
            let body = format!("{k}-{round:02}");
            rig.start(Press(k), &body).expect("a free row");
            last[k as usize - 1] = body;
        }
        rig.harness.step();
        std::thread::sleep(Duration::from_millis(1));
    }
    for k in 1..=3_u32 {
        let row = rig.settled(Press(k));
        assert_eq!(row.value(), Some(&last[k as usize - 1]), "key {k}");
    }
    let started = started.lock().expect("the log");
    for k in 1..=3_u32 {
        let bodies: Vec<&String> = started
            .iter()
            .filter(|(key, _)| *key == Press(k))
            .map(|(_, body)| body)
            .collect();
        assert!(bodies.len() >= 5, "key {k}: {bodies:?}");
        assert!(bodies.is_sorted(), "key {k} out of order: {bodies:?}");
    }
}

/// The two-key join: a fill on the stream for order `tsm-7` arrives before
/// the press's 201 names that id. The app holds it; when the answer lands,
/// the row learns `Order(7)` and the held fill is adopted, and the next
/// fill finds the row by its order id at once.
#[test]
fn an_event_before_the_201_is_held_then_adopted() {
    let runtime = workers(2);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let open = Arc::clone(&gate);
    let mut rig = Rig::new(
        &runtime,
        2,
        Serve::default(),
        false,
        move |_key, body: String| {
            let gate = Arc::clone(&gate);
            async move {
                gate.acquire().await.expect("an open gate").forget();
                Ok(body)
            }
        },
    );
    assert_eq!(rig.start(Press(1), "tsm-7"), Ok(ReqId::new(1)));
    rig.event(7, "fill 1 @ 2.15");
    assert_eq!(
        rig.read(|s, lease| s.held.get(lease).clone()),
        [(7, "fill 1 @ 2.15".to_owned())],
        "no row claims order 7 before its 201"
    );
    open.add_permits(1);
    assert_eq!(rig.settled(Press(1)), ready(1, "tsm-7"));
    let (held, fills, key) = rig.read(|s, lease| {
        let rows = s.rows.get(lease);
        (
            s.held.get(lease).clone(),
            s.fills.get(lease).clone(),
            rows.row(Order(7)).map(Row::key),
        )
    });
    assert!(held.is_empty(), "held: {held:?}");
    assert_eq!(fills, [(Press(1), "fill 1 @ 2.15".to_owned())], "adopted");
    assert_eq!(key, Some(Press(1)), "the row is found by its order id");
    rig.event(7, "fill 2 @ 2.16");
    assert_eq!(
        rig.read(|s, lease| s.fills.get(lease).clone()),
        [
            (Press(1), "fill 1 @ 2.15".to_owned()),
            (Press(1), "fill 2 @ 2.16".to_owned())
        ]
    );
}

/// A pending key is refused `Busy`; a table whose rows are all pending
/// refuses `Full` and changes nothing; a new key takes the settled row
/// started longest ago; `forget` clears only a settled row.
#[test]
fn a_duplicate_is_busy_a_full_table_full_and_the_oldest_settled_row_is_taken() {
    let runtime = workers(2);
    let gates = Arc::new(Gates::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (dropped, _gone) = mpsc::channel();
    let mut rig = Rig::new(
        &runtime,
        2,
        Serve::default(),
        false,
        gated(&gates, &started, &dropped),
    );
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(1), "a again"), Err(Refused::Busy));
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(2)));
    assert_eq!(rig.start(Press(3), "c"), Err(Refused::Full));
    assert_eq!(rig.found(Press(3)), None, "a refusal changes nothing");
    assert_eq!(rig.read(|s, lease| s.rows.get(lease).pending()), 2);
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(3))),
        None
    );
    gates.open(Press(1), 1);
    assert_eq!(rig.settled(Press(1)), ready(1, "a!"));
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(3))),
        Some(Press(1))
    );
    assert_eq!(
        rig.read(|s, lease| s.rows.get(lease).evicts(Press(2))),
        None,
        "a key's own row"
    );
    assert_eq!(rig.start(Press(3), "c"), Ok(ReqId::new(3)), "takes 1's row");
    assert_eq!(rig.found(Press(1)), None);
    gates.open(Press(2), 1);
    gates.open(Press(3), 1);
    assert_eq!(rig.settled(Press(2)), ready(2, "b!"));
    assert_eq!(rig.settled(Press(3)), ready(3, "c!"));
    // Both settled: 2 was started first, so 4 takes its row.
    let stamps = rig.read(|s, lease| {
        let rows = s.rows.get(lease);
        (
            rows.evicts(Press(4)),
            rows.iter().map(Row::started).collect::<Vec<_>>(),
        )
    });
    assert_eq!(stamps.0, Some(Press(2)));
    assert_eq!(stamps.1, [ReqId::new(3), ReqId::new(2)], "table order");
    assert_eq!(rig.start(Press(4), "d"), Ok(ReqId::new(4)));
    assert_eq!(rig.found(Press(2)), None);
    assert_eq!(rig.found(Press(3)), Some(ready(3, "c!")));
    let st = rig.st;
    let forget = |rig: &mut Rig, key| {
        rig.harness
            .edit(|lease| {
                lease.update(st, |s: &mut Desk, marks| {
                    s.rows.edit_if(marks, |rows| {
                        let forgot = rows.forget(key);
                        (forgot, forgot)
                    })
                })
            })
            .expect("the state")
    };
    assert!(!forget(&mut rig, Press(4)), "pending: not forgotten");
    assert!(forget(&mut rig, Press(3)));
    assert_eq!(rig.found(Press(3)), None);
    assert_eq!(rig.read(|s, lease| s.rows.get(lease).iter().count()), 1);
    // a, b, c, then d (taken by now, or soon): each ran once.
    let until = Instant::now() + SOON;
    while started.lock().expect("the log").len() < 4 {
        assert!(Instant::now() < until, "d never started");
        std::thread::sleep(Duration::from_millis(1));
    }
    let bodies: Vec<String> = started
        .lock()
        .expect("the log")
        .iter()
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(bodies, ["a", "b", "c", "d"]);
}

/// `learn`'s refusals: a key no row has, a second key another row holds as
/// its key or second key, and a second second key; learning again the same
/// is a yes.
#[test]
fn learn_refuses_a_key_another_row_holds_and_a_second_second_key() {
    let runtime = workers(2);
    let gates = Arc::new(Gates::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (dropped, _gone) = mpsc::channel();
    let mut rig = Rig::new(
        &runtime,
        3,
        Serve::default(),
        false,
        gated(&gates, &started, &dropped),
    );
    rig.start(Press(1), "a").expect("a row");
    rig.start(Press(2), "b").expect("a row");
    let st = rig.st;
    let learn = |rig: &mut Rig, key, second| {
        rig.harness
            .edit(|lease| {
                lease.update(st, |s: &mut Desk, marks| {
                    s.rows.edit_if(marks, |rows| {
                        let learnt = rows.learn(key, second);
                        (learnt, learnt)
                    })
                })
            })
            .expect("the state")
    };
    assert!(learn(&mut rig, Press(1), Order(7)));
    assert!(learn(&mut rig, Press(1), Order(7)), "the same again");
    assert!(!learn(&mut rig, Press(1), Order(8)), "a second second key");
    assert!(
        !learn(&mut rig, Press(2), Order(7)),
        "another row's second key"
    );
    assert!(!learn(&mut rig, Press(2), Press(1)), "another row's key");
    assert!(!learn(&mut rig, Press(9), Order(9)), "no row");
    assert_eq!(
        rig.start(Order(7), "dup"),
        Err(Refused::Busy),
        "found by its second key"
    );
    assert_eq!(
        rig.cancel(Order(7)),
        Ok(Some(ReqId::new(1))),
        "cancelled by its second key"
    );
    assert_eq!(rig.found(Press(1)), Some(Remote::Idle));
    assert_eq!(rig.cancel(Order(7)), Ok(None), "nothing pending");
    // A start by the second key runs the handler with the row's first key.
    gates.open(Press(1), 1);
    assert_eq!(rig.start(Order(7), "again"), Ok(ReqId::new(3)));
    assert_eq!(rig.settled(Press(1)), ready(3, "again!"));
    assert_eq!(
        started.lock().expect("the log").last(),
        Some(&(Press(1), "again".to_owned()))
    );
    assert_eq!(rig.applied(), [Applied::Settled(Press(1))]);
}

/// A panicking handler ends the server: every pending row fails `Lost`
/// (the held one too), and the next start fails `Closed`.
#[test]
fn a_panicking_handler_fails_every_pending_row_lost_and_the_next_start_closed() {
    let runtime = workers(2);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut rig = Rig::new(
        &runtime,
        3,
        Serve::default(),
        false,
        move |_, body: String| {
            let gate = Arc::clone(&gate);
            async move {
                assert!(body != "panic", "the handler panics, as asked");
                let _permit = gate.acquire().await.expect("an open gate");
                Ok(body)
            }
        },
    );
    assert_eq!(rig.start(Press(1), "held"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(2), "panic"), Ok(ReqId::new(2)));
    for key in [Press(1), Press(2)] {
        let lost = rig.settled(key);
        assert_eq!(lost.error(), Some(&Failure::Lost), "{key:?}: {lost:?}");
    }
    assert!(
        rig.applied()
            .iter()
            .any(|applied| matches!(applied, Applied::Gone(_))),
        "{:?}",
        rig.applied()
    );
    assert_eq!(rig.start(Press(3), "after"), Err(Refused::Closed));
    assert_eq!(
        rig.found(Press(3)).and_then(|c| c.error().cloned()),
        Some(Failure::Closed),
        "an unused row shows the failure"
    );
    // The table is full of settled rows: a new key would take 1's, so its
    // start changes nothing; 1's own start fails its row `Closed`.
    let lost = rig.found(Press(1));
    assert_eq!(rig.start(Press(4), "never sent"), Err(Refused::Closed));
    assert_eq!(rig.found(Press(4)), None);
    assert_eq!(rig.found(Press(1)), lost, "no other key's row taken");
    assert_eq!(rig.start(Press(1), "again"), Err(Refused::Closed));
    assert_eq!(
        rig.found(Press(1)).and_then(|a| a.error().cloned()),
        Some(Failure::Closed)
    );
}

/// A call not answered within the timeout fails `TimedOut`; another key's
/// call answers meanwhile, and the timed-out key starts again.
#[test]
fn a_timeout_fails_its_own_row_and_no_other() {
    let runtime = workers(2);
    let gates = Arc::new(Gates::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (dropped, gone) = mpsc::channel();
    let opts = Serve::default().timeout(Duration::from_millis(100));
    let mut rig = Rig::new(&runtime, 2, opts, false, gated(&gates, &started, &dropped));
    gates.open(Press(2), 1);
    assert_eq!(rig.start(Press(1), "slow"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(2), "fast"), Ok(ReqId::new(2)));
    assert_eq!(rig.settled(Press(2)), ready(2, "fast!"));
    let timed_out = rig.settled(Press(1));
    assert_eq!(timed_out.error(), Some(&Failure::TimedOut), "{timed_out:?}");
    assert_eq!(
        gone.recv_timeout(SOON).as_deref(),
        Ok("slow"),
        "its call dropped"
    );
    gates.open(Press(1), 1);
    assert_eq!(rig.start(Press(1), "again"), Ok(ReqId::new(3)));
    assert_eq!(rig.settled(Press(1)), ready(3, "again!"));
}

/// A stale ack settles nothing, and the server's last ack folds into a full
/// inbox. Two rows (an inbox of two acks): A answers at once and its ack
/// waits unapplied; A is cancelled and started again, and that answer fills
/// the inbox; then B's handler panics, so the server's drop pushes its last
/// ack into the full inbox. The frame applies A's first ack as stale, the
/// second as A's answer with the server gone, which fails B `Lost`.
#[test]
fn a_stale_ack_settles_nothing_and_the_last_ack_folds_into_a_full_inbox() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&started);
    let mut rig = Rig::new(
        &runtime,
        2,
        Serve::default(),
        false,
        move |_, body: String| {
            log.lock().expect("the log").push(body.clone());
            async move {
                assert!(body != "panic", "the handler panics, as asked");
                Ok(body)
            }
        },
    );
    // Waits until the server has taken `n` starts, then a little more so
    // each answer is in the inbox.
    let taken = |n: usize| {
        let until = Instant::now() + SOON;
        while started.lock().expect("the log").len() < n {
            assert!(Instant::now() < until, "the server took fewer than {n}");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(rig.start(Press(1), "first"), Ok(ReqId::new(1)));
    taken(1);
    assert_eq!(
        rig.cancel(Press(1)),
        Ok(Some(ReqId::new(1))),
        "pending until its ack is applied"
    );
    assert_eq!(rig.start(Press(1), "second"), Ok(ReqId::new(2)));
    taken(2);
    assert_eq!(rig.start(Press(2), "panic"), Ok(ReqId::new(3)));
    taken(3);
    rig.harness.steps(2);
    assert_eq!(rig.found(Press(1)), Some(ready(2, "second")));
    assert_eq!(
        rig.found(Press(2)).and_then(|b| b.error().cloned()),
        Some(Failure::Lost)
    );
    assert_eq!(
        rig.applied(),
        [Applied::Stale, Applied::Gone(Some(Press(1)))],
        "the first ack stale, the last folded into the second"
    );
}

/// An answer a full inbox refused lands once a frame drains it. One row (an
/// inbox of one ack): the first answer fills the inbox; the row is
/// cancelled and started again, and the second answer is refused and kept
/// as the sender's spare. The frame that applies the first ack (stale)
/// wakes the server, which pushes the second, and the row settles with it.
#[test]
fn an_answer_a_full_inbox_refused_lands_once_a_frame_drains_it() {
    let runtime = workers(2);
    let started = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&started);
    let mut rig = Rig::new(
        &runtime,
        1,
        Serve::default(),
        false,
        move |_, body: String| {
            log.lock().expect("the log").push(body.clone());
            async move { Ok(body) }
        },
    );
    assert_eq!(rig.start(Press(1), "first"), Ok(ReqId::new(1)));
    logged(&started, 1);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    assert_eq!(rig.start(Press(1), "second"), Ok(ReqId::new(2)));
    logged(&started, 2);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(rig.settled(Press(1)), ready(2, "second"));
    assert_eq!(
        rig.applied(),
        [Applied::Stale, Applied::Settled(Press(1))],
        "the first ack stale, the refused second pushed again"
    );
}

/// An answer the server holds when a handler panics still lands. Row 0's
/// call, as it answers, opens row 1's gate; the server polls row 1 after
/// row 0 in the same pass, so row 1's handler panics with row 0's answer in
/// hand, and the server's drop pushes that answer before its last ack.
#[test]
fn an_answer_in_hand_when_a_handler_panics_still_lands() {
    let runtime = workers(2);
    let first = Arc::new(tokio::sync::Semaphore::new(0));
    let second = Arc::new(tokio::sync::Semaphore::new(0));
    let open = Arc::clone(&first);
    let started = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&started);
    let mut rig = Rig::new(
        &runtime,
        2,
        Serve::default(),
        false,
        move |_, body: String| {
            log.lock().expect("the log").push(body.clone());
            let (first, second) = (Arc::clone(&first), Arc::clone(&second));
            async move {
                if body == "panic" {
                    second.acquire().await.expect("an open gate").forget();
                    panic!("the handler panics, as asked");
                }
                first.acquire().await.expect("an open gate").forget();
                second.add_permits(1);
                Ok(body)
            }
        },
    );
    assert_eq!(rig.start(Press(1), "answer"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(2), "panic"), Ok(ReqId::new(2)));
    logged(&started, 2);
    open.add_permits(1);
    assert_eq!(rig.settled(Press(1)), ready(1, "answer"));
    let lost = rig.settled(Press(2));
    assert_eq!(lost.error(), Some(&Failure::Lost), "{lost:?}");
}

/// The calls dropped with a call in flight: the server takes nothing more,
/// lets the call answer, and only then ends, so the row settles with its
/// answer, not `Lost`.
#[test]
fn dropping_the_calls_lets_the_call_in_flight_answer() {
    let runtime = workers(2);
    let gates = Arc::new(Gates::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (dropped, gone) = mpsc::channel();
    let mut rig = Rig::new(
        &runtime,
        2,
        Serve::default(),
        false,
        gated(&gates, &started, &dropped),
    );
    assert_eq!(rig.start(Press(1), "order"), Ok(ReqId::new(1)));
    logged(&started, 1);
    let calls = rig.update(|s| s.calls.get_mut().take());
    assert!(calls.is_some());
    drop(calls);
    std::thread::sleep(Duration::from_millis(20));
    gates.open(Press(1), 1);
    assert_eq!(rig.settled(Press(1)), ready(1, "order!"));
    rig.gone();
    assert_eq!(rig.found(Press(1)), Some(ready(1, "order!")));
    assert!(gone.try_recv().is_err(), "the call ran to its answer");
}

/// The scope's soft cancel (its drop or cancel with a grace) lets the call
/// in flight answer, as K1's server lets its run finish: the queue closes,
/// so a start after it fails `Closed` and never runs, and the row in flight
/// settles with its answer, not `Lost`.
#[test]
fn a_soft_cancel_lets_the_call_in_flight_answer_and_a_later_start_fails_closed() {
    let runtime = workers(2);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let open = Arc::clone(&gate);
    let polls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&polls);
    let started = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&started);
    let mut rig = Rig::with_grace(
        &runtime,
        2,
        Serve::default(),
        false,
        Duration::from_secs(5),
        move |_, body: String| {
            log.lock().expect("the log").push(body.clone());
            let gate = Arc::clone(&gate);
            let polls = Arc::clone(&counted);
            let mut answer = Box::pin(async move {
                gate.acquire().await.expect("an open gate").forget();
                Ok(format!("{body}!"))
            });
            std::future::poll_fn(move |cx| {
                polls.fetch_add(1, Ordering::SeqCst);
                answer.as_mut().poll(cx)
            })
        },
    );
    assert_eq!(rig.start(Press(1), "order"), Ok(ReqId::new(1)));
    // After the call's first poll nothing wakes the server but the cancel.
    let until = Instant::now() + SOON;
    while polls.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < until, "the call was never polled");
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = polls.load(Ordering::SeqCst);
    rig.update(|s| s.tasks.get_mut().cancel());
    // The cancel's wake: the server closes its queue, then polls the call.
    let until = Instant::now() + SOON;
    while polls.load(Ordering::SeqCst) == before {
        assert!(Instant::now() < until, "the call was not polled again");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(rig.start(Press(2), "late"), Err(Refused::Closed));
    assert_eq!(
        rig.found(Press(2)).and_then(|b| b.error().cloned()),
        Some(Failure::Closed)
    );
    assert_eq!(
        rig.cancel(Press(1)),
        Err(Refused::Closed),
        "the cancel cannot reach the server"
    );
    assert_eq!(
        rig.found(Press(1)).and_then(|a| a.pending()),
        Some(ReqId::new(1)),
        "nothing changed"
    );
    open.add_permits(1);
    assert_eq!(rig.settled(Press(1)), ready(1, "order!"));
    rig.gone();
    assert_eq!(rig.found(Press(1)), Some(ready(1, "order!")));
    assert_eq!(
        *started.lock().expect("the log"),
        ["order"],
        "the late start never ran"
    );
}

/// The soft cancel finds commands queued: a cancel of a call in flight and
/// a start. The runtime's one worker is held while they are sent and the
/// scope is cancelled, so the server's next poll closes first: it drops the
/// cancelled call, answers the start `Closed` without running it, and lets
/// the other call in flight answer.
#[test]
fn a_soft_cancel_applies_a_queued_cancel_and_never_runs_a_queued_start() {
    let runtime = workers(1);
    let gates = Arc::new(Gates::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (dropped, gone) = mpsc::channel();
    let mut rig = Rig::with_grace(
        &runtime,
        3,
        Serve::default(),
        false,
        Duration::from_secs(5),
        gated(&gates, &started, &dropped),
    );
    assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
    assert_eq!(rig.start(Press(3), "c"), Ok(ReqId::new(2)));
    logged(&started, 2);
    let (release, wait) = mpsc::channel::<()>();
    let (worker_held, held) = mpsc::channel();
    runtime.spawn(async move {
        let _ = worker_held.send(());
        let _ = wait.recv();
    });
    held.recv_timeout(SOON).expect("the worker is held");
    assert_eq!(rig.cancel(Press(1)), Ok(Some(ReqId::new(1))));
    assert_eq!(rig.start(Press(2), "b"), Ok(ReqId::new(3)));
    rig.update(|s| s.tasks.get_mut().cancel());
    let _ = release.send(());
    assert_eq!(
        gone.recv_timeout(SOON).as_deref(),
        Ok("a"),
        "the queued cancel dropped a's call"
    );
    let b = rig.settled(Press(2));
    assert_eq!(b.error(), Some(&Failure::Closed), "{b:?}");
    assert!(
        rig.found(Press(3)).is_some_and(|c| c.is_pending()),
        "b failed while c still runs"
    );
    gates.open(Press(3), 1);
    assert_eq!(rig.settled(Press(3)), ready(2, "c!"));
    rig.gone();
    assert_eq!(rig.found(Press(1)), Some(Remote::Idle));
    let bodies: Vec<String> = started
        .lock()
        .expect("the log")
        .iter()
        .map(|(_, body)| body.clone())
        .collect();
    assert_eq!(bodies, ["a", "c"], "b never ran");
}

kui_core::state! {
    /// A desk whose server never runs.
    struct Wedged {
        rows: Local<Rows<Key, String, String>>,
        calls: Untracked<Calls<Key, String, String, String>>,
        tasks: Untracked<Scope>,
    }
}

/// B1 (R8): the runtime's one worker is held, so the server never runs. A
/// table of three rows (a queue of eight): one frame fills the queue, with
/// keys 0 and 1 pending and key 2's row settled; then 200 frames on a
/// thread marked `Ui` each try a cancel and a start, each refused
/// `Backlog` in its own frame, changing nothing; removing the state returns
/// at once.
#[test]
fn a_wedged_runtime_never_stalls_the_ui() {
    let runtime = workers(1);
    let (release, gate) = mpsc::channel::<()>();
    let (worker_held, held) = mpsc::channel();
    runtime.spawn(async move {
        let _ = worker_held.send(());
        let _ = gate.recv();
    });
    held.recv_timeout(SOON).expect("the worker is held");
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (calls, table, acks, server) = kui_tokio::calls::table(lease.changes(), 3);
        let mut tasks = Scope::new(runtime.handle());
        tasks
            .spawn(move |cancel| {
                server.serve(cancel, Serve::default(), |_, body: String| async move {
                    Ok(body)
                })
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Wedged {
            rows: cx.local(table),
            calls: Untracked::new(calls),
            tasks: Untracked::new(tasks),
        });
        lease.own_inbox(acks, st, |s: &mut Wedged, marks, ack| {
            ack.apply(&mut s.rows, marks);
        });
        st
    });
    let filled = harness
        .edit(|lease| {
            lease.update(st, |s: &mut Wedged, marks| {
                let calls = s.calls.get_mut();
                let mut sent = vec![
                    calls.try_start(&mut s.rows, marks, Press(0), "a".into()),
                    calls.try_start(&mut s.rows, marks, Press(1), "b".into()),
                ];
                for _ in 0..3 {
                    sent.push(calls.try_start(&mut s.rows, marks, Press(2), "c".into()));
                    let cancelled = calls.cancel(&mut s.rows, marks, Press(2));
                    sent.push(cancelled.map(|req| req.expect("pending")));
                }
                sent
            })
        })
        .expect("the state");
    assert!(filled.iter().all(Result::is_ok), "{filled:?}");
    let ui = FramePath::Ui.enter();
    let mut outcomes = Vec::new();
    for frame in 0..200_u32 {
        let began = Instant::now();
        let outcome = harness
            .edit(|lease| {
                lease.update(st, |s: &mut Wedged, marks| {
                    let calls = s.calls.get_mut();
                    let cancelled = calls.cancel(&mut s.rows, marks, Press(frame % 2));
                    let started = calls.try_start(&mut s.rows, marks, Press(2), "q".into());
                    (cancelled, started)
                })
            })
            .expect("the state");
        assert!(
            began.elapsed() < Duration::from_millis(50),
            "frame {frame} waited {:?}",
            began.elapsed()
        );
        outcomes.push(outcome);
        harness.step();
    }
    assert!(
        outcomes
            .iter()
            .all(|&outcome| outcome == (Err(Refused::Backlog), Err(Refused::Backlog))),
        "a full queue refuses every cancel and start: {:?}",
        &outcomes[..4]
    );
    let (pending, idle) = {
        let lease = harness.core_mut().lease();
        let rows = lease.state(st).expect("the state").rows.get(&lease);
        (rows.pending(), rows.get(Press(2)).cloned())
    };
    assert_eq!(pending, 2, "the refused cancels changed nothing");
    assert_eq!(idle, Some(Remote::Idle));
    let removed = Instant::now();
    harness.edit(|lease| assert!(lease.remove_state(st)));
    assert!(
        removed.elapsed() < Duration::from_millis(100),
        "removing the state waited: {:?}",
        removed.elapsed()
    );
    drop(ui);
    let _ = release.send(());
}

/// F-497: a start inside the loop's frame (a scope stands in for it) holds
/// its parked server's wake until the scope ends; calls made with
/// `direct_wake` wake it inside the frame, holding nothing.
#[test]
fn a_start_in_a_frame_holds_the_servers_wake_unless_the_calls_are_direct() {
    let runtime = workers(1);
    for direct in [false, true] {
        let mut attempt = 0_u32;
        loop {
            attempt += 1;
            let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = Arc::clone(&runs);
            let mut rig = Rig::new(
                &runtime,
                2,
                Serve::default(),
                direct,
                move |_, body: String| {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move { Ok(body) }
                },
            );
            // Let the server park on its queue; longer on each try.
            std::thread::sleep(Duration::from_millis(50) * attempt);
            let before = kui_types::wake_defer::counts();
            let frame = kui_types::wake_defer::scope();
            assert_eq!(rig.start(Press(1), "a"), Ok(ReqId::new(1)));
            let held = kui_types::wake_defer::counts().held;
            if !direct && held == 0 {
                // The server had not parked yet: try again.
                drop(frame);
                assert_eq!(rig.settled(Press(1)), ready(1, "a"));
                assert!(attempt < 5, "the server never parked in {attempt} tries");
                continue;
            }
            let ran = || runs.load(std::sync::atomic::Ordering::SeqCst);
            if direct {
                assert_eq!(held, 0, "direct calls hold nothing");
                let until = Instant::now() + SOON;
                while ran() == 0 {
                    assert!(Instant::now() < until, "the direct start never ran");
                    std::thread::sleep(Duration::from_millis(1));
                }
            } else {
                assert_eq!(held, 1, "the server's wake is held");
                std::thread::sleep(Duration::from_millis(20));
                assert_eq!(ran(), 0, "the server is parked");
            }
            drop(frame);
            assert_eq!(rig.settled(Press(1)), ready(1, "a"));
            let after = kui_types::wake_defer::counts();
            assert_eq!(
                after.deferred - before.deferred,
                u64::from(!direct),
                "direct {direct}"
            );
            assert_eq!((after.held, after.overflowed), (0, 0));
            break;
        }
    }
}
